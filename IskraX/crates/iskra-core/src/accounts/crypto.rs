use openmls_rust_crypto::OpenMlsRustCrypto;
use openmls_traits::{OpenMlsProvider, crypto::OpenMlsCrypto, types::SignatureScheme};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use zeroize::ZeroizeOnDrop;

use super::AccountError;

pub type Digest = [u8; 32];

#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HybridSuite {
    #[default]
    Ed25519MlDsa44,
    Ed25519MlDsa65,
}

impl HybridSuite {
    fn legacy(&self) -> bool {
        *self == Self::Ed25519MlDsa44
    }

    fn pq(self) -> SignatureScheme {
        match self {
            Self::Ed25519MlDsa44 => SignatureScheme::MLDSA44,
            Self::Ed25519MlDsa65 => SignatureScheme::MLDSA65,
        }
    }

    fn lengths(self) -> (usize, usize) {
        match self {
            Self::Ed25519MlDsa44 => (1312, 2420),
            Self::Ed25519MlDsa65 => (1952, 3309),
        }
    }
}

pub fn random<const N: usize>() -> Result<[u8; N], AccountError> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| AccountError::Crypto)?;
    Ok(bytes)
}

pub fn digest(data: &[u8]) -> Digest {
    Sha256::digest(data).into()
}

pub(super) fn statement(domain: &[u8], data: &impl Serialize) -> Result<Vec<u8>, AccountError> {
    let mut bytes = b"Iskra X account v1\0".to_vec();
    bytes.extend_from_slice(domain);
    bytes.push(0);
    serde_json::to_writer(&mut bytes, data).map_err(|_| AccountError::Format)?;
    Ok(bytes)
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HybridPublic {
    ed25519: Vec<u8>,
    // Keep the original field encoding so existing Root IDs keep their
    // identity. The authenticated suite says how to interpret it.
    #[serde(rename = "ml_dsa_44")]
    ml_dsa: Vec<u8>,
    #[serde(default, skip_serializing_if = "HybridSuite::legacy")]
    suite: HybridSuite,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HybridSignature {
    ed25519: Vec<u8>,
    #[serde(rename = "ml_dsa_44")]
    ml_dsa: Vec<u8>,
}

#[derive(Clone, Deserialize, Serialize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
pub struct HybridSecret {
    #[zeroize(skip)]
    public_key: HybridPublic,
    ed25519: Vec<u8>,
    #[serde(rename = "ml_dsa_44")]
    ml_dsa: Vec<u8>,
}

impl HybridSecret {
    pub fn generate() -> Result<Self, AccountError> {
        Self::generate_for(HybridSuite::Ed25519MlDsa65)
    }

    pub fn generate_for(suite: HybridSuite) -> Result<Self, AccountError> {
        let provider = OpenMlsRustCrypto::default();
        let crypto = provider.crypto();
        let (ed25519, public_ed25519) = crypto
            .signature_key_gen(SignatureScheme::ED25519)
            .map_err(|_| AccountError::Crypto)?;
        let (ml_dsa, public_ml_dsa) = crypto
            .signature_key_gen(suite.pq())
            .map_err(|_| AccountError::Crypto)?;
        Ok(Self {
            public_key: HybridPublic {
                ed25519: public_ed25519,
                ml_dsa: public_ml_dsa,
                suite,
            },
            ed25519,
            ml_dsa,
        })
    }

    pub fn public_key(&self) -> &HybridPublic {
        &self.public_key
    }

    pub(super) fn sign(&self, bytes: &[u8]) -> Result<HybridSignature, AccountError> {
        let provider = OpenMlsRustCrypto::default();
        let crypto = provider.crypto();
        let ed25519 = crypto
            .sign(SignatureScheme::ED25519, bytes, &self.ed25519)
            .map_err(|_| AccountError::Crypto)?;
        let ml_dsa = crypto
            .sign(self.public_key.suite.pq(), bytes, &self.ml_dsa)
            .map_err(|_| AccountError::Crypto)?;
        Ok(HybridSignature { ed25519, ml_dsa })
    }

    pub fn check(&self) -> Result<(), AccountError> {
        let proof = statement(b"local-key-proof", &self.public_key)?;
        self.public_key.verify(&proof, &self.sign(&proof)?)
    }
}

impl HybridPublic {
    pub fn suite(&self) -> HybridSuite {
        self.suite
    }

    pub(super) fn check(&self) -> Result<(), AccountError> {
        if self.ed25519.len() == 32 && self.ml_dsa.len() == self.suite.lengths().0 {
            Ok(())
        } else {
            Err(AccountError::Format)
        }
    }

    pub(super) fn verify(&self, bytes: &[u8], sig: &HybridSignature) -> Result<(), AccountError> {
        self.check()?;
        if sig.ed25519.len() != 64 || sig.ml_dsa.len() != self.suite.lengths().1 {
            return Err(AccountError::Authentication);
        }
        let provider = OpenMlsRustCrypto::default();
        let crypto = provider.crypto();
        crypto
            .verify_signature(SignatureScheme::ED25519, bytes, &self.ed25519, &sig.ed25519)
            .map_err(|_| AccountError::Authentication)?;
        crypto
            .verify_signature(self.suite.pq(), bytes, &self.ml_dsa, &sig.ml_dsa)
            .map_err(|_| AccountError::Authentication)?;
        Ok(())
    }

    pub fn fingerprint(&self, purpose: &[u8]) -> Result<Digest, AccountError> {
        self.check()?;
        Ok(digest(&statement(purpose, self)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_algorithms_are_required_even_when_one_signature_is_valid() {
        let key = HybridSecret::generate().unwrap();
        let message = b"stage 2 hybrid verification";
        let signature = key.sign(message).unwrap();
        assert_eq!(key.public_key().verify(message, &signature), Ok(()));
        let mut wrong_classical = signature.clone();
        wrong_classical.ed25519[0] ^= 1;
        let mut wrong_pq = signature;
        wrong_pq.ml_dsa[0] ^= 1;
        for invalid in [wrong_classical, wrong_pq] {
            assert_eq!(
                key.public_key().verify(message, &invalid),
                Err(AccountError::Authentication)
            );
        }
    }
}
