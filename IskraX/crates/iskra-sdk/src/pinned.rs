//! Selected origin TLS connector for direct and explicitly proxied paths.

use std::{
    io::{Read, Write},
    net::{Ipv6Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use iskra_x_core::accounts::{live_head, names::SignedNameRecord};
use nostr::prelude::{Event, EventBuilder, FinalizeEvent, Keys, Kind, PublicKey, Timestamp};
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned, pki_types::ServerName};
use serde_json::{Value, json};

use crate::{Envelope, RelayFailure, Transport};

#[path = "pinned_live_mail.rs"]
mod live_mail;
#[path = "private_route.rs"]
mod private_route;
#[cfg(test)]
#[path = "private_route_tests.rs"]
mod private_route_tests;
pub use private_route::PrivateProxy;
use private_route::{DeadlineSocket, Dialer, tls_host};

const TIMEOUT: Duration = Duration::from_secs(3);
const MAX_RELAY_FRAME: usize = 512 * 1024;
const MAX_LIVE_HTTP: usize = 40 * 1024;
const MAX_NAMES_HTTP: usize = 2 * 1024 * 1024;

/// A selected route and TLS authority shared by the pinned WSS and HTTPS
/// adapters. Only a selected proxy can resolve a proxied destination.
pub struct PinnedTls {
    route: Dialer,
    authority: ServerName<'static>,
    host: String,
    port: u16,
    endpoint: String,
    config: Arc<ClientConfig>,
}

impl PinnedTls {
    pub fn origin(&self) -> &str {
        &self.endpoint
    }

    pub(crate) fn is_proxied(&self) -> bool {
        matches!(self.route, Dialer::Proxy(_))
    }

    pub fn loopback(
        address: SocketAddr,
        host: &str,
        roots: RootCertStore,
    ) -> Result<Self, RelayFailure> {
        if !address.ip().is_loopback() || address.port() == 0 {
            return Err(RelayFailure::Rejected);
        }
        Self::resolved(address, &format!("wss://{host}:{}/", address.port()), roots)
    }

    /// The caller selects the route and resolves the origin address. TLS and
    /// the websocket Host header remain bound to the exact selected origin.
    pub fn resolved(
        address: SocketAddr,
        endpoint: &str,
        roots: RootCertStore,
    ) -> Result<Self, RelayFailure> {
        Self::for_scheme(Dialer::Direct(address), endpoint, roots, Some("wss"))
    }

    pub(crate) fn bootstrap_relay(
        endpoint: &'static str,
        proxy: Option<PrivateProxy>,
    ) -> Result<Self, RelayFailure> {
        let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let route = proxy.map_or(Dialer::PublicRelay, Dialer::Proxy);
        Self::for_scheme(route, endpoint, roots, Some("wss"))
    }

    pub(crate) fn https(
        address: SocketAddr,
        endpoint: &str,
        roots: RootCertStore,
    ) -> Result<Self, RelayFailure> {
        Self::for_scheme(Dialer::Direct(address), endpoint, roots, Some("https"))
    }

    /// Tunnel WSS or HTTPS to the original endpoint through the chosen proxy.
    /// TLS checks the origin certificate and the original hostname or IP.
    pub fn proxied(
        proxy: PrivateProxy,
        endpoint: &str,
        roots: RootCertStore,
    ) -> Result<Self, RelayFailure> {
        Self::for_scheme(Dialer::Proxy(proxy), endpoint, roots, None)
    }

    fn for_scheme(
        route: Dialer,
        endpoint: &str,
        roots: RootCertStore,
        scheme: Option<&str>,
    ) -> Result<Self, RelayFailure> {
        let uri: tungstenite::http::Uri = endpoint.parse().map_err(|_| RelayFailure::Rejected)?;
        let host = uri.host().ok_or(RelayFailure::Rejected)?;
        let endpoint_authority = uri.authority().ok_or(RelayFailure::Rejected)?.as_str();
        let port = endpoint_port(endpoint_authority, host)?;
        if !matches!(uri.scheme_str(), Some("wss" | "https"))
            || scheme.is_some_and(|required| uri.scheme_str() != Some(required))
            || !route.usable()
            || matches!(route, Dialer::Direct(address) if port != address.port())
            || uri.query().is_some()
            || endpoint.contains('#')
        {
            return Err(RelayFailure::Rejected);
        }
        let valid_host = if tls_host(host) == host {
            host.len() <= 253
                && host
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
        } else {
            tls_host(host).parse::<Ipv6Addr>().is_ok()
        };
        if !valid_host {
            return Err(RelayFailure::Rejected);
        }
        let authority =
            ServerName::try_from(tls_host(host).to_owned()).map_err(|_| RelayFailure::Rejected)?;
        let config =
            ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .map_err(|_| RelayFailure::Rejected)?
                .with_root_certificates(roots)
                .with_no_client_auth();
        Ok(Self {
            route,
            authority,
            host: host.into(),
            port,
            endpoint: endpoint.into(),
            config: Arc::new(config),
        })
    }

    fn connect<'a>(
        &self,
        cancelled: &'a dyn Fn() -> bool,
    ) -> Result<StreamOwned<ClientConnection, DeadlineSocket<'a>>, RelayFailure> {
        let socket = self.route.open(&self.host, self.port, TIMEOUT, cancelled)?;
        let tls = ClientConnection::new(self.config.clone(), self.authority.clone())
            .map_err(|_| RelayFailure::Rejected)?;
        Ok(StreamOwned::new(tls, socket))
    }

    pub fn get_test_blob(&self, cancelled: &dyn Fn() -> bool) -> Result<Vec<u8>, RelayFailure> {
        let mut io = self.connect(cancelled)?;
        let mut response = Vec::new();
        write!(
            io,
            "GET /fixture HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
            self.host
        )
        .and_then(|_| io.take(65_537).read_to_end(&mut response))
        .map_err(|_| connection_failed(cancelled))?;
        let Some(separator) = response.windows(4).position(|bytes| bytes == b"\r\n\r\n") else {
            return Err(RelayFailure::Rejected);
        };
        if response.len() > 65_536 || !response.starts_with(b"HTTP/1.1 200 ") {
            return Err(RelayFailure::Rejected);
        }
        Ok(response.split_off(separator + 4))
    }

    /// Fetch from the caller-selected independent witness over its verified
    /// TLS origin. The returned proof remains untrusted until checked with
    /// the privately pinned key and the locally generated challenge.
    pub fn fetch_live_head(
        &self,
        request: live_head::Request,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<live_head::Proof, RelayFailure> {
        let body = serde_json::to_vec(&request).map_err(|_| RelayFailure::Rejected)?;
        let mut io = self.connect(cancelled)?;
        let authority = format!("{}:{}", self.host, self.port);
        write!(io, "POST /iskra-x/live-head HTTP/1.1\r\nHost: {authority}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len())
            .and_then(|_| io.write_all(&body)).map_err(|_| connection_failed(cancelled))?;
        json_response(io, MAX_LIVE_HTTP, cancelled)
    }

    pub(crate) fn fetch_names_page(
        &self,
        since: u64,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<SignedNameRecord>, RelayFailure> {
        let mut io = self.connect(cancelled)?;
        let authority = format!("{}:{}", self.host, self.port);
        write!(io, "GET /iskra-x/names?after={since} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n")
            .map_err(|_| connection_failed(cancelled))?;
        json_response(io, MAX_NAMES_HTTP, cancelled)
    }

    fn websocket<'a>(
        &self,
        cancelled: &'a dyn Fn() -> bool,
    ) -> Result<
        tungstenite::WebSocket<StreamOwned<ClientConnection, DeadlineSocket<'a>>>,
        RelayFailure,
    > {
        let config = tungstenite::protocol::WebSocketConfig::default()
            .max_message_size(Some(MAX_RELAY_FRAME))
            .max_frame_size(Some(MAX_RELAY_FRAME));
        tungstenite::client::client_with_config(
            self.endpoint.as_str(),
            self.connect(cancelled)?,
            Some(config),
        )
        .map(|(socket, _)| socket)
        .map_err(|_| connection_failed(cancelled))
    }
}

pub(crate) fn endpoint_port(authority: &str, host: &str) -> Result<u16, RelayFailure> {
    let suffix = authority.strip_prefix(host).ok_or(RelayFailure::Rejected)?;
    if suffix.is_empty() {
        return Ok(443);
    }
    let port = suffix.strip_prefix(':').ok_or(RelayFailure::Rejected)?;
    if !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(RelayFailure::Rejected);
    }
    match port.parse() {
        Ok(port) if port != 0 => Ok(port),
        _ => Err(RelayFailure::Rejected),
    }
}

