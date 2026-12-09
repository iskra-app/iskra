//! NIP-01 transport for provisional kind 9108. Nostr authenticates the
//! outer frame. A separate hybrid proof and owner endorsement authorize
//! the exact public UTF-8 bytes and action under an installed checkpoint.

use iskra_x_core::accounts::{channel::VerifiedPublication, digest};
use nostr::prelude::{Event, EventBuilder, FinalizeEvent, Kind, Tag, Timestamp};

use super::*;
use crate::{RelayFailure, channel_store::publication::visible_target};

const KIND: Kind = Kind::Custom(9_108);
const FORMAT: u8 = 1;
const MAX_PAYLOAD: usize = 128 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Release<C, E> {
    version: u8,
    candidate: C,
    endorsement: E,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ManifestFrame {
    version: u8,
    manifest: Manifest,
}

#[derive(Clone, Copy)]
struct Scope {
    member: MemberIdentity,
    head: Checkpoint,
}

impl Scope {
    fn active(self, account: u64) -> bool {
        with_selected_native(account, |identity| {
            local(&identity).is_ok_and(|member| member == self.member)
        })
        .unwrap_or(false)
    }

    fn require(self, state: &PublicState, member: MemberIdentity) -> Result<()> {
        if member != self.member || state.head.checkpoint() != self.head {
            return Err(SdkError::Cancelled.into());
        }
        state.active()
    }
}

impl ChannelStore {
    /// Publish the current public manifest under a locator derived from its exact
    /// checkpoint. A subscriber needs that checkpoint from a trusted source.
    pub fn publish_public_manifest(
        &mut self,
        account: u64,
        channel: ChannelId,
        io: ChannelRelay<'_>,
    ) -> Result<()> {
        if (io.cancelled)() {
            return Err(RelayFailure::Cancelled.into());
        }
        let (scope, event) = self.selected(account, |db, _, member| {
            let state = existing(db, channel)?;
            state.active()?;
            let owner = state.owner.as_ref().ok_or(ChannelError::Authority)?;
            let head = state.head.checkpoint();
            let content = serde_json::to_string(&ManifestFrame {
                version: FORMAT,
                manifest: state.manifest,
            })
            .map_err(|_| SdkError::Storage)?;
            if content.len() > MAX_PAYLOAD {
                return Err(ChannelError::Limit.into());
            }
            let tag = Tag::parse(["g", &hex::encode(manifest_locator(head))])
                .map_err(|_| SdkError::Storage)?;
            let event = EventBuilder::new(KIND, content)
                .tag(tag)
                .custom_created_at(Timestamp::from((io.now)().unix))
                .finalize(&owner.relay)
                .map_err(|_| SdkError::Storage)?;
            Ok((Scope { member, head }, event))
        })?;
        // The signed descriptor is public. Rechecking SQLCipher and the account
        // registry on every TLS poll can stall the socket behind another account.
        io.relay.publish_event(&event, io.cancelled)?;
        if (io.cancelled)() {
            return Err(RelayFailure::Cancelled.into());
        }
        self.selected(account, |db, _, member| {
            scope.require(&existing(db, channel)?, member)
        })
    }

    /// Fetch only the independently confirmed public checkpoint. Relay order
    /// and timestamps never advance the local authorization floor.
    pub fn fetch_public_manifest(
        &mut self,
        account: u64,
        confirmed: Checkpoint,
        io: ChannelRelay<'_>,
    ) -> Result<Checkpoint> {
        let scope = self.selected(account, |_, _, member| {
            Ok(Scope {
                member,
                head: confirmed,
            })
        })?;
        if (io.cancelled)() {
            return Err(RelayFailure::Cancelled.into());
        }
        let locator = manifest_locator(confirmed);
        let label = hex::encode(locator);
        let events = io
            .relay
            .group_history(&locator, KIND, Timestamp::from(0), io.cancelled)?;
        for event in events {
            if (io.cancelled)() {
                return Err(RelayFailure::Cancelled.into());
            }
            if !matches_frame(&label, &event) {
                continue;
            }
            let Ok(frame) = serde_json::from_str::<ManifestFrame>(&event.content) else {
                continue;
            };
            if frame.version != FORMAT {
                continue;
            }
            if !scope.active(account) {
                return Err(RelayFailure::Cancelled.into());
            }
            match self.follow_public(account, confirmed, frame.manifest) {
                Ok(checkpoint) => return Ok(checkpoint),
                Err(ChannelStoreError::Channel(
                    ChannelError::Authority
                    | ChannelError::Authentication
                    | ChannelError::Checkpoint
                    | ChannelError::Format
                    | ChannelError::Limit,
                )) => continue,
                Err(error) => return Err(error),
            }
        }
        if (io.cancelled)() || !scope.active(account) {
            return Err(RelayFailure::Cancelled.into());
        }
        Err(ChannelError::Checkpoint.into())
    }

    /// Authorize a publication and persist the exact Nostr frame before I/O.
    pub fn approve_public_post(
        &mut self,
        account: u64,
        channel: ChannelId,
        candidate: &PublicCandidate,
        now: u64,
    ) -> Result<PostId> {
        self.selected(account, |db, _, _| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut state = existing(&tx, channel)?;
            state.active()?;
            let owner = state.owner.as_ref().ok_or(ChannelError::Authority)?;
            validate_text(&candidate.text)?;
            let verified = state
                .head
                .authenticate_publication(&candidate.proof, candidate.text.as_bytes())?;
            let id = verified.id();
            if stored(&tx, channel, id)?.is_some() {
                verify_retry(&state, &verified)?;
                return Ok(id);
            }
            let endorsement = state.head.endorse_publication(&owner.root, &verified)?;
            let release = Release {
                version: FORMAT,
                candidate,
                endorsement: &endorsement,
            };
            let content = serde_json::to_string(&release).map_err(|_| SdkError::Storage)?;
            if content.len() > MAX_PAYLOAD {
                return Err(ChannelError::Limit.into());
            }
            let tag = Tag::parse(["g", &hex::encode(channel.0)]).map_err(|_| SdkError::Storage)?;
            let event = EventBuilder::new(KIND, content)
                .tag(tag)
                .custom_created_at(Timestamp::from(now))
                .finalize(&owner.relay)
                .map_err(|_| SdkError::Storage)?;
            apply(&tx, &mut state, candidate, verified)?;
            tx.execute(
                "INSERT INTO public_channel_outbox VALUES(?1,?2,?3,?4,0)",
                params![
                    &channel.0[..],
                    &id.0[..],
                    &event.id.to_bytes()[..],
                    encode(&event)?.as_slice()
                ],
            )?;
            tx.commit()?;
            Ok(id)
        })
    }

    pub fn deliver_public_post(
        &mut self,
        account: u64,
        channel: ChannelId,
        post: PostId,
        io: ChannelRelay<'_>,
    ) -> Result<ChannelDelivery> {
        if (io.cancelled)() {
            return Err(RelayFailure::Cancelled.into());
        }
        let (scope, event, acknowledged) = self.selected(account, |db, _, member| {
            let state = existing(db, channel)?;
            state.active()?;
            let owner = state.owner.as_ref().ok_or(ChannelError::Authority)?;
            let (event, acknowledged) =
                stored(db, channel, post)?.ok_or(SdkError::InvalidRequest)?;
            if event.pubkey != owner.relay.public_key() {
                return Err(SdkError::Storage.into());
            }
            let packet = read_event(channel, &event)?;
            let verified = authenticate(&state, &packet)?;
            if verified.id() != post {
                return Err(SdkError::Storage.into());
            }
            verify_retry(&state, &verified)?;
            Ok((
                Scope {
                    member,
                    head: state.head.checkpoint(),
                },
                event,
                acknowledged,
            ))
        })?;
        if acknowledged {
            return Ok(ChannelDelivery::AlreadyAcknowledged);
        }

        let stopped = || (io.cancelled)() || !scope.active(account);
        io.relay.publish_event(&event, &stopped)?;
        if stopped() {
            return Err(RelayFailure::Cancelled.into());
        }
        self.selected(account, |db, _, member| {
            scope.require(&existing(db, channel)?, member)?;
            let changed = db.execute(
                "UPDATE public_channel_outbox SET acknowledged=1
                 WHERE channel=?1 AND post=?2 AND event_id=?3 AND acknowledged=0",
                params![&channel.0[..], &post.0[..], &event.id.to_bytes()[..]],
            )?;
            if changed != 1 {
                return Err(SdkError::Storage.into());
            }
            Ok(ChannelDelivery::Published)
        })
    }

    /// Relays supply signed frames, never the trusted manifest floor or
    /// authoritative ordering. Unknown older-head packets are refused.
    pub fn sync_public_posts(
        &mut self,
        account: u64,
        channel: ChannelId,
        since: u64,
        io: ChannelRelay<'_>,
    ) -> Result<ChannelSync> {
        if (io.cancelled)() {
            return Err(RelayFailure::Cancelled.into());
        }
        let scope = self.selected(account, |db, _, member| {
            let state = existing(db, channel)?;
            state.active()?;
            Ok(Scope {
                member,
                head: state.head.checkpoint(),
            })
        })?;
        let stopped = || (io.cancelled)() || !scope.active(account);
        let events = io
            .relay
            .group_history(&channel.0, KIND, Timestamp::from(since), &stopped)?;
        let mut result = ChannelSync::default();
        for event in events {
            if stopped() {
                return Err(RelayFailure::Cancelled.into());
            }
            let Ok(packet) = read_event(channel, &event) else {
                result.rejected += 1;
                continue;
            };
            let seen = self.selected(account, |db, _, member| {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let mut state = existing(&tx, channel)?;
                scope.require(&state, member)?;
                let verified = authenticate(&state, &packet)?;
                let observed = apply(&tx, &mut state, &packet.candidate, verified)?;
                tx.commit()?;
                Ok(observed)
            });
            match seen {
                Ok(Observed::Accepted) => result.accepted += 1,
                Ok(Observed::Known) => result.known += 1,
                Ok(Observed::Conflict) => return Err(ChannelError::Fork.into()),
                Err(ChannelStoreError::Channel(ChannelError::PostRevision)) => result.deferred += 1,
                Err(ChannelStoreError::Channel(
                    ChannelError::Authority
                    | ChannelError::Authentication
                    | ChannelError::Checkpoint
                    | ChannelError::Format
                    | ChannelError::Limit,
                )) => result.rejected += 1,
                Err(error) => return Err(error),
            }
        }
        if stopped() {
            return Err(RelayFailure::Cancelled.into());
        }
        Ok(result)
    }
}

