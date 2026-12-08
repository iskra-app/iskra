use crate::identity::{Registry, sign_manifest};
use hpke_rs::{
    Hpke, HpkeKeyPair, HpkePublicKey, Mode,
    hpke_types::{AeadAlgorithm, KdfAlgorithm, KemAlgorithm},
    rustcrypto::HpkeRustCrypto,
};
use nostr::prelude::{Event, EventBuilder, EventId, Keys, Kind, PublicKey, SecretKey};
use sha2::{Digest, Sha256};
use std::{fs::OpenOptions, io, path::Path};
use zeroize::Zeroizing;

const CONTEXT: &[u8] = b"iskra-x/stage0/device-handoff/v1";
const TTL: u64 = 120;

fn hpke() -> Hpke<HpkeRustCrypto> {
    Hpke::new(
        Mode::AuthPsk,
        KemAlgorithm::DhKem25519,
        KdfAlgorithm::HkdfSha256,
        AeadAlgorithm::ChaCha20Poly1305,
    )
}

fn random_bytes() -> [u8; 32] {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).unwrap();
    bytes
}

// Fixtures stand in for two authenticated optical scans. No QR or relay
// encoding is defined here. The offer's secret never goes over the relay.
struct Offer {
    session: [u8; 32],
    secret: Zeroizing<[u8; 32]>,
    recipient: HpkePublicKey,
    device: PublicKey,
    expires_at: u64,
}

struct Approval {
    session: [u8; 32],
    issuer: HpkePublicKey,
    account: PublicKey,
}

struct Envelope {
    encapsulation: Vec<u8>,
    ciphertext: Vec<u8>,
}

struct ReceivingDevice {
    offer: Offer,
    handoff_key: HpkeKeyPair,
    device_key: Keys,
}

#[derive(Debug, PartialEq, Eq)]
enum PairError {
    Expired,
    Authentication,
    UnauthorizedDevice,
    Replay,
    Persistence,
}

// Rotation adds a registry authorization check before using the lab handoff.
// The trusted head and handoff channel are already established by the fixture.
struct ConfirmedRotation<'a> {
    registry: &'a Registry,
    head: EventId,
}

const ROTATION_OFFER: Kind = Kind::Custom(16_003);

impl<'a> ConfirmedRotation<'a> {
    fn for_head(
        registry: &'a Registry,
        announcement: &Event,
        previous: &Event,
        previous_generation: u64,
        trusted_root: PublicKey,
        trusted_head: EventId,
    ) -> Option<Self> {
        (announcement.id == trusted_head
            && registry.admit(previous, previous_generation, announcement, trusted_root))
        .then_some(Self {
            registry,
            head: trusted_head,
        })
    }

    fn statement(&self, offer: &Offer) -> String {
        format!(
            "iskra-x/stage0/rotation-handoff/v1:{}:{:x}:{:x}",
            self.head,
            Sha256::digest(offer.recipient.as_slice()),
            Sha256::digest(offer.associated_data(self.registry.account)),
        )
    }

    fn hand_off(
        &self,
        offer: &Offer,
        proof: &Event,
        issuer: &HpkeKeyPair,
        new_account: &Keys,
        now: u64,
    ) -> Result<Envelope, PairError> {
        if !self.registry.devices.contains(&offer.device)
            || proof.pubkey != offer.device
            || proof.kind != ROTATION_OFFER
            || proof.verify().is_err()
            || proof.content != self.statement(offer)
            || self.registry.account != new_account.public_key()
        {
            return Err(PairError::UnauthorizedDevice);
        }
        offer.seal(issuer, new_account, now)
    }
}

impl Offer {
    fn associated_data(&self, account: PublicKey) -> Vec<u8> {
        [
            self.session.as_slice(),
            self.device.as_bytes(),
            account.as_bytes(),
            &self.expires_at.to_be_bytes(),
        ]
        .concat()
    }

