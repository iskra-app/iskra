use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use iskra_x_core::{
    accounts::{Digest, digest, random},
    media::{AttachmentError, CHUNK_BYTES, ChunkStore, Manifest},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use zeroize::Zeroizing;

use crate::{SdkError, storage::apply_key};

const STORED_CHUNK_MAX: usize = CHUNK_BYTES + 16;
const MAX_MANIFEST_RECORD: usize = 200 * 1024;
const JOB_APPLICATION_ID: u32 = u32::from_be_bytes(*b"IXMJ");

/// Scratch storage for immutable native attachment ciphertext. Its files never
/// contain the manifest or file key.
pub struct AttachmentStore {
    directory: PathBuf,
}

impl AttachmentStore {
    pub fn open(path: &Path) -> io::Result<Self> {
        fs::create_dir_all(path)?;
        Ok(Self {
            directory: path.to_owned(),
        })
    }

    fn path(&self, hash: &Digest) -> PathBuf {
        self.directory.join(hex::encode(hash))
    }

    fn temporary(&self) -> io::Result<PathBuf> {
        let token = random::<16>().map_err(io::Error::other)?;
        Ok(self.directory.join(format!(".{}", hex::encode(token))))
    }
}

impl ChunkStore for AttachmentStore {
    fn put(&mut self, hash: Digest, ciphertext: &[u8]) -> io::Result<()> {
        if ciphertext.len() > STORED_CHUNK_MAX || digest(ciphertext) != hash {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid ciphertext address",
            ));
        }
        let destination = self.path(&hash);
        let temporary = self.temporary()?;
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&temporary)?;
        let result = (|| {
            file.write_all(ciphertext)?;
            file.sync_all()?;
            match fs::hard_link(&temporary, &destination) {
                Ok(()) => File::open(&self.directory)?.sync_all(),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    if self.get(&hash, ciphertext.len())?.as_deref() == Some(ciphertext) {
                        Ok(())
                    } else {
                        Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "ciphertext address collision or corruption",
                        ))
                    }
                }
                Err(error) => Err(error),
            }
        })();
        let cleanup = fs::remove_file(&temporary);
        result.and(cleanup)
    }

    fn get(&self, hash: &Digest, length: usize) -> io::Result<Option<Vec<u8>>> {
        let mut buffer = Vec::new();
        let found = self.read_into(hash, length, &mut buffer)?;
        Ok(found.then_some(buffer))
    }

    fn read_into(&self, hash: &Digest, length: usize, buffer: &mut Vec<u8>) -> io::Result<bool> {
        buffer.clear();
        if length > STORED_CHUNK_MAX {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "ciphertext bound",
            ));
        }
        let file = match File::open(self.path(hash)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        buffer.reserve_exact(length + 1);
        file.take(length as u64 + 1).read_to_end(buffer)?;
        if buffer.len() > length || digest(buffer) != *hash {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid stored ciphertext",
            ));
        }
        Ok(true)
    }
}

/// Local SQLCipher journal for manifests awaiting transfer. Open with a
/// storage key scoped to the current account and its attachment cache.
pub struct AttachmentJobs {
    db: Connection,
}

