use super::*;

impl ChannelStore {
    /// Owners publish authoritatively. An administrator produces a durable
    /// signed candidate which enters the feed only after owner endorsement.
    pub fn publish(
        &mut self,
        account: u64,
        channel: ChannelId,
        action: PostAction,
        clear: &[u8],
        time: ChannelTime,
    ) -> Result<(PostId, ClosedPublication)> {
        self.selected(account, |db, _, _| {
            check_body(action, clear)?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut current = require_channel(&tx, channel)?;
            current.require_current(time)?;
            let admin;
            let (signer, signing_key) = match current.owner.as_ref() {
                Some(owner) => (Signer::Owner, owner),
                None => {
                    admin = admin_key(&tx, channel)?.ok_or(ChannelError::Authority)?;
                    (
                        Signer::Admin(AdminId::for_key(channel, admin.public_key())?),
                        &admin,
                    )
                }
            };
            let cipher = if clear.is_empty() {
                Vec::new()
            } else {
                seal_group_payload(&channel.0, &current.key, clear)?
            };
            let proof =
                current
                    .head
                    .sign_publication(signer, signing_key, random()?, action, &cipher)?;
            let mut packet = ClosedPublication {
                proof,
                cipher,
                endorsement: None,
            };
            let verified = current
                .head
                .authenticate_publication(&packet.proof, &packet.cipher)?;
            let id = verified.id();
            if let Some(owner) = current.owner.as_ref() {
                packet.endorsement = Some(current.head.endorse_publication(owner, &verified)?);
                apply(&tx, &mut current, &packet)?;
            } else {
                save_packet(&tx, channel, id, &packet)?;
            }
            tx.commit()?;
            Ok((id, packet))
        })
    }

    pub fn approve_publication(
        &mut self,
        account: u64,
        channel: ChannelId,
        mut candidate: ClosedPublication,
    ) -> Result<(PostId, ClosedPublication)> {
        self.selected(account, |db, _, _| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut current = require_channel(&tx, channel)?;
            let owner = current.owner.as_ref().ok_or(ChannelError::Authority)?;
            let verified = current
                .head
                .authenticate_publication(&candidate.proof, &candidate.cipher)?;
            let id = verified.id();
            if let Some(packet) = stored_packet(&tx, channel, id)? {
                let action = check_packet_id(&current, &packet, id)?;
                check_retry(&current, &packet, id, action)?;
                return Ok((id, packet));
            }
            candidate.endorsement = Some(current.head.endorse_publication(owner, &verified)?);
            apply(&tx, &mut current, &candidate)?;
            tx.commit()?;
            Ok((id, candidate))
        })
    }

    pub fn ingest(
        &mut self,
        account: u64,
        channel: ChannelId,
        publication: &ClosedPublication,
        time: ChannelTime,
    ) -> Result<Observed> {
        self.selected(account, |db, _, _| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut current = require_channel(&tx, channel)?;
            current.require_current(time)?;
            let (_, result) = apply(&tx, &mut current, publication)?;
            tx.commit()?;
            Ok(result)
        })
    }

    /// Retrieve the original signed ciphertext for a current publication
    /// or staged administrator candidate.
    pub fn publication(
        &mut self,
        account: u64,
        channel: ChannelId,
        id: PostId,
        time: ChannelTime,
    ) -> Result<ClosedPublication> {
        self.selected(account, |db, _, _| {
            let current = require_channel(db, channel)?;
            current.require_current(time)?;
            let packet = stored_packet(db, channel, id)?.ok_or(SdkError::InvalidRequest)?;
            let action = check_packet_id(&current, &packet, id)?;
            check_retry(&current, &packet, id, action)?;
            Ok(packet)
        })
    }

    /// Read only the currently visible, already accepted revision. SQLCipher
    /// retains accepted history on the local device across access rotations.
    pub fn read_cached(
        &mut self,
        account: u64,
        channel: ChannelId,
        target: PostId,
    ) -> Result<Option<Zeroizing<Vec<u8>>>> {
        self.selected(account, |db, _, _| {
            let state = require_channel(db, channel)?;
            let Some(PostStatus::Visible(version)) = state.posts.status(target) else {
                return Ok(None);
            };
            let clear = db.query_row(
                "SELECT clear FROM channel_bodies WHERE channel=?1 AND target=?2 AND version=?3",
                params![&channel.0[..], &target.0[..], &version.0[..]],
                |row| row.get::<_, Vec<u8>>(0),
            ).optional()?.ok_or(SdkError::Storage)?;
            Ok(Some(Zeroizing::new(clear)))
        })
    }
}

