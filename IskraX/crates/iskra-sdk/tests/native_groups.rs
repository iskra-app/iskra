use std::path::Path;

use iskra_x_core::{
    accounts::{
        HybridSecret,
        native_leaf::{AuthorizedLeaf, BasicIdentity, LeafAttestation},
        pairing::PreparedLeaf,
        registry::{Authority, Change, Device, DeviceRole, Ledger},
    },
    messages::{MessageAction, MessageOperation, OutgoingStatus, RelayEventId},
    native_mls::group::{
        ApplicationEnvelope, CommitEnvelope, GroupAction, Invitation, NativeGroup, SignedControl,
        TrustedLeaf, WelcomeEnvelope,
    },
};
use iskra_x_sdk::{PinnedTls, RelayFailure, SdkError, native_delivery};
use nostr::prelude::{Event, EventBuilder, FinalizeEvent, Keys, Kind};
use rusqlite::Connection;
use tempfile::tempdir;

#[path = "../src/native_groups.rs"]
pub mod store;
use store::{ControlOutcome, GroupStatus, GroupStore, QueuedApplication};

#[path = "../src/fts.rs"]
mod fts;

#[allow(dead_code)]
#[path = "../src/contacts.rs"]
mod contacts;

#[path = "native_group_cases/capacity.rs"]
mod capacity;
#[path = "native_group_cases/fork.rs"]
mod fork_cases;

struct Member {
    root: HybridSecret,
    device: HybridSecret,
    ledger: Ledger,
    prepared: Option<PreparedLeaf>,
    package: Vec<u8>,
    proof: AuthorizedLeaf,
}

fn device(label: &str, key: &HybridSecret) -> Device {
    Device {
        label: label.to_owned(),
        key: key.public_key().clone(),
        role: DeviceRole::Manager,
    }
}

impl Member {
    fn new(name: &str, npub: u8) -> Self {
        let root = HybridSecret::generate().unwrap();
        let device_key = HybridSecret::generate().unwrap();
        let ledger = Ledger::new(&root, [npub; 32], device(name, &device_key)).unwrap();
        let (prepared, package, proof) = Self::prepare(&ledger, &device_key);
        Self {
            root,
            device: device_key,
            ledger,
            prepared: Some(prepared),
            package,
            proof,
        }
    }

    fn prepare(ledger: &Ledger, secret: &HybridSecret) -> (PreparedLeaf, Vec<u8>, AuthorizedLeaf) {
        let prepared = PreparedLeaf::generate(secret).unwrap();
        let package = prepared.key_package().unwrap();
        let cp = ledger.state().unwrap().checkpoint;
        let proof = LeafAttestation::issue(cp, secret, BasicIdentity::Device, &package, ledger)
            .unwrap()
            .verify(cp, &package, ledger)
            .unwrap();
        (prepared, package, proof)
    }

    fn refresh_package(&mut self) {
        let (prepared, package, proof) = Self::prepare(&self.ledger, &self.device);
        self.prepared = Some(prepared);
        self.package = package;
        self.proof = proof;
    }

    fn leaf(&self) -> TrustedLeaf<'_> {
        TrustedLeaf {
            leaf: &self.proof,
            checkpoint: self.ledger.state().unwrap().checkpoint,
            ledger: &self.ledger,
        }
    }

    fn add(&self) -> GroupAction<'_> {
        GroupAction::Add {
            leaf: self.leaf(),
            package: &self.package,
        }
    }
}

fn open(path: &Path) -> Connection {
    let db = Connection::open(path).unwrap();
    db.execute_batch(
        "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";
         PRAGMA foreign_keys=ON;",
    )
    .unwrap();
    assert!(
        !db.query_row("PRAGMA cipher_version", [], |row| row.get::<_, String>(0))
            .unwrap()
            .is_empty()
    );
    db
}

