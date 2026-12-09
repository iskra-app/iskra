use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use iskra_x_core::accounts::{
    HybridSecret,
    names::{NameChange, registrar_fingerprint},
};
use iskra_x_sdk::names_store::NamesStore;

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn names(store: &Path, pin: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_iskra-x-names"));
    command.arg(store).arg(pin);
    command
}

fn get(address: SocketAddr, target: &str) -> String {
    let timeout = Duration::from_secs(8);
    let mut connection = TcpStream::connect_timeout(&address, timeout).unwrap();
    connection.set_read_timeout(Some(timeout)).unwrap();
    connection.set_write_timeout(Some(timeout)).unwrap();
    write!(
        connection,
        "GET {target} HTTP/1.1\r\nHost: names.invalid\r\n\r\n"
    )
    .unwrap();
    let mut response = String::new();
    connection.read_to_string(&mut response).unwrap();
    response
}

#[test]
fn configured_read_only_mirror_serves_signed_pages_and_nip05() {
    let folder = tempfile::tempdir().unwrap();
    let path = |name| -> PathBuf { folder.path().join(name) };
    let key = HybridSecret::generate().unwrap();
    let registrar = key.public_key();
    let fingerprint = registrar_fingerprint(registrar).unwrap();
    let pin = path("registrar.json");
    let write_pin = |fingerprint| {
        let body =
            serde_json::json!({"registrar": registrar, "fingerprint": hex::encode(fingerprint)});
        fs::write(&pin, serde_json::to_vec(&body).unwrap()).unwrap();
    };
    let mirror = path("mirror");
    write_pin([0; 32]);
    assert!(
        !names(&mirror, &pin)
            .arg("init")
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(!mirror.exists());
    write_pin(fingerprint);
    assert!(
        names(&mirror, &pin)
            .arg("init")
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        !names(&mirror, &pin)
            .arg("init")
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        !names(&mirror, &pin)
            .args(["serve", "0.0.0.0:0"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(
        fs::metadata(mirror.join("names.sqlite3"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut issuer = NamesStore::open(
        &path("issuer.sqlite3"),
        &[41; 32],
        registrar.clone(),
        fingerprint,
        now,
    )
    .unwrap();
    issuer
        .issue(
            &key,
            issuer.checkpoint().unwrap(),
            NameChange::Claim {
                account: [42; 32],
                npub: [43; 32],
                name: "synthetic".into(),
            },
            now,
        )
        .unwrap();
    let records = issuer.records_after(0).unwrap();
    let page = path("page.json");
    fs::write(&page, serde_json::to_vec(&records).unwrap()).unwrap();
    assert!(
        names(&mirror, &pin)
            .arg("install")
            .arg(&page)
            .output()
            .unwrap()
            .status
            .success()
    );

    let mut server = Server(
        names(&mirror, &pin)
            .args(["serve", "127.0.0.1:0"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stdout = server.0.stdout.take().unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let result = BufReader::new(stdout).read_line(&mut line).map(|_| line);
        let _ = send.send(result);
    });
    let address: SocketAddr = receive
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // A client sending an incomplete header cannot occupy the listener indefinitely.
    let mut stalled = TcpStream::connect(address).unwrap();
    stalled
        .write_all(b"GET /iskra-x/names?after=0 HTTP/1.1\r\n")
        .unwrap();
    let response = get(address, "/iskra-x/names?after=0");
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"));
    let (_, body) = response.split_once("\r\n\r\n").unwrap();
    assert_eq!(body, serde_json::to_string(&records).unwrap());
    let response = get(address, "/.well-known/nostr.json?name=synthetic");
    assert!(response.contains("Access-Control-Allow-Origin: *\r\n"));
    assert!(response.ends_with(&format!(
        r#"{{"names":{{"synthetic":"{}"}}}}"#,
        hex::encode([43; 32])
    )));
}
