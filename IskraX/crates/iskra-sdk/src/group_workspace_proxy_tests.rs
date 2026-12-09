use std::{
    collections::BTreeMap,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    thread::{self, JoinHandle},
    time::Duration,
};

use super::{
    tests::{ACCOUNT_FIXTURES, group, register, relay_with_history_at, witness_api_at},
    *,
};
use crate::account_api::{iskra_x_account_close, iskra_x_account_open};

const RELAY: &str = "relay.private-workspace.invalid";
const WITNESS: &str = "witness.private-workspace.invalid";

#[derive(Clone, Copy)]
enum Kind {
    Socks5,
    Connect,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Self::Socks5 => "socks5",
            Self::Connect => "http_connect",
        }
    }

    fn target(self, stream: &mut TcpStream) -> String {
        match self {
            Self::Socks5 => {
                let mut greeting = [0; 3];
                stream.read_exact(&mut greeting).unwrap();
                assert_eq!(greeting, [5, 1, 0]);
                stream.write_all(&[5, 0]).unwrap();
                let mut header = [0; 5];
                stream.read_exact(&mut header).unwrap();
                // ATYP=3 means the original name reached the SOCKS server.
                assert_eq!(&header[..4], &[5, 1, 0, 3]);
                let mut host = vec![0; usize::from(header[4])];
                stream.read_exact(&mut host).unwrap();
                let mut port = [0; 2];
                stream.read_exact(&mut port).unwrap();
                format!(
                    "{}:{}",
                    String::from_utf8(host).unwrap(),
                    u16::from_be_bytes(port)
                )
            }
            Self::Connect => {
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let target = line
                    .strip_prefix("CONNECT ")
                    .unwrap()
                    .strip_suffix(" HTTP/1.1\r\n")
                    .unwrap()
                    .to_owned();
                line.clear();
                reader.read_line(&mut line).unwrap();
                assert_eq!(line, format!("Host: {target}\r\n"));
                line.clear();
                reader.read_line(&mut line).unwrap();
                assert_eq!(line, "\r\n");
                target
            }
        }
    }

    fn respond(self, stream: &mut TcpStream, accept: bool) {
        let response: &[u8] = match (self, accept) {
            (Self::Socks5, true) => &[5, 0, 0, 1, 127, 0, 0, 1, 0, 0],
            (Self::Socks5, false) => &[5, 2, 0, 1],
            (Self::Connect, true) => b"HTTP/1.1 200 Connection Established\r\n\r\n",
            (Self::Connect, false) => b"HTTP/1.1 403 Forbidden\r\n\r\n",
        };
        stream.write_all(response).unwrap();
    }
}

fn limits(socket: &TcpStream) {
    socket.set_nonblocking(false).unwrap();
    socket.set_nodelay(true).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(8)))
        .unwrap();
    socket
        .set_write_timeout(Some(Duration::from_secs(8)))
        .unwrap();
}

fn bridge(mut from: TcpStream, mut to: TcpStream) {
    let mut back = from.try_clone().unwrap();
    let mut forward = to.try_clone().unwrap();
    let upload = thread::spawn(move || {
        let _ = io::copy(&mut from, &mut forward);
        let _ = forward.shutdown(Shutdown::Write);
    });
    let _ = io::copy(&mut to, &mut back);
    let _ = back.shutdown(Shutdown::Write);
    upload.join().unwrap();
}

struct Proxy {
    address: SocketAddr,
    kind: Kind,
    refuse: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    targets: Arc<Mutex<Vec<String>>>,
    worker: Option<JoinHandle<()>>,
}

impl Proxy {
    fn launch(kind: Kind, addresses: BTreeMap<String, SocketAddr>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let refuse = Arc::new(AtomicBool::new(false));
        let targets = Arc::new(Mutex::new(Vec::new()));
        let worker = {
            let (stop, refuse, targets) = (stop.clone(), refuse.clone(), targets.clone());
            thread::spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    let (mut client, _) = match listener.accept() {
                        Ok(stream) => stream,
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                            continue;
                        }
                        Err(error) => panic!("test proxy listener: {error}"),
                    };
                    limits(&client);
                    let target = kind.target(&mut client);
                    let upstream = addresses[&target];
                    targets.lock().unwrap().push(target);
                    if refuse.load(Ordering::Acquire) {
                        kind.respond(&mut client, false);
                        continue;
                    }
                    // Fixtures map the original origin without invoking any resolver.
                    let origin = TcpStream::connect(upstream).unwrap();
                    limits(&origin);
                    kind.respond(&mut client, true);
                    bridge(client, origin);
                }
            })
        };
        Self {
            address,
            kind,
            refuse,
            stop,
            targets,
            worker: Some(worker),
        }
    }

    fn config(&self) -> Value {
        json!({"mode":"private", "proxy":{"kind":self.kind.label(), "address":self.address}})
    }

    fn history(&self) -> Vec<String> {
        self.targets.lock().unwrap().clone()
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.join().unwrap();
        }
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct Trap(TcpListener);

