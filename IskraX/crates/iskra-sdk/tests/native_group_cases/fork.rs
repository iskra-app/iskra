use iskra_x_core::{
    accounts::{HybridSecret, native_fork::ForkEvidence},
    native_mls::NativeMlsError,
};
use rusqlite::params;

use super::*;

struct Pair {
    alice: Member,
    bob: Member,
    anchor: iskra_x_core::native_mls::group::GroupAnchor,
    stale_owner: Ledger,
}

fn pair(a: &mut GroupStore<'_>, b: &mut GroupStore<'_>) -> Pair {
    let mut alice = Member::new("Alice", 41);
    let mut bob = Member::new("Bob", 42);
    let stale_owner = alice.ledger.clone();
    let spare = HybridSecret::generate().unwrap();
    let advance = alice
        .ledger
        .propose(
            Change::Add(device("spare", &spare)),
            Authority::Root,
            &alice.root,
            None,
        )
        .unwrap();
    alice.ledger.observe(advance).unwrap();
    alice.refresh_package();
    let created = NativeGroup::create(alice.prepared.take().unwrap(), alice.leaf()).unwrap();
    let anchor = a.install(&created).unwrap();
    let invitation = a
        .stage(anchor.room, alice.leaf(), &alice.device, bob.add())
        .unwrap();
    a.confirm_local(anchor.room, invitation.id(), alice.leaf(), bob.add())
        .unwrap();
    b.install(
        &NativeGroup::join(
            bob.prepared.take().unwrap(),
            bob.leaf(),
            Invitation {
                welcome: &invitation.welcome_envelope().unwrap(),
                roster: &[alice.leaf(), bob.leaf()],
            },
        )
        .unwrap(),
    )
    .unwrap();
    Pair {
        alice,
        bob,
        anchor,
        stale_owner,
    }
}

