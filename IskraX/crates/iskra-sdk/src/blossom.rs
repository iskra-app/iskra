//! Blossom transport for sealed native attachment segments. All destinations
//! and trust anchors are supplied by the host. Tokens never follow redirects.

use std::{
    io::{self, Read},
    net::SocketAddr,
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use iskra_x_core::{
    accounts::{Digest, digest},
    media::{AttachmentError, CHUNK_BYTES, ChunkStore, Manifest},
};
use nostr::prelude::{EventBuilder, FinalizeEvent, Keys, Kind, Tag, Timestamp};
use serde::Deserialize;
use ureq::{
    Agent, Body, Error,
    config::Config,
    http::{Response, Uri, header},
    tls::{Certificate, RootCerts, TlsConfig},
    unversioned::{
        resolver::{ResolvedSocketAddrs, Resolver},
        transport::{Connector, DefaultConnector, NextTimeout, RustlsConnector},
    },
};

use crate::{
    PrivateProxy,
    attachment_store::{AttachmentStore, BlobUploads},
    pinned::endpoint_port,
};

#[path = "blossom_route.rs"]
mod private_route;
use private_route::{ProxyConnector, ProxyResolver};

const MAX_SEGMENT: usize = CHUNK_BYTES + 16;
const MAX_DESCRIPTOR: u64 = 8192;
const TOKEN_SECONDS: u64 = 120;

/// A preselected upload endpoint supported by the configured server.
#[derive(Clone, Copy)]
pub enum UploadEndpoint {
    Bud02,
    Bud13,
}

#[derive(Debug)]
struct SelectedAddress {
    authority: String,
    address: SocketAddr,
}

impl Resolver for SelectedAddress {
    fn resolve(&self, uri: &Uri, _: &Config, _: NextTimeout) -> Result<ResolvedSocketAddrs, Error> {
        if uri.authority().map(|value| value.as_str()) != Some(&self.authority) {
            return Err(Error::HostNotFound);
        }
        let mut addresses = self.empty();
        addresses.push(self.address);
        Ok(addresses)
    }
}

pub struct Blossom {
    agent: Agent,
    origin: String,
    host: String,
    keys: Keys,
    upload_endpoint: UploadEndpoint,
    is_proxied: bool,
}

#[derive(Clone, Copy)]
enum Dial {
    Direct(SocketAddr),
    Proxy(PrivateProxy),
}

impl Blossom {
    /// Connect only to an explicitly selected address, with the original
    /// hostname as the TLS identity and only the supplied CA trusted.
    pub fn resolved(
        origin: &str,
        address: SocketAddr,
        ca_der: &[u8],
        keys: Keys,
        upload_endpoint: UploadEndpoint,
    ) -> io::Result<Self> {
        Self::open(origin, Dial::Direct(address), ca_der, keys, upload_endpoint)
    }

    /// Connect only through the specified proxy and check TLS for the
    /// original HTTPS origin. The proxy handles target DNS.
    pub fn proxied(
        origin: &str,
        proxy: PrivateProxy,
        ca_der: &[u8],
        keys: Keys,
        upload_endpoint: UploadEndpoint,
    ) -> io::Result<Self> {
        Self::open(origin, Dial::Proxy(proxy), ca_der, keys, upload_endpoint)
    }

    fn open(
        origin: &str,
        dial: Dial,
        ca_der: &[u8],
        keys: Keys,
        upload_endpoint: UploadEndpoint,
    ) -> io::Result<Self> {
        let uri: Uri = origin.parse().map_err(|_| invalid_origin())?;
        let authority = uri.authority().ok_or_else(invalid_origin)?;
        let host = uri.host().ok_or_else(invalid_origin)?;
        let port = endpoint_port(authority.as_str(), host).map_err(|_| invalid_origin())?;
        let usable = match dial {
            Dial::Direct(address) => {
                address.port() == port
                    && !address.ip().is_unspecified()
                    && !address.ip().is_multicast()
            }
            Dial::Proxy(proxy) => proxy.usable(),
        };
        if origin.len() > 1024
            || uri.scheme_str() != Some("https")
            || uri.path() != "/"
            || uri.query().is_some()
            || origin.contains(['@', '#'])
            || !matches!(
                rustls::pki_types::ServerName::try_from(host),
                Ok(rustls::pki_types::ServerName::DnsName(_))
            )
            || !usable
            || ca_der.is_empty()
            || ca_der.len() > 16 * 1024
            || rustls::RootCertStore::empty()
                .add(ca_der.to_vec().into())
                .is_err()
        {
            return Err(invalid_origin());
        }
        let config = Config::builder()
            .proxy(None)
            .https_only(true)
            .max_redirects(0)
            .http_status_as_error(false)
            .max_response_header_size(8192)
            .timeout_connect(Some(Duration::from_secs(8)))
            .timeout_global(Some(Duration::from_secs(90)))
            .tls_config(
                TlsConfig::builder()
                    .root_certs(RootCerts::new_with_certs(&[
                        Certificate::from_der(ca_der).to_owned()
                    ]))
                    .build(),
            )
            .build();
        let agent = match dial {
            Dial::Direct(address) => Agent::with_parts(
                config,
                DefaultConnector::default(),
                SelectedAddress {
                    authority: authority.as_str().to_owned(),
                    address,
                },
            ),
            Dial::Proxy(proxy) => {
                let authority = authority.as_str().to_owned();
                let connector = ProxyConnector {
                    proxy,
                    authority: authority.clone(),
                    host: host.to_owned(),
                    port,
                }
                .chain(RustlsConnector::default());
                Agent::with_parts(config, connector, ProxyResolver(authority))
            }
        };
        Ok(Self {
            agent,
            origin: format!("https://{authority}"),
            host: host.to_ascii_lowercase(),
            keys,
            upload_endpoint,
            is_proxied: matches!(dial, Dial::Proxy(_)),
        })
    }

    fn authorization(&self, verb: &str, description: &str, hash_hex: &str) -> io::Result<String> {
        let now = Timestamp::now().as_secs();
        let expiry = now
            .checked_add(TOKEN_SECONDS)
            .ok_or_else(|| io::Error::other("invalid authorization time"))?
            .to_string();
        let tags = [
            ["t", verb],
            ["server", &self.host],
            ["x", hash_hex],
            ["expiration", &expiry],
        ]
        .map(Tag::parse)
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| io::Error::other("invalid Blossom authorization scopes"))?;
        let event = EventBuilder::new(Kind::Custom(24_242), description)
            .tags(tags)
            .custom_created_at(Timestamp::from(now.saturating_sub(1)))
            .finalize(&self.keys)
            .map_err(|_| io::Error::other("Blossom authorization failed"))?;
        let bytes = serde_json::to_vec(&event)
            .map_err(|_| io::Error::other("Blossom authorization encoding failed"))?;
        Ok(format!("Nostr {}", URL_SAFE_NO_PAD.encode(bytes)))
    }

    pub(crate) fn replica_id(&self) -> Digest {
        digest(self.origin.as_bytes())
    }

    pub(crate) fn read_address(
        &self,
        hash: &Digest,
        max_size: usize,
        output: &mut Vec<u8>,
    ) -> io::Result<bool> {
        output.clear();
        validate_size(max_size)?;
        let hash_hex = hex::encode(hash);
        let authorization = self.authorization("get", "Read attachment segment", &hash_hex)?;
        let mut response = self
            .agent
            .get(format!("{}/{hash_hex}", self.origin))
            .header(header::AUTHORIZATION, authorization)
            .call()
            .map_err(transport_error)?;
        if response.status().as_u16() == 404 {
            return Ok(false);
        }
        require_status(&response, &[200])?;
        let limit = max_size as u64 + 1;
        response
            .body_mut()
            .with_config()
            .limit(limit)
            .reader()
            .take(limit)
            .read_to_end(output)?;
        if output.len() > max_size || digest(output) != *hash {
            return Err(invalid_data("Blossom ciphertext size or hash mismatch"));
        }
        Ok(true)
    }
}

