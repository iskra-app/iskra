//! Provisional transport for native Iskra envelopes. The Nostr signature
//! authenticates the relay event only. The recipient checks the opened MLS
//! payload or its control proof independently before changing room state.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use iskra_x_core::accounts::{
    Digest,
    delivery::{DeliverySecret, MAX_DELIVERY_BYTES, Purpose, VerifiedDelivery},
    digest,
};
use iskra_x_core::{
    accounts::delivery::{open_group_payload, seal_group_payload},
    messages::ConversationId,
    native_mls::group::{ApplicationEnvelope, TrustedLeaf},
};
use nostr::prelude::{Event, EventBuilder, FinalizeEvent, Keys, Kind, PublicKey, Tag, Timestamp};
use rusqlite::{Connection, OptionalExtension, params};
use zeroize::Zeroizing;

use super::{Clock, Store, native_contacts::CurrentContact, native_groups::QueuedApplication};
use crate::{PinnedTls, SdkError};

// Private experimental allocations in NIP-01's regular range. The
// ephemeral prototype could not carry history through a conforming relay.
pub const PROVISIONAL_DELIVERY_KIND: Kind = Kind::Custom(9_105);
pub const PROVISIONAL_GROUP_APPLICATION_KIND: Kind = Kind::Custom(9_106);
pub(crate) const LEGACY_GROUP_APPLICATION_KIND: Kind = Kind::Custom(26_106);
const LEGACY_DELIVERY_KIND: Kind = Kind::Custom(26_105);
const MAX_BODY_BYTES: usize = (MAX_DELIVERY_BYTES + 1200).div_ceil(3) * 4;

pub(crate) fn update_regular_carrier(
    event: &Event,
    previous: Kind,
    replacement: Kind,
) -> Result<Option<Event>, SdkError> {
    if event.verify().is_err() || ![previous, replacement].contains(&event.kind) {
        return Err(SdkError::Storage);
    }
    if event.kind == replacement {
        return Ok(None);
    }
    let replaced = EventBuilder::new(replacement, &event.content)
        .tags(event.tags.iter().cloned())
        .finalize(&Keys::generate())
        .map_err(|_| SdkError::Mls)?;
    Ok(Some(replaced))
}

#[doc(hidden)]
pub fn upgrade_stored_group_carrier(event: &Event) -> Result<Option<Event>, SdkError> {
    update_regular_carrier(
        event,
        LEGACY_GROUP_APPLICATION_KIND,
        PROVISIONAL_GROUP_APPLICATION_KIND,
    )
}

/// Rewrap stored carriers during the caller's schema transaction. MLS and
/// HPKE content and recipient metadata remain byte-for-byte identical.
pub(crate) fn migrate_regular_control_and_settings(db: &Connection) -> Result<(), SdkError> {
    if db.is_autocommit() {
        return Err(SdkError::Storage);
    }
    upgrade_stored_carriers(
        db,
        "SELECT rowid,event_id,event FROM native_group_control_delivery WHERE rowid>?1 ORDER BY rowid LIMIT 1",
        LEGACY_DELIVERY_KIND,
        PROVISIONAL_DELIVERY_KIND,
        |row, _, next, bytes| {
            db.execute(
                "UPDATE native_group_control_delivery SET event_id=?1,event=?2,acknowledged=0 WHERE rowid=?3",
                params![next.as_slice(), bytes, row],
            )?;
            Ok(())
        },
    )?;
    upgrade_stored_carriers(
        db,
        "SELECT rowid,event_id,event FROM native_organization_sync_carrier WHERE rowid>?1 ORDER BY rowid LIMIT 1",
        LEGACY_GROUP_APPLICATION_KIND,
        PROVISIONAL_GROUP_APPLICATION_KIND,
        |row, previous, next, bytes| {
            db.execute(
                "DELETE FROM native_organization_sync_ack WHERE event_id=?1",
                [previous],
            )?;
            db.execute(
                "UPDATE native_organization_sync_carrier SET event_id=?1,event=?2 WHERE rowid=?3",
                params![next.as_slice(), bytes, row],
            )?;
            Ok(())
        },
    )
}

