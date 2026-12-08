use iskra_x_core::{
    accounts::Digest,
    messages::{ConversationId, EventId},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use super::{Clock, SdkError, Store, native::NativeSearchHit};

const MAX_FOLDERS: u32 = 100;
const MAX_FOLDER_NAME: usize = 256;
type Result<T> = std::result::Result<T, SdkError>;

#[derive(Serialize)]
pub struct Folder {
    id: String,
    name: String,
    rooms: Vec<String>,
}

#[derive(Serialize)]
pub struct Organization {
    folders: Vec<Folder>,
    favorites: Vec<NativeSearchHit>,
}

pub(super) fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE native_folders (
         id BLOB PRIMARY KEY CHECK(length(id)=32), name TEXT NOT NULL
     ) STRICT;
     CREATE TABLE native_folder_rooms (
         folder BLOB NOT NULL REFERENCES native_folders(id) ON DELETE CASCADE,
         room BLOB NOT NULL REFERENCES native_rooms(id) ON DELETE CASCADE,
         PRIMARY KEY(folder,room)
     ) STRICT;
     CREATE TABLE native_favorites (
         room BLOB NOT NULL, message BLOB NOT NULL,
         PRIMARY KEY(room,message),
         FOREIGN KEY(room,message) REFERENCES native_search_rows(room,message) ON DELETE CASCADE
     ) STRICT;",
    )?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn drop_schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        "DROP TABLE native_favorites; DROP TABLE native_folder_rooms; DROP TABLE native_folders;",
    )?;
    Ok(())
}

impl<C: Clock> Store<C> {
    pub fn native_organization(&self) -> Result<Organization> {
        let mut query = self
            .db
            .prepare("SELECT id,name FROM native_folders ORDER BY rowid")?;
        let folders = query
            .query_map([], |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get(1)?)))?
            .map(|row| -> Result<_> {
                let (id, name) = row?;
                let mut rooms = self.db.prepare(
                    "SELECT room FROM native_folder_rooms WHERE folder=?1 ORDER BY rowid",
                )?;
                let rooms = rooms
                    .query_map([&id], |room| Ok(hex::encode(room.get::<_, Vec<u8>>(0)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok(Folder {
                    id: hex::encode(id),
                    name,
                    rooms,
                })
            })
            .collect::<Result<_>>()?;
        let mut query = self.db.prepare(
            "SELECT f.room,f.message,s.body FROM native_favorites f
            JOIN native_search_rows r ON f.room=r.room AND f.message=r.message
            JOIN native_search s ON s.rowid=r.id ORDER BY f.rowid DESC",
        )?;
        let favorites = query
            .query_map([], |row| {
                Ok(NativeSearchHit {
                    room: hex::encode(row.get::<_, Vec<u8>>(0)?),
                    message: hex::encode(row.get::<_, Vec<u8>>(1)?),
                    text: row.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Organization { folders, favorites })
    }

    pub fn create_native_folder(&self, id: Digest, name: &str) -> Result<()> {
        let name = name.trim();
        if id == [0; 32]
            || name.is_empty()
            || name.len() > MAX_FOLDER_NAME
            || name.chars().any(char::is_control)
        {
            return Err(SdkError::InvalidRequest);
        }
        let existing: Option<String> = self
            .db
            .query_row(
                "SELECT name FROM native_folders WHERE id=?1",
                [&id[..]],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(existing) = existing {
            return if existing == name {
                Ok(())
            } else {
                Err(SdkError::OperationConflict)
            };
        }
        if self
            .db
            .query_row("SELECT count(*) FROM native_folders", [], |row| {
                row.get::<_, u32>(0)
            })?
            >= MAX_FOLDERS
        {
            return Err(SdkError::Policy);
        }
        self.db.execute(
            "INSERT INTO native_folders VALUES(?1,?2)",
            params![&id[..], name],
        )?;
        Ok(())
    }

    pub fn delete_native_folder(&self, id: Digest) -> Result<()> {
        self.db
            .execute("DELETE FROM native_folders WHERE id=?1", [&id[..]])?;
        Ok(())
    }

    pub fn set_native_folder_room(
        &self,
        id: Digest,
        room: ConversationId,
        present: bool,
    ) -> Result<()> {
        let key = params![&id[..], &room.0[..]];
        if present {
            let exists: bool = self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM native_folders WHERE id=?1)
                AND EXISTS(SELECT 1 FROM native_rooms WHERE id=?2)",
                key,
                |row| row.get(0),
            )?;
            if !exists {
                return Err(SdkError::InvalidRequest);
            }
            self.db.execute(
                "INSERT OR IGNORE INTO native_folder_rooms VALUES(?1,?2)",
                key,
            )?;
        } else {
            self.db.execute(
                "DELETE FROM native_folder_rooms WHERE folder=?1 AND room=?2",
                key,
            )?;
        }
        Ok(())
    }

    pub fn set_native_favorite(
        &self,
        room: ConversationId,
        event: EventId,
        present: bool,
    ) -> Result<()> {
        let key = params![&room.0[..], &event.0[..]];
        if present {
            let exists: bool = self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM native_search_rows WHERE room=?1 AND message=?2)",
                key,
                |row| row.get(0),
            )?;
            if !exists {
                return Err(SdkError::InvalidRequest);
            }
            self.db
                .execute("INSERT OR IGNORE INTO native_favorites VALUES(?1,?2)", key)?;
        } else {
            self.db.execute(
                "DELETE FROM native_favorites WHERE room=?1 AND message=?2",
                key,
            )?;
        }
        Ok(())
    }
}
