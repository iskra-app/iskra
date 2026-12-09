//! Account- and Device-bound local closed channels. The channel manifest
//! carries administrator rights; opaque, individual grants convey reader keys.

use std::{path::Path, time::Duration};

use iskra_x_core::{
    accounts::{
        Digest, HybridSecret,
        channel::{
            AdminId, AdminOffer, Change, ChannelError, ChannelId, Checkpoint, EpochCommitment,
            Manifest, Observed, PostAction, PostId, PostStatus, Posts, PublicationEndorsement,
            ReaderChallenge, Rights, SignedPublication, SignedReaderGrant, Signer, VerifiedHead,
        },
        delivery::{
            Advertisement, DeliverySecret, Purpose, VerifiedDelivery, open_group_payload,
            seal_group_payload,
        },
        native_leaf::{BasicIdentity, LeafAttestation},
        random,
    },
    native_mls::group::MemberIdentity,
};
use nostr::prelude::Keys;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use zeroize::Zeroizing;

use crate::{
    Clock, SdkError, Store,
    account_api::with_selected_native,
    accounts::{AccountStoreError, NativeIdentity},
    native_contacts::CurrentContact,
};

#[path = "channel_public.rs"]
mod public;
#[path = "channel_publication.rs"]
mod publication;
#[path = "channel_reader.rs"]
mod reader;
#[path = "channel_relay.rs"]
mod relay;
pub use public::{PublicCandidate, PublicChannelDescriptor};
pub use relay::{ChannelDelivery, ChannelRelay, ChannelSync};

const VERSION: u32 = 3;
const REQUEST_LIFETIME: u64 = 30;
const MAX_CLEAR_BYTES: usize = 96 * 1024;
type Result<T> = std::result::Result<T, ChannelStoreError>;

#[derive(Debug, thiserror::Error)]
pub enum ChannelStoreError {
    #[error(transparent)]
    Account(#[from] AccountStoreError),
    #[error(transparent)]
    Channel(#[from] ChannelError),
    #[error(transparent)]
    Store(#[from] SdkError),
    #[error(transparent)]
    Relay(#[from] crate::RelayFailure),
}

impl From<rusqlite::Error> for ChannelStoreError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Store(error.into())
    }
}

impl From<iskra_x_core::accounts::AccountError> for ChannelStoreError {
    fn from(error: iskra_x_core::accounts::AccountError) -> Self {
        Self::Channel(error.into())
    }
}

#[derive(Clone, Copy)]
pub struct ChannelTime {
    pub unix: u64,
    pub monotonic: u64,
}

pub struct AdminGrant<'a> {
    pub offer: &'a AdminOffer,
    pub rights: Rights,
}

/// Address one request to the channel owner over a verified individual
/// route. The descriptor identifies only the requesting Device.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelReaderRequest {
    challenge: ReaderChallenge,
    pub package: Vec<u8>,
    pub attestation: LeafAttestation,
    advertisement: Advertisement,
}

/// The manifest contains channel administrators. The key and reader identity
/// are bound to the individual recipient's encrypted payload.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SealedReaderGrant {
    manifest: Manifest,
    cipher: Vec<u8>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClosedPublication {
    proof: SignedPublication,
    cipher: Vec<u8>,
    endorsement: Option<PublicationEndorsement>,
}

struct ChannelState {
    manifest: Manifest,
    head: VerifiedHead,
    posts: Posts,
    key: Zeroizing<Digest>,
    owner: Option<HybridSecret>,
    lease: Option<Lease>,
}

#[derive(Clone, Copy)]
struct Lease {
    unix_end: u64,
    monotonic_start: u64,
    monotonic_end: u64,
}

impl ChannelState {
    fn require_current(&self, at: ChannelTime) -> Result<()> {
        if self.owner.is_some()
            || self.lease.is_some_and(|lease| {
                at.unix < lease.unix_end
                    && (lease.monotonic_start..lease.monotonic_end).contains(&at.monotonic)
            })
        {
            return Ok(());
        }
        Err(ChannelError::Checkpoint.into())
    }
}

