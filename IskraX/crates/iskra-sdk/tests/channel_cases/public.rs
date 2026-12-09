use std::{
    net::{TcpListener, TcpStream},
    sync::Arc,
    thread::{self, JoinHandle},
    time::Duration,
};

use iskra_x_core::accounts::{
    HybridSecret,
    channel::{Change, ChannelError, EpochCommitment, Manifest, Signer},
};
use iskra_x_sdk::{
    PinnedTls,
    channel_store::{ChannelDelivery, ChannelStoreError, PublicCandidate},
};
use nostr::prelude::{Event, EventBuilder, FinalizeEvent, Keys, Timestamp};
use rustls::{
    RootCertStore, ServerConfig, ServerConnection, StreamOwned, pki_types::PrivatePkcs8KeyDer,
};
use tungstenite::{Message, WebSocket};

use super::*;

const TEXT: &str = "Synthetic public owner notice";
const ADMIN_TEXT: &str = "Synthetic public admin post";

fn pinned_listener() -> (PinnedTls, TcpListener, Arc<ServerConfig>) {
    let certificate = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(certificate.cert.der().clone()).unwrap();
    let tls = Arc::new(
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![certificate.cert.der().clone()],
                PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der()).into(),
            )
            .unwrap(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let route = PinnedTls::loopback(listener.local_addr().unwrap(), "localhost", roots).unwrap();
    (route, listener, tls)
}

fn accept(
    listener: &TcpListener,
    tls: &Arc<ServerConfig>,
) -> WebSocket<StreamOwned<ServerConnection, TcpStream>> {
    let (socket, _) = listener.accept().unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(8)))
        .unwrap();
    socket
        .set_write_timeout(Some(Duration::from_secs(8)))
        .unwrap();
    let stream = StreamOwned::new(ServerConnection::new(tls.clone()).unwrap(), socket);
    tungstenite::accept(stream).unwrap()
}

fn local_relay(label: String) -> (PinnedTls, JoinHandle<()>) {
    let (route, listener, tls) = pinned_listener();
    let runner = thread::spawn(move || {
        let mut frames = Vec::<Event>::new();
        let mut original = None;
        for index in 0..9 {
            let mut socket = accept(&listener, &tls);
            let Message::Text(frame) = socket.read().unwrap() else {
                panic!("expected Nostr JSON")
            };
            let request: Value = serde_json::from_str(&frame).unwrap();
            if [0, 1, 3, 5].contains(&index) {
                assert_eq!(request[0], "EVENT");
                let event: Event = serde_json::from_value(request[1].clone()).unwrap();
                event.verify().unwrap();
                assert_eq!(event.kind.as_u16(), 9108);
                assert_eq!(request[1]["tags"], json!([["g", label]]));
                let payload: Value = serde_json::from_str(&event.content).unwrap();
                assert_eq!(payload.as_object().unwrap().len(), 3);
                assert_eq!(payload["version"], 1);
                assert_eq!(
                    payload["candidate"]["text"],
                    match index {
                        0 | 1 => TEXT,
                        3 => ADMIN_TEXT,
                        _ => "",
                    }
                );
                assert!(payload["endorsement"].is_object());
                match index {
                    0 => {
                        original = Some(frame);
                        frames.push(event);
                        continue;
                    }
                    1 => assert_eq!(original.as_ref(), Some(&frame)),
                    _ => frames.push(event.clone()),
                }
                socket
                    .send(Message::Text(
                        json!(["OK", event.id, true, ""]).to_string().into(),
                    ))
                    .unwrap();
            } else {
                assert_eq!(request[0], "REQ");
                let sub = &request[1];
                assert_eq!(request[2]["#g"], json!([label]));
                assert_eq!(request[2]["kinds"], json!([9108]));
                assert!(request[2]["authors"].is_null() && request[2]["#p"].is_null());
                if index == 2 {
                    let event = &frames[0];
                    let published: Value = serde_json::from_str(&event.content).unwrap();
                    let mut modified = published.clone();
                    modified["candidate"]["text"] =
                        json!("Outer signature cannot replace the hybrid signature");
                    let mut unendorsed = published;
                    unendorsed.as_object_mut().unwrap().remove("endorsement");
                    for body in [modified, unendorsed] {
                        let forged = EventBuilder::new(event.kind, body.to_string())
                            .tag(event.tags.iter().next().unwrap().clone())
                            .custom_created_at(event.created_at)
                            .finalize(&Keys::generate())
                            .unwrap();
                        socket
                            .send(Message::Text(
                                json!(["EVENT", sub, forged]).to_string().into(),
                            ))
                            .unwrap();
                    }
                }
                for event in frames.iter().rev() {
                    socket
                        .send(Message::Text(
                            json!(["EVENT", sub, event]).to_string().into(),
                        ))
                        .unwrap();
                }
                socket
                    .send(Message::Text(json!(["EOSE", sub]).to_string().into()))
                    .unwrap();
            }
        }
        assert_eq!(frames.len(), 3);
    });
    (route, runner)
}

