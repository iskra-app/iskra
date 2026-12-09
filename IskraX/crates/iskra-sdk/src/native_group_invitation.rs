use std::collections::BTreeSet;

use iskra_x_core::accounts::{digest, random};
use nostr::prelude::PublicKey;
use zeroize::Zeroizing;

use super::*;
use crate::storage::contacts::{allowed, blocked, set_allowed};

#[path = "native_settings_bootstrap.rs"]
mod settings_bootstrap;
pub use settings_bootstrap::*;

pub(super) fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS native_group_pending_invite (
            id BLOB PRIMARY KEY CHECK(length(id)=32),
            checkpoint BLOB NOT NULL,
            package BLOB NOT NULL,
            prepared BLOB NOT NULL,
            delivery BLOB NOT NULL,
            advertisement BLOB NOT NULL,
            issued INTEGER NOT NULL,
            expires INTEGER NOT NULL CHECK(expires>issued)
        ) STRICT;
        CREATE TABLE IF NOT EXISTS native_group_pending_welcome (
            invite BLOB NOT NULL REFERENCES native_group_pending_invite(id) ON DELETE CASCADE,
            event_id BLOB NOT NULL CHECK(length(event_id)=32),
            event BLOB NOT NULL,
            PRIMARY KEY(invite,event_id)
        ) STRICT;
        CREATE TABLE IF NOT EXISTS native_group_local_control_route (
            room BLOB PRIMARY KEY REFERENCES native_group_workspace_rooms(room),
            delivery BLOB NOT NULL,
            advertisement BLOB NOT NULL,
            expires INTEGER NOT NULL
        ) STRICT;",
    )?;
    Ok(())
}

#[cfg(test)]
pub(super) fn drop_for_migration_test(db: &Connection) -> Result<()> {
    db.execute_batch(
        "DROP TABLE IF EXISTS native_group_local_control_route;
         DROP TABLE IF EXISTS native_group_pending_welcome;
         DROP TABLE IF EXISTS native_group_pending_invite;",
    )?;
    Ok(())
}

#[derive(Serialize)]
pub struct GroupInviteDescriptor {
    pub id: Digest,
    pub package: Vec<u8>,
    pub attestation: LeafAttestation,
    pub advertisement: Advertisement,
    pub expires: u64,
}

/// Metadata decrypted for this local invite. Only explicit authenticated
/// acceptance promotes the sender to a room member.
#[derive(Clone, Copy, Serialize)]
pub struct UnverifiedGroupInvite {
    pub id: EventId,
    pub anchor: GroupAnchor,
    pub sender: MemberIdentity,
    pub epoch: u64,
}

struct Pending {
    prepared: PreparedLeaf,
    delivery: LocalGroupControlDelivery,
    issued: u64,
    expires: i64,
}

fn sql_time(seconds: u64) -> Result<i64> {
    i64::try_from(seconds).map_err(|_| SdkError::InvalidRequest)
}

fn encode<T: Serialize>(value: &T) -> Result<Zeroizing<Vec<u8>>> {
    Ok(Zeroizing::new(
        serde_json::to_vec(value).map_err(|_| SdkError::Storage)?,
    ))
}

fn decode<T: serde::de::DeserializeOwned>(bytes: Vec<u8>) -> Result<T> {
    serde_json::from_slice(&Zeroizing::new(bytes)).map_err(|_| SdkError::Storage)
}

fn load(workspace: &Workspace<'_, '_>, id: Digest, unix: u64) -> Result<Pending> {
    let floor = encode(&workspace.checkpoint)?;
    let (package, prepared, delivery, advertisement, issued, expires) = workspace
        .groups
        .db
        .query_row(
            "SELECT package,prepared,delivery,advertisement,issued,expires
             FROM native_group_pending_invite
             WHERE id=?1 AND checkpoint=?2 AND issued<=?3 AND expires>?3",
            params![&id[..], floor.as_slice(), sql_time(unix)?],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get::<_, i64>(4)?,
                    row.get(5)?,
                ))
            },
        )
        .optional()?
        .ok_or(SdkError::Policy)?;
    let pending = Pending {
        prepared: decode(prepared)?,
        delivery: LocalGroupControlDelivery {
            secret: decode(delivery)?,
            advertisement: decode(advertisement)?,
            package,
        },
        issued: u64::try_from(issued).map_err(|_| SdkError::Storage)?,
        expires,
    };
    if pending
        .prepared
        .key_package()
        .map_err(|_| SdkError::Storage)?
        != pending.delivery.package
    {
        return Err(SdkError::Storage);
    }
    Ok(pending)
}

