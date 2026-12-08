//! Device authorization for a native MLS leaf. A validated MLS KeyPackage by
//! itself cannot authorize a member in Iskra X.

use openmls::prelude::{KeyPackageIn, MlsMessageBodyIn, MlsMessageIn, ProtocolVersion};
use openmls_rust_crypto::OpenMlsRustCrypto;
use openmls_traits::OpenMlsProvider;
use serde::{Deserialize, Serialize};
use tls_codec::Deserialize as _;

use crate::Profile;

use super::{
    AccountError, Digest, HybridSecret, HybridSignature,
    crypto::statement,
    digest,
    registry::{Checkpoint, Ledger},
};

const KEY_PACKAGE_MAX: usize = 16 * 1024;
const PROFILE_VERSION: u8 = 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BasicIdentity {
    Device,
    MarmotTransport,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    version: u8,
    checkpoint: Checkpoint,
    device: Digest,
    identity: BasicIdentity,
    package: Digest,
    signature_key: Digest,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LeafAttestation {
    binding: Binding,
    proof: HybridSignature,
}

/// Permit for this exact KeyPackage and the corresponding MLS signing key.
/// The caller still checks its membership operation and epoch before mutation.
pub struct AuthorizedLeaf {
    checkpoint: Checkpoint,
    device: Digest,
    signing_key: Digest,
    package: Digest,
}

impl AuthorizedLeaf {
    pub fn account(&self) -> Digest {
        self.checkpoint.account
    }

    pub fn checkpoint(&self) -> Checkpoint {
        self.checkpoint
    }

    pub fn matches_key_package(&self, bytes: &[u8]) -> bool {
        digest(bytes) == self.package
    }

    pub fn device(&self) -> Digest {
        self.device
    }

    pub fn matches_mls_signer(&self, signing_key: &[u8]) -> bool {
        digest(signing_key) == self.signing_key
    }
}

fn inspect(
    checkpoint: Checkpoint,
    device: Digest,
    identity: BasicIdentity,
    key_package: &[u8],
    ledger: &Ledger,
) -> Result<Binding, AccountError> {
    let active = ledger.extends(checkpoint)?;
    if active.checkpoint != checkpoint {
        return Err(AccountError::Checkpoint);
    }
    if !active.devices.contains_key(&device) {
        return Err(AccountError::Authority);
    }
    if key_package.len() > KEY_PACKAGE_MAX {
        return Err(AccountError::Format);
    }
    let provider = OpenMlsRustCrypto::default();
    let wire = match identity {
        BasicIdentity::Device => {
            KeyPackageIn::tls_deserialize_exact(key_package).map_err(|_| AccountError::Format)?
        }
        BasicIdentity::MarmotTransport => {
            let message = MlsMessageIn::tls_deserialize_exact(key_package)
                .map_err(|_| AccountError::Format)?;
            let MlsMessageBodyIn::KeyPackage(package) = message.extract() else {
                return Err(AccountError::Format);
            };
            package
        }
    };
    let package = wire
        .validate(provider.crypto(), ProtocolVersion::Mls10)
        .map_err(|_| AccountError::Authentication)?;
    let expected = match identity {
        BasicIdentity::Device => device,
        BasicIdentity::MarmotTransport => active.npub,
    };
    if package.ciphersuite() != Profile::Native.suite()
        || package.leaf_node().credential().serialized_content() != expected
    {
        return Err(AccountError::Authentication);
    }
    Ok(Binding {
        version: PROFILE_VERSION,
        checkpoint,
        device,
        identity,
        package: digest(key_package),
        signature_key: digest(package.leaf_node().signature_key().as_slice()),
    })
}

impl LeafAttestation {
    pub fn issue(
        checkpoint: Checkpoint,
        device: &HybridSecret,
        identity: BasicIdentity,
        key_package: &[u8],
        ledger: &Ledger,
    ) -> Result<Self, AccountError> {
        let binding = inspect(
            checkpoint,
            device.public_key().fingerprint(b"device-id")?,
            identity,
            key_package,
            ledger,
        )?;
        let proof = device.sign(&statement(b"native-key-package", &binding)?)?;
        Ok(Self { binding, proof })
    }

    pub fn verify(
        &self,
        trusted: Checkpoint,
        key_package: &[u8],
        ledger: &Ledger,
    ) -> Result<AuthorizedLeaf, AccountError> {
        if self.binding.checkpoint != trusted || self.binding.version != PROFILE_VERSION {
            return Err(AccountError::Checkpoint);
        }
        let binding = inspect(
            trusted,
            self.binding.device,
            self.binding.identity,
            key_package,
            ledger,
        )?;
        if self.binding.package != binding.package
            || self.binding.signature_key != binding.signature_key
        {
            return Err(AccountError::Authentication);
        }
        let active = ledger.extends(trusted)?;
        let device = active
            .devices
            .get(&binding.device)
            .ok_or(AccountError::Authority)?;
        device
            .key
            .verify(&statement(b"native-key-package", &binding)?, &self.proof)?;
        Ok(AuthorizedLeaf {
            checkpoint: trusted,
            device: binding.device,
            signing_key: binding.signature_key,
            package: binding.package,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlKind {
    Welcome,
    Proposal,
    Commit,
}

/// This context comes from the current group state and decoded MLS message.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ControlContext {
    pub group: Digest,
    pub epoch: u64,
    pub kind: ControlKind,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Operation {
    version: u8,
    checkpoint: Checkpoint,
    device: Digest,
    context: ControlContext,
    signer: Digest,
    message: Digest,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ControlAuthorization {
    operation: Operation,
    proof: HybridSignature,
}

impl AuthorizedLeaf {
    fn operation(
        &self,
        trusted: Checkpoint,
        ledger: &Ledger,
        context: ControlContext,
        mls_message: &[u8],
    ) -> Result<Operation, AccountError> {
        let current = ledger.extends(trusted)?;
        if current.checkpoint != trusted
            || trusted.account != self.checkpoint.account
            || ledger.extends(self.checkpoint).is_err()
        {
            return Err(AccountError::Checkpoint);
        }
        if !current.devices.contains_key(&self.device) {
            return Err(AccountError::Authority);
        }
        Ok(Operation {
            version: PROFILE_VERSION,
            checkpoint: trusted,
            device: self.device,
            context,
            signer: self.signing_key,
            message: digest(mls_message),
        })
    }

    pub fn authorize_control(
        &self,
        trusted: Checkpoint,
        ledger: &Ledger,
        device: &HybridSecret,
        context: ControlContext,
        mls_message: &[u8],
    ) -> Result<ControlAuthorization, AccountError> {
        if device.public_key().fingerprint(b"device-id")? != self.device {
            return Err(AccountError::Authority);
        }
        let operation = self.operation(trusted, ledger, context, mls_message)?;
        let proof = device.sign(&statement(b"native-mls-control", &operation)?)?;
        Ok(ControlAuthorization { operation, proof })
    }

    pub fn verify_control(
        &self,
        authorization: &ControlAuthorization,
        trusted: Checkpoint,
        ledger: &Ledger,
        context: ControlContext,
        mls_message: &[u8],
        authenticated_mls_signer: &[u8],
    ) -> Result<(), AccountError> {
        if !self.matches_mls_signer(authenticated_mls_signer) {
            return Err(AccountError::Authentication);
        }
        let operation = self.operation(trusted, ledger, context, mls_message)?;
        if authorization.operation != operation {
            return Err(AccountError::Authentication);
        }
        let active = ledger.extends(trusted)?;
        let device = active
            .devices
            .get(&self.device)
            .ok_or(AccountError::Authority)?;
        device.key.verify(
            &statement(b"native-mls-control", &operation)?,
            &authorization.proof,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::{
        pairing::PreparedLeaf,
        registry::{Authority, Change, Device, DeviceRole},
    };

    #[test]
    fn exact_package_and_current_device_are_mandatory_even_with_the_same_npub() {
        let root = HybridSecret::generate().unwrap();
        let owner = HybridSecret::generate().unwrap();
        let peer = HybridSecret::generate().unwrap();
        let mut ledger = Ledger::new(
            &root,
            [21; 32],
            Device {
                label: "Owner".into(),
                key: owner.public_key().clone(),
                role: DeviceRole::Manager,
            },
        )
        .unwrap();
        let attached = ledger
            .propose(
                Change::Add(Device {
                    label: "Peer".into(),
                    key: peer.public_key().clone(),
                    role: DeviceRole::Member,
                }),
                Authority::Root,
                &root,
                None,
            )
            .unwrap();
        ledger.observe(attached).unwrap();
        let trusted = ledger.state().unwrap().checkpoint;
        let leaf = PreparedLeaf::generate(&peer)
            .unwrap()
            .key_package()
            .unwrap();
        let attestation =
            LeafAttestation::issue(trusted, &peer, BasicIdentity::Device, &leaf, &ledger).unwrap();
        let result = attestation.verify(trusted, &leaf, &ledger).unwrap();
        assert_eq!(result.account(), trusted.account);
        assert_eq!(
            result.device(),
            peer.public_key().fingerprint(b"device-id").unwrap()
        );
        let provider = OpenMlsRustCrypto::default();
        let package = KeyPackageIn::tls_deserialize_exact(&leaf)
            .unwrap()
            .validate(provider.crypto(), ProtocolVersion::Mls10)
            .unwrap();
        let leaf_signer = package.leaf_node().signature_key().as_slice();
        let context = ControlContext {
            group: [38; 32],
            epoch: 5,
            kind: ControlKind::Commit,
        };
        let proof = result
            .authorize_control(trusted, &ledger, &peer, context, b"authenticated commit")
            .unwrap();
        assert!(
            result
                .verify_control(
                    &proof,
                    trusted,
                    &ledger,
                    context,
                    b"authenticated commit",
                    leaf_signer
                )
                .is_ok()
        );
        assert!(
            result
                .verify_control(
                    &proof,
                    trusted,
                    &ledger,
                    context,
                    b"replaced commit",
                    leaf_signer
                )
                .is_err()
        );
        assert!(
            result
                .verify_control(
                    &proof,
                    trusted,
                    &ledger,
                    ControlContext {
                        epoch: 6,
                        ..context
                    },
                    b"authenticated commit",
                    leaf_signer,
                )
                .is_err()
        );
        let replaced = PreparedLeaf::generate(&peer)
            .unwrap()
            .key_package()
            .unwrap();
        assert!(attestation.verify(trusted, &replaced, &ledger).is_err());
        assert!(
            LeafAttestation::issue(trusted, &owner, BasicIdentity::Device, &leaf, &ledger).is_err()
        );
        let revoke = ledger
            .propose(
                Change::Revoke(result.device()),
                Authority::Root,
                &root,
                None,
            )
            .unwrap();
        ledger.observe(revoke).unwrap();
        assert!(attestation.verify(trusted, &leaf, &ledger).is_err());
    }
}
