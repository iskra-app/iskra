//! Versioned account authorization independent of the Nostr transport keys.

pub mod channel;
mod crypto;
pub mod delivery;
pub mod emergency;
#[cfg(test)]
mod group_ownership_research;
#[cfg(not(target_arch = "wasm32"))]
pub mod live_head;
#[cfg(target_arch = "wasm32")]
pub(crate) mod live_head;
pub mod names;
pub mod native_fork;
pub mod native_leaf;
pub mod pairing;
pub mod presence;
pub mod recovery;
pub mod registry;

pub use crypto::{
    Digest, HybridPublic, HybridSecret, HybridSignature, HybridSuite, digest, random,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum AccountError {
    #[error("unsupported or malformed account data")]
    Format,
    #[error("account authentication failed")]
    Authentication,
    #[error("account change is not authorized")]
    Authority,
    #[error("account checkpoint does not match")]
    Checkpoint,
    #[error("account has conflicting authorized updates")]
    Conflict,
    #[error("pairing or freshness request has expired")]
    Expired,
    #[error("account cryptographic provider failed")]
    Crypto,
}
