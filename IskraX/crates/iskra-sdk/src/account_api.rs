use std::{
    collections::BTreeMap,
    ffi::{CStr, CString, c_char},
    fs::File,
    io::{BufWriter, ErrorKind, Write},
    path::Path,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use iskra_x_core::accounts::{
    Digest,
    pairing::{Approval, ApprovalCode, Offer, OfferCode},
    recovery::{
        ArchiveReader, ArchiveSegment, Challenge, FreshnessProof, MAX_KIT_BYTES, WitnessPin,
    },
    registry::{Ledger, Update},
};
use iskra_x_core::vault::{Archive, Head, Mirror, SnapshotValue, VaultError};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use zeroize::ZeroizeOnDrop;

use crate::accounts::{
    AccountStore, AccountStoreError, Export, NativeIdentity, Opening, PairingApproval,
    WitnessSettlement,
};
use crate::{
    group_workspace::network::GroupTransport,
    vault_store::{RequestBudget, VaultFile, WebDavInput, WebDavPreview},
};

const MAX_REQUEST: usize = 16 * 1024 * 1024;
const MAX_PAIRING_CODE: usize = 512;
type Result<T> = std::result::Result<T, AccountStoreError>;

#[derive(Deserialize, ZeroizeOnDrop)]
#[serde(transparent)]
struct SecretText(String);

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum VaultExport {
    Html,
    Json,
}

#[derive(Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    List,
    Select {
        id: String,
    },
    RenameProfile {
        id: String,
        name: String,
    },
    GenerateIdentityKey,
    ImportIdentity {
        name: String,
        device: String,
        nsec: SecretText,
    },
    Register {
        name: String,
        device: String,
        nsec: Option<SecretText>,
        password: SecretText,
    },
    ConfirmExport {
        file: String,
        password: SecretText,
        recovery_key: SecretText,
    },
    CancelExport,
    WitnessChallenge,
    PendingWitnessUpdate,
    ConfirmWitness {
        proof: FreshnessProof,
    },
    ConfigureWitness {
        pin: WitnessPin,
        password: SecretText,
    },
    Rotate {
        root: bool,
        password: SecretText,
    },
    Revoke {
        id: String,
        password: SecretText,
    },
    RevokeOthers {
        password: SecretText,
    },
    RefreshRecoveryKit {
        password: SecretText,
    },
    ResolveConflict {
        password: SecretText,
    },
    OpenRecovery {
        file: String,
        password: SecretText,
        recovery_key: SecretText,
        pin: Option<WitnessPin>,
    },
    CloseRecovery,
    ReadArchive {
        segment: ArchiveSegment,
    },
    PreviewVaultFile {
        path: String,
        revision: u64,
        hash: String,
    },
    PreviewVaultWebdav {
        revision: u64,
        hash: String,
        transport: GroupTransport,
        mirrors: Vec<WebDavInput>,
    },
    ExportVaultFile {
        path: String,
        revision: u64,
        hash: String,
        destination: String,
        format: VaultExport,
    },
    Recover {
        proof: FreshnessProof,
        device: String,
        password: SecretText,
    },
    PairOffer {
        root: String,
        label: String,
    },
    PairRefresh {
        account: String,
    },
    PairApprove {
        offer: Offer,
        code: SecretText,
        password: Option<SecretText>,
    },
    PairApproval {
        session: String,
    },
    PairFinish {
        session: String,
        approval: Box<Approval>,
        code: ApprovalCode,
    },
    ExportLedger,
    SyncLedger {
        ledger: Box<Ledger>,
    },
    Observe {
        update: Update,
    },
    Trust {
        fingerprint: String,
        ledger: Box<Ledger>,
    },
}

struct Session {
    store: AccountStore,
    opened: Option<Opening>,
    witness_challenge: Option<Challenge>,
    recovery_only: bool,
}

