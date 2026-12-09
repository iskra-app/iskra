//! Versioned C entry point for writing an encrypted native text archive.

use std::{
    collections::BTreeMap,
    ffi::{CStr, CString, c_char},
    fs,
    io::{self, BufWriter},
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use iskra_x_core::{accounts::Digest, messages::ConversationId, vault::Head};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    Replica, RequestBudget, VaultStore, VaultStoreError, WebDavInput, WebDavReplica,
    capture::{VaultAuthority, check_cancelled},
};
use crate::{
    SdkError,
    group_workspace_api::{VaultWorkspace, id},
};

const VERSION: u8 = 1;
const MAX_REQUEST: usize = 32 * 1024;
static NEXT: AtomicU64 = AtomicU64::new(1);
static SESSIONS: LazyLock<Mutex<BTreeMap<u64, Arc<ActiveSession>>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

struct ActiveSession {
    session: Mutex<Session>,
    closed: AtomicBool,
}

struct Session {
    account: u64,
    authority: VaultAuthority,
    workspace: VaultWorkspace,
    vault: VaultStore,
}

#[derive(Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Status,
    Step {
        room: String,
        expected: ExpectedHead,
    },
    Discard {
        room: String,
        expected: ExpectedHead,
        cursor: String,
    },
    Export {
        expected: WireHead,
        destination: PathBuf,
    },
    SyncWebdav {
        expected: WireHead,
        mirror: WebDavInput,
    },
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ExpectedHead {
    Present(WireHead),
    Empty(()),
}

