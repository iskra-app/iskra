//! Durable state for a dedicated same-account native MLS settings group.
//! Winning settings retain unresolved references until the account-bound
//! history store can materialize them.

use iskra_x_core::{
    native_mls::group::{ApplicationEnvelope, TransitionIntent},
    organization_sync::{Change, Merged, OrganizationSync, SyncError},
};

use super::application::persist_ratchet;
use super::*;

pub fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch(include_str!("organization_sync_store.sql"))?;
    Ok(())
}

pub fn migrate_transport(db: &Connection) -> Result<()> {
    db.execute_batch(include_str!("organization_sync_transport.sql"))?;
    Ok(())
}

#[cfg(test)]
pub fn drop_transport_for_migration_test(db: &Connection) -> Result<()> {
    db.execute_batch(
        "DROP TABLE native_organization_sync_ack; DROP TABLE native_organization_sync_carrier;",
    )?;
    Ok(())
}

#[cfg(test)]
pub fn drop_schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        "DROP TABLE native_organization_sync_outbox; DROP TABLE native_organization_sync_inbox;
         DROP TABLE native_organization_sync;",
    )?;
    Ok(())
}

pub(super) fn is_settings_room(db: &Connection, room: ConversationId) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM native_organization_sync WHERE room=?1)",
        [&room.0[..]],
        |row| row.get(0),
    )?)
}

pub(super) fn require_chat_room(db: &Connection, room: ConversationId) -> Result<()> {
    if is_settings_room(db, room)? {
        Err(SdkError::Policy)
    } else {
        Ok(())
    }
}

pub struct OrganizationPacket {
    pub ciphertext: Digest,
    pub epoch: u64,
    bytes: Vec<u8>,
}

pub(crate) struct OrganizationOutbox {
    pub(crate) load: &'static str,
    pub(crate) insert: &'static str,
}

const SYNC_OUTBOX: OrganizationOutbox = OrganizationOutbox {
    load: "SELECT epoch,intent,ciphertext,packet FROM native_organization_sync_outbox
           WHERE room=?1 AND operation=?2",
    insert:
        "INSERT INTO native_organization_sync_outbox(room,epoch,operation,intent,ciphertext,packet)
             VALUES(?1,?2,?3,?4,?5,?6)",
};

impl OrganizationPacket {
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn envelope(&self) -> Result<ApplicationEnvelope> {
        decode(self.bytes.clone())
    }
}

pub(crate) fn sync_error(error: SyncError) -> SdkError {
    match error {
        SyncError::Authority => SdkError::Policy,
        SyncError::Format => SdkError::InvalidRequest,
        SyncError::State | SyncError::Clock => SdkError::Storage,
        SyncError::Mls(error) => map_mls(error),
    }
}

fn load_sync(db: &Connection, group: &NativeGroup) -> Result<OrganizationSync> {
    let anchor = group.anchor();
    let encoded = db
        .query_row(
            "SELECT snapshot FROM native_organization_sync WHERE room=?1",
            [&anchor.room.0[..]],
            |row| row.get::<_, Vec<u8>>(0),
        )
        .optional()?
        .ok_or(SdkError::UnknownRoom)?;
    OrganizationSync::restore(anchor, &Zeroizing::new(encoded)).map_err(sync_error)
}

fn save_pair(db: &Connection, group: &NativeGroup, sync: &OrganizationSync) -> Result<()> {
    persist_ratchet(db, group)?;
    let encoded = sync.snapshot().map_err(sync_error)?;
    db.execute(
        "UPDATE native_organization_sync SET snapshot=?1 WHERE room=?2",
        params![encoded.as_slice(), &group.anchor().room.0[..]],
    )?;
    Ok(())
}

pub(super) fn read_packet(
    room: ConversationId,
    epoch: u64,
    ciphertext: Vec<u8>,
    bytes: Vec<u8>,
) -> Result<OrganizationPacket> {
    let ciphertext: Digest = ciphertext.try_into().map_err(|_| SdkError::Storage)?;
    let packet = OrganizationPacket {
        ciphertext,
        epoch,
        bytes,
    };
    let envelope = packet.envelope()?;
    if envelope.anchor.room != room
        || envelope.epoch != epoch
        || digest(envelope.ciphertext()) != ciphertext
    {
        return Err(SdkError::Storage);
    }
    Ok(packet)
}