/// The descriptor contains only the public KeyPackage, Device attestation and
/// independently signed delivery advertisement. MLS and HPKE keys stay in the
/// selected device's encrypted workspace.
pub fn prepare_selected_group_invite<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    at: GroupControlTime,
    expires: u64,
) -> std::result::Result<GroupInviteDescriptor, WorkspaceError> {
    with_selected_native(account, |identity| {
        let workspace = Workspace::open(store.native_groups(), identity, true)?;
        let prepared =
            PreparedLeaf::generate(workspace.identity.device).map_err(|_| SdkError::Mls)?;
        let package = prepared.key_package().map_err(|_| SdkError::Mls)?;
        let attestation = attest(&workspace.identity, workspace.checkpoint, &package)?;
        let delivery =
            LocalGroupControlDelivery::prepare(&workspace.identity, &package, at.unix, expires)?;
        let id = random().map_err(|_| SdkError::Mls)?;
        let floor = encode(&workspace.checkpoint)?;
        let db = workspace.groups.db;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM native_group_pending_invite WHERE expires<=?1 OR checkpoint<>?2",
            params![sql_time(at.unix)?, floor.as_slice()],
        )?;
        let count = tx.query_row(
            "SELECT count(*) FROM native_group_pending_invite",
            [],
            |row| row.get::<_, i64>(0),
        )?;
        if count >= 8 {
            return Err(SdkError::OperationConflict);
        }
        tx.execute(
            "INSERT INTO native_group_pending_invite VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                &id[..],
                floor.as_slice(),
                package,
                encode(&prepared)?.as_slice(),
                encode(&delivery.secret)?.as_slice(),
                encode(&delivery.advertisement)?.as_slice(),
                sql_time(at.unix)?,
                sql_time(expires)?,
            ],
        )?;
        tx.commit()?;
        Ok(GroupInviteDescriptor {
            id,
            package,
            attestation,
            advertisement: delivery.advertisement,
            expires,
        })
    })?
    .map_err(WorkspaceError::Group)
}

pub fn cancel_selected_group_invite<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    id: Digest,
) -> std::result::Result<bool, WorkspaceError> {
    with_selected_native(account, |identity| {
        let workspace = Workspace::open(store.native_groups(), identity, false)?;
        let tx = workspace
            .groups
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let canceled = tx.execute(
            "DELETE FROM native_group_pending_invite WHERE id=?1",
            [&id[..]],
        )? == 1;
        tx.execute(
            "DELETE FROM native_group_public_invite WHERE handle=?1",
            [&id[..]],
        )?;
        tx.commit()?;
        Ok(canceled)
    })?
    .map_err(WorkspaceError::Group)
}

fn read_pending_mail(
    workspace: &Workspace<'_, '_>,
    pending: &Pending,
    event: &Event,
    unix: u64,
) -> Result<WelcomeEnvelope> {
    let welcome = open_local_welcome(&workspace.identity, &pending.delivery, event, unix)?;
    let target = workspace
        .authority(&pending.delivery.package)?
        .trusted()
        .identity();
    if welcome.target != target
        || welcome.sender == target
        || welcome.epoch == 0
        || welcome.sender.account != welcome.anchor.owner
    {
        return Err(SdkError::Policy);
    }
    Ok(welcome)
}

