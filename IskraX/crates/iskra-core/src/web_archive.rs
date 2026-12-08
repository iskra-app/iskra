//! Browser-only trust checks and read-only recovery. No device activation,
//! credential export, relay use or live MLS operations are exported here.

use js_sys::Uint8Array;
use wasm_bindgen::prelude::*;
use zeroize::Zeroizing;

use crate::accounts::{
    Digest, digest,
    recovery::{ArchiveReader, ArchiveSegment, MAX_KIT_BYTES, OpenedKit, RecoveryKey},
    registry::{Checkpoint, Ledger},
};

fn invalid_input() -> JsValue {
    JsValue::from_str("invalid_input")
}

fn authority_refused() -> JsValue {
    JsValue::from_str("authority_refused")
}

/// Verify against a Root fingerprint independently confirmed by the host
/// user. If present, `floor` must be the previously accepted checkpoint.
#[wasm_bindgen]
pub fn verify_web_ledger(ledger: &[u8], pinned: &[u8], floor: &[u8]) -> Result<Vec<u8>, JsValue> {
    let pinned: Digest = pinned.try_into().map_err(|_| invalid_input())?;
    if ledger.len() > MAX_KIT_BYTES || pinned == [0; 32] || floor.len() > 1024 {
        return Err(invalid_input());
    }
    let ledger: Ledger = serde_json::from_slice(ledger).map_err(|_| invalid_input())?;
    if ledger.conflicted() {
        return Err(authority_refused());
    }
    let state = if floor.is_empty() {
        ledger.verify(pinned)
    } else {
        let floor: Checkpoint = serde_json::from_slice(floor).map_err(|_| invalid_input())?;
        if floor.account != pinned {
            return Err(authority_refused());
        }
        ledger.extends(floor)
    }
    .map_err(|_| authority_refused())?;
    serde_json::to_vec(&state.checkpoint).map_err(|_| invalid_input())
}

#[wasm_bindgen]
pub struct WebArchiveReader(ArchiveReader);

#[wasm_bindgen]
impl WebArchiveReader {
    /// Old Kits only offer archive access. The decrypted Root and transport
    /// credentials are discarded before this function returns.
    pub fn open(
        file: &[u8],
        pinned: &[u8],
        password: Vec<u8>,
        recovery_code: Vec<u8>,
    ) -> Result<WebArchiveReader, JsValue> {
        let password = Zeroizing::new(password);
        let recovery_code = Zeroizing::new(recovery_code);
        let pinned: Digest = pinned.try_into().map_err(|_| invalid_input())?;
        if pinned == [0; 32] || file.len() > MAX_KIT_BYTES || recovery_code.len() > 80 {
            return Err(invalid_input());
        }
        let key =
            RecoveryKey::parse(core::str::from_utf8(&recovery_code).map_err(|_| invalid_input())?)
                .map_err(|_| authority_refused())?;
        let kit = OpenedKit::open(file, &password, &key).map_err(|_| authority_refused())?;
        if kit.version().checkpoint.account != pinned {
            return Err(authority_refused());
        }
        Ok(Self(kit.archive()))
    }

    /// The caller obtains the expected digest from authenticated archive
    /// metadata. The archive key and decrypted bytes never enter storage.
    pub fn read_segment(&self, bytes: &[u8], expected_hash: &[u8]) -> Result<Uint8Array, JsValue> {
        if bytes.len() > MAX_KIT_BYTES || expected_hash.len() != 32 {
            return Err(invalid_input());
        }
        if digest(bytes) != expected_hash {
            return Err(authority_refused());
        }
        let segment: ArchiveSegment = serde_json::from_slice(bytes).map_err(|_| invalid_input())?;
        let plaintext = self
            .0
            .read_segment(&segment)
            .map_err(|_| authority_refused())?;
        Ok(Uint8Array::from(plaintext.as_slice()))
    }
}
