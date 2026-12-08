use std::{
    future::Future,
    path::Path,
    task::{Context, Poll, Waker},
};

use cgka_traits::StorageProvider;
use nostr::prelude::{Event, EventId, Keys, PublicKey};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use storage_sqlite::SqliteAccountStorage;
use transport_nostr_adapter::KIND_MARMOT_KEY_PACKAGE;

use crate::{
    Result,
    backend::ensure,
    classic::{ClassicAccount, ClassicOptIn, Projection, RoomId},
    classic_wire::RelayRoute,
};

const PROFILE: &str = "marmot_classic";
const SCHEMA: &str = include_str!("classic_schema.sql");
const MAX_APP_TEXT: usize = 32 * 1024;
const ROOM_QUERY_LIMIT: usize = 128;
const FLUSH_LIMIT: i64 = 16;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    relay: String,
    consent: String,
    #[cfg(feature = "loopback-sdk")]
    tls_certificate: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Request {
    Snapshot {
        room: Option<String>,
    },
    PublishKeyPackage,
    Create {
        operation: String,
        title: String,
        peers: Vec<String>,
        consent: String,
    },
    Invitations,
    Join {
        event_id: String,
        inviter: String,
        consent: String,
    },
    Send {
        room: String,
        operation: String,
        text: String,
    },
    Sync {
        room: Option<String>,
    },
}

pub(crate) struct Session {
    account: ClassicAccount,
    pub(crate) account_id: [u8; 32],
    pub(crate) npub: PublicKey,
    route: RelayRoute,
    invalid: bool,
}

impl Session {
    pub(crate) fn open(
        path: &Path,
        key: &[u8; 32],
        account_id: [u8; 32],
        keys: Keys,
        config: Config,
    ) -> Result<Self> {
        consent(&config.consent)?;
        let npub = keys.public_key();
        let opt_in = ClassicOptIn::confirmed(account_id, npub, &config.relay)?;
        #[cfg(feature = "loopback-sdk")]
        let certificate = {
            use base64::{Engine as _, engine::general_purpose::STANDARD};
            config
                .tls_certificate
                .map(|pem| STANDARD.decode(pem))
                .transpose()?
        };
        #[cfg(not(feature = "loopback-sdk"))]
        let certificate = None;
        let route = RelayRoute::new(opt_in.relay(), certificate)?;
        let account = ClassicAccount::open(path, opt_in, keys, key)?;
        let storage = account.storage();
        storage.with_transaction::<_, Box<dyn std::error::Error + Send + Sync>, _>(|storage| {
            let saved = storage.with_iskra_host_connection(|db| {
                db.execute_batch(SCHEMA)?;
                db.execute(
                    "INSERT OR IGNORE INTO iskra_classic_route VALUES (1, ?1)",
                    [account.relay()],
                )?;
                db.query_row("SELECT endpoint FROM iskra_classic_route", [], |row| {
                    row.get::<_, String>(0)
                })
            })?;
            ensure(
                saved == account.relay(),
                "classic route differs from the enrolled endpoint",
            )
        })?;
        Ok(Self {
            account,
            account_id,
            npub,
            route,
            invalid: false,
        })
    }