impl GroupStore<'_> {
    pub(crate) fn organization_sync_route(
        &self,
        room: ConversationId,
        local: TrustedLeaf<'_>,
    ) -> Result<OrganizationRoute> {
        let group = row(self.db, room)?.active()?;
        load_sync(self.db, &group)?
            .validate_context(&group, local)
            .map_err(sync_error)?;
        let (mailbox, secret) = group.application_route().map_err(map_mls)?;
        Ok(OrganizationRoute {
            anchor: group.anchor(),
            epoch: group.epoch(),
            mailbox,
            secret,
            members: group.members().collect(),
        })
    }

    /// Designate a dedicated settings room before it carries ordinary chat
    /// messages. Reopening an enabled room preserves its merge state.
    pub fn enable_organization_sync(
        &mut self,
        room: ConversationId,
        local: TrustedLeaf<'_>,
    ) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let group = row(&tx, room)?.active()?;
        match load_sync(&tx, &group) {
            Ok(existing) => return existing.validate_context(&group, local).map_err(sync_error),
            Err(SdkError::UnknownRoom) => {}
            Err(error) => return Err(error),
        }
        let has_chat: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM native_group_app_outbox WHERE room=?1)
                OR EXISTS(SELECT 1 FROM native_group_app_seen WHERE room=?1)",
            [&room.0[..]],
            |row| row.get(0),
        )?;
        if has_chat {
            return Err(SdkError::Policy);
        }
        // A previously staged chat invitation cannot become publishable as a
        // settings-room transition. Leave the room unchanged for its retry.
        let pending: Option<Vec<u8>> = tx
            .query_row(
                "SELECT packet FROM native_group_outbox WHERE room=?1 AND epoch=?2 AND candidate IS NOT NULL",
                params![&room.0[..], epoch_value(group.epoch())?],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(packet) = pending
            && let TransitionIntent::Add { member, .. } = decode::<OutboundTransition>(packet)?
                .commit_envelope()
                .intent
            && member.account != group.anchor().owner
        {
            return Err(SdkError::Policy);
        }
        let sync = OrganizationSync::new(&group, local).map_err(sync_error)?;
        let encoded = sync.snapshot().map_err(sync_error)?;
        tx.execute(
            "INSERT INTO native_organization_sync(room,snapshot) VALUES(?1,?2)",
            params![&room.0[..], encoded.as_slice()],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn organization_sync(
        &self,
        room: ConversationId,
        local: TrustedLeaf<'_>,
    ) -> Result<OrganizationSync> {
        let group = row(self.db, room)?.active()?;
        let sync = load_sync(self.db, &group)?;
        sync.validate_context(&group, local).map_err(sync_error)?;
        Ok(sync)
    }

    /// Commit the new MLS sender ratchet, settings state and exact encrypted
    /// packet together. The operation token identifies a local retry.
    pub fn stage_organization_sync(
        &mut self,
        room: ConversationId,
        local: TrustedLeaf<'_>,
        operation: Digest,
        change: Change,
    ) -> Result<OrganizationPacket> {
        let intent = digest(&Zeroizing::new(encode(&change)?));
        self.stage_organization_intent(room, local, operation, intent, |_, _| Ok(change))
    }

    /// Keep a retry tied to the user's intent even when the delta, such as a
    /// pin toggle, is generated from the latest persisted organization state.
    pub(crate) fn stage_organization_intent(
        &mut self,
        room: ConversationId,
        local: TrustedLeaf<'_>,
        operation: Digest,
        intent: Digest,
        change: impl FnOnce(&Connection, &OrganizationSync) -> Result<Change>,
    ) -> Result<OrganizationPacket> {
        self.stage_organization_frame(
            room,
            local,
            operation,
            intent,
            SYNC_OUTBOX,
            |db, group, sync| {
                let change = change(db, sync)?;
                sync.seal(group, local, change).map_err(sync_error)
            },
        )
    }

    /// Explicit SDK transfer. The app does not schedule a snapshot or adopt a
    /// settings room merely by receiving an invitation.
    pub fn stage_organization_snapshot(
        &mut self,
        room: ConversationId,
        local: TrustedLeaf<'_>,
        target: MemberIdentity,
        request: Digest,
    ) -> Result<OrganizationPacket> {
        let intent = digest(&encode(&(
            "account_organization_snapshot_v1",
            target,
            request,
        ))?);
        self.stage_organization_frame(
            room,
            local,
            request,
            intent,
            SYNC_OUTBOX,
            |_, group, sync| {
                sync.seal_replica_snapshot(group, local, target, request)
                    .map_err(sync_error)
            },
        )
    }

    pub(crate) fn stage_organization_frame(
        &mut self,
        room: ConversationId,
        local: TrustedLeaf<'_>,
        operation: Digest,
        intent: Digest,
        outbox: OrganizationOutbox,
        seal: impl FnOnce(
            &Connection,
            &mut NativeGroup,
            &mut OrganizationSync,
        ) -> Result<ApplicationEnvelope>,
    ) -> Result<OrganizationPacket> {
        if operation == [0; 32] {
            return Err(SdkError::InvalidRequest);
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut group = row(&tx, room)?.active()?;
        let mut sync = load_sync(&tx, &group)?;
        sync.validate_context(&group, local).map_err(sync_error)?;
        let epoch = group.epoch();
        let OrganizationOutbox { load, insert } = outbox;
        let existing = tx
            .query_row(load, params![&room.0[..], &operation[..]], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                    row.get::<_, Vec<u8>>(3)?,
                ))
            })
            .optional()?;
        if let Some((old_epoch, old_intent, cipher, packet)) = existing {
            if old_intent != intent {
                return Err(SdkError::OperationConflict);
            }
            if old_epoch != epoch_value(epoch)? {
                return Err(SdkError::Policy);
            }
            return read_packet(room, epoch, cipher, packet);
        }
        let envelope = seal(&tx, &mut group, &mut sync)?;
        let ciphertext = digest(envelope.ciphertext());
        let bytes = encode(&envelope)?;
        save_pair(&tx, &group, &sync)?;
        tx.execute(
            insert,
            params![
                &room.0[..],
                epoch_value(epoch)?,
                &operation[..],
                &intent[..],
                &ciphertext[..],
                &bytes
            ],
        )?;
        tx.commit()?;
        Ok(OrganizationPacket {
            ciphertext,
            epoch,
            bytes,
        })
    }

    pub fn pending_organization_sync(
        &self,
        room: ConversationId,
        local: TrustedLeaf<'_>,
    ) -> Result<Vec<OrganizationPacket>> {
        let group = row(self.db, room)?.active()?;
        load_sync(self.db, &group)?
            .validate_context(&group, local)
            .map_err(sync_error)?;
        let epoch = group.epoch();
        let mut rows = self.db.prepare(
            "SELECT ciphertext,packet FROM native_organization_sync_outbox
             WHERE room=?1 AND epoch=?2 ORDER BY rowid",
        )?;
        rows.query_map(params![&room.0[..], epoch_value(epoch)?], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .map(|row| {
            let (cipher, packet) = row?;
            read_packet(room, epoch, cipher, packet)
        })
        .collect()
    }

    /// Commit receiver state only after the actual MLS sender is verified.
    /// The caller resolves the selected account's devices from its live ledger.
    pub fn receive_organization_sync(
        &mut self,
        local: TrustedLeaf<'_>,
        sender: TrustedLeaf<'_>,
        envelope: &ApplicationEnvelope,
    ) -> Result<Merged> {
        let receipt = digest(envelope.ciphertext());
        self.receive_organization_frame(local, sender, envelope, receipt, |group, sync| {
            sync.open(group, local, sender, envelope)
                .map_err(sync_error)
        })
    }

    /// Apply a snapshot only at the explicit request boundary. Normal v1 delta
    /// polling continues to accept delta frames alone.
    pub fn receive_organization_snapshot(
        &mut self,
        local: TrustedLeaf<'_>,
        sender: TrustedLeaf<'_>,
        request: Digest,
        envelope: &ApplicationEnvelope,
    ) -> Result<Merged> {
        let receipt = digest(&encode(&(
            "account_organization_snapshot_receipt_v1",
            request,
            digest(envelope.ciphertext()),
        ))?);
        self.receive_organization_frame(local, sender, envelope, receipt, |group, sync| {
            sync.open_replica_snapshot(group, local, sender, request, envelope)
                .map_err(sync_error)
        })
    }

    fn receive_organization_frame(
        &mut self,
        local: TrustedLeaf<'_>,
        sender: TrustedLeaf<'_>,
        envelope: &ApplicationEnvelope,
        receipt: Digest,
        open: impl FnOnce(&mut NativeGroup, &mut OrganizationSync) -> Result<Merged>,
    ) -> Result<Merged> {
        if sender.identity() != envelope.sender || sender.checkpoint != local.checkpoint {
            return Err(SdkError::Policy);
        }
        let room = envelope.anchor.room;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut group = row(&tx, room)?.active()?;
        let mut sync = load_sync(&tx, &group)?;
        sync.validate_context(&group, local).map_err(sync_error)?;
        let known = tx
            .query_row(
                "SELECT 1 FROM native_organization_sync_inbox WHERE room=?1 AND ciphertext=?2",
                params![&room.0[..], &receipt[..]],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if known {
            return Ok(Merged::Duplicate);
        }
        let received = open(&mut group, &mut sync)?;
        save_pair(&tx, &group, &sync)?;
        tx.execute(
            "INSERT INTO native_organization_sync_inbox(room,ciphertext) VALUES(?1,?2)",
            params![&room.0[..], &receipt[..]],
        )?;
        tx.commit()?;
        Ok(received)
    }
}

pub(crate) struct OrganizationRoute {
    pub anchor: GroupAnchor,
    pub epoch: u64,
    pub mailbox: Digest,
    pub secret: Zeroizing<Digest>,
    pub members: Vec<MemberIdentity>,
}