fn install(db: &mut Connection) {
    let migration = db.transaction().unwrap();
    contacts::migrate(&migration).unwrap();
    store::migrate(&migration).unwrap();
    store::migrate_direct(&migration).unwrap();
    store::migrate_retry(&migration).unwrap();
    store::migrate_search(&migration).unwrap();
    store::organization_sync_store::migrate(&migration).unwrap();
    store::migrate_forks(&migration).unwrap();
    store::migrate_regular_group_carriers(&migration).unwrap();
    store::migrate_attachments(&migration).unwrap();
    migration.commit().unwrap();
}

#[test]
fn direct_scope_rejects_a_third_account_and_restores_its_privacy_policy() {
    let mut alice = Member::new("Alice", 5);
    let bob = Member::new("Bob", 6);
    let carol = Member::new("Carol", 7);
    let bob_account = bob.leaf().identity().account;
    let directory = tempdir().unwrap();
    let path = directory.path().join("direct.sqlite3");
    let mut db = open(&path);
    install(&mut db);
    let prepared = alice.prepared.take().unwrap();
    let group = NativeGroup::create_direct(prepared, alice.leaf(), bob_account).unwrap();
    let room = group.anchor().room;
    let mut groups = GroupStore::new(&mut db);
    assert!(groups.search_workspace("  ").unwrap().is_empty());
    groups.install(&group).unwrap();
    assert!(matches!(
        groups.stage(room, alice.leaf(), &alice.device, carol.add()),
        Err(SdkError::Policy)
    ));
    assert_eq!(
        groups.set_direct_receipts(room, true),
        Err(SdkError::Policy)
    );
    let pending = groups
        .stage(room, alice.leaf(), &alice.device, bob.add())
        .unwrap();
    groups
        .confirm_local(room, pending.id(), alice.leaf(), bob.add())
        .unwrap();
    groups.set_direct_receipts(room, true).unwrap();
    assert_eq!(
        groups.load_active(room).unwrap().peer_account(),
        Some(bob_account)
    );
    drop(db);

    let mut db = open(&path);
    let mut groups = GroupStore::new(&mut db);
    let policy: store::DirectContact = groups.direct_contact(room).unwrap().unwrap();
    assert!(policy.receipts);
    groups.block_direct_contact(room, true).unwrap();
    assert!(groups.direct_peer_is_blocked(bob_account).unwrap());
    assert!(matches!(
        groups.application_route(room, alice.leaf()),
        Err(SdkError::Policy)
    ));
    let policy = groups.direct_contact(room).unwrap().unwrap();
    assert!(policy.blocked);
    assert!(!policy.receipts);
    assert!(
        store::load_projection(&db, room)
            .unwrap()
            .1
            .messages()
            .is_empty()
    );
}

fn test_carrier(envelope: &ApplicationEnvelope) -> Result<Event, SdkError> {
    let payload = serde_json::to_string(envelope).map_err(|_| SdkError::Storage)?;
    EventBuilder::new(Kind::Custom(26_110), payload)
        .finalize(&Keys::generate())
        .map_err(|_| SdkError::Mls)
}

