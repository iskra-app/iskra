//! Account-scoped native attachment ABI. Blossom receives ciphertext chunks
//! only. The host supplies explicit pinned routes and its descriptor secret.

use std::{
    collections::BTreeMap,
    ffi::{CStr, CString, c_char},
    fs::{self, DirBuilder, File, OpenOptions},
    io,
    net::SocketAddr,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use iskra_x_core::{
    Profile,
    accounts::{
        Digest,
        delivery::{MAX_DELIVERY_BYTES, open_group_payload, seal_group_payload},
        digest, random,
    },
    attachment_message::AttachmentMessage,
    media::{AttachmentError, Manifest},
    messages::{ConversationId, EventId},
    native_mls::group::MemberIdentity,
};
use nostr::prelude::{Keys, SecretKey};
use rusqlite::{Connection, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::{
    PrivateProxy, SdkError,
    account_api::with_selected_native,
    attachment_store::{AttachmentJobs, AttachmentStore, BlobUploads, publish},
    attachment_transfer::{AttachmentTransfers, AttachmentUpload},
    blossom::{Blossom, UploadEndpoint, fetch_to_cache, uniform_routes},
    group_workspace_api::{MediaWorkspace, VaultWorkspace, with_visible_attachment},
    storage::apply_key,
};

const MAX_REQUEST: usize = 320 * 1024;
const MAX_ROUTE_COUNT: usize = 4;
const SCOPE_ID: u32 = u32::from_be_bytes(*b"IXAX");
type Result<T> = std::result::Result<T, SdkError>;

#[derive(Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Prepare {
        operation: String,
        room: String,
        source: PathBuf,
    },
    Upload {
        operation: String,
        room: String,
        route: Route,
    },
    Restore {
        operation: String,
        room: String,
        routes: Vec<Route>,
        filename: String,
    },
    PublishMls {
        group_handle: Option<u64>,
        operation: String,
        room: String,
        filename: String,
        #[serde(default)]
        sticker: bool,
        route: Route,
    },
    RestoreMls {
        group_handle: u64,
        room: String,
        event_id: String,
        routes: Vec<Route>,
        #[serde(default)]
        temporary: bool,
    },
    Status {
        operation: String,
        room: String,
    },
}

