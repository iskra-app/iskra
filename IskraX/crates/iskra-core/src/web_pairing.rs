//! Sealed pending device state for a browser-only pairing lifecycle lab.
//! The trusted host must claim the IndexedDB revision before returning the
//! public offer. The optical code and private device state stay inside Rust.

use wasm_bindgen::prelude::*;
use zeroize::{Zeroize, Zeroizing};

use crate::accounts::{
    Digest,
    delivery::{open_group_payload, seal_group_payload},
    digest,
    pairing::WaitingDevice,
};

const VERSION: u8 = 1;
const HEADER: usize = 1 + 32 + 8;
const OVERHEAD: usize = 40;
const MAX_PENDING: usize = 128 * 1024;

fn invalid() -> JsValue {
    JsValue::from_str("invalid_pairing_input")
}

fn refused() -> JsValue {
    JsValue::from_str("pairing_refused")
}

fn bounded_secret(input: &mut [u8]) -> Result<Zeroizing<Digest>, JsValue> {
    let mut key = Zeroizing::new([0; 32]);
    if input.len() == key.len() {
        key.copy_from_slice(input);
    }
    input.zeroize();
    if *key == [0; 32] {
        return Err(invalid());
    }
    Ok(key)
}

fn account(input: &[u8]) -> Result<Digest, JsValue> {
    let root: Digest = input.try_into().map_err(|_| invalid())?;
    if root == [0; 32] {
        return Err(invalid());
    }
    Ok(root)
}

fn context(root: &Digest, header: &[u8]) -> Digest {
    let mut bytes = b"Iskra X browser pairing state v1\0".to_vec();
    bytes.extend_from_slice(root);
    bytes.extend_from_slice(header);
    digest(&bytes)
}

/// Build and seal a native WaitingDevice with its independently generated
/// MLS KeyPackage. `key` is a transient 32-byte CSPRNG output from the host.
#[wasm_bindgen]
pub fn prepare_web_pairing(
    root: &[u8],
    label: String,
    now: u64,
    key: &mut [u8],
) -> Result<Vec<u8>, JsValue> {
    let key = bounded_secret(key)?;
    let root = account(root)?;
    if label.is_empty() || label.len() > 256 {
        return Err(invalid());
    }
    let waiting = WaitingDevice::begin(root, label, now).map_err(|_| refused())?;
    let mut record = Vec::from([VERSION]);
    record.extend_from_slice(&waiting.offer().session());
    record.extend_from_slice(
        &waiting
            .offer()
            .expires_at()
            .map_err(|_| refused())?
            .to_be_bytes(),
    );
    let clear = Zeroizing::new(serde_json::to_vec(&waiting).map_err(|_| refused())?);
    if clear.len() > MAX_PENDING {
        return Err(refused());
    }
    let ciphertext =
        seal_group_payload(&context(&root, &record), &key, &clear).map_err(|_| refused())?;
    record.extend_from_slice(&ciphertext);
    Ok(record)
}

/// Validate a sealed record and return only the existing signed public
/// Offer bytes. A caller must commit its CAS before releasing these bytes.
#[wasm_bindgen]
pub fn read_web_pairing_offer(
    root: &[u8],
    expected_session: &[u8],
    record: &[u8],
    now: u64,
    key: &mut [u8],
) -> Result<Vec<u8>, JsValue> {
    let key = bounded_secret(key)?;
    let root = account(root)?;
    let session: Digest = expected_session.try_into().map_err(|_| invalid())?;
    if record.len() <= HEADER + OVERHEAD || record.len() > HEADER + OVERHEAD + MAX_PENDING {
        return Err(invalid());
    }
    let (header, bytes) = record.split_at(HEADER);
    let expires = u64::from_be_bytes(header[33..].try_into().map_err(|_| invalid())?);
    if header[0] != VERSION || header[1..33] != session || now >= expires {
        return Err(refused());
    }
    let clear = open_group_payload(&context(&root, header), &key, bytes).map_err(|_| refused())?;
    let waiting: WaitingDevice = serde_json::from_slice(&clear).map_err(|_| refused())?;
    let offer = waiting.offer();
    if offer.is_refresh()
        || offer.session() != session
        || offer.expires_at().map_err(|_| refused())? != expires
    {
        return Err(refused());
    }
    offer.verify(root, now).map_err(|_| refused())?;
    serde_json::to_vec(offer).map_err(|_| refused())
}
