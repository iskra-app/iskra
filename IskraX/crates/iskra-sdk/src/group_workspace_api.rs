//! Versioned C entry point for the selected account's native group workspace.

use std::{
    collections::BTreeMap,
    ffi::{CStr, CString, c_char},
    path::Path,
    sync::{
        Arc, LazyLock, Mutex, RwLock, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use iskra_x_core::{
    accounts::Digest,
    messages::{ConversationId, EventId, PollDefinition},
    native_mls::group::MemberIdentity,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    SdkError, Store, SystemClock,
    account_api::with_selected_native,
    accounts::AccountStoreError,
    group_workspace::{MessageChange, Workspace, WorkspaceError, network},
};

const VERSION: u8 = 1;
const MAX_REQUEST: usize = 128 * 1024;
static SESSIONS: LazyLock<Mutex<BTreeMap<u64, Arc<ActiveSession>>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));
static NEXT: AtomicU64 = AtomicU64::new(1);

struct Session {
    account: u64,
    groups: Store<SystemClock>,
}

struct ActiveSession {
    account: u64,
    session: Mutex<Session>,
    closed: AtomicBool,
    media_transport: RwLock<()>,
}

#[derive(Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    List,
    PublicRooms,
    ListPublicRoom {
        room: String,
        listed: bool,
    },
    PublishProfile {
        id: String,
        name: String,
        picture: Option<String>,
    },
    Create {
        name: String,
    },
    CreateDirect {
        account: String,
        name: String,
    },
    SetDirectReceipts {
        room: String,
        enabled: bool,
    },
    BlockDirectContact {
        room: String,
        blocked: bool,
    },
    SendReadReceipt {
        room: String,
        nonce: String,
        event_id: String,
    },
    RetryMessage {
        room: String,
        event_id: String,
    },
    Timeline {
        room: String,
    },
    Preview {
        room: String,
    },
    Search {
        query: String,
    },
    Send {
        room: String,
        nonce: String,
        text: String,
        reply_to: Option<String>,
        thread_root: Option<String>,
    },
    ForwardText {
        room: String,
        nonce: String,
        source_room: String,
        event_id: String,
    },
    CreatePoll {
        room: String,
        nonce: String,
        poll: PollDefinition,
        thread_root: Option<String>,
    },
    VotePoll {
        room: String,
        nonce: String,
        event_id: String,
        choices: Vec<u8>,
    },
    EndPoll {
        room: String,
        nonce: String,
        event_id: String,
    },
    SendAttachment {
        room: String,
        nonce: String,
        attachment_handle: u64,
        operation: String,
        reply_to: Option<String>,
        thread_root: Option<String>,
    },
    ChangeMessage {
        room: String,
        nonce: String,
        event_id: String,
        change: MessageChangeWire,
    },
    DeliverySettings,
    ConfigureDefaultRelays {
        enabled: Option<bool>,
    },
    SetTransport {
        transport: network::GroupTransport,
    },
    SetRoute {
        route: network::RouteInput,
        slot: Option<u8>,
    },
    RemoveRoute {
        slot: Option<u8>,
    },
    PreviewContact {
        descriptor: String,
    },
    TrustContact {
        descriptor: String,
        expected_fingerprint: String,
    },
    Sync {
        room: String,
    },
    PrepareInvite {
        witness: String,
    },
    DescribeGroup {
        room: String,
        witness: String,
    },
    ReceiveInvites {
        id: String,
    },
    InvitationPolicy,
    SetInvitationPolicy {
        allowed: bool,
    },
    RevokeInvite {
        id: String,
    },
    AcceptInvite {
        id: String,
        event_id: String,
        name: String,
        contacts: Option<Vec<ContactReference>>,
    },
    InviteContact {
        room: String,
        account: String,
        device: Option<String>,
    },
    GroupMembers {
        room: String,
    },
    RekeyGroup {
        room: String,
    },
    RemoveGroupMember {
        room: String,
        account: String,
        device: String,
    },
    SettingsSyncStatus,
    EnableSettingsSync {
        room: String,
    },
    SyncSettings,
    GetDraft {
        room: String,
    },
    SetDraft {
        room: String,
        nonce: String,
        text: Option<String>,
    },
    GroupOrganization,
    ChangeGroupOrganization {
        nonce: String,
        organization_change: network::settings::OrganizationChange,
    },
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum MessageChangeWire {
    Edit { text: String },
    Delete,
    Reaction { emoji: String, present: bool },
}