#[test]
fn retry_budget_persists_and_manual_retry_uses_the_same_signed_carrier() {
    let mut alice = Member::new("Alice", 8);
    let directory = tempdir().unwrap();
    let path = directory.path().join("retry.sqlite3");
    let room;
    let original;
    {
        let mut db = open(&path);
        install(&mut db);
        let mut groups = GroupStore::new(&mut db);
        let group = NativeGroup::create(alice.prepared.take().unwrap(), alice.leaf()).unwrap();
        room = groups.install(&group).unwrap().room;
        let message = MessageOperation::new(
            [23; 32],
            1,
            MessageAction::Text {
                text: "Test reliable queue".into(),
                reply_to: None,
            },
        )
        .unwrap();
        original = groups
            .stage_application(room, alice.leaf(), &message, test_carrier)
            .unwrap();
        for attempt in 0..5 {
            let now = 1_000 + i64::from(attempt) * 10_000;
            assert!(
                groups
                    .application_schedule(room, original.relay, now)
                    .unwrap()
                    == store::Schedule::Ready
            );
            groups
                .note_application_failure(room, original.relay, now)
                .unwrap();
            if attempt < 4 {
                assert!(
                    groups
                        .application_schedule(room, original.relay, now + 1)
                        .unwrap()
                        == store::Schedule::Deferred
                );
            }
        }
        assert_eq!(groups.pending_count(room).unwrap(), 0);
    }

    let mut db = open(&path);
    let mut groups = GroupStore::new(&mut db);
    assert!(
        groups
            .application_schedule(room, original.relay, 70_000)
            .unwrap()
            == store::Schedule::Exhausted
    );
    assert!(
        groups
            .retryable_messages(room)
            .unwrap()
            .contains(&original.message)
    );
    assert_eq!(
        groups.projection(room).unwrap().messages()[0].outgoing_status,
        Some(OutgoingStatus::Failed)
    );
    groups
        .retry_application(room, alice.leaf(), original.message)
        .unwrap();
    let queue = groups.pending_application(room, alice.leaf()).unwrap();
    assert_eq!(queue.len(), 1);
    assert_eq!(queue[0].relay, original.relay);
    assert_eq!(queue[0].bytes(), original.bytes());
    assert!(
        groups
            .acknowledge_application(room, original.relay)
            .unwrap()
    );
    assert_eq!(groups.pending_count(room).unwrap(), 0);
    assert_eq!(
        groups.projection(room).unwrap().messages()[0].outgoing_status,
        Some(OutgoingStatus::Sent)
    );
}

fn text(nonce: u8, value: &str) -> MessageOperation {
    MessageOperation::new(
        [nonce; 32],
        u64::from(nonce),
        MessageAction::Text {
            text: value.into(),
            reply_to: None,
        },
    )
    .unwrap()
}

