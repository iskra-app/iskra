use std::{
    ffi::{CStr, CString, c_char},
    net::TcpListener,
    sync::Arc,
    thread::JoinHandle,
    time::Duration,
};

use iskra_x_core::{
    accounts::{
        HybridSecret,
        native_leaf::{BasicIdentity, LeafAttestation},
        pairing::PreparedLeaf,
        registry::{Device, DeviceRole, Ledger},
    },
    messages::{MessageAction, MessageOperation},
    native_mls::group::{GroupAction, NativeGroup, TrustedLeaf},
};
use iskra_x_sdk::{
    PinnedTls, SdkError, Store, SystemClock,
    group_workspace::{
        GroupHistory, WorkspaceError, accept_selected_group_welcome, ingest_selected_group_event,
        prepare_selected_group_join, receive_selected_group,
    },
    native_delivery::{PROVISIONAL_GROUP_APPLICATION_KIND, seal_group_application},
    witness_store::WitnessStore,
};
use nostr::prelude::{Event, EventBuilder, FinalizeEvent, Keys, Tag, Timestamp};
use rustls::{
    RootCertStore, ServerConfig, ServerConnection, StreamOwned, pki_types::PrivatePkcs8KeyDer,
};
use serde_json::{Value, json};
use tempfile::tempdir;

unsafe extern "C" {
    fn iskra_x_account_open(path: *const c_char, key: *const u8) -> u64;
    fn iskra_x_account_close(id: u64);
    fn iskra_x_account_request(id: u64, bytes: *const u8, length: usize) -> *mut c_char;
    fn iskra_x_account_free(reply: *mut c_char);

    fn iskra_x_group_workspace_open(account: u64, path: *const c_char, key: *const u8) -> u64;
    fn iskra_x_group_workspace_close(id: u64);
    fn iskra_x_group_workspace_request(id: u64, bytes: *const u8, length: usize) -> *mut c_char;
    fn iskra_x_group_workspace_free(reply: *mut c_char);
}

fn call(
    id: u64,
    command: Value,
    request: unsafe extern "C" fn(u64, *const u8, usize) -> *mut c_char,
    release: unsafe extern "C" fn(*mut c_char),
) -> Value {
    let bytes = serde_json::to_vec(&command).unwrap();
    let pointer = unsafe { request(id, bytes.as_ptr(), bytes.len()) };
    assert!(!pointer.is_null());
    let answer = serde_json::from_slice(unsafe { CStr::from_ptr(pointer) }.to_bytes()).unwrap();
    unsafe { release(pointer) };
    answer
}

fn serve_group_history(mailbox: [u8; 32], event: Event) -> (PinnedTls, JoinHandle<()>) {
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
    let server = std::thread::spawn(move || {
        let label = hex::encode(mailbox);
        let invalid = EventBuilder::new(PROVISIONAL_GROUP_APPLICATION_KIND, "invalid ciphertext")
            .tag(Tag::parse(["g", &label]).unwrap())
            .custom_created_at(Timestamp::from(102u64))
            .finalize(&Keys::generate())
            .unwrap();
        for _ in 0..3 {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let tls = StreamOwned::new(ServerConnection::new(config.clone()).unwrap(), socket);
            let mut socket = tungstenite::accept(tls).unwrap();
            let request: Value =
                serde_json::from_str(&socket.read().unwrap().into_text().unwrap()).unwrap();
            assert_eq!(request[0], "REQ");
            assert_eq!(request[2]["#g"], json!([label]));
            for response in [
                json!(["EVENT", request[1], invalid]),
                json!(["EVENT", request[1], event]),
                json!(["EVENT", request[1], event]),
                json!(["EOSE", request[1]]),
            ] {
                socket
                    .send(tungstenite::Message::Text(response.to_string().into()))
                    .unwrap();
            }
        }
    });
    (route, server)
}

