use std::{
    cell::Cell,
    collections::HashMap,
    io::{self, BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::Arc,
    thread::JoinHandle,
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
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
use nostr::prelude::{Event, Keys, Kind, Timestamp};
use rustls::{ServerConfig, ServerConnection, StreamOwned, pki_types::PrivatePkcs8KeyDer};
use serde_json::json;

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

fn check_token(request: &Request, key: &Keys) -> String {
    let encoded = request.headers["authorization"]
        .strip_prefix("Nostr ")
        .unwrap();
    assert!(!encoded.contains('='));
    let event: Event = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(encoded).unwrap()).unwrap();
    event.verify().unwrap();
    assert_eq!(event.kind, Kind::Custom(24_242));
    assert_eq!(event.pubkey, key.public_key());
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
    hash.to_string()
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
    let remote_key = key.clone();
    let server = std::thread::spawn(move || {
        let mut blobs: HashMap<String, Vec<u8>> = HashMap::new();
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
            let req = request(&mut socket);
            assert_eq!(socket.conn.server_name(), Some(HOST));
            let hash = check_token(&req, &remote_key);
            match action {
                Action::Head => {
                    assert_eq!(req.method, "HEAD");
                    let (status, size) = blobs
                        .get(&hash)
                        .map_or(("404 Not Found", 0), |bytes| ("200 OK", bytes.len()));
                    write!(socket, "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/octet-stream\r\nContent-Length: {size}\r\n\r\n").unwrap();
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
