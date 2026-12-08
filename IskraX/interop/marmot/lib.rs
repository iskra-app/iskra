//! Rust adapter for explicitly enabled classic Marmot accounts.

mod backend;
pub mod classic;
#[cfg(feature = "app-sdk")]
pub mod classic_api;
#[cfg(feature = "app-sdk")]
mod classic_route;
#[cfg(feature = "app-sdk")]
mod classic_wire;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