    pub(crate) fn dispatch(&mut self, request: Request) -> Result<Value> {
        ensure(!self.invalid, "classic store requires reopening")?;
        match request {
            Request::Snapshot { room } => self.snapshot(room.as_deref(), false),
            Request::PublishKeyPackage => {
                let id = self.transaction(|account, storage| {
                    if let Some(id) = storage.with_iskra_host_connection(|db| {
                        db.query_row(
                            "SELECT wire_id FROM iskra_classic_outbox WHERE kind=?1 LIMIT 1",
                            [KIND_MARMOT_KEY_PACKAGE as i64],
                            |row| row.get::<_, String>(0),
                        )
                        .optional()
                    })? {
                        return Ok(id);
                    }
                    let event = ready(account.prepare_key_package())?;
                    stage_wire(storage, &event, None, None)?;
                    Ok(event.id.to_hex())
                })?;
                let offline = self.flush(None).is_err();
                Ok(json!({"result":"key_package","event_id":id,"offline":offline}))
            }
            Request::Create {
                operation,
                title,
                peers,
                consent: choice,
            } => {
                consent(&choice)?;
                self.create(&operation, title, peers)
            }
            Request::Invitations => self.invitations(),
            Request::Join {
                event_id,
                inviter,
                consent: choice,
            } => {
                consent(&choice)?;
                self.join(&event_id, &inviter)
            }
            Request::Send {
                room,
                operation,
                text,
            } => self.send(&room, &operation, text),
            Request::Sync { room } => {
                let offline = self.sync(room.as_deref()).is_err();
                self.snapshot(room.as_deref(), offline)
            }
        }
    }

    fn transaction<T>(
        &mut self,
        action: impl FnOnce(&mut ClassicAccount, &SqliteAccountStorage) -> Result<T>,
    ) -> Result<T> {
        let storage = self.account.storage();
        let outcome = storage.with_transaction(|tx| action(&mut self.account, tx));
        if outcome.is_err() && self.account.reset_engine().is_err() {
            self.invalid = true;
        }
        outcome
    }

