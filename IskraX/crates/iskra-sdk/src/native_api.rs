//! Versioned C entry point for the isolated signed native direct-chat fixture.

use std::{
    collections::BTreeMap,
    ffi::{CStr, CString, c_char},
    path::Path,
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use iskra_x_core::{
    accounts::Digest,
    messages::{ConversationId, EventId, MessageAction, MessageOperation},
};
use serde::{Deserialize, Serialize};

use crate::{
    NativePreferencesChange, RoomPreferences, SdkError,
    native::{NativeContactState, NativeMessage, NativeRoomSummary, NativeSearchHit},
    native_fixture::NativeFixture,
    storage::organization::Organization,
};

const API_VERSION: u32 = 1;
const MAX_REQUEST: usize = 128 * 1024;
static SESSIONS: LazyLock<Mutex<BTreeMap<u64, NativeFixture>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));
static NEXT: AtomicU64 = AtomicU64::new(1);

#[derive(Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    List,
    Timeline {
        room: String,
    },
    Search {
        query: String,
    },
    RoomPreferences {
        room: String,
    },
    UpdateRoomPreferences {
        room: String,
        revision: u32,
        change: PreferenceChange,
    },
    ReorderRoomPins {
        previous: Vec<String>,
        next: Vec<String>,
    },
    Organization,
    CreateFolder {
        id: String,
        name: String,
    },
    DeleteFolder {
        id: String,
    },
    SetFolderRoom {
        id: String,
        room: String,
        present: bool,
    },
    SetFavorite {
        room: String,
        id: String,
        present: bool,
    },
    #[serde(rename = "request_state")]
    ContactState {
        room: String,
    },
    #[serde(rename = "decide_request")]
    DecideAdmission {
        room: String,
        accept: bool,
    },
    BlockPeer {
        room: String,
        blocked: bool,
    },
    SetRequestsAllowed {
        room: String,
        allowed: bool,
    },
    Send {
        room: String,
        text: String,
        nonce: String,
        reply_to: Option<String>,
    },
    Edit {
        room: String,
        id: String,
        nonce: String,
        text: String,
    },
    Delete {
        room: String,
        id: String,
        nonce: String,
    },
    React {
        room: String,
        id: String,
        nonce: String,
        emoji: String,
        present: bool,
    },
    Hide {
        room: String,
        id: String,
    },
    Retry {
        room: String,
        id: String,
    },
    Refresh {
        room: String,
    },
    SetOffline {
        offline: bool,
    },
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum PreferenceChange {
    Draft { text: Option<String> },
    Archive { archived: bool },
    Pin { pinned: bool },
    MarkUnread { marked_unread: bool },
    MarkRead { id: String },
}

impl PreferenceChange {
    fn storage_change(&self) -> Result<NativePreferencesChange<'_>, SdkError> {
        Ok(match self {
            Self::Draft { text } => NativePreferencesChange::Draft(text.as_deref()),
            Self::Archive { archived } => NativePreferencesChange::Archive(*archived),
            Self::Pin { pinned } => NativePreferencesChange::Pin(*pinned),
            Self::MarkUnread { marked_unread } => {
                NativePreferencesChange::MarkUnread(*marked_unread)
            }
            Self::MarkRead { id } => NativePreferencesChange::MarkRead(EventId(decode_id(id)?)),
        })
    }
}

#[derive(Serialize)]
struct Response {
    version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<View>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<SdkError>,
}

#[derive(Default, Serialize)]
struct View {
    #[serde(skip_serializing_if = "Option::is_none")]
    rooms: Option<Vec<NativeRoomSummary>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    messages: Option<Vec<NativeMessage>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    actions: Option<&'static [&'static str]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    matches: Option<Vec<NativeSearchHit>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    preferences: Option<PreferencesView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    organization: Option<Organization>,
    #[serde(skip_serializing_if = "Option::is_none")]
    contact: Option<NativeContactState>,
    offline: bool,
}

