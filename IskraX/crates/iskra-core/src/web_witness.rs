//! Browser adapter for the native live contact checkpoint protocol. It
//! advances a local checkpoint and never returns an active session.

use serde::{Deserialize, Serialize};
use wasm_bindgen::prelude::*;

use crate::accounts::{
    Digest, HybridPublic,
    live_head::{Challenge, Proof, WitnessPin},
    recovery::MAX_KIT_BYTES,
    registry::{Checkpoint, Ledger},
};

const RECORD_FORMAT: u8 = 1;
const MAX_RECORD: usize = 16 * 1024;
const MAX_KEY: usize = 8192;
const MAX_PROOF: usize = 40 * 1024;
// Matches the live witness key fingerprint in the native contact card.
const WITNESS_FINGERPRINT: &[u8] = b"iskra-x-group-contact-witness";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct WitnessRecord {
    checkpoint: Checkpoint,
    key: HybridPublic,
}

fn invalid() -> JsValue {
    JsValue::from_str("invalid_witness_input")
}

fn refused() -> JsValue {
    JsValue::from_str("witness_refused")
}

fn check_floor(floor: Checkpoint, account: Digest) -> Result<(), JsValue> {
    if floor.account != account || floor.head == [0; 32] || floor.revision == 0 {
        return Err(refused());
    }
    Ok(())
}

fn decode(record: &[u8], account: Digest) -> Result<(WitnessRecord, WitnessPin), JsValue> {
    if record.is_empty() || record.len() > MAX_RECORD {
        return Err(invalid());
    }
    let bytes = record.strip_prefix(&[RECORD_FORMAT]).ok_or_else(refused)?;
    let stored: WitnessRecord = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    let pin = WitnessPin::new(account, stored.key.clone()).map_err(|_| refused())?;
    check_floor(stored.checkpoint, pin.account())?;
    Ok((stored, pin))
}

fn encode(stored: &WitnessRecord) -> Result<Vec<u8>, JsValue> {
    let mut record = vec![RECORD_FORMAT];
    serde_json::to_writer(&mut record, stored).map_err(|_| invalid())?;
    Ok(record)
}

/// Bind an independently confirmed witness key fingerprint to the already
/// verified Root and checkpoint. A repeat can only use the same exact pin.
#[wasm_bindgen]
pub fn enroll_web_witness(
    account: &[u8],
    record: &[u8],
    public_key: &[u8],
    confirmed_fingerprint: &[u8],
) -> Result<Vec<u8>, JsValue> {
    let account: Digest = account.try_into().map_err(|_| invalid())?;
    let fingerprint: Digest = confirmed_fingerprint.try_into().map_err(|_| invalid())?;
    if public_key.is_empty() || public_key.len() > MAX_KEY || record.len() > MAX_RECORD {
        return Err(invalid());
    }
    let key: HybridPublic = serde_json::from_slice(public_key).map_err(|_| invalid())?;
    let pin = WitnessPin::new(account, key).map_err(|_| refused())?;
    let key = pin.public_key();
    if key
        .fingerprint(WITNESS_FINGERPRINT)
        .map_err(|_| refused())?
        != fingerprint
    {
        return Err(refused());
    }
    if record.starts_with(&[RECORD_FORMAT]) {
        let (stored, _) = decode(record, account)?;
        if &stored.key != key {
            return Err(refused());
        }
        return Ok(record.to_vec());
    }
    if record.len() > 1024 {
        return Err(invalid());
    }
    let checkpoint = serde_json::from_slice(record).map_err(|_| invalid())?;
    check_floor(checkpoint, account)?;
    encode(&WitnessRecord {
        checkpoint,
        key: key.clone(),
    })
}

#[wasm_bindgen]
pub struct WebWitnessCheck {
    account: Digest,
    pending: Option<Challenge>,
}

#[wasm_bindgen]
impl WebWitnessCheck {
    pub fn start(account: &[u8], record: &[u8], now_seconds: u64) -> Result<Self, JsValue> {
        let account: Digest = account.try_into().map_err(|_| invalid())?;
        let (stored, pin) = decode(record, account)?;
        let pending =
            Challenge::start(&pin, stored.checkpoint, now_seconds).map_err(|_| refused())?;
        Ok(Self {
            account,
            pending: Some(pending),
        })
    }

    pub fn request(&self) -> Result<Vec<u8>, JsValue> {
        let challenge = self.pending.as_ref().ok_or_else(refused)?;
        serde_json::to_vec(&challenge.request()).map_err(|_| invalid())
    }

    /// Consume the challenge before interpreting a response or competing
    /// state. The browser commits the returned record via a versioned CAS.
    pub fn finish(
        &mut self,
        current_record: &[u8],
        ledger: &[u8],
        response: &[u8],
        now_seconds: u64,
    ) -> Result<Vec<u8>, JsValue> {
        let pending = self.pending.take().ok_or_else(refused)?;
        if ledger.len() > MAX_KIT_BYTES || response.len() > MAX_PROOF {
            return Err(invalid());
        }
        let (mut current, pin) = decode(current_record, self.account)?;
        let ledger: Ledger = serde_json::from_slice(ledger).map_err(|_| invalid())?;
        let proof: Proof = serde_json::from_slice(response).map_err(|_| invalid())?;
        let verified = pending
            .verify(&pin, current.checkpoint, &ledger, Some(&proof), now_seconds)
            .map_err(|_| refused())?;
        current.checkpoint = verified
            .into_checkpoint(&pin, current.checkpoint, now_seconds)
            .map_err(|_| refused())?;
        encode(&current)
    }
}