fn upgrade_stored_carriers(
    db: &Connection,
    read: &str,
    legacy: Kind,
    regular: Kind,
    replace: impl Fn(i64, &[u8], Digest, Vec<u8>) -> Result<(), SdkError>,
) -> Result<(), SdkError> {
    let mut query = db.prepare(read)?;
    let mut cursor = 0_i64;
    loop {
        let next = query
            .query_row([cursor], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                ))
            })
            .optional()?;
        let Some((id, previous, bytes)) = next else {
            return Ok(());
        };
        cursor = id;
        let event: Event = serde_json::from_slice(&bytes).map_err(|_| SdkError::Storage)?;
        if previous != event.id.to_bytes() {
            return Err(SdkError::Storage);
        }
        if let Some(new) = update_regular_carrier(&event, legacy, regular)? {
            let bytes = serde_json::to_vec(&new).map_err(|_| SdkError::Storage)?;
            replace(id, &previous, new.id.to_bytes(), bytes)?;
        }
    }
}

pub(super) fn migrate_regular_mail(db: &Connection) -> Result<(), SdkError> {
    let pending = {
        let mut query = db.prepare("SELECT rowid,event FROM native_mail_outbox WHERE ack=0")?;
        query
            .query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (row, wire) in pending {
        let event: Event = serde_json::from_slice(&wire).map_err(|_| SdkError::Storage)?;
        if let Some(new) =
            update_regular_carrier(&event, LEGACY_DELIVERY_KIND, PROVISIONAL_DELIVERY_KIND)?
        {
            let bytes = serde_json::to_vec(&new).map_err(|_| SdkError::Storage)?;
            db.execute(
                "UPDATE native_mail_outbox SET event=?1 WHERE rowid=?2",
                params![bytes, row],
            )?;
        }
    }
    Ok(())
}

pub(crate) fn checked_group_event(item: &QueuedApplication) -> Result<Event, SdkError> {
    let event: Event = serde_json::from_slice(item.bytes()).map_err(|_| SdkError::Storage)?;
    if event.kind != PROVISIONAL_GROUP_APPLICATION_KIND || event.id.to_bytes() != item.relay.0 {
        return Err(SdkError::Storage);
    }
    Ok(event)
}

pub fn seal_group_application(
    mailbox: &Digest,
    key: &Digest,
    message: &ApplicationEnvelope,
    now: u64,
) -> Result<Event, SdkError> {
    let encoded = Zeroizing::new(serde_json::to_vec(message).map_err(|_| SdkError::Storage)?);
    let cipher = seal_group_payload(mailbox, key, &encoded).map_err(|_| SdkError::Policy)?;
    let tag = Tag::parse(["g", &hex::encode(mailbox)]).map_err(|_| SdkError::InvalidRequest)?;
    EventBuilder::new(PROVISIONAL_GROUP_APPLICATION_KIND, STANDARD.encode(cipher))
        .tag(tag)
        .custom_created_at(Timestamp::from(now))
        .finalize(&Keys::generate())
        .map_err(|_| SdkError::Mls)
}

pub fn open_group_application(
    mailbox: &Digest,
    key: &Digest,
    event: &Event,
) -> Result<ApplicationEnvelope, SdkError> {
    let mailbox_hex = hex::encode(mailbox);
    if event.kind != PROVISIONAL_GROUP_APPLICATION_KIND
        || event.content.len() > MAX_BODY_BYTES
        || event.tags.len() != 1
        || !event.tags.iter().any(
            |tag| matches!(tag.as_slice(), [name, value] if name == "g" && value == &mailbox_hex),
        )
        || event.verify().is_err()
    {
        return Err(SdkError::Policy);
    }
    let wire = STANDARD
        .decode(event.content.as_bytes())
        .map_err(|_| SdkError::InvalidRequest)?;
    let clear = open_group_payload(mailbox, key, &wire).map_err(|_| SdkError::Policy)?;
    serde_json::from_slice(&clear).map_err(|_| SdkError::InvalidRequest)
}

pub(super) fn migrate(db: &Connection) -> Result<(), SdkError> {
    db.execute_batch(
        "CREATE TABLE native_mail_outbox (
        operation BLOB NOT NULL CHECK(length(operation)=32),
        route BLOB NOT NULL CHECK(length(route)=32),
        payload BLOB NOT NULL CHECK(length(payload)=32),
        purpose INTEGER NOT NULL,
        event BLOB NOT NULL,
        ack INTEGER NOT NULL DEFAULT 0 CHECK(ack IN (0,1)),
        PRIMARY KEY(operation,route)
    ) STRICT;",
    )?;
    Ok(())
}