#[derive(Serialize)]
struct PreferencesView {
    #[serde(skip_serializing_if = "Option::is_none")]
    state: Option<RoomPreferenceState>,
    pinned_rooms: Vec<String>,
}

#[derive(Serialize)]
struct RoomPreferenceState {
    room: String,
    revision: u32,
    draft: Option<String>,
    archived: bool,
    pin_order: Option<u32>,
    marked_unread: bool,
    last_read: Option<String>,
}

fn decode_id(value: &str) -> Result<Digest, SdkError> {
    if value.len() != 64
        || value
            .bytes()
            .any(|byte| !matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(SdkError::InvalidRequest);
    }
    let mut result = [0; 32];
    hex::decode_to_slice(value, &mut result).map_err(|_| SdkError::InvalidRequest)?;
    Ok(result)
}

impl NativeFixture {
    fn contact_view(&self, contact: NativeContactState) -> View {
        View {
            contact: Some(contact),
            offline: self.offline,
            ..View::default()
        }
    }

    fn organization_view(&self) -> Result<View, SdkError> {
        Ok(View {
            organization: Some(self.local.native_organization()?),
            offline: self.offline,
            ..View::default()
        })
    }

    fn preferences_view(
        &self,
        state: Option<(ConversationId, RoomPreferences)>,
    ) -> Result<View, SdkError> {
        let state = state.map(|(room, state)| RoomPreferenceState {
            room: hex::encode(room.0),
            revision: state.revision,
            draft: state.draft,
            archived: state.archived,
            pin_order: state.pin_order,
            marked_unread: state.marked_unread,
            last_read: state.last_read.map(|id| hex::encode(id.0)),
        });
        let pinned_rooms = self
            .local
            .native_pinned_rooms()?
            .into_iter()
            .map(|room| hex::encode(room.0))
            .collect();
        Ok(View {
            preferences: Some(PreferencesView {
                state,
                pinned_rooms,
            }),
            offline: self.offline,
            ..View::default()
        })
    }

    fn stage(
        &mut self,
        room: ConversationId,
        nonce: &str,
        action: MessageAction,
    ) -> Result<ConversationId, SdkError> {
        let nonce = decode_id(nonce)?;
        let operation =
            MessageOperation::new(nonce, self.local.native_logical_time(room, nonce)?, action)
                .map_err(|_| SdkError::InvalidRequest)?;
        self.local.stage_native(room, &operation)?;
        Ok(room)
    }

