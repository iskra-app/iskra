//! Freeze closes the source and discards its MLS secrets. Recovery creates a
//! separate group only after the owner authorizes that exact frozen evidence.

use iskra_x_core::{
    accounts::{
        Digest, HybridSecret,
        native_fork::{ForkEvidence, RecoveredGroup, RecoveryProof},
        registry::{Checkpoint, Ledger},
    },
    messages::ConversationId,
    native_mls::group::{NativeGroup, OutboundTransition},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::SdkError;

use super::{
    GroupStore, Result, Row, application, decode, encode, epoch_value, install_group, map_mls, row,
};

pub fn migrate_forks(db: &Connection) -> Result<()> {
    db.execute_batch(include_str!("native_group_forks.sql"))?;
    let legacy = {
        let mut select = db.prepare(
            "SELECT room,conflict FROM native_group_states
             WHERE conflict IS NOT NULL AND length(state)>0",
        )?;
        select
            .query_map([], |row| {
                Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (room, incoming) in legacy {
        let room = ConversationId(room.try_into().map_err(|_| SdkError::Storage)?);
        let incoming: Digest = incoming.try_into().map_err(|_| SdkError::Storage)?;
        let original = row(db, room)?;
        // The v8 conflict marker was written only after authenticating the
        // remote commit at this epoch. The local staged packet is the other
        // source. Incomplete evidence leaves a read-only archive.
        if let Some(evidence) = legacy_evidence(db, &original, incoming)? {
            record(db, evidence)?;
        }
        erase_source(db, room, original.epoch, incoming)?;
    }
    Ok(())
}

#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn drop_forks_for_migration_test(db: &Connection) -> Result<()> {
    db.execute("DROP TABLE IF EXISTS native_group_forks", [])?;
    Ok(())
}

fn legacy_evidence(
    db: &Connection,
    original: &Row,
    incoming: Digest,
) -> Result<Option<ForkEvidence>> {
    let Some(state) = original.state.as_ref() else {
        return Ok(None);
    };
    let Ok(group) = NativeGroup::restore(state.as_slice()) else {
        return Ok(None);
    };
    if group.anchor() != original.anchor || group.epoch() != original.epoch {
        return Ok(None);
    }
    let local = db
        .query_row(
            "SELECT id,packet FROM native_group_outbox
             WHERE room=?1 AND epoch=?2 AND candidate IS NOT NULL",
            params![&original.anchor.room.0[..], epoch_value(original.epoch)?],
            |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?)),
        )
        .optional()?;
    let Some((id, local)) = local else {
        return Ok(None);
    };
    let Ok(local) = decode::<OutboundTransition>(local) else {
        return Ok(None);
    };
    if local.id().as_slice() != id
        || local.commit_envelope().anchor != original.anchor
        || local.source_epoch != original.epoch
        || local.id() == incoming
    {
        return Ok(None);
    }
    group
        .fork_evidence([local.id(), incoming])
        .map(Some)
        .map_err(map_mls)
}

pub(super) fn freeze(
    db: &Connection,
    group: &NativeGroup,
    local: Digest,
    incoming: Digest,
) -> Result<()> {
    let evidence = group.fork_evidence([local, incoming]).map_err(map_mls)?;
    record(db, evidence)?;
    erase_source(db, evidence.source().room, evidence.epoch(), incoming)
}

fn record(db: &Connection, evidence: ForkEvidence) -> Result<()> {
    db.execute(
        "INSERT INTO native_group_forks(room,evidence) VALUES (?1,?2)",
        params![&evidence.source().room.0[..], encode(&evidence)?],
    )?;
    Ok(())
}

fn erase_source(db: &Connection, room: ConversationId, epoch: u64, incoming: Digest) -> Result<()> {
    db.pragma_update(None, "secure_delete", "ON")?;
    let through = epoch.checked_add(1).ok_or(SdkError::Storage)?;
    application::retire_epoch(db, room, through)?;
    // Keep an empty, nonsecret tombstone for the v8 state constraint. No
    // frozen code can restore it as an MLS group.
    db.execute(
        "UPDATE native_group_states SET state=zeroblob(0),conflict=?1 WHERE room=?2",
        params![&incoming[..], &room.0[..]],
    )?;
    db.execute(
        "DELETE FROM native_group_outbox WHERE room=?1",
        [&room.0[..]],
    )?;
    db.execute(
        "DELETE FROM native_group_app_outbox WHERE room=?1",
        [&room.0[..]],
    )?;
    Ok(())
}

fn evidence(db: &Connection, room: ConversationId) -> Result<Option<ForkEvidence>> {
    let frozen = db
        .query_row(
            "SELECT f.evidence,s.owner,s.epoch,s.conflict FROM native_group_forks f
             JOIN native_group_states s ON s.room=f.room WHERE f.room=?1",
            [&room.0[..]],
            |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Vec<u8>>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((encoded, owner, epoch, incoming)) = frozen else {
        return Ok(None);
    };
    let evidence: ForkEvidence = decode(encoded)?;
    if evidence.source().room != room
        || evidence.source().owner.as_slice() != owner
        || epoch_value(evidence.epoch())? != epoch
        || !evidence
            .contenders()
            .iter()
            .any(|contender| contender.as_slice() == incoming)
    {
        return Err(SdkError::Storage);
    }
    Ok(Some(evidence))
}

fn replacement_proof(db: &Connection, room: ConversationId) -> Result<Option<RecoveryProof>> {
    let proof = db
        .query_row(
            "SELECT replacement, proof FROM native_group_forks
             WHERE room=?1 AND proof IS NOT NULL",
            [&room.0[..]],
            |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?)),
        )
        .optional()?;
    let Some((replacement, proof)) = proof else {
        return Ok(None);
    };
    let proof: RecoveryProof = decode(proof)?;
    if proof.replacement().room.0.as_slice() != replacement
        || evidence(db, room)? != Some(proof.fork())
    {
        return Err(SdkError::Storage);
    }
    Ok(Some(proof))
}