#[derive(Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
enum DescriptorRequest {
    Seal {
        operation: String,
        room: String,
    },
    Import {
        operation: String,
        room: String,
        descriptor: String,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Route {
    origin: String,
    address: Option<SocketAddr>,
    proxy: Option<ProxyInput>,
    certificate: String,
    upload: Upload,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ProxyInput {
    Socks5 { address: SocketAddr },
    HttpConnect { address: SocketAddr },
}

impl From<ProxyInput> for PrivateProxy {
    fn from(value: ProxyInput) -> Self {
        match value {
            ProxyInput::Socks5 { address } => Self::Socks5(address),
            ProxyInput::HttpConnect { address } => Self::HttpConnect(address),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Upload {
    Bud02,
    Bud13,
}

impl Route {
    fn connector(&self, keys: Keys, inherited: Option<PrivateProxy>) -> Result<Blossom> {
        let configured = self.proxy.map(PrivateProxy::from);
        if inherited.is_some_and(|proxy| {
            self.address.is_some() || configured.is_some_and(|candidate| candidate != proxy)
        }) {
            return Err(SdkError::Policy);
        }
        if self.certificate.len() > 22_000 {
            return Err(SdkError::InvalidRequest);
        }
        let certificate = STANDARD
            .decode(&self.certificate)
            .map_err(|_| SdkError::InvalidRequest)?;
        let endpoint = match self.upload {
            Upload::Bud02 => UploadEndpoint::Bud02,
            Upload::Bud13 => UploadEndpoint::Bud13,
        };
        match (self.address, inherited.or(configured)) {
            (Some(address), None) => {
                Blossom::resolved(&self.origin, address, &certificate, keys, endpoint)
            }
            (None, Some(proxy)) => {
                Blossom::proxied(&self.origin, proxy, &certificate, keys, endpoint)
            }
            _ => return Err(SdkError::InvalidRequest),
        }
        .map_err(|_| SdkError::InvalidRequest)
    }
}

struct Workspace {
    jobs: AttachmentJobs,
    mls_jobs: AttachmentJobs,
    transfers: AttachmentTransfers,
    scope_db: Connection,
    cache: AttachmentStore,
    exports: PathBuf,
    keys: Keys,
}

struct Session {
    account: u64,
    member: MemberIdentity,
    group: Option<BoundGroup>,
    closed: AtomicBool,
    workspace: Mutex<Workspace>,
}

struct BoundGroup {
    handle: u64,
    workspace: VaultWorkspace,
}

type SessionMap = BTreeMap<u64, Arc<Session>>;
static SESSIONS: LazyLock<Mutex<SessionMap>> = LazyLock::new(|| Mutex::new(BTreeMap::new()));
static NEXT: AtomicU64 = AtomicU64::new(1);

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

impl Session {
    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
            || self
                .group
                .as_ref()
                .is_some_and(|group| group.workspace.closed())
    }

    fn group_handle(&self) -> Option<u64> {
        self.group.as_ref().map(|group| group.handle)
    }

    fn check(&self) -> Result<()> {
        if self.is_closed() {
            return Err(SdkError::Cancelled);
        }
        if current(self.account)? != self.member {
            return Err(SdkError::Policy);
        }
        Ok(())
    }

    fn cancelled(&self) -> bool {
        self.check().is_err()
    }

    fn with_transport<R>(
        &self,
        requested: Option<u64>,
        room: Digest,
        require_group: bool,
        operation: impl FnOnce(Option<PrivateProxy>, &dyn Fn() -> bool) -> Result<R>,
    ) -> Result<R> {
        let bound = self.group_handle();
        if matches!((bound, requested), (Some(bound), Some(handle)) if bound != handle) {
            return Err(SdkError::Policy);
        }
        let handle = bound.or(requested);
        if !require_group && handle.is_none() {
            return operation(None, &|| self.cancelled());
        }
        let workspace = MediaWorkspace::open(self.account, handle)?;
        workspace.with_transport(ConversationId(room), self.member, |transport, closed| {
            let cancelled = || closed() || self.cancelled();
            operation(transport.proxy(), &cancelled)
        })
    }
}

impl Workspace {
    fn open(account: u64, root: &Path, key: &Digest, member: MemberIdentity) -> Result<Self> {
        if !root.is_absolute() || key == &[0; 32] {
            return Err(SdkError::InvalidRequest);
        }
        private_directory(root)?;
        let root = root.canonicalize().map_err(storage)?;
        let cache_dir = root.join("ciphertext");
        let exports = root.join("verified-exports");
        private_directory(&cache_dir)?;
        private_directory(&exports)?;
        let scope_path = root.join("scope.sqlite3");
        let jobs_path = root.join("jobs.sqlite3");
        private_db_file(&scope_path)?;
        private_db_file(&jobs_path)?;
        let mls_jobs_path = root.join("mls-jobs.sqlite3");
        let transfers_path = root.join("mls-transfer.sqlite3");
        private_db_file(&mls_jobs_path)?;
        private_db_file(&transfers_path)?;
        let mut scope_db = Connection::open(scope_path)?;
        scope_db.busy_timeout(std::time::Duration::from_millis(150))?;
        apply_key(&scope_db, key)?;
        scope_db.execute_batch(
            "PRAGMA locking_mode=EXCLUSIVE; PRAGMA temp_store=MEMORY;
             PRAGMA synchronous=FULL; PRAGMA secure_delete=ON;",
        )?;
        let tx = scope_db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let application: u32 = tx.pragma_query_value(None, "application_id", |row| row.get(0))?;
        let version: u32 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        match (application, version) {
            (0, 0) => {
                tx.execute_batch(
                    "CREATE TABLE attachment_scope (
                        slot INTEGER PRIMARY KEY CHECK(slot=1),
                        account BLOB NOT NULL CHECK(length(account)=32),
                        device BLOB NOT NULL CHECK(length(device)=32),
                        blossom BLOB NOT NULL CHECK(length(blossom)=32)
                     ) STRICT;
                     CREATE TABLE attachment_published (
                        operation BLOB PRIMARY KEY CHECK(length(operation)=32),
                        room BLOB NOT NULL CHECK(length(room)=32)
                     ) STRICT;",
                )?;
                tx.pragma_update(None, "application_id", SCOPE_ID)?;
                tx.pragma_update(None, "user_version", 1)?;
                let keys = Keys::generate();
                tx.execute(
                    "INSERT INTO attachment_scope VALUES(1,?1,?2,?3)",
                    params![
                        &member.account[..],
                        &member.device[..],
                        keys.secret_key().as_secret_bytes()
                    ],
                )?;
            }
            (SCOPE_ID, 1) => {}
            _ => return Err(SdkError::StorageVersion),
        }
        let (bound, device, key_bytes): (Digest, Digest, Vec<u8>) = tx.query_row(
            "SELECT account,device,blossom FROM attachment_scope WHERE slot=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        let key_bytes = Zeroizing::new(key_bytes);
        if (bound, device) != (member.account, member.device) {
            return Err(SdkError::Policy);
        }
        let keys = Keys::new(SecretKey::from_slice(&key_bytes).map_err(|_| SdkError::Storage)?);
        tx.commit()?;
        let jobs = AttachmentJobs::open(&jobs_path, key)?;
        let mls_jobs = AttachmentJobs::open(&mls_jobs_path, key)?;
        let transfers = AttachmentTransfers::open(account, &transfers_path, key)?;
        let cache = AttachmentStore::open(&cache_dir).map_err(storage)?;
        purge_pending_exports(&exports)?;
        Ok(Self {
            jobs,
            mls_jobs,
            transfers,
            scope_db,
            cache,
            exports,
            keys,
        })
    }

    fn load(&self, operation: Digest, room: Digest) -> Result<Manifest> {
        let manifest = self.jobs.load(operation)?.ok_or(SdkError::InvalidRequest)?;
        manifest
            .validate_context(Profile::Native, room)
            .map_err(attachment)?;
        Ok(manifest)
    }

    fn uploaded(&self, operation: Digest, room: Digest) -> Result<bool> {
        Ok(self.scope_db.query_row(
            "SELECT EXISTS(SELECT 1 FROM attachment_published WHERE operation=?1 AND room=?2)",
            params![&operation[..], &room[..]],
            |row| row.get(0),
        )?)
    }

    fn summary(&self, operation: Digest, room: Digest, manifest: &Manifest) -> Result<Value> {
        Ok(json!({
            "operation": hex::encode(operation),
            "room": hex::encode(room),
            "chunks": manifest.addresses().len(),
            "bytes": manifest.plaintext_len(),
            "uploaded": self.uploaded(operation, room)?,
        }))
    }

    fn execute(&mut self, command: Request, session: &Session) -> Result<Value> {
        let cancelled = || session.cancelled();
        match command {
            Request::Prepare {
                operation,
                room,
                source,
            } => {
                let (operation, room) = ids(&operation, &room)?;
                if let Some(manifest) = self.jobs.load(operation)? {
                    manifest
                        .validate_context(Profile::Native, room)
                        .map_err(attachment)?;
                    let mut summary = self.summary(operation, room, &manifest)?;
                    summary["already_prepared"] = json!(true);
                    return Ok(summary);
                }
                let mut file = regular_source(&source)?;
                let metadata = file.metadata().map_err(storage)?;
                let manifest =
                    Manifest::prepare(&mut file, room, metadata.len(), &mut self.cache, &cancelled)
                        .map_err(attachment)?;
                let actual = file.metadata().map_err(storage)?;
                if actual.len() != metadata.len()
                    || actual.modified().ok() != metadata.modified().ok()
                {
                    return Err(SdkError::OperationConflict);
                }
                session.check()?;
                self.jobs.remember(operation, &manifest)?;
                let mut summary = self.summary(operation, room, &manifest)?;
                summary["already_prepared"] = json!(false);
                Ok(summary)
            }
            Request::Upload {
                operation,
                room,
                route,
            } => {
                let (operation, room) = ids(&operation, &room)?;
                session.with_transport(None, room, false, |proxy, cancelled| {
                    let manifest = self.load(operation, room)?;
                    let mut remote = CheckedUploads {
                        connector: route.connector(self.keys.clone(), proxy)?,
                        cancelled,
                    };
                    if let Err(error) = publish(&manifest, &self.cache, &mut remote, cancelled) {
                        check_selected(session, cancelled)?;
                        return Err(attachment(error));
                    }
                    check_selected(session, cancelled)?;
                    self.scope_db.execute(
                        "INSERT OR IGNORE INTO attachment_published VALUES(?1,?2)",
                        params![&operation[..], &room[..]],
                    )?;
                    self.summary(operation, room, &manifest)
                })
            }
            Request::Restore {
                operation,
                room,
                routes,
                filename,
            } => {
                let (operation, room) = ids(&operation, &room)?;
                session.with_transport(None, room, false, |proxy, cancelled| {
                    let manifest = self.load(operation, room)?;
                    let servers = self.connectors(&routes, proxy)?;
                    self.restore_verified(
                        &manifest,
                        ExportTarget {
                            operation,
                            room,
                            filename: &filename,
                            servers: &servers,
                            mode: ExportMode::Create,
                        },
                        session,
                        cancelled,
                        |temporary, destination| {
                            with_selected_native(session.account, |identity| -> Result<()> {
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
                                if session.is_closed()
                                    || (checkpoint.account, device)
                                        != (session.member.account, session.member.device)
                                {
                                    return Err(SdkError::Cancelled);
                                }
                                commit_export(temporary, destination, ExportMode::Create)
                            })
                            .map_err(|_| SdkError::Policy)?
                        },
                    )
                })
            }
            Request::PublishMls {
                group_handle,
                operation,
                room,
                filename,
                sticker,
                route,
            } => {
                let (operation, room) = ids(&operation, &room)?;
                session.with_transport(group_handle, room, true, |proxy, cancelled| {
                    let mut connector = route.connector(self.keys.clone(), proxy)?;
                    let published = self.transfers.publish_with_sticker(
                        AttachmentUpload {
                            room: ConversationId(room),
                            operation,
                            filename: &filename,
                            jobs: &self.jobs,
                            ciphertext: &self.cache,
                        },
                        &mut connector,
                        cancelled,
                        sticker,
                    )?;
                    check_selected(session, cancelled)?;
                    self.scope_db.execute(
                        "INSERT OR IGNORE INTO attachment_published VALUES(?1,?2)",
                        params![&operation[..], &room[..]],
                    )?;
                    Ok(
                        json!({"operation": hex::encode(operation), "room": hex::encode(room),
                    "attachment": published.metadata(), "ready": true}),
                    )
                })
            }
            Request::RestoreMls {
                group_handle,
                room,
                event_id,
                routes,
                temporary,
            } => {
                let (event, room) = ids(&event_id, &room)?;
                let room_id = ConversationId(room);
                let event = EventId(event);
                session.with_transport(Some(group_handle), room, true, |proxy, cancelled| {
                    let proof =
                        with_visible_attachment(group_handle, session.account, room_id, event, Ok)?;
                    let servers = self.connectors(&routes, proxy)?;
                    let installed = self.transfers.install_message(
                        &proof,
                        &mut self.mls_jobs,
                        &servers,
                        cancelled,
                    )?;
                    let manifest = self
                        .mls_jobs
                        .load(installed.operation)?
                        .ok_or(SdkError::Storage)?;
                    self.restore_verified(
                        &manifest,
                        ExportTarget {
                            operation: if temporary {
                                random::<32>().map_err(|_| SdkError::Mls)?
                            } else {
                                installed.operation
                            },
                            room,
                            filename: &installed.filename,
                            servers: &servers,
                            mode: if temporary {
                                ExportMode::Create
                            } else {
                                ExportMode::Refresh
                            },
                        },
                        session,
                        cancelled,
                        |temporary, destination| {
                            with_visible_attachment(
                                group_handle,
                                session.account,
                                room_id,
                                event,
                                |latest| {
                                    if session.is_closed() || latest.display() != proof.display() {
                                        return Err(SdkError::Cancelled);
                                    }
                                    commit_export(temporary, destination, ExportMode::Refresh)
                                },
                            )
                        },
                    )
                })
            }
            Request::Status { operation, room } => {
                let (operation, room) = ids(&operation, &room)?;
                self.summary(operation, room, &self.load(operation, room)?)
            }
        }
    }

    fn connectors(&self, routes: &[Route], proxy: Option<PrivateProxy>) -> Result<Vec<Blossom>> {
        if routes.len() > MAX_ROUTE_COUNT {
            return Err(SdkError::InvalidRequest);
        }
        let servers = routes
            .iter()
            .map(|route| route.connector(self.keys.clone(), proxy))
            .collect::<Result<Vec<_>>>()?;
        if !uniform_routes(&servers) {
            return Err(SdkError::InvalidRequest);
        }
        Ok(servers)
    }

    fn restore_verified(
        &mut self,
        manifest: &Manifest,
        target: ExportTarget<'_>,
        session: &Session,
        cancelled: &dyn Fn() -> bool,
        authorize_link: impl FnOnce(&Path, &Path) -> Result<()>,
    ) -> Result<Value> {
        if !valid_filename(target.filename) {
            return Err(SdkError::InvalidRequest);
        }
        manifest
            .validate_context(Profile::Native, target.room)
            .map_err(attachment)?;
        let destination = self.exports.join(format!(
            "{}-{}",
            hex::encode(target.operation),
            target.filename
        ));
        if target.mode == ExportMode::Create && destination.exists() {
            return Err(SdkError::OperationConflict);
        }
        if let Err(error) = fetch_to_cache(manifest, &mut self.cache, target.servers, cancelled) {
            check_selected(session, cancelled)?;
            return Err(attachment(error));
        }
        let temporary = self.exports.join(format!(
            ".pending-{}",
            hex::encode(random::<16>().map_err(|_| SdkError::Mls)?),
        ));
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(storage)?;
        let cleanup = PendingExport(temporary);
        manifest
            .restore(
                Profile::Native,
                target.room,
                &self.cache,
                &mut file,
                cancelled,
            )
            .map_err(attachment)?;
        file.sync_all().map_err(storage)?;
        drop(file);
        check_selected(session, cancelled)?;
        authorize_link(&cleanup.0, &destination)?;
        Ok(json!({"path": destination, "bytes": manifest.plaintext_len()}))
    }

    fn descriptor(
        &mut self,
        command: DescriptorRequest,
        key: &Digest,
        session: &Session,
    ) -> Result<Value> {
        match command {
            DescriptorRequest::Seal { operation, room } => {
                let (operation, room) = ids(&operation, &room)?;
                let manifest = self.load(operation, room)?;
                if !self.uploaded(operation, room)? {
                    return Err(SdkError::Policy);
                }
                let payload =
                    Zeroizing::new(serde_json::to_vec(&manifest).map_err(|_| SdkError::Storage)?);
                let ciphertext = seal_group_payload(&descriptor_context(room), key, &payload)
                    .map_err(|_| SdkError::Mls)?;
                session.check()?;
                Ok(json!({"descriptor": STANDARD.encode(ciphertext)}))
            }
            DescriptorRequest::Import {
                operation,
                room,
                descriptor,
            } => {
                let (operation, room) = ids(&operation, &room)?;
                if descriptor.len() > ((MAX_DELIVERY_BYTES + 40).div_ceil(3) * 4) {
                    return Err(SdkError::InvalidRequest);
                }
                let ciphertext = STANDARD
                    .decode(descriptor)
                    .map_err(|_| SdkError::InvalidRequest)?;
                let payload = open_group_payload(&descriptor_context(room), key, &ciphertext)
                    .map_err(|_| SdkError::Mls)?;
                let manifest: Manifest =
                    serde_json::from_slice(&payload).map_err(|_| SdkError::InvalidRequest)?;
                manifest
                    .validate_context(Profile::Native, room)
                    .map_err(attachment)?;
                session.check()?;
                self.jobs.remember(operation, &manifest)?;
                self.summary(operation, room, &manifest)
            }
        }
    }
}

struct ExportTarget<'a> {
    operation: Digest,
    room: Digest,
    filename: &'a str,
    servers: &'a [Blossom],
    mode: ExportMode,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum ExportMode {
    Create,
    Refresh,
}

fn commit_export(temporary: &Path, destination: &Path, mode: ExportMode) -> Result<()> {
    let result = match mode {
        ExportMode::Create => fs::hard_link(temporary, destination),
        // A caller can reopen a private export. Its filename never serves
        // as proof of authenticity: replace it with freshly verified bytes.
        ExportMode::Refresh => fs::rename(temporary, destination),
    };
    result.map_err(|error| {
        if error.kind() == io::ErrorKind::AlreadyExists {
            SdkError::OperationConflict
        } else {
            SdkError::Storage
        }
    })
}

pub(crate) fn published_group_attachment(
    id: u64,
    account: u64,
    group: u64,
    room: ConversationId,
    operation: Digest,
) -> Result<AttachmentMessage> {
    let session = SESSIONS
        .lock()
        .map_err(|_| SdkError::Storage)?
        .get(&id)
        .cloned()
        .ok_or(SdkError::Cancelled)?;
    if session.account != account || session.group_handle().is_some_and(|bound| bound != group) {
        return Err(SdkError::Policy);
    }
    session.check()?;
    let workspace = session.workspace.try_lock().map_err(|_| SdkError::Busy)?;
    workspace.transfers.ready_message(operation, room)
}

struct PendingExport(PathBuf);

impl Drop for PendingExport {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

struct CheckedUploads<'a> {
    connector: Blossom,
    cancelled: &'a dyn Fn() -> bool,
}

impl BlobUploads for CheckedUploads<'_> {
    fn present(&mut self, hash: &Digest, length: usize) -> io::Result<bool> {
        check_cancelled(self.cancelled)?;
        self.connector.present(hash, length)
    }

    fn upload(&mut self, hash: Digest, ciphertext: &[u8]) -> io::Result<(Digest, usize)> {
        check_cancelled(self.cancelled)?;
        self.connector.upload(hash, ciphertext)
    }
}

fn check_cancelled(cancelled: &dyn Fn() -> bool) -> io::Result<()> {
    if cancelled() {
        Err(io::Error::other("attachment session cancelled"))
    } else {
        Ok(())
    }
}

fn check_selected(session: &Session, cancelled: &dyn Fn() -> bool) -> Result<()> {
    session.check()?;
    if cancelled() {
        return Err(SdkError::Cancelled);
    }
    Ok(())
}

fn descriptor_context(room: Digest) -> Digest {
    let mut scoped = b"Iskra X native attachment descriptor v1\0".to_vec();
    scoped.extend_from_slice(&room);
    digest(&scoped)
}

fn ids(operation: &str, room: &str) -> Result<(Digest, Digest)> {
    let decode = |value: &str| {
        if value.len() != 64
            || !value
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(SdkError::InvalidRequest);
        }
        let id: Digest = hex::decode(value)
            .map_err(|_| SdkError::InvalidRequest)?
            .try_into()
            .map_err(|_| SdkError::InvalidRequest)?;
        if id == [0; 32] {
            return Err(SdkError::InvalidRequest);
        }
        Ok(id)
    };
    Ok((decode(operation)?, decode(room)?))
}

fn regular_source(path: &Path) -> Result<File> {
    if !path.is_absolute()
        || !path
            .symlink_metadata()
            .map_err(storage)?
            .file_type()
            .is_file()
    {
        return Err(SdkError::InvalidRequest);
    }
    let file = File::open(path).map_err(storage)?;
    if !file.metadata().map_err(storage)?.is_file() {
        return Err(SdkError::InvalidRequest);
    }
    Ok(file)
}

fn valid_filename(filename: &str) -> bool {
    filename.len() <= 96
        && !filename.starts_with('.')
        && !filename.contains(['/', '\\'])
        && !filename.chars().any(char::is_control)
        && matches!(
            Path::new(filename).components().next(),
            Some(Component::Normal(_))
        )
}

fn private_directory(path: &Path) -> Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(storage)?;
    let metadata = path.symlink_metadata().map_err(storage)?;
    if metadata.is_dir() && metadata.permissions().mode() & 0o077 == 0 {
        return Ok(());
    }
    Err(SdkError::Storage)
}

fn private_db_file(path: &Path) -> Result<()> {
    match OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
    {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let metadata = path.symlink_metadata().map_err(storage)?;
            if metadata.is_file() && metadata.permissions().mode() & 0o077 == 0 {
                Ok(())
            } else {
                Err(SdkError::Storage)
            }
        }
        Err(error) => Err(storage(error)),
    }
}

fn purge_pending_exports(root: &Path) -> Result<()> {
    for entry in fs::read_dir(root).map_err(storage)? {
        let entry = entry.map_err(storage)?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(".pending-"))
            && entry.file_type().map_err(storage)?.is_file()
        {
            fs::remove_file(entry.path()).map_err(storage)?;
        }
    }
    Ok(())
}

