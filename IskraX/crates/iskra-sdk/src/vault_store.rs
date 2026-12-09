//! Durable incremental Vault pages in an account-scoped SQLCipher journal.
//! An independently verified exact checkpoint remains a caller prerequisite.

use std::{
    cell::OnceCell,
    io::{self, Write},
    path::Path,
    time::Duration,
};

use iskra_x_core::{
    accounts::{Digest, digest, recovery::MAX_KIT_BYTES},
    vault::{Archive, Head, MessageSnapshot, Mirror, Vault, VaultError},
    vault_file as portable,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use zeroize::Zeroizing;

use crate::{SdkError, attachment_store::BlobUploads, blossom::Blossom, storage::apply_key};

pub use portable::VaultFile;
#[path = "vault_capture.rs"]
mod capture;
pub use capture::{HistoryCapture, PendingHistoryCapture};
#[path = "vault_capture_api.rs"]
mod capture_api;
#[path = "vault_webdav.rs"]
mod webdav;
pub(crate) use webdav::{RequestBudget, WebDavInput, WebDavPreview, WebDavReplica};
pub use webdav::{VaultWebDav, WebDavCredentials};

const APPLICATION_ID: u32 = u32::from_be_bytes(*b"IXVT");
const PUBLISH_BATCH: usize = 16;

type Result<T> = std::result::Result<T, VaultStoreError>;

#[derive(thiserror::Error, Debug)]
pub enum VaultStoreError {
    #[error(transparent)]
    Local(#[from] SdkError),
    #[error(transparent)]
    Archive(#[from] VaultError),
    #[error("vault replica transfer failed")]
    Transfer(#[from] io::Error),
}

impl From<rusqlite::Error> for VaultStoreError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Local(error.into())
    }
}

pub trait Replica: Mirror + BlobUploads {
    fn replica_id(&self) -> Digest;
}

impl Mirror for Blossom {
    fn get(&self, hash: &Digest, limit: usize) -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        self.read_address(hash, limit, &mut bytes)
            .ok()?
            .then_some(bytes)
    }
}

impl Replica for Blossom {
    fn replica_id(&self) -> Digest {
        self.replica_id()
    }
}

pub struct VaultStore {
    db: Connection,
    vault: Vault,
    scope: Digest,
}

fn write_object(db: &Connection, hash: &Digest, bytes: &[u8]) -> Result<()> {
    db.execute(
        "INSERT INTO vault_objects(hash, bytes) VALUES (?1, ?2)
          ON CONFLICT(hash) DO UPDATE SET bytes=excluded.bytes",
        params![&hash[..], bytes],
    )?;
    Ok(())
}

fn read_object(db: &Connection, hash: &Digest, limit: usize) -> Result<Option<Vec<u8>>> {
    Ok(db
        .query_row(
            "SELECT bytes FROM vault_objects WHERE hash=?1 AND length(bytes)<=?2",
            params![
                &hash[..],
                i64::try_from(limit).map_err(|_| VaultError::Format)?
            ],
            |row| row.get::<_, Vec<u8>>(0),
        )
        .optional()?
        .filter(|bytes| digest(bytes) == *hash))
}

struct Mirrors<'db, 'remote> {
    db: &'db Connection,
    remote: &'remote [&'remote dyn Mirror],
    error: OnceCell<VaultStoreError>,
}

impl Mirror for Mirrors<'_, '_> {
    fn get(&self, hash: &Digest, limit: usize) -> Option<Vec<u8>> {
        let found = || -> Result<Option<Vec<u8>>> {
            if let Some(bytes) = read_object(self.db, hash, limit)? {
                return Ok(Some(bytes));
            }
            for server in self.remote {
                if let Some(bytes) = server.get(hash, limit)
                    && bytes.len() <= limit
                    && digest(&bytes) == *hash
                {
                    write_object(self.db, hash, &bytes)?;
                    return Ok(Some(bytes));
                }
            }
            Ok(None)
        };
        match found() {
            Ok(bytes) => bytes,
            Err(error) => {
                let _ = self.error.set(error);
                None
            }
        }
    }
}

fn scope(account: Digest, key: &Digest) -> Digest {
    let mut bytes = Zeroizing::new(b"Iskra X Vault journal scope v1\0".to_vec());
    bytes.extend_from_slice(&account);
    bytes.extend_from_slice(key);
    digest(&bytes)
}

fn state(db: &Connection) -> Result<Option<(Head, bool)>> {
    let row: Option<(i64, Vec<u8>, bool)> = db
        .query_row(
            "SELECT revision,hash,complete FROM vault_head WHERE slot=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    row.map(|(revision, hash, complete)| {
        Ok((
            Head {
                revision: u64::try_from(revision).map_err(|_| SdkError::Storage)?,
                hash: hash.try_into().map_err(|_| SdkError::Storage)?,
            },
            complete,
        ))
    })
    .transpose()
}