fn json_response<T: serde::de::DeserializeOwned>(
    io: impl Read,
    limit: usize,
    cancelled: &dyn Fn() -> bool,
) -> Result<T, RelayFailure> {
    let mut response = Vec::new();
    io.take(limit as u64 + 1)
        .read_to_end(&mut response)
        .map_err(|_| connection_failed(cancelled))?;
    let end = response
        .windows(4)
        .position(|bytes| bytes == b"\r\n\r\n")
        .ok_or(RelayFailure::Rejected)?;
    if response.len() > limit || end > 4096 || !response.starts_with(b"HTTP/1.1 200 ") {
        return Err(RelayFailure::Rejected);
    }
    let header = std::str::from_utf8(&response[..end]).map_err(|_| RelayFailure::Rejected)?;
    let mut lengths = header.lines().filter_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("content-length")
            .then(|| value.trim().parse::<usize>().ok())
    });
    let body = &response[end + 4..];
    if lengths.next().flatten() != Some(body.len()) || lengths.next().is_some() {
        return Err(RelayFailure::Rejected);
    }
    serde_json::from_slice(body).map_err(|_| RelayFailure::Rejected)
}

impl PinnedTls {
    pub fn publish_event(
        &self,
        event: &Event,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), RelayFailure> {
        use tungstenite::Message;

        let id = event.id.to_hex();
        let message = json!(["EVENT", event]).to_string();
        if message.len() > MAX_RELAY_FRAME || event.verify().is_err() {
            return Err(RelayFailure::Rejected);
        }
        let mut socket = self.websocket(cancelled)?;
        socket
            .send(Message::Text(message.into()))
            .map_err(|_| connection_failed(cancelled))?;
        for _ in 0..8 {
            if cancelled() {
                return Err(RelayFailure::Cancelled);
            }
            let message = socket.read().map_err(|_| connection_failed(cancelled))?;
            let Message::Text(text) = message else {
                continue;
            };
            let response: Vec<Value> =
                serde_json::from_str(&text).map_err(|_| RelayFailure::Rejected)?;
            if response.first().and_then(Value::as_str) == Some("OK")
                && response.get(1).and_then(Value::as_str) == Some(&id)
            {
                return if response.get(2).and_then(Value::as_bool) == Some(true) {
                    Ok(())
                } else {
                    Err(RelayFailure::Rejected)
                };
            }
        }
        Err(RelayFailure::Rejected)
    }