    fn seal(&self, issuer: &HpkeKeyPair, account: &Keys, now: u64) -> Result<Envelope, PairError> {
        if now >= self.expires_at {
            return Err(PairError::Expired);
        }
        let (encapsulation, ciphertext) = hpke()
            .seal(
                &self.recipient,
                CONTEXT,
                &self.associated_data(account.public_key()),
                account.secret_key().as_secret_bytes(),
                Some(&self.secret[..]),
                Some(&self.session),
                Some(issuer.private_key()),
            )
            .map_err(|_| PairError::Authentication)?;
        Ok(Envelope {
            encapsulation,
            ciphertext,
        })
    }
}

impl ReceivingDevice {
    fn new(now: u64) -> Self {
        let handoff_key = hpke().generate_key_pair().unwrap();
        let device_key = Keys::generate();
        let offer = Offer {
            session: random_bytes(),
            secret: Zeroizing::new(random_bytes()),
            recipient: handoff_key.public_key().clone(),
            device: device_key.public_key(),
            expires_at: now + TTL,
        };
        Self {
            offer,
            handoff_key,
            device_key,
        }
    }

    fn receive(
        &self,
        envelope: &Envelope,
        scanned_approval: &Approval,
        now: u64,
        journal: &Path,
    ) -> Result<Keys, PairError> {
        if now >= self.offer.expires_at {
            return Err(PairError::Expired);
        }
        if scanned_approval.session != self.offer.session {
            return Err(PairError::Authentication);
        }
        let payload = Zeroizing::new(
            hpke()
                .open(
                    &envelope.encapsulation,
                    self.handoff_key.private_key(),
                    CONTEXT,
                    &self.offer.associated_data(scanned_approval.account),
                    &envelope.ciphertext,
                    Some(&self.offer.secret[..]),
                    Some(&self.offer.session),
                    Some(&scanned_approval.issuer),
                )
                .map_err(|_| PairError::Authentication)?,
        );
        let account_key = SecretKey::from_slice(&payload).map_err(|_| PairError::Authentication)?;
        let account = Keys::new(account_key);
        if account.public_key() != scanned_approval.account {
            return Err(PairError::Authentication);
        }

        // Consume before returning the key. An interrupted install must ask
        // for a new session. Production needs a durable install transaction.
        let marker = journal.join(format!("{:x}", Sha256::digest(self.offer.session)));
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(marker)
            .map_err(|error| {
                if error.kind() == io::ErrorKind::AlreadyExists {
                    PairError::Replay
                } else {
                    PairError::Persistence
                }
            })?;
        Ok(account)
    }
}

#[test]
fn confirmed_device_receives_shared_nsec_once() {
    let device = ReceivingDevice::new(1_000);
    let account = Keys::generate();
    let issuer = hpke().generate_key_pair().unwrap();
    let approval = Approval {
        session: device.offer.session,
        issuer: issuer.public_key().clone(),
        account: account.public_key(),
    };
    let envelope = device.offer.seal(&issuer, &account, 1_001).unwrap();
    let journal = tempfile::tempdir().unwrap();

    let receive = || device.receive(&envelope, &approval, 1_119, journal.path());
    let (first, second) = std::thread::scope(|scope| {
        let concurrent = scope.spawn(receive);
        (receive(), concurrent.join().unwrap())
    });
    let installed = match (first, second) {
        (Ok(account), Err(PairError::Replay)) | (Err(PairError::Replay), Ok(account)) => account,
        _ => panic!("exactly one delivery must consume the session"),
    };
    assert_eq!(installed.public_key(), account.public_key());
    assert_ne!(installed.public_key(), device.device_key.public_key());

    // Both calls reopen the journal from disk.
    assert!(matches!(
        device.receive(&envelope, &approval, 1_119, journal.path()),
        Err(PairError::Replay)
    ));
    assert!(matches!(
        device.receive(&envelope, &approval, 1_119, &journal.path().join("missing")),
        Err(PairError::Persistence)
    ));
}