fn set_head(db: &Connection, head: Head, complete: bool) -> Result<()> {
    let revision = i64::try_from(head.revision).map_err(|_| VaultError::Format)?;
    db.execute(
        "INSERT INTO vault_head(slot,revision,hash,complete) VALUES (1,?1,?2,?3)
          ON CONFLICT(slot) DO UPDATE SET revision=excluded.revision, hash=excluded.hash, complete=excluded.complete",
        params![revision, &head.hash[..], complete],
    )?;
    Ok(())
}

impl VaultStore {
    /// The caller scopes each journal path and local storage key to one
    /// account and Vault key epoch. Rotation opens a new journal scope.
    pub fn open(
        path: &Path,
        storage_key: &Digest,
        account: Digest,
        vault_key: Digest,
    ) -> Result<Self> {
        if account == [0; 32] || vault_key == [0; 32] {
            return Err(SdkError::InvalidRequest.into());
        }
        let vault_key = Zeroizing::new(vault_key);
        let mut db = Connection::open(path)?;
        db.busy_timeout(Duration::from_millis(150))?;
        apply_key(&db, storage_key)?;
        db.execute_batch("PRAGMA locking_mode=EXCLUSIVE; PRAGMA temp_store=MEMORY; PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL;")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: u32 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        let application: u32 = tx.pragma_query_value(None, "application_id", |row| row.get(0))?;
        let scope = scope(account, &vault_key);
        match (application, version) {
            (0, 0) => {
                tx.execute_batch(include_str!("vault_store.sql"))?;
                tx.execute(
                    "INSERT INTO vault_scope(slot,digest) VALUES (1,?1)",
                    [&scope[..]],
                )?;
                tx.pragma_update(None, "application_id", APPLICATION_ID)?;
            }
            (APPLICATION_ID, 1 | 2) => {
                let stored: Vec<u8> =
                    tx.query_row("SELECT digest FROM vault_scope WHERE slot=1", [], |row| {
                        row.get(0)
                    })?;
                if scope != stored.as_slice() {
                    return Err(SdkError::Policy.into());
                }
            }
            _ => return Err(SdkError::StorageVersion.into()),
        }
        if version < 2 {
            tx.execute_batch(include_str!("vault_capture.sql"))?;
            tx.pragma_update(None, "user_version", 2)?;
        }
        tx.commit()?;
        Ok(Self {
            db,
            vault: Vault::new(account, *vault_key),
            scope,
        })
    }

    pub fn head(&self) -> Result<Option<Head>> {
        capture::require_complete(&self.db)?;
        Ok(state(&self.db)?.map(|(head, _)| head))
    }

    /// Stream a complete encrypted snapshot into a new output. Publish the
    /// bytes only after this call succeeds. Exchange the returned head separately.
    pub fn export_file(&self, output: impl Write) -> Result<Head> {
        self.export_file_while(output, &|| false)
    }

    fn export_file_while(
        &self,
        mut output: impl Write,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Head> {
        capture::check_cancelled(cancelled)?;
        let tx = self.db.unchecked_transaction()?;
        capture::require_complete(&tx)?;
        let Some((head, true)) = state(&tx)? else {
            return Err(VaultError::Checkpoint.into());
        };
        let count = tx.query_row("SELECT count(*) FROM vault_objects", [], |row| {
            row.get::<_, i64>(0)
        })?;
        let count = u64::try_from(count).map_err(|_| SdkError::Storage)?;
        let mut offset = portable::write_header(&mut output, head, count)?;
        {
            let mut query =
                tx.prepare("SELECT hash,length(bytes) FROM vault_objects ORDER BY hash")?;
            let mut rows = query.query([])?;
            while let Some(row) = rows.next()? {
                let hash = row
                    .get::<_, Vec<u8>>(0)?
                    .try_into()
                    .map_err(|_| SdkError::Storage)?;
                capture::check_cancelled(cancelled)?;
                offset = portable::write_entry(&mut output, hash, offset, row.get(1)?)?;
            }
        }
        {
            let mut query = tx.prepare("SELECT hash,bytes FROM vault_objects ORDER BY hash")?;
            let mut rows = query.query([])?;
            while let Some(row) = rows.next()? {
                let hash: Digest = row
                    .get::<_, Vec<u8>>(0)?
                    .try_into()
                    .map_err(|_| SdkError::Storage)?;
                let bytes: Vec<u8> = row.get(1)?;
                if digest(&bytes) != hash {
                    return Err(SdkError::Storage.into());
                }
                capture::check_cancelled(cancelled)?;
                output.write_all(&bytes)?;
            }
        }
        capture::check_cancelled(cancelled)?;
        output.flush()?;
        tx.commit()?;
        Ok(head)
    }

    /// Compare-and-swap the local head with sealed incremental history. Each
    /// batch comes from the authenticated history projection. A retry of an
    /// already committed append leaves its previous exact objects queued.
    pub fn append(
        &mut self,
        expected: Option<Head>,
        batches: impl IntoIterator<Item = Vec<MessageSnapshot>>,
    ) -> Result<Head> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        capture::require_complete(&tx)?;
        let current = state(&tx)?;
        if current.map(|(head, _)| head) != expected
            || current.is_some_and(|(_, complete)| !complete)
        {
            return Err(VaultError::Checkpoint.into());
        }
        let new_head = self.vault.append_to(expected, batches, |hash, bytes| {
            write_object(&tx, &hash, &bytes)?;
            tx.execute("INSERT INTO vault_outbox(hash) VALUES (?1)", [&hash[..]])?;
            Ok::<(), VaultStoreError>(())
        })?;
        set_head(&tx, new_head, true)?;
        tx.commit()?;
        Ok(new_head)
    }

