//! Durable, pinned mirror reader for public Iskra Names records.

use std::{
    collections::BTreeMap,
    io::{self, BufRead, BufReader, Read, Write},
    net::SocketAddr,
    path::Path,
};

use iskra_x_core::accounts::{
    AccountError, Digest, HybridPublic, HybridSecret,
    names::{
        Lookup, MAX_PAGE_RECORDS, NameChange, NamesCheckpoint, NamesRegistry, SignedNameRecord,
    },
};
use rusqlite::{Connection, TransactionBehavior, params};
use rustls::RootCertStore;
use serde::Serialize;

use crate::{PinnedTls, PrivateProxy, RelayFailure, SdkError, storage::apply_key};

const APPLICATION_ID: u32 = u32::from_be_bytes(*b"IXNM");
const MAX_RECORD_BYTES: usize = 32 * 1024;
const MAX_MIRRORS: usize = 4;
const MAX_HTTP_HEADER: u64 = 4096;

type Result<T> = std::result::Result<T, NamesError>;

#[derive(Debug, thiserror::Error)]
pub enum NamesError {
    #[error(transparent)]
    Account(#[from] AccountError),
    #[error(transparent)]
    Storage(#[from] SdkError),
    #[error("the selected Names mirrors could not provide an authenticated page")]
    Mirror,
}

impl From<rusqlite::Error> for NamesError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error.into())
    }
}

pub struct NamesMirror(PinnedTls);

impl NamesMirror {
    /// Origin, resolved address and certificate trust are explicit. The
    /// mirror cannot pick another destination through an HTTP redirect.
    pub fn new(
        address: SocketAddr,
        origin: &str,
        roots: RootCertStore,
    ) -> std::result::Result<Self, RelayFailure> {
        Ok(Self(PinnedTls::https(address, origin, roots)?))
    }

    /// Fetch HTTPS through an explicitly selected proxy with origin TLS.
    pub fn proxied(
        proxy: PrivateProxy,
        origin: &str,
        roots: RootCertStore,
    ) -> std::result::Result<Self, RelayFailure> {
        if !origin.starts_with("https://") {
            return Err(RelayFailure::Rejected);
        }
        Ok(Self(PinnedTls::proxied(proxy, origin, roots)?))
    }
}