impl AttachmentJobs {
    pub fn open(path: &Path, key: &Digest) -> Result<Self, SdkError> {
        let mut db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_millis(150))?;
        apply_key(&db, key)?;
        db.execute_batch(
            "PRAGMA locking_mode=EXCLUSIVE; PRAGMA temp_store=MEMORY; PRAGMA synchronous=FULL;",
        )?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: u32 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        let application: u32 = tx.pragma_query_value(None, "application_id", |row| row.get(0))?;
        match (application, version) {
            (0, 0) => {
                tx.execute_batch(
                    "CREATE TABLE attachment_jobs (
                       operation BLOB PRIMARY KEY CHECK(length(operation)=32),
                       manifest BLOB NOT NULL
                     ) STRICT;",
                )?;
                tx.pragma_update(None, "application_id", JOB_APPLICATION_ID)?;
                tx.pragma_update(None, "user_version", 1)?;
            }
            (JOB_APPLICATION_ID, 1) => {}
            _ => return Err(SdkError::StorageVersion),
        }
        tx.commit()?;
        Ok(Self { db })
    }

    /// Remember the exact manifest before exposing a transfer to the network.
    /// An operation cannot be reused for another attachment or its new key.
    pub fn remember(&mut self, operation: Digest, manifest: &Manifest) -> Result<(), SdkError> {
        if operation == [0; 32] || manifest.validated_addresses().is_err() {
            return Err(SdkError::InvalidRequest);
        }
        let bytes = Zeroizing::new(serde_json::to_vec(manifest).map_err(|_| SdkError::Storage)?);
        if bytes.len() > MAX_MANIFEST_RECORD {
            return Err(SdkError::Storage);
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let inserted = tx.execute(
            "INSERT OR IGNORE INTO attachment_jobs(operation,manifest) VALUES(?1,?2)",
            params![&operation[..], bytes.as_slice()],
        )?;
        if inserted == 0 {
            let existing = Zeroizing::new(tx.query_row(
                "SELECT manifest FROM attachment_jobs WHERE operation=?1",
                [&operation[..]],
                |row| row.get::<_, Vec<u8>>(0),
            )?);
            if *existing != *bytes {
                return Err(SdkError::OperationConflict);
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn load(&self, operation: Digest) -> Result<Option<Manifest>, SdkError> {
        let bytes = self
            .db
            .query_row(
                "SELECT CASE WHEN length(manifest)<=?2 THEN manifest END
                     FROM attachment_jobs WHERE operation=?1",
                params![&operation[..], MAX_MANIFEST_RECORD as i64],
                |row| row.get::<_, Option<Vec<u8>>>(0),
            )
            .optional()?;
        let Some(bytes) = bytes else { return Ok(None) };
        let bytes = bytes.ok_or(SdkError::Storage)?;
        let manifest: Manifest =
            serde_json::from_slice(&Zeroizing::new(bytes)).map_err(|_| SdkError::Storage)?;
        if manifest.validated_addresses().is_err() {
            return Err(SdkError::Storage);
        }
        Ok(Some(manifest))
    }

    pub fn finish(&mut self, operation: Digest) -> Result<bool, SdkError> {
        Ok(self.db.execute(
            "DELETE FROM attachment_jobs WHERE operation=?1",
            [&operation[..]],
        )? == 1)
    }
}

/// The transport adapter only sees sealed blobs. Existing means the expected
/// SHA address and size match. An upload succeeds only when its descriptor
/// echoes the requested hash and size.
pub trait BlobUploads {
    fn present(&mut self, hash: &Digest, length: usize) -> io::Result<bool>;
    fn upload(&mut self, hash: Digest, ciphertext: &[u8]) -> io::Result<(Digest, usize)>;
}

pub fn publish(
    manifest: &Manifest,
    storage: &AttachmentStore,
    remote: &mut impl BlobUploads,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), AttachmentError> {
    let mut ciphertext = Vec::new();
    for (index, &hash) in manifest.validated_addresses()?.enumerate() {
        if cancelled() {
            return Err(AttachmentError::Cancelled);
        }
        let length = manifest.ciphertext_len(index)?;
        if !storage.read_into(&hash, length, &mut ciphertext)? {
            return Err(AttachmentError::Missing);
        }
        if ciphertext.len() != length {
            return Err(AttachmentError::Integrity);
        }
        if remote.present(&hash, length)? {
            continue;
        }
        let descriptor = remote.upload(hash, &ciphertext)?;
        if descriptor != (hash, length) {
            return Err(AttachmentError::Integrity);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, collections::BTreeMap};

    use super::*;

    #[derive(Default)]
    struct Server {
        received: BTreeMap<Digest, usize>,
        uploads: usize,
    }

    impl BlobUploads for Server {
        fn present(&mut self, hash: &Digest, length: usize) -> io::Result<bool> {
            Ok(self.received.get(hash) == Some(&length))
        }

        fn upload(&mut self, hash: Digest, ciphertext: &[u8]) -> io::Result<(Digest, usize)> {
            self.uploads += 1;
            self.received.insert(hash, ciphertext.len());
            Ok((hash, ciphertext.len()))
        }
    }

    #[test]
    fn upload_resumes_from_immutable_ciphertext_on_disk() {
        let folder = tempfile::tempdir().unwrap();
        let mut store = AttachmentStore::open(folder.path()).unwrap();
        let size = CHUNK_BYTES as u64 + 1;
        let manifest = Manifest::prepare(
            io::repeat(23).take(size),
            [8; 32],
            size,
            &mut store,
            &|| false,
        )
        .unwrap();
        let mut server = Server::default();
        let operations = Cell::new(0);
        let cancelled = || {
            operations.set(operations.get() + 1);
            operations.get() == 2
        };
        assert!(matches!(
            publish(&manifest, &store, &mut server, &cancelled),
            Err(AttachmentError::Cancelled)
        ));
        assert_eq!(server.uploads, 1);
        drop(store);
        let reopened = AttachmentStore::open(folder.path()).unwrap();
        publish(&manifest, &reopened, &mut server, &|| false).unwrap();
        assert_eq!(server.uploads, 2);
        publish(&manifest, &reopened, &mut server, &|| false).unwrap();
        assert_eq!(server.uploads, 2);
    }

    #[test]
    fn invalid_manifest_size_stops_before_publishing_a_chunk() {
        let folder = tempfile::tempdir().unwrap();
        let mut store = AttachmentStore::open(folder.path()).unwrap();
        let manifest = Manifest::prepare(&b"foo"[..], [8; 32], 3, &mut store, &|| false).unwrap();
        let mut serialized = serde_json::to_value(manifest).unwrap();
        serialized["context"]["size"] = 4.into();
        let manifest: Manifest = serde_json::from_value(serialized).unwrap();
        let mut server = Server::default();
        assert!(matches!(
            publish(&manifest, &store, &mut server, &|| false),
            Err(AttachmentError::Integrity)
        ));
        assert_eq!(server.uploads, 0);
    }

    #[test]
    #[ignore = "writes 10 GB of temporary encrypted data; run explicitly in release"]
    fn maximum_attachment_streams_and_resumes_after_reopen() {
        use iskra_x_core::{Profile, media::MAX_ATTACHMENT_BYTES};

        struct VerifyFill(u64);
        impl Write for VerifyFill {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                assert!(data.iter().all(|&byte| byte == 23));
                self.0 += data.len() as u64;
                Ok(data.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let folder = tempfile::tempdir().unwrap();
        let mut store = AttachmentStore::open(folder.path()).unwrap();
        let group = [8; 32];
        let size = MAX_ATTACHMENT_BYTES;
        let manifest =
            Manifest::prepare(io::repeat(23).take(size), group, size, &mut store, &|| {
                false
            })
            .unwrap();
        let chunks = manifest.addresses().len();
        assert_eq!(chunks as u64, size.div_ceil(CHUNK_BYTES as u64));

        let mut server = Server::default();
        let halfway = chunks / 2;
        let operations = Cell::new(0);
        assert!(matches!(
            publish(&manifest, &store, &mut server, &|| {
                operations.set(operations.get() + 1);
                operations.get() > halfway
            }),
            Err(AttachmentError::Cancelled)
        ));
        assert_eq!(server.uploads, halfway);
        drop(store);

        let reopened = AttachmentStore::open(folder.path()).unwrap();
        publish(&manifest, &reopened, &mut server, &|| false).unwrap();
        assert_eq!(server.uploads, chunks);
        assert_eq!(
            server.received.values().map(|&len| len as u64).sum::<u64>(),
            size + 16 * chunks as u64
        );

        let mut restored = VerifyFill(0);
        manifest
            .restore(Profile::Native, group, &reopened, &mut restored, &|| false)
            .unwrap();
        assert_eq!(restored.0, size);
    }
}