impl Session {
    fn execute(&mut self, command: Request) -> Result<Value> {
        if self.recovery_only
            && !matches!(
                command,
                Request::List
                    | Request::OpenRecovery { .. }
                    | Request::CloseRecovery
                    | Request::ReadArchive { .. }
                    | Request::Recover { .. }
                    | Request::ConfirmExport { .. }
                    | Request::CancelExport
                    | Request::WitnessChallenge
                    | Request::PendingWitnessUpdate
                    | Request::ConfirmWitness { .. }
                    | Request::PairOffer { .. }
                    | Request::PairFinish { .. }
            )
        {
            return Err(AccountStoreError::Unauthorized);
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| AccountStoreError::Expired)?
            .as_secs();
        let result = match command {
            Request::List => {
                json!({
                    "accounts": self.store.list()?,
                    "selected": self.store.active_id()?,
                    "pending_export": self.store.pending_export()?,
                    "pairing_approvals": self.store.pairing_approvals(now)?,
                })
            }
            Request::Select { id } => {
                self.store.select(id_bytes(&id)?)?;
                json!({"selected": id})
            }
            Request::RenameProfile { id, name } => {
                self.store.rename_profile(id_bytes(&id)?, &name)?;
                json!({})
            }
            Request::GenerateIdentityKey => {
                json!({"nsec": &*AccountStore::generate_identity_key()?})
            }
            Request::ImportIdentity { name, device, nsec } => {
                self.store.import_identity(name, device, &nsec.0)?;
                json!({"selected":self.store.active_id()?})
            }
            Request::Register {
                name,
                device,
                nsec,
                password,
            } => export(self.store.register(
                name,
                device,
                nsec.as_ref().map(|secret| secret.0.as_str()),
                password.0.as_bytes(),
            )?),
            Request::ConfirmExport {
                file,
                password,
                recovery_key,
            } => {
                let witness_update = self.store.confirm_export(
                    &kit(&file)?,
                    password.0.as_bytes(),
                    &recovery_key.0,
                )?;
                let ledger = witness_update
                    .as_ref()
                    .map(|_| self.store.pending_ledger())
                    .transpose()?;
                json!({"witness_update": witness_update, "ledger": ledger, "selected": self.store.active_id()?})
            }
            Request::CancelExport => {
                self.store.cancel_export()?;
                self.witness_challenge = None;
                json!({})
            }
            Request::WitnessChallenge => {
                let challenge = self.store.confirmation_challenge(now)?;
                let request = challenge.request();
                self.witness_challenge = Some(challenge);
                json!({"freshness_request": request})
            }
            Request::PendingWitnessUpdate => {
                json!({"witness_update": self.store.pending_witness_update()?, "ledger": self.store.pending_ledger()?})
            }
            Request::ConfirmWitness { proof } => {
                let challenge = self
                    .witness_challenge
                    .take()
                    .ok_or(AccountStoreError::Checkpoint)?;
                let retired = self.store.settle_witness(challenge, &proof, now)?
                    == WitnessSettlement::Superseded;
                json!({"selected": self.store.active_id()?, "retired": retired})
            }
            Request::ConfigureWitness { pin, password } => {
                export(self.store.configure_witness(pin, password.0.as_bytes())?)
            }
            Request::Rotate { root, password } => {
                export(self.store.rotate(root, password.0.as_bytes())?)
            }
            Request::Revoke { id, password } => {
                export(self.store.revoke(id_bytes(&id)?, password.0.as_bytes())?)
            }
            Request::RevokeOthers { password } => {
                export(self.store.revoke_others(password.0.as_bytes())?)
            }
            Request::RefreshRecoveryKit { password } => {
                export(self.store.refresh_recovery_kit(password.0.as_bytes())?)
            }
            Request::ResolveConflict { password } => {
                export(self.store.resolve_conflict(password.0.as_bytes())?)
            }
            Request::OpenRecovery {
                file,
                password,
                recovery_key,
                pin,
            } => {
                self.opened = None;
                let opening = Opening::new(
                    &kit(&file)?,
                    password.0.as_bytes(),
                    &recovery_key.0,
                    pin,
                    now,
                )?;
                let request = opening.request();
                self.opened = Some(opening);
                json!({"access": "archive_only", "freshness_request": request, "webdav": true})
            }
            Request::CloseRecovery => {
                self.opened = None;
                json!({})
            }
            Request::ReadArchive { segment } => {
                let opening = self.opened.as_ref().ok_or(AccountStoreError::NoAccount)?;
                let plaintext = opening.read_archive(&segment)?;
                json!({"archive_segment": STANDARD.encode(&plaintext[..])})
            }
            Request::PreviewVaultFile { .. }
            | Request::PreviewVaultWebdav { .. }
            | Request::ExportVaultFile { .. } => {
                return Err(AccountStoreError::InvalidRequest);
            }
            Request::Recover {
                proof,
                device,
                password,
            } => {
                let opening = self.opened.take().ok_or(AccountStoreError::NoAccount)?;
                export(
                    self.store
                        .restore(opening, &proof, device, password.0.as_bytes(), now)?,
                )
            }
            Request::PairOffer { root, label } => {
                let (offer, code) = self.store.start_pairing(id_bytes(&root)?, label, now)?;
                json!({"offer": offer, "pairing_code": STANDARD.encode(&code[..]), "session": hex::encode(offer.session())})
            }
            Request::PairRefresh { account } => {
                let (offer, code) = self.store.refresh_pair_keys(id_bytes(&account)?, now)?;
                json!({"offer": offer, "pairing_code": STANDARD.encode(&code[..]), "session": hex::encode(offer.session())})
            }
            Request::PairApprove {
                offer,
                code,
                password,
            } => {
                if code.0.len() > MAX_PAIRING_CODE {
                    return Err(AccountStoreError::InvalidRequest);
                }
                let code = zeroize::Zeroizing::new(
                    STANDARD
                        .decode(&code.0)
                        .map_err(|_| AccountStoreError::InvalidRequest)?,
                );
                let code = parse::<OfferCode>(&code)?;
                let session = hex::encode(offer.session());
                match self.store.approve_pairing(
                    &offer,
                    &code,
                    password.as_ref().map(|secret| secret.0.as_bytes()),
                    now,
                )? {
                    PairingApproval::Ready {
                        approval,
                        confirmation,
                    } => {
                        json!({"approval": approval, "confirmation": confirmation, "session": session})
                    }
                    PairingApproval::Pending(staged) => json!({
                        "file": STANDARD.encode(staged.file),
                        "recovery_key": staged.recovery_key.as_str(),
                        "session": session,
                    }),
                }
            }
            Request::PairApproval { session } => {
                let (approval, confirmation) =
                    self.store.ready_pairing(id_bytes(&session)?, now)?;
                json!({"approval": approval, "confirmation": confirmation, "session": session})
            }
            Request::PairFinish {
                session,
                approval,
                code,
            } => {
                let id = self
                    .store
                    .finish_pairing(id_bytes(&session)?, *approval, code, now)?;
                json!({"selected": hex::encode(id)})
            }
            Request::ExportLedger => json!({"ledger": self.store.ledger()?}),
            Request::SyncLedger { ledger } => {
                json!({"checkpoint": self.store.sync_ledger(*ledger)?})
            }
            Request::Observe { update } => {
                let result = self.store.observe(update)?;
                json!({"conflicted": result == iskra_x_core::accounts::registry::Observed::Conflict})
            }
            Request::Trust {
                fingerprint,
                ledger,
            } => {
                json!({"checkpoint": self.store.trust(id_bytes(&fingerprint)?, *ledger)?})
            }
        };
        Ok(result)
    }
}

