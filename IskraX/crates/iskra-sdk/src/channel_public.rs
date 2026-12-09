//! Public channels have a distinct signed genesis and no reader/key grants.

use nostr::prelude::SecretKey;

use super::*;

#[path = "channel_public_relay.rs"]
mod network;

const MAX_PUBLIC_TEXT: usize = 16 * 1024;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PublicChannelDescriptor {
    pub checkpoint: Checkpoint,
    pub manifest: Manifest,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PublicCandidate {
    proof: SignedPublication,
    text: String,
}

struct Owner {
    root: HybridSecret,
    relay: Keys,
}

struct PublicState {
    manifest: Manifest,
    head: VerifiedHead,
    posts: Posts,
    owner: Option<Owner>,
    frozen: bool,
}

impl PublicState {
    fn active(&self) -> Result<()> {
        if self.frozen {
            return Err(ChannelError::Fork.into());
        }
        Ok(())
    }
}

impl ChannelStore {
    pub fn create_public(&mut self, account: u64) -> Result<PublicChannelDescriptor> {
        self.selected(account, |db, _, _| {
            let root = HybridSecret::generate()?;
            let (channel, manifest) = Manifest::new_public(&root, random()?)?;
            let head = manifest.verify(channel, None)?;
            let descriptor = PublicChannelDescriptor {
                checkpoint: head.checkpoint(),
                manifest: manifest.clone(),
            };
            save(
                db,
                &PublicState {
                    posts: Posts::new(&head),
                    manifest,
                    head,
                    owner: Some(Owner {
                        root,
                        relay: Keys::generate(),
                    }),
                    frozen: false,
                },
            )?;
            Ok(descriptor)
        })
    }

    /// The caller confirms the exact checkpoint with a trusted source
    /// outside relay history. An independently supplied floor is mandatory.
    pub fn follow_public(
        &mut self,
        account: u64,
        confirmed: Checkpoint,
        manifest: Manifest,
    ) -> Result<Checkpoint> {
        let incoming = match manifest.verify(confirmed.channel, Some(confirmed)) {
            Ok(head) => head,
            Err(ChannelError::Fork) => {
                return self.selected(account, |db, _, _| {
                    if let Some(previous) = load(db, confirmed.channel)?
                        && matches!(
                            manifest.verify(confirmed.channel, Some(previous.head.checkpoint())),
                            Err(ChannelError::Fork)
                        )
                    {
                        freeze(db, confirmed.channel)?;
                    }
                    Err(ChannelError::Fork.into())
                });
            }
            Err(error) => return Err(error.into()),
        };
        if !incoming.is_public() || incoming.checkpoint() != confirmed {
            return Err(ChannelError::Checkpoint.into());
        }
        self.selected(account, |db, _, _| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let next = match load(&tx, confirmed.channel)? {
                None => PublicState {
                    posts: Posts::new(&incoming),
                    manifest,
                    head: incoming,
                    owner: None,
                    frozen: false,
                },
                Some(mut previous) => {
                    previous.active()?;
                    let floor = previous.head.checkpoint();
                    if floor == confirmed {
                        return Ok(floor);
                    }
                    // Both manifests were authenticated independently. A
                    // genuine conflicting branch freezes the installed feed.
                    let comparison = if confirmed.revision < floor.revision {
                        previous.manifest.verify(confirmed.channel, Some(confirmed))
                    } else {
                        manifest.verify(confirmed.channel, Some(floor))
                    };
                    if comparison.is_err() {
                        freeze(&tx, confirmed.channel)?;
                        tx.commit()?;
                        return Err(ChannelError::Fork.into());
                    }
                    if confirmed.revision < floor.revision || previous.owner.is_some() {
                        return Err(ChannelError::Checkpoint.into());
                    }
                    previous.posts.advance_head(&manifest)?;
                    previous.manifest = manifest;
                    previous.head = incoming;
                    previous
                }
            };
            save(&tx, &next)?;
            tx.commit()?;
            Ok(confirmed)
        })
    }

    pub fn public_descriptor(
        &mut self,
        account: u64,
        channel: ChannelId,
    ) -> Result<PublicChannelDescriptor> {
        self.selected(account, |db, _, _| {
            let state = existing(db, channel)?;
            state.active()?;
            Ok(PublicChannelDescriptor {
                checkpoint: state.head.checkpoint(),
                manifest: state.manifest,
            })
        })
    }

    pub fn prepare_public_admin(&mut self, account: u64, channel: ChannelId) -> Result<AdminOffer> {
        self.selected(account, |db, identity, _| {
            let admin = if let Some(key) = admin_key(db, channel)? {
                key
            } else {
                let key = HybridSecret::generate()?;
                db.execute(
                    "INSERT INTO public_channel_admin_keys VALUES(?1,?2)",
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

    pub fn grant_public_admin<C: Clock>(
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
        self.update_public(
            account,
            channel,
            Change::Grant {
                key: key.clone(),
                rights: grant.rights,
            },
        )?;
        Ok(id)
    }

    pub fn revoke_public_admin(
        &mut self,
        account: u64,
        channel: ChannelId,
        admin: AdminId,
    ) -> Result<Checkpoint> {
        self.update_public(
            account,
            channel,
            Change::Revoke {
                admin,
                next_epoch: EpochCommitment(random()?),
            },
        )
    }

    fn update_public(
        &mut self,
        account: u64,
        channel: ChannelId,
        change: Change,
    ) -> Result<Checkpoint> {
        self.selected(account, |db, _, _| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut state = existing(&tx, channel)?;
            state.active()?;
            let owner = state.owner.as_ref().ok_or(ChannelError::Authority)?;
            let update =
                state
                    .manifest
                    .propose(channel, Signer::Owner, &owner.root, change, None)?;
            state.manifest.observe(channel, update)?;
            state.head = state.posts.advance_head(&state.manifest)?;
            save(&tx, &state)?;
            tx.commit()?;
            Ok(state.head.checkpoint())
        })
    }

    pub fn prepare_public_post(
        &mut self,
        account: u64,
        channel: ChannelId,
        action: PostAction,
        text: &str,
    ) -> Result<PublicCandidate> {
        validate_text(text)?;
        self.selected(account, |db, _, _| {
            let state = existing(db, channel)?;
            state.active()?;
            let admin;
            let (signer, signing_key) = match state.owner.as_ref() {
                Some(owner) => (Signer::Owner, &owner.root),
                None => {
                    admin = admin_key(db, channel)?.ok_or(ChannelError::Authority)?;
                    (
                        Signer::Admin(AdminId::for_key(channel, admin.public_key())?),
                        &admin,
                    )
                }
            };
            let proof = state.head.sign_publication(
                signer,
                signing_key,
                random()?,
                action,
                text.as_bytes(),
            )?;
            Ok(PublicCandidate {
                proof,
                text: text.to_owned(),
            })
        })
    }

    /// Already verified local history remains readable if the source is
    /// offline or its manifest was frozen.
    pub fn public_read_cached(
        &mut self,
        account: u64,
        channel: ChannelId,
        post: PostId,
    ) -> Result<Option<String>> {
        self.selected(account, |db, _, _| {
            let state = existing(db, channel)?;
            let Some(PostStatus::Visible(version)) = state.posts.status(post) else { return Ok(None); };
            Ok(Some(db.query_row(
                "SELECT content FROM public_channel_bodies WHERE channel=?1 AND target=?2 AND version=?3",
                params![&channel.0[..], &post.0[..], &version.0[..]],
                |row| row.get::<_, String>(0),
            )?))
        })
    }
}

fn admin_key(db: &Connection, channel: ChannelId) -> Result<Option<HybridSecret>> {
    db.query_row(
        "SELECT secret FROM public_channel_admin_keys WHERE channel=?1",
        [&channel.0[..]],
        |row| row.get(0),
    )
    .optional()?
    .map(decode)
    .transpose()
}

fn validate_text(text: &str) -> Result<()> {
    if text.len() > MAX_PUBLIC_TEXT {
        return Err(ChannelError::Limit.into());
    }
    if !text.is_empty() && text.trim().is_empty() {
        return Err(ChannelError::Format.into());
    }
    Ok(())
}

fn freeze(db: &Connection, channel: ChannelId) -> Result<()> {
    db.execute(
        "UPDATE public_channels SET frozen=1 WHERE id=?1",
        [&channel.0[..]],
    )?;
    Ok(())
}

fn existing(db: &Connection, channel: ChannelId) -> Result<PublicState> {
    load(db, channel)?.ok_or_else(|| SdkError::UnknownRoom.into())
}

fn load(db: &Connection, channel: ChannelId) -> Result<Option<PublicState>> {
    let row = db.query_row(
        "SELECT checkpoint,manifest,projection,owner_key,relay_key,frozen FROM public_channels WHERE id=?1",
        [&channel.0[..]],
        |row| Ok((
            row.get::<_, Vec<u8>>(0)?,
            row.get::<_, Vec<u8>>(1)?,
            row.get::<_, Vec<u8>>(2)?,
            row.get::<_, Option<Vec<u8>>>(3)?,
            row.get::<_, Option<Vec<u8>>>(4)?,
            row.get::<_, bool>(5)?,
        )),
    ).optional()?;
    let Some((checkpoint, manifest, projection, owner, relay, frozen)) = row else {
        return Ok(None);
    };
    let floor = decode(checkpoint)?;
    let manifest: Manifest = decode(manifest)?;
    let head = manifest.verify(channel, Some(floor))?;
    if head.checkpoint() != floor || !head.is_public() {
        return Err(SdkError::Storage.into());
    }
    let owner = match (owner, relay) {
        (Some(owner), Some(relay)) => {
            let root = decode(owner)?;
            let secret =
                SecretKey::from_slice(&Zeroizing::new(relay)).map_err(|_| SdkError::Storage)?;
            Some(Owner {
                root,
                relay: Keys::new(secret),
            })
        }
        (None, None) => None,
        _ => return Err(SdkError::Storage.into()),
    };
    Ok(Some(PublicState {
        manifest,
        head,
        posts: Posts::restore(&projection, floor)?,
        owner,
        frozen,
    }))
}

fn save(db: &Connection, state: &PublicState) -> Result<()> {
    let checkpoint = state.head.checkpoint();
    let owner = state
        .owner
        .as_ref()
        .map(|local| encode(&local.root))
        .transpose()?;
    let relay = state
        .owner
        .as_ref()
        .map(|local| local.relay.secret_key().as_secret_bytes());
    db.execute(
        "INSERT INTO public_channels VALUES(?1,?2,?3,?4,?5,?6,?7)
         ON CONFLICT(id) DO UPDATE SET checkpoint=excluded.checkpoint,
         manifest=excluded.manifest,projection=excluded.projection,frozen=excluded.frozen",
        params![
            &checkpoint.channel.0[..],
            encode(&checkpoint)?.as_slice(),
            encode(&state.manifest)?.as_slice(),
            state.posts.snapshot()?,
            owner.as_deref().map(Vec::as_slice),
            relay,
            state.frozen,
        ],
    )?;
    Ok(())
}