impl Trap {
    fn bind() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        Self(listener)
    }

    fn address(&self) -> SocketAddr {
        self.0.local_addr().unwrap()
    }

    fn untouched(&self) {
        assert_eq!(
            self.0.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }
}

struct Account {
    handle: u64,
    root: String,
    file: CString,
    workspace: u64,
    key: [u8; 32],
}

impl Account {
    fn new(path: &Path, name: &str, key: u8) -> Self {
        let account_file =
            CString::new(path.join(format!("{name}-account")).to_str().unwrap()).unwrap();
        let file = CString::new(path.join(format!("{name}-workspace")).to_str().unwrap()).unwrap();
        let handle = unsafe { iskra_x_account_open(account_file.as_ptr(), [key; 32].as_ptr()) };
        assert_ne!(handle, 0);
        let root = register(handle, name);
        let key = [key + 1; 32];
        let workspace =
            unsafe { iskra_x_group_workspace_open(handle, file.as_ptr(), key.as_ptr()) };
        assert_ne!(workspace, 0);
        Self {
            handle,
            root,
            file,
            workspace,
            key,
        }
    }

    fn reopen(&mut self) {
        iskra_x_group_workspace_close(self.workspace);
        self.workspace = unsafe {
            iskra_x_group_workspace_open(self.handle, self.file.as_ptr(), self.key.as_ptr())
        };
        assert_ne!(self.workspace, 0);
    }

    fn request(&self, command: Value) -> Value {
        group(self.workspace, command)
    }

    fn send(&self, command: Value) -> Value {
        let reply = self.request(command);
        assert!(reply["error"].is_null(), "{reply}");
        reply["data"].clone()
    }
}

impl Drop for Account {
    fn drop(&mut self) {
        iskra_x_group_workspace_close(self.workspace);
        iskra_x_account_close(self.handle);
    }
}