fn load_selected_welcome(
    workspace: &Workspace<'_, '_>,
    id: Digest,
    event_id: EventId,
    unix: u64,
) -> Result<(Pending, WelcomeEnvelope)> {
    let pending = load(workspace, id, unix)?;
    let bytes = workspace
        .groups
        .db
        .query_row(
            "SELECT event FROM native_group_pending_welcome WHERE invite=?1 AND event_id=?2",
            params![&id[..], &event_id.0[..]],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(SdkError::Policy)?;
    let event: Event = decode(bytes)?;
    if event.id.to_bytes() != event_id.0 {
        return Err(SdkError::Storage);
    }
    let welcome = read_pending_mail(workspace, &pending, &event, unix)?;
    if !sender_allowed(workspace.groups.db, welcome.sender)? {
        return Err(SdkError::Policy);
    }
    Ok((pending, welcome))
}

fn sender_allowed(db: &Connection, sender: MemberIdentity) -> Result<bool> {
    if blocked(db, sender.account)? {
        return Ok(false);
    }
    if allowed(db)? {
        return Ok(true);
    }
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM native_group_contact_cards WHERE account=?1 AND device=?2)",
        params![&sender.account[..], &sender.device[..]],
        |row| row.get(0),
    )?)
}

impl Workspace<'_, '_> {
    pub(crate) fn invitation_policy(&self, updated: Option<bool>) -> Result<bool> {
        if let Some(updated) = updated {
            set_allowed(self.groups.db, updated)?;
        }
        allowed(self.groups.db)
    }
}

pub fn receive_selected_group_invites<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    id: Digest,
    relay: &dyn AuthenticatedRelay,
    at: GroupControlTime,
    cancelled: &dyn Fn() -> bool,
) -> std::result::Result<Vec<UnverifiedGroupInvite>, WorkspaceError> {
    let (checkpoint, mailbox, issued) = with_selected_native(account, |identity| -> Result<_> {
        let workspace = Workspace::open(store.native_groups(), identity, false)?;
        let pending = load(&workspace, id, at.unix)?;
        let route = pending.delivery.verify(&workspace.identity, at.unix)?;
        let mailbox = PublicKey::from_slice(&route.mailbox()).map_err(|_| SdkError::Storage)?;
        Ok((workspace.checkpoint, mailbox, pending.issued))
    })??;
    let stopped = || cancelled() || !still_selected(account, checkpoint);
    let events = relay
        .mailbox_history(
            mailbox,
            PROVISIONAL_DELIVERY_KIND,
            Timestamp::from(issued),
            &stopped,
        )
        .map_err(WorkspaceError::Relay)?;
    with_selected_native(account, |identity| {
        let workspace = Workspace::open(store.native_groups(), identity, false)?;
        let pending = load(&workspace, id, at.unix)?;
        let db = &workspace.groups.db;
        let mut stored = BTreeSet::new();
        visit_stored_welcomes(db, id, |event| {
            stored.insert(digest(event.content.as_bytes()));
            Ok(())
        })?;
        for event in events {
            if stored.len() >= 64 {
                break;
            }
            let ciphertext = digest(event.content.as_bytes());
            if !stored.contains(&ciphertext)
                && let Ok(welcome) = read_pending_mail(&workspace, &pending, &event, at.unix)
                && sender_allowed(db, welcome.sender)?
            {
                db.execute(
                    "INSERT OR IGNORE INTO native_group_pending_welcome(invite,event_id,event)
                     VALUES(?1,?2,?3)",
                    params![
                        &id[..],
                        &event.id.to_bytes()[..],
                        encode(&event)?.as_slice()
                    ],
                )?;
                stored.insert(ciphertext);
            }
        }
        pending_invites(&workspace, &pending, id, at.unix)
    })?
    .map_err(WorkspaceError::Group)
}

fn pending_invites(
    workspace: &Workspace<'_, '_>,
    pending: &Pending,
    id: Digest,
    unix: u64,
) -> Result<Vec<UnverifiedGroupInvite>> {
    let mut seen = BTreeSet::new();
    let mut invitations = Vec::new();
    visit_stored_welcomes(workspace.groups.db, id, |event| {
        if seen.insert(digest(event.content.as_bytes())) {
            let welcome = read_pending_mail(workspace, pending, &event, unix)?;
            if sender_allowed(workspace.groups.db, welcome.sender)? {
                invitations.push(UnverifiedGroupInvite {
                    id: EventId(event.id.to_bytes()),
                    anchor: welcome.anchor,
                    sender: welcome.sender,
                    epoch: welcome.epoch,
                });
            }
        }
        Ok(())
    })?;
    Ok(invitations)
}