#[test]
fn group_lifecycle_is_authorized_and_survives_reopen() {
    let directory = tempdir().unwrap();
    let alice_path = directory.path().join("alice.sqlite3");
    let bob_path = directory.path().join("bob.sqlite3");
    let carol_path = directory.path().join("carol.sqlite3");
    let (mut alice_db, mut bob_db, mut carol_db) =
        (open(&alice_path), open(&bob_path), open(&carol_path));
    for db in [&mut alice_db, &mut bob_db, &mut carol_db] {
        install(db);
    }
    let mut alice = Member::new("Alice", 1);
    let mut bob = Member::new("Bob", 2);
    let mut carol = Member::new("Carol", 3);
    let created = NativeGroup::create(alice.prepared.take().unwrap(), alice.leaf()).unwrap();
    let mut alice_store = GroupStore::new(&mut alice_db);
    let anchor = alice_store.install(&created).unwrap();
    let room = anchor.room;
    let first = alice_store
        .stage(room, alice.leaf(), &alice.device, bob.add())
        .unwrap();
    assert_eq!(alice_store.status(room), Ok((GroupStatus::Active, 0)));
    assert!(!alice_store.finish_outgoing(room, first.id()).unwrap());

    drop(alice_db);
    let mut alice_db = open(&alice_path);
    let mut alice_store = GroupStore::new(&mut alice_db);
    assert_eq!(
        alice_store
            .outgoing(room, first.id())
            .unwrap()
            .unwrap()
            .commit
            .bytes,
        first.commit.bytes
    );
    assert_eq!(
        alice_store.confirm_local(room, first.id(), alice.leaf(), GroupAction::Update),
        Err(SdkError::Policy)
    );
    assert_eq!(
        alice_store.confirm_local(room, first.id(), alice.leaf(), bob.add()),
        Ok(ControlOutcome::Applied { epoch: 1 })
    );
    assert_eq!(
        alice_store.confirm_local(room, first.id(), alice.leaf(), bob.add()),
        Ok(ControlOutcome::Duplicate)
    );
    assert!(alice_store.finish_outgoing(room, first.id()).unwrap());
    let mut bob_store = GroupStore::new(&mut bob_db);
    let joined = NativeGroup::join(
        bob.prepared.take().unwrap(),
        bob.leaf(),
        Invitation {
            welcome: &first.welcome_envelope().unwrap(),
            roster: &[alice.leaf(), bob.leaf()],
        },
    )
    .unwrap();
    bob_store.install(&joined).unwrap();
    assert!(matches!(
        bob_store.stage(room, bob.leaf(), &bob.device, carol.add()),
        Err(SdkError::Policy)
    ));

    let second = alice_store
        .stage(room, alice.leaf(), &alice.device, carol.add())
        .unwrap();
    assert_eq!(
        bob_store.ingest(room, alice.leaf(), GroupAction::Update, &second.commit),
        Err(SdkError::Policy)
    );
    assert_eq!(bob_store.status(room), Ok((GroupStatus::Active, 1)));
    let mut modified: SignedControl =
        serde_json::from_slice(&serde_json::to_vec(&second.commit).unwrap()).unwrap();
    *modified.bytes.last_mut().unwrap() ^= 1;
    assert!(
        bob_store
            .ingest(room, alice.leaf(), carol.add(), &modified)
            .is_err()
    );
    assert_eq!(
        bob_store.ingest(room, alice.leaf(), carol.add(), &second.commit),
        Ok(ControlOutcome::Applied { epoch: 2 })
    );
    assert_eq!(
        bob_store.ingest(room, alice.leaf(), carol.add(), &second.commit),
        Ok(ControlOutcome::Duplicate)
    );
    assert_eq!(
        alice_store.confirm_local(room, second.id(), alice.leaf(), carol.add()),
        Ok(ControlOutcome::Applied { epoch: 2 })
    );
    let mut carol_store = GroupStore::new(&mut carol_db);
    let joined = NativeGroup::join(
        carol.prepared.take().unwrap(),
        carol.leaf(),
        Invitation {
            welcome: &second.welcome_envelope().unwrap(),
            roster: &[alice.leaf(), bob.leaf(), carol.leaf()],
        },
    )
    .unwrap();
    carol_store.install(&joined).unwrap();
    assert_eq!(carol_store.members(room).unwrap().len(), 3);

    let update = bob_store
        .stage(room, bob.leaf(), &bob.device, GroupAction::Update)
        .unwrap();
    let mut revoked_ledger = bob.ledger.clone();
    let standby = HybridSecret::generate().unwrap();
    let replacement = revoked_ledger
        .propose(
            Change::Add(device("Bob's replacement", &standby)),
            Authority::Root,
            &bob.root,
            None,
        )
        .unwrap();
    revoked_ledger.observe(replacement).unwrap();
    let revoke = revoked_ledger
        .propose(
            Change::Revoke(bob.proof.device()),
            Authority::Root,
            &bob.root,
            None,
        )
        .unwrap();
    revoked_ledger.observe(revoke).unwrap();
    let revoked = TrustedLeaf {
        leaf: &bob.proof,
        checkpoint: revoked_ledger.state().unwrap().checkpoint,
        ledger: &revoked_ledger,
    };
    assert_eq!(
        carol_store.ingest(room, revoked, GroupAction::Update, &update.commit),
        Err(SdkError::Policy)
    );
    for recipient in [&mut alice_store, &mut carol_store] {
        assert_eq!(
            recipient.ingest(room, bob.leaf(), GroupAction::Update, &update.commit),
            Ok(ControlOutcome::Applied { epoch: 3 })
        );
    }
    assert_eq!(
        bob_store.confirm_local(room, update.id(), bob.leaf(), GroupAction::Update),
        Ok(ControlOutcome::Applied { epoch: 3 })
    );

    let removal = GroupAction::Remove {
        member: bob.leaf().identity(),
    };
    let removed = alice_store
        .stage(room, alice.leaf(), &alice.device, removal)
        .unwrap();
    let mut old_bob = bob_store.load_active(room).unwrap();
    assert_eq!(
        bob_store.ingest(room, alice.leaf(), removal, &removed.commit),
        Ok(ControlOutcome::Removed { epoch: 4 })
    );
    assert_eq!(
        carol_store.ingest(room, alice.leaf(), removal, &removed.commit),
        Ok(ControlOutcome::Applied { epoch: 4 })
    );
    assert_eq!(
        alice_store.confirm_local(room, removed.id(), alice.leaf(), removal),
        Ok(ControlOutcome::Applied { epoch: 4 })
    );
    let future = alice_store
        .load_active(room)
        .unwrap()
        .encrypt(alice.leaf(), b"accepted epoch 4")
        .unwrap();
    let clear = carol_store
        .load_active(room)
        .unwrap()
        .receive(alice.leaf(), &future)
        .unwrap();
    assert_eq!(clear.projection_input().1, b"accepted epoch 4");
    assert!(old_bob.receive(alice.leaf(), &future).is_err());
    drop(bob_db);
    let mut bob_db = open(&bob_path);
    let mut bob_store = GroupStore::new(&mut bob_db);
    assert_eq!(bob_store.status(room), Ok((GroupStatus::Removed, 4)));
    assert!(matches!(
        bob_store.application_route(room, bob.leaf()),
        Err(SdkError::Policy)
    ));
    assert!(matches!(bob_store.load_active(room), Err(SdkError::Policy)));
    assert_eq!(
        bob_store.ingest(room, alice.leaf(), removal, &removed.commit),
        Ok(ControlOutcome::Duplicate)
    );

    assert!(matches!(
        alice_store.stage(room, alice.leaf(), &alice.device, bob.add()),
        Err(SdkError::Policy)
    ));
    bob.refresh_package();
    let back = alice_store
        .stage(room, alice.leaf(), &alice.device, bob.add())
        .unwrap();
    assert_eq!(
        carol_store.ingest(room, alice.leaf(), bob.add(), &back.commit),
        Ok(ControlOutcome::Applied { epoch: 5 })
    );
    assert_eq!(
        alice_store.confirm_local(room, back.id(), alice.leaf(), bob.add()),
        Ok(ControlOutcome::Applied { epoch: 5 })
    );
    assert_eq!(
        bob_store.rejoin(
            room,
            bob.prepared.take().unwrap(),
            bob.leaf(),
            Invitation {
                welcome: &back.welcome_envelope().unwrap(),
                roster: &[alice.leaf(), bob.leaf(), carol.leaf()],
            }
        ),
        Ok(5)
    );
    let mut restored_bob = bob_store.load_active(room).unwrap();
    assert!(restored_bob.receive(alice.leaf(), &future).is_err());
    let after_rejoin = alice_store
        .load_active(room)
        .unwrap()
        .encrypt(alice.leaf(), b"accepted epoch 5")
        .unwrap();
    assert_eq!(
        restored_bob
            .receive(alice.leaf(), &after_rejoin)
            .unwrap()
            .projection_input()
            .1,
        b"accepted epoch 5"
    );
    drop(bob_db);
    let mut bob_db = open(&bob_path);
    assert_eq!(
        GroupStore::new(&mut bob_db).status(room),
        Ok((GroupStatus::Active, 5))
    );
}

