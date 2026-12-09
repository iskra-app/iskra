//! TCP route selection before origin TLS. Proxy negotiation never resolves the
//! endpoint on this device and reads only the framed tunnel handshake.

use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs},
    sync::mpsc::{self, RecvTimeoutError},
    time::{Duration, Instant},
};

use crate::RelayFailure;

const MAX_PROXY_HEADER: usize = 8192;
const CANCELLATION_POLL: Duration = Duration::from_millis(100);

/// A preselected proxy socket. Only the proxy discovers the target address.
/// Both modes support unauthenticated tunnels to the TLS origin.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PrivateProxy {
    Socks5(SocketAddr),
    HttpConnect(SocketAddr),
}

impl PrivateProxy {
    pub(crate) fn usable(self) -> bool {
        Dialer::Proxy(self).usable()
    }

    pub(crate) fn open_stream(
        self,
        host: &str,
        port: u16,
        timeout: Duration,
    ) -> Result<TcpStream, RelayFailure> {
        let socket = Dialer::Proxy(self)
            .open(host, port, timeout, &|| false)?
            .socket;
        // The streaming HTTP transport supplies its own per-phase limits.
        socket
            .set_read_timeout(None)
            .map_err(|_| RelayFailure::Unavailable)?;
        socket
            .set_write_timeout(None)
            .map_err(|_| RelayFailure::Unavailable)?;
        Ok(socket)
    }
}

#[derive(Clone, Copy)]
pub(super) enum Dialer {
    Direct(SocketAddr),
    PublicRelay,
    Proxy(PrivateProxy),
}

impl Dialer {
    pub(super) fn usable(self) -> bool {
        match self {
            Self::PublicRelay => true,
            Self::Direct(socket)
            | Self::Proxy(PrivateProxy::Socks5(socket) | PrivateProxy::HttpConnect(socket)) => {
                socket.port() != 0 && !socket.ip().is_unspecified() && !socket.ip().is_multicast()
            }
        }
    }

    pub(super) fn open<'a>(
        self,
        host: &str,
        port: u16,
        timeout: Duration,
        cancelled: &'a dyn Fn() -> bool,
    ) -> Result<DeadlineSocket<'a>, RelayFailure> {
        if cancelled() {
            return Err(RelayFailure::Cancelled);
        }
        let deadline = Instant::now() + timeout;
        let socket = match self {
            Self::PublicRelay => public_socket(host, port, deadline, cancelled)?,
            Self::Direct(addr)
            | Self::Proxy(PrivateProxy::Socks5(addr) | PrivateProxy::HttpConnect(addr)) => {
                TcpStream::connect_timeout(&addr, timeout)
                    .map_err(|error| map_io(error, cancelled))?
            }
        };
        let mut connection = DeadlineSocket {
            socket,
            deadline,
            cancelled,
        };
        let negotiated = match self {
            Self::Proxy(PrivateProxy::Socks5(_)) => socks_connect(&mut connection, host, port),
            Self::Proxy(PrivateProxy::HttpConnect(_)) => http_connect(&mut connection, host, port),
            Self::Direct(_) | Self::PublicRelay => Ok(()),
        };
        negotiated.map_err(|error| map_io(error, cancelled))?;
        if cancelled() {
            return Err(RelayFailure::Cancelled);
        }
        Ok(connection)
    }
}

/// Bootstrap hostnames resolve only in direct mode. The TLS connector still
/// validates the configured hostname independently of the resolved IP.
fn public_socket(
    host: &str,
    port: u16,
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
) -> Result<TcpStream, RelayFailure> {
    let host = host.to_owned();
    let (sender, receiver) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("iskra-relay-dns".into())
        .spawn(move || {
            let sockets = (host.as_str(), port)
                .to_socket_addrs()
                .map(|list| list.take(8).collect::<Vec<_>>());
            let _ = sender.send(sockets);
        })
        .map_err(|_| RelayFailure::Unavailable)?;
    let sockets = loop {
        if cancelled() {
            return Err(RelayFailure::Cancelled);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(RelayFailure::Unavailable);
        }
        match receiver.recv_timeout(remaining.min(CANCELLATION_POLL)) {
            Ok(Ok(sockets)) => break sockets,
            Err(RecvTimeoutError::Timeout) => continue,
            Ok(Err(_)) | Err(RecvTimeoutError::Disconnected) => {
                return Err(RelayFailure::Unavailable);
            }
        }
    };
    for socket in sockets {
        if cancelled() {
            return Err(RelayFailure::Cancelled);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        if let Ok(stream) =
            TcpStream::connect_timeout(&socket, remaining.min(Duration::from_secs(1)))
        {
            return Ok(stream);
        }
    }
    Err(RelayFailure::Unavailable)
}

pub(super) fn tls_host(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host)
}

