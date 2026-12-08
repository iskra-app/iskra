//! Private room state for one account's protected database.
//!
//! The migration belongs after `native_rooms` and `native_observed`, inside
//! the existing schema transaction. Route mutations through that account's
//! serialized Store writer. Pin ranks are dense after a reorder and can have
//! gaps after unpinning. Archived rooms retain their rank. Use the complete
//! pinned order when committing a new order.
//!
//! The read anchor names a locally committed message. It has no network
//! effect. Revisions detect stale local edits, including draft clearing
//! after a send. Cross-device merge needs authenticated operations and
//! conflict rules of its own.

use std::collections::BTreeSet;

use iskra_x_core::messages::{ConversationId, EventId};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::SdkError;

const MAX_DRAFT_BYTES: usize = 16 * 1024;
type Result<T> = std::result::Result<T, SdkError>;

#[derive(Default)]
pub struct RoomPreferences {
    pub revision: u32,
    pub draft: Option<String>,
    pub archived: bool,
    pub pin_order: Option<u32>,
    pub marked_unread: bool,
    pub last_read: Option<EventId>,
}

pub enum Change<'a> {
    Draft(Option<&'a str>),
    Archive(bool),
    Pin(bool),
    MarkUnread(bool),
    MarkRead(EventId),
}

/// Run inside the same migration transaction as the native room schema.
pub fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch(include_str!("room_preferences.sql"))?;
    Ok(())
}

pub fn load(db: &Connection, room: ConversationId) -> Result<RoomPreferences> {
    let (version, draft, archived, pin_order, marked_unread, cursor) = db
        .query_row(
            "SELECT COALESCE(p.revision,0),p.draft,COALESCE(p.archived,0),p.pin_order,
                COALESCE(p.marked_unread,0),p.last_read
             FROM native_rooms AS r
             LEFT JOIN native_room_preferences AS p ON r.id=p.room
             WHERE r.id=?1",
            [&room.0[..]],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get::<_, Option<Vec<u8>>>(5)?,
                ))
            },
        )
        .optional()?
        .ok_or(SdkError::UnknownRoom)?;
    let cursor = cursor
        .map(|bytes| bytes.try_into().map(EventId).map_err(|_| SdkError::Storage))
        .transpose()?;
    Ok(RoomPreferences {
        revision: version,
        draft,
        archived,
        pin_order,
        marked_unread,
        last_read: cursor,
    })
}

/// Apply an edit only while the UI's base state is current.
pub fn update(
    db: &mut Connection,
    room: ConversationId,
    expected: u32,
    change: Change<'_>,
) -> Result<RoomPreferences> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut state = load(&tx, room)?;
    if state.revision != expected {
        return Err(SdkError::OperationConflict);
    }

    match change {
        Change::Draft(value) => {
            if value.is_some_and(|text| text.len() > MAX_DRAFT_BYTES) {
                return Err(SdkError::InvalidRequest);
            }
            state.draft = value.filter(|text| !text.is_empty()).map(str::to_owned);
        }
        Change::Archive(value) => state.archived = value,
        Change::Pin(false) => state.pin_order = None,
        Change::Pin(true) if state.pin_order.is_none() => {
            state.pin_order = Some(tx.query_row(
                "SELECT COALESCE(MAX(pin_order),-1)+1 FROM native_room_preferences",
                [],
                |row| row.get(0),
            )?);
        }
        Change::Pin(true) => {}
        Change::MarkUnread(value) => state.marked_unread = value,
        Change::MarkRead(event) => {
            let exists = tx
                .query_row(
                    "SELECT 1 FROM native_observed WHERE room=?1 AND message=?2",
                    params![&room.0[..], &event.0[..]],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if !exists {
                return Err(SdkError::InvalidRequest);
            }
            state.last_read = Some(event);
            state.marked_unread = false;
        }
    }
    state.revision = state.revision.checked_add(1).ok_or(SdkError::Storage)?;
    tx.execute(
        "INSERT INTO native_room_preferences(room,revision,draft,archived,pin_order,marked_unread,last_read)
         VALUES (?1,?2,?3,?4,?5,?6,?7)
         ON CONFLICT(room) DO UPDATE SET revision=excluded.revision,draft=excluded.draft,
            archived=excluded.archived,pin_order=excluded.pin_order,
            marked_unread=excluded.marked_unread,last_read=excluded.last_read",
        params![
            &room.0[..],
            state.revision,
            state.draft.as_deref(),
            state.archived,
            state.pin_order,
            state.marked_unread,
            state.last_read.as_ref().map(|event| &event.0[..]),
        ],
    )?;
    tx.commit()?;
    Ok(state)
}

pub fn pinned(db: &Connection) -> Result<Vec<ConversationId>> {
    let mut query = db.prepare(
        "SELECT room FROM native_room_preferences WHERE pin_order IS NOT NULL ORDER BY pin_order",
    )?;
    query
        .query_map([], |row| row.get::<_, Vec<u8>>(0))?
        .map(|row| {
            row?.try_into()
                .map(ConversationId)
                .map_err(|_| SdkError::Storage)
        })
        .collect()
}

/// Reorder the exact pinned set. The caller supplies the order it last loaded.
pub fn reorder(
    db: &mut Connection,
    previous: &[ConversationId],
    next: &[ConversationId],
) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if pinned(&tx)? != previous {
        return Err(SdkError::OperationConflict);
    }
    let rooms = next.iter().copied().collect::<BTreeSet<_>>();
    if rooms.len() != previous.len()
        || rooms.len() != next.len()
        || !previous.iter().all(|room| rooms.contains(room))
    {
        return Err(SdkError::InvalidRequest);
    }
    if previous != next {
        tx.execute(
            "UPDATE native_room_preferences SET pin_order=NULL WHERE pin_order IS NOT NULL",
            [],
        )?;
        for (index, room) in next.iter().enumerate() {
            let index = u32::try_from(index).map_err(|_| SdkError::Storage)?;
            tx.execute(
                "UPDATE native_room_preferences SET pin_order=?1,revision=revision+1 WHERE room=?2",
                params![index, &room.0[..]],
            )?;
        }
    }
    tx.commit()?;
    Ok(())
}
