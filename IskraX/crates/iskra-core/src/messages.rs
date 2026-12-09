//! Deterministic conversation projection for authorized MLS application messages.
//!
//! The transport/runtime must verify MLS and resolve its sender against the
//! conversation's membership before calling this module. The local snapshot
//! belongs in the encrypted store, in the same commit as the MLS state.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use unicode_properties::emoji::{
    UnicodeEmoji, is_emoji_presentation_selector, is_regional_indicator, is_tag_character, is_zwj,
};
use unicode_segmentation::UnicodeSegmentation;
use zeroize::{Zeroize, Zeroizing};

use crate::{
    Profile,
    accounts::{Digest, digest},
    attachment_message::{AttachmentMessage, AttachmentMetadata},
};

#[path = "messages_poll.rs"]
mod polls;
use polls::{PollActivity, valid_choices};
pub use polls::{PollDefinition, PollTally};

const WIRE_VERSION: u8 = 1;
const SNAPSHOT_VERSION: u8 = 1;
const MAX_WIRE_BYTES: usize = 128 * 1024;
const MAX_TEXT_BYTES: usize = 16 * 1024;
const MAX_EMOJI_BYTES: usize = 128;
const MAX_ORPHANS: usize = 4096;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct ConversationId(pub Digest);

impl ConversationId {
    /// Derive the projection namespace from the authenticated MLS group ID.
    /// The two profiles remain separate even if an external group reuses an ID.
    pub fn from_mls_group(profile: Profile, group_id: &[u8]) -> Self {
        let mut bytes = b"Iskra X conversation id v1\0".to_vec();
        let suite: u16 = profile.suite().into();
        bytes.extend_from_slice(&suite.to_be_bytes());
        bytes.extend_from_slice(group_id);
        Self(digest(&bytes))
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct ActorId(pub Digest);

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct EventId(pub Digest);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RelayEventId(pub Digest);

/// References commit to the author even when the target has not arrived.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageRef {
    pub author: ActorId,
    pub event: EventId,
}

/// Context from verified transport, never from the application payload.
#[derive(Clone, Copy)]
pub struct VerifiedSender {
    conversation: ConversationId,
    actor: ActorId,
}

impl VerifiedSender {
    /// Call only after authenticating the MLS application message and mapping
    /// its authenticated leaf to an authorized account in this conversation.
    pub fn from_mls_member(conversation: ConversationId, actor: ActorId) -> Self {
        Self {
            conversation,
            actor,
        }
    }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MessageAction {
    Text {
        text: String,
        reply_to: Option<MessageRef>,
    },
    Attachment {
        #[serde(with = "crate::attachment_message::mls_fields")]
        attachment: AttachmentMessage,
        reply_to: Option<MessageRef>,
    },
    ThreadText {
        root: MessageRef,
        text: String,
        reply_to: Option<MessageRef>,
    },
    ThreadAttachment {
        root: MessageRef,
        #[serde(with = "crate::attachment_message::mls_fields")]
        attachment: AttachmentMessage,
        reply_to: Option<MessageRef>,
    },
    ForwardText {
        text: String,
        origin: ForwardOrigin,
    },
    Poll {
        poll: PollDefinition,
        root: Option<MessageRef>,
    },
    PollVote {
        target: MessageRef,
        choices: Vec<u8>,
    },
    PollEnd {
        target: MessageRef,
    },
    Edit {
        target: MessageRef,
        text: String,
    },
    Delete {
        target: MessageRef,
    },
    Reaction {
        target: MessageRef,
        emoji: String,
        present: bool,
    },
    Read {
        target: MessageRef,
    },
}

/// Forward the content and its original date, without identifiers from the source room.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForwardOrigin {
    pub timestamp_ms: Option<i64>,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageOperation {
    version: u8,
    nonce: Digest,
    logical_time: u64,
    action: MessageAction,
}

impl MessageOperation {
    pub fn nonce(&self) -> Digest {
        self.nonce
    }

    pub fn logical_time(&self) -> u64 {
        self.logical_time
    }

    pub fn is_text(&self) -> bool {
        matches!(self.action, MessageAction::Text { .. })
    }

    pub fn creates_message(&self) -> bool {
        matches!(
            self.action,
            MessageAction::Text { .. }
                | MessageAction::Attachment { .. }
                | MessageAction::ThreadText { .. }
                | MessageAction::ThreadAttachment { .. }
                | MessageAction::ForwardText { .. }
                | MessageAction::Poll { .. }
        )
    }

    pub fn attachment(&self) -> Option<&AttachmentMessage> {
        match &self.action {
            MessageAction::Attachment { attachment, .. }
            | MessageAction::ThreadAttachment { attachment, .. } => Some(attachment),
            _ => None,
        }
    }

    pub fn deletion_target(&self) -> Option<MessageRef> {
        match self.action {
            MessageAction::Delete { target } => Some(target),
            _ => None,
        }
    }

    pub fn is_read(&self) -> bool {
        matches!(self.action, MessageAction::Read { .. })
    }

    fn text_change(&self, author: ActorId, event: EventId) -> Option<MessageRef> {
        if self.creates_message() {
            return Some(MessageRef { author, event });
        }
        match self.action {
            MessageAction::Edit { target, .. } | MessageAction::Delete { target } => Some(target),
            _ => None,
        }
    }

    pub fn identity(
        &self,
        conversation: ConversationId,
        actor: ActorId,
    ) -> Result<EventId, ProjectionError> {
        self.validate()?;
        self.event_id(VerifiedSender::from_mls_member(conversation, actor))
    }

    pub fn new(
        nonce: Digest,
        logical_time: u64,
        action: MessageAction,
    ) -> Result<Self, ProjectionError> {
        let value = Self {
            version: WIRE_VERSION,
            nonce,
            logical_time,
            action,
        };
        value.validate()?;
        Ok(value)
    }

    pub fn encode(&self) -> Result<Vec<u8>, ProjectionError> {
        self.validate()?;
        serde_json::to_vec(self).map_err(|_| ProjectionError::Format)
    }

