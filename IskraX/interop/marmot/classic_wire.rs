use std::{
    net::{SocketAddr, TcpStream, ToSocketAddrs},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use nostr::{
    prelude::{Event, RelayUrl},
    types::url::Url,
};
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned, pki_types::ServerName};
use serde_json::{Value, json};
use tungstenite::{HandshakeError, Message, WebSocket, protocol::WebSocketConfig};

use crate::{Result, backend::ensure};

const TIMEOUT: Duration = Duration::from_secs(5);
const MAX_EVENTS: usize = 128;
const MAX_FRAME: usize = 2 * 1024 * 1024;
type Socket = WebSocket<StreamOwned<ClientConnection, TcpStream>>;

/// One configured, secure endpoint. DNS and all socket operations have
/// deadlines. A failed operation never switches to another relay.
pub(crate) struct RelayRoute {
    endpoint: RelayUrl,
    tls: Arc<ClientConfig>,
    address: Option<SocketAddr>,
    pending_resolution: Option<mpsc::Receiver<std::io::Result<Vec<SocketAddr>>>>,
}

impl RelayRoute {
    pub(crate) fn new(endpoint: &str, local_certificate: Option<Vec<u8>>) -> Result<Self> {
        let endpoint = RelayUrl::parse(endpoint)?;
        ensure(endpoint.scheme().is_secure(), "classic route requires WSS")?;
        let mut roots = RootCertStore::empty();
        if let Some(certificate) = local_certificate {
            ensure(
                cfg!(feature = "loopback-sdk") && endpoint.is_localhost(),
                "custom certificates are restricted to the local fixture",
            )?;
            roots.add(certificate.into())?;
        } else {
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        }
        let tls =
            ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()?
                .with_root_certificates(roots)
                .with_no_client_auth();
        Ok(Self {
            endpoint,
            tls: Arc::new(tls),
            address: None,
            pending_resolution: None,
        })
    }

    fn connect(&mut self) -> Result<Socket> {
        let url: &Url = (&self.endpoint).into();
        let host = url.host_str().ok_or("relay has no hostname")?.to_owned();
        let port = url.port_or_known_default().ok_or("relay has no port")?;
        if self.address.is_none() {
            if self.pending_resolution.is_none() {
                let (ready, result) = mpsc::sync_channel(1);
                let name = host.clone();
                std::thread::Builder::new()
                    .name("iskra-classic-dns".into())
                    .spawn(move || {
                        let lookup = (name.as_str(), port)
                            .to_socket_addrs()
                            .map(|addresses| addresses.collect());
                        let _ = ready.send(lookup);
                    })?;
                self.pending_resolution = Some(result);
            }
            let result = self
                .pending_resolution
                .as_ref()
                .ok_or("missing relay resolver")?
                .recv_timeout(TIMEOUT);
            if matches!(result, Err(mpsc::RecvTimeoutError::Timeout)) {
                return Err("classic relay name lookup timed out".into());
            }
            self.pending_resolution = None;
            let addresses = result??;
            let started = Instant::now();
            for address in addresses {
                let remaining = TIMEOUT.saturating_sub(started.elapsed());
                if remaining.is_zero() {
                    break;
                }
                if let Ok(socket) = TcpStream::connect_timeout(&address, remaining) {
                    self.address = Some(address);
                    return self.handshake(socket, host);
                }
            }
            return Err("classic relay could not be reached".into());
        }
        let address = self.address.ok_or("missing relay address")?;
        match TcpStream::connect_timeout(&address, TIMEOUT) {
            Ok(socket) => self.handshake(socket, host),
            Err(error) => {
                self.address = None;
                Err(error.into())
            }
        }
    }

    fn handshake(&self, socket: TcpStream, host: String) -> Result<Socket> {
        socket.set_read_timeout(Some(TIMEOUT))?;
        socket.set_write_timeout(Some(TIMEOUT))?;
        let name = ServerName::try_from(host.trim_matches(['[', ']']).to_owned())?;
        let connection = ClientConnection::new(self.tls.clone(), name)?;
        let stream = StreamOwned::new(connection, socket);
        let config = WebSocketConfig::default().max_message_size(Some(MAX_FRAME));
        match tungstenite::client::client_with_config(self.endpoint.as_str(), stream, Some(config))
        {
            Ok((socket, _)) => Ok(socket),
            Err(HandshakeError::Failure(error)) => Err(error.into()),
            Err(HandshakeError::Interrupted(_)) => Err("classic WSS handshake interrupted".into()),
        }
    }

    pub(crate) fn publish(&mut self, event: &Event) -> Result<()> {
        event.verify()?;
        let mut socket = self.connect()?;
        write_frame(&mut socket, &json!(["EVENT", event]))?;
        let response = read_frame(&mut socket)?;
        let id = event.id.to_hex();
        ensure(
            response[0] == "OK" && response[1].as_str() == Some(id.as_str()),
            "classic relay acknowledged another event",
        )?;
        if response[2] == true {
            return Ok(());
        }
        if response[3]
            .as_str()
            .is_some_and(|reason| reason.starts_with("duplicate:"))
        {
            let retained = self.query(json!({"ids":[id],"limit":1}))?;
            return ensure(
                retained.iter().any(|existing| existing == event),
                "classic relay duplicate could not be verified",
            );
        }
        Err("classic relay refused publication".into())
    }

    pub(crate) fn query(&mut self, filter: Value) -> Result<Vec<Event>> {
        let mut socket = self.connect()?;
        write_frame(&mut socket, &json!(["REQ", "iskra", filter]))?;
        let started = Instant::now();
        let mut events = Vec::new();
        while started.elapsed() < TIMEOUT {
            let remaining = TIMEOUT
                .saturating_sub(started.elapsed())
                .max(Duration::from_millis(1));
            socket.get_mut().sock.set_read_timeout(Some(remaining))?;
            let response = read_frame(&mut socket)?;
            match (response[0].as_str(), response[1].as_str()) {
                (Some("EOSE"), Some("iskra")) => return Ok(events),
                (Some("EVENT"), Some("iskra")) => {
                    ensure(
                        events.len() < MAX_EVENTS,
                        "classic relay exceeded the query limit",
                    )?;
                    let event: Event = serde_json::from_value(response[2].clone())?;
                    event.verify()?;
                    events.push(event);
                }
                _ => return Err("classic relay returned an unexpected subscription frame".into()),
            }
        }
        Err("classic relay query timed out".into())
    }
}

fn write_frame(socket: &mut Socket, value: &Value) -> Result<()> {
    socket.send(Message::Text(serde_json::to_string(value)?.into()))?;
    Ok(())
}

fn read_frame(socket: &mut Socket) -> Result<Value> {
    let Message::Text(payload) = socket.read()? else {
        return Err("classic relay frame is not text".into());
    };
    Ok(serde_json::from_str(&payload)?)
}
