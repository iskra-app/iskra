use iskra_x_core::accounts::presence::{self, Scope, VerifiedActivity};
use nostr::prelude::{Kind, PublicKey};

use super::*;

pub use iskra_x_core::accounts::presence::Activity;

/// Provisional Iskra X activity kind in the NIP-01 ephemeral range.
pub const NATIVE_ACTIVITY_KIND: Kind = Kind::Custom(26_107);
const MAX_ACTIVE_SIGNALS: usize = 256;

pub(super) fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS native_group_presence_policy (
            room BLOB NOT NULL REFERENCES native_group_workspace_rooms(room),
            account BLOB NOT NULL CHECK(length(account)=32),
            device BLOB NOT NULL CHECK(length(device)=32),
            online INTEGER NOT NULL CHECK(online IN (0,1)),
            typing INTEGER NOT NULL CHECK(typing IN (0,1)),
            PRIMARY KEY(room,account,device)
        ) STRICT;",
    )?;
    Ok(())
}

#[cfg(test)]
pub(super) fn drop_for_migration_test(db: &Connection) -> Result<()> {
    db.execute_batch("DROP TABLE IF EXISTS native_group_presence_policy")?;
    Ok(())
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct ActivityPermissions {
    pub online: bool,
    pub typing: bool,
}

impl ActivityPermissions {
    fn allows(self, activity: Activity) -> bool {
        match activity {
            Activity::Online => self.online,
            Activity::Typing { .. } => self.typing,
        }
    }
}

fn permissions(
    db: &Connection,
    room: ConversationId,
    recipient: MemberIdentity,
) -> Result<ActivityPermissions> {
    Ok(db.query_row(
        "SELECT online,typing FROM native_group_presence_policy WHERE room=?1 AND account=?2 AND device=?3",
        params![&room.0[..], &recipient.account[..], &recipient.device[..]],
        |row| Ok(ActivityPermissions { online: row.get(0)?, typing: row.get(1)? }),
    ).optional()?.unwrap_or_default())
}

pub fn set_selected_group_activity_permissions<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    room: ConversationId,
    recipient: MemberIdentity,
    value: ActivityPermissions,
) -> std::result::Result<(), WorkspaceError> {
    with_selected_native(account, |identity| {
        let blocked = store.native_peer_is_blocked(recipient.account)?;
        let workspace = Workspace::open(store.native_groups(), identity, false)?;
        let local = workspace.authority(&workspace.local_package(room)?)?;
        let db = &workspace.groups.db;
        if value == ActivityPermissions::default() {
            db.execute(
                "DELETE FROM native_group_presence_policy WHERE room=?1 AND account=?2 AND device=?3",
                params![&room.0[..], &recipient.account[..], &recipient.device[..]],
            )?;
        } else {
            if blocked || local.trusted().identity() == recipient
                || !workspace.groups.members(room)?.contains(&recipient)
            {
                return Err(SdkError::Policy);
            }
            db.execute(
                "INSERT INTO native_group_presence_policy VALUES(?1,?2,?3,?4,?5)
                 ON CONFLICT(room,account,device) DO UPDATE SET online=excluded.online,typing=excluded.typing",
                params![&room.0[..], &recipient.account[..], &recipient.device[..], value.online, value.typing],
            )?;
        }
        Ok(())
    })?.map_err(WorkspaceError::Group)
}

pub fn selected_group_activity_permissions<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    room: ConversationId,
    recipient: MemberIdentity,
) -> std::result::Result<ActivityPermissions, WorkspaceError> {
    with_selected_native(account, |identity| {
        let workspace = Workspace::open(store.native_groups(), identity, false)?;
        workspace.local_package(room)?;
        permissions(workspace.groups.db, room, recipient)
    })?
    .map_err(WorkspaceError::Group)
}

/// A dedicated random mailbox and HPKE key for one live room epoch. Only the
/// public Device-signed advertisement should be shared with a trusted peer.
pub struct GroupActivityInbox {
    delivery: LocalGroupControlDelivery,
    scope: Scope,
}

impl GroupActivityInbox {
    pub fn advertisement(&self) -> &Advertisement {
        self.delivery.advertisement()
    }
}

pub fn prepare_selected_group_activity_inbox<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    room: ConversationId,
    now: u64,
    expires: u64,
) -> std::result::Result<GroupActivityInbox, WorkspaceError> {
    with_selected_native(account, |identity| {
        let workspace = Workspace::open(store.native_groups(), identity, false)?;
        let package = workspace.local_package(room)?;
        let local = workspace.authority(&package)?;
        workspace.groups.application_route(room, local.trusted())?;
        let (room, epoch) = workspace.groups.active_anchor(room)?;
        let delivery =
            LocalGroupControlDelivery::prepare(&workspace.identity, &package, now, expires)?;
        let scope = Scope {
            room,
            epoch,
            recipient: local.trusted().identity(),
        };
        Ok(GroupActivityInbox { delivery, scope })
    })?
    .map_err(WorkspaceError::Group)
}

