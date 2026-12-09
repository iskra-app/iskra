//! Provisional WSS transport for owner-endorsed closed-channel posts.
//!
//! The single outer `g` tag is an opaque locator for one channel checkpoint.
//! The event body wraps the version, proof, endorsement and post ciphertext
//! in a second encryption layer. Relays see frame size, time and the locator.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use iskra_x_core::accounts::{channel::PublicationMailbox, delivery::MAX_DELIVERY_BYTES};
use nostr::prelude::{Event, EventBuilder, FinalizeEvent, Kind, Tag, Timestamp};

use super::{publication, *};
use crate::{RelayFailure, relay_pool::AuthenticatedRelay};

// NIP-01 regular range. This experimental allocation has no public alias.
const KIND: Kind = Kind::Custom(9_107);
const WIRE_VERSION: u8 = 1;
const MAX_EVENT_CONTENT: usize = (MAX_DELIVERY_BYTES + 40).div_ceil(3) * 4;
const MAX_POST_CONTENT: usize = (MAX_CLEAR_BYTES + 40).div_ceil(3) * 4;

#[derive(Clone, Copy)]
pub struct ChannelRelay<'a> {
    pub relay: &'a dyn AuthenticatedRelay,
    pub now: &'a dyn Fn() -> ChannelTime,
    pub cancelled: &'a dyn Fn() -> bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChannelDelivery {
    Published,
    AlreadyAcknowledged,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ChannelSync {
    pub accepted: usize,
    pub known: usize,
    pub deferred: usize,
    pub rejected: usize,
}

enum Received {
    Accepted,
    Known,
    Deferred,
    Rejected,
}

#[derive(Clone, Copy)]
struct Scope {
    member: MemberIdentity,
    checkpoint: Checkpoint,
}

impl Scope {
    fn selected(self, account: u64) -> bool {
        with_selected_native(account, |identity| {
            local(&identity).is_ok_and(|m| m == self.member)
        })
        .unwrap_or(false)
    }

    fn check(self, state: &ChannelState, member: MemberIdentity, now: ChannelTime) -> Result<()> {
        if self.member != member || self.checkpoint != state.head.checkpoint() {
            return Err(ChannelError::Checkpoint.into());
        }
        state.require_current(now)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Payload<P, E> {
    version: u8,
    proof: P,
    endorsement: E,
    ciphertext: String,
}

impl ChannelStore {
    /// Queue the exact signed WSS event before any I/O. Only the current
    /// owner, with an endorsed post in their local store, can use this route.
    pub fn deliver_publication(
        &mut self,
        account: u64,
        channel: ChannelId,
        id: PostId,
        io: ChannelRelay<'_>,
    ) -> Result<ChannelDelivery> {
        if (io.cancelled)() {
            return Err(RelayFailure::Cancelled.into());
        }
        let now = (io.now)();
        let (scope, event) = self.selected(account, |db, _, member| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let state = require_channel(&tx, channel)?;
            let packet = owner_release(&tx, &state, id)?;
            let checkpoint = state.head.checkpoint();
            let mailbox = state.head.publication_mailbox(&state.key)?;
            let event = load_or_queue(&tx, &mailbox, checkpoint.channel, id, &packet, now.unix)?;
            tx.commit()?;
            Ok((Scope { member, checkpoint }, event))
        })?;
        let Some(event) = event else {
            return Ok(ChannelDelivery::AlreadyAcknowledged);
        };
        let cancelled = || (io.cancelled)() || !scope.selected(account);
        io.relay.publish_event(&event, &cancelled)?;
        if cancelled() {
            return Err(RelayFailure::Cancelled.into());
        }
        let now = (io.now)();
        self.selected(account, |db, _, member| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let state = require_channel(&tx, channel)?;
            scope.check(&state, member, now)?;
            owner_release(&tx, &state, id)?;
            let changed = tx.execute(
                "UPDATE channel_relay_outbox SET acknowledged=1
                 WHERE channel=?1 AND post=?2 AND event_id=?3 AND acknowledged=0",
                params![&channel.0[..], &id.0[..], &event.id.to_bytes()[..]],
            )?;
            if changed != 1 {
                return Err(SdkError::Storage.into());
            }
            tx.commit()?;
            Ok(ChannelDelivery::Published)
        })
    }