    /// Send a bounded number of exact local objects in append order. The
    /// page follows its segments. Acknowledgements are local to one replica.
    pub fn flush(&self, replica: &mut impl Replica, cancelled: &dyn Fn() -> bool) -> Result<usize> {
        self.flush_guarded(replica, cancelled, |target, hash| {
            self.record_ack(target, hash)
        })
    }

    fn flush_guarded(
        &self,
        replica: &mut impl Replica,
        cancelled: &dyn Fn() -> bool,
        acknowledge: impl Fn(&Digest, &Digest) -> Result<usize>,
    ) -> Result<usize> {
        capture::require_complete(&self.db)?;
        let target = replica.replica_id();
        let mut query = self.db.prepare(
            "SELECT outbox.hash FROM vault_outbox outbox
               LEFT JOIN vault_ack ack ON ack.object=outbox.hash AND ack.replica=?1
               WHERE ack.object IS NULL ORDER BY outbox.rowid LIMIT ?2",
        )?;
        let pending = query
            .query_map(params![&target[..], PUBLISH_BATCH as i64], |row| {
                row.get::<_, Vec<u8>>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut confirmed = 0;
        for hash in pending {
            if cancelled() {
                return Err(SdkError::Cancelled.into());
            }
            let hash: Digest = hash.try_into().map_err(|_| SdkError::Storage)?;
            let bytes = read_object(&self.db, &hash, MAX_KIT_BYTES)?.ok_or(SdkError::Storage)?;
            if !replica.present(&hash, bytes.len())?
                && replica.upload(hash, &bytes)? != (hash, bytes.len())
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "incorrect Vault replica descriptor",
                )
                .into());
            }
            capture::check_cancelled(cancelled)?;
            confirmed += acknowledge(&target, &hash)?;
        }
        Ok(confirmed)
    }

    fn record_ack(&self, target: &Digest, hash: &Digest) -> Result<usize> {
        Ok(self.db.execute(
            "INSERT OR IGNORE INTO vault_ack(replica,object) VALUES (?1,?2)",
            params![&target[..], &hash[..]],
        )?)
    }

    fn require_replicable(&self, expected: Head) -> Result<()> {
        capture::require_complete(&self.db)?;
        if state(&self.db)? != Some((expected, true)) {
            return Err(VaultError::Checkpoint.into());
        }
        // A restored journal can contain authenticated objects without a
        // publication queue. Never report such a head as replicated.
        let queued = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM vault_outbox WHERE hash=?1)
                AND NOT EXISTS(SELECT 1 FROM vault_objects obj WHERE NOT EXISTS
                               (SELECT 1 FROM vault_outbox pending WHERE pending.hash=obj.hash))",
            [&expected.hash[..]],
            |row| row.get::<_, bool>(0),
        )?;
        if !queued {
            return Err(VaultError::Checkpoint.into());
        }
        Ok(())
    }

    fn queued_for(&self, replica: &Digest) -> Result<i64> {
        Ok(self.db.query_row(
            "SELECT count(*) FROM vault_outbox outbox WHERE NOT EXISTS
              (SELECT 1 FROM vault_ack ack WHERE ack.object=outbox.hash AND ack.replica=?1)",
            [&replica[..]],
            |row| row.get(0),
        )?)
    }

    /// Use the selected head only if it matches an independently trusted
    /// checkpoint and extends the persisted local floor. Authenticated
    /// ciphertext recovered from mirrors remains available after reopen.
    pub fn restore(
        &mut self,
        advertised: Head,
        trusted: Head,
        mirrors: &[&dyn Mirror],
    ) -> Result<Archive> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        capture::require_complete(&tx)?;
        let floor = state(&tx)?.map(|(head, _)| head);
        let checked = Mirrors {
            db: &tx,
            remote: mirrors,
            error: OnceCell::new(),
        };
        let archive = self
            .vault
            .restore_extending(advertised, trusted, floor, &[&checked]);
        if let Some(error) = checked.error.into_inner() {
            return Err(error);
        }
        let archive = archive?;
        set_head(&tx, trusted, archive.missing.is_empty())?;
        tx.commit()?;
        Ok(archive)
    }
}
