use std::{
    net::{TcpListener, TcpStream},
    path::Path,
    sync::Arc,
    thread::JoinHandle,
    time::Duration,
};

use iskra_x_core::{
    accounts::{
        HybridSecret,
        native_leaf::{AuthorizedLeaf, BasicIdentity, LeafAttestation},
        pairing::PreparedLeaf,
        registry::{Authority, Change as AccountChange, Device, DeviceRole, Ledger},
    },
    messages::{ConversationId, EventId, MessageAction, MessageOperation},
    native_mls::group::{GroupAction, Invitation, NativeGroup, TrustedLeaf},
    organization_sync::{Change, Merged},
};
use iskra_x_sdk::{
    PinnedTls, RelayFailure, SdkError, Store, SystemClock,
    native_delivery::{PROVISIONAL_GROUP_APPLICATION_KIND, seal_group_application},
    native_groups::{
        ControlOutcome, GroupStatus,
        organization_sync_transport::{OrganizationPoll, OrganizationTransportError},
    },
};
use nostr::prelude::{Event, EventBuilder, FinalizeEvent, Keys, Tag, Timestamp};
use rusqlite::Connection;
use rustls::{
    RootCertStore, ServerConfig, ServerConnection, StreamOwned, pki_types::PrivatePkcs8KeyDer,
};
use serde_json::{Value, json};
use tempfile::tempdir;
use tungstenite::{Message, WebSocket};

const KEY: [u8; 32] = [41; 32];
const UNRESOLVED: ConversationId = ConversationId([42; 32]);

fn device(name: &str, key: &HybridSecret, role: DeviceRole) -> Device {
    Device {
        label: name.into(),
        key: key.public_key().clone(),
        role,
    }
}

fn prepared(key: &HybridSecret, ledger: &Ledger) -> (PreparedLeaf, Vec<u8>, AuthorizedLeaf) {
    let prepared = PreparedLeaf::generate(key).unwrap();
    let bytes = prepared.key_package().unwrap();
    let floor = ledger.state().unwrap().checkpoint;
    let leaf = LeafAttestation::issue(floor, key, BasicIdentity::Device, &bytes, ledger)
        .unwrap()
        .verify(floor, &bytes, ledger)
        .unwrap();
    (prepared, bytes, leaf)
}

fn fixture_db(path: &Path) -> Connection {
    let connection = Connection::open(path).unwrap();
    let key = hex::encode(KEY);
    connection
        .execute_batch(&format!(
            "PRAGMA key = \"x'{key}'\"; PRAGMA FOREIGN_KEYS=ON;"
        ))
        .unwrap();
    assert!(
        !connection
            .query_row("PRAGMA cipher_version", [], |row| row.get::<_, String>(0))
            .unwrap()
            .is_empty()
    );
    connection
}

fn draft(value: &str) -> Change {
    Change::Draft {
        room: UNRESOLVED,
        text: Some(value.into()),
    }
}