fn visit_stored_welcomes(
    db: &Connection,
    invite: Digest,
    mut visit: impl FnMut(Event) -> Result<()>,
) -> Result<()> {
    let mut statement = db
        .prepare("SELECT event FROM native_group_pending_welcome WHERE invite=?1 ORDER BY rowid")?;
    let events = statement.query_map([&invite[..]], |row| row.get::<_, Vec<u8>>(0))?;
    for event in events {
        visit(decode(event?)?)?;
    }
    Ok(())
}

pub fn list_selected_group_invites<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    id: Digest,
    unix: u64,
) -> std::result::Result<Vec<UnverifiedGroupInvite>, WorkspaceError> {
    with_selected_native(account, |identity| {
        let workspace = Workspace::open(store.native_groups(), identity, false)?;
        let pending = load(&workspace, id, unix)?;
        pending_invites(&workspace, &pending, id, unix)
    })?
    .map_err(WorkspaceError::Group)
}

pub fn accept_selected_group_invite<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    id: Digest,
    event_id: EventId,
    name: &str,
    contacts: &[&CurrentContact<'_>],
    at: GroupControlTime,
) -> std::result::Result<GroupAnchor, WorkspaceError> {
    with_selected_native(account, |identity| {
        let name = checked_name(name)?;
        let mut roster = contacts
            .iter()
            .map(|contact| store.authorize_native_contact(contact, at.monotonic))
            .collect::<Result<Vec<_>>>()?;
        let mut workspace = Workspace::open(store.native_groups(), identity, false)?;
        if settings_bootstrap::reserved_settings_invite(workspace.groups.db, id)? {
            return Err(SdkError::Policy);
        }
        let (pending, welcome) = load_selected_welcome(&workspace, id, event_id, at.unix)?;
        let local = workspace.authority(&pending.delivery.package)?;
        roster.push(local.trusted());
        let invitation = Invitation {
            welcome: &welcome,
            roster: &roster,
        };
        let finalize = |db: &Connection, anchor: GroupAnchor| {
            if db.execute(
                "DELETE FROM native_group_pending_invite WHERE id=?1",
                [&id[..]],
            )? != 1
            {
                return Err(SdkError::OperationConflict);
            }
            save_room_delivery(db, anchor.room, &pending.delivery, pending.expires)
        };
        let room = welcome.anchor.room;
        match workspace.groups.status(room) {
            Err(SdkError::UnknownRoom) => {
                let active = NativeGroup::join(pending.prepared, local.trusted(), invitation)
                    .map_err(map_mls)?;
                workspace.attach_room_observed(active, name, &pending.delivery.package, finalize)
            }
            Ok((GroupStatus::Removed, _)) => {
                workspace.local_package(room)?;
                workspace.groups.rejoin_observed(
                    room,
                    pending.prepared,
                    local.trusted(),
                    invitation,
                    |db| {
                        db.execute(
                            "UPDATE native_group_workspace_rooms SET package=?1 WHERE room=?2",
                            params![&pending.delivery.package, &room.0[..]],
                        )?;
                        finalize(db, welcome.anchor)
                    },
                )?;
                Ok(welcome.anchor)
            }
            Err(error) => Err(error),
            Ok(_) => Err(SdkError::OperationConflict),
        }
    })?
    .map_err(WorkspaceError::Group)
}

pub fn load_selected_group_control_delivery<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    room: ConversationId,
    unix: u64,
) -> std::result::Result<LocalGroupControlDelivery, WorkspaceError> {
    with_selected_native(account, |identity| {
        let workspace = Workspace::open(store.native_groups(), identity, false)?;
        room_delivery(&workspace, room, unix)
    })?
    .map_err(WorkspaceError::Group)
}

