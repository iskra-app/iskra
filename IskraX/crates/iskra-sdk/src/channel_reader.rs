use super::*;

struct Pending {
    pin: Checkpoint,
    challenge: ReaderChallenge,
    delivery: DeliverySecret,
    package: Vec<u8>,
    advertisement: Advertisement,
    started: ChannelTime,
}

impl ChannelStore {
    /// Pin the independently checked channel fingerprint on first contact.
    /// Later requests keep the accepted checkpoint as their rollback floor.
    pub fn prepare_reader(
        &mut self,
        account: u64,
        pin: Checkpoint,
        package: &[u8],
        time: ChannelTime,
    ) -> Result<ChannelReaderRequest> {
        self.selected(account, |db, identity, member| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let previous_pin: Option<Vec<u8>> = tx
                .query_row(
                    "SELECT checkpoint FROM channel_pending WHERE channel=?1",
                    [&pin.channel.0[..]],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(state) = load(&tx, pin.channel)? {
                if state.owner.is_some() || state.head.checkpoint() != pin {
                    return Err(ChannelError::Checkpoint.into());
                }
            } else if let Some(prior) = previous_pin
                && decode::<Checkpoint>(prior)? != pin
            {
                return Err(ChannelError::Checkpoint.into());
            }
            let checkpoint = identity.ledger.state()?.checkpoint;
            let attestation = LeafAttestation::issue(
                checkpoint,
                identity.device,
                BasicIdentity::Device,
                package,
                identity.ledger,
            )?;
            let leaf = attestation.verify(checkpoint, package, identity.ledger)?;
            let delivery = DeliverySecret::generate()?;
            let advertisement = delivery.advertise(
                &leaf,
                package,
                identity.device,
                Keys::generate().public_key().to_bytes(),
                time.unix,
                time.unix
                    .checked_add(REQUEST_LIFETIME)
                    .ok_or(ChannelError::Format)?,
            )?;
            let challenge = ReaderChallenge {
                channel: pin.channel,
                recipient: member,
                nonce: random()?,
            };
            tx.execute(
                "INSERT INTO channel_pending VALUES(?1,?2,?3,?4,?5,?6,?7,?8)
                 ON CONFLICT(channel) DO UPDATE SET checkpoint=excluded.checkpoint,
                 challenge=excluded.challenge,package=excluded.package,delivery=excluded.delivery,
                 advertisement=excluded.advertisement,unix_start=excluded.unix_start,
                 monotonic_start=excluded.monotonic_start",
                params![
                    &pin.channel.0[..],
                    encode(&pin)?.as_slice(),
                    encode(&challenge)?.as_slice(),
                    package,
                    encode(&delivery)?.as_slice(),
                    encode(&advertisement)?.as_slice(),
                    sql_time(time.unix)?,
                    sql_time(time.monotonic)?,
                ],
            )?;
            tx.commit()?;
            Ok(ChannelReaderRequest {
                challenge,
                package: package.to_vec(),
                attestation,
                advertisement,
            })
        })
    }

