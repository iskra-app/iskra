use std::collections::BTreeMap;

use cgka_engine::{
    provider::{EngineOpenMlsProvider, new_crypto},
    wire_format::join_config,
};
use cgka_traits::{
    engine::{CgkaEngine, KeyPackage},
    group_context::GroupContextSnapshot,
    ingest::{PeeledContent, PeeledMessage},
    peeler::TransportPeeler,
    storage::{StorageError, StorageProvider},
    transport::TransportMessage,
    types::GroupId,
};
use iskra_x_core::accounts::{
    AccountError, Digest, HybridSecret, digest,
    native_leaf::{
        AuthorizedLeaf, BasicIdentity, ControlAuthorization, ControlContext, ControlKind,
        LeafAttestation,
    },
    registry::{Authority, Change, Device, DeviceRole, Ledger},
};
use nostr::prelude::Keys;
use openmls::prelude::{
    GroupId as MlsGroupId, KeyPackage as MlsKeyPackage, MlsGroup, MlsMessageBodyIn, MlsMessageIn,
    MlsMessageOut, ProcessedMessageContent, Sender, StagedWelcome,
};
use storage_sqlite::SqliteAccountStorage;
use tls_codec::Deserialize as _;
use transport_nostr_peeler::{DEFAULT_EXPORTER_LABEL, NostrMlsPeeler};

use crate::{Peer, Result, ensure};

pub struct DeviceAuthority {
    transport: Digest,
    root: HybridSecret,
    device: HybridSecret,
    ledger: Ledger,
    leaf: AuthorizedLeaf,
}

impl DeviceAuthority {
    pub fn new(package: &KeyPackage, identity: &Keys) -> Result<Self> {
        let transport = identity.public_key().to_bytes();
        let root = HybridSecret::generate()?;
        let device = HybridSecret::generate()?;
        let mut ledger = Ledger::new(&root, transport, fixture_device(&device))?;
        let standby = HybridSecret::generate()?;
        let add = ledger.propose(
            Change::Add(fixture_device(&standby)),
            Authority::Root,
            &root,
            None,
        )?;
        ledger.observe(add)?;
        let anchor = ledger.state()?.checkpoint;
        let attestation = LeafAttestation::issue(
            anchor,
            &device,
            BasicIdentity::MarmotTransport,
            package.bytes(),
            &ledger,
        )?;
        let leaf = attestation.verify(anchor, package.bytes(), &ledger)?;
        let leaked_nsec_only = HybridSecret::generate()?;
        ensure(
            LeafAttestation::issue(
                anchor,
                &leaked_nsec_only,
                BasicIdentity::MarmotTransport,
                package.bytes(),
                &ledger,
            )
            .is_err(),
            "KeyPackage accepted without the authorized Device signature",
        )?;
        Ok(Self {
            transport,
            root,
            device,
            ledger,
            leaf,
        })
    }

    pub fn sign(&self, context: ControlContext, bytes: &[u8]) -> Result<ControlAuthorization> {
        Ok(self.leaf.authorize_control(
            self.ledger.state()?.checkpoint,
            &self.ledger,
            &self.device,
            context,
            bytes,
        )?)
    }

    pub fn attest(&self, package: &KeyPackage) -> Result<AuthorizedLeaf> {
        let current = self.ledger.state()?.checkpoint;
        Ok(LeafAttestation::issue(
            current,
            &self.device,
            BasicIdentity::MarmotTransport,
            package.bytes(),
            &self.ledger,
        )?
        .verify(current, package.bytes(), &self.ledger)?)
    }

    pub fn add_action(&self) -> CommitAction<'_> {
        CommitAction::Add(self, &self.leaf)
    }

    pub fn verify(
        &self,
        proof: &ControlAuthorization,
        control: &AuthenticatedControl,
        bytes: &[u8],
    ) -> Result<()> {
        Ok(self.leaf.verify_control(
            proof,
            self.ledger.state()?.checkpoint,
            &self.ledger,
            control.context,
            bytes,
            &control.signer,
        )?)
    }

    pub fn reject_revocation(
        &self,
        proof: &ControlAuthorization,
        control: &AuthenticatedControl,
        bytes: &[u8],
    ) -> Result<()> {
        let mut revoked = self.ledger.clone();
        let revoke = revoked.propose(
            Change::Revoke(self.leaf.device()),
            Authority::Root,
            &self.root,
            None,
        )?;
        revoked.observe(revoke)?;
        ensure(
            self.leaf.verify_control(
                proof,
                revoked.state()?.checkpoint,
                &revoked,
                control.context,
                bytes,
                &control.signer,
            ) == Err(AccountError::Authority),
            "a revoked Device authorized an MLS transition",
        )
    }

    fn active_transport(&self) -> Result<Digest> {
        let current = self.ledger.state()?;
        ensure(
            current.npub == self.transport
                && current.devices.contains_key(&self.leaf.device())
                && self.ledger.extends(self.leaf.checkpoint()).is_ok(),
            "native member has no current Device authorization",
        )?;
        Ok(current.npub)
    }

    fn verify_add_package(&self, permit: &AuthorizedLeaf, package: &MlsKeyPackage) -> Result<()> {
        let credential = self.active_transport()?;
        let current = self.ledger.state()?.checkpoint;
        ensure(
            permit.checkpoint() == current && permit.device() == self.leaf.device(),
            "Add KeyPackage is not attested by the expected current Device",
        )?;
        let wire = MlsMessageOut::from(package.clone()).to_bytes()?;
        ensure(
            permit.matches_key_package(&wire),
            "Add contains a different KeyPackage than the attested bytes",
        )?;
        let leaf = package.leaf_node();
        ensure(
            leaf.credential().serialized_content() == credential
                && permit.matches_mls_signer(leaf.signature_key().as_slice()),
            "Add MLS leaf differs from the verified Device",
        )
    }
}

