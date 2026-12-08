use argon2::{Algorithm, Argon2, Params, Version};
use bech32::{Bech32m, Hrp};
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305,
    aead::{Aead, Payload},
};
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use zeroize::{ZeroizeOnDrop, Zeroizing};

use super::{
    AccountError, Digest, HybridPublic, HybridSecret, HybridSignature,
    crypto::statement,
    digest, random,
    registry::{Checkpoint, Ledger},
};

const MAGIC: &[u8; 8] = b"ISKRAK01";
const KDF_PROFILE: u8 = 1;
const HEADER_LEN: usize = MAGIC.len() + 1 + 16 + 24;
pub const MAX_KIT_BYTES: usize = 8 * 1024 * 1024;
const TTL: u64 = 300;
const KEY_LABEL: &str = "iskra-recovery";

#[derive(ZeroizeOnDrop)]
pub struct RecoveryKey([u8; 32]);

impl RecoveryKey {
    pub fn generate() -> Result<Self, AccountError> {
        Ok(Self(random()?))
    }

    pub fn display(&self) -> Result<Zeroizing<String>, AccountError> {
        bech32::encode::<Bech32m>(Hrp::parse_unchecked(KEY_LABEL), &self.0)
            .map(Zeroizing::new)
            .map_err(|_| AccountError::Format)
    }

    pub fn parse(text: &str) -> Result<Self, AccountError> {
        let text = text.trim();
        if text.len() > 80 {
            return Err(AccountError::Format);
        }
        let (prefix, bytes) = bech32::decode(text).map_err(|_| AccountError::Format)?;
        let bytes = Zeroizing::new(bytes);
        if prefix != Hrp::parse_unchecked(KEY_LABEL) {
            return Err(AccountError::Format);
        }
        let key = Self(
            bytes
                .as_slice()
                .try_into()
                .map_err(|_| AccountError::Format)?,
        );
        if !key.display()?.eq_ignore_ascii_case(text) {
            return Err(AccountError::Format);
        }
        Ok(key)
    }
}

/// This data may only leave memory sealed to a Kit. The OS storage key,
/// device private keys and live MLS state never enter it.
#[derive(Clone, Deserialize, Serialize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
pub struct Material {
    pub name: String,
    pub root: HybridSecret,
    pub nsec: [u8; 32],
    pub vault_key: [u8; 32],
    #[zeroize(skip)]
    pub ledger: Ledger,
    #[serde(default)]
    #[zeroize(skip)]
    pub witness: Option<WitnessPin>,
}

impl Material {
    fn validate(&self) -> Result<Checkpoint, AccountError> {
        let state = self.ledger.state()?;
        if self.ledger.conflicted()
            || self.root.public_key() != &state.root
            || self.name.trim().is_empty()
            || self.name.len() > 128
        {
            return Err(AccountError::Authentication);
        }
        self.root.check()?;
        Ok(state.checkpoint)
    }
}

fn cipher(
    password: &[u8],
    key: &RecoveryKey,
    salt: &[u8],
) -> Result<XChaCha20Poly1305, AccountError> {
    if password.len() < 8 || password.len() > 1024 {
        return Err(AccountError::Format);
    }
    let mut stretched = Zeroizing::new([0; 32]);
    // RFC 9106 memory-constrained profile. The v1 header permits exactly these costs.
    let params = Params::new(65_536, 3, 4, Some(32)).map_err(|_| AccountError::Crypto)?;
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password, salt, &mut stretched[..])
        .map_err(|_| AccountError::Crypto)?;
    let mut aead_key = Zeroizing::new([0; 32]);
    Hkdf::<Sha256>::new(Some(&stretched[..]), &key.0)
        .expand(b"iskra-x/recovery-kit/v1", &mut aead_key[..])
        .map_err(|_| AccountError::Crypto)?;
    Ok(XChaCha20Poly1305::new((&*aead_key).into()))
}

