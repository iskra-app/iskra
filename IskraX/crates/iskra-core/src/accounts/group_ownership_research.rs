//! ADR-09 local experiment. A verified link records two endorsements.
//! Independent freshness and selection remain outside this fixture.

use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::{
    Digest, HybridPublic, HybridSecret, HybridSignature,
    crypto::statement,
    digest,
    native_leaf::{AuthorizedLeaf, BasicIdentity, LeafAttestation},
    pairing::PreparedLeaf,
    random,
    registry::{Authority, Change, Checkpoint, Device, DeviceRole, Ledger},
};
use crate::{
    messages::{ActorId, MessageAction, MessageOperation, Projection, ReceiptPolicy},
    native_mls::{
        NativeMlsError,
        group::{
            ApplicationEnvelope, GroupAction, GroupAnchor, Invitation, MemberIdentity, NativeGroup,
            TrustedLeaf, WelcomeEnvelope,
        },
    },
};

const SIGNAL: &str = "Synthetic history in the original group";
type Result<T> = std::result::Result<T, NativeMlsError>;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
struct Head {
    anchor: GroupAnchor,
    epoch: u64,
    commit: Option<Digest>,
    exporter_binding: Digest,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
struct Owner {
    head: Head,
    device: MemberIdentity,
    checkpoint: Checkpoint,
}

struct CheckedOwner {
    owner: Owner,
    public_key: HybridPublic,
    members: Vec<MemberIdentity>,
}

impl CheckedOwner {
    fn read(workspace: &FixtureGroup, actor: TrustedLeaf<'_>) -> Result<Self> {
        let group = &workspace.group;
        group.validate_local(actor)?;
        let anchor = group.anchor();
        let device = actor.identity();
        let state = actor
            .ledger
            .state()
            .map_err(|_| NativeMlsError::Authority)?;
        if anchor.owner != device.account || state.checkpoint != actor.checkpoint {
            return Err(NativeMlsError::Authority);
        }
        let active = state
            .devices
            .get(&device.device)
            .ok_or(NativeMlsError::Authority)?;
        let epoch = group.epoch();
        if (epoch == 0) != workspace.commit.is_none() {
            return Err(NativeMlsError::State);
        }
        let (exporter_binding, _) = group.application_route()?;
        Ok(Self {
            owner: Owner {
                head: Head {
                    anchor,
                    epoch,
                    commit: workspace.commit,
                    exporter_binding,
                },
                device,
                checkpoint: state.checkpoint,
            },
            public_key: active.key.clone(),
            members: group.members().collect(),
        })
    }