impl From<MessageChangeWire> for MessageChange {
    fn from(change: MessageChangeWire) -> Self {
        match change {
            MessageChangeWire::Edit { text } => Self::Edit(text),
            MessageChangeWire::Delete => Self::Delete,
            MessageChangeWire::Reaction { emoji, present } => Self::Reaction { emoji, present },
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ContactReference {
    account: String,
    device: String,
}

impl TryFrom<ContactReference> for MemberIdentity {
    type Error = SdkError;

    fn try_from(reference: ContactReference) -> Result<Self, Self::Error> {
        Ok(Self {
            account: id(&reference.account)?,
            device: id(&reference.device)?,
        })
    }
}

#[derive(Serialize)]
#[serde(untagged)]
enum Error {
    Storage(SdkError),
    Account(AccountStoreError),
}

impl From<WorkspaceError> for Error {
    fn from(error: WorkspaceError) -> Self {
        match error {
            WorkspaceError::Account(error) => Self::Account(error),
            WorkspaceError::Group(error) => Self::Storage(error),
            WorkspaceError::Relay(_) => Self::Storage(SdkError::Policy),
        }
    }
}

#[derive(Serialize)]
struct Reply {
    version: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<Error>,
}

pub(crate) fn id(value: &str) -> Result<Digest, SdkError> {
    if value.len() != 64
        || value
            .bytes()
            .any(|byte| !matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(SdkError::InvalidRequest);
    }
    let mut decoded = [0; 32];
    hex::decode_to_slice(value, &mut decoded).map_err(|_| SdkError::InvalidRequest)?;
    Ok(decoded)
}

impl Session {
    fn new(account: u64, path: &Path, key: &Digest) -> Result<Self, Error> {
        let groups = with_selected_native(account, |identity| {
            let mut store = Store::open(path, key, SystemClock)?;
            Workspace::open(store.native_groups(), identity, true)?;
            Ok(store)
        })
        .map_err(Error::Account)?
        .map_err(Error::Storage)?;
        Ok(Self { account, groups })
    }

    fn execute(
        &mut self,
        handle: u64,
        command: Request,
        closed: &dyn Fn() -> bool,
    ) -> Result<Value, Error> {
        if closed() {
            return Err(Error::Storage(SdkError::Cancelled));
        }
        // These entry points validate the selected account themselves at each
        // trust or I/O boundary, so they cannot hold a nested account lock.
        let command = match command {
            Request::PublicRooms => {
                return network::directory::list(self.account, &mut self.groups, closed)
                    .map_err(Into::into);
            }
            Request::ListPublicRoom { room, listed } => {
                return network::directory::set(
                    self.account,
                    &mut self.groups,
                    ConversationId(id(&room).map_err(Error::Storage)?),
                    listed,
                    closed,
                )
                .map_err(Into::into);
            }
            Request::PublishProfile {
                id: expected,
                name,
                picture,
            } => {
                return network::publish_profile(
                    self.account,
                    &mut self.groups,
                    id(&expected).map_err(Error::Storage)?,
                    &name,
                    picture.as_deref(),
                    closed,
                )
                .map_err(Into::into);
            }
            Request::SendAttachment {
                room,
                nonce,
                attachment_handle,
                operation,
                reply_to,
                thread_root,
            } => {
                let room = ConversationId(id(&room).map_err(Error::Storage)?);
                let nonce = id(&nonce).map_err(Error::Storage)?;
                let operation = id(&operation).map_err(Error::Storage)?;
                let reply = reply_to
                    .as_deref()
                    .map(id)
                    .transpose()
                    .map_err(Error::Storage)?
                    .map(EventId);
                let thread = thread_root
                    .as_deref()
                    .map(id)
                    .transpose()
                    .map_err(Error::Storage)?
                    .map(EventId);
                let attachment = crate::attachment_api::published_group_attachment(
                    attachment_handle,
                    self.account,
                    handle,
                    room,
                    operation,
                )
                .map_err(Error::Storage)?;
                return with_selected_native(self.account, |identity| {
                    if closed() {
                        return Err(SdkError::Cancelled);
                    }
                    let mut workspace =
                        Workspace::open(self.groups.native_groups(), identity, false)?;
                    let messages =
                        workspace.send_attachment(room, nonce, attachment, reply, thread)?;
                    Ok(json!({"messages": messages}))
                })
                .map_err(Error::Account)?
                .map_err(Error::Storage);
            }
            Request::TrustContact {
                descriptor,
                expected_fingerprint,
            } => {
                let expected = id(&expected_fingerprint).map_err(Error::Storage)?;
                return network::trust_contact(
                    self.account,
                    &mut self.groups,
                    &descriptor,
                    expected,
                )
                .map_err(Into::into);
            }
            Request::Sync { room } => {
                let room = ConversationId(id(&room).map_err(Error::Storage)?);
                return network::sync(self.account, &mut self.groups, room, closed)
                    .map_err(Into::into);
            }
            Request::PrepareInvite { witness } => {
                return network::prepare_invite(self.account, &mut self.groups, &witness)
                    .map_err(Into::into);
            }
            Request::DescribeGroup { room, witness } => {
                let room = ConversationId(id(&room).map_err(Error::Storage)?);
                return network::describe_group(self.account, &mut self.groups, room, &witness)
                    .map_err(Into::into);
            }
            Request::ReceiveInvites { id: invite } => {
                let invite = id(&invite).map_err(Error::Storage)?;
                return network::receive_invites(self.account, &mut self.groups, invite, closed)
                    .map_err(Into::into);
            }
            Request::RevokeInvite { id: invite } => {
                let invite = id(&invite).map_err(Error::Storage)?;
                return network::revoke_invite(self.account, &mut self.groups, invite)
                    .map_err(Into::into);
            }
            Request::AcceptInvite {
                id: invite,
                event_id,
                name,
                contacts,
            } => {
                let invite = id(&invite).map_err(Error::Storage)?;
                let event = EventId(id(&event_id).map_err(Error::Storage)?);
                let contacts = contacts
                    .map(|contacts| contacts.into_iter().map(MemberIdentity::try_from).collect())
                    .transpose()
                    .map_err(Error::Storage)?;
                return network::accept_invite(
                    self.account,
                    &mut self.groups,
                    invite,
                    event,
                    &name,
                    contacts,
                    closed,
                )
                .map_err(Into::into);
            }
            Request::InviteContact {
                room,
                account,
                device,
            } => {
                let room = ConversationId(id(&room).map_err(Error::Storage)?);
                let account = id(&account).map_err(Error::Storage)?;
                let device = device
                    .as_deref()
                    .map(id)
                    .transpose()
                    .map_err(Error::Storage)?;
                return network::apply_control(
                    self.account,
                    &mut self.groups,
                    room,
                    network::ControlRequest::Invite { account, device },
                    closed,
                )
                .map_err(Into::into);
            }
            Request::RekeyGroup { room } => {
                let room = ConversationId(id(&room).map_err(Error::Storage)?);
                return network::apply_control(
                    self.account,
                    &mut self.groups,
                    room,
                    network::ControlRequest::Rekey,
                    closed,
                )
                .map_err(Into::into);
            }
            Request::RemoveGroupMember {
                room,
                account,
                device,
            } => {
                let room = ConversationId(id(&room).map_err(Error::Storage)?);
                let member = MemberIdentity::try_from(ContactReference { account, device })
                    .map_err(Error::Storage)?;
                return network::apply_control(
                    self.account,
                    &mut self.groups,
                    room,
                    network::ControlRequest::Remove(member),
                    closed,
                )
                .map_err(Into::into);
            }
            Request::SyncSettings => {
                return network::settings::synchronize_settings(
                    self.account,
                    &mut self.groups,
                    closed,
                )
                .map_err(Into::into);
            }
            command => command,
        };
        with_selected_native(self.account, |identity| {
            let mut workspace = Workspace::open(self.groups.native_groups(), identity, false)?;
            let response = match command {
                Request::List => {
                    json!({"capabilities":["native_groups", "group_delivery", "group_contacts", "group_invites", "group_message_actions", "group_relay_pool", "group_private_transport", "group_private_media_transport", "group_shared_drafts", "group_membership_controls", "group_organization", "native_direct", "native_attachments", "group_invitation_policy", "group_search", "native_stickers", "public_room_directory", "group_room_preview", "group_rich_messages", "group_default_relays"], "rooms":workspace.rooms()?})
                }
                Request::Create { name } => {
                    let room = workspace.create(&name)?;
                    json!({"room":room, "rooms":workspace.rooms()?})
                }
                Request::CreateDirect { account, name } => {
                    let room = workspace.create_direct(id(&account)?, &name)?;
                    json!({"room":room, "rooms":workspace.rooms()?})
                }
                Request::SetDirectReceipts { room, enabled } => {
                    let room = workspace.change_direct_policy(ConversationId(id(&room)?), network::DirectPolicy::Receipts(enabled))?;
                    json!({"room":room})
                }
                Request::BlockDirectContact { room, blocked } => {
                    let room = workspace.change_direct_policy(ConversationId(id(&room)?), network::DirectPolicy::Block(blocked))?;
                    json!({"room":room})
                }
                Request::SendReadReceipt { room, nonce, event_id } => {
                    let messages = workspace.send_read_receipt(ConversationId(id(&room)?), id(&nonce)?, EventId(id(&event_id)?))?;
                    json!({"messages":messages})
                }
                Request::RetryMessage { room, event_id } => {
                    let messages = workspace.retry_message(ConversationId(id(&room)?), EventId(id(&event_id)?))?;
                    json!({"messages":messages})
                }
                Request::Timeline { room } => {
                    let room = ConversationId(id(&room)?);
                    json!({"messages": workspace.timeline(room)?, "queued": workspace.pending_count(room)?})
                }
                Request::Preview { room } => {
                    json!({"preview": workspace.preview(ConversationId(id(&room)?))?})
                }
                Request::Search { query } => json!({"hits":workspace.search(&query)?}),
                Request::Send {
                    room,
                    nonce,
                    text,
                    reply_to,
                    thread_root,
                } => {
                    let reply_to = reply_to.as_deref().map(id).transpose()?.map(EventId);
                    let root = thread_root.as_deref().map(id).transpose()?.map(EventId);
                    let messages =
                        workspace.send(ConversationId(id(&room)?), id(&nonce)?, text, reply_to, root)?;
                    json!({"messages":messages})
                }
                Request::ForwardText { room, nonce, source_room, event_id } => {
                    let messages = workspace.forward_text(ConversationId(id(&room)?), id(&nonce)?,
                        ConversationId(id(&source_room)?), EventId(id(&event_id)?))?;
                    json!({"messages":messages})
                }
                Request::CreatePoll { room, nonce, poll, thread_root } => {
                    let root = thread_root.as_deref().map(id).transpose()?.map(EventId);
                    let messages = workspace.create_poll(ConversationId(id(&room)?), id(&nonce)?, poll, root)?;
                    json!({"messages":messages})
                }
                Request::VotePoll { room, nonce, event_id, choices } => {
                    let messages = workspace.update_poll(ConversationId(id(&room)?), id(&nonce)?, EventId(id(&event_id)?), Some(choices))?;
                    json!({"messages":messages})
                }
                Request::EndPoll { room, nonce, event_id } => {
                    let messages = workspace.update_poll(ConversationId(id(&room)?), id(&nonce)?, EventId(id(&event_id)?), None)?;
                    json!({"messages":messages})
                }
                Request::ChangeMessage { room, nonce, event_id, change } => {
                    let messages = workspace.change_message(ConversationId(id(&room)?), id(&nonce)?, EventId(id(&event_id)?), change.into())?;
                    json!({"messages":messages})
                }
                Request::DeliverySettings => workspace.delivery_settings()?,
                Request::ConfigureDefaultRelays { enabled } => workspace.configure_default_relays(enabled)?,
                Request::SetTransport { transport } => workspace.set_transport(transport)?,
                Request::SetRoute { route, slot } => workspace.set_route(slot.unwrap_or(1), route)?,
                Request::RemoveRoute { slot } => workspace.remove_route(slot.unwrap_or(1))?,
                Request::PreviewContact { descriptor } => workspace.preview_contact(&descriptor)?,
                Request::InvitationPolicy => {
                    json!({"allow_strangers": workspace.invitation_policy(None)?})
                }
                Request::SetInvitationPolicy { allowed } => {
                    json!({"allow_strangers": workspace.invitation_policy(Some(allowed))?})
                }
                Request::SettingsSyncStatus => workspace.settings_status()?,
                Request::EnableSettingsSync { room } => workspace.enable_settings(ConversationId(id(&room)?))?,
                Request::GetDraft { room } => workspace.draft(ConversationId(id(&room)?))?,
                Request::GroupMembers { room } => workspace.group_members(ConversationId(id(&room)?))?,
                Request::SetDraft { room, nonce, text } => workspace.set_draft(ConversationId(id(&room)?), id(&nonce)?, text)?,
                Request::GroupOrganization => workspace.organization()?,
                Request::ChangeGroupOrganization { nonce, organization_change } => {
                    workspace.change_organization(id(&nonce)?, organization_change)?
                }
                Request::PublicRooms | Request::ListPublicRoom { .. } | Request::PublishProfile { .. }
                | Request::TrustContact { .. } | Request::Sync { .. } | Request::PrepareInvite { .. }
                | Request::DescribeGroup { .. } | Request::ReceiveInvites { .. }
                | Request::AcceptInvite { .. } | Request::InviteContact { .. } | Request::SyncSettings
                | Request::RekeyGroup { .. } | Request::RemoveGroupMember { .. } | Request::SendAttachment { .. }
                | Request::RevokeInvite { .. }
                => unreachable!("routed above"),
            };
            Ok(response)
        })
        .map_err(Error::Account)?
        .map_err(Error::Storage)
    }
}

pub(crate) fn with_visible_attachment<R>(
    group_handle: u64,
    account: u64,
    room: ConversationId,
    event: EventId,
    operation: impl FnOnce(crate::attachment_transfer::GroupAttachment) -> Result<R, SdkError>,
) -> Result<R, SdkError> {
    let active = SESSIONS
        .lock()
        .map_err(|_| SdkError::Storage)?
        .get(&group_handle)
        .cloned()
        .ok_or(SdkError::Cancelled)?;
    let mut group = active.session.try_lock().map_err(|_| SdkError::Busy)?;
    if group.account != account || active.closed.load(Ordering::Acquire) {
        return Err(SdkError::Policy);
    }
    with_selected_native(account, |identity| {
        if active.closed.load(Ordering::Acquire) {
            return Err(SdkError::Cancelled);
        }
        let workspace = Workspace::open(group.groups.native_groups(), identity, false)?;
        operation(workspace.visible_attachment(room, event)?)
    })
    .map_err(|_| SdkError::Policy)?
}

pub(crate) struct MediaWorkspace(Arc<ActiveSession>);

impl MediaWorkspace {
    pub(crate) fn open(account: u64, handle: Option<u64>) -> Result<Self, SdkError> {
        let sessions = SESSIONS.lock().map_err(|_| SdkError::Storage)?;
        let session = if let Some(handle) = handle {
            sessions.get(&handle).ok_or(SdkError::Cancelled)?
        } else {
            let mut candidates = sessions.values().filter(|group| group.account == account);
            let matched = candidates.next().ok_or(SdkError::Policy)?;
            if candidates.next().is_some() {
                return Err(SdkError::Policy);
            }
            matched
        };
        if session.account != account || session.closed.load(Ordering::Acquire) {
            return Err(SdkError::Policy);
        }
        Ok(Self(session.clone()))
    }

    pub(crate) fn with_transport<R>(
        &self,
        room: ConversationId,
        member: MemberIdentity,
        operation: impl FnOnce(network::GroupTransport, &dyn Fn() -> bool) -> Result<R, SdkError>,
    ) -> Result<R, SdkError> {
        // A policy transition cannot leave a previous direct operation
        // active after the newly selected private mode has taken effect.
        let _policy = self
            .0
            .media_transport
            .try_read()
            .map_err(|_| SdkError::Busy)?;
        let closed = || self.0.closed.load(Ordering::Acquire);
        let transport = {
            let mut group = self.0.session.try_lock().map_err(|_| SdkError::Busy)?;
            with_selected_native(group.account, |identity| {
                if closed() {
                    return Err(SdkError::Cancelled);
                }
                Workspace::open(group.groups.native_groups(), identity, false)?
                    .media_transport(room, member)
            })
            .map_err(|_| SdkError::Policy)??
        };
        operation(transport, &closed)
    }
}

pub(crate) struct VaultWorkspace(Weak<ActiveSession>);

impl VaultWorkspace {
    pub(crate) fn open(account: u64, handle: u64) -> Result<Self, SdkError> {
        let active = SESSIONS
            .lock()
            .map_err(|_| SdkError::Storage)?
            .get(&handle)
            .cloned()
            .ok_or(SdkError::Cancelled)?;
        let workspace = Self(Arc::downgrade(&active));
        workspace.with_store(|session| {
            if session.account != account {
                return Err(SdkError::Policy);
            }
            with_selected_native(account, |identity| {
                Workspace::open(session.groups.native_groups(), identity, false).map(|_| ())
            })
            .map_err(|_| SdkError::Policy)?
        })?;
        Ok(workspace)
    }

    pub(crate) fn closed(&self) -> bool {
        self.0
            .upgrade()
            .is_none_or(|active| active.closed.load(Ordering::Acquire))
    }

    pub(crate) fn with_groups<R, E: From<SdkError>>(
        &self,
        operation: impl FnOnce(&mut Store<SystemClock>) -> Result<R, E>,
    ) -> Result<R, E> {
        self.with_store(|session| operation(&mut session.groups))
    }

    pub(crate) fn with_transport<R, E: From<SdkError>>(
        &self,
        operation: impl FnOnce(network::GroupTransport) -> Result<R, E>,
    ) -> Result<R, E> {
        let active = self.0.upgrade().ok_or(SdkError::Cancelled)?;
        let _policy = active
            .media_transport
            .try_read()
            .map_err(|_| SdkError::Busy)?;
        let transport = self.with_groups(|source| {
            network::GroupTransport::load(source.native_groups().db).map_err(E::from)
        })?;
        operation(transport)
    }

    fn with_store<R, E: From<SdkError>>(
        &self,
        operation: impl FnOnce(&mut Session) -> Result<R, E>,
    ) -> Result<R, E> {
        let active = self.0.upgrade().ok_or(SdkError::Cancelled)?;
        let mut session = active.session.try_lock().map_err(|_| SdkError::Busy)?;
        if active.closed.load(Ordering::Acquire) {
            return Err(SdkError::Cancelled.into());
        }
        operation(&mut session)
    }
}

/// # Safety
/// `path` is NUL-terminated UTF-8. `key` points to 32 bytes valid during
/// this call. The handle must belong to the same loaded account SDK.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iskra_x_group_workspace_open(
    account: u64,
    path: *const c_char,
    key: *const u8,
) -> u64 {
    std::panic::catch_unwind(|| {
        if path.is_null() || key.is_null() {
            return 0;
        }
        let Ok(path) = (unsafe { CStr::from_ptr(path) }).to_str() else {
            return 0;
        };
        let key = unsafe { &*key.cast::<Digest>() };
        let Ok(session) = Session::new(account, Path::new(path), key) else {
            return 0;
        };
        let Ok(mut sessions) = SESSIONS.lock() else {
            return 0;
        };
        let handle = NEXT.fetch_add(1, Ordering::Relaxed);
        sessions.insert(
            handle,
            Arc::new(ActiveSession {
                account,
                session: Mutex::new(session),
                closed: AtomicBool::new(false),
                media_transport: RwLock::new(()),
            }),
        );
        handle
    })
    .unwrap_or(0)
}

/// # Safety
/// `request` points to `length` bytes valid during this call. Free the
/// returned buffer once with `iskra_x_group_workspace_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iskra_x_group_workspace_request(
    handle: u64,
    request: *const u8,
    length: usize,
) -> *mut c_char {
    std::panic::catch_unwind(|| {
        let result = (|| {
            if request.is_null() || length > MAX_REQUEST {
                return Err(Error::Storage(SdkError::InvalidRequest));
            }
            let input = unsafe { std::slice::from_raw_parts(request, length) };
            let command: Request = serde_json::from_slice(input)
                .map_err(|_| Error::Storage(SdkError::InvalidRequest))?;
            let session = SESSIONS
                .lock()
                .map_err(|_| Error::Storage(SdkError::Storage))?
                .get(&handle)
                .cloned()
                .ok_or(Error::Storage(SdkError::InvalidRequest))?;
            let _transport_change = if matches!(&command, Request::SetTransport { .. }) {
                Some(
                    session
                        .media_transport
                        .try_write()
                        .map_err(|_| Error::Storage(SdkError::Busy))?,
                )
            } else {
                None
            };
            let result = session
                .session
                .lock()
                .map_err(|_| Error::Storage(SdkError::Storage))?
                .execute(handle, command, &|| session.closed.load(Ordering::Acquire));
            if session.closed.load(Ordering::Acquire) {
                Err(Error::Storage(SdkError::Cancelled))
            } else {
                result
            }
        })();
        let reply = match result {
            Ok(data) => Reply {
                version: VERSION,
                data: Some(data),
                error: None,
            },
            Err(error) => Reply {
                version: VERSION,
                data: None,
                error: Some(error),
            },
        };
        serde_json::to_vec(&reply)
            .ok()
            .and_then(|bytes| CString::new(bytes).ok())
            .map(CString::into_raw)
            .unwrap_or(std::ptr::null_mut())
    })
    .unwrap_or(std::ptr::null_mut())
}

/// # Safety
/// `pointer` is null or a result from this library's workspace request.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iskra_x_group_workspace_free(pointer: *mut c_char) {
    if !pointer.is_null() {
        drop(unsafe { CString::from_raw(pointer) });
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn iskra_x_group_workspace_close(handle: u64) {
    if let Ok(mut sessions) = SESSIONS.lock()
        && let Some(session) = sessions.remove(&handle)
    {
        session.closed.store(true, Ordering::Release);
    }
}

#[cfg(test)]
#[path = "group_workspace_proxy_tests.rs"]
mod proxy;

#[cfg(test)]
pub(crate) use tests::{ACCOUNT_FIXTURES, account as fixture_account_request};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account_api::{
        iskra_x_account_close, iskra_x_account_free, iskra_x_account_open,
        iskra_x_account_open_recovery, iskra_x_account_request,
    };
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use nostr::prelude::Event;
    use rustls::{ServerConfig, ServerConnection, StreamOwned, pki_types::PrivatePkcs8KeyDer};
    use std::{
        io::{BufRead, BufReader, Write},
        net::{SocketAddr, TcpListener},
        time::Duration,
    };
    use tempfile::tempdir;

    // Account registration exercises the production KDF and holds the
    // process-wide account state while it commits. Keep these timing-sensitive
    // relay fixtures from competing with other fixture registrations.
    pub(crate) static ACCOUNT_FIXTURES: Mutex<()> = Mutex::new(());

    fn call(
        handle: u64,
        command: Value,
        request: unsafe extern "C" fn(u64, *const u8, usize) -> *mut c_char,
        release: unsafe extern "C" fn(*mut c_char),
    ) -> Value {
        let body = serde_json::to_vec(&command).unwrap();
        let pointer = unsafe { request(handle, body.as_ptr(), body.len()) };
        assert!(!pointer.is_null());
        let answer: Value =
            serde_json::from_slice(unsafe { CStr::from_ptr(pointer) }.to_bytes()).unwrap();
        unsafe { release(pointer) };
        assert_eq!(answer["version"], 1);
        answer
    }

    pub(crate) fn account(handle: u64, command: Value) -> Value {
        call(
            handle,
            command,
            iskra_x_account_request,
            iskra_x_account_free,
        )
    }

    pub(super) fn group(handle: u64, command: Value) -> Value {
        call(
            handle,
            command,
            iskra_x_group_workspace_request,
            iskra_x_group_workspace_free,
        )
    }

    pub(super) fn register(handle: u64, name: &str) -> String {
        let password = "workspace fixture verified account password";
        let export = account(
            handle,
            json!({
                "command":"register", "name":name, "device":"Workspace test device", "password":password,
            }),
        );
        let file = export["data"]["file"].as_str().unwrap();
        let key = export["data"]["recovery_key"].as_str().unwrap();
        let confirmed = account(
            handle,
            json!({
                "command":"confirm_export", "file":file, "password":password, "recovery_key":key,
            }),
        );
        confirmed["data"]["selected"].as_str().unwrap().to_owned()
    }

    fn test_tls() -> (String, Arc<ServerConfig>, TcpListener, SocketAddr) {
        test_tls_at("localhost")
    }

    fn test_tls_at(host: &str) -> (String, Arc<ServerConfig>, TcpListener, SocketAddr) {
        let certificate = rcgen::generate_simple_self_signed(vec![host.to_owned()]).unwrap();
        let encoded = STANDARD.encode(certificate.cert.der());
        let config =
            ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(
                    vec![certificate.cert.der().clone()],
                    PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der()).into(),
                )
                .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        (encoded, Arc::new(config), listener, address)
    }