    /// One bounded NIP-01 snapshot for an opaque mailbox. EOSE is a relay
    /// marker, not evidence that the remote history is authoritative.
    pub fn mailbox_history(
        &self,
        mailbox: PublicKey,
        kind: Kind,
        since: Timestamp,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Event>, RelayFailure> {
        self.tagged_history("p", &mailbox.to_hex(), kind, since, cancelled)
    }

    pub fn group_history(
        &self,
        mailbox: &[u8; 32],
        kind: Kind,
        since: Timestamp,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Event>, RelayFailure> {
        self.tagged_history("g", &hex::encode(mailbox), kind, since, cancelled)
    }

    fn tagged_history(
        &self,
        tag: &str,
        value: &str,
        kind: Kind,
        since: Timestamp,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Event>, RelayFailure> {
        let filter = json!({"kinds":[kind.as_u16()], (format!("#{tag}")):[value], "since":since.as_secs(), "limit":64});
        self.history(filter, cancelled, |event| {
            event.kind == kind
                && event.created_at >= since
                && event.tags.iter().any(|entry| matches!(entry.as_slice(), [name, content, ..] if name == tag && content == value))
        })
    }

    pub(crate) fn history(
        &self,
        filter: Value,
        cancelled: &dyn Fn() -> bool,
        matches: impl Fn(&Event) -> bool,
    ) -> Result<Vec<Event>, RelayFailure> {
        use tungstenite::Message;

        let id = hex::encode(
            iskra_x_core::accounts::random::<16>().map_err(|_| RelayFailure::Unavailable)?,
        );
        let mut socket = self.websocket(cancelled)?;
        socket
            .send(Message::Text(json!(["REQ", id, filter]).to_string().into()))
            .map_err(|_| connection_failed(cancelled))?;
        let mut events = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..96 {
            if cancelled() {
                return Err(RelayFailure::Cancelled);
            }
            let Message::Text(frame) = socket.read().map_err(|_| connection_failed(cancelled))?
            else {
                continue;
            };
            let response: Vec<Value> =
                serde_json::from_str(&frame).map_err(|_| RelayFailure::Rejected)?;
            if response.get(1).and_then(Value::as_str) != Some(&id) {
                continue;
            }
            match response.first().and_then(Value::as_str) {
                Some("EOSE") => {
                    let _ = socket.send(Message::Text(json!(["CLOSE", id]).to_string().into()));
                    return Ok(events);
                }
                Some("CLOSED") => return Err(RelayFailure::Rejected),
                Some("EVENT") if response.len() == 3 => {
                    let event: Event = serde_json::from_value(
                        response.into_iter().last().expect("three response fields"),
                    )
                    .map_err(|_| RelayFailure::Rejected)?;
                    if matches(&event) && event.verify().is_ok() && seen.insert(event.id) {
                        if events.len() == 64 {
                            return Err(RelayFailure::Rejected);
                        }
                        events.push(event);
                    }
                }
                _ => {}
            }
        }
        Err(RelayFailure::Rejected)
    }
}

/// Publishes signed synthetic events to a fixture relay and requires an OK for the exact event ID.
/// The event kind and content are local to the test and are unsuitable for public relay publication.
pub struct WebSocketFixtureRelay {
    endpoint: PinnedTls,
    keys: Keys,
}
impl WebSocketFixtureRelay {
    pub fn new(endpoint: PinnedTls) -> Self {
        Self {
            endpoint,
            keys: Keys::generate(),
        }
    }
}

impl Transport for WebSocketFixtureRelay {
    fn publish(
        &mut self,
        envelope: &Envelope,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), RelayFailure> {
        let payload = serde_json::to_string(envelope).map_err(|_| RelayFailure::Rejected)?;
        // The relay is local and has no retention window. A fixed synthetic timestamp keeps the
        // NIP-01 event ID stable across repeats with the same fixture signer.
        let event = EventBuilder::new(Kind::Custom(26_000), payload)
            .custom_created_at(Timestamp::from(1u64))
            .finalize(&self.keys)
            .map_err(|_| RelayFailure::Rejected)?;
        self.endpoint.publish_event(&event, cancelled)
    }
}

fn connection_failed(cancelled: &dyn Fn() -> bool) -> RelayFailure {
    if cancelled() {
        RelayFailure::Cancelled
    } else {
        RelayFailure::Unavailable
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::{ServerConfig, ServerConnection, pki_types::PrivatePkcs8KeyDer};
    use std::{
        io::{self, BufRead},
        net::TcpListener,
    };

    fn fixture() -> (Arc<ServerConfig>, RootCertStore) {
        let certificate =
            rcgen::generate_simple_self_signed(vec!["fixture.invalid".into()]).unwrap();
        let cert = certificate.cert.der().clone();
        let key = PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der());
        let server =
            ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![cert.clone()], key.into())
                .unwrap();
        let mut roots = RootCertStore::empty();
        roots.add(cert).unwrap();
        (Arc::new(server), roots)
    }

    #[test]
    fn names_cache_uses_explicit_https_mirrors_and_persists_verified_fork() {
        use crate::names_store::{NamesError, NamesMirror, NamesStore};
        use iskra_x_core::accounts::{
            AccountError, HybridSecret,
            names::{Lookup, NameChange, NamesRegistry, registrar_fingerprint},
        };
        use std::io::BufReader;

        let signer = HybridSecret::generate().unwrap();
        let public = signer.public_key().clone();
        let pin = registrar_fingerprint(&public).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let writer_path = directory.path().join("registrar.sqlite3");
        let key = [85; 32];
        let mut writer = NamesStore::open(&writer_path, &key, public.clone(), pin, 10).unwrap();
        let empty = writer.checkpoint().unwrap();
        let registered = writer
            .issue(
                &signer,
                empty,
                NameChange::Claim {
                    account: [1; 32],
                    npub: Keys::generate().public_key().to_bytes(),
                    name: "aurora".into(),
                },
                10,
            )
            .unwrap();
        let mut another_writer = NamesRegistry::from_pin(public.clone(), pin).unwrap();
        another_writer
            .install(&writer.records_after(0).unwrap(), 10)
            .unwrap();
        assert!(matches!(
            writer.issue(&signer, empty, NameChange::Renew, 11),
            Err(NamesError::Account(AccountError::Checkpoint))
        ));
        assert!(matches!(
            writer.issue(
                &HybridSecret::generate().unwrap(),
                registered,
                NameChange::Renew,
                11
            ),
            Err(NamesError::Account(AccountError::Authentication))
        ));
        let expected = writer
            .issue(&signer, registered, NameChange::Renew, 11)
            .unwrap();
        drop(writer);
        let writer = NamesStore::open(&writer_path, &key, public.clone(), pin, 11).unwrap();
        assert_eq!(writer.checkpoint().unwrap(), expected);
        let nip05 = writer.nip05("aurora", 11).unwrap();
        assert_eq!(nip05.names.get("aurora").unwrap().len(), 64);
        assert!(writer.nip05("aurora", 4000).unwrap().names.is_empty());
        assert_eq!(writer.records_after(registered.revision).unwrap().len(), 1);
        let conflict = another_writer
            .issue(
                &signer,
                NameChange::Release {
                    account: [1; 32],
                    name: "aurora".into(),
                },
                11,
            )
            .unwrap();
        let (config, roots) = fixture();
        let listener = |after, status: &str, body: Vec<u8>| {
            let server = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = server.local_addr().unwrap();
            let mirror = NamesMirror::new(
                addr,
                &format!("https://fixture.invalid:{}", addr.port()),
                roots.clone(),
            )
            .unwrap();
            let config = config.clone();
            let status = status.to_owned();
            let run = std::thread::spawn(move || {
                let (socket, _) = server.accept().unwrap();
                socket.set_read_timeout(Some(TIMEOUT)).unwrap();
                let io = StreamOwned::new(ServerConnection::new(config).unwrap(), socket);
                let mut reader = BufReader::new(io);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(
                    line,
                    format!("GET /iskra-x/names?after={after} HTTP/1.1\r\n")
                );
                while !line.is_empty() && line != "\r\n" {
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                }
                let mut io = reader.into_inner();
                write!(io, "HTTP/1.1 {status}\r\nLocation: https://untrusted.invalid/\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
                io.write_all(&body).unwrap();
                io.conn.send_close_notify();
                io.flush().unwrap();
            });
            (mirror, run)
        };
        let path = directory.path().join("names.sqlite3");
        let mut cache = NamesStore::open(&path, &key, public.clone(), pin, 10).unwrap();
        let (redirect, redirected) = listener(0, "307 Temporary Redirect", Vec::new());
        let (good, served) = listener(
            0,
            "200 OK",
            serde_json::to_vec(&writer.records_after(0).unwrap()).unwrap(),
        );
        let head = cache.refresh(&[redirect, good], 11, &|| false).unwrap();
        assert_eq!(head, expected);
        assert_eq!(cache.nip05("aurora", 11).unwrap(), nip05);
        redirected.join().unwrap();
        served.join().unwrap();
        drop(cache);

        let mut reopened = NamesStore::open(&path, &key, public.clone(), pin, 4000).unwrap();
        assert_eq!(reopened.checkpoint().unwrap(), head);
        assert!(matches!(
            reopened.resolve("aurora", 4000),
            Ok(Lookup::Cached(Some(_)))
        ));
        let (fork, served) = listener(2, "200 OK", serde_json::to_vec(&[conflict]).unwrap());
        assert!(matches!(
            reopened.refresh(&[fork], 4001, &|| false),
            Err(NamesError::Account(AccountError::Conflict))
        ));
        served.join().unwrap();
        drop(reopened);
        let frozen = NamesStore::open(&path, &key, public, pin, 4002).unwrap();
        assert!(matches!(
            frozen.resolve("aurora", 4002),
            Err(NamesError::Account(AccountError::Conflict))
        ));
    }

    #[test]
    fn signed_event_goes_through_tls_and_requires_its_own_ack() {
        let (config, roots) = fixture();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(TIMEOUT)).unwrap();
            let io = StreamOwned::new(ServerConnection::new(config).unwrap(), socket);
            let mut socket = tungstenite::accept(io).unwrap();
            let message = socket.read().unwrap().into_text().unwrap();
            let packet: Vec<Value> = serde_json::from_str(&message).unwrap();
            let event: Event = serde_json::from_value(packet[1].clone()).unwrap();
            event.verify().unwrap();
            assert_eq!(packet[0], "EVENT");
            let result: Envelope = serde_json::from_str(&event.content).unwrap();
            assert_eq!(result.operation, "operation-1");
            socket
                .send(tungstenite::Message::Text(
                    json!(["OK", "unrelated", true, ""]).to_string().into(),
                ))
                .unwrap();
            socket
                .send(tungstenite::Message::Text(
                    json!(["OK", event.id, true, ""]).to_string().into(),
                ))
                .unwrap();
        });
        let target = PinnedTls::loopback(addr, "fixture.invalid", roots).unwrap();
        let mut client = WebSocketFixtureRelay::new(target);
        let envelope = Envelope {
            room: "room".into(),
            operation: "operation-1".into(),
            ciphertext: vec![1, 2, 3],
        };
        client.publish(&envelope, &|| false).unwrap();
        server.join().unwrap();
    }

