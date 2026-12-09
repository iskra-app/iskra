use std::collections::BTreeMap;

use nostr::prelude::{Event, EventBuilder, FinalizeEvent, Kind, Tag, Timestamp};
use serde::{Deserialize, Serialize};

use super::*;

// Provisional public addressable advertisement. No invitation package or MLS state.
const KIND: Kind = Kind::Custom(39_104);
const TOPIC: &str = "iskra-x-public-room-v1";
const LIFETIME: u64 = 86_400;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Listing {
    name: Option<String>,
}

fn locator(room: ConversationId) -> String {
    format!("{TOPIC}:{}", hex::encode(room.0))
}

fn seen_locator(event: &Event) -> Option<&str> {
    let mut locators = event.tags.iter().filter_map(|tag| match tag.as_slice() {
        [key, value] if key == "d" => Some(value.as_str()),
        _ => None,
    });
    let full = locators.next()?;
    let id = full.strip_prefix(TOPIC)?.strip_prefix(':')?;
    if locators.next().is_some() || crate::group_workspace_api::id(id).is_err() {
        return None;
    }
    Some(full)
}

fn matches_topic(event: &Event) -> bool {
    event.kind == KIND
        && seen_locator(event).is_some()
        && event
            .tags
            .iter()
            .any(|tag| matches!(tag.as_slice(), [name, value] if name == "t" && value == TOPIC))
}

fn order(event: &Event) -> (Timestamp, std::cmp::Reverse<nostr::prelude::EventId>) {
    (event.created_at, std::cmp::Reverse(event.id))
}

pub(crate) fn list<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    closed: &dyn Fn() -> bool,
) -> std::result::Result<Value, WorkspaceError> {
    let routes = with_selected_native(account, |identity| -> Result<_> {
        let scope = Workspace::open(store.native_groups(), identity, false)?;
        connected_routes(scope.groups.db)
    })??;
    let now = wall_seconds()?;
    let deadline = Instant::now() + SYNC_DEADLINE;
    let stopped = || closed() || Instant::now() >= deadline;
    let mut completed = false;
    let mut events = Vec::new();
    for route in &routes {
        if let Ok(received) = route.history(
            json!({"kinds":[KIND.as_u16()], "#t":[TOPIC], "since":now.saturating_sub(LIFETIME), "limit":64}),
            &stopped, matches_topic,
        ) {
            completed = true;
            events.extend(received);
        }
    }
    if !completed || closed() {
        return Err(WorkspaceError::Relay(RelayFailure::Unavailable));
    }
    Ok(json!({"public_rooms": collect(events, now)}))
}

fn collect(events: Vec<Event>, now: u64) -> Vec<Value> {
    let mut heads = BTreeMap::<_, Event>::new();
    for event in events {
        if event.created_at.as_secs() > now.saturating_add(5)
            || now.saturating_sub(event.created_at.as_secs()) >= LIFETIME
        {
            continue;
        }
        let Some(address) = seen_locator(&event) else {
            continue;
        };
        let key = (event.pubkey, address.to_owned());
        if heads.get(&key).is_none_or(|old| order(&event) > order(old)) {
            heads.insert(key, event);
        }
    }
    heads
        .into_iter()
        .filter_map(|((publisher, address), event)| {
            if event.content.len() > 1024 {
                return None;
            }
            let listing: Listing = serde_json::from_str(&event.content).ok()?;
            let name = listing.name?;
            let name = crate::accounts::profile_name(&name).ok()?;
            let publisher = nostr::prelude::ToBech32::to_bech32(&publisher).ok()?;
            Some(
                json!({"id": format!("{publisher}:{address}"), "name":name, "publisher":publisher}),
            )
        })
        .collect()
}

