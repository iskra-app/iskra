use openmls::prelude::*;
use openmls_basic_credential::SignatureKeyPair;
use openmls_rust_crypto::OpenMlsRustCrypto;
use openmls_traits::OpenMlsProvider;
use serde::{Deserialize, Serialize};
use tls_codec::Deserialize as _;
use zeroize::Zeroizing;

use crate::Profile;

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum MlsFailure {
    #[error("could not restore MLS state")]
    State,
    #[error("MLS operation failed")]
    Operation,
    #[error("invalid MLS application message")]
    InvalidMessage,
}

const SNAPSHOT_VERSION: u32 = 1;

pub struct Endpoint {
    provider: OpenMlsRustCrypto,
    signer: SignatureKeyPair,
    group: MlsGroup,
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    version: u32,
    group: GroupId,
    signer: Option<SignatureKeyPair>,
    values: Vec<(Vec<u8>, Vec<u8>)>,
}

#[derive(Serialize)]
struct SnapshotRef<'a> {
    version: u32,
    group: &'a GroupId,
    signer: &'a SignatureKeyPair,
    values: Vec<(&'a [u8], &'a [u8])>,
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        use zeroize::Zeroize as _;
        for (key, value) in &mut self.values {
            key.zeroize();
            value.zeroize();
        }
    }
}

impl Endpoint {
    /// A pair of independently generated local members. No account keys are imported.
    pub fn fixture_pair(profile: Profile) -> Result<(Self, Self), MlsFailure> {
        let initiator = OpenMlsRustCrypto::default();
        let recipient = OpenMlsRustCrypto::default();
        let suite = profile.suite();
        let (alice, alice_credential) = fixture_identity(b"fixture-alice", suite)?;
        let (bob, bob_credential) = fixture_identity(b"fixture-bob", suite)?;
        let config = MlsGroupCreateConfig::builder()
            .ciphersuite(suite)
            .use_ratchet_tree_extension(true)
            .build();
        let mut group = MlsGroup::new(&initiator, &alice, &config, alice_credential)
            .map_err(|_| MlsFailure::Operation)?;
        let bundle = KeyPackage::builder()
            .build(suite, &recipient, &bob, bob_credential)
            .map_err(|_| MlsFailure::Operation)?;
        let (_, welcome, _) = group
            .add_members(&initiator, &alice, &[bundle.key_package().clone()])
            .map_err(|_| MlsFailure::Operation)?;
        group
            .merge_pending_commit(&initiator)
            .map_err(|_| MlsFailure::Operation)?;
        let bytes = welcome.to_bytes().map_err(|_| MlsFailure::Operation)?;
        let message =
            MlsMessageIn::tls_deserialize_exact(&bytes).map_err(|_| MlsFailure::Operation)?;
        let MlsMessageBodyIn::Welcome(welcome) = message.extract() else {
            return Err(MlsFailure::Operation);
        };
        if welcome.ciphersuite() != suite {
            return Err(MlsFailure::Operation);
        }
        let peer = StagedWelcome::new_from_welcome(
            &recipient,
            &MlsGroupJoinConfig::default(),
            welcome,
            None,
        )
        .map_err(|_| MlsFailure::Operation)?
        .into_group(&recipient)
        .map_err(|_| MlsFailure::Operation)?;
        Ok((
            Self {
                provider: initiator,
                signer: alice,
                group,
            },
            Self {
                provider: recipient,
                signer: bob,
                group: peer,
            },
        ))
    }

    pub fn send(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, MlsFailure> {
        self.group
            .create_message(&self.provider, &self.signer, plaintext)
            .map_err(|_| MlsFailure::Operation)?
            .to_bytes()
            .map_err(|_| MlsFailure::Operation)
    }

    pub fn receive(&mut self, wire: &[u8]) -> Result<Vec<u8>, MlsFailure> {
        let message =
            MlsMessageIn::tls_deserialize_exact(wire).map_err(|_| MlsFailure::InvalidMessage)?;
        let protocol = message
            .try_into_protocol_message()
            .map_err(|_| MlsFailure::InvalidMessage)?;
        if protocol.content_type() != ContentType::Application {
            return Err(MlsFailure::InvalidMessage);
        }
        let message = self
            .group
            .process_message(&self.provider, protocol)
            .map_err(|_| MlsFailure::InvalidMessage)?;
        let ProcessedMessageContent::ApplicationMessage(content) = message.into_content() else {
            return Err(MlsFailure::InvalidMessage);
        };
        Ok(content.into_bytes())
    }

    pub fn snapshot(&self) -> Result<Zeroizing<Vec<u8>>, MlsFailure> {
        let values = self
            .provider
            .storage()
            .values
            .read()
            .map_err(|_| MlsFailure::State)?;
        let mut values: Vec<_> = values
            .iter()
            .map(|(key, value)| (key.as_slice(), value.as_slice()))
            .collect();
        values.sort_unstable_by(|left, right| left.0.cmp(right.0));
        let snapshot = SnapshotRef {
            version: SNAPSHOT_VERSION,
            group: self.group.group_id(),
            signer: &self.signer,
            values,
        };
        serde_json::to_vec(&snapshot)
            .map(Zeroizing::new)
            .map_err(|_| MlsFailure::State)
    }

    pub fn restore(bytes: &[u8], profile: Profile) -> Result<Self, MlsFailure> {
        let mut snapshot: Snapshot =
            serde_json::from_slice(bytes).map_err(|_| MlsFailure::State)?;
        if snapshot.version != SNAPSHOT_VERSION {
            return Err(MlsFailure::State);
        }
        let provider = OpenMlsRustCrypto::default();
        *provider
            .storage()
            .values
            .write()
            .map_err(|_| MlsFailure::State)? =
            std::mem::take(&mut snapshot.values).into_iter().collect();
        let group = MlsGroup::load(provider.storage(), &snapshot.group)
            .map_err(|_| MlsFailure::State)?
            .ok_or(MlsFailure::State)?;
        if group.ciphersuite() != profile.suite() {
            return Err(MlsFailure::State);
        }
        let signer = snapshot.signer.take().ok_or(MlsFailure::State)?;
        Ok(Self {
            provider,
            signer,
            group,
        })
    }
}

fn fixture_identity(
    name: &[u8],
    suite: Ciphersuite,
) -> Result<(SignatureKeyPair, CredentialWithKey), MlsFailure> {
    let signer =
        SignatureKeyPair::new(suite.signature_algorithm()).map_err(|_| MlsFailure::Operation)?;
    let credential = CredentialWithKey {
        credential: BasicCredential::new(name.to_vec()).into(),
        signature_key: signer.to_public_vec().into(),
    };
    Ok((signer, credential))
}
