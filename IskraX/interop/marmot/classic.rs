use std::{
    fs::{self, File},
    path::Path,
};

use cgka_engine::{DEFAULT_CIPHERSUITE, Engine, canonicalization::ConvergenceStatus};
use cgka_traits::{
    EpochState,
    app_event::{MARMOT_APP_EVENT_KIND_CHAT, MarmotAppEvent},
    engine::{CgkaEngine, GroupEvent, KeyPackage, SealedWelcome, SendIntent, SendResult},
    ingest::{IngestOutcome, PeeledContent},
    peeler::InboxSealer,
    storage::MessageStorage,
    types::{GroupId, MessageId},
};
use hkdf::Hkdf;
use nostr::{
    prelude::{Event, Keys, PublicKey, RelayUrl, Timestamp},
    types::url::Url,
};
use sha2::Sha256;
use storage_sqlite::SqliteAccountStorage;
use transport_nostr_peeler::NostrInboxSealer;
use zeroize::Zeroizing;

use crate::{
    Result,
    backend::{
        decode_message, decode_package, encode_message, encode_package, ensure, group_request,
        open_engine,
    },
};

const PROFILE: &str = "marmot-classic-v1";

/// The host must create this from the selected account's explicit opt-in.
pub struct ClassicOptIn {
    account: [u8; 32],
    npub: PublicKey,
    relay: RelayUrl,
}

impl ClassicOptIn {
    pub fn confirmed(account: [u8; 32], npub: PublicKey, endpoint: &str) -> Result<Self> {
        ensure(
            !account.iter().all(|byte| *byte == 0),
            "invalid Iskra account ID",
        )?;
        let relay = RelayUrl::parse(endpoint)?;
        ensure(relay.scheme().is_secure(), "classic route requires WSS")?;
        let url: &Url = (&relay).into();
        ensure(
            url.username().is_empty() && url.password().is_none() && url.fragment().is_none(),
            "classic relay URL contains credentials or a fragment",
        )?;
        Ok(Self {
            account,
            npub,
            relay,
        })
    }

    pub fn relay(&self) -> &str {
        self.relay.as_str()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RoomId(GroupId);

impl RoomId {
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self(GroupId::new(bytes))
    }

    pub fn as_bytes(&self) -> &[u8] {
        self.0.as_slice()
    }
}

pub struct Invitation(KeyPackage);

pub struct GroupCreated {
    pub room: RoomId,
    pub welcomes: Vec<Event>,
}

/// Token returned by CGKA. It deliberately contains the inner MLS content ID
/// and cannot be constructed from a Nostr relay acknowledgement.
pub struct ReceivedMessage {
    account: [u8; 32],
    receipt: MessageId,
    pub room: RoomId,
    pub author: Vec<u8>,
    pub event_id: String,
    pub text: String,
    pub created_at: u64,
}

pub struct Inbound {
    pub disposition: IngestOutcome,
    pub projection: Projection,
}

pub struct Projection {
    pub messages: Vec<ReceivedMessage>,
    pub other_events: Vec<GroupEvent>,
}

/// Owns one encrypted classic database and its single-writer lease.
/// The host supplies transport explicitly and persists any publication
/// before sending. The adapter only exchanges standard Nostr events.
pub struct ClassicAccount {
    opt_in: ClassicOptIn,
    keys: Keys,
    engine: Engine<SqliteAccountStorage>,
    storage: SqliteAccountStorage,
    inbox: NostrInboxSealer,
    _writer: File,
}

impl ClassicAccount {
    pub fn open(
        root: &Path,
        opt_in: ClassicOptIn,
        keys: Keys,
        platform_storage_key: &[u8; 32],
    ) -> Result<Self> {
        ensure(
            opt_in.npub == keys.public_key(),
            "classic transport identity differs from opt-in",
        )?;
        let directory = root.join(PROFILE).join(hex::encode(opt_in.account));
        fs::create_dir_all(&directory)?;
        let writer = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join("writer.lock"))?;
        writer.try_lock()?;

        // The input is the independently provisioned platform key. Profile,
        // Iskra account and Nostr identity are context, never key material.
        let mut storage_key = Zeroizing::new([0; 32]);
        let mut namespace = [0; 64];
        namespace[..32].copy_from_slice(&opt_in.account);
        namespace[32..].copy_from_slice(&opt_in.npub.to_bytes());
        Hkdf::<Sha256>::new(Some(PROFILE.as_bytes()), platform_storage_key)
            .expand(&namespace, storage_key.as_mut())
            .map_err(|_| "classic storage key derivation failed")?;
        let (engine, storage, inbox) = open_engine(
            &directory.join("state.sqlite3"),
            &storage_key,
            &keys,
            DEFAULT_CIPHERSUITE,
        )?;
        Ok(Self {
            opt_in,
            keys,
            engine,
            storage,
            inbox,
            _writer: writer,
        })
    }

    pub fn relay(&self) -> &str {
        self.opt_in.relay()
    }

    #[cfg(feature = "app-sdk")]
    pub(crate) fn storage(&self) -> SqliteAccountStorage {
        self.storage.clone()
    }

    #[cfg(feature = "app-sdk")]
    pub(crate) fn reset_engine(&mut self) -> Result<()> {
        (self.engine, self.inbox) =
            crate::backend::attach_engine(&self.storage, &self.keys, DEFAULT_CIPHERSUITE)?;
        Ok(())
    }

    #[cfg(feature = "app-sdk")]
    pub(crate) fn route_id(&self, room: &RoomId) -> Result<Vec<u8>> {
        self.engine
            .group_context(&room.0)?
            .transport_group_id()
            .ok_or("classic room has no Nostr route".into())
    }

