use std::{
    collections::HashMap,
    ffi::{CStr, CString, c_char},
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::Path,
    sync::Arc,
    thread::JoinHandle,
    time::Duration,
};

use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use iskra_x_core::{
    accounts::digest,
    messages::{ConversationId, EventId},
    native_mls::group::TrustedLeaf,
};
use iskra_x_sdk::{
    Store, SystemClock, group_workspace::ingest_selected_group_event,
    native_contacts::CurrentContact,
};
use nostr::prelude::{Event, Kind};
use rustls::{ServerConfig, ServerConnection, StreamOwned, pki_types::PrivatePkcs8KeyDer};
use serde_json::{Value, json};

use super::{Account, iskra_x_group_workspace_close, iskra_x_group_workspace_open};

unsafe extern "C" {
    fn iskra_x_group_workspace_request(id: u64, bytes: *const u8, length: usize) -> *mut c_char;
    fn iskra_x_group_workspace_free(reply: *mut c_char);
    fn iskra_x_attachment_open(account: u64, directory: *const c_char, key: *const u8) -> u64;
    fn iskra_x_attachment_request(id: u64, bytes: *const u8, length: usize) -> *mut c_char;
    fn iskra_x_attachment_free(reply: *mut c_char);
    fn iskra_x_attachment_close(id: u64);
}

fn call(
    id: u64,
    request: Value,
    send: unsafe extern "C" fn(u64, *const u8, usize) -> *mut c_char,
    free: unsafe extern "C" fn(*mut c_char),
) -> Value {
    let bytes = serde_json::to_vec(&request).unwrap();
    let pointer = unsafe { send(id, bytes.as_ptr(), bytes.len()) };
    assert!(!pointer.is_null());
    let json: Value =
        serde_json::from_slice(unsafe { CStr::from_ptr(pointer) }.to_bytes()).unwrap();
    unsafe { free(pointer) };
    assert_eq!(json["version"], 1);
    json
}

pub(super) fn group(handle: u64, request: Value) -> Value {
    call(
        handle,
        request,
        iskra_x_group_workspace_request,
        iskra_x_group_workspace_free,
    )
}

pub(super) fn attachment(handle: u64, request: Value) -> Value {
    call(
        handle,
        request,
        iskra_x_attachment_request,
        iskra_x_attachment_free,
    )
}

pub(super) fn blossom_at(host: &'static str) -> (Value, JoinHandle<()>) {
    blossom_server(host, false)
}

fn blossom_server(host: &'static str, with_forward: bool) -> (Value, JoinHandle<()>) {
    let certificate = rcgen::generate_simple_self_signed(vec![host.to_owned()]).unwrap();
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
    let address = listener.local_addr().unwrap();
    let route = json!({
        "origin":format!("https://{host}:{}", address.port()),
        "address":address.to_string(),
        "certificate": STANDARD.encode(certificate.cert.der()),
        "upload":"bud02",
    });
    let server = std::thread::spawn(move || {
        let mut blobs = HashMap::<String, Vec<u8>>::new();
        for index in 0..if with_forward { 12 } else { 8 } {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            socket
                .set_write_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let tls = StreamOwned::new(ServerConnection::new(config.clone()).unwrap(), socket);
            let mut reader = BufReader::new(tls);
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            assert_eq!(reader.get_ref().conn.server_name(), Some(host));
            let mut fields = first.split_ascii_whitespace();
            let method = fields.next().unwrap();
            let path = fields.next().unwrap();
            let mut headers = HashMap::new();
            loop {
                let mut line = String::new();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                let (name, value) = line.split_once(':').unwrap();
                headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
            }
            let auth = headers["authorization"].strip_prefix("Nostr ").unwrap();
            let event: Event =
                serde_json::from_slice(&URL_SAFE_NO_PAD.decode(auth).unwrap()).unwrap();
            event.verify().unwrap();
            assert_eq!(event.kind, Kind::Custom(24_242));
            let (status, size, bytes) = match method {
                "HEAD" => {
                    let stored = blobs.get(path.strip_prefix('/').unwrap());
                    let (status, size) =
                        stored.map_or(("404 Not Found", 0), |b| ("200 OK", b.len()));
                    (status, size, Vec::new())
                }
                "PUT" => {
                    assert_eq!(path, "/upload");
                    let size = headers["content-length"].parse().unwrap();
                    let mut body = vec![0; size];
                    reader.read_exact(&mut body).unwrap();
                    let hash = headers["x-sha-256"].clone();
                    assert_eq!(hex::encode(digest(&body)), hash);
                    assert!(blobs.insert(hash.clone(), body).is_none());
                    if index == 3 {
                        reader.get_mut().conn.send_close_notify();
                        reader.get_mut().flush().unwrap();
                        continue;
                    }
                    let descriptor = json!({
                        "url":format!("https://not-selected.invalid/{hash}"),"sha256":hash,
                        "size":size,"type":"application/octet-stream","uploaded":0,
                    })
                    .to_string()
                    .into_bytes();
                    ("201 Created", descriptor.len(), descriptor)
                }
                "GET" => {
                    let body = blobs[path.strip_prefix('/').unwrap()].clone();
                    ("200 OK", body.len(), body)
                }
                other => panic!("unexpected Blossom method {other}"),
            };
            write!(
                reader.get_mut(),
                "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {size}\r\n\r\n"
            )
            .unwrap();
            reader.get_mut().write_all(&bytes).unwrap();
            reader.get_mut().flush().unwrap();
        }
        assert_eq!(blobs.len(), if with_forward { 4 } else { 2 });
    });
    (route, server)
}

