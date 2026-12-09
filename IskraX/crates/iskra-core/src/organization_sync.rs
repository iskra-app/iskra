//! Organization deltas for a dedicated same-account native MLS group.
//!
//! The caller pins a dedicated group and supplies the selected account's
//! current verified ledger. Commit the sync snapshot and MLS snapshot together
//! in protected local storage. Transfer only the encrypted application frames.
//!
//! Fields merge by logical counter, clear marker, authenticated Device ID,
//! and canonical payload hash in that order. Folder deletion retires its ID.
//! The pin order is one register. A read anchor is a reference for the local
//! history store to resolve after the referenced message is present.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::{
    accounts::{Digest, digest, registry::Checkpoint},
    messages::{ConversationId, EventId},
    native_mls::{
        NativeMlsError,
        group::{ApplicationEnvelope, GroupAnchor, NativeGroup, TrustedLeaf},
    },
};

#[path = "organization_snapshot.rs"]
mod snapshot_transfer;

const VERSION: u8 = 1;
const MAX_FRAME: usize = 96 * 1024;
const MAX_FOLDER_NAME: usize = 256;
const MAX_DRAFT: usize = 16 * 1024;
type Result<T> = std::result::Result<T, SyncError>;

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SyncError {
    #[error("organization scope or account authority is invalid")]
    Authority,
    #[error("organization delta is malformed")]
    Format,
    #[error("organization snapshot is invalid")]
    State,
    #[error("organization logical clock is exhausted")]
    Clock,
    #[error(transparent)]
    Mls(#[from] NativeMlsError),
}

#[derive(Eq, PartialEq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    Folder {
        id: Digest,
        name: Option<String>,
    },
    FolderRoom {
        folder: Digest,
        room: ConversationId,
        present: bool,
    },
    Favorite {
        room: ConversationId,
        message: EventId,
        present: bool,
    },
    Draft {
        room: ConversationId,
        text: Option<String>,
    },
    Archive {
        room: ConversationId,
        archived: bool,
    },
    OrderedPins {
        rooms: Vec<ConversationId>,
    },
    ManualUnread {
        room: ConversationId,
        unread: bool,
    },
    ReadAnchor {
        room: ConversationId,
        message: Option<EventId>,
    },
}

#[derive(Clone, Copy, Ord, PartialOrd, Eq, PartialEq)]
enum Slot {
    Folder(Digest),
    FolderRoom(Digest, ConversationId),
    Favorite(ConversationId, EventId),
    Draft(ConversationId),
    Archive(ConversationId),
    OrderedPins,
    ManualUnread(ConversationId),
    ReadAnchor(ConversationId),
}

impl Change {
    fn slot(&self) -> Slot {
        match self {
            Self::Folder { id, .. } => Slot::Folder(*id),
            Self::FolderRoom { folder, room, .. } => Slot::FolderRoom(*folder, *room),
            Self::Favorite { room, message, .. } => Slot::Favorite(*room, *message),
            Self::Draft { room, .. } => Slot::Draft(*room),
            Self::Archive { room, .. } => Slot::Archive(*room),
            Self::OrderedPins { .. } => Slot::OrderedPins,
            Self::ManualUnread { room, .. } => Slot::ManualUnread(*room),
            Self::ReadAnchor { room, .. } => Slot::ReadAnchor(*room),
        }
    }

    fn check(&self) -> Result<()> {
        let valid_room = |id: ConversationId| id.0 != [0; 32];
        let valid_event = |id: EventId| id.0 != [0; 32];
        let valid = match self {
            Self::Folder { id, name } => {
                id != &[0; 32]
                    && name.as_ref().is_none_or(|name| {
                        !name.is_empty()
                            && name.len() <= MAX_FOLDER_NAME
                            && name.trim() == name
                            && !name.chars().any(char::is_control)
                    })
            }
            Self::FolderRoom { folder, room, .. } => folder != &[0; 32] && valid_room(*room),
            Self::Favorite { room, message, .. } => valid_room(*room) && valid_event(*message),
            Self::Draft { room, text } => {
                valid_room(*room)
                    && text
                        .as_ref()
                        .is_none_or(|text| !text.is_empty() && text.len() <= MAX_DRAFT)
            }
            Self::Archive { room, .. } | Self::ManualUnread { room, .. } => valid_room(*room),
            Self::OrderedPins { rooms } => {
                rooms.iter().copied().all(valid_room)
                    && rooms.iter().copied().collect::<BTreeSet<_>>().len() == rooms.len()
            }
            Self::ReadAnchor { room, message } => {
                valid_room(*room) && message.is_none_or(valid_event)
            }
        };
        if valid {
            Ok(())
        } else {
            Err(SyncError::Format)
        }
    }