fn id_bytes(value: &str) -> Result<Digest> {
    if value.len() != 64 {
        return Err(AccountStoreError::InvalidRequest);
    }
    let mut id = [0; 32];
    hex::decode_to_slice(value, &mut id).map_err(|_| AccountStoreError::InvalidRequest)?;
    Ok(id)
}

fn kit(encoded: &str) -> Result<Vec<u8>> {
    if encoded.len() > MAX_KIT_BYTES.div_ceil(3) * 4 {
        return Err(AccountStoreError::InvalidRequest);
    }
    STANDARD
        .decode(encoded)
        .map_err(|_| AccountStoreError::InvalidRequest)
}

fn export(export: Export) -> Value {
    json!({"file": STANDARD.encode(export.file), "recovery_key": export.recovery_key.as_str()})
}

fn parse<T: DeserializeOwned>(input: &[u8]) -> Result<T> {
    serde_json::from_slice(input).map_err(|_| AccountStoreError::InvalidRequest)
}

#[derive(Serialize)]
struct Reply {
    version: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<AccountStoreError>,
}

static SESSIONS: LazyLock<Mutex<BTreeMap<u64, Session>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));
static NEXT: AtomicU64 = AtomicU64::new(1);

struct ArchiveLease {
    session: u64,
    reader: Arc<ArchiveReader>,
}

