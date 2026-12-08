use std::collections::{BTreeMap, BTreeSet};

use iskra_x_core::{accounts::digest, messages::Projection, organization_sync::OrganizationSync};
use serde::{Deserialize, Serialize};

use super::*;
use crate::{group_workspace_api::id, native_groups::load_projection};

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum OrganizationChange {
    Archive {
        room: String,
        archived: bool,
    },
    Pin {
        room: String,
        pinned: bool,
    },
    ManualUnread {
        room: String,
        unread: bool,
    },
    ReadAnchor {
        room: String,
        message: Option<String>,
    },
    Favorite {
        room: String,
        message: String,
        present: bool,
    },
    Folder {
        id: String,
        name: Option<String>,
    },
    FolderRoom {
        folder: String,
        room: String,
        present: bool,
    },
}

#[derive(Default, Serialize)]
struct OrganizationView {
    archived_rooms: Vec<String>,
    pinned_rooms: Vec<String>,
    unread_rooms: Vec<String>,
    read_anchors: Vec<Anchor>,
    favorites: Vec<Favorite>,
    folders: Vec<Folder>,
}

#[derive(Serialize)]
struct Anchor {
    room: String,
    message: String,
}

#[derive(Serialize)]
struct Favorite {
    room: String,
    message: String,
    text: String,
}

#[derive(Serialize)]
struct Folder {
    id: String,
    name: String,
    rooms: Vec<String>,
}

fn visible_rooms(db: &Connection) -> Result<BTreeSet<ConversationId>> {
    let mut statement = db.prepare(
        "SELECT room FROM native_group_workspace_rooms AS workspace
         WHERE NOT EXISTS(SELECT 1 FROM native_organization_sync WHERE room=workspace.room)",
    )?;
    let rows = statement.query_map([], |row| row.get::<_, Vec<u8>>(0))?;
    rows.map(|row| {
        Ok(ConversationId(
            row?.try_into().map_err(|_| SdkError::Storage)?,
        ))
    })
    .collect()
}

fn checked_room(db: &Connection, value: &str) -> Result<ConversationId> {
    let room = ConversationId(id(value)?);
    let known: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM native_group_workspace_rooms WHERE room=?1)
            AND NOT EXISTS(SELECT 1 FROM native_organization_sync WHERE room=?1)",
        [&room.0[..]],
        |row| row.get(0),
    )?;
    if !known {
        return Err(SdkError::UnknownRoom);
    }
    Ok(room)
}

fn message_text(history: &Projection, event: EventId) -> Option<&str> {
    history.visible_text(history.known_message(event)?)
}

fn checked_message(db: &Connection, room: ConversationId, value: &str) -> Result<EventId> {
    let message = EventId(id(value)?);
    let (_, history) = load_projection(db, room)?;
    if message_text(&history, message).is_none() {
        return Err(SdkError::Policy);
    }
    Ok(message)
}

impl OrganizationChange {
    fn delta(self, db: &Connection, state: &OrganizationSync) -> Result<Change> {
        Ok(match self {
            Self::Archive { room, archived } => Change::Archive {
                room: checked_room(db, &room)?,
                archived,
            },
            Self::Pin { room, pinned } => {
                let room = checked_room(db, &room)?;
                let mut rooms = state.pins().to_vec();
                if pinned && !rooms.contains(&room) {
                    rooms.insert(0, room);
                } else if !pinned {
                    rooms.retain(|candidate| *candidate != room);
                }
                Change::OrderedPins { rooms }
            }
            Self::ManualUnread { room, unread } => Change::ManualUnread {
                room: checked_room(db, &room)?,
                unread,
            },
            Self::ReadAnchor { room, message } => {
                let room = checked_room(db, &room)?;
                let message = message
                    .as_deref()
                    .map(|message| checked_message(db, room, message))
                    .transpose()?;
                Change::ReadAnchor { room, message }
            }
            Self::Favorite {
                room,
                message,
                present,
            } => {
                let room = checked_room(db, &room)?;
                let message = if present {
                    checked_message(db, room, &message)?
                } else {
                    EventId(id(&message)?)
                };
                Change::Favorite {
                    room,
                    message,
                    present,
                }
            }
            Self::Folder { id: folder, name } => Change::Folder {
                id: id(&folder)?,
                name,
            },
            Self::FolderRoom {
                folder,
                room,
                present,
            } => {
                let folder = id(&folder)?;
                if state.folder_name(folder).is_none() {
                    return Err(SdkError::Policy);
                }
                Change::FolderRoom {
                    folder,
                    room: checked_room(db, &room)?,
                    present,
                }
            }
        })
    }
}

