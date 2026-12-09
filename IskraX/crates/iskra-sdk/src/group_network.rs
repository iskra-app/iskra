use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use iskra_x_core::{
    accounts::{
        HybridPublic,
        delivery::Advertisement,
        digest,
        live_head::WitnessPin,
        native_leaf::{AuthorizedLeaf, LeafAttestation},
    },
    messages::EventId,
    native_mls::group::{GroupAction, MemberIdentity, TransitionIntent},
};
use nostr::prelude::{Event, EventBuilder, FinalizeEvent, Kind, Timestamp};
use serde::Deserialize;
use serde_json::{Value, json};

use super::*;
use crate::{
    PinnedRelayPool, RelayFailure,
    native_groups::{ControlOutcome, allows_settings_admission},
};

const SYNC_DEADLINE: Duration = Duration::from_secs(12);

// Public bootstrap relays that accept subscriptions for the native event kinds.
// The user can opt out without losing saved custom routes.
const DEFAULT_RELAYS: [&str; 3] = [
    "wss://relay.nostr.net/",
    "wss://relay.primal.net/",
    "wss://nos.lol/",
];

pub(crate) fn migrate_default_relays(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS native_group_default_relays (
            slot INTEGER PRIMARY KEY CHECK(slot=1), enabled INTEGER NOT NULL CHECK(enabled IN (0,1))
         ) STRICT;",
    )?;
    Ok(())
}

fn use_default_relays(db: &Connection) -> Result<bool> {
    Ok(db
        .query_row(
            "SELECT enabled FROM native_group_default_relays WHERE slot=1",
            [],
            |row| row.get::<_, bool>(0),
        )
        .optional()?
        .unwrap_or(false))
}

#[path = "group_directory.rs"]
pub(crate) mod directory;
#[path = "group_settings.rs"]
pub(crate) mod settings;
#[path = "group_transport.rs"]
mod transport;
use transport::TransportPurpose;
pub(crate) use transport::{GroupTransport, migrate_group_transport};

pub(crate) fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS native_group_network (
            slot INTEGER PRIMARY KEY CHECK(slot BETWEEN 1 AND 4), route BLOB NOT NULL
         ) STRICT;
         CREATE TABLE IF NOT EXISTS native_group_contact_cards (
            account BLOB NOT NULL CHECK(length(account)=32),
            device BLOB NOT NULL CHECK(length(device)=32),
            card TEXT NOT NULL,
            PRIMARY KEY(account,device)
         ) STRICT;
         CREATE TABLE IF NOT EXISTS native_group_public_invite (
            slot INTEGER PRIMARY KEY CHECK(slot=1), handle BLOB NOT NULL CHECK(length(handle)=32),
            descriptor TEXT NOT NULL, expires INTEGER NOT NULL
         ) STRICT;
         CREATE TABLE IF NOT EXISTS native_group_drafts (
            room BLOB PRIMARY KEY REFERENCES native_group_workspace_rooms(room),
            draft TEXT NOT NULL
         ) STRICT;",
    )?;
    Ok(())
}

