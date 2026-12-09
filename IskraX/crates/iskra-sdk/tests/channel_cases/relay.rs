use std::{net::TcpListener, sync::Arc, thread::JoinHandle, time::Duration};

use iskra_x_sdk::{PinnedRelayPool, PinnedTls};
use nostr::prelude::{Event, EventBuilder, FinalizeEvent, Keys, Timestamp};
use rustls::{
    RootCertStore, ServerConfig, ServerConnection, StreamOwned, pki_types::PrivatePkcs8KeyDer,
};
use serde_json::{Value, json};
use tungstenite::Message;

pub(super) fn pinned_relay() -> (PinnedRelayPool, JoinHandle<()>) {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(cert.cert.der().clone()).unwrap();
    let tls =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.cert.der().clone()],
                PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()).into(),
            )
            .unwrap();
    let tls = Arc::new(tls);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let route = PinnedTls::loopback(listener.local_addr().unwrap(), "localhost", roots).unwrap();
    let pool = PinnedRelayPool::new(vec![route]).unwrap();
    let fixture = std::thread::spawn(move || {
        let mut events = Vec::<Event>::new();
        let mut first_attempt = None;
        for index in 0..10 {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            socket
                .set_write_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let stream = StreamOwned::new(ServerConnection::new(tls.clone()).unwrap(), socket);
            let mut socket = tungstenite::accept(stream).unwrap();
            let Message::Text(frame) = socket.read().unwrap() else {
                panic!("expected Nostr JSON")
            };
            let request: Value = serde_json::from_str(&frame).unwrap();
            match request[0].as_str().unwrap() {
                "EVENT" => {
                    assert!([0, 1, 3, 5, 8].contains(&index));
                    let event: Event = serde_json::from_value(request[1].clone()).unwrap();
                    event.verify().unwrap();
                    assert_eq!(event.kind.as_u16(), 9_107);
                    assert_eq!(event.tags.len(), 1);
                    assert_eq!(address(&event).len(), 64);
                    assert!(!frame.contains("endorsement"));
                    assert!(!frame.contains("owner notice"));
                    assert!(!frame.contains("writer's first post"));
                    match index {
                        0 => {
                            first_attempt = Some(frame);
                            events.push(event);
                            continue;
                        }
                        1 => assert_eq!(first_attempt.as_ref(), Some(&frame)),
                        3 => {
                            assert_eq!(address(&events[0]), address(&event));
                            assert_ne!(events[0].pubkey, event.pubkey);
                            events.push(event.clone());
                        }
                        5 | 8 => {
                            assert_ne!(address(&events[0]), address(&event));
                            events.push(event.clone());
                        }
                        _ => unreachable!(),
                    }
                    socket
                        .send(Message::Text(
                            json!(["OK", event.id, true, ""]).to_string().into(),
                        ))
                        .unwrap();
                }
                "REQ" => {
                    let subscription = &request[1];
                    let filter = &request[2];
                    let expected = if [2, 4, 6].contains(&index) { 0 } else { 2 };
                    assert_eq!(filter["kinds"], json!([9107]));
                    assert_eq!(filter["#g"], json!([address(&events[expected])]));
                    assert!(filter["authors"].is_null());
                    // Deliberately return all epochs. Only the exact opaque
                    // mailbox and valid ciphertext can pass the client's filters.
                    for event in events.iter().rev() {
                        socket
                            .send(Message::Text(
                                json!(["EVENT", subscription, event]).to_string().into(),
                            ))
                            .unwrap();
                    }
                    if index == 2 {
                        let event = &events[0];
                        let forged = EventBuilder::new(event.kind, "dGFtcGVyZWQ=")
                            .tag(event.tags.iter().next().unwrap().clone())
                            .custom_created_at(Timestamp::from(200))
                            .finalize(&Keys::generate())
                            .unwrap();
                        socket
                            .send(Message::Text(
                                json!(["EVENT", subscription, forged]).to_string().into(),
                            ))
                            .unwrap();
                    }
                    socket
                        .send(Message::Text(
                            json!(["EOSE", subscription]).to_string().into(),
                        ))
                        .unwrap();
                }
                other => panic!("unexpected Nostr command {other}"),
            }
        }
        assert_eq!(events.len(), 4);
    });
    (pool, fixture)
}

fn address(event: &Event) -> &str {
    let tag = event.tags.iter().next().unwrap();
    let [name, value] = tag.as_slice() else {
        panic!("opaque mailbox required")
    };
    assert_eq!(name, "g");
    value
}
