use std::{
    io::ErrorKind,
    net::TcpListener,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use iskra_x_sdk::{AuthenticatedRelay, PinnedRelayPool, PinnedTls, RelayFailure};
use nostr::prelude::{Event, EventBuilder, FinalizeEvent, Keys, Kind, Tag, Timestamp};
use rustls::{
    RootCertStore, ServerConfig, ServerConnection, StreamOwned, pki_types::PrivatePkcs8KeyDer,
};
use serde_json::{Value, json};
use tungstenite::Message;

type Socket = tungstenite::WebSocket<StreamOwned<ServerConnection, std::net::TcpStream>>;
const KIND: Kind = Kind::Custom(26_471);

fn bound(listener: &TcpListener, roots: RootCertStore) -> PinnedTls {
    PinnedTls::loopback(listener.local_addr().unwrap(), "localhost", roots).unwrap()
}

fn tls_relay<R: Send + 'static>(
    trusted: bool,
    behavior: impl FnOnce(Option<Socket>) -> R + Send + 'static,
) -> (PinnedTls, JoinHandle<R>) {
    let identity = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    let mut roots = RootCertStore::empty();
    if trusted {
        roots.add(identity.cert.der().clone()).unwrap();
    } else {
        let other = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
        roots.add(other.cert.der().clone()).unwrap();
    }
    let config =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![identity.cert.der().clone()],
                PrivatePkcs8KeyDer::from(identity.signing_key.serialize_der()).into(),
            )
            .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let route = bound(&listener, roots);
    let server = thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        socket
            .set_write_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let tls = StreamOwned::new(ServerConnection::new(Arc::new(config)).unwrap(), socket);
        behavior(tungstenite::accept(tls).ok())
    });
    (route, server)
}

fn send(socket: &mut Socket, response: Value) {
    socket
        .send(Message::Text(response.to_string().into()))
        .unwrap();
}

fn receive(socket: &mut Socket) -> (String, Value) {
    let bytes = socket.read().unwrap().into_text().unwrap().to_string();
    let request = serde_json::from_str(&bytes).unwrap();
    (bytes, request)
}

#[test]
fn uses_operator_backup_after_tls_failure_and_unrelated_wss_ack() {
    let (untrusted, rejected_tls) = tls_relay(false, |socket| {
        assert!(
            socket.is_none(),
            "TLS route must reject the wrong certificate"
        );
    });
    let (misleading, wrong_ack) = tls_relay(true, |socket| {
        let mut socket = socket.unwrap();
        let (request_bytes, request) = receive(&mut socket);
        assert_eq!(request[0], "EVENT");
        send(
            &mut socket,
            json!(["OK", "47".repeat(32), true, "unrelated"]),
        );
        request_bytes
    });
    let (backup, accepted) = tls_relay(true, |socket| {
        let mut socket = socket.unwrap();
        let (request_bytes, request) = receive(&mut socket);
        assert_eq!(request[0], "EVENT");
        let event: Event = serde_json::from_value(request[1].clone()).unwrap();
        event.verify().unwrap();
        send(
            &mut socket,
            json!(["OK", event.id.to_hex(), true, "accepted"]),
        );
        request_bytes
    });
    let pool = PinnedRelayPool::new(vec![untrusted, misleading, backup]).unwrap();
    let event = EventBuilder::new(KIND, "synthetic relay-pool payload")
        .finalize(&Keys::generate())
        .unwrap();
    pool.publish_event(&event, &|| false).unwrap();
    rejected_tls.join().unwrap();
    assert_eq!(wrong_ack.join().unwrap(), accepted.join().unwrap());
}

#[test]
fn overlaps_are_deduplicated_and_incomplete_histories_do_not_feed_projection() {
    let destination = Keys::generate().public_key();
    let event = |name| {
        EventBuilder::new(KIND, name)
            .tag(Tag::public_key(destination))
            .custom_created_at(Timestamp::from(30u64))
            .finalize(&Keys::generate())
            .unwrap()
    };

    let incomplete_only = event("without EOSE");
    let common = event("both relays");
    let secondary_only = event("only second relay");
    let expected = [common.id, secondary_only.id];
    let (incomplete, lost_history) = tls_relay(true, move |socket| {
        let mut socket = socket.unwrap();
        let (_, request) = receive(&mut socket);
        assert_eq!(request[2]["#p"], json!([destination.to_hex()]));
        send(&mut socket, json!(["EVENT", request[1], incomplete_only]));
    });
    let identical = common.clone();
    let (first, history_a) = tls_relay(true, move |socket| {
        let mut socket = socket.unwrap();
        let (_, request) = receive(&mut socket);
        assert_eq!(request[0], "REQ");
        send(&mut socket, json!(["EVENT", request[1], identical]));
        send(&mut socket, json!(["EOSE", request[1]]));
    });
    let (second, history_b) = tls_relay(true, move |socket| {
        let mut socket = socket.unwrap();
        let (_, request) = receive(&mut socket);
        assert_eq!(request[2]["since"], 20u64);
        send(&mut socket, json!(["EVENT", request[1], common]));
        send(&mut socket, json!(["EVENT", request[1], secondary_only]));
        send(&mut socket, json!(["EOSE", request[1]]));
    });
    let pool = PinnedRelayPool::new(vec![incomplete, first, second]).unwrap();
    let history = pool
        .mailbox_history(destination, KIND, Timestamp::from(20u64), &|| false)
        .unwrap();
    assert_eq!(history.len(), 2);
    assert!(history.iter().all(|event| expected.contains(&event.id)));
    lost_history.join().unwrap();
    history_a.join().unwrap();
    history_b.join().unwrap();
}