fn socks_connect(io: &mut (impl Read + Write), host: &str, port: u16) -> io::Result<()> {
    io.write_all(&[5, 1, 0])?;
    let mut method = [0; 2];
    io.read_exact(&mut method)?;
    if method != [5, 0] {
        return Err(rejected());
    }
    let mut request = vec![5, 1, 0];
    match tls_host(host).parse::<IpAddr>() {
        Ok(IpAddr::V4(address)) => {
            request.push(1);
            request.extend_from_slice(&address.octets());
        }
        Ok(IpAddr::V6(address)) => {
            request.push(4);
            request.extend_from_slice(&address.octets());
        }
        Err(_) => {
            let length = u8::try_from(host.len()).map_err(|_| rejected())?;
            request.extend_from_slice(&[3, length]);
            request.extend_from_slice(host.as_bytes());
        }
    }
    request.extend_from_slice(&port.to_be_bytes());
    io.write_all(&request)?;

    let mut reply = [0; 4];
    io.read_exact(&mut reply)?;
    let mut bind = [0; 257];
    let address_bytes = match reply {
        [5, 0, 0, 1] => 4,
        [5, 0, 0, 4] => 16,
        [5, 0, 0, 3] => {
            io.read_exact(&mut bind[..1])?;
            usize::from(bind[0])
        }
        _ => return Err(rejected()),
    };
    if address_bytes == 0 {
        return Err(rejected());
    }
    io.read_exact(&mut bind[..address_bytes + 2])
}

fn http_connect(io: &mut (impl Read + Write), host: &str, port: u16) -> io::Result<()> {
    let authority = format!("{host}:{port}");
    write!(
        io,
        "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n"
    )?;
    let mut input = BufReader::new(io).take(MAX_PROXY_HEADER as u64);
    let mut header = Vec::new();
    loop {
        let line = header.len();
        if input.read_until(b'\n', &mut header)? == 0 || !header[line..].ends_with(b"\r\n") {
            return Err(rejected());
        }
        if header.ends_with(b"\r\n\r\n") {
            match proxy_status(&header)? {
                // Every origin in this connector speaks TLS after our
                // ClientHello. An early payload cannot belong to that stream.
                200..=299 if input.get_ref().buffer().is_empty() => return Ok(()),
                100 | 102..=199 => header.clear(),
                _ => return Err(rejected()),
            }
        }
    }
}

fn proxy_status(header: &[u8]) -> io::Result<u16> {
    let text = std::str::from_utf8(header.strip_suffix(b"\r\n\r\n").ok_or_else(rejected)?)
        .map_err(|_| rejected())?;
    let mut lines = text.split("\r\n");
    let mut status = lines.next().ok_or_else(rejected)?.splitn(3, ' ');
    let version = status.next().ok_or_else(rejected)?;
    let code = status.next().ok_or_else(rejected)?;
    if !matches!(version, "HTTP/1.0" | "HTTP/1.1")
        || code.len() != 3
        || !code.bytes().all(|byte| byte.is_ascii_digit())
        || status.next().is_some_and(|reason| !header_value(reason))
    {
        return Err(rejected());
    }
    for line in lines {
        let (name, value) = line.split_once(':').ok_or_else(rejected)?;
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
            || !header_value(value)
        {
            return Err(rejected());
        }
    }
    code.parse().map_err(|_| rejected())
}

fn header_value(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte == b'\t' || (b' '..=b'~').contains(&byte))
}

fn rejected() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "proxy tunnel negotiation rejected",
    )
}

fn map_io(error: io::Error, cancelled: &dyn Fn() -> bool) -> RelayFailure {
    if cancelled() {
        RelayFailure::Cancelled
    } else if error.kind() == io::ErrorKind::InvalidData {
        RelayFailure::Rejected
    } else {
        RelayFailure::Unavailable
    }
}

pub(super) struct DeadlineSocket<'a> {
    socket: TcpStream,
    deadline: Instant,
    cancelled: &'a dyn Fn() -> bool,
}

impl DeadlineSocket<'_> {
    fn poll_timeout(&self) -> io::Result<Duration> {
        if (self.cancelled)() {
            return Err(io::Error::other("cancelled"));
        }
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "deadline"));
        }
        Ok(remaining.min(CANCELLATION_POLL))
    }
}

impl Read for DeadlineSocket<'_> {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        loop {
            self.socket.set_read_timeout(Some(self.poll_timeout()?))?;
            match self.socket.read(data) {
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    continue;
                }
                result => return result,
            }
        }
    }
}

impl Write for DeadlineSocket<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        loop {
            self.socket.set_write_timeout(Some(self.poll_timeout()?))?;
            match self.socket.write(data) {
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    continue;
                }
                result => return result,
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct ProxyReply<'a> {
        input: &'a [u8],
        reads: usize,
    }

    impl Read for ProxyReply<'_> {
        fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
            self.reads += 1;
            self.input.read(data)
        }
    }

    impl Write for ProxyReply<'_> {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn connect_parses_buffered_http_responses_without_consuming_early_origin_data() {
        let mut accepted = ProxyReply {
            input: b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\n\r\n",
            reads: 0,
        };
        http_connect(&mut accepted, "relay.invalid", 443).unwrap();
        assert_eq!(accepted.reads, 1);
        let mut early = ProxyReply {
            input: b"HTTP/1.1 200 OK\r\n\r\nearly origin data",
            reads: 0,
        };
        assert_eq!(
            http_connect(&mut early, "relay.invalid", 443)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData,
        );
    }
}
