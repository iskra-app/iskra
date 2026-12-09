use iskra_x_core::{
    attachment_message::AttachmentMessage,
    messages::{
        ActorId, Applied, ConversationId, EventId, MessageOperation, MessageRef, Projection,
        ProjectionError, ReceiptPolicy, RelayEventId, VerifiedSender,
    },
    native_mls::group::ApplicationEnvelope,
};
use nostr::prelude::Event;

use super::*;

const MAX_CARRIER_BYTES: usize = 2 * 1024 * 1024;

pub struct QueuedApplication {
    pub message: EventId,
    pub relay: RelayEventId,
    bytes: Vec<u8>,
}

impl QueuedApplication {
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

fn project_error(error: ProjectionError) -> SdkError {
    match error {
        ProjectionError::Scope | ProjectionError::Authority => SdkError::Policy,
        ProjectionError::Format | ProjectionError::Limit => SdkError::InvalidRequest,
        ProjectionError::OutboxConflict => SdkError::OperationConflict,
        ProjectionError::Snapshot => SdkError::Storage,
    }
}

fn read_id(value: Vec<u8>) -> Result<Digest> {
    value.try_into().map_err(|_| SdkError::Storage)
}

pub(super) fn initialize(db: &Connection, group: &NativeGroup) -> Result<()> {
    let room = group.anchor().room;
    let local = ActorId(group.local().account);
    let projection = Projection::new(room, local, ReceiptPolicy::Disabled);
    let state = projection.snapshot().map_err(project_error)?;
    db.execute(
        "INSERT INTO native_group_projection(room,account,state) VALUES(?1,?2,?3)",
        params![&room.0[..], &local.0[..], state.as_slice()],
    )?;
    Ok(())
}

pub(crate) fn load_projection(
    db: &Connection,
    room: ConversationId,
) -> Result<(ActorId, Projection)> {
    let (account, state) = db
        .query_row(
            "SELECT account,state FROM native_group_projection WHERE room=?1",
            [&room.0[..]],
            |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?)),
        )
        .optional()?
        .ok_or(SdkError::UnknownRoom)?;
    let account = ActorId(read_id(account)?);
    let view = Projection::restore(room, account, &Zeroizing::new(state)).map_err(project_error)?;
    Ok((account, view))
}

pub(super) fn persist_projection(
    db: &Connection,
    room: ConversationId,
    view: &Projection,
) -> Result<()> {
    let state = view.snapshot().map_err(project_error)?;
    db.execute(
        "UPDATE native_group_projection SET state=?1 WHERE room=?2",
        params![state.as_slice(), &room.0[..]],
    )?;
    Ok(())
}

pub(crate) fn migrate_attachments(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS native_group_attachments (
            room BLOB NOT NULL REFERENCES native_group_states(room),
            event_id BLOB NOT NULL CHECK(length(event_id)=32),
            author BLOB NOT NULL CHECK(length(author)=32),
            capsule BLOB NOT NULL CHECK(length(capsule) BETWEEN 1 AND 1024),
            PRIMARY KEY(room,event_id)
        ) STRICT;",
    )?;
    Ok(())
}

struct AttachmentChanges {
    created: Option<Zeroizing<Vec<u8>>>,
    removed: Option<MessageRef>,
}

impl AttachmentChanges {
    fn from(operation: &MessageOperation) -> Result<Self> {
        let created = operation
            .attachment()
            .map(AttachmentMessage::encode_for_mls)
            .transpose()
            .map_err(|_| SdkError::InvalidRequest)?;
        Ok(Self {
            created,
            removed: operation.deletion_target(),
        })
    }

    fn persist(
        self,
        db: &Connection,
        room: ConversationId,
        reference: MessageRef,
        projection: &Projection,
    ) -> Result<()> {
        if let Some(target) = self.removed {
            db.execute(
                "DELETE FROM native_group_attachments WHERE room=?1 AND event_id=?2 AND author=?3",
                params![&room.0[..], &target.event.0[..], &target.author.0[..]],
            )?;
        }
        if let Some(capsule) = self.created
            && projection.visible_attachment(reference).is_some()
        {
            db.execute(
                "INSERT INTO native_group_attachments VALUES(?1,?2,?3,?4)",
                params![
                    &room.0[..],
                    &reference.event.0[..],
                    &reference.author.0[..],
                    capsule.as_slice()
                ],
            )?;
        }
        Ok(())
    }
}

