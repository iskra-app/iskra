use std::{fs, path::Path};

use iskra_x_core::messages::{ConversationId, EventId};
use iskra_x_sdk::SdkError;
use rusqlite::{Connection, TransactionBehavior, params};
use tempfile::tempdir;

// Exercise the proposed migration in SQLCipher before attaching it to Store.
#[path = "../src/room_preferences.rs"]
mod model;

use model::{Change, load, migrate, pinned, reorder, update};

const FIRST: ConversationId = ConversationId([1; 32]);
const SECOND: ConversationId = ConversationId([2; 32]);
const THIRD: ConversationId = ConversationId([3; 32]);
const FIRST_MESSAGE: EventId = EventId([8; 32]);
const SECOND_MESSAGE: EventId = EventId([9; 32]);

fn open_protected(path: &Path) -> Connection {
    let db = Connection::open(path).unwrap();
    db.execute_batch(
        "PRAGMA key = \"x'1122334411223344112233441122334411223344112233441122334411223344'\";
         PRAGMA foreign_keys=ON;",
    )
    .unwrap();
    let cipher: String = db
        .query_row("PRAGMA cipher_version", [], |row| row.get(0))
        .unwrap();
    assert!(!cipher.is_empty());
    db
}

fn native_fixture(db: &mut Connection) {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    tx.execute_batch(include_str!("../src/native_schema.sql"))
        .unwrap();
    for room in [FIRST, SECOND, THIRD] {
        tx.execute(
            "INSERT INTO native_rooms(id,local,peer,mls,projection) VALUES (?1,X'',X'',X'',X'')",
            [&room.0[..]],
        )
        .unwrap();
    }
    for (room, event) in [(FIRST, FIRST_MESSAGE), (SECOND, SECOND_MESSAGE)] {
        tx.execute(
            "INSERT INTO native_observed(room,message,timestamp_ms) VALUES (?1,?2,1000)",
            params![&room.0[..], &event.0[..]],
        )
        .unwrap();
    }
    tx.commit().unwrap();
}

fn migrate_fixture(db: &mut Connection) {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    migrate(&tx).unwrap();
    tx.commit().unwrap();
}

#[test]
fn draft_archive_and_read_anchor_reopen_in_the_protected_database() {
    let workspace = tempdir().unwrap();
    let path = workspace.path().join("rooms.sqlite3");
    let mut db = open_protected(&path);
    native_fixture(&mut db);
    migrate_fixture(&mut db);
    let defaults = load(&db, FIRST).unwrap();
    assert_eq!(defaults.revision, 0);
    assert!(defaults.draft.is_none());
    assert!(!defaults.archived);
    assert!(!defaults.marked_unread);
    assert!(defaults.last_read.is_none());

    let draft = "Приватный черновик 🧑‍💻\n";
    let state = update(&mut db, FIRST, 0, Change::Draft(Some(draft))).unwrap();
    assert_eq!(state.draft.as_deref(), Some(draft));
    assert_eq!(state.revision, 1);
    let state = update(&mut db, FIRST, state.revision, Change::Archive(true)).unwrap();
    let state = update(&mut db, FIRST, state.revision, Change::MarkUnread(true)).unwrap();
    assert!(state.marked_unread);
    assert!(matches!(
        update(
            &mut db,
            FIRST,
            state.revision,
            Change::MarkRead(SECOND_MESSAGE),
        ),
        Err(SdkError::InvalidRequest)
    ));
    assert_eq!(load(&db, FIRST).unwrap().revision, state.revision);
    let state = update(
        &mut db,
        FIRST,
        state.revision,
        Change::MarkRead(FIRST_MESSAGE),
    )
    .unwrap();
    assert!(!state.marked_unread);
    assert_eq!(state.last_read, Some(FIRST_MESSAGE));
    assert_eq!(load(&db, SECOND).unwrap().revision, 0);
    assert!(matches!(
        load(&db, ConversationId([4; 32])),
        Err(SdkError::UnknownRoom)
    ));
    drop(db);

    let ciphertext = fs::read(&path).unwrap();
    assert!(
        !ciphertext
            .windows(draft.len())
            .any(|window| window == draft.as_bytes())
    );
    assert!(!ciphertext.starts_with(b"SQLite format 3\0"));
    let without_key = Connection::open(&path).unwrap();
    assert!(
        without_key
            .query_row("SELECT draft FROM native_room_preferences", [], |row| {
                row.get::<_, String>(0)
            })
            .is_err()
    );
    drop(without_key);

    let mut db = open_protected(&path);
    let saved = load(&db, FIRST).unwrap();
    assert!(saved.archived);
    assert_eq!(saved.draft.as_deref(), Some(draft));
    assert_eq!(saved.last_read, Some(FIRST_MESSAGE));
    assert!(matches!(
        update(&mut db, FIRST, 0, Change::Draft(None)),
        Err(SdkError::OperationConflict)
    ));
    let oversized = "ъ".repeat(8193);
    assert!(matches!(
        update(
            &mut db,
            FIRST,
            saved.revision,
            Change::Draft(Some(&oversized))
        ),
        Err(SdkError::InvalidRequest)
    ));
    let marked = update(&mut db, FIRST, saved.revision, Change::MarkUnread(true)).unwrap();
    assert_eq!(marked.last_read, Some(FIRST_MESSAGE));
    let cleared = update(&mut db, FIRST, marked.revision, Change::Draft(None)).unwrap();
    assert!(cleared.draft.is_none());
    assert!(cleared.marked_unread);
    assert_eq!(
        db.query_row("SELECT count(*) FROM native_outbox", [], |row| row
            .get::<_, u32>(0))
            .unwrap(),
        0
    );
}

