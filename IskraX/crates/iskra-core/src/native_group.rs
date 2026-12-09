//! Native group membership with a fixed, MLS-bound owner and checked commits.
//! Durability and branch selection are supplied by the calling store.

use std::collections::{BTreeMap, BTreeSet};

use tls_codec::Serialize as _;

use super::*;
use crate::accounts::{Digest, digest, random, registry::Checkpoint};

#[path = "native_welcome_wire.rs"]
mod welcome_wire;

const VERSION: u8 = 1;
const MAX_MEMBERS: usize = 16;
const GROUP_DOMAIN: &[u8] = b"Iskra X native group owner v1\0";
const DIRECT_DOMAIN: &[u8] = b"Iskra X native direct group v1\0";
type Result<T> = std::result::Result<T, NativeMlsError>;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GroupAnchor {
    pub room: ConversationId,
    pub owner: Digest,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MemberIdentity {
    pub account: Digest,
    pub device: Digest,
}

#[derive(Clone, Copy)]
pub struct TrustedLeaf<'a> {
    pub leaf: &'a AuthorizedLeaf,
    pub checkpoint: Checkpoint,
    pub ledger: &'a Ledger,
}

impl TrustedLeaf<'_> {
    pub fn identity(&self) -> MemberIdentity {
        MemberIdentity {
            account: self.leaf.account(),
            device: self.leaf.device(),
        }
    }

    fn validate(&self, floors: impl IntoIterator<Item = Checkpoint>) -> Result<()> {
        let state = self
            .ledger
            .extends(self.leaf.checkpoint())
            .map_err(|_| NativeMlsError::Authority)?;
        if state.checkpoint != self.checkpoint || !state.devices.contains_key(&self.leaf.device()) {
            return Err(NativeMlsError::Authority);
        }
        for floor in floors {
            if floor != self.leaf.checkpoint() {
                self.ledger
                    .extends(floor)
                    .map_err(|_| NativeMlsError::Authority)?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub enum GroupAction<'a> {
    Add {
        leaf: TrustedLeaf<'a>,
        package: &'a [u8],
    },
    Update,
    Remove {
        member: MemberIdentity,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TransitionIntent {
    Add {
        member: MemberIdentity,
        package_digest: Digest,
    },
    Update,
    Remove {
        member: MemberIdentity,
    },
}

impl GroupAction<'_> {
    fn intent(&self) -> TransitionIntent {
        match self {
            Self::Add { leaf, package } => TransitionIntent::Add {
                member: leaf.identity(),
                package_digest: digest(package),
            },
            Self::Update => TransitionIntent::Update,
            Self::Remove { member } => TransitionIntent::Remove { member: *member },
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SignedControl {
    pub bytes: Vec<u8>,
    pub authorization: ControlAuthorization,
}

pub struct Invitation<'a> {
    pub welcome: &'a WelcomeEnvelope,
    pub roster: &'a [TrustedLeaf<'a>],
}

/// Routing metadata inside recipient-encrypted mail. Its authorship follows
/// from applying the checked MLS Commit and independent Device proof.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CommitEnvelope {
    version: u8,
    pub anchor: GroupAnchor,
    pub sender: MemberIdentity,
    pub epoch: u64,
    pub intent: TransitionIntent,
    control: SignedControl,
}

impl CommitEnvelope {
    pub fn routed_control(
        &self,
        sender: TrustedLeaf<'_>,
        action: GroupAction<'_>,
    ) -> Result<&SignedControl> {
        if self.version != VERSION
            || self.sender != sender.identity()
            || self.intent != action.intent()
            || advertised_commit_epoch(self.anchor, &self.control.bytes)? != self.epoch
        {
            return Err(NativeMlsError::Policy);
        }
        Ok(&self.control)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WelcomeEnvelope {
    version: u8,
    pub anchor: GroupAnchor,
    pub sender: MemberIdentity,
    pub target: MemberIdentity,
    pub epoch: u64,
    control: SignedControl,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ApplicationEnvelope {
    version: u8,
    pub anchor: GroupAnchor,
    pub sender: MemberIdentity,
    pub epoch: u64,
    ciphertext: Vec<u8>,
}

impl ApplicationEnvelope {
    pub fn ciphertext(&self) -> &[u8] {
        &self.ciphertext
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OutboundTransition {
    pub source_epoch: u64,
    pub commit: SignedControl,
    pub welcome: Option<SignedControl>,
    intent: TransitionIntent,
    anchor: GroupAnchor,
    sender: MemberIdentity,
}

impl OutboundTransition {
    pub fn id(&self) -> Digest {
        digest(&self.commit.bytes)
    }

    pub fn commit_envelope(&self) -> CommitEnvelope {
        CommitEnvelope {
            version: VERSION,
            anchor: self.anchor,
            sender: self.sender,
            epoch: self.source_epoch,
            intent: self.intent,
            control: self.commit.clone(),
        }
    }

    pub fn welcome_envelope(&self) -> Option<WelcomeEnvelope> {
        let TransitionIntent::Add { member, .. } = self.intent else {
            return None;
        };
        Some(WelcomeEnvelope {
            version: VERSION,
            anchor: self.anchor,
            sender: self.sender,
            target: member,
            epoch: self.source_epoch.checked_add(1)?,
            control: self.welcome.as_ref()?.clone(),
        })
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct MemberStamp {
    identity: MemberIdentity,
    signer: Digest,
    floor: Checkpoint,
}

impl MemberStamp {
    fn new(authority: TrustedLeaf<'_>, signer: &[u8]) -> Self {
        Self {
            identity: authority.identity(),
            signer: digest(signer),
            floor: authority.checkpoint,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Removal {
    pub anchor: GroupAnchor,
    pub local: MemberIdentity,
    pub epoch: u64,
    local_signer: Digest,
    local_floor: Checkpoint,
    owner_floor: Checkpoint,
}

pub enum AppliedCommit {
    Active(Box<NativeGroup>),
    Removed(Box<Removal>),
}

pub struct NativeGroup {
    mls: NativeMls,
    owner: Digest,
    local: Digest,
    members: BTreeMap<Digest, MemberStamp>,
    retired_signers: BTreeSet<Digest>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    version: u8,
    owner: Digest,
    local: Digest,
    members: Vec<MemberStamp>,
    #[serde(default)]
    retired_signers: BTreeSet<Digest>,
    mls: Vec<u8>,
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        self.mls.zeroize();
    }
}

fn group_id(owner: Digest, salt: Digest) -> GroupId {
    let mut committed = GROUP_DOMAIN.to_vec();
    committed.extend_from_slice(&salt);
    committed.extend_from_slice(&owner);
    let commitment = digest(&committed);
    GroupId::from_slice(&[salt, commitment].concat())
}

fn direct_group_id(owner: Digest, peer: Digest, salt: Digest) -> GroupId {
    let mut committed = DIRECT_DOMAIN.to_vec();
    committed.extend_from_slice(&salt);
    committed.extend_from_slice(&owner);
    committed.extend_from_slice(&peer);
    let commitment = digest(&committed);
    GroupId::from_slice(&[salt, peer, commitment].concat())
}

fn check_owner(id: &GroupId, owner: Digest) -> Result<Option<Digest>> {
    let bytes = id.as_slice();
    let salt = bytes
        .get(..32)
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or(NativeMlsError::Policy)?;
    if bytes.len() == 64 && group_id(owner, salt) == *id {
        return Ok(None);
    }
    if let Some(peer) = direct_peer(id)
        && peer != [0; 32]
        && peer != owner
        && direct_group_id(owner, peer, salt) == *id
    {
        return Ok(Some(peer));
    }
    Err(NativeMlsError::Policy)
}

fn direct_peer(id: &GroupId) -> Option<Digest> {
    let bytes = id.as_slice();
    if bytes.len() != 96 {
        return None;
    }
    bytes[32..64].try_into().ok()
}

fn control_context(anchor: GroupAnchor, epoch: u64, kind: ControlKind) -> ControlContext {
    ControlContext {
        group: anchor.room.0,
        epoch,
        kind,
    }
}

fn sign_control(
    authority: TrustedLeaf<'_>,
    key: &HybridSecret,
    context: ControlContext,
    bytes: Vec<u8>,
) -> Result<SignedControl> {
    if bytes.len() > MAX_MLS_MESSAGE {
        return Err(NativeMlsError::Frame);
    }
    let authorization = authority
        .leaf
        .authorize_control(authority.checkpoint, authority.ledger, key, context, &bytes)
        .map_err(|_| NativeMlsError::Authority)?;
    Ok(SignedControl {
        bytes,
        authorization,
    })
}

impl NativeGroup {
    pub fn create(prepared: PreparedLeaf, local: TrustedLeaf<'_>) -> Result<Self> {
        Self::create_with_scope(prepared, local, None)
    }

    /// Pin the second Account Root in the authenticated MLS group ID. Both
    /// accounts can have multiple verified devices. No third account can join.
    pub fn create_direct(
        prepared: PreparedLeaf,
        local: TrustedLeaf<'_>,
        peer: Digest,
    ) -> Result<Self> {
        if peer == [0; 32] || peer == local.identity().account {
            return Err(NativeMlsError::Policy);
        }
        Self::create_with_scope(prepared, local, Some(peer))
    }

    fn create_with_scope(
        prepared: PreparedLeaf,
        local: TrustedLeaf<'_>,
        peer: Option<Digest>,
    ) -> Result<Self> {
        local.validate([])?;
        let provider = OpenMlsRustCrypto::default();
        let wire = prepared.key_package().map_err(|_| NativeMlsError::State)?;
        let package = native_key_package(&provider, &wire, local.leaf)?;
        let (_, signer) = prepared.into_mls();
        let config = MlsGroupCreateConfig::builder()
            .ciphersuite(Profile::Native.suite())
            .use_ratchet_tree_extension(true)
            .build();
        let owner = local.leaf.account();
        let salt = random().map_err(|_| NativeMlsError::Mls)?;
        let id = match peer {
            Some(peer) => direct_group_id(owner, peer, salt),
            None => group_id(owner, salt),
        };
        let group = MlsGroup::new_with_group_id(
            &provider,
            &signer,
            &config,
            id,
            CredentialWithKey {
                credential: package.leaf_node().credential().clone(),
                signature_key: signer.to_public_vec().into(),
            },
        )
        .map_err(|_| NativeMlsError::Mls)?;
        let stamp = MemberStamp::new(local, &signer.to_public_vec());
        let out = Self {
            mls: NativeMls {
                provider,
                signer,
                group,
            },
            owner,
            local: stamp.identity.device,
            members: [(stamp.identity.device, stamp)].into(),
            retired_signers: BTreeSet::new(),
        };
        out.validate_snapshot()?;
        Ok(out)
    }

    pub fn join(
        prepared: PreparedLeaf,
        local: TrustedLeaf<'_>,
        invitation: Invitation<'_>,
    ) -> Result<Self> {
        Self::join_inner(prepared, local, invitation, None)
    }

    pub fn rejoin(
        removed: Removal,
        prepared: PreparedLeaf,
        local: TrustedLeaf<'_>,
        invitation: Invitation<'_>,
    ) -> Result<Self> {
        if removed.anchor != invitation.welcome.anchor
            || removed.local.account != local.leaf.account()
        {
            return Err(NativeMlsError::Policy);
        }
        local.validate([removed.local_floor])?;
        Self::join_inner(prepared, local, invitation, Some(removed))
    }

    fn join_inner(
        prepared: PreparedLeaf,
        local: TrustedLeaf<'_>,
        invitation: Invitation<'_>,
        removed: Option<Removal>,
    ) -> Result<Self> {
        local.validate([])?;
        let envelope = invitation.welcome;
        if envelope.version != VERSION || envelope.target != local.identity() {
            return Err(NativeMlsError::Policy);
        }
        if envelope.control.bytes.len() > MAX_MLS_MESSAGE || invitation.roster.len() > MAX_MEMBERS {
            return Err(NativeMlsError::Frame);
        }
        let provider = OpenMlsRustCrypto::default();
        let bytes = prepared.key_package().map_err(|_| NativeMlsError::State)?;
        native_key_package(&provider, &bytes, local.leaf)?;
        let (package, signer) = prepared.into_mls();
        let reference = package
            .key_package()
            .hash_ref(provider.crypto())
            .map_err(|_| NativeMlsError::Mls)?;
        provider
            .storage()
            .write_key_package(&reference, &package)
            .map_err(|_| NativeMlsError::State)?;
        let MlsMessageBodyIn::Welcome(welcome) =
            MlsMessageIn::tls_deserialize_exact(&envelope.control.bytes)
                .map_err(|_| NativeMlsError::Frame)?
                .extract()
        else {
            return Err(NativeMlsError::Frame);
        };
        if welcome.ciphersuite() != Profile::Native.suite() {
            return Err(NativeMlsError::Policy);
        }
        let staged = StagedWelcome::new_from_welcome(
            &provider,
            &MlsGroupJoinConfig::default(),
            welcome,
            None,
        )
        .map_err(|_| NativeMlsError::Mls)?;
        let context = staged.group_context();
        let anchor = envelope.anchor;
        if ConversationId::from_mls_group(Profile::Native, context.group_id().as_slice())
            != anchor.room
        {
            return Err(NativeMlsError::Policy);
        }
        check_owner(context.group_id(), anchor.owner)?;
        let epoch = context.epoch().as_u64();
        if epoch == 0
            || epoch != envelope.epoch
            || removed.is_some_and(|prior| epoch <= prior.epoch)
        {
            return Err(NativeMlsError::Policy);
        }
        let mut authorities = BTreeMap::new();
        for authority in invitation.roster {
            authority.validate([])?;
            if authorities
                .insert(authority.leaf.device(), *authority)
                .is_some()
            {
                return Err(NativeMlsError::Authority);
            }
        }
        if authorities.len() != staged.members().count() || authorities.len() < 2 {
            return Err(NativeMlsError::Authority);
        }
        let mut roster = BTreeMap::new();
        for member in staged.members() {
            let device: Digest = member
                .credential
                .serialized_content()
                .try_into()
                .map_err(|_| NativeMlsError::Authority)?;
            let authority = authorities.get(&device).ok_or(NativeMlsError::Authority)?;
            if !check_member(&member, authority.leaf) {
                return Err(NativeMlsError::Authority);
            }
            roster.insert(device, MemberStamp::new(*authority, &member.signature_key));
        }
        let inviter = staged
            .welcome_sender()
            .map_err(|_| NativeMlsError::Authority)?;
        let inviter_id: Digest = inviter
            .credential()
            .serialized_content()
            .try_into()
            .map_err(|_| NativeMlsError::Authority)?;
        let authority = authorities
            .get(&inviter_id)
            .ok_or(NativeMlsError::Authority)?;
        if authority.leaf.account() != anchor.owner
            || authority.identity() != envelope.sender
            || staged.own_leaf_index() == staged.welcome_sender_index()
        {
            return Err(NativeMlsError::Authority);
        }
        if let Some(prior) = removed {
            authority.validate([prior.owner_floor])?;
        }
        authority
            .leaf
            .verify_control(
                &envelope.control.authorization,
                authority.checkpoint,
                authority.ledger,
                control_context(anchor, epoch, ControlKind::Welcome),
                &envelope.control.bytes,
                inviter.signature_key().as_slice(),
            )
            .map_err(|_| NativeMlsError::Authority)?;
        let own = roster
            .get(&local.leaf.device())
            .ok_or(NativeMlsError::Authority)?;
        if own.identity != local.identity() || own.floor != local.checkpoint {
            return Err(NativeMlsError::Authority);
        }
        let group = staged
            .into_group(&provider)
            .map_err(|_| NativeMlsError::Mls)?;
        let mut retired_signers = BTreeSet::new();
        if let Some(prior) = removed {
            if digest(&signer.to_public_vec()) == prior.local_signer {
                return Err(NativeMlsError::Authority);
            }
            retired_signers.insert(prior.local_signer);
        }
        let out = Self {
            mls: NativeMls {
                provider,
                signer,
                group,
            },
            owner: anchor.owner,
            local: local.leaf.device(),
            members: roster,
            retired_signers,
        };
        out.validate_snapshot()?;
        Ok(out)
    }

    pub fn anchor(&self) -> GroupAnchor {
        GroupAnchor {
            room: self.mls.conversation(),
            owner: self.owner,
        }
    }

    pub fn epoch(&self) -> u64 {
        self.mls.group.epoch().as_u64()
    }

    /// Capture the source binding before the store discards this epoch. The
    /// store supplies the two digests it authenticated at this exact state.
    pub fn fork_evidence(
        &self,
        contenders: [Digest; 2],
    ) -> Result<crate::accounts::native_fork::ForkEvidence> {
        let owner = self
            .members
            .values()
            .find(|member| member.identity.account == self.owner)
            .ok_or(NativeMlsError::State)?;
        crate::accounts::native_fork::ForkEvidence::from_source(
            self.anchor(),
            self.epoch(),
            owner.floor,
            contenders,
        )
    }

    pub fn local(&self) -> MemberIdentity {
        self.members[&self.local].identity
    }

    pub fn members(&self) -> impl Iterator<Item = MemberIdentity> + '_ {
        self.members.values().map(|member| member.identity)
    }

    /// Return the other Account Root as seen by this bound local device.
    pub fn peer_account(&self) -> Option<Digest> {
        self.direct_scope().map(|peer| {
            if self.local().account == self.owner {
                peer
            } else {
                self.owner
            }
        })
    }

    fn direct_scope(&self) -> Option<Digest> {
        direct_peer(self.mls.group.group_id())
    }

    fn validate_snapshot(&self) -> Result<()> {
        let direct_peer = check_owner(self.mls.group.group_id(), self.owner)?;
        if !self.mls.group.is_active()
            || self.members.is_empty()
            || self.members.len() > MAX_MEMBERS
            || self.members.len() != self.mls.group.members().count()
            || !self
                .members
                .values()
                .any(|member| member.identity.account == self.owner)
        {
            return Err(NativeMlsError::State);
        }
        let mut floors = BTreeMap::new();
        for leaf in self.mls.group.members() {
            let device: Digest = leaf
                .credential
                .serialized_content()
                .try_into()
                .map_err(|_| NativeMlsError::State)?;
            let member = self.members.get(&device).ok_or(NativeMlsError::State)?;
            if member.signer != digest(&leaf.signature_key)
                || self.retired_signers.contains(&member.signer)
                || member.identity.account != member.floor.account
                || direct_peer
                    .is_some_and(|peer| ![self.owner, peer].contains(&member.identity.account))
                || member.identity.device != device
                || (leaf.index == self.mls.group.own_leaf_index()) != (device == self.local)
                || (device == self.local && leaf.signature_key != self.mls.signer.to_public_vec())
                || floors
                    .insert(member.identity.account, member.floor)
                    .is_some_and(|other| other != member.floor)
            {
                return Err(NativeMlsError::State);
            }
        }
        Ok(())
    }

    fn member(&self, identity: MemberIdentity) -> Result<Member> {
        let stamp = self
            .members
            .get(&identity.device)
            .ok_or(NativeMlsError::Authority)?;
        if stamp.identity != identity {
            return Err(NativeMlsError::Authority);
        }
        self.mls
            .group
            .members()
            .find(|leaf| leaf.credential.serialized_content() == identity.device)
            .ok_or(NativeMlsError::Authority)
    }

    fn check(&self, authority: TrustedLeaf<'_>, member: &Member) -> Result<()> {
        if !check_member(member, authority.leaf)
            || !self
                .members
                .get(&authority.leaf.device())
                .is_some_and(|stamp| stamp.identity == authority.identity())
        {
            return Err(NativeMlsError::Authority);
        }
        self.check_account(authority)
    }

    fn check_account(&self, authority: TrustedLeaf<'_>) -> Result<()> {
        let floors = self
            .members
            .values()
            .filter(|stamp| stamp.identity.account == authority.leaf.account())
            .map(|stamp| stamp.floor);
        authority.validate(floors)
    }

    fn verify_action(
        &self,
        actor: TrustedLeaf<'_>,
        action: GroupAction<'_>,
    ) -> Result<CheckedAction> {
        if !matches!(action, GroupAction::Update) && actor.leaf.account() != self.owner {
            return Err(NativeMlsError::Authority);
        }
        match action {
            GroupAction::Update => Ok(CheckedAction::Update),
            GroupAction::Add { leaf, package } => {
                if self.members.len() == MAX_MEMBERS
                    || self.members.contains_key(&leaf.leaf.device())
                    || self
                        .direct_scope()
                        .is_some_and(|peer| ![self.owner, peer].contains(&leaf.identity().account))
                {
                    return Err(NativeMlsError::Policy);
                }
                if leaf.leaf.account() == actor.leaf.account()
                    && leaf.checkpoint != actor.checkpoint
                {
                    return Err(NativeMlsError::Authority);
                }
                self.check_account(leaf)?;
                let package = native_key_package(&self.mls.provider, package, leaf.leaf)?;
                let stamp = MemberStamp::new(leaf, package.leaf_node().signature_key().as_slice());
                if self.retired_signers.contains(&stamp.signer) {
                    return Err(NativeMlsError::Authority);
                }
                Ok(CheckedAction::Add {
                    package: Box::new(package),
                    stamp,
                })
            }
            GroupAction::Remove { member } => {
                let target = self.member(member)?;
                if member == actor.identity() {
                    return Err(NativeMlsError::Authority);
                }
                Ok(CheckedAction::Remove {
                    member,
                    index: target.index,
                })
            }
        }
    }
}

enum CheckedAction {
    Add {
        package: Box<KeyPackage>,
        stamp: MemberStamp,
    },
    Update,
    Remove {
        member: MemberIdentity,
        index: LeafNodeIndex,
    },
}

impl CheckedAction {
    fn apply_to_roster(&self, group: &mut NativeGroup) {
        match self {
            Self::Add { stamp, .. } => {
                group.members.insert(stamp.identity.device, *stamp);
            }
            Self::Remove { member, .. } => {
                if let Some(removed) = group.members.remove(&member.device) {
                    group.retired_signers.insert(removed.signer);
                }
            }
            Self::Update => {}
        }
    }

    fn matches_commit(&self, commit: &StagedCommit) -> Result<bool> {
        let count = commit.queued_proposals().count();
        Ok(match self {
            Self::Update => count == 0,
            Self::Add { package, .. } if count == 1 => {
                let expected = package
                    .tls_serialize_detached()
                    .map_err(|_| NativeMlsError::State)?;
                commit.add_proposals().next().is_some_and(|add| {
                    add.add_proposal()
                        .key_package()
                        .tls_serialize_detached()
                        .is_ok_and(|raw| raw == expected)
                })
            }
            Self::Remove { index, .. } if count == 1 => commit
                .remove_proposals()
                .next()
                .is_some_and(|remove| remove.remove_proposal().removed() == *index),
            _ => false,
        })
    }
}

fn protocol(bytes: &[u8], anchor: GroupAnchor, kind: ContentType) -> Result<ProtocolMessage> {
    if bytes.len() > MAX_MLS_MESSAGE {
        return Err(NativeMlsError::Frame);
    }
    let wire = MlsMessageIn::tls_deserialize_exact(bytes)
        .map_err(|_| NativeMlsError::Frame)?
        .try_into_protocol_message()
        .map_err(|_| NativeMlsError::Frame)?;
    if wire.content_type() != kind
        || ConversationId::from_mls_group(Profile::Native, wire.group_id().as_slice())
            != anchor.room
    {
        return Err(NativeMlsError::Policy);
    }
    check_owner(wire.group_id(), anchor.owner)?;
    Ok(wire)
}

/// Inspect the declared epoch for routing. Authentication occurs in `apply`.
pub fn advertised_commit_epoch(anchor: GroupAnchor, bytes: &[u8]) -> Result<u64> {
    Ok(protocol(bytes, anchor, ContentType::Commit)?
        .epoch()
        .as_u64())
}

impl NativeGroup {
    fn advance_authority(&mut self, authority: TrustedLeaf<'_>) {
        for stamp in self.members.values_mut() {
            if stamp.identity.account == authority.leaf.account() {
                stamp.floor = authority.checkpoint;
            }
        }
    }

    fn copy(&self) -> Result<Self> {
        Ok(Self {
            mls: NativeMls::restore(&self.mls.snapshot()?)?,
            owner: self.owner,
            local: self.local,
            members: self.members.clone(),
            retired_signers: self.retired_signers.clone(),
        })
    }

    /// Stage a single local operation. The caller retains the active base
    /// until the exact candidate has been selected and committed durably.
    pub fn prepare(
        &self,
        local: TrustedLeaf<'_>,
        key: &HybridSecret,
        action: GroupAction<'_>,
    ) -> Result<(Self, OutboundTransition)> {
        if self.local() != local.identity() {
            return Err(NativeMlsError::Authority);
        }
        self.check(local, &self.member(local.identity())?)?;
        let checked = self.verify_action(local, action)?;
        let mut next = self.copy()?;
        let state = &mut next.mls;
        let (commit, welcome) = match &checked {
            CheckedAction::Add { package, .. } => {
                let (commit, welcome, _) = state
                    .group
                    .add_members(
                        &state.provider,
                        &state.signer,
                        std::slice::from_ref(package.as_ref()),
                    )
                    .map_err(|_| NativeMlsError::Mls)?;
                (commit, Some(welcome))
            }
            CheckedAction::Update => {
                let result = state
                    .group
                    .self_update(
                        &state.provider,
                        &state.signer,
                        LeafNodeParameters::default(),
                    )
                    .map_err(|_| NativeMlsError::Mls)?;
                (result.into_contents().0, None)
            }
            CheckedAction::Remove { index, .. } => {
                let (commit, _, _) = state
                    .group
                    .remove_members(&state.provider, &state.signer, &[*index])
                    .map_err(|_| NativeMlsError::Mls)?;
                (commit, None)
            }
        };
        let source_epoch = self.epoch();
        let commit = sign_control(
            local,
            key,
            control_context(self.anchor(), source_epoch, ControlKind::Commit),
            commit.to_bytes().map_err(|_| NativeMlsError::Mls)?,
        )?;
        state
            .group
            .merge_pending_commit(&state.provider)
            .map_err(|_| NativeMlsError::Mls)?;
        if source_epoch.checked_add(1) != Some(next.epoch()) {
            return Err(NativeMlsError::State);
        }
        checked.apply_to_roster(&mut next);
        next.advance_authority(local);
        if let GroupAction::Add { leaf, .. } = action {
            next.advance_authority(leaf);
        }
        next.validate_snapshot()?;
        let welcome = welcome
            .map(|wire| {
                sign_control(
                    local,
                    key,
                    control_context(next.anchor(), next.epoch(), ControlKind::Welcome),
                    wire.to_bytes().map_err(|_| NativeMlsError::Mls)?,
                )
            })
            .transpose()?;
        Ok((
            next,
            OutboundTransition {
                source_epoch,
                commit,
                welcome,
                intent: action.intent(),
                anchor: self.anchor(),
                sender: local.identity(),
            },
        ))
    }

    /// Validate the still-current authorization before selecting a candidate
    /// that this device prepared and kept in authenticated local storage.
    pub fn validate_local_candidate(
        &self,
        local: TrustedLeaf<'_>,
        action: GroupAction<'_>,
        packet: &OutboundTransition,
        next: &Self,
    ) -> Result<()> {
        if self.local() != local.identity() || next.local() != self.local() {
            return Err(NativeMlsError::Authority);
        }
        let epoch = self.epoch();
        let anchor = self.anchor();
        if packet.source_epoch != epoch
            || advertised_commit_epoch(anchor, &packet.commit.bytes)? != epoch
            || packet.intent != action.intent()
            || packet.anchor != anchor
            || packet.sender != local.identity()
            || next.anchor() != anchor
            || epoch.checked_add(1) != Some(next.epoch())
        {
            return Err(NativeMlsError::Policy);
        }
        let member = self.member(local.identity())?;
        self.check(local, &member)?;
        if let CheckedAction::Add { stamp, .. } = self.verify_action(local, action)?
            && next
                .members
                .get(&stamp.identity.device)
                .is_none_or(|accepted| {
                    accepted.floor != stamp.floor
                        || accepted.signer != stamp.signer
                        || accepted.identity != stamp.identity
                })
        {
            return Err(NativeMlsError::Authority);
        }
        local
            .leaf
            .verify_control(
                &packet.commit.authorization,
                local.checkpoint,
                local.ledger,
                control_context(anchor, epoch, ControlKind::Commit),
                &packet.commit.bytes,
                &member.signature_key,
            )
            .map_err(|_| NativeMlsError::Authority)
    }

    /// Decrypt and authenticate the actual current-epoch MLS Commit before
    /// comparing the signed action, signer, and exact authorization proof.
    pub fn apply(
        &self,
        actor: TrustedLeaf<'_>,
        action: GroupAction<'_>,
        control: &SignedControl,
    ) -> Result<AppliedCommit> {
        let base = self.epoch();
        let anchor = self.anchor();
        let wire = protocol(&control.bytes, anchor, ContentType::Commit)?;
        if wire.epoch().as_u64() != base || actor.identity() == self.local() {
            return Err(NativeMlsError::Policy);
        }
        let member = self.member(actor.identity())?;
        self.check(actor, &member)?;
        let checked = self.verify_action(actor, action)?;
        let mut next = self.copy()?;
        let processed = next
            .mls
            .group
            .process_message(&next.mls.provider, wire)
            .map_err(|_| NativeMlsError::Mls)?;
        if processed.sender() != &Sender::Member(member.index)
            || processed.credential() != &member.credential
        {
            return Err(NativeMlsError::Authority);
        }
        actor
            .leaf
            .verify_control(
                &control.authorization,
                actor.checkpoint,
                actor.ledger,
                control_context(anchor, base, ControlKind::Commit),
                &control.bytes,
                &member.signature_key,
            )
            .map_err(|_| NativeMlsError::Authority)?;
        let ProcessedMessageContent::StagedCommitMessage(staged) = processed.into_content() else {
            return Err(NativeMlsError::Frame);
        };
        let epoch = staged.group_context().epoch().as_u64();
        if base.checked_add(1) != Some(epoch)
            || !staged
                .update_path_leaf_node()
                .is_some_and(|leaf| check_leaf(leaf, actor.leaf))
            || !checked.matches_commit(&staged)?
        {
            return Err(NativeMlsError::Policy);
        }
        let removed = staged.self_removed();
        next.mls
            .group
            .merge_staged_commit(&next.mls.provider, *staged)
            .map_err(|_| NativeMlsError::Mls)?;
        if removed {
            let CheckedAction::Remove { member, .. } = checked else {
                return Err(NativeMlsError::Policy);
            };
            if self.local() != member || next.mls.group.is_active() {
                return Err(NativeMlsError::State);
            }
            return Ok(AppliedCommit::Removed(Box::new(Removal {
                anchor,
                local: member,
                epoch,
                local_signer: self.members[&self.local].signer,
                local_floor: self.members[&self.local].floor,
                owner_floor: actor.checkpoint,
            })));
        }
        checked.apply_to_roster(&mut next);
        next.advance_authority(actor);
        if let GroupAction::Add { leaf, .. } = action {
            next.advance_authority(leaf);
        }
        next.validate_snapshot()?;
        Ok(AppliedCommit::Active(Box::new(next)))
    }

    pub fn validate_local(&self, local: TrustedLeaf<'_>) -> Result<()> {
        if local.identity() != self.local() {
            return Err(NativeMlsError::Authority);
        }
        self.check(local, &self.member(local.identity())?)
    }

    pub fn encrypt(&mut self, local: TrustedLeaf<'_>, bytes: &[u8]) -> Result<Vec<u8>> {
        if bytes.len() > MAX_MLS_MESSAGE / 2 {
            return Err(NativeMlsError::Frame);
        }
        self.validate_local(local)?;
        let boxed = self
            .mls
            .group
            .create_message(&self.mls.provider, &self.mls.signer, bytes)
            .map_err(|_| NativeMlsError::Mls)?
            .to_bytes()
            .map_err(|_| NativeMlsError::Mls)?;
        self.advance_authority(local);
        Ok(boxed)
    }

    pub fn seal_application(
        &mut self,
        local: TrustedLeaf<'_>,
        bytes: &[u8],
    ) -> Result<ApplicationEnvelope> {
        let ciphertext = self.encrypt(local, bytes)?;
        Ok(ApplicationEnvelope {
            version: VERSION,
            anchor: self.anchor(),
            sender: local.identity(),
            epoch: self.epoch(),
            ciphertext,
        })
    }

    /// Opaque carrier mailbox and separate encryption key for this epoch.
    /// The mailbox is an identifier. Keep the second output secret.
    pub fn application_route(&self) -> Result<(Digest, Zeroizing<Digest>)> {
        let mut context = [0; 41];
        context[0] = VERSION;
        context[1..33].copy_from_slice(&self.anchor().room.0);
        context[33..].copy_from_slice(&self.epoch().to_be_bytes());
        let export = |label| {
            let secret = self
                .mls
                .group
                .export_secret(self.mls.provider.crypto(), label, &context, 32)
                .map_err(|_| NativeMlsError::Mls)?;
            let bytes: Digest = secret
                .as_slice()
                .try_into()
                .map_err(|_| NativeMlsError::State)?;
            Ok(Zeroizing::new(bytes))
        };
        let mailbox = *export("Iskra X group application mailbox v1")?;
        let key = export("Iskra X group application AEAD key v1")?;
        Ok((mailbox, key))
    }

    pub fn open_application(
        &mut self,
        actor: TrustedLeaf<'_>,
        envelope: &ApplicationEnvelope,
    ) -> Result<VerifiedIngress> {
        if envelope.version != VERSION
            || envelope.anchor != self.anchor()
            || envelope.sender != actor.identity()
            || envelope.epoch != self.epoch()
        {
            return Err(NativeMlsError::Policy);
        }
        self.receive(actor, &envelope.ciphertext)
    }

    pub fn receive(&mut self, actor: TrustedLeaf<'_>, bytes: &[u8]) -> Result<VerifiedIngress> {
        let wire = protocol(bytes, self.anchor(), ContentType::Application)?;
        if wire.epoch().as_u64() != self.epoch() || actor.identity() == self.local() {
            return Err(NativeMlsError::Policy);
        }
        let member = self.member(actor.identity())?;
        self.check(actor, &member)?;
        let mut next = self.copy()?;
        let processed = next
            .mls
            .group
            .process_message(&next.mls.provider, wire)
            .map_err(|_| NativeMlsError::Mls)?;
        if processed.sender() != &Sender::Member(member.index)
            || processed.credential() != &member.credential
        {
            return Err(NativeMlsError::Authority);
        }
        let ProcessedMessageContent::ApplicationMessage(payload) = processed.into_content() else {
            return Err(NativeMlsError::Frame);
        };
        next.advance_authority(actor);
        *self = next;
        Ok(VerifiedIngress {
            sender: VerifiedSender::from_mls_member(
                self.anchor().room,
                ActorId(actor.leaf.account()),
            ),
            payload: Zeroizing::new(payload.into_bytes()),
        })
    }

    pub fn snapshot(&self) -> Result<Zeroizing<Vec<u8>>> {
        let snapshot = Snapshot {
            version: VERSION,
            owner: self.owner,
            local: self.local,
            members: self.members.values().copied().collect(),
            retired_signers: self.retired_signers.clone(),
            mls: self.mls.snapshot()?.to_vec(),
        };
        serde_json::to_vec(&snapshot)
            .map(Zeroizing::new)
            .map_err(|_| NativeMlsError::State)
    }

    pub fn restore(bytes: &[u8]) -> Result<Self> {
        let snapshot: Snapshot =
            serde_json::from_slice(bytes).map_err(|_| NativeMlsError::State)?;
        if snapshot.version != VERSION {
            return Err(NativeMlsError::State);
        }
        let mut members = BTreeMap::new();
        for member in &snapshot.members {
            if members.insert(member.identity.device, *member).is_some() {
                return Err(NativeMlsError::State);
            }
        }
        let out = Self {
            mls: NativeMls::restore(&snapshot.mls)?,
            owner: snapshot.owner,
            local: snapshot.local,
            members,
            retired_signers: snapshot.retired_signers.clone(),
        };
        out.validate_snapshot()?;
        Ok(out)
    }
}
