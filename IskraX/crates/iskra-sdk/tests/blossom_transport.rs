use std::{
    cell::Cell,
    collections::HashMap,
    ffi::{CStr, CString, c_char},
    io::{self, BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    sync::{Arc, mpsc},
    thread::JoinHandle,
    time::Duration,
};

use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use iskra_x_core::{
    Profile,
    accounts::{Digest, digest},
    media::{AttachmentError, CHUNK_BYTES, Manifest},
    vault::{MessageSnapshot, Mirror, SnapshotValue, Vault, VaultError},
};
use iskra_x_sdk::{
    SdkError,
    attachment_store::{AttachmentJobs, AttachmentStore, BlobUploads, publish},
    blossom::{Blossom, UploadEndpoint, fetch_to_cache},
    vault_store::{VaultStore, VaultStoreError},
};
use nostr::prelude::{Event, Keys, Kind, PublicKey, Timestamp};
use rustls::{ServerConfig, ServerConnection, StreamOwned, pki_types::PrivatePkcs8KeyDer};
use serde_json::{Value, json};

#[path = "blossom_cases/proxy.rs"]
mod proxy;

const HOST: &str = "blossom.fixture.invalid";

struct Request {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn request(stream: &mut StreamOwned<ServerConnection, TcpStream>) -> Request {
    let mut read = BufReader::new(stream);
    let mut line = String::new();
    read.read_line(&mut line).unwrap();
    let mut parts = line.split_ascii_whitespace();
    let method = parts.next().unwrap().to_string();
    let path = parts.next().unwrap().to_string();
    let mut headers = HashMap::new();
    loop {
        line.clear();
        assert_ne!(read.read_line(&mut line).unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.trim_end().split_once(':').unwrap();
        headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
    }
    let len = if method == "PUT" {
        headers["content-length"].parse().unwrap()
    } else {
        0
    };
    assert!(len <= CHUNK_BYTES + 16);
    let mut body = vec![0; len];
    read.read_exact(&mut body).unwrap();
    Request {
        method,
        path,
        headers,
        body,
    }
}

fn check_token(request: &Request, expected: Option<PublicKey>) -> (String, PublicKey) {
    let encoded = request.headers["authorization"]
        .strip_prefix("Nostr ")
        .unwrap();
    assert!(!encoded.contains('='));
    let event: Event = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(encoded).unwrap()).unwrap();
    event.verify().unwrap();
    assert_eq!(event.kind, Kind::Custom(24_242));
    if let Some(expected) = expected {
        assert_eq!(event.pubkey, expected);
    }
    assert_eq!(event.tags.len(), 4);
    let tags: HashMap<_, _> = event
        .tags
        .iter()
        .map(|tag| {
            let [key, value] = tag.as_slice() else {
                panic!("a scoped tag has two fields")
            };
            (key.as_str(), value.as_str())
        })
        .collect();
    let hash = if request.method == "PUT" {
        assert_eq!(tags["t"], "upload");
        assert_eq!(request.headers["content-type"], "application/octet-stream");
        assert_eq!(
            hex::encode(digest(&request.body)),
            request.headers["x-sha-256"]
        );
        &request.headers["x-sha-256"]
    } else {
        assert_eq!(tags["t"], "get");
        request.path.strip_prefix('/').unwrap()
    };
    assert_eq!(tags["server"], HOST);
    assert_eq!(tags["x"], hash);
    let now = Timestamp::now().as_secs();
    let expiration: u64 = tags["expiration"].parse().unwrap();
    assert!(event.created_at.as_secs() < now && expiration > now && expiration <= now + 120);
    assert!(!event.content.is_empty());
    (hash.to_string(), event.pubkey)
}

enum Action {
    Head,
    Store,
    StoreAndDisconnect,
    WrongDescriptor,
    Get,
    Corrupt,
    Redirect,
    Missing,
    RejectTls,
    PauseHead(mpsc::Sender<()>, mpsc::Receiver<()>),
}

struct Fixture {
    origin: String,
    address: std::net::SocketAddr,
    key: Keys,
    ca: Vec<u8>,
    endpoint: UploadEndpoint,
    server: JoinHandle<()>,
}

impl Fixture {
    fn connector(&self) -> Blossom {
        Blossom::resolved(
            &self.origin,
            self.address,
            &self.ca,
            self.key.clone(),
            self.endpoint,
        )
        .unwrap()
    }
}

fn fixture(endpoint: UploadEndpoint, actions: Vec<Action>) -> Fixture {
    fixture_with_auth(endpoint, actions, true)
}

fn fixture_with_auth(
    endpoint: UploadEndpoint,
    actions: Vec<Action>,
    pinned_signer: bool,
) -> Fixture {
    let certificate = rcgen::generate_simple_self_signed(vec![HOST.into()]).unwrap();
    let cert = certificate.cert.der().clone();
    let ca = cert.to_vec();
    let config = Arc::new(
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert],
                PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der()).into(),
            )
            .unwrap(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let origin = format!("https://{HOST}:{}", address.port());
    let key = Keys::generate();
    let remote_key = pinned_signer.then(|| key.public_key());
    let server = std::thread::spawn(move || {
        let mut blobs: HashMap<String, Vec<u8>> = HashMap::new();
        let mut upload_signer = None;
        for action in actions {
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let mut socket =
                StreamOwned::new(ServerConnection::new(config.clone()).unwrap(), stream);
            if matches!(action, Action::RejectTls) {
                assert!(socket.read(&mut [0]).is_err());
                continue;
            }
            let req = request(&mut socket);
            assert_eq!(socket.conn.server_name(), Some(HOST));
            let (hash, signer) = check_token(&req, remote_key);
            if req.method == "PUT" {
                assert_eq!(*upload_signer.get_or_insert(signer), signer);
            }
            match action {
                Action::RejectTls => unreachable!(),
                Action::Head => {
                    assert_eq!(req.method, "HEAD");
                    let (status, size) = blobs
                        .get(&hash)
                        .map_or(("404 Not Found", 0), |bytes| ("200 OK", bytes.len()));
                    write!(socket, "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/octet-stream\r\nContent-Length: {size}\r\n\r\n").unwrap();
                }
                Action::PauseHead(observed, release) => {
                    assert_eq!(req.method, "HEAD");
                    observed.send(()).unwrap();
                    release.recv_timeout(Duration::from_secs(8)).unwrap();
                    write!(
                        socket,
                        "HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
                    )
                    .unwrap();
                }
                Action::Store | Action::StoreAndDisconnect | Action::WrongDescriptor => {
                    assert_eq!(req.method, "PUT");
                    match endpoint {
                        UploadEndpoint::Bud02 => assert_eq!(req.path, "/upload"),
                        UploadEndpoint::Bud13 => assert_eq!(req.path, format!("/{hash}")),
                    }
                    let size = req.body.len();
                    assert!(!req.body.iter().all(|&byte| byte == 77));
                    assert!(blobs.insert(hash.clone(), req.body).is_none());
                    if matches!(action, Action::StoreAndDisconnect) {
                        socket.conn.send_close_notify();
                    } else {
                        let wrong_length = usize::from(matches!(action, Action::WrongDescriptor));
                        let descriptor = json!({
                            "url": format!("https://unselected.invalid/{hash}.bin"),
                            "sha256": hash, "type": "application/octet-stream",
                            "size": size + wrong_length, "uploaded": 123,
                        })
                        .to_string();
                        write!(socket, "HTTP/1.1 201 Created\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n{:X}\r\n{descriptor}\r\n0\r\n\r\n", descriptor.len()).unwrap();
                    }
                }
                Action::Get | Action::Corrupt => {
                    assert_eq!(req.method, "GET");
                    let bytes = &blobs[&hash];
                    write!(
                        socket,
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                        bytes.len()
                    )
                    .unwrap();
                    if matches!(action, Action::Corrupt) {
                        socket.write_all(&[bytes[0] ^ 1]).unwrap();
                        socket.write_all(&bytes[1..]).unwrap();
                    } else {
                        socket.write_all(bytes).unwrap();
                    }
                }
                Action::Redirect => {
                    assert_eq!(req.method, "GET");
                    write!(socket, "HTTP/1.1 307 Temporary Redirect\r\nConnection: close\r\nContent-Length: 0\r\nLocation: https://unselected.invalid/{hash}\r\n\r\n").unwrap();
                }
                Action::Missing => {
                    assert_eq!(req.method, "GET");
                    write!(
                        socket,
                        "HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
                    )
                    .unwrap();
                }
            }
            socket.flush().unwrap();
        }
    });
    Fixture {
        origin,
        address,
        key,
        ca,
        endpoint,
        server,
    }
}

#[test]
fn blossom_resumes_ciphertext_jobs_and_restores_from_a_verified_mirror() {
    let folder = tempfile::tempdir().unwrap();
    let sender_cache = folder.path().join("outgoing");
    let receiver_cache = folder.path().join("incoming");
    let journal = folder.path().join("uploads.sqlite3");
    let key = [29; 32];
    let room = [5; 32];
    let operation = [19; 32];
    let size = CHUNK_BYTES as u64 + 133;
    let mut sender = AttachmentStore::open(&sender_cache).unwrap();
    let manifest = Manifest::prepare(io::repeat(77).take(size), room, size, &mut sender, &|| {
        false
    })
    .unwrap();
    let mut jobs = AttachmentJobs::open(&journal, &key).unwrap();
    jobs.remember(operation, &manifest).unwrap();
    jobs.remember(operation, &manifest).unwrap();

    let primary = fixture(
        UploadEndpoint::Bud02,
        vec![
            Action::Head,
            Action::StoreAndDisconnect,
            Action::Head,
            Action::Head,
            Action::Store,
            Action::Corrupt,
            Action::Redirect,
        ],
    );
    let mirror = fixture(
        UploadEndpoint::Bud13,
        vec![
            Action::Head,
            Action::Store,
            Action::Head,
            Action::Store,
            Action::Get,
            Action::Get,
        ],
    );
    let mut remote = primary.connector();
    assert!(matches!(
        publish(&manifest, &sender, &mut remote, &|| false),
        Err(AttachmentError::Io(_))
    ));
    drop((jobs, manifest, sender, remote));
    assert!(AttachmentJobs::open(&journal, &[30; 32]).is_err());
    let mut jobs = AttachmentJobs::open(&journal, &key).unwrap();
    let manifest = jobs.load(operation).unwrap().unwrap();
    let sender = AttachmentStore::open(&sender_cache).unwrap();
    let mut remote = primary.connector();
    let mut fallback = mirror.connector();
    publish(&manifest, &sender, &mut remote, &|| false).unwrap();
    publish(&manifest, &sender, &mut fallback, &|| false).unwrap();

    let mut receiver = AttachmentStore::open(&receiver_cache).unwrap();
    let calls = Cell::new(0);
    let stop_after_first_part = || {
        calls.set(calls.get() + 1);
        calls.get() > 3
    };
    let origins = [remote, fallback];
    assert!(matches!(
        fetch_to_cache(&manifest, &mut receiver, &origins, &stop_after_first_part),
        Err(AttachmentError::Cancelled)
    ));
    drop(receiver);
    let mut receiver = AttachmentStore::open(&receiver_cache).unwrap();
    fetch_to_cache(&manifest, &mut receiver, &origins, &|| false).unwrap();
    let mut recovered = Vec::new();
    manifest
        .restore(Profile::Native, room, &receiver, &mut recovered, &|| false)
        .unwrap();
    assert_eq!(recovered.len() as u64, size);
    assert!(recovered.iter().all(|&value| value == 77));

    let other = Manifest::prepare(&b"different"[..], room, 9, &mut receiver, &|| false).unwrap();
    assert_eq!(
        jobs.remember(operation, &other),
        Err(SdkError::OperationConflict)
    );
    assert!(jobs.finish(operation).unwrap());
    assert!(jobs.load(operation).unwrap().is_none());
    primary.server.join().unwrap();
    mirror.server.join().unwrap();
}

#[test]
fn blossom_rejects_mismatched_upload_descriptor() {
    let fixture = fixture(UploadEndpoint::Bud13, vec![Action::WrongDescriptor]);
    let bytes = [12; 17];
    let error = fixture
        .connector()
        .upload(digest(&bytes), &bytes)
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    fixture.server.join().unwrap();
}

fn record(id: u8, revision: u64, value: SnapshotValue) -> MessageSnapshot {
    MessageSnapshot {
        id: [id; 32],
        revision,
        value,
    }
}

struct SnapshotMirror(HashMap<Digest, Vec<u8>>);

impl Mirror for SnapshotMirror {
    fn get(&self, hash: &Digest, limit: usize) -> Option<Vec<u8>> {
        self.0
            .get(hash)
            .filter(|bytes| bytes.len() <= limit)
            .cloned()
    }
}

#[test]
fn vault_resumes_incremental_replication_and_recovers_verified_history_from_mirror() {
    let folder = tempfile::tempdir().unwrap();
    let origin_path = folder.path().join("vault-origin.sqlite3");
    let recovered_path = folder.path().join("vault-recovered.sqlite3");
    let local_key = [50; 32];
    let account = [51; 32];
    let key = [52; 32];
    let mut writer = VaultStore::open(&origin_path, &local_key, account, key).unwrap();
    let first = writer
        .append(
            None,
            [vec![
                record(3, 1, SnapshotValue::Text("earlier".into())),
                record(4, 1, SnapshotValue::ViewOnce),
            ]],
        )
        .unwrap();
    let primary = fixture(
        UploadEndpoint::Bud02,
        vec![
            Action::Head,
            Action::StoreAndDisconnect,
            Action::Head,
            Action::Head,
            Action::Store,
            Action::Head,
            Action::Store,
            Action::Head,
            Action::Store,
            Action::Get,
            Action::Missing,
            Action::Get,
            Action::Get,
            Action::Corrupt,
        ],
    );
    let mirror = fixture(
        UploadEndpoint::Bud13,
        vec![
            Action::Head,
            Action::Store,
            Action::Head,
            Action::Store,
            Action::Head,
            Action::Store,
            Action::Head,
            Action::Store,
            Action::Get,
        ],
    );
    assert!(matches!(
        writer.flush(&mut primary.connector(), &|| false),
        Err(VaultStoreError::Transfer(_))
    ));
    drop(writer);

    assert!(matches!(
        VaultStore::open(&origin_path, &local_key, account, [53; 32]),
        Err(VaultStoreError::Local(SdkError::Policy))
    ));
    let mut writer = VaultStore::open(&origin_path, &local_key, account, key).unwrap();
    assert_eq!(writer.head().unwrap(), Some(first));
    assert_eq!(
        writer.flush(&mut primary.connector(), &|| false).unwrap(),
        2
    );
    assert!(matches!(
        writer.append(None, std::iter::empty()),
        Err(VaultStoreError::Archive(VaultError::Checkpoint))
    ));
    let result = writer.append(
        Some(first),
        [
            vec![record(3, 2, SnapshotValue::Deleted)],
            vec![record(6, 1, SnapshotValue::Text("x".repeat(1024 * 1024)))],
        ],
    );
    assert!(matches!(
        result,
        Err(VaultStoreError::Archive(VaultError::Format))
    ));
    assert_eq!(writer.head().unwrap(), Some(first));
    let second = writer
        .append(
            Some(first),
            [vec![
                record(3, 3, SnapshotValue::Deleted),
                record(
                    5,
                    1,
                    SnapshotValue::Text("<script>escape()</script>".into()),
                ),
            ]],
        )
        .unwrap();
    assert_eq!(
        writer.flush(&mut primary.connector(), &|| false).unwrap(),
        2
    );
    assert_eq!(writer.flush(&mut mirror.connector(), &|| false).unwrap(), 4);
    assert_eq!(writer.flush(&mut mirror.connector(), &|| false).unwrap(), 0);

    let remote = primary.connector();
    let fallback = mirror.connector();
    let mut reader = VaultStore::open(&recovered_path, &local_key, account, key).unwrap();
    assert!(matches!(
        reader.restore(first, second, &[&remote]),
        Err(VaultStoreError::Archive(VaultError::Checkpoint))
    ));
    let partial = reader.restore(second, second, &[&remote]).unwrap();
    assert_eq!(partial.missing.len(), 1);
    assert_eq!(partial.records().count(), 0);
    assert!(matches!(
        reader.append(Some(second), std::iter::empty()),
        Err(VaultStoreError::Archive(VaultError::Checkpoint))
    ));
    drop(reader);
    let mut reader = VaultStore::open(&recovered_path, &local_key, account, key).unwrap();
    assert!(matches!(
        reader.restore(first, first, &[]),
        Err(VaultStoreError::Archive(VaultError::Checkpoint))
    ));
    let archive = reader
        .restore(second, second, &[&remote, &fallback])
        .unwrap();
    assert!(archive.missing.is_empty());
    assert_eq!(
        archive
            .records()
            .map(|message| message.id)
            .collect::<Vec<_>>(),
        vec![[3; 32], [5; 32]]
    );
    assert!(
        archive
            .export_html()
            .contains("&lt;script&gt;escape()&lt;/script&gt;")
    );
    let json = String::from_utf8(archive.export_json().unwrap()).unwrap();
    assert!(!json.contains("earlier"));
    assert!(!json.contains("view_once"));
    assert!(json.contains("deleted"));
    drop(reader);

    let fork = Vault::new(account, key);
    let alpha = fork.append(None, Vec::new()).unwrap();
    let beta = fork.append(Some(alpha.head), Vec::new()).unwrap();
    let gamma = fork.append(Some(beta.head), Vec::new()).unwrap();
    let remote_fork = SnapshotMirror(
        alpha
            .objects
            .into_iter()
            .chain(beta.objects)
            .chain(gamma.objects)
            .collect(),
    );
    let mut reader = VaultStore::open(&recovered_path, &local_key, account, key).unwrap();
    assert!(matches!(
        reader.restore(gamma.head, gamma.head, &[&remote_fork]),
        Err(VaultStoreError::Archive(VaultError::Checkpoint))
    ));
    assert_eq!(reader.head().unwrap(), Some(second));
    assert_eq!(
        reader
            .restore(second, second, &[])
            .unwrap()
            .export_json()
            .unwrap(),
        json.as_bytes()
    );
    primary.server.join().unwrap();
    mirror.server.join().unwrap();
}

unsafe extern "C" {
    fn iskra_x_account_open(path: *const c_char, key: *const u8) -> u64;
    fn iskra_x_account_close(id: u64);
    fn iskra_x_account_request(id: u64, bytes: *const u8, length: usize) -> *mut c_char;
    fn iskra_x_account_free(reply: *mut c_char);

    fn iskra_x_attachment_open(account: u64, directory: *const c_char, key: *const u8) -> u64;
    fn iskra_x_attachment_request(id: u64, bytes: *const u8, length: usize) -> *mut c_char;
    fn iskra_x_attachment_descriptor(
        id: u64,
        bytes: *const u8,
        length: usize,
        wrapping_key: *const u8,
    ) -> *mut c_char;
    fn iskra_x_attachment_free(reply: *mut c_char);
    fn iskra_x_attachment_close(id: u64);
}

struct Account(u64);

impl Account {
    fn open(path: &Path) -> Self {
        let path = CString::new(path.to_str().unwrap()).unwrap();
        let account = Self(unsafe { iskra_x_account_open(path.as_ptr(), [11u8; 32].as_ptr()) });
        assert_ne!(account.0, 0);
        account
    }

    fn register(&self, name: &str) -> String {
        let password = "native attachment fixture account password";
        let kit = self.request(json!({
            "command":"register", "name":name, "device":"Phone", "password":password,
        }));
        let confirmed = self.request(json!({
            "command":"confirm_export",
            "file":kit["file"], "recovery_key":kit["recovery_key"], "password":password,
        }));
        confirmed["selected"].as_str().unwrap().to_owned()
    }

    fn request(&self, command: Value) -> Value {
        let bytes = serde_json::to_vec(&command).unwrap();
        let pointer = unsafe { iskra_x_account_request(self.0, bytes.as_ptr(), bytes.len()) };
        let reply = from_abi(pointer, iskra_x_account_free);
        assert!(reply["error"].is_null(), "{reply}");
        reply["data"].clone()
    }
}

impl Drop for Account {
    fn drop(&mut self) {
        unsafe { iskra_x_account_close(self.0) };
    }
}

fn from_abi(pointer: *mut c_char, free: unsafe extern "C" fn(*mut c_char)) -> Value {
    assert!(!pointer.is_null());
    let reply: Value =
        serde_json::from_slice(unsafe { CStr::from_ptr(pointer) }.to_bytes()).unwrap();
    unsafe { free(pointer) };
    assert_eq!(reply["version"], 1);
    reply
}

fn open_attachment(account: &Account, path: &Path, key: u8) -> u64 {
    let path = CString::new(path.to_str().unwrap()).unwrap();
    let handle = unsafe { iskra_x_attachment_open(account.0, path.as_ptr(), [key; 32].as_ptr()) };
    assert_ne!(handle, 0);
    handle
}

fn attachment_request(handle: u64, command: Value) -> Value {
    let bytes = serde_json::to_vec(&command).unwrap();
    let pointer = unsafe { iskra_x_attachment_request(handle, bytes.as_ptr(), bytes.len()) };
    from_abi(pointer, iskra_x_attachment_free)
}

fn descriptor_request(handle: u64, command: Value, key: u8) -> Value {
    let bytes = serde_json::to_vec(&command).unwrap();
    let pointer = unsafe {
        iskra_x_attachment_descriptor(handle, bytes.as_ptr(), bytes.len(), [key; 32].as_ptr())
    };
    from_abi(pointer, iskra_x_attachment_free)
}

fn route(fixture: &Fixture) -> Value {
    let upload = match fixture.endpoint {
        UploadEndpoint::Bud02 => "bud02",
        UploadEndpoint::Bud13 => "bud13",
    };
    json!({
        "origin": fixture.origin, "address": fixture.address.to_string(),
        "certificate": STANDARD.encode(&fixture.ca), "upload": upload,
    })
}

#[test]
fn signed_attachment_abi_resumes_no_plaintext_crosses_https_and_output_is_verified() {
    signed_attachment_flow(false);
}

#[test]
fn signed_attachment_abi_keeps_payloads_on_explicit_socks_and_http_proxies() {
    signed_attachment_flow(true);
}

fn signed_attachment_flow(private: bool) {
    let temp = tempfile::tempdir().unwrap();
    let sender = Account::open(&temp.path().join("sender-account"));
    sender.register("Synthetic sender");
    let receiver = Account::open(&temp.path().join("receiver-account"));
    receiver.register("Synthetic receiver");
    let sender_path = temp.path().join("sender-files");
    let receiver_path = temp.path().join("receiver-files");
    let mut sending = open_attachment(&sender, &sender_path, 12);
    let source = temp.path().join("original.bin");
    let mut clear = vec![77; CHUNK_BYTES];
    clear.extend_from_slice(b"verified tail");
    std::fs::write(&source, &clear).unwrap();
    let operation = "11".repeat(32);
    let room = "22".repeat(32);
    let command = json!({"command":"prepare","operation":operation,"room":room,"source":source});
    let prepared = attachment_request(sending, command);
    assert_eq!(prepared["data"]["chunks"], 2, "{prepared}");
    assert_eq!(prepared["data"]["bytes"], clear.len(), "{prepared}");
    let seal = json!({"command":"seal","operation":operation,"room":room});
    assert_eq!(
        descriptor_request(sending, seal.clone(), 42)["error"],
        "policy"
    );
    let rejecting = fixture_with_auth(UploadEndpoint::Bud02, vec![Action::RejectTls], false);
    let unrelated = rcgen::generate_simple_self_signed(vec![HOST.into()]).unwrap();
    let (mut untrusted_route, rejected_proxy) = if private {
        let (route, worker) = proxy::selected(&rejecting, proxy::Kind::HttpConnect, 1);
        (route, Some(worker))
    } else {
        (route(&rejecting), None)
    };
    untrusted_route["certificate"] = json!(STANDARD.encode(unrelated.cert.der()));
    let rejected = attachment_request(
        sending,
        json!({"command":"upload","operation":operation,"room":room,"route":untrusted_route}),
    );
    assert_eq!(rejected["error"], "storage");
    rejecting.server.join().unwrap();
    if let Some(worker) = rejected_proxy {
        worker.join().unwrap();
    }

    let mut actions = vec![
        Action::Head,
        Action::StoreAndDisconnect,
        Action::Head,
        Action::Head,
        Action::Store,
        Action::Corrupt,
    ];
    if private {
        actions.push(Action::Redirect);
    }
    actions.extend([Action::Get, Action::Get]);
    let fixture = fixture_with_auth(UploadEndpoint::Bud02, actions, false);
    let (upload_route, restore_route, proxies) = if private {
        let (upload, sending_proxy) = proxy::selected(&fixture, proxy::Kind::Socks5, 5);
        let (restore, receiving_proxy) = proxy::selected(&fixture, proxy::Kind::HttpConnect, 4);
        (upload, restore, vec![sending_proxy, receiving_proxy])
    } else {
        (route(&fixture), route(&fixture), Vec::new())
    };
    let upload = json!({"command":"upload","operation":operation,"room":room,"route":upload_route});
    if private {
        let mut both = upload.clone();
        both["route"]["address"] = json!(fixture.address.to_string());
        assert_eq!(
            attachment_request(sending, both)["error"],
            "invalid_request"
        );
        let unavailable = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut refused = upload.clone();
        refused["route"]["proxy"]["address"] = json!(unavailable.local_addr().unwrap().to_string());
        drop(unavailable);
        assert_eq!(attachment_request(sending, refused)["error"], "storage");
    }
    let incomplete = attachment_request(sending, upload.clone());
    assert_eq!(incomplete["error"], "storage", "{incomplete}");
    unsafe { iskra_x_attachment_close(sending) };
    sending = open_attachment(&sender, &sender_path, 12);
    let uploaded = attachment_request(sending, upload);
    assert_eq!(uploaded["data"]["uploaded"], true, "{uploaded}");
    let exported = descriptor_request(sending, seal, 42);
    let descriptor = &exported["data"]["descriptor"];
    assert!(descriptor.as_str().is_some(), "{exported}");
    assert_eq!(exported["data"].as_object().unwrap().len(), 1);
    assert!(
        !STANDARD
            .decode(descriptor.as_str().unwrap())
            .unwrap()
            .is_empty()
    );
    unsafe { iskra_x_attachment_close(sending) };

    let receiving = open_attachment(&receiver, &receiver_path, 13);
    let import =
        json!({"command":"import","operation":operation,"room":room,"descriptor":descriptor});
    assert_eq!(
        descriptor_request(receiving, import.clone(), 43)["error"],
        "mls"
    );
    let mut wrong_room = import.clone();
    wrong_room["room"] = json!("33".repeat(32));
    assert_eq!(
        descriptor_request(receiving, wrong_room, 42)["error"],
        "mls"
    );
    let imported = descriptor_request(receiving, import, 42);
    assert_eq!(imported["data"]["bytes"], clear.len(), "{imported}");

    let restore = json!({"command":"restore","operation":operation,"room":room,
        "routes":[restore_route],"filename":"проверенный.bin"});
    if private {
        let mut mixed = restore.clone();
        mixed["routes"] = json!([restore_route, route(&fixture)]);
        assert_eq!(
            attachment_request(receiving, mixed)["error"],
            "invalid_request"
        );
    }
    let mut unsafe_output = restore.clone();
    unsafe_output["filename"] = json!("../escape.bin");
    assert_eq!(
        attachment_request(receiving, unsafe_output)["error"],
        "invalid_request"
    );
    let corrupt = attachment_request(receiving, restore.clone());
    assert!(corrupt["data"].is_null(), "{corrupt}");
    if private {
        let redirect = attachment_request(receiving, restore.clone());
        assert_eq!(redirect["error"], "storage");
    }
    assert_eq!(
        std::fs::read_dir(receiver_path.join("verified-exports"))
            .unwrap()
            .count(),
        0
    );
    let restored = attachment_request(receiving, restore);
    let path = Path::new(restored["data"]["path"].as_str().unwrap());
    assert!(
        path.starts_with(
            receiver_path
                .canonicalize()
                .unwrap()
                .join("verified-exports")
        )
    );
    assert_eq!(std::fs::read(path).unwrap(), clear);
    unsafe { iskra_x_attachment_close(receiving) };
    fixture.server.join().unwrap();
    for proxy in proxies {
        proxy.join().unwrap();
    }
}

#[test]
fn attachment_selection_and_close_cancel_a_stalled_network_command() {
    let temp = tempfile::tempdir().unwrap();
    let account = Account::open(&temp.path().join("account"));
    let first = account.register("First selected device");
    let second = account.register("Second selected device");
    account.request(json!({"command":"select","id":first}));
    let account_files = temp.path().join("attachments");
    let handle = open_attachment(&account, &account_files, 14);
    let source = temp.path().join("file.bin");
    std::fs::write(&source, b"synthetic attachment").unwrap();
    let room = "56".repeat(32);
    let operation = "98".repeat(32);
    let ready = attachment_request(
        handle,
        json!({"command":"prepare","operation":operation,"room":room,"source":source}),
    );
    assert!(ready["data"].is_object(), "{ready}");
    let (observed, on_wire) = mpsc::channel();
    let (release, may_reply) = mpsc::channel();
    let fixture = fixture_with_auth(
        UploadEndpoint::Bud02,
        vec![Action::PauseHead(observed, may_reply)],
        false,
    );
    let command =
        json!({"command":"upload","operation":operation,"room":room,"route":route(&fixture)});
    let (completed, outcome) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        completed.send(attachment_request(handle, command)).unwrap();
    });
    on_wire.recv_timeout(Duration::from_secs(5)).unwrap();
    let selection = account.request(json!({"command":"select","id":second}));
    assert_eq!(selection["selected"], second);
    let status = attachment_request(
        handle,
        json!({"command":"status","operation":operation,"room":room}),
    );
    assert_eq!(status["error"], "policy", "{status}");
    unsafe { iskra_x_attachment_close(handle) };
    assert!(outcome.try_recv().is_err());
    release.send(()).unwrap();
    let reply = outcome.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(reply["error"], "cancelled", "{reply}");
    worker.join().unwrap();
    fixture.server.join().unwrap();
    let path = CString::new(account_files.to_str().unwrap()).unwrap();
    assert_eq!(
        unsafe { iskra_x_attachment_open(account.0, path.as_ptr(), [14u8; 32].as_ptr()) },
        0
    );
    account.request(json!({"command":"select","id":first}));
    let reopened = open_attachment(&account, &account_files, 14);
    let status = attachment_request(
        reopened,
        json!({"command":"status","operation":operation,"room":room}),
    );
    assert_eq!(status["data"]["uploaded"], false, "{status}");
    unsafe { iskra_x_attachment_close(reopened) };
}