    #[cfg(feature = "app-sdk")]
    pub(crate) fn room_title(&self, room: &RoomId) -> Result<String> {
        Ok(self.engine.group_record(&room.0)?.name)
    }

    #[cfg(feature = "app-sdk")]
    pub(crate) async fn invitation_sender(&self, event: &Event) -> Result<PublicKey> {
        let opened = self.inbox.unseal(&decode_message(event)?).await?;
        ensure(
            matches!(opened.content, PeeledContent::Welcome { .. }),
            "classic inbox event is not a Welcome",
        )?;
        let sender = opened
            .sender
            .ok_or("classic Welcome lacks an authenticated sender")?;
        Ok(PublicKey::from_slice(sender.as_slice())?)
    }

    pub async fn prepare_key_package(&mut self) -> Result<Event> {
        let package = self
            .engine
            .fresh_key_package_for_ciphersuite(DEFAULT_CIPHERSUITE)
            .await?;
        encode_package(&self.keys, self.engine.self_id(), package, self.relay())
    }

    pub fn validate_invitation(&self, event: &Event, expected: PublicKey) -> Result<Invitation> {
        Ok(Invitation(decode_package(
            &self.engine,
            event,
            expected,
            u16::from(DEFAULT_CIPHERSUITE),
        )?))
    }

    pub async fn create_group(
        &mut self,
        title: String,
        invitees: Vec<Invitation>,
    ) -> Result<GroupCreated> {
        let request = group_request(
            title,
            invitees.into_iter().map(|invitee| invitee.0).collect(),
            self.relay(),
        )?;
        let (room, create) = self.engine.create_group(request).await?;
        let SendResult::FoundingGroupCreated { welcomes } = create else {
            return Err("classic group creation did not produce Welcomes".into());
        };
        let mut sealed = Vec::new();
        for welcome in &welcomes {
            sealed.push(SealedWelcome {
                local_id: welcome.local_id.clone(),
                message: self.inbox.seal_welcome(welcome).await?,
            });
        }
        let events = sealed
            .iter()
            .map(|welcome| encode_message(&welcome.message))
            .collect::<Result<_>>()?;
        self.engine.bind_sealed_welcomes(&sealed, None)?;
        Ok(GroupCreated {
            room: RoomId(room),
            welcomes: events,
        })
    }

    pub async fn join_group(&mut self, event: &Event, inviter: PublicKey) -> Result<RoomId> {
        let message = decode_message(event)?;
        let opened = self.inbox.unseal(&message).await?;
        ensure(
            matches!(opened.content, PeeledContent::Welcome { .. }),
            "classic inbox event is not a Welcome",
        )?;
        ensure(
            opened
                .sender
                .as_ref()
                .is_some_and(|sender| sender.as_slice() == inviter.to_bytes()),
            "classic Welcome is from another inviter",
        )?;
        Ok(RoomId(self.engine.join_welcome(message, opened).await?))
    }

    pub async fn prepare_text(&mut self, room: &RoomId, text: String) -> Result<Event> {
        Ok(self.prepare_application_text(room, text).await?.0)
    }

    pub(crate) async fn prepare_application_text(
        &mut self,
        room: &RoomId,
        text: String,
    ) -> Result<(Event, String)> {
        let Some(EpochState::Stable { .. }) = self.engine.epoch_state(&room.0) else {
            return Err("classic room has no settled epoch for this send".into());
        };
        let epoch = self.engine.epoch_pin(&room.0)?;
        let payload = MarmotAppEvent::new(
            hex::encode(self.engine.self_id().as_slice()),
            Timestamp::now().as_secs(),
            MARMOT_APP_EVENT_KIND_CHAT,
            vec![],
            &text,
        )
        .encode()?;
        let intent = SendIntent::AppMessage {
            group_id: room.0.clone(),
            payload,
            expected_epoch: Some(epoch),
            only_to_members: None,
        };
        let SendResult::ApplicationMessage {
            msg, app_event_id, ..
        } = self.engine.send(intent).await?
        else {
            return Err("classic engine did not return a publishable message".into());
        };
        Ok((encode_message(&msg)?, app_event_id))
    }

    pub async fn ingest(&mut self, event: &Event) -> Result<Inbound> {
        let incoming = decode_message(event)?;
        let disposition = self.engine.ingest(incoming).await?;
        Ok(Inbound {
            disposition,
            projection: self.drain_projection()?,
        })
    }

    pub fn converge(&mut self, room: &RoomId) -> Result<(ConvergenceStatus, Projection)> {
        let result = self.engine.converge_stored_openmls_messages(&room.0)?;
        Ok((result.convergence_status, self.drain_projection()?))
    }

    pub fn drain_projection(&mut self) -> Result<Projection> {
        let mut messages = Vec::new();
        let mut other_events = Vec::new();
        for event in self.engine.drain_events() {
            if let GroupEvent::MessageReceived {
                group_id,
                message_id,
                sender,
                payload,
                ..
            } = &event
                && let app = MarmotAppEvent::decode(payload)?
                && app.kind == MARMOT_APP_EVENT_KIND_CHAT
            {
                messages.push(ReceivedMessage {
                    account: self.opt_in.account,
                    receipt: message_id.clone(),
                    room: RoomId(group_id.clone()),
                    author: sender.as_slice().to_vec(),
                    event_id: app.id,
                    text: app.content,
                    created_at: app.created_at,
                });
            } else {
                other_events.push(event);
            }
        }
        Ok(Projection {
            messages,
            other_events,
        })
    }

    pub fn acknowledge_text(&mut self, message: &ReceivedMessage) -> Result<()> {
        ensure(
            message.account == self.opt_in.account,
            "delivery receipt belongs to another account",
        )?;
        self.storage
            .delete_pending_application_events(std::slice::from_ref(&message.receipt))?;
        Ok(())
    }
}
