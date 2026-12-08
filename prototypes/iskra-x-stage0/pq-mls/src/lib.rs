//! Local OpenMLS lifecycle probe for the draft-08 native candidate.
//! Basic credentials label fixture actors. They do not model Iskra Root trust.

use openmls::prelude::*;
use openmls_basic_credential::SignatureKeyPair;
use openmls_rust_crypto::OpenMlsRustCrypto;
use openmls_traits::OpenMlsProvider;
use tls_codec::Deserialize as _;

const NATIVE: Ciphersuite = Ciphersuite::MLS_128_MLKEM768X25519_CHACHA20POLY1305_SHA384_MLDSA44;
const CLASSICAL: Ciphersuite = Ciphersuite::MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519;

#[derive(Debug, PartialEq, Eq)]
enum AdmissionError {
    InvalidWire,
    InvalidKeyPackage,
    WrongSuite,
}

struct Actor {
    provider: OpenMlsRustCrypto,
    signer: SignatureKeyPair,
    credential: CredentialWithKey,
}

impl Actor {
    fn new(name: &[u8], suite: Ciphersuite) -> Self {
        let signer = SignatureKeyPair::new(suite.signature_algorithm()).unwrap();
        let credential = CredentialWithKey {
            credential: BasicCredential::new(name.to_vec()).into(),
            signature_key: signer.to_public_vec().into(),
        };
        Self {
            provider: OpenMlsRustCrypto::default(),
            signer,
            credential,
        }
    }

    fn group(&self, suite: Ciphersuite) -> MlsGroup {
        let config = MlsGroupCreateConfig::builder()
            .ciphersuite(suite)
            .use_ratchet_tree_extension(true)
            .build();
        MlsGroup::new(
            &self.provider,
            &self.signer,
            &config,
            self.credential.clone(),
        )
        .unwrap()
    }

    fn key_package_wire(&self, suite: Ciphersuite) -> Vec<u8> {
        let bundle = KeyPackage::builder()
            .build(suite, &self.provider, &self.signer, self.credential.clone())
            .unwrap();
        MlsMessageOut::from(bundle.key_package().clone())
            .to_bytes()
            .unwrap()
    }

    fn accept_key_package(&self, bytes: &[u8]) -> Result<KeyPackage, AdmissionError> {
        let message =
            MlsMessageIn::tls_deserialize_exact(bytes).map_err(|_| AdmissionError::InvalidWire)?;
        let MlsMessageBodyIn::KeyPackage(package) = message.extract() else {
            return Err(AdmissionError::InvalidWire);
        };
        let package = package
            .validate(self.provider.crypto(), ProtocolVersion::Mls10)
            .map_err(|_| AdmissionError::InvalidKeyPackage)?;
        if package.ciphersuite() != NATIVE {
            return Err(AdmissionError::WrongSuite);
        }
        Ok(package)
    }

    fn accept_welcome(&self, bytes: &[u8]) -> Result<Welcome, AdmissionError> {
        let message =
            MlsMessageIn::tls_deserialize_exact(bytes).map_err(|_| AdmissionError::InvalidWire)?;
        let MlsMessageBodyIn::Welcome(welcome) = message.extract() else {
            return Err(AdmissionError::InvalidWire);
        };
        if welcome.ciphersuite() != NATIVE {
            return Err(AdmissionError::WrongSuite);
        }
        Ok(welcome)
    }

    fn join(&self, message: MlsMessageOut) -> MlsGroup {
        let welcome = self.accept_welcome(&message.to_bytes().unwrap()).unwrap();
        StagedWelcome::new_from_welcome(
            &self.provider,
            &MlsGroupJoinConfig::default(),
            welcome,
            None,
        )
        .unwrap()
        .into_group(&self.provider)
        .unwrap()
    }

    fn merge(&self, group: &mut MlsGroup, message: MlsMessageOut) {
        let processed = group
            .process_message(&self.provider, decode(message))
            .unwrap();
        let ProcessedMessageContent::StagedCommitMessage(commit) = processed.into_content() else {
            panic!("expected a staged commit");
        };
        group.merge_staged_commit(&self.provider, *commit).unwrap();
    }

    fn receive(&self, group: &mut MlsGroup, message: MlsMessageOut, expected: &[u8]) {
        let processed = group
            .process_message(&self.provider, decode(message))
            .unwrap();
        let ProcessedMessageContent::ApplicationMessage(content) = processed.into_content() else {
            panic!("expected an application message");
        };
        assert_eq!(content.into_bytes(), expected);
    }
}

fn decode(message: MlsMessageOut) -> ProtocolMessage {
    MlsMessageIn::tls_deserialize_exact(message.to_bytes().unwrap())
        .unwrap()
        .try_into_protocol_message()
        .unwrap()
}