    fn clears(&self) -> bool {
        matches!(
            self,
            Self::Folder { name: None, .. }
                | Self::FolderRoom { present: false, .. }
                | Self::Favorite { present: false, .. }
                | Self::Draft { text: None, .. }
                | Self::Archive {
                    archived: false,
                    ..
                }
                | Self::ManualUnread { unread: false, .. }
                | Self::ReadAnchor { message: None, .. }
        ) || matches!(self, Self::OrderedPins { rooms } if rooms.is_empty())
    }

    fn folder_tombstone(&self) -> bool {
        matches!(self, Self::Folder { name: None, .. })
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Purpose {
    AccountOrganization,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Frame<C = Change> {
    version: u8,
    purpose: Purpose,
    anchor: GroupAnchor,
    counter: u64,
    change: C,
}

impl Frame {
    fn check(&self, anchor: GroupAnchor) -> Result<()> {
        if self.version != VERSION || self.counter == 0 || self.anchor != anchor {
            return Err(SyncError::Format);
        }
        self.change.check()
    }
}

impl<C: Serialize> Frame<C> {
    fn bytes(&self) -> Result<Zeroizing<Vec<u8>>> {
        let bytes = Zeroizing::new(serde_json::to_vec(self).map_err(|_| SyncError::Format)?);
        if bytes.len() > MAX_FRAME {
            return Err(SyncError::Format);
        }
        Ok(bytes)
    }
}

#[derive(Clone, Copy, Ord, PartialOrd, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Stamp {
    counter: u64,
    clear: bool,
    device: Digest,
    canonical: Digest,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Register {
    stamp: Stamp,
    change: Change,
}

impl Drop for Register {
    fn drop(&mut self) {
        if let Change::Draft {
            text: Some(text), ..
        } = &mut self.change
        {
            text.zeroize();
        }
    }
}

#[derive(Serialize)]
struct SnapshotRef<'a> {
    version: u8,
    anchor: GroupAnchor,
    floor: Checkpoint,
    epoch: u64,
    epoch_binding: Digest,
    clock: u64,
    values: Vec<&'a Register>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    version: u8,
    anchor: GroupAnchor,
    floor: Checkpoint,
    epoch: u64,
    epoch_binding: Digest,
    clock: u64,
    values: Vec<Register>,
}

pub struct OrganizationSync {
    anchor: GroupAnchor,
    floor: Checkpoint,
    epoch: u64,
    epoch_binding: Digest,
    clock: u64,
    values: BTreeMap<Slot, Register>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Merged {
    Applied,
    Superseded,
    Duplicate,
}

#[derive(Default)]
pub struct ConversationPreferences<'a> {
    pub draft: Option<&'a str>,
    pub archived: bool,
    pub manual_unread: bool,
    /// Resolve against authenticated local history before applying a read
    /// cursor. This setting itself never emits a chat read receipt.
    pub read_anchor: Option<EventId>,
}

impl OrganizationSync {
    /// Select a separately designated native sync group. All admitted MLS
    /// leaves must currently belong to the same account.
    pub fn new(group: &NativeGroup, local: TrustedLeaf<'_>) -> Result<Self> {
        let sync = Self {
            anchor: group.anchor(),
            floor: local.checkpoint,
            epoch: group.epoch(),
            epoch_binding: group.application_route()?.0,
            clock: 0,
            values: BTreeMap::new(),
        };
        sync.check_scope(group, local)?;
        Ok(sync)
    }

    fn check_scope(&self, group: &NativeGroup, local: TrustedLeaf<'_>) -> Result<Digest> {
        let state = local
            .ledger
            .extends(self.floor)
            .map_err(|_| SyncError::Authority)?;
        if group.anchor() != self.anchor
            || group.peer_account().is_some()
            || group.epoch() < self.epoch
            || local.leaf.account() != self.anchor.owner
            || state.checkpoint != local.checkpoint
            || group.members().any(|member| {
                member.account != self.anchor.owner || !state.devices.contains_key(&member.device)
            })
        {
            return Err(SyncError::Authority);
        }
        group.validate_local(local)?;
        let binding = group.application_route()?.0;
        if group.epoch() == self.epoch && binding != self.epoch_binding {
            return Err(SyncError::Authority);
        }
        Ok(binding)
    }

    /// Validate the context before routing queued frames for the active
    /// group epoch.
    pub fn validate_context(&self, group: &NativeGroup, local: TrustedLeaf<'_>) -> Result<()> {
        self.check_scope(group, local).map(|_| ())
    }

    /// Serialize a new delta into the group's actual native MLS ciphertext.
    pub fn seal(
        &mut self,
        group: &mut NativeGroup,
        local: TrustedLeaf<'_>,
        change: Change,
    ) -> Result<ApplicationEnvelope> {
        let binding = self.check_scope(group, local)?;
        let counter = self.clock.checked_add(1).ok_or(SyncError::Clock)?;
        let frame = Frame {
            version: VERSION,
            purpose: Purpose::AccountOrganization,
            anchor: self.anchor,
            counter,
            change,
        };
        frame.check(self.anchor)?;
        let bytes = frame.bytes()?;
        let payload = group.seal_application(local, &bytes)?;
        self.apply(frame, local.identity().device, digest(&bytes));
        self.epoch = group.epoch();
        self.epoch_binding = binding;
        self.floor = local.checkpoint;
        Ok(payload)
    }

    /// Decrypt against a copy so a rejected organization delta leaves the
    /// receive ratchet, settings, and accepted account floor untouched.
    pub fn open(
        &mut self,
        group: &mut NativeGroup,
        local: TrustedLeaf<'_>,
        sender: TrustedLeaf<'_>,
        envelope: &ApplicationEnvelope,
    ) -> Result<Merged> {
        let binding = self.check_scope(group, local)?;
        if sender.leaf.account() != self.anchor.owner || sender.checkpoint != local.checkpoint {
            return Err(SyncError::Authority);
        }
        let mut candidate = NativeGroup::restore(&group.snapshot()?)?;
        let checked = candidate.open_application(sender, envelope)?;
        let (_, payload) = checked.projection_input();
        if payload.len() > MAX_FRAME {
            return Err(SyncError::Format);
        }
        let frame: Frame = serde_json::from_slice(payload).map_err(|_| SyncError::Format)?;
        frame.check(self.anchor)?;
        let bytes = frame.bytes()?;
        let result = self.apply(frame, sender.identity().device, digest(&bytes));
        self.epoch = candidate.epoch();
        self.epoch_binding = binding;
        self.floor = local.checkpoint;
        *group = candidate;
        Ok(result)
    }

    fn apply(&mut self, frame: Frame, device: Digest, canonical: Digest) -> Merged {
        let change = frame.change;
        let stamp = Stamp {
            counter: frame.counter,
            clear: change.clears(),
            device,
            canonical,
        };
        self.merge_register(Register { stamp, change })
    }

    fn merge_register(&mut self, row: Register) -> Merged {
        let key = row.change.slot();
        self.clock = self.clock.max(row.stamp.counter);
        if let Some(prior) = self.values.get(&key) {
            let old = (prior.change.folder_tombstone(), prior.stamp);
            let new = (row.change.folder_tombstone(), row.stamp);
            if old == new {
                return Merged::Duplicate;
            }
            if old > new {
                return Merged::Superseded;
            }
        }
        self.values.insert(key, row);
        Merged::Applied
    }

    fn value(&self, slot: Slot) -> Option<&Change> {
        self.values.get(&slot).map(|row| &row.change)
    }

    /// Enumerate typed winners for materializing durable settings, including
    /// removals and cleared values. A folder's visible memberships follow
    /// `folder_rooms`.
    pub fn winning_changes(&self) -> impl Iterator<Item = &Change> {
        self.values.values().map(|row| &row.change)
    }

    pub fn folder_name(&self, id: Digest) -> Option<&str> {
        match self.value(Slot::Folder(id))? {
            Change::Folder { name, .. } => name.as_deref(),
            _ => None,
        }
    }

    pub fn folder_rooms(&self, id: Digest) -> Vec<ConversationId> {
        if self.folder_name(id).is_none() {
            return Vec::new();
        }
        self.values
            .range(
                Slot::FolderRoom(id, ConversationId([0; 32]))
                    ..=Slot::FolderRoom(id, ConversationId([255; 32])),
            )
            .filter_map(|(_, row)| match row.change {
                Change::FolderRoom {
                    room,
                    present: true,
                    ..
                } => Some(room),
                _ => None,
            })
            .collect()
    }

    pub fn favorite(&self, room: ConversationId, message: EventId) -> bool {
        matches!(
            self.value(Slot::Favorite(room, message)),
            Some(Change::Favorite { present: true, .. })
        )
    }

    pub fn pins(&self) -> &[ConversationId] {
        match self.value(Slot::OrderedPins) {
            Some(Change::OrderedPins { rooms }) => rooms,
            _ => &[],
        }
    }

    pub fn preferences(&self, room: ConversationId) -> ConversationPreferences<'_> {
        let draft = match self.value(Slot::Draft(room)) {
            Some(Change::Draft { text, .. }) => text.as_deref(),
            _ => None,
        };
        let read_anchor = match self.value(Slot::ReadAnchor(room)) {
            Some(Change::ReadAnchor { message, .. }) => *message,
            _ => None,
        };
        ConversationPreferences {
            draft,
            archived: matches!(
                self.value(Slot::Archive(room)),
                Some(Change::Archive { archived: true, .. })
            ),
            manual_unread: matches!(
                self.value(Slot::ManualUnread(room)),
                Some(Change::ManualUnread { unread: true, .. })
            ),
            read_anchor,
        }
    }

    pub fn snapshot(&self) -> Result<Zeroizing<Vec<u8>>> {
        serde_json::to_vec(&SnapshotRef {
            version: VERSION,
            anchor: self.anchor,
            floor: self.floor,
            epoch: self.epoch,
            epoch_binding: self.epoch_binding,
            clock: self.clock,
            values: self.values.values().collect(),
        })
        .map(Zeroizing::new)
        .map_err(|_| SyncError::State)
    }

    /// Restore only data from the authenticated local organization store.
    pub fn restore(anchor: GroupAnchor, bytes: &[u8]) -> Result<Self> {
        let snapshot: Snapshot = serde_json::from_slice(bytes).map_err(|_| SyncError::State)?;
        if snapshot.version != VERSION
            || snapshot.anchor != anchor
            || snapshot.floor.account != anchor.owner
            || snapshot.floor.revision == 0
        {
            return Err(SyncError::State);
        }
        let mut values = BTreeMap::new();
        for row in snapshot.values {
            row.change.check()?;
            if row.stamp.counter == 0
                || row.stamp.counter > snapshot.clock
                || row.stamp.clear != row.change.clears()
                || values.insert(row.change.slot(), row).is_some()
            {
                return Err(SyncError::State);
            }
        }
        Ok(Self {
            anchor,
            floor: snapshot.floor,
            epoch: snapshot.epoch,
            epoch_binding: snapshot.epoch_binding,
            clock: snapshot.clock,
            values,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    #[test]
    fn account_organization_frames_match_the_draft_iip_vectors() {
        let anchor = GroupAnchor {
            room: ConversationId([1; 32]),
            owner: [2; 32],
        };
        for (text, length, sha256) in [
            (
                Some("Привет\n"),
                339,
                "784d2408088285a538bae0f7b241e50fd66e7266afd5605c81ab4978b8486f3c",
            ),
            (
                None,
                327,
                "b5a89dab6b0284028d692c9c64b87f8e71ff5ca94daccdf652ceec6ba1d6ac98",
            ),
        ] {
            let frame = Frame {
                version: VERSION,
                purpose: Purpose::AccountOrganization,
                anchor,
                counter: 7,
                change: Change::Draft {
                    room: ConversationId([3; 32]),
                    text: text.map(str::to_owned),
                },
            };
            frame.check(anchor).unwrap();
            let bytes = frame.bytes().unwrap();
            assert_eq!(bytes.len(), length);
            let mut hex = String::new();
            for byte in digest(&bytes) {
                write!(hex, "{byte:02x}").unwrap();
            }
            assert_eq!(hex, sha256);
            let decoded: Frame = serde_json::from_slice(&bytes).unwrap();
            assert!(decoded.change == frame.change);
            assert_eq!(decoded.change.clears(), text.is_none());
        }
    }
}
