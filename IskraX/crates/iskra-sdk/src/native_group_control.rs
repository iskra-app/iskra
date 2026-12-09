use iskra_x_core::{
    accounts::{
        Digest,
        delivery::{Advertisement, DeliverySecret, Purpose, VerifiedDelivery},
    },
    native_mls::group::{CommitEnvelope, GroupAction, MemberIdentity, TransitionIntent},
};
use nostr::prelude::{Keys, PublicKey};
use zeroize::Zeroizing;

#[path = "native_group_invitation.rs"]
mod invitation;
pub use invitation::*;
#[path = "native_group_presence.rs"]
mod presence_signals;
pub use presence_signals::*;

use super::*;
use crate::{
    native_delivery::PROVISIONAL_DELIVERY_KIND,
    native_groups::{ControlOutcome, RoutedGroupControl},
};

pub(crate) fn migrate_control(db: &Connection) -> Result<()> {
    invitation::migrate(db)?;
    presence_signals::migrate(db)?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS native_group_control_plan (
            room BLOB NOT NULL,
            operation BLOB NOT NULL,
            checkpoint BLOB NOT NULL,
            PRIMARY KEY(room,operation),
            FOREIGN KEY(room,operation) REFERENCES native_group_outbox(room,id) ON DELETE CASCADE
        ) STRICT;
        CREATE TABLE IF NOT EXISTS native_group_control_delivery (
            room BLOB NOT NULL,
            operation BLOB NOT NULL,
            account BLOB NOT NULL CHECK(length(account)=32),
            device BLOB NOT NULL CHECK(length(device)=32),
            purpose INTEGER NOT NULL,
            route BLOB NOT NULL CHECK(length(route)=32),
            event_id BLOB NOT NULL CHECK(length(event_id)=32),
            event BLOB NOT NULL,
            acknowledged INTEGER NOT NULL DEFAULT 0 CHECK(acknowledged IN (0,1)),
            PRIMARY KEY(room,operation,account,device),
            FOREIGN KEY(room,operation) REFERENCES native_group_outbox(room,id) ON DELETE CASCADE
        ) STRICT;",
    )?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn drop_control_for_migration_test(db: &Connection) -> Result<()> {
    presence_signals::drop_for_migration_test(db)?;
    invitation::drop_for_migration_test(db)?;
    db.execute_batch(
        "DROP TABLE IF EXISTS native_group_control_delivery;
                      DROP TABLE IF EXISTS native_group_control_plan;",
    )?;
    Ok(())
}

pub enum SelectedGroupAction<'a> {
    Add {
        contact: &'a CurrentContact<'a>,
        package: &'a [u8],
    },
    Update,
    Remove {
        member: MemberIdentity,
    },
}

impl<'a> SelectedGroupAction<'a> {
    fn authorize<C: Clock>(self, store: &Store<C>, monotonic: u64) -> Result<GroupAction<'a>> {
        match self {
            Self::Add { contact, package } => {
                let leaf = store.authorize_native_contact(contact, monotonic)?;
                if !leaf.leaf.matches_key_package(package) {
                    return Err(SdkError::Policy);
                }
                Ok(GroupAction::Add { leaf, package })
            }
            Self::Update => Ok(GroupAction::Update),
            Self::Remove { member } => Ok(GroupAction::Remove { member }),
        }
    }
}

pub struct GroupControlRoute<'a> {
    pub contact: &'a CurrentContact<'a>,
    pub package: &'a [u8],
    pub advertisement: &'a Advertisement,
}

impl<'a> GroupControlRoute<'a> {
    fn authorize<C: Clock>(
        &self,
        store: &Store<C>,
        at: GroupControlTime,
    ) -> Result<VerifiedDelivery<'a>> {
        let trusted = store.authorize_native_contact(self.contact, at.monotonic)?;
        self.advertisement
            .verify(trusted.leaf, self.package, trusted.ledger, at.unix)
            .map_err(|_| SdkError::Policy)
    }
}

#[derive(Clone, Copy)]
pub struct GroupControlTime {
    pub monotonic: u64,
    pub unix: u64,
}

