use std::{
    ffi::{CStr, CString, c_char},
    net::TcpListener,
    path::Path,
    sync::{Arc, Mutex, MutexGuard, mpsc},
    time::Duration,
};

use iskra_x_core::{accounts::registry::Ledger, native_mls::group::MemberIdentity};
use iskra_x_sdk::{
    PinnedTls, SdkError, Store, SystemClock,
    group_workspace::{
        Activity, ActivityPermissions, GroupActivityState, GroupControlPeer, GroupControlRelay,
        GroupControlRoute, GroupControlTime, NATIVE_ACTIVITY_KIND, SelectedGroupAction as Action,
        WorkspaceError, accept_selected_group_invite, begin_selected_group,
        confirm_selected_group_control, describe_selected_group_room_delivery,
        finish_selected_group_control, ingest_selected_group_activity,
        ingest_selected_group_control, list_selected_group_invites,
        load_selected_group_control_delivery, prepare_selected_group_activity,
        prepare_selected_group_activity_inbox, prepare_selected_group_invite,
        publish_selected_group_control, receive_selected_group_controls,
        receive_selected_group_invites, selected_group_activity_permissions,
        selected_group_activity_state, selected_group_controls,
        set_selected_group_activity_permissions, stage_selected_group_control,
    },
    native_contacts::CurrentContact,
    native_groups::{ControlOutcome, GroupStatus},
    witness_store::WitnessStore,
};
use nostr::prelude::{Event, EventBuilder, FinalizeEvent, Keys, Timestamp};
use rustls::{
    RootCertStore, ServerConfig, ServerConnection, StreamOwned, pki_types::PrivatePkcs8KeyDer,
};
use serde_json::{Value, json};
use tempfile::tempdir;

#[path = "group_workspace_cases/attachments.rs"]
mod attachments;
#[path = "group_workspace_cases/private_media.rs"]
mod private_media;
#[path = "group_workspace_cases/settings_bootstrap.rs"]
mod settings_bootstrap;
#[path = "group_workspace_cases/vault.rs"]
mod vault;

fn group_lab() -> MutexGuard<'static, ()> {
    // Account registration runs Argon2 alongside the relay threads. Keep one
    // fixture active so that the real three-second relay deadline is meaningful.
    static LAB: Mutex<()> = Mutex::new(());
    LAB.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

unsafe extern "C" {
    fn iskra_x_account_open(path: *const c_char, key: *const u8) -> u64;
    fn iskra_x_account_close(id: u64);
    fn iskra_x_account_request(id: u64, bytes: *const u8, length: usize) -> *mut c_char;
    fn iskra_x_account_free(reply: *mut c_char);
    fn iskra_x_group_workspace_open(account: u64, path: *const c_char, key: *const u8) -> u64;
    fn iskra_x_group_workspace_close(id: u64);
}

struct Account(u64);

impl Account {
    fn register(path: &Path, key: &[u8; 32], name: &str) -> (Self, Ledger, Value) {
        let path = CString::new(path.to_str().unwrap()).unwrap();
        let account = Self(unsafe { iskra_x_account_open(path.as_ptr(), key.as_ptr()) });
        assert_ne!(account.0, 0);
        let password = "workspace fixture verified account password";
        let kit = account.request(json!({
            "command":"register", "name":name, "device":"Phone", "password":password,
        }));
        let confirmed = account.request(json!({
            "command":"confirm_export",
            "file":kit["file"], "recovery_key":kit["recovery_key"], "password":password,
        }));
        assert!(confirmed["selected"].as_str().is_some());
        let ledger = account.request(json!({"command":"export_ledger"}))["ledger"].clone();
        (account, serde_json::from_value(ledger).unwrap(), kit)
    }

    fn request(&self, command: Value) -> Value {
        let bytes = serde_json::to_vec(&command).unwrap();
        let ptr = unsafe { iskra_x_account_request(self.0, bytes.as_ptr(), bytes.len()) };
        assert!(!ptr.is_null());
        let value: Value =
            serde_json::from_slice(unsafe { CStr::from_ptr(ptr) }.to_bytes()).unwrap();
        unsafe { iskra_x_account_free(ptr) };
        assert!(value["error"].is_null(), "{value}");
        value["data"].clone()
    }

