//! Durable, pinned mirror reader for public Iskra Names records.

use std::{collections::BTreeMap, net::SocketAddr, path::Path};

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

#[cfg(test)]
mod tests {
    use super::*;
    use iskra_x_core::accounts::names::registrar_fingerprint;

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