#[test]
fn pin_reorder_is_complete_and_atomic() {
    let workspace = tempdir().unwrap();
    let path = workspace.path().join("rooms.sqlite3");
    let mut db = open_protected(&path);
    native_fixture(&mut db);
    migrate_fixture(&mut db);
    update(&mut db, FIRST, 0, Change::Pin(true)).unwrap();
    update(&mut db, SECOND, 0, Change::Pin(true)).unwrap();
    assert_eq!(pinned(&db).unwrap(), [FIRST, SECOND]);
    assert_eq!(
        reorder(&mut db, &[FIRST, SECOND], &[SECOND, THIRD]),
        Err(SdkError::InvalidRequest)
    );
    assert_eq!(
        reorder(&mut db, &[FIRST, SECOND], &[SECOND, SECOND]),
        Err(SdkError::InvalidRequest)
    );
    db.execute_batch(
        "CREATE TEMP TRIGGER fail_pin_reorder BEFORE UPDATE OF pin_order ON native_room_preferences
         WHEN NEW.pin_order=1 BEGIN SELECT RAISE(ABORT, 'reorder rolled back'); END;",
    )
    .unwrap();
    assert_eq!(
        reorder(&mut db, &[FIRST, SECOND], &[SECOND, FIRST]),
        Err(SdkError::Storage)
    );
    assert_eq!(pinned(&db).unwrap(), [FIRST, SECOND]);
    assert_eq!(load(&db, FIRST).unwrap().revision, 1);
    db.execute_batch("DROP TRIGGER fail_pin_reorder;").unwrap();
    reorder(&mut db, &[FIRST, SECOND], &[SECOND, FIRST]).unwrap();
    assert_eq!(
        reorder(&mut db, &[FIRST, SECOND], &[SECOND, FIRST]),
        Err(SdkError::OperationConflict)
    );

    drop(db);
    let mut db = open_protected(&path);
    assert_eq!(pinned(&db).unwrap(), [SECOND, FIRST]);
    update(&mut db, SECOND, 2, Change::Pin(false)).unwrap();
    update(&mut db, THIRD, 0, Change::Pin(true)).unwrap();
    assert_eq!(pinned(&db).unwrap(), [FIRST, THIRD]);
    assert_eq!(load(&db, SECOND).unwrap().pin_order, None);
}