    fn serve_route() -> (Value, std::thread::JoinHandle<()>) {
        let (encoded, config, listener, address) = test_tls();
        let fixture = std::thread::spawn(move || {
            let accept = || {
                let (socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let tls = StreamOwned::new(ServerConnection::new(config.clone()).unwrap(), socket);
                tungstenite::accept(tls).unwrap()
            };
            {
                let mut socket = accept();
                let request: Value =
                    serde_json::from_str(&socket.read().unwrap().into_text().unwrap()).unwrap();
                assert_eq!(request[0], "EVENT");
                let event: Event = serde_json::from_value(request[1].clone()).unwrap();
                assert_eq!(
                    event.kind,
                    crate::native_delivery::PROVISIONAL_GROUP_APPLICATION_KIND
                );
                event.verify().unwrap();
                socket
                    .send(tungstenite::Message::Text(
                        json!(["OK", event.id, true, ""]).to_string().into(),
                    ))
                    .unwrap();
            }
            {
                let mut socket = accept();
                let request: Value =
                    serde_json::from_str(&socket.read().unwrap().into_text().unwrap()).unwrap();
                assert_eq!(request[0], "REQ");
                assert_eq!(request[2]["#g"].as_array().unwrap().len(), 1);
                socket
                    .send(tungstenite::Message::Text(
                        json!(["EOSE", request[1]]).to_string().into(),
                    ))
                    .unwrap();
            }
        });
        (
            json!({"relay": format!("wss://localhost:{}/", address.port()), "address": address.to_string(), "ca_der":encoded}),
            fixture,
        )
    }

    fn relay_with_history(rounds: usize) -> (Value, std::thread::JoinHandle<()>) {
        relay_with_history_at("localhost", rounds)
    }

    pub(super) fn relay_with_history_at(
        host: &'static str,
        rounds: usize,
    ) -> (Value, std::thread::JoinHandle<()>) {
        let (cert, config, listener, address) = test_tls_at(host);
        let thread = std::thread::spawn(move || {
            let mut events = Vec::<Event>::new();
            for _ in 0..rounds {
                let (socket, _) = listener.accept().unwrap();
                socket.set_nodelay(true).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let tls = StreamOwned::new(ServerConnection::new(config.clone()).unwrap(), socket);
                let mut ws = tungstenite::accept(tls).unwrap();
                assert_eq!(ws.get_ref().conn.server_name(), Some(host));
                let request: Value =
                    serde_json::from_str(&ws.read().unwrap().into_text().unwrap()).unwrap();
                let mut send = |frame: Value| {
                    ws.send(tungstenite::Message::Text(frame.to_string().into()))
                        .unwrap();
                };
                match request[0].as_str().unwrap() {
                    "EVENT" => {
                        let event: Event = serde_json::from_value(request[1].clone()).unwrap();
                        event.verify().unwrap();
                        send(json!(["OK", event.id, true, ""]));
                        if (1_000..10_000).contains(&event.kind.as_u16()) {
                            events.push(event);
                        }
                    }
                    "REQ" => {
                        let filter = request[2].as_object().unwrap();
                        for event in &events {
                            let expected =
                                filter["kinds"].as_array().unwrap().iter().any(|kind| {
                                    kind.as_u64() == Some(u64::from(event.kind.as_u16()))
                                });
                            let mailbox = event.tags.iter().any(|tag| {
                                matches!(tag.as_slice(), [name, content, ..] if filter.get(&format!("#{}", name)).and_then(Value::as_array).is_some_and(|tags| tags.iter().any(|value| value.as_str() == Some(content))))
                            });
                            if expected && mailbox {
                                send(json!(["EVENT", request[1], event]));
                            }
                        }
                        send(json!(["EOSE", request[1]]));
                        if let Ok(frame) = ws.read() {
                            let close: Value =
                                serde_json::from_str(&frame.into_text().unwrap()).unwrap();
                            assert_eq!(close, json!(["CLOSE", request[1]]));
                        }
                    }
                    other => panic!("unexpected relay command {other}"),
                }
            }
        });
        (
            json!({"relay":format!("wss://{host}:{}/", address.port()),"address":address.to_string(),"ca_der":cert}),
            thread,
        )
    }

    fn witness_api(
        dir: &Path,
        accounts: &[u64],
        rounds: usize,
    ) -> (Vec<String>, std::thread::JoinHandle<()>) {
        witness_api_at("localhost", dir, accounts, rounds)
    }

    pub(super) fn witness_api_at(
        host: &'static str,
        dir: &Path,
        accounts: &[u64],
        rounds: usize,
    ) -> (Vec<String>, std::thread::JoinHandle<()>) {
        let (cert, config, listener, address) = test_tls_at(host);
        let mut witness =
            crate::witness_store::WitnessStore::open(&dir.join("witness.sqlite3"), &[89; 32])
                .unwrap();
        let descriptors = accounts.iter().map(|handle| {
            let data = account(*handle, json!({"command":"export_ledger"}));
            let ledger: iskra_x_core::accounts::registry::Ledger = serde_json::from_value(data["data"]["ledger"].clone()).unwrap();
            let pin = witness.provision_live(ledger.state().unwrap().checkpoint.account).unwrap();
            witness.advance_live(&ledger).unwrap();
            json!({"origin": format!("https://{host}:{}/", address.port()), "address":address.to_string(), "ca_der":cert, "key":pin.public_key()}).to_string()
        }).collect();
        let thread = std::thread::spawn(move || {
            use std::io::Read;
            for _ in 0..rounds {
                let (socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut tls =
                    StreamOwned::new(ServerConnection::new(config.clone()).unwrap(), socket);
                let response = {
                    let mut reader = BufReader::new(&mut tls);
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    assert_eq!(line.trim(), "POST /iskra-x/live-head HTTP/1.1");
                    let mut length: Option<usize> = None;
                    loop {
                        line.clear();
                        assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                        if line.trim().is_empty() {
                            break;
                        }
                        if let Some(value) = line.strip_prefix("Content-Length:") {
                            length = Some(value.trim().parse().unwrap());
                        }
                    }
                    let mut bytes = vec![0; length.unwrap()];
                    reader.read_exact(&mut bytes).unwrap();
                    let proof = witness
                        .answer_live(serde_json::from_slice(&bytes).unwrap())
                        .unwrap();
                    serde_json::to_vec(&proof).unwrap()
                };
                assert_eq!(tls.conn.server_name(), Some(host));
                write!(
                    tls,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    response.len()
                )
                .unwrap();
                tls.write_all(&response).unwrap();
                tls.conn.send_close_notify();
                tls.flush().unwrap();
            }
        });
        (descriptors, thread)
    }

    #[test]
    fn selected_workspaces_exchange_invite_and_native_text_through_the_c_api() {
        exchange_native_chat(false);
    }

    #[test]
    fn retained_member_applies_an_add_after_the_new_device_is_independently_pinned() {
        let _fixture = ACCOUNT_FIXTURES.lock().unwrap();
        let directory = tempdir().unwrap();
        let open = |name, key: u8| {
            let account_path = directory.path().join(format!("{name}-account.sqlite3"));
            let workspace_path = directory.path().join(format!("{name}-groups.sqlite3"));
            let account_file = CString::new(account_path.to_str().unwrap()).unwrap();
            let workspace_file = CString::new(workspace_path.to_str().unwrap()).unwrap();
            let account =
                unsafe { iskra_x_account_open(account_file.as_ptr(), [key; 32].as_ptr()) };
            let root = register(account, name);
            let workspace = unsafe {
                iskra_x_group_workspace_open(
                    account,
                    workspace_file.as_ptr(),
                    [key + 1; 32].as_ptr(),
                )
            };
            assert_ne!(workspace, 0);
            (account, workspace, root)
        };
        let (owner, owner_ws, owner_root) = open("Owner", 201);
        let (retained, retained_ws, retained_root) = open("Retained", 203);
        let (new, new_ws, new_root) = open("New", 205);
        let (relay, relay_end) = relay_with_history(14);
        let (witnesses, witness_end) = witness_api(directory.path(), &[owner, retained, new], 13);
        let request = |handle, data| {
            let response = group(handle, data);
            assert!(response["error"].is_null(), "{response}");
            response["data"].clone()
        };
        for workspace in [owner_ws, retained_ws, new_ws] {
            request(workspace, json!({"command":"set_route","route":relay}));
        }
        let room =
            request(owner_ws, json!({"command":"create","name":"Three devices"}))["room"]["id"]
                .as_str()
                .unwrap()
                .to_owned();
        let advertised = request(
            owner_ws,
            json!({"command":"describe_group","room":room,"witness":witnesses[0]}),
        )["contact_card"]
            .clone();
        let pending = |handle, witness| {
            request(
                handle,
                json!({"command":"prepare_invite","witness":witness}),
            )["invite"]
                .clone()
        };
        let retained_invite = pending(retained_ws, &witnesses[1]);
        let new_invite = pending(new_ws, &witnesses[2]);
        let trust = |handle, public: &Value| {
            request(
                handle,
                json!({"command":"trust_contact","descriptor":public["descriptor"],
                       "expected_fingerprint":public["fingerprint"]}),
            )["contact"]
                .clone()
        };
        let inviter = trust(new_ws, &advertised);
        trust(retained_ws, &advertised);
        trust(owner_ws, &retained_invite);
        let added = trust(new_ws, &retained_invite);
        trust(owner_ws, &new_invite);
        assert_eq!(inviter["account"], owner_root);
        assert_eq!(added["account"], retained_root);
        let receive = |handle, invite: &Value| {
            request(
                handle,
                json!({"command":"receive_invites","id":invite["id"]}),
            )["invites"][0]["id"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let sync = |handle| request(handle, json!({"command":"sync","room":room}));
        request(
            owner_ws,
            json!({"command":"invite_contact","room":room,"account":retained_root}),
        );
        let event = receive(retained_ws, &retained_invite);
        let joined = request(
            retained_ws,
            json!({"command":"accept_invite","id":retained_invite["id"],
            "event_id":event,"name":"Three devices"}),
        );
        assert_eq!(joined["room"]["member_count"], 2);

        request(
            owner_ws,
            json!({"command":"invite_contact","room":room,"account":new_root}),
        );
        let unverified = sync(retained_ws);
        assert_eq!(unverified["room"]["member_count"], 2);
        assert_eq!(unverified["room"]["epoch"], 1);
        trust(retained_ws, &new_invite);
        let synchronized = sync(retained_ws);
        assert_eq!(synchronized["room"]["member_count"], 3);
        assert_eq!(synchronized["room"]["epoch"], 2);

        let event = receive(new_ws, &new_invite);
        let joined = request(
            new_ws,
            json!({"command":"accept_invite","id":new_invite["id"],
            "event_id":event,"name":"Three devices","contacts":[
                {"account":inviter["account"],"device":inviter["device"]},
                {"account":added["account"],"device":added["device"]}
            ]}),
        );
        assert_eq!(joined["room"]["epoch"], 2);
        let text = "A verified third member can send to the retained member";
        request(
            new_ws,
            json!({"command":"send","room":room,"nonce":hex::encode([211;32]),"text":text}),
        );
        assert_eq!(sync(new_ws)["sync"]["published"], 1);
        let delivered = sync(retained_ws);
        assert_eq!(delivered["sync"]["received"], 1);
        assert_eq!(delivered["messages"][0]["text"], text);
        assert_eq!(delivered["messages"][0]["sender_id"], new_root);

        for workspace in [owner_ws, retained_ws, new_ws] {
            iskra_x_group_workspace_close(workspace);
        }
        for account in [owner, retained, new] {
            iskra_x_account_close(account);
        }
        relay_end.join().unwrap();
        witness_end.join().unwrap();
    }

    #[test]
    fn selected_direct_chat_requires_admission_to_exchange_text_and_receipts() {
        exchange_native_chat(true);
    }

    fn exchange_native_chat(direct: bool) {
        let _fixture = ACCOUNT_FIXTURES.lock().unwrap();
        let directory = tempdir().unwrap();
        let make_account = |name, key: u8| {
            let path = CString::new(
                directory
                    .path()
                    .join(format!("{name}-account.sqlite3"))
                    .to_str()
                    .unwrap(),
            )
            .unwrap();
            let account = unsafe { iskra_x_account_open(path.as_ptr(), [key; 32].as_ptr()) };
            let root = register(account, name);
            (account, root)
        };
        let (owner, owner_root) = make_account("Owner", 90);
        let (guest, guest_root) = make_account("Guest", 91);
        let make_workspace = |handle, name, key: u8| {
            let path = CString::new(
                directory
                    .path()
                    .join(format!("{name}-groups.sqlite3"))
                    .to_str()
                    .unwrap(),
            )
            .unwrap();
            let workspace =
                unsafe { iskra_x_group_workspace_open(handle, path.as_ptr(), [key; 32].as_ptr()) };
            assert_ne!(workspace, 0);
            workspace
        };
        let owner_workspace = make_workspace(owner, "Owner", 92);
        let guest_workspace = make_workspace(guest, "Guest", 93);
        let (relay, relay_task) = relay_with_history(if direct { 20 } else { 35 });
        let (witnesses, witness_task) = witness_api(
            directory.path(),
            &[owner, guest],
            if direct { 8 } else { 14 },
        );
        for workspace in [owner_workspace, guest_workspace] {
            assert!(
                group(workspace, json!({"command":"set_route","route":relay}))["error"].is_null()
            );
        }
        let prepared = group(
            guest_workspace,
            json!({"command":"prepare_invite","witness":witnesses[1]}),
        );
        assert!(prepared["error"].is_null(), "{prepared}");
        let invite = &prepared["data"]["invite"];
        let id = invite["id"].as_str().unwrap();
        assert_eq!(
            group(guest_workspace, json!({"command":"delivery_settings"}))["data"]["invite"],
            *invite
        );
        let trust = |workspace, public: &Value| {
            let preview = group(
                workspace,
                json!({"command":"preview_contact","descriptor":public["descriptor"]}),
            );
            assert_eq!(
                preview["data"]["contact"]["fingerprint"],
                public["fingerprint"]
            );
            let bogus = group(
                workspace,
                json!({"command":"trust_contact","descriptor":public["descriptor"],"expected_fingerprint":hex::encode([0;32])}),
            );
            assert_eq!(bogus["error"], "policy");
            let trusted = group(
                workspace,
                json!({"command":"trust_contact","descriptor":public["descriptor"],"expected_fingerprint":public["fingerprint"]}),
            );
            assert!(trusted["error"].is_null(), "{trusted}");
        };
        let room_command = if direct {
            json!({"command":"create_direct","account":guest_root,"name":"Real WSS invitation"})
        } else {
            json!({"command":"create","name":"Real WSS invitation"})
        };
        if direct {
            assert_eq!(
                group(owner_workspace, room_command.clone())["error"],
                "policy"
            );
        }
        trust(owner_workspace, invite);
        let created = group(owner_workspace, room_command.clone());
        let room = created["data"]["room"]["id"].as_str().unwrap();
        if direct {
            assert_eq!(created["data"]["room"]["direct"]["peer"], guest_root);
            assert_eq!(created["data"]["room"]["direct"]["peer_member"], false);
            assert_eq!(
                group(
                    owner_workspace,
                    json!({"command":"send","room":room,"nonce":hex::encode([153;32]),"text":"No peer yet"})
                )["error"],
                "policy"
            );
            assert_eq!(
                group(owner_workspace, room_command)["data"]["room"]["id"],
                room
            );
            assert_eq!(
                group(
                    owner_workspace,
                    json!({"command":"enable_settings_sync","room":room})
                )["error"],
                "policy"
            );
        }
        let advertised = group(
            owner_workspace,
            json!({"command":"describe_group","room":room,"witness":witnesses[0]}),
        );
        assert!(advertised["error"].is_null(), "{advertised}");
        let invite_policy = |workspace, allowed| {
            group(
                workspace,
                json!({"command":"set_invitation_policy","allowed":allowed}),
            )
        };
        if direct {
            assert_eq!(
                invite_policy(guest_workspace, false)["data"]["allow_strangers"],
                false
            );
        } else {
            trust(guest_workspace, &advertised["data"]["contact_card"]);
        }
        let sent = group(
            owner_workspace,
            json!({"command":"invite_contact","room":room,"account":guest_root}),
        );
        assert_eq!(sent["data"]["sync"]["published"], 1, "{sent}");
        iskra_x_group_workspace_close(guest_workspace);
        let guest_workspace = make_workspace(guest, "Guest", 93);
        if direct {
            assert_eq!(
                group(guest_workspace, json!({"command":"invitation_policy"}))["data"]["allow_strangers"],
                false
            );
            let suppressed = group(
                guest_workspace,
                json!({"command":"receive_invites","id":id}),
            );
            assert_eq!(suppressed["data"]["invites"], json!([]), "{suppressed}");
            assert_eq!(
                invite_policy(guest_workspace, true)["data"]["allow_strangers"],
                true
            );
        }
        let incoming = group(
            guest_workspace,
            json!({"command":"receive_invites","id":id}),
        );
        let row = &incoming["data"]["invites"][0];
        assert_eq!(row["account"], owner_root, "{incoming}");
        assert_eq!(row["room"], room);
        let event = row["id"].as_str().unwrap();
        if direct {
            assert_eq!(
                invite_policy(guest_workspace, false)["data"]["allow_strangers"],
                false
            );
            let rejected = group(
                guest_workspace,
                json!({"command":"accept_invite","id":id,"event_id":event,"name":"Unverified caller"}),
            );
            assert_eq!(rejected["error"], "invalid_request", "{rejected}");
            trust(guest_workspace, &advertised["data"]["contact_card"]);
        }
        assert_eq!(
            group(guest_workspace, json!({"command":"list"}))["data"]["rooms"],
            json!([])
        );
        assert!(
            group(
                guest_workspace,
                json!({"command":"set_direct_receipts","room":room,"enabled":true})
            )["error"]
                .is_string()
        );
        let accepted = group(
            guest_workspace,
            json!({"command":"accept_invite","id":id,"event_id":event,"name":"Accepted through actual WSS"}),
        );
        assert_eq!(accepted["data"]["room"]["id"], room, "{accepted}");
        if direct {
            assert_eq!(accepted["data"]["room"]["direct"]["peer"], owner_root);
            assert_eq!(accepted["data"]["room"]["direct"]["receipts"], false);
            assert_eq!(accepted["data"]["room"]["direct"]["peer_member"], true);
        }
        assert!(
            group(guest_workspace, json!({"command":"delivery_settings"}))["data"]["invite"]
                .is_null()
        );
        let text = "Delivered after verified group admission";
        let queued = group(
            owner_workspace,
            json!({"command":"send","room":room,"nonce":hex::encode([94;32]),"text":text}),
        );
        assert_eq!(queued["data"]["messages"][0]["status"], "queued");
        let preview = |workspace| group(workspace, json!({"command":"preview","room":room}));
        assert_eq!(preview(owner_workspace)["data"]["preview"]["text"], text);
        assert_eq!(
            preview(owner_workspace)["data"]["preview"]["status"],
            "queued"
        );
        let published = group(owner_workspace, json!({"command":"sync","room":room}));
        assert_eq!(published["data"]["sync"]["published"], 1, "{published}");
        assert_eq!(published["data"]["messages"][0]["status"], "sent");
        assert_eq!(
            preview(owner_workspace)["data"]["preview"]["status"],
            "sent"
        );
        let received = group(guest_workspace, json!({"command":"sync","room":room}));
        assert_eq!(received["data"]["sync"]["received"], 1, "{received}");
        assert_eq!(received["data"]["messages"][0]["text"], text);
        assert_eq!(preview(guest_workspace)["data"]["preview"]["text"], text);
        assert_eq!(
            preview(guest_workspace)["data"]["preview"]["outgoing"],
            false
        );
        let text_id = received["data"]["messages"][0]["id"].as_str().unwrap();
        let search = |workspace, term| group(workspace, json!({"command":"search","query":term}));
        assert_eq!(
            search(guest_workspace, "delivered verified")["data"]["hits"],
            json!([{"room":room,"message":text_id,"text":text}])
        );
        assert_eq!(
            search(guest_workspace, "\" OR *")["data"]["hits"],
            json!([])
        );
        let read = |token| {
            group(
                guest_workspace,
                json!({
                    "command":"send_read_receipt","room":room,"event_id":text_id,"nonce":hex::encode([token;32])
                }),
            )
        };
        let receipts = |workspace, enabled| {
            group(
                workspace,
                json!({"command":"set_direct_receipts","room":room,"enabled":enabled}),
            )
        };
        assert_eq!(read(150)["error"], "policy");
        if direct {
            assert_eq!(
                receipts(owner_workspace, true)["data"]["room"]["direct"]["receipts"],
                true
            );
            assert_eq!(
                receipts(guest_workspace, true)["data"]["room"]["direct"]["receipts"],
                true
            );
            assert!(read(151)["error"].is_null());
            assert_eq!(
                receipts(guest_workspace, false)["data"]["room"]["direct"]["receipts"],
                false
            );
            assert_eq!(
                receipts(guest_workspace, true)["data"]["room"]["direct"]["receipts"],
                true
            );
            assert_eq!(read(151)["error"], "policy");
            assert!(read(152)["error"].is_null());
        } else {
            assert_eq!(receipts(guest_workspace, true)["error"], "policy");
            let prepared_again = group(
                guest_workspace,
                json!({"command":"prepare_invite","witness":witnesses[1]}),
            );
            let next_id = prepared_again["data"]["invite"]["id"].as_str().unwrap();
            let revoke = json!({"command":"revoke_invite","id":next_id});
            assert_eq!(
                group(guest_workspace, revoke.clone())["data"]["revoked"],
                true
            );
            assert_eq!(group(guest_workspace, revoke)["data"]["revoked"], false);
            assert!(
                group(guest_workspace, json!({"command":"delivery_settings"}))["data"]["invite"]
                    .is_null()
            );
            assert_eq!(
                group(
                    guest_workspace,
                    json!({"command":"receive_invites","id":next_id})
                )["error"],
                "policy"
            );
        }
        let non_author = group(
            guest_workspace,
            json!({"command":"change_message","room":room,
            "nonce":hex::encode([95;32]),"event_id":text_id,"change":{"kind":"edit","text":"Wrong author"}}),
        );
        assert_eq!(non_author["error"], "policy");
        let reaction = group(
            guest_workspace,
            json!({"command":"change_message","room":room,
            "nonce":hex::encode([96;32]),"event_id":text_id,"change":{"kind":"reaction","emoji":"👍🏽","present":true}}),
        );
        assert_eq!(
            reaction["data"]["messages"][0]["reactions"][0]["emoji"],
            "👍🏽"
        );
        let reaction_sent = group(guest_workspace, json!({"command":"sync","room":room}));
        assert_eq!(
            reaction_sent["data"]["sync"]["published"],
            1 + usize::from(direct),
            "{reaction_sent}"
        );
        let owner_view = group(owner_workspace, json!({"command":"sync","room":room}));
        assert_eq!(
            owner_view["data"]["messages"][0]["reactions"][0]["count"], 1,
            "{owner_view}"
        );
        assert_eq!(
            owner_view["data"]["messages"][0]["status"],
            if direct { "read" } else { "sent" }
        );
        if !direct {
            exchange_rich_messages(owner_workspace, guest_workspace, room, text_id, text);
        }
        let edit = group(
            owner_workspace,
            json!({"command":"change_message","room":room,
            "nonce":hex::encode([97;32]),"event_id":text_id,"change":{"kind":"edit","text":"Edited before removal"}}),
        );
        assert_eq!(edit["data"]["messages"][0]["edited"], true, "{edit}");
        let hits = search(owner_workspace, "delivered");
        assert!(
            hits["data"]["hits"]
                .as_array()
                .unwrap()
                .iter()
                .all(|hit| hit["message"] != text_id)
        );
        assert_eq!(
            search(owner_workspace, "edited")["data"]["hits"],
            json!([{"room":room,"message":text_id,"text":"Edited before removal"}])
        );
        let delete = group(
            owner_workspace,
            json!({"command":"change_message","room":room,
            "nonce":hex::encode([98;32]),"event_id":text_id,"change":{"kind":"delete"}}),
        );
        assert_eq!(delete["data"]["messages"][0]["deleted"], true, "{delete}");
        let changed = group(owner_workspace, json!({"command":"sync","room":room}));
        assert_eq!(changed["data"]["sync"]["published"], 2, "{changed}");
        let guest_view = group(guest_workspace, json!({"command":"sync","room":room}));
        assert_eq!(guest_view["data"]["sync"]["received"], 2, "{guest_view}");
        assert_eq!(
            guest_view["data"]["messages"][0]["deleted"], true,
            "{guest_view}"
        );
        assert!(guest_view["data"]["messages"][0]["text"].is_null());
        let hits = search(guest_workspace, "delivered");
        assert!(
            hits["data"]["hits"]
                .as_array()
                .unwrap()
                .iter()
                .all(|hit| hit["message"] != text_id)
        );
        assert_eq!(search(guest_workspace, "edited")["data"]["hits"], json!([]));
        if direct {
            let blocked = group(
                guest_workspace,
                json!({"command":"block_direct_contact","room":room,"blocked":true}),
            );
            assert_eq!(
                blocked["data"]["room"]["direct"]["blocked"], true,
                "{blocked}"
            );
            assert_eq!(blocked["data"]["room"]["direct"]["receipts"], false);
            assert_eq!(
                group(guest_workspace, json!({"command":"sync","room":room}))["error"],
                "policy"
            );
            assert_eq!(receipts(guest_workspace, true)["error"], "policy");
        }
        relay_task.join().unwrap();
        witness_task.join().unwrap();
        for workspace in [owner_workspace, guest_workspace] {
            iskra_x_group_workspace_close(workspace);
        }
        for account in [owner, guest] {
            iskra_x_account_close(account);
        }
    }

    fn exchange_rich_messages(owner: u64, guest: u64, room: &str, root: &str, text: &str) {
        let request = |handle, data| {
            let response = group(handle, data);
            assert!(response["error"].is_null(), "{response}");
            response["data"].clone()
        };
        let sync = |handle| request(handle, json!({"command":"sync","room":room}));
        let thread = request(
            owner,
            json!({"command":"send","room":room,"nonce":hex::encode([201;32]),"thread_root":root,"text":"Thread answer"}),
        );
        assert_eq!(thread["messages"][1]["thread_root"], root);
        let poll = request(
            owner,
            json!({"command":"create_poll","room":room,"nonce":hex::encode([202;32]),
            "poll":{"question":"Lunch?","answers":["Soup","Salad","Pasta"],"max_selections":2,"undisclosed":true}}),
        );
        let id = poll["messages"][2]["id"].as_str().unwrap();
        let other = request(
            owner,
            json!({"command":"create","name":"Separate destination"}),
        );
        let destination = other["room"]["id"].as_str().unwrap();
        let forwarded = request(
            owner,
            json!({"command":"forward_text","room":destination,"nonce":hex::encode([203;32]),
            "source_room":room,"event_id":root}),
        );
        assert_eq!(forwarded["messages"][0]["text"], text);
        assert!(forwarded["messages"][0]["forward"]["timestamp_ms"].is_number());
        assert_eq!(forwarded["messages"][0]["status"], "queued");
        let forwarded = request(
            owner,
            json!({"command":"forward_text","room":room,"nonce":hex::encode([204;32]),
            "source_room":room,"event_id":root}),
        );
        assert_eq!(forwarded["messages"][3]["text"], text);
        assert_eq!(sync(owner)["sync"]["published"], 3);
        let visible = sync(guest);
        assert_eq!(visible["sync"]["received"], 3);
        assert_eq!(visible["messages"][1]["thread_root"], root);
        assert_eq!(visible["messages"][2]["poll"]["question"], "Lunch?");
        assert_eq!(visible["messages"][3]["text"], text);
        assert!(visible["messages"][3]["forward"]["timestamp_ms"].is_number());

        let vote = |choices: Value, nonce| {
            json!({"command":"vote_poll","room":room,
            "nonce":hex::encode([nonce;32]),"event_id":id,"choices":choices})
        };
        assert_eq!(
            group(guest, vote(json!([0, 1, 2]), 205))["error"],
            "invalid_request"
        );
        let selected = request(guest, vote(json!([0, 2]), 206));
        assert_eq!(selected["messages"][2]["poll"]["chosen"], json!([0, 2]));
        assert_eq!(selected["messages"][2]["poll"]["counts"], json!([0, 0, 0]));
        let end = |nonce| json!({"command":"end_poll","room":room,"nonce":hex::encode([nonce;32]),"event_id":id});
        assert_eq!(group(guest, end(207))["error"], "policy");
        assert_eq!(sync(guest)["sync"]["published"], 1);
        assert_eq!(sync(owner)["messages"][2]["poll"]["voters"], 1);
        let ended = request(owner, end(208));
        assert_eq!(ended["messages"][2]["poll"]["counts"], json!([1, 0, 1]));
        assert_eq!(sync(owner)["sync"]["published"], 1);
        let final_state = sync(guest);
        assert_eq!(final_state["messages"][2]["poll"]["ended"], true);
        assert_eq!(
            final_state["messages"][2]["poll"]["counts"],
            json!([1, 0, 1])
        );
        assert_eq!(
            group(guest, vote(json!([1]), 209))["error"],
            "invalid_request"
        );
    }

    #[test]
    fn default_relays_are_initialized_once_and_preserve_custom_routes() {
        let _fixture = ACCOUNT_FIXTURES.lock().unwrap();
        let directory = tempdir().unwrap();
        let path = |name| CString::new(directory.path().join(name).to_str().unwrap()).unwrap();
        let account_file = path("default-relay-account.sqlite3");
        let account = unsafe { iskra_x_account_open(account_file.as_ptr(), [44; 32].as_ptr()) };
        register(account, "Relay defaults");
        let workspace_file = path("default-relay-groups.sqlite3");
        let open = || unsafe {
            iskra_x_group_workspace_open(account, workspace_file.as_ptr(), [45; 32].as_ptr())
        };
        let workspace = open();
        let configure = |handle, choice| group(handle, choice);
        let initialize = json!({"command":"configure_default_relays"});
        let enabled = configure(workspace, initialize.clone());
        assert_eq!(enabled["data"]["relay_defaults"], true, "{enabled}");
        assert_eq!(enabled["data"]["routes"].as_array().unwrap().len(), 3);
        assert!(
            enabled["data"]["routes"]
                .as_array()
                .unwrap()
                .iter()
                .all(|route| route["builtin"] == true)
        );

        let (certificate, _, _listener, address) = test_tls();
        let route = json!({"relay":format!("wss://localhost:{}/", address.port()),"address":address.to_string(),"ca_der":certificate});
        let saved = group(workspace, json!({"command":"set_route","route":route}));
        assert_eq!(
            saved["data"]["manual_routes"][0]["relay"], route["relay"],
            "{saved}"
        );
        assert_eq!(saved["data"]["relay_defaults"], true);
        let off = configure(
            workspace,
            json!({"command":"configure_default_relays","enabled":false}),
        );
        assert_eq!(off["data"]["relay_defaults"], false, "{off}");
        assert_eq!(off["data"]["routes"][0]["relay"], route["relay"]);
        iskra_x_group_workspace_close(workspace);

        let workspace = open();
        let restored = configure(workspace, initialize);
        assert_eq!(restored["data"]["relay_defaults"], false, "{restored}");
        assert_eq!(restored["data"]["routes"][0]["relay"], route["relay"]);
        let proxied = group(
            workspace,
            json!({"command":"set_transport","transport":{"mode":"private",
            "proxy":{"kind":"socks5","address":"127.0.0.1:19050"}}}),
        );
        assert_eq!(proxied["data"]["transport"]["mode"], "private", "{proxied}");
        let enabled = configure(
            workspace,
            json!({"command":"configure_default_relays","enabled":true}),
        );
        assert_eq!(enabled["data"]["transport"]["mode"], "private");
        assert_eq!(enabled["data"]["manual_routes"][0]["relay"], route["relay"]);
        iskra_x_group_workspace_close(workspace);
        iskra_x_account_close(account);
    }

    #[test]
    fn selected_workspace_remembers_the_route_and_updates_delivery_after_exact_ack() {
        let _fixture = ACCOUNT_FIXTURES.lock().unwrap();
        let directory = tempdir().unwrap();
        let accounts_file =
            CString::new(directory.path().join("account.sqlite3").to_str().unwrap()).unwrap();
        let groups_file =
            CString::new(directory.path().join("groups.sqlite3").to_str().unwrap()).unwrap();
        let accounts = unsafe { iskra_x_account_open(accounts_file.as_ptr(), [79; 32].as_ptr()) };
        register(accounts, "WSS workspace");
        let open_group = || unsafe {
            iskra_x_group_workspace_open(accounts, groups_file.as_ptr(), [80; 32].as_ptr())
        };
        let workspace = open_group();
        assert_ne!(workspace, 0);
        let room = group(
            workspace,
            json!({"command":"create","name":"WSS test room"}),
        )["data"]["room"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let (route, fixture) = serve_route();
        let unavailable = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = unavailable.local_addr().unwrap();
        drop(unavailable);
        let primary = json!({"relay":format!("wss://localhost:{}/", address.port()),"address":address.to_string(),"ca_der":route["ca_der"]});
        assert!(
            group(
                workspace,
                json!({"command":"set_route","slot":1,"route":primary})
            )["error"]
                .is_null()
        );
        let saved = group(
            workspace,
            json!({"command":"set_route","slot":2,"route":route}),
        );
        assert_eq!(saved["data"]["route"]["relay"], primary["relay"]);
        assert_eq!(saved["data"]["routes"][1]["relay"], route["relay"]);
        assert!(saved["data"]["route"]["ca_der"].is_null());
        let sent = group(
            workspace,
            json!({"command":"send","room":room,"nonce":hex::encode([81;32]),"text":"Queued native TLS message"}),
        );
        assert_eq!(sent["data"]["messages"][0]["status"], "queued");
        iskra_x_group_workspace_close(workspace);
        let workspace = open_group();
        assert_eq!(
            group(workspace, json!({"command":"delivery_settings"})),
            saved
        );
        let synced = group(workspace, json!({"command":"sync","room":room}));
        assert_eq!(
            synced["data"]["sync"],
            json!({"published":1,"received":0,"queued":0,"status":"synchronized"})
        );
        assert_eq!(synced["data"]["messages"][0]["status"], "sent");
        let removed = group(workspace, json!({"command":"remove_route","slot":1}));
        assert_eq!(removed["data"]["route"]["relay"], route["relay"]);
        assert!(
            group(workspace, json!({"command":"remove_route","slot":2}))["data"]["route"].is_null()
        );
        fixture.join().unwrap();
        iskra_x_group_workspace_close(workspace);
        iskra_x_account_close(accounts);
    }

    #[test]
    fn closing_a_workspace_does_not_wait_for_a_blocked_relay() {
        let _fixture = ACCOUNT_FIXTURES.lock().unwrap();
        let directory = tempdir().unwrap();
        let account_file =
            CString::new(directory.path().join("account.sqlite3").to_str().unwrap()).unwrap();
        let groups_file =
            CString::new(directory.path().join("groups.sqlite3").to_str().unwrap()).unwrap();
        let account = unsafe { iskra_x_account_open(account_file.as_ptr(), [88; 32].as_ptr()) };
        register(account, "Cancellation workspace");
        let open = || unsafe {
            iskra_x_group_workspace_open(account, groups_file.as_ptr(), [89; 32].as_ptr())
        };
        let workspace = open();
        assert_ne!(workspace, 0);
        let created = group(
            workspace,
            json!({"command":"create","name":"Waiting for a relay"}),
        );
        let room = created["data"]["room"]["id"].as_str().unwrap().to_owned();
        let (cert, config, listener, address) = test_tls();
        let route = json!({"relay":format!("wss://localhost:{}/", address.port()),"address":address.to_string(),"ca_der":cert});
        assert!(group(workspace, json!({"command":"set_route","route":route}))["error"].is_null());
        let queued = group(
            workspace,
            json!({"command":"send","room":room,"nonce":hex::encode([90;32]),"text":"Keep this queued"}),
        );
        assert_eq!(queued["data"]["messages"][0]["status"], "queued");
        let (saw_event, received) = std::sync::mpsc::channel();
        let (release, reply) = std::sync::mpsc::channel();
        let fixture = std::thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut socket = tungstenite::accept(StreamOwned::new(
                ServerConnection::new(config).unwrap(),
                socket,
            ))
            .unwrap();
            let request: Value =
                serde_json::from_str(&socket.read().unwrap().into_text().unwrap()).unwrap();
            assert_eq!(request[0], "EVENT");
            let event: Event = serde_json::from_value(request[1].clone()).unwrap();
            saw_event.send(()).unwrap();
            reply.recv_timeout(Duration::from_secs(3)).unwrap();
            let _ = socket.send(tungstenite::Message::Text(
                json!(["OK", event.id, true, ""]).to_string().into(),
            ));
        });
        let sync_room = room.clone();
        let pending = std::thread::spawn(move || {
            group(workspace, json!({"command":"sync","room":sync_room}))
        });
        received.recv_timeout(Duration::from_secs(30)).unwrap();
        let (finished, closed) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            iskra_x_group_workspace_close(workspace);
            finished.send(()).unwrap();
        });
        let close_result = closed.recv_timeout(Duration::from_secs(1));
        release.send(()).unwrap();
        assert!(close_result.is_ok());
        assert_eq!(pending.join().unwrap()["error"], "cancelled");
        fixture.join().unwrap();
        let reopened = open();
        let messages = group(reopened, json!({"command":"timeline","room":room}));
        assert_eq!(messages["data"]["messages"][0]["status"], "queued");
        iskra_x_group_workspace_close(reopened);
        iskra_x_account_close(account);
    }

    #[test]
    fn upgrading_v10_keeps_the_queued_message_and_changes_only_its_outer_carrier() {
        let _fixture = ACCOUNT_FIXTURES.lock().unwrap();
        use crate::native_delivery::{
            LEGACY_GROUP_APPLICATION_KIND, PROVISIONAL_GROUP_APPLICATION_KIND,
            update_regular_carrier,
        };
        use iskra_x_core::messages::{ActorId, Projection, RelayEventId};
        use rusqlite::params;

        let directory = tempdir().unwrap();
        let account_file =
            CString::new(directory.path().join("account.sqlite3").to_str().unwrap()).unwrap();
        let group_path = directory.path().join("groups.sqlite3");
        let group_file = CString::new(group_path.to_str().unwrap()).unwrap();
        let account = unsafe { iskra_x_account_open(account_file.as_ptr(), [99; 32].as_ptr()) };
        let root = register(account, "Migrating native carrier");
        let group_key = [100; 32];
        let open = || unsafe {
            iskra_x_group_workspace_open(account, group_file.as_ptr(), group_key.as_ptr())
        };
        let workspace = open();
        let created = group(
            workspace,
            json!({"command":"create","name":"Existing v10 group"}),
        );
        let room = created["data"]["room"]["id"].as_str().unwrap();
        let queued = group(
            workspace,
            json!({"command":"send","room":room,"nonce":hex::encode([101;32]),"text":"Keep this queued"}),
        );
        assert_eq!(queued["data"]["messages"][0]["status"], "queued");
        iskra_x_group_workspace_close(workspace);
        let room_id = ConversationId(id(room).unwrap());
        let old = {
            let mut store = Store::open(&group_path, &group_key, SystemClock).unwrap();
            let groups = store.native_groups();
            let db = groups.db;
            let wire: Vec<u8> = db
                .query_row("SELECT event FROM native_group_app_outbox", [], |row| {
                    row.get(0)
                })
                .unwrap();
            let regular: Event = serde_json::from_slice(&wire).unwrap();
            let old = update_regular_carrier(
                &regular,
                PROVISIONAL_GROUP_APPLICATION_KIND,
                LEGACY_GROUP_APPLICATION_KIND,
            )
            .unwrap()
            .unwrap();
            db.execute(
                "UPDATE native_group_app_outbox SET event=?1,relay_event=?2",
                params![
                    serde_json::to_vec(&old).unwrap(),
                    old.id.to_bytes().as_slice()
                ],
            )
            .unwrap();
            let view: Vec<u8> = db
                .query_row("SELECT state FROM native_group_projection", [], |row| {
                    row.get(0)
                })
                .unwrap();
            let mut projection =
                Projection::restore(room_id, ActorId(id(&root).unwrap()), &view).unwrap();
            let message = id(queued["data"]["messages"][0]["id"].as_str().unwrap()).unwrap();
            let target = projection.known_message(EventId(message)).unwrap();
            assert!(projection.replace_queued_carrier(
                target,
                RelayEventId(regular.id.to_bytes()),
                RelayEventId(old.id.to_bytes())
            ));
            let updated = projection.snapshot().unwrap();
            db.execute(
                "UPDATE native_group_projection SET state=?1",
                [updated.as_slice()],
            )
            .unwrap();
            network::drop_schema(db).unwrap();
            crate::native_groups::organization_sync_store::drop_transport_for_migration_test(db)
                .unwrap();
            crate::group_workspace::drop_control_for_migration_test(db).unwrap();
            db.pragma_update(None, "user_version", 10).unwrap();
            old
        };
        {
            let mut store = Store::open(&group_path, &group_key, SystemClock).unwrap();
            let groups = store.native_groups();
            let wire: Vec<u8> = groups
                .db
                .query_row("SELECT event FROM native_group_app_outbox", [], |row| {
                    row.get(0)
                })
                .unwrap();
            let migrated: Event = serde_json::from_slice(&wire).unwrap();
            assert_eq!(migrated.kind, PROVISIONAL_GROUP_APPLICATION_KIND);
            assert_ne!(migrated.id, old.id);
            assert_eq!(migrated.content, old.content);
            assert_eq!(migrated.tags, old.tags);
            migrated.verify().unwrap();
        }
        let reopened = open();
        let timeline = group(reopened, json!({"command":"timeline","room":room}));
        assert_eq!(timeline["data"]["messages"], queued["data"]["messages"]);
        let (route, fixture) = serve_route();
        assert!(group(reopened, json!({"command":"set_route","route":route}))["error"].is_null());
        let updated = group(reopened, json!({"command":"sync","room":room}));
        assert_eq!(
            updated["data"]["messages"][0]["status"], "sent",
            "{updated}"
        );
        fixture.join().unwrap();
        iskra_x_group_workspace_close(reopened);
        iskra_x_account_close(account);
    }

    #[test]
    fn v15_search_migration_indexes_only_current_verified_text() {
        let _fixture = ACCOUNT_FIXTURES.lock().unwrap();
        let directory = tempdir().unwrap();
        let account_path = directory.path().join("account.sqlite3");
        let group_path = directory.path().join("groups.sqlite3");
        let account_file = CString::new(account_path.to_str().unwrap()).unwrap();
        let group_file = CString::new(group_path.to_str().unwrap()).unwrap();
        let group_key = [122; 32];
        let account = unsafe { iskra_x_account_open(account_file.as_ptr(), [121; 32].as_ptr()) };
        register(account, "Migrating search workspace");
        let open = || unsafe {
            iskra_x_group_workspace_open(account, group_file.as_ptr(), group_key.as_ptr())
        };
        let workspace = open();
        let created = group(
            workspace,
            json!({"command":"create","name":"Existing group"}),
        );
        let room = created["data"]["room"]["id"].as_str().unwrap();
        let initial = group(
            workspace,
            json!({"command":"send","room":room,"nonce":hex::encode([123;32]),"text":"lavender"}),
        );
        let edited = initial["data"]["messages"][0]["id"].as_str().unwrap();
        let changed = group(
            workspace,
            json!({"command":"change_message","room":room,"nonce":hex::encode([124;32]),
                   "event_id":edited,"change":{"kind":"edit","text":"magnolia"}}),
        );
        assert!(changed["error"].is_null(), "{changed}");
        let another = group(
            workspace,
            json!({"command":"send","room":room,"nonce":hex::encode([125;32]),"text":"carnation"}),
        );
        let removed = another["data"]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|line| line["text"] == "carnation")
            .unwrap()["id"]
            .as_str()
            .unwrap();
        let redacted = group(
            workspace,
            json!({"command":"change_message","room":room,"nonce":hex::encode([126;32]),
                   "event_id":removed,"change":{"kind":"delete"}}),
        );
        assert!(redacted["error"].is_null(), "{redacted}");
        iskra_x_group_workspace_close(workspace);
        {
            let mut store = Store::open(&group_path, &group_key, SystemClock).unwrap();
            let db = store.native_groups().db;
            db.execute_batch(
                "DROP TABLE native_group_search; DROP TABLE native_group_search_rows;
                 PRAGMA user_version=15;",
            )
            .unwrap();
        }
        let workspace = open();
        let search = |query| group(workspace, json!({"command":"search","query":query}));
        assert_eq!(
            search("magnol")["data"]["hits"],
            json!([{"room":room,"message":edited,"text":"magnolia"}])
        );
        assert_eq!(search("lavend")["data"]["hits"], json!([]));
        assert_eq!(search("carnat")["data"]["hits"], json!([]));
        assert_eq!(
            group(workspace, json!({"command":"timeline","room":room}))["data"]["messages"],
            redacted["data"]["messages"],
        );
        iskra_x_group_workspace_close(workspace);
        iskra_x_account_close(account);
    }

