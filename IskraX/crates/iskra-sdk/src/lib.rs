//! Durable test-session SDK. Network protocol and account provisioning live above this contract.

mod api;
mod attachment_api;
#[path = "native_group_workspace.rs"]
pub mod group_workspace;
mod group_workspace_api;
mod https_route;
mod native_api;
mod native_fixture;
mod pinned;
mod relay_pool;
mod storage;
mod transport;

pub use api::{FixtureSession, Request, Response};
pub use storage::{
    Clock, Delivery, Message, NativePreferencesChange, Room, RoomPreferences, SdkError, Store,
    SystemClock,
};
pub use storage::{native, native_contacts, native_delivery, native_groups};
pub use transport::{Envelope, RelayFailure, Route, Routes, TestRelay, Transport};

pub use pinned::{PinnedTls, PrivateProxy, WebSocketFixtureRelay};
pub use relay_pool::{AuthenticatedRelay, PinnedRelayPool};
mod account_api;
pub mod accounts;
pub mod attachment_store;
mod attachment_transfer;
pub mod blossom;
pub mod channel_store;
mod fts;
pub mod names_store;
pub mod vault_store;
pub mod witness_store;

#[cfg(test)]
mod view_once_research;