impl<C: Clock> Store<C> {
    /// Send only the active epoch's exact signed bytes. A rejected or lost
    /// acknowledgement leaves that operation queued for the same route.
    pub fn flush_native_group(
        &mut self,
        room: ConversationId,
        actor: TrustedLeaf<'_>,
        relay: &PinnedTls,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<usize, SdkError> {
        let queued = self.native_groups().pending_application(room, actor)?;
        let mut published = 0;
        for item in queued {
            let event = checked_group_event(&item)?;
            match relay.publish_event(&event, cancelled) {
                Ok(()) => {
                    if self
                        .native_groups()
                        .acknowledge_application(room, item.relay)?
                    {
                        published += 1;
                    }
                }
                Err(crate::RelayFailure::Cancelled) => return Err(SdkError::Cancelled),
                Err(_) => break,
            }
        }
        Ok(published)
    }

    pub fn ingest_native_group_event(
        &mut self,
        room: ConversationId,
        local: TrustedLeaf<'_>,
        peer: &CurrentContact<'_>,
        event: &Event,
        monotonic_seconds: u64,
    ) -> Result<bool, SdkError> {
        let authority = self.authorize_native_contact(peer, monotonic_seconds)?;
        let mut group = self.native_groups();
        let (mailbox, key) = group.application_route(room, local)?;
        let envelope = open_group_application(&mailbox, &key, event)?;
        if envelope.anchor.room != room {
            return Err(SdkError::Policy);
        }
        group.ingest_application(authority, &envelope)
    }

    /// Stage exact signed transport bytes before I/O. The mailbox ACK only
    /// updates publication; callers separately authorize MLS transitions.
    pub fn queue_native_mail(
        &self,
        operation: Digest,
        recipient: &VerifiedDelivery<'_>,
        purpose: Purpose,
        bytes: &[u8],
        now: u64,
    ) -> Result<Event, SdkError> {
        let payload = digest(bytes);
        let route = recipient.reference(now).map_err(|_| SdkError::Policy)?;
        let key = params![&operation[..], &route[..]];
        let existing: Option<(Vec<u8>, u8, Vec<u8>)> = self.db.query_row(
            "SELECT payload,purpose,event FROM native_mail_outbox WHERE operation=?1 AND route=?2", key,
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).optional()?;
        if let Some((old_payload, old_purpose, event)) = existing {
            if old_payload != payload || old_purpose != purpose as u8 {
                return Err(SdkError::OperationConflict);
            }
            return serde_json::from_slice(&event).map_err(|_| SdkError::Storage);
        }
        let event = seal_for_relay(recipient, purpose, bytes, now)?;
        let wire = serde_json::to_vec(&event).map_err(|_| SdkError::Storage)?;
        self.db.execute("INSERT INTO native_mail_outbox(operation,route,payload,purpose,event) VALUES(?1,?2,?3,?4,?5)",
            params![&operation[..], &route[..], &payload[..], purpose as u8, wire])?;
        Ok(event)
    }

    pub fn publish_native_mail(
        &self,
        operation: Digest,
        recipient: &VerifiedDelivery<'_>,
        relay: &PinnedTls,
        now: u64,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<bool, SdkError> {
        let route = recipient.reference(now).map_err(|_| SdkError::Policy)?;
        let key = params![&operation[..], &route[..]];
        let (wire, ack): (Vec<u8>, bool) = self
            .db
            .query_row(
                "SELECT event,ack FROM native_mail_outbox WHERE operation=?1 AND route=?2",
                key,
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or(SdkError::InvalidRequest)?;
        if ack {
            return Ok(true);
        }
        let event = serde_json::from_slice(&wire).map_err(|_| SdkError::Storage)?;
        match relay.publish_event(&event, cancelled) {
            Ok(()) => {
                self.db.execute(
                    "UPDATE native_mail_outbox SET ack=1 WHERE operation=?1 AND route=?2",
                    key,
                )?;
                Ok(true)
            }
            Err(crate::RelayFailure::Cancelled) => Err(SdkError::Cancelled),
            Err(_) => Ok(false),
        }
    }
}

pub fn seal_for_relay(
    recipient: &VerifiedDelivery<'_>,
    purpose: Purpose,
    bytes: &[u8],
    now: u64,
) -> Result<Event, SdkError> {
    seal_for_relay_kind(recipient, purpose, PROVISIONAL_DELIVERY_KIND, bytes, now)
}

pub(crate) fn seal_for_relay_kind(
    recipient: &VerifiedDelivery<'_>,
    purpose: Purpose,
    kind: Kind,
    bytes: &[u8],
    now: u64,
) -> Result<Event, SdkError> {
    let mailbox = PublicKey::from_slice(&recipient.mailbox()).map_err(|_| SdkError::Policy)?;
    let ciphertext = recipient
        .seal(purpose, bytes, now)
        .map_err(|_| SdkError::Policy)?;
    EventBuilder::new(kind, STANDARD.encode(ciphertext))
        .tag(Tag::public_key(mailbox))
        .custom_created_at(Timestamp::from(now))
        .finalize(&Keys::generate())
        .map_err(|_| SdkError::Mls)
}

pub fn open_from_relay(
    secret: &DeliverySecret,
    recipient: &VerifiedDelivery<'_>,
    event: &Event,
    now: u64,
) -> Result<(Purpose, Zeroizing<Vec<u8>>), SdkError> {
    let kind = if event.kind == LEGACY_DELIVERY_KIND {
        LEGACY_DELIVERY_KIND
    } else {
        PROVISIONAL_DELIVERY_KIND
    };
    open_from_relay_kind(secret, recipient, kind, event, now)
}

pub(crate) fn open_from_relay_kind(
    secret: &DeliverySecret,
    recipient: &VerifiedDelivery<'_>,
    kind: Kind,
    event: &Event,
    now: u64,
) -> Result<(Purpose, Zeroizing<Vec<u8>>), SdkError> {
    let mailbox = PublicKey::from_slice(&recipient.mailbox()).map_err(|_| SdkError::Policy)?;
    if event.kind != kind
        || event.content.len() > MAX_BODY_BYTES
        || event.tags.len() != 1
        || event.tags.public_keys().next() != Some(mailbox)
        || event.verify().is_err()
    {
        return Err(SdkError::Policy);
    }
    let ciphertext = STANDARD
        .decode(event.content.as_bytes())
        .map_err(|_| SdkError::InvalidRequest)?;
    secret
        .open(recipient, &ciphertext, now)
        .map_err(|_| SdkError::Policy)
}

#[cfg(test)]
mod tests {
    use iskra_x_core::accounts::{
        HybridSecret,
        native_leaf::{BasicIdentity, LeafAttestation},
        pairing::PreparedLeaf,
        registry::{Device, DeviceRole, Ledger},
    };

    use super::*;

    #[test]
    fn legacy_control_and_settings_rewrap_atomically_and_clear_only_legacy_acknowledgements() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        db.execute_batch(include_str!("native_groups.sql")).unwrap();
        db.execute_batch(include_str!("native_group_workspace.sql"))
            .unwrap();
        db.execute_batch(include_str!("organization_sync_store.sql"))
            .unwrap();
        db.execute_batch(include_str!("organization_sync_transport.sql"))
            .unwrap();
        crate::group_workspace::migrate_control(&db).unwrap();

        let root = HybridSecret::generate().unwrap();
        let device = HybridSecret::generate().unwrap();
        let ledger = Ledger::new(
            &root,
            [30; 32],
            Device {
                label: "Local migration recipient".to_owned(),
                key: device.public_key().clone(),
                role: DeviceRole::Manager,
            },
        )
        .unwrap();
        let checkpoint = ledger.state().unwrap().checkpoint;
        let package = PreparedLeaf::generate(&device)
            .unwrap()
            .key_package()
            .unwrap();
        let leaf = LeafAttestation::issue(
            checkpoint,
            &device,
            BasicIdentity::Device,
            &package,
            &ledger,
        )
        .unwrap()
        .verify(checkpoint, &package, &ledger)
        .unwrap();
        let secret = DeliverySecret::generate().unwrap();
        let mailbox = Keys::generate().public_key().to_bytes();
        let advertised = secret
            .advertise(&leaf, &package, &device, mailbox, 7, 100)
            .unwrap();
        let recipient = advertised.verify(&leaf, &package, &ledger, 8).unwrap();
        let welcome = b"synthetic one-time welcome";
        let old_mail = seal_for_relay_kind(
            &recipient,
            Purpose::Welcome,
            LEGACY_DELIVERY_KIND,
            welcome,
            8,
        )
        .unwrap();
        let current_mail = seal_for_relay(&recipient, Purpose::Welcome, welcome, 8).unwrap();
        let legacy_settings = EventBuilder::new(LEGACY_GROUP_APPLICATION_KIND, "ciphertext")
            .tag(Tag::parse(["g", &hex::encode([38; 32])]).unwrap())
            .finalize(&Keys::generate())
            .unwrap();
        let settings_id = legacy_settings.id.to_bytes();
        let room = &[1u8; 32][..];
        db.execute(
            "INSERT INTO native_group_states VALUES(?1,?1,0,x'01',NULL,NULL)",
            [room],
        )
        .unwrap();
        db.execute(
            "INSERT INTO native_group_outbox VALUES(?1,0,?1,x'01',NULL)",
            [room],
        )
        .unwrap();
        db.execute(
            "INSERT INTO native_organization_sync VALUES(?1,x'01')",
            [room],
        )
        .unwrap();
        db.execute(
            "INSERT INTO native_organization_sync_outbox VALUES(?1,0,?1,?1,?1,x'01')",
            [room],
        )
        .unwrap();
        db.execute(
            "INSERT INTO native_organization_sync_carrier VALUES(?1,?1,?2,?3)",
            params![
                room,
                &[2u8; 32][..],
                serde_json::to_vec(&legacy_settings).unwrap()
            ],
        )
        .unwrap();
        for (destination, event) in [([3u8; 32], &old_mail), ([4u8; 32], &current_mail)] {
            db.execute(
                "INSERT INTO native_group_control_delivery VALUES(?1,?1,?2,?2,?3,?2,?4,?5,1)",
                params![
                    room,
                    &destination[..],
                    Purpose::Welcome as u8,
                    event.id.to_bytes().as_slice(),
                    serde_json::to_vec(event).unwrap()
                ],
            )
            .unwrap();
        }
        let route =
            |db: &Connection, target: [u8; 32]| {
                let (event, ack): (Vec<u8>, bool) = db.query_row(
                "SELECT event,acknowledged FROM native_group_control_delivery WHERE device=?1",
                [&target[..]], |row| Ok((row.get(0)?, row.get(1)?)),
            ).unwrap();
                (serde_json::from_slice::<Event>(&event).unwrap(), ack)
            };

        // A corrupt settings carrier aborts the same transaction that rewrote
        // the earlier Control row.
        let tx = db.transaction().unwrap();
        assert_eq!(
            migrate_regular_control_and_settings(&tx),
            Err(SdkError::Storage)
        );
        drop(tx);
        assert_eq!(route(&db, [3; 32]).0.id, old_mail.id);
        assert!(route(&db, [3; 32]).1);
        db.execute(
            "UPDATE native_organization_sync_carrier SET event_id=?1",
            [&settings_id[..]],
        )
        .unwrap();
        db.execute(
            "INSERT INTO native_organization_sync_ack VALUES(?1,?2)",
            params![&settings_id[..], room],
        )
        .unwrap();
        let tx = db.transaction().unwrap();
        migrate_regular_control_and_settings(&tx).unwrap();
        tx.commit().unwrap();

        let (replacement, acknowledged) = route(&db, [3; 32]);
        assert!(!acknowledged);
        assert_ne!(replacement.id, old_mail.id);
        assert_eq!(replacement.kind, PROVISIONAL_DELIVERY_KIND);
        assert_eq!(replacement.content, old_mail.content);
        assert_eq!(replacement.tags, old_mail.tags);
        assert_eq!(route(&db, [4; 32]), (current_mail, true));
        for event in [&old_mail, &replacement] {
            let (purpose, plaintext) = open_from_relay(&secret, &recipient, event, 8).unwrap();
            assert_eq!(purpose, Purpose::Welcome);
            assert_eq!(plaintext.as_slice(), welcome);
        }
        let signer = Keys::generate();
        let unexpected_kind =
            EventBuilder::new(PROVISIONAL_GROUP_APPLICATION_KIND, &replacement.content)
                .tags(replacement.tags.iter().cloned())
                .finalize(&signer)
                .unwrap();
        let different_mailbox = EventBuilder::new(PROVISIONAL_DELIVERY_KIND, &replacement.content)
            .tag(Tag::public_key(signer.public_key()))
            .finalize(&signer)
            .unwrap();
        let (prefix, _) = replacement.content.split_at(replacement.content.len() / 2);
        let invalid_ciphertext = EventBuilder::new(PROVISIONAL_DELIVERY_KIND, prefix)
            .tags(replacement.tags.iter().cloned())
            .finalize(&signer)
            .unwrap();
        for event in [unexpected_kind, different_mailbox, invalid_ciphertext] {
            event.verify().unwrap();
            assert!(open_from_relay(&secret, &recipient, &event, 8).is_err());
        }
        let stored: Vec<u8> = db
            .query_row(
                "SELECT event FROM native_organization_sync_carrier",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let settings: Event = serde_json::from_slice(&stored).unwrap();
        assert_ne!(settings.id, legacy_settings.id);
        assert_eq!(settings.kind, PROVISIONAL_GROUP_APPLICATION_KIND);
        assert_eq!(settings.content, legacy_settings.content);
        assert_eq!(settings.tags, legacy_settings.tags);
        let acknowledgements: i64 = db
            .query_row(
                "SELECT count(*) FROM native_organization_sync_ack",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(acknowledgements, 0);
        let tx = db.transaction().unwrap();
        migrate_regular_control_and_settings(&tx).unwrap();
        tx.commit().unwrap();
        assert_eq!(route(&db, [3; 32]).0.id, replacement.id);
    }
}
