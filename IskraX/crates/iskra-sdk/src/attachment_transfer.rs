//! Rust-only preparation and installation of authenticated MLS media.
//! The journal lives inside the account's existing local erasure scope.

use std::{io, path::Path, time::Duration};

use iskra_x_core::{
    Profile,
    accounts::{Digest, digest},
    attachment_message::{
        AttachmentMessage, AttachmentMessageError, MAX_DESCRIPTOR_BYTES, MAX_MLS_ATTACHMENT_BYTES,
    },
    media::AttachmentError,
    messages::{ConversationId, EventId},
    native_mls::group::MemberIdentity,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use zeroize::Zeroizing;

use crate::{
    SdkError,
    account_api::with_selected_native,
    attachment_store::{AttachmentJobs, AttachmentStore, BlobUploads, publish},
    blossom::Blossom,
    storage::apply_key,
};

const APPLICATION: u32 = u32::from_be_bytes(*b"IXAC");
const MAX_MIRRORS: usize = 4;
type Result<T> = std::result::Result<T, SdkError>;

pub struct AttachmentTransfers {
    account: u64,
    member: MemberIdentity,
    db: Connection,
}

pub(crate) struct InstalledAttachment {
    pub(crate) operation: Digest,
    pub(crate) filename: String,
}

struct Pending {
    message: AttachmentMessage,
    sealed: Vec<u8>,
}

impl AttachmentTransfers {
    /// Use a protected SQLite path with the same account and key lifecycle
    /// as the local attachment jobs. The journal binds to the selected Device.
    pub fn open(account: u64, path: &Path, key: &Digest) -> Result<Self> {
        if key == &[0; 32] {
            return Err(SdkError::InvalidRequest);
        }
        let member = current(account)?;
        let mut db = Connection::open(path)?;
        db.busy_timeout(Duration::from_millis(150))?;
        apply_key(&db, key)?;
        db.execute_batch(
            "PRAGMA locking_mode=EXCLUSIVE; PRAGMA temp_store=MEMORY;
             PRAGMA synchronous=FULL; PRAGMA secure_delete=ON;",
        )?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let application: u32 = tx.pragma_query_value(None, "application_id", |row| row.get(0))?;
        let version: u32 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        match (application, version) {
            (0, 0) => {
                tx.execute_batch(
                    "CREATE TABLE capsule_scope (
                       slot INTEGER PRIMARY KEY CHECK(slot=1),
                       account BLOB NOT NULL CHECK(length(account)=32),
                       device BLOB NOT NULL CHECK(length(device)=32)
                     ) STRICT;
                     CREATE TABLE capsule_outbox (
                       operation BLOB PRIMARY KEY CHECK(length(operation)=32),
                       room BLOB NOT NULL CHECK(length(room)=32),
                       source BLOB NOT NULL CHECK(length(source)=32),
                       message BLOB NOT NULL,
                       descriptor BLOB NOT NULL,
                       uploaded INTEGER NOT NULL DEFAULT 0 CHECK(uploaded IN (0,1))
                     ) STRICT;
                     CREATE TABLE capsule_installed (
                       operation BLOB PRIMARY KEY CHECK(length(operation)=32),
                       descriptor BLOB NOT NULL CHECK(length(descriptor)=32)
                     ) STRICT;",
                )?;
                tx.pragma_update(None, "application_id", APPLICATION)?;
                tx.pragma_update(None, "user_version", 1)?;
                tx.execute(
                    "INSERT INTO capsule_scope VALUES(1,?1,?2)",
                    params![&member.account[..], &member.device[..]],
                )?;
            }
            (APPLICATION, 1) => {}
            _ => return Err(SdkError::StorageVersion),
        }
        let scope: (Digest, Digest) = tx.query_row(
            "SELECT account,device FROM capsule_scope WHERE slot=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if scope != (member.account, member.device) {
            return Err(SdkError::Policy);
        }
        tx.commit()?;
        Ok(Self {
            account,
            member,
            db,
        })
    }

    /// Stage the exact descriptor before network I/O; emit its MLS capsule
    /// only once both it and all referenced chunks exist at the selected origin.
    pub(crate) fn publish_with_sticker(
        &mut self,
        request: AttachmentUpload<'_>,
        remote: &mut Blossom,
        cancelled: &dyn Fn() -> bool,
        sticker: bool,
    ) -> Result<AttachmentMessage> {
        self.check()?;
        if request.operation == [0; 32] || request.room.0 == [0; 32] {
            return Err(SdkError::InvalidRequest);
        }
        let manifest = request
            .jobs
            .load(request.operation)?
            .ok_or(SdkError::InvalidRequest)?;
        manifest
            .validate_context(Profile::Native, request.room.0)
            .map_err(map_attachment)?;
        let pending = self.stage(
            request.operation,
            request.room,
            request.filename,
            &manifest,
            sticker,
        )?;
        let stopped = || cancelled() || self.check().is_err();
        let mut remote = CheckedUploads {
            remote,
            stopped: &stopped,
        };
        if let Err(error) = publish(&manifest, request.ciphertext, &mut remote, &stopped) {
            checkpoint(&stopped)?;
            return Err(map_attachment(error));
        }
        let blob = pending.message.blob();
        let hash = blob.sha256();
        if !remote
            .present(&hash, blob.size())
            .map_err(|error| map_io(error, &stopped))?
        {
            let accepted = remote
                .upload(hash, &pending.sealed)
                .map_err(|error| map_io(error, &stopped))?;
            if accepted != (hash, blob.size()) {
                return Err(SdkError::Mls);
            }
        }
        checkpoint(&stopped)?;
        self.db.execute(
            "UPDATE capsule_outbox SET uploaded=1 WHERE operation=?1",
            [&request.operation[..]],
        )?;
        Ok(pending.message)
    }

    pub(crate) fn ready_message(
        &self,
        operation: Digest,
        room: ConversationId,
    ) -> Result<AttachmentMessage> {
        self.check()?;
        let stored = self
            .db
            .query_row(
                "SELECT CASE WHEN length(message)<=?3 THEN message END
             FROM capsule_outbox WHERE operation=?1 AND room=?2 AND uploaded=1",
                params![&operation[..], &room.0[..], MAX_MLS_ATTACHMENT_BYTES as i64],
                |row| row.get::<_, Option<Vec<u8>>>(0),
            )
            .optional()?
            .flatten()
            .ok_or(SdkError::Policy)?;
        AttachmentMessage::decode_mls(&Zeroizing::new(stored)).map_err(|_| SdkError::Storage)
    }

    fn stage(
        &mut self,
        operation: Digest,
        room: ConversationId,
        filename: &str,
        manifest: &iskra_x_core::media::Manifest,
        sticker: bool,
    ) -> Result<Pending> {
        let source = Zeroizing::new(serde_json::to_vec(manifest).map_err(|_| SdkError::Storage)?);
        let source = digest(&source);
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let prior = tx
            .query_row(
                "SELECT room,source,CASE WHEN length(message)<=?2 THEN message END,
             CASE WHEN length(descriptor)<=?3 THEN descriptor END
             FROM capsule_outbox WHERE operation=?1",
                params![
                    &operation[..],
                    MAX_MLS_ATTACHMENT_BYTES as i64,
                    MAX_DESCRIPTOR_BYTES as i64
                ],
                |row| {
                    Ok((
                        row.get::<_, Digest>(0)?,
                        row.get::<_, Digest>(1)?,
                        row.get::<_, Option<Vec<u8>>>(2)?,
                        row.get::<_, Option<Vec<u8>>>(3)?,
                    ))
                },
            )
            .optional()?;
        if let Some((saved_room, saved_source, message, sealed)) = prior {
            let bytes = Zeroizing::new(message.ok_or(SdkError::Storage)?);
            let message = AttachmentMessage::decode_mls(&bytes).map_err(|_| SdkError::Storage)?;
            if saved_room != room.0
                || saved_source != source
                || message.display().filename != filename
                || message.display().sticker != sticker
            {
                return Err(SdkError::OperationConflict);
            }
            let sealed = sealed.ok_or(SdkError::Storage)?;
            let blob = message.blob();
            if blob.sha256() != digest(&sealed) || blob.size() != sealed.len() {
                return Err(SdkError::Storage);
            }
            return Ok(Pending { message, sealed });
        }
        let (message, sealed) =
            AttachmentMessage::stage_with_sticker(manifest, room, filename.to_owned(), sticker)
                .map_err(map_message)?;
        let bytes = message.encode_for_mls().map_err(map_message)?;
        tx.execute(
            "INSERT INTO capsule_outbox(operation,room,source,message,descriptor) VALUES(?1,?2,?3,?4,?5)",
            params![
                &operation[..],
                &room.0[..],
                &source[..],
                bytes.as_slice(),
                sealed
            ],
        )?;
        tx.commit()?;
        Ok(Pending { message, sealed })
    }

    /// Install a capsule from the visible authenticated group row. The
    /// caller chooses the explicitly trusted TLS routes for the descriptor.
    pub(crate) fn install_message(
        &mut self,
        proof: &GroupAttachment,
        jobs: &mut AttachmentJobs,
        mirrors: &[Blossom],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<InstalledAttachment> {
        self.check()?;
        if proof.member != self.member {
            return Err(SdkError::Policy);
        }
        if mirrors.len() > MAX_MIRRORS || !crate::blossom::uniform_routes(mirrors) {
            return Err(SdkError::InvalidRequest);
        }
        let stopped = || cancelled() || self.check().is_err();
        checkpoint(&stopped)?;
        let room = proof.room;
        let operation = proof.operation;
        let message = &proof.message;
        let blob = message.blob();
        let hash = blob.sha256();
        let display = message.display();
        let installed = InstalledAttachment {
            operation,
            filename: display.filename.to_owned(),
        };
        let previous = self
            .db
            .query_row(
                "SELECT descriptor FROM capsule_installed WHERE operation=?1",
                [&operation[..]],
                |row| row.get::<_, Digest>(0),
            )
            .optional()?;
        if previous.is_some_and(|previous| previous != hash) {
            return Err(SdkError::OperationConflict);
        }
        if previous.is_some()
            && let Some(local) = jobs.load(operation)?
        {
            local
                .validate_context(Profile::Native, room.0)
                .map_err(map_attachment)?;
            if local.plaintext_len() != display.bytes {
                return Err(SdkError::Storage);
            }
            return Ok(installed);
        }
        let sealed = fetch(mirrors, hash, blob.size(), &stopped)?;
        let manifest = message
            .open_descriptor(room, &sealed)
            .map_err(map_message)?;
        checkpoint(&stopped)?;
        // Both writes are replay-safe. If a crash separates them, the exact
        // authenticated capsule can repeat installation without a new key.
        jobs.remember(operation, &manifest)?;
        self.db.execute(
            "INSERT OR IGNORE INTO capsule_installed VALUES(?1,?2)",
            params![&operation[..], &hash[..]],
        )?;
        Ok(installed)
    }

    fn check(&self) -> Result<()> {
        if current(self.account)? == self.member {
            Ok(())
        } else {
            Err(SdkError::Policy)
        }
    }
}

pub(crate) struct GroupAttachment {
    room: ConversationId,
    operation: Digest,
    member: MemberIdentity,
    message: AttachmentMessage,
}

impl GroupAttachment {
    pub(crate) fn from_visible_group_message(
        room: ConversationId,
        id: EventId,
        member: MemberIdentity,
        message: AttachmentMessage,
    ) -> Self {
        let mut identity = b"Iskra X native attachment event v1\0".to_vec();
        identity.extend_from_slice(&room.0);
        identity.extend_from_slice(&id.0);
        Self {
            room,
            operation: digest(&identity),
            member,
            message,
        }
    }

    pub(crate) fn display(&self) -> iskra_x_core::attachment_message::AttachmentDisplay<'_> {
        self.message.display()
    }
}