#[test]
fn owner_replaces_only_the_recorded_fork_and_keeps_old_history() {
    let directory = tempdir().unwrap();
    let source = directory.path().join("fork-owner.sqlite3");
    let other = directory.path().join("fork-member.sqlite3");
    let (mut owner_db, mut other_db) = (open(&source), open(&other));
    install(&mut owner_db);
    install(&mut other_db);
    let mut owner = GroupStore::new(&mut owner_db);
    let mut member = GroupStore::new(&mut other_db);
    let Pair {
        alice,
        bob,
        anchor,
        stale_owner,
    } = pair(&mut owner, &mut member);
    let room = anchor.room;

    let archive_text = owner
        .stage_application(room, alice.leaf(), &text(51, "Prior history"), test_carrier)
        .unwrap();
    assert!(
        owner
            .acknowledge_application(room, archive_text.relay)
            .unwrap()
    );
    let queued = owner
        .stage_application(
            room,
            alice.leaf(),
            &text(52, "Queued before fork"),
            test_carrier,
        )
        .unwrap();
    let old_route = owner.application_route(room, alice.leaf()).unwrap();
    let branch_a = owner
        .stage(room, alice.leaf(), &alice.device, GroupAction::Update)
        .unwrap();
    let branch_b = member
        .stage(room, bob.leaf(), &bob.device, GroupAction::Update)
        .unwrap();
    assert_eq!(
        owner.ingest(room, bob.leaf(), GroupAction::Update, &branch_b.commit),
        Ok(ControlOutcome::Conflict)
    );
    assert_eq!(
        member.ingest(room, alice.leaf(), GroupAction::Update, &branch_a.commit),
        Ok(ControlOutcome::Conflict)
    );
    let evidence = owner.fork_evidence(room).unwrap().unwrap();
    let mut expected = [branch_a.id(), branch_b.id()];
    expected.sort_unstable();
    assert_eq!(evidence.contenders(), expected);
    assert_eq!(evidence.source(), anchor);
    assert_eq!(evidence.epoch(), 1);
    assert_eq!(member.fork_evidence(room).unwrap(), Some(evidence));
    let current = alice.ledger.state().unwrap().checkpoint;
    assert!(matches!(
        member.recover_frozen(evidence, current, &alice.ledger, &alice.device),
        Err(SdkError::Policy)
    ));

    assert_eq!(
        owner
            .db
            .pragma_query_value(None, "secure_delete", |row| row.get::<_, bool>(0)),
        Ok(true)
    );

    drop(owner_db);
    let mut owner_db = open(&source);
    let mut owner = GroupStore::new(&mut owner_db);
    assert_eq!(owner.status(room), Ok((GroupStatus::Conflict, 1)));
    assert!(matches!(
        owner.application_route(room, alice.leaf()),
        Err(SdkError::Policy)
    ));
    assert!(!owner.acknowledge_application(room, queued.relay).unwrap());
    assert!(
        owner
            .projection(room)
            .unwrap()
            .known_message(archive_text.message)
            .is_some()
    );
    assert!(
        owner
            .projection(room)
            .unwrap()
            .known_message(queued.message)
            .is_some()
    );
    let stored_lengths = owner.db.query_row(
        "SELECT length(state), (SELECT count(*) FROM native_group_outbox),
                (SELECT count(*) FROM native_group_app_outbox) FROM native_group_states WHERE room=?1",
        [&room.0[..]],
        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?)),
    ).unwrap();
    assert_eq!(stored_lengths, (0, 0, 0));
    let mut wrong = serde_json::to_value(evidence).unwrap();
    wrong["epoch"] = serde_json::json!(2);
    let wrong: ForkEvidence = serde_json::from_value(wrong).unwrap();
    assert!(matches!(
        owner.recover_frozen(wrong, current, &alice.ledger, &alice.device),
        Err(SdkError::Policy)
    ));
    assert!(matches!(
        owner.recover_frozen(
            evidence,
            stale_owner.state().unwrap().checkpoint,
            &stale_owner,
            &alice.device
        ),
        Err(SdkError::Policy)
    ));
    assert!(matches!(
        owner.recover_frozen(evidence, current, &alice.ledger, &bob.device),
        Err(SdkError::Policy)
    ));
    assert!(owner.fork_recovery(room).unwrap().is_none());
    owner
        .db
        .execute_batch(
            "CREATE TEMP TRIGGER block_recovery BEFORE UPDATE ON native_group_forks
         BEGIN SELECT RAISE(FAIL, 'test atomic rollback'); END;",
        )
        .unwrap();
    assert!(
        owner
            .recover_frozen(evidence, current, &alice.ledger, &alice.device)
            .is_err()
    );
    assert_eq!(
        owner
            .db
            .query_row("SELECT count(*) FROM native_group_states", [], |row| row
                .get::<_, i64>(0)),
        Ok(1)
    );
    owner
        .db
        .execute_batch("DROP TRIGGER block_recovery")
        .unwrap();

    let proof = owner
        .recover_frozen(evidence, current, &alice.ledger, &alice.device)
        .unwrap();
    let replacement = proof.replacement();
    assert_ne!(replacement.room, room);
    assert_eq!(replacement.owner, anchor.owner);
    assert_eq!(owner.status(replacement.room), Ok((GroupStatus::Active, 0)));
    assert_ne!(proof.replacement_key_package(), alice.package);
    let fresh_leaf = proof
        .verify(evidence, replacement, current, &alice.ledger)
        .unwrap();
    let fresh = TrustedLeaf {
        leaf: &fresh_leaf,
        checkpoint: current,
        ledger: &alice.ledger,
    };
    assert_ne!(
        owner
            .application_route(replacement.room, fresh)
            .unwrap()
            .1
            .as_ref(),
        old_route.1.as_ref()
    );
    assert!(
        owner
            .projection(replacement.room)
            .unwrap()
            .known_message(archive_text.message)
            .is_none()
    );
    let fresh_message = owner
        .stage_application(
            replacement.room,
            fresh,
            &text(53, "Fresh conversation"),
            test_carrier,
        )
        .unwrap();
    assert!(
        owner
            .projection(replacement.room)
            .unwrap()
            .known_message(fresh_message.message)
            .is_some()
    );
    assert!(matches!(
        proof.verify(evidence, anchor, current, &alice.ledger),
        Err(NativeMlsError::Authority)
    ));
    assert_eq!(
        owner
            .recover_frozen(evidence, current, &alice.ledger, &alice.device)
            .unwrap()
            .replacement(),
        replacement
    );
    drop(owner_db);
    let mut reopened = open(&source);
    let reopened = GroupStore::new(&mut reopened);
    assert_eq!(
        reopened.fork_recovery(room).unwrap().unwrap().replacement(),
        replacement
    );
    assert!(
        reopened
            .projection(room)
            .unwrap()
            .known_message(archive_text.message)
            .is_some()
    );
}

