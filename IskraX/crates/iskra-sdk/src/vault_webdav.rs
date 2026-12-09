//! A user-selected ciphertext object collection with HTTPS/WebDAV GET and PUT.
//! Vault heads are exchanged and verified separately by the caller.

use std::{
    io::{self, Read},
    net::SocketAddr,
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use iskra_x_core::{
    accounts::{Digest, digest, recovery::MAX_KIT_BYTES},
    vault::Mirror,
};
use ureq::{
    Agent,
    http::{HeaderValue, Uri, header},
};
use zeroize::Zeroizing;

use crate::{
    PrivateProxy,
    attachment_store::BlobUploads,
    https_route::{HttpsDial, pinned_agent},
    pinned::endpoint_port,
};

use super::Replica;

#[path = "vault_webdav_wire.rs"]
mod wire;
pub(crate) use wire::{RequestBudget, WebDavInput, WebDavPreview, WebDavReplica};

const MAX_CREDENTIAL_BYTES: usize = 2048;
const REQUEST_LIMIT: Duration = Duration::from_secs(8);

/// Credentials are consumed by the mirror and retained only in memory.
/// Source them from the host's protected credential store.
pub struct WebDavCredentials(Option<Zeroizing<String>>);

impl WebDavCredentials {
    pub fn anonymous() -> Self {
        Self(None)
    }

    pub fn basic(username: &str, password: &str) -> io::Result<Self> {
        if username.is_empty()
            || username.len().saturating_add(password.len()) >= MAX_CREDENTIAL_BYTES
            || username.contains(':')
            || username
                .chars()
                .chain(password.chars())
                .any(char::is_control)
        {
            return Err(invalid_configuration());
        }
        let plain = Zeroizing::new(format!("{username}:{password}"));
        let mut header = Zeroizing::new(String::from("Basic "));
        STANDARD.encode_string(plain.as_bytes(), &mut header);
        Ok(Self(Some(header)))
    }

    pub fn bearer(token: &str) -> io::Result<Self> {
        let bare = token.trim_end_matches('=');
        if token.len() > MAX_CREDENTIAL_BYTES
            || bare.is_empty()
            || !bare.bytes().all(|byte| {
                byte.is_ascii_alphanumeric()
                    || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'+' | b'/')
            })
        {
            return Err(invalid_configuration());
        }
        Ok(Self(Some(Zeroizing::new(format!("Bearer {token}")))))
    }

    fn authorization(&self) -> io::Result<Option<HeaderValue>> {
        self.0
            .as_ref()
            .map(|secret| {
                let mut value =
                    HeaderValue::from_str(secret).map_err(|_| invalid_configuration())?;
                value.set_sensitive(true);
                Ok(value)
            })
            .transpose()
    }
}

/// A pre-created, dedicated HTTPS/WebDAV collection. The provider handles
/// sealed ciphertext only and accepts no remote checkpoint, listing or redirect.
pub struct VaultWebDav {
    agent: Agent,
    collection: String,
    id: Digest,
    credentials: WebDavCredentials,
}

impl VaultWebDav {
    /// Use exactly this numeric address and verify TLS for the collection's
    /// DNS name. `slot` is a stable nonzero ID for the configured auth
    /// namespace. Use a new slot when changing to another namespace.
    pub fn resolved(
        collection: &str,
        address: SocketAddr,
        ca_der: &[u8],
        slot: Digest,
        credentials: WebDavCredentials,
    ) -> io::Result<Self> {
        Self::open(
            collection,
            HttpsDial::Direct(address),
            ca_der,
            slot,
            credentials,
        )
    }

    /// Resolve the collection DNS name through the selected proxy and verify
    /// TLS for that name. Connection failures never open a direct socket.
    pub fn proxied(
        collection: &str,
        proxy: PrivateProxy,
        ca_der: &[u8],
        slot: Digest,
        credentials: WebDavCredentials,
    ) -> io::Result<Self> {
        Self::open(
            collection,
            HttpsDial::Proxy(proxy),
            ca_der,
            slot,
            credentials,
        )
    }

    fn open(
        collection: &str,
        dial: HttpsDial,
        ca_der: &[u8],
        slot: Digest,
        credentials: WebDavCredentials,
    ) -> io::Result<Self> {
        let collection = canonical_collection(collection)?;
        if slot == [0; 32] {
            return Err(invalid_configuration());
        }
        let uri = collection
            .parse::<Uri>()
            .map_err(|_| invalid_configuration())?;
        let agent = pinned_agent(&uri, dial, ca_der, REQUEST_LIMIT)?;
        let mut identity = b"Iskra X Vault HTTPS collection v1\0".to_vec();
        identity.extend_from_slice(&slot);
        identity.extend_from_slice(&digest(ca_der));
        identity.extend_from_slice(collection.as_bytes());
        Ok(Self {
            agent,
            collection,
            id: digest(&identity),
            credentials,
        })
    }

    fn object_url(&self, hash: &Digest) -> String {
        format!("{}{}", self.collection, hex::encode(hash))
    }

