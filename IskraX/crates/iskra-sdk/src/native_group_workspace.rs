//! Account-bound native group workspace. All entry points take the selected
//! identity from an unlocked account session. Device signing keys are borrowed
//! only while that account session is locked against selection changes.

use std::{
    collections::BTreeMap,
    time::{SystemTime, UNIX_EPOCH},
};

use iskra_x_core::{
    accounts::{
        Digest,
        native_leaf::{AuthorizedLeaf, BasicIdentity, LeafAttestation},
        pairing::PreparedLeaf,
        registry::{Checkpoint, Ledger},
    },
    attachment_message::{AttachmentMessage, AttachmentMetadata},
    messages::{
        ActorId, ConversationId, EventId, ForwardOrigin, MessageAction, MessageOperation,
        MessageRef, OutgoingStatus, PollDefinition, PollTally,
    },
    native_mls::group::{GroupAnchor, Invitation, NativeGroup, TrustedLeaf, WelcomeEnvelope},
};
use nostr::prelude::{Event, Timestamp};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;

use crate::{
    AuthenticatedRelay, Clock, PinnedTls, RelayFailure, SdkError, Store,
    account_api::with_selected_native,
    accounts::{AccountStoreError, NativeIdentity},
    native_contacts::CurrentContact,
    native_delivery,
    native_groups::{GroupStatus, GroupStore, Schedule, install_group, map_mls},
};

type Result<T> = std::result::Result<T, SdkError>;

#[path = "native_group_control.rs"]
mod control;
#[path = "group_network.rs"]
pub(crate) mod network;
#[cfg(test)]
pub(crate) use control::drop_control_for_migration_test;
pub(crate) use control::migrate_control;
pub use control::*;

pub(crate) fn migrate_workspace(db: &Connection) -> Result<()> {
    db.execute_batch(include_str!("native_group_workspace.sql"))?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn drop_workspace_for_migration_test(db: &Connection) -> Result<()> {
    db.execute_batch(
        "DROP TABLE native_group_workspace_nonce; DROP TABLE native_group_workspace_observed;
         DROP TABLE native_group_workspace_rooms; DROP TABLE native_group_workspace_identity;",
    )?;
    Ok(())
}

pub(crate) struct Workspace<'db, 'account> {
    groups: GroupStore<'db>,
    identity: NativeIdentity<'account>,
    checkpoint: Checkpoint,
}

#[derive(Serialize)]
pub(crate) struct WorkspaceRoom {
    id: String,
    name: String,
    profile: &'static str,
    epoch: u64,
    status: &'static str,
    member_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    direct: Option<crate::native_groups::DirectContact>,
}

#[derive(Serialize)]
pub(crate) struct WorkspaceMessage {
    id: String,
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    attachment: Option<AttachmentMetadata>,
    timestamp_ms: Option<i64>,
    sender_id: String,
    sender_name: Option<String>,
    outgoing: bool,
    status: Option<&'static str>,
    retryable: bool,
    edited: bool,
    deleted: bool,
    reply_to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thread_root: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    forward: Option<ForwardOrigin>,
    #[serde(skip_serializing_if = "Option::is_none")]
    poll: Option<WorkspacePoll>,
    reactions: Vec<crate::native::NativeReaction>,
}

#[derive(Serialize)]
struct WorkspacePoll {
    #[serde(flatten)]
    definition: PollDefinition,
    #[serde(flatten)]
    tally: PollTally,
}

pub(crate) enum MessageChange {
    Edit(String),
    Delete,
    Reaction { emoji: String, present: bool },
}

fn now() -> Result<i64> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| SdkError::Storage)?
        .as_millis();
    i64::try_from(millis).map_err(|_| SdkError::Storage)
}

fn observe(db: &Connection, room: ConversationId, event: EventId, now: i64) -> Result<()> {
    db.execute(
        "INSERT OR IGNORE INTO native_group_workspace_observed(room,id,timestamp_ms) VALUES(?1,?2,?3)",
        params![&room.0[..], &event.0[..], now],
    )?;
    Ok(())
}

