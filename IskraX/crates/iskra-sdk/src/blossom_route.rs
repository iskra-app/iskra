//! Attach a selected shared proxy tunnel to ureq's streaming HTTP and TLS.

use std::{
    fmt,
    io::{self, Read, Write},
    net::TcpStream,
    time::Duration,
};

use ureq::{
    Error,
    config::Config,
    http::Uri,
    unversioned::{
        resolver::{ResolvedSocketAddrs, Resolver},
        transport::{Buffers, ConnectionDetails, Connector, LazyBuffers, NextTimeout, Transport},
    },
};

use crate::{PrivateProxy, RelayFailure};

const CONNECT_LIMIT: Duration = Duration::from_secs(8);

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
                Error::Io(io::Error::new(kind, "selected Blossom proxy unavailable"))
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
        f.debug_struct("BlossomProxyTunnel").finish()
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