fn storage(_: io::Error) -> SdkError {
    SdkError::Storage
}

fn attachment(error: AttachmentError) -> SdkError {
    match error {
        AttachmentError::Format => SdkError::InvalidRequest,
        AttachmentError::Cancelled => SdkError::Cancelled,
        AttachmentError::Integrity => SdkError::Mls,
        AttachmentError::Missing | AttachmentError::Io(_) => SdkError::Storage,
    }
}

/// # Safety
/// `directory` is a NUL-terminated UTF-8 path in the protected account tree.
/// `storage_key` points to 32 bytes valid for the duration of this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iskra_x_attachment_open(
    account: u64,
    directory: *const c_char,
    storage_key: *const u8,
) -> u64 {
    unsafe { open_attachment(account, None, directory, storage_key) }
}

/// # Safety
/// The group must own the same selected account and local Device. The path
/// and 32-byte storage key have the same lifetime as in the standalone open.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iskra_x_attachment_open_for_group(
    account: u64,
    group_handle: u64,
    directory: *const c_char,
    storage_key: *const u8,
) -> u64 {
    unsafe { open_attachment(account, Some(group_handle), directory, storage_key) }
}

unsafe fn open_attachment(
    account: u64,
    group: Option<u64>,
    directory: *const c_char,
    storage_key: *const u8,
) -> u64 {
    if directory.is_null() || storage_key.is_null() {
        return 0;
    }
    std::panic::catch_unwind(|| -> Option<u64> {
        let path = unsafe { CStr::from_ptr(directory) }.to_str().ok()?;
        if path.len() > 4096 {
            return None;
        }
        let mut key = Zeroizing::new([0; 32]);
        key.copy_from_slice(unsafe { std::slice::from_raw_parts(storage_key, 32) });
        let member = current(account).ok()?;
        let group = group
            .map(|handle| {
                VaultWorkspace::open(account, handle)
                    .map(|workspace| BoundGroup { handle, workspace })
            })
            .transpose()
            .ok()?;
        let workspace = Workspace::open(account, Path::new(path), &key, member).ok()?;
        let session = Arc::new(Session {
            workspace: Mutex::new(workspace),
            closed: AtomicBool::new(false),
            account,
            member,
            group,
        });
        session.check().ok()?;
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        SESSIONS.lock().ok()?.insert(id, session);
        Some(id)
    })
    .ok()
    .flatten()
    .unwrap_or(0)
}

