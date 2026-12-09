use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use iskra_x_core::{Admission, Endpoint, Profile, messages::ConversationId};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use zeroize::Zeroizing;

use crate::{Envelope, RelayFailure, Transport};

const VERSION: u32 = 19;
const MAX_TEXT: usize = 16_384;
const MAX_ATTEMPTS: u32 = 5;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum SdkError {
    #[error("could not open protected storage")]
    Storage,
    #[error("storage belongs to a newer version")]
    StorageVersion,
    #[error("another writer has opened this storage")]
    Busy,
    #[error("group or account policy refused the operation")]
    Policy,
    #[error("the room was not found")]
    UnknownRoom,
    #[error("invalid request")]
    InvalidRequest,
    #[error("the operation ID has already been used")]
    OperationConflict,
    #[error("message cryptography failed")]
    Mls,
    #[error("operation cancelled")]
    Cancelled,
}

impl From<rusqlite::Error> for SdkError {
    fn from(error: rusqlite::Error) -> Self {
        use rusqlite::ErrorCode::{DatabaseBusy, DatabaseLocked};
        match error.sqlite_error_code() {
            Some(DatabaseBusy | DatabaseLocked) => Self::Busy,
            _ => Self::Storage,
        }
    }
}

pub trait Clock {
    fn millis(&self) -> i64;
}
pub struct SystemClock;
impl Clock for SystemClock {
    fn millis(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|value| i64::try_from(value.as_millis()).ok())
            .unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    Incoming,
    Queued,
    Sent,
    Failed,
}
impl Delivery {
    fn from_db(value: i64) -> rusqlite::Result<Self> {
        match value {
            0 => Ok(Self::Incoming),
            1 => Ok(Self::Queued),
            2 => Ok(Self::Sent),
            3 => Ok(Self::Failed),
            _ => Err(rusqlite::Error::InvalidQuery),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Message {
    pub id: String,
    pub text: String,
    pub timestamp_ms: i64,
    pub delivery: Delivery,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Room {
    pub id: String,
    pub name: String,
    pub profile: Profile,
    pub last_message: Option<Message>,
}

pub struct Store<C> {
    db: Connection,
    clock: C,
}

impl<C: Clock> Store<C> {
    pub fn open(path: &Path, key: &[u8; 32], clock: C) -> Result<Self, SdkError> {
        let mut db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_millis(150))?;
        apply_key(&db, key)?;
        db.execute_batch("PRAGMA locking_mode=EXCLUSIVE; PRAGMA temp_store=MEMORY; PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL; PRAGMA secure_delete=ON;")?;
        // Exclusive locking lasts until the connection closes. BEGIN also forces the key check.
        let migration = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version =
            migration.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))?;
        match version {
            VERSION | 12..=18 => {}
            0..=11 => {
                if version == 0 {
                    migration.execute_batch(include_str!("schema.sql"))?;
                }
                if version < 2 {
                    migration.execute_batch(include_str!("native_schema.sql"))?;
                }
                if version < 3 {
                    native::migrate_search(&migration)?;
                }
                if version < 4 {
                    room_preferences::migrate(&migration)?;
                }
                if version < 5 {
                    organization::migrate(&migration)?;
                    contacts::migrate(&migration)?;
                }
                if version < 6 {
                    native_groups::migrate(&migration)?;
                    native_delivery::migrate(&migration)?;
                }
                if version < 7 {
                    native_contacts::migrate(&migration)?;
                }
                if version < 8 {
                    crate::group_workspace::migrate_workspace(&migration)?;
                }
                if version < 9 {
                    native_groups::migrate_forks(&migration)?;
                }
                if version < 10 {
                    native_groups::organization_sync_store::migrate(&migration)?;
                }
                if version < 11 {
                    native_groups::organization_sync_store::migrate_transport(&migration)?;
                } else {
                    crate::group_workspace::network::widen_v11_routes(&migration)?;
                }
                crate::group_workspace::network::migrate(&migration)?;
                crate::group_workspace::migrate_control(&migration)?;
                native_groups::migrate_regular_group_carriers(&migration)?;
                native_delivery::migrate_regular_mail(&migration)?;
                native_delivery::migrate_regular_control_and_settings(&migration)?;
            }
            _ => return Err(SdkError::StorageVersion),
        }
        if version < 13 {
            native_groups::migrate_direct(&migration)?;
        }
        if version < 14 {
            native_groups::migrate_attachments(&migration)?;
        }
        if version < 15 {
            native_groups::migrate_retry(&migration)?;
        }
        if version < 16 {
            native_groups::migrate_search(&migration)?;
        }
        if version < 17 {
            crate::group_workspace::migrate_settings_bootstrap(&migration)?;
        }
        if version < 18 {
            crate::group_workspace::network::migrate_group_transport(&migration)?;
        }
        if version < 19 {
            crate::group_workspace::network::migrate_default_relays(&migration)?;
        }
        if version < VERSION {
            migration.pragma_update(None, "user_version", VERSION)?;
        }
        migration.commit()?;
        Ok(Self { db, clock })
    }

    pub fn native_preferences(&self, room: ConversationId) -> Result<RoomPreferences, SdkError> {
        room_preferences::load(&self.db, room)
    }

    pub fn native_groups(&mut self) -> native_groups::GroupStore<'_> {
        native_groups::GroupStore::new(&mut self.db)
    }