    /// Issue one encrypted grant for the exact approved Device's MLS package
    /// and signed delivery address. The owner-side audience never travels.
    pub fn issue_reader_grant<C: Clock>(
        &mut self,
        account: u64,
        request: &ChannelReaderRequest,
        contacts: &Store<C>,
        reader: &CurrentContact<'_>,
        time: ChannelTime,
    ) -> Result<SealedReaderGrant> {
        let trusted = contacts.authorize_native_contact(reader, time.monotonic)?;
        let challenged = request.challenge.recipient;
        if trusted.identity() != challenged {
            return Err(ChannelError::Authority.into());
        }
        let leaf =
            request
                .attestation
                .verify(trusted.checkpoint, &request.package, trusted.ledger)?;
        if leaf.device() != challenged.device || !trusted.leaf.matches_key_package(&request.package)
        {
            return Err(ChannelError::Authority.into());
        }
        let address: VerifiedDelivery<'_> =
            request
                .advertisement
                .verify(&leaf, &request.package, trusted.ledger, time.unix)?;
        self.selected(account, |db, _, _| {
            let channel = request.challenge.channel;
            let current = require_channel(db, channel)?;
            let owner = current.owner.as_ref().ok_or(ChannelError::Authority)?;
            let access = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM channel_readers WHERE channel=?1 AND account=?2 AND device=?3)",
                params![&channel.0[..], &challenged.account[..], &challenged.device[..]],
                |row| row.get::<_, bool>(0),
            )?;
            if !access {
                return Err(ChannelError::Authority.into());
            }
            let authorization = current.head.authorize_reader(owner, request.challenge, time.unix)?;
            let mut payload = Zeroizing::new(current.key.to_vec());
            payload.extend(encode(&authorization)?.as_slice());
            let cipher = address.seal(Purpose::ChannelKey, &payload, time.unix)?;
            Ok(SealedReaderGrant { manifest: current.manifest, cipher })
        })
    }

    pub fn accept_reader_grant(
        &mut self,
        account: u64,
        channel: ChannelId,
        sealed: &SealedReaderGrant,
        time: ChannelTime,
    ) -> Result<Checkpoint> {
        self.selected(account, |db, identity, member| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let pending = pending(&tx, channel)?;
            if pending.challenge.recipient != member
                || time
                    .unix
                    .checked_sub(pending.started.unix)
                    .is_none_or(|age| age >= REQUEST_LIFETIME)
                || time
                    .monotonic
                    .checked_sub(pending.started.monotonic)
                    .is_none_or(|age| age >= REQUEST_LIFETIME)
            {
                return Err(ChannelError::Checkpoint.into());
            }
            let checkpoint = identity.ledger.state()?.checkpoint;
            let leaf = LeafAttestation::issue(
                checkpoint,
                identity.device,
                BasicIdentity::Device,
                &pending.package,
                identity.ledger,
            )?
            .verify(checkpoint, &pending.package, identity.ledger)?;
            let recipient = pending.advertisement.verify(
                &leaf,
                &pending.package,
                identity.ledger,
                time.unix,
            )?;
            let (purpose, plaintext) =
                pending
                    .delivery
                    .open(&recipient, &sealed.cipher, time.unix)?;
            if purpose != Purpose::ChannelKey {
                return Err(ChannelError::Authentication.into());
            }
            let (key, signed) = plaintext.split_at_checked(32).ok_or(ChannelError::Format)?;
            let key = Zeroizing::new(Digest::try_from(key).map_err(|_| ChannelError::Format)?);
            let authorization: SignedReaderGrant =
                serde_json::from_slice(signed).map_err(|_| ChannelError::Format)?;
            let head = sealed.manifest.verify(channel, Some(pending.pin))?;
            let unix_end =
                head.verify_reader(&authorization, pending.challenge, &key, time.unix)?;
            let remaining = (unix_end - time.unix)
                .min(REQUEST_LIFETIME - (time.monotonic - pending.started.monotonic));
            let lease = Lease {
                unix_end,
                monotonic_start: time.monotonic,
                monotonic_end: time
                    .monotonic
                    .checked_add(remaining)
                    .ok_or(ChannelError::Format)?,
            };
            let posts = match load(&tx, channel)? {
                Some(previous) => {
                    let mut posts = previous.posts;
                    posts.advance_head(&sealed.manifest)?;
                    posts
                }
                None => Posts::new(&head),
            };
            let accepted = head.checkpoint();
            save(
                &tx,
                &ChannelState {
                    manifest: sealed.manifest.clone(),
                    head,
                    posts,
                    key,
                    owner: None,
                    lease: Some(lease),
                },
            )?;
            tx.execute(
                "DELETE FROM channel_pending WHERE channel=?1",
                [&channel.0[..]],
            )?;
            tx.commit()?;
            Ok(accepted)
        })
    }
}

fn pending(db: &Connection, channel: ChannelId) -> Result<Pending> {
    let (checkpoint, challenge, delivery, package, advertisement, unix, monotonic) = db
        .query_row(
            "SELECT checkpoint,challenge,delivery,package,advertisement,unix_start,monotonic_start
         FROM channel_pending WHERE channel=?1",
            [&channel.0[..]],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            },
        )
        .optional()?
        .ok_or(ChannelError::Checkpoint)?;
    Ok(Pending {
        pin: decode(checkpoint)?,
        challenge: decode(challenge)?,
        delivery: decode(delivery)?,
        package,
        advertisement: decode(advertisement)?,
        started: ChannelTime {
            unix: read_time(unix)?,
            monotonic: read_time(monotonic)?,
        },
    })
}
