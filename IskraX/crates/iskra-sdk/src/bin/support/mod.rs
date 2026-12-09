use std::{
    io::{self, Read, Write},
    net::TcpStream,
    time::{Duration, Instant},
};

const CONNECTION_LIMIT: Duration = Duration::from_secs(3);

/// Bound the whole local HTTP exchange, including fragmented reads and writes.
pub(super) struct DeadlineConnection {
    connection: TcpStream,
    end: Instant,
}

impl DeadlineConnection {
    pub(super) fn new(connection: TcpStream) -> Self {
        Self {
            connection,
            end: Instant::now() + CONNECTION_LIMIT,
        }
    }

    fn remaining(&self) -> io::Result<Option<Duration>> {
        let remaining = self.end.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(Some(remaining))
    }
}

impl Read for DeadlineConnection {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        self.connection.set_read_timeout(self.remaining()?)?;
        self.connection.read(data)
    }
}

impl Write for DeadlineConnection {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.connection.set_write_timeout(self.remaining()?)?;
        self.connection.write(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.connection.flush()
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use super::*;

    #[test]
    fn expiring_an_exchange_blocks_both_directions_even_when_the_socket_is_ready() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut peer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (connection, _) = listener.accept().unwrap();
        let mut bounded = DeadlineConnection::new(connection);

        peer.write_all(b"ab").unwrap();
        let mut first = [0];
        bounded.read_exact(&mut first).unwrap();
        assert_eq!(first, *b"a");

        bounded.end = Instant::now();
        assert_eq!(
            bounded.read(&mut first).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        assert_eq!(
            bounded.write(b"response").unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
    }
}