#[derive(Clone, Copy)]
pub(super) struct GroupFixture<'a> {
    pub root: &'a Path,
    pub owner: &'a Account,
    pub guest: &'a Account,
    pub owner_path: &'a Path,
    pub guest_path: &'a Path,
    pub room: ConversationId,
    pub owner_leaf: TrustedLeaf<'a>,
    pub sender: &'a CurrentContact<'a>,
    pub monotonic: u64,
}

pub(super) fn pending(
    database: &Path,
    room: ConversationId,
    event: EventId,
    owner: TrustedLeaf<'_>,
) -> Event {
    let mut store = Store::open(database, &[3; 32], SystemClock).unwrap();
    let carriers = store
        .native_groups()
        .pending_application(room, owner)
        .unwrap();
    let bytes = carriers
        .iter()
        .find(|carrier| carrier.message == event)
        .unwrap()
        .bytes();
    serde_json::from_slice(bytes).unwrap()
}

pub(super) fn event_id(id: &Value) -> EventId {
    EventId(
        hex::decode(id.as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap(),
    )
}

pub(super) fn exchange(fixture: GroupFixture<'_>) {
    let GroupFixture {
        root,
        owner,
        guest,
        owner_path,
        guest_path,
        room,
        owner_leaf,
        sender,
        monotonic,
    } = fixture;
    let group_handle = |account: &Account, file: &Path, key: u8| {
        let file = CString::new(file.to_str().unwrap()).unwrap();
        let handle =
            unsafe { iskra_x_group_workspace_open(account.0, file.as_ptr(), [key; 32].as_ptr()) };
        assert_ne!(handle, 0);
        handle
    };
    let attachment_handle = |account: &Account, name: &str, key: u8| {
        let path = root.join(name);
        let path = CString::new(path.to_str().unwrap()).unwrap();
        let handle =
            unsafe { iskra_x_attachment_open(account.0, path.as_ptr(), [key; 32].as_ptr()) };
        assert_ne!(handle, 0);
        handle
    };
    let (route, http) = blossom_server("localhost", true);
    let clear = b"Attachment admitted through native MLS and fetched by HTTPS";
    let source = root.join("original.bin");
    std::fs::write(&source, clear).unwrap();
    let raw_room = hex::encode(room.0);
    let operation = "af".repeat(32);
    let filename = "отчёт.bin";
    let owner_group = group_handle(owner, owner_path, 3);
    let mut owner_media = attachment_handle(owner, "owner-media", 51);
    let prepared = attachment(
        owner_media,
        json!({
            "command":"prepare","operation":operation,"room":raw_room,"source":source,
        }),
    );
    assert_eq!(prepared["data"]["bytes"], clear.len(), "{prepared}");
    let publish = json!({
        "command":"publish_mls","operation":operation,"room":raw_room,"filename":filename,"route":route,
    });
    assert!(attachment(owner_media, publish.clone())["error"].is_string());
    let nonce = hex::encode([59u8; 32]);
    let send = |handle| {
        json!({"command":"send_attachment","room":raw_room,
        "nonce":nonce,"attachment_handle":handle,"operation":operation})
    };
    assert_eq!(group(owner_group, send(owner_media))["error"], "policy");
    unsafe { iskra_x_attachment_close(owner_media) };
    owner_media = attachment_handle(owner, "owner-media", 51);
    let published = attachment(owner_media, publish);
    assert_eq!(
        published["data"]["attachment"],
        json!({"filename":filename,"bytes":clear.len()}),
        "{published}"
    );
    let owner_sent = group(owner_group, send(owner_media));
    let row = &owner_sent["data"]["messages"][0];
    assert_eq!(
        row["attachment"],
        json!({"filename":filename,"bytes":clear.len()}),
        "{owner_sent}"
    );
    assert!(row["text"].is_null());
    let message = event_id(&row["id"]);
    assert_eq!(group(owner_group, send(owner_media)), owner_sent);
    unsafe { iskra_x_group_workspace_close(owner_group) };

    let media = pending(owner_path, room, message, owner_leaf);
    let mut guest_store = Store::open(guest_path, &[4; 32], SystemClock).unwrap();
    assert!(
        ingest_selected_group_event(guest.0, &mut guest_store, room, sender, &media, monotonic)
            .unwrap()
    );
    assert!(
        !ingest_selected_group_event(guest.0, &mut guest_store, room, sender, &media, monotonic)
            .unwrap()
    );
    let projection = guest_store.native_groups().projection(room).unwrap();
    let snapshot = serde_json::from_slice::<Value>(&projection.snapshot().unwrap()).unwrap();
    let metadata = &snapshot["rows"][0][1]["created"]["attachment"];
    assert_eq!(metadata, &json!({"filename":filename,"bytes":clear.len()}));
    drop(guest_store);

    let guest_group = group_handle(guest, guest_path, 4);
    let guest_media = attachment_handle(guest, "guest-media", 52);
    let foreign = json!({"command":"restore_mls","group_handle":guest_group,
        "room":raw_room,"event_id":hex::encode(message.0),"routes":[route]});
    assert_eq!(attachment(owner_media, foreign.clone())["error"], "policy");
    let restored = attachment(guest_media, foreign.clone());
    let path = restored["data"]["path"]
        .as_str()
        .unwrap_or_else(|| panic!("{restored}"));
    assert_eq!(std::fs::read(path).unwrap(), clear);
    assert!(Path::new(path).starts_with(root.join("guest-media").canonicalize().unwrap()));
    std::fs::write(path, b"untrusted edit of the private export").unwrap();
    let mut offline = foreign;
    offline["routes"] = json!([]);
    assert_eq!(attachment(guest_media, offline.clone()), restored);
    assert_eq!(std::fs::read(path).unwrap(), clear);

    // Forwarding downloads to a separate private export, then prepares a new
    // room-scoped descriptor and ciphertext even though the bytes are the same.
    offline["temporary"] = json!(true);
    let forward_source = attachment(guest_media, offline);
    let forward_path = forward_source["data"]["path"].as_str().unwrap();
    assert_ne!(forward_path, path);
    assert_eq!(std::fs::read(forward_path).unwrap(), clear);
    let destination = group(
        guest_group,
        json!({"command":"create","name":"Forward recipient"}),
    );
    let destination = destination["data"]["room"]["id"].as_str().unwrap();
    let forward_operation = "ce".repeat(32);
    let prepared = attachment(
        guest_media,
        json!({"command":"prepare","room":destination,
        "operation":forward_operation,"source":forward_path}),
    );
    assert_eq!(prepared["data"]["bytes"], clear.len(), "{prepared}");
    std::fs::remove_file(forward_path).unwrap();
    let published = attachment(
        guest_media,
        json!({"command":"publish_mls","room":destination,
        "operation":forward_operation,"filename":filename,"route":route}),
    );
    assert_eq!(published["data"]["ready"], true, "{published}");
    let sent = group(
        guest_group,
        json!({"command":"send_attachment","room":destination,
        "nonce":hex::encode([61u8;32]),"attachment_handle":guest_media,"operation":forward_operation}),
    );
    assert_eq!(
        sent["data"]["messages"][0]["attachment"]["filename"], filename,
        "{sent}"
    );
    assert_eq!(sent["data"]["messages"][0]["status"], "queued");
    assert_eq!(std::fs::read(path).unwrap(), clear);
    unsafe { iskra_x_group_workspace_close(guest_group) };

    let owner_group = group_handle(owner, owner_path, 3);
    let deleted = group(
        owner_group,
        json!({"command":"change_message","room":raw_room,
        "nonce":hex::encode([60u8;32]),"event_id":hex::encode(message.0),
        "change":{"kind":"delete"}}),
    );
    assert_eq!(deleted["data"]["messages"][0]["deleted"], true, "{deleted}");
    assert!(deleted["data"]["messages"][0]["attachment"].is_null());
    unsafe { iskra_x_group_workspace_close(owner_group) };
    let mut owner_store = Store::open(owner_path, &[3; 32], SystemClock).unwrap();
    let delete = owner_store
        .native_groups()
        .pending_application(room, owner_leaf)
        .unwrap()
        .into_iter()
        .find(|carrier| carrier.message != message)
        .unwrap();
    let delete = serde_json::from_slice(delete.bytes()).unwrap();
    drop(owner_store);
    let mut guest_store = Store::open(guest_path, &[4; 32], SystemClock).unwrap();
    assert!(
        ingest_selected_group_event(guest.0, &mut guest_store, room, sender, &delete, monotonic)
            .unwrap()
    );
    drop(guest_store);
    let guest_group = group_handle(guest, guest_path, 4);
    let gone = attachment(
        guest_media,
        json!({"command":"restore_mls","group_handle":guest_group,
        "room":raw_room,"event_id":hex::encode(message.0),"routes":[]}),
    );
    assert_eq!(gone["error"], "policy", "{gone}");
    unsafe { iskra_x_group_workspace_close(guest_group) };
    for handle in [owner_media, guest_media] {
        unsafe { iskra_x_attachment_close(handle) };
    }
    http.join().unwrap();
}