#[test]
fn v10_store_reopens_v9_groups_and_commits_org_snapshots_and_mls_together() {
    let directory = tempdir().unwrap();
    let path_a = directory.path().join("desktop.sqlite3");
    let path_b = directory.path().join("phone.sqlite3");
    let root = HybridSecret::generate().unwrap();
    let key_a = HybridSecret::generate().unwrap();
    let key_b = HybridSecret::generate().unwrap();
    let mut ledger = Ledger::new(
        &root,
        [43; 32],
        device("Desktop", &key_a, DeviceRole::Manager),
    )
    .unwrap();
    let add = ledger
        .propose(
            AccountChange::Add(device("Phone", &key_b, DeviceRole::Member)),
            Authority::Root,
            &root,
            None,
        )
        .unwrap();
    ledger.observe(add).unwrap();
    let head = ledger.state().unwrap().checkpoint;
    let (a_package, _, a_leaf) = prepared(&key_a, &ledger);
    let (b_package, b_wire, b_leaf) = prepared(&key_b, &ledger);
    let a = TrustedLeaf {
        leaf: &a_leaf,
        checkpoint: head,
        ledger: &ledger,
    };
    let b = TrustedLeaf {
        leaf: &b_leaf,
        checkpoint: head,
        ledger: &ledger,
    };
    let initial = NativeGroup::create(a_package, a).unwrap();
    let (group_a, invite) = initial
        .prepare(
            a,
            &key_a,
            GroupAction::Add {
                leaf: b,
                package: &b_wire,
            },
        )
        .unwrap();
    let anchor = group_a.anchor();
    let room = anchor.room;
    let group_b = NativeGroup::join(
        b_package,
        b,
        Invitation {
            welcome: &invite.welcome_envelope().unwrap(),
            roster: &[a, b],
        },
    )
    .unwrap();
    let mut desktop = Store::open(&path_a, &KEY, SystemClock).unwrap();
    desktop.native_groups().install(&group_a).unwrap();
    drop(desktop);
    let v9 = fixture_db(&path_a);
    v9.execute_batch(
        "DROP TABLE IF EXISTS native_group_contact_cards; DROP TABLE IF EXISTS native_group_network;
         DROP TABLE native_organization_sync_ack; DROP TABLE native_organization_sync_carrier;
         DROP TABLE native_organization_sync_outbox; DROP TABLE native_organization_sync_inbox;
         DROP TABLE native_organization_sync; PRAGMA user_version=9;",
    )
    .unwrap();
    drop(v9);

    let mut desktop = Store::open(&path_a, &KEY, SystemClock).unwrap();
    desktop
        .native_groups()
        .enable_organization_sync(room, a)
        .unwrap();
    let mut phone = Store::open(&path_b, &KEY, SystemClock).unwrap();
    phone.native_groups().install(&group_b).unwrap();
    phone
        .native_groups()
        .enable_organization_sync(room, b)
        .unwrap();

    let staged = desktop
        .native_groups()
        .stage_organization_sync(room, a, [44; 32], draft("Наблюдаемый черновик"))
        .unwrap();
    let envelope = staged.envelope().unwrap();
    let second = desktop
        .native_groups()
        .stage_organization_sync(room, a, [44; 32], draft("Наблюдаемый черновик"))
        .unwrap();
    assert_eq!(staged.bytes(), second.bytes());
    assert!(matches!(
        desktop
            .native_groups()
            .stage_organization_sync(room, a, [44; 32], draft("different")),
        Err(SdkError::OperationConflict)
    ));
    let chat = MessageOperation::new(
        [45; 32],
        1,
        MessageAction::Text {
            text: "Ordinary chat".into(),
            reply_to: None,
        },
    )
    .unwrap();
    assert!(matches!(
        desktop
            .native_groups()
            .stage_application(room, a, &chat, |_| panic!("dedicated sync room")),
        Err(SdkError::Policy)
    ));
    assert_eq!(
        phone.native_groups().ingest_application(a, &envelope),
        Err(SdkError::Policy)
    );
    drop(desktop);
    let mut desktop = Store::open(&path_a, &KEY, SystemClock).unwrap();
    let outstanding = desktop
        .native_groups()
        .pending_organization_sync(room, a)
        .unwrap();
    assert_eq!(outstanding[0].bytes(), staged.bytes());

    drop(phone);
    let connection = fixture_db(&path_b);
    connection
        .execute_batch(
            "CREATE TRIGGER stop_sync BEFORE INSERT ON native_organization_sync_inbox
         BEGIN SELECT RAISE(ABORT, 'organization synchronization rollback'); END;",
        )
        .unwrap();
    drop(connection);
    let mut phone = Store::open(&path_b, &KEY, SystemClock).unwrap();
    assert_eq!(
        phone
            .native_groups()
            .receive_organization_sync(b, a, &envelope),
        Err(SdkError::Storage)
    );
    assert!(
        phone
            .native_groups()
            .organization_sync(room, b)
            .unwrap()
            .preferences(UNRESOLVED)
            .draft
            .is_none()
    );
    drop(phone);
    let connection = fixture_db(&path_b);
    connection.execute_batch("DROP TRIGGER stop_sync").unwrap();
    drop(connection);
    let mut phone = Store::open(&path_b, &KEY, SystemClock).unwrap();
    assert_eq!(
        phone
            .native_groups()
            .receive_organization_sync(b, a, &envelope),
        Ok(Merged::Applied)
    );
    drop(phone);
    let mut phone = Store::open(&path_b, &KEY, SystemClock).unwrap();
    assert_eq!(
        phone
            .native_groups()
            .receive_organization_sync(b, a, &envelope),
        Ok(Merged::Duplicate)
    );
    assert_eq!(
        phone
            .native_groups()
            .organization_sync(room, b)
            .unwrap()
            .preferences(UNRESOLVED)
            .draft,
        Some("Наблюдаемый черновик")
    );
    assert!(matches!(
        phone.native_preferences(UNRESOLVED),
        Err(SdkError::UnknownRoom)
    ));

    let unresolved_event = EventId([46; 32]);
    let read = desktop
        .native_groups()
        .stage_organization_sync(
            room,
            a,
            [47; 32],
            Change::ReadAnchor {
                room: UNRESOLVED,
                message: Some(unresolved_event),
            },
        )
        .unwrap();
    assert_eq!(
        phone
            .native_groups()
            .receive_organization_sync(b, a, &read.envelope().unwrap()),
        Ok(Merged::Applied)
    );
    assert_eq!(
        phone
            .native_groups()
            .organization_sync(room, b)
            .unwrap()
            .preferences(UNRESOLVED)
            .read_anchor,
        Some(unresolved_event)
    );
    assert!(matches!(
        phone.native_preferences(UNRESOLVED),
        Err(SdkError::UnknownRoom)
    ));

    let update = desktop
        .native_groups()
        .stage(room, a, &key_a, GroupAction::Update)
        .unwrap();
    desktop
        .native_groups()
        .confirm_local(room, update.id(), a, GroupAction::Update)
        .unwrap();
    phone
        .native_groups()
        .ingest_envelope(a, GroupAction::Update, &update.commit_envelope())
        .unwrap();
    assert!(
        desktop
            .native_groups()
            .pending_organization_sync(room, a)
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        desktop.native_groups().stage_organization_sync(
            room,
            a,
            [44; 32],
            draft("Наблюдаемый черновик")
        ),
        Err(SdkError::Policy)
    ));
    assert_eq!(
        phone
            .native_groups()
            .organization_sync(room, b)
            .unwrap()
            .preferences(UNRESOLVED)
            .draft,
        Some("Наблюдаемый черновик")
    );
}