#[test]
fn c_workspace_routes_welcome_and_verified_witness_through_one_selected_proxy() {
    let _fixture = ACCOUNT_FIXTURES.lock().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let owner = Account::new(directory.path(), "Private owner", 221);
    let mut guest = Account::new(directory.path(), "Private guest", 223);
    let (mut relay, relay_task) = relay_with_history_at(RELAY, 3);
    let (witnesses, witness_task) =
        witness_api_at(WITNESS, directory.path(), &[owner.handle, guest.handle], 2);

    let relay_direct = Trap::bind();
    let backup_direct = Trap::bind();
    let witness_direct = Trap::bind();
    let endpoint = |host, trap: &Trap| format!("{host}:{}", trap.address().port());
    let relay_host = endpoint(RELAY, &relay_direct);
    let backup_host = endpoint(RELAY, &backup_direct);
    let witness_host = endpoint(WITNESS, &witness_direct);
    let relay_origin = relay["address"].as_str().unwrap().parse().unwrap();
    let witnesses: Vec<Value> = witnesses
        .iter()
        .map(|wire| serde_json::from_str(wire).unwrap())
        .collect();
    let witness_origin = witnesses[0]["address"].as_str().unwrap().parse().unwrap();
    let addresses = BTreeMap::from([
        (relay_host.clone(), relay_origin),
        (backup_host.clone(), relay_origin),
        (witness_host.clone(), witness_origin),
    ]);
    let mut socks = Proxy::launch(Kind::Socks5, addresses.clone());
    let mut connect = Proxy::launch(Kind::Connect, addresses);
    let witness = |index: usize| {
        let mut descriptor = witnesses[index].clone();
        descriptor["origin"] = json!(format!("https://{witness_host}/"));
        descriptor["address"] = json!(witness_direct.address());
        descriptor
    };
    relay["relay"] = json!(format!("wss://{relay_host}/"));
    relay["address"] = json!(relay_direct.address());
    let transport = |policy| json!({"command":"set_transport", "transport": policy});
    let delivery = || json!({"command":"delivery_settings"});
    let direct = json!({"mode":"direct"});
    assert_eq!(owner.send(delivery())["transport"], direct);
    owner.send(json!({"command":"set_route", "route":relay}));
    guest.send(json!({"command":"set_route", "route":relay}));
    assert_eq!(
        guest.send(transport(connect.config()))["transport"],
        connect.config()
    );
    let backup = json!({"relay": format!("wss://{backup_host}/"), "ca_der":relay["ca_der"]});
    guest.send(json!({"command":"set_route", "slot":2, "route":backup}));
    assert_eq!(guest.request(transport(direct))["error"], "invalid_request");
    assert_eq!(
        guest.request(transport(json!({
            "mode":"direct", "proxy":connect.config()["proxy"],
        })))["error"],
        "invalid_request"
    );
    let mut mixed = backup.clone();
    mixed["proxy"] = socks.config()["proxy"].clone();
    assert_eq!(
        guest.request(json!({"command":"set_route", "slot":3, "route":mixed}))["error"],
        "invalid_request"
    );
    assert_eq!(
        guest.request(transport(json!({
            "mode":"private", "proxy":{"kind":"http_connect", "address":"localhost:9000"}
        })))["error"],
        "invalid_request"
    );
    guest.reopen();
    let durable = guest.send(delivery());
    assert_eq!(durable["transport"], connect.config());
    assert_eq!(durable["routes"].as_array().unwrap().len(), 2);
    assert!(durable["routes"][1]["address"].is_null());

    let prepared =
        guest.send(json!({"command":"prepare_invite", "witness":witness(1).to_string()}));
    let invite = &prepared["invite"];
    let preview = |account: &Account, descriptor: &Value| {
        account.send(json!({"command":"preview_contact", "descriptor":descriptor["descriptor"]}))
    };
    let fingerprint = preview(&owner, invite)["contact"]["fingerprint"].clone();
    assert_eq!(fingerprint, invite["fingerprint"]);
    assert_eq!(
        owner.send(transport(socks.config()))["transport"],
        socks.config()
    );
    assert_eq!(
        preview(&owner, invite)["contact"]["fingerprint"],
        fingerprint
    );

    let mut malformed: Value =
        serde_json::from_str(invite["descriptor"].as_str().unwrap()).unwrap();
    malformed["witness"]["address"] = json!(relay_direct.address()); // Wrong port for this origin.
    assert_eq!(
        owner.request(json!({
            "command":"trust_contact", "descriptor":malformed.to_string(),
            "expected_fingerprint":fingerprint,
        }))["error"],
        "invalid_request"
    );
    assert!(socks.history().is_empty());
    assert!(connect.history().is_empty());
    let trust = |account: &Account, public: &Value| {
        account.send(json!({
            "command":"trust_contact", "descriptor":public["descriptor"],
            "expected_fingerprint":public["fingerprint"],
        }))
    };
    trust(&owner, invite);
    let created = owner.send(json!({"command":"create","name":"Locally proxied native room"}));
    let room = created["room"]["id"].as_str().unwrap();
    let description = owner.send(json!({
        "command":"describe_group", "room":room, "witness":witness(0).to_string(),
    }));
    trust(&guest, &description["contact_card"]);
    let invitation = || json!({"command":"invite_contact", "room":room, "account":guest.root});
    socks.refuse.store(true, Ordering::Release);
    let refused = owner.send(invitation());
    assert_eq!(refused["sync"]["status"], "waiting_for_contact");
    assert_eq!(
        socks.history().as_slice(),
        std::slice::from_ref(&witness_host)
    );
    socks.refuse.store(false, Ordering::Release);
    assert_eq!(owner.send(invitation())["sync"]["published"], 1);
    assert_eq!(
        socks.history(),
        [
            witness_host.clone(),
            witness_host.clone(),
            relay_host.clone()
        ]
    );

    let receive = || json!({"command":"receive_invites", "id":invite["id"]});
    connect.refuse.store(true, Ordering::Release);
    assert_eq!(guest.request(receive())["error"], "policy");
    assert_eq!(connect.history(), [relay_host.clone(), backup_host.clone()]);
    assert_eq!(guest.send(json!({"command":"list"}))["rooms"], json!([]));
    connect.refuse.store(false, Ordering::Release);
    let received = guest.send(receive());
    assert_eq!(received["invites"].as_array().unwrap().len(), 1);
    assert_eq!(received["invites"][0]["room"], room);
    assert_eq!(received["invites"][0]["account"], owner.root);
    let accept = || {
        json!({
            "command":"accept_invite", "id":invite["id"], "event_id":received["invites"][0]["id"],
            "name":"Locally proxied native room",
        })
    };
    connect.refuse.store(true, Ordering::Release);
    assert_eq!(guest.request(accept())["error"], "policy");
    assert_eq!(guest.send(json!({"command":"list"}))["rooms"], json!([]));
    connect.refuse.store(false, Ordering::Release);
    assert_eq!(guest.send(accept())["room"]["member_count"], 2);
    assert_eq!(
        connect.history(),
        [
            relay_host.clone(),
            backup_host.clone(),
            relay_host,
            backup_host,
            witness_host.clone(),
            witness_host.clone(),
        ],
    );
    socks.stop();
    connect.stop();
    let pending = guest.send(json!({"command":"prepare_invite", "witness":witness(1).to_string()}));
    assert_eq!(
        guest.request(json!({"command":"receive_invites","id":pending["invite"]["id"]}))["error"],
        "policy",
    );
    relay_direct.untouched();
    backup_direct.untouched();
    witness_direct.untouched();
    relay_task.join().unwrap();
    witness_task.join().unwrap();
}
