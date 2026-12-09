//! Portable text capture from the admitted native workspace projection.

use std::sync::atomic::{AtomicBool, Ordering};

use iskra_x_core::{
    messages::{ActorId, ConversationId, EventId, MessageRef, ProjectedHistory, Projection},
    native_mls::group::MemberIdentity,
    vault::SnapshotValue,
};

use super::*;
use crate::{
    Clock, Store, account_api::with_selected_vault, accounts::NativeIdentity,
    group_workspace::Workspace,
};

const ROWS_PER_CAPTURE: usize = 16;
const ROWS_PER_SEGMENT: usize = 8; // Eight maximally escaped 16 KiB texts fit a Vault segment.

/// Completion is for one explicitly selected room. An unfinished cursor
/// survives restart and stops portable publication until its scan completes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HistoryCapture {
    pub head: Option<Head>,
    pub stored_records: usize,
    pub complete: bool,
}

/// Local resume state. Its head is provisional until the room scan completes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PendingHistoryCapture {
    pub room: ConversationId,
    pub head: Option<Head>,
    projection: Digest,
    cursor: MessageRef,
}

struct Scan {
    room: ConversationId,
    device: Digest,
    source: Digest,
    last: MessageRef,
    base: Option<Head>,
}

fn member(identity: &NativeIdentity<'_>) -> Result<MemberIdentity> {
    let account = identity
        .ledger
        .state()
        .map_err(|_| SdkError::Policy)?
        .checkpoint
        .account;
    let device = identity
        .device
        .public_key()
        .fingerprint(b"device-id")
        .map_err(|_| SdkError::Policy)?;
    Ok(MemberIdentity { account, device })
}

fn check_cancelled(cancelled: &AtomicBool) -> Result<()> {
    if cancelled.load(Ordering::Acquire) {
        return Err(SdkError::Cancelled.into());
    }
    Ok(())
}

pub(super) fn require_complete(db: &Connection) -> Result<()> {
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM vault_capture_scan)",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        return Err(VaultError::Checkpoint.into());
    }
    Ok(())
}

fn room_is_eligible<C: Clock>(source: &mut Store<C>, room: ConversationId) -> Result<()> {
    let groups = source.native_groups();
    let allowed = groups.db.query_row(
        "SELECT EXISTS(SELECT 1 FROM native_group_workspace_rooms w
         JOIN native_group_states s ON w.room=s.room
         WHERE w.room=?1 AND s.state IS NOT NULL AND s.removed IS NULL AND s.conflict IS NULL
           AND NOT EXISTS(SELECT 1 FROM native_organization_sync settings WHERE settings.room=w.room))",
        [&room.0[..]],
        |row| row.get::<_, bool>(0),
    )?;
    if !allowed {
        return Err(SdkError::Policy.into());
    }
    Ok(())
}

fn read_projection<C: Clock>(
    source: &mut Store<C>,
    room: ConversationId,
    account: Digest,
) -> Result<(Digest, Projection)> {
    let groups = source.native_groups();
    let (owner, bytes) = groups.db.query_row(
        "SELECT account,state FROM native_group_projection WHERE room=?1",
        [&room.0[..]],
        |row| {
            Ok((
                row.get::<_, Digest>(0)?,
                Zeroizing::new(row.get::<_, Vec<u8>>(1)?),
            ))
        },
    )?;
    if owner != account {
        return Err(SdkError::Policy.into());
    }
    let source = digest(&bytes);
    let view =
        Projection::restore(room, ActorId(account), &bytes).map_err(|_| SdkError::Storage)?;
    Ok((source, view))
}

fn scan(db: &Connection) -> Result<Option<Scan>> {
    let row = db.query_row(
        "SELECT room,device,source,last_author,last_event,base_revision,base_hash FROM vault_capture_scan WHERE slot=1",
        [],
        |row| Ok((Scan {
            room: ConversationId(row.get(0)?),
            device: row.get(1)?,
            source: row.get(2)?,
            last: MessageRef { author: ActorId(row.get(3)?), event: EventId(row.get(4)?) },
            base: None,
        }, row.get::<_,Option<i64>>(5)?, row.get::<_,Option<Digest>>(6)?)),
    ).optional()?;
    row.map(|(mut saved, revision, hash)| {
        saved.base = match (revision, hash) {
            (Some(revision), Some(hash)) => Some(Head {
                revision: u64::try_from(revision).map_err(|_| SdkError::Storage)?,
                hash,
            }),
            (None, None) => None,
            _ => return Err(SdkError::Storage.into()),
        };
        Ok(saved)
    })
    .transpose()
}