#[test]
fn pairing_rejects_another_sender_recipient_account_and_expiry() {
    let device = ReceivingDevice::new(200);
    let other_device = ReceivingDevice::new(200);
    let account = Keys::generate();
    let issuer = hpke().generate_key_pair().unwrap();
    let approval = Approval {
        session: device.offer.session,
        issuer: issuer.public_key().clone(),
        account: account.public_key(),
    };
    let unconfirmed_issuer = hpke().generate_key_pair().unwrap();
    let substituted = device
        .offer
        .seal(&unconfirmed_issuer, &account, 201)
        .unwrap();
    let envelope = device.offer.seal(&issuer, &account, 201).unwrap();
    let mut damaged = Envelope {
        encapsulation: envelope.encapsulation.clone(),
        ciphertext: envelope.ciphertext.clone(),
    };
    damaged.ciphertext[0] ^= 1;
    let journal = tempfile::tempdir().unwrap();

    for (receiver, candidate, scanned_approval) in [
        (&device, &substituted, &approval),
        (&device, &damaged, &approval),
        (
            &other_device,
            &envelope,
            &Approval {
                session: other_device.offer.session,
                issuer: issuer.public_key().clone(),
                account: account.public_key(),
            },
        ),
        (
            &device,
            &envelope,
            &Approval {
                session: device.offer.session,
                issuer: issuer.public_key().clone(),
                account: Keys::generate().public_key(),
            },
        ),
    ] {
        assert!(matches!(
            receiver.receive(candidate, scanned_approval, 201, journal.path()),
            Err(PairError::Authentication)
        ));
    }
    assert!(matches!(
        device.receive(&envelope, &approval, 320, journal.path()),
        Err(PairError::Expired)
    ));
    assert!(matches!(
        device.offer.seal(&issuer, &account, 320),
        Err(PairError::Expired)
    ));
    assert!(
        device
            .receive(&envelope, &approval, 319, journal.path())
            .is_ok()
    );
}

#[test]
fn rotation_sends_new_key_only_to_a_device_bound_to_the_trusted_head() {
    let retained = ReceivingDevice::new(100);
    let removed = ReceivingDevice::new(100);
    let previous_account = Keys::generate();
    let current_account = Keys::generate();
    let root = Keys::generate();

    let mut previous_devices = vec![retained.offer.device, removed.offer.device];
    previous_devices.sort();
    let previous = Registry {
        generation: 1,
        parent: [0; 32],
        account: previous_account.public_key(),
        devices: previous_devices,
    };
    let previous = sign_manifest(&previous, &root);
    let current = Registry {
        generation: 2,
        parent: previous.id.to_bytes(),
        account: current_account.public_key(),
        devices: vec![retained.offer.device],
    };
    let announcement = sign_manifest(&current, &root);
    let confirm = |event: &Event, head| {
        ConfirmedRotation::for_head(&current, event, &previous, 1, root.public_key(), head)
    };
    let rotation = confirm(&announcement, announcement.id).unwrap();
    assert!(confirm(&announcement, previous.id).is_none());
    let forged_head = sign_manifest(&current, &previous_account);
    assert!(confirm(&forged_head, forged_head.id).is_none());

    let proof = |offer, keys| {
        EventBuilder::new(ROTATION_OFFER, rotation.statement(offer))
            .sign_with_keys(keys)
            .unwrap()
    };
    let retained_proof = proof(&retained.offer, &retained.device_key);
    let removed_proof = proof(&removed.offer, &removed.device_key);
    let old_account_proof = proof(&retained.offer, &previous_account);
    let redirected_offer = Offer {
        session: retained.offer.session,
        secret: Zeroizing::new(random_bytes()),
        recipient: removed.offer.recipient.clone(),
        device: retained.offer.device,
        expires_at: retained.offer.expires_at,
    };

    let issuer = hpke().generate_key_pair().unwrap();
    for (offer, request) in [
        (&removed.offer, &removed_proof),
        (&retained.offer, &old_account_proof),
        (&redirected_offer, &retained_proof),
    ] {
        assert!(matches!(
            rotation.hand_off(offer, request, &issuer, &current_account, 101),
            Err(PairError::UnauthorizedDevice)
        ));
    }

    let envelope = rotation
        .hand_off(
            &retained.offer,
            &retained_proof,
            &issuer,
            &current_account,
            101,
        )
        .unwrap();
    let approval = Approval {
        session: retained.offer.session,
        issuer: issuer.public_key().clone(),
        account: current_account.public_key(),
    };
    let journal = tempfile::tempdir().unwrap();
    let received = retained
        .receive(&envelope, &approval, 101, journal.path())
        .unwrap();
    assert_eq!(received.public_key(), current_account.public_key());
}