    fn bind_workspace(&self, path: &Path, key: &[u8; 32]) {
        let path = CString::new(path.to_str().unwrap()).unwrap();
        let handle = unsafe { iskra_x_group_workspace_open(self.0, path.as_ptr(), key.as_ptr()) };
        assert_ne!(handle, 0);
        unsafe { iskra_x_group_workspace_close(handle) };
    }
}

impl Drop for Account {
    fn drop(&mut self) {
        unsafe { iskra_x_account_close(self.0) };
    }
}

fn current_contact<'a>(
    store: &mut Store<SystemClock>,
    witness: &mut WitnessStore,
    ledger: &'a Ledger,
    package: &[u8],
    attestation: &iskra_x_core::accounts::native_leaf::LeafAttestation,
) -> CurrentContact<'a> {
    let account = ledger.state().unwrap().checkpoint.account;
    let pin = witness.provision_live(account).unwrap();
    witness.advance_live(ledger).unwrap();
    store.pin_native_contact(account, ledger, &pin).unwrap();
    let start = store.start_native_contact(account, 100).unwrap();
    let proof = witness.answer_live(start.request()).unwrap();
    store
        .finish_native_contact(start, ledger, package, attestation, &proof, AT.monotonic)
        .unwrap()
}

enum RelayStep {
    WrongAck,
    Publish,
    History,
    HistoryOnce,
}

fn acknowledgement_relay(
    steps: &'static [RelayStep],
) -> (
    PinnedTls,
    mpsc::Receiver<Event>,
    std::thread::JoinHandle<()>,
) {
    let certificate = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(certificate.cert.der().clone()).unwrap();
    let config =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![certificate.cert.der().clone()],
                PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der()).into(),
            )
            .unwrap();
    let config = Arc::new(config);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let route = PinnedTls::loopback(listener.local_addr().unwrap(), "localhost", roots).unwrap();
    let (observed, events) = mpsc::channel();
    let task = std::thread::spawn(move || {
        let mut last_event: Option<Event> = None;
        for step in steps {
            let (socket, _) = listener.accept().unwrap();
            socket.set_nodelay(true).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let tls = StreamOwned::new(ServerConnection::new(config.clone()).unwrap(), socket);
            let mut socket = tungstenite::accept(tls).unwrap();
            let request: Value =
                serde_json::from_str(&socket.read().unwrap().into_text().unwrap()).unwrap();
            if matches!(step, RelayStep::History | RelayStep::HistoryOnce) {
                assert_eq!(request[0], "REQ");
                let event = last_event.as_ref().unwrap();
                assert_eq!(
                    request[2]["#p"],
                    json!([event.tags.public_keys().next().unwrap().to_hex()]),
                );
                let mut send = |response: Value| {
                    socket
                        .send(tungstenite::Message::Text(response.to_string().into()))
                        .unwrap();
                };
                send(json!(["EVENT", request[1], event]));
                if matches!(step, RelayStep::History) {
                    let repackaged = EventBuilder::new(event.kind, &event.content)
                        .tags(event.tags.iter().cloned())
                        .custom_created_at(event.created_at)
                        .finalize(&Keys::generate())
                        .unwrap();
                    assert_ne!(event.id, repackaged.id);
                    send(json!(["EVENT", request[1], event]));
                    send(json!(["EVENT", request[1], repackaged]));
                }
                send(json!(["EOSE", request[1]]));
                if let Ok(frame) = socket.read() {
                    let close: Value = serde_json::from_str(&frame.into_text().unwrap()).unwrap();
                    assert_eq!(close, json!(["CLOSE", request[1]]));
                }
                continue;
            }
            assert_eq!(request[0], "EVENT");
            let event: Event = serde_json::from_value(request[1].clone()).unwrap();
            event.verify().unwrap();
            let id = event.id.to_hex();
            last_event = Some(event.clone());
            observed.send(event).unwrap();
            if matches!(step, RelayStep::WrongAck) {
                socket
                    .send(tungstenite::Message::Text(
                        json!(["OK", "22".repeat(32), true, "unrelated event"])
                            .to_string()
                            .into(),
                    ))
                    .unwrap();
            } else {
                socket
                    .send(tungstenite::Message::Text(
                        json!(["OK", id, true, ""]).to_string().into(),
                    ))
                    .unwrap();
            }
        }
    });
    (route, events, task)
}

