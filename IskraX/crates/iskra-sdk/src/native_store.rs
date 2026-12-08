//! Durable native direct-room projection. The carrier here is a laboratory
//! Nostr event type for an isolated relay, not a public Marmot wire format.

use std::collections::BTreeMap;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use nostr::prelude::{Event, EventBuilder, FinalizeEvent, Keys, Kind, Timestamp};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use zeroize::Zeroizing;

use iskra_x_core::{
    accounts::{
        Digest, digest,
        native_leaf::{AuthorizedLeaf, LeafAttestation},
        registry::{Checkpoint, Ledger},
    },
    messages::{
        ActorId, Applied, ConversationId, EventId, MessageOperation, MessageRef, OutgoingStatus,
        Projection, ProjectionError, ReceiptPolicy, RelayEventId, VerifiedSender,
    },
    native_mls::{NativeMls, NativeMlsError},
};

use super::contacts::RoomAdmission;
use super::{Clock, SdkError, Store, contacts};

const CARRIER_KIND: Kind = Kind::Custom(26_104);
const MAX_EVENT: usize = 512 * 1024;
const MAX_KEY_PACKAGE: usize = 16 * 1024;
const MAX_LABEL: usize = 128;
type Result<T> = std::result::Result<T, SdkError>;

fn mls_error(error: NativeMlsError) -> SdkError {
    match error {
        NativeMlsError::Policy | NativeMlsError::Authority => SdkError::Policy,
        NativeMlsError::Frame => SdkError::InvalidRequest,
        NativeMlsError::Mls => SdkError::Mls,
        NativeMlsError::State => SdkError::Storage,
    }
}

