//! Owner-authorized replacement of a locally authenticated, frozen MLS fork.
//! The evidence is a local audit record, never a proof of remote provenance.

use serde::{Deserialize, Serialize};

use crate::native_mls::{
    NativeMlsError,
    group::{GroupAnchor, NativeGroup, TrustedLeaf},
};

use super::{
    Digest, HybridSecret, HybridSignature,
    crypto::statement,
    digest,
    native_leaf::{AuthorizedLeaf, BasicIdentity, LeafAttestation},
    pairing::PreparedLeaf,
    registry::{Checkpoint, Ledger, State},
};

type Result<T> = std::result::Result<T, NativeMlsError>;

const VERSION: u8 = 1;
const DOMAIN: &[u8] = b"native-mls-fork-recovery";

/// Two distinct authenticated Commit digests from the same source epoch,
/// recorded by the local store before it erased the source MLS state.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ForkEvidence {
    source: GroupAnchor,
    epoch: u64,
    owner_floor: Checkpoint,
    contenders: [Digest; 2],
}

impl ForkEvidence {
    pub(crate) fn from_source(
        source: GroupAnchor,
        epoch: u64,
        owner_floor: Checkpoint,
        mut contenders: [Digest; 2],
    ) -> Result<Self> {
        contenders.sort_unstable();
        let out = Self {
            source,
            epoch,
            owner_floor,
            contenders,
        };
        out.validate()?;
        Ok(out)
    }

    fn validate(&self) -> Result<()> {
        if self.owner_floor.account != self.source.owner || self.contenders[0] >= self.contenders[1]
        {
            return Err(NativeMlsError::State);
        }
        Ok(())
    }

    pub fn source(&self) -> GroupAnchor {
        self.source
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn contenders(&self) -> [Digest; 2] {
        self.contenders
    }

    fn current_owner(
        &self,
        checkpoint: Checkpoint,
        ledger: &Ledger,
        device: Digest,
    ) -> Result<State> {
        self.validate()?;
        let state = ledger
            .extends(self.owner_floor)
            .map_err(|_| NativeMlsError::Authority)?;
        if state.checkpoint != checkpoint
            || checkpoint.account != self.source.owner
            || !state.devices.contains_key(&device)
        {
            return Err(NativeMlsError::Authority);
        }
        Ok(state)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RecoveryBody {
    version: u8,
    fork: ForkEvidence,
    replacement: GroupAnchor,
    replacement_package: Digest,
    owner_checkpoint: Checkpoint,
    device: Digest,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveryProof {
    body: RecoveryBody,
    signature: HybridSignature,
    key_package: Vec<u8>,
    attestation: LeafAttestation,
}

pub struct RecoveredGroup {
    pub group: NativeGroup,
    pub proof: RecoveryProof,
}

impl RecoveryProof {
    /// Create a distinct epoch-zero group using a fresh KeyPackage from the
    /// authenticated owner's active device. No state from the fork is an input.
    pub fn prepare(
        fork: ForkEvidence,
        owner_checkpoint: Checkpoint,
        ledger: &Ledger,
        device: &HybridSecret,
    ) -> Result<RecoveredGroup> {
        let id = device
            .public_key()
            .fingerprint(b"device-id")
            .map_err(|_| NativeMlsError::Authority)?;
        fork.current_owner(owner_checkpoint, ledger, id)?;
        let prepared = PreparedLeaf::generate(device).map_err(|_| NativeMlsError::Mls)?;
        let package = prepared.key_package().map_err(|_| NativeMlsError::Mls)?;
        let attestation = LeafAttestation::issue(
            owner_checkpoint,
            device,
            BasicIdentity::Device,
            &package,
            ledger,
        )
        .map_err(|_| NativeMlsError::Authority)?;
        let leaf = attestation
            .verify(owner_checkpoint, &package, ledger)
            .map_err(|_| NativeMlsError::Authority)?;
        let group = NativeGroup::create(
            prepared,
            TrustedLeaf {
                leaf: &leaf,
                checkpoint: owner_checkpoint,
                ledger,
            },
        )?;
        let body = RecoveryBody {
            version: VERSION,
            fork,
            replacement: group.anchor(),
            replacement_package: digest(&package),
            owner_checkpoint,
            device: id,
        };
        if group.epoch() != 0 || !body.valid_target() {
            return Err(NativeMlsError::State);
        }
        let signed = statement(DOMAIN, &body).map_err(|_| NativeMlsError::State)?;
        let signature = device
            .sign(&signed)
            .map_err(|_| NativeMlsError::Authority)?;
        let proof = Self {
            body,
            signature,
            key_package: package,
            attestation,
        };
        Ok(RecoveredGroup { group, proof })
    }

    pub fn fork(&self) -> ForkEvidence {
        self.body.fork
    }

    pub fn replacement(&self) -> GroupAnchor {
        self.body.replacement
    }

    pub fn replacement_key_package(&self) -> &[u8] {
        &self.key_package
    }

    /// The saved proof has already been checked and persisted by the store.
    /// A current owner device may retrieve that link after a ledger advance.
    pub fn authorize_retry(
        &self,
        fork: ForkEvidence,
        checkpoint: Checkpoint,
        ledger: &Ledger,
        device: &HybridSecret,
    ) -> Result<()> {
        let id = device
            .public_key()
            .fingerprint(b"device-id")
            .map_err(|_| NativeMlsError::Authority)?;
        device.check().map_err(|_| NativeMlsError::Authority)?;
        if self.body.fork != fork || self.body.version != VERSION || !self.body.valid_target() {
            return Err(NativeMlsError::Authority);
        }
        fork.current_owner(checkpoint, ledger, id)?;
        ledger
            .extends(self.body.owner_checkpoint)
            .map_err(|_| NativeMlsError::Authority)?;
        Ok(())
    }

    /// Verify against local authenticated evidence, the expected replacement,
    /// and the separately trusted current owner checkpoint.
    pub fn verify(
        &self,
        fork: ForkEvidence,
        replacement: GroupAnchor,
        owner_checkpoint: Checkpoint,
        ledger: &Ledger,
    ) -> Result<AuthorizedLeaf> {
        if self.body.version != VERSION
            || self.body.fork != fork
            || self.body.replacement != replacement
            || self.body.owner_checkpoint != owner_checkpoint
            || digest(&self.key_package) != self.body.replacement_package
            || !self.body.valid_target()
        {
            return Err(NativeMlsError::Authority);
        }
        let state = fork.current_owner(owner_checkpoint, ledger, self.body.device)?;
        let device = state
            .devices
            .get(&self.body.device)
            .ok_or(NativeMlsError::Authority)?;
        let signed = statement(DOMAIN, &self.body).map_err(|_| NativeMlsError::State)?;
        device
            .key
            .verify(&signed, &self.signature)
            .map_err(|_| NativeMlsError::Authority)?;
        let leaf = self
            .attestation
            .verify(owner_checkpoint, &self.key_package, ledger)
            .map_err(|_| NativeMlsError::Authority)?;
        if leaf.device() != self.body.device {
            return Err(NativeMlsError::Authority);
        }
        Ok(leaf)
    }
}

impl RecoveryBody {
    fn valid_target(&self) -> bool {
        self.replacement.room != self.fork.source.room
            && self.replacement.owner == self.fork.source.owner
    }
}
