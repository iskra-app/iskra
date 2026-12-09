//! Explicit handoff for a confirmed same-account Settings group invitation.

use iskra_x_core::{native_mls::group::ApplicationEnvelope, organization_sync::OrganizationSync};
use serde::Deserialize;

use super::*;
use crate::native_groups::organization_sync_store::{
    OrganizationOutbox, OrganizationPacket, sync_error,
};

#[cfg(test)]
#[path = "settings_epoch_research.rs"]
mod epoch_research;

const VERSION: u8 = 1;
const MAX_CHALLENGE_SECS: u64 = 120;
const BOOTSTRAP_OUTBOX: OrganizationOutbox = OrganizationOutbox {
    load: "SELECT epoch,intent,ciphertext,packet FROM native_settings_bootstrap_snapshot
           WHERE room=?1 AND operation=?2",
    insert: "INSERT INTO native_settings_bootstrap_snapshot(room,epoch,operation,intent,ciphertext,packet)
             VALUES(?1,?2,?3,?4,?5,?6)",
};

pub(crate) fn migrate_settings_bootstrap(db: &Connection) -> Result<()> {
    db.execute_batch(include_str!("native_settings_bootstrap.sql"))?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn drop_settings_bootstrap_for_migration_test(db: &Connection) -> Result<()> {
    db.execute_batch(
        "DROP TABLE IF EXISTS native_settings_bootstrap_snapshot;
         DROP TABLE IF EXISTS native_settings_bootstrap_challenge;
         DROP TABLE IF EXISTS native_settings_bootstrap_offer;",
    )?;
    Ok(())
}

/// Retain the identity of a would-be Settings Welcome after the control
/// outbox retires. The applied commit is checked independently at handoff.
pub(crate) fn record_settings_welcome(
    db: &Connection,
    control: Digest,
    checkpoint: Checkpoint,
    welcome: &WelcomeEnvelope,
    bytes: &[u8],
) -> Result<()> {
    let dedicated: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM native_organization_sync WHERE room=?1)",
        [&welcome.anchor.room.0[..]],
        |row| row.get(0),
    )?;
    if !dedicated {
        return Ok(());
    }
    if welcome.sender.account != checkpoint.account || welcome.target.account != checkpoint.account
    {
        return Err(SdkError::Policy);
    }
    let epoch = welcome.epoch.checked_sub(1).ok_or(SdkError::Storage)?;
    db.execute(
        "INSERT INTO native_settings_bootstrap_offer
         (room,source_epoch,control,welcome,checkpoint,sender,target)
         VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![
            &welcome.anchor.room.0[..],
            sql_time(epoch)?,
            &control[..],
            &digest(bytes)[..],
            encode(&checkpoint)?.as_slice(),
            &welcome.sender.device[..],
            &welcome.target.device[..],
        ],
    )?;
    Ok(())
}

/// Opaque request for one already received, witnessed Welcome. Its random
/// challenge is a correlation value; independently witnessed members and
/// the actual MLS sender authorize the handoff.
#[derive(Clone, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsInviteRequest {
    version: u8,
    room: ConversationId,
    epoch: u64,
    checkpoint: Checkpoint,
    sender: MemberIdentity,
    target: MemberIdentity,
    welcome: Digest,
    challenge: Digest,
    issued: u64,
    expires: u64,
}

impl SettingsInviteRequest {
    pub fn room(&self) -> ConversationId {
        self.room
    }

    pub fn target(&self) -> MemberIdentity {
        self.target
    }

    fn token(&self) -> Result<Digest> {
        Ok(digest(&encode(&(
            "Iskra X Settings invite request v1",
            self,
        ))?))
    }

    fn check(&self, checkpoint: Checkpoint, unix: u64) -> Result<()> {
        if self.version != VERSION
            || self.checkpoint != checkpoint
            || self.sender.account != checkpoint.account
            || self.target.account != checkpoint.account
            || self.sender == self.target
            || self.challenge == [0; 32]
            || self.epoch == 0
            || unix < self.issued
            || unix >= self.expires
            || self.expires.saturating_sub(self.issued) > MAX_CHALLENGE_SECS
        {
            return Err(SdkError::Policy);
        }
        Ok(())
    }

    fn matches(&self, welcome: &WelcomeEnvelope) -> Result<()> {
        if self.room != welcome.anchor.room
            || self.epoch != welcome.epoch
            || self.sender != welcome.sender
            || self.target != welcome.target
            || self.welcome != digest(&welcome.encode_delivery().map_err(map_mls)?)
        {
            return Err(SdkError::Policy);
        }
        Ok(())
    }
}