#[test]
fn selected_account_accepts_signed_welcome_and_persists_verified_incoming_time() {
    let directory = tempdir().unwrap();
    let accounts_file =
        CString::new(directory.path().join("account.sqlite3").to_str().unwrap()).unwrap();
    let groups_path = directory.path().join("groups.sqlite3");
    let groups_file = CString::new(groups_path.to_str().unwrap()).unwrap();
    let key = [29; 32];
    let accounts = unsafe { iskra_x_account_open(accounts_file.as_ptr(), [28; 32].as_ptr()) };
    assert_ne!(accounts, 0);
    let account = |command| {
        call(
            accounts,
            command,
            iskra_x_account_request,
            iskra_x_account_free,
        )
    };
    let password = "workspace fixture verified account password";
    let prepared = account(json!({
        "command":"register", "name":"Invite recipient", "device":"Phone", "password":password,
    }));
    let confirmed = account(json!({
        "command":"confirm_export",
        "file":prepared["data"]["file"],
        "recovery_key":prepared["data"]["recovery_key"],
        "password":password,
    }));
    assert!(confirmed["data"]["selected"].as_str().is_some());
    let guest_ledger: Ledger = serde_json::from_value(
        account(json!({"command":"export_ledger"}))["data"]["ledger"].clone(),
    )
    .unwrap();
    let guest_head = guest_ledger.state().unwrap().checkpoint;
    let join = prepare_selected_group_join(accounts).unwrap();
    let guest_permit = join
        .attestation
        .verify(guest_head, &join.package, &guest_ledger)
        .unwrap();
    let guest = TrustedLeaf {
        leaf: &guest_permit,
        checkpoint: guest_head,
        ledger: &guest_ledger,
    };
    let window =
        unsafe { iskra_x_group_workspace_open(accounts, groups_file.as_ptr(), key.as_ptr()) };
    assert_ne!(window, 0);
    unsafe { iskra_x_group_workspace_close(window) };
    let mut guest_store = Store::open(&groups_path, &key, SystemClock).unwrap();

    let root = HybridSecret::generate().unwrap();
    let device = HybridSecret::generate().unwrap();
    let ledger = Ledger::new(
        &root,
        [30; 32],
        Device {
            label: "Verified inviter device".into(),
            key: device.public_key().clone(),
            role: DeviceRole::Manager,
        },
    )
    .unwrap();
    let inviter_head = ledger.state().unwrap().checkpoint;
    let leaf = PreparedLeaf::generate(&device).unwrap();
    let package = leaf.key_package().unwrap();
    let attestation = LeafAttestation::issue(
        inviter_head,
        &device,
        BasicIdentity::Device,
        &package,
        &ledger,
    )
    .unwrap();
    let permit = attestation.verify(inviter_head, &package, &ledger).unwrap();
    let inviter = TrustedLeaf {
        leaf: &permit,
        checkpoint: inviter_head,
        ledger: &ledger,
    };
    let mut sender_store = Store::open(
        &directory.path().join("sender.sqlite3"),
        &[31; 32],
        SystemClock,
    )
    .unwrap();
    let created = NativeGroup::create(leaf, inviter).unwrap();
    let anchor = sender_store.native_groups().install(&created).unwrap();
    let add_action = GroupAction::Add {
        leaf: guest,
        package: &join.package,
    };
    let add = sender_store
        .native_groups()
        .stage(anchor.room, inviter, &device, add_action)
        .unwrap();
    sender_store
        .native_groups()
        .confirm_local(anchor.room, add.id(), inviter, add_action)
        .unwrap();

    let mut witness =
        WitnessStore::open(&directory.path().join("witness.sqlite3"), &[32; 32]).unwrap();
    let pin = witness.provision_live(inviter_head.account).unwrap();
    witness.advance_live(&ledger).unwrap();
    guest_store
        .pin_native_contact(inviter_head.account, &ledger, &pin)
        .unwrap();
    let start = guest_store
        .start_native_contact(inviter_head.account, 100)
        .unwrap();
    let response = witness.answer_live(start.request()).unwrap();
    let peer = guest_store
        .finish_native_contact(start, &ledger, &package, &attestation, &response, 101)
        .unwrap();
    assert_eq!(
        accept_selected_group_welcome(
            accounts,
            &mut guest_store,
            "Проверенное приглашение",
            join,
            &add.welcome_envelope().unwrap(),
            &[&peer],
            101,
        )
        .unwrap(),
        anchor
    );
    let (mailbox, aead_key) = sender_store
        .native_groups()
        .application_route(anchor.room, inviter)
        .unwrap();
    let text = MessageOperation::new(
        [34; 32],
        1,
        MessageAction::Text {
            text: "Действительное входящее сообщение".into(),
            reply_to: None,
        },
    )
    .unwrap();
    let packet = sender_store
        .native_groups()
        .stage_application(anchor.room, inviter, &text, |body| {
            seal_group_application(&mailbox, &aead_key, body, 103)
        })
        .unwrap();
    let event: Event = serde_json::from_slice(packet.bytes()).unwrap();
    let (relay, server) = serve_group_history(mailbox, event.clone());
    let mut receive = |peers: &[&iskra_x_sdk::native_contacts::CurrentContact<'_>], clock| {
        receive_selected_group(
            accounts,
            &mut guest_store,
            anchor.room,
            GroupHistory {
                relay: &relay,
                since: Timestamp::from(100u64),
                peers,
            },
            &|| clock,
            &|| false,
        )
    };
    assert_eq!(receive(&[&peer], 131).unwrap(), 0);

    assert!(matches!(
        ingest_selected_group_event(accounts, &mut guest_store, anchor.room, &peer, &event, 131),
        Err(WorkspaceError::Group(SdkError::Policy))
    ));
    assert!(
        guest_store
            .native_groups()
            .projection(anchor.room)
            .unwrap()
            .messages()
            .is_empty()
    );
    let start = guest_store
        .start_native_contact(inviter_head.account, 131)
        .unwrap();
    let response = witness.answer_live(start.request()).unwrap();
    let current = guest_store
        .finish_native_contact(start, &ledger, &package, &attestation, &response, 132)
        .unwrap();
    let mut receive = || {
        receive_selected_group(
            accounts,
            &mut guest_store,
            anchor.room,
            GroupHistory {
                relay: &relay,
                since: Timestamp::from(100u64),
                peers: &[&current],
            },
            &|| 132,
            &|| false,
        )
    };
    assert_eq!(receive().unwrap(), 1);
    assert_eq!(receive().unwrap(), 0);
    server.join().unwrap();
    assert!(
        !ingest_selected_group_event(
            accounts,
            &mut guest_store,
            anchor.room,
            &current,
            &event,
            132
        )
        .unwrap()
    );

    drop(guest_store);
    let window =
        unsafe { iskra_x_group_workspace_open(accounts, groups_file.as_ptr(), key.as_ptr()) };
    assert_ne!(window, 0);
    let groups = |command| {
        call(
            window,
            command,
            iskra_x_group_workspace_request,
            iskra_x_group_workspace_free,
        )
    };
    let list = groups(json!({"command":"list"}));
    assert_eq!(list["data"]["rooms"][0]["name"], "Проверенное приглашение");
    assert_eq!(list["data"]["rooms"][0]["member_count"], 2);
    let rows = groups(json!({"command":"timeline", "room":hex::encode(anchor.room.0)}));
    let row = &rows["data"]["messages"][0];
    assert_eq!(row["sender_id"], hex::encode(inviter_head.account));
    assert_eq!(row["outgoing"], false);
    assert_eq!(row["text"], "Действительное входящее сообщение");
    assert!(row["timestamp_ms"].as_i64().unwrap() > 0);
    assert_eq!(rows["data"]["messages"].as_array().unwrap().len(), 1);
    unsafe {
        iskra_x_group_workspace_close(window);
        iskra_x_account_close(accounts);
    }
}