fn manifest_relay() -> (PinnedTls, JoinHandle<()>) {
    let (route, listener, tls) = pinned_listener();
    let runner = thread::spawn(move || {
        let mut frames = Vec::<Event>::new();
        for index in 0..5 {
            let mut socket = accept(&listener, &tls);
            let Message::Text(frame) = socket.read().unwrap() else {
                panic!("expected Nostr JSON")
            };
            let request: Value = serde_json::from_str(&frame).unwrap();
            if index < 2 {
                assert_eq!(request[0], "EVENT");
                let event: Event = serde_json::from_value(request[1].clone()).unwrap();
                event.verify().unwrap();
                assert_eq!(event.kind.as_u16(), 9108);
                let frame: Value = serde_json::from_str(&event.content).unwrap();
                assert_eq!(frame["version"], 1);
                assert!(frame["manifest"].is_object());
                socket
                    .send(Message::Text(
                        json!(["OK", event.id, true, ""]).to_string().into(),
                    ))
                    .unwrap();
                frames.push(event);
                continue;
            }
            assert_ne!(frames[0].tags, frames[1].tags);
            let expected = &frames[usize::from(index != 4)];
            let tag = expected.tags.iter().next().unwrap();
            assert_eq!(request[0], "REQ");
            assert_eq!(request[2]["#g"], json!([tag.as_slice()[1]]));
            assert_eq!(request[2]["kinds"], json!([9108]));
            let sub = &request[1];
            if index != 4 {
                let old = EventBuilder::new(expected.kind, &frames[0].content)
                    .tag(tag.clone())
                    .custom_created_at(Timestamp::from(START.unix + 60))
                    .finalize(&Keys::generate())
                    .unwrap();
                socket
                    .send(Message::Text(json!(["EVENT", sub, old]).to_string().into()))
                    .unwrap();
            }
            if index != 2 {
                socket
                    .send(Message::Text(
                        json!(["EVENT", sub, expected]).to_string().into(),
                    ))
                    .unwrap();
            }
            socket
                .send(Message::Text(json!(["EOSE", sub]).to_string().into()))
                .unwrap();
        }
    });
    (route, runner)
}