    /// Read one bounded relay snapshot for the current admitted channel
    /// head. Only independently authenticated and endorsed posts can mutate
    /// the local feed. A deferred edit may need an earlier snapshot.
    pub fn sync_publications(
        &mut self,
        account: u64,
        channel: ChannelId,
        since: u64,
        io: ChannelRelay<'_>,
    ) -> Result<ChannelSync> {
        if (io.cancelled)() {
            return Err(RelayFailure::Cancelled.into());
        }
        let now = (io.now)();
        let (scope, mailbox) = self.selected(account, |db, _, member| {
            let state = require_channel(db, channel)?;
            state.require_current(now)?;
            let checkpoint = state.head.checkpoint();
            let mailbox = state.head.publication_mailbox(&state.key)?;
            Ok((Scope { member, checkpoint }, mailbox))
        })?;
        let cancelled = || (io.cancelled)() || !scope.selected(account);
        let events =
            io.relay
                .group_history(&mailbox.address(), KIND, Timestamp::from(since), &cancelled)?;
        let check_scope = |store: &mut Self| {
            if cancelled() {
                return Err(RelayFailure::Cancelled.into());
            }
            let now = (io.now)();
            store.selected(account, |db, _, member| {
                scope.check(&require_channel(db, channel)?, member, now)
            })
        };
        check_scope(self)?;
        let mut result = ChannelSync::default();
        for event in events {
            if (io.cancelled)() {
                return Err(RelayFailure::Cancelled.into());
            }
            let Ok(packet) = unseal(&mailbox, &event) else {
                result.rejected += 1;
                continue;
            };
            let now = (io.now)();
            let applied = self.selected(account, |db, _, member| {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let mut state = require_channel(&tx, channel)?;
                scope.check(&state, member, now)?;
                let observed = match publication::apply(&tx, &mut state, &packet) {
                    Ok((_, Observed::Accepted)) => Received::Accepted,
                    Ok((_, Observed::Known)) => Received::Known,
                    Ok((_, Observed::Conflict)) => return Err(ChannelError::Fork.into()),
                    Err(ChannelStoreError::Channel(ChannelError::PostRevision)) => {
                        return Ok(Received::Deferred);
                    }
                    Err(ChannelStoreError::Channel(
                        ChannelError::Authority
                        | ChannelError::Authentication
                        | ChannelError::Checkpoint
                        | ChannelError::Format
                        | ChannelError::Limit,
                    )) => return Ok(Received::Rejected),
                    Err(error) => return Err(error),
                };
                tx.commit()?;
                Ok(observed)
            })?;
            match applied {
                Received::Accepted => result.accepted += 1,
                Received::Known => result.known += 1,
                Received::Deferred => result.deferred += 1,
                Received::Rejected => result.rejected += 1,
            }
        }
        check_scope(self)?;
        Ok(result)
    }
}

fn owner_release(db: &Connection, state: &ChannelState, id: PostId) -> Result<ClosedPublication> {
    if state.owner.is_none() {
        return Err(ChannelError::Authority.into());
    }
    let packet = publication::stored_packet(db, state.head.checkpoint().channel, id)?
        .ok_or(SdkError::InvalidRequest)?;
    if packet.endorsement.is_none() {
        return Err(ChannelError::Authority.into());
    }
    let action = publication::check_packet_id(state, &packet, id)?;
    publication::check_retry(state, &packet, id, action)?;
    Ok(packet)
}

