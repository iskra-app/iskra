use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use hkdf::Hkdf;
use nostr::prelude::{Event, EventBuilder, Keys, Kind, PublicKey, SecretKey};
use sha2::{Digest, Sha256};
use std::{fs, io::Read, path::Path};
use zeroize::Zeroizing;

const MAGIC: &[u8; 8] = b"IXLAB001";
const HEADER: usize = MAGIC.len() + 8 + 16 + 24;
const SECRETS: usize = 96;
const TAG: usize = 16;
const FILE_LENGTH: usize = HEADER + SECRETS + TAG;

#[derive(Debug, PartialEq, Eq)]
enum RestoreError {
    Unavailable,
    Format,
    Authentication,
}

#[derive(Debug, PartialEq, Eq)]
enum ArchiveReason {
    Unverified,
    CheckpointMismatch,
}

enum RestoreAccess {
    ArchiveOnly {
        archive: ArchiveReader,
        reason: ArchiveReason,
    },
    ActiveAccount(Keys),
}

// Archive-only recovery hands out this reader. The Kit's Nostr and Root
// secrets are transient during decryption and are never handed to the reader.
struct ArchiveReader(Zeroizing<[u8; 32]>);

impl ArchiveReader {
    fn read_segment(
        &self,
        nonce: &[u8; 24],
        ciphertext: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, RestoreError> {
        XChaCha20Poly1305::new((&*self.0).into())
            .decrypt(
                XNonce::from_slice(nonce),
                Payload {
                    msg: ciphertext,
                    aad: ARCHIVE_AAD,
                },
            )
            .map(Zeroizing::new)
            .map_err(|_| RestoreError::Authentication)
    }
}

const ARCHIVE_AAD: &[u8] = b"iskra-x/stage0/archive-read-only";

fn cipher(password: &[u8], recovery_key: &[u8; 32], salt: &[u8]) -> XChaCha20Poly1305 {
    let mut stretched = Zeroizing::new([0; 32]);
    // Fixed lab profile. The production cost and an upgrade path require
    // measurements on physical devices and a reviewed, versioned format.
    let params = Params::new(65_536, 3, 4, Some(32)).unwrap();
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password, salt, &mut stretched[..])
        .unwrap();
    let mut key = Zeroizing::new([0; 32]);
    Hkdf::<Sha256>::new(Some(&stretched[..]), recovery_key)
        .expand(b"iskra-x/stage0/recovery-kit/v1", &mut key[..])
        .unwrap();
    XChaCha20Poly1305::new((&*key).into())
}

fn write_kit(
    path: &Path,
    generation: u64,
    key: &[u8; 32],
    password: &[u8],
    synthetic_secrets: &[u8; SECRETS],
) {
    let mut bytes = Vec::from(*MAGIC);
    bytes.extend_from_slice(&generation.to_be_bytes());
    let mut salt_and_nonce = [0; 40];
    getrandom::fill(&mut salt_and_nonce).unwrap();
    bytes.extend_from_slice(&salt_and_nonce);
    let (salt, nonce) = salt_and_nonce.split_at(16);
    let ciphertext = cipher(password, key, salt)
        .encrypt(
            XNonce::from_slice(nonce),
            Payload {
                msg: synthetic_secrets,
                aad: &bytes,
            },
        )
        .unwrap();
    bytes.extend_from_slice(&ciphertext);
    fs::write(path, bytes).unwrap();
}

fn read_kit(path: &Path) -> Result<Vec<u8>, RestoreError> {
    let mut bytes = Vec::with_capacity(FILE_LENGTH);
    fs::File::open(path)
        .and_then(|file| file.take(FILE_LENGTH as u64 + 1).read_to_end(&mut bytes))
        .map_err(|_| RestoreError::Unavailable)?;
    if bytes.len() != FILE_LENGTH || &bytes[..8] != MAGIC {
        return Err(RestoreError::Format);
    }
    Ok(bytes)
}

fn open_kit(
    bytes: &[u8],
    key: &[u8; 32],
    password: &[u8],
) -> Result<(u64, Zeroizing<Vec<u8>>), RestoreError> {
    let (header, ciphertext) = bytes.split_at(HEADER);
    let secrets = Zeroizing::new(
        cipher(password, key, &header[16..32])
            .decrypt(
                XNonce::from_slice(&header[32..56]),
                Payload {
                    msg: ciphertext,
                    aad: header,
                },
            )
            .map_err(|_| RestoreError::Authentication)?,
    );
    let generation = u64::from_be_bytes(header[8..16].try_into().unwrap());
    Ok((generation, secrets))
}

