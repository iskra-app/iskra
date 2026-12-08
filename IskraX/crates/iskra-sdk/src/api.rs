use std::{
    collections::BTreeMap,
    ffi::{CStr, CString, c_char},
    path::Path,
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use iskra_x_core::{Admission, Profile};
use serde::{Deserialize, Serialize};

use crate::{Message, Room, SdkError, Store, SystemClock, TestRelay};

const API_VERSION: u32 = 1;
const ROOM: &str = "fixture-native";

#[derive(Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Snapshot {
        room: Option<String>,
    },
    Send {
        room: String,
        operation: String,
        text: String,
    },
    Retry {
        operation: String,
    },
    Tick {
        room: Option<String>,
    },
    SetOffline {
        offline: bool,
    },
}

#[derive(Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Response {
    Snapshot {
        version: u32,
        rooms: Vec<Room>,
        messages: Vec<Message>,
        offline: bool,
    },
    Accepted {
        version: u32,
    },
    Error {
        version: u32,
        error: SdkError,
    },
}

pub struct FixtureSession {
    store: Store<SystemClock>,
    relay: TestRelay,
    offline: bool,
}

impl FixtureSession {
    pub fn open(path: &Path, key: &[u8; 32]) -> Result<Self, SdkError> {
        let mut store = Store::open(path, key, SystemClock)?;
        store.open_fixture_room(ROOM, "Iskra X", Profile::Native)?;
        Ok(Self {
            store,
            relay: TestRelay::connected(),
            offline: false,
        })
    }

    pub fn dispatch(&mut self, command: Request) -> Response {
        self.execute(command)
            .unwrap_or_else(|error| Response::Error {
                version: API_VERSION,
                error,
            })
    }

    fn execute(&mut self, command: Request) -> Result<Response, SdkError> {
        let admission = Admission::fixture(Profile::Native);
        match command {
            Request::Snapshot { room } => return self.snapshot(room.as_deref()),
            Request::Send {
                room,
                operation,
                text,
            } => {
                self.store.stage(&room, &operation, &text, &admission)?;
            }
            Request::Retry { operation } => self.store.retry(&operation)?,
            Request::Tick { room } => {
                if !self.offline {
                    self.store.flush(&mut self.relay, &|| false)?;
                    for envelope in self.store.accepted_fixture_packets()? {
                        if let Some(reply) = self.store.fixture_reply(&envelope, &admission)? {
                            self.store.receive(&reply, &admission)?;
                        }
                        self.store.finish_fixture_packet(&envelope.operation)?;
                    }
                }
                return self.snapshot(room.as_deref());
            }
            Request::SetOffline { offline } => self.offline = offline,
        }
        Ok(Response::Accepted {
            version: API_VERSION,
        })
    }

    fn snapshot(&self, room: Option<&str>) -> Result<Response, SdkError> {
        Ok(Response::Snapshot {
            version: API_VERSION,
            rooms: self.store.rooms()?,
            messages: room
                .map(|id| self.store.messages(id))
                .transpose()?
                .unwrap_or_default(),
            offline: self.offline,
        })
    }
}

static SESSIONS: LazyLock<Mutex<BTreeMap<u64, FixtureSession>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));
static NEXT: AtomicU64 = AtomicU64::new(1);

/// # Safety
/// `path` is NUL-terminated UTF-8. `key` points to 32 bytes valid for the duration of this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iskra_x_fixture_open(path: *const c_char, key: *const u8) -> u64 {
    std::panic::catch_unwind(|| {
        if path.is_null() || key.is_null() {
            return 0;
        }
        let Ok(path) = (unsafe { CStr::from_ptr(path) }).to_str() else {
            return 0;
        };
        let key = unsafe { &*key.cast::<[u8; 32]>() };
        let Ok(session) = FixtureSession::open(Path::new(path), key) else {
            return 0;
        };
        let Ok(mut sessions) = SESSIONS.lock() else {
            return 0;
        };
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        sessions.insert(id, session);
        id
    })
    .unwrap_or(0)
}

/// # Safety
/// `request` must point to `length` initialized bytes for this call. Free the result with
/// `iskra_x_fixture_free`, using the same library instance, exactly once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iskra_x_fixture_request(
    id: u64,
    request: *const u8,
    length: usize,
) -> *mut c_char {
    std::panic::catch_unwind(|| {
        let response = (|| {
            if request.is_null() || length > 128 * 1024 {
                return Err(SdkError::InvalidRequest);
            }
            let input = unsafe { std::slice::from_raw_parts(request, length) };
            let request = serde_json::from_slice(input).map_err(|_| SdkError::InvalidRequest)?;
            let mut sessions = SESSIONS.lock().map_err(|_| SdkError::Storage)?;
            let session = sessions.get_mut(&id).ok_or(SdkError::InvalidRequest)?;
            Ok(session.dispatch(request))
        })()
        .unwrap_or_else(|error| Response::Error {
            version: API_VERSION,
            error,
        });
        serde_json::to_vec(&response)
            .ok()
            .and_then(|bytes| CString::new(bytes).ok())
            .map(CString::into_raw)
            .unwrap_or(std::ptr::null_mut())
    })
    .unwrap_or(std::ptr::null_mut())
}

/// # Safety
/// `pointer` must be null or a result from `iskra_x_fixture_request` from this library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iskra_x_fixture_free(pointer: *mut c_char) {
    if !pointer.is_null() {
        drop(unsafe { CString::from_raw(pointer) });
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn iskra_x_fixture_close(id: u64) {
    if let Ok(mut sessions) = SESSIONS.lock() {
        sessions.remove(&id);
    }
}