#[test]
fn group_competing_authenticated_commits_freeze_and_survive_reopen() {
    let directory = tempdir().unwrap();
    let path_a = directory.path().join("alice.sqlite3");
    let path_b = directory.path().join("bob.sqlite3");
    let (mut db_a, mut db_b) = (open(&path_a), open(&path_b));
    install(&mut db_a);
    install(&mut db_b);
    let mut alice = Member::new("Alice", 4);
    let mut bob = Member::new("Bob", 5);
    let mut a = GroupStore::new(&mut db_a);
    let mut b = GroupStore::new(&mut db_b);
    let anchor = a
        .install(&NativeGroup::create(alice.prepared.take().unwrap(), alice.leaf()).unwrap())
        .unwrap();
    let room = anchor.room;
    let invite = a
        .stage(room, alice.leaf(), &alice.device, bob.add())
        .unwrap();
    a.confirm_local(room, invite.id(), alice.leaf(), bob.add())
        .unwrap();
    b.install(
        &NativeGroup::join(
            bob.prepared.take().unwrap(),
            bob.leaf(),
            Invitation {
                welcome: &invite.welcome_envelope().unwrap(),
                roster: &[alice.leaf(), bob.leaf()],
            },
        )
        .unwrap(),
    )
    .unwrap();

    let branch_a = a
        .stage(room, alice.leaf(), &alice.device, GroupAction::Update)
        .unwrap();
    let branch_b = b
        .stage(room, bob.leaf(), &bob.device, GroupAction::Update)
        .unwrap();
    let wrong = SignedControl {
        bytes: branch_a.commit.bytes.clone(),
        authorization: branch_b.commit.authorization.clone(),
    };
    assert_eq!(
        b.ingest(room, alice.leaf(), GroupAction::Update, &wrong),
        Err(SdkError::Policy)
    );
    assert_eq!(b.status(room), Ok((GroupStatus::Active, 1)));
    assert_eq!(
        b.ingest(room, alice.leaf(), GroupAction::Update, &branch_a.commit),
        Ok(ControlOutcome::Conflict)
    );

    drop(db_b);
    let mut db_b = open(&path_b);
    let mut b = GroupStore::new(&mut db_b);
    assert_eq!(b.status(room), Ok((GroupStatus::Conflict, 1)));
    assert!(matches!(
        b.outgoing(room, branch_b.id()),
        Err(SdkError::Policy)
    ));
    assert_eq!(
        b.confirm_local(room, branch_b.id(), bob.leaf(), GroupAction::Update),
        Err(SdkError::Policy)
    );
    assert_eq!(
        b.ingest(room, alice.leaf(), GroupAction::Update, &branch_a.commit),
        Ok(ControlOutcome::Conflict)
    );

    assert_eq!(
        a.confirm_local(room, branch_a.id(), alice.leaf(), GroupAction::Update),
        Ok(ControlOutcome::Applied { epoch: 2 })
    );
    assert_eq!(
        a.ingest(room, bob.leaf(), GroupAction::Update, &branch_b.commit),
        Ok(ControlOutcome::Stale)
    );
}

