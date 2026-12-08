//! Native direct-room establishment and ingress from verified MLS application
//! messages. The SDK supplies authorizations verified against its current
//! account checkpoints and commits the resulting state transactionally.

use openmls::prelude::*;
use openmls_basic_credential::SignatureKeyPair;
use openmls_rust_crypto::OpenMlsRustCrypto;
use openmls_traits::{OpenMlsProvider, storage::StorageProvider};
use serde::{Deserialize, Serialize};
use tls_codec::Deserialize as _;
use zeroize::{Zeroize, Zeroizing};

use crate::{
    Profile,
    accounts::{
        HybridSecret,
        native_leaf::{AuthorizedLeaf, ControlAuthorization, ControlContext, ControlKind},
        pairing::PreparedLeaf,
        registry::Ledger,
    },
    messages::{ActorId, ConversationId, VerifiedSender},
};

#[path = "native_group.rs"]
pub mod group;

const STATE_VERSION: u8 = 1;
const MAX_MLS_MESSAGE: usize = 256 * 1024;
const MAX_KEY_PACKAGE: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NativeMlsError {
    #[error("native MLS state is invalid")]
    State,
    #[error("native MLS operation failed")]
    Mls,
    #[error("native MLS frame is malformed")]
    Frame,
    #[error("native MLS profile or epoch does not match")]
    Policy,
    #[error("native MLS leaf lacks current authorization")]
    Authority,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    version: u8,
    group: GroupId,
    signer: Option<SignatureKeyPair>,
    values: Vec<(Vec<u8>, Vec<u8>)>,
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        for (key, value) in &mut self.values {
            key.zeroize();
            value.zeroize();
        }
    }
}

#[derive(Serialize)]
struct SnapshotRef<'a> {
    version: u8,
    group: &'a GroupId,
    signer: &'a SignatureKeyPair,
    values: Vec<(&'a [u8], &'a [u8])>,
}

pub struct NativeMls {
    provider: OpenMlsRustCrypto,
    signer: SignatureKeyPair,
    group: MlsGroup,
}

/// Opaque proof of content authentication. Raw bytes alone cannot construct
/// this value. The member key is resolved after successful MLS processing.
pub struct VerifiedIngress {
    sender: VerifiedSender,
    payload: Zeroizing<Vec<u8>>,
}

pub struct AuthorizedWelcome<'a> {
    pub room: ConversationId,
    pub bytes: &'a [u8],
    pub authorization: &'a ControlAuthorization,
    pub inviter_ledger: &'a Ledger,
}

impl VerifiedIngress {
    pub fn projection_input(&self) -> (VerifiedSender, &[u8]) {
        (self.sender, &self.payload)
    }
}

fn native_key_package(
    provider: &OpenMlsRustCrypto,
    bytes: &[u8],
    permit: &AuthorizedLeaf,
) -> Result<KeyPackage, NativeMlsError> {
    if bytes.len() > MAX_KEY_PACKAGE {
        return Err(NativeMlsError::Frame);
    }
    if !permit.matches_key_package(bytes) {
        return Err(NativeMlsError::Authority);
    }
    let package = KeyPackageIn::tls_deserialize_exact(bytes)
        .and_then(|input| {
            input
                .validate(provider.crypto(), ProtocolVersion::Mls10)
                .map_err(|_| tls_codec::Error::DecodingError("invalid native KeyPackage".into()))
        })
        .map_err(|_| NativeMlsError::Frame)?;
    if package.ciphersuite() != Profile::Native.suite() {
        return Err(NativeMlsError::Policy);
    }
    if !check_leaf(package.leaf_node(), permit) {
        return Err(NativeMlsError::Authority);
    }
    Ok(package)
}

fn check_leaf(leaf: &LeafNode, permit: &AuthorizedLeaf) -> bool {
    leaf.credential().serialized_content() == permit.device()
        && permit.matches_mls_signer(leaf.signature_key().as_slice())
}

fn check_member(member: &Member, permit: &AuthorizedLeaf) -> bool {
    member.credential.serialized_content() == permit.device()
        && permit.matches_mls_signer(&member.signature_key)
}