/// Form one opaque event after explicit consent for the exact current
/// recipient. The event stays in memory and has no outbox or retry record.
pub fn prepare_selected_group_activity<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    room: ConversationId,
    target: &GroupControlRoute<'_>,
    activity: Activity,
    at: GroupControlTime,
) -> std::result::Result<Option<Event>, WorkspaceError> {
    selected_activity_event(account, store, room, target, activity, at)
        .map(|result| result.map(|(_, event)| event))
}

fn selected_activity_event<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    room: ConversationId,
    target: &GroupControlRoute<'_>,
    activity: Activity,
    at: GroupControlTime,
) -> std::result::Result<Option<(Checkpoint, Event)>, WorkspaceError> {
    with_selected_native(account, |identity| {
        let recipient = target.contact.identity();
        if store.native_peer_is_blocked(recipient.account)? {
            return Ok(None);
        }
        let route = target.authorize(store, at)?;
        let workspace = Workspace::open(store.native_groups(), identity, false)?;
        let local = workspace.authority(&workspace.local_package(room)?)?;
        workspace.groups.application_route(room, local.trusted())?;
        if !workspace.groups.members(room)?.contains(&recipient)
            || !permissions(workspace.groups.db, room, recipient)?.allows(activity)
        {
            return Ok(None);
        }
        let (room, epoch) = workspace.groups.active_anchor(room)?;
        let clear = presence::sign(
            workspace.identity.ledger,
            workspace.identity.device,
            Scope {
                room,
                epoch,
                recipient,
            },
            activity,
            at.unix,
        )
        .map_err(|_| SdkError::Policy)?;
        let event = native_delivery::seal_for_relay_kind(
            &route,
            Purpose::Presence,
            NATIVE_ACTIVITY_KIND,
            &clear,
            at.unix,
        )?;
        Ok(Some((workspace.checkpoint, event)))
    })?
    .map_err(WorkspaceError::Group)
}