#[test]
fn group_application_queue_and_mls_projection_commit_together() {
    let directory = tempdir().unwrap();
    let path_a = directory.path().join("alice.sqlite3");
    let path_b = directory.path().join("bob.sqlite3");
    let (mut db_a, mut db_b) = (open(&path_a), open(&path_b));
    install(&mut db_a);
    install(&mut db_b);
    let mut alice = Member::new("Alice", 6);
    let mut bob = Member::new("Bob", 7);
    let mut a = GroupStore::new(&mut db_a);
    let anchor = a
        .install(&NativeGroup::create(alice.prepared.take().unwrap(), alice.leaf()).unwrap())
        .unwrap();
    let room = anchor.room;
    let add = a
        .stage(room, alice.leaf(), &alice.device, bob.add())
        .unwrap();
    a.confirm_local(room, add.id(), alice.leaf(), bob.add())
        .unwrap();
    let welcome: WelcomeEnvelope =
        serde_json::from_slice(&serde_json::to_vec(&add.welcome_envelope().unwrap()).unwrap())
            .unwrap();
    GroupStore::new(&mut db_b)
        .install(
            &NativeGroup::join(
                bob.prepared.take().unwrap(),
                bob.leaf(),
                Invitation {
                    welcome: &welcome,
                    roster: &[alice.leaf(), bob.leaf()],
                },
            )
            .unwrap(),
        )
        .unwrap();
    let (old_mailbox, old_key) = a.application_route(room, alice.leaf()).unwrap();
    let (peer_mailbox, peer_key) = GroupStore::new(&mut db_b)
        .application_route(room, bob.leaf())
        .unwrap();
    assert_eq!(old_mailbox, peer_mailbox);
    assert!(old_key.as_slice() == peer_key.as_slice());
    assert!(old_mailbox != *old_key);

    let operation = text(11, "encrypted application");
    let packet: QueuedApplication = a
        .stage_application(room, alice.leaf(), &operation, test_carrier)
        .unwrap();
    let relay = packet.relay;
    assert_ne!(relay.0, packet.message.0);
    let built: Event = serde_json::from_slice(packet.bytes()).unwrap();
    built.verify().unwrap();
    let envelope: ApplicationEnvelope = serde_json::from_str(&built.content).unwrap();
    assert_ne!(
        relay.0,
        iskra_x_core::accounts::digest(envelope.ciphertext())
    );
    assert!(!built.content.contains("encrypted application"));
    assert_eq!(
        a.projection(room).unwrap().messages()[0].outgoing_status,
        Some(OutgoingStatus::Queued)
    );
    drop(db_a);
    let mut db_a = open(&path_a);
    let mut a = GroupStore::new(&mut db_a);
    let pending = a.pending_application(room, alice.leaf()).unwrap();
    assert_eq!(pending[0].bytes(), packet.bytes());
    assert_eq!(
        a.stage_application(room, alice.leaf(), &operation, |_| panic!("already staged"))
            .unwrap()
            .bytes(),
        packet.bytes()
    );
    assert!(
        !a.acknowledge_application(room, RelayEventId(packet.message.0))
            .unwrap()
    );

    db_b.execute_batch(
        "CREATE TEMP TRIGGER fail_group_inbox BEFORE INSERT ON native_group_app_seen
         BEGIN SELECT RAISE(ABORT, 'roll back group ratchet'); END;",
    )
    .unwrap();
    let mut b = GroupStore::new(&mut db_b);
    assert_eq!(
        b.ingest_application(alice.leaf(), &envelope),
        Err(SdkError::Storage)
    );
    assert!(b.projection(room).unwrap().messages().is_empty());
    db_b.execute_batch("DROP TRIGGER fail_group_inbox").unwrap();
    let mut b = GroupStore::new(&mut db_b);
    assert!(b.ingest_application(alice.leaf(), &envelope).unwrap());
    drop(db_b);
    let mut db_b = open(&path_b);
    let mut b = GroupStore::new(&mut db_b);
    assert!(!b.ingest_application(alice.leaf(), &envelope).unwrap());
    let bob_projection = b.projection(room).unwrap();
    assert_eq!(
        bob_projection.messages()[0].text,
        Some("encrypted application")
    );
    assert_eq!(
        bob_projection.messages()[0].reference.author.0,
        alice.leaf().identity().account
    );
    assert!(a.acknowledge_application(room, relay).unwrap());
    assert_eq!(
        a.projection(room).unwrap().messages()[0].outgoing_status,
        Some(OutgoingStatus::Sent)
    );

    let retiring = a
        .stage_application(
            room,
            alice.leaf(),
            &text(12, "superseded epoch"),
            test_carrier,
        )
        .unwrap();
    let old: Event = serde_json::from_slice(retiring.bytes()).unwrap();
    let old_envelope: ApplicationEnvelope = serde_json::from_str(&old.content).unwrap();
    let update = a
        .stage(room, alice.leaf(), &alice.device, GroupAction::Update)
        .unwrap();
    let envelope: CommitEnvelope =
        serde_json::from_slice(&serde_json::to_vec(&update.commit_envelope()).unwrap()).unwrap();
    assert_eq!(
        b.ingest_envelope(
            alice.leaf(),
            GroupAction::Remove {
                member: bob.leaf().identity()
            },
            &envelope
        ),
        Err(SdkError::Policy)
    );
    assert_eq!(
        b.ingest_envelope(alice.leaf(), GroupAction::Update, &envelope),
        Ok(ControlOutcome::Applied { epoch: 2 })
    );
    a.confirm_local(room, update.id(), alice.leaf(), GroupAction::Update)
        .unwrap();
    let (new_mailbox, new_key) = a.application_route(room, alice.leaf()).unwrap();
    let (peer_mailbox, peer_key) = b.application_route(room, bob.leaf()).unwrap();
    assert_eq!(new_mailbox, peer_mailbox);
    assert!(new_key.as_slice() == peer_key.as_slice());
    assert_ne!(old_mailbox, new_mailbox);
    assert!(old_key.as_slice() != new_key.as_slice());
    assert!(
        a.pending_application(room, alice.leaf())
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        a.projection(room).unwrap().messages()[1].outgoing_status,
        Some(OutgoingStatus::Failed)
    );
    assert!(!a.acknowledge_application(room, retiring.relay).unwrap());
    assert_eq!(
        b.ingest_application(alice.leaf(), &old_envelope),
        Err(SdkError::Policy)
    );
}