pub struct GroupControlRelay<'a> {
    pub relay: &'a dyn AuthenticatedRelay,
    pub clock: &'a dyn Fn() -> std::result::Result<GroupControlTime, SdkError>,
    pub cancelled: &'a dyn Fn() -> bool,
}

pub struct GroupControlPeer<'a> {
    pub contact: &'a CurrentContact<'a>,
    pub package: &'a [u8],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct SelectedGroupControl {
    pub room: ConversationId,
    pub id: Digest,
    pub epoch: u64,
    pub intent: TransitionIntent,
}

#[derive(Serialize)]
pub struct SelectedGroupControlProgress {
    pub control: SelectedGroupControl,
    pub confirmed: bool,
    pub pending: Vec<MemberIdentity>,
}

pub struct SelectedGroupLeaf {
    pub package: Vec<u8>,
    pub attestation: LeafAttestation,
}

pub fn selected_group_leaf<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    room: ConversationId,
) -> std::result::Result<SelectedGroupLeaf, WorkspaceError> {
    with_selected_native(account, |identity| {
        let workspace = Workspace::open(store.native_groups(), identity, false)?;
        let package = workspace.local_package(room)?;
        let actor = workspace.authority(&package)?;
        workspace.groups.application_route(room, actor.trusted())?;
        let attestation = attest(&workspace.identity, workspace.checkpoint, &package)?;
        Ok(SelectedGroupLeaf {
            package,
            attestation,
        })
    })?
    .map_err(WorkspaceError::Group)
}

pub fn begin_selected_group<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    name: &str,
) -> std::result::Result<ConversationId, WorkspaceError> {
    with_selected_native(account, |identity| {
        let mut workspace = Workspace::open(store.native_groups(), identity, true)?;
        Ok(workspace.create_native(checked_name(name)?, None)?.room)
    })?
    .map_err(WorkspaceError::Group)
}

/// Prepare the candidate and every addressed ciphertext in one SQLCipher
/// transaction. Publication is impossible until the local choice is explicit.
pub fn stage_selected_group_control<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    room: ConversationId,
    action: SelectedGroupAction<'_>,
    routes: &[GroupControlRoute<'_>],
    at: GroupControlTime,
) -> std::result::Result<SelectedGroupControl, WorkspaceError> {
    with_selected_native(account, |identity| {
        if routes.len() > 16 {
            return Err(SdkError::InvalidRequest);
        }
        let action = action.authorize(store, at.monotonic)?;
        let verified = routes
            .iter()
            .map(|route| Ok((route.contact.identity(), route.authorize(store, at)?)))
            .collect::<Result<Vec<_>>>()?;
        let mut workspace = Workspace::open(store.native_groups(), identity, false)?;
        let actor = workspace.authority(&workspace.local_package(room)?)?;
        let packet = workspace.groups.stage_observed(
            room,
            actor.trusted(),
            workspace.identity.device,
            action,
            |db, source, packet| {
                let checkpoint =
                    serde_json::to_vec(&actor.checkpoint).map_err(|_| SdkError::Storage)?;
                db.execute(
                    "INSERT INTO native_group_control_plan VALUES(?1,?2,?3)",
                    params![&room.0[..], &packet.id()[..], checkpoint],
                )?;
                let commit = packet.commit_envelope();
                let welcome = packet.welcome_envelope();
                let mut expected = source
                    .members()
                    .filter(|member| *member != commit.sender)
                    .collect::<Vec<_>>();
                expected.extend(welcome.as_ref().map(|envelope| envelope.target));
                if let TransitionIntent::Remove { member } = commit.intent
                    && !verified.iter().any(|(recipient, _)| *recipient == member)
                {
                    // A revoked Device may have no current address. Its
                    // absence must not prevent rekeying for the retained roster.
                    expected.retain(|recipient| *recipient != member);
                }
                if expected.len() != verified.len()
                    || expected.iter().any(|member| {
                        verified
                            .iter()
                            .filter(|(candidate, _)| candidate == member)
                            .count()
                            != 1
                    })
                {
                    return Err(SdkError::Policy);
                }
                let commit = serde_json::to_vec(&commit).map_err(|_| SdkError::Storage)?;
                let encoded_welcome = welcome
                    .as_ref()
                    .map(WelcomeEnvelope::encode_delivery)
                    .transpose()
                    .map_err(map_mls)?;
                if let Some((welcome, bytes)) = welcome.as_ref().zip(encoded_welcome.as_deref()) {
                    record_settings_welcome(db, packet.id(), actor.checkpoint, welcome, bytes)?;
                }
                for (member, route) in verified {
                    let (purpose, bytes) = if welcome.as_ref().is_some_and(|x| x.target == member) {
                        (
                            Purpose::Welcome,
                            encoded_welcome.as_deref().ok_or(SdkError::Storage)?,
                        )
                    } else {
                        (Purpose::Control, commit.as_slice())
                    };
                    let event = native_delivery::seal_for_relay(&route, purpose, bytes, at.unix)?;
                    let reference = route.reference(at.unix).map_err(|_| SdkError::Policy)?;
                    let bytes = serde_json::to_vec(&event).map_err(|_| SdkError::Storage)?;
                    db.execute(
                        "INSERT INTO native_group_control_delivery
                         (room,operation,account,device,purpose,route,event_id,event)
                         VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
                        params![
                            &room.0[..],
                            &packet.id()[..],
                            &member.account[..],
                            &member.device[..],
                            purpose as u8,
                            &reference[..],
                            &event.id.to_bytes()[..],
                            bytes
                        ],
                    )?;
                }
                Ok(())
            },
        )?;
        let commit = packet.commit_envelope();
        Ok(SelectedGroupControl {
            room,
            id: packet.id(),
            epoch: commit.epoch,
            intent: commit.intent,
        })
    })?
    .map_err(WorkspaceError::Group)
}