    pub fn message_ref(
        &self,
        conversation: ConversationId,
        author: ActorId,
    ) -> Result<MessageRef, ProjectionError> {
        self.validate()?;
        if !self.creates_message() {
            return Err(ProjectionError::Format);
        }
        let sender = VerifiedSender::from_mls_member(conversation, author);
        Ok(MessageRef {
            author,
            event: self.event_id(sender)?,
        })
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProjectionError> {
        if bytes.len() > MAX_WIRE_BYTES {
            return Err(ProjectionError::Limit);
        }
        serde_json::from_slice(bytes).map_err(|_| ProjectionError::Format)
    }

    fn validate(&self) -> Result<(), ProjectionError> {
        if self.version != WIRE_VERSION || self.logical_time == 0 || self.nonce == [0; 32] {
            return Err(ProjectionError::Format);
        }
        match &self.action {
            MessageAction::Text { text, .. }
            | MessageAction::Edit { text, .. }
            | MessageAction::ThreadText { text, .. }
            | MessageAction::ForwardText { text, .. } => {
                if text.trim().is_empty() {
                    return Err(ProjectionError::Format);
                }
                if text.len() > MAX_TEXT_BYTES {
                    return Err(ProjectionError::Limit);
                }
            }
            MessageAction::Reaction { emoji, .. } => {
                if emoji.len() > MAX_EMOJI_BYTES {
                    return Err(ProjectionError::Limit);
                }
                if !valid_reaction(emoji) {
                    return Err(ProjectionError::Format);
                }
            }
            MessageAction::Poll { poll, .. } => poll.validate()?,
            MessageAction::PollVote { choices, .. } if !valid_choices(choices) => {
                return Err(ProjectionError::Format);
            }
            _ => {}
        }
        Ok(())
    }

    fn event_id(&self, sender: VerifiedSender) -> Result<EventId, ProjectionError> {
        let mut bytes = Zeroizing::new(b"Iskra X message id v1\0".to_vec());
        bytes.extend_from_slice(&sender.conversation.0);
        bytes.extend_from_slice(&sender.actor.0);
        serde_json::to_writer(&mut *bytes, self).map_err(|_| ProjectionError::Format)?;
        Ok(EventId(digest(&bytes)))
    }
}

/// Accept one Unicode emoji grapheme independently of which glyphs the
/// platform can render. This checks Unicode properties, not a local picker list.
fn valid_reaction(emoji: &str) -> bool {
    if emoji.chars().any(|c| c.is_control() || c.is_whitespace())
        || emoji.graphemes(true).count() != 1
    {
        return false;
    }
    let Some(first) = emoji.chars().next() else {
        return false;
    };
    if first.is_ascii() {
        return (first.is_ascii_digit() || matches!(first, '#' | '*'))
            && matches!(&emoji[first.len_utf8()..], "\u{20e3}" | "\u{fe0f}\u{20e3}");
    }
    if is_regional_indicator(first) {
        return emoji.chars().count() == 2 && emoji.chars().all(is_regional_indicator);
    }
    first.is_emoji_char()
        && !first.is_emoji_component()
        && !emoji.ends_with('\u{200d}')
        && emoji.chars().all(|c| {
            !c.is_ascii()
                && (c.is_emoji_char_or_emoji_component()
                    || is_emoji_presentation_selector(c)
                    || is_zwj(c)
                    || is_tag_character(c))
        })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ProjectionError {
    #[error("invalid message operation")]
    Format,
    #[error("message operation exceeds a resource limit")]
    Limit,
    #[error("message operation belongs to a different conversation")]
    Scope,
    #[error("message operation is not authorized")]
    Authority,
    #[error("outbox binding conflicts with the stored operation")]
    OutboxConflict,
    #[error("invalid local conversation snapshot")]
    Snapshot,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Applied {
    New(EventId),
    Duplicate(EventId),
    Ignored,
}

/// Group receipt semantics are deliberately absent. A direct receipt can be
/// shown only for the configured peer when the user has enabled receipts.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ReceiptPolicy {
    Disabled,
    Direct { peer: ActorId },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OutgoingStatus {
    Queued,
    Sent,
    Read,
    Failed,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
struct Order(u64, EventId);

#[derive(Serialize, Deserialize)]
struct Created {
    order: Order,
    text: String,
    reply_to: Option<MessageRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    attachment: Option<AttachmentMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    root: Option<MessageRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    forward: Option<ForwardOrigin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    poll: Option<PollDefinition>,
}

impl Created {
    fn new(order: Order, text: String, reply_to: Option<MessageRef>) -> Self {
        Self {
            order,
            text,
            reply_to,
            attachment: None,
            root: None,
            forward: None,
            poll: None,
        }
    }

    fn is_text(&self) -> bool {
        self.attachment.is_none() && self.poll.is_none()
    }
}

#[derive(Serialize, Deserialize)]
struct Edit {
    order: Order,
    text: String,
}

#[derive(Serialize, Deserialize)]
struct Reaction {
    actor: ActorId,
    emoji: String,
    order: Order,
    present: bool,
}

#[derive(Serialize, Deserialize)]
struct Outbox {
    relay_event: RelayEventId,
    acknowledged: bool,
    failed: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct Row {
    created: Option<Created>,
    edit: Option<Edit>,
    tombstone: bool,
    hidden: bool,
    reactions: Vec<Reaction>,
    read_by: Option<ActorId>,
    outbox: Option<Outbox>,
    #[serde(default, skip_serializing_if = "PollActivity::is_empty")]
    poll_activity: PollActivity,
}

impl Row {
    fn erase_projected_content(&mut self) {
        if let Some(created) = &mut self.created {
            created.text.zeroize();
            created.reply_to = None;
            created.attachment = None;
            if let Some(mut poll) = created.poll.take() {
                poll.question.zeroize();
                poll.answers.zeroize();
            }
            created.forward = None;
        }
        self.poll_activity = PollActivity::default();
        if let Some(mut edit) = self.edit.take() {
            edit.text.zeroize();
        }
        self.reactions.clear();
        self.read_by = None;
        self.outbox = None;
    }

    fn reaction(&mut self, actor: ActorId, emoji: String, present: bool, order: Order) {
        let next = Reaction {
            actor,
            emoji,
            order,
            present,
        };
        let slot = self.reactions.binary_search_by(|prior| {
            (prior.actor, prior.emoji.as_str()).cmp(&(next.actor, next.emoji.as_str()))
        });
        match slot {
            Ok(index) if self.reactions[index].order < order => self.reactions[index] = next,
            Ok(_) => {}
            Err(index) => self.reactions.insert(index, next),
        }
    }

    fn outbox_status(&self, policy: ReceiptPolicy) -> Option<OutgoingStatus> {
        if matches!(policy, ReceiptPolicy::Direct { peer } if self.read_by == Some(peer)) {
            return Some(OutgoingStatus::Read);
        }
        self.outbox.as_ref().map(|state| {
            if state.acknowledged {
                OutgoingStatus::Sent
            } else if state.failed {
                OutgoingStatus::Failed
            } else {
                OutgoingStatus::Queued
            }
        })
    }
}

#[derive(Eq, PartialEq)]
pub struct ProjectedMessage<'a> {
    pub reference: MessageRef,
    pub text: Option<&'a str>,
    pub attachment: Option<&'a AttachmentMetadata>,
    pub reply_to: Option<MessageRef>,
    pub thread_root: Option<MessageRef>,
    pub forward: Option<&'a ForwardOrigin>,
    pub poll: Option<(&'a PollDefinition, PollTally)>,
    pub edited: bool,
    pub deleted: bool,
    pub reactions: Vec<(ActorId, &'a str)>,
    pub outgoing_status: Option<OutgoingStatus>,
}

/// A durable text projection after native admission. Deletion remains
/// available when the original creation was never observed on this device.
pub enum ProjectedHistory<'a> {
    Text {
        reference: MessageRef,
        logical_time: u64,
        text: &'a str,
    },
    Deleted(MessageRef),
}

#[derive(Serialize)]
struct SnapshotRef<'a> {
    version: u8,
    conversation: ConversationId,
    local_actor: ActorId,
    receipts: ReceiptPolicy,
    rows: Vec<(&'a MessageRef, &'a Row)>,
    seen: &'a BTreeSet<EventId>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    version: u8,
    conversation: ConversationId,
    local_actor: ActorId,
    receipts: ReceiptPolicy,
    rows: Vec<(MessageRef, Row)>,
    seen: BTreeSet<EventId>,
}

pub struct Projection {
    conversation: ConversationId,
    local_actor: ActorId,
    receipts: ReceiptPolicy,
    rows: BTreeMap<MessageRef, Row>,
    seen: BTreeSet<EventId>,
    orphans: usize,
}

impl Projection {
    pub fn new(
        conversation: ConversationId,
        local_actor: ActorId,
        receipts: ReceiptPolicy,
    ) -> Self {
        let mut projection = Self {
            conversation,
            local_actor,
            receipts: ReceiptPolicy::Disabled,
            rows: BTreeMap::new(),
            seen: BTreeSet::new(),
            orphans: 0,
        };
        projection.set_receipt_policy(receipts);
        projection
    }

    pub fn set_receipt_policy(&mut self, receipts: ReceiptPolicy) {
        let receipts = match receipts {
            ReceiptPolicy::Direct { peer } if peer == self.local_actor => ReceiptPolicy::Disabled,
            other => other,
        };
        if receipts != self.receipts {
            for row in self.rows.values_mut() {
                row.read_by = None;
            }
            self.rows.retain(|_, row| {
                row.created.is_some()
                    || row.edit.is_some()
                    || row.tombstone
                    || row.hidden
                    || !row.reactions.is_empty()
                    || !row.poll_activity.is_empty()
            });
            self.orphans = self
                .rows
                .values()
                .filter(|row| row.created.is_none())
                .count();
            self.receipts = receipts;
        }
    }

    pub fn known_message(&self, event: EventId) -> Option<MessageRef> {
        self.rows
            .iter()
            .find(|(reference, row)| reference.event == event && row.created.is_some())
            .map(|(reference, _)| *reference)
    }

    pub fn validate_outgoing_target(
        &self,
        operation: &MessageOperation,
    ) -> Result<(), ProjectionError> {
        let target = match operation.action {
            MessageAction::Text { reply_to, .. } | MessageAction::Attachment { reply_to, .. } => {
                reply_to
            }
            MessageAction::ThreadText { root, reply_to, .. }
            | MessageAction::ThreadAttachment { root, reply_to, .. } => {
                self.require_thread_root(root)?;
                if let Some(target) = reply_to
                    && target != root
                    && self.live_created(target).and_then(|created| created.root) != Some(root)
                {
                    return Err(ProjectionError::Format);
                }
                reply_to
            }
            MessageAction::Poll { root, .. } => {
                return root.map_or(Ok(()), |root| self.require_thread_root(root));
            }
            MessageAction::ForwardText { .. } => return Ok(()),
            MessageAction::Edit { target, .. }
            | MessageAction::Delete { target }
            | MessageAction::Reaction { target, .. }
            | MessageAction::Read { target }
            | MessageAction::PollVote { target, .. }
            | MessageAction::PollEnd { target } => Some(target),
        };
        let Some(target) = target else { return Ok(()) };
        match operation.action {
            MessageAction::Edit { .. }
            | MessageAction::Delete { .. }
            | MessageAction::PollEnd { .. }
                if target.author != self.local_actor =>
            {
                return Err(ProjectionError::Authority);
            }
            MessageAction::Read { .. }
                if self.receipts
                    != (ReceiptPolicy::Direct {
                        peer: target.author,
                    }) =>
            {
                return Err(ProjectionError::Authority);
            }
            _ => {}
        }
        let created = self.live_created(target).ok_or(ProjectionError::Format)?;
        match &operation.action {
            MessageAction::Edit { .. } if !created.is_text() => Err(ProjectionError::Format),
            MessageAction::PollVote { choices, .. } => {
                let poll = created.poll.as_ref().ok_or(ProjectionError::Format)?;
                if !poll.accepts(choices)
                    || self.rows[&target]
                        .poll_activity
                        .ended(created.order)
                        .is_some()
                {
                    return Err(ProjectionError::Format);
                }
                Ok(())
            }
            MessageAction::PollEnd { .. }
                if created.poll.is_none()
                    || self.rows[&target]
                        .poll_activity
                        .ended(created.order)
                        .is_some() =>
            {
                Err(ProjectionError::Format)
            }
            _ => Ok(()),
        }
    }

    fn live_created(&self, target: MessageRef) -> Option<&Created> {
        let row = self.rows.get(&target)?;
        if row.hidden || row.tombstone {
            return None;
        }
        row.created.as_ref()
    }

    fn require_thread_root(&self, root: MessageRef) -> Result<(), ProjectionError> {
        if self
            .live_created(root)
            .is_some_and(|created| created.root.is_none())
        {
            Ok(())
        } else {
            Err(ProjectionError::Format)
        }
    }

    pub fn poll_clock(&self, target: MessageRef) -> Option<u64> {
        let created = self.live_created(target)?;
        created.poll.as_ref()?;
        Some(self.rows[&target].poll_activity.clock(created.order))
    }

    pub fn message(&self, reference: MessageRef) -> Option<ProjectedMessage<'_>> {
        let row = self.rows.get(&reference)?;
        if row.hidden {
            return None;
        }
        Some(self.project_message(reference, row, row.created.as_ref()?))
    }

    /// Apply only bytes obtained from the verified MLS application message.
    pub fn ingest(
        &mut self,
        sender: VerifiedSender,
        payload: &[u8],
    ) -> Result<Applied, ProjectionError> {
        self.ingest_with_text_change(sender, payload)
            .map(|(applied, _)| applied)
    }

    /// Also identify the affected row for consumers that index projected text.
    pub fn ingest_with_text_change(
        &mut self,
        sender: VerifiedSender,
        payload: &[u8],
    ) -> Result<(Applied, Option<MessageRef>), ProjectionError> {
        self.apply(sender, MessageOperation::decode(payload)?)
    }

    /// Apply a decoded operation from the same authenticated MLS input.
    pub fn ingest_operation(
        &mut self,
        sender: VerifiedSender,
        operation: MessageOperation,
    ) -> Result<Applied, ProjectionError> {
        self.apply(sender, operation).map(|(applied, _)| applied)
    }

    pub fn ingest_operation_with_text_change(
        &mut self,
        sender: VerifiedSender,
        operation: MessageOperation,
    ) -> Result<(Applied, Option<MessageRef>), ProjectionError> {
        self.apply(sender, operation)
    }

    fn apply(
        &mut self,
        sender: VerifiedSender,
        operation: MessageOperation,
    ) -> Result<(Applied, Option<MessageRef>), ProjectionError> {
        if sender.conversation != self.conversation {
            return Err(ProjectionError::Scope);
        }
        operation.validate()?;
        let actor = sender.actor;
        let id = operation.event_id(sender)?;
        if self.seen.contains(&id) {
            return Ok((Applied::Duplicate(id), None));
        }
        let changed = operation.text_change(actor, id);
        let order = Order(operation.logical_time, id);
        match operation.action {
            MessageAction::Text { text, reply_to } => {
                self.create_message(actor, id, Created::new(order, text, reply_to))?;
            }
            MessageAction::Attachment {
                attachment,
                reply_to,
            } => {
                let mut created = Created::new(order, String::new(), reply_to);
                created.attachment = Some(attachment.metadata());
                self.create_message(actor, id, created)?;
            }
            MessageAction::ThreadText {
                root,
                text,
                reply_to,
            } => {
                let mut created = Created::new(order, text, reply_to);
                created.root = Some(root);
                self.create_message(actor, id, created)?;
            }
            MessageAction::ThreadAttachment {
                root,
                attachment,
                reply_to,
            } => {
                let mut created = Created::new(order, String::new(), reply_to);
                created.root = Some(root);
                created.attachment = Some(attachment.metadata());
                self.create_message(actor, id, created)?;
            }
            MessageAction::ForwardText { text, origin } => {
                let mut created = Created::new(order, text, None);
                created.forward = Some(origin);
                self.create_message(actor, id, created)?;
            }
            MessageAction::Poll { poll, root } => {
                let mut created = Created::new(order, String::new(), None);
                created.root = root;
                created.poll = Some(poll);
                self.create_message(actor, id, created)?;
            }
            MessageAction::PollVote { target, choices } => {
                let row = self.related_row(target)?;
                if !row.tombstone
                    && !row.hidden
                    && row
                        .created
                        .as_ref()
                        .is_none_or(|created| created.poll.is_some())
                {
                    row.poll_activity.vote(actor, order, choices);
                }
            }
            MessageAction::PollEnd { target } => {
                if target.author != actor {
                    return Err(ProjectionError::Authority);
                }
                let row = self.related_row(target)?;
                if !row.tombstone
                    && !row.hidden
                    && row
                        .created
                        .as_ref()
                        .is_none_or(|created| created.poll.is_some() && created.order < order)
                {
                    row.poll_activity.end(order);
                }
            }
            MessageAction::Edit { target, text } => {
                if target.author != actor {
                    return Err(ProjectionError::Authority);
                }
                let row = self.related_row(target)?;
                if !row.tombstone
                    && !row.hidden
                    && row
                        .created
                        .as_ref()
                        .is_none_or(|created| created.is_text() && created.order < order)
                    && row.edit.as_ref().is_none_or(|edit| edit.order < order)
                {
                    if let Some(created) = &mut row.created {
                        created.text.zeroize();
                    }
                    if let Some(mut replaced) = row.edit.replace(Edit { order, text }) {
                        replaced.text.zeroize();
                    }
                }
            }
            MessageAction::Delete { target } => {
                if target.author != actor {
                    return Err(ProjectionError::Authority);
                }
                let row = self.related_row(target)?;
                row.tombstone = true;
                row.erase_projected_content();
            }
            MessageAction::Reaction {
                target,
                emoji,
                present,
            } => {
                let row = self.related_row(target)?;
                if !row.tombstone
                    && !row.hidden
                    && row
                        .created
                        .as_ref()
                        .is_none_or(|created| created.order < order)
                {
                    row.reaction(actor, emoji, present, order);
                }
            }
            MessageAction::Read { target } => {
                if self.receipts == ReceiptPolicy::Disabled || target.author != self.local_actor {
                    self.seen.insert(id);
                    return Ok((Applied::Ignored, None));
                }
                if self.receipts != (ReceiptPolicy::Direct { peer: actor }) {
                    return Err(ProjectionError::Authority);
                }
                let row = self.related_row(target)?;
                if !row.tombstone && !row.hidden {
                    row.read_by = Some(actor);
                }
            }
        }
        self.seen.insert(id);
        Ok((Applied::New(id), changed))
    }

    fn create_message(
        &mut self,
        author: ActorId,
        event: EventId,
        mut created: Created,
    ) -> Result<(), ProjectionError> {
        let reference = MessageRef { author, event };
        if created.reply_to == Some(reference) || created.root == Some(reference) {
            return Err(ProjectionError::Format);
        }
        if self
            .rows
            .get(&reference)
            .is_some_and(|row| row.created.is_none())
        {
            self.orphans -= 1;
        }
        let row = self.rows.entry(reference).or_default();
        row.reactions
            .retain(|reaction| reaction.order > created.order);
        if (!created.is_text()
            || row
                .edit
                .as_ref()
                .is_some_and(|edit| edit.order <= created.order))
            && let Some(mut edit) = row.edit.take()
        {
            edit.text.zeroize();
        }
        if row.tombstone || row.hidden {
            created.reply_to = None;
            created.attachment = None;
            if let Some(mut poll) = created.poll.take() {
                poll.question.zeroize();
                poll.answers.zeroize();
            }
            created.forward = None;
        }
        if created.poll.is_none() {
            row.poll_activity = PollActivity::default();
        }
        if row.tombstone || row.hidden || row.edit.is_some() {
            created.text.zeroize();
        }
        row.created = Some(created);
        Ok(())
    }

    fn related_row(&mut self, target: MessageRef) -> Result<&mut Row, ProjectionError> {
        use std::collections::btree_map::Entry;
        match self.rows.entry(target) {
            Entry::Occupied(entry) => Ok(entry.into_mut()),
            Entry::Vacant(entry) if self.orphans < MAX_ORPHANS => {
                self.orphans += 1;
                Ok(entry.insert(Row::default()))
            }
            Entry::Vacant(_) => Err(ProjectionError::Limit),
        }
    }

    /// Mark a message hidden on this installation, without producing a wire event.
    pub fn hide_local(&mut self, target: MessageRef) -> Result<(), ProjectionError> {
        let row = self.related_row(target)?;
        row.hidden = true;
        row.erase_projected_content();
        Ok(())
    }

    /// Call only in the same transaction that writes the durable outbox and
    /// its exact relay event ID. A retry reuses both the operation and event ID.
    pub fn queue_outgoing(
        &mut self,
        operation: MessageOperation,
        relay: RelayEventId,
    ) -> Result<MessageRef, ProjectionError> {
        if !operation.creates_message() {
            return Err(ProjectionError::Format);
        }
        let sender = VerifiedSender::from_mls_member(self.conversation, self.local_actor);
        let reference = MessageRef {
            author: self.local_actor,
            event: operation.event_id(sender)?,
        };
        if self.rows.get(&reference).is_some_and(|row| {
            row.tombstone
                || row.hidden
                || row
                    .outbox
                    .as_ref()
                    .is_some_and(|entry| entry.relay_event != relay)
        }) {
            return Err(ProjectionError::OutboxConflict);
        }
        self.apply(sender, operation)?;
        let row = self
            .rows
            .get_mut(&reference)
            .ok_or(ProjectionError::Snapshot)?;
        row.outbox.get_or_insert(Outbox {
            relay_event: relay,
            acknowledged: false,
            failed: false,
        });
        Ok(reference)
    }

    /// The relay adapter must validate both a successful ACK and that the
    /// relay may acknowledge this conversation's publication.
    pub fn acknowledge(&mut self, target: MessageRef, relay: RelayEventId) -> bool {
        let Some(entry) = self
            .rows
            .get_mut(&target)
            .and_then(|row| row.outbox.as_mut())
        else {
            return false;
        };
        if entry.relay_event != relay || entry.acknowledged {
            return false;
        }
        entry.acknowledged = true;
        entry.failed = false;
        true
    }

    /// Migrate an unpublished outer event without changing the authenticated
    /// MLS operation or its projected identity. The durable carrier and this
    /// receipt binding must change in the same transaction.
    pub fn replace_queued_carrier(
        &mut self,
        target: MessageRef,
        previous: RelayEventId,
        next: RelayEventId,
    ) -> bool {
        if target.author != self.local_actor || previous == next {
            return false;
        }
        let Some(entry) = self
            .rows
            .get_mut(&target)
            .and_then(|row| row.outbox.as_mut())
        else {
            return false;
        };
        if entry.relay_event != previous || entry.acknowledged || entry.failed {
            return false;
        }
        entry.relay_event = next;
        true
    }

    /// Call only if the retry policy has stopped trying this exact publication.
    pub fn fail_outbox(&mut self, target: MessageRef, relay: RelayEventId) -> bool {
        self.set_failed(target, relay, true)
    }

    pub fn retry_outbox(&mut self, target: MessageRef, relay: RelayEventId) -> bool {
        self.set_failed(target, relay, false)
    }

    fn set_failed(&mut self, target: MessageRef, relay: RelayEventId, failed: bool) -> bool {
        let Some(row) = self.rows.get_mut(&target) else {
            return false;
        };
        if matches!(self.receipts, ReceiptPolicy::Direct { peer } if row.read_by == Some(peer)) {
            return false;
        }
        let Some(entry) = &mut row.outbox else {
            return false;
        };
        if entry.relay_event != relay || entry.acknowledged || entry.failed == failed {
            return false;
        }
        entry.failed = failed;
        true
    }

    pub fn visible_attachment(&self, target: MessageRef) -> Option<&AttachmentMetadata> {
        let row = self.rows.get(&target)?;
        if row.hidden || row.tombstone {
            return None;
        }
        row.created.as_ref()?.attachment.as_ref()
    }

    pub fn visible_text(&self, target: MessageRef) -> Option<&str> {
        let row = self.rows.get(&target)?;
        let created = row.created.as_ref()?;
        (!row.hidden && !row.tombstone && created.is_text()).then(|| {
            row.edit
                .as_ref()
                .map_or(&created.text, |edit| &edit.text)
                .as_str()
        })
    }

    /// Only accepted text and authenticated tombstones. An installation's
    /// local hide never creates a portable deletion. Attachment payloads and
    /// unresolved edits are excluded.
    pub fn text_history(
        &self,
        after: Option<MessageRef>,
    ) -> impl Iterator<Item = ProjectedHistory<'_>> {
        use std::ops::Bound::{Excluded, Unbounded};

        let lower = after.map_or(Unbounded, Excluded);
        self.rows
            .range((lower, Unbounded))
            .filter_map(|(&reference, row)| {
                if row.tombstone {
                    return Some(ProjectedHistory::Deleted(reference));
                }
                let created = row.created.as_ref()?;
                if row.hidden || !created.is_text() {
                    return None;
                }
                let (order, text) = row
                    .edit
                    .as_ref()
                    .map_or((created.order, created.text.as_str()), |edit| {
                        (edit.order, edit.text.as_str())
                    });
                Some(ProjectedHistory::Text {
                    reference,
                    logical_time: order.0,
                    text,
                })
            })
    }

    pub fn messages(&self) -> Vec<ProjectedMessage<'_>> {
        let mut visible: Vec<_> = self.visible_rows().collect();
        visible.sort_unstable_by_key(|(_, _, created)| created.order);
        visible
            .into_iter()
            .map(|(reference, row, created)| self.project_message(*reference, row, created))
            .collect()
    }

    pub fn latest_message(&self) -> Option<ProjectedMessage<'_>> {
        self.visible_rows()
            .max_by_key(|(_, _, created)| created.order)
            .map(|(reference, row, created)| self.project_message(*reference, row, created))
    }

