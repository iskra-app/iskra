use std::{fs, path::Path};

use iskra_marmot_lifecycle::classic::{ClassicAccount, ClassicOptIn, RoomId};
use nostr::{
    event::FinalizeEvent,
    prelude::{Keys, UnsignedEvent},
};
use zeroize::Zeroizing;

use crate::{
    Result,
    backend::{ensure, random_key},
    relay::Relay,
};

pub async fn run() -> Result<()> {
    let work = tempfile::tempdir()?;
    let root = work.path();
    let relay = Relay::spawn()?;
    let endpoint = relay.url();
    let alice_keys = Keys::generate();
    let bob_keys = Keys::generate();
    let alice_key = Zeroizing::new(random_key()?);
    let bob_key = Zeroizing::new(random_key()?);
    let alice_id = random_key()?;
    let bob_id = random_key()?;
    let alice_opt_in = || ClassicOptIn::confirmed(alice_id, alice_keys.public_key(), &endpoint);
    let bob_opt_in = || ClassicOptIn::confirmed(bob_id, bob_keys.public_key(), &endpoint);

    ensure(
        ClassicOptIn::confirmed(bob_id, bob_keys.public_key(), "ws://localhost:3333").is_err(),
        "classic opt-in accepted an insecure route",
    )?;
    ensure(
        ClassicOptIn::confirmed(bob_id, bob_keys.public_key(), "wss://user:secret@localhost")
            .is_err(),
        "classic opt-in accepted relay credentials that would enter a public event",
    )?;
    ensure(
        ClassicAccount::open(root, bob_opt_in()?, alice_keys.clone(), &bob_key).is_err(),
        "classic account opened under another Nostr identity",
    )?;
    let mut alice = ClassicAccount::open(root, alice_opt_in()?, alice_keys.clone(), &alice_key)?;
    let mut bob = ClassicAccount::open(root, bob_opt_in()?, bob_keys.clone(), &bob_key)?;
    ensure(
        alice.relay() == endpoint && bob.relay() == endpoint,
        "classic route changed silently",
    )?;
    ensure(
        ClassicAccount::open(root, bob_opt_in()?, bob_keys.clone(), &bob_key).is_err(),
        "classic account allowed a second simultaneous writer",
    )?;

    let package = bob.prepare_key_package().await?;
    relay.publish(&package)?;
    let package = relay.fetch(package.id)?;
    ensure(
        alice
            .validate_invitation(&package, alice_keys.public_key())
            .is_err(),
        "classic adapter accepted the wrong KeyPackage publisher",
    )?;
    let alice_publication = alice.prepare_key_package().await?;
    let wrong_binding = UnsignedEvent::new(
        bob_keys.public_key(),
        alice_publication.created_at,
        alice_publication.kind,
        alice_publication.tags.to_vec(),
        alice_publication.content,
    )
    .finalize(&bob_keys)?;
    ensure(
        alice
            .validate_invitation(&wrong_binding, bob_keys.public_key())
            .is_err(),
        "classic adapter accepted a different MLS credential from the signed publisher",
    )?;
    let invite = alice.validate_invitation(&package, bob_keys.public_key())?;
    let created = alice
        .create_group("Synthetic adapter group".to_owned(), vec![invite])
        .await?;
    let [welcome] = created.welcomes.as_slice() else {
        return Err("classic adapter did not produce one Welcome".into());
    };
    relay.publish(welcome)?;
    let incoming = relay.fetch(welcome.id)?;
    ensure(
        bob.join_group(&incoming, bob_keys.public_key())
            .await
            .is_err(),
        "classic adapter accepted the wrong inviter",
    )?;
    ensure(
        bob.join_group(&incoming, alice_keys.public_key()).await? == created.room,
        "classic adapter joined a different room",
    )?;

    let text = "Synthetic adapter message";
    let outgoing = alice.prepare_text(&created.room, text.to_owned()).await?;
    ensure(
        !outgoing.content.contains(text),
        "adapter published message plaintext",
    )?;
    relay.publish(&outgoing)?;
    let incoming = relay.fetch(outgoing.id)?;
    let received = bob.ingest(&incoming).await?.projection.messages;
    let [message] = received.as_slice() else {
        return Err("adapter did not receive one message".into());
    };
    ensure(
        message.text == text
            && message.room == created.room
            && message.author == alice_keys.public_key().to_bytes(),
        "classic adapter projected unexpected text or sender",
    )?;
    ensure(
        alice.acknowledge_text(message).is_err(),
        "classic adapter accepted a projection receipt from another account",
    )?;

    drop(bob);
    ensure(
        ClassicAccount::open(root, bob_opt_in()?, bob_keys.clone(), &alice_key).is_err(),
        "classic database opened with another storage key",
    )?;

    // Keep the Nostr signer and supplied storage key identical. Swapping the
    // database into another Iskra account must still fail authentication.
    let foreign_id = random_key()?;
    let foreign_dir = account_dir(root, foreign_id);
    fs::create_dir_all(&foreign_dir)?;
    fs::copy(
        account_dir(root, bob_id).join("state.sqlite3"),
        foreign_dir.join("state.sqlite3"),
    )?;
    let foreign = ClassicOptIn::confirmed(foreign_id, bob_keys.public_key(), &endpoint)?;
    ensure(
        ClassicAccount::open(root, foreign, bob_keys.clone(), &bob_key).is_err(),
        "copied classic database opened under another Iskra account",
    )?;

    let mut bob = ClassicAccount::open(root, bob_opt_in()?, bob_keys, &bob_key)?;
    let replayed = bob.drain_projection()?.messages;
    let [replayed] = replayed.as_slice() else {
        return Err("classic adapter lost the pending application delivery on reopen".into());
    };
    ensure(
        replayed.event_id == message.event_id,
        "application event ID changed on replay",
    )?;
    bob.acknowledge_text(replayed)?;
    ensure(
        bob.ingest(&incoming).await?.projection.messages.is_empty(),
        "classic adapter replayed an acknowledged message",
    )?;
    let response = bob
        .prepare_text(
            &RoomId::from_bytes(created.room.as_bytes().to_vec()),
            "Synthetic adapter reply".to_owned(),
        )
        .await?;
    relay.publish(&response)?;
    let replies = alice
        .ingest(&relay.fetch(response.id)?)
        .await?
        .projection
        .messages;
    let [reply] = replies.as_slice() else {
        return Err("classic reply did not reach the other account".into());
    };
    ensure(
        reply.text == "Synthetic adapter reply",
        "classic reply text differed",
    )?;
    alice.acknowledge_text(reply)?;
    println!(
        "classic adapter: explicit opt-in, account-bound SQLCipher, single writer, standard WSS, durable inner delivery receipt verified"
    );
    Ok(())
}

fn account_dir(root: &Path, account: [u8; 32]) -> std::path::PathBuf {
    root.join("marmot-classic-v1").join(hex::encode(account))
}
