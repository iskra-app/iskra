use std::{
    collections::BTreeMap,
    ffi::{CStr, CString, c_char},
    path::Path,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use nostr::prelude::{Keys, PublicKey, SecretKey};
use serde_json::{Value, json};

use crate::{
    Result,
    backend::ensure,
    classic_route::{Config, Request, Session},
};

const VERSION: u32 = 1;
const MAX_CONFIG: usize = 8 * 1024;
const MAX_REQUEST: usize = 256 * 1024;

type Handle = Arc<Mutex<Session>>;
static SESSIONS: LazyLock<Mutex<BTreeMap<u64, Handle>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));
static NEXT: AtomicU64 = AtomicU64::new(1);

fn authorized_identity(bytes: &[u8; 96]) -> Result<([u8; 32], PublicKey, Keys)> {
    let account: [u8; 32] = bytes[..32].try_into()?;
    let claimed = PublicKey::from_slice(&bytes[32..64])?;
    let keys = Keys::new(SecretKey::from_slice(&bytes[64..])?);
    ensure(
        keys.public_key() == claimed,
        "classic authorized identity does not match its public key",
    )?;
    Ok((account, claimed, keys))
}

/// Open the opted-in classic route using the native account bridge.
///
/// # Safety
/// `path` must be a NUL-terminated UTF-8 string. `key` and `identity` point
/// to 32 and 96 readable bytes respectively. `config` points to `config_len`
/// bytes. The identity is account ID, Nostr public key, then Nostr signing
/// key. The Rust account bridge borrows it only for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iskra_x_classic_open_authorized(
    path: *const c_char,
    key: *const u8,
    config: *const u8,
    config_len: usize,
    identity: *const u8,
) -> u64 {
    std::panic::catch_unwind(|| -> Result<u64> {
        ensure(
            !path.is_null() && !key.is_null() && !config.is_null() && !identity.is_null(),
            "missing classic open data",
        )?;
        ensure(
            config_len <= MAX_CONFIG,
            "classic configuration exceeds its limit",
        )?;
        let path = Path::new(unsafe { CStr::from_ptr(path) }.to_str()?);
        let key = unsafe { &*key.cast::<[u8; 32]>() };
        let config: Config =
            serde_json::from_slice(unsafe { std::slice::from_raw_parts(config, config_len) })?;
        let (account, _, keys) = authorized_identity(unsafe { &*identity.cast::<[u8; 96]>() })?;
        let session = Session::open(path, key, account, keys, config)?;
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        SESSIONS
            .lock()
            .map_err(|_| "classic sessions are unavailable")?
            .insert(id, Arc::new(Mutex::new(session)));
        Ok(id)
    })
    .ok()
    .and_then(std::result::Result::ok)
    .unwrap_or(0)
}

/// Dispatch after the caller refreshes the account's native authorization.
///
/// # Safety
/// `request` points to `request_len` readable bytes. `identity` points to
/// the same native 96-byte contract as the open callback. The result belongs
/// to `iskra_x_classic_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iskra_x_classic_request_authorized(
    handle: u64,
    request: *const u8,
    request_len: usize,
    identity: *const u8,
) -> *mut c_char {
    let result = std::panic::catch_unwind(|| -> std::result::Result<Value, &'static str> {
        if request.is_null() || identity.is_null() || request_len > MAX_REQUEST {
            return Err("invalid_request");
        }
        let (account, npub, _) = authorized_identity(unsafe { &*identity.cast::<[u8; 96]>() })
            .map_err(|_| "unauthorized")?;
        let cmd: Request =
            serde_json::from_slice(unsafe { std::slice::from_raw_parts(request, request_len) })
                .map_err(|_| "invalid_request")?;
        let session = SESSIONS
            .lock()
            .map_err(|_| "unavailable")?
            .get(&handle)
            .cloned()
            .ok_or("closed")?;
        let mut session = session.lock().map_err(|_| "unavailable")?;
        if session.account_id != account || session.npub != npub {
            return Err("unauthorized");
        }
        session
            .dispatch(cmd)
            .map_err(|_| "classic_operation_refused")
    })
    .unwrap_or(Err("unavailable"));
    let mut response = result.unwrap_or_else(|error| json!({"result":"error","error":error}));
    response["version"] = json!(VERSION);
    CString::new(response.to_string())
        .map(CString::into_raw)
        .unwrap_or(std::ptr::null_mut())
}

/// # Safety
/// `output` is null or a classic ABI response not previously freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iskra_x_classic_free(output: *mut c_char) {
    if !output.is_null() {
        drop(unsafe { CString::from_raw(output) });
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn iskra_x_classic_close(handle: u64) {
    if let Ok(mut sessions) = SESSIONS.lock() {
        sessions.remove(&handle);
    }
}

#[cfg(feature = "fixture")]
pub fn fail_outbox_for_test(handle: u64, active: bool) -> Result<()> {
    let session = SESSIONS
        .lock()
        .map_err(|_| "classic sessions are unavailable")?
        .get(&handle)
        .cloned()
        .ok_or("classic session is closed")?;
    let session = session
        .lock()
        .map_err(|_| "classic session is unavailable")?;
    session.fail_outbox_for_test(active)
}