pub fn confirm_selected_group_control<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    room: ConversationId,
    id: Digest,
    action: SelectedGroupAction<'_>,
    monotonic: u64,
) -> std::result::Result<ControlOutcome, WorkspaceError> {
    with_selected_native(account, |identity| {
        let action = action.authorize(store, monotonic)?;
        let mut workspace = Workspace::open(store.native_groups(), identity, false)?;
        let actor = workspace.authority(&workspace.local_package(room)?)?;
        let packet = workspace
            .groups
            .outgoing(room, id)?
            .ok_or(SdkError::InvalidRequest)?;
        if packet.id() != id {
            return Err(SdkError::Storage);
        }
        packet
            .commit_envelope()
            .routed_control(actor.trusted(), action)
            .map_err(map_mls)?;
        workspace
            .groups
            .confirm_local(room, id, actor.trusted(), action)
    })?
    .map_err(WorkspaceError::Group)
}

/// Recover pending or confirmed operation identifiers after a process restart.
/// The returned payload contains recipient identities and public intent only.
pub fn selected_group_controls<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    room: ConversationId,
) -> std::result::Result<Vec<SelectedGroupControlProgress>, WorkspaceError> {
    with_selected_native(account, |identity| {
        let workspace = Workspace::open(store.native_groups(), identity, false)?;
        let actor = workspace.authority(&workspace.local_package(room)?)?;
        workspace.groups.application_route(room, actor.trusted())?;
        let db = &workspace.groups.db;
        let mut operations = db.prepare(
            "SELECT o.id,o.candidate IS NULL FROM native_group_outbox o
             JOIN native_group_control_plan p ON (p.room,p.operation)=(o.room,o.id)
             WHERE o.room=?1 ORDER BY o.epoch",
        )?;
        let mut destinations = db.prepare(
            "SELECT account,device FROM native_group_control_delivery
             WHERE room=?1 AND operation=?2 AND acknowledged=0 ORDER BY account,device",
        )?;
        let operations = operations.query_map([&room.0[..]], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, bool>(1)?))
        })?;
        let mut progress = Vec::new();
        for operation in operations {
            let (id, confirmed) = operation?;
            let id: Digest = id.try_into().map_err(|_| SdkError::Storage)?;
            let packet = workspace
                .groups
                .outgoing(room, id)?
                .ok_or(SdkError::Storage)?;
            let envelope = packet.commit_envelope();
            if packet.id() != id || envelope.sender != actor.trusted().identity() {
                return Err(SdkError::Storage);
            }
            let mut pending = Vec::new();
            let rows = destinations.query_map(params![&room.0[..], &id[..]], |row| {
                Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?))
            })?;
            for entry in rows {
                let (account, device) = entry?;
                pending.push(MemberIdentity {
                    account: account.try_into().map_err(|_| SdkError::Storage)?,
                    device: device.try_into().map_err(|_| SdkError::Storage)?,
                });
            }
            progress.push(SelectedGroupControlProgress {
                control: SelectedGroupControl {
                    room,
                    id,
                    epoch: envelope.epoch,
                    intent: envelope.intent,
                },
                confirmed,
                pending,
            });
        }
        Ok(progress)
    })?
    .map_err(WorkspaceError::Group)
}

