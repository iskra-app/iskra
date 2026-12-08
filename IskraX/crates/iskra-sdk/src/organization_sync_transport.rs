//! Bounded WSS exchange for a designated same-account native MLS room.
//! The caller supplies the currently verified account ledger and relay.

use super::{
    organization_sync_store::{OrganizationPacket, OrganizationRoute, read_packet},
    *,
};
use crate::{
    PinnedTls, RelayFailure,
    native_delivery::{
        PROVISIONAL_GROUP_APPLICATION_KIND, open_group_application, seal_group_application,
    },
};
use iskra_x_core::{messages::ConversationId, organization_sync::Merged};
use nostr::prelude::{Event, Timestamp};

#[derive(Debug, Eq, PartialEq, thiserror::Error)]
pub enum OrganizationTransportError {
    #[error(transparent)]
    Store(#[from] SdkError),
    #[error(transparent)]
    Relay(#[from] RelayFailure),
}

type TransportResult<T> = std::result::Result<T, OrganizationTransportError>;

#[derive(Debug, Default, Eq, PartialEq)]
pub struct OrganizationPoll {
    pub applied: usize,
    pub superseded: usize,
    pub duplicate: usize,
    pub rejected: usize,
}

fn pending(
    db: &Connection,
    route: &OrganizationRoute,
    origin: &Digest,
) -> Result<Vec<OrganizationPacket>> {
    let mut query = db.prepare(
        "SELECT outbox.ciphertext,outbox.packet FROM native_organization_sync_outbox outbox
         LEFT JOIN native_organization_sync_carrier carrier USING(room,ciphertext)
         LEFT JOIN native_organization_sync_ack ack ON ack.event_id=carrier.event_id AND ack.origin=?3
         WHERE outbox.room=?1 AND outbox.epoch=?2 AND ack.event_id IS NULL
         ORDER BY outbox.rowid LIMIT 16",
    )?;
    let room = route.anchor.room;
    query
        .query_map(
            params![&room.0[..], epoch_value(route.epoch)?, &origin[..]],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?
        .map(|row| {
            let (ciphertext, packet) = row?;
            read_packet(room, route.epoch, ciphertext, packet)
        })
        .collect()
}

fn carrier(
    db: &Connection,
    route: &OrganizationRoute,
    packet: &OrganizationPacket,
    created_at: Timestamp,
) -> Result<Event> {
    let room = route.anchor.room;
    let lookup = params![&room.0[..], &packet.ciphertext[..]];
    let stored: Option<(Vec<u8>, Vec<u8>)> = db
        .query_row(
            "SELECT event_id,event FROM native_organization_sync_carrier WHERE room=?1 AND ciphertext=?2",
            lookup,
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((id, bytes)) = stored {
        let event: Event = decode(bytes)?;
        let envelope = open_group_application(&route.mailbox, &route.secret, &event)
            .map_err(|_| SdkError::Storage)?;
        if id != event.id.to_bytes() || packet.bytes() != encode(&envelope)? {
            return Err(SdkError::Storage);
        }
        return Ok(event);
    }
    let event = seal_group_application(
        &route.mailbox,
        &route.secret,
        &packet.envelope()?,
        created_at.as_secs(),
    )?;
    // PinnedTls::publish_event uses the same canonical JSON value inside its EVENT frame.
    let value = serde_json::to_value(&event).map_err(|_| SdkError::Storage)?;
    db.execute(
        "INSERT INTO native_organization_sync_carrier(room,ciphertext,event_id,event) VALUES(?1,?2,?3,?4)",
        params![&room.0[..], &packet.ciphertext[..], &event.id.to_bytes()[..], encode(&value)?],
    )?;
    Ok(event)
}

impl GroupStore<'_> {
    /// Publish at most 16 pending packets from the active epoch. Failed
    /// attempts retain the exact signed carrier, reusing it after reopen.
    /// Only the selected relay's exact ACK is recorded. Failed calls can have
    /// already recorded earlier ACKs from the same batch.
    pub fn flush_organization_sync(
        &mut self,
        room: ConversationId,
        local: TrustedLeaf<'_>,
        relay: &PinnedTls,
        created_at: Timestamp,
        cancelled: &dyn Fn() -> bool,
    ) -> TransportResult<usize> {
        let route = self.organization_sync_route(room, local)?;
        let origin = digest(relay.origin().as_bytes());
        let mut published = 0;
        for packet in pending(self.db, &route, &origin)? {
            if cancelled() {
                return Err(RelayFailure::Cancelled.into());
            }
            let event = carrier(self.db, &route, &packet, created_at)?;
            relay.publish_event(&event, cancelled)?;
            published += self.db.execute(
                "INSERT OR IGNORE INTO native_organization_sync_ack(event_id,origin) VALUES(?1,?2)",
                params![&event.id.to_bytes()[..], &origin[..]],
            ).map_err(SdkError::from)?;
        }
        Ok(published)
    }

    /// Poll a bounded history for the current epoch. The roster supplies
    /// authorized leaves for every other current device on the local ledger.
    /// The caller sets the query window. Event times and EOSE establish no
    /// cursor, delivery receipt, or authority to update settings.
    pub fn poll_organization_sync(
        &mut self,
        room: ConversationId,
        local: TrustedLeaf<'_>,
        peers: &[TrustedLeaf<'_>],
        relay: &PinnedTls,
        since: Timestamp,
        cancelled: &dyn Fn() -> bool,
    ) -> TransportResult<OrganizationPoll> {
        let route = self.organization_sync_route(room, local)?;
        let actor = local.identity();
        let mut roster = std::collections::BTreeMap::new();
        for peer in peers {
            let identity = peer.identity();
            if peer.checkpoint != local.checkpoint
                || identity == actor
                || !route.members.contains(&identity)
                || roster.insert(identity.device, *peer).is_some()
            {
                return Err(SdkError::Policy.into());
            }
        }
        if roster.len() + 1 != route.members.len() {
            return Err(SdkError::Policy.into());
        }

        let events = relay.group_history(
            &route.mailbox,
            PROVISIONAL_GROUP_APPLICATION_KIND,
            since,
            cancelled,
        )?;
        let mut counts = OrganizationPoll::default();
        for event in events {
            if cancelled() {
                return Err(RelayFailure::Cancelled.into());
            }
            let envelope = match open_group_application(&route.mailbox, &route.secret, &event) {
                Ok(envelope)
                    if envelope.anchor == route.anchor && envelope.epoch == route.epoch =>
                {
                    envelope
                }
                _ => {
                    counts.rejected += 1;
                    continue;
                }
            };
            if envelope.sender == actor {
                continue;
            }
            let Some(sender) = roster.get(&envelope.sender.device) else {
                counts.rejected += 1;
                continue;
            };
            match self.receive_organization_sync(local, *sender, &envelope) {
                Ok(Merged::Applied) => counts.applied += 1,
                Ok(Merged::Superseded) => counts.superseded += 1,
                Ok(Merged::Duplicate) => counts.duplicate += 1,
                Err(SdkError::Policy | SdkError::Mls | SdkError::InvalidRequest) => {
                    counts.rejected += 1
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(counts)
    }
}