pub(crate) fn set<C: Clock>(
    account: u64,
    store: &mut Store<C>,
    room: ConversationId,
    listed: bool,
    closed: &dyn Fn() -> bool,
) -> std::result::Result<Value, WorkspaceError> {
    let (owner, name, routes) = with_selected_native(account, |identity| -> Result<_> {
        let scope = Workspace::open(store.native_groups(), identity, false)?;
        let current = scope.groups.load_active(room)?;
        if current.anchor().owner != identity.ledger.root_id().map_err(|_| SdkError::Policy)?
            || scope.groups.direct_contact(room)?.is_some()
        {
            return Err(SdkError::Policy);
        }
        let row = scope
            .rooms()?
            .into_iter()
            .find(|row| row.id == hex::encode(room.0))
            .ok_or(SdkError::Policy)?;
        Ok((
            current.anchor().owner,
            row.name,
            connected_routes(scope.groups.db)?,
        ))
    })??;
    let keys = crate::account_api::profile_transport(account, owner)?;
    let address = locator(room);
    let now = wall_seconds()?;
    let deadline = Instant::now() + SYNC_DEADLINE;
    let stopped = || closed() || Instant::now() >= deadline;
    let mut latest = None;
    let mut completed = false;
    for route in &routes {
        if let Ok(history) = route.history(
            json!({"kinds":[KIND.as_u16()], "authors":[keys.public_key().to_hex()], "#d":[address], "limit":1}),
            &stopped,
            |event| matches_topic(event) && event.pubkey == keys.public_key() && seen_locator(event) == Some(address.as_str()),
        ) {
            completed = true;
            for event in history {
                latest = latest.max(Some(event.created_at.as_secs()));
            }
        }
    }
    if !completed || stopped() {
        return Err(WorkspaceError::Relay(RelayFailure::Unavailable));
    }
    let at = latest.map_or(now, |previous| now.max(previous.saturating_add(1)));
    if at > now.saturating_add(5) {
        return Err(SdkError::Policy.into());
    }
    let name = if listed {
        Some(crate::accounts::profile_name(&name)?.to_owned())
    } else {
        None
    };
    let event = EventBuilder::new(
        KIND,
        serde_json::to_string(&Listing { name }).map_err(|_| SdkError::Storage)?,
    )
    .tag(Tag::parse(["d", &address]).map_err(|_| SdkError::Storage)?)
    .tag(Tag::parse(["t", TOPIC]).map_err(|_| SdkError::Storage)?)
    .custom_created_at(Timestamp::from(at))
    .finalize(&keys)
    .map_err(|_| SdkError::Storage)?;
    if crate::account_api::profile_transport(account, owner)?.public_key() != keys.public_key() {
        return Err(SdkError::Policy.into());
    }
    PinnedRelayPool::new(routes)
        .and_then(|pool| pool.publish_event(&event, &stopped))
        .map_err(WorkspaceError::Relay)?;
    Ok(json!({"published":true}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(keys: &nostr::prelude::Keys, at: u64, name: Option<&str>) -> Event {
        EventBuilder::new(KIND, json!({"name":name}).to_string())
            .tag(Tag::parse(["d", &locator(ConversationId([4; 32]))]).unwrap())
            .tag(Tag::parse(["t", TOPIC]).unwrap())
            .custom_created_at(Timestamp::from(at))
            .finalize(keys)
            .unwrap()
    }

    #[test]
    fn directory_uses_the_latest_record_per_publisher_and_expires_ads() {
        let owner = nostr::prelude::Keys::generate();
        let other = nostr::prelude::Keys::generate();
        let listed = frame(&owner, 100, Some("A room"));
        let removed = frame(&owner, 101, None);
        let unrelated = frame(&other, 100, Some("Another publisher"));
        assert!(matches_topic(&listed));
        assert!(listed.verify().is_ok());
        assert_eq!(
            collect(vec![removed, listed.clone(), unrelated], 102)[0]["name"],
            "Another publisher"
        );
        assert!(collect(vec![listed], 100 + LIFETIME).is_empty());
        assert!(collect(vec![frame(&owner, 200, Some("Future"))], 100).is_empty());
    }
}