pub fn seal(
    material: &Material,
    password: &[u8],
    key: &RecoveryKey,
) -> Result<Vec<u8>, AccountError> {
    let plaintext = Zeroizing::new(serde_json::to_vec(material).map_err(|_| AccountError::Format)?);
    if plaintext.len() > MAX_KIT_BYTES - HEADER_LEN - 16 {
        return Err(AccountError::Format);
    }
    material.validate()?;
    let salt = random::<16>()?;
    let nonce = random::<24>()?;
    let mut bytes = MAGIC.to_vec();
    bytes.push(KDF_PROFILE);
    bytes.extend_from_slice(&salt);
    bytes.extend_from_slice(&nonce);
    let sealed = cipher(password, key, &salt)?
        .encrypt(
            (&nonce).into(),
            Payload {
                msg: &plaintext,
                aad: &bytes,
            },
        )
        .map_err(|_| AccountError::Crypto)?;
    bytes.extend_from_slice(&sealed);
    Ok(bytes)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct KitVersion {
    pub checkpoint: Checkpoint,
    pub file_hash: Digest,
}

pub struct OpenedKit {
    material: Material,
    version: KitVersion,
}

impl OpenedKit {
    pub fn open(bytes: &[u8], password: &[u8], key: &RecoveryKey) -> Result<Self, AccountError> {
        if !(HEADER_LEN + 16..=MAX_KIT_BYTES).contains(&bytes.len())
            || &bytes[..MAGIC.len()] != MAGIC
            || bytes[MAGIC.len()] != KDF_PROFILE
        {
            return Err(AccountError::Format);
        }
        let (header, sealed) = bytes.split_at(HEADER_LEN);
        let salt_offset = MAGIC.len() + 1;
        let nonce_offset = salt_offset + 16;
        let nonce: [u8; 24] = header[nonce_offset..]
            .try_into()
            .map_err(|_| AccountError::Format)?;
        let plaintext = Zeroizing::new(
            cipher(password, key, &header[salt_offset..nonce_offset])?
                .decrypt(
                    (&nonce).into(),
                    Payload {
                        msg: sealed,
                        aad: header,
                    },
                )
                .map_err(|_| AccountError::Authentication)?,
        );
        let material: Material =
            serde_json::from_slice(&plaintext).map_err(|_| AccountError::Format)?;
        let version = KitVersion {
            checkpoint: material.validate()?,
            file_hash: digest(bytes),
        };
        Ok(Self { material, version })
    }

    pub fn version(&self) -> KitVersion {
        self.version
    }

    pub fn archive(&self) -> ArchiveReader {
        ArchiveReader {
            account: self.version.checkpoint.account,
            key: Zeroizing::new(self.material.vault_key),
        }
    }

    pub fn start_activation(&self, pin: &WitnessPin, now: u64) -> Result<Challenge, AccountError> {
        if self.material.witness.as_ref() != Some(pin) {
            return Err(AccountError::Authentication);
        }
        Challenge::new(pin, self.version, now)
    }

    pub fn activate(
        self,
        pin: &WitnessPin,
        challenge: Challenge,
        proof: &FreshnessProof,
        now: u64,
    ) -> Result<Material, AccountError> {
        if self.material.witness.as_ref() != Some(pin) {
            return Err(AccountError::Authentication);
        }
        challenge.verify(pin, &self.version, proof, now)?;
        Ok(self.material)
    }
}

pub struct ArchiveReader {
    account: Digest,
    key: Zeroizing<[u8; 32]>,
}

impl ArchiveReader {
    pub(crate) fn for_account(account: Digest, key: [u8; 32]) -> Self {
        Self {
            account,
            key: Zeroizing::new(key),
        }
    }

    pub fn read_segment(
        &self,
        segment: &ArchiveSegment,
    ) -> Result<Zeroizing<Vec<u8>>, AccountError> {
        if segment.ciphertext.len() > MAX_KIT_BYTES {
            return Err(AccountError::Format);
        }
        let aad = statement(b"archive-segment", &(self.account, segment.id))?;
        XChaCha20Poly1305::new((&*self.key).into())
            .decrypt(
                (&segment.nonce).into(),
                Payload {
                    msg: &segment.ciphertext,
                    aad: &aad,
                },
            )
            .map(Zeroizing::new)
            .map_err(|_| AccountError::Authentication)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ArchiveSegment {
    id: Digest,
    nonce: [u8; 24],
    ciphertext: Vec<u8>,
}

impl ArchiveSegment {
    pub fn seal(
        account: Digest,
        key: &[u8; 32],
        id: Digest,
        bytes: &[u8],
    ) -> Result<Self, AccountError> {
        if bytes.len() > MAX_KIT_BYTES - 16 {
            return Err(AccountError::Format);
        }
        let nonce = random()?;
        let aad = statement(b"archive-segment", &(account, id))?;
        let ciphertext = XChaCha20Poly1305::new(key.into())
            .encrypt(
                (&nonce).into(),
                Payload {
                    msg: bytes,
                    aad: &aad,
                },
            )
            .map_err(|_| AccountError::Crypto)?;
        Ok(Self {
            id,
            nonce,
            ciphertext,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WitnessPin {
    pub record: Digest,
    pub key: HybridPublic,
}

/// The request reveals only an opaque record token and nonce to the freshness
/// source. The chosen Kit and its owner stay on the recovering installation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FreshnessRequest {
    pub record: Digest,
    pub nonce: Digest,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FreshnessProof {
    request: FreshnessRequest,
    revision: u64,
    reference: Digest,
    signature: HybridSignature,
}

pub struct Challenge {
    request: FreshnessRequest,
    proposed: KitVersion,
    started: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FreshnessStatus {
    Current,
    Other { revision: u64 },
}

impl Challenge {
    pub fn new(pin: &WitnessPin, proposed: KitVersion, now: u64) -> Result<Self, AccountError> {
        pin.key.check()?;
        Ok(Self {
            request: FreshnessRequest {
                record: pin.record,
                nonce: random()?,
            },
            proposed,
            started: now,
        })
    }

    pub fn request(&self) -> FreshnessRequest {
        self.request
    }

    pub fn verify(
        self,
        pin: &WitnessPin,
        proposed: &KitVersion,
        proof: &FreshnessProof,
        now: u64,
    ) -> Result<(), AccountError> {
        match self.status(pin, proposed, proof, now)? {
            FreshnessStatus::Current => Ok(()),
            FreshnessStatus::Other { .. } => Err(AccountError::Checkpoint),
        }
    }

    pub fn status(
        self,
        pin: &WitnessPin,
        proposed: &KitVersion,
        proof: &FreshnessProof,
        now: u64,
    ) -> Result<FreshnessStatus, AccountError> {
        if now
            .checked_sub(self.started)
            .filter(|age| *age < TTL)
            .is_none()
        {
            return Err(AccountError::Expired);
        }
        if pin.record != self.request.record
            || self.request != proof.request
            || &self.proposed != proposed
        {
            return Err(AccountError::Authentication);
        }
        pin.key.verify(
            &statement(
                b"freshness-proof",
                &(proof.request, proof.revision, proof.reference),
            )?,
            &proof.signature,
        )?;
        if proof.revision != proposed.checkpoint.revision
            || proof.reference != reference(pin.record, proposed)?
        {
            return Ok(FreshnessStatus::Other {
                revision: proof.revision,
            });
        }
        Ok(FreshnessStatus::Current)
    }
}

fn reference(record: Digest, version: &KitVersion) -> Result<Digest, AccountError> {
    Ok(digest(&statement(b"kit-reference", &(record, version))?))
}

/// State held by an independent source. Persistence must serialize advance
/// with its compare-and-swap before any new response is available.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WitnessRecord {
    token: Digest,
    revision: u64,
    reference: Digest,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WitnessUpdate {
    record: Digest,
    previous: Option<KitVersion>,
    next: KitVersion,
    signature: HybridSignature,
}

impl WitnessUpdate {
    pub fn record(&self) -> Digest {
        self.record
    }

    pub fn authorize(
        record: Digest,
        previous: Option<KitVersion>,
        next: KitVersion,
        root: &HybridSecret,
    ) -> Result<Self, AccountError> {
        let bytes = statement(b"witness-update", &(record, previous, next))?;
        Ok(Self {
            record,
            previous,
            next,
            signature: root.sign(&bytes)?,
        })
    }

    fn verify(&self, ledger: &Ledger) -> Result<(), AccountError> {
        let state = match self.previous {
            Some(prior) => ledger.extends(prior.checkpoint)?,
            None if !ledger.conflicted() => ledger.state()?,
            None => return Err(AccountError::Conflict),
        };
        if state.checkpoint != self.next.checkpoint {
            return Err(AccountError::Checkpoint);
        }
        state.root.verify(
            &statement(b"witness-update", &(self.record, self.previous, self.next))?,
            &self.signature,
        )
    }
}

impl WitnessRecord {
    pub fn initialize(update: &WitnessUpdate, ledger: &Ledger) -> Result<Self, AccountError> {
        if update.previous.is_some() {
            return Err(AccountError::Checkpoint);
        }
        update.verify(ledger)?;
        Ok(Self {
            token: update.record,
            revision: update.next.checkpoint.revision,
            reference: reference(update.record, &update.next)?,
        })
    }

    pub fn advance(&mut self, update: &WitnessUpdate, ledger: &Ledger) -> Result<(), AccountError> {
        let previous = update.previous.ok_or(AccountError::Checkpoint)?;
        if update.record != self.token
            || previous.checkpoint.revision != self.revision
            || reference(self.token, &previous)? != self.reference
            || update.next.checkpoint.revision <= self.revision
        {
            return Err(AccountError::Checkpoint);
        }
        update.verify(ledger)?;
        self.revision = update.next.checkpoint.revision;
        self.reference = reference(self.token, &update.next)?;
        Ok(())
    }

    pub fn answer(
        &self,
        request: FreshnessRequest,
        key: &HybridSecret,
    ) -> Result<FreshnessProof, AccountError> {
        if request.record != self.token {
            return Err(AccountError::Authentication);
        }
        let revision = self.revision;
        let reference = self.reference;
        let signature = key.sign(&statement(
            b"freshness-proof",
            &(request, revision, reference),
        )?)?;
        Ok(FreshnessProof {
            request,
            revision,
            reference,
            signature,
        })
    }
}
