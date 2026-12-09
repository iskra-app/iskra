//! Durable state for native MLS group controls in an already protected SDK
//! connection. Publication, selection of a canonical candidate, and contact
//! proof retrieval belong to the trusted caller.

use iskra_x_core::{
    accounts::{Digest, HybridSecret, digest, pairing::PreparedLeaf},
    messages::ConversationId,
    native_mls::{
        NativeMlsError,
        group::{
            AppliedCommit, CommitEnvelope, GroupAction, GroupAnchor, Invitation, MemberIdentity,
            NativeGroup, OutboundTransition, Removal, SignedControl, TrustedLeaf,
            advertised_commit_epoch,
        },
    },
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Serialize, de::DeserializeOwned};
use zeroize::Zeroizing;

use crate::SdkError;

#[path = "native_group_application.rs"]
mod application;
pub use application::QueuedApplication;
pub(crate) use application::{
    load_projection, migrate_attachments, migrate_regular_group_carriers,
};
#[path = "native_group_direct.rs"]
mod direct;
pub(crate) use direct::{DirectContact, migrate_direct};
#[path = "native_group_retry.rs"]
mod retry;
pub(crate) use retry::{Schedule, migrate_retry};
#[path = "native_group_search.rs"]
mod search;
pub(crate) use search::migrate_search;
#[path = "native_group_forks.rs"]
mod fork;
#[cfg(test)]
pub(crate) use fork::drop_forks_for_migration_test;
pub use fork::migrate_forks;
#[path = "organization_sync_store.rs"]
pub mod organization_sync_store;
#[path = "organization_sync_transport.rs"]
pub mod organization_sync_transport;

type Result<T> = std::result::Result<T, SdkError>;

pub fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch(include_str!("native_groups.sql"))?;
    Ok(())
}

pub struct GroupStore<'db> {
    pub(crate) db: &'db mut Connection,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ControlOutcome {
    Applied { epoch: u64 },
    Removed { epoch: u64 },
    Duplicate,
    Stale,
    Future,
    Conflict,
}

pub(crate) struct RoutedGroupControl<'a> {
    pub(crate) actor: TrustedLeaf<'a>,
    pub(crate) action: GroupAction<'a>,
    pub(crate) envelope: &'a CommitEnvelope,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GroupStatus {
    Active,
    Removed,
    Conflict,
}

struct Row {
    anchor: GroupAnchor,
    epoch: u64,
    state: Option<Zeroizing<Vec<u8>>>,
    removed: Option<Removal>,
    conflict: bool,
}

pub(crate) fn map_mls(error: NativeMlsError) -> SdkError {
    match error {
        NativeMlsError::State => SdkError::Storage,
        NativeMlsError::Frame => SdkError::InvalidRequest,
        NativeMlsError::Policy | NativeMlsError::Authority => SdkError::Policy,
        NativeMlsError::Mls => SdkError::Mls,
    }
}

fn encode(value: &impl Serialize) -> Result<Vec<u8>> {
    serde_json::to_vec(value).map_err(|_| SdkError::Storage)
}

fn decode<T: DeserializeOwned>(value: Vec<u8>) -> Result<T> {
    serde_json::from_slice(&Zeroizing::new(value)).map_err(|_| SdkError::Storage)
}

fn epoch_value(epoch: u64) -> Result<i64> {
    i64::try_from(epoch).map_err(|_| SdkError::Storage)
}

fn row(db: &Connection, room: ConversationId) -> Result<Row> {
    let (owner, epoch, state, removed, conflict) = db.query_row(
        "SELECT owner,epoch,state,removed,conflict IS NOT NULL FROM native_group_states WHERE room=?1",
        [&room.0[..]],
        |row| Ok((
            row.get::<_,Vec<u8>>(0)?,
            row.get::<_,i64>(1)?,
            row.get::<_,Option<Vec<u8>>>(2)?,
            row.get::<_,Option<Vec<u8>>>(3)?,
            row.get::<_,bool>(4)?,
        )),
    ).optional()?.ok_or(SdkError::UnknownRoom)?;
    let anchor = GroupAnchor {
        room,
        owner: owner.try_into().map_err(|_| SdkError::Storage)?,
    };
    let epoch = u64::try_from(epoch).map_err(|_| SdkError::Storage)?;
    let removed: Option<Removal> = removed.map(decode).transpose()?;
    if removed.is_some_and(|marker| marker.anchor != anchor || marker.epoch != epoch) {
        return Err(SdkError::Storage);
    }
    Ok(Row {
        anchor,
        epoch,
        state: state.map(Zeroizing::new),
        removed,
        conflict,
    })
}

