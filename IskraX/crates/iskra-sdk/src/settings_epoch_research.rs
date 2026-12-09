//! A local model of the ordering a Settings-epoch witness would have to provide.
//!
//! Real MLS validation creates typed observations in one process. A separate
//! SQLCipher journal models the trusted decision point and pins the independent
//! Root checkpoint for each run. A remote deployment would need authenticated
//! observations and a commit protocol that enforces the witness's decisions.

use std::{path::Path, sync::Barrier, thread, time::Duration};

use iskra_x_core::{
    accounts::{
        HybridSecret,
        native_leaf::{AuthorizedLeaf, BasicIdentity, LeafAttestation},
        pairing::PreparedLeaf,
        registry::{Authority, Change as RegistryChange, Device, DeviceRole, Ledger},
    },
    native_mls::{
        NativeMlsError,
        group::{AppliedCommit, GroupAction, OutboundTransition},
    },
    organization_sync::Change,
};
use rusqlite::TransactionBehavior;

use super::*;

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
struct EpochPoint {
    group: GroupAnchor,
    epoch: u64,
    lineage: Digest,
}

impl EpochPoint {
    fn from_mls(group: &NativeGroup) -> std::result::Result<Self, NativeMlsError> {
        let (mailbox, _) = group.application_route()?;
        let mut label = b"Iskra X Settings epoch witness research v1\0".to_vec();
        label.extend_from_slice(&mailbox);
        Ok(Self {
            group: group.anchor(),
            epoch: group.epoch(),
            lineage: digest(&label),
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
struct InitialWelcome {
    hash: Digest,
    from: MemberIdentity,
    to: MemberIdentity,
}

#[derive(PartialEq, Eq, Deserialize, Serialize)]
struct ValidatedAdvance {
    before: EpochPoint,
    after: EpochPoint,
    checkpoint: Checkpoint,
    commit: Digest,
    welcome: Option<InitialWelcome>,
}

impl ValidatedAdvance {
    fn prepare(
        group: &NativeGroup,
        owner: TrustedLeaf<'_>,
        device: &HybridSecret,
        action: GroupAction<'_>,
    ) -> std::result::Result<(Self, NativeGroup, OutboundTransition), NativeMlsError> {
        if owner.identity().account != group.anchor().owner {
            return Err(NativeMlsError::Authority);
        }
        let (next, packet) = group.prepare(owner, device, action)?;
        group.validate_local_candidate(owner, action, &packet, &next)?;
        let welcome = packet
            .welcome_envelope()
            .map(|welcome| {
                Ok(InitialWelcome {
                    hash: digest(&welcome.encode_delivery()?),
                    from: welcome.sender,
                    to: welcome.target,
                })
            })
            .transpose()?;
        Ok((
            Self {
                before: EpochPoint::from_mls(group)?,
                after: EpochPoint::from_mls(&next)?,
                checkpoint: owner.checkpoint,
                commit: packet.id(),
                welcome,
            },
            next,
            packet,
        ))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
struct VerifiedSnapshot {
    point: EpochPoint,
    checkpoint: Checkpoint,
    welcome: InitialWelcome,
    request: Digest,
    snapshot: Digest,
}

impl VerifiedSnapshot {
    fn open(
        request: &SettingsInviteRequest,
        welcome: &WelcomeEnvelope,
        mut joined: NativeGroup,
        recipient: TrustedLeaf<'_>,
        sender: TrustedLeaf<'_>,
        snapshot: &ApplicationEnvelope,
        now: u64,
    ) -> Result<(Self, OrganizationSync)> {
        request.check(recipient.checkpoint, now)?;
        request.matches(welcome)?;
        checked_sender(welcome, recipient.checkpoint, &[sender, recipient])?;
        if recipient.identity() != request.target() || joined.anchor() != welcome.anchor {
            return Err(SdkError::Policy);
        }
        let token = request.token()?;
        let mut organization = OrganizationSync::new(&joined, recipient).map_err(sync_error)?;
        organization
            .open_replica_snapshot(&mut joined, recipient, sender, token, snapshot)
            .map_err(sync_error)?;
        Ok((
            Self {
                point: EpochPoint::from_mls(&joined).map_err(map_mls)?,
                checkpoint: recipient.checkpoint,
                welcome: InitialWelcome {
                    hash: request.welcome,
                    from: sender.identity(),
                    to: recipient.identity(),
                },
                request: token,
                snapshot: digest(snapshot.ciphertext()),
            },
            organization,
        ))
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Decision {
    Accepted,
    Replay,
    Stale,
    Binding,
    Conflict,
}

#[derive(Serialize, Deserialize)]
struct PinnedHead {
    current: EpochPoint,
    checkpoint: Checkpoint,
    frozen: bool,
}

struct EpochWitness(Connection);

impl EpochWitness {
    fn open(path: &Path) -> Self {
        let db = Connection::open(path).unwrap();
        db.busy_timeout(Duration::from_secs(3)).unwrap();
        crate::storage::apply_key(&db, &[64; 32]).unwrap();
        db.execute_batch("PRAGMA synchronous=FULL; PRAGMA temp_store=MEMORY;")
            .unwrap();
        Self(db)
    }

    fn provision(path: &Path, group: &NativeGroup, owner: TrustedLeaf<'_>) -> Self {
        group.validate_local(owner).unwrap();
        assert_eq!(group.anchor().owner, owner.identity().account);
        let mut witness = Self::open(path);
        let tx = witness
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        tx.execute_batch(
            "CREATE TABLE head (slot INTEGER PRIMARY KEY CHECK(slot=1), state BLOB NOT NULL) STRICT;
             CREATE TABLE transitions (epoch INTEGER PRIMARY KEY, step BLOB NOT NULL) STRICT;
             CREATE TABLE claims (request BLOB PRIMARY KEY CHECK(length(request)=32),
                                  welcome BLOB NOT NULL UNIQUE CHECK(length(welcome)=32), proof BLOB NOT NULL,
                                  commit_id BLOB NOT NULL CHECK(length(commit_id)=32)) STRICT;",
        ).unwrap();
        let state = PinnedHead {
            current: EpochPoint::from_mls(group).unwrap(),
            checkpoint: owner.checkpoint,
            frozen: false,
        };
        tx.execute(
            "INSERT INTO head VALUES(1,?1)",
            [encode(&state).unwrap().as_slice()],
        )
        .unwrap();
        tx.commit().unwrap();
        witness
    }

    fn load(db: &Connection) -> PinnedHead {
        let state: Vec<u8> = db
            .query_row("SELECT state FROM head WHERE slot=1", [], |row| row.get(0))
            .unwrap();
        decode(state).unwrap()
    }

    fn save(db: &Connection, state: &PinnedHead) {
        db.execute(
            "UPDATE head SET state=?1 WHERE slot=1",
            [encode(state).unwrap().as_slice()],
        )
        .unwrap();
    }

    fn transition(db: &Connection, epoch: u64) -> Option<ValidatedAdvance> {
        let encoded = db
            .query_row(
                "SELECT step FROM transitions WHERE epoch=?1",
                [sql_time(epoch).unwrap()],
                |row| row.get(0),
            )
            .optional()
            .unwrap();
        encoded.map(|bytes| decode(bytes).unwrap())
    }

    fn advance(&mut self, step: &ValidatedAdvance) -> Decision {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        let mut head = Self::load(&tx);
        if head.current.group != step.before.group || head.checkpoint != step.checkpoint {
            return Decision::Binding;
        }
        if head.frozen {
            return Decision::Conflict;
        }
        if let Some(prior) = Self::transition(&tx, step.after.epoch) {
            if prior == *step {
                return Decision::Replay;
            }
            if prior.before != step.before {
                return Decision::Stale;
            }
            head.frozen = true;
            Self::save(&tx, &head);
            tx.commit().unwrap();
            return Decision::Conflict;
        }
        if head.current != step.before {
            return Decision::Stale;
        }
        tx.execute(
            "INSERT INTO transitions VALUES(?1,?2)",
            params![
                sql_time(step.after.epoch).unwrap(),
                encode(step).unwrap().as_slice()
            ],
        )
        .unwrap();
        head.current = step.after;
        Self::save(&tx, &head);
        tx.commit().unwrap();
        Decision::Accepted
    }

    fn claim(&mut self, proof: VerifiedSnapshot, commit: Digest) -> Decision {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        let head = Self::load(&tx);
        if head.current.group != proof.point.group || head.checkpoint != proof.checkpoint {
            return Decision::Binding;
        }
        if head.frozen {
            return Decision::Conflict;
        }
        let Some(invitation) = Self::transition(&tx, proof.point.epoch) else {
            return Decision::Binding;
        };
        if invitation.after != proof.point
            || invitation.commit != commit
            || invitation.welcome != Some(proof.welcome)
        {
            return Decision::Binding;
        }
        let previous = tx
            .query_row(
                "SELECT proof,commit_id FROM claims WHERE request=?1 OR welcome=?2",
                params![&proof.request[..], &proof.welcome.hash[..]],
                |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Digest>(1)?)),
            )
            .optional()
            .unwrap();
        if let Some((bytes, prior_commit)) = previous {
            return if decode::<VerifiedSnapshot>(bytes).unwrap() == proof && prior_commit == commit
            {
                Decision::Replay
            } else {
                Decision::Conflict
            };
        }
        if head.current != proof.point {
            return Decision::Stale;
        }
        tx.execute(
            "INSERT INTO claims VALUES(?1,?2,?3,?4)",
            params![
                &proof.request[..],
                &proof.welcome.hash[..],
                encode(&proof).unwrap().as_slice(),
                &commit[..]
            ],
        )
        .unwrap();
        // This transaction is the linearization point. The receipt is about
        // the checkpoint here, even if its delivery is delayed past an advance.
        tx.commit().unwrap();
        Decision::Accepted
    }
}

fn member(device: &HybridSecret, name: &str, role: DeviceRole) -> Device {
    Device {
        label: name.to_owned(),
        key: device.public_key().clone(),
        role,
    }
}

fn attest(device: &HybridSecret, package: &[u8], ledger: &Ledger) -> AuthorizedLeaf {
    let checkpoint = ledger.state().unwrap().checkpoint;
    LeafAttestation::issue(checkpoint, device, BasicIdentity::Device, package, ledger)
        .unwrap()
        .verify(checkpoint, package, ledger)
        .unwrap()
}

#[test]
fn actual_mls_snapshot_claim_is_ordered_with_commit_advance_and_conflict() {
    let root = HybridSecret::generate().unwrap();
    let inviter = HybridSecret::generate().unwrap();
    let recipient = HybridSecret::generate().unwrap();
    let mut ledger = Ledger::new(
        &root,
        [65; 32],
        member(&inviter, "Inviter", DeviceRole::Manager),
    )
    .unwrap();
    let add_device = ledger
        .propose(
            RegistryChange::Add(member(&recipient, "Recipient", DeviceRole::Member)),
            Authority::Root,
            &root,
            None,
        )
        .unwrap();
    ledger.observe(add_device).unwrap();
    let checkpoint = ledger.state().unwrap().checkpoint;
    let inviter_package = PreparedLeaf::generate(&inviter).unwrap();
    let recipient_package = PreparedLeaf::generate(&recipient).unwrap();
    let package = recipient_package.key_package().unwrap();
    let inviter_proof = attest(&inviter, &inviter_package.key_package().unwrap(), &ledger);
    let recipient_proof = attest(&recipient, &package, &ledger);
    let sender = TrustedLeaf {
        leaf: &inviter_proof,
        checkpoint,
        ledger: &ledger,
    };
    let target = TrustedLeaf {
        leaf: &recipient_proof,
        checkpoint,
        ledger: &ledger,
    };
    let genesis = NativeGroup::create(inviter_package, sender).unwrap();
    let (added, mut source, add) = ValidatedAdvance::prepare(
        &genesis,
        sender,
        &inviter,
        GroupAction::Add {
            leaf: target,
            package: &package,
        },
    )
    .unwrap();
    let welcome = add.welcome_envelope().unwrap();
    let joined = NativeGroup::join(
        recipient_package,
        target,
        Invitation {
            welcome: &welcome,
            roster: &[sender, target],
        },
    )
    .unwrap();
    let received_welcome = joined.snapshot().unwrap();
    let request = SettingsInviteRequest {
        version: VERSION,
        room: welcome.anchor.room,
        epoch: welcome.epoch,
        checkpoint,
        sender: sender.identity(),
        target: target.identity(),
        welcome: digest(&welcome.encode_delivery().unwrap()),
        challenge: [66; 32],
        issued: 100,
        expires: 120,
    };
    let prior = ConversationId([67; 32]);
    let mut sync = OrganizationSync::new(&source, sender).unwrap();
    sync.seal(
        &mut source,
        sender,
        Change::Draft {
            room: prior,
            text: Some("fixture initial settings".into()),
        },
    )
    .unwrap();
    let snapshot = sync
        .seal_replica_snapshot(
            &mut source,
            sender,
            target.identity(),
            request.token().unwrap(),
        )
        .unwrap();
    let alternate = sync
        .seal_replica_snapshot(
            &mut source,
            sender,
            target.identity(),
            request.token().unwrap(),
        )
        .unwrap();
    let verify = |request, device, envelope| {
        VerifiedSnapshot::open(
            request,
            &welcome,
            NativeGroup::restore(&received_welcome).unwrap(),
            device,
            sender,
            envelope,
            105,
        )
    };
    let mut wrong_token = request.clone();
    wrong_token.challenge = [68; 32];
    assert!(verify(&wrong_token, target, &snapshot).is_err());
    let another_request = sync
        .seal_replica_snapshot(
            &mut source,
            sender,
            target.identity(),
            wrong_token.token().unwrap(),
        )
        .unwrap();
    let mut wrong_group = request.clone();
    wrong_group.room = prior;
    assert!(verify(&wrong_group, target, &snapshot).is_err());
    assert!(verify(&request, sender, &snapshot).is_err());

    let (advanced, _, announcement) =
        ValidatedAdvance::prepare(&source, sender, &inviter, GroupAction::Update).unwrap();
    let receiver = NativeGroup::restore(&received_welcome).unwrap();
    let AppliedCommit::Active(received_update) = receiver
        .apply(sender, GroupAction::Update, &announcement.commit)
        .unwrap()
    else {
        panic!("a verified Update keeps the receiving device in the group");
    };
    assert!(EpochPoint::from_mls(&received_update).unwrap() == advanced.after);
    let (competing, competing_group, _) =
        ValidatedAdvance::prepare(&source, sender, &inviter, GroupAction::Update).unwrap();
    assert_ne!(advanced.commit, competing.commit);
    assert!(advanced.before == competing.before);
    let (off_chain, _, _) =
        ValidatedAdvance::prepare(&competing_group, sender, &inviter, GroupAction::Update).unwrap();
    assert_eq!(off_chain.before.epoch, advanced.after.epoch);
    assert!(ValidatedAdvance::prepare(&source, target, &recipient, GroupAction::Update).is_err());

    let directory = tempfile::tempdir().unwrap();
    let late_path = directory.path().join("advance-first");
    let mut late = EpochWitness::provision(&late_path, &genesis, sender);
    assert_eq!(late.advance(&added), Decision::Accepted);
    assert_eq!(late.advance(&advanced), Decision::Accepted);
    // The old Welcome and same-Root authority still validate when received
    // within the request lifetime. Freshness depends on the independent order.
    let (valid_old, restored) = verify(&request, target, &snapshot).unwrap();
    assert_eq!(
        restored.preferences(prior).draft,
        Some("fixture initial settings")
    );
    assert_eq!(late.claim(valid_old, added.commit), Decision::Stale);

    let early_path = directory.path().join("claim-first");
    let mut early = EpochWitness::provision(&early_path, &genesis, sender);
    assert_eq!(early.advance(&added), Decision::Accepted);
    assert_eq!(early.claim(valid_old, advanced.commit), Decision::Binding);
    let already_captured = early.claim(valid_old, added.commit);
    let (different_ciphertext, _) = verify(&request, target, &alternate).unwrap();
    assert_ne!(different_ciphertext.snapshot, valid_old.snapshot);
    assert_eq!(
        early.claim(different_ciphertext, added.commit),
        Decision::Conflict
    );
    let (second_challenge, _) = verify(&wrong_token, target, &another_request).unwrap();
    assert_eq!(
        early.claim(second_challenge, added.commit),
        Decision::Conflict
    );
    assert_eq!(early.advance(&advanced), Decision::Accepted);
    assert_eq!(early.advance(&off_chain), Decision::Stale);
    assert_eq!(already_captured, Decision::Accepted);
    assert_eq!(early.advance(&advanced), Decision::Replay);
    drop(early);
    let mut reopened = EpochWitness::open(&early_path);
    assert_eq!(reopened.claim(valid_old, added.commit), Decision::Replay);
    assert_eq!(reopened.advance(&competing), Decision::Conflict);
    drop(reopened);
    let mut frozen = EpochWitness::open(&early_path);
    assert!(EpochWitness::load(&frozen.0).frozen);
    assert_eq!(frozen.claim(valid_old, added.commit), Decision::Conflict);

    let race_path = directory.path().join("racing");
    let mut witness = EpochWitness::provision(&race_path, &genesis, sender);
    assert_eq!(witness.advance(&added), Decision::Accepted);
    drop(witness);
    let barrier = Barrier::new(2);
    let verdict = thread::scope(|scope| {
        let claim = scope.spawn(|| {
            let mut witness = EpochWitness::open(&race_path);
            barrier.wait();
            witness.claim(valid_old, added.commit)
        });
        let observe = scope.spawn(|| {
            let mut witness = EpochWitness::open(&race_path);
            barrier.wait();
            witness.advance(&advanced)
        });
        assert_eq!(observe.join().unwrap(), Decision::Accepted);
        claim.join().unwrap()
    });
    let mut witness = EpochWitness::open(&race_path);
    assert_eq!(
        EpochWitness::load(&witness.0).current.epoch,
        advanced.after.epoch
    );
    let repeated = witness.claim(valid_old, added.commit);
    assert!(matches!(
        (verdict, repeated),
        (Decision::Accepted, Decision::Replay) | (Decision::Stale, Decision::Stale)
    ));
}