impl NativeMls {
    /// Create a new direct room with two independently attested native leaves.
    /// Returns the active local state and an MLS Welcome for the admitted peer.
    pub fn create_direct(
        prepared: PreparedLeaf,
        local: &AuthorizedLeaf,
        peer_package: &[u8],
        peer: &AuthorizedLeaf,
    ) -> Result<(Self, Vec<u8>), NativeMlsError> {
        if local.account() == peer.account() {
            return Err(NativeMlsError::Authority);
        }
        let provider = OpenMlsRustCrypto::default();
        let local_wire = prepared.key_package().map_err(|_| NativeMlsError::State)?;
        let package = native_key_package(&provider, &local_wire, local)?;
        let peer_package = native_key_package(&provider, peer_package, peer)?;
        let (_, signer) = prepared.into_mls();
        let config = MlsGroupCreateConfig::builder()
            .ciphersuite(Profile::Native.suite())
            .use_ratchet_tree_extension(true)
            .build();
        let credential = CredentialWithKey {
            credential: package.leaf_node().credential().clone(),
            signature_key: signer.to_public_vec().into(),
        };
        let mut group = MlsGroup::new(&provider, &signer, &config, credential)
            .map_err(|_| NativeMlsError::Mls)?;
        let (_, welcome, _) = group
            .add_members(&provider, &signer, &[peer_package])
            .map_err(|_| NativeMlsError::Mls)?;
        group
            .merge_pending_commit(&provider)
            .map_err(|_| NativeMlsError::Mls)?;
        let out = Self {
            provider,
            signer,
            group,
        };
        out.validate_direct(local, peer)?;
        let wire = welcome.to_bytes().map_err(|_| NativeMlsError::Mls)?;
        Ok((out, wire))
    }

    /// Accept a native Welcome for this exact device's prepared package.
    /// Both leaves in the Welcome are matched to the given authorizations.
    pub fn join_direct(
        prepared: PreparedLeaf,
        local: &AuthorizedLeaf,
        peer: &AuthorizedLeaf,
        invitation: AuthorizedWelcome<'_>,
    ) -> Result<Self, NativeMlsError> {
        if local.account() == peer.account() {
            return Err(NativeMlsError::Authority);
        }
        if invitation.bytes.len() > MAX_MLS_MESSAGE {
            return Err(NativeMlsError::Frame);
        }
        let provider = OpenMlsRustCrypto::default();
        let bytes = prepared.key_package().map_err(|_| NativeMlsError::State)?;
        native_key_package(&provider, &bytes, local)?;
        let (package, signer) = prepared.into_mls();
        let package_ref = package
            .key_package()
            .hash_ref(provider.crypto())
            .map_err(|_| NativeMlsError::Mls)?;
        provider
            .storage()
            .write_key_package(&package_ref, &package)
            .map_err(|_| NativeMlsError::State)?;
        let message = MlsMessageIn::tls_deserialize_exact(invitation.bytes)
            .map_err(|_| NativeMlsError::Frame)?;
        let MlsMessageBodyIn::Welcome(welcome) = message.extract() else {
            return Err(NativeMlsError::Frame);
        };
        if welcome.ciphersuite() != Profile::Native.suite() {
            return Err(NativeMlsError::Policy);
        }
        let staged = StagedWelcome::new_from_welcome(
            &provider,
            &MlsGroupJoinConfig::default(),
            welcome,
            None,
        )
        .map_err(|_| NativeMlsError::Mls)?;
        let context = staged.group_context();
        let room = ConversationId::from_mls_group(Profile::Native, context.group_id().as_slice());
        if room != invitation.room {
            return Err(NativeMlsError::Policy);
        }
        let inviter = staged
            .welcome_sender()
            .map_err(|_| NativeMlsError::Authority)?;
        if staged.welcome_sender_index() == staged.own_leaf_index() || !check_leaf(inviter, peer) {
            return Err(NativeMlsError::Authority);
        }
        peer.verify_control(
            invitation.authorization,
            peer.checkpoint(),
            invitation.inviter_ledger,
            ControlContext {
                group: room.0,
                epoch: context.epoch().as_u64(),
                kind: ControlKind::Welcome,
            },
            invitation.bytes,
            inviter.signature_key().as_slice(),
        )
        .map_err(|_| NativeMlsError::Authority)?;
        let group = staged
            .into_group(&provider)
            .map_err(|_| NativeMlsError::Mls)?;
        let out = Self {
            provider,
            signer,
            group,
        };
        out.validate_direct(local, peer)?;
        Ok(out)
    }