impl Row {
    fn active(&self) -> Result<NativeGroup> {
        if self.conflict {
            return Err(SdkError::Policy);
        }
        let group =
            NativeGroup::restore(self.state.as_ref().ok_or(SdkError::Policy)?).map_err(map_mls)?;
        if group.anchor() != self.anchor || group.epoch() != self.epoch {
            return Err(SdkError::Storage);
        }
        Ok(group)
    }
}

fn remember(db: &Connection, room: ConversationId, epoch: u64, id: Digest) -> Result<()> {
    db.execute(
        "INSERT INTO native_group_applied(room,epoch,id) VALUES(?1,?2,?3)",
        params![&room.0[..], epoch_value(epoch)?, &id[..]],
    )?;
    Ok(())
}

fn save_active(db: &Connection, active: &NativeGroup) -> Result<()> {
    let anchor = active.anchor();
    application::retire_epoch(db, anchor.room, active.epoch())?;
    let state = active.snapshot().map_err(map_mls)?;
    db.execute(
        "UPDATE native_group_states SET epoch=?1,state=?2,removed=NULL WHERE room=?3",
        params![
            epoch_value(active.epoch())?,
            state.as_slice(),
            &anchor.room.0[..]
        ],
    )?;
    Ok(())
}

pub(crate) fn allows_settings_admission(
    db: &Connection,
    anchor: GroupAnchor,
    action: GroupAction<'_>,
) -> Result<bool> {
    if let GroupAction::Add { leaf, .. } = action
        && leaf.identity().account != anchor.owner
    {
        return Ok(!organization_sync_store::is_settings_room(db, anchor.room)?);
    }
    Ok(true)
}

pub(crate) fn install_group(db: &Connection, group: &NativeGroup) -> Result<GroupAnchor> {
    let anchor = group.anchor();
    let state = group.snapshot().map_err(map_mls)?;
    let inserted = db.execute(
        "INSERT OR IGNORE INTO native_group_states(room,owner,epoch,state) VALUES(?1,?2,?3,?4)",
        params![
            &anchor.room.0[..],
            &anchor.owner[..],
            epoch_value(group.epoch())?,
            state.as_slice()
        ],
    )?;
    if inserted != 1 {
        return Err(SdkError::OperationConflict);
    }
    application::initialize(db, group)?;
    direct::initialize(db, group)?;
    Ok(anchor)
}

impl<'db> GroupStore<'db> {
    /// The SDK owns the keyed connection and its single-writer rules.
    pub(super) fn new(db: &'db mut Connection) -> Self {
        Self { db }
    }