/// One group and three separate stores, with explicit removal and rejoin.
#[cfg_attr(target_arch = "wasm32", wasm_bindgen::prelude::wasm_bindgen)]
pub fn run_lifecycle() {
    assert_eq!(u16::from(NATIVE), 0x0020);
    let alice = Actor::new(b"fixture-alice", NATIVE);
    let bob = Actor::new(b"fixture-bob", NATIVE);
    let cara = Actor::new(b"fixture-cara", NATIVE);
    let mut group = alice.group(NATIVE);
    let packages = [&bob, &cara].map(|actor| {
        alice
            .accept_key_package(&actor.key_package_wire(NATIVE))
            .unwrap()
    });
    let (_, welcome, _) = group
        .add_members(&alice.provider, &alice.signer, &packages)
        .unwrap();
    group.merge_pending_commit(&alice.provider).unwrap();
    let mut other = bob.join(welcome.clone());
    let mut removed = cara.join(welcome);
    assert_eq!(group.ciphersuite(), NATIVE);
    assert_eq!(group.epoch(), other.epoch());
    let first = group
        .create_message(&alice.provider, &alice.signer, b"welcome to the fixture")
        .unwrap();
    bob.receive(&mut other, first.clone(), b"welcome to the fixture");
    cara.receive(&mut removed, first, b"welcome to the fixture");

    let epoch = group.epoch();
    let update = group
        .self_update(
            &alice.provider,
            &alice.signer,
            LeafNodeParameters::default(),
        )
        .unwrap()
        .into_commit();
    group.merge_pending_commit(&alice.provider).unwrap();
    bob.merge(&mut other, update.clone());
    cara.merge(&mut removed, update);
    assert_ne!(group.epoch(), epoch);
    assert_eq!(group.epoch(), other.epoch());
    assert_eq!(group.epoch(), removed.epoch());

    let to_remove = removed.own_leaf_index();
    let (commit, _, _) = group
        .remove_members(&alice.provider, &alice.signer, &[to_remove])
        .unwrap();
    group.merge_pending_commit(&alice.provider).unwrap();
    bob.merge(&mut other, commit.clone());
    cara.merge(&mut removed, commit);
    assert!(!removed.is_active());
    let next = other
        .create_message(&bob.provider, &bob.signer, b"after the removal")
        .unwrap();
    alice.receive(&mut group, next.clone(), b"after the removal");
    assert!(
        removed
            .process_message(&cara.provider, decode(next))
            .is_err()
    );

    let returning = Actor::new(b"fixture-cara-returning", NATIVE);
    let package = alice
        .accept_key_package(&returning.key_package_wire(NATIVE))
        .unwrap();
    let (commit, welcome, _) = group
        .add_members(&alice.provider, &alice.signer, &[package])
        .unwrap();
    group.merge_pending_commit(&alice.provider).unwrap();
    bob.merge(&mut other, commit);
    let mut rejoined = returning.join(welcome);
    assert_eq!(rejoined.epoch(), group.epoch());
    let next = group
        .create_message(&alice.provider, &alice.signer, b"after the new welcome")
        .unwrap();
    returning.receive(&mut rejoined, next, b"after the new welcome");
}

/// Valid classical inputs and a modified native KeyPackage are refused at entry.
#[cfg_attr(target_arch = "wasm32", wasm_bindgen::prelude::wasm_bindgen)]
pub fn run_admission_checks() {
    let native = Actor::new(b"fixture-native", NATIVE);
    let classical = Actor::new(b"fixture-standard", CLASSICAL);
    let standard_joiner = Actor::new(b"fixture-standard-joiner", CLASSICAL);
    let native_group = native.group(NATIVE);
    let initial_epoch = native_group.epoch();
    let classical_wire = standard_joiner.key_package_wire(CLASSICAL);
    assert_eq!(
        native.accept_key_package(&classical_wire).unwrap_err(),
        AdmissionError::WrongSuite
    );

    let mut standard_group = classical.group(CLASSICAL);
    let MlsMessageBodyIn::KeyPackage(classical_package) =
        MlsMessageIn::tls_deserialize_exact(classical_wire)
            .unwrap()
            .extract()
    else {
        panic!("expected a valid classical KeyPackage fixture");
    };
    let classical_package = classical_package
        .validate(classical.provider.crypto(), ProtocolVersion::Mls10)
        .unwrap();
    let (_, welcome, _) = standard_group
        .add_members(&classical.provider, &classical.signer, &[classical_package])
        .unwrap();
    assert!(matches!(
        native.accept_welcome(&welcome.to_bytes().unwrap()),
        Err(AdmissionError::WrongSuite)
    ));
    assert_eq!(native_group.epoch(), initial_epoch);
    assert_eq!(native_group.members().count(), 1);

    let peer = Actor::new(b"fixture-native-peer", NATIVE);
    let mut modified = peer.key_package_wire(NATIVE);
    *modified.last_mut().unwrap() ^= 1;
    assert_eq!(
        native.accept_key_package(&modified).unwrap_err(),
        AdmissionError::InvalidKeyPackage
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draft08_lifecycle() {
        run_lifecycle();
    }

    #[test]
    fn classical_and_modified_inputs_are_refused() {
        run_admission_checks();
    }
}