    fn authorize(&self, secret: &HybridSecret) -> Result<()> {
        if secret.public_key() != &self.public_key {
            return Err(NativeMlsError::Authority);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Role {
    Previous,
    Successor,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
struct Transfer {
    version: u8,
    previous: Owner,
    successor: Owner,
}

impl Transfer {
    fn between(
        previous: &CheckedOwner,
        successor: &CheckedOwner,
        intended_root: Digest,
    ) -> Result<Self> {
        let source = &previous.owner;
        let destination = &successor.owner;
        if source.head.commit.is_none()
            || destination.head.epoch != 0
            || destination.head.commit.is_some()
            || destination.head.anchor.owner != intended_root
            || source.head.anchor.owner == intended_root
            || source.head.anchor.room == destination.head.anchor.room
            || !previous.members.contains(&destination.device)
            || successor.members != [destination.device]
        {
            return Err(NativeMlsError::Authority);
        }
        Ok(Self {
            version: 1,
            previous: source.clone(),
            successor: destination.clone(),
        })
    }

    fn statement(&self, role: Role) -> Result<Vec<u8>> {
        statement(b"group-ownership-research", &(role, self)).map_err(|_| NativeMlsError::State)
    }

    fn endorse(
        &self,
        role: Role,
        observer: &CheckedOwner,
        device: &HybridSecret,
    ) -> Result<HybridSignature> {
        let expected = match role {
            Role::Previous => &self.previous,
            Role::Successor => &self.successor,
        };
        if &observer.owner != expected {
            return Err(NativeMlsError::Authority);
        }
        observer.authorize(device)?;
        device
            .sign(&self.statement(role)?)
            .map_err(|_| NativeMlsError::Authority)
    }
}

#[derive(Clone, Serialize)]
struct Endorsed {
    transfer: Transfer,
    previous: HybridSignature,
    successor: HybridSignature,
}

impl Endorsed {
    fn verify(
        &self,
        previous: &CheckedOwner,
        successor: &CheckedOwner,
        intended_root: Digest,
    ) -> Result<CheckedTransfer> {
        let expected = Transfer::between(previous, successor, intended_root)?;
        if self.transfer != expected {
            return Err(NativeMlsError::Authority);
        }
        previous
            .public_key
            .verify(&self.transfer.statement(Role::Previous)?, &self.previous)
            .map_err(|_| NativeMlsError::Authority)?;
        successor
            .public_key
            .verify(&self.transfer.statement(Role::Successor)?, &self.successor)
            .map_err(|_| NativeMlsError::Authority)?;
        let source =
            serde_json::to_vec(&self.transfer.previous.head).map_err(|_| NativeMlsError::State)?;
        let body = serde_json::to_vec(&self.transfer).map_err(|_| NativeMlsError::State)?;
        let wire = serde_json::to_vec(&self).map_err(|_| NativeMlsError::State)?;
        Ok(CheckedTransfer {
            source: digest(&source),
            candidate: digest(&body),
            wire,
        })
    }
}

#[derive(Clone, Deserialize, Serialize)]
struct CheckedTransfer {
    source: Digest,
    candidate: Digest,
    wire: Vec<u8>,
}

#[derive(Debug, Eq, PartialEq)]
enum Seen {
    WaitingForFreshness,
    Competing,
}

#[derive(Debug, Eq, PartialEq)]
struct Observation {
    status: Seen,
    exact_repeat: bool,
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let id = u128::from_be_bytes(random::<16>().unwrap());
        let path = std::env::temp_dir().join(format!("iskra-ownership-{id:032x}"));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Journal {
    path: PathBuf,
    records: Vec<CheckedTransfer>,
}

impl Journal {
    fn open(path: &Path) -> Self {
        let records = match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => panic!("read research audit: {error}"),
        };
        Self {
            path: path.to_path_buf(),
            records,
        }
    }

    fn record(&mut self, candidate: &CheckedTransfer) -> Result<Observation> {
        let prior = self
            .records
            .iter()
            .find(|row| row.source == candidate.source && row.candidate == candidate.candidate);
        if prior.is_some_and(|prior| prior.wire != candidate.wire) {
            return Err(NativeMlsError::State);
        }
        let exact_repeat = prior.is_some();
        if !exact_repeat {
            let mut records = self.records.clone();
            records.push(candidate.clone());
            let bytes = serde_json::to_vec(&records).map_err(|_| NativeMlsError::State)?;
            let pending = self.path.with_extension("pending");
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&pending)
                .map_err(|_| NativeMlsError::State)?;
            file.write_all(&bytes)
                .and_then(|_| file.sync_all())
                .map_err(|_| NativeMlsError::State)?;
            fs::rename(&pending, &self.path).map_err(|_| NativeMlsError::State)?;
            self.records = records;
        }
        let count = self
            .records
            .iter()
            .filter(|row| row.source == candidate.source)
            .count();
        let status = if count == 1 {
            Seen::WaitingForFreshness
        } else {
            Seen::Competing
        };
        Ok(Observation {
            status,
            exact_repeat,
        })
    }
}

struct Account {
    root: HybridSecret,
    device: HybridSecret,
    ledger: Ledger,
}

impl Account {
    fn new(np: u8) -> Self {
        let root = HybridSecret::generate().unwrap();
        let device = HybridSecret::generate().unwrap();
        let ledger = Ledger::new(
            &root,
            [np; 32],
            Device {
                label: "Research owner".to_owned(),
                key: device.public_key().clone(),
                role: DeviceRole::Manager,
            },
        )
        .unwrap();
        Self {
            root,
            device,
            ledger,
        }
    }

    fn checkpoint(&self) -> Checkpoint {
        self.ledger.state().unwrap().checkpoint
    }

    fn prepare(&self) -> (PreparedLeaf, Leaf) {
        let prepared = PreparedLeaf::generate(&self.device).unwrap();
        let package = prepared.key_package().unwrap();
        let checkpoint = self.checkpoint();
        let leaf = LeafAttestation::issue(
            checkpoint,
            &self.device,
            BasicIdentity::Device,
            &package,
            &self.ledger,
        )
        .unwrap()
        .verify(checkpoint, &package, &self.ledger)
        .unwrap();
        (prepared, Leaf { package, leaf })
    }

    fn apply(&mut self, change: Change) {
        let update = self
            .ledger
            .propose(change, Authority::Root, &self.root, None)
            .unwrap();
        self.ledger.observe(update).unwrap();
    }

    fn revoke(&mut self) {
        let backup = HybridSecret::generate().unwrap();
        self.apply(Change::Add(Device {
            label: "Remaining research Device".to_owned(),
            key: backup.public_key().clone(),
            role: DeviceRole::Manager,
        }));
        self.apply(Change::Revoke(
            self.device.public_key().fingerprint(b"device-id").unwrap(),
        ));
    }
}

struct Leaf {
    package: Vec<u8>,
    leaf: AuthorizedLeaf,
}

impl Leaf {
    fn trusted<'a>(&'a self, account: &'a Account) -> TrustedLeaf<'a> {
        TrustedLeaf {
            leaf: &self.leaf,
            ledger: &account.ledger,
            checkpoint: account.checkpoint(),
        }
    }
}

struct FixtureGroup {
    group: NativeGroup,
    projection: Projection,
    commit: Option<Digest>,
}

impl FixtureGroup {
    fn new(account: &Account) -> (Self, Leaf) {
        let (prepared, identity) = account.prepare();
        let actor = identity.trusted(account);
        let group = NativeGroup::create(prepared, actor).unwrap();
        let projection = Projection::new(
            group.anchor().room,
            ActorId(actor.identity().account),
            ReceiptPolicy::Disabled,
        );
        (
            Self {
                group,
                projection,
                commit: None,
            },
            identity,
        )
    }

    fn transition(
        &mut self,
        owner: &Account,
        leaf: &Leaf,
        action: GroupAction<'_>,
    ) -> Option<WelcomeEnvelope> {
        let actor = leaf.trusted(owner);
        let (candidate, control) = self.group.prepare(actor, &owner.device, action).unwrap();
        self.group
            .validate_local_candidate(actor, action, &control, &candidate)
            .unwrap();
        assert_eq!(candidate.epoch(), self.group.epoch() + 1);
        self.group = candidate;
        self.commit = Some(control.id());
        control.welcome_envelope()
    }

    fn add(
        &mut self,
        owner: &Account,
        sender: &Leaf,
        guest: &Account,
        receiver: &Leaf,
    ) -> WelcomeEnvelope {
        self.transition(
            owner,
            sender,
            GroupAction::Add {
                leaf: receiver.trusted(guest),
                package: &receiver.package,
            },
        )
        .unwrap()
    }

    fn reopen(&self) -> Self {
        let group = NativeGroup::restore(&self.group.snapshot().unwrap()).unwrap();
        let projection = Projection::restore(
            group.anchor().room,
            ActorId(group.local().account),
            &self.projection.snapshot().unwrap(),
        )
        .unwrap();
        Self {
            group,
            projection,
            commit: self.commit,
        }
    }
}

fn read(workspace: &FixtureGroup, actor: &Account, leaf: &Leaf) -> CheckedOwner {
    CheckedOwner::read(workspace, leaf.trusted(actor)).unwrap()
}

fn endorse(
    previous: &CheckedOwner,
    source: &Account,
    successor: &CheckedOwner,
    target: &Account,
) -> Endorsed {
    let transfer = Transfer::between(previous, successor, target.checkpoint().account).unwrap();
    let previous = transfer
        .endorse(Role::Previous, previous, &source.device)
        .unwrap();
    let successor = transfer
        .endorse(Role::Successor, successor, &target.device)
        .unwrap();
    Endorsed {
        transfer,
        previous,
        successor,
    }
}

fn history(
    workspace: &mut FixtureGroup,
    admitted_reader: &mut NativeGroup,
    sender: TrustedLeaf<'_>,
) -> ApplicationEnvelope {
    let operation = MessageOperation::new(
        [95; 32],
        1,
        MessageAction::Text {
            text: SIGNAL.to_owned(),
            reply_to: None,
        },
    )
    .unwrap();
    let envelope = workspace
        .group
        .seal_application(sender, &operation.encode().unwrap())
        .unwrap();
    let verified = admitted_reader.open_application(sender, &envelope).unwrap();
    let (author, payload) = verified.projection_input();
    workspace.projection.ingest(author, payload).unwrap();
    envelope
}

#[test]
fn transfer_endorsements_bind_exact_current_groups_epochs_and_devices() {
    let mut source = Account::new(1);
    let mut successor = Account::new(2);
    let outsider = Account::new(3);
    let successor_root = successor.checkpoint().account;
    let (mut original, source_leaf) = FixtureGroup::new(&source);
    let (_, admitted) = successor.prepare();
    original.add(&source, &source_leaf, &successor, &admitted);
    let (replacement, target_leaf) = FixtureGroup::new(&successor);
    let (foreign_group, foreign_leaf) = FixtureGroup::new(&outsider);
    let previous = read(&original, &source, &source_leaf);
    let target = read(&replacement, &successor, &target_leaf);
    let foreign = read(&foreign_group, &outsider, &foreign_leaf);
    let signed = endorse(&previous, &source, &target, &successor);
    assert!(signed.verify(&previous, &target, successor_root).is_ok());
    assert!(signed.verify(&previous, &foreign, successor_root).is_err());
    assert!(
        signed
            .verify(&previous, &target, outsider.checkpoint().account)
            .is_err()
    );
    assert!(
        signed
            .verify(&target, &previous, source.checkpoint().account)
            .is_err()
    );
    assert!(
        signed
            .transfer
            .endorse(Role::Successor, &target, &outsider.device)
            .is_err()
    );
    assert!(Transfer::between(&previous, &foreign, outsider.checkpoint().account).is_err());

    let mut changed_epoch = signed.clone();
    changed_epoch.transfer.previous.head.epoch += 1;
    assert!(
        changed_epoch
            .verify(&previous, &target, successor_root)
            .is_err()
    );
    let mut changed_commit = signed.clone();
    changed_commit
        .transfer
        .previous
        .head
        .commit
        .as_mut()
        .unwrap()[0] ^= 1;
    assert!(
        changed_commit
            .verify(&previous, &target, successor_root)
            .is_err()
    );
    let mut changed_binding = signed.clone();
    changed_binding.transfer.successor.head.exporter_binding[0] ^= 1;
    assert!(
        changed_binding
            .verify(&previous, &target, successor_root)
            .is_err()
    );
    let mut reordered = signed.clone();
    std::mem::swap(&mut reordered.previous, &mut reordered.successor);
    assert!(
        reordered
            .verify(&previous, &target, successor_root)
            .is_err()
    );
    let mut unrecognized_signer = signed.clone();
    unrecognized_signer.previous = outsider
        .device
        .sign(&signed.transfer.statement(Role::Previous).unwrap())
        .unwrap();
    assert!(
        unrecognized_signer
            .verify(&previous, &target, successor_root)
            .is_err()
    );
    let mut changed_registry = signed.clone();
    changed_registry.transfer.successor.checkpoint.head[0] ^= 1;
    assert!(
        changed_registry
            .verify(&previous, &target, successor_root)
            .is_err()
    );

    let mut sibling = original.reopen();
    sibling.transition(&source, &source_leaf, GroupAction::Update);
    original.transition(&source, &source_leaf, GroupAction::Update);
    let advanced = read(&original, &source, &source_leaf);
    let other_commit = read(&sibling, &source, &source_leaf);
    assert_eq!(advanced.owner.head.epoch, other_commit.owner.head.epoch);
    assert_ne!(advanced.owner.head.commit, other_commit.owner.head.commit);
    let signed_advanced = endorse(&advanced, &source, &target, &successor);
    assert!(
        signed_advanced
            .verify(&advanced, &target, successor_root)
            .is_ok()
    );
    assert!(
        signed_advanced
            .verify(&other_commit, &target, successor_root)
            .is_err()
    );
    assert_ne!(advanced.owner.head.commit, previous.owner.head.commit);
    assert!(signed.verify(&advanced, &target, successor_root).is_err());
    let newly_authorized = HybridSecret::generate().unwrap();
    source.apply(Change::Add(Device {
        label: "New registry Device".to_owned(),
        key: newly_authorized.public_key().clone(),
        role: DeviceRole::Member,
    }));
    let newer_registry = read(&original, &source, &source_leaf);
    assert_eq!(newer_registry.owner.head, advanced.owner.head);
    assert_ne!(newer_registry.owner.checkpoint, advanced.owner.checkpoint);
    assert!(
        signed_advanced
            .verify(&newer_registry, &target, successor_root)
            .is_err()
    );
    source.revoke();
    assert!(matches!(
        CheckedOwner::read(&original, source_leaf.trusted(&source)),
        Err(NativeMlsError::Authority),
    ));
    successor.revoke();
    assert!(matches!(
        CheckedOwner::read(&replacement, target_leaf.trusted(&successor)),
        Err(NativeMlsError::Authority),
    ));
}

#[test]
fn competing_authorized_transfers_survive_restart_with_history_in_the_original_group() {
    let directory = Scratch::new();
    let source = Account::new(11);
    let successor = Account::new(12);
    let late = Account::new(13);
    let audit_file = directory.0.join("audit");
    let (mut original, source_leaf) = FixtureGroup::new(&source);
    let (prepared, admitted) = successor.prepare();
    let welcome = original.add(&source, &source_leaf, &successor, &admitted);
    let mut source_reader = NativeGroup::join(
        prepared,
        admitted.trusted(&successor),
        Invitation {
            welcome: &welcome,
            roster: &[source_leaf.trusted(&source), admitted.trusted(&successor)],
        },
    )
    .unwrap();
    let encrypted_history = history(
        &mut original,
        &mut source_reader,
        source_leaf.trusted(&source),
    );
    let (prepared_late, late_leaf) = late.prepare();
    let delayed_welcome = original.add(&source, &source_leaf, &late, &late_leaf);

    let previous = read(&original, &source, &source_leaf);
    let (first_group, first_leaf) = FixtureGroup::new(&successor);
    let (second_group, second_leaf) = FixtureGroup::new(&successor);
    let first = read(&first_group, &successor, &first_leaf);
    let second = read(&second_group, &successor, &second_leaf);
    let expected = successor.checkpoint().account;
    let signed_first = endorse(&previous, &source, &first, &successor);
    let first_checked = signed_first.verify(&previous, &first, expected).unwrap();
    assert!(signed_first.verify(&previous, &second, expected).is_err());
    let signed_second = endorse(&previous, &source, &second, &successor);
    let second_checked = signed_second.verify(&previous, &second, expected).unwrap();
    assert_eq!(first_checked.source, second_checked.source);
    assert_ne!(first_checked.candidate, second_checked.candidate);
    let mut audited = Journal::open(&audit_file);
    assert_eq!(
        audited.record(&first_checked).unwrap(),
        Observation {
            status: Seen::WaitingForFreshness,
            exact_repeat: false,
        }
    );
    drop(audited);
    let mut audited = Journal::open(&audit_file);
    assert_eq!(
        audited.record(&first_checked).unwrap(),
        Observation {
            status: Seen::WaitingForFreshness,
            exact_repeat: true,
        }
    );
    assert_eq!(
        audited.record(&second_checked).unwrap(),
        Observation {
            status: Seen::Competing,
            exact_repeat: false,
        }
    );
    drop(audited);
    let mut audited = Journal::open(&audit_file);
    assert_eq!(
        audited.record(&first_checked).unwrap(),
        Observation {
            status: Seen::Competing,
            exact_repeat: true,
        }
    );
    assert_eq!(
        audited.record(&second_checked).unwrap(),
        Observation {
            status: Seen::Competing,
            exact_repeat: true,
        }
    );
    let mut reversed = Journal::open(&directory.0.join("reverse-order"));
    assert_eq!(
        reversed.record(&second_checked).unwrap().status,
        Seen::WaitingForFreshness
    );
    assert_eq!(
        reversed.record(&first_checked).unwrap().status,
        Seen::Competing
    );

    let mut arrived = NativeGroup::join(
        prepared_late,
        late_leaf.trusted(&late),
        Invitation {
            welcome: &delayed_welcome,
            roster: &[
                source_leaf.trusted(&source),
                admitted.trusted(&successor),
                late_leaf.trusted(&late),
            ],
        },
    )
    .unwrap();
    assert_eq!(arrived.anchor(), previous.owner.head.anchor);
    assert_ne!(arrived.anchor(), first.owner.head.anchor);
    assert!(
        arrived
            .open_application(source_leaf.trusted(&source), &encrypted_history)
            .is_err()
    );
    let original = original.reopen();
    assert_eq!(original.projection.messages()[0].text, Some(SIGNAL));
    assert_eq!(read(&original, &source, &source_leaf).owner, previous.owner);
    for mut replacement in [first_group.reopen(), second_group.reopen()] {
        assert!(replacement.projection.messages().is_empty());
        assert!(
            replacement
                .group
                .open_application(source_leaf.trusted(&source), &encrypted_history)
                .is_err()
        );
    }
}