impl ArchiveLease {
    fn open(session: u64) -> Result<Self> {
        let sessions = SESSIONS.lock().map_err(|_| AccountStoreError::Storage)?;
        let opening = sessions
            .get(&session)
            .and_then(|entry| entry.opened.as_ref())
            .ok_or(AccountStoreError::NoAccount)?;
        Ok(Self {
            session,
            reader: Arc::clone(opening.archive_reader()),
        })
    }

    fn is_current(&self) -> bool {
        SESSIONS
            .lock()
            .is_ok_and(|sessions| current_archive(&sessions, self.session, &self.reader))
    }

    fn read(&self, advertised: Head, trusted: Head, mirror: &dyn Mirror) -> Result<Archive> {
        let source = GuardedArchiveSource {
            lease: self,
            mirror,
        };
        let restored = self
            .reader
            .restore_vault(advertised, trusted, None, &[&source]);
        self.while_current(|| {
            restored.map_err(|error| match error {
                VaultError::Checkpoint => AccountStoreError::Checkpoint,
                VaultError::Authentication => AccountStoreError::InvalidAccount,
                VaultError::Format => AccountStoreError::InvalidRequest,
                VaultError::Conflict => AccountStoreError::Conflict,
            })
        })
    }

    fn while_current<T>(&self, operation: impl FnOnce() -> Result<T>) -> Result<T> {
        let sessions = SESSIONS.lock().map_err(|_| AccountStoreError::Storage)?;
        if !current_archive(&sessions, self.session, &self.reader) {
            return Err(AccountStoreError::NoAccount);
        }
        operation()
    }
}

fn current_archive(
    sessions: &BTreeMap<u64, Session>,
    session: u64,
    reader: &Arc<ArchiveReader>,
) -> bool {
    sessions
        .get(&session)
        .and_then(|entry| entry.opened.as_ref())
        .is_some_and(|opening| Arc::ptr_eq(opening.archive_reader(), reader))
}

struct GuardedArchiveSource<'a> {
    lease: &'a ArchiveLease,
    mirror: &'a dyn Mirror,
}

impl Mirror for GuardedArchiveSource<'_> {
    fn get(&self, hash: &Digest, limit: usize) -> Option<Vec<u8>> {
        if !self.lease.is_current() {
            return None;
        }
        let bytes = self.mirror.get(hash, limit)?;
        self.lease.is_current().then_some(bytes)
    }
}

fn read_vault(session: u64, path: &Path, trusted: Head) -> Result<(Archive, Arc<ArchiveReader>)> {
    let lease = ArchiveLease::open(session)?;
    if !path.is_absolute() || !path.metadata().is_ok_and(|info| info.is_file()) {
        return Err(AccountStoreError::InvalidRequest);
    }
    let file = File::open(path).map_err(|_| AccountStoreError::Storage)?;
    if !file.metadata().is_ok_and(|info| info.is_file()) {
        return Err(AccountStoreError::InvalidRequest);
    }
    let source = VaultFile::open(file).map_err(|_| AccountStoreError::InvalidRequest)?;
    let archive = lease.read(source.advertised_head(), trusted, &source)?;
    Ok((archive, lease.reader))
}

fn preview_webdav(
    session: u64,
    trusted: Head,
    transport: GroupTransport,
    mirrors: Vec<WebDavInput>,
) -> Result<Value> {
    if trusted.revision == 0 || trusted.hash == [0; 32] {
        return Err(AccountStoreError::InvalidRequest);
    }
    let lease = ArchiveLease::open(session)?;
    let current = || lease.is_current();
    let sources = WebDavPreview::new(mirrors, transport.proxy(), RequestBudget::new(&current))
        .map_err(|_| AccountStoreError::InvalidRequest)?;
    let archive = lease.read(trusted, trusted, &sources)?;
    let preview = vault_preview(&archive);
    lease.while_current(|| {
        if sources.failed() {
            return Err(AccountStoreError::WebdavTransfer);
        }
        Ok(preview)
    })
}