#[test]
fn explicit_cancellation_opens_no_listener_and_duplicate_routes_are_rejected() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let route = || bound(&listener, RootCertStore::empty());
    assert!(matches!(
        PinnedRelayPool::new(vec![]),
        Err(RelayFailure::Rejected)
    ));
    assert!(matches!(
        PinnedRelayPool::new(vec![route(), route()]),
        Err(RelayFailure::Rejected)
    ));
    let pool = PinnedRelayPool::new(vec![route()]).unwrap();
    let event = EventBuilder::new(KIND, "cancel before network")
        .finalize(&Keys::generate())
        .unwrap();
    assert_eq!(
        pool.publish_event(&event, &|| true),
        Err(RelayFailure::Cancelled)
    );
    assert_eq!(
        pool.group_history(&[1; 32], KIND, Timestamp::from(0u64), &|| true),
        Err(RelayFailure::Cancelled)
    );
    listener.set_nonblocking(true).unwrap();
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

#[test]
fn cancellation_during_a_stalled_primary_does_not_try_the_backup() {
    let (observed, on_wire) = mpsc::channel();
    let (release, may_disconnect) = mpsc::channel();
    let (stalled, server) = tls_relay(true, move |socket| {
        let mut socket = socket.unwrap();
        let (_, request) = receive(&mut socket);
        assert_eq!(request[0], "EVENT");
        observed.send(()).unwrap();
        may_disconnect.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    let backup = TcpListener::bind("127.0.0.1:0").unwrap();
    let route = bound(&backup, RootCertStore::empty());
    let pool = PinnedRelayPool::new(vec![stalled, route]).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let cancelled = stop.clone();
    let (outcome, result) = mpsc::channel();
    let caller = thread::spawn(move || {
        let event = EventBuilder::new(KIND, "cancel while awaiting ACK")
            .finalize(&Keys::generate())
            .unwrap();
        outcome
            .send(pool.publish_event(&event, &|| cancelled.load(Ordering::Acquire)))
            .unwrap();
    });
    on_wire.recv_timeout(Duration::from_secs(3)).unwrap();
    stop.store(true, Ordering::Release);
    assert_eq!(
        result.recv_timeout(Duration::from_secs(4)).unwrap(),
        Err(RelayFailure::Cancelled),
    );
    release.send(()).unwrap();
    caller.join().unwrap();
    server.join().unwrap();
    backup.set_nonblocking(true).unwrap();
    assert_eq!(backup.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

#[test]
fn ephemeral_subscription_discards_relay_history_and_accepts_only_live_mail() {
    let destination = Keys::generate().public_key();
    let event = |name| {
        EventBuilder::new(KIND, name)
            .tag(Tag::public_key(destination))
            .custom_created_at(Timestamp::from(30u64))
            .finalize(&Keys::generate())
            .unwrap()
    };
    let held = event("relay history");
    let received = event("new activity");
    let expected = received.id;
    let (route, listener) = tls_relay(true, move |socket| {
        let mut socket = socket.unwrap();
        let (_, request) = receive(&mut socket);
        assert_eq!(request[0], "REQ");
        assert_eq!(request[2]["#p"], json!([destination.to_hex()]));
        assert_eq!(request[2]["limit"], 0);
        send(&mut socket, json!(["EVENT", request[1], held]));
        send(&mut socket, json!(["EOSE", request[1]]));
        send(&mut socket, json!(["EVENT", request[1], received]));
    });
    let event = AuthenticatedRelay::next_ephemeral_mail(
        &route,
        destination,
        KIND,
        Timestamp::from(30u64),
        &|| false,
    )
    .unwrap()
    .unwrap();
    assert_eq!(event.id, expected);
    listener.join().unwrap();
}
