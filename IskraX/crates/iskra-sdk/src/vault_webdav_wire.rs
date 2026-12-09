//! Ephemeral WebDAV request configuration for the Vault C entry points.

use std::{
    cell::Cell,
    io,
    net::SocketAddr,
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use iskra_x_core::{accounts::Digest, vault::Mirror};
use serde::Deserialize;
use zeroize::ZeroizeOnDrop;

use crate::{PrivateProxy, SdkError, attachment_store::BlobUploads, group_workspace_api::id};

use super::{Replica, VaultWebDav, WebDavCredentials};

const MAX_CERTIFICATE: usize = 22 * 1024;
const MAX_MIRRORS: usize = 3;
const MAX_PREVIEW_REQUESTS: usize = 64;
const MAX_PREVIEW_BYTES: usize = 32 * 1024 * 1024;
const REQUEST_LIMIT: Duration = Duration::from_secs(5);
const OPERATION_LIMIT: Duration = Duration::from_secs(15);

#[derive(Deserialize, ZeroizeOnDrop)]
#[serde(transparent)]
struct Credential(String);

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Auth {
    Anonymous,
    Basic {
        username: Credential,
        password: Credential,
    },
    Bearer {
        token: Credential,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WebDavInput {
    collection: String,
    address: Option<SocketAddr>,
    certificate: String,
    slot: String,
    auth: Auth,
}

impl WebDavInput {
    pub(crate) fn connector(self, proxy: Option<PrivateProxy>) -> Result<VaultWebDav, SdkError> {
        if self.certificate.len() > MAX_CERTIFICATE {
            return Err(SdkError::InvalidRequest);
        }
        if proxy.is_some() && self.address.is_some() {
            return Err(SdkError::Policy);
        }
        let data = STANDARD
            .decode(&self.certificate)
            .map_err(|_| SdkError::InvalidRequest)?;
        let slot = id(&self.slot)?;
        let credentials = match self.auth {
            Auth::Anonymous => Ok(WebDavCredentials::anonymous()),
            Auth::Basic { username, password } => {
                WebDavCredentials::basic(&username.0, &password.0)
            }
            Auth::Bearer { token } => WebDavCredentials::bearer(&token.0),
        }
        .map_err(|_| SdkError::InvalidRequest)?;
        match (self.address, proxy) {
            (Some(address), None) => {
                VaultWebDav::resolved(&self.collection, address, &data, slot, credentials)
            }
            (None, Some(proxy)) => {
                VaultWebDav::proxied(&self.collection, proxy, &data, slot, credentials)
            }
            _ => return Err(SdkError::InvalidRequest),
        }
        .map_err(|_| SdkError::InvalidRequest)
    }
}

pub(crate) struct RequestBudget<'a> {
    deadline: Instant,
    current: &'a dyn Fn() -> bool,
}

impl<'a> RequestBudget<'a> {
    pub(crate) fn new(current: &'a dyn Fn() -> bool) -> Self {
        Self {
            deadline: Instant::now() + OPERATION_LIMIT,
            current,
        }
    }

    fn timeout(&self) -> io::Result<Duration> {
        if !(self.current)() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Vault request was closed",
            ));
        }
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Vault request timed out",
            ));
        }
        Ok(remaining.min(REQUEST_LIMIT))
    }
}

pub(crate) struct WebDavReplica<'a> {
    target: VaultWebDav,
    requests: RequestBudget<'a>,
}

impl<'a> WebDavReplica<'a> {
    pub(crate) fn new(target: VaultWebDav, requests: RequestBudget<'a>) -> Self {
        Self { target, requests }
    }
}

impl BlobUploads for WebDavReplica<'_> {
    fn present(&mut self, hash: &Digest, length: usize) -> io::Result<bool> {
        self.target
            .present_with(hash, length, self.requests.timeout()?)
    }

    fn upload(&mut self, hash: Digest, ciphertext: &[u8]) -> io::Result<(Digest, usize)> {
        self.target
            .upload_with(hash, ciphertext, || self.requests.timeout())
    }
}

impl Mirror for WebDavReplica<'_> {
    fn get(&self, hash: &Digest, limit: usize) -> Option<Vec<u8>> {
        self.target
            .read_address(hash, limit, self.requests.timeout().ok()?)
            .ok()
            .flatten()
    }
}

impl Replica for WebDavReplica<'_> {
    fn replica_id(&self) -> Digest {
        self.target.replica_id()
    }
}

pub(crate) struct WebDavPreview<'a> {
    sources: Vec<VaultWebDav>,
    requests: RequestBudget<'a>,
    remaining_calls: Cell<usize>,
    remaining_bytes: Cell<usize>,
    failed: Cell<bool>,
}

impl<'a> WebDavPreview<'a> {
    pub(crate) fn new(
        mirrors: Vec<WebDavInput>,
        proxy: Option<PrivateProxy>,
        requests: RequestBudget<'a>,
    ) -> Result<Self, SdkError> {
        if !(1..=MAX_MIRRORS).contains(&mirrors.len()) {
            return Err(SdkError::InvalidRequest);
        }
        let sources = mirrors
            .into_iter()
            .map(|mirror| mirror.connector(proxy))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            sources,
            requests,
            remaining_calls: Cell::new(MAX_PREVIEW_REQUESTS),
            remaining_bytes: Cell::new(MAX_PREVIEW_BYTES),
            failed: Cell::new(false),
        })
    }

    pub(crate) fn failed(&self) -> bool {
        self.failed.get()
    }
}

impl Mirror for WebDavPreview<'_> {
    fn get(&self, hash: &Digest, limit: usize) -> Option<Vec<u8>> {
        let mut failure = false;
        for source in &self.sources {
            let calls = self.remaining_calls.get();
            let bytes = self.remaining_bytes.get();
            let timeout = self.requests.timeout();
            let (Ok(timeout), 1.., 1..) = (timeout, calls, bytes) else {
                failure = true;
                break;
            };
            self.remaining_calls.set(calls - 1);
            match source.read_address(hash, limit.min(bytes), timeout) {
                Ok(Some(object)) => {
                    self.remaining_bytes.set(bytes - object.len());
                    return Some(object);
                }
                Ok(None) => {}
                Err(_) => failure = true,
            }
        }
        if failure {
            self.failed.set(true);
        }
        None
    }
}