fn vault_preview(archive: &Archive) -> Value {
    const PREVIEW_MESSAGES: usize = 50;
    const PREVIEW_CHARACTERS: usize = 2_000;

    let mut total = 0;
    let mut messages = Vec::new();
    for record in archive.records() {
        if let SnapshotValue::Text(text) = &record.value {
            total += 1;
            if messages.len() < PREVIEW_MESSAGES {
                let end = text
                    .char_indices()
                    .nth(PREVIEW_CHARACTERS)
                    .map(|(index, _)| index);
                messages.push(json!({
                    "id": hex::encode(record.id),
                    "text": &text[..end.unwrap_or(text.len())],
                    "truncated": end.is_some()
                }));
            }
        }
    }
    json!({"messages": messages, "total": total, "missing": archive.missing.len()})
}

fn export_vault(
    session: u64,
    path: &Path,
    trusted: Head,
    destination: &Path,
    format: VaultExport,
) -> Result<Value> {
    if !destination.is_absolute() || !destination.metadata().is_ok_and(|info| info.is_dir()) {
        return Err(AccountStoreError::InvalidRequest);
    }
    let (archive, reader) = read_vault(session, path, trusted)?;
    let extension = match format {
        VaultExport::Html => "html",
        VaultExport::Json => "json",
    };
    let name = format!(
        "iskra-vault-{}-{}.{extension}",
        trusted.revision,
        hex::encode(&trusted.hash[..6])
    );
    let mut temporary = tempfile::Builder::new()
        .prefix(".iskra-vault-")
        .tempfile_in(destination)
        .map_err(|_| AccountStoreError::Storage)?;
    {
        let mut output = BufWriter::new(temporary.as_file_mut());
        match format {
            VaultExport::Html => archive
                .write_html(&mut output)
                .map_err(|_| AccountStoreError::Storage)?,
            VaultExport::Json => archive
                .write_json(&mut output)
                .map_err(|_| AccountStoreError::Storage)?,
        }
        output.flush().map_err(|_| AccountStoreError::Storage)?;
    }
    temporary
        .as_file()
        .sync_all()
        .map_err(|_| AccountStoreError::Storage)?;

    let sessions = SESSIONS.lock().map_err(|_| AccountStoreError::Storage)?;
    if !current_archive(&sessions, session, &reader) {
        return Err(AccountStoreError::NoAccount);
    }
    temporary
        .persist_noclobber(destination.join(&name))
        .map_err(|error| {
            if error.error.kind() == ErrorKind::AlreadyExists {
                AccountStoreError::FileExists
            } else {
                AccountStoreError::Storage
            }
        })?;
    Ok(json!({"filename": name}))
}