fn projection_error(error: ProjectionError) -> SdkError {
    match error {
        ProjectionError::Scope | ProjectionError::Authority => SdkError::Policy,
        ProjectionError::Format | ProjectionError::Limit => SdkError::InvalidRequest,
        ProjectionError::OutboxConflict => SdkError::OperationConflict,
        ProjectionError::Snapshot => SdkError::Storage,
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustedRoomMember {
    pinned: Checkpoint,
    ledger: Ledger,
    attestation: Option<LeafAttestation>,
    package: Vec<u8>,
    name: String,
}

impl TrustedRoomMember {
    /// `pinned` comes from the independently authenticated account state,
    /// never from an application frame or a relay's claim about the sender.
    pub fn from_verified_account(
        pinned: Checkpoint,
        ledger: Ledger,
        attestation: LeafAttestation,
        package: Vec<u8>,
        name: String,
    ) -> Result<Self> {
        if name.trim().is_empty() || name.len() > MAX_LABEL || package.len() > MAX_KEY_PACKAGE {
            return Err(SdkError::InvalidRequest);
        }
        let member = Self {
            pinned,
            ledger,
            attestation: Some(attestation),
            package,
            name,
        };
        member.authorize()?;
        Ok(member)
    }

    fn authorize(&self) -> Result<AuthorizedLeaf> {
        self.attestation
            .as_ref()
            .ok_or(SdkError::Policy)?
            .verify(self.pinned, &self.package, &self.ledger)
            .map_err(|_| SdkError::Policy)
    }

    fn actor(&self) -> ActorId {
        ActorId(self.pinned.account)
    }

    fn update(
        &mut self,
        checkpoint: Checkpoint,
        ledger: Ledger,
        attestation: Option<LeafAttestation>,
    ) -> Result<()> {
        let state = ledger.extends(self.pinned).map_err(|_| SdkError::Policy)?;
        if state.checkpoint != checkpoint {
            return Err(SdkError::Policy);
        }
        if let Some(proof) = &attestation {
            proof
                .verify(checkpoint, &self.package, &ledger)
                .map_err(|_| SdkError::Policy)?;
        }
        self.pinned = checkpoint;
        self.ledger = ledger;
        self.attestation = attestation;
        Ok(())
    }
}

#[derive(Serialize)]
pub struct NativeRoomSummary {
    pub id: String,
    pub name: String,
    pub profile: &'static str,
    pub last_message: Option<NativeMessage>,
}

#[derive(Serialize)]
pub struct NativeMessage {
    pub id: String,
    pub text: Option<String>,
    pub timestamp_ms: i64,
    pub sender_id: String,
    pub sender_name: String,
    pub outgoing: bool,
    pub status: Option<&'static str>,
    pub edited: bool,
    pub deleted: bool,
    pub reply_to: Option<String>,
    pub reactions: Vec<NativeReaction>,
}

#[derive(Serialize)]
pub struct NativeReaction {
    pub emoji: String,
    pub count: usize,
    pub selected: bool,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct NativeSearchHit {
    pub room: String,
    pub message: String,
    pub text: String,
}

#[derive(Serialize)]
pub struct NativeContactState {
    room: String,
    peer: String,
    status: RoomAdmission,
    accepts_requests: bool,
}

pub struct PendingNativeEvent {
    room: ConversationId,
    relay: RelayEventId,
    bytes: Vec<u8>,
}

impl PendingNativeEvent {
    pub fn room(&self) -> ConversationId {
        self.room
    }
    pub fn relay_id(&self) -> RelayEventId {
        self.relay
    }
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

struct NativeRoomState {
    local: TrustedRoomMember,
    peer: TrustedRoomMember,
    projection: Projection,
}

fn encode(value: &impl Serialize) -> Result<Vec<u8>> {
    serde_json::to_vec(value).map_err(|_| SdkError::Storage)
}

fn decode<T: DeserializeOwned>(bytes: Vec<u8>) -> Result<T> {
    let bytes = Zeroizing::new(bytes);
    serde_json::from_slice(&bytes).map_err(|_| SdkError::Storage)
}

fn load_room(db: &Connection, room: ConversationId) -> Result<NativeRoomState> {
    let (local, peer, projection): (Vec<u8>, Vec<u8>, Vec<u8>) = db
        .query_row(
            "SELECT local,peer,projection FROM native_rooms WHERE id=?1",
            [&room.0[..]],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
        .ok_or(SdkError::UnknownRoom)?;
    let local: TrustedRoomMember = decode(local)?;
    let peer = decode(peer)?;
    let projection = Projection::restore(room, local.actor(), &Zeroizing::new(projection))
        .map_err(projection_error)?;
    Ok(NativeRoomState {
        local,
        peer,
        projection,
    })
}

fn load_mls(db: &Connection, room: ConversationId) -> Result<NativeMls> {
    let bytes = Zeroizing::new(
        db.query_row(
            "SELECT mls FROM native_rooms WHERE id=?1",
            [&room.0[..]],
            |row| row.get::<_, Vec<u8>>(0),
        )
        .optional()?
        .ok_or(SdkError::UnknownRoom)?,
    );
    let mls = NativeMls::restore(&bytes).map_err(mls_error)?;
    if mls.conversation() != room {
        return Err(SdkError::Policy);
    }
    Ok(mls)
}

fn save_projection(db: &Connection, room: ConversationId, projection: &Projection) -> Result<()> {
    let bytes = projection.snapshot().map_err(projection_error)?;
    db.execute(
        "UPDATE native_rooms SET projection=?1 WHERE id=?2",
        params![bytes.as_slice(), &room.0[..]],
    )?;
    Ok(())
}

fn save_mls(db: &Connection, room: ConversationId, mls: &NativeMls) -> Result<()> {
    let bytes = mls.snapshot().map_err(mls_error)?;
    db.execute(
        "UPDATE native_rooms SET mls=?1 WHERE id=?2",
        params![bytes.as_slice(), &room.0[..]],
    )?;
    Ok(())
}

fn index_text(
    db: &Connection,
    room: ConversationId,
    message: EventId,
    text: Option<&str>,
) -> Result<()> {
    let key = params![&room.0[..], &message.0[..]];
    db.execute(
        "DELETE FROM native_search WHERE rowid=(
            SELECT id FROM native_search_rows WHERE room=?1 AND message=?2)",
        key,
    )?;
    if let Some(text) = text {
        db.execute(
            "INSERT OR IGNORE INTO native_search_rows(room,message) VALUES (?1,?2)",
            key,
        )?;
        db.execute(
            "INSERT INTO native_search(rowid,body)
             SELECT id,?3 FROM native_search_rows WHERE room=?1 AND message=?2",
            params![&room.0[..], &message.0[..], text],
        )?;
    } else {
        db.execute(
            "DELETE FROM native_search_rows WHERE room=?1 AND message=?2",
            key,
        )?;
    }
    Ok(())
}

pub(super) fn migrate_search(db: &Connection) -> Result<()> {
    db.execute_batch(include_str!("native_search.sql"))?;
    let mut rooms = db.prepare("SELECT id,local,projection FROM native_rooms")?;
    let mut rows = rooms.query([])?;
    while let Some(row) = rows.next()? {
        let room = ConversationId(event_from_database(row.get(0)?)?.0);
        let local: TrustedRoomMember = decode(row.get(1)?)?;
        let snapshot = Zeroizing::new(row.get::<_, Vec<u8>>(2)?);
        let projection =
            Projection::restore(room, local.actor(), &snapshot).map_err(projection_error)?;
        for message in projection.messages() {
            if let Some(text) = message.text {
                index_text(db, room, message.reference.event, Some(text))?;
            }
        }
    }
    Ok(())
}

fn observe_time(
    db: &Connection,
    room: ConversationId,
    projection: &Projection,
    event: EventId,
    now: i64,
) -> Result<()> {
    if projection
        .messages()
        .iter()
        .any(|message| message.reference.event == event)
    {
        db.execute(
            "INSERT OR IGNORE INTO native_observed(room,message,timestamp_ms) VALUES(?1,?2,?3)",
            params![&room.0[..], &event.0[..], now],
        )?;
    }
    Ok(())
}

fn parse_carrier(bytes: &[u8]) -> Result<(Event, Vec<u8>)> {
    if bytes.len() > MAX_EVENT {
        return Err(SdkError::InvalidRequest);
    }
    let event: Event = serde_json::from_slice(bytes).map_err(|_| SdkError::InvalidRequest)?;
    if event.kind != CARRIER_KIND || !event.tags.is_empty() || event.verify().is_err() {
        return Err(SdkError::Policy);
    }
    let cipher = STANDARD
        .decode(event.content.as_bytes())
        .map_err(|_| SdkError::InvalidRequest)?;
    Ok((event, cipher))
}

fn stage_carrier(encrypted: &[u8], now: i64) -> Result<Event> {
    let timestamp = Timestamp::from(u64::try_from(now).unwrap_or_default() / 1000);
    EventBuilder::new(CARRIER_KIND, STANDARD.encode(encrypted))
        .custom_created_at(timestamp)
        .finalize(&Keys::generate())
        .map_err(|_| SdkError::Mls)
}

fn relay_from_database(value: Vec<u8>) -> Result<RelayEventId> {
    Ok(RelayEventId(
        value.try_into().map_err(|_| SdkError::Storage)?,
    ))
}

fn event_from_database(value: Vec<u8>) -> Result<EventId> {
    Ok(EventId(value.try_into().map_err(|_| SdkError::Storage)?))
}

impl<C: Clock> Store<C> {
    /// Install only a room already established through checked native
    /// creation or an authenticated Welcome.
    pub fn install_native_room(
        &mut self,
        mls: NativeMls,
        local: TrustedRoomMember,
        peer: TrustedRoomMember,
        receipts_enabled: bool,
    ) -> Result<ConversationId> {
        self.install_direct_room(mls, local, peer, receipts_enabled, false)
    }

    /// Only call after a Welcome has verified the pinned contact and exact member proofs.
    pub fn install_native_request(
        &mut self,
        mls: NativeMls,
        local: TrustedRoomMember,
        peer: TrustedRoomMember,
    ) -> Result<ConversationId> {
        self.install_direct_room(mls, local, peer, false, true)
    }

    fn install_direct_room(
        &mut self,
        mls: NativeMls,
        local: TrustedRoomMember,
        peer: TrustedRoomMember,
        receipts_enabled: bool,
        requested: bool,
    ) -> Result<ConversationId> {
        mls.validate_direct(&local.authorize()?, &peer.authorize()?)
            .map_err(mls_error)?;
        let room = mls.conversation();
        let receipts = if receipts_enabled {
            ReceiptPolicy::Direct { peer: peer.actor() }
        } else {
            ReceiptPolicy::Disabled
        };
        let projection = Projection::new(room, local.actor(), receipts);
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if contacts::blocked(&tx, peer.actor().0)? || requested && !contacts::allowed(&tx)? {
            return Err(SdkError::Policy);
        }
        let inserted = tx.execute(
            "INSERT OR IGNORE INTO native_rooms(id,local,peer,mls,projection) VALUES (?1,?2,?3,?4,?5)",
            params![&room.0[..], encode(&local)?, encode(&peer)?, mls.snapshot().map_err(mls_error)?.as_slice(),
                projection.snapshot().map_err(projection_error)?.as_slice()],
        )?;
        if inserted != 1 {
            return Err(SdkError::OperationConflict);
        }
        if requested {
            contacts::add_request(&tx, room)?;
        }
        tx.commit()?;
        Ok(room)
    }

    pub fn native_contact_state(&self, room: ConversationId) -> Result<NativeContactState> {
        let state = load_room(&self.db, room)?;
        let peer = state.peer.actor().0;
        Ok(NativeContactState {
            room: hex::encode(room.0),
            peer: hex::encode(peer),
            status: contacts::admission(&self.db, room, peer)?,
            accepts_requests: contacts::allowed(&self.db)?,
        })
    }

    pub(crate) fn native_peer_is_blocked(&self, peer: Digest) -> Result<bool> {
        contacts::blocked(&self.db, peer)
    }

    pub fn decide_native_request(
        &mut self,
        room: ConversationId,
        accept: bool,
    ) -> Result<NativeContactState> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let state = load_room(&tx, room)?;
        if contacts::admission(&tx, room, state.peer.actor().0)? != RoomAdmission::Pending {
            return Err(SdkError::Policy);
        }
        if accept {
            state.local.authorize()?;
            state.peer.authorize()?;
        }
        contacts::decide(&tx, room, accept)?;
        tx.commit()?;
        self.native_contact_state(room)
    }

    pub fn block_native_peer(
        &mut self,
        room: ConversationId,
        blocked: bool,
    ) -> Result<NativeContactState> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let state = load_room(&tx, room)?;
        let peer = state.peer.actor().0;
        if blocked && contacts::admission(&tx, room, peer)? == RoomAdmission::Pending {
            contacts::decide(&tx, room, false)?;
        }
        contacts::set_blocked(&tx, peer, blocked)?;
        tx.commit()?;
        self.native_contact_state(room)
    }

    pub fn allow_native_requests(
        &mut self,
        room: ConversationId,
        allowed: bool,
    ) -> Result<NativeContactState> {
        load_room(&self.db, room)?;
        contacts::set_allowed(&self.db, allowed)?;
        self.native_contact_state(room)
    }

    /// Update the accepted checkpoint for an established leaf. Absence of a
    /// current authorization (including revocation) stops sending and receiving.
    pub fn update_native_member(
        &mut self,
        room: ConversationId,
        checkpoint: Checkpoint,
        ledger: Ledger,
        attestation: Option<LeafAttestation>,
    ) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut state = load_room(&tx, room)?;
        if state.local.pinned.account == checkpoint.account {
            state.local.update(checkpoint, ledger, attestation)?;
            tx.execute(
                "UPDATE native_rooms SET local=?1 WHERE id=?2",
                params![encode(&state.local)?, &room.0[..]],
            )?;
        } else if state.peer.pinned.account == checkpoint.account {
            state.peer.update(checkpoint, ledger, attestation)?;
            tx.execute(
                "UPDATE native_rooms SET peer=?1 WHERE id=?2",
                params![encode(&state.peer)?, &room.0[..]],
            )?;
        } else {
            return Err(SdkError::Policy);
        }
        tx.commit()?;
        Ok(())
    }

    pub fn stage_native(
        &mut self,
        room: ConversationId,
        operation: &MessageOperation,
    ) -> Result<EventId> {
        let now = self.clock.millis();
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut state = load_room(&tx, room)?;
        if contacts::admission(&tx, room, state.peer.actor().0)? != RoomAdmission::Accepted {
            return Err(SdkError::Policy);
        }
        let local = state.local.authorize()?;
        let peer = state.peer.authorize()?;
        let message = operation
            .identity(room, state.local.actor())
            .map_err(projection_error)?;
        if let Some(existing) = tx
            .query_row(
                "SELECT message FROM native_outbox WHERE room=?1 AND nonce=?2",
                params![&room.0[..], &operation.nonce()[..]],
                |row| row.get(0),
            )
            .optional()?
        {
            let existing = event_from_database(existing)?;
            return if existing == message {
                Ok(existing)
            } else {
                Err(SdkError::OperationConflict)
            };
        }
        state
            .projection
            .validate_outgoing_target(operation)
            .map_err(projection_error)?;
        let mut mls = load_mls(&tx, room)?;
        let encrypted = mls
            .encrypt(
                &local,
                &peer,
                &operation.encode().map_err(projection_error)?,
            )
            .map_err(mls_error)?;
        let event = stage_carrier(&encrypted, now)?;
        let relay = RelayEventId(event.id.to_bytes());
        let changed = if operation.is_text() {
            let target = state
                .projection
                .queue_outgoing(operation.clone(), relay)
                .map_err(projection_error)?;
            observe_time(&tx, room, &state.projection, message, now)?;
            Some(target)
        } else {
            state
                .projection
                .ingest_with_text_change(
                    VerifiedSender::from_mls_member(room, state.local.actor()),
                    &operation.encode().map_err(projection_error)?,
                )
                .map_err(projection_error)?
                .1
        };
        if let Some(target) = changed {
            index_text(
                &tx,
                room,
                target.event,
                state.projection.visible_text(target),
            )?;
        }
        save_projection(&tx, room, &state.projection)?;
        save_mls(&tx, room, &mls)?;
        tx.execute(
            "INSERT INTO native_outbox(room,nonce,message,relay_event,event,status,displays_status,logical_time) VALUES (?1,?2,?3,?4,?5,0,?6,?7)",
            params![&room.0[..], &operation.nonce()[..], &message.0[..], &relay.0[..], encode(&event)?, operation.is_text(),
                i64::try_from(operation.logical_time()).map_err(|_| SdkError::InvalidRequest)?],
        )?;
        tx.commit()?;
        Ok(message)
    }

    pub fn native_logical_time(&self, room: ConversationId, nonce: Digest) -> Result<u64> {
        if let Some(existing) = self
            .db
            .query_row(
                "SELECT logical_time FROM native_outbox WHERE room=?1 AND nonce=?2",
                params![&room.0[..], &nonce[..]],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
        {
            return u64::try_from(existing).map_err(|_| SdkError::Storage);
        }
        let next: i64 = self.db.query_row(
            "SELECT 1 +
            (SELECT count(*) FROM native_outbox WHERE room=?1) +
            (SELECT count(*) FROM native_inbox WHERE room=?1)",
            [&room.0[..]],
            |row| row.get(0),
        )?;
        u64::try_from(next).map_err(|_| SdkError::Storage)
    }

    /// Ingest only verified relay envelopes whose application payload is
    /// authenticated by the currently authorized native MLS member.
    pub fn receive_native(&mut self, room: ConversationId, bytes: &[u8]) -> Result<bool> {
        let now = self.clock.millis();
        let (carrier, encrypted) = parse_carrier(bytes)?;
        let wire_hash = digest(&encrypted);
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let already = tx
            .query_row(
                "SELECT 1 FROM native_inbox WHERE room=?1 AND wire_hash=?2",
                params![&room.0[..], &wire_hash[..]],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        let own_echo = tx
            .query_row(
                "SELECT 1 FROM native_outbox WHERE room=?1 AND relay_event=?2",
                params![&room.0[..], &carrier.id.to_bytes()[..]],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if already || own_echo {
            return Ok(false);
        }
        let mut state = load_room(&tx, room)?;
        match contacts::admission(&tx, room, state.peer.actor().0)? {
            RoomAdmission::Accepted => {}
            RoomAdmission::Pending => {
                let count = tx.query_row(
                    "SELECT count(*) FROM native_inbox WHERE room=?1",
                    [&room.0[..]],
                    |row| row.get::<_, u32>(0),
                )?;
                if count >= 32 {
                    return Err(SdkError::Policy);
                }
            }
            RoomAdmission::Blocked | RoomAdmission::Declined => return Err(SdkError::Policy),
        }
        let local = state.local.authorize()?;
        let peer = state.peer.authorize()?;
        let mut mls = load_mls(&tx, room)?;
        let verified = mls.receive(&local, &peer, &encrypted).map_err(mls_error)?;
        let (sender, payload) = verified.projection_input();
        let (applied, changed) = state
            .projection
            .ingest_with_text_change(sender, payload)
            .map_err(projection_error)?;
        if let Applied::New(event) = applied {
            observe_time(&tx, room, &state.projection, event, now)?;
        }
        if let Some(target) = changed {
            index_text(
                &tx,
                room,
                target.event,
                state.projection.visible_text(target),
            )?;
        }
        save_projection(&tx, room, &state.projection)?;
        save_mls(&tx, room, &mls)?;
        tx.execute(
            "INSERT INTO native_inbox(room,wire_hash) VALUES(?1,?2)",
            params![&room.0[..], &wire_hash[..]],
        )?;
        tx.commit()?;
        Ok(matches!(applied, Applied::New(_)))
    }

    pub fn pending_native(&self, room: ConversationId) -> Result<Vec<PendingNativeEvent>> {
        // A send staged under revoked authority must remain in the outbox.
        let state = load_room(&self.db, room)?;
        if contacts::admission(&self.db, room, state.peer.actor().0)? != RoomAdmission::Accepted {
            return Ok(Vec::new());
        }
        state.local.authorize()?;
        state.peer.authorize()?;
        let mut query = self.db.prepare(
            "SELECT relay_event,event FROM native_outbox WHERE room=?1 AND status=0 ORDER BY rowid",
        )?;
        let rows = query.query_map([&room.0[..]], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.map(|row| {
            let (id, bytes) = row?;
            Ok(PendingNativeEvent {
                room,
                relay: relay_from_database(id)?,
                bytes,
            })
        })
        .collect()
    }

    /// Only call from a trusted relay adapter that parsed a positive ACK.
    /// Matching on the exact signed carrier ID cannot produce a read receipt.
    pub fn acknowledge_native(
        &mut self,
        room: ConversationId,
        relay: RelayEventId,
    ) -> Result<bool> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(id) = tx
            .query_row(
                "SELECT message FROM native_outbox WHERE room=?1 AND relay_event=?2 AND status!=1",
                params![&room.0[..], &relay.0[..]],
                |row| row.get(0),
            )
            .optional()?
        else {
            return Ok(false);
        };
        let mut state = load_room(&tx, room)?;
        let target = MessageRef {
            author: state.local.actor(),
            event: event_from_database(id)?,
        };
        state.projection.acknowledge(target, relay);
        save_projection(&tx, room, &state.projection)?;
        tx.execute(
            "UPDATE native_outbox SET status=1 WHERE room=?1 AND relay_event=?2",
            params![&room.0[..], &relay.0[..]],
        )?;
        tx.commit()?;
        Ok(true)
    }

    pub fn fail_native(&mut self, room: ConversationId, relay: RelayEventId) -> Result<bool> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some((id, displays_status)) = tx
            .query_row(
                "SELECT message,displays_status FROM native_outbox WHERE room=?1 AND relay_event=?2 AND status=0",
                params![&room.0[..], &relay.0[..]],
                |row| Ok((row.get(0)?,row.get::<_, bool>(1)?)),
            )
            .optional()?
        else {
            return Ok(false);
        };
        let mut state = load_room(&tx, room)?;
        let target = MessageRef {
            author: state.local.actor(),
            event: event_from_database(id)?,
        };
        if displays_status && !state.projection.fail_outbox(target, relay) {
            return Ok(false);
        }
        save_projection(&tx, room, &state.projection)?;
        tx.execute(
            "UPDATE native_outbox SET status=2 WHERE room=?1 AND relay_event=?2",
            params![&room.0[..], &relay.0[..]],
        )?;
        tx.commit()?;
        Ok(true)
    }

    pub fn retry_native(&mut self, room: ConversationId, id: EventId) -> Result<bool> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some((relay, displays_status)) = tx
            .query_row(
                "SELECT relay_event,displays_status FROM native_outbox WHERE room=?1 AND message=?2 AND status=2",
                params![&room.0[..], &id.0[..]],
                |row| Ok((row.get(0)?,row.get::<_, bool>(1)?)),
            )
            .optional()?
        else {
            return Ok(false);
        };
        let relay = relay_from_database(relay)?;
        let mut state = load_room(&tx, room)?;
        state.local.authorize()?;
        state.peer.authorize()?;
        let target = MessageRef {
            author: state.local.actor(),
            event: id,
        };
        if displays_status && !state.projection.retry_outbox(target, relay) {
            return Ok(false);
        }
        save_projection(&tx, room, &state.projection)?;
        tx.execute(
            "UPDATE native_outbox SET status=0 WHERE room=?1 AND relay_event=?2",
            params![&room.0[..], &relay.0[..]],
        )?;
        tx.commit()?;
        Ok(true)
    }

    pub fn native_message_target(
        &self,
        room: ConversationId,
        event: EventId,
    ) -> Result<MessageRef> {
        load_room(&self.db, room)?
            .projection
            .known_message(event)
            .ok_or(SdkError::InvalidRequest)
    }

    pub fn hide_native(&mut self, room: ConversationId, event: EventId) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut state = load_room(&tx, room)?;
        let target = state
            .projection
            .known_message(event)
            .ok_or(SdkError::InvalidRequest)?;
        state
            .projection
            .hide_local(target)
            .map_err(projection_error)?;
        index_text(&tx, room, target.event, None)?;
        save_projection(&tx, room, &state.projection)?;
        tx.commit()?;
        Ok(())
    }

    /// Full-text history search through the encrypted local database alone.
    pub fn search_native(&self, query: &str) -> Result<Vec<NativeSearchHit>> {
        if query.len() > 512 || query.contains('\0') {
            return Err(SdkError::InvalidRequest);
        }
        let words: Vec<_> = query
            .split_whitespace()
            .filter(|word| word.chars().any(char::is_alphanumeric))
            .collect();
        if words.is_empty() {
            return Ok(Vec::new());
        }
        if words.len() > 16 {
            return Err(SdkError::InvalidRequest);
        }
        // Quote all terms so user text is never interpreted as an FTS operator.
        let expression = words
            .iter()
            .map(|term| format!("\"{}\"*", term.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" AND ");
        let mut statement = self.db.prepare(
            "SELECT native_search_rows.room,native_search_rows.message,native_search.body
             FROM native_search JOIN native_search_rows ON native_search_rows.id=native_search.rowid
             WHERE native_search MATCH ?1 ORDER BY rank,native_search_rows.id DESC LIMIT 60",
        )?;
        let rows = statement.query_map([expression], |row| {
            Ok(NativeSearchHit {
                room: hex::encode(row.get::<_, Vec<u8>>(0)?),
                message: hex::encode(row.get::<_, Vec<u8>>(1)?),
                text: row.get(2)?,
            })
        })?;
        rows.collect::<rusqlite::Result<_>>().map_err(Into::into)
    }

    pub fn native_timeline(&self, room: ConversationId) -> Result<Vec<NativeMessage>> {
        let state = load_room(&self.db, room)?;
        let mut query = self
            .db
            .prepare("SELECT message,timestamp_ms FROM native_observed WHERE room=?1")?;
        let rows = query.query_map([&room.0[..]], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, i64>(1)?))
        })?;
        let mut timestamp = BTreeMap::new();
        for row in rows {
            let (event, time) = row?;
            timestamp.insert(event_from_database(event)?, time);
        }
        state
            .projection
            .messages()
            .into_iter()
            .map(|message| {
                let outgoing = message.reference.author == state.local.actor();
                let name = if outgoing {
                    &state.local.name
                } else {
                    &state.peer.name
                };
                let mut grouped: BTreeMap<&str, (usize, bool)> = BTreeMap::new();
                for (actor, emoji) in message.reactions {
                    let entry = grouped.entry(emoji).or_default();
                    entry.0 += 1;
                    entry.1 |= actor == state.local.actor();
                }
                Ok(NativeMessage {
                    id: hex::encode(message.reference.event.0),
                    text: message.text.map(str::to_owned),
                    timestamp_ms: *timestamp
                        .get(&message.reference.event)
                        .ok_or(SdkError::Storage)?,
                    sender_id: hex::encode(message.reference.author.0),
                    sender_name: name.clone(),
                    outgoing,
                    status: message.outgoing_status.map(|status| match status {
                        OutgoingStatus::Queued => "queued",
                        OutgoingStatus::Sent => "sent",
                        OutgoingStatus::Read => "read",
                        OutgoingStatus::Failed => "failed",
                    }),
                    edited: message.edited,
                    deleted: message.deleted,
                    reply_to: message.reply_to.map(|reply| hex::encode(reply.event.0)),
                    reactions: grouped
                        .into_iter()
                        .map(|(emoji, (count, selected))| NativeReaction {
                            emoji: emoji.to_owned(),
                            count,
                            selected,
                        })
                        .collect(),
                })
            })
            .collect()
    }

    pub fn native_rooms(&self) -> Result<Vec<NativeRoomSummary>> {
        let mut query = self
            .db
            .prepare("SELECT id,peer FROM native_rooms ORDER BY rowid")?;
        let rows = query.query_map([], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?;
        rows.map(|row| {
            let (id, peer) = row?;
            let room = ConversationId(id.try_into().map_err(|_| SdkError::Storage)?);
            let peer: TrustedRoomMember = decode(peer)?;
            Ok(NativeRoomSummary {
                id: hex::encode(room.0),
                name: peer.name,
                profile: "native",
                last_message: self.native_timeline(room)?.pop(),
            })
        })
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authenticated_request_acceptance_and_blocking_gate_native_ratchets() {
        use crate::native_fixture::install_pair_with_request;

        let directory = tempfile::tempdir().unwrap();
        let local_path = directory.path().join("local-request.sqlite3");
        let remote_path = directory.path().join("remote-request.sqlite3");
        let mut local = Store::open(&local_path, &[41; 32], FixedClock(2000)).unwrap();
        let mut remote = Store::open(&remote_path, &[42; 32], FixedClock(1000)).unwrap();
        let room = install_pair_with_request(&mut remote, &mut local, true).unwrap();
        assert!(local.native_contact_state(room).unwrap().status == RoomAdmission::Pending);
        assert!(matches!(
            local.stage_native(room, &text(44, 1, "not accepted")),
            Err(SdkError::Policy)
        ));
        assert!(local.pending_native(room).unwrap().is_empty());

        remote
            .stage_native(room, &text(45, 1, "verified request preview"))
            .unwrap();
        for event in remote.pending_native(room).unwrap() {
            assert!(local.receive_native(room, event.bytes()).unwrap());
            remote.acknowledge_native(room, event.relay_id()).unwrap();
        }
        assert_eq!(
            local.native_timeline(room).unwrap()[0].text.as_deref(),
            Some("verified request preview")
        );
        assert!(local.decide_native_request(room, true).unwrap().status == RoomAdmission::Accepted);
        assert!(
            local
                .stage_native(room, &text(46, 2, "accepted reply"))
                .is_ok()
        );
        local.block_native_peer(room, true).unwrap();
        drop(local);

        let mut local = Store::open(&local_path, &[41; 32], FixedClock(3000)).unwrap();
        assert!(local.native_contact_state(room).unwrap().status == RoomAdmission::Blocked);
        assert!(local.pending_native(room).unwrap().is_empty());
        remote
            .stage_native(room, &text(47, 2, "held by block"))
            .unwrap();
        let incoming = remote.pending_native(room).unwrap();
        assert!(matches!(
            local.receive_native(room, incoming[0].bytes()),
            Err(SdkError::Policy)
        ));
        local.block_native_peer(room, false).unwrap();
        assert!(local.receive_native(room, incoming[0].bytes()).unwrap());
        local.allow_native_requests(room, false).unwrap();
        assert!(matches!(
            install_pair_with_request(&mut remote, &mut local, true),
            Err(SdkError::Policy)
        ));
    }
    use crate::{Delivery, native_fixture::install_pair, storage::apply_key};
    use iskra_x_core::{Admission, Profile, messages::MessageAction};
    use tempfile::tempdir;

    struct FixedClock(i64);

    impl Clock for FixedClock {
        fn millis(&self) -> i64 {
            self.0
        }
    }

    fn text(nonce: u8, logical_time: u64, text: &str) -> MessageOperation {
        MessageOperation::new(
            [nonce; 32],
            logical_time,
            MessageAction::Text {
                text: text.into(),
                reply_to: None,
            },
        )
        .unwrap()
    }

    #[test]
    fn native_cipher_projection_and_outbox_survive_reopen() {
        let directory = tempdir().unwrap();
        let local_path = directory.path().join("first.sqlite3");
        let peer_path = directory.path().join("second.sqlite3");
        let mut local = Store::open(&local_path, &[3; 32], FixedClock(2000)).unwrap();
        let mut peer = Store::open(&peer_path, &[4; 32], FixedClock(3000)).unwrap();
        let room = install_pair(&mut local, &mut peer).unwrap();
        let operation = text(7, 1, "private text");
        let id = local.stage_native(room, &operation).unwrap();
        assert_eq!(local.stage_native(room, &operation), Ok(id));
        assert_eq!(
            local.stage_native(room, &text(7, 1, "other text")),
            Err(SdkError::OperationConflict)
        );
        let mut pending = local.pending_native(room).unwrap();
        assert_eq!(pending.len(), 1);
        let planned = pending.pop().unwrap();
        let (carrier, encrypted) = parse_carrier(planned.bytes()).unwrap();
        assert_ne!(carrier.id.to_bytes(), id.0);
        assert_ne!(digest(&encrypted), id.0);
        assert_ne!(carrier.id.to_bytes(), digest(&encrypted));
        assert!(!String::from_utf8_lossy(planned.bytes()).contains("private text"));
        assert_eq!(
            local.native_timeline(room).unwrap()[0].status,
            Some("queued")
        );
        assert_eq!(local.native_timeline(room).unwrap()[0].timestamp_ms, 2000);

        assert!(local.fail_native(room, planned.relay_id()).unwrap());
        assert!(local.pending_native(room).unwrap().is_empty());
        assert_eq!(
            local.native_timeline(room).unwrap()[0].status,
            Some("failed")
        );
        drop(local);
        drop(peer);
        let mut local = Store::open(&local_path, &[3; 32], FixedClock(9000)).unwrap();
        let mut peer = Store::open(&peer_path, &[4; 32], FixedClock(8000)).unwrap();
        assert_eq!(
            local.native_timeline(room).unwrap()[0].status,
            Some("failed")
        );
        assert!(local.retry_native(room, id).unwrap());
        assert_eq!(local.native_logical_time(room, [7; 32]), Ok(1));
        let pending = local.pending_native(room).unwrap();
        assert_eq!(pending[0].bytes(), planned.bytes());
        assert_eq!(pending[0].relay_id(), planned.relay_id());
        assert!(!local.acknowledge_native(room, RelayEventId(id.0)).unwrap());
        assert_eq!(
            local.native_timeline(room).unwrap()[0].status,
            Some("queued")
        );
        assert!(peer.receive_native(room, planned.bytes()).unwrap());
        assert_eq!(peer.native_timeline(room).unwrap()[0].timestamp_ms, 8000);
        assert_eq!(
            peer.native_timeline(room).unwrap()[0].text.as_deref(),
            Some("private text")
        );
        assert!(!peer.receive_native(room, planned.bytes()).unwrap());
        let rewrapped = stage_carrier(&encrypted, 9000).unwrap();
        assert_ne!(rewrapped.id, carrier.id);
        assert!(
            !peer
                .receive_native(room, &encode(&rewrapped).unwrap())
                .unwrap()
        );
        assert_eq!(peer.native_timeline(room).unwrap().len(), 1);

        assert!(local.acknowledge_native(room, planned.relay_id()).unwrap());
        assert_eq!(local.native_timeline(room).unwrap()[0].status, Some("sent"));
        let target = peer.native_message_target(room, id).unwrap();
        let operation = MessageOperation::new([8; 32], 2, MessageAction::Read { target }).unwrap();
        peer.stage_native(room, &operation).unwrap();
        let receipt = peer.pending_native(room).unwrap().pop().unwrap();
        assert!(local.receive_native(room, receipt.bytes()).unwrap());
        assert_eq!(local.native_timeline(room).unwrap()[0].status, Some("read"));
        assert!(!local.acknowledge_native(room, planned.relay_id()).unwrap());
        assert_eq!(local.native_timeline(room).unwrap()[0].status, Some("read"));
        assert_eq!(local.native_timeline(room).unwrap()[0].timestamp_ms, 2000);

        let receive_again = text(9, 3, "new message after receipt");
        local.stage_native(room, &receive_again).unwrap();
        let new_event = local.pending_native(room).unwrap().pop().unwrap();
        drop(peer);
        let mut peer = Store::open(&peer_path, &[4; 32], FixedClock(9500)).unwrap();
        assert!(!peer.receive_native(room, planned.bytes()).unwrap());
        assert!(peer.receive_native(room, new_event.bytes()).unwrap());
        assert_eq!(peer.native_timeline(room).unwrap().len(), 2);
    }

    #[test]
    fn native_projection_is_atomically_committed_and_requires_authority() {
        let directory = tempdir().unwrap();
        let mut local = Store::open(
            &directory.path().join("first.sqlite3"),
            &[5; 32],
            FixedClock(3000),
        )
        .unwrap();
        let mut peer = Store::open(
            &directory.path().join("second.sqlite3"),
            &[6; 32],
            FixedClock(4000),
        )
        .unwrap();
        let room = install_pair(&mut local, &mut peer).unwrap();
        let operation = text(21, 1, "committed once");
        local
            .db
            .execute_batch(
                "CREATE TEMP TRIGGER fail_native_out BEFORE INSERT ON native_outbox
             BEGIN SELECT RAISE(ABORT, 'outbox rolled back'); END;",
            )
            .unwrap();
        assert_eq!(local.stage_native(room, &operation), Err(SdkError::Storage));
        assert!(local.native_timeline(room).unwrap().is_empty());
        local
            .db
            .execute_batch("DROP TRIGGER fail_native_out;")
            .unwrap();
        local.stage_native(room, &operation).unwrap();
        let pending = local.pending_native(room).unwrap().pop().unwrap();

        let fake = stage_carrier(br#"{"sender":"first","text":"clear"}"#, 5000).unwrap();
        assert!(peer.receive_native(room, &encode(&fake).unwrap()).is_err());
        assert_eq!(
            peer.receive_native(room, br#"{"text":"clear"}"#),
            Err(SdkError::InvalidRequest)
        );
        assert!(peer.native_timeline(room).unwrap().is_empty());
        peer.db
            .execute_batch(
                "CREATE TEMP TRIGGER fail_native_in BEFORE INSERT ON native_inbox
             BEGIN SELECT RAISE(ABORT, 'inbox rolled back'); END;",
            )
            .unwrap();
        assert_eq!(
            peer.receive_native(room, pending.bytes()),
            Err(SdkError::Storage)
        );
        assert!(peer.native_timeline(room).unwrap().is_empty());
        peer.db
            .execute_batch("DROP TRIGGER fail_native_in;")
            .unwrap();
        assert!(peer.receive_native(room, pending.bytes()).unwrap());
        assert_eq!(peer.native_timeline(room).unwrap().len(), 1);

        let other = load_room(&peer.db, room).unwrap().peer;
        let mut wrong = other.pinned;
        wrong.head = [99; 32];
        assert_eq!(
            peer.update_native_member(room, wrong, other.ledger.clone(), None),
            Err(SdkError::Policy)
        );
        peer.update_native_member(room, other.pinned, other.ledger, None)
            .unwrap();
        assert_eq!(peer.native_timeline(room).unwrap().len(), 1);
        local
            .stage_native(room, &text(22, 2, "authorization is required"))
            .unwrap();
        let pending = local.pending_native(room).unwrap().pop().unwrap();
        assert_eq!(
            peer.receive_native(room, pending.bytes()),
            Err(SdkError::Policy)
        );
        assert_eq!(
            peer.stage_native(room, &text(23, 3, "not sent")),
            Err(SdkError::Policy)
        );
        assert_eq!(peer.native_timeline(room).unwrap().len(), 1);
    }

    #[test]
    fn native_mutations_converge_and_local_hides_stay_local() {
        let directory = tempdir().unwrap();
        let first = directory.path().join("first.sqlite3");
        let second = directory.path().join("second.sqlite3");
        let mut local = Store::open(&first, &[13; 32], FixedClock(2000)).unwrap();
        let mut peer = Store::open(&second, &[14; 32], FixedClock(3000)).unwrap();
        let room = install_pair(&mut local, &mut peer).unwrap();
        let id = local.stage_native(room, &text(51, 1, "original")).unwrap();
        let first_event = local.pending_native(room).unwrap().pop().unwrap();
        assert!(peer.receive_native(room, first_event.bytes()).unwrap());
        assert!(
            local
                .acknowledge_native(room, first_event.relay_id())
                .unwrap()
        );
        let target = peer.native_message_target(room, id).unwrap();
        let edit = MessageOperation::new(
            [52; 32],
            2,
            MessageAction::Edit {
                target,
                text: "new text".into(),
            },
        )
        .unwrap();
        assert_eq!(peer.stage_native(room, &edit), Err(SdkError::Policy));
        local.stage_native(room, &edit).unwrap();
        let editing = local.pending_native(room).unwrap().pop().unwrap();
        assert!(peer.receive_native(room, editing.bytes()).unwrap());
        assert!(local.acknowledge_native(room, editing.relay_id()).unwrap());
        assert!(peer.native_timeline(room).unwrap()[0].edited);
        assert_eq!(
            peer.native_timeline(room).unwrap()[0].text.as_deref(),
            Some("new text")
        );

        let reaction = MessageOperation::new(
            [53; 32],
            3,
            MessageAction::Reaction {
                target,
                emoji: "👩‍💻".into(),
                present: true,
            },
        )
        .unwrap();
        peer.stage_native(room, &reaction).unwrap();
        let reacting = peer.pending_native(room).unwrap().pop().unwrap();
        assert!(local.receive_native(room, reacting.bytes()).unwrap());
        assert!(peer.acknowledge_native(room, reacting.relay_id()).unwrap());
        assert!(!local.native_timeline(room).unwrap()[0].reactions[0].selected);
        assert!(peer.native_timeline(room).unwrap()[0].reactions[0].selected);

        peer.hide_native(room, id).unwrap();
        assert!(peer.pending_native(room).unwrap().is_empty());
        assert!(peer.native_timeline(room).unwrap().is_empty());
        assert_eq!(local.native_timeline(room).unwrap().len(), 1);

        let removal = MessageOperation::new([54; 32], 4, MessageAction::Delete { target }).unwrap();
        assert_eq!(peer.stage_native(room, &removal), Err(SdkError::Policy));
        let removed = local.stage_native(room, &removal).unwrap();
        assert_eq!(local.stage_native(room, &removal), Ok(removed));
        let deleting = local.pending_native(room).unwrap().pop().unwrap();
        assert!(peer.receive_native(room, deleting.bytes()).unwrap());
        assert!(local.acknowledge_native(room, deleting.relay_id()).unwrap());
        let late = MessageOperation::new(
            [55; 32],
            5,
            MessageAction::Edit {
                target,
                text: "cannot restore".into(),
            },
        )
        .unwrap();
        assert_eq!(
            local.stage_native(room, &late),
            Err(SdkError::InvalidRequest)
        );
        drop(local);
        drop(peer);

        let local = Store::open(&first, &[13; 32], FixedClock(4000)).unwrap();
        let mut peer = Store::open(&second, &[14; 32], FixedClock(5000)).unwrap();
        assert!(!peer.receive_native(room, first_event.bytes()).unwrap());
        assert!(!peer.receive_native(room, editing.bytes()).unwrap());
        assert!(peer.native_timeline(room).unwrap().is_empty());
        let rows = local.native_timeline(room).unwrap();
        assert!(rows[0].deleted);
        assert_eq!(rows[0].id, hex::encode(id.0));
        assert!(rows[0].text.is_none());
        assert!(rows[0].reactions.is_empty());
    }

    #[test]
    fn migration_preserves_existing_fixture_messages_and_outbox() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("legacy.sqlite3");
        let mut old = Store::open(&path, &[9; 32], FixedClock(7000)).unwrap();
        old.open_fixture_room("existing", "Earlier fixture", Profile::Native)
            .unwrap();
        old.stage(
            "existing",
            "first",
            "earlier text",
            &Admission::fixture(Profile::Native),
        )
        .unwrap();
        let before = old.messages("existing").unwrap();
        drop(old);
        let previous_schema = Connection::open(&path).unwrap();
        apply_key(&previous_schema, &[9; 32]).unwrap();
        super::super::remove_organization_and_group_tables_for_migration(&previous_schema).unwrap();
        previous_schema
            .execute_batch(
                "DROP TABLE native_room_preferences;
             DROP TABLE native_search;
             DROP TABLE native_search_rows;
             DROP TABLE native_observed;
             DROP TABLE native_outbox;
             DROP TABLE native_inbox;
             DROP TABLE native_rooms;
             PRAGMA user_version=1;",
            )
            .unwrap();
        drop(previous_schema);

        let after = Store::open(&path, &[9; 32], FixedClock(8000)).unwrap();
        assert_eq!(before, after.messages("existing").unwrap());
        assert_eq!(
            after.messages("existing").unwrap()[0].delivery,
            Delivery::Queued
        );
        assert_eq!(
            after
                .db
                .query_row("SELECT count(*) FROM outbox", [], |row| row
                    .get::<_, u32>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            after
                .db
                .pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))
                .unwrap(),
            super::super::VERSION
        );
        assert!(after.native_rooms().unwrap().is_empty());
    }

    #[test]
    fn native_full_text_index_migrates_and_tracks_only_visible_history() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("local.sqlite3");
        let mut local = Store::open(&path, &[17; 32], FixedClock(2000)).unwrap();
        let mut peer = Store::open(
            &directory.path().join("peer.sqlite3"),
            &[18; 32],
            FixedClock(3000),
        )
        .unwrap();
        let room = install_pair(&mut local, &mut peer).unwrap();
        let id = local
            .stage_native(room, &text(51, 1, "Café на Пресне"))
            .unwrap();
        let hidden = local
            .stage_native(room, &text(52, 2, "Скрытый текст"))
            .unwrap();
        local.hide_native(room, hidden).unwrap();
        super::super::remove_organization_and_group_tables_for_migration(&local.db).unwrap();
        local
            .db
            .execute_batch(
                "DROP TABLE native_room_preferences; DROP TABLE native_search;
             DROP TABLE native_search_rows; PRAGMA user_version=2;",
            )
            .unwrap();
        drop(local);

        let mut local = Store::open(&path, &[17; 32], FixedClock(2000)).unwrap();
        let results = local.search_native("CAFE прес").unwrap();
        assert_eq!(
            results,
            [NativeSearchHit {
                room: hex::encode(room.0),
                message: hex::encode(id.0),
                text: "Café на Пресне".into(),
            }]
        );
        assert!(local.search_native("Скрытый").unwrap().is_empty());
        assert!(local.search_native("cafe OR скрытый").unwrap().is_empty());
        assert!(local.search_native("\"( : *").unwrap().is_empty());

        let target = local.native_message_target(room, id).unwrap();
        let edit = MessageOperation::new(
            [53; 32],
            3,
            MessageAction::Edit {
                target,
                text: "Новая версия текста".into(),
            },
        )
        .unwrap();
        local.stage_native(room, &edit).unwrap();
        assert!(local.search_native("café").unwrap().is_empty());
        assert_eq!(
            local.search_native("версия").unwrap()[0].message,
            hex::encode(id.0)
        );

        let deletion =
            MessageOperation::new([54; 32], 4, MessageAction::Delete { target }).unwrap();
        local
            .db
            .execute_batch(
                "CREATE TEMP TRIGGER reject_outbox BEFORE INSERT ON native_outbox
            BEGIN SELECT RAISE(FAIL,'write failed'); END;",
            )
            .unwrap();
        assert_eq!(local.stage_native(room, &deletion), Err(SdkError::Storage));
        assert_eq!(local.search_native("версия").unwrap().len(), 1);
        local
            .db
            .execute_batch("DROP TRIGGER reject_outbox;")
            .unwrap();
        local.stage_native(room, &deletion).unwrap();
        assert!(local.search_native("версия").unwrap().is_empty());
        drop(local);
        let local = Store::open(&path, &[17; 32], FixedClock(2000)).unwrap();
        assert!(local.search_native("пресне").unwrap().is_empty());
        assert!(local.search_native("версия").unwrap().is_empty());
        assert!(local.search_native("скрытый").unwrap().is_empty());
    }
}
