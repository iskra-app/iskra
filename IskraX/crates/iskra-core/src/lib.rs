pub mod messages;
mod mls;
pub mod native_mls;
pub mod organization_sync;
mod policy;
pub use mls::{Endpoint, MlsFailure};
pub use policy::{Admission, Capability, PolicyError, Profile};

/// Shared policy and cryptographic vectors, executed by the host and the browser build.
#[cfg_attr(target_arch = "wasm32", wasm_bindgen::prelude::wasm_bindgen)]
pub fn verify_foundation() -> bool {
    policy::verify_vectors(include_str!("../../../tests/fixtures/policy.json"))
        && [Profile::Marmot, Profile::Native]
            .into_iter()
            .all(|profile| {
                let Ok((mut alice, mut bob)) = Endpoint::fixture_pair(profile) else {
                    return false;
                };
                let Ok(wire) = alice.send(b"Iskra X cross-platform test vector") else {
                    return false;
                };
                bob.receive(&wire)
                    .is_ok_and(|bytes| bytes == b"Iskra X cross-platform test vector")
            })
}

#[cfg(test)]
mod tests {
    #[test]
    fn common_vectors() {
        assert!(super::verify_foundation());
    }
}
pub mod accounts;
pub mod attachment_message;
pub mod media;
pub mod vault;
pub mod vault_file;
#[cfg(target_arch = "wasm32")]
mod web_archive;
#[cfg(all(target_arch = "wasm32", feature = "web-pairing-lab"))]
mod web_pairing;
#[cfg(target_arch = "wasm32")]
mod web_witness;
