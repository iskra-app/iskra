//! Failover and bounded history collection across explicitly pinned WSS relays.

use std::collections::{BTreeMap, BTreeSet};

use nostr::prelude::{Event, Kind, PublicKey, Timestamp};

use crate::{PinnedTls, RelayFailure};

const MAX_ROUTES: usize = 4;
type Result<T> = std::result::Result<T, RelayFailure>;

mod sealed {
    pub trait Pinned {}
}

/// The native SDK accepts only the pinned connector or a pool of such
/// connectors. Configuration, DNS and trust roots remain with the caller.
pub trait AuthenticatedRelay: sealed::Pinned {
    fn publish_event(&self, event: &Event, cancelled: &dyn Fn() -> bool) -> Result<()>;

    fn mailbox_history(
        &self,
        mailbox: PublicKey,
        kind: Kind,
        since: Timestamp,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Event>>;

    fn next_ephemeral_mail(
        &self,
        mailbox: PublicKey,
        kind: Kind,
        since: Timestamp,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<Event>>;

    fn group_history(
        &self,
        mailbox: &[u8; 32],
        kind: Kind,
        since: Timestamp,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Event>>;
}

impl sealed::Pinned for PinnedTls {}

impl AuthenticatedRelay for PinnedTls {
    fn publish_event(&self, event: &Event, cancelled: &dyn Fn() -> bool) -> Result<()> {
        self.publish_event(event, cancelled)
    }

    fn mailbox_history(
        &self,
        mailbox: PublicKey,
        kind: Kind,
        since: Timestamp,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Event>> {
        self.mailbox_history(mailbox, kind, since, cancelled)
    }

    fn next_ephemeral_mail(
        &self,
        mailbox: PublicKey,
        kind: Kind,
        since: Timestamp,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<Event>> {
        self.next_ephemeral_mail(mailbox, kind, since, cancelled)
    }

    fn group_history(
        &self,
        mailbox: &[u8; 32],
        kind: Kind,
        since: Timestamp,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Event>> {
        self.group_history(mailbox, kind, since, cancelled)
    }
}

/// Ordered failover for writes and overlap collection for reads. All routes
/// have separate TLS verification and deadlines. A successful read proves a
/// bounded relay snapshot completed; callers still verify protocol authority.
pub struct PinnedRelayPool {
    routes: Vec<PinnedTls>,
}

impl PinnedRelayPool {
    pub fn new(routes: Vec<PinnedTls>) -> Result<Self> {
        if routes.is_empty() || routes.len() > MAX_ROUTES {
            return Err(RelayFailure::Rejected);
        }
        let private = routes[0].is_proxied();
        if routes.iter().any(|route| route.is_proxied() != private) {
            return Err(RelayFailure::Rejected);
        }
        let mut origins = BTreeSet::new();
        for route in &routes {
            let uri: tungstenite::http::Uri =
                route.origin().parse().map_err(|_| RelayFailure::Rejected)?;
            let host = uri
                .host()
                .ok_or(RelayFailure::Rejected)?
                .to_ascii_lowercase();
            let origin = (host, uri.port_u16().unwrap_or(443), uri.path().to_owned());
            if !origins.insert(origin) {
                return Err(RelayFailure::Rejected);
            }
        }
        Ok(Self { routes })
    }

    fn history(
        &self,
        read: impl Fn(&PinnedTls) -> Result<Vec<Event>>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Event>> {
        let mut completed = false;
        let mut events = BTreeMap::new();
        let mut failure = RelayFailure::Unavailable;
        for relay in &self.routes {
            if cancelled() {
                return Err(RelayFailure::Cancelled);
            }
            match read(relay) {
                Ok(snapshot) => {
                    completed = true;
                    for event in snapshot {
                        events.entry(event.id).or_insert(event);
                    }
                }
                Err(RelayFailure::Cancelled) => return Err(RelayFailure::Cancelled),
                Err(RelayFailure::Rejected) => failure = RelayFailure::Rejected,
                Err(RelayFailure::Unavailable) => {}
            }
        }
        if cancelled() {
            return Err(RelayFailure::Cancelled);
        }
        if completed {
            Ok(events.into_values().collect())
        } else {
            Err(failure)
        }
    }
}

impl sealed::Pinned for PinnedRelayPool {}

impl AuthenticatedRelay for PinnedRelayPool {
    fn publish_event(&self, event: &Event, cancelled: &dyn Fn() -> bool) -> Result<()> {
        if cancelled() {
            return Err(RelayFailure::Cancelled);
        }
        event.verify().map_err(|_| RelayFailure::Rejected)?;
        let mut failure = RelayFailure::Unavailable;
        for relay in &self.routes {
            if cancelled() {
                return Err(RelayFailure::Cancelled);
            }
            match relay.publish_event(event, cancelled) {
                Ok(()) => return Ok(()),
                Err(RelayFailure::Cancelled) => return Err(RelayFailure::Cancelled),
                Err(RelayFailure::Rejected) => failure = RelayFailure::Rejected,
                Err(RelayFailure::Unavailable) => {}
            }
        }
        if cancelled() {
            return Err(RelayFailure::Cancelled);
        }
        Err(failure)
    }

    fn mailbox_history(
        &self,
        mailbox: PublicKey,
        kind: Kind,
        since: Timestamp,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Event>> {
        self.history(
            |relay| relay.mailbox_history(mailbox, kind, since, cancelled),
            cancelled,
        )
    }

    fn next_ephemeral_mail(
        &self,
        mailbox: PublicKey,
        kind: Kind,
        since: Timestamp,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<Event>> {
        let mut active = false;
        let mut failure = RelayFailure::Unavailable;
        for relay in &self.routes {
            if cancelled() {
                return Err(RelayFailure::Cancelled);
            }
            match relay.next_ephemeral_mail(mailbox, kind, since, cancelled) {
                Ok(Some(event)) => return Ok(Some(event)),
                Ok(None) => active = true,
                Err(RelayFailure::Cancelled) => return Err(RelayFailure::Cancelled),
                Err(RelayFailure::Rejected) => failure = RelayFailure::Rejected,
                Err(RelayFailure::Unavailable) => {}
            }
        }
        if cancelled() {
            return Err(RelayFailure::Cancelled);
        }
        if active { Ok(None) } else { Err(failure) }
    }

    fn group_history(
        &self,
        mailbox: &[u8; 32],
        kind: Kind,
        since: Timestamp,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Event>> {
        self.history(
            |relay| relay.group_history(mailbox, kind, since, cancelled),
            cancelled,
        )
    }
}
