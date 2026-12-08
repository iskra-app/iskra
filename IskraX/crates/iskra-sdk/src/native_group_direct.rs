use iskra_x_core::messages::{ActorId, ReceiptPolicy};

use super::{super::contacts, application, *};

pub(crate) fn migrate_direct(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS native_direct_workspace (
            room BLOB PRIMARY KEY REFERENCES native_group_states(room),
            peer BLOB NOT NULL CHECK(length(peer)=32),
            receipts INTEGER NOT NULL DEFAULT 0 CHECK(receipts IN (0,1))
        ) STRICT;
        CREATE TABLE IF NOT EXISTS native_direct_receipts (
            room BLOB NOT NULL,
            nonce BLOB NOT NULL,
            PRIMARY KEY(room,nonce),
            FOREIGN KEY(room,nonce) REFERENCES native_group_app_outbox(room,nonce) ON DELETE CASCADE
        ) STRICT;",
    )?;
    Ok(())
}

pub(super) fn initialize(db: &Connection, group: &NativeGroup) -> Result<()> {
    if let Some(peer) = group.peer_account() {
        if contacts::blocked(db, peer)? {
            return Err(SdkError::Policy);
        }
        db.execute(
            "INSERT INTO native_direct_workspace(room,peer) VALUES(?1,?2)",
            params![&group.anchor().room.0[..], &peer[..]],
        )?;
    }
    Ok(())
}

pub(super) fn peer(db: &Connection, room: ConversationId) -> Result<Option<Digest>> {
    db.query_row(
        "SELECT peer FROM native_direct_workspace WHERE room=?1",
        [&room.0[..]],
        |row| row.get::<_, Vec<u8>>(0),
    )
    .optional()?
    .map(|peer| peer.try_into().map_err(|_| SdkError::Storage))
    .transpose()
}

pub(super) fn require_contact(db: &Connection, room: ConversationId) -> Result<()> {
    if let Some(peer) = peer(db, room)?
        && contacts::blocked(db, peer)?
    {
        return Err(SdkError::Policy);
    }
    Ok(())
}

pub(super) fn record_receipt(db: &Connection, room: ConversationId, nonce: Digest) -> Result<()> {
    db.execute(
        "INSERT INTO native_direct_receipts(room,nonce) VALUES(?1,?2)",
        params![&room.0[..], &nonce[..]],
    )?;
    Ok(())
}

fn set_receipts(db: &Connection, room: ConversationId, peer: Digest, enabled: bool) -> Result<()> {
    let (_, mut projection) = application::load_projection(db, room)?;
    let policy = if enabled {
        ReceiptPolicy::Direct {
            peer: ActorId(peer),
        }
    } else {
        db.execute(
            "UPDATE native_group_app_outbox SET status=2
             WHERE room=?1 AND status=0 AND nonce IN (SELECT nonce FROM native_direct_receipts WHERE room=?1)",
            [&room.0[..]],
        )?;
        ReceiptPolicy::Disabled
    };
    projection.set_receipt_policy(policy);
    application::persist_projection(db, room, &projection)?;
    db.execute(
        "UPDATE native_direct_workspace SET receipts=?1 WHERE room=?2",
        params![enabled, &room.0[..]],
    )?;
    Ok(())
}

#[derive(Serialize)]
pub(crate) struct DirectContact {
    pub(crate) peer: String,
    pub(crate) receipts: bool,
    pub(crate) blocked: bool,
    pub(crate) peer_member: bool,
}

impl GroupStore<'_> {
    pub(crate) fn direct_peer_is_blocked(&self, peer: Digest) -> Result<bool> {
        contacts::blocked(self.db, peer)
    }

    pub(crate) fn direct_contact(&self, room: ConversationId) -> Result<Option<DirectContact>> {
        let Some(peer) = peer(self.db, room)? else {
            return Ok(None);
        };
        let blocked = contacts::blocked(self.db, peer)?;
        let enabled: bool = self.db.query_row(
            "SELECT receipts FROM native_direct_workspace WHERE room=?1",
            [&room.0[..]],
            |row| row.get(0),
        )?;
        let peer_member = self.status(room)?.0 == GroupStatus::Active
            && self
                .members(room)?
                .iter()
                .any(|member| member.account == peer);
        Ok(Some(DirectContact {
            peer: hex::encode(peer),
            receipts: enabled && !blocked && peer_member,
            blocked,
            peer_member,
        }))
    }

    pub(crate) fn set_direct_receipts(
        &mut self,
        room: ConversationId,
        enabled: bool,
    ) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let peer = peer(&tx, room)?.ok_or(SdkError::Policy)?;
        if enabled {
            require_contact(&tx, room)?;
            let group = row(&tx, room)?.active()?;
            if group.peer_account() != Some(peer)
                || !group.members().any(|member| member.account == peer)
            {
                return Err(SdkError::Policy);
            }
        }
        set_receipts(&tx, room, peer, enabled)?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn block_direct_contact(
        &mut self,
        room: ConversationId,
        blocked: bool,
    ) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let peer = peer(&tx, room)?.ok_or(SdkError::Policy)?;
        contacts::set_blocked(&tx, peer, blocked)?;
        if blocked {
            let rooms = {
                let mut query =
                    tx.prepare("SELECT room FROM native_direct_workspace WHERE peer=?1")?;
                query
                    .query_map([&peer[..]], |row| row.get::<_, Vec<u8>>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            };
            for room in rooms {
                let room = ConversationId(room.try_into().map_err(|_| SdkError::Storage)?);
                set_receipts(&tx, room, peer, false)?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}