    pub fn update_native_preferences(
        &mut self,
        room: ConversationId,
        revision: u32,
        change: NativePreferencesChange<'_>,
    ) -> Result<RoomPreferences, SdkError> {
        room_preferences::update(&mut self.db, room, revision, change)
    }

    pub fn native_pinned_rooms(&self) -> Result<Vec<ConversationId>, SdkError> {
        room_preferences::pinned(&self.db)
    }

    pub fn reorder_native_pins(
        &mut self,
        previous: &[ConversationId],
        next: &[ConversationId],
    ) -> Result<(), SdkError> {
        room_preferences::reorder(&mut self.db, previous, next)
    }

    pub fn open_fixture_room(
        &mut self,
        room: &str,
        name: &str,
        profile: Profile,
    ) -> Result<(), SdkError> {
        valid_identifier(room)?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some((existing, _)) = room_policy_optional(&tx, room)? {
            if existing != profile {
                return Err(SdkError::Policy);
            }
            return Ok(());
        }
        let admission = Admission::fixture(profile);
        let policy = serde_json::to_string(&admission).map_err(|_| SdkError::Policy)?;
        let (local, peer) = Endpoint::fixture_pair(profile).map_err(|_| SdkError::Mls)?;
        let local = local.snapshot().map_err(|_| SdkError::Mls)?;
        let peer = peer.snapshot().map_err(|_| SdkError::Mls)?;
        tx.execute("INSERT INTO rooms(id, name, policy, minimum, local, fixture_peer) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![room, name, policy, admission.policy_version, local.as_slice(), peer.as_slice()])?;
        tx.commit()?;
        Ok(())
    }

    pub fn stage(
        &mut self,
        room: &str,
        operation: &str,
        text: &str,
        offered: &Admission,
    ) -> Result<(), SdkError> {
        valid_identifier(operation)?;
        if operation.len() > 56
            || operation.starts_with("remote-")
            || operation.starts_with("reply-")
        {
            return Err(SdkError::InvalidRequest);
        }
        if text.trim().is_empty() || text.len() > MAX_TEXT {
            return Err(SdkError::InvalidRequest);
        }
        let now = self.clock.millis();
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let profile = check_policy(&tx, room, offered)?;
        let existing = tx
            .query_row(
                "SELECT room, text, delivery FROM messages WHERE id=?1",
                [operation],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()?;
        if let Some((existing_room, existing_text, delivery)) = existing {
            return if existing_room == room && existing_text == text && delivery != 0 {
                Ok(())
            } else {
                Err(SdkError::OperationConflict)
            };
        }
        let mut endpoint = endpoint(&tx, room, profile, false)?;
        let ciphertext = endpoint.send(text.as_bytes()).map_err(|_| SdkError::Mls)?;
        let state = endpoint.snapshot().map_err(|_| SdkError::Mls)?;
        tx.execute(
            "UPDATE rooms SET local=?2 WHERE id=?1",
            params![room, state.as_slice()],
        )?;
        tx.execute("INSERT INTO messages(room, id, text, timestamp_ms, delivery) VALUES(?1, ?2, ?3, ?4, 1)", params![room, operation, text, now])?;
        tx.execute(
            "INSERT INTO outbox(operation, ciphertext, attempts, due_ms) VALUES(?1, ?2, 0, ?3)",
            params![operation, ciphertext, now],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Use the same ID and ciphertext after retry or restart. Relay ACK changes only delivery state.
    pub fn flush(
        &mut self,
        relay: &mut impl Transport,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<usize, SdkError> {
        let now = self.clock.millis();
        let pending = {
            let mut query = self.db.prepare("SELECT m.room, m.id, o.ciphertext, o.attempts FROM outbox o JOIN messages m ON m.id=o.operation WHERE o.due_ms<=?1 AND m.delivery=1 ORDER BY m.seq LIMIT 32")?;
            query
                .query_map([now], |row| {
                    Ok((
                        Envelope {
                            room: row.get(0)?,
                            operation: row.get(1)?,
                            ciphertext: row.get(2)?,
                        },
                        row.get::<_, u32>(3)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?
        };
        // A queue can survive an app upgrade. Check the persisted policy before handing
        // any of this batch to a transport, even if it passed when it was queued.
        for (envelope, _) in &pending {
            room_policy_optional(&self.db, &envelope.room)?.ok_or(SdkError::UnknownRoom)?;
        }
        let mut count = 0;
        for (envelope, attempts) in pending {
            if cancelled() {
                return Err(SdkError::Cancelled);
            }
            let result = relay.publish(&envelope, cancelled);
            let tx = self
                .db
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            match result {
                Ok(()) => {
                    tx.execute(
                        "UPDATE messages SET delivery=2 WHERE id=?1 AND delivery=1",
                        [&envelope.operation],
                    )?;
                    tx.execute("INSERT INTO fixture_accepted(operation, room, ciphertext) VALUES (?1, ?2, ?3)", params![envelope.operation, envelope.room, envelope.ciphertext])?;
                    tx.execute(
                        "DELETE FROM outbox WHERE operation=?1",
                        [&envelope.operation],
                    )?;
                    count += 1;
                }
                Err(RelayFailure::Cancelled) => return Err(SdkError::Cancelled),
                Err(error) => {
                    let attempts = attempts + 1;
                    if error == RelayFailure::Rejected || attempts >= MAX_ATTEMPTS {
                        tx.execute(
                            "UPDATE messages SET delivery=3 WHERE id=?1 AND delivery=1",
                            [&envelope.operation],
                        )?;
                    }
                    let delay = 250_i64 << attempts;
                    tx.execute(
                        "UPDATE outbox SET attempts=?2, due_ms=?3 WHERE operation=?1",
                        params![envelope.operation, attempts, now.saturating_add(delay)],
                    )?;
                }
            }
            tx.commit()?;
        }
        Ok(count)
    }

    pub fn retry(&mut self, operation: &str) -> Result<(), SdkError> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if tx.execute(
            "UPDATE messages SET delivery=1 WHERE id=?1 AND delivery=3",
            [operation],
        )? != 1
        {
            return Err(SdkError::InvalidRequest);
        }
        tx.execute(
            "UPDATE outbox SET attempts=0, due_ms=?2 WHERE operation=?1",
            params![operation, self.clock.millis()],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// An admitted MLS event advances the ratchet, dedup cursor and projection atomically.
    pub fn receive(&mut self, envelope: &Envelope, offered: &Admission) -> Result<bool, SdkError> {
        valid_identifier(&envelope.operation)?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let profile = check_policy(&tx, &envelope.room, offered)?;
        let seen = tx
            .query_row(
                "SELECT ciphertext FROM inbox WHERE room=?1 AND operation=?2",
                params![envelope.room, envelope.operation],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .optional()?;
        if let Some(previous) = seen {
            return if previous == envelope.ciphertext {
                Ok(false)
            } else {
                Err(SdkError::OperationConflict)
            };
        }
        let mut local = endpoint(&tx, &envelope.room, profile, false)?;
        let plaintext = Zeroizing::new(
            local
                .receive(&envelope.ciphertext)
                .map_err(|_| SdkError::Mls)?,
        );
        let text = std::str::from_utf8(&plaintext).map_err(|_| SdkError::InvalidRequest)?;
        if text.len() > MAX_TEXT || text.trim().is_empty() {
            return Err(SdkError::InvalidRequest);
        }
        let state = local.snapshot().map_err(|_| SdkError::Mls)?;
        tx.execute(
            "UPDATE rooms SET local=?2 WHERE id=?1",
            params![envelope.room, state.as_slice()],
        )?;
        tx.execute(
            "INSERT INTO inbox(room, operation, ciphertext) VALUES (?1, ?2, ?3)",
            params![envelope.room, envelope.operation, envelope.ciphertext],
        )?;
        tx.execute("INSERT INTO messages(room, id, text, timestamp_ms, delivery) VALUES(?1, ?2, ?3, ?4, 0)", params![envelope.room, format!("remote-{}", envelope.operation), text, self.clock.millis()])?;
        tx.commit()?;
        Ok(true)
    }

    pub(crate) fn fixture_reply(
        &mut self,
        incoming: &Envelope,
        admission: &Admission,
    ) -> Result<Option<Envelope>, SdkError> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let profile = check_policy(&tx, &incoming.room, admission)?;
        let operation = format!("reply-{}", incoming.operation);
        let already = tx
            .query_row(
                "SELECT ciphertext FROM fixture_replies WHERE operation=?1",
                [&operation],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .optional()?;
        let ciphertext = if let Some(ciphertext) = already {
            ciphertext
        } else {
            let mut peer = endpoint(&tx, &incoming.room, profile, true)?;
            let message = Zeroizing::new(
                peer.receive(&incoming.ciphertext)
                    .map_err(|_| SdkError::Mls)?,
            );
            let ciphertext = peer.send(&message).map_err(|_| SdkError::Mls)?;
            let state = peer.snapshot().map_err(|_| SdkError::Mls)?;
            tx.execute(
                "UPDATE rooms SET fixture_peer=?2 WHERE id=?1",
                params![incoming.room, state.as_slice()],
            )?;
            tx.execute(
                "INSERT INTO fixture_replies(operation, ciphertext) VALUES(?1, ?2)",
                params![operation, ciphertext],
            )?;
            ciphertext
        };
        tx.commit()?;
        Ok(Some(Envelope {
            room: incoming.room.clone(),
            operation,
            ciphertext,
        }))
    }

    pub(crate) fn accepted_fixture_packets(&self) -> Result<Vec<Envelope>, SdkError> {
        let mut query = self.db.prepare("SELECT a.room, a.operation, a.ciphertext FROM fixture_accepted a JOIN messages m ON m.id=a.operation ORDER BY m.seq LIMIT 32")?;
        let packets = query
            .query_map([], |row| {
                Ok(Envelope {
                    room: row.get(0)?,
                    operation: row.get(1)?,
                    ciphertext: row.get(2)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(packets)
    }

    pub(crate) fn finish_fixture_packet(&self, operation: &str) -> Result<(), SdkError> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM fixture_accepted WHERE operation=?1",
            [operation],
        )?;
        tx.execute(
            "DELETE FROM fixture_replies WHERE operation=?1",
            [format!("reply-{operation}")],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn rooms(&self) -> Result<Vec<Room>, SdkError> {
        let mut query = self.db.prepare("SELECT r.id, r.name, r.policy, m.id, m.text, m.timestamp_ms, m.delivery FROM rooms r LEFT JOIN messages m ON m.seq=(SELECT max(seq) FROM messages WHERE room=r.id) ORDER BY m.seq DESC, r.id")?;
        let rooms = query
            .query_map([], |row| {
                let policy: String = row.get(2)?;
                let admission: Admission =
                    serde_json::from_str(&policy).map_err(|_| rusqlite::Error::InvalidQuery)?;
                let last_message = if let Some(id) = row.get::<_, Option<String>>(3)? {
                    Some(Message {
                        id,
                        text: row.get(4)?,
                        timestamp_ms: row.get(5)?,
                        delivery: Delivery::from_db(row.get(6)?)?,
                    })
                } else {
                    None
                };
                Ok(Room {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    profile: admission.profile,
                    last_message,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(rooms)
    }

    pub fn messages(&self, room: &str) -> Result<Vec<Message>, SdkError> {
        let mut query = self.db.prepare("SELECT id, text, timestamp_ms, delivery FROM (SELECT * FROM messages WHERE room=?1 ORDER BY seq DESC LIMIT 100) ORDER BY seq")?;
        let messages = query
            .query_map([room], |row| {
                Ok(Message {
                    id: row.get(0)?,
                    text: row.get(1)?,
                    timestamp_ms: row.get(2)?,
                    delivery: Delivery::from_db(row.get(3)?)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(messages)
    }
}

#[path = "contacts.rs"]
pub(crate) mod contacts;
#[path = "native_contacts.rs"]
pub mod native_contacts;
#[path = "native_delivery.rs"]
pub mod native_delivery;
#[path = "native_groups.rs"]
pub mod native_groups;

#[cfg(test)]
pub(crate) fn remove_organization_and_group_tables_for_migration(
    db: &Connection,
) -> Result<(), SdkError> {
    crate::group_workspace::network::drop_schema(db)?;
    crate::group_workspace::drop_settings_bootstrap_for_migration_test(db)?;
    crate::group_workspace::drop_control_for_migration_test(db)?;
    native_groups::organization_sync_store::drop_transport_for_migration_test(db)?;
    native_groups::organization_sync_store::drop_schema(db)?;
    native_groups::drop_forks_for_migration_test(db)?;
    crate::group_workspace::drop_workspace_for_migration_test(db)?;
    db.execute_batch("DROP TABLE native_group_search; DROP TABLE native_group_search_rows; DROP TABLE native_group_retries;
        DROP TABLE native_group_attachments; DROP TABLE native_direct_receipts; DROP TABLE native_direct_workspace;
        DROP TABLE native_contact_pins; DROP TABLE native_mail_outbox; DROP TABLE native_group_app_outbox;
        DROP TABLE native_group_app_seen; DROP TABLE native_group_projection;
        DROP TABLE native_group_outbox; DROP TABLE native_group_applied; DROP TABLE native_group_states;")?;
    organization::drop_schema(db)?;
    contacts::drop_schema(db)
}
#[path = "native_store.rs"]
pub mod native;
#[path = "organization.rs"]
pub(crate) mod organization;
#[path = "room_preferences.rs"]
mod room_preferences;
pub use room_preferences::{Change as NativePreferencesChange, RoomPreferences};

pub(crate) fn apply_key(db: &Connection, key: &[u8; 32]) -> Result<(), SdkError> {
    let key = Zeroizing::new(hex::encode(key));
    let pragma = Zeroizing::new(format!("PRAGMA key = \"x'{key}'\";", key = key.as_str()));
    db.execute_batch(&pragma)?;
    let cipher: String = db.query_row("PRAGMA cipher_version", [], |row| row.get(0))?;
    if cipher.is_empty() {
        return Err(SdkError::Storage);
    }
    Ok(())
}

fn valid_identifier(id: &str) -> Result<(), SdkError> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return Err(SdkError::InvalidRequest);
    }
    Ok(())
}

fn room_policy_optional(db: &Connection, room: &str) -> Result<Option<(Profile, u32)>, SdkError> {
    let row = db
        .query_row(
            "SELECT policy, minimum FROM rooms WHERE id=?1",
            [room],
            |row| Ok((row.get::<_, String>(0)?, row.get(1)?)),
        )
        .optional()?;
    row.map(|(policy, minimum)| {
        let policy: Admission = serde_json::from_str(&policy).map_err(|_| SdkError::Policy)?;
        policy
            .check(policy.profile, minimum)
            .map_err(|_| SdkError::Policy)?;
        Ok((policy.profile, minimum))
    })
    .transpose()
}

fn check_policy(
    tx: &Transaction<'_>,
    room: &str,
    offered: &Admission,
) -> Result<Profile, SdkError> {
    let (profile, minimum) = room_policy_optional(tx, room)?.ok_or(SdkError::UnknownRoom)?;
    offered
        .check(profile, minimum)
        .map_err(|_| SdkError::Policy)?;
    Ok(profile)
}

fn endpoint(
    tx: &Transaction<'_>,
    room: &str,
    profile: Profile,
    peer: bool,
) -> Result<Endpoint, SdkError> {
    let query = if peer {
        "SELECT fixture_peer FROM rooms WHERE id=?1"
    } else {
        "SELECT local FROM rooms WHERE id=?1"
    };
    let state: Zeroizing<Vec<u8>> = Zeroizing::new(tx.query_row(query, [room], |row| row.get(0))?);
    Endpoint::restore(&state, profile).map_err(|_| SdkError::Mls)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Route, Routes, TestRelay};
    use std::{cell::Cell, rc::Rc};

    #[derive(Clone, Default)]
    struct TestClock(Rc<Cell<i64>>);
    impl Clock for TestClock {
        fn millis(&self) -> i64 {
            self.0.get()
        }
    }

    const ROOM: &str = "native-room";
    const KEY: &[u8; 32] = &[25; 32];
    const MARKER: &str = "staging-only cleartext marker for storage isolation";

    fn fixture(path: &Path) -> (Store<TestClock>, TestClock, Admission) {
        let clock = TestClock::default();
        let mut store = Store::open(path, KEY, clock.clone()).unwrap();
        store
            .open_fixture_room(ROOM, "Native test", Profile::Native)
            .unwrap();
        (store, clock, Admission::fixture(Profile::Native))
    }

    #[test]
    fn protected_database_reopens_with_one_writer_and_the_right_key() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("protected.sqlite3");
        let (mut store, _, policy) = fixture(&path);
        store.stage(ROOM, "operation-1", MARKER, &policy).unwrap();
        assert!(matches!(
            Store::open(&path, KEY, TestClock::default()),
            Err(SdkError::Busy)
        ));
        drop(store);
        let bytes = std::fs::read(&path).unwrap();
        assert!(!bytes.starts_with(b"SQLite format 3\0"));
        assert!(
            !bytes
                .windows(MARKER.len())
                .any(|part| part == MARKER.as_bytes())
        );
        assert!(matches!(
            Store::open(&path, &[26; 32], TestClock::default()),
            Err(SdkError::Storage)
        ));
        let restored = Store::open(&path, KEY, TestClock::default()).unwrap();
        assert_eq!(restored.messages(ROOM).unwrap()[0].text, MARKER);
    }

    #[test]
    fn migration_failure_leaves_the_previous_schema_and_read_only_snapshot_intact() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state");
        let connection = Connection::open(&path).unwrap();
        apply_key(&connection, KEY).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE outbox(previous_value TEXT); INSERT INTO outbox VALUES ('fixture');",
            )
            .unwrap();
        drop(connection);
        assert!(matches!(
            Store::open(&path, KEY, TestClock::default()),
            Err(SdkError::Storage)
        ));
        let snapshot =
            Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        apply_key(&snapshot, KEY).unwrap();
        assert!(!snapshot.table_exists(None, "rooms").unwrap());
        assert_eq!(
            snapshot
                .pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))
                .unwrap(),
            0
        );
        let original: String = snapshot
            .query_row("SELECT previous_value FROM outbox", [], |row| row.get(0))
            .unwrap();
        assert_eq!(original, "fixture");
        assert!(snapshot.execute("DELETE FROM outbox", []).is_err());
    }

    #[test]
    fn migrating_v13_adds_private_attachment_storage_and_preserves_a_queued_message() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("v13.sqlite3");
        let (mut original, _, policy) = fixture(&path);
        original
            .stage(ROOM, "operation-1", MARKER, &policy)
            .unwrap();
        original
            .db
            .execute("DROP TABLE native_group_attachments", [])
            .unwrap();
        original.db.pragma_update(None, "user_version", 13).unwrap();
        drop(original);

        let upgraded = Store::open(&path, KEY, TestClock::default()).unwrap();
        assert!(
            upgraded
                .db
                .table_exists(None, "native_group_attachments")
                .unwrap()
        );
        assert_eq!(upgraded.messages(ROOM).unwrap()[0].text, MARKER);
        assert_eq!(
            upgraded.messages(ROOM).unwrap()[0].delivery,
            Delivery::Queued
        );
    }

    #[test]
    fn migrating_v16_adds_settings_invitation_state_without_assigning_any_room() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("v16.sqlite3");
        let (mut original, _, policy) = fixture(&path);
        original.stage(ROOM, "queued", MARKER, &policy).unwrap();
        crate::group_workspace::drop_settings_bootstrap_for_migration_test(&original.db).unwrap();
        original.db.pragma_update(None, "user_version", 16).unwrap();
        drop(original);

        let upgraded = Store::open(&path, KEY, TestClock::default()).unwrap();
        for table in [
            "native_settings_bootstrap_offer",
            "native_settings_bootstrap_challenge",
            "native_settings_bootstrap_snapshot",
        ] {
            assert!(upgraded.db.table_exists(None, table).unwrap());
        }
        let assigned: i64 = upgraded
            .db
            .query_row("SELECT count(*) FROM native_organization_sync", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(assigned, 0);
        assert_eq!(upgraded.messages(ROOM).unwrap()[0].text, MARKER);
        assert_eq!(
            upgraded.messages(ROOM).unwrap()[0].delivery,
            Delivery::Queued
        );
    }

    #[test]
    fn migrating_v17_preserves_legacy_relay_rows_without_selecting_a_proxy() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("v17.sqlite3");
        let (original, _, _) = fixture(&path);
        let legacy =
            br#"{"relay":"wss://localhost:443/","address":"127.0.0.1:443","ca_der":"fixture"}"#;
        original
            .db
            .execute(
                "INSERT INTO native_group_network VALUES (1,?1)",
                [legacy.as_slice()],
            )
            .unwrap();
        original
            .db
            .execute("DROP TABLE native_group_transport", [])
            .unwrap();
        original.db.pragma_update(None, "user_version", 17).unwrap();
        drop(original);

        let upgraded = Store::open(&path, KEY, TestClock::default()).unwrap();
        let route: Vec<u8> = upgraded
            .db
            .query_row(
                "SELECT route FROM native_group_network WHERE slot=1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let policies: i64 = upgraded
            .db
            .query_row("SELECT count(*) FROM native_group_transport", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(route, legacy);
        assert_eq!(policies, 0);
    }

    #[test]
    fn old_or_unknown_policy_stops_before_writing_and_before_publication() {
        let directory = tempfile::tempdir().unwrap();
        let (mut store, _, policy) = fixture(&directory.path().join("state"));
        let old_policy = Admission {
            policy_version: 1,
            ..policy.clone()
        };
        let unknown_capability = Admission {
            required: vec!["profile_binding".into(), "unknown".into()],
            ..policy.clone()
        };
        for offered in [
            &old_policy,
            &unknown_capability,
            &Admission::fixture(Profile::Marmot),
        ] {
            assert_eq!(
                store.stage(ROOM, "operation-1", MARKER, offered),
                Err(SdkError::Policy)
            );
        }
        assert!(store.messages(ROOM).unwrap().is_empty());
        let mut relay = TestRelay::connected();
        assert_eq!(store.flush(&mut relay, &|| false).unwrap(), 0);

        store.stage(ROOM, "operation-1", MARKER, &policy).unwrap();
        for unsupported in [old_policy, unknown_capability] {
            store
                .db
                .execute(
                    "UPDATE rooms SET policy=?1 WHERE id=?2",
                    params![serde_json::to_string(&unsupported).unwrap(), ROOM],
                )
                .unwrap();
            assert_eq!(store.flush(&mut relay, &|| false), Err(SdkError::Policy));
            assert_eq!(store.messages(ROOM).unwrap()[0].delivery, Delivery::Queued);
        }
        assert_eq!(relay.packets().count(), 0);
    }

    #[test]
    fn aborted_storage_transaction_rolls_back_mls_and_projection() {
        let directory = tempfile::tempdir().unwrap();
        let (mut store, _, policy) = fixture(&directory.path().join("state"));
        let snapshot = |db: &Connection| {
            db.query_row("SELECT local FROM rooms WHERE id=?1", [ROOM], |row| {
                row.get::<_, Vec<u8>>(0)
            })
            .unwrap()
        };
        let prior = snapshot(&store.db);
        store.db.execute_batch("CREATE TEMP TRIGGER fail_queue BEFORE INSERT ON outbox BEGIN SELECT raise(ABORT, 'fixture'); END;").unwrap();
        assert_eq!(
            store.stage(ROOM, "operation-1", MARKER, &policy),
            Err(SdkError::Storage)
        );
        assert_eq!(snapshot(&store.db), prior);
        assert!(store.messages(ROOM).unwrap().is_empty());
        store.db.execute_batch("DROP TRIGGER fail_queue").unwrap();
        store.stage(ROOM, "operation-1", MARKER, &policy).unwrap();
        assert_ne!(snapshot(&store.db), prior);
    }

    #[test]
    fn lost_ack_retry_and_restart_keep_one_message_and_one_mls_receive() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state");
        let (mut store, clock, policy) = fixture(&path);
        let mut relay = TestRelay::connected();
        relay.lose_next_ack = true;
        store.stage(ROOM, "operation-1", MARKER, &policy).unwrap();
        assert_eq!(store.flush(&mut relay, &|| false).unwrap(), 0);
        assert_eq!(store.messages(ROOM).unwrap()[0].delivery, Delivery::Queued);
        assert!(relay.packets().all(|packet| {
            !packet
                .ciphertext
                .windows(MARKER.len())
                .any(|part| part == MARKER.as_bytes())
        }));
        drop(store);
        clock.0.set(2_000);
        let mut store = Store::open(&path, KEY, clock).unwrap();
        store.stage(ROOM, "operation-1", MARKER, &policy).unwrap();
        assert_eq!(store.flush(&mut relay, &|| false).unwrap(), 1);
        assert_eq!(relay.packets().count(), 1);
        // Stop again after the relay ACK and before the synthetic peer reads it.
        drop(store);
        let mut store = Store::open(&path, KEY, TestClock::default()).unwrap();
        let accepted = store.accepted_fixture_packets().unwrap();
        let response = store.fixture_reply(&accepted[0], &policy).unwrap().unwrap();
        assert!(store.receive(&response, &policy).unwrap());
        assert!(!store.receive(&response, &policy).unwrap());
        store.finish_fixture_packet(&accepted[0].operation).unwrap();
        assert!(store.accepted_fixture_packets().unwrap().is_empty());
        let messages = store.messages(ROOM).unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].delivery, Delivery::Sent);
        assert_eq!(messages[1].delivery, Delivery::Incoming);
        assert_eq!(messages[1].text, MARKER);
    }

    #[test]
    fn private_failure_and_cancellation_make_no_direct_attempt() {
        let directory = tempfile::tempdir().unwrap();
        let (mut store, clock, policy) = fixture(&directory.path().join("state"));
        store.stage(ROOM, "operation-1", MARKER, &policy).unwrap();
        let mut routes = Routes {
            direct: TestRelay::connected(),
            private: None::<TestRelay>,
            route: Route::Private,
        };
        assert_eq!(store.flush(&mut routes, &|| true), Err(SdkError::Cancelled));
        for step in 0..MAX_ATTEMPTS {
            clock.0.set(i64::from(step) * 20_000);
            assert_eq!(store.flush(&mut routes, &|| false).unwrap(), 0);
        }
        assert_eq!(routes.direct.packets().count(), 0);
        assert_eq!(store.messages(ROOM).unwrap()[0].delivery, Delivery::Failed);
        routes.private = Some(TestRelay::connected());
        store.retry("operation-1").unwrap();
        assert_eq!(store.flush(&mut routes, &|| false).unwrap(), 1);
        assert_eq!(routes.direct.packets().count(), 0);
    }
}