fn attest(
    identity: &NativeIdentity<'_>,
    head: Checkpoint,
    package: &[u8],
) -> Result<LeafAttestation> {
    LeafAttestation::issue(
        head,
        identity.device,
        BasicIdentity::Device,
        package,
        identity.ledger,
    )
    .map_err(|_| SdkError::Policy)
}

struct LocalAuthority<'a> {
    leaf: AuthorizedLeaf,
    checkpoint: Checkpoint,
    ledger: &'a Ledger,
}

impl LocalAuthority<'_> {
    fn trusted(&self) -> TrustedLeaf<'_> {
        TrustedLeaf {
            leaf: &self.leaf,
            checkpoint: self.checkpoint,
            ledger: self.ledger,
        }
    }
}

fn checked_name(name: &str) -> Result<&str> {
    let name = name.trim();
    if name.is_empty() || name.len() > 128 {
        return Err(SdkError::InvalidRequest);
    }
    Ok(name)
}

impl<'db, 'account> Workspace<'db, 'account> {
    pub(crate) fn open(
        groups: GroupStore<'db>,
        identity: NativeIdentity<'account>,
        bind_if_new: bool,
    ) -> Result<Self> {
        let verified = identity.ledger.state().map_err(|_| SdkError::Policy)?;
        let checkpoint = verified.checkpoint;
        let device = identity
            .device
            .public_key()
            .fingerprint(b"device-id")
            .map_err(|_| SdkError::Policy)?;
        if identity.ledger.conflicted() || !verified.devices.contains_key(&device) {
            return Err(SdkError::Policy);
        }
        if bind_if_new {
            groups.db.execute(
                "INSERT OR IGNORE INTO native_group_workspace_identity(slot,account,device) VALUES(1,?1,?2)",
                params![&checkpoint.account[..], &device[..]],
            )?;
        }
        let bound = groups
            .db
            .query_row(
                "SELECT account,device FROM native_group_workspace_identity WHERE slot=1",
                [],
                |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?)),
            )
            .optional()?
            .ok_or(SdkError::Policy)?;
        if bound.0 != checkpoint.account || bound.1 != device {
            return Err(SdkError::Policy);
        }
        Ok(Self {
            groups,
            identity,
            checkpoint,
        })
    }

    fn local_package(&self, room: ConversationId) -> Result<Vec<u8>> {
        self.groups
            .db
            .query_row(
                "SELECT package FROM native_group_workspace_rooms WHERE room=?1",
                [&room.0[..]],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(SdkError::UnknownRoom)
    }

    fn authority(&self, package: &[u8]) -> Result<LocalAuthority<'account>> {
        let ledger = self.identity.ledger;
        let leaf = attest(&self.identity, self.checkpoint, package)?
            .verify(self.checkpoint, package, ledger)
            .map_err(|_| SdkError::Policy)?;
        Ok(LocalAuthority {
            leaf,
            checkpoint: self.checkpoint,
            ledger,
        })
    }

    fn summary(&self, room: ConversationId, name: String) -> Result<WorkspaceRoom> {
        let (status, epoch) = self.groups.status(room)?;
        let (status, member_count) = match status {
            GroupStatus::Active => ("active", self.groups.members(room)?.len()),
            GroupStatus::Removed => ("removed", 0),
            GroupStatus::Conflict => ("conflict", 0),
        };
        Ok(WorkspaceRoom {
            id: hex::encode(room.0),
            name,
            profile: "native",
            epoch,
            status,
            member_count,
            direct: self.groups.direct_contact(room)?,
        })
    }

    pub(crate) fn rooms(&self) -> Result<Vec<WorkspaceRoom>> {
        let mut query = self.groups.db.prepare(
            "SELECT room,name FROM native_group_workspace_rooms AS workspace
                 WHERE NOT EXISTS(SELECT 1 FROM native_organization_sync WHERE room=workspace.room)
                 ORDER BY rowid DESC",
        )?;
        let rows = query.query_map([], |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get(1)?)))?;
        rows.map(|row| {
            let (room, name) = row?;
            self.summary(
                ConversationId(room.try_into().map_err(|_| SdkError::Storage)?),
                name,
            )
        })
        .collect()
    }

    pub(crate) fn create(&mut self, name: &str) -> Result<WorkspaceRoom> {
        let name = checked_name(name)?;
        let anchor = self.create_native(name, None)?;
        self.summary(anchor.room, name.to_owned())
    }

    fn create_native(&mut self, name: &str, peer: Option<Digest>) -> Result<GroupAnchor> {
        let prepared = PreparedLeaf::generate(self.identity.device).map_err(|_| SdkError::Mls)?;
        let package = prepared.key_package().map_err(|_| SdkError::Mls)?;
        let author = self.authority(&package)?;
        let group = match peer {
            Some(peer) => NativeGroup::create_direct(prepared, author.trusted(), peer),
            None => NativeGroup::create(prepared, author.trusted()),
        }
        .map_err(map_mls)?;
        self.attach_room(group, name, &package)
    }

    fn attach_room(
        &mut self,
        group: NativeGroup,
        name: &str,
        package: &[u8],
    ) -> Result<GroupAnchor> {
        self.attach_room_observed(group, name, package, |_, _| Ok(()))
    }

    fn attach_room_observed(
        &mut self,
        group: NativeGroup,
        name: &str,
        package: &[u8],
        observe: impl FnOnce(&Connection, GroupAnchor) -> Result<()>,
    ) -> Result<GroupAnchor> {
        let tx = self
            .groups
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let anchor = install_group(&tx, &group)?;
        tx.execute(
            "INSERT INTO native_group_workspace_rooms(room,name,package) VALUES(?1,?2,?3)",
            params![&anchor.room.0[..], name, package],
        )?;
        observe(&tx, anchor)?;
        tx.commit()?;
        Ok(anchor)
    }

    pub(crate) fn timeline(&self, room: ConversationId) -> Result<Vec<WorkspaceMessage>> {
        self.local_package(room)?;
        let projection = self.groups.projection(room)?;
        let retryable = self.groups.retryable_messages(room)?;
        let mut query = self
            .groups
            .db
            .prepare("SELECT id,timestamp_ms FROM native_group_workspace_observed WHERE room=?1")?;
        let times: BTreeMap<Vec<u8>, i64> = query
            .query_map([&room.0[..]], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(projection
            .messages()
            .into_iter()
            .map(|message| {
                let reference = message.reference;
                let outgoing = reference.author.0 == self.checkpoint.account;
                let mut reactions: BTreeMap<&str, (usize, bool)> = BTreeMap::new();
                for (actor, emoji) in message.reactions {
                    let entry = reactions.entry(emoji).or_default();
                    entry.0 += 1;
                    entry.1 |= actor == ActorId(self.checkpoint.account);
                }
                WorkspaceMessage {
                    id: hex::encode(reference.event.0),
                    text: message.text.map(str::to_owned),
                    attachment: message.attachment.cloned(),
                    timestamp_ms: times.get(reference.event.0.as_slice()).copied(),
                    sender_id: hex::encode(reference.author.0),
                    sender_name: outgoing.then(|| self.identity.name.to_owned()),
                    outgoing,
                    status: message.outgoing_status.map(|status| match status {
                        OutgoingStatus::Queued => "queued",
                        OutgoingStatus::Sent => "sent",
                        OutgoingStatus::Read => "read",
                        OutgoingStatus::Failed => "failed",
                    }),
                    retryable: message.outgoing_status == Some(OutgoingStatus::Failed)
                        && retryable.contains(&reference.event),
                    edited: message.edited,
                    deleted: message.deleted,
                    reply_to: message.reply_to.map(|reply| hex::encode(reply.event.0)),
                    thread_root: message.thread_root.map(|root| hex::encode(root.event.0)),
                    forward: message.forward.cloned(),
                    poll: message.poll.map(|(definition, tally)| WorkspacePoll {
                        definition: definition.clone(),
                        tally,
                    }),
                    reactions: reactions
                        .into_iter()
                        .map(|(emoji, (count, selected))| crate::native::NativeReaction {
                            emoji: emoji.to_owned(),
                            count,
                            selected,
                        })
                        .collect(),
                }
            })
            .collect())
    }

    pub(crate) fn preview(&self, room: ConversationId) -> Result<Option<serde_json::Value>> {
        self.local_package(room)?;
        let projection = self.groups.projection(room)?;
        let Some(message) = projection.latest_message() else {
            return Ok(None);
        };
        let event = message.reference.event.0;
        let at: Option<i64> = self
            .groups
            .db
            .query_row(
                "SELECT timestamp_ms FROM native_group_workspace_observed WHERE room=?1 AND id=?2",
                params![&room.0[..], &event[..]],
                |row| row.get(0),
            )
            .optional()?;
        let status = message.outgoing_status.map(|status| match status {
            OutgoingStatus::Queued => "queued",
            OutgoingStatus::Sent => "sent",
            OutgoingStatus::Read => "read",
            OutgoingStatus::Failed => "failed",
        });
        let text: Option<String> = message
            .text
            .or_else(|| {
                message
                    .poll
                    .as_ref()
                    .map(|(poll, _)| poll.question.as_str())
            })
            .map(|text| text.chars().take(240).collect());
        Ok(Some(serde_json::json!({
            "text": text,
            "attachment": message.attachment,
            "deleted": message.deleted,
            "timestamp_ms": at,
            "status": status,
            "outgoing": message.reference.author.0 == self.checkpoint.account,
        })))
    }

    pub(crate) fn search(&self, query: &str) -> Result<Vec<crate::fts::NativeSearchHit>> {
        self.groups.search_workspace(query)
    }

    pub(crate) fn visible_attachment(
        &self,
        room: ConversationId,
        event: EventId,
    ) -> Result<crate::attachment_transfer::GroupAttachment> {
        let package = self.local_package(room)?;
        let author = self.authority(&package)?;
        let member = author.trusted().identity();
        let message = self
            .groups
            .visible_attachment(room, event, author.trusted())?;
        Ok(
            crate::attachment_transfer::GroupAttachment::from_visible_group_message(
                room, event, member, message,
            ),
        )
    }

    pub(crate) fn send_attachment(
        &mut self,
        room: ConversationId,
        nonce: Digest,
        attachment: AttachmentMessage,
        reply_to: Option<EventId>,
        thread_root: Option<EventId>,
    ) -> Result<Vec<WorkspaceMessage>> {
        let (reply_to, root) = self.message_context(room, reply_to, thread_root)?;
        let action = match root {
            Some(root) => MessageAction::ThreadAttachment {
                root,
                attachment,
                reply_to,
            },
            None => MessageAction::Attachment {
                attachment,
                reply_to,
            },
        };
        self.stage_message(room, nonce, action)
    }

    pub(crate) fn send(
        &mut self,
        room: ConversationId,
        nonce: Digest,
        text: String,
        reply_to: Option<EventId>,
        thread_root: Option<EventId>,
    ) -> Result<Vec<WorkspaceMessage>> {
        let (reply_to, root) = self.message_context(room, reply_to, thread_root)?;
        let action = match root {
            Some(root) => MessageAction::ThreadText {
                root,
                text,
                reply_to,
            },
            None => MessageAction::Text { text, reply_to },
        };
        self.stage_message(room, nonce, action)
    }

    fn message_context(
        &self,
        room: ConversationId,
        reply_to: Option<EventId>,
        root: Option<EventId>,
    ) -> Result<(Option<MessageRef>, Option<MessageRef>)> {
        if reply_to.is_none() && root.is_none() {
            return Ok((None, None));
        }
        if root.is_some() && self.groups.direct_contact(room)?.is_some() {
            return Err(SdkError::Policy);
        }
        let projection = self.groups.projection(room)?;
        let resolve = |event| {
            projection
                .known_message(event)
                .ok_or(SdkError::InvalidRequest)
        };
        Ok((
            reply_to.map(resolve).transpose()?,
            root.map(resolve).transpose()?,
        ))
    }

    pub(crate) fn forward_text(
        &mut self,
        room: ConversationId,
        nonce: Digest,
        source_room: ConversationId,
        source_event: EventId,
    ) -> Result<Vec<WorkspaceMessage>> {
        self.local_package(source_room)?;
        let projection = self.groups.projection(source_room)?;
        let source = projection
            .known_message(source_event)
            .and_then(|reference| projection.message(reference))
            .ok_or(SdkError::InvalidRequest)?;
        let text = source.text.ok_or(SdkError::Policy)?.to_owned();
        let origin = if let Some(origin) = source.forward {
            origin.clone()
        } else {
            let timestamp_ms = self.groups.db.query_row(
                "SELECT timestamp_ms FROM native_group_workspace_observed WHERE room=?1 AND id=?2",
                params![&source_room.0[..], &source_event.0[..]],
                |row| row.get(0),
            ).optional()?;
            ForwardOrigin { timestamp_ms }
        };
        self.stage_message(room, nonce, MessageAction::ForwardText { text, origin })
    }

    pub(crate) fn create_poll(
        &mut self,
        room: ConversationId,
        nonce: Digest,
        poll: PollDefinition,
        thread_root: Option<EventId>,
    ) -> Result<Vec<WorkspaceMessage>> {
        if self.groups.direct_contact(room)?.is_some() {
            return Err(SdkError::Policy);
        }
        let (_, root) = self.message_context(room, None, thread_root)?;
        self.stage_message(room, nonce, MessageAction::Poll { poll, root })
    }

    pub(crate) fn update_poll(
        &mut self,
        room: ConversationId,
        nonce: Digest,
        event: EventId,
        choices: Option<Vec<u8>>,
    ) -> Result<Vec<WorkspaceMessage>> {
        let (target, _) = self.message_context(room, Some(event), None)?;
        let target = target.ok_or(SdkError::InvalidRequest)?;
        let action = match choices {
            Some(choices) => MessageAction::PollVote { target, choices },
            None => MessageAction::PollEnd { target },
        };
        self.stage_message(room, nonce, action)
    }

    pub(crate) fn pending_count(&self, room: ConversationId) -> Result<i64> {
        self.local_package(room)?;
        self.groups.pending_count(room)
    }

    pub(crate) fn change_message(
        &mut self,
        room: ConversationId,
        nonce: Digest,
        event: EventId,
        change: MessageChange,
    ) -> Result<Vec<WorkspaceMessage>> {
        let target = self
            .groups
            .projection(room)?
            .known_message(event)
            .ok_or(SdkError::InvalidRequest)?;
        let action = match change {
            MessageChange::Edit(text) => MessageAction::Edit { target, text },
            MessageChange::Delete => MessageAction::Delete { target },
            MessageChange::Reaction { emoji, present } => MessageAction::Reaction {
                target,
                emoji,
                present,
            },
        };
        self.stage_message(room, nonce, action)
    }

    pub(crate) fn send_read_receipt(
        &mut self,
        room: ConversationId,
        nonce: Digest,
        event: EventId,
    ) -> Result<Vec<WorkspaceMessage>> {
        let projection = self.groups.projection(room)?;
        let target = projection
            .known_message(event)
            .ok_or(SdkError::InvalidRequest)?;
        if projection.visible_text(target).is_none() {
            return Err(SdkError::Policy);
        }
        self.stage_message(room, nonce, MessageAction::Read { target })
    }

    pub(crate) fn retry_message(
        &mut self,
        room: ConversationId,
        event: EventId,
    ) -> Result<Vec<WorkspaceMessage>> {
        let local = self.authority(&self.local_package(room)?)?;
        self.groups
            .retry_application(room, local.trusted(), event)?;
        self.timeline(room)
    }

    fn stage_message(
        &mut self,
        room: ConversationId,
        nonce: Digest,
        action: MessageAction,
    ) -> Result<Vec<WorkspaceMessage>> {
        let package = self.local_package(room)?;
        let author = self.authority(&package)?;
        let actor = author.trusted();
        let logical_time = self.logical_time(room, nonce, &action)?;
        let operation = MessageOperation::new(
            nonce,
            u64::try_from(logical_time).map_err(|_| SdkError::Storage)?,
            action,
        )
        .map_err(|_| SdkError::InvalidRequest)?;
        let observed_at = now()?;
        let created_at = u64::try_from(observed_at / 1000).map_err(|_| SdkError::Storage)?;
        let (mailbox, key) = self.groups.application_route(room, actor)?;
        self.groups.stage_application_observed(
            room, actor, &operation,
            |body| native_delivery::seal_group_application(&mailbox, &key, body, created_at),
            |db, event| {
                db.execute(
                    "INSERT INTO native_group_workspace_nonce(room,nonce,logical_time) VALUES(?1,?2,?3)",
                    params![&room.0[..], &nonce[..], logical_time],
                )?;
                if operation.creates_message() {
                    observe(db, room, event, observed_at)?;
                }
                Ok(())
            },
        )?;
        self.timeline(room)
    }

    fn logical_time(
        &self,
        room: ConversationId,
        nonce: Digest,
        action: &MessageAction,
    ) -> Result<i64> {
        if let Some(reserved) = self
            .groups
            .db
            .query_row(
                "SELECT logical_time FROM native_group_workspace_nonce WHERE room=?1 AND nonce=?2",
                params![&room.0[..], &nonce[..]],
                |row| row.get(0),
            )
            .optional()?
        {
            return Ok(reserved);
        }
        if let MessageAction::PollVote { target, .. } | MessageAction::PollEnd { target } = action {
            let clock = self
                .groups
                .projection(room)?
                .poll_clock(*target)
                .ok_or(SdkError::InvalidRequest)?;
            return i64::try_from(clock.saturating_add(1)).map_err(|_| SdkError::InvalidRequest);
        }
        Ok(self.groups.db.query_row(
            "SELECT 1 +
                (SELECT count(*) FROM native_group_app_outbox WHERE room=?1) +
                (SELECT count(*) FROM native_group_app_seen WHERE room=?1)",
            [&room.0[..]],
            |row| row.get(0),
        )?)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum WorkspaceError {
    #[error(transparent)]
    Account(#[from] AccountStoreError),
    #[error(transparent)]
    Group(#[from] SdkError),
    #[error("group relay history: {0:?}")]
    Relay(RelayFailure),
}

/// Dispatch durable application bytes after revalidating the selected
/// account. The account lock is released during relay I/O so that closing
/// the workspace or emergency erasure can proceed without waiting on it.
pub fn publish_selected_group<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    room: ConversationId,
    relay: &dyn AuthenticatedRelay,
    cancelled: &dyn Fn() -> bool,
) -> std::result::Result<usize, WorkspaceError> {
    let queued = with_selected_native(account, |identity| -> Result<_> {
        let workspace = Workspace::open(store.native_groups(), identity, false)?;
        let author = workspace.authority(&workspace.local_package(room)?)?;
        workspace.groups.pending_application(room, author.trusted())
    })??;
    let mut published = 0;
    for item in queued {
        if cancelled() {
            return Err(SdkError::Cancelled.into());
        }
        let schedule = with_selected_native(account, |identity| -> Result<_> {
            let workspace = Workspace::open(store.native_groups(), identity, false)?;
            let author = workspace.authority(&workspace.local_package(room)?)?;
            workspace.groups.application_route(room, author.trusted())?;
            workspace
                .groups
                .application_schedule(room, item.relay, now()?)
        })??;
        match schedule {
            Schedule::Ready => {}
            Schedule::Deferred => break,
            Schedule::Exhausted => continue,
        }
        let event = native_delivery::checked_group_event(&item)?;
        match relay.publish_event(&event, cancelled) {
            Ok(()) if !cancelled() => {
                let accepted = with_selected_native(account, |identity| -> Result<_> {
                    let mut workspace = Workspace::open(store.native_groups(), identity, false)?;
                    let author = workspace.authority(&workspace.local_package(room)?)?;
                    workspace.groups.application_route(room, author.trusted())?;
                    workspace.groups.acknowledge_application(room, item.relay)
                })??;
                published += usize::from(accepted);
            }
            Ok(()) | Err(RelayFailure::Cancelled) => return Err(SdkError::Cancelled.into()),
            Err(_) => {
                if cancelled() {
                    return Err(SdkError::Cancelled.into());
                }
                with_selected_native(account, |identity| -> Result<()> {
                    let mut workspace = Workspace::open(store.native_groups(), identity, false)?;
                    let author = workspace.authority(&workspace.local_package(room)?)?;
                    workspace.groups.application_route(room, author.trusted())?;
                    workspace
                        .groups
                        .note_application_failure(room, item.relay, now()?)
                })??;
                break;
            }
        }
    }
    Ok(published)
}

/// Authenticate the current selected account and recheck the remote proof
/// against the durable contact pin before decrypting or projecting a message.
pub fn ingest_selected_group_event<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    room: ConversationId,
    peer: &CurrentContact<'_>,
    event: &Event,
    monotonic_seconds: u64,
) -> std::result::Result<bool, WorkspaceError> {
    with_selected_native(account, |identity| {
        let author = store.authorize_native_contact(peer, monotonic_seconds)?;
        let mut workspace = Workspace::open(store.native_groups(), identity, false)?;
        let local = workspace.authority(&workspace.local_package(room)?)?;
        let (mailbox, key) = workspace.groups.application_route(room, local.trusted())?;
        let envelope = native_delivery::open_group_application(&mailbox, &key, event)?;
        if envelope.anchor.room != room {
            return Err(SdkError::Policy);
        }
        let observed_at = now()?;
        workspace
            .groups
            .ingest_application_observed(author, &envelope, |db, id| {
                observe(db, room, id, observed_at)
            })
    })?
    .map_err(WorkspaceError::Group)
}

pub struct GroupHistory<'a, 'ledger> {
    pub relay: &'a dyn AuthenticatedRelay,
    pub since: Timestamp,
    pub peers: &'a [&'a CurrentContact<'ledger>],
}

/// Read one bounded relay snapshot for the current epoch. Each event needs a
/// live lease for the exact Root and Device named in the encrypted envelope.
/// The caller can repeat this with any selected relay and overlapping history.
/// Only successfully authenticated and committed messages contribute to the count.
pub fn receive_selected_group<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    room: ConversationId,
    history: GroupHistory<'_, '_>,
    clock: &dyn Fn() -> u64,
    cancelled: &dyn Fn() -> bool,
) -> std::result::Result<usize, WorkspaceError> {
    let mailbox = with_selected_native(account, |identity| -> Result<Digest> {
        let workspace = Workspace::open(store.native_groups(), identity, false)?;
        let local = workspace.authority(&workspace.local_package(room)?)?;
        let (mailbox, _) = workspace.groups.application_route(room, local.trusted())?;
        Ok(mailbox)
    })??;
    let events = history
        .relay
        .group_history(
            &mailbox,
            native_delivery::PROVISIONAL_GROUP_APPLICATION_KIND,
            history.since,
            cancelled,
        )
        .map_err(WorkspaceError::Relay)?;
    let mut admitted = 0;
    for event in events {
        if cancelled() {
            return Err(SdkError::Cancelled.into());
        }
        let accepted = with_selected_native(account, |identity| -> Result<bool> {
            let workspace = Workspace::open(store.native_groups(), identity, false)?;
            let local = workspace.authority(&workspace.local_package(room)?)?;
            let (current_mailbox, key) =
                workspace.groups.application_route(room, local.trusted())?;
            if current_mailbox != mailbox {
                return Err(SdkError::Policy);
            }
            let Ok(envelope) = native_delivery::open_group_application(&mailbox, &key, &event)
            else {
                return Ok(false);
            };
            if envelope.anchor.room != room {
                return Ok(false);
            }
            let Some(peer) = history
                .peers
                .iter()
                .find(|peer| peer.identity() == envelope.sender)
            else {
                return Ok(false);
            };
            let author = match store.authorize_native_contact(peer, clock()) {
                Ok(author) => author,
                Err(SdkError::Policy) => return Ok(false),
                Err(error) => return Err(error),
            };
            let observed_at = now()?;
            let mut groups = store.native_groups();
            match groups.ingest_application_observed(author, &envelope, |db, id| {
                observe(db, room, id, observed_at)
            }) {
                Err(
                    SdkError::Policy
                    | SdkError::Mls
                    | SdkError::InvalidRequest
                    | SdkError::OperationConflict,
                ) => Ok(false),
                result => result,
            }
        })??;
        admitted += usize::from(accepted);
    }
    Ok(admitted)
}

pub struct PreparedGroupJoin {
    prepared: PreparedLeaf,
    pub package: Vec<u8>,
    pub attestation: LeafAttestation,
}

/// Create this device's own one-time MLS join material. Only the package and
/// Device attestation belong in delivery.
pub fn prepare_selected_group_join(
    account: u64,
) -> std::result::Result<PreparedGroupJoin, WorkspaceError> {
    with_selected_native(account, |identity| {
        let prepared = PreparedLeaf::generate(identity.device).map_err(|_| SdkError::Mls)?;
        let package = prepared.key_package().map_err(|_| SdkError::Mls)?;
        let head = identity
            .ledger
            .state()
            .map_err(|_| SdkError::Policy)?
            .checkpoint;
        let attestation = attest(&identity, head, &package)?;
        Ok(PreparedGroupJoin {
            prepared,
            package,
            attestation,
        })
    })?
    .map_err(WorkspaceError::Group)
}

/// Attach a signed Welcome to the selected workspace. The caller supplies
/// fresh leases for all other leaves in the MLS roster. The host chooses
/// the local display name after invitation approval.
pub fn accept_selected_group_welcome<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    name: &str,
    join: PreparedGroupJoin,
    welcome: &WelcomeEnvelope,
    contacts: &[&CurrentContact<'_>],
    monotonic_seconds: u64,
) -> std::result::Result<GroupAnchor, WorkspaceError> {
    with_selected_native(account, |identity| {
        let name = checked_name(name)?;
        let mut roster = contacts
            .iter()
            .map(|contact| store.authorize_native_contact(contact, monotonic_seconds))
            .collect::<Result<Vec<_>>>()?;
        let mut workspace = Workspace::open(store.native_groups(), identity, false)?;
        let author = workspace.authority(&join.package)?;
        roster.push(author.trusted());
        let invitation = Invitation {
            welcome,
            roster: &roster,
        };
        let room = welcome.anchor.room;
        match workspace.groups.status(room) {
            Err(SdkError::UnknownRoom) => {
                let active = NativeGroup::join(join.prepared, author.trusted(), invitation)
                    .map_err(map_mls)?;
                workspace.attach_room(active, name, &join.package)
            }
            Ok((GroupStatus::Removed, _)) => {
                workspace.local_package(room)?;
                workspace.groups.rejoin_observed(
                    room,
                    join.prepared,
                    author.trusted(),
                    invitation,
                    |db| {
                        db.execute(
                            "UPDATE native_group_workspace_rooms SET package=?1 WHERE room=?2",
                            params![join.package, &room.0[..]],
                        )?;
                        Ok(())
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