pub(crate) fn migrate_regular_group_carriers(db: &Connection) -> Result<()> {
    use crate::native_delivery::upgrade_stored_group_carrier;

    let pending = {
        let mut query = db.prepare("SELECT rowid,room,message,relay_event,event,displays_status FROM native_group_app_outbox WHERE status=0")?;
        query
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                    row.get::<_, Vec<u8>>(3)?,
                    row.get::<_, Vec<u8>>(4)?,
                    row.get::<_, bool>(5)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (row, room, message, relay, wire, displays_status) in pending {
        let event: Event = serde_json::from_slice(&wire).map_err(|_| SdkError::Storage)?;
        let previous = RelayEventId(read_id(relay)?);
        if event.id.to_bytes() != previous.0 {
            return Err(SdkError::Storage);
        }
        let Some(replacement) = upgrade_stored_group_carrier(&event)? else {
            continue;
        };
        let next = RelayEventId(replacement.id.to_bytes());
        if displays_status {
            let room = ConversationId(read_id(room)?);
            let (_, mut projection) = load_projection(db, room)?;
            let target = projection
                .known_message(EventId(read_id(message)?))
                .ok_or(SdkError::Storage)?;
            if !projection.replace_queued_carrier(target, previous, next) {
                return Err(SdkError::Storage);
            }
            persist_projection(db, room, &projection)?;
        }
        let bytes = serde_json::to_vec(&replacement).map_err(|_| SdkError::Storage)?;
        db.execute(
            "UPDATE native_group_app_outbox SET relay_event=?1,event=?2 WHERE rowid=?3",
            params![&next.0[..], bytes, row],
        )?;
    }
    Ok(())
}

pub(super) fn persist_ratchet(db: &Connection, group: &NativeGroup) -> Result<()> {
    let state = group.snapshot().map_err(map_mls)?;
    db.execute(
        "UPDATE native_group_states SET state=?1 WHERE room=?2 AND epoch=?3",
        params![
            state.as_slice(),
            &group.anchor().room.0[..],
            epoch_value(group.epoch())?
        ],
    )?;
    Ok(())
}

/// Retire queued application ciphertext from superseded epochs. The durable
/// projection preserves the delivery failure and the original message ID.
pub(super) fn retire_epoch(
    db: &Connection,
    room: ConversationId,
    current_epoch: u64,
) -> Result<()> {
    let epoch = epoch_value(current_epoch)?;
    let mut statement = db.prepare(
        "SELECT message,relay_event FROM native_group_app_outbox
         WHERE room=?1 AND epoch<?2 AND status=0 AND displays_status=1",
    )?;
    let affected = statement
        .query_map(params![&room.0[..], epoch], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !affected.is_empty() {
        let (author, mut projection) = load_projection(db, room)?;
        for (message, event) in affected {
            let target = MessageRef {
                author,
                event: EventId(read_id(message)?),
            };
            projection.fail_outbox(target, RelayEventId(read_id(event)?));
        }
        persist_projection(db, room, &projection)?;
    }
    db.execute(
        "UPDATE native_group_app_outbox SET status=2 WHERE room=?1 AND epoch<?2 AND status=0",
        params![&room.0[..], epoch],
    )?;
    Ok(())
}

impl GroupStore<'_> {
    pub fn projection(&self, room: ConversationId) -> Result<Projection> {
        Ok(load_projection(self.db, room)?.1)
    }

    pub fn visible_attachment(
        &self,
        room: ConversationId,
        event: EventId,
        local: TrustedLeaf<'_>,
    ) -> Result<AttachmentMessage> {
        super::organization_sync_store::require_chat_room(self.db, room)?;
        super::direct::require_contact(self.db, room)?;
        row(self.db, room)?
            .active()?
            .validate_local(local)
            .map_err(map_mls)?;
        let projection = self.projection(room)?;
        let target = projection
            .known_message(event)
            .ok_or(SdkError::InvalidRequest)?;
        let expected = projection
            .visible_attachment(target)
            .ok_or(SdkError::Policy)?;
        let data = self.db.query_row(
            "SELECT capsule FROM native_group_attachments WHERE room=?1 AND event_id=?2 AND author=?3",
            params![&room.0[..], &event.0[..], &target.author.0[..]],
            |row| row.get::<_,Vec<u8>>(0),
        ).optional()?.ok_or(SdkError::Storage)?;
        let decoded =
            AttachmentMessage::decode_mls(&Zeroizing::new(data)).map_err(|_| SdkError::Storage)?;
        if decoded.metadata() != *expected {
            return Err(SdkError::Storage);
        }
        Ok(decoded)
    }

    pub fn application_route(
        &self,
        room: ConversationId,
        local: TrustedLeaf<'_>,
    ) -> Result<(Digest, Zeroizing<Digest>)> {
        let group = row(self.db, room)?.active()?;
        super::direct::require_contact(self.db, room)?;
        group.validate_local(local).map_err(map_mls)?;
        group.application_route().map_err(map_mls)
    }

    /// Build a carrier locally, commit both ciphertext and MLS ratchet, then
    /// return the exact signed bytes to the caller for publication.
    pub fn stage_application(
        &mut self,
        room: ConversationId,
        actor: TrustedLeaf<'_>,
        operation: &MessageOperation,
        build: impl FnOnce(&ApplicationEnvelope) -> Result<Event>,
    ) -> Result<QueuedApplication> {
        self.stage_application_observed(room, actor, operation, build, |_, _| Ok(()))
    }

    pub(crate) fn stage_application_observed(
        &mut self,
        room: ConversationId,
        actor: TrustedLeaf<'_>,
        operation: &MessageOperation,
        build: impl FnOnce(&ApplicationEnvelope) -> Result<Event>,
        observe: impl FnOnce(&Connection, EventId) -> Result<()>,
    ) -> Result<QueuedApplication> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        super::organization_sync_store::require_chat_room(&tx, room)?;
        super::direct::require_contact(&tx, room)?;
        let mut group = row(&tx, room)?.active()?;
        if group
            .peer_account()
            .is_some_and(|peer| !group.members().any(|member| member.account == peer))
        {
            return Err(SdkError::Policy);
        }
        group.validate_local(actor).map_err(map_mls)?;
        let (local, mut projection) = load_projection(&tx, room)?;
        let message = operation.identity(room, local).map_err(project_error)?;
        if let Some((id, relay, bytes, status)) = tx
            .query_row(
                "SELECT message,relay_event,event,status FROM native_group_app_outbox
             WHERE room=?1 AND nonce=?2",
                params![&room.0[..], &operation.nonce()[..]],
                |row| {
                    Ok((
                        row.get::<_, Vec<u8>>(0)?,
                        row.get::<_, Vec<u8>>(1)?,
                        row.get::<_, Vec<u8>>(2)?,
                        row.get::<_, i64>(3)?,
                    ))
                },
            )
            .optional()?
        {
            if EventId(read_id(id)?) != message {
                return Err(SdkError::OperationConflict);
            }
            if status == 2 {
                return Err(SdkError::Policy);
            }
            return Ok(QueuedApplication {
                message,
                relay: RelayEventId(read_id(relay)?),
                bytes,
            });
        }
        projection
            .validate_outgoing_target(operation)
            .map_err(project_error)?;
        let payload = Zeroizing::new(operation.encode().map_err(project_error)?);
        let envelope = group.seal_application(actor, &payload).map_err(map_mls)?;
        let event = build(&envelope)?;
        event.verify().map_err(|_| SdkError::Policy)?;
        let relay = RelayEventId(event.id.to_bytes());
        let bytes = encode(&event)?;
        if bytes.len() > MAX_CARRIER_BYTES {
            return Err(SdkError::InvalidRequest);
        }
        let changed = if operation.creates_message() {
            Some(
                projection
                    .queue_outgoing(operation.clone(), relay)
                    .map_err(project_error)?,
            )
        } else {
            projection
                .ingest_with_text_change(VerifiedSender::from_mls_member(room, local), &payload)
                .map_err(project_error)?
                .1
        };
        if let Some(target) = changed {
            super::search::reindex(&tx, room, target, &projection)?;
        }
        AttachmentChanges::from(operation)?.persist(
            &tx,
            room,
            MessageRef {
                author: local,
                event: message,
            },
            &projection,
        )?;
        persist_ratchet(&tx, &group)?;
        persist_projection(&tx, room, &projection)?;
        tx.execute(
            "INSERT INTO native_group_app_outbox(room,epoch,nonce,message,relay_event,event,status,displays_status)
             VALUES(?1,?2,?3,?4,?5,?6,0,?7)",
            params![&room.0[..], epoch_value(group.epoch())?, &operation.nonce()[..], &message.0[..],
                    &relay.0[..], &bytes, operation.creates_message()],
        )?;
        if operation.is_read() {
            super::direct::record_receipt(&tx, room, operation.nonce())?;
        }
        observe(&tx, message)?;
        tx.commit()?;
        Ok(QueuedApplication {
            message,
            relay,
            bytes,
        })
    }

    pub fn pending_application(
        &self,
        room: ConversationId,
        actor: TrustedLeaf<'_>,
    ) -> Result<Vec<QueuedApplication>> {
        super::organization_sync_store::require_chat_room(self.db, room)?;
        super::direct::require_contact(self.db, room)?;
        let group = row(self.db, room)?.active()?;
        group.validate_local(actor).map_err(map_mls)?;
        let mut statement = self.db.prepare(
            "SELECT message,relay_event,event FROM native_group_app_outbox
             WHERE room=?1 AND epoch=?2 AND status=0 ORDER BY rowid",
        )?;
        let rows =
            statement.query_map(params![&room.0[..], epoch_value(group.epoch())?], |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get(2)?,
                ))
            })?;
        rows.map(|row| {
            let (message, relay, bytes) = row?;
            Ok(QueuedApplication {
                message: EventId(read_id(message)?),
                relay: RelayEventId(read_id(relay)?),
                bytes,
            })
        })
        .collect()
    }

    pub fn ingest_application(
        &mut self,
        actor: TrustedLeaf<'_>,
        envelope: &ApplicationEnvelope,
    ) -> Result<bool> {
        self.ingest_application_observed(actor, envelope, |_, _| Ok(()))
    }

    pub(crate) fn ingest_application_observed(
        &mut self,
        actor: TrustedLeaf<'_>,
        envelope: &ApplicationEnvelope,
        observe: impl FnOnce(&Connection, EventId) -> Result<()>,
    ) -> Result<bool> {
        let room = envelope.anchor.room;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        super::organization_sync_store::require_chat_room(&tx, room)?;
        super::direct::require_contact(&tx, room)?;
        let mut group = row(&tx, room)?.active()?;
        let wire_hash = digest(envelope.ciphertext());
        if tx
            .query_row(
                "SELECT 1 FROM native_group_app_seen WHERE room=?1 AND wire_hash=?2",
                params![&room.0[..], &wire_hash[..]],
                |_| Ok(()),
            )
            .optional()?
            .is_some()
        {
            return Ok(false);
        }
        let admitted = group.open_application(actor, envelope).map_err(map_mls)?;
        let (sender, bytes) = admitted.projection_input();
        let (_, mut projection) = load_projection(&tx, room)?;
        let operation = MessageOperation::decode(bytes).map_err(project_error)?;
        let attachments = AttachmentChanges::from(&operation)?;
        let (applied, changed) = projection
            .ingest_operation_with_text_change(sender, operation)
            .map_err(project_error)?;
        if let Some(target) = changed {
            super::search::reindex(&tx, room, target, &projection)?;
        }
        if let Applied::New(event) = applied {
            attachments.persist(
                &tx,
                room,
                MessageRef {
                    author: ActorId(actor.leaf.account()),
                    event,
                },
                &projection,
            )?;
        }
        persist_ratchet(&tx, &group)?;
        persist_projection(&tx, room, &projection)?;
        tx.execute(
            "INSERT INTO native_group_app_seen(room,wire_hash) VALUES(?1,?2)",
            params![&room.0[..], &wire_hash[..]],
        )?;
        if let Applied::New(id) = applied
            && projection.known_message(id).is_some()
        {
            observe(&tx, id)?;
        }
        tx.commit()?;
        Ok(matches!(applied, Applied::New(_)))
    }

    /// Apply a positive ACK parsed by the selected transport. Application
    /// receipts are independent and require an opted-in direct conversation.
    pub fn acknowledge_application(
        &mut self,
        room: ConversationId,
        relay: RelayEventId,
    ) -> Result<bool> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        super::organization_sync_store::require_chat_room(&tx, room)?;
        let Some((id, tracks_status)) = tx
            .query_row(
                "SELECT message,displays_status FROM native_group_app_outbox
             WHERE room=?1 AND relay_event=?2 AND status=0",
                params![&room.0[..], &relay.0[..]],
                |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, bool>(1)?)),
            )
            .optional()?
        else {
            return Ok(false);
        };
        if tracks_status {
            let (author, mut projection) = load_projection(&tx, room)?;
            let target = MessageRef {
                author,
                event: EventId(read_id(id)?),
            };
            projection.acknowledge(target, relay);
            persist_projection(&tx, room, &projection)?;
        }
        tx.execute(
            "UPDATE native_group_app_outbox SET status=1 WHERE room=?1 AND relay_event=?2",
            params![&room.0[..], &relay.0[..]],
        )?;
        tx.execute(
            "DELETE FROM native_group_retries WHERE room=?1 AND nonce=(
               SELECT nonce FROM native_group_app_outbox WHERE room=?1 AND relay_event=?2)",
            params![&room.0[..], &relay.0[..]],
        )?;
        tx.commit()?;
        Ok(true)
    }
}
