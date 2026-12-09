use std::{
    io::{self, BufRead, BufReader},
    net::{Shutdown, TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Instant,
};

use iskra_x_core::accounts::{
    HybridSecret,
    names::{NameChange, NamesRegistry, registrar_fingerprint},
    registry::Checkpoint,
};
use rustls::{ServerConfig, ServerConnection, pki_types::PrivatePkcs8KeyDer};

use super::*;
use crate::{
    PinnedRelayPool, SdkError,
    names_store::{NamesError, NamesMirror, NamesStore},
};

const HOST: &str = "relay.proxy-only.invalid";

fn tls() -> (Arc<ServerConfig>, RootCertStore) {
    let cert = rcgen::generate_simple_self_signed(vec![HOST.to_owned()]).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(cert.cert.der().clone()).unwrap();
    let config =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.cert.der().clone()],
                PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()).into(),
            )
            .unwrap();
    (Arc::new(config), roots)
}

fn socket(listener: &TcpListener) -> TcpStream {
    let (stream, _) = listener.accept().unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(8)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(8)))
        .unwrap();
    stream
}

fn pipe(mut client: TcpStream, mut origin: TcpStream) {
    let mut down = client.try_clone().unwrap();
    let mut up = origin.try_clone().unwrap();
    let sending = thread::spawn(move || {
        let _ = io::copy(&mut client, &mut up);
        let _ = up.shutdown(Shutdown::Write);
    });
    let _ = io::copy(&mut origin, &mut down);
    let _ = down.shutdown(Shutdown::Write);
    sending.join().unwrap();
}

fn headers(input: &mut impl BufRead) -> Vec<String> {
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        assert_ne!(input.read_line(&mut line).unwrap(), 0);
        if line == "\r\n" {
            return headers;
        }
        headers.push(line);
    }
}

#[test]
fn remote_socks_dns_and_exact_ack_use_the_original_wss_tls_authority() {
    use tungstenite::Message;

    let (config, roots) = tls();
    let origin = TcpListener::bind("127.0.0.1:0").unwrap();
    let destination = origin.local_addr().unwrap();
    let server = thread::spawn(move || {
        let stream = StreamOwned::new(ServerConnection::new(config).unwrap(), socket(&origin));
        let mut wss = tungstenite::accept(stream).unwrap();
        assert_eq!(wss.get_ref().conn.server_name(), Some(HOST));
        let Message::Text(payload) = wss.read().unwrap() else {
            panic!("expected Nostr EVENT")
        };
        let frame: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(frame[0], "EVENT");
        let event: Event = serde_json::from_value(frame[1].clone()).unwrap();
        event.verify().unwrap();
        let ack = json!(["OK", event.id, true, ""]).to_string();
        wss.send(Message::Text(ack.into())).unwrap();
    });
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_address = proxy.local_addr().unwrap();
    let tunnel = thread::spawn(move || {
        let mut client = socket(&proxy);
        let mut greeting = [0; 3];
        client.read_exact(&mut greeting).unwrap();
        assert_eq!(greeting, [5, 1, 0]);
        client.write_all(&[5, 0]).unwrap();
        let mut command = [0; 5];
        client.read_exact(&mut command).unwrap();
        assert_eq!(command, [5, 1, 0, 3, HOST.len().try_into().unwrap()]);
        let mut host = vec![0; usize::from(command[4])];
        client.read_exact(&mut host).unwrap();
        assert_eq!(host, HOST.as_bytes());
        let mut port = [0; 2];
        client.read_exact(&mut port).unwrap();
        assert_eq!(u16::from_be_bytes(port), destination.port());
        let target = TcpStream::connect(destination).unwrap();
        client.write_all(&[5, 0, 0, 4]).unwrap();
        client.write_all(&[0; 18]).unwrap(); // IPv6 bind address + port.
        pipe(client, target);
    });

    let route = PinnedTls::proxied(
        PrivateProxy::Socks5(proxy_address),
        &format!("wss://{HOST}:{}/", destination.port()),
        roots,
    )
    .unwrap();
    let event = EventBuilder::new(Kind::Custom(9_105), "synthetic private route")
        .finalize(&Keys::generate())
        .unwrap();
    assert_eq!(route.publish_event(&event, &|| false), Ok(()));
    server.join().unwrap();
    tunnel.join().unwrap();
}