    fn read_address(
        &self,
        hash: &Digest,
        limit: usize,
        timeout: Duration,
    ) -> io::Result<Option<Vec<u8>>> {
        let limit = limit.min(MAX_KIT_BYTES);
        if limit == 0 {
            return Err(invalid_object());
        }
        let mut request = self
            .agent
            .get(self.object_url(hash))
            .config()
            .timeout_global(Some(timeout))
            .build();
        if let Some(value) = self.credentials.authorization()? {
            request = request.header(header::AUTHORIZATION, value);
        }
        let mut response = request.call().map_err(transport_error)?;
        match response.status().as_u16() {
            200 => {}
            404 => return Ok(None),
            status => return Err(unexpected_status(status)),
        }
        if response.headers().contains_key(header::CONTENT_ENCODING)
            || response
                .body()
                .content_length()
                .is_some_and(|size| size > limit as u64)
        {
            return Err(invalid_object());
        }
        let mut ciphertext = Vec::new();
        response
            .body_mut()
            .with_config()
            .limit(limit as u64 + 1)
            .reader()
            .take(limit as u64 + 1)
            .read_to_end(&mut ciphertext)
            .map_err(|_| invalid_object())?;
        if ciphertext.is_empty() || ciphertext.len() > limit || digest(&ciphertext) != *hash {
            return Err(invalid_object());
        }
        Ok(Some(ciphertext))
    }
    fn present_with(&self, hash: &Digest, length: usize, timeout: Duration) -> io::Result<bool> {
        if !(1..=MAX_KIT_BYTES).contains(&length) {
            return Err(invalid_object());
        }
        let Some(ciphertext) = self.read_address(hash, length, timeout)? else {
            return Ok(false);
        };
        if ciphertext.len() != length {
            return Err(invalid_object());
        }
        Ok(true)
    }

    fn upload_with(
        &self,
        hash: Digest,
        ciphertext: &[u8],
        request_timeout: impl Fn() -> io::Result<Duration>,
    ) -> io::Result<(Digest, usize)> {
        if !(1..=MAX_KIT_BYTES).contains(&ciphertext.len()) || digest(ciphertext) != hash {
            return Err(invalid_object());
        }
        let mut request = self
            .agent
            .put(self.object_url(&hash))
            .config()
            .timeout_global(Some(request_timeout()?))
            .build()
            .header(header::IF_NONE_MATCH, "*")
            .header(header::CONTENT_TYPE, "application/octet-stream");
        if let Some(value) = self.credentials.authorization()? {
            request = request.header(header::AUTHORIZATION, value);
        }
        let response = request.send(ciphertext).map_err(transport_error)?;
        // A conditional PUT may race with an existing valid object. A 2xx
        // response and a collision both require exact independent read-back.
        match response.status().as_u16() {
            200 | 201 | 204 | 412 => {}
            status => return Err(unexpected_status(status)),
        }
        drop(response);
        if self.present_with(&hash, ciphertext.len(), request_timeout()?)? {
            Ok((hash, ciphertext.len()))
        } else {
            Err(invalid_object())
        }
    }
}

impl BlobUploads for VaultWebDav {
    fn present(&mut self, hash: &Digest, length: usize) -> io::Result<bool> {
        self.present_with(hash, length, REQUEST_LIMIT)
    }

    fn upload(&mut self, hash: Digest, ciphertext: &[u8]) -> io::Result<(Digest, usize)> {
        self.upload_with(hash, ciphertext, || Ok(REQUEST_LIMIT))
    }
}

impl Mirror for VaultWebDav {
    fn get(&self, hash: &Digest, limit: usize) -> Option<Vec<u8>> {
        self.read_address(hash, limit, REQUEST_LIMIT).ok().flatten()
    }
}

impl Replica for VaultWebDav {
    fn replica_id(&self) -> Digest {
        self.id
    }
}

fn canonical_collection(collection: &str) -> io::Result<String> {
    if collection.len() > 1024 || collection.contains(['@', '#']) {
        return Err(invalid_configuration());
    }
    let uri = collection
        .parse::<Uri>()
        .map_err(|_| invalid_configuration())?;
    let host = uri.host().ok_or_else(invalid_configuration)?;
    let authority = uri.authority().ok_or_else(invalid_configuration)?;
    let port = endpoint_port(authority.as_str(), host).map_err(|_| invalid_configuration())?;
    let path = uri.path();
    let subpath = path
        .strip_prefix('/')
        .and_then(|path| path.strip_suffix('/'))
        .ok_or_else(invalid_configuration)?;
    if uri.scheme_str() != Some("https")
        || uri.query().is_some()
        || !matches!(
            rustls::pki_types::ServerName::try_from(host),
            Ok(rustls::pki_types::ServerName::DnsName(_))
        )
        || subpath.split('/').any(|part| {
            part.is_empty()
                || matches!(part, "." | "..")
                || !part.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~')
                })
        })
    {
        return Err(invalid_configuration());
    }
    let host = host.to_ascii_lowercase();
    Ok(if port == 443 {
        format!("https://{host}{path}")
    } else {
        format!("https://{host}:{port}{path}")
    })
}

fn invalid_configuration() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "invalid Vault WebDAV configuration",
    )
}

fn invalid_object() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid Vault WebDAV object")
}

fn unexpected_status(status: u16) -> io::Error {
    let kind = match status {
        401 | 403 => io::ErrorKind::PermissionDenied,
        429 | 500..=599 => io::ErrorKind::WouldBlock,
        _ => io::ErrorKind::InvalidData,
    };
    io::Error::new(kind, format!("Vault WebDAV HTTP status {status}"))
}

fn transport_error(_: ureq::Error) -> io::Error {
    io::Error::other("Vault WebDAV transfer failed")
}