const AT: GroupControlTime = GroupControlTime {
    monotonic: 101,
    unix: 200,
};

#[test]
fn independent_selected_accounts_join_rotate_and_remove_with_exact_durable_control_retry() {
    exercise_selected_group(GroupExercise::Control);
}

#[test]
fn verified_native_history_opens_with_its_recovery_kit() {
    exercise_selected_group(GroupExercise::Vault);
}

#[test]
fn selected_native_media_inherits_private_workspace_transport() {
    exercise_selected_group(GroupExercise::PrivateMedia);
}

enum GroupExercise {
    Control,
    Vault,
    PrivateMedia,
}

fn exercise_selected_group(exercise: GroupExercise) {
    let _lab = group_lab();
    let fixture = tempdir().unwrap();
    let root = fixture.path();
    let (owner, owner_ledger, _) =
        Account::register(&root.join("owner-account"), &[1; 32], "Owner");
    let (guest, guest_ledger, guest_kit) =
        Account::register(&root.join("guest-account"), &[2; 32], "Guest");
    let owner_path = root.join("owner-workspace");
    let guest_path = root.join("guest-workspace");
    guest.bind_workspace(&guest_path, &[4; 32]);
    let mut owner_store = Store::open(&owner_path, &[3; 32], SystemClock).unwrap();
    let mut guest_store = Store::open(&guest_path, &[4; 32], SystemClock).unwrap();
    let room = begin_selected_group(owner.0, &mut owner_store, "Protected group").unwrap();
    let join = prepare_selected_group_invite(guest.0, &mut guest_store, AT, AT.unix + 600).unwrap();
    let descriptor = serde_json::to_value(&join).unwrap();
    assert_eq!(descriptor.as_object().unwrap().len(), 5);
    let owner_leaf = describe_selected_group_room_delivery(
        owner.0,
        &mut owner_store,
        room,
        AT.unix,
        AT.unix + 600,
    )
    .unwrap();
    let mut owner_witness = WitnessStore::open(&root.join("owner-witness"), &[5; 32]).unwrap();
    let mut guest_witness = WitnessStore::open(&root.join("guest-witness"), &[6; 32]).unwrap();
    let owner_pin = current_contact(
        &mut guest_store,
        &mut owner_witness,
        &owner_ledger,
        &owner_leaf.package,
        &owner_leaf.attestation,
    );
    let guest_package = join.package.clone();
    let guest_pin = current_contact(
        &mut owner_store,
        &mut guest_witness,
        &guest_ledger,
        &guest_package,
        &join.attestation,
    );
    let guest_head = guest_ledger.state().unwrap().checkpoint;
    let guest_identity = MemberIdentity {
        account: guest_head.account,
        device: join
            .attestation
            .verify(guest_head, &guest_package, &guest_ledger)
            .unwrap()
            .device(),
    };
    let guest_route = GroupControlRoute {
        contact: &guest_pin,
        package: &guest_package,
        advertisement: &join.advertisement,
    };
    let add = || Action::Add {
        contact: &guest_pin,
        package: &guest_package,
    };
    assert!(matches!(
        stage_selected_group_control(owner.0, &mut owner_store, room, add(), &[], AT),
        Err(WorkspaceError::Group(SdkError::Policy)),
    ));
    assert!(
        selected_group_controls(owner.0, &mut owner_store, room)
            .unwrap()
            .is_empty()
    );
    assert!(selected_group_controls(guest.0, &mut owner_store, room).is_err());
    let control = stage_selected_group_control(
        owner.0,
        &mut owner_store,
        room,
        add(),
        std::slice::from_ref(&guest_route),
        AT,
    )
    .unwrap();
    use RelayStep::{History, Publish, WrongAck};
    let (relay, events, server) = acknowledgement_relay(match exercise {
        GroupExercise::Control => &[
            WrongAck, Publish, History, Publish, History, Publish, History,
        ],
        GroupExercise::Vault | GroupExercise::PrivateMedia => &[WrongAck, Publish, History],
    });
    let publish = |store: &mut Store<SystemClock>, id| {
        publish_selected_group_control(
            owner.0,
            store,
            room,
            id,
            &guest_route,
            GroupControlRelay {
                relay: &relay,
                clock: &|| Ok(AT),
                cancelled: &|| false,
            },
        )
    };
    assert!(matches!(
        publish(&mut owner_store, control.id),
        Err(WorkspaceError::Group(SdkError::Policy)),
    ));
    assert!(events.try_recv().is_err());
    let progress = selected_group_controls(owner.0, &mut owner_store, room).unwrap();
    assert_eq!(progress[0].pending, [guest_identity]);
    assert!(!progress[0].confirmed);
    assert!(
        confirm_selected_group_control(
            owner.0,
            &mut owner_store,
            room,
            control.id,
            Action::Update,
            AT.monotonic,
        )
        .is_err()
    );
    assert_eq!(
        confirm_selected_group_control(
            owner.0,
            &mut owner_store,
            room,
            control.id,
            add(),
            AT.monotonic
        )
        .unwrap(),
        ControlOutcome::Applied { epoch: 1 },
    );
    assert!(!finish_selected_group_control(owner.0, &mut owner_store, room, control.id).unwrap());
    assert!(!publish(&mut owner_store, control.id).unwrap());
    let lost = events.recv_timeout(Duration::from_secs(3)).unwrap();
    drop(owner_store);
    let mut owner_store = Store::open(&owner_path, &[3; 32], SystemClock).unwrap();
    let retained_owner = describe_selected_group_room_delivery(
        owner.0,
        &mut owner_store,
        room,
        AT.unix + 1,
        AT.unix + 700,
    )
    .unwrap();
    assert_eq!(owner_leaf.package, retained_owner.package);
    assert_eq!(
        serde_json::to_value(&owner_leaf.advertisement).unwrap(),
        serde_json::to_value(&retained_owner.advertisement).unwrap()
    );
    let progress = selected_group_controls(owner.0, &mut owner_store, room).unwrap();
    assert!(progress[0].confirmed);
    assert_eq!(progress[0].control, control);
    assert!(publish(&mut owner_store, control.id).unwrap());
    let received = events.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_eq!(
        serde_json::to_vec(&lost).unwrap(),
        serde_json::to_vec(&received).unwrap()
    );
    assert!(finish_selected_group_control(owner.0, &mut owner_store, room, control.id).unwrap());
    drop(guest_store);
    let mut guest_store = Store::open(&guest_path, &[4; 32], SystemClock).unwrap();
    assert!(list_selected_group_invites(owner.0, &mut guest_store, join.id, AT.unix).is_err());
    let hints =
        receive_selected_group_invites(guest.0, &mut guest_store, join.id, &relay, AT, &|| false)
            .unwrap();
    assert_eq!(hints.len(), 1);
    assert_eq!(hints[0].id.0, received.id.to_bytes());
    assert_eq!(
        guest_store.native_groups().status(room).unwrap_err(),
        SdkError::UnknownRoom
    );
    drop(guest_store);
    let mut guest_store = Store::open(&guest_path, &[4; 32], SystemClock).unwrap();
    let hints = list_selected_group_invites(guest.0, &mut guest_store, join.id, AT.unix).unwrap();
    assert_eq!(hints.len(), 1);
    assert!(
        accept_selected_group_invite(
            guest.0,
            &mut guest_store,
            join.id,
            hints[0].id,
            "Untrusted",
            &[],
            AT,
        )
        .is_err()
    );
    let anchor = accept_selected_group_invite(
        guest.0,
        &mut guest_store,
        join.id,
        hints[0].id,
        "Accepted group",
        &[&owner_pin],
        AT,
    )
    .unwrap();
    assert!(list_selected_group_invites(guest.0, &mut guest_store, join.id, AT.unix).is_err());
    drop(guest_store);
    let mut guest_store = Store::open(&guest_path, &[4; 32], SystemClock).unwrap();
    let guest_delivery =
        load_selected_group_control_delivery(guest.0, &mut guest_store, room, AT.unix).unwrap();
    assert_eq!(anchor.room, room);
    assert_eq!(guest_store.native_groups().members(room).unwrap().len(), 2);

    drop(owner_store);
    drop(guest_store);
    let head = owner_ledger.state().unwrap().checkpoint;
    let authorized_owner = owner_leaf
        .attestation
        .verify(head, &owner_leaf.package, &owner_ledger)
        .unwrap();
    let group_fixture = attachments::GroupFixture {
        root,
        owner: &owner,
        guest: &guest,
        owner_path: &owner_path,
        guest_path: &guest_path,
        room,
        owner_leaf: iskra_x_core::native_mls::group::TrustedLeaf {
            leaf: &authorized_owner,
            ledger: &owner_ledger,
            checkpoint: head,
        },
        sender: &owner_pin,
        monotonic: AT.monotonic,
    };
    match exercise {
        GroupExercise::Control => attachments::exchange(group_fixture),
        GroupExercise::PrivateMedia => {
            server.join().unwrap();
            private_media::exchange(group_fixture);
            return;
        }
        GroupExercise::Vault => {
            server.join().unwrap();
            vault::verified_native_history_opens_with_its_recovery_kit(group_fixture, &guest_kit);
            return;
        }
    }
    let mut owner_store = Store::open(&owner_path, &[3; 32], SystemClock).unwrap();
    let mut guest_store = Store::open(&guest_path, &[4; 32], SystemClock).unwrap();

    let inbox = prepare_selected_group_activity_inbox(
        guest.0,
        &mut guest_store,
        room,
        AT.unix,
        AT.unix + 600,
    )
    .unwrap();
    let presence_route = GroupControlRoute {
        contact: &guest_pin,
        package: &guest_package,
        advertisement: inbox.advertisement(),
    };
    let typing = Activity::Typing { active: true };
    assert!(
        prepare_selected_group_activity(
            owner.0,
            &mut owner_store,
            room,
            &presence_route,
            typing,
            AT,
        )
        .unwrap()
        .is_none()
    );
    let typing_only = ActivityPermissions {
        online: false,
        typing: true,
    };
    assert!(
        set_selected_group_activity_permissions(
            owner.0,
            &mut owner_store,
            room,
            MemberIdentity {
                device: [44; 32],
                ..guest_identity
            },
            typing_only,
        )
        .is_err()
    );
    set_selected_group_activity_permissions(
        owner.0,
        &mut owner_store,
        room,
        guest_identity,
        typing_only,
    )
    .unwrap();
    drop(owner_store);
    let mut owner_store = Store::open(&owner_path, &[3; 32], SystemClock).unwrap();
    assert!(
        selected_group_activity_permissions(owner.0, &mut owner_store, room, guest_identity,)
            .unwrap()
            == typing_only
    );
    assert!(
        prepare_selected_group_activity(
            owner.0,
            &mut owner_store,
            room,
            &presence_route,
            Activity::Online,
            AT,
        )
        .unwrap()
        .is_none()
    );
    let active = prepare_selected_group_activity(
        owner.0,
        &mut owner_store,
        room,
        &presence_route,
        typing,
        AT,
    )
    .unwrap()
    .unwrap();
    assert_eq!(active.kind, NATIVE_ACTIVITY_KIND);
    let owner_root = hex::encode(anchor.owner);
    let destination_root = hex::encode(guest_identity.account);
    let public = serde_json::to_string(&active).unwrap();
    assert!(!public.contains(&owner_root));
    assert!(!public.contains(&destination_root));
    assert!(!public.contains(&hex::encode(room.0)));
    let mut state = GroupActivityState::default();
    let stale_at = GroupControlTime {
        unix: AT.unix + typing.ttl(),
        ..AT
    };
    assert!(
        !ingest_selected_group_activity(
            guest.0,
            &mut guest_store,
            &inbox,
            &owner_pin,
            &active,
            stale_at,
            &mut state,
        )
        .unwrap()
    );
    assert!(
        ingest_selected_group_activity(
            owner.0,
            &mut guest_store,
            &inbox,
            &owner_pin,
            &active,
            AT,
            &mut state,
        )
        .is_err()
    );
    assert!(
        ingest_selected_group_activity(
            guest.0,
            &mut guest_store,
            &inbox,
            &owner_pin,
            &active,
            AT,
            &mut state,
        )
        .unwrap()
    );
    assert!(
        !ingest_selected_group_activity(
            guest.0,
            &mut guest_store,
            &inbox,
            &owner_pin,
            &active,
            AT,
            &mut state,
        )
        .unwrap()
    );
    assert!(
        selected_group_activity_state(
            guest.0,
            &mut guest_store,
            &inbox,
            &mut state,
            anchor.owner,
            AT.unix,
        )
        .unwrap()
        .typing
    );
    let stop = prepare_selected_group_activity(
        owner.0,
        &mut owner_store,
        room,
        &presence_route,
        Activity::Typing { active: false },
        AT,
    )
    .unwrap()
    .unwrap();
    assert_eq!(active.content.len(), stop.content.len());
    assert_ne!(active.pubkey, stop.pubkey);
    assert!(
        ingest_selected_group_activity(
            guest.0,
            &mut guest_store,
            &inbox,
            &owner_pin,
            &stop,
            AT,
            &mut state,
        )
        .unwrap()
    );
    assert!(
        !ingest_selected_group_activity(
            guest.0,
            &mut guest_store,
            &inbox,
            &owner_pin,
            &active,
            AT,
            &mut state,
        )
        .unwrap()
    );
    assert!(
        !selected_group_activity_state(
            guest.0,
            &mut guest_store,
            &inbox,
            &mut state,
            anchor.owner,
            AT.unix,
        )
        .unwrap()
        .typing
    );
    set_selected_group_activity_permissions(
        owner.0,
        &mut owner_store,
        room,
        guest_identity,
        ActivityPermissions::default(),
    )
    .unwrap();
    assert!(
        prepare_selected_group_activity(
            owner.0,
            &mut owner_store,
            room,
            &presence_route,
            typing,
            AT,
        )
        .unwrap()
        .is_none()
    );

    let owner_route = GroupControlRoute {
        contact: &owner_pin,
        package: &owner_leaf.package,
        advertisement: &owner_leaf.advertisement,
    };
    let kick_owner = Action::Remove {
        member: MemberIdentity {
            account: anchor.owner,
            device: owner_leaf
                .attestation
                .verify(
                    owner_ledger.state().unwrap().checkpoint,
                    &owner_leaf.package,
                    &owner_ledger,
                )
                .unwrap()
                .device(),
        },
    };
    assert!(
        stage_selected_group_control(
            guest.0,
            &mut guest_store,
            room,
            kick_owner,
            &[owner_route],
            AT
        )
        .is_err()
    );
    for (epoch, action) in [
        (2, Action::Update),
        (
            3,
            Action::Remove {
                member: guest_identity,
            },
        ),
    ] {
        let new_action = || {
            if epoch == 2 {
                Action::Update
            } else {
                Action::Remove {
                    member: guest_identity,
                }
            }
        };
        let control = stage_selected_group_control(
            owner.0,
            &mut owner_store,
            room,
            action,
            std::slice::from_ref(&guest_route),
            AT,
        )
        .unwrap();
        assert_eq!(
            confirm_selected_group_control(
                owner.0,
                &mut owner_store,
                room,
                control.id,
                new_action(),
                AT.monotonic
            )
            .unwrap(),
            ControlOutcome::Applied { epoch },
        );
        assert!(publish(&mut owner_store, control.id).unwrap());
        let event = events.recv_timeout(Duration::from_secs(3)).unwrap();
        let expected = if epoch == 2 {
            ControlOutcome::Applied { epoch }
        } else {
            ControlOutcome::Removed { epoch }
        };
        let observed = receive_selected_group_controls(
            guest.0,
            &mut guest_store,
            room,
            Timestamp::from(AT.unix),
            &[GroupControlPeer {
                contact: &owner_pin,
                package: &owner_leaf.package,
            }],
            GroupControlRelay {
                relay: &relay,
                clock: &|| Ok(AT),
                cancelled: &|| false,
            },
        )
        .unwrap();
        assert_eq!(observed, [expected]);
        if epoch == 2 {
            assert!(
                !ingest_selected_group_activity(
                    guest.0,
                    &mut guest_store,
                    &inbox,
                    &owner_pin,
                    &active,
                    AT,
                    &mut state,
                )
                .unwrap()
            );
        }
        let replay = ingest_selected_group_control(
            guest.0,
            &mut guest_store,
            room,
            &owner_pin,
            new_action(),
            &guest_delivery,
            &event,
            AT,
        )
        .unwrap();
        assert_eq!(replay, ControlOutcome::Duplicate);
        assert!(
            finish_selected_group_control(owner.0, &mut owner_store, room, control.id).unwrap()
        );
    }
    assert_eq!(
        guest_store.native_groups().status(room).unwrap(),
        (GroupStatus::Removed, 3)
    );
    assert_eq!(owner_store.native_groups().members(room).unwrap().len(), 1);
    server.join().unwrap();
}