#[derive(Deserialize)]
struct Descriptor {
    url: String,
    sha256: String,
    size: usize,
    #[serde(rename = "type")]
    media_type: String,
    #[serde(rename = "uploaded")]
    _uploaded: u64,
}

impl BlobUploads for Blossom {
    fn present(&mut self, hash: &Digest, size: usize) -> io::Result<bool> {
        validate_size(size)?;
        let hash_hex = hex::encode(hash);
        let authorization = self.authorization("get", "Check attachment segment", &hash_hex)?;
        let response = self
            .agent
            .head(format!("{}/{hash_hex}", self.origin))
            .header(header::AUTHORIZATION, authorization)
            .call()
            .map_err(transport_error)?;
        if response.status().as_u16() == 404 {
            return Ok(false);
        }
        require_status(&response, &[200])?;
        let length = response
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|text| text.parse::<usize>().ok());
        if length == Some(size) {
            Ok(true)
        } else {
            Err(invalid_data("Blossom HEAD size mismatch"))
        }
    }

    fn upload(&mut self, hash: Digest, ciphertext: &[u8]) -> io::Result<(Digest, usize)> {
        validate_size(ciphertext.len())?;
        if digest(ciphertext) != hash {
            return Err(invalid_data("invalid ciphertext address"));
        }
        let hash_hex = hex::encode(hash);
        let authorization = self.authorization("upload", "Upload attachment segment", &hash_hex)?;
        let path = match self.upload_endpoint {
            UploadEndpoint::Bud02 => "upload",
            UploadEndpoint::Bud13 => &hash_hex,
        };
        let mut response = self
            .agent
            .put(format!("{}/{path}", self.origin))
            .header(header::AUTHORIZATION, authorization)
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(header::CONTENT_LENGTH, ciphertext.len().to_string())
            .header("X-SHA-256", &hash_hex)
            .send(ciphertext)
            .map_err(transport_error)?;
        require_status(&response, &[200, 201])?;
        let mut bytes = Vec::new();
        response
            .body_mut()
            .with_config()
            .limit(MAX_DESCRIPTOR + 1)
            .reader()
            .take(MAX_DESCRIPTOR + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_DESCRIPTOR {
            return Err(invalid_data("oversized Blossom descriptor"));
        }
        let descriptor: Descriptor = serde_json::from_slice(&bytes)
            .map_err(|_| invalid_data("malformed Blossom descriptor"))?;
        let locator: Uri = descriptor
            .url
            .parse()
            .map_err(|_| invalid_data("invalid Blossom descriptor URL"))?;
        if descriptor.sha256 != hash_hex
            || descriptor.size != ciphertext.len()
            || descriptor.media_type.is_empty()
            || locator.scheme_str() != Some("https")
            || locator
                .authority()
                .is_none_or(|value| value.as_str().contains('@'))
            || descriptor.url.contains('#')
        {
            return Err(invalid_data(
                "Blossom descriptor differs from uploaded ciphertext",
            ));
        }
        Ok((hash, descriptor.size))
    }
}

