use openmls::prelude::{
    BasicCredential, CredentialWithKey, KeyPackage, KeyPackageBundle, KeyPackageIn, ProtocolVersion,
};
use openmls_basic_credential::SignatureKeyPair;
use openmls_rust_crypto::OpenMlsRustCrypto;
use openmls_traits::{
    OpenMlsProvider,
    crypto::OpenMlsCrypto,
    types::{HpkeAeadType, HpkeCiphertext, HpkeConfig, HpkeKdfType, HpkeKemType, HpkePrivateKey},
};
use serde::{Deserialize, Serialize};
use tls_codec::{Deserialize as _, Serialize as _};
use zeroize::{ZeroizeOnDrop, Zeroizing};

use super::{
    AccountError, Digest, HybridSecret, HybridSignature,
    crypto::statement,
    digest, random,
    registry::{Authority, Change, Checkpoint, Device, DeviceRole, Ledger, Observed},
};
use crate::Profile;

const TTL: u64 = 120;
const INFO: &[u8] = b"Iskra X device pairing v1";
const CONFIG: HpkeConfig = HpkeConfig(
    HpkeKemType::XWingKemDraft6,
    HpkeKdfType::HkdfSha256,
    HpkeAeadType::ChaCha20Poly1305,
);

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct OfferBody {
    version: u8,
    account: Digest,
    session: Digest,
    device: Device,
    leaf_reference: Vec<u8>,
    key_package: Vec<u8>,
    recipient: Vec<u8>,
    issued: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refresh: Option<Checkpoint>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Offer {
    body: OfferBody,
    proof: HybridSignature,
}

impl Offer {
    pub fn session(&self) -> Digest {
        self.body.session
    }

    pub fn device(&self) -> &Device {
        &self.body.device
    }

    pub fn expires_at(&self) -> Result<u64, AccountError> {
        self.body
            .issued
            .checked_add(TTL)
            .ok_or(AccountError::Format)
    }

    pub fn leaf_reference(&self) -> &[u8] {
        &self.body.leaf_reference
    }

    pub fn is_refresh(&self) -> bool {
        self.body.refresh.is_some()
    }

    fn hash(&self) -> Result<Digest, AccountError> {
        Ok(digest(&statement(b"pairing-offer", &self.body)?))
    }

    /// Validate the signed public offer against the separately confirmed Root.
    /// Device approval also requires the optical code and an authorized manager.
    pub fn verify(&self, account: Digest, now: u64) -> Result<(), AccountError> {
        if self.body.version != 1
            || self.body.account != account
            || self.body.recipient.len() != 1216
            || (!self.is_refresh() && self.body.device.role != DeviceRole::Member)
            || self.body.leaf_reference.len() != 48
            || self.body.key_package.len() > 16 * 1024
        {
            return Err(AccountError::Format);
        }
        if now
            .checked_sub(self.body.issued)
            .filter(|age| *age < TTL)
            .is_none()
        {
            return Err(AccountError::Expired);
        }
        let id = self.body.device.id()?;
        self.body
            .device
            .key
            .verify(&statement(b"pairing-offer", &self.body)?, &self.proof)?;
        let provider = OpenMlsRustCrypto::default();
        let package = KeyPackageIn::tls_deserialize_exact(&self.body.key_package)
            .map_err(|_| AccountError::Format)?
            .validate(provider.crypto(), ProtocolVersion::Mls10)
            .map_err(|_| AccountError::Authentication)?;
        if package.ciphersuite() != Profile::Native.suite()
            || package.leaf_node().credential().serialized_content() != id
            || package
                .hash_ref(provider.crypto())
                .map_err(|_| AccountError::Crypto)?
                .as_slice()
                != self.body.leaf_reference
        {
            return Err(AccountError::Authentication);
        }
        Ok(())
    }
}

/// Locally generated MLS signing and init keys. This stays in the destination
/// device's encrypted store and is never part of a pairing handoff or a Kit.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PreparedLeaf {
    package: KeyPackageBundle,
    signer: SignatureKeyPair,
}

impl PreparedLeaf {
    pub(crate) fn into_mls(self) -> (KeyPackageBundle, SignatureKeyPair) {
        (self.package, self.signer)
    }

