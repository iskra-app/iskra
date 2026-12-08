//! Recipient confidentiality for a provisional native relay envelope. An
//! opened payload still needs sender authentication by MLS or the signed
//! control protocol. The public mailbox label is independent of account IDs.

use chacha20poly1305::{
    XChaCha20Poly1305,
    aead::{Aead, KeyInit, Payload},
};
use openmls_rust_crypto::OpenMlsRustCrypto;
use openmls_traits::{
    OpenMlsProvider,
    crypto::OpenMlsCrypto,
    types::{HpkeAeadType, HpkeCiphertext, HpkeConfig, HpkeKdfType, HpkeKemType},
};
use serde::{Deserialize, Serialize};
use tls_codec::{Deserialize as _, Serialize as _};
use zeroize::{ZeroizeOnDrop, Zeroizing};

use super::{
    AccountError, Digest, HybridSecret, HybridSignature,
    crypto::statement,
    digest,
    native_leaf::AuthorizedLeaf,
    random,
    registry::{Checkpoint, Ledger},
};

pub const MAX_DELIVERY_BYTES: usize = 192 * 1024;
const MAX_LIFETIME: u64 = 7 * 24 * 60 * 60;
const CONFIG: HpkeConfig = HpkeConfig(
    HpkeKemType::XWingKemDraft6,
    HpkeKdfType::HkdfSha256,
    HpkeAeadType::ChaCha20Poly1305,
);
const INFO: &[u8] = b"Iskra X native recipient delivery provisional v1";

fn group_aad(mailbox: &Digest) -> Vec<u8> {
    let mut aad = b"Iskra X native group relay provisional v1\0".to_vec();
    aad.extend_from_slice(mailbox);
    aad
}

pub fn seal_group_payload(
    mailbox: &Digest,
    key: &Digest,
    clear: &[u8],
) -> Result<Vec<u8>, AccountError> {
    if clear.is_empty() || clear.len() > MAX_DELIVERY_BYTES {
        return Err(AccountError::Format);
    }
    let nonce = random::<24>()?;
    let ciphertext = XChaCha20Poly1305::new(key.into())
        .encrypt(
            (&nonce).into(),
            Payload {
                msg: clear,
                aad: &group_aad(mailbox),
            },
        )
        .map_err(|_| AccountError::Crypto)?;
    let mut wire = Vec::with_capacity(nonce.len() + ciphertext.len());
    wire.extend_from_slice(&nonce);
    wire.extend_from_slice(&ciphertext);
    Ok(wire)
}

pub fn open_group_payload(
    mailbox: &Digest,
    key: &Digest,
    wire: &[u8],
) -> Result<Zeroizing<Vec<u8>>, AccountError> {
    if wire.len() > MAX_DELIVERY_BYTES + 40 || wire.len() <= 40 {
        return Err(AccountError::Format);
    }
    let (nonce, ciphertext) = wire.split_at(24);
    let clear = XChaCha20Poly1305::new(key.into())
        .decrypt(
            nonce.into(),
            Payload {
                msg: ciphertext,
                aad: &group_aad(mailbox),
            },
        )
        .map_err(|_| AccountError::Authentication)?;
    Ok(Zeroizing::new(clear))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Purpose {
    Welcome = 1,
    Control,
    Application,
    Ledger,
    Presence,
    ChannelKey,
}

impl TryFrom<u8> for Purpose {
    type Error = AccountError;
    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Welcome),
            2 => Ok(Self::Control),
            3 => Ok(Self::Application),
            4 => Ok(Self::Ledger),
            5 => Ok(Self::Presence),
            6 => Ok(Self::ChannelKey),
            _ => Err(AccountError::Format),
        }
    }
}

#[derive(Serialize, Deserialize, ZeroizeOnDrop)]
pub struct DeliverySecret(Digest);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    version: u8,
    checkpoint: Checkpoint,
    device: Digest,
    key_package: Digest,
    mailbox: Digest,
    public_key: Vec<u8>,
    issued: u64,
    expires: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Advertisement {
    binding: Binding,
    proof: HybridSignature,
}