impl OrganizationView {
    fn load(db: &Connection, state: &OrganizationSync) -> Result<Self> {
        let visible = visible_rooms(db)?;
        let mut view = Self {
            pinned_rooms: state
                .pins()
                .iter()
                .filter(|room| visible.contains(room))
                .map(|room| hex::encode(room.0))
                .collect(),
            ..Self::default()
        };
        let mut history = BTreeMap::new();
        for change in state.winning_changes() {
            match change {
                Change::Folder {
                    id,
                    name: Some(name),
                } => view.folders.push(Folder {
                    id: hex::encode(id),
                    name: name.clone(),
                    rooms: state
                        .folder_rooms(*id)
                        .into_iter()
                        .filter(|room| visible.contains(room))
                        .map(|room| hex::encode(room.0))
                        .collect(),
                }),
                Change::Archive {
                    room,
                    archived: true,
                } if visible.contains(room) => {
                    view.archived_rooms.push(hex::encode(room.0));
                }
                Change::ManualUnread { room, unread: true } if visible.contains(room) => {
                    view.unread_rooms.push(hex::encode(room.0));
                }
                Change::Favorite {
                    room,
                    message,
                    present: true,
                }
                | Change::ReadAnchor {
                    room,
                    message: Some(message),
                } if visible.contains(room) => {
                    use std::collections::btree_map::Entry;
                    let projection = match history.entry(*room) {
                        Entry::Occupied(entry) => entry.into_mut(),
                        Entry::Vacant(entry) => entry.insert(load_projection(db, *room)?.1),
                    };
                    let Some(text) = message_text(projection, *message) else {
                        continue;
                    };
                    let room = hex::encode(room.0);
                    let message = hex::encode(message.0);
                    if matches!(change, Change::Favorite { .. }) {
                        view.favorites.push(Favorite {
                            room,
                            message,
                            text: text.to_owned(),
                        });
                    } else {
                        view.read_anchors.push(Anchor { room, message });
                    }
                }
                _ => {}
            }
        }
        Ok(view)
    }
}

impl Workspace<'_, '_> {
    pub(crate) fn organization(&self) -> Result<Value> {
        let Some(room) = settings_room(self.groups.db)? else {
            return Ok(json!({"organization":OrganizationView::default(),"shared":false}));
        };
        let author = self.authority(&self.local_package(room)?)?;
        let state = self.groups.organization_sync(room, author.trusted())?;
        let view = OrganizationView::load(self.groups.db, &state)?;
        Ok(json!({"organization":view,"shared":true}))
    }

    pub(crate) fn change_organization(
        &mut self,
        nonce: Digest,
        change: OrganizationChange,
    ) -> Result<Value> {
        let room = settings_room(self.groups.db)?.ok_or(SdkError::Policy)?;
        let author = self.authority(&self.local_package(room)?)?;
        let mut intent = b"Iskra X group organization intent v1\0".to_vec();
        serde_json::to_writer(&mut intent, &change).map_err(|_| SdkError::InvalidRequest)?;
        self.groups.stage_organization_intent(
            room,
            author.trusted(),
            nonce,
            digest(&intent),
            |db, state| change.delta(db, state),
        )?;
        self.organization()
    }
}
