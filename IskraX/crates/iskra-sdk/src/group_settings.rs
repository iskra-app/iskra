use iskra_x_core::organization_sync::Change;

use super::*;
use crate::native_groups::organization_sync_transport::OrganizationTransportError;

#[path = "group_organization.rs"]
mod organization;
pub(crate) use organization::OrganizationChange;

fn settings_room(db: &Connection) -> Result<Option<ConversationId>> {
    let mut statement =
        db.prepare("SELECT room FROM native_organization_sync ORDER BY room LIMIT 2")?;
    let mut rows = statement.query([])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let room: Vec<u8> = row.get(0)?;
    if rows.next()?.is_some() {
        return Err(SdkError::Policy);
    }
    Ok(Some(ConversationId(
        room.try_into().map_err(|_| SdkError::Storage)?,
    )))
}

impl Workspace<'_, '_> {
    pub(crate) fn settings_status(&self) -> Result<Value> {
        Ok(json!({
            "settings_room": settings_room(self.groups.db)?.map(|room| hex::encode(room.0)),
        }))
    }

    pub(crate) fn enable_settings(&mut self, room: ConversationId) -> Result<Value> {
        if settings_room(self.groups.db)?.is_some_and(|existing| existing != room) {
            return Err(SdkError::Policy);
        }
        let author = self.authority(&self.local_package(room)?)?;
        self.groups
            .enable_organization_sync(room, author.trusted())?;
        self.settings_status()
    }

    pub(crate) fn draft(&mut self, room: ConversationId) -> Result<Value> {
        self.local_package(room)?;
        let same_account_room = settings_room(self.groups.db)?;
        if same_account_room == Some(room) {
            return Err(SdkError::Policy);
        }
        if let Some(sync_room) = same_account_room {
            let author = self.authority(&self.local_package(sync_room)?)?;
            let state = self.groups.organization_sync(sync_room, author.trusted())?;
            if let Some(draft) = state.winning_changes().find_map(|change| match change {
                Change::Draft { room: target, text } if *target == room => Some(text.as_deref()),
                _ => None,
            }) {
                return Ok(json!({"draft":draft,"shared":true}));
            }
        }
        let local: Option<String> = self
            .groups
            .db
            .query_row(
                "SELECT draft FROM native_group_drafts WHERE room=?1",
                [&room.0[..]],
                |row| row.get(0),
            )
            .optional()?;
        Ok(json!({"draft":local, "shared":same_account_room.is_some()}))
    }

    pub(crate) fn set_draft(
        &mut self,
        room: ConversationId,
        nonce: Digest,
        text: Option<String>,
    ) -> Result<Value> {
        if text.as_ref().is_some_and(|text| text.len() > 16 * 1024) || nonce == [0; 32] {
            return Err(SdkError::InvalidRequest);
        }
        self.local_package(room)?;
        if self.groups.status(room)?.0 != GroupStatus::Active {
            return Err(SdkError::Policy);
        }
        let current = self.draft(room)?;
        if current["draft"] == json!(text) {
            return Ok(current);
        }
        if let Some(sync_room) = settings_room(self.groups.db)? {
            let author = self.authority(&self.local_package(sync_room)?)?;
            self.groups.stage_organization_sync(
                sync_room,
                author.trusted(),
                nonce,
                Change::Draft { room, text },
            )?;
        } else if let Some(draft) = text {
            self.groups.db.execute(
                "INSERT INTO native_group_drafts VALUES (?1,?2)
                 ON CONFLICT(room) DO UPDATE SET draft=excluded.draft",
                params![&room.0[..], draft],
            )?;
        } else {
            self.groups.db.execute(
                "DELETE FROM native_group_drafts WHERE room=?1",
                [&room.0[..]],
            )?;
        }
        self.draft(room)
    }
}

pub(crate) fn synchronize_settings<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    closed: &dyn Fn() -> bool,
) -> std::result::Result<Value, WorkspaceError> {
    let (room, checkpoint, leaf, ledger, peers, routes) =
        with_selected_native(account, |identity| -> Result<_> {
            let ledger = identity.ledger.clone();
            let workspace = Workspace::open(store.native_groups(), identity, false)?;
            let room = settings_room(workspace.groups.db)?.ok_or(SdkError::Policy)?;
            let local = workspace.authority(&workspace.local_package(room)?)?;
            let mut peers = Vec::new();
            for member in workspace.groups.members(room)? {
                if member != local.trusted().identity() {
                    peers.push(load_card(workspace.groups.db, member)?.ok_or(SdkError::Policy)?);
                }
            }
            Ok((
                room,
                local.checkpoint,
                local.leaf,
                ledger,
                peers,
                load_routes(workspace.groups.db)?,
            ))
        })??;
    if routes.is_empty() {
        return Ok(json!({"settings_sync":{"status":"route_required","published":0,"received":0}}));
    }
    let started = Instant::now();
    let elapsed = || started.elapsed().as_secs();
    let cancelled = || {
        closed()
            || started.elapsed() >= SYNC_DEADLINE
            || !with_selected_native(account, |identity| {
                identity
                    .ledger
                    .state()
                    .is_ok_and(|state| state.checkpoint == checkpoint)
            })
            .unwrap_or(false)
    };
    let peer_lease = peers
        .iter()
        .map(|card| lease(store, card, &elapsed, &cancelled))
        .collect::<std::result::Result<Vec<_>, _>>();
    let leases = match peer_lease {
        Ok(leases) => leases,
        Err(WorkspaceError::Group(SdkError::Policy) | WorkspaceError::Relay(_)) => {
            return Ok(
                json!({"settings_sync":{"status":"waiting_for_contact","published":0,"received":0}}),
            );
        }
        Err(error) => return Err(error),
    };
    let authorized = leases
        .iter()
        .map(|peer| store.authorize_native_contact(peer, elapsed()))
        .collect::<Result<Vec<_>>>()?;
    let local = TrustedLeaf {
        leaf: &leaf,
        checkpoint,
        ledger: &ledger,
    };
    let created_at = Timestamp::from(wall_seconds()?);
    let mut published = 0;
    let mut received = 0;
    let mut outbound_ok = false;
    let mut inbound_ok = false;
    for (_, route) in routes {
        if cancelled() {
            break;
        }
        let (relay, _) = route.connector()?;
        let mut groups = store.native_groups();
        if !outbound_ok {
            match groups.flush_organization_sync(room, local, &relay, created_at, &cancelled) {
                Ok(count) => {
                    published += count;
                    outbound_ok = true;
                }
                Err(OrganizationTransportError::Relay(_)) => {}
                Err(OrganizationTransportError::Store(error)) => return Err(error.into()),
            }
        }
        match groups.poll_organization_sync(
            room,
            local,
            &authorized,
            &relay,
            Timestamp::from(0u64),
            &cancelled,
        ) {
            Ok(report) => {
                received += report.applied;
                inbound_ok = true;
            }
            Err(OrganizationTransportError::Relay(_)) => {}
            Err(OrganizationTransportError::Store(error)) => return Err(error.into()),
        }
    }
    let status = if outbound_ok && inbound_ok {
        "synchronized"
    } else {
        "waiting_for_relay"
    };
    Ok(json!({"settings_sync":{"status":status,"published":published,"received":received}}))
}