    pub fn generate(device: &HybridSecret) -> Result<Self, AccountError> {
        let provider = OpenMlsRustCrypto::default();
        let suite = Profile::Native.suite();
        let id = device.public_key().fingerprint(b"device-id")?;
        let signer =
            SignatureKeyPair::new(suite.signature_algorithm()).map_err(|_| AccountError::Crypto)?;
        let credential = CredentialWithKey {
            credential: BasicCredential::new(id.to_vec()).into(),
            signature_key: signer.to_public_vec().into(),
        };
        let package = KeyPackage::builder()
            .build(suite, &provider, &signer, credential)
            .map_err(|_| AccountError::Crypto)?;
        Ok(Self { package, signer })
    }

    pub fn reference(&self) -> Result<Vec<u8>, AccountError> {
        let provider = OpenMlsRustCrypto::default();
        let reference = self
            .package
            .key_package()
            .hash_ref(provider.crypto())
            .map_err(|_| AccountError::Crypto)?;
        Ok(reference.as_slice().to_vec())
    }

    pub fn key_package(&self) -> Result<Vec<u8>, AccountError> {
        self.package
            .key_package()
            .tls_serialize_detached()
            .map_err(|_| AccountError::Format)
    }
}

/// Exchange this value over the optical channel. Only the signed offer goes
/// over the file or relay channel; its digest binds the optical secret to it.
#[derive(Deserialize, Serialize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
pub struct OfferCode {
    offer: Digest,
    secret: Digest,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WaitingDevice {
    offer: Offer,
    code: OfferCode,
    device_key: HybridSecret,
    handoff_key: HpkePrivateKey,
    leaf: PreparedLeaf,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalCode {
    pub approval: Digest,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ApprovalBody {
    offer: Digest,
    before: Checkpoint,
    after: Checkpoint,
    manager: Digest,
    ciphertext: HpkeCiphertext,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Approval {
    body: ApprovalBody,
    proof: HybridSignature,
    registry: Ledger,
}

#[derive(Deserialize, Serialize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
pub struct Handoff {
    pub name: String,
    pub nsec: Digest,
    pub vault_key: Digest,
}

pub struct Joined {
    pub registry: Ledger,
    pub key: HybridSecret,
    pub handoff: Handoff,
    pub leaf: PreparedLeaf,
}

impl WaitingDevice {
    pub fn begin(root_id: Digest, label: String, now: u64) -> Result<Self, AccountError> {
        let device_key = HybridSecret::generate()?;
        let device = Device {
            label,
            key: device_key.public_key().clone(),
            role: DeviceRole::Member,
        };
        Self::new(root_id, device, device_key, None, now)
    }

    pub fn refresh(
        ledger: &Ledger,
        device_key: HybridSecret,
        now: u64,
    ) -> Result<Self, AccountError> {
        if ledger.conflicted() {
            return Err(AccountError::Conflict);
        }
        let state = ledger.state()?;
        let id = device_key.public_key().fingerprint(b"device-id")?;
        let device = state
            .devices
            .get(&id)
            .cloned()
            .ok_or(AccountError::Authority)?;
        Self::new(
            state.checkpoint.account,
            device,
            device_key,
            Some(state.checkpoint),
            now,
        )
    }

    fn new(
        root_id: Digest,
        device: Device,
        device_key: HybridSecret,
        refresh: Option<Checkpoint>,
        now: u64,
    ) -> Result<Self, AccountError> {
        let provider = OpenMlsRustCrypto::default();
        let entropy = Zeroizing::new(random::<32>()?);
        let pair = provider
            .crypto()
            .derive_hpke_keypair(CONFIG, &entropy[..])
            .map_err(|_| AccountError::Crypto)?;
        let leaf = PreparedLeaf::generate(&device_key)?;
        let body = OfferBody {
            version: 1,
            account: root_id,
            session: random()?,
            device,
            leaf_reference: leaf.reference()?,
            key_package: leaf.key_package()?,
            recipient: pair.public,
            issued: now,
            refresh,
        };
        let proof = device_key.sign(&statement(b"pairing-offer", &body)?)?;
        let offer = Offer { body, proof };
        offer.verify(root_id, now)?;
        let code = OfferCode {
            offer: offer.hash()?,
            secret: random()?,
        };
        Ok(Self {
            offer,
            code,
            device_key,
            handoff_key: pair.private,
            leaf,
        })
    }

    pub fn offer(&self) -> &Offer {
        &self.offer
    }

    pub fn code(&self) -> &OfferCode {
        &self.code
    }

    pub fn finish(
        self,
        approval: Approval,
        code: ApprovalCode,
        now: u64,
    ) -> Result<Joined, AccountError> {
        let body = &approval.body;
        self.offer.verify(self.offer.body.account, now)?;
        if body.offer != self.offer.hash()?
            || code.approval != digest(&statement(b"pairing-approval", body)?)
        {
            return Err(AccountError::Authentication);
        }
        let after = approval.registry.extends(body.before)?;
        let manager = after
            .devices
            .get(&body.manager)
            .ok_or(AccountError::Authority)?;
        let authorized_device = after.devices.get(&self.offer.body.device.id()?);
        let allowed_change = match self.offer.body.refresh {
            Some(requested) => body.before == requested && body.after == requested,
            None => body.after.revision.checked_sub(1) == Some(body.before.revision),
        };
        if after.checkpoint != body.after
            || body.after.account != self.offer.body.account
            || !allowed_change
            || manager.role != DeviceRole::Manager
            || authorized_device != Some(self.offer.device())
        {
            return Err(AccountError::Authority);
        }
        manager
            .key
            .verify(&statement(b"pairing-approval", body)?, &approval.proof)?;
        let aad = statement(
            b"pairing-context",
            &(body.offer, body.before, body.after, body.manager),
        )?;
        let provider = OpenMlsRustCrypto::default();
        let plaintext = Zeroizing::new(
            provider
                .crypto()
                .hpke_open_psk(
                    CONFIG,
                    &body.ciphertext,
                    &self.handoff_key,
                    INFO,
                    &aad,
                    &self.code.secret,
                    &self.offer.body.session,
                )
                .map_err(|_| AccountError::Authentication)?,
        );
        let handoff = serde_json::from_slice(&plaintext).map_err(|_| AccountError::Format)?;
        Ok(Joined {
            registry: approval.registry,
            key: self.device_key,
            handoff,
            leaf: self.leaf,
        })
    }
}

pub fn approve(
    registry: &Ledger,
    manager_key: &HybridSecret,
    offer: &Offer,
    code: &OfferCode,
    handoff: &Handoff,
    now: u64,
) -> Result<(Approval, ApprovalCode), AccountError> {
    if registry.conflicted() {
        return Err(AccountError::Conflict);
    }
    let active = registry.state()?;
    let before = active.checkpoint;
    offer.verify(before.account, now)?;
    let offer_hash = offer.hash()?;
    if code.offer != offer_hash {
        return Err(AccountError::Authentication);
    }
    let manager = manager_key.public_key().fingerprint(b"device-id")?;
    let mut next = registry.clone();
    if let Some(requested) = offer.body.refresh {
        if before != requested
            || !active
                .devices
                .get(&manager)
                .is_some_and(|d| d.role == DeviceRole::Manager)
            || active.devices.get(&offer.device().id()?) != Some(offer.device())
        {
            return Err(AccountError::Authority);
        }
    } else {
        let pending = next.propose(
            Change::Add(offer.device().clone()),
            Authority::Device(manager),
            manager_key,
            None,
        )?;
        if next.observe(pending)? != Observed::Accepted {
            return Err(AccountError::Conflict);
        }
    }
    let after = next.state()?.checkpoint;
    let aad = statement(b"pairing-context", &(offer_hash, before, after, manager))?;
    let plaintext = Zeroizing::new(serde_json::to_vec(handoff).map_err(|_| AccountError::Format)?);
    let provider = OpenMlsRustCrypto::default();
    let ciphertext = provider
        .crypto()
        .hpke_seal_psk(
            CONFIG,
            &offer.body.recipient,
            INFO,
            &aad,
            &plaintext,
            &code.secret,
            &offer.body.session,
        )
        .map_err(|_| AccountError::Crypto)?;
    let body = ApprovalBody {
        offer: offer_hash,
        before,
        after,
        manager,
        ciphertext,
    };
    let bytes = statement(b"pairing-approval", &body)?;
    let code = ApprovalCode {
        approval: digest(&bytes),
    };
    let proof = manager_key.sign(&bytes)?;
    Ok((
        Approval {
            body,
            proof,
            registry: next,
        },
        code,
    ))
}

impl Approval {
    pub fn registry(&self) -> &Ledger {
        &self.registry
    }
}