pub struct ChannelStore {
    db: Connection,
}

fn encode(value: &impl Serialize) -> Result<Zeroizing<Vec<u8>>> {
    Ok(Zeroizing::new(
        serde_json::to_vec(value).map_err(|_| SdkError::Storage)?,
    ))
}

fn decode<T: DeserializeOwned>(wire: Vec<u8>) -> Result<T> {
    serde_json::from_slice(&Zeroizing::new(wire)).map_err(|_| SdkError::Storage.into())
}

fn sql_time(value: u64) -> Result<i64> {
    i64::try_from(value).map_err(|_| SdkError::InvalidRequest.into())
}

fn read_time(value: i64) -> Result<u64> {
    u64::try_from(value).map_err(|_| SdkError::Storage.into())
}

fn local(ident: &NativeIdentity<'_>) -> Result<MemberIdentity> {
    let account = ident.ledger.state()?.checkpoint.account;
    let device = ident.device.public_key().fingerprint(b"device-id")?;
    Ok(MemberIdentity { account, device })
}

fn load(db: &Connection, channel: ChannelId) -> Result<Option<ChannelState>> {
    let row = db.query_row(
        "SELECT checkpoint,manifest,projection,epoch_key,owner_key,lease_unix,lease_start,lease_end
         FROM closed_channels WHERE id=?1", [&channel.0[..]], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get::<_,Vec<u8>>(2)?, row.get::<_,Vec<u8>>(3)?,
                row.get::<_,Option<Vec<u8>>>(4)?, row.get::<_,Option<i64>>(5)?,
                row.get::<_,Option<i64>>(6)?, row.get::<_,Option<i64>>(7)?))
        },
    ).optional()?;
    let Some((checkpoint, manifest, projection, key, owner, unix, start, end)) = row else {
        return Ok(None);
    };
    let checkpoint = decode(checkpoint)?;
    let manifest: Manifest = decode(manifest)?;
    let head = manifest.verify(channel, Some(checkpoint))?;
    let posts = Posts::restore(&Zeroizing::new(projection), checkpoint)?;
    let key = Zeroizing::new(key);
    let key = Zeroizing::new(Digest::try_from(key.as_slice()).map_err(|_| SdkError::Storage)?);
    if head.checkpoint() != checkpoint || !head.matches_content_key(&key) {
        return Err(SdkError::Storage.into());
    }
    let lease = match (unix, start, end) {
        (Some(unix), Some(start), Some(end)) => Some(Lease {
            unix_end: read_time(unix)?,
            monotonic_start: read_time(start)?,
            monotonic_end: read_time(end)?,
        }),
        (None, None, None) => None,
        _ => return Err(SdkError::Storage.into()),
    };
    let owner = owner.map(decode).transpose()?;
    Ok(Some(ChannelState {
        manifest,
        head,
        posts,
        key,
        owner,
        lease,
    }))
}

fn require_channel(db: &Connection, channel: ChannelId) -> Result<ChannelState> {
    load(db, channel)?.ok_or_else(|| SdkError::UnknownRoom.into())
}

fn save(db: &Connection, state: &ChannelState) -> Result<()> {
    let checkpoint = state.head.checkpoint();
    let owner = state.owner.as_ref().map(encode).transpose()?;
    let projection = Zeroizing::new(state.posts.snapshot()?);
    let (lease_unix, start, end) = match state.lease {
        Some(lease) => (
            Some(sql_time(lease.unix_end)?),
            Some(sql_time(lease.monotonic_start)?),
            Some(sql_time(lease.monotonic_end)?),
        ),
        None => (None, None, None),
    };
    db.execute(
        "INSERT INTO closed_channels VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)
         ON CONFLICT(id) DO UPDATE SET checkpoint=excluded.checkpoint,manifest=excluded.manifest,
         projection=excluded.projection,epoch_key=excluded.epoch_key,owner_key=excluded.owner_key,
         lease_unix=excluded.lease_unix,lease_start=excluded.lease_start,lease_end=excluded.lease_end",
        params![&checkpoint.channel.0[..], encode(&checkpoint)?.as_slice(), encode(&state.manifest)?.as_slice(),
            projection.as_slice(), state.key.as_slice(), owner.as_deref().map(Vec::as_slice), lease_unix, start, end],
    )?;
    Ok(())
}

