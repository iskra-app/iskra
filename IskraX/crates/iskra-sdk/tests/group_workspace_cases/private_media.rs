use std::{
    ffi::{CString, c_char},
    fs,
    io::{self, Read, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::mpsc,
    thread::{self, JoinHandle},
    time::Duration,
};

use iskra_x_sdk::{Store, SystemClock, group_workspace::ingest_selected_group_event};
use serde_json::{Value, json};

use super::{
    Account,
    attachments::{GroupFixture, attachment, blossom_at, event_id, group, pending},
    iskra_x_group_workspace_close, iskra_x_group_workspace_open,
};

const HOST: &str = "blossom.private-media.invalid";

unsafe extern "C" {
    fn iskra_x_attachment_open(account: u64, directory: *const c_char, key: *const u8) -> u64;
    fn iskra_x_attachment_open_for_group(
        account: u64,
        group: u64,
        directory: *const c_char,
        key: *const u8,
    ) -> u64;
    fn iskra_x_attachment_close(handle: u64);
}

#[derive(Clone, Copy)]
enum Kind {
    Socks5,
    Connect,
}

impl Kind {
    fn config(self, address: SocketAddr) -> Value {
        let kind = match self {
            Self::Socks5 => "socks5",
            Self::Connect => "http_connect",
        };
        json!({"mode":"private", "proxy":{"kind":kind,"address":address}})
    }

    fn handshake(self, client: &mut TcpStream, port: u16) {
        match self {
            Self::Socks5 => {
                let mut offered = [0; 3];
                client.read_exact(&mut offered).unwrap();
                assert_eq!(offered, [5, 1, 0]);
                client.write_all(&[5, 0]).unwrap();
                let mut request = vec![0; 5 + HOST.len() + 2];
                client.read_exact(&mut request).unwrap();
                assert_eq!(&request[..5], &[5, 1, 0, 3, HOST.len().try_into().unwrap()]);
                assert_eq!(&request[5..5 + HOST.len()], HOST.as_bytes());
                assert_eq!(&request[5 + HOST.len()..], &port.to_be_bytes());
            }
            Self::Connect => {
                let expected =
                    format!("CONNECT {HOST}:{port} HTTP/1.1\r\nHost: {HOST}:{port}\r\n\r\n");
                let mut request = vec![0; expected.len()];
                client.read_exact(&mut request).unwrap();
                assert_eq!(request, expected.as_bytes());
            }
        }
    }

    fn accept(self, client: &mut TcpStream) {
        match self {
            Self::Socks5 => client.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0]),
            Self::Connect => client.write_all(b"HTTP/1.1 200 Tunnel\r\n\r\n"),
        }
        .unwrap();
    }
}

fn socket(listener: &TcpListener) -> TcpStream {
    let (client, _) = listener.accept().unwrap();
    client.set_nodelay(true).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(8)))
        .unwrap();
    client
        .set_write_timeout(Some(Duration::from_secs(8)))
        .unwrap();
    client
}

fn pipe(mut origin: TcpStream, mut client: TcpStream) {
    let mut upload = origin.try_clone().unwrap();
    let mut download = client.try_clone().unwrap();
    let sending = thread::spawn(move || {
        let _ = io::copy(&mut client, &mut upload);
        let _ = upload.shutdown(Shutdown::Write);
    });
    let _ = io::copy(&mut origin, &mut download);
    let _ = download.shutdown(Shutdown::Write);
    sending.join().unwrap();
}

fn working(kind: Kind, port: u16, origin: SocketAddr, requests: usize) -> (Value, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let transport = kind.config(listener.local_addr().unwrap());
    let worker = thread::spawn(move || {
        for _ in 0..requests {
            let mut client = socket(&listener);
            kind.handshake(&mut client, port);
            // Only the test proxy knows the mapping for the .invalid host.
            let upstream = TcpStream::connect(origin).unwrap();
            kind.accept(&mut client);
            pipe(upstream, client);
        }
    });
    (transport, worker)
}

fn open_group(account: &Account, file: &Path, key: u8) -> u64 {
    let file = CString::new(file.to_str().unwrap()).unwrap();
    let handle =
        unsafe { iskra_x_group_workspace_open(account.0, file.as_ptr(), [key; 32].as_ptr()) };
    assert_ne!(handle, 0);
    handle
}