pub(crate) fn widen_v11_routes(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE native_group_network_v12 (
            slot INTEGER PRIMARY KEY CHECK(slot BETWEEN 1 AND 4), route BLOB NOT NULL
         ) STRICT;
         INSERT INTO native_group_network_v12 SELECT slot,route FROM native_group_network;
         DROP TABLE native_group_network;
         ALTER TABLE native_group_network_v12 RENAME TO native_group_network;",
    )?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn drop_schema(db: &Connection) -> Result<()> {
    db.execute_batch("DROP TABLE IF EXISTS native_group_transport;
         DROP TABLE native_group_drafts; DROP TABLE native_group_public_invite; DROP TABLE native_group_contact_cards; DROP TABLE native_group_network;")?;
    Ok(())
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RouteInput {
    relay: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    address: Option<String>,
    ca_der: String,
}

impl RouteInput {
    fn connector(&self, transport: GroupTransport) -> Result<(PinnedTls, Digest)> {
        transport.connector(
            TransportPurpose::Relay,
            &self.relay,
            self.address.as_deref(),
            &self.ca_der,
        )
    }

    fn summary(&self, slot: u8, transport: GroupTransport) -> Result<Value> {
        let (_, fingerprint) = self.connector(transport)?;
        Ok(
            json!({"slot": slot, "relay": self.relay, "address": self.address, "tls_fingerprint": hex::encode(fingerprint)}),
        )
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct WitnessRoute {
    origin: String,
    address: String,
    ca_der: String,
    key: HybridPublic,
}

impl WitnessRoute {
    fn connector(&self, transport: GroupTransport) -> Result<(PinnedTls, Digest)> {
        // PinnedTls binds the origin and socket; the witness uses a fixed HTTPS
        // path and never takes URLs or redirects from the remote response.
        let suffix = self
            .origin
            .strip_prefix("https://")
            .ok_or(SdkError::InvalidRequest)?;
        let authority = suffix.strip_suffix('/').unwrap_or(suffix);
        if authority.contains('/') {
            return Err(SdkError::InvalidRequest);
        }
        transport.connector(
            TransportPurpose::Witness,
            &format!("https://{authority}/"),
            Some(&self.address),
            &self.ca_der,
        )
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ContactCard {
    version: u8,
    ledger: Ledger,
    package: String,
    attestation: LeafAttestation,
    witness: WitnessRoute,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    advertisement: Option<Advertisement>,
}

struct CheckedCard {
    account: Digest,
    device: Digest,
    fingerprint: Digest,
    witness: PinnedTls,
    pin: WitnessPin,
    package: Vec<u8>,
    leaf: AuthorizedLeaf,
}

impl CheckedCard {
    fn summary(&self) -> Value {
        json!({"account": hex::encode(self.account), "device": hex::encode(self.device), "fingerprint": hex::encode(self.fingerprint)})
    }
}

impl ContactCard {
    fn parse(source: &str) -> Result<Self> {
        if source.len() > 100 * 1024 {
            return Err(SdkError::InvalidRequest);
        }
        serde_json::from_str(source).map_err(|_| SdkError::InvalidRequest)
    }

    fn validate(&self, transport: GroupTransport) -> Result<CheckedCard> {
        if self.version != 1 || self.package.len() > 32 * 1024 || self.ledger.conflicted() {
            return Err(SdkError::Policy);
        }
        let package = STANDARD
            .decode(&self.package)
            .map_err(|_| SdkError::InvalidRequest)?;
        let checkpoint = self
            .ledger
            .state()
            .map_err(|_| SdkError::Policy)?
            .checkpoint;
        let leaf = self
            .attestation
            .verify(checkpoint, &package, &self.ledger)
            .map_err(|_| SdkError::Policy)?;
        let witness_key = self
            .witness
            .key
            .fingerprint(b"iskra-x-group-contact-witness")
            .map_err(|_| SdkError::Policy)?;
        let (witness, tls_fingerprint) = self.witness.connector(transport)?;
        let binding = serde_json::to_vec(&(
            "iskra-x/group-contact/v1",
            checkpoint.account,
            witness_key,
            &self.witness.origin,
            &self.witness.address,
            tls_fingerprint,
        ))
        .map_err(|_| SdkError::Storage)?;
        Ok(CheckedCard {
            account: checkpoint.account,
            device: leaf.device(),
            fingerprint: digest(&binding),
            witness,
            pin: WitnessPin::new(checkpoint.account, self.witness.key.clone())
                .map_err(|_| SdkError::Policy)?,
            package,
            leaf,
        })
    }
}

fn load_routes(db: &Connection) -> Result<Vec<(u8, RouteInput)>> {
    let mut statement = db.prepare("SELECT slot,route FROM native_group_network ORDER BY slot")?;
    let rows = statement.query_map([], |row| {
        Ok((row.get::<_, u8>(0)?, row.get::<_, Vec<u8>>(1)?))
    })?;
    rows.map(|row| {
        let (slot, wire) = row?;
        let route = serde_json::from_slice(&wire).map_err(|_| SdkError::Storage)?;
        Ok((slot, route))
    })
    .collect()
}

fn connected_routes(db: &Connection) -> Result<Vec<PinnedTls>> {
    let transport = GroupTransport::load(db)?;
    if use_default_relays(db)? {
        return DEFAULT_RELAYS
            .into_iter()
            .map(|relay| {
                PinnedTls::bootstrap_relay(relay, transport.proxy())
                    .map_err(|_| SdkError::InvalidRequest)
            })
            .collect();
    }
    manual_connectors(db, transport)
}

fn manual_connectors(db: &Connection, transport: GroupTransport) -> Result<Vec<PinnedTls>> {
    load_routes(db)?
        .into_iter()
        .map(|(_, input)| input.connector(transport).map(|(route, _)| route))
        .collect()
}

fn load_relay(db: &Connection) -> Result<Option<PinnedRelayPool>> {
    let routes = connected_routes(db)?;
    if routes.is_empty() {
        return Ok(None);
    }
    PinnedRelayPool::new(routes)
        .map(Some)
        .map_err(|_| SdkError::InvalidRequest)
}

pub(crate) fn publish_profile<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    expected: Digest,
    name: &str,
    picture: Option<&str>,
    closed: &dyn Fn() -> bool,
) -> std::result::Result<Value, WorkspaceError> {
    let name = crate::accounts::profile_name(name)?;
    let keys = crate::account_api::profile_transport(account, expected)?;
    let author = keys.public_key();
    let kind = Kind::Metadata;
    let routes = with_selected_native(account, |identity| -> Result<_> {
        let workspace = Workspace::open(store.native_groups(), identity, false)?;
        connected_routes(workspace.groups.db)
    })??;
    let deadline = Instant::now() + SYNC_DEADLINE;
    let stop = || closed() || Instant::now() >= deadline;
    let now = wall_seconds()?;
    let mut latest = None;
    let mut snapshots = 0;
    for route in &routes {
        if let Ok(events) = route.history(
            json!({"authors":[author.to_hex()],"kinds":[kind.as_u16()],"limit":1}),
            &stop,
            |event| event.kind == kind && event.pubkey == author,
        ) {
            snapshots += 1;
            for event in events {
                if latest.as_ref().is_none_or(|old: &Event| {
                    (event.created_at, std::cmp::Reverse(event.id))
                        > (old.created_at, std::cmp::Reverse(old.id))
                }) {
                    latest = Some(event);
                }
            }
        }
    }
    if snapshots == 0 || stop() {
        return Err(WorkspaceError::Relay(RelayFailure::Unavailable));
    }
    let (content, at) = profile_content(latest.as_ref(), name, picture, now)?;
    let event = EventBuilder::new(kind, content)
        .custom_created_at(Timestamp::from(at))
        .finalize(&keys)
        .map_err(|_| SdkError::Storage)?;
    if crate::account_api::profile_transport(account, expected)?.public_key() != author {
        return Err(SdkError::Policy.into());
    }
    PinnedRelayPool::new(routes)
        .and_then(|relay| relay.publish_event(&event, &stop))
        .map_err(WorkspaceError::Relay)?;
    Ok(json!({"published":true}))
}

fn profile_content(
    latest: Option<&Event>,
    name: &str,
    picture: Option<&str>,
    now: u64,
) -> Result<(String, u64)> {
    let (mut fields, at) = if let Some(event) = latest {
        if event.content.len() > 16 * 1024 || event.created_at.as_secs() > now.saturating_add(5) {
            return Err(SdkError::Policy);
        }
        (
            serde_json::from_str::<serde_json::Map<String, Value>>(&event.content)
                .map_err(|_| SdkError::Policy)?,
            now.max(event.created_at.as_secs().saturating_add(1)),
        )
    } else {
        (serde_json::Map::new(), now)
    };
    fields.insert("name".into(), json!(name));
    if fields.contains_key("display_name") {
        fields.insert("display_name".into(), json!(name));
    }
    if let Some(picture) = picture {
        if picture.is_empty() {
            fields.remove("picture");
        } else {
            let url: tungstenite::http::Uri =
                picture.parse().map_err(|_| SdkError::InvalidRequest)?;
            if picture.len() > 1024
                || url.scheme_str() != Some("https")
                || url
                    .authority()
                    .is_none_or(|authority| authority.as_str().contains('@'))
            {
                return Err(SdkError::InvalidRequest);
            }
            fields.insert("picture".into(), json!(picture));
        }
    }
    let encoded = serde_json::to_string(&fields).map_err(|_| SdkError::Storage)?;
    if encoded.len() > 16 * 1024 {
        return Err(SdkError::InvalidRequest);
    }
    Ok((encoded, at))
}

#[cfg(test)]
#[test]
fn profile_keeps_unedited_nostr_metadata_and_validates_avatar_links() {
    let keys = nostr::prelude::Keys::generate();
    let old = EventBuilder::new(Kind::Metadata, json!({
        "name":"old", "display_name":"Old", "about":"bio", "picture":"https://example.test/old.png"
    }).to_string())
        .custom_created_at(Timestamp::from(100))
        .finalize(&keys).unwrap();
    let (updated, at) = profile_content(Some(&old), "New", None, 100).unwrap();
    let updated: Value = serde_json::from_str(&updated).unwrap();
    assert_eq!(at, 101);
    assert_eq!(updated["about"], "bio");
    assert_eq!(updated["picture"], "https://example.test/old.png");
    assert_eq!(updated["display_name"], "New");
    assert!(profile_content(Some(&old), "New", Some("http://example.test"), 100).is_err());
    let (removed, _) = profile_content(Some(&old), "New", Some(""), 101).unwrap();
    assert!(
        serde_json::from_str::<Value>(&removed)
            .unwrap()
            .get("picture")
            .is_none()
    );
}

fn load_card(db: &Connection, member: MemberIdentity) -> Result<Option<ContactCard>> {
    let card = db
        .query_row(
            "SELECT card FROM native_group_contact_cards WHERE account=?1 AND device=?2",
            params![&member.account[..], &member.device[..]],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    card.map(|card| ContactCard::parse(&card)).transpose()
}

fn contact_for_target(
    db: &Connection,
    account: Digest,
    device: Option<Digest>,
) -> Result<ContactCard> {
    if let Some(device) = device {
        return load_card(db, MemberIdentity { account, device })?.ok_or(SdkError::Policy);
    }
    let mut statement = db.prepare(
        "SELECT card FROM native_group_contact_cards WHERE account=?1 ORDER BY device LIMIT 2",
    )?;
    let mut rows = statement.query([&account[..]])?;
    let card = rows.next()?.ok_or(SdkError::Policy)?.get::<_, String>(0)?;
    if rows.next()?.is_some() {
        return Err(SdkError::InvalidRequest);
    }
    ContactCard::parse(&card)
}

fn lease<'a, C: Clock>(
    store: &mut Store<C>,
    card: &'a ContactCard,
    elapsed: &dyn Fn() -> u64,
    cancelled: &dyn Fn() -> bool,
) -> std::result::Result<CurrentContact<'a>, WorkspaceError> {
    let checked = card.validate(GroupTransport::load(store.native_groups().db)?)?;
    let pending = store.start_native_contact(checked.account, elapsed())?;
    let proof = checked
        .witness
        .fetch_live_head(pending.request(), cancelled)
        .map_err(WorkspaceError::Relay)?;
    if cancelled() {
        return Err(SdkError::Cancelled.into());
    }
    store
        .finish_native_contact(
            pending,
            &card.ledger,
            &checked.package,
            &card.attestation,
            &proof,
            elapsed(),
        )
        .map_err(WorkspaceError::Group)
}

fn public_invite(db: &Connection, transport: GroupTransport) -> Result<Option<Value>> {
    let public = db
        .query_row(
            "SELECT handle,descriptor FROM native_group_public_invite WHERE slot=1 AND expires>?1",
            [now()? / 1_000],
            |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?;
    public
        .map(|(handle, descriptor)| {
            let checked = ContactCard::parse(&descriptor)?.validate(transport)?;
            Ok(json!({
                "id":hex::encode(handle),
                "descriptor":descriptor,
                "fingerprint":hex::encode(checked.fingerprint),
            }))
        })
        .transpose()
}

fn wall_seconds() -> Result<u64> {
    u64::try_from(now()? / 1_000).map_err(|_| SdkError::Storage)
}

pub(crate) fn prepare_invite<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    witness: &str,
) -> std::result::Result<Value, WorkspaceError> {
    let witness: WitnessRoute =
        serde_json::from_str(witness).map_err(|_| SdkError::InvalidRequest)?;
    let transport = GroupTransport::load(store.native_groups().db)?;
    witness.connector(transport)?;
    let unix = wall_seconds()?;
    let expires = unix.checked_add(86_400).ok_or(SdkError::Storage)?;
    let prepared = prepare_selected_group_invite(
        account,
        store,
        GroupControlTime { monotonic: 0, unix },
        expires,
    )?;
    with_selected_native(account, |identity| -> Result<Value> {
        let ledger = identity.ledger.clone();
        let workspace = Workspace::open(store.native_groups(), identity, false)?;
        let card = ContactCard {
            version: 1,
            ledger,
            package: STANDARD.encode(prepared.package),
            attestation: prepared.attestation,
            witness,
            advertisement: Some(prepared.advertisement),
        };
        let checked = card.validate(transport)?;
        let descriptor = serde_json::to_string(&card).map_err(|_| SdkError::Storage)?;
        if descriptor.len() > 100 * 1024 {
            return Err(SdkError::InvalidRequest);
        }
        workspace.groups.db.execute(
            "INSERT INTO native_group_public_invite VALUES(1,?1,?2,?3)
             ON CONFLICT(slot) DO UPDATE SET handle=excluded.handle,descriptor=excluded.descriptor,expires=excluded.expires",
            params![prepared.id.as_slice(), descriptor, i64::try_from(expires).map_err(|_| SdkError::Storage)?],
        )?;
        Ok(json!({"invite":{"id":hex::encode(prepared.id),"descriptor":descriptor,"fingerprint":hex::encode(checked.fingerprint)}}))
    })?.map_err(WorkspaceError::Group)
}

pub(crate) fn describe_group<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    room: ConversationId,
    witness: &str,
) -> std::result::Result<Value, WorkspaceError> {
    let witness: WitnessRoute =
        serde_json::from_str(witness).map_err(|_| SdkError::InvalidRequest)?;
    let transport = GroupTransport::load(store.native_groups().db)?;
    witness.connector(transport)?;
    let unix = wall_seconds()?;
    let expires = unix.checked_add(86_400).ok_or(SdkError::Storage)?;
    let data = describe_selected_group_room_delivery(account, store, room, unix, expires)?;
    with_selected_native(account, |identity| -> Result<Value> {
        let ledger = identity.ledger.clone();
        Workspace::open(store.native_groups(), identity, false)?;
        let card = ContactCard {
            version: 1,
            ledger,
            package: STANDARD.encode(data.package),
            attestation: data.attestation,
            witness,
            advertisement: Some(data.advertisement),
        };
        let checked = card.validate(transport)?;
        let descriptor = serde_json::to_string(&card).map_err(|_| SdkError::Storage)?;
        if descriptor.len() > 100 * 1024 {
            return Err(SdkError::InvalidRequest);
        }
        Ok(json!({"contact_card":{"descriptor":descriptor,"fingerprint":hex::encode(checked.fingerprint)}}))
    })?.map_err(WorkspaceError::Group)
}

pub(crate) enum ControlRequest {
    Invite {
        account: Digest,
        device: Option<Digest>,
    },
    Rekey,
    Remove(MemberIdentity),
}

pub(crate) fn apply_control<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    room: ConversationId,
    request: ControlRequest,
    closed: &dyn Fn() -> bool,
) -> std::result::Result<Value, WorkspaceError> {
    let (relay, intent, cards, already_applied) =
        with_selected_native(account, |identity| -> Result<_> {
            let workspace = Workspace::open(store.native_groups(), identity, false)?;
            let actor = workspace
                .authority(&workspace.local_package(room)?)?
                .trusted()
                .identity();
            let members = workspace.groups.members(room)?;
            let mut cards = Vec::new();
            let (intent, omitted, already_applied) = match request {
                ControlRequest::Invite { account, device } => {
                    if let Some(direct) = workspace.groups.direct_contact(room)?
                        && direct.blocked
                        && hex::encode(account) == direct.peer
                    {
                        return Err(SdkError::Policy);
                    }
                    let card = contact_for_target(workspace.groups.db, account, device)?;
                    let checked = card.validate(GroupTransport::load(workspace.groups.db)?)?;
                    let member = MemberIdentity {
                        account: checked.account,
                        device: checked.device,
                    };
                    if member == actor {
                        return Err(SdkError::Policy);
                    }
                    cards.push(card);
                    (
                        TransitionIntent::Add {
                            member,
                            package_digest: digest(&checked.package),
                        },
                        Some(member),
                        members.contains(&member),
                    )
                }
                ControlRequest::Rekey => (TransitionIntent::Update, None, false),
                ControlRequest::Remove(member) => {
                    if member == actor
                        || workspace.groups.active_anchor(room)?.0.owner != actor.account
                    {
                        return Err(SdkError::Policy);
                    }
                    (
                        TransitionIntent::Remove { member },
                        Some(member),
                        !members.contains(&member),
                    )
                }
            };
            for member in members
                .into_iter()
                .filter(|member| *member != actor && Some(*member) != omitted)
            {
                cards.push(load_card(workspace.groups.db, member)?.ok_or(SdkError::Policy)?);
            }
            Ok((
                load_relay(workspace.groups.db)?,
                intent,
                cards,
                already_applied,
            ))
        })??;
    if relay.is_none() && !cards.is_empty() {
        return projection(account, store, room, 0, 0, "route_required");
    }
    let started = Instant::now();
    let elapsed = || started.elapsed().as_secs();
    let cancelled = || closed() || started.elapsed() >= SYNC_DEADLINE;
    let leases = match cards
        .iter()
        .map(|card| lease(store, card, &elapsed, &cancelled))
        .collect::<std::result::Result<Vec<_>, _>>()
    {
        Ok(leases) => leases,
        Err(WorkspaceError::Group(SdkError::Policy) | WorkspaceError::Relay(_)) => {
            return projection(account, store, room, 0, 0, "waiting_for_contact");
        }
        Err(error) => return Err(error),
    };
    let packages = cards
        .iter()
        .map(|card| {
            STANDARD
                .decode(&card.package)
                .map_err(|_| SdkError::InvalidRequest)
        })
        .collect::<Result<Vec<_>>>()?;
    let routes = cards
        .iter()
        .zip(&leases)
        .zip(&packages)
        .map(|((card, contact), package)| {
            Ok(GroupControlRoute {
                contact,
                package,
                advertisement: card.advertisement.as_ref().ok_or(SdkError::Policy)?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let pending = selected_group_controls(account, store, room)?
        .into_iter()
        .find(|progress| match (progress.control.intent, intent) {
            (
                TransitionIntent::Add {
                    member: existing, ..
                },
                TransitionIntent::Add { member, .. },
            ) => existing == member,
            (existing, next) => existing == next,
        });
    let action = || match intent {
        TransitionIntent::Add { .. } => SelectedGroupAction::Add {
            contact: &leases[0],
            package: &packages[0],
        },
        TransitionIntent::Update => SelectedGroupAction::Update,
        TransitionIntent::Remove { member } => SelectedGroupAction::Remove { member },
    };
    let at = || -> Result<GroupControlTime> {
        Ok(GroupControlTime {
            monotonic: elapsed(),
            unix: wall_seconds()?,
        })
    };
    let pending = match pending {
        Some(pending) => pending,
        None if already_applied => return projection(account, store, room, 0, 0, "synchronized"),
        None => {
            let control =
                stage_selected_group_control(account, store, room, action(), &routes, at()?)?;
            SelectedGroupControlProgress {
                control,
                confirmed: false,
                pending: leases.iter().map(CurrentContact::identity).collect(),
            }
        }
    };
    if !pending.confirmed {
        confirm_selected_group_control(
            account,
            store,
            room,
            pending.control.id,
            action(),
            elapsed(),
        )?;
    }
    let mut acknowledged = 0;
    for member in &pending.pending {
        let destination = routes
            .iter()
            .find(|route| route.contact.identity() == *member)
            .ok_or(SdkError::Policy)?;
        let published = publish_selected_group_control(
            account,
            store,
            room,
            pending.control.id,
            destination,
            GroupControlRelay {
                relay: relay.as_ref().ok_or(SdkError::Policy)?,
                clock: &at,
                cancelled: &cancelled,
            },
        )?;
        if !published {
            return projection(account, store, room, acknowledged, 0, "waiting_for_relay");
        }
        acknowledged += 1;
    }
    finish_selected_group_control(account, store, room, pending.control.id)?;
    projection(account, store, room, acknowledged, 0, "synchronized")
}

pub(crate) fn receive_invites<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    id: Digest,
    closed: &dyn Fn() -> bool,
) -> std::result::Result<Value, WorkspaceError> {
    let relay = with_selected_native(account, |identity| {
        let workspace = Workspace::open(store.native_groups(), identity, false)?;
        load_relay(workspace.groups.db)?.ok_or(SdkError::Policy)
    })??;
    let at = GroupControlTime {
        monotonic: 0,
        unix: wall_seconds()?,
    };
    let invites = receive_selected_group_invites(account, store, id, &relay, at, closed)?;
    Ok(json!({"invites": invites.iter().map(|invite| json!({
        "id":hex::encode(invite.id.0),
        "account":hex::encode(invite.sender.account),
        "device":hex::encode(invite.sender.device),
        "room":hex::encode(invite.anchor.room.0),
        "epoch":invite.epoch,
    })).collect::<Vec<_>>()}))
}

pub(crate) fn revoke_invite<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    id: Digest,
) -> std::result::Result<Value, WorkspaceError> {
    let revoked = cancel_selected_group_invite(account, store, id)?;
    Ok(json!({"revoked":revoked}))
}

pub(crate) fn accept_invite<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    id: Digest,
    event: EventId,
    name: &str,
    members: Option<Vec<MemberIdentity>>,
    closed: &dyn Fn() -> bool,
) -> std::result::Result<Value, WorkspaceError> {
    let started = Instant::now();
    let elapsed = || started.elapsed().as_secs();
    let cancelled = || closed() || started.elapsed() >= SYNC_DEADLINE;
    let unix = wall_seconds()?;
    let invite = list_selected_group_invites(account, store, id, unix)?
        .into_iter()
        .find(|invite| invite.id == event)
        .ok_or(SdkError::InvalidRequest)?;
    let members = members.unwrap_or_else(|| vec![invite.sender]);
    if members.len() > 16 || !members.contains(&invite.sender) {
        return Err(SdkError::Policy.into());
    }
    let cards = with_selected_native(account, |identity| -> Result<Vec<_>> {
        let workspace = Workspace::open(store.native_groups(), identity, false)?;
        members
            .into_iter()
            .map(|member| load_card(workspace.groups.db, member)?.ok_or(SdkError::Policy))
            .collect()
    })??;
    let leases = cards
        .iter()
        .map(|card| lease(store, card, &elapsed, &cancelled))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if cancelled() {
        return Err(SdkError::Cancelled.into());
    }
    let peers = leases.iter().collect::<Vec<_>>();
    let at = GroupControlTime {
        monotonic: elapsed(),
        unix: wall_seconds()?,
    };
    let accepted = accept_selected_group_invite(account, store, id, event, name, &peers, at)?;
    with_selected_native(account, |identity| -> Result<Value> {
        let workspace = Workspace::open(store.native_groups(), identity, false)?;
        workspace.groups.db.execute("DELETE FROM native_group_public_invite WHERE handle=?1", [id.as_slice()])?;
        Ok(json!({"room":workspace.summary(accepted.room, checked_name(name)?.into())?, "rooms":workspace.rooms()?}))
    })?.map_err(WorkspaceError::Group)
}

impl Workspace<'_, '_> {
    pub(crate) fn media_transport(
        &self,
        room: ConversationId,
        member: MemberIdentity,
    ) -> Result<GroupTransport> {
        if settings::settings_room(self.groups.db)? == Some(room) {
            return Err(SdkError::Policy);
        }
        let local = self.authority(&self.local_package(room)?)?;
        if local.trusted().identity() != member {
            return Err(SdkError::Policy);
        }
        self.groups.application_route(room, local.trusted())?;
        GroupTransport::load(self.groups.db)
    }

    pub(crate) fn group_members(&mut self, room: ConversationId) -> Result<Value> {
        let local = self.authority(&self.local_package(room)?)?;
        self.groups.application_route(room, local.trusted())?;
        let (anchor, _) = self.groups.active_anchor(room)?;
        let local = local.trusted().identity();
        let members = self
            .groups
            .members(room)?
            .into_iter()
            .map(|member| {
                json!({
                    "account":hex::encode(member.account),
                    "device":hex::encode(member.device),
                    "local":member == local,
                    "owner":member.account == anchor.owner,
                })
            })
            .collect::<Vec<_>>();
        Ok(json!({"members":members,"can_remove":local.account == anchor.owner}))
    }

    pub(crate) fn delivery_settings(&self) -> Result<Value> {
        delivery_settings(self.groups.db)
    }

    pub(crate) fn configure_default_relays(&mut self, enabled: Option<bool>) -> Result<Value> {
        let tx = self
            .groups
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(enabled) = enabled {
            tx.execute(
                "INSERT INTO native_group_default_relays VALUES(1,?1)
                        ON CONFLICT(slot) DO UPDATE SET enabled=excluded.enabled",
                [enabled],
            )?;
        } else {
            // Existing explicit choices, including an empty manual list, are
            // kept when the app is opened again.
            tx.execute(
                "INSERT OR IGNORE INTO native_group_default_relays
                        SELECT 1, NOT EXISTS (SELECT 1 FROM native_group_network)",
                [],
            )?;
        }
        let response = delivery_settings(&tx)?;
        tx.commit()?;
        Ok(response)
    }

    pub(crate) fn set_route(&mut self, slot: u8, route: RouteInput) -> Result<Value> {
        if !(1..=4).contains(&slot) {
            return Err(SdkError::InvalidRequest);
        }
        route.connector(GroupTransport::load(self.groups.db)?)?;
        let wire = serde_json::to_vec(&route).map_err(|_| SdkError::Storage)?;
        let tx = self
            .groups
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("INSERT INTO native_group_network VALUES (?1,?2) ON CONFLICT(slot) DO UPDATE SET route=excluded.route", params![slot, wire])?;
        let transport = GroupTransport::load(&tx)?;
        PinnedRelayPool::new(manual_connectors(&tx, transport)?)
            .map_err(|_| SdkError::InvalidRequest)?;
        let response = delivery_settings(&tx)?;
        tx.commit()?;
        Ok(response)
    }

    pub(crate) fn remove_route(&self, slot: u8) -> Result<Value> {
        if !(1..=4).contains(&slot) {
            return Err(SdkError::InvalidRequest);
        }
        self.groups
            .db
            .execute("DELETE FROM native_group_network WHERE slot=?1", [slot])?;
        self.delivery_settings()
    }

    pub(crate) fn set_transport(&mut self, transport: GroupTransport) -> Result<Value> {
        let tx = self
            .groups
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        transport.save(&tx)?;
        // An endpoint without a direct address cannot be silently reconfigured.
        // Test the whole pool before publishing a change to the local policy.
        load_relay(&tx)?;
        let response = delivery_settings(&tx)?;
        tx.commit()?;
        Ok(response)
    }

    pub(crate) fn preview_contact(&self, source: &str) -> Result<Value> {
        let transport = GroupTransport::load(self.groups.db)?;
        Ok(json!({"contact": ContactCard::parse(source)?.validate(transport)?.summary()}))
    }

    fn sync_projection(
        &self,
        room: ConversationId,
        published: usize,
        received: usize,
        status: &str,
    ) -> Result<Value> {
        let name = self.group_name(room)?;
        let messages = self.timeline(room)?;
        let queued = self.groups.pending_count(room)?;
        Ok(json!({
            "room": self.summary(room, name)?,
            "messages": messages,
            "sync": {"published": published, "received": received, "queued": queued, "status": status},
        }))
    }
}

fn delivery_settings(db: &Connection) -> Result<Value> {
    let transport = GroupTransport::load(db)?;
    let relay_defaults = use_default_relays(db)?;
    let manual_routes = load_routes(db)?
        .into_iter()
        .map(|(slot, route)| route.summary(slot, transport))
        .collect::<Result<Vec<_>>>()?;
    let built_in_routes: Vec<_> = DEFAULT_RELAYS
        .iter()
        .enumerate()
        .map(|(index, relay)| json!({"slot": index + 1, "relay": relay, "builtin": true}))
        .collect();
    let routes = if relay_defaults {
        &built_in_routes
    } else {
        &manual_routes
    };
    let mut statement =
        db.prepare("SELECT card FROM native_group_contact_cards ORDER BY account,device")?;
    let cards = statement.query_map([], |row| row.get::<_, String>(0))?;
    let mut contacts = Vec::new();
    for card in cards {
        let checked = ContactCard::parse(&card?)?.validate(transport)?;
        contacts.push(checked.summary());
    }
    Ok(json!({
        "route": routes.first(),
        "routes": routes,
        "manual_routes": manual_routes,
        "relay_defaults": relay_defaults,
        "contacts": contacts,
        "invite": public_invite(db, transport)?,
        "transport": transport,
    }))
}

pub(crate) fn trust_contact<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    source: &str,
    expected: Digest,
) -> std::result::Result<Value, WorkspaceError> {
    let card = ContactCard::parse(source)?;
    let checked = card.validate(GroupTransport::load(store.native_groups().db)?)?;
    if checked.fingerprint != expected {
        return Err(SdkError::Policy.into());
    }
    with_selected_native(account, |identity| -> Result<Value> {
        Workspace::open(store.native_groups(), identity, false)?;
        store.pin_native_contact(checked.account, &card.ledger, &checked.pin)?;
        let workspace = Workspace::open(store.native_groups(), identity, false)?;
        workspace.groups.db.execute(
            "INSERT INTO native_group_contact_cards VALUES (?1,?2,?3)
             ON CONFLICT(account,device) DO UPDATE SET card=excluded.card",
            params![&checked.account[..], &checked.device[..], source],
        )?;
        let mut result = workspace.delivery_settings()?;
        result["contact"] = checked.summary();
        Ok(result)
    })?
    .map_err(WorkspaceError::Group)
}

fn projection<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    room: ConversationId,
    published: usize,
    received: usize,
    status: &str,
) -> std::result::Result<Value, WorkspaceError> {
    with_selected_native(account, |identity| {
        Workspace::open(store.native_groups(), identity, false)?
            .sync_projection(room, published, received, status)
    })?
    .map_err(WorkspaceError::Group)
}

/// Inspect the current MLS epoch before contacting any additional witness.
/// A relay-supplied member hint alone must never trigger that network request.
fn pending_addition_cards<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    batch: &ReceivedGroupControls,
    peers: &[CurrentContact<'_>],
    at: u64,
) -> std::result::Result<Vec<ContactCard>, WorkspaceError> {
    with_selected_native(account, |identity| -> Result<_> {
        let current = peers
            .iter()
            .map(|peer| store.authorize_native_contact(peer, at))
            .collect::<Result<Vec<_>>>()?;
        let workspace = Workspace::open(store.native_groups(), identity, false)?;
        if workspace.checkpoint != batch.checkpoint {
            return Err(SdkError::Policy);
        }
        let active = workspace.groups.load_active(batch.room)?;
        let transport = GroupTransport::load(workspace.groups.db)?;
        let mut added = BTreeSet::new();
        let mut cards = Vec::new();
        for envelope in &batch.envelopes {
            let TransitionIntent::Add {
                member,
                package_digest,
            } = envelope.intent
            else {
                continue;
            };
            if envelope.anchor != active.anchor()
                || envelope.epoch != active.epoch()
                || envelope.sender.account != active.anchor().owner
                || active.members().any(|existing| existing == member)
                || added.contains(&(member.account, member.device))
            {
                continue;
            }
            let Some(actor) = current
                .iter()
                .find(|peer| peer.identity() == envelope.sender)
            else {
                continue;
            };
            let Some(card) = load_card(workspace.groups.db, member)? else {
                continue;
            };
            let checked = card.validate(transport)?;
            if digest(&checked.package) != package_digest {
                continue;
            }
            let action = GroupAction::Add {
                leaf: TrustedLeaf {
                    leaf: &checked.leaf,
                    checkpoint: checked.leaf.checkpoint(),
                    ledger: &card.ledger,
                },
                package: &checked.package,
            };
            if !allows_settings_admission(workspace.groups.db, envelope.anchor, action)? {
                continue;
            }
            let Ok(control) = envelope.routed_control(*actor, action) else {
                continue;
            };
            if active.apply(*actor, action, control).is_ok() {
                added.insert((member.account, member.device));
                cards.push(card);
            }
        }
        Ok(cards)
    })?
    .map_err(WorkspaceError::Group)
}

pub(crate) fn sync<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    room: ConversationId,
    closed: &dyn Fn() -> bool,
) -> std::result::Result<Value, WorkspaceError> {
    let (route, cards, awaiting_peer) = with_selected_native(account, |identity| -> Result<_> {
        let workspace = Workspace::open(store.native_groups(), identity, false)?;
        let direct = workspace.groups.direct_contact(room)?;
        if direct.as_ref().is_some_and(|contact| contact.blocked) {
            return Err(SdkError::Policy);
        }
        let local = workspace.authority(&workspace.local_package(room)?)?;
        let mut cards = Vec::new();
        for member in workspace.groups.members(room)? {
            if member == local.trusted().identity() {
                continue;
            }
            cards.push(load_card(workspace.groups.db, member)?);
        }
        let awaiting_peer = direct.is_some_and(|contact| !contact.peer_member);
        Ok((load_relay(workspace.groups.db)?, cards, awaiting_peer))
    })??;
    if awaiting_peer {
        return projection(account, store, room, 0, 0, "waiting_for_contact");
    }
    let Some(relay) = route else {
        return projection(account, store, room, 0, 0, "route_required");
    };
    let Some(cards) = cards.into_iter().collect::<Option<Vec<_>>>() else {
        return projection(account, store, room, 0, 0, "waiting_for_contact");
    };
    let started = Instant::now();
    let elapsed = || started.elapsed().as_secs();
    let cancelled = || closed() || started.elapsed() >= SYNC_DEADLINE;
    let mut peers = Vec::with_capacity(cards.len());
    for card in &cards {
        match lease(store, card, &elapsed, &cancelled) {
            Ok(peer) => peers.push(peer),
            Err(WorkspaceError::Group(SdkError::Policy) | WorkspaceError::Relay(_)) => {
                return projection(account, store, room, 0, 0, "waiting_for_contact");
            }
            Err(error) => return Err(error),
        }
    }
    for peer in &peers {
        store.authorize_native_contact(peer, elapsed())?;
    }
    let addition_cards;
    let mut additional_peers = Vec::new();
    if !peers.is_empty() {
        let clock = || {
            Ok(GroupControlTime {
                monotonic: elapsed(),
                unix: wall_seconds()?,
            })
        };
        let transport = GroupControlRelay {
            relay: &relay,
            clock: &clock,
            cancelled: &cancelled,
        };
        let batch = match read_selected_group_controls(
            account,
            store,
            room,
            Timestamp::from(0u64),
            &transport,
        ) {
            Ok(batch) => batch,
            Err(WorkspaceError::Group(SdkError::Policy)) => {
                return projection(account, store, room, 0, 0, "waiting_for_contact");
            }
            Err(WorkspaceError::Relay(_) | WorkspaceError::Group(SdkError::Cancelled)) => {
                return projection(account, store, room, 0, 0, "waiting_for_relay");
            }
            Err(error) => return Err(error),
        };
        addition_cards = pending_addition_cards(account, store, &batch, &peers, elapsed())?;
        let stopped = || cancelled() || !still_selected(account, batch.checkpoint);
        for card in &addition_cards {
            match lease(store, card, &elapsed, &stopped) {
                Ok(peer) => additional_peers.push(peer),
                Err(WorkspaceError::Group(SdkError::Policy) | WorkspaceError::Relay(_)) => {
                    return projection(account, store, room, 0, 0, "waiting_for_contact");
                }
                Err(error) => return Err(error),
            }
        }
        let packages = cards
            .iter()
            .chain(&addition_cards)
            .map(|card| {
                STANDARD
                    .decode(&card.package)
                    .map_err(|_| SdkError::InvalidRequest)
            })
            .collect::<Result<Vec<_>>>()?;
        let control_peers = peers
            .iter()
            .chain(&additional_peers)
            .zip(&packages)
            .map(|(contact, package)| GroupControlPeer { contact, package })
            .collect::<Vec<_>>();
        let controls =
            apply_selected_group_controls(account, store, &batch, &control_peers, clock()?);
        match controls {
            Ok(outcomes)
                if outcomes.iter().any(|outcome| {
                    matches!(
                        outcome,
                        ControlOutcome::Removed { .. } | ControlOutcome::Conflict
                    )
                }) =>
            {
                return projection(account, store, room, 0, 0, "waiting_for_contact");
            }
            Ok(_) => {}
            Err(WorkspaceError::Group(SdkError::Policy)) => {
                return projection(account, store, room, 0, 0, "waiting_for_contact");
            }
            Err(WorkspaceError::Relay(_) | WorkspaceError::Group(SdkError::Cancelled)) => {
                return projection(account, store, room, 0, 0, "waiting_for_relay");
            }
            Err(error) => return Err(error),
        }
        let current_roster = with_selected_native(account, |identity| -> Result<_> {
            let workspace = Workspace::open(store.native_groups(), identity, false)?;
            let local = workspace
                .authority(&workspace.local_package(room)?)?
                .trusted()
                .identity();
            Ok(workspace
                .groups
                .members(room)?
                .into_iter()
                .filter(|member| *member != local)
                .all(|member| {
                    peers
                        .iter()
                        .chain(&additional_peers)
                        .any(|peer| peer.identity() == member)
                }))
        })??;
        if !current_roster {
            return projection(account, store, room, 0, 0, "waiting_for_contact");
        }
        if selected_group_controls(account, store, room)?
            .iter()
            .any(|control| control.confirmed && !control.pending.is_empty())
        {
            return projection(account, store, room, 0, 0, "waiting_for_relay");
        }
    }
    let published = match publish_selected_group(account, store, room, &relay, &cancelled) {
        Ok(count) => count,
        Err(WorkspaceError::Group(SdkError::Cancelled)) => {
            return projection(account, store, room, 0, 0, "waiting_for_relay");
        }
        Err(error) => return Err(error),
    };
    let peers = peers.iter().chain(&additional_peers).collect::<Vec<_>>();
    let history = GroupHistory {
        relay: &relay,
        since: Timestamp::from(0u64),
        peers: &peers,
    };
    match receive_selected_group(account, store, room, history, &elapsed, &cancelled) {
        Ok(received) => {
            let mut receipt =
                projection(account, store, room, published, received, "synchronized")?;
            if receipt["sync"]["queued"].as_u64().unwrap_or(0) > 0 {
                receipt["sync"]["status"] = json!("waiting_for_relay");
            }
            Ok(receipt)
        }
        Err(WorkspaceError::Relay(
            RelayFailure::Cancelled | RelayFailure::Unavailable | RelayFailure::Rejected,
        ))
        | Err(WorkspaceError::Group(SdkError::Cancelled)) => {
            projection(account, store, room, published, 0, "waiting_for_relay")
        }
        Err(error) => Err(error),
    }
}

