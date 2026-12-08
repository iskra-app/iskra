use std::{
    collections::HashMap,
    io,
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use nostr::{
    filter::{Filter, MatchEventOptions},
    prelude::{Event, EventId},
};
use rustls::{
    ClientConfig, ClientConnection, RootCertStore, ServerConfig, ServerConnection, StreamOwned,
};
use serde_json::{Value, json};
use tungstenite::{HandshakeError, Message, WebSocket};

use crate::{Result, ensure};

const TIMEOUT: Duration = Duration::from_secs(3);

/// Disposable NIP-01 loopback relay. Each socket is bound to the fixture's
/// private TLS trust root and handles one publish or one finite subscription.
pub struct Relay {
    address: SocketAddr,
    roots: RootCertStore,
    certificate: Vec<u8>,
    observed: Arc<Mutex<Vec<Event>>>,
    wrong_ack: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Relay {
    pub fn spawn() -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()])?;
        let der = cert.cert.der().clone();
        let key = rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der());
        let config = Arc::new(
            ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()?
                .with_no_client_auth()
                .with_single_cert(vec![der.clone()], key.into())?,
        );
        let mut roots = RootCertStore::empty();
        let certificate = der.as_ref().to_vec();
        roots.add(der)?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let observed = Arc::new(Mutex::new(Vec::new()));
        let published = observed.clone();
        let wrong_ack = Arc::new(AtomicBool::new(false));
        let substitute_next_ack = wrong_ack.clone();
        let thread = thread::spawn(move || {
            let mut events = HashMap::new();
            while !stopped.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((socket, _)) => {
                        if let Err(error) = handle(
                            socket,
                            config.clone(),
                            &mut events,
                            &published,
                            &substitute_next_ack,
                        ) {
                            eprintln!("Relay request failed: {error}");
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5))
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self {
            address,
            roots,
            certificate,
            observed,
            wrong_ack,
            stop,
            thread: Some(thread),
        })
    }

    pub fn url(&self) -> String {
        format!("wss://localhost:{}", self.address.port())
    }

    pub fn certificate(&self) -> &[u8] {
        &self.certificate
    }

    pub fn swap_next_ack(&self) {
        self.wrong_ack.store(true, Ordering::Release);
    }

    pub fn publications(&self, kind: u16) -> Result<Vec<Event>> {
        let events = self
            .observed
            .lock()
            .map_err(|_| "relay events are unavailable")?;
        Ok(events
            .iter()
            .filter(|event| event.kind.as_u16() == kind)
            .cloned()
            .collect())
    }

    pub fn publish(&self, event: &Event) -> Result<()> {
        let mut ws = self.connect()?;
        ws.send(Message::Text(
            serde_json::to_string(&json!(["EVENT", event]))?.into(),
        ))?;
        let response = receive(&mut ws)?;
        ensure(
            response == json!(["OK", event.id.to_hex(), true, ""]),
            "wrong relay acknowledgement",
        )
    }

    pub fn fetch(&self, id: EventId) -> Result<Event> {
        let mut ws = self.connect()?;
        ws.send(Message::Text(
            serde_json::to_string(&json!(["REQ", "single", { "ids": [id.to_hex()] }]))?.into(),
        ))?;
        let response = receive(&mut ws)?;
        let (kind, subscription) = (response[0].as_str(), response[1].as_str());
        ensure(
            kind == Some("EVENT") && subscription == Some("single"),
            "relay event did not match subscription",
        )?;
        let event: Event = serde_json::from_value(response[2].clone())?;
        event.verify()?;
        ensure(event.id == id, "unexpected event id")?;
        ensure(
            receive(&mut ws)? == json!(["EOSE", "single"]),
            "wrong relay completion",
        )?;
        Ok(event)
    }

    fn connect(&self) -> Result<WebSocket<StreamOwned<ClientConnection, TcpStream>>> {
        let socket = TcpStream::connect_timeout(&self.address, TIMEOUT)?;
        configure(&socket)?;
        let tls = Arc::new(
            ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()?
                .with_root_certificates(self.roots.clone())
                .with_no_client_auth(),
        );
        let stream = StreamOwned::new(ClientConnection::new(tls, "localhost".try_into()?)?, socket);
        match tungstenite::client(self.url(), stream) {
            Ok((socket, _)) => Ok(socket),
            Err(HandshakeError::Failure(error)) => Err(error.into()),
            Err(HandshakeError::Interrupted(_)) => Err("WSS handshake interrupted".into()),
        }
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn configure(socket: &TcpStream) -> io::Result<()> {
    socket.set_nonblocking(false)?;
    socket.set_read_timeout(Some(TIMEOUT))?;
    socket.set_write_timeout(Some(TIMEOUT))
}

fn handle(
    socket: TcpStream,
    config: Arc<ServerConfig>,
    events: &mut HashMap<EventId, Event>,
    observed: &Mutex<Vec<Event>>,
    wrong_ack: &AtomicBool,
) -> Result<()> {
    configure(&socket)?;
    let stream = StreamOwned::new(ServerConnection::new(config)?, socket);
    let mut ws = match tungstenite::accept(stream) {
        Ok(socket) => socket,
        Err(HandshakeError::Failure(error)) => return Err(error.into()),
        Err(HandshakeError::Interrupted(_)) => return Err("WSS handshake interrupted".into()),
    };
    let request = receive(&mut ws)?;
    match (request[0].as_str(), request[1].as_str()) {
        (Some("EVENT"), _) => {
            let event: Event = serde_json::from_value(request[1].clone())?;
            event.verify()?;
            let id = event.id;
            observed
                .lock()
                .map_err(|_| "relay events are unavailable")?
                .push(event.clone());
            events.insert(id, event);
            let ack = if wrong_ack.swap(false, Ordering::AcqRel) {
                "0".repeat(64)
            } else {
                id.to_hex()
            };
            send(&mut ws, json!(["OK", ack, true, ""]))?;
        }
        (Some("REQ"), Some("single")) => {
            let raw = request[2]["ids"][0]
                .as_str()
                .ok_or("missing test event id")?;
            if let Some(event) = events.get(&EventId::from_hex(raw)?) {
                send(&mut ws, json!(["EVENT", "single", event]))?;
            }
            send(&mut ws, json!(["EOSE", "single"]))?;
        }
        (Some("REQ"), Some("iskra")) => {
            let filter: Filter = serde_json::from_value(request[2].clone())?;
            let mut matching: Vec<_> = events
                .values()
                .filter(|event| filter.match_event(event, MatchEventOptions::default()))
                .collect();
            matching.sort_by_key(|event| std::cmp::Reverse((event.created_at, event.id)));
            for event in matching.into_iter().take(filter.limit.unwrap_or(128)) {
                send(&mut ws, json!(["EVENT", "iskra", event]))?;
            }
            send(&mut ws, json!(["EOSE", "iskra"]))?;
        }
        _ => return Err("unsupported test relay request".into()),
    }
    Ok(())
}

fn send<S: io::Read + io::Write>(ws: &mut WebSocket<S>, message: Value) -> Result<()> {
    ws.send(Message::Text(serde_json::to_string(&message)?.into()))?;
    Ok(())
}

fn receive<S: io::Read + io::Write>(ws: &mut WebSocket<S>) -> Result<Value> {
    let message = ws.read()?;
    let Message::Text(json) = message else {
        return Err("non-text test relay response".into());
    };
    Ok(serde_json::from_str(json.as_str())?)
}