    fn welcome_context(&self) -> ControlContext {
        ControlContext {
            group: self.conversation().0,
            epoch: self.group.epoch().as_u64(),
            kind: ControlKind::Welcome,
        }
    }

    pub fn authorize_welcome(
        &self,
        local: &AuthorizedLeaf,
        ledger: &Ledger,
        device: &HybridSecret,
        wire: &[u8],
    ) -> Result<ControlAuthorization, NativeMlsError> {
        if !local.matches_mls_signer(&self.signer.to_public_vec()) {
            return Err(NativeMlsError::Authority);
        }
        local
            .authorize_control(
                local.checkpoint(),
                ledger,
                device,
                self.welcome_context(),
                wire,
            )
            .map_err(|_| NativeMlsError::Authority)
    }

    pub fn conversation(&self) -> ConversationId {
        ConversationId::from_mls_group(Profile::Native, self.group.group_id().as_slice())
    }

    pub fn validate_direct(
        &self,
        local: &AuthorizedLeaf,
        peer: &AuthorizedLeaf,
    ) -> Result<(), NativeMlsError> {
        let mut members = self.group.members();
        let mut valid = 0;
        for member in members.by_ref() {
            let permit = if member.index == self.group.own_leaf_index() {
                local
            } else {
                peer
            };
            if !check_member(&member, permit) {
                return Err(NativeMlsError::Authority);
            }
            valid += 1;
        }
        if valid != 2 || !local.matches_mls_signer(&self.signer.to_public_vec()) {
            return Err(NativeMlsError::Authority);
        }
        Ok(())
    }

    pub fn encrypt(
        &mut self,
        local: &AuthorizedLeaf,
        peer: &AuthorizedLeaf,
        payload: &[u8],
    ) -> Result<Vec<u8>, NativeMlsError> {
        self.validate_direct(local, peer)?;
        if payload.len() > MAX_MLS_MESSAGE / 2 {
            return Err(NativeMlsError::Frame);
        }
        self.group
            .create_message(&self.provider, &self.signer, payload)
            .map_err(|_| NativeMlsError::Mls)?
            .to_bytes()
            .map_err(|_| NativeMlsError::Mls)
    }

    /// Reject the wrong room/profile/epoch and any leaf whose actual MLS
    /// signing key does not match the currently authorized account device.
    /// On any error, discard this in-memory state and keep the last snapshot.
    pub fn receive(
        &mut self,
        local: &AuthorizedLeaf,
        peer: &AuthorizedLeaf,
        wire: &[u8],
    ) -> Result<VerifiedIngress, NativeMlsError> {
        self.validate_direct(local, peer)?;
        if wire.len() > MAX_MLS_MESSAGE {
            return Err(NativeMlsError::Frame);
        }
        let message =
            MlsMessageIn::tls_deserialize_exact(wire).map_err(|_| NativeMlsError::Frame)?;
        let protocol = message
            .try_into_protocol_message()
            .map_err(|_| NativeMlsError::Frame)?;
        if protocol.content_type() != ContentType::Application {
            return Err(NativeMlsError::Frame);
        }
        let processed = self
            .group
            .process_message(&self.provider, protocol)
            .map_err(|_| NativeMlsError::Mls)?;
        if processed.epoch() != self.group.epoch() || processed.group_id() != self.group.group_id()
        {
            return Err(NativeMlsError::Policy);
        }
        let Sender::Member(index) = processed.sender() else {
            return Err(NativeMlsError::Authority);
        };
        if *index == self.group.own_leaf_index() {
            return Err(NativeMlsError::Authority);
        }
        let member = self
            .group
            .members()
            .find(|member| member.index == *index)
            .ok_or(NativeMlsError::Authority)?;
        if !check_member(&member, peer) || &member.credential != processed.credential() {
            return Err(NativeMlsError::Authority);
        }
        let ProcessedMessageContent::ApplicationMessage(payload) = processed.into_content() else {
            return Err(NativeMlsError::Frame);
        };
        let sender = VerifiedSender::from_mls_member(self.conversation(), ActorId(peer.account()));
        Ok(VerifiedIngress {
            sender,
            payload: Zeroizing::new(payload.into_bytes()),
        })
    }