fn respond(result: Result<Value>) -> *mut c_char {
    let body = match result {
        Ok(data) => json!({"version":1,"data":data}),
        Err(error) => json!({"version":1,"error":error}),
    };
    CString::new(body.to_string()).map_or(std::ptr::null_mut(), CString::into_raw)
}

fn request(
    id: u64,
    operation: impl FnOnce(&mut Workspace, &Session) -> Result<Value> + std::panic::UnwindSafe,
) -> *mut c_char {
    let result = std::panic::catch_unwind(|| {
        let session = SESSIONS
            .lock()
            .map_err(|_| SdkError::Storage)?
            .get(&id)
            .cloned()
            .ok_or(SdkError::Cancelled)?;
        session.check()?;
        let mut workspace = session.workspace.try_lock().map_err(|_| SdkError::Busy)?;
        let output = operation(&mut workspace, &session)?;
        session.check()?;
        Ok(output)
    })
    .unwrap_or(Err(SdkError::Storage));
    respond(result)
}

/// # Safety
/// `bytes` points to `length` bytes for this call. Free the result with
/// `iskra_x_attachment_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iskra_x_attachment_request(
    id: u64,
    bytes: *const u8,
    length: usize,
) -> *mut c_char {
    if bytes.is_null() || length > MAX_REQUEST {
        return respond(Err(SdkError::InvalidRequest));
    }
    request(id, |workspace, session| {
        let input = unsafe { std::slice::from_raw_parts(bytes, length) };
        let command = serde_json::from_slice(input).map_err(|_| SdkError::InvalidRequest)?;
        workspace.execute(command, session)
    })
}