    pub fn install(&mut self, group: &NativeGroup) -> Result<GroupAnchor> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let anchor = install_group(&tx, group)?;
        tx.commit()?;
        Ok(anchor)
    }

    pub fn status(&self, room: ConversationId) -> Result<(GroupStatus, u64)> {
        let saved = row(self.db, room)?;
        let status = if saved.conflict {
            GroupStatus::Conflict
        } else if saved.removed.is_some() {
            GroupStatus::Removed
        } else {
            GroupStatus::Active
        };
        Ok((status, saved.epoch))
    }

    pub fn members(&self, room: ConversationId) -> Result<Vec<MemberIdentity>> {
        Ok(row(self.db, room)?.active()?.members().collect())
    }

    pub(crate) fn active_anchor(&self, room: ConversationId) -> Result<(GroupAnchor, u64)> {
        let saved = row(self.db, room)?;
        if saved.conflict || saved.removed.is_some() {
            return Err(SdkError::Policy);
        }
        Ok((saved.anchor, saved.epoch))
    }

    pub(crate) fn load_active(&self, room: ConversationId) -> Result<NativeGroup> {
        row(self.db, room)?.active()
    }

    pub fn stage(
        &mut self,
        room: ConversationId,
        actor: TrustedLeaf<'_>,
        key: &HybridSecret,
        action: GroupAction<'_>,
    ) -> Result<OutboundTransition> {
        self.stage_observed(room, actor, key, action, |_, _, _| Ok(()))
    }

    pub(crate) fn stage_observed(
        &mut self,
        room: ConversationId,
        actor: TrustedLeaf<'_>,
        key: &HybridSecret,
        action: GroupAction<'_>,
        observe: impl FnOnce(&Connection, &NativeGroup, &OutboundTransition) -> Result<()>,
    ) -> Result<OutboundTransition> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let active = row(&tx, room)?.active()?;
        if !allows_settings_admission(&tx, active.anchor(), action)? {
            return Err(SdkError::Policy);
        }
        let epoch = epoch_value(active.epoch())?;
        if tx
            .query_row(
                "SELECT 1 FROM native_group_outbox WHERE room=?1 AND epoch=?2",
                params![&room.0[..], epoch],
                |_| Ok(()),
            )
            .optional()?
            .is_some()
        {
            return Err(SdkError::OperationConflict);
        }
        let (candidate, packet) = active.prepare(actor, key, action).map_err(map_mls)?;
        let state = candidate.snapshot().map_err(map_mls)?;
        tx.execute(
            "INSERT INTO native_group_outbox(room,epoch,id,packet,candidate) VALUES(?1,?2,?3,?4,?5)",
            params![&room.0[..], epoch, &packet.id()[..], encode(&packet)?, state.as_slice()],
        )?;
        observe(&tx, &active, &packet)?;
        tx.commit()?;
        Ok(packet)
    }

    /// Read the exact versioned packet for retries after reopening the store.
    pub fn outgoing(&self, room: ConversationId, id: Digest) -> Result<Option<OutboundTransition>> {
        row(self.db, room)?.active()?;
        self.db
            .query_row(
                "SELECT packet FROM native_group_outbox WHERE room=?1 AND id=?2",
                params![&room.0[..], &id[..]],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .optional()?
            .map(decode)
            .transpose()
    }

    /// Choose the exact locally prepared candidate. A relay ACK alone is
    /// insufficient evidence for the caller's choice of canonical epoch.
    pub fn confirm_local(
        &mut self,
        room: ConversationId,
        id: Digest,
        actor: TrustedLeaf<'_>,
        action: GroupAction<'_>,
    ) -> Result<ControlOutcome> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let accepted = tx
            .query_row(
                "SELECT 1 FROM native_group_applied WHERE room=?1 AND id=?2",
                params![&room.0[..], &id[..]],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if accepted {
            return Ok(ControlOutcome::Duplicate);
        }
        let active = row(&tx, room)?.active()?;
        if !allows_settings_admission(&tx, active.anchor(), action)? {
            return Err(SdkError::Policy);
        }
        let epoch = active.epoch();
        let Some((packet, candidate)) = tx.query_row(
            "SELECT packet,candidate FROM native_group_outbox WHERE room=?1 AND epoch=?2 AND id=?3",
            params![&room.0[..], epoch_value(epoch)?, &id[..]],
            |row| Ok((row.get::<_,Vec<u8>>(0)?, row.get::<_,Vec<u8>>(1)?)),
        ).optional()? else {
            return Err(SdkError::OperationConflict);
        };
        let packet: OutboundTransition = decode(packet)?;
        if packet.id() != id {
            return Err(SdkError::Storage);
        }
        let candidate = NativeGroup::restore(&Zeroizing::new(candidate)).map_err(map_mls)?;
        active
            .validate_local_candidate(actor, action, &packet, &candidate)
            .map_err(map_mls)?;
        save_active(&tx, &candidate)?;
        remember(&tx, room, epoch, id)?;
        tx.execute(
            "UPDATE native_group_outbox SET candidate=NULL WHERE room=?1 AND epoch=?2",
            params![&room.0[..], epoch_value(epoch)?],
        )?;
        tx.commit()?;
        Ok(ControlOutcome::Applied {
            epoch: candidate.epoch(),
        })
    }

    pub fn finish_outgoing(&mut self, room: ConversationId, id: Digest) -> Result<bool> {
        Ok(self.db.execute(
            "DELETE FROM native_group_outbox WHERE room=?1 AND id=?2 AND candidate IS NULL",
            params![&room.0[..], &id[..]],
        )? == 1)
    }

    pub fn ingest(
        &mut self,
        room: ConversationId,
        actor: TrustedLeaf<'_>,
        action: GroupAction<'_>,
        control: &SignedControl,
    ) -> Result<ControlOutcome> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let saved = row(&tx, room)?;
        let id = digest(&control.bytes);
        let epoch = advertised_commit_epoch(saved.anchor, &control.bytes).map_err(map_mls)?;
        let known = tx
            .query_row(
                "SELECT 1 FROM native_group_applied WHERE room=?1 AND epoch=?2 AND id=?3",
                params![&room.0[..], epoch_value(epoch)?, &id[..]],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if known {
            return Ok(ControlOutcome::Duplicate);
        }
        if saved.conflict {
            return Ok(ControlOutcome::Conflict);
        }
        if epoch < saved.epoch {
            return Ok(ControlOutcome::Stale);
        }
        if epoch > saved.epoch {
            return Ok(ControlOutcome::Future);
        }
        let active = saved.active()?;
        if !allows_settings_admission(&tx, saved.anchor, action)? {
            return Err(SdkError::Policy);
        }
        let outcome = active.apply(actor, action, control).map_err(map_mls)?;
        let competing = tx
            .query_row(
                "SELECT id FROM native_group_outbox WHERE room=?1 AND epoch=?2",
                params![&room.0[..], epoch_value(epoch)?],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .optional()?;
        if let Some(local) = competing {
            if local.as_slice() == id {
                return Err(SdkError::Storage);
            }
            let local = local.try_into().map_err(|_| SdkError::Storage)?;
            fork::freeze(&tx, &active, local, id)?;
            tx.commit()?;
            return Ok(ControlOutcome::Conflict);
        }
        let applied = match outcome {
            AppliedCommit::Active(next) => {
                save_active(&tx, &next)?;
                ControlOutcome::Applied {
                    epoch: next.epoch(),
                }
            }
            AppliedCommit::Removed(removed) => {
                application::retire_epoch(&tx, room, removed.epoch)?;
                tx.execute(
                    "UPDATE native_group_states SET state=NULL,removed=?1,epoch=?2 WHERE room=?3",
                    params![encode(&removed)?, epoch_value(removed.epoch)?, &room.0[..]],
                )?;
                tx.execute(
                    "DELETE FROM native_group_outbox WHERE room=?1",
                    [&room.0[..]],
                )?;
                ControlOutcome::Removed {
                    epoch: removed.epoch,
                }
            }
        };
        remember(&tx, room, epoch, id)?;
        tx.commit()?;
        Ok(applied)
    }

    pub fn ingest_envelope(
        &mut self,
        actor: TrustedLeaf<'_>,
        action: GroupAction<'_>,
        envelope: &CommitEnvelope,
    ) -> Result<ControlOutcome> {
        let control = envelope.routed_control(actor, action).map_err(map_mls)?;
        self.ingest(envelope.anchor.room, actor, action, control)
    }

    /// Validate sibling controls in a single snapshot against one live MLS
    /// state. Freezing before selection avoids retaining the losing secrets.
    pub(crate) fn freeze_competing_controls(
        &mut self,
        room: ConversationId,
        batch: &[RoutedGroupControl<'_>],
    ) -> Result<bool> {
        let Some(first) = batch.first().filter(|_| batch.len() > 1) else {
            return Ok(false);
        };
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let saved = row(&tx, room)?;
        if saved.conflict || saved.removed.is_some() || first.envelope.epoch != saved.epoch {
            return Ok(false);
        }
        let active = saved.active()?;
        let mut previous = None;
        for routed in batch {
            if routed.envelope.anchor != saved.anchor || routed.envelope.epoch != saved.epoch {
                continue;
            }
            if !allows_settings_admission(&tx, saved.anchor, routed.action)? {
                continue;
            }
            let Ok(control) = routed.envelope.routed_control(routed.actor, routed.action) else {
                continue;
            };
            let id = digest(&control.bytes);
            if previous == Some(id) {
                continue;
            }
            match active.apply(routed.actor, routed.action, control) {
                Ok(_) => {}
                Err(NativeMlsError::State) => return Err(SdkError::Storage),
                Err(_) => continue,
            }
            if let Some(other) = previous {
                fork::freeze(&tx, &active, other, id)?;
                tx.commit()?;
                return Ok(true);
            }
            previous = Some(id);
        }
        Ok(false)
    }

    pub fn rejoin(
        &mut self,
        room: ConversationId,
        prepared: PreparedLeaf,
        local: TrustedLeaf<'_>,
        invitation: Invitation<'_>,
    ) -> Result<u64> {
        self.rejoin_observed(room, prepared, local, invitation, |_| Ok(()))
    }

    pub(crate) fn rejoin_observed(
        &mut self,
        room: ConversationId,
        prepared: PreparedLeaf,
        local: TrustedLeaf<'_>,
        invitation: Invitation<'_>,
        after_join: impl FnOnce(&Connection) -> Result<()>,
    ) -> Result<u64> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let removed = row(&tx, room)?.removed.ok_or(SdkError::Policy)?;
        let active = NativeGroup::rejoin(removed, prepared, local, invitation).map_err(map_mls)?;
        if active
            .members()
            .any(|member| member.account != active.anchor().owner)
            && organization_sync_store::is_settings_room(&tx, room)?
        {
            return Err(SdkError::Policy);
        }
        save_active(&tx, &active)?;
        after_join(&tx)?;
        tx.commit()?;
        Ok(active.epoch())
    }
}