    #[test]
    fn account_bound_drafts_reopen_and_settings_room_stays_separate() {
        let _fixture = ACCOUNT_FIXTURES.lock().unwrap();
        let directory = tempdir().unwrap();
        let accounts_file =
            CString::new(directory.path().join("account.sqlite3").to_str().unwrap()).unwrap();
        let groups_file =
            CString::new(directory.path().join("groups.sqlite3").to_str().unwrap()).unwrap();
        let account = unsafe { iskra_x_account_open(accounts_file.as_ptr(), [102; 32].as_ptr()) };
        register(account, "Settings workspace");
        let open = || unsafe {
            iskra_x_group_workspace_open(account, groups_file.as_ptr(), [103; 32].as_ptr())
        };
        let workspace = open();
        let chat = group(workspace, json!({"command":"create","name":"Real chat"}));
        let chat = chat["data"]["room"]["id"].as_str().unwrap();
        let settings = group(
            workspace,
            json!({"command":"create","name":"Sync my settings"}),
        );
        let settings = settings["data"]["room"]["id"].as_str().unwrap();
        let organization = |workspace| group(workspace, json!({"command":"group_organization"}));
        let change = |workspace, token, change| {
            group(
                workspace,
                json!({"command":"change_group_organization",
                                   "nonce":hex::encode([token;32]), "organization_change":change}),
            )
        };
        assert_eq!(organization(workspace)["data"]["shared"], false);
        assert_eq!(
            change(
                workspace,
                108,
                json!({"kind":"pin","room":chat,"pinned":true})
            )["error"],
            "policy"
        );
        let local = group(
            workspace,
            json!({"command":"set_draft","room":chat,"nonce":hex::encode([104;32]),"text":"Local draft"}),
        );
        assert_eq!(local["data"], json!({"shared":false,"draft":"Local draft"}));
        let enabled = group(
            workspace,
            json!({"command":"enable_settings_sync","room":settings}),
        );
        assert_eq!(enabled["data"]["settings_room"], settings, "{enabled}");
        let rooms = group(workspace, json!({"command":"list"}));
        assert_eq!(rooms["data"]["rooms"].as_array().unwrap().len(), 1);
        assert_eq!(rooms["data"]["rooms"][0]["id"], chat);
        let blocked = group(
            workspace,
            json!({"command":"send","room":settings,"nonce":hex::encode([105;32]),"text":"Do not mix with settings"}),
        );
        assert_eq!(blocked["error"], "policy");
        let staged = group(
            workspace,
            json!({"command":"set_draft","room":chat,"nonce":hex::encode([106;32]),"text":"Shared draft"}),
        );
        assert_eq!(
            staged["data"],
            json!({"shared":true,"draft":"Shared draft"})
        );
        let second = group(workspace, json!({"command":"create","name":"Second chat"}));
        let second = second["data"]["room"]["id"].as_str().unwrap();
        let sent = group(
            workspace,
            json!({"command":"send","room":chat,"nonce":hex::encode([109;32]),
                                           "text":"Verified favorite"}),
        );
        let message = sent["data"]["messages"][0]["id"].as_str().unwrap();
        let pin_first = json!({"kind":"pin","room":chat,"pinned":true});
        assert_eq!(
            change(workspace, 110, pin_first.clone())["data"]["organization"]["pinned_rooms"],
            json!([chat])
        );
        let second_pin = change(
            workspace,
            111,
            json!({"kind":"pin","room":second,"pinned":true}),
        );
        assert_eq!(
            second_pin["data"]["organization"]["pinned_rooms"],
            json!([second, chat])
        );
        assert_eq!(change(workspace, 110, pin_first), second_pin);
        assert_eq!(
            change(
                workspace,
                110,
                json!({"kind":"pin","room":chat,"pinned":false})
            )["error"],
            "operation_conflict"
        );
        assert_eq!(
            change(
                workspace,
                112,
                json!({"kind":"archive","room":settings,"archived":true})
            )["error"],
            "unknown_room"
        );
        assert_eq!(
            change(
                workspace,
                113,
                json!({"kind":"favorite","room":second,"message":message,"present":true})
            )["error"],
            "policy"
        );
        let folder = hex::encode([114; 32]);
        let changes = [
            json!({"kind":"archive","room":second,"archived":true}),
            json!({"kind":"manual_unread","room":chat,"unread":true}),
            json!({"kind":"read_anchor","room":chat,"message":message}),
            json!({"kind":"favorite","room":chat,"message":message,"present":true}),
            json!({"kind":"folder","id":folder,"name":"Work"}),
            json!({"kind":"folder_room","folder":folder,"room":chat,"present":true}),
        ];
        for (token, operation) in (115..).zip(changes) {
            let result = change(workspace, token, operation);
            assert_eq!(result["data"]["shared"], true, "{result}");
        }
        let expected = json!({
            "archived_rooms":[second], "pinned_rooms":[second,chat], "unread_rooms":[chat],
            "read_anchors":[{"room":chat,"message":message}],
            "favorites":[{"room":chat,"message":message,"text":"Verified favorite"}],
            "folders":[{"id":folder,"name":"Work","rooms":[chat]}],
        });
        assert_eq!(organization(workspace)["data"]["organization"], expected);
        iskra_x_group_workspace_close(workspace);
        let reopened = open();
        assert_eq!(organization(reopened)["data"]["organization"], expected);
        let deleted = group(
            reopened,
            json!({"command":"change_message","room":chat,
            "nonce":hex::encode([121;32]),"event_id":message,"change":{"kind":"delete"}}),
        );
        assert_eq!(deleted["data"]["messages"][0]["deleted"], true, "{deleted}");
        let visible = organization(reopened);
        assert_eq!(visible["data"]["organization"]["favorites"], json!([]));
        assert_eq!(visible["data"]["organization"]["read_anchors"], json!([]));
        let removed_folder = change(
            reopened,
            122,
            json!({"kind":"folder","id":folder,"name":null}),
        );
        assert_eq!(removed_folder["data"]["organization"]["folders"], json!([]));
        assert_eq!(
            group(reopened, json!({"command":"get_draft","room":chat})),
            staged
        );
        let exchanged = group(reopened, json!({"command":"sync_settings"}));
        assert_eq!(
            exchanged["data"]["settings_sync"]["status"],
            "route_required"
        );
        let removed = group(
            reopened,
            json!({"command":"set_draft","room":chat,"nonce":hex::encode([107;32]),"text":null}),
        );
        assert_eq!(removed["data"], json!({"shared":true,"draft":null}));
        assert_eq!(
            group(reopened, json!({"command":"get_draft","room":chat})),
            removed
        );
        iskra_x_group_workspace_close(reopened);
        iskra_x_account_close(account);
    }

