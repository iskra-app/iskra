//! One explicit route policy for the selected native workspace's WSS and
//! HTTPS witness requests. Other SDK features have independent settings.

use std::net::SocketAddr;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use iskra_x_core::accounts::{Digest, digest};
use rusqlite::{Connection, OptionalExtension};
use rustls::{RootCertStore, pki_types::CertificateDer};
use serde::{Deserialize, Serialize};

use crate::{PinnedTls, PrivateProxy, SdkError, pinned::endpoint_port};

type Result<T> = std::result::Result<T, SdkError>;

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum GroupTransport {
    Direct {},
    Private { proxy: ProxyInput },
}

impl Default for GroupTransport {
    fn default() -> Self {
        Self::Direct {}
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ProxyInput {
    Socks5 { address: SocketAddr },
    HttpConnect { address: SocketAddr },
}

impl From<ProxyInput> for PrivateProxy {
    fn from(value: ProxyInput) -> Self {
        match value {
            ProxyInput::Socks5 { address } => Self::Socks5(address),
            ProxyInput::HttpConnect { address } => Self::HttpConnect(address),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum TransportPurpose {
    Relay,
    Witness,
}

impl GroupTransport {
    pub(crate) fn proxy(self) -> Option<PrivateProxy> {
        match self {
            Self::Direct {} => None,
            Self::Private { proxy } => Some(proxy.into()),
        }
    }

    fn validate(self) -> Result<Self> {
        if matches!(self, Self::Private { proxy } if !PrivateProxy::from(proxy).usable()) {
            return Err(SdkError::InvalidRequest);
        }
        Ok(self)
    }

    pub(super) fn load(db: &Connection) -> Result<Self> {
        let value: Option<Vec<u8>> = db
            .query_row(
                "SELECT policy FROM native_group_transport WHERE slot=1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        value
            .map(|wire| {
                let policy: Self = serde_json::from_slice(&wire).map_err(|_| SdkError::Storage)?;
                policy.validate()
            })
            .transpose()
            .map(Option::unwrap_or_default)
    }

    pub(super) fn save(self, db: &Connection) -> Result<()> {
        self.validate()?;
        let wire = serde_json::to_vec(&self).map_err(|_| SdkError::Storage)?;
        db.execute(
            "INSERT INTO native_group_transport VALUES(1,?1)
             ON CONFLICT(slot) DO UPDATE SET policy=excluded.policy",
            [wire],
        )?;
        Ok(())
    }

    pub(super) fn connector(
        self,
        purpose: TransportPurpose,
        origin: &str,
        direct: Option<&str>,
        certificate: &str,
    ) -> Result<(PinnedTls, Digest)> {
        if origin.len() > 1024 || certificate.len() > 16 * 1024 {
            return Err(SdkError::InvalidRequest);
        }
        let uri: tungstenite::http::Uri = origin.parse().map_err(|_| SdkError::InvalidRequest)?;
        let host = uri.host().ok_or(SdkError::InvalidRequest)?;
        let authority = uri.authority().ok_or(SdkError::InvalidRequest)?;
        let port = endpoint_port(authority.as_str(), host).map_err(|_| SdkError::InvalidRequest)?;
        let scheme = match purpose {
            TransportPurpose::Relay => "wss",
            TransportPurpose::Witness => "https",
        };
        if uri.scheme_str() != Some(scheme) {
            return Err(SdkError::InvalidRequest);
        }
        // The socket from an existing descriptor remains part of its verified
        // metadata. Private transport never sends a packet to this socket.
        let address = direct.map(|value| socket(value, port)).transpose()?;
        let der = STANDARD
            .decode(certificate)
            .map_err(|_| SdkError::InvalidRequest)?;
        let fingerprint = digest(&der);
        let mut anchors = RootCertStore::empty();
        anchors
            .add(CertificateDer::from(der))
            .map_err(|_| SdkError::InvalidRequest)?;
        let route = match self {
            Self::Direct {} => {
                let address = address.ok_or(SdkError::InvalidRequest)?;
                match purpose {
                    TransportPurpose::Relay => PinnedTls::resolved(address, origin, anchors),
                    TransportPurpose::Witness => PinnedTls::https(address, origin, anchors),
                }
            }
            Self::Private { proxy } => PinnedTls::proxied(proxy.into(), origin, anchors),
        }
        .map_err(|_| SdkError::InvalidRequest)?;
        Ok((route, fingerprint))
    }
}

fn socket(value: &str, port: u16) -> Result<SocketAddr> {
    if value.len() > 64 {
        return Err(SdkError::InvalidRequest);
    }
    let address: SocketAddr = value.parse().map_err(|_| SdkError::InvalidRequest)?;
    if address.port() != port || address.ip().is_unspecified() || address.ip().is_multicast() {
        return Err(SdkError::InvalidRequest);
    }
    Ok(address)
}

pub(crate) fn migrate_group_transport(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS native_group_transport (
            slot INTEGER PRIMARY KEY CHECK(slot=1), policy BLOB NOT NULL
         ) STRICT;",
    )?;
    Ok(())
}