    fn visible_rows(&self) -> impl Iterator<Item = (&MessageRef, &Row, &Created)> {
        self.rows.iter().filter_map(|(reference, row)| {
            if row.hidden {
                return None;
            }
            Some((reference, row, row.created.as_ref()?))
        })
    }

    fn project_message<'a>(
        &self,
        reference: MessageRef,
        row: &'a Row,
        created: &'a Created,
    ) -> ProjectedMessage<'a> {
        let outgoing_status = (!row.tombstone && reference.author == self.local_actor)
            .then(|| row.outbox_status(self.receipts))
            .flatten();
        ProjectedMessage {
            reference,
            text: (!row.tombstone && created.is_text()).then(|| {
                row.edit
                    .as_ref()
                    .map_or(&created.text, |edit| &edit.text)
                    .as_str()
            }),
            attachment: (!row.tombstone)
                .then_some(created.attachment.as_ref())
                .flatten(),
            reply_to: created.reply_to,
            thread_root: created.root,
            forward: created.forward.as_ref(),
            poll: created.poll.as_ref().map(|poll| {
                (
                    poll,
                    row.poll_activity
                        .tally(poll, created.order, self.local_actor),
                )
            }),
            edited: row.edit.is_some(),
            deleted: row.tombstone,
            reactions: row
                .reactions
                .iter()
                .filter(|reaction| reaction.present)
                .map(|reaction| (reaction.actor, reaction.emoji.as_str()))
                .collect(),
            outgoing_status,
        }
    }