fn save_scan(db: &Connection, next: Option<&Scan>) -> Result<()> {
    match next {
        None => {
            db.execute("DELETE FROM vault_capture_scan", [])?;
            db.execute("DELETE FROM vault_capture_objects", [])?;
        }
        Some(next) => {
            db.execute(
                "INSERT INTO vault_capture_scan VALUES(1,?1,?2,?3,?4,?5,?6,?7)
                 ON CONFLICT(slot) DO UPDATE SET room=excluded.room,device=excluded.device,source=excluded.source,
                                               last_author=excluded.last_author,last_event=excluded.last_event",
                params![&next.room.0[..], &next.device[..], &next.source[..], &next.last.author.0[..], &next.last.event.0[..],
                    next.base.map(|head| i64::try_from(head.revision)).transpose().map_err(|_| VaultError::Format)?,
                    next.base.as_ref().map(|head| &head.hash[..]),
                ],
            )?;
        }
    }
    Ok(())
}

fn native_record(
    account: Digest,
    room: ConversationId,
    candidate: ProjectedHistory<'_>,
) -> (MessageRef, MessageSnapshot) {
    let (reference, revision, value) = match candidate {
        ProjectedHistory::Text {
            reference,
            logical_time,
            text,
        } => (
            reference,
            logical_time,
            SnapshotValue::Text(text.to_owned()),
        ),
        // Tombstones are terminal in both the projection and Vault. Legacy
        // projections do not retain their event order or original media type.
        ProjectedHistory::Deleted(reference) => (reference, 0, SnapshotValue::Deleted),
    };
    let mut scoped = b"Iskra X Vault native text v1\0".to_vec();
    scoped.extend_from_slice(&account);
    scoped.extend_from_slice(&room.0);
    scoped.extend_from_slice(&reference.author.0);
    scoped.extend_from_slice(&reference.event.0);
    (
        reference,
        MessageSnapshot {
            id: digest(&scoped),
            revision,
            value,
        },
    )
}

fn scope_agrees(store: &VaultStore, member: MemberIdentity, key: &Digest) -> Result<()> {
    if scope(member.account, key) != store.scope {
        return Err(SdkError::Policy.into());
    }
    Ok(())
}

fn require_head(db: &Connection, expected: Option<Head>) -> Result<()> {
    let current = state(db)?;
    if current.map(|(head, _)| head) != expected || current.is_some_and(|(_, complete)| !complete) {
        return Err(VaultError::Checkpoint.into());
    }
    Ok(())
}

fn set_floor(db: &Connection, head: Option<Head>) -> Result<()> {
    match head {
        Some(head) => db.execute(
            "INSERT INTO vault_capture_floor VALUES(1,?1) ON CONFLICT(slot) DO UPDATE SET hash=excluded.hash",
            [&head.hash[..]],
        )?,
        None => db.execute("DELETE FROM vault_capture_floor", [])?,
    };
    Ok(())
}

fn write_version(db: &Connection, item: &MessageSnapshot, hash: Option<Digest>) -> Result<()> {
    db.prepare_cached(
        "INSERT INTO vault_capture_versions VALUES(?1,?2,?3)
         ON CONFLICT(id) DO UPDATE SET revision=excluded.revision,digest=excluded.digest",
    )?
    .execute(params![
        &item.id[..],
        &item.revision.to_be_bytes()[..],
        hash.as_ref().map(|hash| &hash[..])
    ])?;
    Ok(())
}

fn content_hash(item: &MessageSnapshot) -> Result<Option<Digest>> {
    match &item.value {
        SnapshotValue::Text(text) => Ok(Some(digest(text.as_bytes()))),
        SnapshotValue::Deleted => Ok(None),
        SnapshotValue::ViewOnce => Err(SdkError::Policy.into()),
    }
}

