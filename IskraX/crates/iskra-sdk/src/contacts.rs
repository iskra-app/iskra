use iskra_x_core::{accounts::Digest, messages::ConversationId};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use super::SdkError;

type Result<T> = std::result::Result<T, SdkError>;

#[derive(Clone, Copy, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomAdmission {
    Accepted,
    Pending,
    Declined,
    Blocked,
}

pub(super) fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch("CREATE TABLE native_requests (
         room BLOB PRIMARY KEY REFERENCES native_rooms(id) ON DELETE CASCADE,
         declined INTEGER NOT NULL CHECK(declined IN (0,1))
     ) STRICT;
     CREATE TABLE native_blocked_contacts (
         account BLOB PRIMARY KEY CHECK(length(account)=32)
     ) STRICT;
     CREATE TABLE native_contact_settings (
         slot INTEGER PRIMARY KEY CHECK(slot=1), allow_requests INTEGER NOT NULL CHECK(allow_requests IN (0,1))
     ) STRICT;
     INSERT INTO native_contact_settings VALUES(1,1);")?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn drop_schema(db: &Connection) -> Result<()> {
    db.execute_batch("DROP TABLE native_requests; DROP TABLE native_blocked_contacts; DROP TABLE native_contact_settings;")?;
    Ok(())
}

pub(crate) fn allowed(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT allow_requests FROM native_contact_settings WHERE slot=1",
        [],
        |row| row.get(0),
    )?)
}

pub(crate) fn set_allowed(db: &Connection, allowed: bool) -> Result<()> {
    db.execute(
        "UPDATE native_contact_settings SET allow_requests=?1 WHERE slot=1",
        [allowed],
    )?;
    Ok(())
}

pub(crate) fn blocked(db: &Connection, peer: Digest) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM native_blocked_contacts WHERE account=?1)",
        [&peer[..]],
        |row| row.get(0),
    )?)
}

pub(super) fn set_blocked(db: &Connection, peer: Digest, blocked: bool) -> Result<()> {
    if blocked {
        db.execute(
            "INSERT OR IGNORE INTO native_blocked_contacts VALUES(?1)",
            [&peer[..]],
        )?;
    } else {
        db.execute(
            "DELETE FROM native_blocked_contacts WHERE account=?1",
            [&peer[..]],
        )?;
    }
    Ok(())
}

pub(super) fn add_request(db: &Connection, room: ConversationId) -> Result<()> {
    db.execute("INSERT INTO native_requests VALUES(?1,0)", [&room.0[..]])?;
    Ok(())
}

pub(super) fn decide(db: &Connection, room: ConversationId, accept: bool) -> Result<()> {
    let updated = if accept {
        db.execute(
            "DELETE FROM native_requests WHERE room=?1 AND declined=0",
            params![&room.0[..]],
        )?
    } else {
        db.execute(
            "UPDATE native_requests SET declined=1 WHERE room=?1 AND declined=0",
            params![&room.0[..]],
        )?
    };
    if updated != 1 {
        return Err(SdkError::Policy);
    }
    Ok(())
}

pub(super) fn admission(
    db: &Connection,
    room: ConversationId,
    peer: Digest,
) -> Result<RoomAdmission> {
    if blocked(db, peer)? {
        return Ok(RoomAdmission::Blocked);
    }
    let declined = db
        .query_row(
            "SELECT declined FROM native_requests WHERE room=?1",
            [&room.0[..]],
            |row| row.get::<_, bool>(0),
        )
        .optional()?;
    Ok(match declined {
        None => RoomAdmission::Accepted,
        Some(false) => RoomAdmission::Pending,
        Some(true) => RoomAdmission::Declined,
    })
}