fn stored(db: &Connection, channel: ChannelId, post: PostId) -> Result<Option<(Event, bool)>> {
    let found = db.query_row(
        "SELECT event_id,event,acknowledged FROM public_channel_outbox WHERE channel=?1 AND post=?2",
        params![&channel.0[..], &post.0[..]],
        |row| Ok((row.get::<_, Digest>(0)?, row.get::<_, Vec<u8>>(1)?, row.get::<_, bool>(2)?)),
    ).optional()?;
    found
        .map(|(id, encoded, acknowledged)| {
            let event: Event = decode(encoded)?;
            if event.id.to_bytes() != id {
                return Err(SdkError::Storage.into());
            }
            Ok((event, acknowledged))
        })
        .transpose()
}

fn read_event(
    channel: ChannelId,
    event: &Event,
) -> Result<Release<PublicCandidate, PublicationEndorsement>> {
    if !matches_frame(&hex::encode(channel.0), event) {
        return Err(ChannelError::Authentication.into());
    }
    let body: Release<PublicCandidate, PublicationEndorsement> =
        serde_json::from_str(&event.content).map_err(|_| ChannelError::Format)?;
    if body.version != FORMAT {
        return Err(ChannelError::Format.into());
    }
    validate_text(&body.candidate.text)?;
    Ok(body)
}