impl Workspace<'_, '_> {
    fn authorize_control_publish(&self, room: ConversationId, id: Digest) -> Result<()> {
        let actor = self.authority(&self.local_package(room)?)?;
        self.groups.application_route(room, actor.trusted())?;
        let chosen: Option<Vec<u8>> = self
            .groups
            .db
            .query_row(
                "SELECT p.checkpoint FROM native_group_outbox o
             JOIN native_group_control_plan p ON (p.room,p.operation)=(o.room,o.id)
             WHERE o.room=?1 AND o.id=?2 AND candidate IS NULL",
                params![&room.0[..], &id[..]],
                |row| row.get(0),
            )
            .optional()?;
        let floor = serde_json::to_vec(&self.checkpoint).map_err(|_| SdkError::Storage)?;
        let packet = self
            .groups
            .outgoing(room, id)?
            .ok_or(SdkError::InvalidRequest)?;
        if chosen.as_deref() != Some(&floor)
            || packet.id() != id
            || packet.commit_envelope().sender != actor.trusted().identity()
        {
            return Err(SdkError::Policy);
        }
        Ok(())
    }
}

/// Retry one intended recipient on the original verified advertisement.
/// Losing a relay ACK keeps the identical signed event pending.
pub fn publish_selected_group_control<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    room: ConversationId,
    id: Digest,
    destination: &GroupControlRoute<'_>,
    transport: GroupControlRelay<'_>,
) -> std::result::Result<bool, WorkspaceError> {
    let at = (transport.clock)()?;
    let member = destination.contact.identity();
    let (checkpoint, reference, event) = with_selected_native(account, |identity| {
        let route = destination.authorize(store, at)?;
        let reference = route.reference(at.unix).map_err(|_| SdkError::Policy)?;
        let workspace = Workspace::open(store.native_groups(), identity, false)?;
        workspace.authorize_control_publish(room, id)?;
        let (expected, bytes, acknowledged): (Vec<u8>, Vec<u8>, bool) = workspace
            .groups
            .db
            .query_row(
                "SELECT event_id,event,acknowledged FROM native_group_control_delivery
                 WHERE room=?1 AND operation=?2 AND account=?3 AND device=?4 AND route=?5",
                params![
                    &room.0[..],
                    &id[..],
                    &member.account[..],
                    &member.device[..],
                    &reference[..]
                ],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?
            .ok_or(SdkError::Policy)?;
        let event = if acknowledged {
            None
        } else {
            let event: Event = serde_json::from_slice(&bytes).map_err(|_| SdkError::Storage)?;
            if event.kind != PROVISIONAL_DELIVERY_KIND
                || expected != event.id.to_bytes()
                || event.verify().is_err()
            {
                return Err(SdkError::Storage);
            }
            Some(event)
        };
        Ok((workspace.checkpoint, reference, event))
    })??;
    let Some(event) = event else {
        return Ok(true);
    };
    let stopped = || (transport.cancelled)() || !still_selected(account, checkpoint);
    match transport.relay.publish_event(&event, &stopped) {
        Ok(()) => with_selected_native(account, |identity| {
            let workspace = Workspace::open(store.native_groups(), identity, false)?;
            workspace.authorize_control_publish(room, id)?;
            Ok(workspace.groups.db.execute(
                "UPDATE native_group_control_delivery SET acknowledged=1
                 WHERE room=?1 AND operation=?2 AND account=?3 AND device=?4 AND route=?5",
                params![
                    &room.0[..],
                    &id[..],
                    &member.account[..],
                    &member.device[..],
                    &reference[..]
                ],
            )? == 1)
        })?
        .map_err(WorkspaceError::Group),
        Err(RelayFailure::Cancelled) => Err(SdkError::Cancelled.into()),
        Err(_) => Ok(false),
    }
}

pub(crate) fn still_selected(account: u64, checkpoint: Checkpoint) -> bool {
    with_selected_native(account, |identity| {
        identity
            .ledger
            .state()
            .is_ok_and(|state| state.checkpoint == checkpoint)
    })
    .unwrap_or(false)
}

pub fn finish_selected_group_control<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    room: ConversationId,
    id: Digest,
) -> std::result::Result<bool, WorkspaceError> {
    with_selected_native(account, |identity| {
        let mut workspace = Workspace::open(store.native_groups(), identity, false)?;
        workspace.authorize_control_publish(room, id)?;
        let pending = workspace
            .groups
            .db
            .query_row(
                "SELECT 1 FROM native_group_control_delivery
             WHERE room=?1 AND operation=?2 AND acknowledged=0 LIMIT 1",
                params![&room.0[..], &id[..]],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if pending {
            return Ok(false);
        }
        workspace.groups.finish_outgoing(room, id)
    })?
    .map_err(WorkspaceError::Group)
}

/// Recipient private key material is an in-process capability and has no
/// JSON representation. Only its independently Device-signed advertisement
/// may be passed to another account.
pub struct LocalGroupControlDelivery {
    secret: DeliverySecret,
    advertisement: Advertisement,
    package: Vec<u8>,
}

impl LocalGroupControlDelivery {
    pub fn advertisement(&self) -> &Advertisement {
        &self.advertisement
    }
}

pub fn prepare_selected_group_control_delivery(
    account: u64,
    package: &[u8],
    unix: u64,
    expires: u64,
) -> std::result::Result<LocalGroupControlDelivery, WorkspaceError> {
    with_selected_native(account, |identity| {
        LocalGroupControlDelivery::prepare(&identity, package, unix, expires)
    })?
    .map_err(WorkspaceError::Group)
}

impl LocalGroupControlDelivery {
    fn prepare(
        identity: &NativeIdentity<'_>,
        package: &[u8],
        unix: u64,
        expires: u64,
    ) -> Result<Self> {
        let head = identity
            .ledger
            .state()
            .map_err(|_| SdkError::Policy)?
            .checkpoint;
        let leaf = attest(identity, head, package)?
            .verify(head, package, identity.ledger)
            .map_err(|_| SdkError::Policy)?;
        let secret = DeliverySecret::generate().map_err(|_| SdkError::Mls)?;
        let mailbox = Keys::generate().public_key().to_bytes();
        let advertisement = secret
            .advertise(&leaf, package, identity.device, mailbox, unix, expires)
            .map_err(|_| SdkError::Policy)?;
        Ok(Self {
            secret,
            advertisement,
            package: package.to_vec(),
        })
    }

    fn verify(&self, identity: &NativeIdentity<'_>, unix: u64) -> Result<VerifiedDelivery<'_>> {
        let head = identity
            .ledger
            .state()
            .map_err(|_| SdkError::Policy)?
            .checkpoint;
        let leaf = attest(identity, head, &self.package)?
            .verify(head, &self.package, identity.ledger)
            .map_err(|_| SdkError::Policy)?;
        self.advertisement
            .verify(&leaf, &self.package, identity.ledger, unix)
            .map_err(|_| SdkError::Policy)
    }
}

fn open_local_mail(
    identity: &NativeIdentity<'_>,
    delivery: &LocalGroupControlDelivery,
    event: &Event,
    expected: Purpose,
    unix: u64,
) -> Result<Zeroizing<Vec<u8>>> {
    let address = delivery.verify(identity, unix)?;
    let (purpose, bytes) =
        native_delivery::open_from_relay(&delivery.secret, &address, event, unix)?;
    if purpose != expected {
        return Err(SdkError::Policy);
    }
    Ok(bytes)
}

fn open_local_welcome(
    identity: &NativeIdentity<'_>,
    delivery: &LocalGroupControlDelivery,
    event: &Event,
    unix: u64,
) -> Result<WelcomeEnvelope> {
    let bytes = open_local_mail(identity, delivery, event, Purpose::Welcome, unix)?;
    WelcomeEnvelope::decode_delivery(&bytes).map_err(map_mls)
}

pub fn open_selected_group_welcome(
    account: u64,
    delivery: &LocalGroupControlDelivery,
    event: &Event,
    unix: u64,
) -> std::result::Result<WelcomeEnvelope, WorkspaceError> {
    with_selected_native(account, |identity| {
        open_local_welcome(&identity, delivery, event, unix)
    })?
    .map_err(WorkspaceError::Group)
}

#[allow(clippy::too_many_arguments)]
pub fn ingest_selected_group_control<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    room: ConversationId,
    sender: &CurrentContact<'_>,
    action: SelectedGroupAction<'_>,
    delivery: &LocalGroupControlDelivery,
    event: &Event,
    at: GroupControlTime,
) -> std::result::Result<ControlOutcome, WorkspaceError> {
    with_selected_native(account, |identity| {
        let bytes = open_local_mail(&identity, delivery, event, Purpose::Control, at.unix)?;
        let envelope: CommitEnvelope =
            serde_json::from_slice(&bytes).map_err(|_| SdkError::InvalidRequest)?;
        let author = store.authorize_native_contact(sender, at.monotonic)?;
        let action = action.authorize(store, at.monotonic)?;
        let mut workspace = Workspace::open(store.native_groups(), identity, false)?;
        if envelope.anchor.room != room || workspace.local_package(room)? != delivery.package {
            return Err(SdkError::Policy);
        }
        workspace.groups.ingest_envelope(author, action, &envelope)
    })?
    .map_err(WorkspaceError::Group)
}

/// Retrieve a bounded mailbox snapshot and apply only controls whose exact
/// MLS sender and any Add package resolve to current independently pinned
/// contacts. The relay never supplies authority.
pub fn receive_selected_group_controls<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    room: ConversationId,
    since: Timestamp,
    peers: &[GroupControlPeer<'_>],
    transport: GroupControlRelay<'_>,
) -> std::result::Result<Vec<ControlOutcome>, WorkspaceError> {
    let batch = read_selected_group_controls(account, store, room, since, &transport)?;
    apply_selected_group_controls(account, store, &batch, peers, (transport.clock)()?)
}

pub(crate) struct ReceivedGroupControls {
    pub(crate) room: ConversationId,
    pub(crate) checkpoint: Checkpoint,
    pub(crate) envelopes: Vec<CommitEnvelope>,
    mailbox: PublicKey,
}

pub(crate) fn read_selected_group_controls<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    room: ConversationId,
    since: Timestamp,
    transport: &GroupControlRelay<'_>,
) -> std::result::Result<ReceivedGroupControls, WorkspaceError> {
    let at = (transport.clock)()?;
    let (checkpoint, mailbox) = with_selected_native(account, |identity| -> Result<_> {
        let workspace = Workspace::open(store.native_groups(), identity, false)?;
        let delivery = invitation::room_delivery(&workspace, room, at.unix)?;
        let route = delivery.verify(&workspace.identity, at.unix)?;
        let mailbox = PublicKey::from_slice(&route.mailbox()).map_err(|_| SdkError::Storage)?;
        Ok((workspace.checkpoint, mailbox))
    })??;
    let stopped = || (transport.cancelled)() || !still_selected(account, checkpoint);
    let events = transport
        .relay
        .mailbox_history(mailbox, PROVISIONAL_DELIVERY_KIND, since, &stopped)
        .map_err(WorkspaceError::Relay)?;
    let at = (transport.clock)()?;
    with_selected_native(account, |identity| {
        let workspace = Workspace::open(store.native_groups(), identity, false)?;
        if workspace.checkpoint != checkpoint {
            return Err(SdkError::Policy);
        }
        let delivery = invitation::room_delivery(&workspace, room, at.unix)?;
        let route = delivery.verify(&workspace.identity, at.unix)?;
        if route.mailbox() != mailbox.to_bytes() {
            return Err(SdkError::Policy);
        }
        let mut envelopes: Vec<CommitEnvelope> = events
            .iter()
            .filter_map(|event| {
                let (purpose, plaintext) =
                    native_delivery::open_from_relay(&delivery.secret, &route, event, at.unix)
                        .ok()?;
                if purpose != Purpose::Control {
                    return None;
                }
                serde_json::from_slice(&plaintext).ok()
            })
            .filter(|envelope: &CommitEnvelope| envelope.anchor.room == room)
            .collect();
        envelopes.sort_by_key(|envelope| envelope.epoch);
        Ok(ReceivedGroupControls {
            room,
            checkpoint,
            envelopes,
            mailbox,
        })
    })?
    .map_err(WorkspaceError::Group)
}