fn load_or_queue(
    db: &Connection,
    mailbox: &PublicationMailbox,
    channel: ChannelId,
    id: PostId,
    packet: &ClosedPublication,
    now: u64,
) -> Result<Option<Event>> {
    let stored = db.query_row(
        "SELECT event_id,event,acknowledged FROM channel_relay_outbox WHERE channel=?1 AND post=?2",
        params![&channel.0[..], &id.0[..]],
        |row| Ok((row.get::<_, Digest>(0)?, row.get::<_, Vec<u8>>(1)?, row.get::<_, bool>(2)?)),
    ).optional()?;
    if let Some((event_id, raw, acknowledged)) = stored {
        let event: Event = decode(raw)?;
        if event.id.to_bytes() != event_id || !valid_outer(mailbox, &event) {
            return Err(SdkError::Storage.into());
        }
        return Ok((!acknowledged).then_some(event));
    }
    let event = seal(mailbox, packet, now)?;
    db.execute(
        "INSERT INTO channel_relay_outbox VALUES(?1,?2,?3,?4,0)",
        params![
            &channel.0[..],
            &id.0[..],
            &event.id.to_bytes()[..],
            encode(&event)?.as_slice()
        ],
    )?;
    Ok(Some(event))
}

fn seal(mailbox: &PublicationMailbox, post: &ClosedPublication, now: u64) -> Result<Event> {
    let payload = Payload {
        version: WIRE_VERSION,
        proof: &post.proof,
        endorsement: post.endorsement.as_ref().ok_or(ChannelError::Authority)?,
        ciphertext: STANDARD.encode(&post.cipher),
    };
    let ciphertext = mailbox.seal(&encode(&payload)?)?;
    let tag = Tag::parse(["g", &hex::encode(mailbox.address())]).map_err(|_| SdkError::Storage)?;
    Ok(EventBuilder::new(KIND, STANDARD.encode(ciphertext))
        .tag(tag)
        .custom_created_at(Timestamp::from(now))
        .finalize(&Keys::generate())
        .map_err(|_| SdkError::Policy)?)
}

fn valid_outer(mailbox: &PublicationMailbox, event: &Event) -> bool {
    let address = hex::encode(mailbox.address());
    event.kind == KIND
        && event.content.len() <= MAX_EVENT_CONTENT
        && event.tags.len() == 1
        && event
            .tags
            .iter()
            .any(|tag| matches!(tag.as_slice(), [name, value] if name == "g" && *value == address))
        && event.verify().is_ok()
}

fn unseal(mailbox: &PublicationMailbox, event: &Event) -> Result<ClosedPublication> {
    if !valid_outer(mailbox, event) {
        return Err(ChannelError::Authentication.into());
    }
    let sealed = STANDARD
        .decode(&event.content)
        .map_err(|_| ChannelError::Format)?;
    let clear = mailbox.open(&sealed)?;
    let payload: Payload<SignedPublication, PublicationEndorsement> =
        serde_json::from_slice(&clear).map_err(|_| ChannelError::Format)?;
    if payload.version != WIRE_VERSION || payload.ciphertext.len() > MAX_POST_CONTENT {
        return Err(ChannelError::Format.into());
    }
    let cipher = STANDARD
        .decode(payload.ciphertext)
        .map_err(|_| ChannelError::Format)?;
    if cipher.len() > MAX_CLEAR_BYTES + 40 {
        return Err(ChannelError::Limit.into());
    }
    Ok(ClosedPublication {
        proof: payload.proof,
        cipher,
        endorsement: Some(payload.endorsement),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_private_channel_database_keeps_its_device_binding() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("channels.sqlite3");
        let key = [42; 32];
        let original = Connection::open(&path).unwrap();
        crate::storage::apply_key(&original, &key).unwrap();
        original
            .execute_batch(include_str!("channel_store.sql"))
            .unwrap();
        original
            .execute(
                "INSERT INTO channel_identity VALUES(1,?1,?2)",
                params![&[1u8; 32][..], &[2u8; 32][..]],
            )
            .unwrap();
        original.pragma_update(None, "user_version", 1).unwrap();
        drop(original);

        let upgraded = ChannelStore::open(&path, &key).unwrap();
        assert!(
            upgraded
                .db
                .table_exists(None, "channel_relay_outbox")
                .unwrap()
        );
        let member = upgraded
            .db
            .query_row(
                "SELECT account,device FROM channel_identity WHERE slot=1",
                [],
                |row| Ok((row.get::<_, Digest>(0)?, row.get::<_, Digest>(1)?)),
            )
            .unwrap();
        assert_eq!(member, ([1; 32], [2; 32]));
    }
}