fn stored_request(
    db: &Connection,
    invite: Digest,
    event: EventId,
) -> Result<Option<SettingsInviteRequest>> {
    db.query_row(
        "SELECT request FROM native_settings_bootstrap_challenge WHERE invite=?1 AND event=?2",
        params![&invite[..], &event.0[..]],
        |row| row.get(0),
    )
    .optional()?
    .map(decode)
    .transpose()
}

pub(super) fn reserved_settings_invite(db: &Connection, invite: Digest) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM native_settings_bootstrap_challenge WHERE invite=?1)",
        [&invite[..]],
        |row| row.get(0),
    )?)
}

fn require_unassigned(db: &Connection) -> Result<()> {
    let occupied = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM native_organization_sync)",
        [],
        |row| row.get::<_, bool>(0),
    )?;
    if occupied {
        return Err(SdkError::Policy);
    }
    Ok(())
}

fn checked_sender<'a>(
    welcome: &WelcomeEnvelope,
    checkpoint: Checkpoint,
    roster: &[TrustedLeaf<'a>],
) -> Result<TrustedLeaf<'a>> {
    if welcome.anchor.owner != checkpoint.account || welcome.target.account != checkpoint.account {
        return Err(SdkError::Policy);
    }
    if roster.iter().any(|member| member.checkpoint != checkpoint) {
        return Err(SdkError::Policy);
    }
    roster
        .iter()
        .copied()
        .find(|member| member.identity() == welcome.sender)
        .ok_or(SdkError::Policy)
}

/// Generate a fresh challenge only after a real MLS Welcome and the witnessed
/// same-account roster validate. A retry while it is fresh keeps the token.
pub fn prepare_selected_settings_invite<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    invite: Digest,
    event: EventId,
    contacts: &[&CurrentContact<'_>],
    at: GroupControlTime,
) -> std::result::Result<SettingsInviteRequest, WorkspaceError> {
    if contacts.len() > 16 {
        return Err(SdkError::InvalidRequest.into());
    }
    with_selected_native(account, |identity| {
        let mut roster = contacts
            .iter()
            .map(|contact| store.authorize_native_contact(contact, at.monotonic))
            .collect::<Result<Vec<_>>>()?;
        let workspace = Workspace::open(store.native_groups(), identity, false)?;
        require_unassigned(workspace.groups.db)?;
        let (pending, welcome) = load_selected_welcome(&workspace, invite, event, at.unix)?;
        checked_sender(&welcome, workspace.checkpoint, &roster)?;
        let local = workspace.authority(&pending.delivery.package)?;
        roster.push(local.trusted());
        let joined = NativeGroup::join(
            pending.prepared,
            local.trusted(),
            Invitation {
                welcome: &welcome,
                roster: &roster,
            },
        )
        .map_err(map_mls)?;
        OrganizationSync::new(&joined, local.trusted()).map_err(|_| SdkError::Policy)?;
        if let Some(request) = stored_request(workspace.groups.db, invite, event)? {
            request.check(workspace.checkpoint, at.unix)?;
            request.matches(&welcome)?;
            return Ok(request);
        }
        let expiration = at.unix.saturating_add(MAX_CHALLENGE_SECS);
        let request = SettingsInviteRequest {
            version: VERSION,
            room: welcome.anchor.room,
            epoch: welcome.epoch,
            checkpoint: workspace.checkpoint,
            sender: welcome.sender,
            target: welcome.target,
            welcome: digest(&welcome.encode_delivery().map_err(map_mls)?),
            challenge: random().map_err(|_| SdkError::Mls)?,
            issued: at.unix,
            expires: expiration.min(u64::try_from(pending.expires).map_err(|_| SdkError::Storage)?),
        };
        request.check(workspace.checkpoint, at.unix)?;
        workspace.groups.db.execute(
            "INSERT INTO native_settings_bootstrap_challenge VALUES(?1,?2,?3)",
            params![&invite[..], &event.0[..], encode(&request)?.as_slice()],
        )?;
        Ok(request)
    })?
    .map_err(WorkspaceError::Group)
}