pub(crate) fn apply_selected_group_controls<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    batch: &ReceivedGroupControls,
    peers: &[GroupControlPeer<'_>],
    at: GroupControlTime,
) -> std::result::Result<Vec<ControlOutcome>, WorkspaceError> {
    with_selected_native(account, |identity| {
        let mut verified = Vec::new();
        for peer in peers {
            match store.authorize_native_contact(peer.contact, at.monotonic) {
                Ok(author) if author.leaf.matches_key_package(peer.package) => {
                    verified.push((author, peer.package));
                }
                Ok(_) | Err(SdkError::Policy) => {}
                Err(error) => return Err(error),
            }
        }
        let mut workspace = Workspace::open(store.native_groups(), identity, false)?;
        let room = batch.room;
        if workspace.checkpoint != batch.checkpoint {
            return Err(SdkError::Policy);
        }
        let delivery = invitation::room_delivery(&workspace, room, at.unix)?;
        let route = delivery.verify(&workspace.identity, at.unix)?;
        if route.mailbox() != batch.mailbox.to_bytes() {
            return Err(SdkError::Policy);
        }
        let routed = batch
            .envelopes
            .iter()
            .filter_map(|envelope| {
                let (actor, _) = verified
                    .iter()
                    .find(|(leaf, _)| leaf.identity() == envelope.sender)?;
                let action = match envelope.intent {
                    TransitionIntent::Add {
                        member,
                        package_digest,
                    } => {
                        let (leaf, package) = verified.iter().find(|(leaf, package)| {
                            leaf.identity() == member
                                && iskra_x_core::accounts::digest(package) == package_digest
                        })?;
                        GroupAction::Add {
                            leaf: *leaf,
                            package,
                        }
                    }
                    TransitionIntent::Update => GroupAction::Update,
                    TransitionIntent::Remove { member } => GroupAction::Remove { member },
                };
                Some(RoutedGroupControl {
                    actor: *actor,
                    action,
                    envelope,
                })
            })
            .collect::<Vec<_>>();
        let mut outcomes = Vec::new();
        'epochs: for batch in routed.chunk_by(|a, b| a.envelope.epoch == b.envelope.epoch) {
            if workspace.groups.freeze_competing_controls(room, batch)? {
                outcomes.push(ControlOutcome::Conflict);
                break;
            }
            for routed in batch {
                match workspace
                    .groups
                    .ingest_envelope(routed.actor, routed.action, routed.envelope)
                {
                    Ok(
                        outcome @ (ControlOutcome::Applied { .. } | ControlOutcome::Removed { .. }),
                    ) => outcomes.push(outcome),
                    Ok(ControlOutcome::Conflict) => {
                        outcomes.push(ControlOutcome::Conflict);
                        break 'epochs;
                    }
                    Ok(_) | Err(SdkError::Policy | SdkError::InvalidRequest | SdkError::Mls) => {}
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(outcomes)
    })?
    .map_err(WorkspaceError::Group)
}