#[test]
fn designated_settings_rooms_reject_foreign_adds_and_rejoins_without_blocking_ordinary_groups() {
    let dir = tempdir().unwrap();
    let root = HybridSecret::generate().unwrap();
    let desktop = HybridSecret::generate().unwrap();
    let phone = HybridSecret::generate().unwrap();
    let mut ledger = Ledger::new(
        &root,
        [93; 32],
        device("Desktop", &desktop, DeviceRole::Manager),
    )
    .unwrap();
    let add = ledger
        .propose(
            AccountChange::Add(device("Phone", &phone, DeviceRole::Member)),
            Authority::Root,
            &root,
            None,
        )
        .unwrap();
    ledger.observe(add).unwrap();
    let head = ledger.state().unwrap().checkpoint;
    let (a_package, _, a_leaf) = prepared(&desktop, &ledger);
    let (b_package, b_wire, b_leaf) = prepared(&phone, &ledger);
    let a = TrustedLeaf {
        leaf: &a_leaf,
        checkpoint: head,
        ledger: &ledger,
    };
    let b = TrustedLeaf {
        leaf: &b_leaf,
        checkpoint: head,
        ledger: &ledger,
    };

    let outsider_root = HybridSecret::generate().unwrap();
    let outsider_key = HybridSecret::generate().unwrap();
    let outsider_ledger = Ledger::new(
        &outsider_root,
        [94; 32],
        device("Other account", &outsider_key, DeviceRole::Manager),
    )
    .unwrap();
    let (_, outsider_wire, outsider_leaf) = prepared(&outsider_key, &outsider_ledger);
    let outsider = TrustedLeaf {
        leaf: &outsider_leaf,
        checkpoint: outsider_ledger.state().unwrap().checkpoint,
        ledger: &outsider_ledger,
    };
    let foreign_add = GroupAction::Add {
        leaf: outsider,
        package: &outsider_wire,
    };

    let mut a_store = Store::open(&dir.path().join("desktop"), &KEY, SystemClock).unwrap();
    let mut b_store = Store::open(&dir.path().join("phone"), &KEY, SystemClock).unwrap();
    let mut a_db = a_store.native_groups();
    let mut b_db = b_store.native_groups();
    let group = NativeGroup::create(a_package, a).unwrap();
    let room = a_db.install(&group).unwrap().room;
    a_db.enable_organization_sync(room, a).unwrap();
    assert!(matches!(
        a_db.stage(room, a, &desktop, foreign_add),
        Err(SdkError::Policy)
    ));
    let same_root_add = GroupAction::Add {
        leaf: b,
        package: &b_wire,
    };
    let packet = a_db.stage(room, a, &desktop, same_root_add).unwrap();
    assert_eq!(
        a_db.confirm_local(room, packet.id(), a, same_root_add),
        Ok(ControlOutcome::Applied { epoch: 1 })
    );
    let (a_joined, packet) = group.prepare(a, &desktop, same_root_add).unwrap();
    let welcome = packet.welcome_envelope().unwrap();
    let b_group = NativeGroup::join(
        b_package,
        b,
        Invitation {
            welcome: &welcome,
            roster: &[a, b],
        },
    )
    .unwrap();
    b_db.install(&b_group).unwrap();
    b_db.enable_organization_sync(room, b).unwrap();

    // A pre-upgrade peer with the same MLS state still treats the room as an ordinary chat.
    let mut old_store = Store::open(&dir.path().join("old-client"), &KEY, SystemClock).unwrap();
    let mut old_db = old_store.native_groups();
    old_db.install(&group).unwrap();
    let staged = old_db.stage(room, a, &desktop, foreign_add).unwrap();
    assert_eq!(
        old_db.enable_organization_sync(room, a),
        Err(SdkError::Policy)
    );
    assert_eq!(
        old_db.confirm_local(room, staged.id(), a, foreign_add),
        Ok(ControlOutcome::Applied { epoch: 1 })
    );
    assert!(old_db.members(room).unwrap().contains(&outsider.identity()));

    let (_, foreign_packet) = a_joined.prepare(a, &desktop, foreign_add).unwrap();
    assert_eq!(
        b_db.ingest_envelope(a, foreign_add, &foreign_packet.commit_envelope()),
        Err(SdkError::Policy)
    );
    assert_eq!(b_db.status(room), Ok((GroupStatus::Active, 1)));

    let remove = GroupAction::Remove {
        member: b.identity(),
    };
    let (a_after_removal, packet) = a_joined.prepare(a, &desktop, remove).unwrap();
    assert_eq!(
        b_db.ingest_envelope(a, remove, &packet.commit_envelope()),
        Ok(ControlOutcome::Removed { epoch: 2 })
    );

    let (legacy_group, _) = a_after_removal.prepare(a, &desktop, foreign_add).unwrap();
    let (b_package, b_wire, b_leaf) = prepared(&phone, &ledger);
    let b = TrustedLeaf { leaf: &b_leaf, ..b };
    let (_, mixed) = legacy_group
        .prepare(
            a,
            &desktop,
            GroupAction::Add {
                leaf: b,
                package: &b_wire,
            },
        )
        .unwrap();
    let welcome = mixed.welcome_envelope().unwrap();
    assert_eq!(
        b_db.rejoin(
            room,
            b_package,
            b,
            Invitation {
                welcome: &welcome,
                roster: &[a, b, outsider]
            }
        ),
        Err(SdkError::Policy)
    );
    assert_eq!(b_db.status(room), Ok((GroupStatus::Removed, 2)));

    let (b_package, b_wire, b_leaf) = prepared(&phone, &ledger);
    let b = TrustedLeaf { leaf: &b_leaf, ..b };
    let (_, restored) = a_after_removal
        .prepare(
            a,
            &desktop,
            GroupAction::Add {
                leaf: b,
                package: &b_wire,
            },
        )
        .unwrap();
    let welcome = restored.welcome_envelope().unwrap();
    assert_eq!(
        b_db.rejoin(
            room,
            b_package,
            b,
            Invitation {
                welcome: &welcome,
                roster: &[a, b]
            }
        ),
        Ok(3)
    );
    assert_eq!(b_db.status(room), Ok((GroupStatus::Active, 3)));
    assert_eq!(b_db.members(room).unwrap().len(), 2);
}

