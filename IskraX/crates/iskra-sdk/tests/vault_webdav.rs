use std::{
    collections::HashMap,
    ffi::{CStr, CString, c_char},
    io::{self, BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use iskra_x_core::{
    accounts::{Digest, digest},
    vault::{Head, MessageSnapshot, Mirror, SnapshotValue, VaultError},
};
use iskra_x_sdk::{
    PrivateProxy,
    accounts::Opening,
    attachment_store::BlobUploads,
    vault_store::{Replica, VaultStore, VaultStoreError, VaultWebDav, WebDavCredentials},
};
use rustls::{ServerConfig, ServerConnection, StreamOwned, pki_types::PrivatePkcs8KeyDer};
use serde_json::{Value, json};

const HOST: &str = "vault-webdav.fixture.invalid";
const COLLECTION: &str = "/fixture/private-vault/";
const PASSWORD: &str = "test vault Kit opening password";
const SECRET_TEXT: &str = "synthetic private history only inside Vault ciphertext";
const BASIC_PASSWORD: &str = "test-only webdav password";
const BEARER: &str = "test-only_webdav.token";

#[derive(Default)]
struct Control {
    objects: HashMap<Digest, Vec<u8>>,
    reads: HashMap<Digest, usize>,
    puts: HashMap<Digest, usize>,
    corrupt: Option<Digest>,
    disconnected: Option<Digest>,
    lose_next_put_reply: bool,
    redirect: Option<String>,
}

struct Fixture {
    address: SocketAddr,
    ca: Vec<u8>,
    state: Arc<Mutex<Control>>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Fixture {
    fn new(basic: bool) -> Self {
        let identity = rcgen::generate_simple_self_signed(vec![HOST.into()]).unwrap();
        let ca = identity.cert.der().to_vec();
        let tls = Arc::new(
            ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(
                    vec![identity.cert.der().clone()],
                    PrivatePkcs8KeyDer::from(identity.signing_key.serialize_der()).into(),
                )
                .unwrap(),
        );
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(Control::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let server_state = Arc::clone(&state);
        let server_stop = Arc::clone(&stop);
        let auth = if basic {
            format!(
                "Basic {}",
                STANDARD.encode(format!("fixture:{BASIC_PASSWORD}"))
            )
        } else {
            format!("Bearer {BEARER}")
        };
        let worker = thread::spawn(move || {
            while !server_stop.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((socket, _)) => serve(&tls, socket, &server_state, &auth),
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5))
                    }
                    Err(error) => panic!("HTTPS fixture accept failed: {error}"),
                }
            }
        });
        Self {
            address,
            ca,
            state,
            stop,
            worker: Some(worker),
        }
    }

    fn url(&self, host: &str) -> String {
        format!("https://{host}:{}{COLLECTION}", self.address.port())
    }

    fn connect(&self, basic: bool, slot: u8) -> VaultWebDav {
        let credentials = if basic {
            WebDavCredentials::basic("fixture", BASIC_PASSWORD).unwrap()
        } else {
            WebDavCredentials::bearer(BEARER).unwrap()
        };
        VaultWebDav::resolved(
            &self.url(HOST),
            self.address,
            &self.ca,
            [slot; 32],
            credentials,
        )
        .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let result = worker.join();
            if !thread::panicking() {
                result.unwrap();
            }
        }
    }
}