    #[test]
    fn real_group_workspace_is_bound_to_the_selected_account_and_reopens() {
        let _fixture = ACCOUNT_FIXTURES.lock().unwrap();
        let directory = tempdir().unwrap();
        let accounts_file =
            CString::new(directory.path().join("account.sqlite3").to_str().unwrap()).unwrap();
        let groups_file =
            CString::new(directory.path().join("groups.sqlite3").to_str().unwrap()).unwrap();
        let account_key = [72; 32];
        let group_key = [73; 32];
        let accounts =
            unsafe { iskra_x_account_open(accounts_file.as_ptr(), account_key.as_ptr()) };
        assert_ne!(accounts, 0);
        let open_group = |account| unsafe {
            iskra_x_group_workspace_open(account, groups_file.as_ptr(), group_key.as_ptr())
        };
        assert_eq!(open_group(accounts), 0);
        let first = register(accounts, "First real group account");
        let workspace = open_group(accounts);
        assert_ne!(workspace, 0);
        let list = json!({"command":"list"});
        let initial = group(workspace, list.clone());
        assert_eq!(
            initial["data"]["capabilities"],
            json!([
                "native_groups",
                "group_delivery",
                "group_contacts",
                "group_invites",
                "group_message_actions",
                "group_relay_pool",
                "group_private_transport",
                "group_private_media_transport",
                "group_shared_drafts",
                "group_membership_controls",
                "group_organization",
                "native_direct",
                "native_attachments",
                "group_invitation_policy",
                "group_search",
                "native_stickers",
                "public_room_directory",
                "group_room_preview",
                "group_rich_messages",
                "group_default_relays"
            ])
        );
        assert_eq!(initial["data"]["rooms"], json!([]));
        let created = group(
            workspace,
            json!({"command": "create", "name":"Рабочая группа"}),
        );
        let room = created["data"]["room"]["id"].as_str().unwrap();
        assert_eq!(created["data"]["room"]["name"], "Рабочая группа");
        assert_eq!(created["data"]["room"]["member_count"], 1);
        assert_eq!(created["data"]["room"]["status"], "active");
        assert_eq!(created["data"]["room"]["epoch"], 0);
        let timeline = json!({"command":"timeline", "room":room});
        assert_eq!(
            group(workspace, timeline.clone())["data"]["messages"],
            json!([])
        );
        let nonce = hex::encode([74; 32]);
        let send =
            json!({"command":"send", "room":room, "nonce":nonce, "text":"Сообщение без сети"});
        let sent = group(workspace, send.clone());
        let first_line = &sent["data"]["messages"][0];
        assert_eq!(first_line["text"], "Сообщение без сети");
        assert_eq!(first_line["status"], "queued");
        assert_eq!(first_line["sender_id"], first);
        assert_eq!(first_line["sender_name"], "First real group account");
        assert!(first_line["timestamp_ms"].as_i64().unwrap() > 0);
        let offline = group(workspace, json!({"command":"sync", "room":room}));
        assert_eq!(offline["data"]["sync"]["status"], "route_required");
        assert_eq!(offline["data"]["sync"]["queued"], 1);
        assert_eq!(
            group(
                workspace,
                json!({"command":"set_route","route":{"relay":"ws://unselected.invalid:443/","address":"127.0.0.1:443","ca_der":"bad"}})
            )["error"],
            "invalid_request",
        );
        assert_eq!(
            group(
                workspace,
                json!({"command":"send", "room":room, "nonce":nonce, "text":"Other"})
            )["error"],
            "operation_conflict"
        );
        assert_eq!(group(workspace, send.clone()), sent);
        assert_eq!(
            group(
                workspace,
                json!({"command":"send", "room":room, "nonce":nonce, "text":"Other", "sender":first})
            )["error"],
            "invalid_request"
        );

        iskra_x_group_workspace_close(workspace);
        let workspace = open_group(accounts);
        assert_ne!(workspace, 0);
        let reopened = group(workspace, timeline.clone());
        assert_eq!(reopened["data"]["messages"], sent["data"]["messages"]);
        assert_eq!(reopened["data"]["queued"], 1);
        let replied = group(
            workspace,
            json!({"command":"send","room":room,"nonce":hex::encode([75;32]),
            "text":"Ответ", "reply_to":first_line["id"]}),
        );
        assert_eq!(replied["data"]["messages"][1]["reply_to"], first_line["id"]);
        assert_eq!(group(workspace, send)["data"]["messages"][0], *first_line);

        let second = register(accounts, "Second real group account");
        assert_ne!(first, second);
        assert_eq!(group(workspace, list.clone())["error"], "policy");
        iskra_x_group_workspace_close(workspace);
        assert_eq!(open_group(accounts), 0);
        let selected = account(accounts, json!({"command":"select", "id":first}));
        assert_eq!(selected["data"]["selected"], first);
        let workspace = open_group(accounts);
        assert_ne!(workspace, 0);
        let reopened = group(workspace, timeline);
        assert_eq!(reopened["data"]["messages"], replied["data"]["messages"]);
        assert_eq!(reopened["data"]["queued"], 2);
        iskra_x_account_close(accounts);
        assert_eq!(group(workspace, list)["error"], "no_account");
        iskra_x_group_workspace_close(workspace);

        let recovery =
            unsafe { iskra_x_account_open_recovery(accounts_file.as_ptr(), account_key.as_ptr()) };
        assert_ne!(recovery, 0);
        assert_eq!(open_group(recovery), 0);
        iskra_x_account_close(recovery);
    }
}