fn accept_delta(db: &Connection, item: &MessageSnapshot) -> Result<bool> {
    let hash = content_hash(item)?;
    let previous = db
        .prepare_cached("SELECT revision,digest FROM vault_capture_versions WHERE id=?1")?
        .query_row([&item.id[..]], |row| {
            Ok((row.get::<_, [u8; 8]>(0)?, row.get::<_, Option<Digest>>(1)?))
        })
        .optional()?;
    if let Some((revision, prior)) = previous {
        let revision = u64::from_be_bytes(revision);
        if prior.is_none() {
            return Ok(false);
        }
        if hash.is_some() {
            match item.revision.cmp(&revision) {
                std::cmp::Ordering::Less => return Ok(false),
                std::cmp::Ordering::Equal if hash == prior => return Ok(false),
                // Vault v1 cannot store the authenticated EventId tie-breaker.
                std::cmp::Ordering::Equal => return Err(VaultError::Conflict.into()),
                std::cmp::Ordering::Greater => {}
            }
        }
    }
    write_version(db, item, hash)?;
    Ok(true)
}

impl VaultStore {
    pub fn pending_history_capture(&self) -> Result<Option<PendingHistoryCapture>> {
        let tx = self.db.unchecked_transaction()?;
        let pending = scan(&tx)?;
        let head = state(&tx)?.map(|(head, _)| head);
        tx.commit()?;
        Ok(pending.map(|scan| PendingHistoryCapture {
            room: scan.room,
            head,
            projection: scan.source,
            cursor: scan.last,
        }))
    }

    /// Cancel the exact incomplete scan, including when its room is no longer
    /// available. The previously publishable head and its objects are kept.
    pub fn discard_pending_history(
        &mut self,
        account: u64,
        expected: PendingHistoryCapture,
    ) -> Result<Option<Head>> {
        let current = with_selected_vault(account, |identity, key| {
            let current = member(&identity)?;
            scope_agrees(self, current, key)?;
            Ok::<_, VaultStoreError>(current)
        })
        .map_err(|_| SdkError::Policy)??;
        let pending = scan(&self.db)?.ok_or(VaultError::Checkpoint)?;
        if pending.room != expected.room || pending.device != current.device {
            return Err(SdkError::Policy.into());
        }
        if pending.source != expected.projection || pending.last != expected.cursor {
            return Err(VaultError::Checkpoint.into());
        }
        self.reset_unpublished_scan(account, current, expected.head, pending.base)?;
        Ok(pending.base)
    }

    /// Open the journal with the currently selected account's Vault key.
    /// The caller supplies only the private database location and local key.
    pub fn open_selected(account: u64, path: &Path, storage_key: &Digest) -> Result<Self> {
        with_selected_vault(account, |identity, key| {
            Self::open(path, storage_key, member(&identity)?.account, *key)
        })
        .map_err(|_| SdkError::Policy)?
    }

    /// Capture one local page of one native workspace chat. The read-only
    /// projection is decoded outside the account lock. Reauthorization
    /// protects the bounded, local append transaction from account changes.
    pub fn capture_selected_room<C: Clock>(
        &mut self,
        account: u64,
        source: &mut Store<C>,
        room: ConversationId,
        expected: Option<Head>,
        cancelled: &AtomicBool,
    ) -> Result<HistoryCapture> {
        check_cancelled(cancelled)?;
        let current = with_selected_vault(account, |identity, key| {
            let current = member(&identity)?;
            scope_agrees(self, current, key)?;
            Workspace::open(source.native_groups(), identity, false)?;
            room_is_eligible(source, room)?;
            Ok::<_, VaultStoreError>(current)
        })
        .map_err(|_| SdkError::Policy)??;
        require_head(&self.db, expected)?;
        let (source_digest, projection) = read_projection(source, room, current.account)?;
        check_cancelled(cancelled)?;
        let mut previous = scan(&self.db)?;
        if previous
            .as_ref()
            .is_some_and(|scan| scan.room != room || scan.device != current.device)
        {
            return Err(SdkError::Policy.into());
        }
        let mut until = expected;
        if previous
            .as_ref()
            .is_some_and(|scan| scan.source != source_digest)
        {
            let stale = previous.take().ok_or(SdkError::Storage)?;
            self.reset_unpublished_scan(account, current, expected, stale.base)?;
            until = stale.base;
        }
        self.rebuild_versions_if_needed(until)?;
        let after = previous.as_ref().map(|scan| scan.last);
        let base = previous.map_or(until, |scan| scan.base);
        let mut ordered = projection.text_history(after);
        let records: Vec<_> = ordered
            .by_ref()
            .take(ROWS_PER_CAPTURE)
            .map(|entry| native_record(current.account, room, entry))
            .collect();
        let next = if ordered.next().is_some() {
            Some(Scan {
                room,
                device: current.device,
                source: source_digest,
                last: records.last().ok_or(SdkError::Storage)?.0,
                base,
            })
        } else {
            None
        };
        let items = records.into_iter().map(|(_, record)| record);
        check_cancelled(cancelled)?;
        with_selected_vault(account, |identity, key| {
            check_cancelled(cancelled)?;
            let refreshed = member(&identity)?;
            if refreshed != current {
                return Err(SdkError::Policy.into());
            }
            scope_agrees(self, refreshed, key)?;
            self.commit_capture(until, items, next.as_ref(), cancelled)
        })
        .map_err(|_| SdkError::Policy)?
    }