#[test]
fn private_proxy_refusals_never_open_the_direct_origin() {
    let (_, roots) = tls();
    let trap = TcpListener::bind("127.0.0.1:0").unwrap();
    trap.set_nonblocking(true).unwrap();
    let direct_address = trap.local_addr().unwrap();
    let origin = format!("wss://localhost:{}/", direct_address.port());
    let backup = format!("wss://backup.invalid:{}/", direct_address.port());
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_address = proxy.local_addr().unwrap();
    let refusal = thread::spawn(move || {
        let oversized = format!("HTTP/1.1 200 OK\r\nX-Test: {}\r\n\r\n", "a".repeat(8192));
        for reply in [
            "HTTP/1.1 307 Temporary Redirect\r\nLocation: https://localhost/\r\n\r\n",
            "HTTP/1.1 200 OK\r\n Name: invalid folding\r\n\r\n",
            &oversized,
        ] {
            let mut stream = socket(&proxy);
            let raw = headers(&mut BufReader::new(&mut stream));
            assert_eq!(
                raw[0],
                format!("CONNECT localhost:{} HTTP/1.1\r\n", direct_address.port())
            );
            stream.write_all(reply.as_bytes()).unwrap();
        }
    });

    let route = || {
        PinnedTls::proxied(
            PrivateProxy::HttpConnect(proxy_address),
            &origin,
            roots.clone(),
        )
        .unwrap()
    };
    let direct = PinnedTls::resolved(direct_address, &backup, roots.clone()).unwrap();
    assert!(matches!(
        PinnedRelayPool::new(vec![route(), direct]),
        Err(RelayFailure::Rejected)
    ));
    for _ in 0..3 {
        assert_eq!(
            route().get_test_blob(&|| false),
            Err(RelayFailure::Rejected)
        );
    }
    refusal.join().unwrap();
    assert_eq!(
        route().get_test_blob(&|| false),
        Err(RelayFailure::Unavailable)
    );
    assert_eq!(trap.accept().unwrap_err().kind(), io::ErrorKind::WouldBlock);
}

#[test]
fn ipv6_literals_stay_inside_the_selected_tunnel() {
    let (_, roots) = tls();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let fixture = thread::spawn(move || {
        let mut socks = socket(&listener);
        let mut greeting = [0; 3];
        socks.read_exact(&mut greeting).unwrap();
        assert_eq!(greeting, [5, 1, 0]);
        socks.write_all(&[5, 0]).unwrap();
        let mut frame = [0; 22];
        socks.read_exact(&mut frame).unwrap();
        assert_eq!(&frame[..4], &[5, 1, 0, 4]);
        assert_eq!(&frame[4..20], &Ipv6Addr::LOCALHOST.octets());
        assert_eq!(&frame[20..22], &443u16.to_be_bytes());
        socks.write_all(&[5, 2, 0, 1]).unwrap();

        let mut http = socket(&listener);
        assert_eq!(
            headers(&mut BufReader::new(&mut http)),
            ["CONNECT [::1]:443 HTTP/1.1\r\n", "Host: [::1]:443\r\n",]
        );
        http.write_all(b"HTTP/1.1 403 Forbidden\r\n\r\n").unwrap();
    });
    for proxy in [
        PrivateProxy::Socks5(address),
        PrivateProxy::HttpConnect(address),
    ] {
        let connector = PinnedTls::proxied(proxy, "https://[::1]/", roots.clone()).unwrap();
        assert_eq!(
            connector.get_test_blob(&|| false),
            Err(RelayFailure::Rejected)
        );
    }
    fixture.join().unwrap();
}

#[test]
fn cancellation_interrupts_a_stalled_private_proxy_handshake() {
    let (_, roots) = tls();
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_address = proxy.local_addr().unwrap();
    let (started, waiting) = mpsc::channel();
    let tunnel = thread::spawn(move || {
        let mut stream = socket(&proxy);
        let mut greeting = [0; 3];
        stream.read_exact(&mut greeting).unwrap();
        assert_eq!(greeting, [5, 1, 0]);
        started.send(()).unwrap();
        assert_eq!(stream.read(&mut [0]).unwrap(), 0);
    });

    let cancelled = Arc::new(AtomicBool::new(false));
    let pending = cancelled.clone();
    let worker = thread::spawn(move || {
        let route = PinnedTls::proxied(
            PrivateProxy::Socks5(proxy_address),
            "https://relay.proxy-only.invalid/",
            roots,
        )
        .unwrap();
        route.get_test_blob(&|| pending.load(Ordering::Acquire))
    });
    waiting.recv_timeout(TIMEOUT).unwrap();
    let time = Instant::now();
    cancelled.store(true, Ordering::Release);
    assert_eq!(worker.join().unwrap(), Err(RelayFailure::Cancelled));
    assert!(time.elapsed() < Duration::from_secs(1));
    tunnel.join().unwrap();
}