pub struct NamesStore {
    db: Connection,
    registry: NamesRegistry,
    forked: bool,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct Nip05Names {
    pub names: BTreeMap<String, String>,
}

impl NamesStore {
    pub fn open(
        path: &Path,
        key: &Digest,
        registrar: HybridPublic,
        pin: Digest,
        now: u64,
    ) -> Result<Self> {
        let mut registry = NamesRegistry::from_pin(registrar, pin)?;
        let mut db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_millis(150))?;
        apply_key(&db, key)?;
        db.execute_batch("PRAGMA locking_mode=EXCLUSIVE; PRAGMA synchronous=FULL;")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id = tx.pragma_query_value(None, "application_id", |row| row.get::<_, u32>(0))?;
        let version = tx.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))?;
        match (id, version) {
            (0, 0) => {
                tx.execute_batch(
                    "CREATE TABLE registrar (
                         slot INTEGER PRIMARY KEY CHECK(slot=1), pin BLOB NOT NULL CHECK(length(pin)=32),
                         fork INTEGER NOT NULL CHECK(fork IN (0,1))
                     ) STRICT;
                     CREATE TABLE records (revision INTEGER PRIMARY KEY CHECK(revision>0), record BLOB NOT NULL) STRICT;",
                )?;
                tx.execute("INSERT INTO registrar VALUES(1,?1,0)", [&pin[..]])?;
                tx.pragma_update(None, "application_id", APPLICATION_ID)?;
                tx.pragma_update(None, "user_version", 1)?;
            }
            (APPLICATION_ID, 1) => {}
            _ => return Err(SdkError::StorageVersion.into()),
        }
        let (stored_pin, forked) =
            tx.query_row("SELECT pin,fork FROM registrar WHERE slot=1", [], |row| {
                Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, bool>(1)?))
            })?;
        if stored_pin != pin {
            return Err(AccountError::Authentication.into());
        }
        if !forked {
            let mut query = tx.prepare("SELECT revision,record FROM records ORDER BY revision")?;
            let mut rows = query.query([])?;
            let mut batch = Vec::new();
            while let Some(row) = rows.next()? {
                let revision = row.get::<_, i64>(0)?;
                let encoded = row.get::<_, Vec<u8>>(1)?;
                if encoded.len() > MAX_RECORD_BYTES {
                    return Err(SdkError::Storage.into());
                }
                let record: SignedNameRecord =
                    serde_json::from_slice(&encoded).map_err(|_| SdkError::Storage)?;
                if i64::try_from(record.revision()) != Ok(revision) {
                    return Err(SdkError::Storage.into());
                }
                batch.push(record);
                if batch.len() == MAX_PAGE_RECORDS {
                    registry.install(&batch, now)?;
                    batch.clear();
                }
            }
            if !batch.is_empty() {
                registry.install(&batch, now)?;
            }
        }
        tx.commit()?;
        Ok(Self {
            db,
            registry,
            forked,
        })
    }

    pub fn checkpoint(&self) -> Result<NamesCheckpoint> {
        if self.forked {
            return Err(AccountError::Conflict.into());
        }
        Ok(self.registry.checkpoint())
    }

    pub fn resolve(&self, name: &str, now: u64) -> Result<Lookup> {
        self.checkpoint()?;
        Ok(self.registry.resolve(name, now)?)
    }

    /// Only the trusted registrar calls this after authorizing a request.
    /// The signed record is released after the exact previous head is checked
    /// and the new revision is committed to the sole writer.
    pub fn issue(
        &mut self,
        registrar: &HybridSecret,
        expected: NamesCheckpoint,
        change: NameChange,
        now: u64,
    ) -> Result<NamesCheckpoint> {
        if self.checkpoint()? != expected {
            return Err(AccountError::Checkpoint.into());
        }
        let record = self.registry.clone().issue(registrar, change, now)?;
        self.install_page(&[record], now)
    }

    pub fn records_after(&self, after: u64) -> Result<Vec<SignedNameRecord>> {
        if after > self.checkpoint()?.revision {
            return Err(AccountError::Checkpoint.into());
        }
        let after = i64::try_from(after).map_err(|_| SdkError::Storage)?;
        let mut query = self
            .db
            .prepare("SELECT record FROM records WHERE revision>?1 ORDER BY revision LIMIT ?2")?;
        let rows = query.query_map(params![after, MAX_PAGE_RECORDS as i64], |row| {
            row.get::<_, Vec<u8>>(0)
        })?;
        rows.map(|row| {
            let record = row?;
            if record.len() > MAX_RECORD_BYTES {
                return Err(SdkError::Storage.into());
            }
            serde_json::from_slice(&record).map_err(|_| SdkError::Storage.into())
        })
        .collect()
    }

    /// The adapter can serve this as the JSON for a single NIP-05 name query.
    /// An expired lease cannot vouch for a public identifier.
    pub fn nip05(&self, name: &str, now: u64) -> Result<Nip05Names> {
        let mut names = BTreeMap::new();
        if let Lookup::Current(Some(binding)) = self.resolve(name, now)? {
            names.insert(name.to_owned(), hex::encode(binding.npub));
        }
        Ok(Nip05Names { names })
    }

    /// Serve one read-only request on an already authenticated TLS stream or
    /// from a trusted local reverse proxy. The caller sets connection deadlines.
    pub fn serve_http(&self, stream: &mut (impl Read + Write), now: u64) -> io::Result<()> {
        let target = read_target(stream)?;
        let result = match target.as_deref() {
            Some(target) => self.public_document(target, now),
            None => Err(AccountError::Format.into()),
        };
        let (status, body) = match result {
            Ok(Some(bytes)) => ("200 OK", bytes),
            Ok(None) => ("404 Not Found", Vec::new()),
            Err(NamesError::Account(AccountError::Checkpoint | AccountError::Conflict)) => {
                ("409 Conflict", Vec::new())
            }
            Err(NamesError::Account(AccountError::Format)) => ("400 Bad Request", Vec::new()),
            Err(_) => ("503 Service Unavailable", Vec::new()),
        };
        write!(
            stream,
            "HTTP/1.1 {status}\r\nCache-Control: no-store\r\nAccess-Control-Allow-Origin: *\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )?;
        stream.write_all(&body)?;
        stream.flush()
    }

    fn public_document(&self, target: &str, now: u64) -> Result<Option<Vec<u8>>> {
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let bytes = match path {
            "/iskra-x/names" => {
                let revision = query.strip_prefix("after=").ok_or(AccountError::Format)?;
                if revision.is_empty() || !revision.bytes().all(|byte| byte.is_ascii_digit()) {
                    return Err(AccountError::Format.into());
                }
                let after = revision.parse().map_err(|_| AccountError::Format)?;
                serde_json::to_vec(&self.records_after(after)?)
            }
            "/.well-known/nostr.json" => {
                let name = query.strip_prefix("name=").ok_or(AccountError::Format)?;
                serde_json::to_vec(&self.nip05(name, now)?)
            }
            _ => return Ok(None),
        }
        .map_err(|_| SdkError::Storage)?;
        Ok(Some(bytes))
    }

    pub fn install_page(
        &mut self,
        records: &[SignedNameRecord],
        now: u64,
    ) -> Result<NamesCheckpoint> {
        let previous = self.checkpoint()?.revision;
        if records.is_empty() || records.len() > MAX_PAGE_RECORDS {
            return Err(AccountError::Format.into());
        }
        for signed in records.iter().filter(|record| record.revision() < previous) {
            let incoming = self.registry.authenticate_record(signed, now)?;
            let revision = i64::try_from(signed.revision()).map_err(|_| SdkError::Storage)?;
            let encoded: Vec<u8> = self.db.query_row(
                "SELECT record FROM records WHERE revision=?1",
                [revision],
                |row| row.get(0),
            )?;
            if encoded.len() > MAX_RECORD_BYTES {
                return Err(SdkError::Storage.into());
            }
            let stored: SignedNameRecord =
                serde_json::from_slice(&encoded).map_err(|_| SdkError::Storage)?;
            let stored = self.registry.authenticate_record(&stored, now)?;
            if incoming != stored {
                self.freeze()?;
                return Err(AccountError::Conflict.into());
            }
        }
        let mut next = self.registry.clone();
        if let Err(error) = next.install(records, now) {
            if next.conflicted() {
                self.freeze()?;
            }
            return Err(error.into());
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut stored = previous;
        for record in records.iter().filter(|record| record.revision() > previous) {
            if record.revision() == stored {
                continue;
            }
            let data = serde_json::to_vec(record).map_err(|_| SdkError::Storage)?;
            let revision = i64::try_from(record.revision()).map_err(|_| SdkError::Storage)?;
            if data.len() > MAX_RECORD_BYTES {
                return Err(SdkError::Storage.into());
            }
            tx.execute("INSERT INTO records VALUES(?1,?2)", params![revision, data])?;
            stored = record.revision();
        }
        tx.commit()?;
        self.registry = next;
        self.checkpoint()
    }

    fn freeze(&mut self) -> Result<()> {
        self.forked = true;
        self.db
            .execute("UPDATE registrar SET fork=1 WHERE slot=1", [])?;
        Ok(())
    }

    /// Fetch one bounded page from an explicitly configured mirror pool.
    /// A mirror rollback may fail over. A valid conflicting registrar
    /// signature freezes lookup even if other mirrors still answer.
    pub fn refresh(
        &mut self,
        mirrors: &[NamesMirror],
        now: u64,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<NamesCheckpoint> {
        let before = self.checkpoint()?;
        if mirrors.is_empty() || mirrors.len() > MAX_MIRRORS {
            return Err(SdkError::InvalidRequest.into());
        }
        let private = mirrors[0].0.is_proxied();
        if mirrors
            .iter()
            .any(|mirror| mirror.0.is_proxied() != private)
        {
            return Err(SdkError::InvalidRequest.into());
        }
        for mirror in mirrors {
            if cancelled() {
                return Err(SdkError::Cancelled.into());
            }
            let Ok(page) = mirror.0.fetch_names_page(before.revision, cancelled) else {
                continue;
            };
            if cancelled() {
                return Err(SdkError::Cancelled.into());
            }
            match self.install_page(&page, now) {
                Ok(checkpoint) if checkpoint.revision > before.revision => return Ok(checkpoint),
                Ok(_)
                | Err(NamesError::Account(
                    AccountError::Authentication
                    | AccountError::Format
                    | AccountError::Checkpoint
                    | AccountError::Authority,
                )) => {}
                Err(error) => return Err(error),
            }
        }
        Err(NamesError::Mirror)
    }
}

fn read_target(stream: &mut impl Read) -> io::Result<Option<String>> {
    let mut reader = BufReader::new(stream).take(MAX_HTTP_HEADER + 1);
    let mut header = Vec::new();
    while reader.read_until(b'\n', &mut header)? != 0 {
        if header.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    if header.len() as u64 > MAX_HTTP_HEADER || !header.ends_with(b"\r\n\r\n") {
        return Ok(None);
    }
    let Ok(header) = std::str::from_utf8(&header) else {
        return Ok(None);
    };
    let mut lines = header.trim_end_matches("\r\n").split("\r\n");
    let mut request = lines.next().unwrap_or_default().split(' ');
    let (Some("GET"), Some(target), Some("HTTP/1.1"), None) = (
        request.next(),
        request.next(),
        request.next(),
        request.next(),
    ) else {
        return Ok(None);
    };
    if !target.starts_with('/') || !target.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Ok(None);
    }
    let mut has_length = false;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            return Ok(None);
        };
        if name.trim() != name || name.eq_ignore_ascii_case("transfer-encoding") {
            return Ok(None);
        }
        if name.eq_ignore_ascii_case("content-length") {
            if has_length || value.trim() != "0" {
                return Ok(None);
            }
            has_length = true;
        }
    }
    Ok(Some(target.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use iskra_x_core::accounts::names::registrar_fingerprint;

    struct HttpExchange {
        request: io::Cursor<Vec<u8>>,
        response: Vec<u8>,
    }

    impl Read for HttpExchange {
        fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
            self.request.read(data)
        }
    }

    impl Write for HttpExchange {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.response.write(data)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn public_requests_serve_signed_pages_and_only_current_names() {
        let directory = tempfile::tempdir().unwrap();
        let signer = HybridSecret::generate().unwrap();
        let public = signer.public_key().clone();
        let pin = registrar_fingerprint(&public).unwrap();
        let mut names = NamesStore::open(
            &directory.path().join("registry"),
            &[55; 32],
            public,
            pin,
            20,
        )
        .unwrap();
        let npub = nostr::prelude::Keys::generate().public_key().to_bytes();
        names
            .issue(
                &signer,
                NamesCheckpoint::default(),
                NameChange::Claim {
                    account: [1; 32],
                    npub,
                    name: "aurora".into(),
                },
                20,
            )
            .unwrap();

        let request = |line: &str, headers: &str, now| {
            let mut exchange = HttpExchange {
                request: io::Cursor::new(
                    format!("{line}\r\nHost: fixture.invalid\r\n{headers}\r\n").into_bytes(),
                ),
                response: Vec::new(),
            };
            names.serve_http(&mut exchange, now).unwrap();
            String::from_utf8(exchange.response).unwrap()
        };
        let current = request("GET /.well-known/nostr.json?name=aurora HTTP/1.1", "", 20);
        assert!(current.starts_with("HTTP/1.1 200 OK"));
        assert!(current.contains("Access-Control-Allow-Origin: *\r\n"));
        assert!(current.ends_with(&format!(
            r#"{{"names":{{"aurora":"{}"}}}}"#,
            hex::encode(npub)
        )));
        let stale = request("GET /.well-known/nostr.json?name=aurora HTTP/1.1", "", 4000);
        assert!(stale.ends_with(r#"{"names":{}}"#));
        let page = request("GET /iskra-x/names?after=0 HTTP/1.1", "", 4000);
        let records: Vec<SignedNameRecord> =
            serde_json::from_str(page.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].revision(), 1);
        assert!(request("GET /iskra-x/names?after=2 HTTP/1.1", "", 20).starts_with("HTTP/1.1 409"));
        assert!(
            request(
                "GET /iskra-x/names?after=0 HTTP/1.1",
                "Transfer-Encoding: chunked\r\n",
                20
            )
            .starts_with("HTTP/1.1 400")
        );
        assert!(
            request(
                "GET /.well-known/nostr.json?name=aurora&other=1 HTTP/1.1",
                "",
                20
            )
            .starts_with("HTTP/1.1 400")
        );
        assert!(
            request("POST /iskra-x/names?after=0 HTTP/1.1", "", 20).starts_with("HTTP/1.1 400")
        );
    }

    #[test]
    fn a_valid_earlier_fork_freezes_the_durable_registry() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("names.sqlite3");
        let key = [47; 32];
        let signer = HybridSecret::generate().unwrap();
        let public = signer.public_key().clone();
        let pin = registrar_fingerprint(&public).unwrap();
        let mut names = NamesStore::open(&path, &key, public.clone(), pin, 10).unwrap();
        let first = NameChange::Reserve {
            name: "support".into(),
            reserved: true,
        };
        let revision = names
            .issue(&signer, NamesCheckpoint::default(), first.clone(), 10)
            .unwrap();
        let current = names
            .issue(&signer, revision, NameChange::Renew, 11)
            .unwrap();

        let equivalent = NamesRegistry::from_pin(public.clone(), pin)
            .unwrap()
            .issue(&signer, first, 10)
            .unwrap();
        assert!(matches!(
            names.install_page(&[equivalent], 12),
            Err(NamesError::Account(AccountError::Checkpoint))
        ));
        assert_eq!(names.checkpoint().unwrap(), current);

        let other_signer = HybridSecret::generate().unwrap();
        let other_key = other_signer.public_key().clone();
        let other_pin = registrar_fingerprint(&other_key).unwrap();
        let forged = NamesRegistry::from_pin(other_key, other_pin)
            .unwrap()
            .issue(&other_signer, NameChange::Renew, 10)
            .unwrap();
        assert!(matches!(
            names.install_page(&[forged], 12),
            Err(NamesError::Account(AccountError::Authentication))
        ));
        assert_eq!(names.checkpoint().unwrap(), current);

        let fork = NamesRegistry::from_pin(public.clone(), pin)
            .unwrap()
            .issue(&signer, NameChange::Renew, 10)
            .unwrap();
        assert!(matches!(
            names.install_page(&[fork], 12),
            Err(NamesError::Account(AccountError::Conflict))
        ));
        drop(names);
        let reopened = NamesStore::open(&path, &key, public, pin, 12).unwrap();
        assert!(matches!(
            reopened.nip05("support", 12),
            Err(NamesError::Account(AccountError::Conflict))
        ));
    }
}
