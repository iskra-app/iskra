//! Closed-channel authority. Manifests concern administrators only.
//!
//! Delivery and freshness are separate inputs. Only the exact head selected
//! by the caller may authorize previously unseen publications.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::{
    AccountError, Digest, HybridPublic, HybridSecret, HybridSignature, crypto::statement, digest,
};

#[path = "channel_handoff.rs"]
mod handoff;
pub use handoff::{AdminOffer, PublicationEndorsement, ReaderChallenge, SignedReaderGrant};
#[path = "channel_transport.rs"]
mod transport;
pub use transport::PublicationMailbox;

const VERSION: u8 = 1;
const MAX_ADMINS: usize = 256;
const MAX_CIPHERTEXT_BYTES: usize = 128 * 1024;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct ChannelId(pub Digest);

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct AdminId(pub Digest);

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct PostId(pub Digest);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EpochCommitment(pub Digest);

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ChannelError {
    #[error("invalid channel record")]
    Format,
    #[error("channel record authentication failed")]
    Authentication,
    #[error("the key lacks the requested channel right")]
    Authority,
    #[error("channel record does not follow the pinned checkpoint")]
    Checkpoint,
    #[error("conflicting channel updates")]
    Fork,
    #[error("the post revision no longer matches")]
    PostRevision,
    #[error("channel resource limit exceeded")]
    Limit,
}

impl From<AccountError> for ChannelError {
    fn from(error: AccountError) -> Self {
        match error {
            AccountError::Format => Self::Format,
            _ => Self::Authentication,
        }
    }
}

impl ChannelId {
    pub fn from_genesis(owner: &HybridPublic, nonce: Digest) -> Result<Self, ChannelError> {
        Self::from_mode(owner, nonce, b"channel-id")
    }

    fn from_mode(owner: &HybridPublic, nonce: Digest, domain: &[u8]) -> Result<Self, ChannelError> {
        owner.check()?;
        if nonce == [0; 32] {
            return Err(ChannelError::Format);
        }
        Ok(Self(digest(&statement(domain, &(owner, nonce))?)))
    }
}

impl AdminId {
    pub fn for_key(channel: ChannelId, key: &HybridPublic) -> Result<Self, ChannelError> {
        key.check()?;
        Ok(Self(digest(&statement(
            b"channel-admin-id",
            &(channel, key),
        )?)))
    }
}