/// # Safety
/// `bytes` points to `length` bytes. `wrapping_key` points to 32 bytes from
/// the host's private descriptor transport. Free the result with
/// `iskra_x_attachment_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iskra_x_attachment_descriptor(
    id: u64,
    bytes: *const u8,
    length: usize,
    wrapping_key: *const u8,
) -> *mut c_char {
    if bytes.is_null() || wrapping_key.is_null() || length > MAX_REQUEST {
        return respond(Err(SdkError::InvalidRequest));
    }
    request(id, |workspace, session| {
        let mut key = Zeroizing::new([0; 32]);
        key.copy_from_slice(unsafe { std::slice::from_raw_parts(wrapping_key, 32) });
        if *key == [0; 32] {
            return Err(SdkError::InvalidRequest);
        }
        let input = unsafe { std::slice::from_raw_parts(bytes, length) };
        let command = serde_json::from_slice(input).map_err(|_| SdkError::InvalidRequest)?;
        workspace.descriptor(command, &key, session)
    })
}

/// # Safety
/// `reply` is null or the live pointer returned by this ABI. Free it once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iskra_x_attachment_free(reply: *mut c_char) {
    if !reply.is_null() {
        drop(unsafe { CString::from_raw(reply) });
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn iskra_x_attachment_close(id: u64) {
    if let Ok(mut sessions) = SESSIONS.lock()
        && let Some(session) = sessions.remove(&id)
    {
        session.closed.store(true, Ordering::Release);
    }
}
