use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Envelope {
    pub room: String,
    pub operation: String,
    pub ciphertext: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum RelayFailure {
    #[error("relay is unavailable")]
    Unavailable,
    #[error("relay rejected the request")]
    Rejected,
    #[error("operation cancelled")]
    Cancelled,
}

pub trait Transport {
    /// A success is the relay's acknowledgment of this exact envelope.
    fn publish(
        &mut self,
        envelope: &Envelope,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), RelayFailure>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Route {
    Direct,
    Private,
}

pub struct Routes<D, P> {
    pub direct: D,
    pub private: Option<P>,
    pub route: Route,
}

impl<D: Transport, P: Transport> Transport for Routes<D, P> {
    fn publish(
        &mut self,
        envelope: &Envelope,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), RelayFailure> {
        if cancelled() {
            return Err(RelayFailure::Cancelled);
        }
        match self.route {
            Route::Direct => self.direct.publish(envelope, cancelled),
            Route::Private => self
                .private
                .as_mut()
                .ok_or(RelayFailure::Unavailable)?
                .publish(envelope, cancelled),
        }
    }
}

/// A deterministic relay for test sessions. Only ciphertext is recorded.
#[derive(Default)]
pub struct TestRelay {
    pub online: bool,
    pub lose_next_ack: bool,
    packets: BTreeMap<String, Envelope>,
}

impl TestRelay {
    pub fn connected() -> Self {
        Self {
            online: true,
            ..Self::default()
        }
    }
    pub fn packets(&self) -> impl Iterator<Item = &Envelope> {
        self.packets.values()
    }
}

impl Transport for TestRelay {
    fn publish(
        &mut self,
        envelope: &Envelope,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), RelayFailure> {
        if cancelled() {
            return Err(RelayFailure::Cancelled);
        }
        if !self.online {
            return Err(RelayFailure::Unavailable);
        }
        match self.packets.entry(envelope.operation.clone()) {
            std::collections::btree_map::Entry::Vacant(slot) => {
                slot.insert(envelope.clone());
            }
            std::collections::btree_map::Entry::Occupied(slot) if slot.get() == envelope => {}
            std::collections::btree_map::Entry::Occupied(_) => return Err(RelayFailure::Rejected),
        }
        if std::mem::take(&mut self.lose_next_ack) {
            return Err(RelayFailure::Unavailable);
        }
        Ok(())
    }
}