pub fn publish_selected_group_activity<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    room: ConversationId,
    target: &GroupControlRoute<'_>,
    activity: Activity,
    transport: GroupControlRelay<'_>,
) -> std::result::Result<bool, WorkspaceError> {
    let at = (transport.clock)()?;
    let Some((checkpoint, event)) =
        selected_activity_event(account, store, room, target, activity, at)?
    else {
        return Ok(false);
    };
    let expires = at.unix.saturating_add(activity.ttl());
    let expired = || (transport.clock)().is_ok_and(|at| at.unix >= expires);
    let stopped = || (transport.cancelled)() || expired() || !still_selected(account, checkpoint);
    match transport.relay.publish_event(&event, &stopped) {
        Ok(()) => Ok(true),
        Err(RelayFailure::Cancelled) if expired() => Ok(false),
        Err(RelayFailure::Cancelled) => Err(SdkError::Cancelled.into()),
        Err(_) => Ok(false),
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct ActivityStatus {
    pub online: bool,
    pub typing: bool,
}

#[derive(Default)]
pub struct GroupActivityState {
    scope: Option<Scope>,
    signals: BTreeMap<(Digest, Digest, u8), VerifiedActivity>,
}

impl GroupActivityState {
    pub fn clear(&mut self) {
        self.scope = None;
        self.signals.clear();
    }

    fn state(&mut self, scope: Scope, peer: Digest, now: u64) -> ActivityStatus {
        if self.scope != Some(scope) {
            return ActivityStatus::default();
        }
        self.signals.retain(|_, signal| signal.expires() > now);
        let mut result = ActivityStatus::default();
        for ((account, _, _), signal) in &self.signals {
            if *account != peer || signal.issued() > now {
                continue;
            }
            match signal.activity() {
                Activity::Online => result.online = true,
                Activity::Typing { active } => result.typing |= active,
            }
        }
        result
    }

    fn observe(
        &mut self,
        scope: Scope,
        sender: MemberIdentity,
        signal: VerifiedActivity,
        now: u64,
    ) -> bool {
        if self.scope != Some(scope) {
            self.clear();
            self.scope = Some(scope);
        }
        self.signals.retain(|_, previous| previous.expires() > now);
        let kind = u8::from(matches!(signal.activity(), Activity::Online));
        let key = (sender.account, sender.device, kind);
        if let Some(previous) = self.signals.get(&key) {
            let stops_typing = matches!(signal.activity(), Activity::Typing { active: false })
                && matches!(previous.activity(), Activity::Typing { active: true });
            if signal.issued() < previous.issued()
                || signal.issued() == previous.issued() && !stops_typing
            {
                return false;
            }
        } else if self.signals.len() >= MAX_ACTIVE_SIGNALS {
            return false;
        }
        self.signals.insert(key, signal);
        true
    }
}

pub fn selected_group_activity_state<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    inbox: &GroupActivityInbox,
    state: &mut GroupActivityState,
    peer: Digest,
    unix: u64,
) -> std::result::Result<ActivityStatus, WorkspaceError> {
    with_selected_native(account, |identity| {
        if store.native_peer_is_blocked(peer)? {
            return Ok(ActivityStatus::default());
        }
        let workspace = Workspace::open(store.native_groups(), identity, false)?;
        let room = inbox.scope.room.room;
        let (anchor, epoch) = workspace.groups.active_anchor(room)?;
        if anchor != inbox.scope.room
            || epoch != inbox.scope.epoch
            || !workspace
                .groups
                .members(room)?
                .iter()
                .any(|member| member.account == peer)
        {
            return Ok(ActivityStatus::default());
        }
        inbox.delivery.verify(&workspace.identity, unix)?;
        Ok(state.state(inbox.scope, peer, unix))
    })?
    .map_err(WorkspaceError::Group)
}

pub fn ingest_selected_group_activity<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    inbox: &GroupActivityInbox,
    peer: &CurrentContact<'_>,
    event: &Event,
    at: GroupControlTime,
    state: &mut GroupActivityState,
) -> std::result::Result<bool, WorkspaceError> {
    with_selected_native(account, |identity| {
        let sender = peer.identity();
        if store.native_peer_is_blocked(sender.account)? {
            return Ok(false);
        }
        let authorized = store.authorize_native_contact(peer, at.monotonic)?;
        let workspace = Workspace::open(store.native_groups(), identity, false)?;
        let room = inbox.scope.room.room;
        let (anchor, epoch) = workspace.groups.active_anchor(room)?;
        if anchor != inbox.scope.room
            || epoch != inbox.scope.epoch
            || !workspace.groups.members(room)?.contains(&sender)
        {
            return Ok(false);
        }
        let route = inbox.delivery.verify(&workspace.identity, at.unix)?;
        let (purpose, plaintext) = match native_delivery::open_from_relay_kind(
            &inbox.delivery.secret,
            &route,
            NATIVE_ACTIVITY_KIND,
            event,
            at.unix,
        ) {
            Ok(opened) => opened,
            Err(SdkError::Policy | SdkError::InvalidRequest) => return Ok(false),
            Err(error) => return Err(error),
        };
        if purpose != Purpose::Presence {
            return Ok(false);
        }
        let Ok(signal) = presence::verify(&plaintext, authorized, inbox.scope, at.unix) else {
            return Ok(false);
        };
        if signal.issued() != event.created_at.as_secs() {
            return Ok(false);
        }
        Ok(state.observe(inbox.scope, sender, signal, at.unix))
    })?
    .map_err(WorkspaceError::Group)
}

pub fn receive_selected_group_activity<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    inbox: &GroupActivityInbox,
    peers: &[&CurrentContact<'_>],
    state: &mut GroupActivityState,
    transport: GroupControlRelay<'_>,
) -> std::result::Result<bool, WorkspaceError> {
    let at = (transport.clock)()?;
    let (checkpoint, mailbox) = with_selected_native(account, |identity| -> Result<_> {
        let workspace = Workspace::open(store.native_groups(), identity, false)?;
        let (room, epoch) = workspace.groups.active_anchor(inbox.scope.room.room)?;
        if room != inbox.scope.room || epoch != inbox.scope.epoch {
            return Err(SdkError::Policy);
        }
        let route = inbox.delivery.verify(&workspace.identity, at.unix)?;
        let mailbox = PublicKey::from_slice(&route.mailbox()).map_err(|_| SdkError::Policy)?;
        Ok((workspace.checkpoint, mailbox))
    })??;
    let stopped = || (transport.cancelled)() || !still_selected(account, checkpoint);
    let Some(event) = transport
        .relay
        .next_ephemeral_mail(
            mailbox,
            NATIVE_ACTIVITY_KIND,
            Timestamp::from(at.unix),
            &stopped,
        )
        .map_err(WorkspaceError::Relay)?
    else {
        return Ok(false);
    };
    let at = (transport.clock)()?;
    for peer in peers.iter().take(16) {
        match ingest_selected_group_activity(account, store, inbox, peer, &event, at, state) {
            Ok(true) => return Ok(true),
            Ok(false) | Err(WorkspaceError::Group(SdkError::Policy)) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(false)
}