    fn create(&mut self, operation: &str, title: String, peers: Vec<String>) -> Result<Value> {
        valid_operation(operation)?;
        ensure(
            !peers.is_empty() && peers.len() <= 8 && title.len() <= 256,
            "classic group input is outside supported bounds",
        )?;
        let mut peers = peers
            .iter()
            .map(|key| public_key(key))
            .collect::<Result<Vec<_>>>()?;
        peers.sort();
        peers.dedup();
        ensure(
            !peers.contains(&self.npub),
            "classic invitation includes the local account",
        )?;
        let request = serde_json::to_string(&(&title, &peers))?;
        let storage = self.account.storage();
        if let Some((saved, room)) = storage.with_iskra_host_connection(|db| {
            db.query_row(
                "SELECT request, room FROM iskra_classic_admissions WHERE operation=?1",
                [operation],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
        })? {
            ensure(
                saved == request,
                "classic creation operation already names a different group",
            )?;
            return Ok(json!({"result":"room","room":room}));
        }

        let mut invitations = Vec::new();
        for peer in peers {
            let mut candidates = self.route.query(
                json!({"kinds":[KIND_MARMOT_KEY_PACKAGE],"authors":[peer.to_hex()],"limit":16}),
            )?;
            candidates.sort_by_key(|event| std::cmp::Reverse(event.created_at));
            let invitation = candidates
                .iter()
                .find_map(|event| self.account.validate_invitation(event, peer).ok())
                .ok_or("no verified classic KeyPackage for an invited account")?;
            invitations.push(invitation);
        }

        let room = self.transaction(|account, storage| {
            let group = ready(account.create_group(title.clone(), invitations))?;
            let room = hex::encode(group.room.as_bytes());
            enroll_room(storage, &room, &title)?;
            for welcome in group.welcomes {
                stage_wire(storage, &welcome, Some(&room), None)?;
            }
            storage.with_iskra_host_connection(|db| {
                db.execute(
                    "INSERT INTO iskra_classic_admissions VALUES (?1,?2,?3)",
                    params![operation, request, room],
                )
            })?;
            Ok(room)
        })?;
        let offline = self.flush(Some(&room)).is_err();
        Ok(json!({"result":"room","room":room,"offline":offline}))
    }

    fn invitations(&mut self) -> Result<Value> {
        let events = self
            .route
            .query(json!({"kinds":[1059],"#p":[self.npub.to_hex()],"limit":ROOM_QUERY_LIMIT}))?;
        let storage = self.account.storage();
        let accepted = storage.with_iskra_host_connection(|db| {
            let mut rows = db.prepare("SELECT event_id FROM iskra_classic_invitations")?;
            rows.query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<std::collections::BTreeSet<_>>>()
        })?;
        let invitations: Vec<_> = events.iter().filter_map(|event| {
            if accepted.contains(&event.id.to_hex()) {
                return None;
            }
            let inviter = ready(self.account.invitation_sender(event)).ok()?;
            Some(json!({"event_id":event.id.to_hex(),"inviter":inviter.to_hex(),"date":event.created_at.as_secs()}))
        }).collect();
        Ok(json!({"result":"invitations","invitations":invitations}))
    }

    fn join(&mut self, id: &str, inviter: &str) -> Result<Value> {
        let id = EventId::from_hex(id)?;
        let inviter = public_key(inviter)?;
        let event_id = id.to_hex();
        if let Some((saved, room)) = self.account.storage().with_iskra_host_connection(|db| {
            db.query_row(
                "SELECT inviter, room FROM iskra_classic_invitations WHERE event_id=?1",
                [&event_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
        })? {
            ensure(
                saved == inviter.to_hex(),
                "classic Welcome was admitted with another inviter",
            )?;
            return Ok(json!({"result":"room","room":room}));
        }
        let event = self
            .route
            .query(json!({"ids":[id.to_hex()],"limit":1}))?
            .into_iter()
            .find(|event| event.id == id)
            .ok_or("classic Welcome is unavailable")?;
        let room = self.transaction(|account, storage| {
            let room = ready(account.join_group(&event, inviter))?;
            let title = account.room_title(&room)?;
            let id = hex::encode(room.as_bytes());
            enroll_room(storage, &id, &title)?;
            storage.with_iskra_host_connection(|db| {
                db.execute(
                    "INSERT INTO iskra_classic_invitations VALUES(?1,?2,?3)",
                    params![event_id, inviter.to_hex(), id],
                )
            })?;
            Ok(id)
        })?;
        Ok(json!({"result":"room","room":room}))
    }

    fn send(&mut self, room: &str, operation: &str, text: String) -> Result<Value> {
        valid_operation(operation)?;
        ensure(
            !text.is_empty() && text.len() <= MAX_APP_TEXT,
            "classic message is outside supported bounds",
        )?;
        let id = room_id(room)?;
        let sends_as = self.npub.to_hex();
        let message = self.transaction(|account, storage| {
            require_room(storage, room)?;
            if let Some((id, previous)) = storage.with_iskra_host_connection(|db| {
                db.query_row(
                    "SELECT id, text FROM iskra_classic_messages WHERE room=?1 AND operation=?2",
                    params![room, operation],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()
            })? {
                ensure(
                    previous == text,
                    "classic send operation already names another message",
                )?;
                return Ok(id);
            }
            let (wire, app_id) = ready(account.prepare_application_text(&id, text.clone()))?;
            let created_at = i64::try_from(wire.created_at.as_secs())?;
            storage.with_iskra_host_connection(|db| {
                db.execute(
                    "INSERT INTO iskra_classic_messages VALUES (?1,?2,?3,?4,?5,?6,1,0)",
                    params![room, app_id, operation, sends_as, text, created_at],
                )
            })?;
            stage_wire(storage, &wire, Some(room), Some(&app_id))?;
            Ok(app_id)
        })?;
        Ok(json!({"result":"accepted","message":message}))
    }

    fn flush(&mut self, selected_room: Option<&str>) -> Result<()> {
        let storage = self.account.storage();
        let pending = storage.with_iskra_host_connection(|db| {
            let mut statement = db.prepare(
                "SELECT wire_id, room, message, wire FROM iskra_classic_outbox
                 WHERE ?1 IS NULL OR room=?1 ORDER BY seq LIMIT ?2",
            )?;
            statement
                .query_map(params![selected_room, FLUSH_LIMIT], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
        })?;
        for (id, room, message, wire) in pending {
            let event: Event = serde_json::from_str(&wire)?;
            ensure(
                event.id.to_hex() == id,
                "classic outbox wire identity differs",
            )?;
            self.route.publish(&event)?;
            storage.with_transaction::<_, Box<dyn std::error::Error + Send + Sync>, _>(|storage| {
                storage.with_iskra_host_connection(|db| {
                    if let (Some(room), Some(message)) = (&room, &message) {
                        db.execute("UPDATE iskra_classic_messages SET acknowledged=1 WHERE room=?1 AND id=?2", params![room,message])?;
                    }
                    db.execute("DELETE FROM iskra_classic_outbox WHERE wire_id=?1", [&id])?;
                    Ok(())
                })?;
                Ok(())
            })?;
        }
        Ok(())
    }

    fn sync(&mut self, room: Option<&str>) -> Result<()> {
        let storage = self.account.storage();
        if let Some(room) = room {
            require_room(&storage, room)?;
        }
        self.flush(room)?;
        let room = match room {
            Some(room) => {
                require_room(&storage, room)?;
                Some(room.to_owned())
            }
            None => None,
        };
        let rooms = storage.with_iskra_host_connection(|db| {
            let mut statement = db.prepare(
                "SELECT id FROM iskra_classic_rooms WHERE ?1 IS NULL OR id=?1 ORDER BY id",
            )?;
            statement
                .query_map([room], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })?;
        for room in rooms {
            let id = room_id(&room)?;
            let route = hex::encode(self.account.route_id(&id)?);
            let mut events = self
                .route
                .query(json!({"kinds":[445],"#h":[route],"limit":ROOM_QUERY_LIMIT}))?;
            events.sort_by_key(|event| (event.created_at, event.id));
            for event in events {
                if event.kind.as_u16() != 445
                    || !event.tags.iter().any(|tag| {
                        let fields = tag.as_slice();
                        fields.len() == 2 && fields[0] == "h" && fields[1] == route
                    })
                {
                    continue;
                }
                self.transaction(|account, storage| {
                    let incoming = ready(account.ingest(&event))?;
                    persist_projection(account, storage, incoming.projection)?;
                    Ok(())
                })?;
            }
            self.transaction(|account, storage| {
                let (_, projection) = account.converge(&id)?;
                persist_projection(account, storage, projection)
            })?;
        }
        Ok(())
    }

    fn snapshot(&self, room: Option<&str>, offline: bool) -> Result<Value> {
        let storage = self.account.storage();
        if let Some(room) = room {
            require_room(&storage, room)?;
        }
        let (rooms, messages) = storage.with_iskra_host_connection(|db| {
            let mut room_rows = db.prepare("SELECT id, title FROM iskra_classic_rooms ORDER BY title,id")?;
            let rooms = room_rows.query_map([], |row| {
                Ok(json!({"id":row.get::<_, String>(0)?,"title":row.get::<_, String>(1)?,"profile":PROFILE}))
            })?.collect::<rusqlite::Result<Vec<_>>>()?;
            let mut message_rows = db.prepare(
                "SELECT id, operation, author, text, created_at, outgoing, acknowledged
                 FROM iskra_classic_messages WHERE room=?1 ORDER BY created_at,id",
            )?;
            let messages = message_rows.query_map([room], |row| {
                let outgoing: bool = row.get(5)?;
                let acknowledged: bool = row.get(6)?;
                let delivery = if outgoing && !acknowledged { "queued" } else { "sent" };
                Ok(json!({"id":row.get::<_, String>(0)?,"operation":row.get::<_, Option<String>>(1)?,
                    "author":row.get::<_, String>(2)?,"text":row.get::<_, String>(3)?,
                    "created_at":row.get::<_, i64>(4)?,"outgoing":outgoing,"delivery":delivery,"room":room}))
            })?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok((rooms, messages))
        })?;
        Ok(json!({"result":"snapshot","rooms":rooms,"messages":messages,"offline":offline}))
    }

    #[cfg(feature = "fixture")]
    pub(crate) fn fail_outbox_for_test(&self, active: bool) -> Result<()> {
        self.account.storage().with_iskra_host_connection(|db| {
            if active {
                db.execute_batch(
                    "CREATE TEMP TRIGGER iskra_classic_fixture_failure
                    BEFORE INSERT ON iskra_classic_outbox
                    BEGIN SELECT RAISE(FAIL, 'test classic transaction rollback'); END;",
                )
            } else {
                db.execute_batch("DROP TRIGGER IF EXISTS iskra_classic_fixture_failure")
            }
        })?;
        Ok(())
    }
}

fn persist_projection(
    account: &mut ClassicAccount,
    storage: &SqliteAccountStorage,
    projection: Projection,
) -> Result<()> {
    for message in projection.messages {
        let room = hex::encode(message.room.as_bytes());
        let created_at = i64::try_from(message.created_at)?;
        require_room(storage, &room)?;
        storage.with_iskra_host_connection(|db| {
            db.execute(
                "INSERT OR IGNORE INTO iskra_classic_messages VALUES (?1,?2,NULL,?3,?4,?5,0,1)",
                params![
                    room,
                    message.event_id,
                    hex::encode(&message.author),
                    message.text,
                    created_at
                ],
            )
        })?;
        account.acknowledge_text(&message)?;
    }
    Ok(())
}

fn ready<T>(future: impl Future<Output = Result<T>>) -> Result<T> {
    // The local-key engine completes these calls synchronously. A future that
    // yields cannot hold our SQLCipher write transaction across suspension.
    let mut future = std::pin::pin!(future);
    match future
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()))
    {
        Poll::Ready(value) => value,
        Poll::Pending => {
            Err("classic engine requires asynchronous work inside a transaction".into())
        }
    }
}

fn stage_wire(
    storage: &SqliteAccountStorage,
    event: &Event,
    room: Option<&str>,
    message: Option<&str>,
) -> Result<()> {
    let json = serde_json::to_string(event)?;
    storage.with_iskra_host_connection(|db| {
        db.execute(
            "INSERT INTO iskra_classic_outbox(wire_id,room,message,kind,wire) VALUES (?1,?2,?3,?4,?5)",
            params![event.id.to_hex(),room,message,event.kind.as_u16(),json],
        )
    })?;
    Ok(())
}

fn consent(value: &str) -> Result<()> {
    ensure(value == PROFILE, "classic mode requires explicit consent")
}

fn public_key(value: &str) -> Result<PublicKey> {
    Ok(PublicKey::from_slice(&hex::decode(value)?)?)
}

fn room_id(value: &str) -> Result<RoomId> {
    let bytes = hex::decode(value)?;
    ensure(
        !bytes.is_empty() && hex::encode(&bytes) == value,
        "invalid classic room id",
    )?;
    Ok(RoomId::from_bytes(bytes))
}

fn valid_operation(value: &str) -> Result<()> {
    ensure(
        !value.is_empty() && value.len() <= 128 && value.is_ascii(),
        "invalid classic operation id",
    )
}

fn enroll_room(storage: &SqliteAccountStorage, room: &str, title: &str) -> Result<()> {
    storage.with_iskra_host_connection(|db| {
        db.execute(
            "INSERT INTO iskra_classic_rooms VALUES (?1,?2)",
            params![room, title],
        )
    })?;
    Ok(())
}

fn require_room(storage: &SqliteAccountStorage, room: &str) -> Result<()> {
    let exists = storage.with_iskra_host_connection(|db| {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM iskra_classic_rooms WHERE id=?1)",
            [room],
            |row| row.get::<_, bool>(0),
        )
    })?;
    ensure(exists, "classic room has no recorded consent")
}