    fn execute(&mut self, request: Request) -> Result<View, SdkError> {
        let room = match request {
            Request::List => {
                return Ok(View {
                    rooms: Some(self.local.native_rooms()?),
                    actions: Some(&[
                        "edit",
                        "delete",
                        "react",
                        "hide",
                        "search",
                        "room_preferences",
                        "organization",
                        "requests",
                    ]),
                    offline: self.offline,
                    ..View::default()
                });
            }
            Request::Timeline { room } => {
                return Ok(View {
                    messages: Some(
                        self.local
                            .native_timeline(ConversationId(decode_id(&room)?))?,
                    ),
                    offline: self.offline,
                    ..View::default()
                });
            }
            Request::Search { query } => {
                return Ok(View {
                    matches: Some(self.local.search_native(&query)?),
                    offline: self.offline,
                    ..View::default()
                });
            }
            Request::RoomPreferences { room } => {
                let room = ConversationId(decode_id(&room)?);
                return self.preferences_view(Some((room, self.local.native_preferences(room)?)));
            }
            Request::UpdateRoomPreferences {
                room,
                revision,
                change,
            } => {
                let room = ConversationId(decode_id(&room)?);
                let state = self.local.update_native_preferences(
                    room,
                    revision,
                    change.storage_change()?,
                )?;
                return self.preferences_view(Some((room, state)));
            }
            Request::ReorderRoomPins { previous, next } => {
                let decode_rooms = |rooms: Vec<String>| {
                    rooms
                        .iter()
                        .map(|room| decode_id(room).map(ConversationId))
                        .collect::<Result<Vec<_>, _>>()
                };
                self.local
                    .reorder_native_pins(&decode_rooms(previous)?, &decode_rooms(next)?)?;
                return self.preferences_view(None);
            }
            Request::Organization => return self.organization_view(),
            Request::CreateFolder { id, name } => {
                self.local.create_native_folder(decode_id(&id)?, &name)?;
                return self.organization_view();
            }
            Request::DeleteFolder { id } => {
                self.local.delete_native_folder(decode_id(&id)?)?;
                return self.organization_view();
            }
            Request::SetFolderRoom { id, room, present } => {
                self.local.set_native_folder_room(
                    decode_id(&id)?,
                    ConversationId(decode_id(&room)?),
                    present,
                )?;
                return self.organization_view();
            }
            Request::SetFavorite { room, id, present } => {
                self.local.set_native_favorite(
                    ConversationId(decode_id(&room)?),
                    EventId(decode_id(&id)?),
                    present,
                )?;
                return self.organization_view();
            }
            Request::ContactState { room } => {
                return Ok(self.contact_view(
                    self.local
                        .native_contact_state(ConversationId(decode_id(&room)?))?,
                ));
            }
            Request::DecideAdmission { room, accept } => {
                let contact = self
                    .local
                    .decide_native_request(ConversationId(decode_id(&room)?), accept)?;
                return Ok(self.contact_view(contact));
            }
            Request::BlockPeer { room, blocked } => {
                let contact = self
                    .local
                    .block_native_peer(ConversationId(decode_id(&room)?), blocked)?;
                return Ok(self.contact_view(contact));
            }
            Request::SetRequestsAllowed { room, allowed } => {
                let contact = self
                    .local
                    .allow_native_requests(ConversationId(decode_id(&room)?), allowed)?;
                return Ok(self.contact_view(contact));
            }
            Request::Send {
                room,
                text,
                nonce,
                reply_to,
            } => {
                let room = ConversationId(decode_id(&room)?);
                let reply_to = reply_to
                    .map(|value| {
                        self.local
                            .native_message_target(room, EventId(decode_id(&value)?))
                    })
                    .transpose()?;
                self.stage(room, &nonce, MessageAction::Text { text, reply_to })?
            }
            Request::Edit {
                room,
                id,
                nonce,
                text,
            } => {
                let room = ConversationId(decode_id(&room)?);
                let target = self
                    .local
                    .native_message_target(room, EventId(decode_id(&id)?))?;
                self.stage(room, &nonce, MessageAction::Edit { target, text })?
            }
            Request::Delete { room, id, nonce } => {
                let room = ConversationId(decode_id(&room)?);
                let target = self
                    .local
                    .native_message_target(room, EventId(decode_id(&id)?))?;
                self.stage(room, &nonce, MessageAction::Delete { target })?
            }
            Request::React {
                room,
                id,
                nonce,
                emoji,
                present,
            } => {
                let room = ConversationId(decode_id(&room)?);
                let target = self
                    .local
                    .native_message_target(room, EventId(decode_id(&id)?))?;
                self.stage(
                    room,
                    &nonce,
                    MessageAction::Reaction {
                        target,
                        emoji,
                        present,
                    },
                )?
            }
            Request::Hide { room, id } => {
                let room = ConversationId(decode_id(&room)?);
                self.local.hide_native(room, EventId(decode_id(&id)?))?;
                room
            }
            Request::Retry { room, id } => {
                let room = ConversationId(decode_id(&room)?);
                self.local.retry_native(room, EventId(decode_id(&id)?))?;
                room
            }
            Request::Refresh { room } => {
                let room = ConversationId(decode_id(&room)?);
                self.refresh(room)?;
                room
            }
            Request::SetOffline { offline } => {
                self.offline = offline;
                return Ok(View {
                    offline,
                    ..View::default()
                });
            }
        };
        Ok(View {
            rooms: Some(self.local.native_rooms()?),
            messages: Some(self.local.native_timeline(room)?),
            offline: self.offline,
            ..View::default()
        })
    }
}