    fn commit_capture(
        &mut self,
        expected: Option<Head>,
        items: impl Iterator<Item = MessageSnapshot>,
        next: Option<&Scan>,
        cancelled: &AtomicBool,
    ) -> Result<HistoryCapture> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_head(&tx, expected)?;
        let mut delta = Vec::new();
        for item in items {
            if accept_delta(&tx, &item)? {
                delta.push(item);
            }
        }
        let stored_records = delta.len();
        let head = if delta.is_empty() {
            expected
        } else {
            let mut rows = delta.into_iter();
            let batches = std::iter::from_fn(|| {
                let batch: Vec<_> = rows.by_ref().take(ROWS_PER_SEGMENT).collect();
                (!batch.is_empty()).then_some(batch)
            });
            let head = self.vault.append_to(expected, batches, |hash, bytes| {
                write_object(&tx, &hash, &bytes)?;
                tx.execute("INSERT INTO vault_outbox(hash) VALUES(?1)", [&hash[..]])?;
                if next.is_some() {
                    tx.execute("INSERT INTO vault_capture_objects VALUES(?1)", [&hash[..]])?;
                }
                Ok::<_, VaultStoreError>(())
            })?;
            set_head(&tx, head, true)?;
            set_floor(&tx, Some(head))?;
            Some(head)
        };
        save_scan(&tx, next)?;
        check_cancelled(cancelled)?;
        tx.commit()?;
        Ok(HistoryCapture {
            head,
            stored_records,
            complete: next.is_none(),
        })
    }

    fn reset_unpublished_scan(
        &mut self,
        account: u64,
        current: MemberIdentity,
        expected: Option<Head>,
        base: Option<Head>,
    ) -> Result<()> {
        let store_scope = self.scope;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_head(&tx, expected)?;
        // Portable export, generic mutation and replication refuse an active
        // scan. Only objects made during that unpublished scan are discarded.
        tx.execute(
            "DELETE FROM vault_outbox WHERE hash IN (SELECT hash FROM vault_capture_objects)",
            [],
        )?;
        tx.execute(
            "DELETE FROM vault_objects WHERE hash IN (SELECT hash FROM vault_capture_objects)",
            [],
        )?;
        save_scan(&tx, None)?;
        match base {
            Some(head) => set_head(&tx, head, true)?,
            None => {
                tx.execute("DELETE FROM vault_head", [])?;
            }
        }
        tx.execute("DELETE FROM vault_capture_versions", [])?;
        set_floor(&tx, None)?;
        with_selected_vault(account, |identity, key| {
            let refreshed = member(&identity)?;
            if refreshed != current || scope(refreshed.account, key) != store_scope {
                return Err(SdkError::Policy.into());
            }
            tx.commit()?;
            Ok(())
        })
        .map_err(|_| SdkError::Policy)?
    }

    fn rebuild_versions_if_needed(&mut self, expected: Option<Head>) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_head(&tx, expected)?;
        let indexed = tx
            .query_row(
                "SELECT hash FROM vault_capture_floor WHERE slot=1",
                [],
                |row| row.get::<_, Digest>(0),
            )
            .optional()?;
        if expected.map(|head| head.hash) == indexed {
            return Ok(());
        }
        require_complete(&tx)?;
        tx.execute("DELETE FROM vault_capture_versions", [])?;
        if let Some(head) = expected {
            let mirror = Mirrors {
                db: &tx,
                remote: &[],
                error: OnceCell::new(),
            };
            let archive = self.vault.restore_extending(head, head, None, &[&mirror]);
            if let Some(error) = mirror.error.into_inner() {
                return Err(error);
            }
            let archive = archive?;
            if !archive.missing.is_empty() {
                return Err(VaultError::Checkpoint.into());
            }
            for item in archive.records() {
                write_version(&tx, item, content_hash(item)?)?;
            }
        }
        set_floor(&tx, expected)?;
        tx.commit()?;
        Ok(())
    }
}