impl ExpectedHead {
    fn decode(self) -> Result<Option<Head>, SdkError> {
        match self {
            Self::Present(head) => head.decode().map(Some),
            Self::Empty(()) => Ok(None),
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct WireHead {
    revision: u64,
    hash: String,
}

impl WireHead {
    fn decode(self) -> Result<Head, SdkError> {
        if self.revision == 0 {
            return Err(SdkError::InvalidRequest);
        }
        Ok(Head {
            revision: self.revision,
            hash: id(&self.hash)?,
        })
    }
}

impl From<Head> for WireHead {
    fn from(head: Head) -> Self {
        Self {
            revision: head.revision,
            hash: hex::encode(head.hash),
        }
    }
}

#[derive(Serialize)]
#[serde(untagged)]
enum Error {
    Sdk(SdkError),
    Archive(ArchiveError),
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum ArchiveError {
    Checkpoint,
    Conflict,
    FileExists,
    WebdavTransfer,
}

impl From<SdkError> for Error {
    fn from(error: SdkError) -> Self {
        Self::Sdk(error)
    }
}

impl From<VaultStoreError> for Error {
    fn from(error: VaultStoreError) -> Self {
        use iskra_x_core::vault::VaultError;

        match error {
            VaultStoreError::Local(error) => Self::Sdk(error),
            VaultStoreError::Archive(VaultError::Checkpoint) => {
                Self::Archive(ArchiveError::Checkpoint)
            }
            VaultStoreError::Archive(VaultError::Conflict) => Self::Archive(ArchiveError::Conflict),
            VaultStoreError::Transfer(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                Self::Archive(ArchiveError::FileExists)
            }
            _ => Self::Sdk(SdkError::Storage),
        }
    }
}

#[derive(Serialize)]
struct Reply {
    version: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<Error>,
}

impl Session {
    fn open(account: u64, group: u64, path: &Path, key: &Digest) -> Result<Self, VaultStoreError> {
        if path.file_name().is_none() || !path.is_absolute() || key == &[0; 32] {
            return Err(SdkError::InvalidRequest.into());
        }
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_file() => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            _ => return Err(SdkError::Storage.into()),
        }
        let workspace = VaultWorkspace::open(account, group)?;
        let (vault, authority) = VaultStore::open_selected_bound(account, path, key)?;
        check_cancelled(&|| workspace.closed())?;
        Ok(Self {
            account,
            authority,
            workspace,
            vault,
        })
    }

    fn execute(&mut self, command: Request, closed: &AtomicBool) -> Result<Value, Error> {
        use iskra_x_core::vault::VaultError;

        let stopped = || closed.load(Ordering::Acquire) || self.workspace.closed();
        check_cancelled(&stopped)?;
        let authority = self.authority.refresh(self.account)?;
        let status = match command {
            Request::Status => self.status()?,
            Request::Step { room, expected } => {
                let room = ConversationId(id(&room)?);
                let expected = expected.decode()?;
                let step = self.workspace.with_groups(|source| {
                    self.vault.capture_selected_room_while(
                        self.account,
                        source,
                        room,
                        expected,
                        &stopped,
                    )
                })?;
                let mut status = self.status()?;
                status["stored_records"] = json!(step.stored_records);
                status
            }
            Request::Discard {
                room,
                expected,
                cursor,
            } => {
                let room = ConversationId(id(&room)?);
                let head = expected.decode()?;
                let token = id(&cursor)?;
                let pending = self
                    .vault
                    .pending_history_capture()?
                    .ok_or(VaultStoreError::Archive(VaultError::Checkpoint))?;
                if pending.room != room || pending.head != head || pending.token() != token {
                    return Err(Error::Archive(ArchiveError::Checkpoint));
                }
                self.vault
                    .discard_pending_history_while(self.account, pending, &stopped)?;
                self.status()?
            }
            Request::Export {
                expected,
                destination,
            } => {
                let head = self.export(expected.decode()?, &destination, authority, &stopped)?;
                return Ok(json!({"head": WireHead::from(head)}));
            }
            Request::SyncWebdav { expected, mirror } => {
                return self.sync_webdav(expected.decode()?, mirror, authority, &stopped);
            }
        };
        authority
            .while_current(self.account, &stopped, || Ok(status))
            .map_err(Into::into)
    }

    fn status(&self) -> Result<Value, VaultStoreError> {
        let pending = self.vault.pending_history_capture()?;
        let (head, complete) = match pending {
            Some(pending) => (pending.head, false),
            None => super::state(&self.vault.db)?
                .map_or((None, true), |(head, complete)| (Some(head), complete)),
        };
        Ok(json!({
            "webdav": true,
            "head": head.map(WireHead::from),
            "pending": pending.map(|pending| json!({
                "room": hex::encode(pending.room.0),
                "head": pending.head.map(WireHead::from),
                "cursor": hex::encode(pending.token()),
            })),
            "complete": complete,
        }))
    }

    fn sync_webdav(
        &self,
        expected: Head,
        mirror: WebDavInput,
        authority: VaultAuthority,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Value, Error> {
        self.vault.require_replicable(expected)?;
        self.workspace.with_transport(|transport| {
            let current = || {
                authority
                    .while_current(self.account, cancelled, || Ok(()))
                    .is_ok()
            };
            let target = mirror.connector(transport.proxy())?;
            let mut replica = WebDavReplica::new(target, RequestBudget::new(&current));
            let result = self
                .vault
                .flush_guarded(&mut replica, cancelled, |target, hash| {
                    authority.while_current(self.account, cancelled, || {
                        self.vault.record_ack(target, hash)
                    })
                });
            authority
                .while_current(self.account, cancelled, || {
                    let confirmed = result?;
                    let remaining = self.vault.queued_for(&replica.replica_id())?;
                    Ok(json!({
                        "head": WireHead::from(expected),
                        "confirmed": confirmed,
                        "remaining": remaining,
                        "complete": remaining == 0,
                    }))
                })
                .map_err(|error| match error {
                    VaultStoreError::Transfer(_) => Error::Archive(ArchiveError::WebdavTransfer),
                    other => other.into(),
                })
        })
    }

    fn export(
        &self,
        expected: Head,
        destination: &Path,
        authority: VaultAuthority,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Head, VaultStoreError> {
        use iskra_x_core::vault::VaultError;

        if !destination.is_absolute() || destination.file_name().is_none() {
            return Err(SdkError::InvalidRequest.into());
        }
        if self.vault.head()? != Some(expected) {
            return Err(VaultError::Checkpoint.into());
        }
        let parent = destination.parent().ok_or(SdkError::InvalidRequest)?;
        let mut file = tempfile::Builder::new()
            .prefix(".iskra-vault-")
            .tempfile_in(parent)?;
        let head = self
            .vault
            .export_file_while(BufWriter::new(file.as_file_mut()), cancelled)?;
        if head != expected {
            return Err(VaultError::Checkpoint.into());
        }
        check_cancelled(cancelled)?;
        file.as_file().sync_all()?;
        authority.while_current(self.account, cancelled, || {
            file.persist_noclobber(destination)
                .map_err(|error| error.error)?;
            Ok(head)
        })
    }
}

/// # Safety
/// The journal path is absolute NUL-terminated UTF-8. Its parent is an
/// existing account-private directory. The key points to 32 bytes valid
/// during the call. The group handle belongs to the same account session.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iskra_x_vault_capture_open(
    account: u64,
    group: u64,
    path: *const c_char,
    key: *const u8,
) -> u64 {
    std::panic::catch_unwind(|| {
        if path.is_null() || key.is_null() {
            return 0;
        }
        let Ok(path) = (unsafe { CStr::from_ptr(path) }).to_str() else {
            return 0;
        };
        let key = unsafe { &*key.cast::<Digest>() };
        let Ok(session) = Session::open(account, group, Path::new(path), key) else {
            return 0;
        };
        let Ok(mut sessions) = SESSIONS.lock() else {
            return 0;
        };
        let handle = NEXT.fetch_add(1, Ordering::Relaxed);
        sessions.insert(
            handle,
            Arc::new(ActiveSession {
                session: Mutex::new(session),
                closed: AtomicBool::new(false),
            }),
        );
        handle
    })
    .unwrap_or(0)
}

/// # Safety
/// The request points to `length` bytes during this call. Free the resulting
/// buffer once with `iskra_x_vault_capture_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iskra_x_vault_capture_request(
    handle: u64,
    request: *const u8,
    length: usize,
) -> *mut c_char {
    std::panic::catch_unwind(|| {
        let result = (|| {
            if request.is_null() || length > MAX_REQUEST {
                return Err(SdkError::InvalidRequest.into());
            }
            let input = unsafe { std::slice::from_raw_parts(request, length) };
            let command = serde_json::from_slice(input).map_err(|_| SdkError::InvalidRequest)?;
            let session = SESSIONS
                .lock()
                .map_err(|_| SdkError::Storage)?
                .get(&handle)
                .cloned()
                .ok_or(SdkError::Cancelled)?;
            let result = session
                .session
                .try_lock()
                .map_err(|_| SdkError::Busy)?
                .execute(command, &session.closed);
            if session.closed.load(Ordering::Acquire) {
                Err(SdkError::Cancelled.into())
            } else {
                result
            }
        })();
        let (data, error) = match result {
            Ok(data) => (Some(data), None),
            Err(error) => (None, Some(error)),
        };
        serde_json::to_vec(&Reply {
            version: VERSION,
            data,
            error,
        })
        .ok()
        .and_then(|bytes| CString::new(bytes).ok())
        .map(CString::into_raw)
        .unwrap_or(std::ptr::null_mut())
    })
    .unwrap_or(std::ptr::null_mut())
}

/// # Safety
/// The pointer is null or an outstanding result from the Vault capture ABI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iskra_x_vault_capture_free(pointer: *mut c_char) {
    if !pointer.is_null() {
        drop(unsafe { CString::from_raw(pointer) });
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn iskra_x_vault_capture_close(handle: u64) {
    if let Ok(mut sessions) = SESSIONS.lock()
        && let Some(session) = sessions.remove(&handle)
    {
        session.closed.store(true, Ordering::Release);
    }
}