pub struct VerifiedDelivery<'a>(&'a Binding);

impl DeliverySecret {
    pub fn generate() -> Result<Self, AccountError> {
        Ok(Self(random()?))
    }

    pub fn advertise(
        &self,
        leaf: &AuthorizedLeaf,
        package: &[u8],
        device: &HybridSecret,
        mailbox: Digest,
        now: u64,
        expires: u64,
    ) -> Result<Advertisement, AccountError> {
        if leaf.device() != device.public_key().fingerprint(b"device-id")?
            || !leaf.matches_key_package(package)
        {
            return Err(AccountError::Authority);
        }
        let provider = OpenMlsRustCrypto::default();
        let keypair = provider
            .crypto()
            .derive_hpke_keypair(CONFIG, &self.0)
            .map_err(|_| AccountError::Crypto)?;
        let binding = Binding {
            version: 1,
            checkpoint: leaf.checkpoint(),
            device: leaf.device(),
            key_package: digest(package),
            mailbox,
            public_key: keypair.public,
            issued: now,
            expires,
        };
        binding.check(now)?;
        let proof = device.sign(&statement(b"native-delivery-address", &binding)?)?;
        Ok(Advertisement { binding, proof })
    }

    pub fn open(
        &self,
        recipient: &VerifiedDelivery<'_>,
        wire: &[u8],
        now: u64,
    ) -> Result<(Purpose, Zeroizing<Vec<u8>>), AccountError> {
        let binding = recipient.0;
        binding.check(now)?;
        if wire.len() > MAX_DELIVERY_BYTES + 1200 {
            return Err(AccountError::Format);
        }
        let provider = OpenMlsRustCrypto::default();
        let keypair = provider
            .crypto()
            .derive_hpke_keypair(CONFIG, &self.0)
            .map_err(|_| AccountError::Crypto)?;
        if keypair.public != binding.public_key {
            return Err(AccountError::Authentication);
        }
        let ciphertext =
            HpkeCiphertext::tls_deserialize_exact(wire).map_err(|_| AccountError::Format)?;
        let mut clear = Zeroizing::new(
            provider
                .crypto()
                .hpke_open(
                    CONFIG,
                    &ciphertext,
                    &keypair.private,
                    INFO,
                    &statement(b"native-delivery-aad", binding)?,
                )
                .map_err(|_| AccountError::Authentication)?,
        );
        let purpose = clear
            .first()
            .copied()
            .ok_or(AccountError::Format)?
            .try_into()?;
        if clear.len() <= 1 || clear.len() > MAX_DELIVERY_BYTES + 1 {
            return Err(AccountError::Format);
        }
        clear.remove(0);
        Ok((purpose, clear))
    }
}

impl Binding {
    fn check(&self, now: u64) -> Result<(), AccountError> {
        if self.version != 1 || self.mailbox == [0; 32] || self.public_key.len() != 1216 {
            return Err(AccountError::Format);
        }
        if now < self.issued
            || now >= self.expires
            || self.expires.saturating_sub(self.issued) > MAX_LIFETIME
        {
            return Err(AccountError::Expired);
        }
        Ok(())
    }
}

impl Advertisement {
    /// `leaf` is already checked against a privately pinned account and its
    /// accepted registry. The advertised address never acquires that trust.
    pub fn verify(
        &self,
        leaf: &AuthorizedLeaf,
        package: &[u8],
        ledger: &Ledger,
        now: u64,
    ) -> Result<VerifiedDelivery<'_>, AccountError> {
        let binding = &self.binding;
        binding.check(now)?;
        if ledger.conflicted() {
            return Err(AccountError::Conflict);
        }
        let active = ledger.extends(leaf.checkpoint())?;
        if binding.checkpoint != active.checkpoint
            || binding.checkpoint != leaf.checkpoint()
            || binding.device != leaf.device()
            || binding.key_package != digest(package)
            || !leaf.matches_key_package(package)
        {
            return Err(AccountError::Authority);
        }
        let device = active
            .devices
            .get(&leaf.device())
            .ok_or(AccountError::Authority)?;
        device.key.verify(
            &statement(b"native-delivery-address", binding)?,
            &self.proof,
        )?;
        Ok(VerifiedDelivery(binding))
    }
}

