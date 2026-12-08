use std::{
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
};

use iskra_x_core::accounts::{
    Digest, HybridSecret, live_head, random,
    recovery::{FreshnessProof, FreshnessRequest, WitnessPin, WitnessRecord, WitnessUpdate},
    registry::{Checkpoint, Ledger},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use zeroize::Zeroizing;

use crate::{accounts::AccountStoreError as Error, storage::apply_key};

/// Open this store on an independent installation. It contains the witness
/// signing key and opaque version records, never a backup file or account key.
pub struct WitnessStore {
    db: Connection,
}

type Result<T> = std::result::Result<T, Error>;

impl WitnessStore {
    pub fn open(path: &Path, key: &Digest) -> Result<Self> {
        let mut db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_secs(2))?;
        apply_key(&db, key).map_err(|_| Error::Storage)?;
        db.execute_batch("PRAGMA synchronous=FULL; PRAGMA temp_store=MEMORY;")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version = tx.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))?;
        match version {
            2 => {}
            0..=1 => {
                if version == 0 {
                    tx.execute_batch("CREATE TABLE signing_key (slot INTEGER PRIMARY KEY CHECK(slot=1), key BLOB NOT NULL) STRICT;
                    CREATE TABLE records (token BLOB PRIMARY KEY, latest BLOB) STRICT;")?;
                    let key = Zeroizing::new(
                        serde_json::to_vec(&HybridSecret::generate()?)
                            .map_err(|_| Error::Storage)?,
                    );
                    tx.execute(
                        "INSERT INTO signing_key(slot,key) VALUES(1,?1)",
                        [key.as_slice()],
                    )?;
                }
                tx.execute_batch("CREATE TABLE live_signing_key (slot INTEGER PRIMARY KEY CHECK(slot=1), key BLOB NOT NULL) STRICT;
                    CREATE TABLE live_records (account BLOB PRIMARY KEY CHECK(length(account)=32), head BLOB, frozen INTEGER NOT NULL DEFAULT 0 CHECK(frozen IN (0,1))) STRICT;")?;
                let key = Zeroizing::new(
                    serde_json::to_vec(&HybridSecret::generate()?).map_err(|_| Error::Storage)?,
                );
                tx.execute(
                    "INSERT INTO live_signing_key VALUES(1,?1)",
                    [key.as_slice()],
                )?;
                tx.pragma_update(None, "user_version", 2)?;
            }
            _ => return Err(Error::Storage),
        }
        tx.commit()?;
        Ok(Self { db })
    }

    fn key(&self) -> Result<HybridSecret> {
        let encoded = Zeroizing::new(self.db.query_row(
            "SELECT key FROM signing_key WHERE slot=1",
            [],
            |row| row.get::<_, Vec<u8>>(0),
        )?);
        serde_json::from_slice(&encoded).map_err(|_| Error::Storage)
    }

    pub fn provision(&mut self) -> Result<WitnessPin> {
        let record = random::<32>()?;
        let key = self.key()?.public_key().clone();
        self.db.execute(
            "INSERT INTO records(token,latest) VALUES(?1,NULL)",
            [&record[..]],
        )?;
        Ok(WitnessPin { record, key })
    }

    pub fn publish(&mut self, update: &WitnessUpdate, transient_ledger: &Ledger) -> Result<()> {
        let token = update.record();
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let exists = tx
            .query_row(
                "SELECT latest FROM records WHERE token=?1",
                [&token[..]],
                |row| row.get::<_, Option<Vec<u8>>>(0),
            )
            .optional()?
            .ok_or(Error::Unauthorized)?;
        let next = match exists {
            Some(bytes) => {
                let mut record: WitnessRecord =
                    serde_json::from_slice(&bytes).map_err(|_| Error::Storage)?;
                record.advance(update, transient_ledger)?;
                record
            }
            None => WitnessRecord::initialize(update, transient_ledger)?,
        };
        let encoded = serde_json::to_vec(&next).map_err(|_| Error::Storage)?;
        tx.execute(
            "UPDATE records SET latest=?1 WHERE token=?2",
            params![encoded, &token[..]],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn answer(&self, request: FreshnessRequest) -> Result<FreshnessProof> {
        let bytes = self
            .db
            .query_row(
                "SELECT latest FROM records WHERE token=?1",
                [&request.record[..]],
                |row| row.get::<_, Option<Vec<u8>>>(0),
            )
            .optional()?
            .flatten()
            .ok_or(Error::Checkpoint)?;
        let record: WitnessRecord = serde_json::from_slice(&bytes).map_err(|_| Error::Storage)?;
        Ok(record.answer(request, &self.key()?)?)
    }

    fn live_key(&self) -> Result<HybridSecret> {
        let encoded = Zeroizing::new(self.db.query_row(
            "SELECT key FROM live_signing_key WHERE slot=1",
            [],
            |row| row.get::<_, Vec<u8>>(0),
        )?);
        serde_json::from_slice(&encoded).map_err(|_| Error::Storage)
    }

    /// Provision privately after the operator has independently checked this Root ID.
    pub fn provision_live(&self, account: Digest) -> Result<live_head::WitnessPin> {
        let pin = live_head::WitnessPin::new(account, self.live_key()?.public_key().clone())?;
        self.db.execute(
            "INSERT OR IGNORE INTO live_records(account) VALUES(?1)",
            [&account[..]],
        )?;
        Ok(pin)
    }

    /// The ledger crosses the trusted update boundary transiently. The signer
    /// retains only its latest independently verified checkpoint and fork flag.
    pub fn advance_live(&mut self, ledger: &Ledger) -> Result<Checkpoint> {
        let account = ledger.root_id()?;
        let state = ledger.verify(account)?;
        let verifier = self.live_key()?;
        if verifier.public_key() == &state.root
            || state
                .devices
                .values()
                .any(|device| &device.key == verifier.public_key())
        {
            return Err(Error::Unauthorized);
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (old, frozen): (Option<Vec<u8>>, bool) = tx
            .query_row(
                "SELECT head,frozen FROM live_records WHERE account=?1",
                [&account[..]],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or(Error::Unauthorized)?;
        if frozen {
            return Err(Error::Conflict);
        }
        let previous = old
            .map(|encoded| {
                serde_json::from_slice::<Checkpoint>(&encoded).map_err(|_| Error::Storage)
            })
            .transpose()?;
        if previous.is_some_and(|previous| state.checkpoint.revision < previous.revision) {
            return Err(Error::Checkpoint);
        }
        if ledger.conflicted() || previous.is_some_and(|previous| ledger.extends(previous).is_err())
        {
            tx.execute(
                "UPDATE live_records SET frozen=1 WHERE account=?1",
                [&account[..]],
            )?;
            tx.commit()?;
            return Err(Error::Conflict);
        }
        let encoded = serde_json::to_vec(&state.checkpoint).map_err(|_| Error::Storage)?;
        tx.execute(
            "UPDATE live_records SET head=?2 WHERE account=?1",
            params![&account[..], encoded],
        )?;
        tx.commit()?;
        Ok(state.checkpoint)
    }

    pub fn answer_live(&self, request: live_head::Request) -> Result<live_head::Proof> {
        let (encoded, frozen): (Option<Vec<u8>>, bool) = self
            .db
            .query_row(
                "SELECT head,frozen FROM live_records WHERE account=?1",
                [&request.account()[..]],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or(Error::Checkpoint)?;
        if frozen {
            return Err(Error::Conflict);
        }
        let state = serde_json::from_slice(&encoded.ok_or(Error::Checkpoint)?)
            .map_err(|_| Error::Storage)?;
        Ok(live_head::Proof::issue(request, state, &self.live_key()?)?)
    }

    /// Body handler for the private TLS witness endpoint. Route/authentication
    /// and request rate limits belong to the independently operated server.
    pub fn answer_live_wire(&self, body: &[u8]) -> Result<Vec<u8>> {
        if body.len() > 4096 {
            return Err(Error::InvalidRequest);
        }
        let request = serde_json::from_slice(body).map_err(|_| Error::InvalidRequest)?;
        serde_json::to_vec(&self.answer_live(request)?).map_err(|_| Error::Storage)
    }

    /// Handle one request on a trusted local reverse-proxy connection or an
    /// already authenticated TLS stream. The operator sets connection limits.
    pub fn serve_live_http(&self, stream: &mut (impl Read + Write)) -> io::Result<()> {
        let body = read_live_http(stream)?;
        let (status, reply) = match body.as_deref().map(|body| self.answer_live_wire(body)) {
            Some(Ok(proof)) => ("200 OK", proof),
            Some(Err(Error::Checkpoint | Error::Conflict)) => ("409 Conflict", Vec::new()),
            Some(Err(Error::Storage)) => ("503 Service Unavailable", Vec::new()),
            _ => ("400 Bad Request", Vec::new()),
        };
        write!(
            stream,
            "HTTP/1.1 {status}\r\nCache-Control: no-store\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            reply.len()
        )?;
        stream.write_all(&reply)?;
        stream.flush()
    }
}

fn read_live_http(stream: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut reader = BufReader::new(stream);
    let mut header = Vec::new();
    let mut limited = reader.by_ref().take(4097);
    while limited.read_until(b'\n', &mut header)? != 0 {
        if header.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    if header.len() > 4096 || !header.ends_with(b"\r\n\r\n") {
        return Ok(None);
    }
    let Ok(header) = std::str::from_utf8(&header) else {
        return Ok(None);
    };
    let mut lines = header.trim_end_matches("\r\n").split("\r\n");
    if lines.next() != Some("POST /iskra-x/live-head HTTP/1.1") {
        return Ok(None);
    }
    let mut length: Option<usize> = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            return Ok(None);
        };
        if name.eq_ignore_ascii_case("transfer-encoding") {
            return Ok(None);
        }
        if name.eq_ignore_ascii_case("content-length") {
            if length.is_some() {
                return Ok(None);
            }
            let Ok(size) = value.trim().parse::<usize>() else {
                return Ok(None);
            };
            length = Some(size);
        }
    }
    let Some(length @ 1..=4096) = length else {
        return Ok(None);
    };
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    Ok(Some(body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use iskra_x_core::accounts::registry::{Authority, Change, Device, DeviceRole, Observed};

    #[test]
    fn live_witness_http_accepts_only_one_bounded_message_body() {
        let valid =
            b"POST /iskra-x/live-head HTTP/1.1\r\nHost: local\r\nContent-Length: 2\r\n\r\n{}";
        assert_eq!(
            read_live_http(&mut &valid[..]).unwrap().as_deref(),
            Some(&b"{}"[..])
        );
        let ambiguous =
            b"POST /iskra-x/live-head HTTP/1.1\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\n{}";
        let oversized = b"POST /iskra-x/live-head HTTP/1.1\r\nContent-Length: 4097\r\n\r\n";
        let unexpected = b"POST /different HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}";
        for mut request in [&ambiguous[..], &oversized[..], &unexpected[..]] {
            assert!(read_live_http(&mut request).unwrap().is_none());
        }
    }

    #[test]
    fn live_witness_rejects_rollback_and_keeps_fork_freeze_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("independent.sqlite3");
        let mut witness = WitnessStore::open(&path, &[14; 32]).unwrap();
        let root = HybridSecret::generate().unwrap();
        let device = HybridSecret::generate().unwrap();
        let genesis = Ledger::new(
            &root,
            [2; 32],
            Device {
                label: "test device".into(),
                key: device.public_key().clone(),
                role: DeviceRole::Manager,
            },
        )
        .unwrap();
        let floor = genesis.state().unwrap().checkpoint;
        let pin = witness.provision_live(floor.account).unwrap();
        let recovery = witness.provision().unwrap();
        assert_ne!(pin.public_key(), &recovery.key);
        witness.advance_live(&genesis).unwrap();
        let branch = |npub| {
            let mut ledger = genesis.clone();
            let update = ledger
                .propose(Change::RotateIdentity(npub), Authority::Root, &root, None)
                .unwrap();
            assert_eq!(ledger.observe(update).unwrap(), Observed::Accepted);
            ledger
        };
        let latest = branch([3; 32]);
        let head = witness.advance_live(&latest).unwrap();
        assert_eq!(witness.advance_live(&genesis), Err(Error::Checkpoint));
        let challenge = live_head::Challenge::start(&pin, floor, 1).unwrap();
        let proof = witness.answer_live(challenge.request()).unwrap();
        assert_eq!(
            challenge
                .verify(&pin, floor, &latest, Some(&proof), 2)
                .unwrap()
                .into_checkpoint(&pin, floor, 2)
                .unwrap(),
            head
        );
        assert_eq!(witness.advance_live(&branch([4; 32])), Err(Error::Conflict));
        drop(witness);
        let witness = WitnessStore::open(&path, &[14; 32]).unwrap();
        let challenge = live_head::Challenge::start(&pin, floor, 4).unwrap();
        assert!(matches!(
            witness.answer_live(challenge.request()),
            Err(Error::Conflict)
        ));
    }
}