#[test]
fn second_device_merges_settings_written_before_its_admission_without_reissuing_winners() {
    let dir = tempdir().unwrap();
    let root = HybridSecret::generate().unwrap();
    let desktop = HybridSecret::generate().unwrap();
    let phone = HybridSecret::generate().unwrap();
    let mut ledger = Ledger::new(
        &root,
        [100; 32],
        device("Desktop", &desktop, DeviceRole::Manager),
    )
    .unwrap();
    let add = ledger
        .propose(
            AccountChange::Add(device("Phone", &phone, DeviceRole::Member)),
            Authority::Root,
            &root,
            None,
        )
        .unwrap();
    ledger.observe(add).unwrap();
    let checkpoint = ledger.state().unwrap().checkpoint;
    let (a_prep, _, a_leaf) = prepared(&desktop, &ledger);
    let (b_prep, b_wire, b_leaf) = prepared(&phone, &ledger);
    let leaf = |leaf| TrustedLeaf {
        leaf,
        checkpoint,
        ledger: &ledger,
    };
    let (a, b) = (leaf(&a_leaf), leaf(&b_leaf));
    let desktop_path = dir.path().join("desktop");
    let phone_path = dir.path().join("phone");
    let mut desktop_store = Store::open(&desktop_path, &KEY, SystemClock).unwrap();
    let mut phone_store = Store::open(&phone_path, &KEY, SystemClock).unwrap();
    let mut a_db = desktop_store.native_groups();
    let group = NativeGroup::create(a_prep, a).unwrap();
    let room = a_db.install(&group).unwrap().room;
    a_db.enable_organization_sync(room, a).unwrap();
    let folder = [109; 32];
    let event = EventId([110; 32]);
    let changes = [
        draft("Pre-admission draft"),
        Change::Favorite {
            room: UNRESOLVED,
            message: event,
            present: true,
        },
        Change::Favorite {
            room: UNRESOLVED,
            message: event,
            present: false,
        },
        Change::Folder {
            id: folder,
            name: None,
        },
        Change::Folder {
            id: folder,
            name: Some("Retired forever".into()),
        },
    ];
    let mut first = None;
    for (token, change) in (101..).zip(changes) {
        let packet = a_db
            .stage_organization_sync(room, a, [token; 32], change)
            .unwrap();
        if first.is_none() {
            first = Some(packet.envelope().unwrap());
        }
    }
    let staged = GroupAction::Add {
        leaf: b,
        package: &b_wire,
    };
    let join = a_db.stage(room, a, &desktop, staged).unwrap();
    a_db.confirm_local(room, join.id(), a, staged).unwrap();
    let welcome = join.welcome_envelope().unwrap();
    let phone_group = NativeGroup::join(
        b_prep,
        b,
        Invitation {
            welcome: &welcome,
            roster: &[a, b],
        },
    )
    .unwrap();
    let mut b_db = phone_store.native_groups();
    b_db.install(&phone_group).unwrap();
    b_db.enable_organization_sync(room, b).unwrap();
    assert_eq!(
        b_db.receive_organization_sync(b, a, &first.unwrap()),
        Err(SdkError::Policy)
    );

    let local_room = ConversationId([111; 32]);
    b_db.stage_organization_sync(
        room,
        b,
        [112; 32],
        Change::Archive {
            room: local_room,
            archived: true,
        },
    )
    .unwrap();
    let request = [113; 32];
    let packet = a_db
        .stage_organization_snapshot(room, a, b.identity(), request)
        .unwrap();
    assert_eq!(packet.epoch, 1);
    let envelope = packet.envelope().unwrap();
    assert_eq!(
        b_db.receive_organization_sync(b, a, &envelope),
        Err(SdkError::InvalidRequest)
    );
    assert_eq!(
        b_db.receive_organization_snapshot(b, a, [114; 32], &envelope),
        Err(SdkError::InvalidRequest)
    );
    assert_eq!(
        b_db.organization_sync(room, b)
            .unwrap()
            .preferences(UNRESOLVED)
            .draft,
        None
    );
    assert_eq!(
        b_db.receive_organization_snapshot(b, a, request, &envelope),
        Ok(Merged::Applied)
    );

    drop(desktop_store);
    drop(phone_store);
    let mut desktop_store = Store::open(&desktop_path, &KEY, SystemClock).unwrap();
    let mut phone_store = Store::open(&phone_path, &KEY, SystemClock).unwrap();
    let mut a_db = desktop_store.native_groups();
    let mut b_db = phone_store.native_groups();
    assert_eq!(
        a_db.stage_organization_snapshot(room, a, b.identity(), request)
            .unwrap()
            .bytes(),
        packet.bytes()
    );
    assert_eq!(
        b_db.receive_organization_snapshot(b, a, request, &envelope),
        Ok(Merged::Duplicate)
    );
    assert!(
        b_db.receive_organization_snapshot(b, a, [114; 32], &envelope)
            .is_err()
    );
    let a_state = a_db.organization_sync(room, a).unwrap();
    let b_state = b_db.organization_sync(room, b).unwrap();
    assert_eq!(
        b_state.preferences(UNRESOLVED).draft,
        Some("Pre-admission draft")
    );
    assert!(b_state.preferences(local_room).archived);
    assert!(!b_state.favorite(UNRESOLVED, event));
    assert!(b_state.folder_name(folder).is_none());
    let a_rows: Value = serde_json::from_slice(&a_state.snapshot().unwrap()).unwrap();
    let b_rows: Value = serde_json::from_slice(&b_state.snapshot().unwrap()).unwrap();
    assert_eq!(a_rows["clock"], 5);
    assert_eq!(b_rows["clock"], a_rows["clock"]);
    for original in a_rows["values"].as_array().unwrap() {
        assert!(b_rows["values"].as_array().unwrap().contains(original));
    }

    let clear = b_db
        .stage_organization_sync(
            room,
            b,
            [115; 32],
            Change::Draft {
                room: UNRESOLVED,
                text: None,
            },
        )
        .unwrap();
    assert_eq!(
        a_db.receive_organization_sync(a, b, &clear.envelope().unwrap()),
        Ok(Merged::Applied)
    );
    assert_eq!(
        a_db.organization_sync(room, a)
            .unwrap()
            .preferences(UNRESOLVED)
            .draft,
        None
    );

    for token in [116, 117] {
        a_db.stage_organization_sync(
            room,
            a,
            [token; 32],
            Change::Draft {
                room: ConversationId([token; 32]),
                text: Some("x".repeat(16 * 1024)),
            },
        )
        .unwrap();
    }
    let large_request = [118; 32];
    assert!(matches!(
        a_db.stage_organization_snapshot(room, a, b.identity(), large_request),
        Err(SdkError::InvalidRequest)
    ));
    a_db.stage_organization_sync(
        room,
        a,
        [119; 32],
        Change::Draft {
            room: ConversationId([117; 32]),
            text: None,
        },
    )
    .unwrap();
    assert!(
        a_db.stage_organization_snapshot(room, a, b.identity(), large_request)
            .is_ok()
    );
}