pub(crate) fn with_selected_native<R>(
    handle: u64,
    operation: impl FnOnce(NativeIdentity<'_>) -> R,
) -> Result<R> {
    with_selected_store(handle, |store| store.with_native_identity(operation))
}

pub(crate) fn profile_transport(handle: u64, expected: Digest) -> Result<nostr::prelude::Keys> {
    with_selected_store(handle, |store| store.profile_transport(expected))
}

pub(crate) fn with_selected_vault<R>(
    handle: u64,
    operation: impl FnOnce(NativeIdentity<'_>, &Digest) -> R,
) -> Result<R> {
    with_selected_store(handle, |store| store.with_native_vault(operation))
}

fn with_selected_store<R>(
    handle: u64,
    operation: impl FnOnce(&AccountStore) -> Result<R>,
) -> Result<R> {
    let sessions = SESSIONS.lock().map_err(|_| AccountStoreError::Storage)?;
    let session = sessions.get(&handle).ok_or(AccountStoreError::NoAccount)?;
    if session.recovery_only {
        return Err(AccountStoreError::Unauthorized);
    }
    operation(&session.store)
}

type OpenClassic =
    unsafe extern "C" fn(*const c_char, *const u8, *const u8, usize, *const u8) -> u64;
type RequestClassic = unsafe extern "C" fn(u64, *const u8, usize, *const u8) -> *mut c_char;

/// # Safety
/// The pointers and sizes follow the classic SDK ABI. The callback must be
/// from the bundled classic Rust SDK. It must not retain the identity pointer
/// or reenter the account ABI while the account session is borrowed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iskra_x_accounts_open_classic(
    account: u64,
    path: *const c_char,
    key: *const u8,
    config: *const u8,
    length: usize,
    open: Option<OpenClassic>,
) -> u64 {
    let Some(open) = open else { return 0 };
    if path.is_null() || key.is_null() || config.is_null() || length > MAX_REQUEST {
        return 0;
    }
    std::panic::catch_unwind(|| {
        let sessions = SESSIONS.lock().ok()?;
        let session = sessions
            .get(&account)
            .filter(|session| !session.recovery_only)?;
        session
            .store
            .with_classic_identity(|identity| unsafe {
                open(path, key, config, length, identity.as_ptr())
            })
            .ok()
    })
    .ok()
    .flatten()
    .unwrap_or(0)
}

/// # Safety
/// The callback must be from the bundled classic Rust SDK and must not retain
/// the identity pointer or reenter the account ABI. The result is owned by
/// that SDK and must be released with its free function.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iskra_x_accounts_request_classic(
    account: u64,
    classic: u64,
    request: *const u8,
    length: usize,
    dispatch: Option<RequestClassic>,
) -> *mut c_char {
    let Some(dispatch) = dispatch else {
        return std::ptr::null_mut();
    };
    if request.is_null() || length > MAX_REQUEST {
        return std::ptr::null_mut();
    }
    std::panic::catch_unwind(|| {
        let sessions = SESSIONS.lock().ok()?;
        let session = sessions
            .get(&account)
            .filter(|session| !session.recovery_only)?;
        session
            .store
            .with_classic_identity(|identity| unsafe {
                dispatch(classic, request, length, identity.as_ptr())
            })
            .ok()
    })
    .ok()
    .flatten()
    .unwrap_or(std::ptr::null_mut())
}

/// # Safety
/// The path is NUL-terminated UTF-8. The key points to 32 initialized bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iskra_x_account_open(path: *const c_char, key: *const u8) -> u64 {
    unsafe { open_session(path, key, false) }
}

/// # Safety
/// The path is NUL-terminated UTF-8. The key points to 32 initialized bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iskra_x_account_open_recovery(path: *const c_char, key: *const u8) -> u64 {
    unsafe { open_session(path, key, true) }
}

unsafe fn open_session(path: *const c_char, key: *const u8, recovery_only: bool) -> u64 {
    std::panic::catch_unwind(|| {
        if path.is_null() || key.is_null() {
            return 0;
        }
        let Ok(path) = (unsafe { CStr::from_ptr(path) }).to_str() else {
            return 0;
        };
        let key = unsafe { &*key.cast::<Digest>() };
        let Ok(store) = AccountStore::open(Path::new(path), key) else {
            return 0;
        };
        let Ok(mut sessions) = SESSIONS.lock() else {
            return 0;
        };
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        sessions.insert(
            id,
            Session {
                store,
                opened: None,
                witness_challenge: None,
                recovery_only,
            },
        );
        id
    })
    .unwrap_or(0)
}