pub(super) fn visible_target(id: PostId, action: PostAction) -> Option<PostId> {
    match action {
        PostAction::Publish => Some(id),
        PostAction::Edit { target, .. } => Some(target),
        PostAction::Delete { .. } => None,
    }
}

pub(super) fn stored_packet(
    db: &Connection,
    channel: ChannelId,
    id: PostId,
) -> Result<Option<ClosedPublication>> {
    db.query_row(
        "SELECT packet FROM channel_publications WHERE channel=?1 AND id=?2",
        params![&channel.0[..], &id.0[..]],
        |row| row.get(0),
    )
    .optional()?
    .map(decode)
    .transpose()
}

pub(super) fn check_packet_id(
    state: &ChannelState,
    packet: &ClosedPublication,
    expected: PostId,
) -> Result<PostAction> {
    let verified = state
        .head
        .authenticate_publication(&packet.proof, &packet.cipher)?;
    if verified.id() != expected {
        return Err(SdkError::Storage.into());
    }
    if let Some(endorsement) = packet.endorsement.as_ref() {
        state.head.verify_endorsement(&verified, endorsement)?;
    }
    Ok(verified.action())
}

pub(super) fn check_retry(
    state: &ChannelState,
    packet: &ClosedPublication,
    id: PostId,
    action: PostAction,
) -> Result<()> {
    if packet.endorsement.is_some()
        && let Some(target) = visible_target(id, action)
        && state.posts.status(target) != Some(PostStatus::Visible(id))
    {
        return Err(ChannelError::PostRevision.into());
    }
    Ok(())
}

fn save_packet(
    db: &Connection,
    channel: ChannelId,
    id: PostId,
    packet: &ClosedPublication,
) -> Result<()> {
    db.execute(
        "INSERT INTO channel_publications VALUES(?1,?2,?3)
         ON CONFLICT(channel,id) DO UPDATE SET packet=excluded.packet",
        params![&channel.0[..], &id.0[..], encode(packet)?.as_slice()],
    )?;
    Ok(())
}

fn check_body(action: PostAction, clear: &[u8]) -> Result<()> {
    if clear.len() > MAX_CLEAR_BYTES {
        return Err(ChannelError::Limit.into());
    }
    if clear.is_empty() != matches!(action, PostAction::Delete { .. }) {
        return Err(ChannelError::Format.into());
    }
    Ok(())
}

pub(super) fn apply(
    db: &Connection,
    state: &mut ChannelState,
    packet: &ClosedPublication,
) -> Result<(PostId, Observed)> {
    let channel = state.head.checkpoint().channel;
    let verified = state
        .head
        .authenticate_publication(&packet.proof, &packet.cipher)?;
    let endorsement = packet.endorsement.as_ref().ok_or(ChannelError::Authority)?;
    state.head.verify_endorsement(&verified, endorsement)?;
    let id = verified.id();
    let action = verified.action();
    let observed = state.posts.apply(&state.head, verified)?;
    if observed == Observed::Known {
        return Ok((id, observed));
    }
    if let Some(target) = visible_target(id, action) {
        let clear = open_group_payload(&channel.0, &state.key, &packet.cipher)?;
        check_body(action, &clear)?;
        if state.posts.status(target) == Some(PostStatus::Visible(id)) {
            db.execute(
                "INSERT INTO channel_bodies VALUES(?1,?2,?3,?4)
                 ON CONFLICT(channel,target) DO UPDATE SET version=excluded.version,clear=excluded.clear",
                params![&channel.0[..], &target.0[..], &id.0[..], clear.as_slice()],
            )?;
        }
    } else if let PostAction::Delete { target } = action {
        db.execute(
            "DELETE FROM channel_bodies WHERE channel=?1 AND target=?2",
            params![&channel.0[..], &target.0[..]],
        )?;
    }
    save_packet(db, channel, id, packet)?;
    save(db, state)?;
    Ok((id, observed))
}
