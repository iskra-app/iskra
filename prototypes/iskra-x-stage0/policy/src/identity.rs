use nostr::prelude::*;
use sha2::{Digest, Sha256};

pub(super) struct Registry {
    pub(super) generation: u64,
    pub(super) parent: [u8; 32],
    pub(super) account: PublicKey,
    pub(super) devices: Vec<PublicKey>,
}

impl Registry {
    // Test transcript only. Device ids are ordered, unique and fixed width.
    fn transcript(&self) -> String {
        format!(
            "iskra-stage0-registry:{}:{:x}:{}:{}",
            self.generation,
            Sha256::digest(self.parent),
            self.account,
            self.devices
                .iter()
                .map(PublicKey::to_hex)
                .collect::<Vec<_>>()
                .join(","),
        )
    }

    pub(super) fn admit(
        &self,
        parent: &Event,
        previous_generation: u64,
        announcement: &Event,
        root: PublicKey,
    ) -> bool {
        announcement.pubkey == root
            && announcement.kind == Kind::Custom(16_000)
            && announcement.verify().is_ok()
            && previous_generation.checked_add(1) == Some(self.generation)
            && self.parent == parent.id.to_bytes()
            && self.devices.windows(2).all(|pair| pair[0] < pair[1])
            && announcement.content == self.transcript()
    }
}

pub(super) fn sign_manifest(registry: &Registry, root: &Keys) -> Event {
    EventBuilder::new(Kind::Custom(16_000), registry.transcript())
        .sign_with_keys(root)
        .unwrap()
}

#[test]
fn independently_signed_nostr_event_cannot_claim_account_author() {
    let account = Keys::generate();
    let device = Keys::generate();
    let signed = EventBuilder::text_note("synthetic event")
        .sign_with_keys(&device)
        .unwrap();
    assert!(signed.verify().is_ok());
    assert_ne!(signed.pubkey, account.public_key());

    let mut impersonation = signed.clone();
    impersonation.pubkey = account.public_key();
    let pretend_account_id = EventId::new(
        &impersonation.pubkey,
        &impersonation.created_at,
        &impersonation.kind,
        &impersonation.tags,
        &impersonation.content,
    );
    impersonation.id = pretend_account_id;
    assert!(impersonation.verify_id());
    assert!(!impersonation.verify_signature());

    // Generating a new MLS or device key cannot invalidate an already copied nsec.
    let copied = Keys::new(account.secret_key().clone());
    let signed_after_removal = EventBuilder::text_note("synthetic post-removal event")
        .sign_with_keys(&copied)
        .unwrap();
    assert_eq!(signed_after_removal.pubkey, account.public_key());
    assert!(signed_after_removal.verify().is_ok());
}

#[test]
fn trusted_checkpoint_distinguishes_revocation_and_rotation_from_a_fork() {
    let root = Keys::generate();
    let old_account = Keys::generate();
    let rotated_account = Keys::generate();
    let first = Keys::generate();
    let second = Keys::generate();
    let mut devices = vec![first.public_key(), second.public_key()];
    devices.sort();

    let initial = Registry {
        generation: 1,
        parent: [0; 32],
        account: old_account.public_key(),
        devices,
    };
    let checkpoint = sign_manifest(&initial, &root);
    let revoke_and_rotate = Registry {
        generation: 2,
        parent: checkpoint.id.to_bytes(),
        account: rotated_account.public_key(),
        devices: vec![second.public_key()],
    };
    let signed = sign_manifest(&revoke_and_rotate, &root);
    assert!(revoke_and_rotate.admit(&checkpoint, 1, &signed, root.public_key()));
    assert!(!revoke_and_rotate.devices.contains(&first.public_key()));
    assert_ne!(revoke_and_rotate.account, initial.account);
    assert!(!revoke_and_rotate.admit(&checkpoint, 1, &checkpoint, root.public_key()));
    assert!(!revoke_and_rotate.admit(&checkpoint, 2, &signed, root.public_key()));
    assert!(!revoke_and_rotate.admit(
        &checkpoint,
        1,
        &sign_manifest(&revoke_and_rotate, &first),
        root.public_key(),
    ));

    let conflicting = Registry {
        generation: 2,
        parent: checkpoint.id.to_bytes(),
        account: old_account.public_key(),
        devices: vec![first.public_key()],
    };
    let fork = sign_manifest(&conflicting, &root);
    assert!(conflicting.admit(&checkpoint, 1, &fork, root.public_key()));
    assert_ne!(fork.id, signed.id);
    // Both branches verify against the same parent. A signature supplies no
    // total order or freshness; the caller must surface and resolve this fork.
}