/// # Safety
/// The request points to `length` bytes. Free the result exactly once with the account free function.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iskra_x_account_request(
    id: u64,
    request: *const u8,
    length: usize,
) -> *mut c_char {
    std::panic::catch_unwind(|| {
        let result = (|| {
            if request.is_null() || length > MAX_REQUEST {
                return Err(AccountStoreError::InvalidRequest);
            }
            let input = unsafe { std::slice::from_raw_parts(request, length) };
            match parse(input)? {
                Request::PreviewVaultFile {
                    path,
                    revision,
                    hash,
                } => {
                    let (archive, _) = read_vault(
                        id,
                        Path::new(&path),
                        Head {
                            revision,
                            hash: id_bytes(&hash)?,
                        },
                    )?;
                    Ok(vault_preview(&archive))
                }
                Request::PreviewVaultWebdav {
                    revision,
                    hash,
                    transport,
                    mirrors,
                } => preview_webdav(
                    id,
                    Head {
                        revision,
                        hash: id_bytes(&hash)?,
                    },
                    transport,
                    mirrors,
                ),
                Request::ExportVaultFile {
                    path,
                    revision,
                    hash,
                    destination,
                    format,
                } => export_vault(
                    id,
                    Path::new(&path),
                    Head {
                        revision,
                        hash: id_bytes(&hash)?,
                    },
                    Path::new(&destination),
                    format,
                ),
                request => {
                    let mut sessions = SESSIONS.lock().map_err(|_| AccountStoreError::Storage)?;
                    sessions
                        .get_mut(&id)
                        .ok_or(AccountStoreError::NoAccount)?
                        .execute(request)
                }
            }
        })();
        let reply = match result {
            Ok(data) => Reply {
                version: 1,
                data: Some(data),
                error: None,
            },
            Err(error) => Reply {
                version: 1,
                data: None,
                error: Some(error),
            },
        };
        serde_json::to_vec(&reply)
            .ok()
            .and_then(|bytes| CString::new(bytes).ok())
            .map(CString::into_raw)
            .unwrap_or(std::ptr::null_mut())
    })
    .unwrap_or(std::ptr::null_mut())
}

/// # Safety
/// The pointer must be null or a result from the account request function, freed once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iskra_x_account_free(output: *mut c_char) {
    if !output.is_null() {
        use zeroize::Zeroize;
        let mut bytes = unsafe { CString::from_raw(output) }.into_bytes_with_nul();
        bytes.zeroize();
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn iskra_x_account_close(id: u64) {
    if let Ok(mut sessions) = SESSIONS.lock() {
        sessions.remove(&id);
    }
}

/// All app-scene handles held in this SDK instance become unusable before the
/// platform destroys its storage key.
#[unsafe(no_mangle)]
pub extern "C" fn iskra_x_account_invalidate() -> u8 {
    let Ok(mut sessions) = SESSIONS.lock() else {
        return 0;
    };
    sessions.clear();
    1
}

#[unsafe(no_mangle)]
pub extern "C" fn iskra_x_account_recovered(id: u64) -> u8 {
    let Ok(sessions) = SESSIONS.lock() else {
        return 0;
    };
    let Some(session) = sessions.get(&id).filter(|session| session.recovery_only) else {
        return 0;
    };
    let Ok(Some(active)) = session.store.active_id() else {
        return 0;
    };
    let Ok(accounts) = session.store.list() else {
        return 0;
    };
    u8::from(
        accounts
            .iter()
            .any(|account| account.id == active && account.active),
    )
}

/// # Safety
/// PIN and salt point to `length` and 16 bytes. Verifier points to 32 bytes
/// and is writable when generating a new verifier. The buffers do not overlap.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iskra_x_account_pin(
    pin: *const u8,
    length: usize,
    salt: *const u8,
    verifier: *mut u8,
    verify_existing: u8,
) -> u8 {
    std::panic::catch_unwind(|| {
        if pin.is_null() || salt.is_null() || verifier.is_null() || !(6..=12).contains(&length) {
            return 0;
        }
        let pin = unsafe { std::slice::from_raw_parts(pin, length) };
        let salt = unsafe { &*salt.cast::<[u8; 16]>() };
        use iskra_x_core::accounts::emergency;
        if verify_existing == 1 {
            let verifier = unsafe { &*verifier.cast::<Digest>() };
            return u8::from(emergency::verify(pin, salt, verifier).unwrap_or(false));
        }
        if verify_existing != 0 {
            return 0;
        }
        let Ok(next) = emergency::derive(pin, salt) else {
            return 0;
        };
        unsafe { std::ptr::copy_nonoverlapping(next.as_ptr(), verifier, next.len()) };
        1
    })
    .unwrap_or(0)
}