fn fixture_device(key: &HybridSecret) -> Device {
    Device {
        label: "Synthetic device".to_owned(),
        key: key.public_key().clone(),
        role: DeviceRole::Manager,
    }
}

pub fn context(group: &GroupId, epoch: u64, kind: ControlKind) -> ControlContext {
    ControlContext {
        group: digest(group.as_slice()),
        epoch,
        kind,
    }
}

pub struct AuthenticatedControl {
    context: ControlContext,
    signer: Vec<u8>,
}

impl AuthenticatedControl {
    pub fn context(&self) -> ControlContext {
        self.context
    }
}

pub fn welcome_bytes(opened: &PeeledMessage) -> Result<&[u8]> {
    let PeeledContent::Welcome { bytes, .. } = &opened.content else {
        return Err("unsealed inbox message is not a Welcome".into());
    };
    Ok(bytes)
}

pub fn inspect_welcome(
    peer: &Peer,
    group: &GroupId,
    bytes: &[u8],
    roster: &[&DeviceAuthority],
) -> Result<AuthenticatedControl> {
    let mut verified_roster = BTreeMap::new();
    for member in roster {
        ensure(
            verified_roster
                .insert(member.active_transport()?, &member.leaf)
                .is_none(),
            "Welcome roster includes duplicate identities",
        )?;
    }
    let MlsMessageBodyIn::Welcome(welcome) = MlsMessageIn::tls_deserialize_exact(bytes)?.extract()
    else {
        return Err("MLS bytes are not a Welcome".into());
    };
    ensure(
        welcome.ciphersuite() == peer.mode.suite(),
        "Welcome suite differs",
    )?;
    inspect_rolled_back(&peer.storage, |storage| {
        let crypto = new_crypto();
        let provider =
            EngineOpenMlsProvider::<SqliteAccountStorage>::new(&crypto, storage.mls_storage());
        let staged = StagedWelcome::new_from_welcome(&provider, &join_config(8), welcome, None)?;
        let actual = staged.group_context();
        ensure(
            actual.group_id().as_slice() == group.as_slice(),
            "Welcome group differs",
        )?;
        for member in staged.members() {
            let identity: Digest = member.credential.serialized_content().try_into()?;
            let leaf = verified_roster
                .remove(&identity)
                .ok_or("Welcome includes an unknown MLS leaf")?;
            ensure(
                leaf.matches_mls_signer(&member.signature_key),
                "Welcome MLS leaf signer differs",
            )?;
        }
        ensure(
            verified_roster.is_empty(),
            "Welcome omitted an authorized MLS leaf",
        )?;
        Ok(AuthenticatedControl {
            context: context(group, actual.epoch().as_u64(), ControlKind::Welcome),
            signer: staged.welcome_sender()?.signature_key().as_slice().to_vec(),
        })
    })
}

pub fn group_snapshot(peer: &Peer, group: &GroupId) -> Result<GroupContextSnapshot> {
    let state = peer.engine.group_context(group)?;
    Ok(GroupContextSnapshot::from_context(
        state.as_ref(),
        &[DEFAULT_EXPORTER_LABEL],
    ))
}

pub fn commit_bytes(
    snapshot: &GroupContextSnapshot,
    message: &TransportMessage,
) -> Result<Vec<u8>> {
    let peeler = NostrMlsPeeler::default();
    let prepared = peeler.prepare_group_message(message)?;
    let opened = peeler.peel_group_message(&prepared, snapshot)?;
    let PeeledContent::MlsMessage { bytes } = opened.content else {
        return Err("group event did not contain MLS bytes".into());
    };
    Ok(bytes)
}

#[derive(Clone, Copy)]
pub enum CommitAction<'a> {
    Update,
    Remove(Digest),
    Add(&'a DeviceAuthority, &'a AuthorizedLeaf),
}