pub struct AttachmentUpload<'a> {
    pub room: ConversationId,
    pub operation: Digest,
    pub filename: &'a str,
    pub jobs: &'a AttachmentJobs,
    pub ciphertext: &'a AttachmentStore,
}

struct CheckedUploads<'a> {
    remote: &'a mut Blossom,
    stopped: &'a dyn Fn() -> bool,
}

impl BlobUploads for CheckedUploads<'_> {
    fn present(&mut self, hash: &Digest, size: usize) -> io::Result<bool> {
        if (self.stopped)() {
            return Err(io::Error::other("attachment cancelled"));
        }
        self.remote.present(hash, size)
    }

    fn upload(&mut self, hash: Digest, bytes: &[u8]) -> io::Result<(Digest, usize)> {
        if (self.stopped)() {
            return Err(io::Error::other("attachment cancelled"));
        }
        self.remote.upload(hash, bytes)
    }
}

fn current(account: u64) -> Result<MemberIdentity> {
    with_selected_native(account, |identity| -> Result<_> {
        let checkpoint = identity
            .ledger
            .state()
            .map_err(|_| SdkError::Policy)?
            .checkpoint;
        let device = identity
            .device
            .public_key()
            .fingerprint(b"device-id")
            .map_err(|_| SdkError::Policy)?;
        Ok(MemberIdentity {
            account: checkpoint.account,
            device,
        })
    })
    .map_err(|_| SdkError::Policy)?
}