pub(super) fn room_delivery(
    workspace: &Workspace<'_, '_>,
    room: ConversationId,
    unix: u64,
) -> Result<LocalGroupControlDelivery> {
    let package = workspace.local_package(room)?;
    let delivery = load_room_delivery(workspace, room, package, unix)?.ok_or(SdkError::Policy)?;
    delivery.verify(&workspace.identity, unix)?;
    Ok(delivery)
}

#[derive(Serialize)]
pub struct GroupRoomControlDescriptor {
    pub package: Vec<u8>,
    pub attestation: LeafAttestation,
    pub advertisement: Advertisement,
}

/// Obtain this room's stable, encrypted local control address. An active
/// advertisement is reused so retries to it retain the same event bytes.
pub fn prepare_selected_group_room_delivery<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    room: ConversationId,
    unix: u64,
    expires: u64,
) -> std::result::Result<LocalGroupControlDelivery, WorkspaceError> {
    with_selected_native(account, |identity| {
        Workspace::open(store.native_groups(), identity, false)?
            .prepare_room_delivery(room, unix, expires)
    })?
    .map_err(WorkspaceError::Group)
}

/// Share the exact existing room MLS leaf and its Device-signed public
/// address. The private mailbox key stays in the SQLCipher workspace.
pub fn describe_selected_group_room_delivery<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    room: ConversationId,
    unix: u64,
    expires: u64,
) -> std::result::Result<GroupRoomControlDescriptor, WorkspaceError> {
    with_selected_native(account, |identity| {
        let workspace = Workspace::open(store.native_groups(), identity, false)?;
        let delivery = workspace.prepare_room_delivery(room, unix, expires)?;
        let attestation = attest(&workspace.identity, workspace.checkpoint, &delivery.package)?;
        Ok(GroupRoomControlDescriptor {
            package: delivery.package,
            advertisement: delivery.advertisement,
            attestation,
        })
    })?
    .map_err(WorkspaceError::Group)
}

impl Workspace<'_, '_> {
    fn prepare_room_delivery(
        &self,
        room: ConversationId,
        unix: u64,
        expires: u64,
    ) -> Result<LocalGroupControlDelivery> {
        let package = self.local_package(room)?;
        let actor = self.authority(&package)?;
        self.groups.application_route(room, actor.trusted())?;
        if let Some(delivery) = load_room_delivery(self, room, package.clone(), unix)?
            && delivery.verify(&self.identity, unix).is_ok()
        {
            return Ok(delivery);
        }
        let delivery = LocalGroupControlDelivery::prepare(&self.identity, &package, unix, expires)?;
        save_room_delivery(self.groups.db, room, &delivery, sql_time(expires)?)?;
        Ok(delivery)
    }
}

fn save_room_delivery(
    db: &Connection,
    room: ConversationId,
    delivery: &LocalGroupControlDelivery,
    expires: i64,
) -> Result<()> {
    db.execute(
        "INSERT INTO native_group_local_control_route VALUES(?1,?2,?3,?4)
         ON CONFLICT(room) DO UPDATE SET delivery=excluded.delivery,
           advertisement=excluded.advertisement,expires=excluded.expires",
        params![
            &room.0[..],
            encode(&delivery.secret)?.as_slice(),
            encode(&delivery.advertisement)?.as_slice(),
            expires
        ],
    )?;
    Ok(())
}

fn load_room_delivery(
    workspace: &Workspace<'_, '_>,
    room: ConversationId,
    package: Vec<u8>,
    unix: u64,
) -> Result<Option<LocalGroupControlDelivery>> {
    let candidate = workspace.groups.db.query_row(
        "SELECT delivery,advertisement FROM native_group_local_control_route WHERE room=?1 AND expires>?2",
        params![&room.0[..], sql_time(unix)?], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?))
        },
    ).optional()?;
    candidate
        .map(|(secret, advertisement)| {
            Ok(LocalGroupControlDelivery {
                secret: decode(secret)?,
                advertisement: decode(advertisement)?,
                package,
            })
        })
        .transpose()
}