pub fn inspect_commit(
    peer: &Peer,
    group: &GroupId,
    bytes: &[u8],
    action: CommitAction<'_>,
) -> Result<AuthenticatedControl> {
    let wire = MlsMessageIn::tls_deserialize_exact(bytes)?.try_into_protocol_message()?;
    ensure(
        wire.group_id().as_slice() == group.as_slice(),
        "Commit group differs",
    )?;
    let active = peer.engine.group_record(group)?;
    ensure(
        !active.removed && !active.unrecoverable && active.epoch.0 == wire.epoch().as_u64(),
        "Commit is outside the live CGKA epoch",
    )?;
    let admins = match action {
        CommitAction::Add(..) | CommitAction::Remove(..) => Some(peer.engine.admin_pubkeys(group)?),
        CommitAction::Update => None,
    };
    inspect_rolled_back(&peer.storage, |storage| {
        let crypto = new_crypto();
        let provider =
            EngineOpenMlsProvider::<SqliteAccountStorage>::new(&crypto, storage.mls_storage());
        let mut mls = MlsGroup::load(
            storage.mls_storage(),
            &MlsGroupId::from_slice(group.as_slice()),
        )?
        .ok_or("no trusted MLS group")?;
        let epoch = mls.epoch();
        ensure(
            wire.epoch() == epoch && mls.ciphersuite() == peer.mode.suite(),
            "Commit source epoch or suite differs",
        )?;
        let processed = mls.process_message(&provider, wire)?;
        let Sender::Member(index) = processed.sender() else {
            return Err("control is not signed by a current MLS member".into());
        };
        let member = mls
            .members()
            .find(|member| member.index == *index)
            .ok_or("MLS signer is missing")?;
        if let Some(admins) = admins {
            let author: Digest = member.credential.serialized_content().try_into()?;
            ensure(
                admins.contains(&author),
                "MLS control sender is not a group administrator",
            )?;
        }
        let ProcessedMessageContent::StagedCommitMessage(commit) = processed.into_content() else {
            return Err("MLS bytes are not a Commit".into());
        };
        ensure(
            commit.update_proposals().next().is_none(),
            "unsupported roster update in control fixture",
        )?;
        if let Some(update) = commit.update_path_leaf_node() {
            ensure(
                update.signature_key().as_slice() == member.signature_key,
                "Commit changed the MLS signing key without new authorization",
            )?;
        }
        let adds: Vec<_> = commit.add_proposals().collect();
        let removes: Vec<_> = commit.remove_proposals().collect();
        match action {
            CommitAction::Update => ensure(
                adds.is_empty() && removes.is_empty() && commit.update_path_leaf_node().is_some(),
                "Update did not match the staged MLS action",
            )?,
            CommitAction::Remove(target) => {
                ensure(adds.is_empty(), "Remove unexpectedly adds an MLS leaf")?;
                let expected = mls
                    .members()
                    .find(|member| member.credential.serialized_content() == target)
                    .ok_or("Remove target is missing from the trusted roster")?;
                let [remove] = removes.as_slice() else {
                    return Err("Remove did not match the staged MLS action".into());
                };
                ensure(
                    remove.remove_proposal().removed() == expected.index,
                    "Remove targets another MLS leaf",
                )?;
            }
            CommitAction::Add(target, permit) => {
                ensure(removes.is_empty(), "Add unexpectedly removes an MLS leaf")?;
                let [add] = adds.as_slice() else {
                    return Err("Add did not match the staged MLS action".into());
                };
                target.verify_add_package(permit, add.add_proposal().key_package())?;
            }
        }
        Ok(AuthenticatedControl {
            context: context(group, epoch.as_u64(), ControlKind::Commit),
            signer: member.signature_key,
        })
    })
}

enum ProbeRollback {
    Complete,
    Storage(StorageError),
}

impl From<StorageError> for ProbeRollback {
    fn from(error: StorageError) -> Self {
        Self::Storage(error)
    }
}

// OpenMLS preflight can consume a Welcome KeyPackage or advance a receive
// ratchet. The real CGKA state only sees the authenticated bytes after the
// SQLite preflight has rolled back every diagnostic write.
fn inspect_rolled_back<T>(
    storage: &SqliteAccountStorage,
    classify: impl FnOnce(&SqliteAccountStorage) -> Result<T>,
) -> Result<T> {
    let mut observation = None;
    let rollback: std::result::Result<(), ProbeRollback> = storage.with_transaction(|tx| {
        observation = Some(classify(tx));
        Err(ProbeRollback::Complete)
    });
    match rollback {
        Err(ProbeRollback::Complete) => observation.ok_or("MLS preflight did not run")?,
        Err(ProbeRollback::Storage(error)) => Err(error.into()),
        Ok(()) => Err("unexpected commit of MLS preflight".into()),
    }
}