#[test]
fn fresh_restore_needs_three_inputs_and_cannot_infer_freshness_offline() {
    let synthetic_source = tempfile::tempdir().unwrap();
    let clean_device = tempfile::tempdir().unwrap();
    let kit = synthetic_source.path().join("recovery.iskra");
    let imported = clean_device.path().join("recovery.iskra");
    let original_account = Keys::generate();
    let mut secrets = Zeroizing::new([0; SECRETS]);
    secrets[..32].copy_from_slice(original_account.secret_key().as_secret_bytes());
    getrandom::fill(&mut secrets[32..]).unwrap();
    let password = b"fixture password";
    let key = [93; 32];
    write_kit(&kit, 3, &key, password, &secrets);

    assert!(matches!(
        read_kit(&imported),
        Err(RestoreError::Unavailable)
    ));
    fs::copy(&kit, &imported).unwrap();
    let imported_bytes = read_kit(&imported).unwrap();
    let (generation, restored) = open_kit(&imported_bytes, &key, password).unwrap();
    assert_eq!(&**restored, &secrets[..]);
    assert_eq!(generation, 3);
    let restored_account = Keys::new(SecretKey::from_slice(&restored[..32]).unwrap());
    assert_eq!(restored_account.public_key(), original_account.public_key());
    assert_ne!(Keys::generate().public_key(), restored_account.public_key());
    assert!(matches!(
        open_kit(&imported_bytes, &key, b"wrong password"),
        Err(RestoreError::Authentication)
    ));
    assert!(matches!(
        open_kit(&imported_bytes, &[2; 32], password),
        Err(RestoreError::Authentication)
    ));
    let mut damaged = fs::read(&imported).unwrap();
    damaged[15] ^= 1; // Header tampering must fail authentication, too.
    fs::write(&imported, damaged).unwrap();
    assert!(matches!(
        open_kit(&read_kit(&imported).unwrap(), &key, password),
        Err(RestoreError::Authentication)
    ));
}

const LAB_ATTESTATION: Kind = Kind::Custom(16_002);

struct Checkpoint {
    root: PublicKey,
    account: PublicKey,
    generation: u64,
    kit_digest: [u8; 32],
}

impl Checkpoint {
    fn statement(&self, challenge: &[u8; 32]) -> String {
        format!(
            "iskra-x/stage0/recovery-checkpoint/v1:{}:{}:{}:{:x}:{:x}",
            self.root,
            self.account,
            self.generation,
            Sha256::digest(self.kit_digest),
            Sha256::digest(challenge),
        )
    }

    fn sign_for(&self, challenge: &[u8; 32], witness: &Keys) -> Event {
        EventBuilder::new(LAB_ATTESTATION, self.statement(challenge))
            .sign_with_keys(witness)
            .unwrap()
    }
}

fn restore_access(
    path: &Path,
    key: &[u8; 32],
    password: &[u8],
    trusted_witness: PublicKey,
    challenge: &[u8; 32],
    response: Option<(&Checkpoint, &Event)>,
) -> Result<RestoreAccess, RestoreError> {
    let bytes = read_kit(path)?;
    let (generation, secrets) = open_kit(&bytes, key, password)?;
    let archive_only = |reason| RestoreAccess::ArchiveOnly {
        archive: ArchiveReader(Zeroizing::new(secrets[64..].try_into().unwrap())),
        reason,
    };

    // The witness key is provisioned outside the Kit. The test injects a
    // witness that has already observed an authoritative rotation.
    let Some((checkpoint, _)) = response.filter(|(checkpoint, attestation)| {
        attestation.pubkey == trusted_witness
            && attestation.kind == LAB_ATTESTATION
            && attestation.verify().is_ok()
            && attestation.content == checkpoint.statement(challenge)
    }) else {
        return Ok(archive_only(ArchiveReason::Unverified));
    };

    let kit_digest: [u8; 32] = Sha256::digest(&bytes).into();
    if generation != checkpoint.generation || kit_digest != checkpoint.kit_digest {
        return Ok(archive_only(ArchiveReason::CheckpointMismatch));
    }

    let account = read_key(&secrets[..32])?;
    let root = read_key(&secrets[32..64])?;
    if account.public_key() != checkpoint.account || root.public_key() != checkpoint.root {
        return Ok(archive_only(ArchiveReason::Unverified));
    }
    Ok(RestoreAccess::ActiveAccount(account))
}

fn read_key(bytes: &[u8]) -> Result<Keys, RestoreError> {
    SecretKey::from_slice(bytes)
        .map(Keys::new)
        .map_err(|_| RestoreError::Authentication)
}

