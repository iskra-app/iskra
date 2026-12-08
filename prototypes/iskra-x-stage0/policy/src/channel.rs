use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use nostr::prelude::*;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

struct Publication {
    epoch: u64,
    nonce: [u8; 24],
    encrypted_body: Vec<u8>,
    signed_digest: Event,
}

fn digest(epoch: u64, nonce: &[u8; 24], body: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(b"iskra-stage0-channel-fixture");
    hash.update(epoch.to_be_bytes());
    hash.update(nonce);
    hash.update(body);
    format!("{:x}", hash.finalize())
}

fn publish(epoch: u64, epoch_key: &[u8; 32], author: &Keys) -> Publication {
    let mut nonce = [0; 24];
    getrandom::fill(&mut nonce).unwrap();
    let body = Payload {
        msg: b"synthetic channel post",
        aad: &epoch.to_be_bytes(),
    };
    let encrypted_body = XChaCha20Poly1305::new(epoch_key.into())
        .encrypt(XNonce::from_slice(&nonce), body)
        .unwrap();
    let signed_digest =
        EventBuilder::new(Kind::Custom(16_001), digest(epoch, &nonce, &encrypted_body))
            .sign_with_keys(author)
            .unwrap();
    Publication {
        epoch,
        nonce,
        encrypted_body,
        signed_digest,
    }
}

fn accepts(post: &Publication, epoch: u64, active_admins: &[PublicKey]) -> bool {
    post.epoch == epoch
        && active_admins.contains(&post.signed_digest.pubkey)
        && post.signed_digest.verify().is_ok()
        && post.signed_digest.content == digest(post.epoch, &post.nonce, &post.encrypted_body)
}

fn decrypt(post: &Publication, key: &[u8; 32]) -> Result<Vec<u8>, chacha20poly1305::Error> {
    XChaCha20Poly1305::new(key.into()).decrypt(
        XNonce::from_slice(&post.nonce),
        Payload {
            msg: &post.encrypted_body,
            aad: &post.epoch.to_be_bytes(),
        },
    )
}

#[test]
fn rotation_excludes_old_readers_and_removed_admins_from_new_publications() {
    let first_admin = Keys::generate();
    let second_admin = Keys::generate();
    let mut previous_key = Zeroizing::new([0; 32]);
    let mut current_key = Zeroizing::new([0; 32]);
    getrandom::fill(&mut previous_key[..]).unwrap();
    getrandom::fill(&mut current_key[..]).unwrap();
    let previous_admins = [first_admin.public_key(), second_admin.public_key()];
    let previous_post = publish(1, &previous_key, &second_admin);
    assert!(accepts(&previous_post, 1, &previous_admins));
    assert!(accepts(
        &publish(1, &previous_key, &first_admin),
        1,
        &previous_admins
    ));

    // This fixture injects the current manifest and keys. It does not model
    // distributing them, determining freshness, or hiding traffic metadata.
    let current_admins = [first_admin.public_key()];
    let current_post = publish(2, &current_key, &first_admin);
    assert!(accepts(&current_post, 2, &current_admins));
    assert_eq!(
        decrypt(&current_post, &current_key).unwrap(),
        b"synthetic channel post"
    );
    assert!(decrypt(&current_post, &previous_key).is_err());
    assert!(decrypt(&previous_post, &previous_key).is_ok());

    let removed_admin = publish(2, &current_key, &second_admin);
    assert!(removed_admin.signed_digest.verify().is_ok());
    assert!(!accepts(&removed_admin, 2, &current_admins));
    assert!(!accepts(&previous_post, 2, &current_admins));
}