impl VerifiedDelivery<'_> {
    pub fn mailbox(&self) -> Digest {
        self.0.mailbox
    }

    pub fn reference(&self, now: u64) -> Result<Digest, AccountError> {
        self.0.check(now)?;
        Ok(digest(&statement(b"native-delivery-address", self.0)?))
    }

    pub fn seal(&self, purpose: Purpose, bytes: &[u8], now: u64) -> Result<Vec<u8>, AccountError> {
        self.0.check(now)?;
        if bytes.is_empty() || bytes.len() > MAX_DELIVERY_BYTES {
            return Err(AccountError::Format);
        }
        let mut clear = Zeroizing::new(Vec::with_capacity(bytes.len() + 1));
        clear.push(purpose as u8);
        clear.extend_from_slice(bytes);
        let provider = OpenMlsRustCrypto::default();
        provider
            .crypto()
            .hpke_seal(
                CONFIG,
                &self.0.public_key,
                INFO,
                &statement(b"native-delivery-aad", self.0)?,
                &clear,
            )
            .map_err(|_| AccountError::Crypto)?
            .tls_serialize_detached()
            .map_err(|_| AccountError::Format)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::{
        native_leaf::{BasicIdentity, LeafAttestation},
        pairing::PreparedLeaf,
        registry::{Authority, Change, Device, DeviceRole, Observed},
    };

    #[test]
    fn recipient_key_binds_exact_leaf_mailbox_and_current_registry() {
        let root = HybridSecret::generate().unwrap();
        let device = HybridSecret::generate().unwrap();
        let mut ledger = Ledger::new(
            &root,
            [7; 32],
            Device {
                label: "test".into(),
                key: device.public_key().clone(),
                role: DeviceRole::Manager,
            },
        )
        .unwrap();
        let package = PreparedLeaf::generate(&device)
            .unwrap()
            .key_package()
            .unwrap();
        let head = ledger.state().unwrap().checkpoint;
        let proof = LeafAttestation::issue(head, &device, BasicIdentity::Device, &package, &ledger)
            .unwrap();
        let leaf = proof.verify(head, &package, &ledger).unwrap();
        let secret = DeliverySecret::generate().unwrap();
        let mut advert = secret
            .advertise(&leaf, &package, &device, [3; 32], 100, 120)
            .unwrap();
        let verified = advert.verify(&leaf, &package, &ledger, 104).unwrap();
        let mut wire = verified
            .seal(Purpose::Control, b"sample control bytes", 105)
            .unwrap();
        let (purpose, message) = secret.open(&verified, &wire, 106).unwrap();
        assert_eq!(purpose, Purpose::Control);
        assert_eq!(&*message, b"sample control bytes");
        assert!(
            DeliverySecret::generate()
                .unwrap()
                .open(&verified, &wire, 106)
                .is_err()
        );
        assert!(secret.open(&verified, &wire, 120).is_err());
        *wire.last_mut().unwrap() ^= 1;
        assert!(secret.open(&verified, &wire, 106).is_err());

        advert.binding.mailbox = [4; 32];
        assert!(advert.verify(&leaf, &package, &ledger, 110).is_err());
        advert.binding.mailbox = [3; 32];
        let update = ledger
            .propose(
                Change::RotateIdentity([8; 32]),
                Authority::Root,
                &root,
                None,
            )
            .unwrap();
        assert_eq!(ledger.observe(update).unwrap(), Observed::Accepted);
        assert!(advert.verify(&leaf, &package, &ledger, 111).is_err());
    }
}