impl Workspace<'_, '_> {
    fn group_name(&self, room: ConversationId) -> Result<String> {
        self.groups
            .db
            .query_row(
                "SELECT name FROM native_group_workspace_rooms WHERE room=?1",
                [&room.0[..]],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(SdkError::UnknownRoom)
    }

    pub(crate) fn create_direct(&mut self, peer: Digest, name: &str) -> Result<WorkspaceRoom> {
        let name = checked_name(name)?;
        let known: bool = self.groups.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM native_group_contact_cards WHERE account=?1)",
            [&peer[..]],
            |row| row.get(0),
        )?;
        if !known || self.groups.direct_peer_is_blocked(peer)? {
            return Err(SdkError::Policy);
        }
        let existing = self
            .groups
            .db
            .query_row(
                "SELECT scope.room,workspace.name FROM native_direct_workspace scope
             JOIN native_group_workspace_rooms workspace ON workspace.room=scope.room
             JOIN native_group_states state ON state.room=scope.room
             WHERE scope.peer=?1 AND state.removed IS NULL AND state.conflict IS NULL
             ORDER BY workspace.rowid DESC LIMIT 1",
                [&peer[..]],
                |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        if let Some((room, name)) = existing {
            return self.summary(
                ConversationId(room.try_into().map_err(|_| SdkError::Storage)?),
                name,
            );
        }
        let anchor = self.create_native(name, Some(peer))?;
        self.summary(anchor.room, name.to_owned())
    }

    pub(crate) fn change_direct_policy(
        &mut self,
        room: ConversationId,
        policy: DirectPolicy,
    ) -> Result<WorkspaceRoom> {
        let name = self.group_name(room)?;
        match policy {
            DirectPolicy::Block(blocked) => self.groups.block_direct_contact(room, blocked)?,
            DirectPolicy::Receipts(enabled) => self.groups.set_direct_receipts(room, enabled)?,
        }
        self.summary(room, name)
    }
}

pub(crate) enum DirectPolicy {
    Block(bool),
    Receipts(bool),
}