fn manifest_locator(checkpoint: Checkpoint) -> Digest {
    let mut bytes = b"Iskra X public channel manifest locator v1\0".to_vec();
    bytes.extend_from_slice(&checkpoint.channel.0);
    bytes.extend_from_slice(&checkpoint.revision.to_be_bytes());
    bytes.extend_from_slice(&checkpoint.head);
    digest(&bytes)
}

fn matches_frame(locator: &str, event: &Event) -> bool {
    event.kind == KIND
        && event.content.len() <= MAX_PAYLOAD
        && event.tags.len() == 1
        && event
            .tags
            .iter()
            .any(|tag| matches!(tag.as_slice(), [name, value] if name == "g" && value == locator))
        && event.verify().is_ok()
}

fn authenticate(
    state: &PublicState,
    body: &Release<PublicCandidate, PublicationEndorsement>,
) -> Result<VerifiedPublication> {
    let verified = state
        .head
        .authenticate_publication(&body.candidate.proof, body.candidate.text.as_bytes())?;
    state
        .head
        .verify_endorsement(&verified, &body.endorsement)?;
    Ok(verified)
}

fn verify_retry(state: &PublicState, verified: &VerifiedPublication) -> Result<()> {
    if let Some(target) = visible_target(verified.id(), verified.action())
        && state.posts.status(target) != Some(PostStatus::Visible(verified.id()))
    {
        return Err(ChannelError::PostRevision.into());
    }
    Ok(())
}

fn apply(
    db: &Connection,
    state: &mut PublicState,
    candidate: &PublicCandidate,
    verified: VerifiedPublication,
) -> Result<Observed> {
    let channel = state.head.checkpoint().channel;
    let id = verified.id();
    let action = verified.action();
    let observed = state.posts.apply(&state.head, verified)?;
    if observed == Observed::Known {
        return Ok(observed);
    }
    if let Some(target) = visible_target(id, action) {
        if state.posts.status(target) == Some(PostStatus::Visible(id)) {
            db.execute(
                "INSERT INTO public_channel_bodies VALUES(?1,?2,?3,?4)
                 ON CONFLICT(channel,target) DO UPDATE SET version=excluded.version,content=excluded.content",
                params![&channel.0[..], &target.0[..], &id.0[..], &candidate.text],
            )?;
        }
    } else if let PostAction::Delete { target } = action {
        db.execute(
            "DELETE FROM public_channel_bodies WHERE channel=?1 AND target=?2",
            params![&channel.0[..], &target.0[..]],
        )?;
    }
    save(db, state)?;
    Ok(observed)
}