impl ChannelStore {
    /// The host supplies an account-private path and a protected database key
    /// managed by the same local lock and erasure lifecycle as the account.
    pub fn open(path: &Path, key: &Digest) -> Result<Self> {
        let mut db = Connection::open(path)?;
        db.busy_timeout(Duration::from_millis(150))?;
        crate::storage::apply_key(&db, key)?;
        db.execute_batch(
            "PRAGMA locking_mode=EXCLUSIVE; PRAGMA temp_store=MEMORY;
            PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL; PRAGMA secure_delete=ON;",
        )?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version = tx.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))?;
        match version {
            0 => tx.execute_batch(include_str!("channel_store.sql"))?,
            1..=2 => {}
            VERSION => {}
            _ => return Err(SdkError::StorageVersion.into()),
        }
        if version < 2 {
            tx.execute_batch(include_str!("channel_relay.sql"))?;
        }
        if version < VERSION {
            tx.execute_batch(include_str!("channel_public.sql"))?;
            tx.pragma_update(None, "user_version", VERSION)?;
        }
        tx.commit()?;
        Ok(Self { db })
    }

    fn selected<T>(
        &mut self,
        account: u64,
        operation: impl FnOnce(&mut Connection, NativeIdentity<'_>, MemberIdentity) -> Result<T>,
    ) -> Result<T> {
        with_selected_native(account, |identity| {
            let member = local(&identity)?;
            self.db.execute(
                "INSERT OR IGNORE INTO channel_identity VALUES(1,?1,?2)",
                params![&member.account[..], &member.device[..]],
            )?;
            let allowed = self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM channel_identity WHERE slot=1 AND account=?1 AND device=?2)",
                params![&member.account[..], &member.device[..]], |row| row.get::<_, bool>(0),
            )?;
            if !allowed {
                return Err(SdkError::Policy.into());
            }
            operation(&mut self.db, identity, member)
        })?
    }

    pub fn create(&mut self, account: u64) -> Result<Checkpoint> {
        self.selected(account, |db, _, _| {
            let owner = HybridSecret::generate()?;
            let nonce = random()?;
            let key = Zeroizing::new(random()?);
            let id = ChannelId::from_genesis(owner.public_key(), nonce)?;
            let (_, manifest) = Manifest::new(&owner, nonce, EpochCommitment::for_key(id, &key))?;
            let head = manifest.verify(id, None)?;
            let checkpoint = head.checkpoint();
            let state = ChannelState {
                posts: Posts::new(&head),
                manifest,
                head,
                key,
                owner: Some(owner),
                lease: None,
            };
            save(db, &state)?;
            Ok(checkpoint)
        })
    }

    pub fn checkpoint(&mut self, account: u64, channel: ChannelId) -> Result<Checkpoint> {
        self.selected(account, |db, _, _| {
            Ok(require_channel(db, channel)?.head.checkpoint())
        })
    }

    pub fn allow_reader<C: Clock>(
        &mut self,
        account: u64,
        channel: ChannelId,
        contacts: &Store<C>,
        reader: &CurrentContact<'_>,
        now: u64,
    ) -> Result<()> {
        let reader = contacts.authorize_native_contact(reader, now)?.identity();
        self.selected(account, |db, _, local| {
            if reader == local || require_channel(db, channel)?.owner.is_none() {
                return Err(ChannelError::Authority.into());
            }
            db.execute(
                "INSERT OR IGNORE INTO channel_readers VALUES(?1,?2,?3)",
                params![&channel.0[..], &reader.account[..], &reader.device[..]],
            )?;
            Ok(())
        })
    }

    pub fn revoke_reader(
        &mut self,
        account: u64,
        channel: ChannelId,
        reader: MemberIdentity,
    ) -> Result<Checkpoint> {
        self.selected(account, |db, _, _| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let changed = tx.execute(
                "DELETE FROM channel_readers WHERE channel=?1 AND account=?2 AND device=?3",
                params![&channel.0[..], &reader.account[..], &reader.device[..]],
            )?;
            if changed != 1 {
                return Err(ChannelError::Authority.into());
            }
            let checkpoint = update_owner(
                &tx,
                channel,
                |next_epoch| Change::RotateAccess { next_epoch },
                true,
            )?;
            tx.commit()?;
            Ok(checkpoint)
        })
    }

    pub fn prepare_admin(&mut self, account: u64, channel: ChannelId) -> Result<AdminOffer> {
        self.selected(account, |db, identity, _| {
            let admin = if let Some(admin) = admin_key(db, channel)? {
                admin
            } else {
                let key = HybridSecret::generate()?;
                db.execute(
                    "INSERT INTO channel_admin_keys VALUES(?1,?2)",
                    params![&channel.0[..], encode(&key)?.as_slice()],
                )?;
                key
            };
            Ok(AdminOffer::issue(
                channel,
                identity.device,
                identity.ledger,
                admin.public_key(),
            )?)
        })
    }

    pub fn grant_admin<C: Clock>(
        &mut self,
        account: u64,
        channel: ChannelId,
        contacts: &Store<C>,
        reader: &CurrentContact<'_>,
        grant: AdminGrant<'_>,
        now: u64,
    ) -> Result<AdminId> {
        let key = grant
            .offer
            .verify(channel, contacts.authorize_native_contact(reader, now)?)?;
        let id = AdminId::for_key(channel, key)?;
        self.selected(account, |db, _, _| {
            update_owner(
                db,
                channel,
                |_| Change::Grant {
                    key: key.clone(),
                    rights: grant.rights,
                },
                false,
            )?;
            Ok(id)
        })
    }

    pub fn revoke_admin(
        &mut self,
        account: u64,
        channel: ChannelId,
        admin: AdminId,
    ) -> Result<Checkpoint> {
        self.selected(account, |db, _, _| {
            update_owner(
                db,
                channel,
                |next_epoch| Change::Revoke { admin, next_epoch },
                true,
            )
        })
    }
}

fn update_owner(
    db: &Connection,
    channel: ChannelId,
    change: impl FnOnce(EpochCommitment) -> Change,
    rotate: bool,
) -> Result<Checkpoint> {
    let mut state = require_channel(db, channel)?;
    let owner = state.owner.as_ref().ok_or(ChannelError::Authority)?;
    let key = if rotate {
        Zeroizing::new(random()?)
    } else {
        state.key.clone()
    };
    let update = state.manifest.propose(
        channel,
        Signer::Owner,
        owner,
        change(EpochCommitment::for_key(channel, &key)),
        None,
    )?;
    state.manifest.observe(channel, update)?;
    state.head = state.posts.advance_head(&state.manifest)?;
    if !state.head.matches_content_key(&key) {
        return Err(ChannelError::Checkpoint.into());
    }
    state.key = key;
    save(db, &state)?;
    Ok(state.head.checkpoint())
}

fn admin_key(db: &Connection, channel: ChannelId) -> Result<Option<HybridSecret>> {
    db.query_row(
        "SELECT secret FROM channel_admin_keys WHERE channel=?1",
        [&channel.0[..]],
        |row| row.get(0),
    )
    .optional()?
    .map(decode)
    .transpose()
}
