//! Explicit transfer of account organization winners to a current group member.

use std::io::{self, Write};

use crate::native_mls::group::MemberIdentity;

use super::*;

const SNAPSHOT_VERSION: u8 = 1;
// Leave space for the MLS envelope and the relay carrier's encoding.
const MAX_SNAPSHOT_BYTES: usize = 32 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SnapshotPurpose {
    AccountOrganizationSnapshot,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Transfer<Values> {
    version: u8,
    purpose: SnapshotPurpose,
    anchor: GroupAnchor,
    epoch: u64,
    target: MemberIdentity,
    request: Digest,
    clock: u64,
    values: Values,
}

impl Transfer<Vec<Register>> {
    fn check_registers(&self) -> Result<()> {
        let mut slots = BTreeSet::new();
        for row in &self.values {
            row.change.check()?;
            let frame = Frame {
                version: VERSION,
                purpose: Purpose::AccountOrganization,
                anchor: self.anchor,
                counter: row.stamp.counter,
                change: &row.change,
            };
            if row.stamp.counter == 0
                || row.stamp.counter > self.clock
                || row.stamp.clear != row.change.clears()
                || row.stamp.device == [0; 32]
                || row.stamp.canonical != digest(&frame.bytes()?)
                || !slots.insert(row.change.slot())
            {
                return Err(SyncError::Format);
            }
        }
        Ok(())
    }
}

struct Winners<'a>(&'a BTreeMap<Slot, Register>);

impl Serialize for Winners<'_> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.values())
    }
}

#[derive(Default)]
struct BoundedBytes(Zeroizing<Vec<u8>>);

impl Write for BoundedBytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_SNAPSHOT_BYTES - self.0.len() {
            return Err(io::Error::other(
                "organization snapshot exceeds its frame limit",
            ));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl OrganizationSync {
    /// Seal original winners for an explicitly selected current same-Root Device.
    pub fn seal_replica_snapshot(
        &mut self,
        group: &mut NativeGroup,
        local: TrustedLeaf<'_>,
        target: MemberIdentity,
        request: Digest,
    ) -> Result<ApplicationEnvelope> {
        let binding = self.check_scope(group, local)?;
        if request == [0; 32]
            || target == local.identity()
            || !group.members().any(|member| member == target)
        {
            return Err(SyncError::Authority);
        }
        let body = Transfer {
            version: SNAPSHOT_VERSION,
            purpose: SnapshotPurpose::AccountOrganizationSnapshot,
            anchor: self.anchor,
            epoch: group.epoch(),
            target,
            request,
            clock: self.clock,
            values: Winners(&self.values),
        };
        let mut bytes = BoundedBytes::default();
        serde_json::to_writer(&mut bytes, &body).map_err(|_| SyncError::Format)?;
        let envelope = group.seal_application(local, &bytes.0)?;
        self.advance_snapshot_context(group, local, binding);
        Ok(envelope)
    }

    /// Accept a requested snapshot from a verified current peer, then merge it
    /// without reassigning historical counters or Device tie-breaks. The
    /// authenticated sending Device vouches for the forwarded registers.
    pub fn open_replica_snapshot(
        &mut self,
        group: &mut NativeGroup,
        local: TrustedLeaf<'_>,
        sender: TrustedLeaf<'_>,
        request: Digest,
        envelope: &ApplicationEnvelope,
    ) -> Result<Merged> {
        let binding = self.check_scope(group, local)?;
        if request == [0; 32]
            || sender.identity() == local.identity()
            || sender.leaf.account() != self.anchor.owner
            || sender.checkpoint != local.checkpoint
        {
            return Err(SyncError::Authority);
        }
        let mut candidate = NativeGroup::restore(&group.snapshot()?)?;
        let decoded = candidate.open_application(sender, envelope)?;
        let (_, payload) = decoded.projection_input();
        if payload.len() > MAX_SNAPSHOT_BYTES {
            return Err(SyncError::Format);
        }
        let transfer: Transfer<Vec<Register>> =
            serde_json::from_slice(payload).map_err(|_| SyncError::Format)?;
        if transfer.version != SNAPSHOT_VERSION
            || transfer.anchor != self.anchor
            || transfer.epoch != candidate.epoch()
            || transfer.target != local.identity()
            || transfer.request != request
        {
            return Err(SyncError::Format);
        }
        transfer.check_registers()?;
        let mut result = if self.clock < transfer.clock {
            Merged::Applied
        } else {
            Merged::Duplicate
        };
        self.clock = self.clock.max(transfer.clock);
        for row in transfer.values {
            match self.merge_register(row) {
                Merged::Applied => result = Merged::Applied,
                Merged::Superseded if result == Merged::Duplicate => result = Merged::Superseded,
                _ => {}
            }
        }
        self.advance_snapshot_context(&candidate, local, binding);
        *group = candidate;
        Ok(result)
    }

    fn advance_snapshot_context(
        &mut self,
        group: &NativeGroup,
        local: TrustedLeaf<'_>,
        binding: Digest,
    ) {
        self.floor = local.checkpoint;
        self.epoch = group.epoch();
        self.epoch_binding = binding;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANCHOR: GroupAnchor = GroupAnchor {
        room: ConversationId([1; 32]),
        owner: [2; 32],
    };

    fn transfer(values: Vec<Register>) -> Transfer<Vec<Register>> {
        Transfer {
            version: SNAPSHOT_VERSION,
            purpose: SnapshotPurpose::AccountOrganizationSnapshot,
            anchor: ANCHOR,
            epoch: 1,
            target: MemberIdentity {
                account: ANCHOR.owner,
                device: [3; 32],
            },
            request: [4; 32],
            clock: 10,
            values,
        }
    }

    fn folder(id: u8, counter: u64, name: Option<&str>) -> Register {
        let change = Change::Folder {
            id: [id; 32],
            name: name.map(str::to_owned),
        };
        let canonical = digest(
            &Frame {
                version: VERSION,
                purpose: Purpose::AccountOrganization,
                anchor: ANCHOR,
                counter,
                change: &change,
            }
            .bytes()
            .unwrap(),
        );
        Register {
            stamp: Stamp {
                counter,
                clear: change.clears(),
                device: [5; 32],
                canonical,
            },
            change,
        }
    }

    #[test]
    fn a_replica_rejects_repeated_slots_and_noncanonical_winners() {
        assert_eq!(
            transfer(vec![folder(6, 8, None), folder(7, 9, Some("Work"))]).check_registers(),
            Ok(())
        );
        assert_eq!(
            transfer(vec![folder(6, 8, None), folder(6, 8, None)]).check_registers(),
            Err(SyncError::Format)
        );
        assert_eq!(
            transfer(vec![folder(6, 8, None), folder(6, 9, Some("Work"))]).check_registers(),
            Err(SyncError::Format)
        );
        let mut forged = folder(6, 8, None);
        forged.stamp.canonical = folder(6, 8, Some("Work")).stamp.canonical;
        assert_eq!(
            transfer(vec![forged]).check_registers(),
            Err(SyncError::Format)
        );
    }

    #[test]
    fn a_replica_frame_writer_refuses_to_extend_past_the_limit() {
        let mut bytes = BoundedBytes::default();
        bytes.write_all(&[0; MAX_SNAPSHOT_BYTES - 1]).unwrap();
        assert!(bytes.write_all(&[0, 0]).is_err());
        assert_eq!(bytes.0.len(), MAX_SNAPSHOT_BYTES - 1);
    }
}