    pub fn snapshot(&self) -> Result<Zeroizing<Vec<u8>>, NativeMlsError> {
        let values = self
            .provider
            .storage()
            .values
            .read()
            .map_err(|_| NativeMlsError::State)?;
        let mut values: Vec<_> = values
            .iter()
            .map(|(key, value)| (key.as_slice(), value.as_slice()))
            .collect();
        values.sort_unstable_by(|left, right| left.0.cmp(right.0));
        serde_json::to_vec(&SnapshotRef {
            version: STATE_VERSION,
            group: self.group.group_id(),
            signer: &self.signer,
            values,
        })
        .map(Zeroizing::new)
        .map_err(|_| NativeMlsError::State)
    }

    /// Present only authenticated local storage. Stored MLS secrets never
    /// belong in a recovery kit or cross-device snapshot.
    pub fn restore(bytes: &[u8]) -> Result<Self, NativeMlsError> {
        let mut snapshot: Snapshot =
            serde_json::from_slice(bytes).map_err(|_| NativeMlsError::State)?;
        if snapshot.version != STATE_VERSION {
            return Err(NativeMlsError::State);
        }
        let provider = OpenMlsRustCrypto::default();
        *provider
            .storage()
            .values
            .write()
            .map_err(|_| NativeMlsError::State)? =
            std::mem::take(&mut snapshot.values).into_iter().collect();
        let group = MlsGroup::load(provider.storage(), &snapshot.group)
            .map_err(|_| NativeMlsError::State)?
            .ok_or(NativeMlsError::State)?;
        if group.ciphersuite() != Profile::Native.suite() {
            return Err(NativeMlsError::Policy);
        }
        let signer = snapshot.signer.take().ok_or(NativeMlsError::State)?;
        Ok(Self {
            provider,
            signer,
            group,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::{
        native_leaf::{BasicIdentity, LeafAttestation},
        registry::{Device, DeviceRole},
    };

    struct MemberFixture {
        device: HybridSecret,
        ledger: Ledger,
        prepared: PreparedLeaf,
        package: Vec<u8>,
        permit: AuthorizedLeaf,
    }

    impl MemberFixture {
        fn new(name: &str, npub: [u8; 32]) -> Self {
            let root = HybridSecret::generate().unwrap();
            let device = HybridSecret::generate().unwrap();
            let ledger = Ledger::new(
                &root,
                npub,
                Device {
                    label: name.into(),
                    key: device.public_key().clone(),
                    role: DeviceRole::Manager,
                },
            )
            .unwrap();
            let prepared = PreparedLeaf::generate(&device).unwrap();
            let package = prepared.key_package().unwrap();
            let head = ledger.state().unwrap().checkpoint;
            let permit =
                LeafAttestation::issue(head, &device, BasicIdentity::Device, &package, &ledger)
                    .unwrap()
                    .verify(head, &package, &ledger)
                    .unwrap();
            Self {
                device,
                ledger,
                prepared,
                package,
                permit,
            }
        }
    }

    #[test]
    fn welcome_requires_the_verified_group_info_signer() {
        let creator = MemberFixture::new("creator", [31; 32]);
        let joiner = MemberFixture::new("joiner", [32; 32]);
        let other = MemberFixture::new("other", [33; 32]);
        let (active, bytes) = NativeMls::create_direct(
            creator.prepared,
            &creator.permit,
            &joiner.package,
            &joiner.permit,
        )
        .unwrap();

        // A completely valid Device proof over the exact bytes from a second
        // account cannot replace the leaf that signed MLS GroupInfo.
        let substitute = other
            .permit
            .authorize_control(
                other.permit.checkpoint(),
                &other.ledger,
                &other.device,
                active.welcome_context(),
                &bytes,
            )
            .unwrap();
        let outcome = NativeMls::join_direct(
            joiner.prepared,
            &joiner.permit,
            &other.permit,
            AuthorizedWelcome {
                room: active.conversation(),
                bytes: &bytes,
                authorization: &substitute,
                inviter_ledger: &other.ledger,
            },
        );
        assert!(matches!(outcome, Err(NativeMlsError::Authority)));
    }
}