fn serve(tls: &Arc<ServerConfig>, socket: TcpStream, state: &Mutex<Control>, auth: &str) {
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(8)))
        .unwrap();
    socket
        .set_write_timeout(Some(Duration::from_secs(8)))
        .unwrap();
    let mut tls = StreamOwned::new(ServerConnection::new(Arc::clone(tls)).unwrap(), socket);
    let mut input = BufReader::new(&mut tls);
    let mut line = String::new();
    if input.read_line(&mut line).is_err() || line.is_empty() {
        return;
    }
    let mut parts = line.split_ascii_whitespace();
    let method = parts.next().unwrap();
    let path = parts.next().unwrap();
    let hash: Digest = hex::decode(path.strip_prefix(COLLECTION).unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    let method = method.to_owned();
    let mut headers = HashMap::new();
    loop {
        line.clear();
        assert_ne!(input.read_line(&mut line).unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        let (key, value) = line.trim_end().split_once(':').unwrap();
        headers.insert(key.to_ascii_lowercase(), value.trim().to_owned());
    }
    assert!(
        headers
            .get("authorization")
            .is_some_and(|value| value == auth),
        "wrong HTTPS test authorization"
    );
    let mut control = state.lock().unwrap();
    let (status, body, location) = match method.as_str() {
        "GET" => {
            *control.reads.entry(hash).or_default() += 1;
            if let Some(location) = &control.redirect {
                ("307 Temporary Redirect", vec![], Some(location.clone()))
            } else if let Some(stored) = control.objects.get(&hash) {
                let mut bytes = stored.clone();
                if control.corrupt == Some(hash) {
                    bytes[0] ^= 1;
                }
                ("200 OK", bytes, None)
            } else {
                ("404 Not Found", vec![], None)
            }
        }
        "PUT" => {
            let len: usize = headers["content-length"].parse().unwrap();
            assert!((1..=8 * 1024 * 1024).contains(&len));
            assert_eq!(headers["if-none-match"], "*");
            assert_eq!(headers["content-type"], "application/octet-stream");
            let mut bytes = vec![0; len];
            input.read_exact(&mut bytes).unwrap();
            assert_eq!(digest(&bytes), hash);
            assert!(
                !bytes
                    .windows(SECRET_TEXT.len())
                    .any(|part| part == SECRET_TEXT.as_bytes())
            );
            *control.puts.entry(hash).or_default() += 1;
            if let std::collections::hash_map::Entry::Vacant(slot) = control.objects.entry(hash) {
                slot.insert(bytes);
                if std::mem::take(&mut control.lose_next_put_reply) {
                    control.disconnected = Some(hash);
                    tls.conn.send_close_notify();
                    tls.flush().unwrap();
                    return;
                }
                ("201 Created", vec![], None)
            } else {
                ("412 Precondition Failed", vec![], None)
            }
        }
        _ => panic!("unexpected WebDAV method"),
    };
    drop(control);
    assert_eq!(tls.conn.server_name(), Some(HOST));
    write!(
        tls,
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    )
    .unwrap();
    if let Some(location) = location {
        write!(tls, "Location: {location}\r\n").unwrap();
    }
    tls.write_all(b"\r\n").unwrap();
    tls.write_all(&body).unwrap();
    tls.conn.send_close_notify();
    tls.flush().unwrap();
}

unsafe extern "C" {
    fn iskra_x_account_open(path: *const c_char, key: *const u8) -> u64;
    fn iskra_x_account_close(id: u64);
    fn iskra_x_account_request(id: u64, bytes: *const u8, length: usize) -> *mut c_char;
    fn iskra_x_account_free(reply: *mut c_char);
}

struct Account(u64);

impl Account {
    fn open(path: &Path) -> Self {
        let path = CString::new(path.to_str().unwrap()).unwrap();
        let id = unsafe { iskra_x_account_open(path.as_ptr(), [35; 32].as_ptr()) };
        assert_ne!(id, 0);
        Self(id)
    }

    fn request(&self, request: Value) -> Value {
        let bytes = serde_json::to_vec(&request).unwrap();
        let reply = unsafe { iskra_x_account_request(self.0, bytes.as_ptr(), bytes.len()) };
        assert!(!reply.is_null());
        let value: Value =
            serde_json::from_slice(unsafe { CStr::from_ptr(reply) }.to_bytes()).unwrap();
        unsafe { iskra_x_account_free(reply) };
        assert!(
            value["error"].is_null(),
            "Vault test account request failed"
        );
        value["data"].clone()
    }
}

impl Drop for Account {
    fn drop(&mut self) {
        unsafe { iskra_x_account_close(self.0) };
    }
}

fn message(revision: u64) -> MessageSnapshot {
    MessageSnapshot {
        id: [7; 32],
        revision,
        value: SnapshotValue::Text(SECRET_TEXT.to_owned()),
    }
}

#[test]
fn selected_account_vault_retries_and_exact_checkpoint_restores_through_webdav() {
    let temp = tempfile::tempdir().unwrap();
    let account = Account::open(&temp.path().join("account"));
    let kit = account.request(
        json!({"command":"register","name":"Vault fixture","device":"Primary","password":PASSWORD}),
    );
    account.request(json!({"command":"confirm_export","file":kit["file"],"recovery_key":kit["recovery_key"],"password":PASSWORD}));
    let open = || {
        Opening::new(
            &STANDARD.decode(kit["file"].as_str().unwrap()).unwrap(),
            PASSWORD.as_bytes(),
            kit["recovery_key"].as_str().unwrap(),
            None,
            1_800_000_000,
        )
        .unwrap()
    };
    let writer_path = temp.path().join("writer");
    let mut writer = VaultStore::open_selected(account.0, &writer_path, &[3; 32]).unwrap();
    let first = writer.append(None, [vec![message(1)]]).unwrap();
    let primary = Fixture::new(true);
    primary.state.lock().unwrap().lose_next_put_reply = true;
    let mut target = primary.connect(true, 51);
    assert!(matches!(
        writer.flush(&mut target, &|| false),
        Err(VaultStoreError::Transfer(_))
    ));
    let uncertain = primary.state.lock().unwrap().disconnected.unwrap();
    let slot = target.replica_id();
    drop(target);
    drop(writer);

    let mut writer = VaultStore::open_selected(account.0, &writer_path, &[3; 32]).unwrap();
    let mut target = primary.connect(true, 51);
    assert_eq!(target.replica_id(), slot);
    assert_ne!(primary.connect(true, 52).replica_id(), slot);
    assert_eq!(writer.flush(&mut target, &|| false).unwrap(), 2);
    assert_eq!(primary.state.lock().unwrap().puts[&uncertain], 1);
    let second = writer.append(Some(first), [vec![message(2)]]).unwrap();
    assert_eq!(writer.flush(&mut target, &|| false).unwrap(), 2);

    let fallback = Fixture::new(false);
    let mut other = fallback.connect(false, 53);
    assert_eq!(writer.flush(&mut other, &|| false).unwrap(), 4);
    drop(writer);
    let writer = VaultStore::open_selected(account.0, &writer_path, &[3; 32]).unwrap();
    assert_eq!(
        writer
            .flush(&mut primary.connect(true, 51), &|| false)
            .unwrap(),
        0
    );
    assert_eq!(
        writer
            .flush(&mut fallback.connect(false, 53), &|| false)
            .unwrap(),
        0
    );

    primary.state.lock().unwrap().corrupt = Some(second.hash);
    assert!(target.get(&second.hash, 8 * 1024 * 1024).is_none());
    let receiver = temp.path().join("receiver");
    let mut journal = VaultStore::open_selected(account.0, &receiver, &[4; 32]).unwrap();
    assert!(matches!(
        journal.restore(first, second, &[&target, &other]),
        Err(VaultStoreError::Archive(VaultError::Checkpoint))
    ));
    let archive = journal.restore(second, second, &[&target, &other]).unwrap();
    assert!(archive.missing.is_empty());
    assert_eq!(archive.records().collect::<Vec<_>>(), vec![&message(2)]);
    assert!(fallback.state.lock().unwrap().reads[&second.hash] >= 2);
    drop(journal);
    let mut journal = VaultStore::open_selected(account.0, &receiver, &[4; 32]).unwrap();
    assert!(matches!(
        journal.restore(first, first, &[&other]),
        Err(VaultStoreError::Archive(VaultError::Checkpoint))
    ));
    assert_eq!(
        journal
            .restore(second, second, &[])
            .unwrap()
            .records()
            .collect::<Vec<_>>(),
        vec![&message(2)]
    );
    drop(account);

    let kit = open();
    assert!(kit.request().is_none());
    let recovered = kit
        .restore_vault_mirrors(second, &[&target, &other])
        .unwrap();
    assert!(recovered.missing.is_empty());
    assert_eq!(recovered.records().collect::<Vec<_>>(), vec![&message(2)]);
    let unverified = Head {
        revision: second.revision,
        hash: [79; 32],
    };
    match kit.restore_vault_mirrors(unverified, &[&target, &other]) {
        Ok(result) => assert_eq!(result.records().count(), 0),
        Err(error) => assert_eq!(error, VaultError::Checkpoint),
    }
}

#[test]
fn webdav_checks_bounds_conflicts_and_tls_and_never_follows_location() {
    let fixture = Fixture::new(false);
    let mut target = fixture.connect(false, 51);
    let bytes = b"opaque test ciphertext";
    let hash = digest(bytes);
    assert!(target.upload([23; 32], bytes).is_err());
    assert_eq!(target.upload(hash, bytes).unwrap(), (hash, bytes.len()));
    assert_eq!(target.upload(hash, bytes).unwrap(), (hash, bytes.len()));
    assert_eq!(target.get(&hash, bytes.len()).unwrap(), bytes);
    assert!(target.get(&hash, bytes.len() - 1).is_none());
    fixture.state.lock().unwrap().corrupt = Some(hash);
    assert!(target.upload(hash, bytes).is_err());

    let wrong_tls = VaultWebDav::resolved(
        &fixture.url("wrong.fixture.invalid"),
        fixture.address,
        &fixture.ca,
        [51; 32],
        WebDavCredentials::anonymous(),
    )
    .unwrap();
    let before = fixture.state.lock().unwrap().reads[&hash];
    assert!(wrong_tls.get(&hash, 99).is_none());
    assert_eq!(fixture.state.lock().unwrap().reads[&hash], before);

    let direct_canary = TcpListener::bind("127.0.0.1:0").unwrap();
    direct_canary.set_nonblocking(true).unwrap();
    let location = format!(
        "http://{}/credential-canary",
        direct_canary.local_addr().unwrap()
    );
    fixture.state.lock().unwrap().redirect = Some(location);
    let err = target.present(&hash, bytes.len()).unwrap_err();
    assert_eq!(err.to_string(), "Vault WebDAV HTTP status 307");
    assert!(
        matches!(direct_canary.accept(), Err(error) if error.kind() == io::ErrorKind::WouldBlock)
    );

    let proxy_canary = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_addr = proxy_canary.local_addr().unwrap();
    let origin_port = fixture.address.port();
    let proxy = thread::spawn(move || {
        let (mut client, _) = proxy_canary.accept().unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        let expected =
            format!("CONNECT {HOST}:{origin_port} HTTP/1.1\r\nHost: {HOST}:{origin_port}\r\n\r\n");
        let mut bytes = vec![0; expected.len()];
        client.read_exact(&mut bytes).unwrap();
        assert_eq!(bytes, expected.as_bytes());
        client.write_all(b"HTTP/1.1 403 Refused\r\n\r\n").unwrap();
    });
    let failed = VaultWebDav::proxied(
        &fixture.url(HOST),
        PrivateProxy::HttpConnect(proxy_addr),
        &fixture.ca,
        [52; 32],
        WebDavCredentials::bearer(BEARER).unwrap(),
    )
    .unwrap();
    let before = fixture.state.lock().unwrap().reads[&hash];
    assert!(failed.get(&hash, 99).is_none());
    proxy.join().unwrap();
    assert_eq!(fixture.state.lock().unwrap().reads[&hash], before);
}

#[test]
fn webdav_rejects_ambiguous_collection_and_header_values() {
    let fixture = Fixture::new(false);
    for suffix in [
        "/",
        "/nested/../",
        "/escaped%2Fname/",
        "/double//slash/",
        "/query/?x",
        "/frag/#x",
        "/missing-trailing-slash",
        "/back\\slash/",
    ] {
        assert!(
            VaultWebDav::resolved(
                &format!("https://{HOST}:{}{suffix}", fixture.address.port()),
                fixture.address,
                &fixture.ca,
                [51; 32],
                WebDavCredentials::anonymous()
            )
            .is_err()
        );
    }
    for bad in [
        "http://vault-webdav.fixture.invalid/path/",
        "https://user:pass@vault-webdav.fixture.invalid/path/",
    ] {
        assert!(
            VaultWebDav::resolved(
                bad,
                fixture.address,
                &fixture.ca,
                [51; 32],
                WebDavCredentials::anonymous()
            )
            .is_err()
        );
    }
    assert!(WebDavCredentials::basic("fixture:wrong", "password").is_err());
    assert!(WebDavCredentials::basic("fixture", "password\nwrong").is_err());
    assert!(WebDavCredentials::bearer("abc=def").is_err());
    assert!(WebDavCredentials::bearer("\r\n").is_err());
}