#[test]
fn public_channel_checks_hybrid_roles_current_head_and_tombstones_over_wss() {
    let temporary = tempdir().unwrap();
    let path = temporary.path();
    let (owner, _, _) = Account::register(&path.join("public-owner"), 30, "Owner");
    let (writer, ledger, leaf) = Account::register(&path.join("public-writer"), 31, "Writer");
    let (reader, _, _) = Account::register(&path.join("public-reader"), 32, "Reader");
    let owner_path = path.join("owner-public.sqlite3");
    let reader_path = path.join("reader-public.sqlite3");
    let mut owned = ChannelStore::open(&owner_path, &[33; 32]).unwrap();
    let mut written = ChannelStore::open(&path.join("writer-public.sqlite3"), &[34; 32]).unwrap();
    let mut received = ChannelStore::open(&reader_path, &[35; 32]).unwrap();

    let mut contacts = Store::open(&path.join("public-contacts"), &[36; 32], SystemClock).unwrap();
    let mut witness = WitnessStore::open(&path.join("public-witness"), &[37; 32]).unwrap();
    let (_, writer_proof) = contact(&mut contacts, &mut witness, &ledger, &leaf);
    let initial = owned.create_public(owner.0).unwrap();
    let channel = initial.checkpoint.channel;
    let (manifest_route, manifest_runner) = manifest_relay();
    let manifest_io = ChannelRelay {
        relay: &manifest_route,
        now: &|| START,
        cancelled: &|| false,
    };
    owned
        .publish_public_manifest(owner.0, channel, manifest_io)
        .unwrap();
    assert!(owned.checkpoint(owner.0, channel).is_err());
    let closed_owner = HybridSecret::generate().unwrap();
    let (closed_id, closed) =
        Manifest::new(&closed_owner, [2; 32], EpochCommitment([3; 32])).unwrap();
    let closed_checkpoint = closed.verify(closed_id, None).unwrap().checkpoint();
    assert!(
        received
            .follow_public(reader.0, closed_checkpoint, closed)
            .is_err()
    );
    received
        .follow_public(reader.0, initial.checkpoint, initial.manifest.clone())
        .unwrap();

    let offer = written.prepare_public_admin(writer.0, channel).unwrap();
    let rights = Rights {
        publish: true,
        edit: false,
        delete: false,
        manage: false,
    };
    let admin = owned
        .grant_public_admin(
            owner.0,
            channel,
            &contacts,
            &writer_proof,
            AdminGrant {
                offer: &offer,
                rights,
            },
            START.monotonic,
        )
        .unwrap();
    let first = owned.public_descriptor(owner.0, channel).unwrap();
    owned
        .publish_public_manifest(owner.0, channel, manifest_io)
        .unwrap();
    let cache_path = path.join("reader-manifests.sqlite3");
    let mut manifests = ChannelStore::open(&cache_path, &[38; 32]).unwrap();
    assert!(matches!(
        manifests.fetch_public_manifest(reader.0, first.checkpoint, manifest_io),
        Err(ChannelStoreError::Channel(ChannelError::Checkpoint))
    ));
    assert!(manifests.public_descriptor(reader.0, channel).is_err());
    assert_eq!(
        manifests
            .fetch_public_manifest(reader.0, first.checkpoint, manifest_io)
            .unwrap(),
        first.checkpoint
    );
    drop(manifests);
    let mut manifests = ChannelStore::open(&cache_path, &[38; 32]).unwrap();
    assert!(
        manifests
            .fetch_public_manifest(reader.0, initial.checkpoint, manifest_io)
            .is_err()
    );
    assert_eq!(
        manifests
            .public_descriptor(reader.0, channel)
            .unwrap()
            .checkpoint,
        first.checkpoint
    );
    manifest_runner.join().unwrap();
    assert!(
        received
            .follow_public(reader.0, initial.checkpoint, first.manifest.clone())
            .is_err()
    );
    received
        .follow_public(reader.0, first.checkpoint, first.manifest.clone())
        .unwrap();
    written
        .follow_public(writer.0, first.checkpoint, first.manifest.clone())
        .unwrap();
    assert!(
        written
            .prepare_public_post(
                writer.0,
                channel,
                PostAction::Delete {
                    target: iskra_x_core::accounts::channel::PostId([8; 32])
                },
                ""
            )
            .is_err()
    );

    let (relay, runner) = local_relay(hex::encode(channel.0));
    let io = ChannelRelay {
        relay: &relay,
        now: &|| START,
        cancelled: &|| false,
    };
    let candidate = owned
        .prepare_public_post(owner.0, channel, PostAction::Publish, TEXT)
        .unwrap();
    let post = owned
        .approve_public_post(owner.0, channel, &candidate, START.unix)
        .unwrap();
    assert!(
        owned
            .deliver_public_post(owner.0, channel, post, io)
            .is_err()
    );
    drop(owned);
    let mut owned = ChannelStore::open(&owner_path, &[33; 32]).unwrap();
    assert_eq!(
        owned
            .approve_public_post(owner.0, channel, &candidate, START.unix + 2)
            .unwrap(),
        post
    );
    assert_eq!(
        owned
            .deliver_public_post(owner.0, channel, post, io)
            .unwrap(),
        ChannelDelivery::Published
    );
    assert_eq!(
        owned
            .deliver_public_post(owner.0, channel, post, io)
            .unwrap(),
        ChannelDelivery::AlreadyAcknowledged
    );

    let result = received
        .sync_public_posts(reader.0, channel, 0, io)
        .unwrap();
    assert_eq!((result.accepted, result.rejected), (1, 2));
    assert_eq!(
        received
            .public_read_cached(reader.0, channel, post)
            .unwrap()
            .as_deref(),
        Some(TEXT)
    );

    let admin_candidate = written
        .prepare_public_post(writer.0, channel, PostAction::Publish, ADMIN_TEXT)
        .unwrap();
    let mut altered = serde_json::to_value(&admin_candidate).unwrap();
    altered["text"] = json!("An unapproved edit");
    let altered: PublicCandidate = serde_json::from_value(altered).unwrap();
    assert!(
        owned
            .approve_public_post(owner.0, channel, &altered, START.unix)
            .is_err()
    );
    let admin_post = owned
        .approve_public_post(owner.0, channel, &admin_candidate, START.unix)
        .unwrap();
    assert_eq!(
        owned
            .deliver_public_post(owner.0, channel, admin_post, io)
            .unwrap(),
        ChannelDelivery::Published
    );
    let result = received
        .sync_public_posts(reader.0, channel, 0, io)
        .unwrap();
    assert_eq!((result.accepted, result.known), (1, 1));
    assert_eq!(
        received
            .public_read_cached(reader.0, channel, admin_post)
            .unwrap()
            .as_deref(),
        Some(ADMIN_TEXT)
    );

    let unapproved = written
        .prepare_public_post(
            writer.0,
            channel,
            PostAction::Publish,
            "Old admin candidate",
        )
        .unwrap();
    let deletion = owned
        .prepare_public_post(
            owner.0,
            channel,
            PostAction::Delete { target: admin_post },
            "",
        )
        .unwrap();
    let tombstone = owned
        .approve_public_post(owner.0, channel, &deletion, START.unix)
        .unwrap();
    assert_eq!(
        owned
            .deliver_public_post(owner.0, channel, tombstone, io)
            .unwrap(),
        ChannelDelivery::Published
    );
    let result = received
        .sync_public_posts(reader.0, channel, 0, io)
        .unwrap();
    assert_eq!((result.accepted, result.known), (1, 2));

    drop(received);
    let mut received = ChannelStore::open(&reader_path, &[35; 32]).unwrap();
    let replayed = received
        .sync_public_posts(reader.0, channel, 0, io)
        .unwrap();
    assert_eq!(
        (replayed.accepted, replayed.known, replayed.rejected),
        (0, 3, 0)
    );
    assert!(
        received
            .public_read_cached(reader.0, channel, admin_post)
            .unwrap()
            .is_none()
    );

    let current = owned.revoke_public_admin(owner.0, channel, admin).unwrap();
    let latest = owned.public_descriptor(owner.0, channel).unwrap();
    assert_eq!(current, latest.checkpoint);
    assert!(
        owned
            .approve_public_post(owner.0, channel, &unapproved, START.unix)
            .is_err()
    );
    assert!(
        owned
            .deliver_public_post(owner.0, channel, admin_post, io)
            .is_err()
    );
    received
        .follow_public(reader.0, latest.checkpoint, latest.manifest.clone())
        .unwrap();
    written
        .follow_public(writer.0, latest.checkpoint, latest.manifest)
        .unwrap();
    assert!(
        written
            .prepare_public_post(writer.0, channel, PostAction::Publish, "Revoked author")
            .is_err()
    );
    drop(received);
    let mut received = ChannelStore::open(&reader_path, &[35; 32]).unwrap();
    assert!(
        received
            .follow_public(reader.0, first.checkpoint, first.manifest)
            .is_err()
    );
    assert_eq!(
        received
            .public_descriptor(reader.0, channel)
            .unwrap()
            .checkpoint,
        current
    );
    let result = received
        .sync_public_posts(reader.0, channel, 0, io)
        .unwrap();
    assert_eq!((result.accepted, result.known, result.rejected), (0, 0, 3));
    assert!(
        received
            .public_read_cached(reader.0, channel, admin_post)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        received
            .public_read_cached(reader.0, channel, post)
            .unwrap()
            .as_deref(),
        Some(TEXT)
    );
    runner.join().unwrap();

    let equivocator = HybridSecret::generate().unwrap();
    let (branch_id, mut branch) = Manifest::new_public(&equivocator, [7; 32]).unwrap();
    let mut fork = branch.clone();
    for (manifest, next_epoch) in [(&mut branch, [11; 32]), (&mut fork, [12; 32])] {
        let change = Change::RotateAccess {
            next_epoch: EpochCommitment(next_epoch),
        };
        let update = manifest
            .propose(branch_id, Signer::Owner, &equivocator, change, None)
            .unwrap();
        manifest.observe(branch_id, update).unwrap();
    }
    let floor = branch.verify(branch_id, None).unwrap().checkpoint();
    let conflicting = fork.verify(branch_id, None).unwrap().checkpoint();
    received.follow_public(reader.0, floor, branch).unwrap();
    assert!(matches!(
        received.follow_public(reader.0, conflicting, fork),
        Err(ChannelStoreError::Channel(
            iskra_x_core::accounts::channel::ChannelError::Fork
        ))
    ));
    drop(received);
    let mut received = ChannelStore::open(&reader_path, &[35; 32]).unwrap();
    assert!(matches!(
        received.public_descriptor(reader.0, branch_id),
        Err(ChannelStoreError::Channel(
            iskra_x_core::accounts::channel::ChannelError::Fork
        ))
    ));
}