    /// Serialize only for the authenticated local store. This is not a wire
    /// or archive representation and must never be accepted from a relay.
    pub fn snapshot(&self) -> Result<Zeroizing<Vec<u8>>, ProjectionError> {
        let snapshot = SnapshotRef {
            version: SNAPSHOT_VERSION,
            conversation: self.conversation,
            local_actor: self.local_actor,
            receipts: self.receipts,
            rows: self.rows.iter().collect(),
            seen: &self.seen,
        };
        serde_json::to_vec(&snapshot)
            .map(Zeroizing::new)
            .map_err(|_| ProjectionError::Snapshot)
    }

    pub fn restore(
        conversation: ConversationId,
        local_actor: ActorId,
        bytes: &[u8],
    ) -> Result<Self, ProjectionError> {
        let snapshot: Snapshot =
            serde_json::from_slice(bytes).map_err(|_| ProjectionError::Snapshot)?;
        if snapshot.version != SNAPSHOT_VERSION
            || snapshot.conversation != conversation
            || snapshot.local_actor != local_actor
            || matches!(snapshot.receipts, ReceiptPolicy::Direct { peer } if peer == local_actor)
        {
            return Err(ProjectionError::Snapshot);
        }
        let count = snapshot.rows.len();
        let rows: BTreeMap<_, _> = snapshot.rows.into_iter().collect();
        let orphans = rows.values().filter(|row| row.created.is_none()).count();
        if rows.len() != count || orphans > MAX_ORPHANS {
            return Err(ProjectionError::Snapshot);
        }
        Ok(Self {
            conversation,
            local_actor,
            receipts: snapshot.receipts,
            rows,
            seen: snapshot.seen,
            orphans,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOM: ConversationId = ConversationId([10; 32]);
    const OTHER_ROOM: ConversationId = ConversationId([20; 32]);
    const ALICE: ActorId = ActorId([1; 32]);
    const BOB: ActorId = ActorId([2; 32]);
    const CAROL: ActorId = ActorId([3; 32]);
    const RELAY: RelayEventId = RelayEventId([8; 32]);

    #[test]
    fn closing_a_poll_projects_the_same_votes_after_reordering_and_reload() {
        let operation =
            |nonce, time, action| MessageOperation::new([nonce; 32], time, action).unwrap();
        let create = operation(
            1,
            10,
            MessageAction::Poll {
                poll: PollDefinition {
                    question: "Lunch?".into(),
                    answers: vec!["Soup".into(), "Salad".into(), "Pasta".into()],
                    max_selections: 2,
                    undisclosed: true,
                },
                root: None,
            },
        );
        let target = create.message_ref(ROOM, ALICE).unwrap();
        let vote = |nonce, time, choices| {
            operation(nonce, time, MessageAction::PollVote { target, choices })
        };
        let close = operation(6, 20, MessageAction::PollEnd { target });
        let timeline = vec![
            (ALICE, create),
            (BOB, vote(2, 11, vec![0])),
            (CAROL, vote(3, 12, vec![1])),
            (BOB, vote(4, 17, vec![1, 2])),
            (CAROL, vote(5, 18, vec![])),
            (ALICE, close.clone()),
            (BOB, vote(7, 21, vec![0])),
        ];
        for items in [timeline.clone(), timeline.into_iter().rev().collect()] {
            let mut projection = Projection::new(ROOM, BOB, ReceiptPolicy::Disabled);
            for (sender, action) in items {
                projection
                    .ingest_operation(VerifiedSender::from_mls_member(ROOM, sender), action)
                    .unwrap();
            }
            assert_eq!(
                projection
                    .ingest_operation(VerifiedSender::from_mls_member(ROOM, CAROL), close.clone()),
                Err(ProjectionError::Authority)
            );
            assert!(
                projection
                    .validate_outgoing_target(&vote(9, 22, vec![1]))
                    .is_err()
            );
            let bytes = projection.snapshot().unwrap();
            let reopened = Projection::restore(ROOM, BOB, &bytes).unwrap();
            let (_, tally) = reopened.message(target).unwrap().poll.unwrap();
            assert!(tally.ended);
            assert_eq!(tally.voters, 1);
            assert_eq!(tally.chosen, vec![1, 2]);
            assert_eq!(tally.counts, vec![0, 1, 1]);
        }
    }

    #[test]
    fn thread_targets_are_local_and_retained_through_reply_deletion() {
        let root = text(1, 1, "Topic", None);
        let reference = root.message_ref(ROOM, ALICE).unwrap();
        let reply = operation(
            2,
            2,
            MessageAction::ThreadText {
                root: reference,
                text: "Thread answer".into(),
                reply_to: None,
            },
        );
        let reply_ref = reply.message_ref(ROOM, BOB).unwrap();
        let sender = VerifiedSender::from_mls_member(ROOM, BOB);
        let mut projection = Projection::new(ROOM, BOB, ReceiptPolicy::Disabled);
        assert!(projection.validate_outgoing_target(&reply).is_err());
        projection
            .ingest_operation(VerifiedSender::from_mls_member(ROOM, ALICE), root)
            .unwrap();
        projection.validate_outgoing_target(&reply).unwrap();
        projection.ingest_operation(sender, reply).unwrap();
        projection
            .ingest_operation(
                sender,
                operation(3, 3, MessageAction::Delete { target: reply_ref }),
            )
            .unwrap();
        let deleted = projection.message(reply_ref).unwrap();
        assert!(deleted.deleted);
        assert_eq!(deleted.thread_root, Some(reference));
        assert!(deleted.text.is_none());
    }

    fn operation(nonce: u8, time: u64, action: MessageAction) -> MessageOperation {
        MessageOperation::new([nonce; 32], time, action).unwrap()
    }

    fn text(nonce: u8, time: u64, text: &str, reply_to: Option<MessageRef>) -> MessageOperation {
        operation(
            nonce,
            time,
            MessageAction::Text {
                text: text.into(),
                reply_to,
            },
        )
    }

    fn apply(
        projection: &mut Projection,
        actor: ActorId,
        op: &MessageOperation,
    ) -> Result<Applied, ProjectionError> {
        projection.ingest(
            VerifiedSender::from_mls_member(ROOM, actor),
            &op.encode().unwrap(),
        )
    }

    #[test]
    fn portable_text_history_omits_local_hides_and_retains_authenticated_deletions() {
        let hidden = text(51, 51, "hidden fixture", None);
        let hidden_reference = hidden.message_ref(ROOM, BOB).unwrap();
        let absent = text(52, 52, "unseen fixture", None);
        let deleted_reference = absent.message_ref(ROOM, BOB).unwrap();
        let mut projection = Projection::new(ROOM, ALICE, ReceiptPolicy::Disabled);
        apply(&mut projection, BOB, &hidden).unwrap();
        projection.hide_local(hidden_reference).unwrap();
        let delete = operation(
            53,
            53,
            MessageAction::Delete {
                target: deleted_reference,
            },
        );
        apply(&mut projection, BOB, &delete).unwrap();
        let persisted = projection.snapshot().unwrap();
        let reopened = Projection::restore(ROOM, ALICE, &persisted).unwrap();
        let history: Vec<_> = reopened.text_history(None).collect();
        assert!(
            matches!(history.as_slice(), [ProjectedHistory::Deleted(reference)] if *reference == deleted_reference)
        );
    }

    #[test]
    fn tombstone_survives_reordering_restart_and_archive_replay() {
        let create = text(1, 1, "original local-only fixture", None);
        let reference = create.message_ref(ROOM, BOB).unwrap();
        let edit = operation(
            2,
            2,
            MessageAction::Edit {
                target: reference,
                text: "replacement fixture".into(),
            },
        );
        let delete = operation(3, 3, MessageAction::Delete { target: reference });
        let mut projection = Projection::new(ROOM, ALICE, ReceiptPolicy::Disabled);
        assert_eq!(
            apply(&mut projection, CAROL, &delete),
            Err(ProjectionError::Authority)
        );
        assert_eq!(
            apply(&mut projection, CAROL, &edit),
            Err(ProjectionError::Authority)
        );
        apply(&mut projection, BOB, &delete).unwrap();
        assert!(projection.messages().is_empty());
        let snapshot = projection.snapshot().unwrap();
        assert!(matches!(
            Projection::restore(OTHER_ROOM, ALICE, &snapshot),
            Err(ProjectionError::Snapshot)
        ));
        let mut reopened = Projection::restore(ROOM, ALICE, &snapshot).unwrap();
        apply(&mut reopened, BOB, &edit).unwrap();
        apply(&mut reopened, BOB, &create).unwrap();
        assert_eq!(
            apply(&mut reopened, BOB, &create).unwrap(),
            Applied::Duplicate(reference.event)
        );
        let messages = reopened.messages();
        assert_eq!(messages.len(), 1);
        assert!(messages[0].deleted);
        assert!(messages[0].text.is_none());
        assert!(!messages[0].edited);
        let snapshot = reopened.snapshot().unwrap();
        let serialized = std::str::from_utf8(&snapshot).unwrap();
        assert!(!serialized.contains("original local-only fixture"));
        assert!(!serialized.contains("replacement fixture"));
    }

    #[test]
    fn relations_converge_when_the_target_and_updates_arrive_out_of_order() {
        let original = text(1, 1, "initial", None);
        let reference = original.message_ref(ROOM, BOB).unwrap();
        let edited = operation(
            2,
            2,
            MessageAction::Edit {
                target: reference,
                text: "edited".into(),
            },
        );
        let selected = operation(
            3,
            3,
            MessageAction::Reaction {
                target: reference,
                emoji: "🍵".into(),
                present: true,
            },
        );
        let removed = operation(
            4,
            4,
            MessageAction::Reaction {
                target: reference,
                emoji: "🍵".into(),
                present: false,
            },
        );
        let second_person = operation(
            5,
            5,
            MessageAction::Reaction {
                target: reference,
                emoji: "🍵".into(),
                present: true,
            },
        );
        let reply = text(6, 6, "reply text", Some(reference));
        let events = [
            (BOB, &original),
            (BOB, &edited),
            (ALICE, &selected),
            (ALICE, &removed),
            (CAROL, &second_person),
            (ALICE, &reply),
        ];
        let mut chronological = Projection::new(ROOM, ALICE, ReceiptPolicy::Disabled);
        let mut reversed = Projection::new(ROOM, ALICE, ReceiptPolicy::Disabled);
        for (actor, op) in events {
            apply(&mut chronological, actor, op).unwrap();
        }
        for (actor, op) in events.into_iter().rev() {
            apply(&mut reversed, actor, op).unwrap();
        }
        assert!(chronological.messages() == reversed.messages());
        assert_eq!(
            &*chronological.snapshot().unwrap(),
            &*reversed.snapshot().unwrap()
        );
        let rows = reversed.messages();
        assert_eq!(rows[0].text, Some("edited"));
        assert_eq!(rows[0].reactions, vec![(CAROL, "🍵")]);
        assert!(
            !std::str::from_utf8(&reversed.snapshot().unwrap())
                .unwrap()
                .contains("initial")
        );
        assert_eq!(rows[1].reply_to, Some(reference));
        reversed.hide_local(reference).unwrap();
        apply(&mut reversed, BOB, &original).unwrap();
        assert_eq!(reversed.messages().len(), 1);
        assert!(!chronological.messages()[0].deleted);
    }

    #[test]
    fn direct_receipts_and_relay_acknowledgements_are_distinct() {
        let mut projection = Projection::new(ROOM, ALICE, ReceiptPolicy::Direct { peer: BOB });
        let create = text(1, 1, "outgoing fixture", None);
        let target = projection.queue_outgoing(create.clone(), RELAY).unwrap();
        let status = |projection: &Projection| projection.messages()[0].outgoing_status;
        assert_eq!(status(&projection), Some(OutgoingStatus::Queued));
        assert!(!projection.acknowledge(target, RelayEventId([9; 32])));
        assert!(projection.fail_outbox(target, RELAY));
        assert_eq!(status(&projection), Some(OutgoingStatus::Failed));
        assert!(projection.retry_outbox(target, RELAY));
        assert_eq!(projection.queue_outgoing(create, RELAY), Ok(target));
        assert_eq!(projection.messages().len(), 1);

        let read = operation(2, 2, MessageAction::Read { target });
        assert_eq!(
            apply(&mut projection, CAROL, &read),
            Err(ProjectionError::Authority)
        );
        apply(&mut projection, BOB, &read).unwrap();
        assert_eq!(status(&projection), Some(OutgoingStatus::Read));
        let snapshot = projection.snapshot().unwrap();
        let mut projection = Projection::restore(ROOM, ALICE, &snapshot).unwrap();
        assert!(projection.acknowledge(target, RELAY));
        assert!(!projection.fail_outbox(target, RELAY));
        assert_eq!(status(&projection), Some(OutgoingStatus::Read));
        projection.set_receipt_policy(ReceiptPolicy::Disabled);
        assert_eq!(status(&projection), Some(OutgoingStatus::Sent));

        let private = operation(3, 3, MessageAction::Read { target });
        assert_eq!(apply(&mut projection, BOB, &private), Ok(Applied::Ignored));
        projection.set_receipt_policy(ReceiptPolicy::Direct { peer: BOB });
        assert!(matches!(
            apply(&mut projection, BOB, &private),
            Ok(Applied::Duplicate(_))
        ));
        assert_eq!(status(&projection), Some(OutgoingStatus::Sent));
    }

    #[test]
    fn digest_is_scoped_and_wire_cannot_supply_its_own_author() {
        assert_ne!(
            ConversationId::from_mls_group(Profile::Native, b"fixture"),
            ConversationId::from_mls_group(Profile::Marmot, b"fixture")
        );
        let create = text(1, 1, "same text", None);
        let for_alice = create.message_ref(ROOM, ALICE).unwrap();
        assert_ne!(
            for_alice.event,
            create.message_ref(ROOM, BOB).unwrap().event
        );
        assert_ne!(
            for_alice.event,
            create.message_ref(OTHER_ROOM, ALICE).unwrap().event
        );
        let mut projection = Projection::new(ROOM, ALICE, ReceiptPolicy::Disabled);
        let other_sender = VerifiedSender::from_mls_member(OTHER_ROOM, BOB);
        assert_eq!(
            projection.ingest(other_sender, &create.encode().unwrap()),
            Err(ProjectionError::Scope)
        );
        let mut forged = serde_json::to_value(&create).unwrap();
        forged
            .as_object_mut()
            .unwrap()
            .insert("author".into(), serde_json::json!(BOB));
        let forged = serde_json::to_vec(&forged).unwrap();
        assert_eq!(
            projection.ingest(VerifiedSender::from_mls_member(ROOM, ALICE), &forged),
            Err(ProjectionError::Format)
        );
        assert!(projection.messages().is_empty());
    }

    #[test]
    fn reactions_accept_unicode_graphemes_and_reject_custom_text() {
        for emoji in ["🍵", "👩🏾‍🚀", "👨‍🦰", "🇪🇺", "4️⃣", "♥️"] {
            assert!(valid_reaction(emoji));
        }
        for text in [
            "", "a", "4", "#", "🇪", ":custom:", "🍵🍵", "á", "🍵‍", "🍵\n",
        ] {
            assert!(!valid_reaction(text));
        }
    }
}