#[test]
fn v8_freeze_migration_keeps_only_validated_local_evidence_and_never_thaws() {
    let directory = tempdir().unwrap();
    for keep_local in [true, false] {
        let source = directory.path().join(format!("owner-{keep_local}.sqlite3"));
        let other = directory
            .path()
            .join(format!("member-{keep_local}.sqlite3"));
        let (mut owner_db, mut other_db) = (open(&source), open(&other));
        install(&mut owner_db);
        install(&mut other_db);
        let mut owner = GroupStore::new(&mut owner_db);
        let mut member = GroupStore::new(&mut other_db);
        let Pair {
            alice, bob, anchor, ..
        } = pair(&mut owner, &mut member);
        let room = anchor.room;
        let local = owner
            .stage(room, alice.leaf(), &alice.device, GroupAction::Update)
            .unwrap();
        let remote = member
            .stage(room, bob.leaf(), &bob.device, GroupAction::Update)
            .unwrap();
        let (old_state, old_packet, old_candidate) = owner
            .db
            .query_row(
                "SELECT s.state,o.packet,o.candidate FROM native_group_states s
             JOIN native_group_outbox o ON o.room=s.room AND o.epoch=s.epoch WHERE s.room=?1",
                [&room.0[..]],
                |row| {
                    Ok((
                        row.get::<_, Vec<u8>>(0)?,
                        row.get::<_, Vec<u8>>(1)?,
                        row.get::<_, Vec<u8>>(2)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(
            owner.ingest(room, bob.leaf(), GroupAction::Update, &remote.commit),
            Ok(ControlOutcome::Conflict)
        );
        let captured = owner.fork_evidence(room).unwrap().unwrap();

        // Recreate the exact v8 durable shape: verified remote digest and
        // frozen source keys, with the local staged row in the complete case.
        store::drop_forks_for_migration_test(owner.db).unwrap();
        owner
            .db
            .execute(
                "UPDATE native_group_states SET state=?1 WHERE room=?2",
                params![old_state, &room.0[..]],
            )
            .unwrap();
        if keep_local {
            owner
                .db
                .execute(
                    "INSERT INTO native_group_outbox VALUES(?1,1,?2,?3,?4)",
                    params![&room.0[..], &local.id()[..], old_packet, old_candidate],
                )
                .unwrap();
        }
        let migration = owner.db.transaction().unwrap();
        store::migrate_forks(&migration).unwrap();
        migration.commit().unwrap();
        assert_eq!(owner.status(room), Ok((GroupStatus::Conflict, 1)));
        assert_eq!(
            owner.fork_evidence(room).unwrap(),
            keep_local.then_some(captured)
        );
        assert_eq!(
            owner.db.query_row(
                "SELECT length(state) FROM native_group_states WHERE room=?1",
                [&room.0[..]],
                |row| row.get::<_, i64>(0)
            ),
            Ok(0)
        );
        assert!(owner.projection(room).is_ok());
        if !keep_local {
            assert!(matches!(
                owner.recover_frozen(
                    captured,
                    alice.ledger.state().unwrap().checkpoint,
                    &alice.ledger,
                    &alice.device
                ),
                Err(SdkError::Policy)
            ));
        }
    }
}

#[test]
fn competing_remote_controls_in_one_snapshot_freeze_before_epoch_selection() {
    let directory = tempdir().unwrap();
    let mut owner_db = open(&directory.path().join("batch-owner.sqlite3"));
    let mut member_db = open(&directory.path().join("batch-member.sqlite3"));
    install(&mut owner_db);
    install(&mut member_db);
    let mut owner = GroupStore::new(&mut owner_db);
    let mut member = GroupStore::new(&mut member_db);
    let Pair { alice, anchor, .. } = pair(&mut owner, &mut member);
    let active = owner.load_active(anchor.room).unwrap();
    let (_, first) = active
        .prepare(alice.leaf(), &alice.device, GroupAction::Update)
        .unwrap();
    let (_, second) = active
        .prepare(alice.leaf(), &alice.device, GroupAction::Update)
        .unwrap();
    let first_envelope = first.commit_envelope();
    let second_envelope = second.commit_envelope();
    let routed = |envelope| store::RoutedGroupControl {
        actor: alice.leaf(),
        action: GroupAction::Update,
        envelope,
    };
    assert!(
        !member
            .freeze_competing_controls(
                anchor.room,
                &[routed(&first_envelope), routed(&first_envelope)],
            )
            .unwrap()
    );
    assert_eq!(
        member.status(anchor.room).unwrap(),
        (GroupStatus::Active, 1)
    );
    assert!(
        member
            .freeze_competing_controls(
                anchor.room,
                &[routed(&second_envelope), routed(&first_envelope)],
            )
            .unwrap()
    );
    let mut expected = [first.id(), second.id()];
    expected.sort_unstable();
    let evidence = member.fork_evidence(anchor.room).unwrap().unwrap();
    assert_eq!(evidence.contenders(), expected);
    assert_eq!(
        member.status(anchor.room).unwrap(),
        (GroupStatus::Conflict, 1)
    );
    assert!(member.load_active(anchor.room).is_err());
    assert!(member.active_anchor(anchor.room).is_err());
}