/// # Safety
/// `path` is NUL-terminated UTF-8. `key` points to 32 bytes valid during the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iskra_x_native_open(path: *const c_char, key: *const u8) -> u64 {
    std::panic::catch_unwind(|| {
        if path.is_null() || key.is_null() {
            return 0;
        }
        let Ok(path) = (unsafe { CStr::from_ptr(path) }).to_str() else {
            return 0;
        };
        let key = unsafe { &*key.cast::<Digest>() };
        let Ok(session) = NativeFixture::open(Path::new(path), key) else {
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
/// `request` points to `length` bytes valid during the call. Free the result once
/// with `iskra_x_native_free` from the same library instance.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iskra_x_native_request(
    id: u64,
    request: *const u8,
    length: usize,
) -> *mut c_char {
    std::panic::catch_unwind(|| {
        let result = (|| {
            if request.is_null() || length > MAX_REQUEST {
                return Err(SdkError::InvalidRequest);
            }
            let input = unsafe { std::slice::from_raw_parts(request, length) };
            let command = serde_json::from_slice(input).map_err(|_| SdkError::InvalidRequest)?;
            let mut sessions = SESSIONS.lock().map_err(|_| SdkError::Storage)?;
            let session = sessions.get_mut(&id).ok_or(SdkError::InvalidRequest)?;
            session.execute(command)
        })();
        let response = match result {
            Ok(data) => Response {
                version: API_VERSION,
                data: Some(data),
                error: None,
            },
            Err(error) => Response {
                version: API_VERSION,
                data: None,
                error: Some(error),
            },
        };
        serde_json::to_vec(&response)
            .ok()
            .and_then(|bytes| CString::new(bytes).ok())
            .map(CString::into_raw)
            .unwrap_or(std::ptr::null_mut())
    })
    .unwrap_or(std::ptr::null_mut())
}

/// # Safety
/// `pointer` is null or the result of `iskra_x_native_request` from this library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iskra_x_native_free(pointer: *mut c_char) {
    if !pointer.is_null() {
        drop(unsafe { CString::from_raw(pointer) });
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn iskra_x_native_close(id: u64) {
    if let Ok(mut sessions) = SESSIONS.lock() {
        sessions.remove(&id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use serde_json::{Value, json};
    use tempfile::tempdir;

    fn call(session: u64, command: Value) -> Value {
        let body = serde_json::to_vec(&command).unwrap();
        let result = unsafe { iskra_x_native_request(session, body.as_ptr(), body.len()) };
        assert!(!result.is_null());
        let reply = unsafe { CStr::from_ptr(result) }.to_bytes();
        let result_json: Value = serde_json::from_slice(reply).unwrap();
        unsafe { iskra_x_native_free(result) };
        assert_eq!(result_json["version"], 1);
        result_json
    }

    #[test]
    fn organization_and_blocking_are_persistent_and_use_verified_room_ids() {
        let directory = tempdir().unwrap();
        let path = CString::new(directory.path().join("chat.sqlite3").to_str().unwrap()).unwrap();
        let storage_key = [11; 32];
        let folder = hex::encode([12; 32]);
        let open = || unsafe { iskra_x_native_open(path.as_ptr(), storage_key.as_ptr()) };
        let session = open();
        let opened = call(session, json!({"command":"list"}));
        let room = opened["data"]["rooms"][0]["id"].as_str().unwrap();
        let send = |nonce| json!({"command":"send","room":room,"text":"favorite test","nonce":hex::encode([nonce;32])});
        let sent = call(session, send(13));
        let message = sent["data"]["messages"][0]["id"].as_str().unwrap();
        call(
            session,
            json!({"command":"create_folder","id":folder,"name":"Friends"}),
        );
        call(
            session,
            json!({"command":"set_folder_room","id":folder,"room":room,"present":true}),
        );
        call(
            session,
            json!({"command":"set_favorite","id":message,"room":room,"present":true}),
        );
        let contact = |blocked| json!({"command":"block_peer","room":room,"blocked":blocked});
        assert_eq!(
            call(session, contact(true))["data"]["contact"]["status"],
            "blocked"
        );
        iskra_x_native_close(session);

        let session = open();
        let saved = call(session, json!({"command":"organization"}));
        let saved = &saved["data"]["organization"];
        assert_eq!(saved["folders"][0]["rooms"], json!([room]));
        assert_eq!(saved["favorites"][0]["message"], message);
        assert_eq!(call(session, send(14))["error"], "policy");
        assert_eq!(
            call(session, contact(false))["data"]["contact"]["status"],
            "accepted"
        );
        call(
            session,
            json!({"command":"delete","room":room,"id":message,"nonce":hex::encode([16;32])}),
        );
        let updated = call(session, json!({"command":"organization"}));
        assert_eq!(updated["data"]["organization"]["favorites"], json!([]));
        assert_eq!(
            call(
                session,
                json!({"command":"set_favorite","room":room,"id":message,"present":true})
            )["error"],
            "invalid_request"
        );
        iskra_x_native_close(session);
    }

    #[test]
    fn native_ffi_preserves_the_offline_queue_and_reply_reference() {
        let directory = tempdir().unwrap();
        let path = CString::new(directory.path().join("chat.sqlite3").to_str().unwrap()).unwrap();
        let key = [24; 32];
        let nonce = hex::encode([42; 32]);
        let session = unsafe { iskra_x_native_open(path.as_ptr(), key.as_ptr()) };
        assert_ne!(session, 0);
        let rooms = call(session, json!({"command": "list"}));
        let room = rooms["data"]["rooms"][0]["id"].as_str().unwrap();
        assert_eq!(rooms["data"]["rooms"][0]["profile"], "native");
        assert_eq!(rooms["data"]["offline"], false);
        assert_eq!(
            call(session, json!({"command": "set_offline", "offline": true}))["data"]["offline"],
            true
        );
        let send = json!({"command":"send", "room":room, "text":"Первое", "nonce":nonce});
        let queued = call(session, send.clone());
        let first = &queued["data"]["messages"][0];
        let first_id = first["id"].as_str().unwrap();
        assert_eq!(first["status"], "queued");
        assert_eq!(first["text"], "Первое");
        assert_eq!(
            call(session, json!({"command":"refresh", "room":room}))["data"]["messages"][0]["status"],
            "queued"
        );
        assert_eq!(
            call(
                session,
                json!({"command":"timeline", "room":room, "authority":"claim"})
            )["error"],
            "invalid_request"
        );
        iskra_x_native_close(session);
        assert_eq!(
            unsafe { iskra_x_native_open(path.as_ptr(), [25; 32].as_ptr()) },
            0
        );
        let session = unsafe { iskra_x_native_open(path.as_ptr(), key.as_ptr()) };
        assert_ne!(session, 0);
        let reopened = call(session, json!({"command": "timeline", "room":room}));
        assert_eq!(reopened["data"]["messages"][0], *first);
        assert_eq!(call(session, send)["data"]["messages"][0], *first);
        let refreshed = call(session, json!({"command":"refresh", "room":room}));
        let messages = refreshed["data"]["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["id"], first_id);
        assert_eq!(messages[0]["status"], "sent");
        assert_eq!(messages[1]["outgoing"], false);
        assert_eq!(messages[1]["text"], "Authenticated native reply");
        assert_ne!(messages[1]["sender_id"], messages[0]["sender_id"]);
        let reply = call(
            session,
            json!({"command":"send", "room":room, "text":"Ответ", "nonce":hex::encode([43;32]),
                   "reply_to":messages[1]["id"]}),
        );
        assert_eq!(reply["data"]["messages"][2]["reply_to"], messages[1]["id"]);
        iskra_x_native_close(session);
        assert_eq!(
            call(session, json!({"command": "list"}))["error"],
            "invalid_request"
        );
    }

    #[test]
    fn native_ffi_mutations_keep_authority_and_durable_tombstones() {
        let directory = tempdir().unwrap();
        let path =
            CString::new(directory.path().join("actions.sqlite3").to_str().unwrap()).unwrap();
        let key = [29; 32];
        let session = unsafe { iskra_x_native_open(path.as_ptr(), key.as_ptr()) };
        assert_ne!(session, 0);
        let list = call(session, json!({"command":"list"}));
        let room = list["data"]["rooms"][0]["id"].as_str().unwrap();
        assert_eq!(
            list["data"]["actions"],
            json!([
                "edit",
                "delete",
                "react",
                "hide",
                "search",
                "room_preferences",
                "organization",
                "requests"
            ])
        );
        let sent = call(
            session,
            json!({"command":"send", "room":room, "text":"First", "nonce":hex::encode([61; 32])}),
        );
        let own = sent["data"]["messages"][0]["id"].as_str().unwrap();
        let with_reply = call(session, json!({"command":"refresh", "room":room}));
        let peer = with_reply["data"]["messages"][1]["id"].as_str().unwrap();
        let edit = |id| {
            json!({"command":"edit", "room":room, "id":id, "text":"Changed",
                              "nonce":hex::encode([62; 32])})
        };
        assert_eq!(call(session, edit(peer))["error"], "policy");
        let edited = call(session, edit(own));
        assert_eq!(edited["data"]["messages"][0]["text"], "Changed");
        assert_eq!(edited["data"]["messages"][0]["edited"], true);
        let search = |query| json!({"command":"search", "query":query});
        assert_eq!(
            call(session, search("change"))["data"]["matches"],
            json!([{"room":room, "message":own, "text":"Changed"}])
        );
        assert_eq!(call(session, search("First"))["data"]["matches"], json!([]));
        let react = |emoji, present, nonce| {
            json!({"command":"react", "room":room, "id":peer, "emoji":emoji,
                   "present":present, "nonce":hex::encode([nonce; 32])})
        };
        assert_eq!(
            call(session, react("not an emoji", true, 63))["error"],
            "invalid_request"
        );
        let reacted = call(session, react("👩‍💻", true, 63));
        assert_eq!(
            reacted["data"]["messages"][1]["reactions"],
            json!([{"emoji":"👩‍💻", "count":1, "selected":true}])
        );
        let unreacted = call(session, react("👩‍💻", false, 64));
        assert_eq!(unreacted["data"]["messages"][1]["reactions"], json!([]));
        let delete =
            |id| json!({"command":"delete", "room":room, "id":id, "nonce":hex::encode([65;32])});
        assert_eq!(call(session, delete(peer))["error"], "policy");
        let deleted = call(session, delete(own));
        assert_eq!(deleted["data"]["messages"][0]["deleted"], true);
        assert_eq!(deleted["data"]["messages"][0]["id"], own);
        assert!(deleted["data"]["messages"][0]["text"].is_null());
        assert_eq!(
            call(session, search("change"))["data"]["matches"],
            json!([])
        );
        let hidden = call(session, json!({"command":"hide", "room":room, "id":peer}));
        assert_eq!(hidden["data"]["messages"].as_array().unwrap().len(), 1);
        iskra_x_native_close(session);

        let session = unsafe { iskra_x_native_open(path.as_ptr(), key.as_ptr()) };
        assert_ne!(session, 0);
        let refreshed = call(session, json!({"command":"refresh", "room":room}));
        assert_eq!(
            refreshed["data"]["messages"][0],
            deleted["data"]["messages"][0]
        );
        assert_eq!(refreshed["data"]["messages"].as_array().unwrap().len(), 1);
        assert_eq!(
            call(session, delete(own))["data"]["messages"],
            refreshed["data"]["messages"]
        );
        iskra_x_native_close(session);
    }

    #[test]
    fn native_ffi_preferences_preserve_v3_history_and_reopen() {
        let directory = tempdir().unwrap();
        let sqlite = directory.path().join("preferences.sqlite3");
        let path = CString::new(sqlite.to_str().unwrap()).unwrap();
        let key = [30; 32];
        let session = unsafe { iskra_x_native_open(path.as_ptr(), key.as_ptr()) };
        assert_ne!(session, 0);
        let list = call(session, json!({"command":"list"}));
        let room = list["data"]["rooms"][0]["id"].as_str().unwrap();
        let search = json!({"command":"search", "query":"migration"});
        let sent = call(
            session,
            json!({"command":"send", "room":room, "text":"Migration history", "nonce":hex::encode([67; 32])}),
        );
        let message = sent["data"]["messages"][0]["id"].as_str().unwrap();
        let search_before = call(session, search.clone());
        assert_eq!(search_before["data"]["matches"][0]["message"], message);
        iskra_x_native_close(session);

        let v3 = Connection::open(&sqlite).unwrap();
        crate::storage::apply_key(&v3, &key).unwrap();
        crate::storage::remove_organization_and_group_tables_for_migration(&v3).unwrap();
        v3.execute_batch("DROP TABLE native_room_preferences; PRAGMA user_version=3;")
            .unwrap();
        drop(v3);

        let session = unsafe { iskra_x_native_open(path.as_ptr(), key.as_ptr()) };
        assert_ne!(session, 0);
        assert_eq!(call(session, search.clone()), search_before);
        let get = json!({"command":"room_preferences", "room":room});
        let initial = call(session, get.clone());
        assert_eq!(initial["data"]["preferences"]["state"]["revision"], 0);
        assert_eq!(initial["data"]["preferences"]["pinned_rooms"], json!([]));
        let update = |revision, change| {
            call(
                session,
                json!({"command":"update_room_preferences", "room":room,
                                 "revision":revision, "change":change}),
            )
        };
        assert_eq!(
            update(0, json!({"kind":"draft", "text":"  Черновик 👩‍💻\n"}))["data"]["preferences"]["state"]
                ["revision"],
            1
        );
        assert_eq!(
            update(0, json!({"kind":"draft", "text":null}))["error"],
            "operation_conflict"
        );
        assert_eq!(
            update(1, json!({"kind":"archive", "archived":true}))["data"]["preferences"]["state"]["archived"],
            true
        );
        assert_eq!(
            update(2, json!({"kind":"pin", "pinned":true}))["data"]["preferences"]["pinned_rooms"],
            json!([room])
        );
        assert_eq!(
            update(3, json!({"kind":"mark_read", "id":message}))["data"]["preferences"]["state"]["last_read"],
            message
        );
        let expected = update(4, json!({"kind":"mark_unread", "marked_unread":true}));
        assert_eq!(
            expected["data"]["preferences"]["state"]["marked_unread"],
            true
        );
        assert_eq!(
            call(
                session,
                json!({"command":"reorder_room_pins", "previous":[], "next":[room]})
            )["error"],
            "operation_conflict"
        );
        assert_eq!(
            call(
                session,
                json!({"command":"reorder_room_pins", "previous":[room], "next":[room]})
            )["data"]["preferences"]["pinned_rooms"],
            json!([room])
        );
        iskra_x_native_close(session);

        let session = unsafe { iskra_x_native_open(path.as_ptr(), key.as_ptr()) };
        assert_ne!(session, 0);
        assert_eq!(call(session, get), expected);
        assert_eq!(
            call(session, json!({"command":"timeline", "room":room}))["data"]["messages"],
            sent["data"]["messages"]
        );
        assert_eq!(call(session, search), search_before);
        iskra_x_native_close(session);
    }
}
