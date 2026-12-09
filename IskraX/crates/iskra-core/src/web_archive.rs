//! Browser-only trust checks and read-only recovery. No device activation,
//! credential export, relay use or live MLS operations are exported here.

use std::{cell::Cell, io::Cursor};

use js_sys::Uint8Array;
use serde::Serialize;
use wasm_bindgen::prelude::*;
use zeroize::Zeroizing;

use crate::{
    accounts::{
        Digest, digest,
        recovery::{ArchiveReader, ArchiveSegment, MAX_KIT_BYTES, OpenedKit, RecoveryKey},
        registry::{Checkpoint, Ledger},
    },
    vault::{Head, Mirror, SnapshotValue},
    vault_file::VaultFile,
};

const MAX_VAULT_REVISION: u64 = 4_096;
const MAX_VAULT_OBJECTS: u64 = 8_192;
const MAX_VAULT_READ_BYTES: usize = 2 * MAX_KIT_BYTES;
const PREVIEW_MESSAGES: usize = 50;
const PREVIEW_CHARACTERS: usize = 2_000;

struct PreviewSource<'a> {
    file: VaultFile<Cursor<&'a [u8]>>,
    // The total budget also covers repeated references to the same encrypted object.
    remaining: Cell<Option<(u64, usize)>>,
}

impl Mirror for PreviewSource<'_> {
    fn get(&self, hash: &Digest, limit: usize) -> Option<Vec<u8>> {
        let (lookups, bytes) = self.remaining.get()?;
        let Some(lookups) = lookups.checked_sub(1) else {
            self.remaining.set(None);
            return None;
        };
        self.remaining.set(Some((lookups, bytes)));
        let object = self.file.get(hash, limit)?;
        self.remaining.set(
            bytes
                .checked_sub(object.len())
                .map(|bytes| (lookups, bytes)),
        );
        self.remaining.get().map(|_| object)
    }
}

#[derive(Serialize)]
struct PreviewMessage<'a> {
    id: Digest,
    text: &'a str,
    truncated: bool,
}

#[derive(Serialize)]
struct Preview<'a> {
    total: usize,
    missing: usize,
    messages: Vec<PreviewMessage<'a>>,
}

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

    /// Preview a local ISKRVLT1 package against an independently saved exact head.
    pub fn preview_vault_file(
        &self,
        bytes: &[u8],
        revision: u64,
        expected_hash: &[u8],
    ) -> Result<Uint8Array, JsValue> {
        let hash: Digest = expected_hash.try_into().map_err(|_| invalid_input())?;
        if bytes.len() > MAX_KIT_BYTES
            || !(1..=MAX_VAULT_REVISION).contains(&revision)
            || hash == [0; 32]
        {
            return Err(invalid_input());
        }
        let source = PreviewSource {
            file: VaultFile::open_with_max_entries(Cursor::new(bytes), MAX_VAULT_OBJECTS)
                .map_err(|_| invalid_input())?,
            remaining: Cell::new(Some((MAX_VAULT_OBJECTS, MAX_VAULT_READ_BYTES))),
        };
        let restored = self.0.restore_vault(
            source.file.advertised_head(),
            Head { revision, hash },
            None,
            &[&source],
        );
        if source.remaining.get().is_none() {
            return Err(invalid_input());
        }
        let archive = restored.map_err(|_| authority_refused())?;
        let mut preview = Preview {
            total: 0,
            missing: archive.missing.len(),
            messages: Vec::new(),
        };
        for record in archive.records() {
            let SnapshotValue::Text(text) = &record.value else {
                continue;
            };
            preview.total += 1;
            if preview.messages.len() < PREVIEW_MESSAGES {
                let end = text
                    .char_indices()
                    .nth(PREVIEW_CHARACTERS)
                    .map(|(index, _)| index);
                preview.messages.push(PreviewMessage {
                    id: record.id,
                    text: &text[..end.unwrap_or(text.len())],
                    truncated: end.is_some(),
                });
            }
        }
        let encoded = Zeroizing::new(serde_json::to_vec(&preview).map_err(|_| invalid_input())?);
        Ok(Uint8Array::from(encoded.as_slice()))
    }
}