/// Seal exactly one current MLS Settings snapshot for the confirmed Welcome.
/// This API has no transport side effects. Retries reuse identical MLS bytes.
pub fn stage_selected_settings_snapshot<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    request: &SettingsInviteRequest,
    contact: &CurrentContact<'_>,
    at: GroupControlTime,
) -> std::result::Result<OrganizationPacket, WorkspaceError> {
    with_selected_native(account, |identity| {
        let target = store.authorize_native_contact(contact, at.monotonic)?;
        let mut workspace = Workspace::open(store.native_groups(), identity, false)?;
        request.check(workspace.checkpoint, at.unix)?;
        let local = workspace.authority(&workspace.local_package(request.room)?)?;
        let (_, epoch) = workspace.groups.active_anchor(request.room)?;
        if local.trusted().identity() != request.sender
            || target.identity() != request.target
            || target.checkpoint != workspace.checkpoint
            || epoch != request.epoch
        {
            return Err(SdkError::Policy);
        }
        let source_epoch = sql_time(epoch.checked_sub(1).ok_or(SdkError::Policy)?)?;
        let confirmed: bool = workspace.groups.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM native_settings_bootstrap_offer o
             JOIN native_group_applied m ON m.room=o.room AND m.epoch=o.source_epoch AND m.id=o.control
             WHERE o.room=?1 AND o.source_epoch=?2 AND o.welcome=?3 AND o.checkpoint=?4
                          AND o.sender=?5 AND o.target=?6)",
            params![
                &request.room.0[..],
                source_epoch,
                &request.welcome[..],
                encode(&workspace.checkpoint)?.as_slice(),
                &request.sender.device[..],
                &request.target.device[..],
            ],
            |row| row.get(0),
        )?;
        if !confirmed {
            return Err(SdkError::Policy);
        }
        let token = request.token()?;
        let operation = digest(&encode(&("account_organization_welcome_v1", request.welcome))?);
        let intent = digest(&encode(&("account_organization_bootstrap_v1", target.identity(), token))?);
        workspace.groups.stage_organization_frame(
            request.room,
            local.trusted(),
            operation,
            intent,
            BOOTSTRAP_OUTBOX,
            |_, group, sync| {
                sync.seal_replica_snapshot(group, local.trusted(), target.identity(), token)
                    .map_err(sync_error)
            },
        )
    })?
    .map_err(WorkspaceError::Group)
}

pub struct SettingsInviteAcceptance<'a> {
    pub invite: Digest,
    pub event: EventId,
    pub name: &'a str,
    pub snapshot: &'a ApplicationEnvelope,
}

/// The explicit Settings path installs the new MLS state, its authenticated
/// organization winners, and single-use invitation consumption atomically.
pub fn accept_selected_settings_invite<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    acceptance: SettingsInviteAcceptance<'_>,
    contacts: &[&CurrentContact<'_>],
    at: GroupControlTime,
) -> std::result::Result<GroupAnchor, WorkspaceError> {
    if contacts.len() > 16 {
        return Err(SdkError::InvalidRequest.into());
    }
    let SettingsInviteAcceptance {
        invite,
        event,
        name,
        snapshot,
    } = acceptance;
    with_selected_native(account, |identity| {
        let mut roster = contacts
            .iter()
            .map(|contact| store.authorize_native_contact(contact, at.monotonic))
            .collect::<Result<Vec<_>>>()?;
        let mut workspace = Workspace::open(store.native_groups(), identity, false)?;
        require_unassigned(workspace.groups.db)?;
        let request =
            stored_request(workspace.groups.db, invite, event)?.ok_or(SdkError::Policy)?;
        request.check(workspace.checkpoint, at.unix)?;
        let (pending, welcome) = load_selected_welcome(&workspace, invite, event, at.unix)?;
        request.matches(&welcome)?;
        let sender = checked_sender(&welcome, workspace.checkpoint, &roster)?;
        if snapshot.anchor != welcome.anchor
            || snapshot.epoch != welcome.epoch
            || snapshot.sender != welcome.sender
        {
            return Err(SdkError::Policy);
        }
        let local = workspace.authority(&pending.delivery.package)?;
        roster.push(local.trusted());
        let mut group = NativeGroup::join(
            pending.prepared,
            local.trusted(),
            Invitation {
                welcome: &welcome,
                roster: &roster,
            },
        )
        .map_err(map_mls)?;
        let mut organization =
            OrganizationSync::new(&group, local.trusted()).map_err(|_| SdkError::Policy)?;
        organization
            .open_replica_snapshot(
                &mut group,
                local.trusted(),
                sender,
                request.token()?,
                snapshot,
            )
            .map_err(|_| SdkError::Policy)?;
        let organization = organization.snapshot().map_err(|_| SdkError::Storage)?;
        workspace.attach_room_observed(
            group,
            checked_name(name)?,
            &pending.delivery.package,
            |db, anchor| {
                require_unassigned(db)?;
                db.execute(
                    "INSERT INTO native_organization_sync(room,snapshot) VALUES(?1,?2)",
                    params![&anchor.room.0[..], organization.as_slice()],
                )?;
                if db.execute(
                    "DELETE FROM native_group_pending_invite WHERE id=?1",
                    [&invite[..]],
                )? != 1
                {
                    return Err(SdkError::OperationConflict);
                }
                save_room_delivery(db, anchor.room, &pending.delivery, pending.expires)
            },
        )
    })?
    .map_err(WorkspaceError::Group)
}