fn fetch(
    mirrors: &[Blossom],
    hash: Digest,
    size: usize,
    stopped: &dyn Fn() -> bool,
) -> Result<Vec<u8>> {
    if size > MAX_DESCRIPTOR_BYTES || mirrors.is_empty() {
        return Err(SdkError::InvalidRequest);
    }
    let mut buffer = Vec::new();
    let mut error = SdkError::Storage;
    for mirror in mirrors {
        checkpoint(stopped)?;
        match mirror.read_address(&hash, size, &mut buffer) {
            Ok(true) if buffer.len() == size && digest(&buffer) == hash => return Ok(buffer),
            Ok(true) => error = SdkError::Mls,
            Ok(false) => {}
            Err(failure) => error = map_io(failure, stopped),
        }
    }
    Err(error)
}

fn checkpoint(stopped: &dyn Fn() -> bool) -> Result<()> {
    if stopped() {
        Err(SdkError::Cancelled)
    } else {
        Ok(())
    }
}

fn map_io(error: io::Error, stopped: &dyn Fn() -> bool) -> SdkError {
    if stopped() {
        SdkError::Cancelled
    } else if error.kind() == io::ErrorKind::InvalidData {
        SdkError::Mls
    } else {
        SdkError::Storage
    }
}

fn map_message(error: AttachmentMessageError) -> SdkError {
    match error {
        AttachmentMessageError::Format => SdkError::InvalidRequest,
        AttachmentMessageError::Integrity => SdkError::Mls,
        AttachmentMessageError::Attachment(error) => map_attachment(error),
    }
}

fn map_attachment(error: AttachmentError) -> SdkError {
    match error {
        AttachmentError::Format => SdkError::InvalidRequest,
        AttachmentError::Integrity => SdkError::Mls,
        AttachmentError::Cancelled => SdkError::Cancelled,
        AttachmentError::Missing | AttachmentError::Io(_) => SdkError::Storage,
    }
}