#[test]
fn fresh_checkpoint_rejects_old_and_same_generation_kits_after_rotation() {
    let filesystem = tempfile::tempdir().unwrap();
    let old_kit = filesystem.path().join("old.iskra");
    let current_kit = filesystem.path().join("current.iskra");
    let fork = filesystem.path().join("fork.iskra");
    let root = Keys::generate();
    let rotated = Keys::generate();
    let witness = Keys::generate();
    let previous = Keys::generate();
    let password = b"fixture rotation password";
    let key = [95; 32];
    let mut secrets = Zeroizing::new([0; SECRETS]);
    secrets[..32].copy_from_slice(previous.secret_key().as_secret_bytes());
    secrets[32..64].copy_from_slice(root.secret_key().as_secret_bytes());
    write_kit(&old_kit, 3, &key, password, &secrets);
    secrets[..32].copy_from_slice(rotated.secret_key().as_secret_bytes());
    write_kit(&current_kit, 4, &key, password, &secrets);
    write_kit(&fork, 4, &key, password, &secrets);

    let checkpoint = Checkpoint {
        root: root.public_key(),
        account: rotated.public_key(),
        generation: 4,
        kit_digest: Sha256::digest(read_kit(&current_kit).unwrap()).into(),
    };
    let challenge = [42; 32];
    let fresh = checkpoint.sign_for(&challenge, &witness);
    let replayed = checkpoint.sign_for(&[41; 32], &witness);
    let wrong_witness = checkpoint.sign_for(&challenge, &Keys::generate());
    let restore = |path: &Path, response: Option<&Event>| {
        restore_access(
            path,
            &key,
            password,
            witness.public_key(),
            &challenge,
            response.map(|event| (&checkpoint, event)),
        )
    };

    assert!(matches!(
        restore(&current_kit, Some(&fresh)),
        Ok(RestoreAccess::ActiveAccount(keys)) if keys.public_key() == rotated.public_key()
    ));
    for path in [&old_kit, &fork] {
        assert!(matches!(
            restore(path, Some(&fresh)),
            Ok(RestoreAccess::ArchiveOnly {
                reason: ArchiveReason::CheckpointMismatch,
                ..
            })
        ));
    }
    for response in [None, Some(&replayed), Some(&wrong_witness)] {
        assert!(matches!(
            restore(&current_kit, response),
            Ok(RestoreAccess::ArchiveOnly {
                reason: ArchiveReason::Unverified,
                ..
            })
        ));
    }

    // A current response is only as good as the signer's source of state.
    let outdated_checkpoint = Checkpoint {
        root: root.public_key(),
        account: previous.public_key(),
        generation: 3,
        kit_digest: Sha256::digest(read_kit(&old_kit).unwrap()).into(),
    };
    let newly_signed_old_head = outdated_checkpoint.sign_for(&challenge, &witness);
    assert!(matches!(
        restore_access(
            &old_kit,
            &key,
            password,
            witness.public_key(),
            &challenge,
            Some((&outdated_checkpoint, &newly_signed_old_head)),
        ),
        Ok(RestoreAccess::ActiveAccount(keys)) if keys.public_key() == previous.public_key()
    ));
}

#[test]
fn offline_recovery_reads_only_authenticated_history() {
    let filesystem = tempfile::tempdir().unwrap();
    let kit = filesystem.path().join("archive.iskra");
    let mut secrets = Zeroizing::new([0; SECRETS]);
    getrandom::fill(&mut secrets[..]).unwrap();
    let key = [93; 32];
    let password = b"fixture offline recovery password";
    write_kit(&kit, 3, &key, password, &secrets);

    let mut nonce = [0; 24];
    getrandom::fill(&mut nonce).unwrap();
    let mut sealed = XChaCha20Poly1305::new_from_slice(&secrets[64..])
        .unwrap()
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: b"synthetic history",
                aad: ARCHIVE_AAD,
            },
        )
        .unwrap();
    let access = restore_access(
        &kit,
        &key,
        password,
        Keys::generate().public_key(),
        &[29; 32],
        None,
    );
    let Ok(RestoreAccess::ArchiveOnly {
        archive,
        reason: ArchiveReason::Unverified,
    }) = access
    else {
        panic!("without the checkpoint, only archive access may be granted");
    };
    assert_eq!(
        &**archive.read_segment(&nonce, &sealed).unwrap(),
        b"synthetic history"
    );
    sealed[0] ^= 1;
    assert!(matches!(
        archive.read_segment(&nonce, &sealed),
        Err(RestoreError::Authentication)
    ));
}