/// Fetch absent verified chunks from an explicitly ordered list of origins.
/// Every confirmed chunk is durable, so restarting skips it on the next pass.
pub fn fetch_to_cache(
    manifest: &Manifest,
    cache: &mut AttachmentStore,
    servers: &[Blossom],
    cancelled: &dyn Fn() -> bool,
) -> Result<(), AttachmentError> {
    if !uniform_routes(servers) {
        return Err(AttachmentError::Io(invalid_origin()));
    }
    let mut buffer = Vec::new();
    for (index, hash) in manifest.validated_addresses()?.enumerate() {
        if cancelled() {
            return Err(AttachmentError::Cancelled);
        }
        let size = manifest.ciphertext_len(index)?;
        if cache.read_into(hash, size, &mut buffer)? {
            if buffer.len() != size {
                return Err(AttachmentError::Integrity);
            }
            continue;
        }
        let mut found = false;
        let mut last_error = None;
        for server in servers {
            if cancelled() {
                return Err(AttachmentError::Cancelled);
            }
            match server.read_address(hash, size, &mut buffer) {
                Ok(true) if buffer.len() == size => {
                    cache.put(*hash, &buffer)?;
                    found = true;
                    break;
                }
                Ok(true) => last_error = Some(invalid_data("incorrect segment size in manifest")),
                Ok(false) => {}
                Err(error) => last_error = Some(error),
            }
        }
        if !found {
            return Err(last_error.map_or(AttachmentError::Missing, AttachmentError::Io));
        }
    }
    Ok(())
}

pub(crate) fn uniform_routes(servers: &[Blossom]) -> bool {
    servers.first().is_none_or(|first| {
        servers
            .iter()
            .all(|server| server.is_proxied == first.is_proxied)
    })
}

fn validate_size(size: usize) -> io::Result<()> {
    if (16..=MAX_SEGMENT).contains(&size) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Blossom segment size outside bounds",
        ))
    }
}

fn require_status(response: &Response<Body>, allowed: &[u16]) -> io::Result<()> {
    let status = response.status().as_u16();
    if allowed.contains(&status) {
        return Ok(());
    }
    let kind = match status {
        401 | 403 => io::ErrorKind::PermissionDenied,
        429 | 500..=599 => io::ErrorKind::WouldBlock,
        _ => io::ErrorKind::InvalidData,
    };
    Err(io::Error::new(
        kind,
        format!("Blossom HTTP status {status}"),
    ))
}

fn invalid_origin() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "invalid selected Blossom HTTPS origin",
    )
}

fn invalid_data(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn transport_error(error: Error) -> io::Error {
    let kind = match error {
        Error::Timeout(_) => io::ErrorKind::TimedOut,
        Error::Io(error) => error.kind(),
        _ => io::ErrorKind::ConnectionAborted,
    };
    io::Error::new(kind, "Blossom HTTPS request failed")
}
