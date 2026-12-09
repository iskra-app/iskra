use iskra_x_core::messages::{MessageRef, Projection};

use super::{application, *};
use crate::fts::{NativeSearchHit, expression};

pub(crate) fn migrate_search(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS native_group_search_rows (
            id INTEGER PRIMARY KEY,
            room BLOB NOT NULL REFERENCES native_group_states(room),
            message BLOB NOT NULL CHECK(length(message)=32),
            UNIQUE(room,message)
         ) STRICT;
         CREATE VIRTUAL TABLE IF NOT EXISTS native_group_search USING fts5(body, tokenize='unicode61 remove_diacritics 2');
         INSERT INTO native_group_search(native_group_search,rank) VALUES('secure-delete',1);",
    )?;
    let mut statement = db.prepare("SELECT room FROM native_group_projection")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let id = row.get::<_, Vec<u8>>(0)?;
        let room = ConversationId(id.try_into().map_err(|_| SdkError::Storage)?);
        let (_, projection) = application::load_projection(db, room)?;
        for line in projection.messages() {
            reindex(db, room, line.reference, &projection)?;
        }
    }
    Ok(())
}

pub(super) fn reindex(
    db: &Connection,
    room: ConversationId,
    target: MessageRef,
    projection: &Projection,
) -> Result<()> {
    let key = params![&room.0[..], &target.event.0[..]];
    db.execute(
        "DELETE FROM native_group_search WHERE rowid=(
           SELECT id FROM native_group_search_rows WHERE room=?1 AND message=?2)",
        key,
    )?;
    let body = projection.visible_text(target).or_else(|| {
        projection
            .visible_attachment(target)
            .map(|attachment| attachment.filename.as_str())
    });
    if let Some(text) = body {
        db.execute(
            "INSERT OR IGNORE INTO native_group_search_rows(room,message) VALUES(?1,?2)",
            key,
        )?;
        db.execute(
            "INSERT INTO native_group_search(rowid,body)
             SELECT id,?3 FROM native_group_search_rows WHERE room=?1 AND message=?2",
            params![&room.0[..], &target.event.0[..], text],
        )?;
    } else {
        db.execute(
            "DELETE FROM native_group_search_rows WHERE room=?1 AND message=?2",
            key,
        )?;
    }
    Ok(())
}

impl GroupStore<'_> {
    pub(crate) fn search_workspace(&self, query: &str) -> Result<Vec<NativeSearchHit>> {
        let Some(expression) = expression(query)? else {
            return Ok(Vec::new());
        };
        let mut statement = self.db.prepare(
            "SELECT item.room,item.message,native_group_search.body
             FROM native_group_search JOIN native_group_search_rows item ON item.id=native_group_search.rowid
             JOIN native_group_workspace_rooms room ON room.room=item.room
             WHERE native_group_search MATCH ?1
                 AND NOT EXISTS(SELECT 1 FROM native_organization_sync WHERE room=item.room)
             ORDER BY rank,item.id DESC LIMIT 60",
        )?;
        statement
            .query_map([expression], |row| {
                Ok(NativeSearchHit {
                    room: hex::encode(row.get::<_, Vec<u8>>(0)?),
                    message: hex::encode(row.get::<_, Vec<u8>>(1)?),
                    text: row.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()
            .map_err(Into::into)
    }
}
