use std::time::Instant;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use iskra_x_core::accounts::delivery::{DeliverySecret, MAX_DELIVERY_BYTES, Purpose};

use super::*;

#[test]
#[ignore = "explicit load measurement with sixteen native MLS leaves"]
fn sixteen_leaf_group_delivers_and_reopens_a_hundred_encrypted_messages() {
    const LEAF_COUNT: usize = 16;
    const MESSAGE_COUNT: u64 = 100;

    let start = Instant::now();
    let directory = tempdir().unwrap();
    let sender_path = directory.path().join("sender.sqlite3");
    let receiver_path = directory.path().join("receiver.sqlite3");
    let mut sender_db = open(&sender_path);
    let mut receiver_db = open(&receiver_path);
    install(&mut sender_db);
    install(&mut receiver_db);
    let mut sender_store = GroupStore::new(&mut sender_db);
    let mut receiver_store = GroupStore::new(&mut receiver_db);
    let mut sender = Member::new("Owner", 21);
    let created = NativeGroup::create(sender.prepared.take().unwrap(), sender.leaf()).unwrap();
    let room = sender_store.install(&created).unwrap().room;
    let mut peers = (1..LEAF_COUNT)
        .map(|index| Member::new(&format!("Test leaf {index}"), 21 + index as u8))
        .collect::<Vec<_>>();
    let preparing = start.elapsed();

    let admission = Instant::now();
    let mut welcome = None;
    for (index, peer) in peers.iter().enumerate() {
        let pending = sender_store
            .stage(room, sender.leaf(), &sender.device, peer.add())
            .unwrap();
        assert_eq!(
            sender_store.confirm_local(room, pending.id(), sender.leaf(), peer.add()),
            Ok(ControlOutcome::Applied {
                epoch: (index + 1) as u64
            })
        );
        assert!(sender_store.finish_outgoing(room, pending.id()).unwrap());
        let next = pending.welcome_envelope().unwrap();
        if index == 0 {
            let legacy = serde_json::to_vec(&next).unwrap();
            assert_eq!(next.encode_delivery().unwrap(), legacy);
            let decoded = WelcomeEnvelope::decode_delivery(&legacy).unwrap();
            assert_eq!(serde_json::to_vec(&decoded).unwrap(), legacy);
        }
        welcome = Some(next);
    }
    let welcome = welcome.unwrap();
    let legacy = serde_json::to_vec(&welcome).unwrap();
    assert!(legacy.len() > MAX_DELIVERY_BYTES);
    let compact = welcome.encode_delivery().unwrap();
    assert!(compact.starts_with(b"IXW\x02"));
    assert!(compact.len() <= MAX_DELIVERY_BYTES);
    let admission_time = admission.elapsed();
    let excess = Member::new("Test leaf above the limit", 95);
    assert!(matches!(
        sender_store.stage(room, sender.leaf(), &sender.device, excess.add()),
        Err(SdkError::Policy)
    ));

    let join = Instant::now();
    let receiver_package = peers.last_mut().unwrap().prepared.take().unwrap();
    let roster = std::iter::once(sender.leaf())
        .chain(peers.iter().map(Member::leaf))
        .collect::<Vec<_>>();
    let receiver = peers.last().unwrap();
    let secret = DeliverySecret::generate().unwrap();
    let mailbox = Keys::generate().public_key().to_bytes();
    let advertisement = secret
        .advertise(
            &receiver.proof,
            &receiver.package,
            &receiver.device,
            mailbox,
            100,
            1_000,
        )
        .unwrap();
    let route = advertisement
        .verify(&receiver.proof, &receiver.package, &receiver.ledger, 101)
        .unwrap();
    assert!(native_delivery::seal_for_relay(&route, Purpose::Welcome, &legacy, 101).is_err());
    let carrier = native_delivery::seal_for_relay(&route, Purpose::Welcome, &compact, 101).unwrap();
    let carrier_size = serde_json::to_vec(&carrier).unwrap().len();
    assert!(carrier_size < 512 * 1024);
    let hpke_size = STANDARD.decode(carrier.content.as_bytes()).unwrap().len();
    let (purpose, opened) =
        native_delivery::open_from_relay(&secret, &route, &carrier, 101).unwrap();
    assert_eq!(purpose, Purpose::Welcome);
    assert_eq!(opened.as_slice(), compact);
    let received = WelcomeEnvelope::decode_delivery(&opened).unwrap();
    assert_eq!(serde_json::to_vec(&received).unwrap(), legacy);
    let joined = NativeGroup::join(
        receiver_package,
        receiver.leaf(),
        Invitation {
            welcome: &received,
            roster: &roster,
        },
    )
    .unwrap();
    receiver_store.install(&joined).unwrap();
    assert_eq!(receiver_store.members(room).unwrap().len(), LEAF_COUNT);
    let join_time = join.elapsed();

    let exchange = Instant::now();
    let (sender_mailbox, sender_secret) =
        sender_store.application_route(room, sender.leaf()).unwrap();
    let (receiver_mailbox, receiver_secret) = receiver_store
        .application_route(room, receiver.leaf())
        .unwrap();
    assert_eq!(sender_mailbox, receiver_mailbox);
    let marker = "Synthetic load marker. ".repeat(170);
    let mut largest_carrier = 0;
    for count in 1..=MESSAGE_COUNT {
        let mut nonce = [0; 32];
        nonce[..8].copy_from_slice(&count.to_be_bytes());
        let message = MessageOperation::new(
            nonce,
            count,
            MessageAction::Text {
                text: format!("{count} {marker}"),
                reply_to: None,
            },
        )
        .unwrap();
        let queued = sender_store
            .stage_application(room, sender.leaf(), &message, |envelope| {
                native_delivery::seal_group_application(
                    &sender_mailbox,
                    &sender_secret,
                    envelope,
                    100 + count,
                )
            })
            .unwrap();
        largest_carrier = largest_carrier.max(queued.bytes().len());
        let published: Event = serde_json::from_slice(queued.bytes()).unwrap();
        assert!(!published.content.contains("Synthetic load marker"));
        let received = native_delivery::open_group_application(
            &receiver_mailbox,
            &receiver_secret,
            &published,
        )
        .unwrap();
        assert!(
            receiver_store
                .ingest_application(sender.leaf(), &received)
                .unwrap()
        );
        assert!(
            !receiver_store
                .ingest_application(sender.leaf(), &received)
                .unwrap()
        );
    }
    let exchange_time = exchange.elapsed();
    assert_eq!(
        sender_store.pending_count(room).unwrap(),
        MESSAGE_COUNT as i64
    );
    drop(receiver_db);
    let mut reopened = open(&receiver_path);
    let projection = GroupStore::new(&mut reopened).projection(room).unwrap();
    assert_eq!(projection.messages().len(), MESSAGE_COUNT as usize);
    assert_eq!(
        projection.messages().last().unwrap().text,
        Some(format!("{MESSAGE_COUNT} {marker}").as_str())
    );
    eprintln!(
        "{LEAF_COUNT} leaves; prepare {} ms; add {} ms; open and join {} ms; Welcome {} legacy / {} compact / {hpke_size} HPKE / {carrier_size} signed carrier bytes; {MESSAGE_COUNT} messages {} ms; max message carrier {} bytes",
        preparing.as_millis(),
        admission_time.as_millis(),
        join_time.as_millis(),
        legacy.len(),
        compact.len(),
        exchange_time.as_millis(),
        largest_carrier
    );
}