#[test]
fn http_connect_keeps_https_witness_and_names_pinned_to_original_origin() {
    let (config, roots) = tls();
    let origin = TcpListener::bind("127.0.0.1:0").unwrap();
    let destination = origin.local_addr().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_address = listener.local_addr().unwrap();
    let unsuitable = "other.proxy-only.invalid";
    let proxy = thread::spawn(move || {
        for host in [HOST, HOST, unsuitable] {
            let mut client = socket(&listener);
            let authority = format!("{host}:{}", destination.port());
            assert_eq!(
                headers(&mut BufReader::new(&mut client)),
                [
                    format!("CONNECT {authority} HTTP/1.1\r\n"),
                    format!("Host: {authority}\r\n"),
                ]
            );
            // Only this proxy maps the .invalid hostname to the TLS fixture.
            let upstream = TcpStream::connect(destination).unwrap();
            client.write_all(
                b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 204 Connected\r\nContent-Length: 42\r\n\r\n",
            ).unwrap();
            pipe(client, upstream);
        }
    });
    let witness = HybridSecret::generate().unwrap();
    let head = Checkpoint {
        account: [1; 32],
        revision: 1,
        head: [2; 32],
    };
    let pin = live_head::WitnessPin::new(head.account, witness.public_key().clone()).unwrap();
    let challenge = live_head::Challenge::start(&pin, head, 20).unwrap();
    let request = challenge.request();
    let proof = live_head::Proof::issue(request, head, &witness).unwrap();
    let proof_wire = serde_json::to_vec(&proof).unwrap();
    let witness_body = proof_wire.clone();
    let registrar = HybridSecret::generate().unwrap();
    let public = registrar.public_key().clone();
    let registrar_pin = registrar_fingerprint(&public).unwrap();
    let mut registry = NamesRegistry::from_pin(public.clone(), registrar_pin).unwrap();
    let entry = registry
        .issue(
            &registrar,
            NameChange::Claim {
                account: [3; 32],
                npub: [4; 32],
                name: "proxy-aurora".into(),
            },
            20,
        )
        .unwrap();
    let names = serde_json::to_vec(&[entry]).unwrap();
    let server = thread::spawn(move || {
        let authority = format!("Host: {HOST}:{}\r\n", destination.port());
        for (request_line, response) in [
            ("POST /iskra-x/live-head HTTP/1.1\r\n", witness_body),
            ("GET /iskra-x/names?after=0 HTTP/1.1\r\n", names),
        ] {
            let stream = StreamOwned::new(
                ServerConnection::new(config.clone()).unwrap(),
                socket(&origin),
            );
            let mut reader = BufReader::new(stream);
            let received = headers(&mut reader);
            assert_eq!(received[0], request_line);
            assert!(received.contains(&authority));
            assert_eq!(reader.get_ref().conn.server_name(), Some(HOST));
            if let Some(length) = received
                .iter()
                .find_map(|line| line.strip_prefix("Content-Length: "))
            {
                let mut body = vec![0; length.trim().parse().unwrap()];
                reader.read_exact(&mut body).unwrap();
                let decoded: live_head::Request = serde_json::from_slice(&body).unwrap();
                assert_eq!(
                    serde_json::to_vec(&decoded).unwrap(),
                    serde_json::to_vec(&request).unwrap()
                );
            }
            let mut stream = reader.into_inner();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                response.len()
            )
            .unwrap();
            stream.write_all(&response).unwrap();
            stream.conn.send_close_notify();
            stream.flush().unwrap();
        }
        let mut stream = StreamOwned::new(ServerConnection::new(config).unwrap(), socket(&origin));
        assert!(stream.read(&mut [0]).is_err());
    });

    let route = PrivateProxy::HttpConnect(proxy_address);
    let uri = format!("https://{HOST}:{}/", destination.port());
    let endpoint = PinnedTls::proxied(route, &uri, roots.clone()).unwrap();
    let returned = endpoint
        .fetch_live_head(challenge.request(), &|| false)
        .unwrap();
    assert_eq!(serde_json::to_vec(&returned).unwrap(), proof_wire);

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("names.sqlite3");
    let mut store = NamesStore::open(&path, &[85; 32], public, registrar_pin, 20).unwrap();
    let private = || NamesMirror::proxied(route, &uri, roots.clone()).unwrap();
    let direct = NamesMirror::new(destination, &uri, roots.clone()).unwrap();
    assert!(matches!(
        store.refresh(&[private(), direct], 20, &|| false),
        Err(NamesError::Storage(SdkError::InvalidRequest))
    ));
    assert_eq!(
        store.refresh(&[private()], 20, &|| false).unwrap(),
        registry.checkpoint()
    );

    let wrong = format!("https://{unsuitable}:{}/", destination.port());
    let wrong = PinnedTls::proxied(route, &wrong, roots).unwrap();
    assert!(wrong.get_test_blob(&|| false).is_err());
    server.join().unwrap();
    proxy.join().unwrap();
}