fn relay_socket(
    listener: &TcpListener,
    config: &Arc<ServerConfig>,
) -> WebSocket<StreamOwned<ServerConnection, TcpStream>> {
    let (stream, _) = listener.accept().unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let io = StreamOwned::new(ServerConnection::new(config.clone()).unwrap(), stream);
    tungstenite::accept(io).unwrap()
}

fn organization_relay(mailbox: [u8; 32], rewrapped: Event) -> (PinnedTls, JoinHandle<()>) {
    let certificate = rcgen::generate_simple_self_signed(vec!["fixture.invalid".into()]).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(certificate.cert.der().clone()).unwrap();
    let config = Arc::new(
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![certificate.cert.der().clone()],
                PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der()).into(),
            )
            .unwrap(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let relay =
        PinnedTls::loopback(listener.local_addr().unwrap(), "fixture.invalid", roots).unwrap();
    let server = std::thread::spawn(move || {
        let label = hex::encode(mailbox);
        let (first_bytes, event) = {
            let mut socket = relay_socket(&listener, &config);
            let bytes = socket.read().unwrap().into_text().unwrap();
            let mut frame: Vec<Value> = serde_json::from_str(&bytes).unwrap();
            let event: Event = serde_json::from_value(frame.pop().unwrap()).unwrap();
            assert_eq!(frame, [json!("EVENT")]);
            assert_eq!(event.kind, PROVISIONAL_GROUP_APPLICATION_KIND);
            assert_eq!(
                serde_json::to_value(&event.tags).unwrap(),
                json!([["g", label]])
            );
            assert_ne!(event.id, rewrapped.id);
            assert_eq!(event.created_at.as_secs(), 100);
            event.verify().unwrap();
            socket
                .send(Message::Text(
                    json!(["OK", rewrapped.id, true, ""]).to_string().into(),
                ))
                .unwrap();
            socket.close(None).unwrap();
            (bytes, event)
        };
        {
            let mut socket = relay_socket(&listener, &config);
            let retry = socket.read().unwrap().into_text().unwrap();
            assert_eq!(retry, first_bytes);
            socket
                .send(Message::Text(
                    json!(["OK", event.id, true, ""]).to_string().into(),
                ))
                .unwrap();
        }

        let invalid = EventBuilder::new(PROVISIONAL_GROUP_APPLICATION_KIND, "invalid ciphertext")
            .tag(Tag::parse(["g", &label]).unwrap())
            .custom_created_at(Timestamp::from(102u64))
            .finalize(&Keys::generate())
            .unwrap();
        for _ in 0..2 {
            let mut socket = relay_socket(&listener, &config);
            let request: Value =
                serde_json::from_str(&socket.read().unwrap().into_text().unwrap()).unwrap();
            assert_eq!(request[0], "REQ");
            assert_eq!(request[2]["#g"], json!([label]));
            assert_eq!(request[2]["since"], 0);
            for response in [
                json!(["EVENT", request[1], invalid]),
                json!(["EVENT", request[1], rewrapped]),
                json!(["EVENT", request[1], event]),
                json!(["EOSE", request[1]]),
            ] {
                socket
                    .send(Message::Text(response.to_string().into()))
                    .unwrap();
            }
        }
    });
    (relay, server)
}