fn open_media(account: &Account, workspace: u64, path: &Path, key: u8) -> u64 {
    let file = CString::new(path.to_str().unwrap()).unwrap();
    unsafe {
        iskra_x_attachment_open_for_group(account.0, workspace, file.as_ptr(), [key; 32].as_ptr())
    }
}

fn data(reply: Value) -> Value {
    assert!(reply["error"].is_null(), "{reply}");
    reply["data"].clone()
}

fn setting(group_handle: u64, transport: Value) -> Value {
    group(
        group_handle,
        json!({"command":"set_transport","transport":transport}),
    )
}

fn inherited(origin: &Value) -> Value {
    let mut route = origin.clone();
    route.as_object_mut().unwrap().remove("address");
    route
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
    let directory = root.join("private-media");
    fs::create_dir(&directory).unwrap();
    let (mut direct, tls) = blossom_at(HOST);
    let origin: SocketAddr = direct["address"].as_str().unwrap().parse().unwrap();
    let canary = TcpListener::bind("127.0.0.1:0").unwrap();
    canary.set_nonblocking(true).unwrap();
    let trap = canary.local_addr().unwrap();
    let port = trap.port();
    direct["origin"] = json!(format!("https://{HOST}:{port}"));
    direct["address"] = json!(trap);
    let route = inherited(&direct);
    let owner_group = open_group(owner, owner_path, 3);
    let owner_path_media = directory.join("owner");
    assert_eq!(open_media(guest, owner_group, &owner_path_media, 61), 0);
    let owner_media = open_media(owner, owner_group, &owner_path_media, 61);
    assert_ne!(owner_media, 0);
    let source = directory.join("content.bin");
    let clear = b"Iskra X private MLS attachment through the workspace proxy";
    fs::write(&source, clear).unwrap();
    let room_hex = hex::encode(room.0);
    let operation = "ac".repeat(32);
    let filename = "verified-private.bin";
    data(attachment(
        owner_media,
        json!({
            "command":"prepare","room":room_hex,"operation":operation,"source":source,
        }),
    ));

    let refusing = TcpListener::bind("127.0.0.1:0").unwrap();
    let policy = Kind::Socks5.config(refusing.local_addr().unwrap());
    assert_eq!(
        data(setting(owner_group, policy.clone()))["transport"],
        policy
    );
    let (started, waiting) = mpsc::channel();
    let (release, refused) = mpsc::channel();
    let refusal = thread::spawn(move || {
        let mut client = socket(&refusing);
        Kind::Socks5.handshake(&mut client, port);
        started.send(()).unwrap();
        refused.recv_timeout(Duration::from_secs(8)).unwrap();
        client.write_all(&[5, 2, 0, 1]).unwrap();
    });
    let publisher = |route: &Value| {
        json!({
            "command":"publish_mls","room":room_hex,"operation":operation,"filename":filename,"route":route,
        })
    };
    assert_eq!(
        attachment(owner_media, publisher(&direct))["error"],
        "policy"
    );
    assert_eq!(
        attachment(
            owner_media,
            json!({
                "command":"upload","room":room_hex,"operation":operation,"route":direct,
            })
        )["error"],
        "policy"
    );
    assert_eq!(
        attachment(
            owner_media,
            json!({
                "command":"restore","room":room_hex,"operation":operation,"filename":filename,"routes":[direct],
            })
        )["error"],
        "policy"
    );
    let legacy_directory = CString::new(directory.join("standalone").to_str().unwrap()).unwrap();
    let legacy =
        unsafe { iskra_x_attachment_open(owner.0, legacy_directory.as_ptr(), [62; 32].as_ptr()) };
    assert_ne!(legacy, 0);
    assert_eq!(attachment(legacy, publisher(&direct))["error"], "policy");

    let request = publisher(&route);
    let publishing = thread::spawn(move || attachment(owner_media, request));
    waiting.recv_timeout(Duration::from_secs(8)).unwrap();
    assert_eq!(
        setting(owner_group, json!({"mode":"direct"}))["error"],
        "busy"
    );
    release.send(()).unwrap();
    assert!(publishing.join().unwrap()["error"].is_string());
    refusal.join().unwrap();
    assert_eq!(
        data(group(owner_group, json!({"command":"delivery_settings"})))["transport"],
        policy
    );
    let (outbound, upload_task) = working(Kind::Socks5, port, origin, 6);
    data(setting(owner_group, outbound));
    // The local Blossom test fixture loses the fourth request's confirmation.
    // The next publish reuses the already staged ciphertext at the same origin.
    assert!(attachment(owner_media, publisher(&route))["error"].is_string());
    assert_eq!(
        data(attachment(owner_media, publisher(&route)))["attachment"],
        json!({
            "filename":filename,"bytes":clear.len(),
        })
    );
    let sent = data(group(
        owner_group,
        json!({
            "command":"send_attachment","room":room_hex,"nonce":"ad".repeat(32),
            "attachment_handle":owner_media,"operation":operation,
        }),
    ));
    let event = event_id(&sent["messages"][0]["id"]);
    iskra_close_work(&[owner_media], owner_group);
    assert_eq!(attachment(legacy, publisher(&route))["error"], "policy");
    unsafe { iskra_x_attachment_close(legacy) };

    let event_carrier = pending(owner_path, room, event, owner_leaf);
    let mut guest_store = Store::open(guest_path, &[4; 32], SystemClock).unwrap();
    assert!(
        ingest_selected_group_event(
            guest.0,
            &mut guest_store,
            room,
            sender,
            &event_carrier,
            monotonic
        )
        .unwrap()
    );
    drop(guest_store);
    let guest_group = open_group(guest, guest_path, 4);
    let guest_media = open_media(guest, guest_group, &directory.join("guest"), 63);
    assert_ne!(guest_media, 0);
    let (inbound, restore_task) = working(Kind::Connect, port, origin, 2);
    data(setting(guest_group, inbound));
    let restore = |routes| {
        json!({
            "command":"restore_mls","group_handle":guest_group,"room":room_hex,
            "event_id":hex::encode(event.0),"routes":routes,
        })
    };
    assert_eq!(
        attachment(guest_media, restore(json!([route, direct])))["error"],
        "policy"
    );
    let mut conflicting = route.clone();
    conflicting["proxy"] = json!({"kind":"http_connect", "address":trap});
    assert_eq!(
        attachment(guest_media, restore(json!([conflicting])))["error"],
        "policy"
    );
    let restored = data(attachment(guest_media, restore(json!([route]))));
    let file = PathBuf::from(restored["path"].as_str().unwrap());
    assert_eq!(fs::read(&file).unwrap(), clear);
    upload_task.join().unwrap();
    restore_task.join().unwrap();
    tls.join().unwrap();

    let settings = data(group(
        guest_group,
        json!({"command":"create", "name":"Preferences"}),
    ));
    data(group(
        guest_group,
        json!({
            "command":"enable_settings_sync", "room": settings["room"]["id"],
        }),
    ));
    let archive = data(group(
        guest_group,
        json!({
            "command":"change_group_organization","nonce":"ae".repeat(32),
            "organization_change":{"kind":"archive","room":room_hex,"archived":true},
        }),
    ));
    assert_eq!(archive["organization"]["archived_rooms"], json!([room_hex]));
    assert_eq!(data(attachment(guest_media, restore(json!([])))), restored);
    assert_eq!(fs::read(file).unwrap(), clear);
    unsafe { iskra_x_group_workspace_close(guest_group) };
    assert_eq!(
        attachment(guest_media, restore(json!([])))["error"],
        "cancelled"
    );
    assert_eq!(
        attachment(
            guest_media,
            json!({
                "command":"restore","room":room_hex,"operation":operation,"filename":filename,"routes":[],
            })
        )["error"],
        "cancelled",
    );
    unsafe { iskra_x_attachment_close(guest_media) };
    assert_eq!(
        canary.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
}

fn iskra_close_work(media: &[u64], workspace: u64) {
    unsafe { iskra_x_group_workspace_close(workspace) };
    for handle in media {
        unsafe { iskra_x_attachment_close(*handle) };
    }
}
