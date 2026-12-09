//! Pinned HTTPS for ciphertext stores. Every connection has an explicit route.

use std::{
    fmt,
    io::{self, Read, Write},
    net::{SocketAddr, TcpStream},
    time::Duration,
};

use ureq::{
    Agent, Error,
    config::Config,
    http::Uri,
    tls::{Certificate, RootCerts, TlsConfig},
    unversioned::{
        resolver::{ResolvedSocketAddrs, Resolver},
        transport::{
            Buffers, ConnectionDetails, Connector, DefaultConnector, LazyBuffers, NextTimeout,
            RustlsConnector, Transport,
        },
    },
};

use crate::{PrivateProxy, RelayFailure, pinned::endpoint_port};

const CONNECT_LIMIT: Duration = Duration::from_secs(8);

#[derive(Clone, Copy)]
pub(crate) enum HttpsDial {
    Direct(SocketAddr),
    Proxy(PrivateProxy),
}

pub(crate) fn pinned_agent(
    origin: &Uri,
    dial: HttpsDial,
    ca_der: &[u8],
    timeout: Duration,
) -> io::Result<Agent> {
    let authority = origin.authority().ok_or_else(invalid_route)?;
    let host = origin.host().ok_or_else(invalid_route)?;
    let port = endpoint_port(authority.as_str(), host).map_err(|_| invalid_route())?;
    let usable = match dial {
        HttpsDial::Direct(address) => {
            address.port() == port && !address.ip().is_unspecified() && !address.ip().is_multicast()
        }
        HttpsDial::Proxy(proxy) => proxy.usable(),
    };
    if origin.scheme_str() != Some("https")
        || authority.as_str().contains('@')
        || !usable
        || ca_der.is_empty()
        || ca_der.len() > 16 * 1024
        || rustls::RootCertStore::empty()
            .add(ca_der.to_vec().into())
            .is_err()
    {
        return Err(invalid_route());
    }
    let config = Config::builder()
        .proxy(None)
        .https_only(true)
        .max_redirects(0)
        .http_status_as_error(false)
        .max_response_header_size(8192)
        .timeout_connect(Some(timeout.min(CONNECT_LIMIT)))
        .timeout_global(Some(timeout))
        .tls_config(
            TlsConfig::builder()
                .root_certs(RootCerts::new_with_certs(&[
                    Certificate::from_der(ca_der).to_owned()
                ]))
                .build(),
        )
        .build();
    let authority = authority.as_str().to_owned();
    Ok(match dial {
        HttpsDial::Direct(address) => Agent::with_parts(
            config,
            DefaultConnector::default(),
            SelectedAddress { authority, address },
        ),
        HttpsDial::Proxy(proxy) => {
            let connector = ProxyConnector {
                proxy,
                authority: authority.clone(),
                host: host.to_owned(),
                port,
            }
            .chain(RustlsConnector::default());
            Agent::with_parts(config, connector, ProxyResolver(authority))
        }
    })
}

fn invalid_route() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "invalid pinned HTTPS route")
}

#[derive(Debug)]
struct SelectedAddress {
    authority: String,
    address: SocketAddr,
}

impl Resolver for SelectedAddress {
    fn resolve(&self, uri: &Uri, _: &Config, _: NextTimeout) -> Result<ResolvedSocketAddrs, Error> {
        if uri.scheme_str() != Some("https")
            || uri.authority().map(|value| value.as_str()) != Some(&self.authority)
        {
            return Err(Error::HostNotFound);
        }
        let mut addresses = self.empty();
        addresses.push(self.address);
        Ok(addresses)
    }
}

#[derive(Debug)]
pub(super) struct ProxyConnector {
    pub proxy: PrivateProxy,
    pub authority: String,
    pub host: String,
    pub port: u16,
}

#[derive(Debug)]
pub(super) struct ProxyResolver(pub String);

impl Resolver for ProxyResolver {
    fn resolve(&self, uri: &Uri, _: &Config, _: NextTimeout) -> Result<ResolvedSocketAddrs, Error> {
        if uri.scheme_str() != Some("https")
            || uri.authority().map(|value| value.as_str()) != Some(&self.0)
        {
            return Err(Error::HostNotFound);
        }
        // The connector deliberately does not receive any origin IPs.
        Ok(self.empty())
    }
}

impl Connector for ProxyConnector {
    type Out = Tunnel;

    fn connect(&self, details: &ConnectionDetails, _: Option<()>) -> Result<Option<Tunnel>, Error> {
        if !details.needs_tls()
            || details.uri.authority().map(|value| value.as_str()) != Some(&self.authority)
            || !details.addrs.is_empty()
        {
            return Err(Error::HostNotFound);
        }
        let limit = details
            .timeout
            .not_zero()
            .map_or(CONNECT_LIMIT, |value| (*value).min(CONNECT_LIMIT));
        let socket = self
            .proxy
            .open_stream(&self.host, self.port, limit)
            .map_err(|error| {
                let kind = match error {
                    RelayFailure::Rejected => io::ErrorKind::PermissionDenied,
                    RelayFailure::Unavailable => io::ErrorKind::NotConnected,
                    RelayFailure::Cancelled => io::ErrorKind::Interrupted,
                };
                Error::Io(io::Error::new(kind, "selected HTTPS proxy unavailable"))
            })?;
        Ok(Some(Tunnel {
            socket,
            buffers: LazyBuffers::new(
                details.config.input_buffer_size(),
                details.config.output_buffer_size(),
            ),
        }))
    }
}

pub(super) struct Tunnel {
    socket: TcpStream,
    buffers: LazyBuffers,
}

impl fmt::Debug for Tunnel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpsProxyTunnel").finish()
    }
}

impl Transport for Tunnel {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), Error> {
        self.socket
            .set_write_timeout(timeout.not_zero().map(|value| *value))?;
        self.socket
            .write_all(&self.buffers.output()[..amount])
            .map_err(|error| io_error(error, timeout))
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, Error> {
        self.socket
            .set_read_timeout(timeout.not_zero().map(|value| *value))?;
        let bytes = self
            .socket
            .read(self.buffers.input_append_buf())
            .map_err(|error| io_error(error, timeout))?;
        self.buffers.input_appended(bytes);
        Ok(bytes > 0)
    }

    fn is_open(&mut self) -> bool {
        if self.socket.set_nonblocking(true).is_err() {
            return false;
        }
        let open = self
            .socket
            .peek(&mut [0])
            .is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock);
        self.socket.set_nonblocking(false).is_ok() && open
    }
}

fn io_error(error: io::Error, timeout: NextTimeout) -> Error {
    if matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    ) {
        Error::Timeout(timeout.reason)
    } else {
        error.into()
    }
}