#[test]
fn organization_relay_retries_exact_event_and_applies_only_current_same_account_packets() {
    let directory = tempdir().unwrap();
    let path_a = directory.path().join("desktop.sqlite3");
    let path_b = directory.path().join("phone.sqlite3");
    let root = HybridSecret::generate().unwrap();
    let key_a = HybridSecret::generate().unwrap();
    let key_b = HybridSecret::generate().unwrap();
    let mut ledger = Ledger::new(
        &root,
        [43; 32],
        device("Desktop", &key_a, DeviceRole::Manager),
    )
    .unwrap();
    let add = ledger
        .propose(
            AccountChange::Add(device("Phone", &key_b, DeviceRole::Member)),
            Authority::Root,
            &root,
            None,
        )
        .unwrap();
    ledger.observe(add).unwrap();
    let head = ledger.state().unwrap().checkpoint;
    let (a_package, _, a_leaf) = prepared(&key_a, &ledger);
    let (b_package, b_wire, b_leaf) = prepared(&key_b, &ledger);
    let a = TrustedLeaf {
        leaf: &a_leaf,
        checkpoint: head,
        ledger: &ledger,
    };
    let b = TrustedLeaf {
        leaf: &b_leaf,
        checkpoint: head,
        ledger: &ledger,
    };
    let (group_a, invite) = NativeGroup::create(a_package, a)
        .unwrap()
        .prepare(
            a,
            &key_a,
            GroupAction::Add {
                leaf: b,
                package: &b_wire,
            },
        )
        .unwrap();
    let room = group_a.anchor().room;
    let group_b = NativeGroup::join(
        b_package,
        b,
        Invitation {
            welcome: &invite.welcome_envelope().unwrap(),
            roster: &[a, b],
        },
    )
    .unwrap();
    let mut desktop = Store::open(&path_a, &KEY, SystemClock).unwrap();
    desktop.native_groups().install(&group_a).unwrap();
    desktop
        .native_groups()
        .enable_organization_sync(room, a)
        .unwrap();
    let packet = desktop
        .native_groups()
        .stage_organization_sync(room, a, [45; 32], draft("Черновик с Mac"))
        .unwrap();
    let (mailbox, secret) = group_a.application_route().unwrap();
    let rewrapped =
        seal_group_application(&mailbox, &secret, &packet.envelope().unwrap(), 101).unwrap();
    drop(desktop);

    let v10 = fixture_db(&path_a);
    v10.execute_batch(
        "DROP TABLE IF EXISTS native_group_contact_cards; DROP TABLE IF EXISTS native_group_network;
         DROP TABLE native_organization_sync_ack; DROP TABLE native_organization_sync_carrier;
         PRAGMA user_version=10;",
    ).unwrap();
    drop(v10);
    let mut desktop = Store::open(&path_a, &KEY, SystemClock).unwrap();
    let (relay, server) = organization_relay(mailbox, rewrapped);
    assert!(matches!(
        desktop
            .native_groups()
            .flush_organization_sync(room, a, &relay, 100.into(), &|| false),
        Err(OrganizationTransportError::Relay(
            RelayFailure::Unavailable | RelayFailure::Rejected
        ))
    ));
    drop(desktop);
    let still_pending = fixture_db(&path_a);
    let (stored, acknowledgements): (Vec<u8>, i64) = still_pending.query_row(
        "SELECT event,(SELECT COUNT(*) FROM native_organization_sync_ack) FROM native_organization_sync_carrier",
        [], |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    assert_eq!(acknowledgements, 0);
    let event: Event = serde_json::from_slice(&stored).unwrap();
    assert_eq!(
        stored,
        serde_json::to_string(&json!(event)).unwrap().into_bytes()
    );
    drop(still_pending);

    let mut desktop = Store::open(&path_a, &KEY, SystemClock).unwrap();
    assert_eq!(
        desktop
            .native_groups()
            .flush_organization_sync(room, a, &relay, 200.into(), &|| false),
        Ok(1)
    );
    assert_eq!(
        desktop
            .native_groups()
            .flush_organization_sync(room, a, &relay, 300.into(), &|| false),
        Ok(0)
    );

    let mut phone = Store::open(&path_b, &KEY, SystemClock).unwrap();
    phone.native_groups().install(&group_b).unwrap();
    phone
        .native_groups()
        .enable_organization_sync(room, b)
        .unwrap();
    assert_eq!(
        phone
            .native_groups()
            .poll_organization_sync(room, b, &[], &relay, 0.into(), &|| false),
        Err(SdkError::Policy.into())
    );
    assert_eq!(
        phone
            .native_groups()
            .poll_organization_sync(room, b, &[a], &relay, 0.into(), &|| false),
        Ok(OrganizationPoll {
            applied: 1,
            duplicate: 1,
            rejected: 1,
            superseded: 0,
        })
    );
    drop(phone);
    let mut phone = Store::open(&path_b, &KEY, SystemClock).unwrap();
    assert_eq!(
        phone
            .native_groups()
            .poll_organization_sync(room, b, &[a], &relay, 0.into(), &|| false),
        Ok(OrganizationPoll {
            applied: 0,
            duplicate: 2,
            rejected: 1,
            superseded: 0,
        })
    );
    assert_eq!(
        phone
            .native_groups()
            .organization_sync(room, b)
            .unwrap()
            .preferences(UNRESOLVED)
            .draft,
        Some("Черновик с Mac")
    );
    server.join().unwrap();

    let mut new_ledger = ledger.clone();
    let revoke = new_ledger
        .propose(
            AccountChange::Revoke(b.identity().device),
            Authority::Root,
            &root,
            None,
        )
        .unwrap();
    new_ledger.observe(revoke).unwrap();
    let latest = new_ledger.state().unwrap().checkpoint;
    let a_now = TrustedLeaf {
        checkpoint: latest,
        ledger: &new_ledger,
        ..a
    };
    let b_revoked = TrustedLeaf {
        checkpoint: latest,
        ledger: &new_ledger,
        ..b
    };
    assert_eq!(
        desktop
            .native_groups()
            .flush_organization_sync(room, a_now, &relay, 300.into(), &|| false),
        Err(SdkError::Policy.into())
    );
    assert_eq!(
        phone.native_groups().poll_organization_sync(
            room,
            b_revoked,
            &[a_now],
            &relay,
            0.into(),
            &|| false
        ),
        Err(SdkError::Policy.into())
    );
}