impl GroupStore<'_> {
    pub fn fork_evidence(&self, room: ConversationId) -> Result<Option<ForkEvidence>> {
        evidence(self.db, room)
    }

    pub fn fork_recovery(&self, room: ConversationId) -> Result<Option<RecoveryProof>> {
        replacement_proof(self.db, room)
    }

    /// Create a new empty native group with a fresh owner-device MLS leaf.
    /// A retry of the same authorization returns the same saved proof.
    pub fn recover_frozen(
        &mut self,
        expected: ForkEvidence,
        owner_checkpoint: Checkpoint,
        ledger: &Ledger,
        device: &HybridSecret,
    ) -> Result<RecoveryProof> {
        let room = expected.source().room;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // The current recovery proof constructs a general group. Keep a
        // frozen direct conversation read-only until replacement binds its peer.
        if super::direct::peer(&tx, room)?.is_some() {
            return Err(SdkError::Policy);
        }
        if evidence(&tx, room)? != Some(expected) {
            return Err(SdkError::Policy);
        }
        let local = tx.query_row(
            "SELECT account FROM native_group_projection WHERE room=?1",
            [&room.0[..]],
            |row| row.get::<_, Vec<u8>>(0),
        )?;
        if local.as_slice() != expected.source().owner {
            return Err(SdkError::Policy);
        }
        if let Some(proof) = replacement_proof(&tx, room)? {
            proof
                .authorize_retry(expected, owner_checkpoint, ledger, device)
                .map_err(map_mls)?;
            return Ok(proof);
        }
        let RecoveredGroup { group, proof } =
            RecoveryProof::prepare(expected, owner_checkpoint, ledger, device).map_err(map_mls)?;
        let replacement = install_group(&tx, &group)?;
        let updated = tx.execute(
            "UPDATE native_group_forks SET replacement=?1,proof=?2
             WHERE room=?3 AND proof IS NULL",
            params![&replacement.room.0[..], encode(&proof)?, &room.0[..]],
        )?;
        if updated != 1 {
            return Err(SdkError::OperationConflict);
        }
        tx.commit()?;
        Ok(proof)
    }
}