impl EpochCommitment {
    /// The caller obtains the key through a separately authenticated handoff.
    /// No subscriber identity is required here.
    pub fn for_key(channel: ChannelId, key: &Digest) -> Self {
        let mut bytes = zeroize::Zeroizing::new(b"Iskra X channel epoch key v1\0".to_vec());
        bytes.extend_from_slice(&channel.0);
        bytes.extend_from_slice(key);
        Self(digest(&bytes))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rights {
    pub publish: bool,
    pub edit: bool,
    pub delete: bool,
    pub manage: bool,
}

impl Rights {
    const OWNER: Self = Self {
        publish: true,
        edit: true,
        delete: true,
        manage: true,
    };

    fn permits_delegate(self, requested: Self) -> bool {
        self.manage
            && !requested.manage
            && (!requested.publish || self.publish)
            && (!requested.edit || self.edit)
            && (!requested.delete || self.delete)
    }

    fn has_any(self) -> bool {
        self.publish || self.edit || self.delete || self.manage
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Signer {
    Owner,
    Admin(AdminId),
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    Genesis {
        nonce: Digest,
        owner: HybridPublic,
        epoch: EpochCommitment,
    },
    PublicGenesis {
        nonce: Digest,
        owner: HybridPublic,
    },
    Grant {
        key: HybridPublic,
        rights: Rights,
    },
    Revoke {
        admin: AdminId,
        next_epoch: EpochCommitment,
    },
    RotateAccess {
        next_epoch: EpochCommitment,
    },
    TransferOwner {
        next_owner: HybridPublic,
        next_epoch: EpochCommitment,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Checkpoint {
    pub channel: ChannelId,
    pub revision: u64,
    pub head: Digest,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ManifestBody {
    version: u8,
    channel: ChannelId,
    revision: u64,
    parent: Digest,
    signer: Signer,
    change: Change,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestUpdate {
    body: ManifestBody,
    signature: HybridSignature,
    successor: Option<HybridSignature>,
}

impl ManifestUpdate {
    fn signed(
        body: ManifestBody,
        key: &HybridSecret,
        successor: Option<&HybridSecret>,
    ) -> Result<Self, ChannelError> {
        let signature = key.sign(&statement(b"channel-manifest", &body)?)?;
        let successor = successor
            .map(|key| key.sign(&statement(b"channel-succession", &body)?))
            .transpose()?;
        Ok(Self {
            body,
            signature,
            successor,
        })
    }

    fn verify(&self, key: &HybridPublic) -> Result<(), ChannelError> {
        key.verify(
            &statement(b"channel-manifest", &self.body)?,
            &self.signature,
        )?;
        Ok(())
    }

    fn checkpoint(&self) -> Result<Checkpoint, ChannelError> {
        Ok(Checkpoint {
            channel: self.body.channel,
            revision: self.body.revision,
            head: digest(&statement(b"channel-manifest-head", &self.body)?),
        })
    }
}

#[derive(Clone)]
struct Admin {
    key: HybridPublic,
    rights: Rights,
}

pub struct VerifiedHead {
    checkpoint: Checkpoint,
    public: bool,
    owner: HybridPublic,
    admins: BTreeMap<AdminId, Admin>,
    retired: BTreeSet<AdminId>,
    epoch: EpochCommitment,
    previous_epochs: BTreeSet<Digest>,
}

impl VerifiedHead {
    pub fn checkpoint(&self) -> Checkpoint {
        self.checkpoint
    }

    pub fn epoch(&self) -> EpochCommitment {
        self.epoch
    }

    pub fn is_public(&self) -> bool {
        self.public
    }

    pub fn matches_content_key(&self, key: &Digest) -> bool {
        !self.public && EpochCommitment::for_key(self.checkpoint.channel, key) == self.epoch
    }

    fn genesis(pinned: ChannelId, update: &ManifestUpdate) -> Result<Self, ChannelError> {
        let ManifestBody {
            change,
            version: VERSION,
            revision: 1,
            signer: Signer::Owner,
            ..
        } = &update.body
        else {
            return Err(ChannelError::Format);
        };
        let (owner, channel, epoch, public) = match change {
            Change::Genesis {
                nonce,
                owner,
                epoch,
            } => (
                owner,
                ChannelId::from_genesis(owner, *nonce)?,
                *epoch,
                false,
            ),
            Change::PublicGenesis { nonce, owner } => {
                let channel = ChannelId::from_mode(owner, *nonce, b"public-channel-id")?;
                let epoch =
                    EpochCommitment(digest(&statement(b"public-channel-genesis", &channel)?));
                (owner, channel, epoch, true)
            }
            _ => return Err(ChannelError::Format),
        };
        if update.body.channel != pinned
            || channel != pinned
            || update.body.parent != [0; 32]
            || epoch.0 == [0; 32]
            || update.successor.is_some()
        {
            return Err(ChannelError::Checkpoint);
        }
        update.verify(owner)?;
        Ok(Self {
            checkpoint: update.checkpoint()?,
            public,
            owner: owner.clone(),
            admins: BTreeMap::new(),
            retired: BTreeSet::new(),
            epoch,
            previous_epochs: BTreeSet::new(),
        })
    }

    fn principal(&self, signer: Signer) -> Result<(&HybridPublic, Rights), ChannelError> {
        match signer {
            Signer::Owner => Ok((&self.owner, Rights::OWNER)),
            Signer::Admin(id) => self
                .admins
                .get(&id)
                .map(|admin| (&admin.key, admin.rights))
                .ok_or(ChannelError::Authority),
        }
    }

    fn advance_epoch(&mut self, next: EpochCommitment) -> Result<(), ChannelError> {
        if next.0 == [0; 32] || next == self.epoch || self.previous_epochs.contains(&next.0) {
            return Err(ChannelError::Checkpoint);
        }
        self.previous_epochs.insert(self.epoch.0);
        self.epoch = next;
        Ok(())
    }

    fn apply(&mut self, update: &ManifestUpdate) -> Result<(), ChannelError> {
        let body = &update.body;
        if body.version != VERSION {
            return Err(ChannelError::Format);
        }
        if body.channel != self.checkpoint.channel
            || body.parent != self.checkpoint.head
            || self.checkpoint.revision.checked_add(1) != Some(body.revision)
        {
            return Err(ChannelError::Checkpoint);
        }
        let next = update.checkpoint()?;
        let (key, rights) = self.principal(body.signer)?;
        update.verify(key)?;
        let owner = body.signer == Signer::Owner;
        if update.successor.is_some() && !matches!(body.change, Change::TransferOwner { .. }) {
            return Err(ChannelError::Format);
        }
        match &body.change {
            Change::Grant {
                key,
                rights: requested,
            } => {
                let id = AdminId::for_key(body.channel, key)?;
                if key == &self.owner || self.retired.contains(&id) || !requested.has_any() {
                    return Err(ChannelError::Authority);
                }
                if !owner && !rights.permits_delegate(*requested) {
                    return Err(ChannelError::Authority);
                }
                // Changing an existing grant requires revocation and a fresh
                // key. A downgrade therefore crosses a content-key boundary.
                if self.admins.contains_key(&id) {
                    return Err(ChannelError::Authority);
                }
                if self.admins.len() >= MAX_ADMINS {
                    return Err(ChannelError::Limit);
                }
                self.admins.insert(
                    id,
                    Admin {
                        key: key.clone(),
                        rights: *requested,
                    },
                );
            }
            Change::Revoke { admin, next_epoch } => {
                let current = self.admins.get(admin).ok_or(ChannelError::Authority)?;
                if !owner
                    && (!rights.permits_delegate(current.rights)
                        || body.signer == Signer::Admin(*admin))
                {
                    return Err(ChannelError::Authority);
                }
                self.advance_epoch(*next_epoch)?;
                self.admins.remove(admin);
                self.retired.insert(*admin);
            }
            Change::RotateAccess { next_epoch } if rights.manage => {
                self.advance_epoch(*next_epoch)?
            }
            Change::TransferOwner {
                next_owner,
                next_epoch,
            } if owner => {
                let id = AdminId::for_key(body.channel, next_owner)?;
                if next_owner == &self.owner
                    || self.admins.contains_key(&id)
                    || self.retired.contains(&id)
                {
                    return Err(ChannelError::Authority);
                }
                next_owner.verify(
                    &statement(b"channel-succession", body)?,
                    update
                        .successor
                        .as_ref()
                        .ok_or(ChannelError::Authentication)?,
                )?;
                let former = AdminId::for_key(body.channel, &self.owner)?;
                self.advance_epoch(*next_epoch)?;
                self.retired.insert(former);
                self.owner = next_owner.clone();
            }
            _ => return Err(ChannelError::Authority),
        }
        self.checkpoint = next;
        Ok(())
    }

    /// Bind an operation to this manifest revision and the exact ciphertext.
    pub fn sign_publication(
        &self,
        signer: Signer,
        key: &HybridSecret,
        nonce: Digest,
        action: PostAction,
        ciphertext: &[u8],
    ) -> Result<SignedPublication, ChannelError> {
        if ciphertext.len() > MAX_CIPHERTEXT_BYTES {
            return Err(ChannelError::Limit);
        }
        let body = PublicationBody {
            version: VERSION,
            checkpoint: self.checkpoint,
            epoch: self.epoch,
            signer,
            nonce,
            action,
            ciphertext_hash: digest(ciphertext),
        };
        let (public, rights) = self.principal(signer)?;
        if public != key.public_key() || !body.action.permitted(rights) {
            return Err(ChannelError::Authority);
        }
        body.validate(ciphertext)?;
        SignedPublication::signed(body, key)
    }

    pub fn authenticate_publication(
        &self,
        publication: &SignedPublication,
        ciphertext: &[u8],
    ) -> Result<VerifiedPublication, ChannelError> {
        let body = &publication.body;
        if body.checkpoint != self.checkpoint || body.epoch != self.epoch {
            return Err(ChannelError::Checkpoint);
        }
        body.validate(ciphertext)?;
        let (public, rights) = self.principal(body.signer)?;
        if !body.action.permitted(rights) {
            return Err(ChannelError::Authority);
        }
        public.verify(
            &statement(b"channel-publication", body)?,
            &publication.signature,
        )?;
        Ok(VerifiedPublication {
            checkpoint: body.checkpoint,
            id: PostId(digest(&statement(b"channel-post-id", body)?)),
            action: body.action,
        })
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    entries: Vec<ManifestUpdate>,
    competing: Option<ManifestUpdate>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Observed {
    Accepted,
    Known,
    Conflict,
}

impl Manifest {
    pub fn new(
        owner: &HybridSecret,
        nonce: Digest,
        epoch: EpochCommitment,
    ) -> Result<(ChannelId, Self), ChannelError> {
        let channel = ChannelId::from_genesis(owner.public_key(), nonce)?;
        Self::create(
            owner,
            channel,
            Change::Genesis {
                nonce,
                owner: owner.public_key().clone(),
                epoch,
            },
        )
    }

    /// Create a public authority chain with no subscriber or content key.
    /// Its channel ID is separate from the closed-channel namespace.
    pub fn new_public(
        owner: &HybridSecret,
        nonce: Digest,
    ) -> Result<(ChannelId, Self), ChannelError> {
        let channel = ChannelId::from_mode(owner.public_key(), nonce, b"public-channel-id")?;
        Self::create(
            owner,
            channel,
            Change::PublicGenesis {
                nonce,
                owner: owner.public_key().clone(),
            },
        )
    }

    fn create(
        owner: &HybridSecret,
        channel: ChannelId,
        change: Change,
    ) -> Result<(ChannelId, Self), ChannelError> {
        let genesis = ManifestUpdate::signed(
            ManifestBody {
                version: VERSION,
                channel,
                revision: 1,
                parent: [0; 32],
                signer: Signer::Owner,
                change,
            },
            owner,
            None,
        )?;
        VerifiedHead::genesis(channel, &genesis)?;
        Ok((
            channel,
            Self {
                entries: vec![genesis],
                competing: None,
            },
        ))
    }

    fn replay(
        pinned: ChannelId,
        entries: &[ManifestUpdate],
        minimum: Option<Checkpoint>,
    ) -> Result<VerifiedHead, ChannelError> {
        let (genesis, rest) = entries.split_first().ok_or(ChannelError::Format)?;
        let mut state = VerifiedHead::genesis(pinned, genesis)?;
        let mut found = minimum.is_none_or(|minimum| minimum == state.checkpoint);
        for update in rest {
            state.apply(update)?;
            found |= minimum == Some(state.checkpoint);
        }
        if !found {
            return Err(ChannelError::Checkpoint);
        }
        Ok(state)
    }

    fn authenticate_sibling(
        &self,
        pinned: ChannelId,
        update: &ManifestUpdate,
    ) -> Result<(), ChannelError> {
        let revision = update.body.revision;
        if revision <= 1 {
            return Err(ChannelError::Checkpoint);
        }
        let position = usize::try_from(revision - 1).map_err(|_| ChannelError::Limit)?;
        let chosen = self.entries.get(position).ok_or(ChannelError::Checkpoint)?;
        if chosen.checkpoint()? == update.checkpoint()? {
            return Err(ChannelError::Checkpoint);
        }
        let mut parent = Self::replay(pinned, &self.entries[..position], None)?;
        parent.apply(update)
    }

    /// Verify the independently pinned channel ID and any locally accepted
    /// checkpoint. First contact still needs an independently trusted head.
    pub fn verify(
        &self,
        pinned: ChannelId,
        minimum: Option<Checkpoint>,
    ) -> Result<VerifiedHead, ChannelError> {
        let state = Self::replay(pinned, &self.entries, minimum)?;
        if let Some(competing) = &self.competing {
            self.authenticate_sibling(pinned, competing)?;
            return Err(ChannelError::Fork);
        }
        Ok(state)
    }

    pub fn propose(
        &self,
        pinned: ChannelId,
        signer: Signer,
        key: &HybridSecret,
        change: Change,
        successor: Option<&HybridSecret>,
    ) -> Result<ManifestUpdate, ChannelError> {
        let mut state = self.verify(pinned, None)?;
        let checkpoint = state.checkpoint;
        let update = ManifestUpdate::signed(
            ManifestBody {
                version: VERSION,
                channel: pinned,
                revision: checkpoint
                    .revision
                    .checked_add(1)
                    .ok_or(ChannelError::Limit)?,
                parent: checkpoint.head,
                signer,
                change,
            },
            key,
            successor,
        )?;
        state.apply(&update)?;
        Ok(update)
    }

    pub fn observe(
        &mut self,
        pinned: ChannelId,
        update: ManifestUpdate,
    ) -> Result<Observed, ChannelError> {
        let mut state = self.verify(pinned, None)?;
        let incoming = update.checkpoint()?;
        if incoming.revision <= state.checkpoint.revision {
            let position = incoming
                .revision
                .checked_sub(1)
                .and_then(|revision| usize::try_from(revision).ok())
                .ok_or(ChannelError::Checkpoint)?;
            let chosen = self.entries.get(position).ok_or(ChannelError::Checkpoint)?;
            if incoming == chosen.checkpoint()? {
                return Ok(Observed::Known);
            }
            self.authenticate_sibling(pinned, &update)?;
            self.competing = Some(update);
            return Ok(Observed::Conflict);
        }
        state.apply(&update)?;
        self.entries.push(update);
        Ok(Observed::Accepted)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PostAction {
    Publish,
    Edit { target: PostId, previous: PostId },
    Delete { target: PostId },
}

impl PostAction {
    fn permitted(self, rights: Rights) -> bool {
        match self {
            Self::Publish => rights.publish,
            Self::Edit { .. } => rights.edit,
            Self::Delete { .. } => rights.delete,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PublicationBody {
    version: u8,
    checkpoint: Checkpoint,
    epoch: EpochCommitment,
    signer: Signer,
    nonce: Digest,
    action: PostAction,
    ciphertext_hash: Digest,
}

impl PublicationBody {
    fn validate(&self, ciphertext: &[u8]) -> Result<(), ChannelError> {
        if ciphertext.len() > MAX_CIPHERTEXT_BYTES {
            return Err(ChannelError::Limit);
        }
        if self.version != VERSION || self.nonce == [0; 32] {
            return Err(ChannelError::Format);
        }
        if matches!(self.action, PostAction::Delete { .. }) != ciphertext.is_empty() {
            return Err(ChannelError::Format);
        }
        if self.ciphertext_hash != digest(ciphertext) {
            return Err(ChannelError::Authentication);
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SignedPublication {
    body: PublicationBody,
    signature: HybridSignature,
}

impl SignedPublication {
    fn signed(body: PublicationBody, key: &HybridSecret) -> Result<Self, ChannelError> {
        let signature = key.sign(&statement(b"channel-publication", &body)?)?;
        Ok(Self { body, signature })
    }
}

pub struct VerifiedPublication {
    checkpoint: Checkpoint,
    id: PostId,
    action: PostAction,
}

impl VerifiedPublication {
    pub fn id(&self) -> PostId {
        self.id
    }

    pub fn action(&self) -> PostAction {
        self.action
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub enum PostStatus {
    Visible(PostId),
    Deleted,
}

/// This projection holds only signed operation references and tombstones.
/// The caller commits it with ciphertext and the verified manifest checkpoint.
pub struct Posts {
    checkpoint: Checkpoint,
    conflicted: bool,
    entries: BTreeMap<PostId, PostStatus>,
    seen: BTreeSet<PostId>,
}

#[derive(Serialize)]
struct PostsSnapshotRef<'a> {
    version: u8,
    checkpoint: Checkpoint,
    conflicted: bool,
    entries: Vec<(&'a PostId, &'a PostStatus)>,
    seen: &'a BTreeSet<PostId>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PostsSnapshot {
    version: u8,
    checkpoint: Checkpoint,
    conflicted: bool,
    entries: Vec<(PostId, PostStatus)>,
    seen: BTreeSet<PostId>,
}

impl Posts {
    pub fn new(head: &VerifiedHead) -> Self {
        Self {
            checkpoint: head.checkpoint,
            conflicted: false,
            entries: BTreeMap::new(),
            seen: BTreeSet::new(),
        }
    }

    pub fn status(&self, target: PostId) -> Option<PostStatus> {
        self.entries.get(&target).copied()
    }

    pub fn advance_head(&mut self, manifest: &Manifest) -> Result<VerifiedHead, ChannelError> {
        if self.conflicted {
            return Err(ChannelError::Fork);
        }
        let next = match manifest.verify(self.checkpoint.channel, Some(self.checkpoint)) {
            Err(ChannelError::Fork) => {
                self.conflicted = true;
                return Err(ChannelError::Fork);
            }
            other => other?,
        };
        self.checkpoint = next.checkpoint;
        Ok(next)
    }

    pub fn apply(
        &mut self,
        head: &VerifiedHead,
        publication: VerifiedPublication,
    ) -> Result<Observed, ChannelError> {
        if self.conflicted {
            return Err(ChannelError::Fork);
        }
        if publication.checkpoint != head.checkpoint || head.checkpoint != self.checkpoint {
            return Err(ChannelError::Checkpoint);
        }
        let id = publication.id;
        if self.seen.contains(&id) {
            return Ok(Observed::Known);
        }
        match publication.action {
            PostAction::Publish => {
                self.entries.entry(id).or_insert(PostStatus::Visible(id));
            }
            PostAction::Edit { target, previous } => match self.status(target) {
                Some(PostStatus::Visible(current)) if current == previous => {
                    self.entries.insert(target, PostStatus::Visible(id));
                }
                Some(PostStatus::Deleted) => {}
                _ => return Err(ChannelError::PostRevision),
            },
            PostAction::Delete { target } => {
                self.entries.insert(target, PostStatus::Deleted);
            }
        }
        self.seen.insert(id);
        Ok(Observed::Accepted)
    }

    /// Trusted local storage only. Save this with the verified manifest and
    /// ciphertext, never as an authority claim supplied by a relay.
    pub fn snapshot(&self) -> Result<Vec<u8>, ChannelError> {
        serde_json::to_vec(&PostsSnapshotRef {
            version: VERSION,
            checkpoint: self.checkpoint,
            conflicted: self.conflicted,
            entries: self.entries.iter().collect(),
            seen: &self.seen,
        })
        .map_err(|_| ChannelError::Format)
    }

    pub fn restore(bytes: &[u8], pinned: Checkpoint) -> Result<Self, ChannelError> {
        let snapshot: PostsSnapshot =
            serde_json::from_slice(bytes).map_err(|_| ChannelError::Format)?;
        if snapshot.version != VERSION {
            return Err(ChannelError::Format);
        }
        if snapshot.checkpoint != pinned {
            return Err(ChannelError::Checkpoint);
        }
        let count = snapshot.entries.len();
        let entries: BTreeMap<_, _> = snapshot.entries.into_iter().collect();
        if count != entries.len() {
            return Err(ChannelError::Format);
        }
        Ok(Self {
            checkpoint: pinned,
            conflicted: snapshot.conflicted,
            entries,
            seen: snapshot.seen,
        })
    }
}

#[cfg(test)]
mod tests {
    use chacha20poly1305::{KeyInit, XChaCha20Poly1305, aead::Aead};

    use super::*;

    const PUBLISH: Rights = Rights {
        publish: true,
        edit: false,
        delete: false,
        manage: false,
    };
    const MANAGE: Rights = Rights {
        publish: true,
        edit: false,
        delete: false,
        manage: true,
    };

    fn create(owner: &HybridSecret) -> (ChannelId, Manifest, Digest) {
        let nonce = [11; 32];
        let key = [12; 32];
        let channel = ChannelId::from_genesis(owner.public_key(), nonce).unwrap();
        let (_, manifest) =
            Manifest::new(owner, nonce, EpochCommitment::for_key(channel, &key)).unwrap();
        (channel, manifest, key)
    }

    fn grant(
        manifest: &mut Manifest,
        channel: ChannelId,
        owner: &HybridSecret,
        admin: &HybridSecret,
        rights: Rights,
    ) -> Signer {
        let update = manifest
            .propose(
                channel,
                Signer::Owner,
                owner,
                Change::Grant {
                    key: admin.public_key().clone(),
                    rights,
                },
                None,
            )
            .unwrap();
        assert_eq!(manifest.observe(channel, update), Ok(Observed::Accepted));
        Signer::Admin(AdminId::for_key(channel, admin.public_key()).unwrap())
    }

    #[test]
    fn revocation_rejects_backdated_publications_and_rotates_the_content_key_boundary() {
        let owner = HybridSecret::generate().unwrap();
        let writer = HybridSecret::generate().unwrap();
        let (channel, mut manifest, old_key) = create(&owner);
        let writer_signer = grant(&mut manifest, channel, &owner, &writer, PUBLISH);
        let Signer::Admin(admin) = writer_signer else {
            panic!("expected an administrator")
        };
        let old_head = manifest.verify(channel, None).unwrap();
        let old_bytes = serde_json::to_vec(&manifest).unwrap();
        let first = old_head
            .sign_publication(
                writer_signer,
                &writer,
                [1; 32],
                PostAction::Publish,
                b"encrypted original",
            )
            .unwrap();
        let accepted = old_head
            .authenticate_publication(&first, b"encrypted original")
            .unwrap();
        let first_id = accepted.id();
        let mut posts = Posts::new(&old_head);
        posts.apply(&old_head, accepted).unwrap();
        assert_eq!(posts.status(first_id), Some(PostStatus::Visible(first_id)));
        assert!(matches!(
            old_head.sign_publication(
                writer_signer,
                &writer,
                [2; 32],
                PostAction::Delete { target: first_id },
                b""
            ),
            Err(ChannelError::Authority)
        ));

        assert!(matches!(
            manifest.propose(
                channel,
                Signer::Owner,
                &owner,
                Change::Revoke {
                    admin,
                    next_epoch: EpochCommitment::for_key(channel, &old_key),
                },
                None
            ),
            Err(ChannelError::Checkpoint)
        ));
        let new_key = [13; 32];
        let revoke = manifest
            .propose(
                channel,
                Signer::Owner,
                &owner,
                Change::Revoke {
                    admin,
                    next_epoch: EpochCommitment::for_key(channel, &new_key),
                },
                None,
            )
            .unwrap();
        manifest.observe(channel, revoke).unwrap();
        let head = posts.advance_head(&manifest).unwrap();
        assert!(head.matches_content_key(&new_key));
        assert!(!head.matches_content_key(&old_key));
        assert!(matches!(
            head.authenticate_publication(&first, b"encrypted original"),
            Err(ChannelError::Checkpoint)
        ));

        // A correctly signed old-epoch attempt remains stale even when it
        // has a new nonce. A stale verifier cannot bypass the persisted floor.
        let backdated = old_head
            .sign_publication(
                writer_signer,
                &writer,
                [3; 32],
                PostAction::Publish,
                b"late",
            )
            .unwrap();
        let old_authorized = old_head
            .authenticate_publication(&backdated, b"late")
            .unwrap();
        assert_eq!(
            posts.apply(&old_head, old_authorized),
            Err(ChannelError::Checkpoint)
        );
        assert!(matches!(
            head.authenticate_publication(&backdated, b"late"),
            Err(ChannelError::Checkpoint)
        ));
        let rolled_back: Manifest = serde_json::from_slice(&old_bytes).unwrap();
        assert!(matches!(
            posts.advance_head(&rolled_back),
            Err(ChannelError::Checkpoint)
        ));

        let revoked = SignedPublication::signed(
            PublicationBody {
                version: VERSION,
                checkpoint: head.checkpoint(),
                epoch: head.epoch(),
                signer: writer_signer,
                nonce: [4; 32],
                action: PostAction::Publish,
                ciphertext_hash: digest(b"new epoch attempt"),
            },
            &writer,
        )
        .unwrap();
        assert!(matches!(
            head.authenticate_publication(&revoked, b"new epoch attempt"),
            Err(ChannelError::Authority)
        ));
        assert!(matches!(
            manifest.propose(
                channel,
                Signer::Owner,
                &owner,
                Change::Grant {
                    key: writer.public_key().clone(),
                    rights: PUBLISH
                },
                None
            ),
            Err(ChannelError::Authority)
        ));

        // Synthetic key isolation only. Real one-to-one envelopes are a
        // different layer, and the authority code never receives reader IDs.
        let nonce = super::super::random::<24>().unwrap();
        let encrypted = XChaCha20Poly1305::new((&new_key).into())
            .encrypt((&nonce).into(), b"future content".as_slice())
            .unwrap();
        assert!(
            XChaCha20Poly1305::new((&old_key).into())
                .decrypt((&nonce).into(), &encrypted[..])
                .is_err()
        );
        let post = head
            .sign_publication(
                Signer::Owner,
                &owner,
                [5; 32],
                PostAction::Publish,
                &encrypted,
            )
            .unwrap();
        assert!(head.authenticate_publication(&post, &encrypted).is_ok());
        assert!(matches!(
            head.authenticate_publication(&post, b"different encrypted bytes"),
            Err(ChannelError::Authentication)
        ));
    }

    #[test]
    fn rights_delegation_owner_succession_and_authenticated_forks_fail_closed() {
        let owner = HybridSecret::generate().unwrap();
        let manager = HybridSecret::generate().unwrap();
        let writer = HybridSecret::generate().unwrap();
        let successor = HybridSecret::generate().unwrap();
        let stranger = HybridSecret::generate().unwrap();
        let (channel, mut manifest, _) = create(&owner);
        let manager_signer = grant(&mut manifest, channel, &owner, &manager, MANAGE);
        assert!(matches!(
            manifest.propose(
                channel,
                manager_signer,
                &manager,
                Change::Grant {
                    key: writer.public_key().clone(),
                    rights: Rights::OWNER,
                },
                None
            ),
            Err(ChannelError::Authority)
        ));
        let approved = manifest
            .propose(
                channel,
                manager_signer,
                &manager,
                Change::Grant {
                    key: writer.public_key().clone(),
                    rights: PUBLISH,
                },
                None,
            )
            .unwrap();
        let sibling = manifest
            .propose(
                channel,
                Signer::Owner,
                &owner,
                Change::Grant {
                    key: stranger.public_key().clone(),
                    rights: PUBLISH,
                },
                None,
            )
            .unwrap();
        manifest.observe(channel, approved).unwrap();
        let before_transfer = manifest.verify(channel, None).unwrap().checkpoint();
        let transfer = Change::TransferOwner {
            next_owner: successor.public_key().clone(),
            next_epoch: EpochCommitment::for_key(channel, &[14; 32]),
        };
        assert!(matches!(
            manifest.propose(
                channel,
                Signer::Owner,
                &owner,
                transfer.clone(),
                Some(&stranger)
            ),
            Err(ChannelError::Authentication)
        ));
        let update = manifest
            .propose(channel, Signer::Owner, &owner, transfer, Some(&successor))
            .unwrap();
        manifest.observe(channel, update).unwrap();
        let head = manifest.verify(channel, Some(before_transfer)).unwrap();
        let mut posts = Posts::new(&head);
        let pending = head
            .sign_publication(
                Signer::Owner,
                &successor,
                [16; 32],
                PostAction::Publish,
                b"waiting publication",
            )
            .unwrap();
        assert_eq!(head.checkpoint().channel, channel);
        assert!(
            head.sign_publication(
                Signer::Owner,
                &successor,
                [15; 32],
                PostAction::Publish,
                b"new owner"
            )
            .is_ok()
        );
        assert!(matches!(
            head.sign_publication(
                Signer::Owner,
                &owner,
                [15; 32],
                PostAction::Publish,
                b"former owner"
            ),
            Err(ChannelError::Authority)
        ));
        assert_eq!(manifest.observe(channel, sibling), Ok(Observed::Conflict));
        assert!(matches!(
            posts.advance_head(&manifest),
            Err(ChannelError::Fork)
        ));
        let snapshot = posts.snapshot().unwrap();
        let mut posts = Posts::restore(&snapshot, head.checkpoint()).unwrap();
        let verified = head
            .authenticate_publication(&pending, b"waiting publication")
            .unwrap();
        assert_eq!(posts.apply(&head, verified), Err(ChannelError::Fork));
        assert!(matches!(
            manifest.verify(channel, None),
            Err(ChannelError::Fork)
        ));
        let serialized = serde_json::to_vec(&manifest).unwrap();
        let persisted: Manifest = serde_json::from_slice(&serialized).unwrap();
        assert!(matches!(
            persisted.verify(channel, Some(before_transfer)),
            Err(ChannelError::Fork)
        ));
    }

    #[test]
    fn edited_and_deleted_posts_use_explicit_revision_and_persist_final_tombstones() {
        let owner = HybridSecret::generate().unwrap();
        let (channel, manifest, _) = create(&owner);
        let head = manifest.verify(channel, None).unwrap();
        let publication = head
            .sign_publication(
                Signer::Owner,
                &owner,
                [1; 32],
                PostAction::Publish,
                b"first",
            )
            .unwrap();
        let original = head
            .authenticate_publication(&publication, b"first")
            .unwrap();
        let id = original.id();
        let edit = head
            .sign_publication(
                Signer::Owner,
                &owner,
                [2; 32],
                PostAction::Edit {
                    target: id,
                    previous: id,
                },
                b"edit",
            )
            .unwrap();
        let obsolete = head
            .sign_publication(
                Signer::Owner,
                &owner,
                [3; 32],
                PostAction::Edit {
                    target: id,
                    previous: id,
                },
                b"other edit",
            )
            .unwrap();
        let delete = head
            .sign_publication(
                Signer::Owner,
                &owner,
                [4; 32],
                PostAction::Delete { target: id },
                b"",
            )
            .unwrap();
        let mut posts = Posts::new(&head);
        posts.apply(&head, original).unwrap();
        posts
            .apply(
                &head,
                head.authenticate_publication(&edit, b"edit").unwrap(),
            )
            .unwrap();
        assert_eq!(
            posts.apply(
                &head,
                head.authenticate_publication(&obsolete, b"other edit")
                    .unwrap()
            ),
            Err(ChannelError::PostRevision)
        );

        let mut reordered = Posts::new(&head);
        reordered
            .apply(&head, head.authenticate_publication(&delete, b"").unwrap())
            .unwrap();
        let snapshot = reordered.snapshot().unwrap();
        let mut reopened = Posts::restore(&snapshot, head.checkpoint()).unwrap();
        reopened
            .apply(
                &head,
                head.authenticate_publication(&publication, b"first")
                    .unwrap(),
            )
            .unwrap();
        reopened
            .apply(
                &head,
                head.authenticate_publication(&edit, b"edit").unwrap(),
            )
            .unwrap();
        assert_eq!(reopened.status(id), Some(PostStatus::Deleted));
        assert_eq!(
            reopened.apply(&head, head.authenticate_publication(&delete, b"").unwrap()),
            Ok(Observed::Known)
        );
    }
}