    #[test]
    fn signed_mls_welcome_retries_through_tls_and_requires_a_fresh_root_ledger() {
        use crate::{
            Store, SystemClock,
            native_delivery::{
                PROVISIONAL_DELIVERY_KIND, PROVISIONAL_GROUP_APPLICATION_KIND, open_from_relay,
                seal_group_application,
            },
            witness_store::WitnessStore,
        };
        use iskra_x_core::accounts::{
            HybridSecret,
            delivery::{DeliverySecret, Purpose},
            native_leaf::{BasicIdentity, LeafAttestation},
            pairing::PreparedLeaf,
            registry::{Device, DeviceRole, Ledger},
        };
        use iskra_x_core::messages::{MessageAction, MessageOperation};
        use iskra_x_core::native_mls::group::{
            GroupAction, Invitation, NativeGroup, TrustedLeaf, WelcomeEnvelope,
        };
        use nostr::prelude::Tag;

        let mailbox = Keys::generate().public_key();
        let recipient_device = HybridSecret::generate().unwrap();
        let ledger = Ledger::new(
            &HybridSecret::generate().unwrap(),
            Keys::generate().public_key().to_bytes(),
            Device {
                label: "verified recipient".into(),
                key: recipient_device.public_key().clone(),
                role: DeviceRole::Manager,
            },
        )
        .unwrap();
        let checkpoint = ledger.state().unwrap().checkpoint;
        let recipient_prepared = PreparedLeaf::generate(&recipient_device).unwrap();
        let package = recipient_prepared.key_package().unwrap();
        let leaf = LeafAttestation::issue(
            checkpoint,
            &recipient_device,
            BasicIdentity::Device,
            &package,
            &ledger,
        )
        .unwrap()
        .verify(checkpoint, &package, &ledger)
        .unwrap();
        let secret = DeliverySecret::generate().unwrap();
        let advert = secret
            .advertise(
                &leaf,
                &package,
                &recipient_device,
                mailbox.to_bytes(),
                100,
                120,
            )
            .unwrap();
        let verified = advert.verify(&leaf, &package, &ledger, 101).unwrap();
        let recipient = TrustedLeaf {
            leaf: &leaf,
            checkpoint,
            ledger: &ledger,
        };
        let owner_device = HybridSecret::generate().unwrap();
        let owner_ledger = Ledger::new(
            &HybridSecret::generate().unwrap(),
            Keys::generate().public_key().to_bytes(),
            Device {
                label: "verified owner".into(),
                key: owner_device.public_key().clone(),
                role: DeviceRole::Manager,
            },
        )
        .unwrap();
        let owner_floor = owner_ledger.state().unwrap().checkpoint;
        let owner_prepared = PreparedLeaf::generate(&owner_device).unwrap();
        let owner_package = owner_prepared.key_package().unwrap();
        let owner_attestation = LeafAttestation::issue(
            owner_floor,
            &owner_device,
            BasicIdentity::Device,
            &owner_package,
            &owner_ledger,
        )
        .unwrap();
        let owner_leaf = owner_attestation
            .verify(owner_floor, &owner_package, &owner_ledger)
            .unwrap();
        let owner = TrustedLeaf {
            leaf: &owner_leaf,
            checkpoint: owner_floor,
            ledger: &owner_ledger,
        };
        let directory = tempfile::tempdir().unwrap();
        let sender_path = directory.path().join("group-sender.sqlite3");
        let mut sender = Store::open(&sender_path, &[9; 32], SystemClock).unwrap();
        let anchor = sender
            .native_groups()
            .install(&NativeGroup::create(owner_prepared, owner).unwrap())
            .unwrap();
        let action = GroupAction::Add {
            leaf: recipient,
            package: &package,
        };
        let transition = sender
            .native_groups()
            .stage(anchor.room, owner, &owner_device, action)
            .unwrap();
        let welcome = serde_json::to_vec(&transition.welcome_envelope().unwrap()).unwrap();
        let operation = transition.id();
        let event = sender
            .queue_native_mail(operation, &verified, Purpose::Welcome, &welcome, 105)
            .unwrap();
        assert!(!event.content.contains(&hex::encode(owner_floor.account)));
        let expected = event.id;

        let (config, roots) = fixture();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let accept = || {
                let (socket, _) = listener.accept().unwrap();
                socket.set_read_timeout(Some(TIMEOUT)).unwrap();
                tungstenite::accept(StreamOwned::new(
                    ServerConnection::new(config.clone()).unwrap(),
                    socket,
                ))
                .unwrap()
            };
            let mut socket = accept();
            let packet: Vec<Value> =
                serde_json::from_str(&socket.read().unwrap().into_text().unwrap()).unwrap();
            let published: Event = serde_json::from_value(packet[1].clone()).unwrap();
            assert_eq!(packet[0], "EVENT");
            assert_eq!(published.id, expected);
            published.verify().unwrap();
            socket
                .send(tungstenite::Message::Text(
                    json!(["OK", "wrong event", true, ""]).to_string().into(),
                ))
                .unwrap();
            drop(socket);

            let mut socket = accept();
            let retried: Vec<Value> =
                serde_json::from_str(&socket.read().unwrap().into_text().unwrap()).unwrap();
            assert_eq!(retried, packet);
            socket
                .send(tungstenite::Message::Text(
                    json!(["OK", expected, true, ""]).to_string().into(),
                ))
                .unwrap();
            drop(socket);

            let mut socket = accept();
            let request: Vec<Value> =
                serde_json::from_str(&socket.read().unwrap().into_text().unwrap()).unwrap();
            assert_eq!(request[0], "REQ");
            assert_eq!(request[2]["#p"], json!([mailbox.to_hex()]));
            assert_eq!(request[2]["since"], 100);
            let wrong_box = EventBuilder::new(PROVISIONAL_DELIVERY_KIND, &published.content)
                .tag(Tag::public_key(Keys::generate().public_key()))
                .custom_created_at(Timestamp::from(105u64))
                .finalize(&Keys::generate())
                .unwrap();
            for response in [
                json!(["EOSE", "wrong subscription"]),
                json!(["EVENT", request[1], wrong_box]),
                json!(["EVENT", request[1], published]),
                json!(["EVENT", request[1], published]),
                json!(["EOSE", request[1]]),
            ] {
                socket
                    .send(tungstenite::Message::Text(response.to_string().into()))
                    .unwrap();
            }
            drop(socket);

            let mut socket = accept();
            let packet: Vec<Value> =
                serde_json::from_str(&socket.read().unwrap().into_text().unwrap()).unwrap();
            let application: Event = serde_json::from_value(packet[1].clone()).unwrap();
            assert_eq!(application.kind, PROVISIONAL_GROUP_APPLICATION_KIND);
            assert_eq!(application.tags.len(), 1);
            let label = &application.tags.iter().next().unwrap().as_slice()[1];
            assert!(
                !application
                    .content
                    .contains("authenticated native application bytes")
            );
            socket
                .send(tungstenite::Message::Text(
                    json!(["OK", application.id, true, ""]).to_string().into(),
                ))
                .unwrap();
            drop(socket);

            let mut socket = accept();
            let request: Vec<Value> =
                serde_json::from_str(&socket.read().unwrap().into_text().unwrap()).unwrap();
            assert_eq!(request[2]["#g"], json!([label]));
            for response in [
                json!(["EVENT", request[1], application]),
                json!(["EOSE", request[1]]),
            ] {
                socket
                    .send(tungstenite::Message::Text(response.to_string().into()))
                    .unwrap();
            }
        });
        let endpoint = PinnedTls::loopback(addr, "fixture.invalid", roots).unwrap();
        assert!(
            !sender
                .publish_native_mail(operation, &verified, &endpoint, 105, &|| false)
                .unwrap()
        );
        drop(sender);
        let mut sender = Store::open(&sender_path, &[9; 32], SystemClock).unwrap();
        assert_eq!(
            sender
                .queue_native_mail(operation, &verified, Purpose::Welcome, &welcome, 106)
                .unwrap()
                .id,
            expected
        );
        assert!(
            sender
                .publish_native_mail(operation, &verified, &endpoint, 106, &|| false)
                .unwrap()
        );
        assert_eq!(sender.native_groups().status(anchor.room).unwrap().1, 0);
        let received = endpoint
            .mailbox_history(
                mailbox,
                PROVISIONAL_DELIVERY_KIND,
                Timestamp::from(100u64),
                &|| false,
            )
            .unwrap();
        assert_eq!(received.len(), 1);
        let (purpose, plaintext) = open_from_relay(&secret, &verified, &received[0], 106).unwrap();
        assert_eq!(purpose, Purpose::Welcome);
        let welcome: WelcomeEnvelope = serde_json::from_slice(&plaintext).unwrap();
        let mut witness = WitnessStore::open(
            &directory.path().join("independent-witness.sqlite3"),
            &[10; 32],
        )
        .unwrap();
        let pin = witness.provision_live(owner_floor.account).unwrap();
        witness.advance_live(&owner_ledger).unwrap();
        let recipient_path = directory.path().join("group-recipient.sqlite3");
        let mut recipient_store = Store::open(&recipient_path, &[11; 32], SystemClock).unwrap();
        recipient_store
            .pin_native_contact(owner_floor.account, &owner_ledger, &pin)
            .unwrap();
        let challenge = recipient_store
            .start_native_contact(owner_floor.account, 107)
            .unwrap();
        let (witness_tls, witness_roots) = fixture();
        let witness_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let witness_address = witness_listener.local_addr().unwrap();
        let witness_server = std::thread::spawn(move || {
            let (socket, _) = witness_listener.accept().unwrap();
            socket.set_read_timeout(Some(TIMEOUT)).unwrap();
            let mut tls = StreamOwned::new(ServerConnection::new(witness_tls).unwrap(), socket);
            witness.serve_live_http(&mut tls).unwrap();
            tls.conn.send_close_notify();
            tls.flush().unwrap();
        });
        let witness_endpoint =
            PinnedTls::loopback(witness_address, "fixture.invalid", witness_roots).unwrap();
        let proof = witness_endpoint
            .fetch_live_head(challenge.request(), &|| false)
            .unwrap();
        witness_server.join().unwrap();
        let checked_contact = recipient_store
            .finish_native_contact(
                challenge,
                &owner_ledger,
                &owner_package,
                &owner_attestation,
                &proof,
                108,
            )
            .unwrap();
        let owner = recipient_store
            .authorize_native_contact(&checked_contact, 108)
            .unwrap();
        let remote = NativeGroup::join(
            recipient_prepared,
            recipient,
            Invitation {
                welcome: &welcome,
                roster: &[owner, recipient],
            },
        )
        .unwrap();
        assert_eq!(
            recipient_store.native_groups().install(&remote).unwrap(),
            anchor
        );
        drop(recipient_store);
        let mut recipient_store = Store::open(&recipient_path, &[11; 32], SystemClock).unwrap();
        let owner = recipient_store
            .authorize_native_contact(&checked_contact, 109)
            .unwrap();
        sender
            .native_groups()
            .confirm_local(anchor.room, operation, owner, action)
            .unwrap();
        let (mailbox, key) = sender
            .native_groups()
            .application_route(anchor.room, owner)
            .unwrap();
        let (remote_mailbox, _) = recipient_store
            .native_groups()
            .application_route(anchor.room, recipient)
            .unwrap();
        assert_eq!(remote_mailbox, mailbox);
        let operation = MessageOperation::new(
            [17; 32],
            1,
            MessageAction::Text {
                text: "authenticated native application bytes".into(),
                reply_to: None,
            },
        )
        .unwrap();
        sender
            .native_groups()
            .stage_application(anchor.room, owner, &operation, |envelope| {
                seal_group_application(&mailbox, &key, envelope, 110)
            })
            .unwrap();
        assert_eq!(
            sender
                .flush_native_group(anchor.room, owner, &endpoint, &|| false)
                .unwrap(),
            1
        );
        let events = endpoint
            .group_history(
                &mailbox,
                PROVISIONAL_GROUP_APPLICATION_KIND,
                Timestamp::from(110u64),
                &|| false,
            )
            .unwrap();
        assert_eq!(events.len(), 1);
        assert!(
            recipient_store
                .ingest_native_group_event(
                    anchor.room,
                    recipient,
                    &checked_contact,
                    &events[0],
                    111
                )
                .unwrap()
        );
        assert!(
            !recipient_store
                .ingest_native_group_event(
                    anchor.room,
                    recipient,
                    &checked_contact,
                    &events[0],
                    112
                )
                .unwrap()
        );
        let projection = recipient_store
            .native_groups()
            .projection(anchor.room)
            .unwrap();
        assert_eq!(
            projection.messages()[0].text,
            Some("authenticated native application bytes")
        );
        server.join().unwrap();
    }

    #[test]
    fn native_outbox_retries_the_same_mls_envelope_over_tls_after_disconnect() {
        use crate::{Store, SystemClock, native_fixture::install_pair};
        use iskra_x_core::messages::{MessageAction, MessageOperation};

        let directory = tempfile::tempdir().unwrap();
        let sender_path = directory.path().join("sender.sqlite3");
        let mut sender = Store::open(&sender_path, &[1; 32], SystemClock).unwrap();
        let mut recipient = Store::open(
            &directory.path().join("recipient.sqlite3"),
            &[2; 32],
            SystemClock,
        )
        .unwrap();
        let room = install_pair(&mut sender, &mut recipient).unwrap();
        let body = "A synthetic message inside the native MLS envelope";
        let operation = MessageOperation::new(
            [3; 32],
            1,
            MessageAction::Text {
                text: body.into(),
                reply_to: None,
            },
        )
        .unwrap();
        let message = sender.stage_native(room, &operation).unwrap();

        let (config, roots) = fixture();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut first_attempt = None;
            for attempt in 0..2 {
                let (socket, _) = listener.accept().unwrap();
                socket.set_read_timeout(Some(TIMEOUT)).unwrap();
                let io = StreamOwned::new(ServerConnection::new(config.clone()).unwrap(), socket);
                let mut socket = tungstenite::accept(io).unwrap();
                let frame = socket.read().unwrap().into_text().unwrap();
                assert!(!frame.contains(body));
                let packet: (String, Event) = serde_json::from_str(&frame).unwrap();
                assert_eq!(packet.0, "EVENT");
                packet.1.verify().unwrap();
                let bytes = serde_json::to_vec(&packet.1).unwrap();
                let duplicate = recipient.receive_native(room, &bytes).unwrap();
                if attempt == 0 {
                    assert!(duplicate);
                    first_attempt = Some(frame);
                    socket
                        .send(tungstenite::Message::Text(
                            json!(["OK", hex::encode(message.0), true, ""])
                                .to_string()
                                .into(),
                        ))
                        .unwrap();
                } else {
                    assert!(!duplicate);
                    assert_eq!(first_attempt.take(), Some(frame));
                    socket
                        .send(tungstenite::Message::Text(
                            json!(["OK", packet.1.id, true, ""]).to_string().into(),
                        ))
                        .unwrap();
                }
            }
            let timeline = recipient.native_timeline(room).unwrap();
            assert_eq!(timeline.len(), 1);
            assert_eq!(timeline[0].text.as_deref(), Some(body));
        });

        let endpoint = PinnedTls::loopback(addr, "fixture.invalid", roots).unwrap();
        let first = sender.pending_native(room).unwrap().pop().unwrap();
        let event: Event = serde_json::from_slice(first.bytes()).unwrap();
        assert_eq!(first.relay_id().0, event.id.to_bytes());
        assert_ne!(first.relay_id().0, message.0);
        assert_eq!(
            endpoint.publish_event(&event, &|| false),
            Err(RelayFailure::Unavailable)
        );
        assert_eq!(
            sender.native_timeline(room).unwrap()[0].status,
            Some("queued")
        );
        drop(sender);

        let mut sender = Store::open(&sender_path, &[1; 32], SystemClock).unwrap();
        let retained = sender.pending_native(room).unwrap().pop().unwrap();
        assert_eq!(retained.bytes(), first.bytes());
        endpoint
            .publish_event(&serde_json::from_slice(retained.bytes()).unwrap(), &|| {
                false
            })
            .unwrap();
        assert!(
            sender
                .acknowledge_native(room, retained.relay_id())
                .unwrap()
        );
        assert!(sender.pending_native(room).unwrap().is_empty());
        assert_eq!(
            sender.native_timeline(room).unwrap()[0].status,
            Some("sent")
        );
        server.join().unwrap();
    }

    #[test]
    fn test_blob_uses_the_same_pinned_host_and_rejects_an_invalid_certificate_name() {
        let (config, roots) = fixture();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(TIMEOUT)).unwrap();
            let mut tls = StreamOwned::new(ServerConnection::new(config.clone()).unwrap(), socket);
            let mut reader = io::BufReader::new(&mut tls);
            let mut request = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                assert!(!line.is_empty());
                request.push_str(&line);
            }
            assert!(request.contains("Host: fixture.invalid\r\n"));
            tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nblob")
                .unwrap();
            tls.conn.send_close_notify();
            tls.flush().unwrap();
            let (socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(TIMEOUT)).unwrap();
            let mut tls = StreamOwned::new(ServerConnection::new(config).unwrap(), socket);
            assert!(tls.read(&mut [0u8; 1]).is_err());
        });
        let allowed = PinnedTls::loopback(addr, "fixture.invalid", roots.clone()).unwrap();
        assert_eq!(allowed.get_test_blob(&|| false).unwrap(), b"blob");
        let wrong = PinnedTls::loopback(addr, "other.invalid", roots).unwrap();
        assert_eq!(
            wrong.get_test_blob(&|| false),
            Err(RelayFailure::Unavailable)
        );
        server.join().unwrap();
    }
}
