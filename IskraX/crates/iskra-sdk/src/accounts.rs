use std::{
    io::{Read, Seek},
    path::Path,
    sync::Arc,
};

use iskra_x_core::accounts::{
    AccountError, Digest, HybridSecret, digest,
    pairing::{
        self, Approval, ApprovalCode, Handoff, Offer, OfferCode, PreparedLeaf, WaitingDevice,
    },
    random,
    recovery::{
        self, ArchiveReader, ArchiveSegment, Challenge, FreshnessProof, FreshnessStatus,
        KitVersion, Material, OpenedKit, RecoveryKey, WitnessPin, WitnessUpdate,
    },
    registry::{Authority, Change, Checkpoint, Device, DeviceRole, Ledger, Observed, Update},
};
use iskra_x_core::vault::{Archive, Head, Mirror, VaultError};
use nostr::prelude::{Keys, PublicKey, SecretKey, ToBech32};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use zeroize::{ZeroizeOnDrop, Zeroizing};

use crate::{storage::apply_key, vault_store::VaultFile};

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountStoreError {
    #[error("the account store is unavailable")]
    Storage,
    #[error("the account store is busy")]
    Busy,
    #[error("there is no active account")]
    NoAccount,
    #[error("an account update is awaiting backup verification")]
    Pending,
    #[error("the recovery file does not match the exported copy")]
    WrongExport,
    #[error("a file with this name already exists")]
    FileExists,
    #[error("the transport identity does not match the registry")]
    WrongIdentity,
    #[error("this Nostr identity is already on this device")]
    IdentityExists,
    #[error("the device is not authorized")]
    Unauthorized,
    #[error("the account data could not be verified")]
    InvalidAccount,
    #[error("the request is malformed")]
    InvalidRequest,
    #[error("the Vault WebDAV transfer failed")]
    WebdavTransfer,
    #[error("a newer or conflicting checkpoint was observed")]
    Checkpoint,
    #[error("the account has conflicting updates")]
    Conflict,
    #[error("the one-time request has expired")]
    Expired,
    #[error("the one-time request has already been used")]
    Replay,
}

impl From<rusqlite::Error> for AccountStoreError {
    fn from(error: rusqlite::Error) -> Self {
        use rusqlite::ErrorCode::{DatabaseBusy, DatabaseLocked};
        match error.sqlite_error_code() {
            Some(DatabaseBusy | DatabaseLocked) => Self::Busy,
            _ => Self::Storage,
        }
    }
}

impl From<AccountError> for AccountStoreError {
    fn from(error: AccountError) -> Self {
        match error {
            AccountError::Authority => Self::Unauthorized,
            AccountError::Checkpoint => Self::Checkpoint,
            AccountError::Conflict => Self::Conflict,
            AccountError::Format => Self::InvalidRequest,
            AccountError::Expired => Self::Expired,
            AccountError::Authentication | AccountError::Crypto => Self::InvalidAccount,
        }
    }
}

type Result<T> = std::result::Result<T, AccountStoreError>;

const SCHEMA: &str = "
CREATE TABLE accounts (id BLOB PRIMARY KEY, payload BLOB NOT NULL) STRICT;
CREATE TABLE selected (slot INTEGER PRIMARY KEY CHECK(slot=1), account BLOB NOT NULL REFERENCES accounts(id)) STRICT;
CREATE TABLE pending (slot INTEGER PRIMARY KEY CHECK(slot=1), payload BLOB NOT NULL) STRICT;
CREATE TABLE pairing (session BLOB PRIMARY KEY, payload BLOB NOT NULL) STRICT;
CREATE TABLE used_pairing (session BLOB PRIMARY KEY) STRICT;
CREATE TABLE contacts (id BLOB PRIMARY KEY, payload BLOB NOT NULL) STRICT;";
const APPROVALS_SCHEMA: &str = "
CREATE TABLE pairing_approvals (
    session BLOB PRIMARY KEY,
    account BLOB NOT NULL REFERENCES accounts(id),
    payload BLOB NOT NULL
) STRICT;";

#[derive(Deserialize, Serialize, ZeroizeOnDrop)]
struct LocalAccount {
    name: String,
    root: Option<HybridSecret>,
    device: HybridSecret,
    #[zeroize(skip)]
    #[serde(default)]
    leaf: Option<PreparedLeaf>,
    nsec: Digest,
    vault_key: Digest,
    #[zeroize(skip)]
    ledger: Ledger,
    #[zeroize(skip)]
    witness: Option<WitnessPin>,
    #[zeroize(skip)]
    verified_kit: Option<KitVersion>,
    #[zeroize(skip)]
    #[serde(default)]
    quarantined: bool,
}

impl LocalAccount {
    fn id(&self) -> Result<Digest> {
        Ok(self.ledger.root_id()?)
    }

    fn material(&self) -> Result<Material> {
        Ok(Material {
            name: self.name.clone(),
            root: self
                .root
                .as_ref()
                .ok_or(AccountStoreError::Unauthorized)?
                .clone(),
            nsec: self.nsec,
            vault_key: self.vault_key,
            ledger: self.ledger.clone(),
            witness: self.witness.clone(),
        })
    }

    fn device_id(&self) -> Result<Digest> {
        Ok(self.device.public_key().fingerprint(b"device-id")?)
    }

    fn apply_root(&mut self, change: Change, successor: Option<&HybridSecret>) -> Result<()> {
        self.assert_active()?;
        let root = self.root.as_ref().ok_or(AccountStoreError::Unauthorized)?;
        let update = self
            .ledger
            .propose(change, Authority::Root, root, successor)?;
        if self.ledger.observe(update)? != Observed::Accepted {
            return Err(AccountStoreError::Conflict);
        }
        Ok(())
    }

    fn assert_active(&self) -> Result<()> {
        if self.quarantined {
            return Err(AccountStoreError::Checkpoint);
        }
        if self.ledger.conflicted() {
            return Err(AccountStoreError::Conflict);
        }
        let state = self.ledger.state()?;
        if !state.devices.contains_key(&self.device_id()?) {
            return Err(AccountStoreError::Unauthorized);
        }
        if transport_keys(&self.nsec)?.public_key().to_bytes() != state.npub {
            return Err(AccountStoreError::WrongIdentity);
        }
        Ok(())
    }

    fn summary(&self) -> Result<AccountSummary> {
        let state = self.ledger.state()?;
        let local = self.device_id()?;
        let npub = PublicKey::from_slice(&state.npub)
            .map_err(|_| AccountStoreError::InvalidAccount)?
            .to_bech32()
            .map_err(|_| AccountStoreError::InvalidAccount)?;
        let availability = self.assert_active();
        let active = availability.is_ok();
        Ok(AccountSummary {
            id: hex::encode(state.checkpoint.account),
            name: self.name.clone(),
            npub,
            revision: state.checkpoint.revision,
            active,
            can_manage: active
                && self
                    .root
                    .as_ref()
                    .is_some_and(|root| root.public_key() == &state.root),
            conflicted: self.ledger.conflicted(),
            quarantined: self.quarantined,
            needs_key_refresh: availability == Err(AccountStoreError::WrongIdentity),
            devices: state
                .devices
                .into_iter()
                .map(|(id, device)| DeviceSummary {
                    id: hex::encode(id),
                    label: device.label,
                    role: device.role,
                    local: local == id,
                })
                .collect(),
        })
    }
}

#[derive(Serialize)]
pub struct DeviceSummary {
    pub id: String,
    pub label: String,
    pub role: DeviceRole,
    pub local: bool,
}

#[derive(Serialize)]
pub struct AccountSummary {
    pub id: String,
    pub name: String,
    pub npub: String,
    pub revision: u64,
    pub active: bool,
    pub can_manage: bool,
    pub conflicted: bool,
    pub quarantined: bool,
    pub needs_key_refresh: bool,
    pub devices: Vec<DeviceSummary>,
}

#[derive(Deserialize, Serialize)]
struct PendingAccount {
    account: LocalAccount,
    kit: KitVersion,
    old: Option<KitVersion>,
    confirmed: bool,
    #[serde(default)]
    pairing: Option<ReadyPairing>,
}

pub struct Export {
    pub file: Vec<u8>,
    pub recovery_key: Zeroizing<String>,
}

pub enum PairingApproval {
    Ready {
        approval: Box<Approval>,
        confirmation: ApprovalCode,
    },
    Pending(Export),
}

#[derive(Deserialize, Serialize)]
struct ReadyPairing {
    session: Digest,
    label: String,
    expires_at: u64,
    approval: Approval,
    confirmation: ApprovalCode,
}

#[derive(Serialize)]
pub struct ReadyPairingSummary {
    pub session: String,
    pub label: String,
    pub expires_at: u64,
}

#[derive(Serialize)]
pub struct PendingExport {
    pub confirmed: bool,
    pub pairing_session: Option<String>,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum WitnessSettlement {
    Committed,
    Superseded,
}

pub struct Opening {
    archive: Arc<ArchiveReader>,
    activation: Option<RecoveryActivation>,
}

struct RecoveryActivation {
    kit: OpenedKit,
    pin: WitnessPin,
    challenge: Challenge,
}

impl Opening {
    pub fn new(
        file: &[u8],
        password: &[u8],
        recovery_key: &str,
        pin: Option<WitnessPin>,
        now: u64,
    ) -> Result<Self> {
        let kit = OpenedKit::open(file, password, &RecoveryKey::parse(recovery_key)?)?;
        let archive = kit.archive();
        let activation = match pin {
            Some(pin) => match kit.start_activation(&pin, now) {
                Ok(challenge) => Some(RecoveryActivation {
                    kit,
                    pin,
                    challenge,
                }),
                Err(AccountError::Authentication) => None,
                Err(error) => return Err(error.into()),
            },
            None => None,
        };
        Ok(Self {
            archive: Arc::new(archive),
            activation,
        })
    }

    pub fn request(&self) -> Option<recovery::FreshnessRequest> {
        self.activation
            .as_ref()
            .map(|activation| activation.challenge.request())
    }

    pub fn read_archive(&self, segment: &ArchiveSegment) -> Result<Zeroizing<Vec<u8>>> {
        Ok(self.archive.read_segment(segment)?)
    }

    pub(crate) fn archive_reader(&self) -> &Arc<ArchiveReader> {
        &self.archive
    }

    pub fn restore_vault_file<R: Read + Seek>(
        &self,
        file: &VaultFile<R>,
        trusted: Head,
        mirrors: &[&dyn Mirror],
    ) -> std::result::Result<Archive, VaultError> {
        let sources: Vec<&dyn Mirror> = std::iter::once(file as &dyn Mirror)
            .chain(mirrors.iter().copied())
            .collect();
        self.archive
            .restore_vault(file.advertised_head(), trusted, None, &sources)
    }

    /// Read archive objects from explicitly selected mirrors using a separately
    /// verified checkpoint. This does not activate the Recovery Kit.
    pub fn restore_vault_mirrors(
        &self,
        trusted: Head,
        mirrors: &[&dyn Mirror],
    ) -> std::result::Result<Archive, VaultError> {
        self.archive.restore_vault(trusted, trusted, None, mirrors)
    }
}

pub struct AccountStore {
    db: Connection,
}

#[derive(Clone, Copy)]
pub(crate) struct NativeIdentity<'a> {
    pub(crate) name: &'a str,
    pub(crate) device: &'a HybridSecret,
    pub(crate) ledger: &'a Ledger,
}

impl AccountStore {
    pub fn open(path: &Path, key: &Digest) -> Result<Self> {
        let mut db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_millis(150))?;
        apply_key(&db, key).map_err(|_| AccountStoreError::Storage)?;
        db.execute_batch("PRAGMA locking_mode=EXCLUSIVE; PRAGMA temp_store=MEMORY; PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL;")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        match tx.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))? {
            2 => {}
            1 => {
                tx.execute_batch(APPROVALS_SCHEMA)?;
                tx.pragma_update(None, "user_version", 2)?;
            }
            0 => {
                tx.execute_batch(SCHEMA)?;
                tx.execute_batch(APPROVALS_SCHEMA)?;
                tx.pragma_update(None, "user_version", 2)?;
            }
            _ => return Err(AccountStoreError::Storage),
        }
        tx.commit()?;
        Ok(Self { db })
    }

    pub fn active_id(&self) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row("SELECT account FROM selected WHERE slot=1", [], |row| {
                row.get::<_, Vec<u8>>(0)
            })
            .optional()?
            .map(hex::encode))
    }

    pub fn list(&self) -> Result<Vec<AccountSummary>> {
        let mut stmt = self
            .db
            .prepare("SELECT payload FROM accounts ORDER BY rowid")?;
        let mut rows = stmt.query([])?;
        let mut summaries = Vec::new();
        while let Some(row) = rows.next()? {
            summaries.push(decode::<LocalAccount>(row.get(0)?)?.summary()?);
        }
        Ok(summaries)
    }

    pub fn select(&mut self, id: Digest) -> Result<()> {
        let account: LocalAccount = decode(
            self.db
                .query_row(
                    "SELECT payload FROM accounts WHERE id=?1",
                    [&id[..]],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or(AccountStoreError::NoAccount)?,
        )?;
        account.assert_active()?;
        select(&self.db, &id)?;
        Ok(())
    }

    pub fn rename_profile(&mut self, expected: Digest, name: &str) -> Result<()> {
        self.require_idle()?;
        let mut account = self.active()?;
        account.assert_active()?;
        if account.id()? != expected {
            return Err(AccountStoreError::WrongIdentity);
        }
        account.name = profile_name(name)?.to_owned();
        save(&self.db, &account)
    }

    pub(crate) fn profile_transport(&self, expected: Digest) -> Result<Keys> {
        self.require_idle()?;
        let account = self.active()?;
        account.assert_active()?;
        if account.id()? != expected {
            return Err(AccountStoreError::WrongIdentity);
        }
        transport_keys(&account.nsec)
    }

    fn active(&self) -> Result<LocalAccount> {
        let encoded = self
            .db
            .query_row(
                "SELECT a.payload FROM selected s JOIN accounts a ON a.id=s.account WHERE s.slot=1",
                [],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(AccountStoreError::NoAccount)?;
        decode(encoded)
    }

    fn pending(&self) -> Result<Option<PendingAccount>> {
        self.db
            .query_row("SELECT payload FROM pending WHERE slot=1", [], |row| {
                row.get(0)
            })
            .optional()?
            .map(decode)
            .transpose()
    }

    fn require_idle(&self) -> Result<()> {
        if self.pending()?.is_some() {
            return Err(AccountStoreError::Pending);
        }
        Ok(())
    }

    pub fn register(
        &mut self,
        name: String,
        label: String,
        nsec: Option<&str>,
        password: &[u8],
    ) -> Result<Export> {
        self.require_idle()?;
        let account = Self::new_identity(name, label, nsec)?;
        self.stage(account, None, password)
    }

    pub(crate) fn generate_identity_key() -> Result<Zeroizing<String>> {
        Keys::generate()
            .secret_key()
            .to_bech32()
            .map(Zeroizing::new)
            .map_err(|_| AccountStoreError::WrongIdentity)
    }

    /// The Nostr address survives import. Authority over a previous device registry
    /// and access to a previous Vault require their own credentials.
    pub(crate) fn import_identity(
        &mut self,
        name: String,
        label: String,
        nsec: &str,
    ) -> Result<()> {
        self.require_idle()?;
        let account = Self::new_identity(name, label, Some(nsec))?;
        let npub = account.summary()?.npub;
        if self.list()?.iter().any(|existing| existing.npub == npub) {
            return Err(AccountStoreError::IdentityExists);
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        save(&tx, &account)?;
        select(&tx, &account.id()?)?;
        tx.commit()?;
        Ok(())
    }

    fn new_identity(name: String, label: String, nsec: Option<&str>) -> Result<LocalAccount> {
        let name = profile_name(&name)?.to_owned();
        let label = profile_name(&label)?.to_owned();
        let transport = match nsec {
            Some(text) if text.starts_with("nsec1") && text.len() == 63 => {
                Keys::parse(text).map_err(|_| AccountStoreError::WrongIdentity)?
            }
            Some(_) => return Err(AccountStoreError::WrongIdentity),
            None => Keys::generate(),
        };
        let root = HybridSecret::generate()?;
        let device = HybridSecret::generate()?;
        let leaf = PreparedLeaf::generate(&device)?;
        let first = Device {
            label,
            key: device.public_key().clone(),
            role: DeviceRole::Manager,
        };
        let ledger = Ledger::new(&root, transport.public_key().to_bytes(), first)?;
        Ok(LocalAccount {
            name,
            ledger,
            root: Some(root),
            device,
            leaf: Some(leaf),
            nsec: transport_secret(&transport)?,
            vault_key: random()?,
            witness: None,
            verified_kit: None,
            quarantined: false,
        })
    }

    fn stage(
        &mut self,
        account: LocalAccount,
        old: Option<KitVersion>,
        password: &[u8],
    ) -> Result<Export> {
        self.stage_with_approval(account, old, password, None)
    }

    fn stage_with_approval(
        &mut self,
        account: LocalAccount,
        old: Option<KitVersion>,
        password: &[u8],
        pairing: Option<ReadyPairing>,
    ) -> Result<Export> {
        let key = RecoveryKey::generate()?;
        let file = recovery::seal(&account.material()?, password, &key)?;
        let kit = KitVersion {
            checkpoint: account.ledger.state()?.checkpoint,
            file_hash: digest(&file),
        };
        let pending = PendingAccount {
            account,
            kit,
            old,
            confirmed: false,
            pairing,
        };
        self.db.execute(
            "INSERT INTO pending(slot,payload) VALUES(1,?1)",
            [encode(&pending)?.as_slice()],
        )?;
        Ok(Export {
            file,
            recovery_key: key.display()?,
        })
    }

    pub fn pending_export(&self) -> Result<Option<PendingExport>> {
        Ok(self.pending()?.map(|pending| PendingExport {
            confirmed: pending.confirmed,
            pairing_session: pending
                .pairing
                .as_ref()
                .map(|pairing| hex::encode(pairing.session)),
        }))
    }

    /// Validate the exact bytes selected from disk with both independent credentials.
    pub fn confirm_export(
        &mut self,
        file: &[u8],
        password: &[u8],
        recovery_key: &str,
    ) -> Result<Option<WitnessUpdate>> {
        let mut pending = self.pending()?.ok_or(AccountStoreError::WrongExport)?;
        if digest(file) != pending.kit.file_hash {
            return Err(AccountStoreError::WrongExport);
        }
        let kit = OpenedKit::open(file, password, &RecoveryKey::parse(recovery_key)?)?;
        if kit.version() != pending.kit {
            return Err(AccountStoreError::WrongExport);
        }
        if let Some(pin) = &pending.account.witness {
            let root = pending
                .account
                .root
                .as_ref()
                .ok_or(AccountStoreError::Unauthorized)?;
            let update = WitnessUpdate::authorize(pin.record, pending.old, pending.kit, root)?;
            pending.confirmed = true;
            self.db.execute(
                "UPDATE pending SET payload=?1 WHERE slot=1",
                [encode(&pending)?.as_slice()],
            )?;
            Ok(Some(update))
        } else {
            self.commit(pending)?;
            Ok(None)
        }
    }

    pub fn confirmation_challenge(&self, now: u64) -> Result<Challenge> {
        let pending = self
            .pending()?
            .filter(|entry| entry.confirmed)
            .ok_or(AccountStoreError::WrongExport)?;
        let pin = pending
            .account
            .witness
            .as_ref()
            .ok_or(AccountStoreError::Unauthorized)?;
        Ok(Challenge::new(pin, pending.kit, now)?)
    }

    pub fn confirm_witness(
        &mut self,
        challenge: Challenge,
        proof: &FreshnessProof,
        now: u64,
    ) -> Result<()> {
        match self.settle_witness(challenge, proof, now)? {
            WitnessSettlement::Committed => Ok(()),
            WitnessSettlement::Superseded => Err(AccountStoreError::Checkpoint),
        }
    }

    pub(crate) fn settle_witness(
        &mut self,
        challenge: Challenge,
        proof: &FreshnessProof,
        now: u64,
    ) -> Result<WitnessSettlement> {
        let pending = self
            .pending()?
            .filter(|entry| entry.confirmed)
            .ok_or(AccountStoreError::WrongExport)?;
        let pin = pending
            .account
            .witness
            .as_ref()
            .ok_or(AccountStoreError::Unauthorized)?;
        match challenge.status(pin, &pending.kit, proof, now)? {
            FreshnessStatus::Current => {
                self.commit(pending)?;
                Ok(WitnessSettlement::Committed)
            }
            FreshnessStatus::Other { revision } if revision >= pending.kit.checkpoint.revision => {
                self.quarantine_and_retire(&pending.account.id()?)?;
                Ok(WitnessSettlement::Superseded)
            }
            FreshnessStatus::Other { .. } => Err(AccountStoreError::Checkpoint),
        }
    }

    fn quarantine_and_retire(&mut self, id: &Digest) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let stored = tx
            .query_row(
                "SELECT payload FROM accounts WHERE id=?1",
                [&id[..]],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .optional()?;
        if let Some(stored) = stored {
            let mut account: LocalAccount = decode(stored)?;
            account.quarantined = true;
            save(&tx, &account)?;
        }
        tx.execute("DELETE FROM pending WHERE slot=1", [])?;
        tx.commit()?;
        Ok(())
    }

    pub fn pending_ledger(&self) -> Result<Ledger> {
        self.pending()?
            .filter(|p| p.confirmed)
            .map(|p| p.account.ledger.clone())
            .ok_or(AccountStoreError::Pending)
    }

    pub fn pending_witness_update(&self) -> Result<WitnessUpdate> {
        let pending = self
            .pending()?
            .filter(|entry| entry.confirmed)
            .ok_or(AccountStoreError::WrongExport)?;
        let pin = pending
            .account
            .witness
            .as_ref()
            .ok_or(AccountStoreError::Unauthorized)?;
        let root = pending
            .account
            .root
            .as_ref()
            .ok_or(AccountStoreError::Unauthorized)?;
        Ok(WitnessUpdate::authorize(
            pin.record,
            pending.old,
            pending.kit,
            root,
        )?)
    }

    fn commit(&mut self, mut pending: PendingAccount) -> Result<()> {
        pending.account.assert_active()?;
        pending.account.verified_kit = Some(pending.kit);
        let id = pending.account.id()?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        save(&tx, &pending.account)?;
        if let Some(pairing) = &pending.pairing {
            persist_approval(&tx, &id, pairing)?;
        }
        select(&tx, &id)?;
        tx.execute("DELETE FROM pending WHERE slot=1", [])?;
        tx.commit()?;
        Ok(())
    }

    pub fn cancel_export(&mut self) -> Result<()> {
        if self.pending()?.is_some_and(|p| p.confirmed) {
            // The independent source might already have accepted the update.
            return Err(AccountStoreError::Pending);
        }
        self.db.execute("DELETE FROM pending WHERE slot=1", [])?;
        Ok(())
    }

    pub fn configure_witness(&mut self, pin: WitnessPin, password: &[u8]) -> Result<Export> {
        self.require_idle()?;
        pin.key.fingerprint(b"witness-pin")?;
        let mut account = self.active()?;
        if account.witness.is_some() {
            return Err(AccountStoreError::Unauthorized);
        }
        account.apply_root(Change::RefreshRecovery, None)?;
        account.witness = Some(pin);
        self.stage(account, None, password)
    }

    pub fn rotate(&mut self, rotate_root: bool, password: &[u8]) -> Result<Export> {
        self.require_idle()?;
        let mut account = self.active()?;
        let old = account.witness.as_ref().and(account.verified_kit);
        if rotate_root {
            let next_root = HybridSecret::generate()?;
            account.apply_root(
                Change::RotateRoot(next_root.public_key().clone()),
                Some(&next_root),
            )?;
            account.root = Some(next_root);
        } else {
            let next = Keys::generate();
            account.apply_root(Change::RotateIdentity(next.public_key().to_bytes()), None)?;
            account.nsec = transport_secret(&next)?;
        }
        account.vault_key = random()?;
        self.stage(account, old, password)
    }

    pub fn revoke(&mut self, id: Digest, password: &[u8]) -> Result<Export> {
        self.require_idle()?;
        let mut account = self.active()?;
        if account.device_id()? == id {
            return Err(AccountStoreError::Unauthorized);
        }
        let old = account.witness.as_ref().and(account.verified_kit);
        account.apply_root(Change::Revoke(id), None)?;
        account.vault_key = random()?;
        self.stage(account, old, password)
    }

    pub fn revoke_others(&mut self, password: &[u8]) -> Result<Export> {
        self.require_idle()?;
        let mut account = self.active()?;
        let retain = account.device_id()?;
        let old = account.witness.as_ref().and(account.verified_kit);
        account.apply_root(Change::RevokeOthers { retain }, None)?;
        account.vault_key = random()?;
        self.stage(account, old, password)
    }

    pub fn refresh_recovery_kit(&mut self, password: &[u8]) -> Result<Export> {
        self.require_idle()?;
        let mut account = self.active()?;
        let old = account.witness.as_ref().and(account.verified_kit);
        account.apply_root(Change::RefreshRecovery, None)?;
        self.stage(account, old, password)
    }

    pub fn resolve_conflict(&mut self, password: &[u8]) -> Result<Export> {
        self.require_idle()?;
        let mut account = self.active()?;
        let old = account.witness.as_ref().and(account.verified_kit);
        let root = account
            .root
            .as_ref()
            .ok_or(AccountStoreError::Unauthorized)?;
        account.ledger.resolve(root)?;
        account.assert_active()?;
        self.stage(account, old, password)
    }

    pub fn restore(
        &mut self,
        opening: Opening,
        proof: &FreshnessProof,
        label: String,
        password: &[u8],
        now: u64,
    ) -> Result<Export> {
        self.require_idle()?;
        let RecoveryActivation {
            kit,
            pin,
            challenge,
        } = opening.activation.ok_or(AccountStoreError::Checkpoint)?;
        let old = kit.version();
        let material = kit.activate(&pin, challenge, proof, now)?;
        let device = HybridSecret::generate()?;
        let leaf = PreparedLeaf::generate(&device)?;
        let first = Device {
            label,
            key: device.public_key().clone(),
            role: DeviceRole::Manager,
        };
        let mut ledger = material.ledger.clone();
        if transport_keys(&material.nsec)?.public_key().to_bytes() != ledger.state()?.npub {
            return Err(AccountStoreError::WrongIdentity);
        }
        let update = ledger.propose(
            Change::Recover(first),
            Authority::Root,
            &material.root,
            None,
        )?;
        ledger.observe(update)?;
        let account = LocalAccount {
            name: material.name.clone(),
            ledger,
            root: Some(material.root.clone()),
            device,
            leaf: Some(leaf),
            nsec: material.nsec,
            vault_key: material.vault_key,
            witness: Some(pin),
            verified_kit: Some(old),
            quarantined: false,
        };
        self.stage(account, Some(old), password)
    }

    pub fn start_pairing(
        &mut self,
        root: Digest,
        label: String,
        now: u64,
    ) -> Result<(Offer, Zeroizing<Vec<u8>>)> {
        self.require_idle()?;
        let waiting = WaitingDevice::begin(root, label, now)?;
        self.save_pairing(waiting)
    }

    pub fn refresh_pair_keys(
        &mut self,
        account: Digest,
        now: u64,
    ) -> Result<(Offer, Zeroizing<Vec<u8>>)> {
        self.require_idle()?;
        let payload = self
            .db
            .query_row(
                "SELECT payload FROM accounts WHERE id=?1",
                [&account[..]],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(AccountStoreError::NoAccount)?;
        let account: LocalAccount = decode(payload)?;
        if account.quarantined {
            return Err(AccountStoreError::Checkpoint);
        }
        let waiting = WaitingDevice::refresh(&account.ledger, account.device.clone(), now)?;
        self.save_pairing(waiting)
    }

    fn save_pairing(&self, waiting: WaitingDevice) -> Result<(Offer, Zeroizing<Vec<u8>>)> {
        let offer = waiting.offer().clone();
        let code = encode(waiting.code())?;
        self.db.execute(
            "INSERT INTO pairing(session,payload) VALUES(?1,?2)",
            params![&offer.session()[..], encode(&waiting)?.as_slice(),],
        )?;
        Ok((offer, code))
    }

    pub fn approve_pairing(
        &mut self,
        offer: &Offer,
        code: &OfferCode,
        password: Option<&[u8]>,
        now: u64,
    ) -> Result<PairingApproval> {
        self.require_idle()?;
        let session = offer.session();
        if used(&self.db, &session)? {
            return Err(AccountStoreError::Replay);
        }
        let mut account = self.active()?;
        account.assert_active()?;
        let old = if offer.is_refresh() {
            None
        } else {
            if account.witness.is_some() && (account.verified_kit.is_none() || password.is_none()) {
                return Err(AccountStoreError::Pending);
            }
            account.witness.as_ref().and(account.verified_kit)
        };
        if offer.is_refresh() && account.witness.is_some() && account.verified_kit.is_none() {
            return Err(AccountStoreError::Pending);
        }
        let (approval, approval_code) = pairing::approve(
            &account.ledger,
            &account.device,
            offer,
            code,
            &Handoff {
                name: account.name.clone(),
                nsec: account.nsec,
                vault_key: account.vault_key,
            },
            now,
        )?;
        account.ledger = approval.registry().clone();
        let pairing = ReadyPairing {
            session,
            label: offer.device().label.clone(),
            expires_at: offer.expires_at()?,
            approval,
            confirmation: approval_code,
        };
        if let Some(old) = old {
            let password = password.ok_or(AccountStoreError::Pending)?;
            return self
                .stage_with_approval(account, Some(old), password, Some(pairing))
                .map(PairingApproval::Pending);
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        save(&tx, &account)?;
        persist_approval(&tx, &account.id()?, &pairing)?;
        tx.commit()?;
        Ok(PairingApproval::Ready {
            approval: Box::new(pairing.approval),
            confirmation: pairing.confirmation,
        })
    }

    pub fn ready_pairing(&self, session: Digest, now: u64) -> Result<(Approval, ApprovalCode)> {
        self.require_idle()?;
        let account = self.active()?;
        account.assert_active()?;
        let entry: ReadyPairing = decode(
            self.db
                .query_row(
                    "SELECT payload FROM pairing_approvals WHERE session=?1 AND account=?2",
                    params![&session[..], &account.id()?[..]],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or(AccountStoreError::Pending)?,
        )?;
        check_approval(&account, &entry, now)?;
        Ok((entry.approval, entry.confirmation))
    }

    pub fn pairing_approvals(&self, now: u64) -> Result<Vec<ReadyPairingSummary>> {
        let account = match self.active() {
            Ok(account) if account.assert_active().is_ok() && self.pending()?.is_none() => account,
            Ok(_) | Err(AccountStoreError::NoAccount) => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut query = self
            .db
            .prepare("SELECT payload FROM pairing_approvals WHERE account=?1")?;
        let mut rows = query.query([&account.id()?[..]])?;
        let mut ready = Vec::new();
        while let Some(row) = rows.next()? {
            let entry: ReadyPairing = decode(row.get(0)?)?;
            if check_approval(&account, &entry, now).is_ok() {
                ready.push(ReadyPairingSummary {
                    session: hex::encode(entry.session),
                    label: entry.label,
                    expires_at: entry.expires_at,
                });
            }
        }
        Ok(ready)
    }

    pub fn finish_pairing(
        &mut self,
        session: Digest,
        approval: Approval,
        code: ApprovalCode,
        now: u64,
    ) -> Result<Digest> {
        self.require_idle()?;
        if used(&self.db, &session)? {
            return Err(AccountStoreError::Replay);
        }
        let waiting: WaitingDevice = decode(
            self.db
                .query_row(
                    "SELECT payload FROM pairing WHERE session=?1",
                    [&session[..]],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or(AccountStoreError::InvalidRequest)?,
        )?;
        let refreshing = waiting.offer().is_refresh();
        let joined = waiting.finish(approval, code, now)?;
        let mut account = LocalAccount {
            name: joined.handoff.name.clone(),
            ledger: joined.registry,
            device: joined.key,
            leaf: Some(joined.leaf),
            nsec: joined.handoff.nsec,
            vault_key: joined.handoff.vault_key,
            root: None,
            witness: None,
            verified_kit: None,
            quarantined: false,
        };
        account.assert_active()?;
        let id = account.id()?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let previous = tx
            .query_row(
                "SELECT payload FROM accounts WHERE id=?1",
                [&id[..]],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .optional()?;
        if let Some(payload) = previous {
            let previous: LocalAccount = decode(payload)?;
            // Re-pair through the regular authenticated offer after a revocation.
            // Never replace a local Root secret or a device still in the trusted roster.
            let next = account
                .ledger
                .extends(previous.ledger.state()?.checkpoint)?;
            if refreshing {
                if previous.quarantined
                    || previous.ledger.conflicted()
                    || next.checkpoint != previous.ledger.state()?.checkpoint
                    || previous.device_id()? != account.device_id()?
                {
                    return Err(AccountStoreError::Unauthorized);
                }
                account.root = previous
                    .root
                    .as_ref()
                    .filter(|root| root.public_key() == &next.root)
                    .cloned();
                account.witness = previous.witness.clone();
                account.verified_kit = previous.verified_kit;
            } else if previous.root.is_some()
                || previous.ledger.conflicted()
                || next.devices.contains_key(&previous.device_id()?)
            {
                return Err(AccountStoreError::Replay);
            }
        } else if refreshing {
            return Err(AccountStoreError::NoAccount);
        }
        consume(&tx, &session)?;
        tx.execute("DELETE FROM pairing WHERE session=?1", [&session[..]])?;
        save(&tx, &account)?;
        select(&tx, &id)?;
        tx.commit()?;
        Ok(id)
    }

    pub fn ledger(&self) -> Result<Ledger> {
        Ok(self.active()?.ledger.clone())
    }

    pub(crate) fn with_native_identity<R>(
        &self,
        operation: impl FnOnce(NativeIdentity<'_>) -> R,
    ) -> Result<R> {
        self.with_native_vault(|identity, _| operation(identity))
    }

    pub(crate) fn with_native_vault<R>(
        &self,
        operation: impl FnOnce(NativeIdentity<'_>, &Digest) -> R,
    ) -> Result<R> {
        self.require_idle()?;
        let account = self.active()?;
        account.assert_active()?;
        Ok(operation(
            NativeIdentity {
                name: &account.name,
                device: &account.device,
                ledger: &account.ledger,
            },
            &account.vault_key,
        ))
    }

    pub(crate) fn with_classic_identity<R>(
        &self,
        operation: impl FnOnce(&[u8; 96]) -> R,
    ) -> Result<R> {
        self.require_idle()?;
        let account = self.active()?;
        account.assert_active()?;
        let state = account.ledger.state()?;
        let mut identity = Zeroizing::new([0; 96]);
        identity[..32].copy_from_slice(&state.checkpoint.account);
        identity[32..64].copy_from_slice(&state.npub);
        identity[64..].copy_from_slice(&account.nsec);
        Ok(operation(&identity))
    }

    pub fn observe(&mut self, update: Update) -> Result<Observed> {
        self.require_idle()?;
        let mut account = self.active()?;
        let result = account.ledger.observe(update)?;
        save(&self.db, &account)?;
        Ok(result)
    }

    pub fn sync_ledger(&mut self, ledger: Ledger) -> Result<Checkpoint> {
        self.require_idle()?;
        let mut account = self.active()?;
        if account.ledger.conflicted() {
            return Err(AccountStoreError::Conflict);
        }
        let state = ledger.extends(account.ledger.state()?.checkpoint)?;
        account.ledger = ledger;
        // Keep the local secrets for recovery. Authority and the transport identity
        // are checked against the new head before the account can be used again.
        save(&self.db, &account)?;
        Ok(state.checkpoint)
    }

    pub fn trust(
        &mut self,
        independently_checked_id: Digest,
        ledger: Ledger,
    ) -> Result<Checkpoint> {
        let old = self
            .db
            .query_row(
                "SELECT payload FROM contacts WHERE id=?1",
                [&independently_checked_id[..]],
                |row| row.get(0),
            )
            .optional()?
            .map(decode::<Checkpoint>)
            .transpose()?;
        let state = match old {
            Some(checkpoint) => ledger.extends(checkpoint)?,
            None if !ledger.conflicted() => ledger.verify(independently_checked_id)?,
            None => return Err(AccountStoreError::Conflict),
        };
        self.db.execute(
            "INSERT INTO contacts(id,payload) VALUES(?1,?2)
            ON CONFLICT(id) DO UPDATE SET payload=excluded.payload",
            params![
                &independently_checked_id[..],
                encode(&state.checkpoint)?.as_slice()
            ],
        )?;
        Ok(state.checkpoint)
    }
}

pub(crate) fn profile_name(value: &str) -> Result<&str> {
    let name = value.trim();
    if name.is_empty() || name.len() > 256 || name.chars().any(char::is_control) {
        return Err(AccountStoreError::InvalidRequest);
    }
    Ok(name)
}

fn transport_keys(bytes: &Digest) -> Result<Keys> {
    Ok(Keys::new(
        SecretKey::from_slice(bytes).map_err(|_| AccountStoreError::WrongIdentity)?,
    ))
}

fn transport_secret(keys: &Keys) -> Result<Digest> {
    keys.secret_key()
        .as_secret_bytes()
        .try_into()
        .map_err(|_| AccountStoreError::WrongIdentity)
}

fn encode(value: &impl Serialize) -> Result<Zeroizing<Vec<u8>>> {
    serde_json::to_vec(value)
        .map(Zeroizing::new)
        .map_err(|_| AccountStoreError::InvalidRequest)
}

fn decode<T: DeserializeOwned>(bytes: Vec<u8>) -> Result<T> {
    let bytes = Zeroizing::new(bytes);
    serde_json::from_slice(&bytes).map_err(|_| AccountStoreError::InvalidAccount)
}

fn save(db: &Connection, account: &LocalAccount) -> Result<()> {
    db.execute(
        "INSERT INTO accounts(id,payload) VALUES(?1,?2)
        ON CONFLICT(id) DO UPDATE SET payload=excluded.payload",
        params![&account.id()?[..], encode(account)?.as_slice()],
    )?;
    Ok(())
}

fn select(db: &Connection, id: &Digest) -> Result<()> {
    db.execute(
        "INSERT INTO selected(slot,account) VALUES(1,?1)
        ON CONFLICT(slot) DO UPDATE SET account=excluded.account",
        [&id[..]],
    )?;
    Ok(())
}

fn consume(db: &Connection, session: &Digest) -> Result<()> {
    if db.execute(
        "INSERT OR IGNORE INTO used_pairing(session) VALUES(?1)",
        [&session[..]],
    )? != 1
    {
        return Err(AccountStoreError::Replay);
    }
    Ok(())
}

fn used(db: &Connection, session: &Digest) -> Result<bool> {
    Ok(db
        .query_row(
            "SELECT 1 FROM used_pairing WHERE session=?1",
            [&session[..]],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

fn persist_approval(db: &Connection, account: &Digest, pairing: &ReadyPairing) -> Result<()> {
    consume(db, &pairing.session)?;
    db.execute(
        "INSERT INTO pairing_approvals(session,account,payload) VALUES(?1,?2,?3)",
        params![
            &pairing.session[..],
            &account[..],
            encode(pairing)?.as_slice()
        ],
    )?;
    Ok(())
}

fn check_approval(account: &LocalAccount, pairing: &ReadyPairing, now: u64) -> Result<()> {
    if now >= pairing.expires_at {
        return Err(AccountStoreError::Expired);
    }
    if account.ledger.state()?.checkpoint != pairing.approval.registry().state()?.checkpoint {
        return Err(AccountStoreError::Checkpoint);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use iskra_x_core::accounts::recovery::WitnessRecord;

    const KEY: Digest = [22; 32];
    const PASSWORD: &[u8] = b"synthetic password for the lab";
    const DEVICE: &str = "Fixture phone";

    fn create(store: &mut AccountStore, name: &str, nsec: Option<&str>) -> Export {
        let export = store
            .register(name.into(), DEVICE.into(), nsec, PASSWORD)
            .unwrap();
        store
            .confirm_export(&export.file, PASSWORD, &export.recovery_key)
            .unwrap();
        export
    }

    fn publish(
        store: &mut AccountStore,
        witness: &mut WitnessRecord,
        independent: &HybridSecret,
        now: u64,
    ) {
        witness
            .advance(
                &store.pending_witness_update().unwrap(),
                &store.pending_ledger().unwrap(),
            )
            .unwrap();
        let challenge = store.confirmation_challenge(now).unwrap();
        let proof = witness.answer(challenge.request(), independent).unwrap();
        store.confirm_witness(challenge, &proof, now + 1).unwrap();
    }

    fn configure(
        store: &mut AccountStore,
        independent: &HybridSecret,
        now: u64,
    ) -> (Export, WitnessPin, WitnessRecord) {
        let pin = WitnessPin {
            record: [7; 32],
            key: independent.public_key().clone(),
        };
        let export = store.configure_witness(pin.clone(), PASSWORD).unwrap();
        let change = store
            .confirm_export(&export.file, PASSWORD, &export.recovery_key)
            .unwrap()
            .unwrap();
        let witness = WitnessRecord::initialize(&change, &store.pending_ledger().unwrap()).unwrap();
        let provision = store.confirmation_challenge(now).unwrap();
        let evidence = witness.answer(provision.request(), independent).unwrap();
        store
            .confirm_witness(provision, &evidence, now + 1)
            .unwrap();
        (export, pin, witness)
    }

    #[test]
    fn profile_rename_checks_selection_and_preserves_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("accounts");
        let mut store = AccountStore::open(&path, &KEY).unwrap();
        create(&mut store, "Original", None);
        let original = store.list().unwrap().remove(0);
        let id: Digest = hex::decode(&original.id).unwrap().try_into().unwrap();
        assert_eq!(
            store.rename_profile([99; 32], "Wrong").unwrap_err(),
            AccountStoreError::WrongIdentity
        );
        assert!(store.rename_profile(id, "bad\nname").is_err());
        store.rename_profile(id, " Edited ").unwrap();
        drop(store);
        let updated = AccountStore::open(&path, &KEY)
            .unwrap()
            .list()
            .unwrap()
            .remove(0);
        assert_eq!(updated.name, "Edited");
        assert_eq!(
            (updated.id, updated.npub, updated.revision),
            (original.id, original.npub, original.revision)
        );
    }

    #[test]
    fn identity_key_alone_restores_address_but_not_devices_or_archive() {
        let dir = tempfile::tempdir().unwrap();
        let mut original = AccountStore::open(&dir.path().join("first"), &KEY).unwrap();
        let key = AccountStore::generate_identity_key().unwrap();
        original
            .import_identity("Alice".into(), DEVICE.into(), &key)
            .unwrap();
        let previous = original.active().unwrap();
        assert!(original.pending_export().unwrap().is_none());
        assert_eq!(
            original.import_identity("Duplicate".into(), DEVICE.into(), &key),
            Err(AccountStoreError::IdentityExists)
        );
        let path = dir.path().join("fresh");
        let mut fresh = AccountStore::open(&path, &KEY).unwrap();
        assert_eq!(
            fresh.import_identity("Alice".into(), DEVICE.into(), "npub1bad"),
            Err(AccountStoreError::WrongIdentity)
        );
        assert!(fresh.list().unwrap().is_empty());
        fresh
            .import_identity("Alice".into(), "New phone".into(), &key)
            .unwrap();
        drop(fresh);
        let fresh = AccountStore::open(&path, &KEY).unwrap();
        let restored = fresh.active().unwrap();
        assert_eq!(
            previous.summary().unwrap().npub,
            restored.summary().unwrap().npub
        );
        assert_ne!(previous.id().unwrap(), restored.id().unwrap());
        assert_ne!(previous.device_id().unwrap(), restored.device_id().unwrap());
        assert_ne!(previous.vault_key, restored.vault_key);
        assert!(restored.assert_active().is_ok());
    }

    #[test]
    fn registration_requires_opening_the_exact_export_and_keeps_multiple_accounts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("accounts");
        let mut store = AccountStore::open(&path, &KEY).unwrap();
        let transport = Keys::generate();
        let imported = transport.secret_key().to_bech32().unwrap();
        let export = store
            .register("First".into(), DEVICE.into(), Some(&imported), PASSWORD)
            .unwrap();
        assert!(store.active_id().unwrap().is_none());
        assert_eq!(
            store
                .confirm_export(b"wrong file", PASSWORD, &export.recovery_key)
                .unwrap_err(),
            AccountStoreError::WrongExport
        );
        assert_eq!(
            store
                .confirm_export(&export.file, b"wrong password", &export.recovery_key)
                .unwrap_err(),
            AccountStoreError::InvalidAccount
        );
        drop(store);
        let mut store = AccountStore::open(&path, &KEY).unwrap();
        store
            .confirm_export(&export.file, PASSWORD, &export.recovery_key)
            .unwrap();
        let first = store.active().unwrap().id().unwrap();
        assert_eq!(
            store.list().unwrap()[0].npub,
            transport.public_key().to_bech32().unwrap()
        );
        create(&mut store, "Second", None);
        assert_eq!(store.list().unwrap().len(), 2);
        assert_ne!(store.active().unwrap().id().unwrap(), first);
        store.select(first).unwrap();
        assert_eq!(store.active().unwrap().name, "First");
        drop(store);
        assert!(AccountStore::open(&path, &[99; 32]).is_err());
        let bytes = std::fs::read(path).unwrap();
        assert!(
            !bytes
                .windows(imported.len())
                .any(|part| part == imported.as_bytes())
        );
    }

    #[test]
    fn pairing_pins_root_and_confirmation_and_never_transfers_root_authority() {
        let dir = tempfile::tempdir().unwrap();
        let mut author = AccountStore::open(&dir.path().join("author"), &KEY).unwrap();
        let path = dir.path().join("new-device");
        let mut receiver = AccountStore::open(&path, &[23; 32]).unwrap();
        create(&mut author, "Fixture", None);
        let id = author.active().unwrap().id().unwrap();
        let (offer, code_json) = receiver
            .start_pairing(id, "Second phone".into(), 100)
            .unwrap();
        let code: OfferCode = serde_json::from_slice(&code_json).unwrap();
        assert!(matches!(
            author.approve_pairing(&offer, &code, None, 220),
            Err(AccountStoreError::Expired)
        ));
        let PairingApproval::Ready {
            approval,
            confirmation: confirm,
        } = author.approve_pairing(&offer, &code, None, 101).unwrap()
        else {
            panic!("ordinary account should approve directly")
        };
        let approval_wire = serde_json::to_vec(&approval).unwrap();
        assert_eq!(
            receiver
                .finish_pairing(
                    offer.session(),
                    serde_json::from_slice(&approval_wire).unwrap(),
                    ApprovalCode { approval: [0; 32] },
                    102
                )
                .unwrap_err(),
            AccountStoreError::InvalidAccount,
        );
        drop(receiver);
        let mut receiver = AccountStore::open(&path, &[23; 32]).unwrap();
        assert_eq!(
            receiver
                .finish_pairing(offer.session(), *approval, confirm, 102)
                .unwrap(),
            id
        );
        let device = receiver.active().unwrap();
        assert!(device.root.is_none());
        assert_eq!(device.nsec, author.active().unwrap().nsec);
        assert_ne!(
            device.device_id().unwrap(),
            author.active().unwrap().device_id().unwrap()
        );
        assert_eq!(
            receiver
                .finish_pairing(
                    offer.session(),
                    serde_json::from_slice(&approval_wire).unwrap(),
                    confirm,
                    103
                )
                .unwrap_err(),
            AccountStoreError::Replay
        );
        let removed = device.device_id().unwrap();
        let rotated = author.rotate(false, PASSWORD).unwrap();
        author
            .confirm_export(&rotated.file, PASSWORD, &rotated.recovery_key)
            .unwrap();
        receiver.sync_ledger(author.ledger().unwrap()).unwrap();
        assert_eq!(
            receiver.active().unwrap().assert_active().unwrap_err(),
            AccountStoreError::WrongIdentity
        );
        let (refresh, code_json) = receiver.refresh_pair_keys(id, 107).unwrap();
        let code: OfferCode = serde_json::from_slice(&code_json).unwrap();
        let PairingApproval::Ready {
            approval,
            confirmation,
        } = author.approve_pairing(&refresh, &code, None, 108).unwrap()
        else {
            panic!("refresh does not change the roster");
        };
        receiver
            .finish_pairing(refresh.session(), *approval, confirmation, 109)
            .unwrap();
        receiver.active().unwrap().assert_active().unwrap();
        assert_eq!(receiver.active().unwrap().device_id().unwrap(), removed);
        assert_eq!(
            receiver.active().unwrap().nsec,
            author.active().unwrap().nsec
        );
        let export = author.revoke(removed, PASSWORD).unwrap();
        author
            .confirm_export(&export.file, PASSWORD, &export.recovery_key)
            .unwrap();
        assert!(
            !author
                .active()
                .unwrap()
                .ledger
                .state()
                .unwrap()
                .devices
                .contains_key(&removed)
        );
        receiver.sync_ledger(author.ledger().unwrap()).unwrap();
        assert!(receiver.refresh_pair_keys(id, 112).is_err());
    }

    #[test]
    fn anchored_pairing_keeps_approval_private_until_publication_and_survives_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("author");
        let mut author = AccountStore::open(&path, &KEY).unwrap();
        let mut receiver = AccountStore::open(&dir.path().join("receiver"), &[23; 32]).unwrap();
        create(&mut author, "Owner", None);
        let independent = HybridSecret::generate().unwrap();
        let (_, _, mut witness) = configure(&mut author, &independent, 80);
        let root = author.active().unwrap().id().unwrap();
        let (offer, code_json) = receiver
            .start_pairing(root, "Replacement".into(), 100)
            .unwrap();
        let code: OfferCode = serde_json::from_slice(&code_json).unwrap();
        assert!(matches!(
            author.approve_pairing(&offer, &code, None, 101),
            Err(AccountStoreError::Pending)
        ));
        let PairingApproval::Pending(export) = author
            .approve_pairing(&offer, &code, Some(PASSWORD), 101)
            .unwrap()
        else {
            panic!("anchored account must stage the approval")
        };
        let session = offer.session();
        assert_eq!(
            author.pending_export().unwrap().unwrap().pairing_session,
            Some(hex::encode(session))
        );
        assert!(matches!(
            author.ready_pairing(session, 102),
            Err(AccountStoreError::Pending)
        ));
        assert!(author.pairing_approvals(102).unwrap().is_empty());
        assert_eq!(
            author
                .active()
                .unwrap()
                .ledger
                .state()
                .unwrap()
                .devices
                .len(),
            1
        );
        author
            .confirm_export(&export.file, PASSWORD, &export.recovery_key)
            .unwrap()
            .unwrap();
        drop(author);

        let mut author = AccountStore::open(&path, &KEY).unwrap();
        assert!(author.pending_export().unwrap().unwrap().confirmed);
        assert!(matches!(
            author.ready_pairing(session, 103),
            Err(AccountStoreError::Pending)
        ));
        publish(&mut author, &mut witness, &independent, 103);
        assert!(author.pending_export().unwrap().is_none());
        drop(author);

        let mut author = AccountStore::open(&path, &KEY).unwrap();
        assert_eq!(
            author.pairing_approvals(105).unwrap()[0].session,
            hex::encode(session)
        );
        let (approval, confirm) = author.ready_pairing(session, 105).unwrap();
        assert_eq!(
            receiver
                .finish_pairing(session, approval, confirm, 105)
                .unwrap(),
            root
        );
        assert!(matches!(
            author.approve_pairing(&offer, &code, Some(PASSWORD), 106),
            Err(AccountStoreError::Replay)
        ));

        let revoked = author.revoke_others(PASSWORD).unwrap();
        author
            .confirm_export(&revoked.file, PASSWORD, &revoked.recovery_key)
            .unwrap()
            .unwrap();
        publish(&mut author, &mut witness, &independent, 107);
        assert!(matches!(
            author.ready_pairing(session, 109),
            Err(AccountStoreError::Checkpoint)
        ));
        assert!(author.pairing_approvals(109).unwrap().is_empty());
        receiver.sync_ledger(author.ledger().unwrap()).unwrap();
        assert_eq!(
            receiver.active().unwrap().assert_active(),
            Err(AccountStoreError::Unauthorized)
        );
        assert!(!receiver.list().unwrap()[0].active);
        assert!(receiver.select(root).is_err());
    }

    #[test]
    fn recovery_kit_opens_a_portable_vault_without_activating_a_device() {
        use std::{
            ffi::{CStr, CString},
            fs::File,
            io::Cursor,
        };

        use base64::{Engine as _, engine::general_purpose::STANDARD};
        use iskra_x_core::vault::{MessageSnapshot, SnapshotValue};
        use serde_json::{Value, json};

        use crate::{
            account_api::{
                iskra_x_account_close, iskra_x_account_free, iskra_x_account_open_recovery,
                iskra_x_account_request,
            },
            vault_store::VaultStore,
        };

        let dir = tempfile::tempdir().unwrap();
        let create_store = |name| AccountStore::open(&dir.path().join(name), &KEY).unwrap();
        let mut writer = create_store("origin");
        let kit = create(&mut writer, "Owner", None);
        let account = writer.active().unwrap();
        let mut journal = VaultStore::open(
            &dir.path().join("journal"),
            &[24; 32],
            account.id().unwrap(),
            account.vault_key,
        )
        .unwrap();
        let text = |id, body: &str| MessageSnapshot {
            id: [id; 32],
            revision: 1,
            value: SnapshotValue::Text(body.into()),
        };
        let first = journal
            .append(
                None,
                [vec![text(41, "old revision"), text(42, "deleted history")]],
            )
            .unwrap();
        let older = {
            let mut bytes = Vec::new();
            assert_eq!(journal.export_file(&mut bytes).unwrap(), first);
            VaultFile::open(Cursor::new(bytes)).unwrap()
        };
        let second = journal
            .append(
                Some(first),
                [vec![
                    MessageSnapshot {
                        revision: 2,
                        ..text(41, "<script>safe export</script>")
                    },
                    MessageSnapshot {
                        id: [42; 32],
                        revision: 2,
                        value: SnapshotValue::Deleted,
                    },
                    MessageSnapshot {
                        id: [43; 32],
                        revision: 1,
                        value: SnapshotValue::ViewOnce,
                    },
                ]],
            )
            .unwrap();
        let path = dir.path().join("history.iskravault");
        let mut destination = File::create_new(&path).unwrap();
        assert_eq!(journal.export_file(&mut destination).unwrap(), second);
        destination.sync_all().unwrap();
        drop(destination);
        drop(journal);
        drop(writer);

        let reader = Opening::new(&kit.file, PASSWORD, &kit.recovery_key, None, 1).unwrap();
        assert!(reader.request().is_none());
        let file = VaultFile::open(File::open(&path).unwrap()).unwrap();
        assert_eq!(file.advertised_head(), second);
        let archive = reader.restore_vault_file(&file, second, &[]).unwrap();
        assert!(archive.missing.is_empty());
        assert_eq!(archive.records().count(), 2);
        let html = archive.export_html();
        assert!(html.contains("&lt;script&gt;safe export&lt;/script&gt;"));
        assert!(!html.contains("<script>"));
        let json = String::from_utf8(archive.export_json().unwrap()).unwrap();
        assert!(!json.contains("view_once"));
        assert!(!json.contains("deleted history"));
        assert!(!json.contains("old revision"));
        assert!(matches!(
            reader.restore_vault_file(&older, second, &[]),
            Err(VaultError::Checkpoint)
        ));

        let recovery_store = CString::new(dir.path().join("recovery").to_str().unwrap()).unwrap();
        let handle =
            unsafe { iskra_x_account_open_recovery(recovery_store.as_ptr(), KEY.as_ptr()) };
        assert_ne!(handle, 0);
        let request = |command: Value| {
            let body = serde_json::to_vec(&command).unwrap();
            let output = unsafe { iskra_x_account_request(handle, body.as_ptr(), body.len()) };
            assert!(!output.is_null());
            let reply: Value =
                unsafe { serde_json::from_slice(CStr::from_ptr(output).to_bytes()).unwrap() };
            unsafe { iskra_x_account_free(output) };
            reply
        };
        let preview = |checkpoint: Head| {
            json!({"command":"preview_vault_file","path":path,"revision":checkpoint.revision,
                   "hash":hex::encode(checkpoint.hash)})
        };
        let output = dir.path().join("chosen");
        std::fs::create_dir(&output).unwrap();
        let export = |format| {
            json!({"command":"export_vault_file","path":path,"revision":second.revision,
                   "hash":hex::encode(second.hash),"destination":output,"format":format})
        };
        assert_eq!(request(preview(second))["error"], "no_account");
        assert_eq!(request(export("html"))["error"], "no_account");
        assert_eq!(
            request(
                json!({"command":"open_recovery","file":STANDARD.encode(&kit.file),
                           "password":std::str::from_utf8(PASSWORD).unwrap(),
                           "recovery_key":kit.recovery_key.as_str()})
            )["data"]["access"],
            "archive_only"
        );
        assert_eq!(request(preview(first))["error"], "checkpoint");
        assert_eq!(
            request(preview(second))["data"],
            json!({"total":1,"missing":0,"messages":[{"id":hex::encode([41;32]),
                   "text":"<script>safe export</script>","truncated":false}]})
        );
        let html_export = request(export("html"));
        let html_path = output.join(html_export["data"]["filename"].as_str().unwrap());
        assert_eq!(std::fs::read_to_string(&html_path).unwrap(), html);
        std::fs::write(&html_path, "User-owned copy").unwrap();
        assert_eq!(request(export("html"))["error"], "file_exists");
        assert_eq!(
            std::fs::read_to_string(&html_path).unwrap(),
            "User-owned copy"
        );
        let json_export = request(export("json"));
        let json_path = output.join(json_export["data"]["filename"].as_str().unwrap());
        assert_eq!(std::fs::read_to_string(&json_path).unwrap(), json);
        assert_eq!(std::fs::read_dir(&output).unwrap().count(), 2);
        assert!(request(json!({"command":"list"}))["data"]["selected"].is_null());
        assert!(request(json!({"command":"close_recovery"}))["error"].is_null());
        assert_eq!(request(preview(second))["error"], "no_account");
        iskra_x_account_close(handle);

        let mut other = create_store("other");
        let other_kit = create(&mut other, "Other", None);
        let wrong =
            Opening::new(&other_kit.file, PASSWORD, &other_kit.recovery_key, None, 1).unwrap();
        assert!(matches!(
            wrong.restore_vault_file(&file, second, &[]),
            Err(VaultError::Authentication)
        ));
        let mut broken = std::fs::read(path).unwrap();
        assert!(
            !broken
                .windows(html.len())
                .any(|window| window == html.as_bytes())
        );
        assert!(
            !broken
                .windows(b"safe export".len())
                .any(|window| window == b"safe export")
        );
        assert!(VaultFile::open(Cursor::new(&broken[..broken.len() - 1])).is_err());
        *broken.last_mut().unwrap() ^= 1;
        let damaged = VaultFile::open(Cursor::new(broken)).unwrap();
        assert!(
            !reader
                .restore_vault_file(&damaged, second, &[])
                .unwrap()
                .missing
                .is_empty()
        );
        assert!(
            reader
                .restore_vault_file(&damaged, second, &[&file])
                .unwrap()
                .missing
                .is_empty()
        );
    }

    #[test]
    fn clean_restore_requires_an_independent_current_response_and_new_verified_export() {
        let dir = tempfile::tempdir().unwrap();
        let mut source = AccountStore::open(&dir.path().join("original"), &KEY).unwrap();
        let unanchored = create(&mut source, "Owner", None);
        let owner = source.active().unwrap();
        let id = owner.id().unwrap();
        let old_device = owner.device_id().unwrap();
        let segment = ArchiveSegment::seal(id, &owner.vault_key, [9; 32], b"old history").unwrap();
        let independent = HybridSecret::generate().unwrap();
        let (first, pin, mut witness) = configure(&mut source, &independent, 1);
        let pre_pin = Opening::new(
            &unanchored.file,
            PASSWORD,
            &unanchored.recovery_key,
            Some(pin.clone()),
            3,
        )
        .unwrap();
        assert!(pre_pin.request().is_none());
        let current = source.refresh_recovery_kit(PASSWORD).unwrap();
        let change = source
            .confirm_export(&current.file, PASSWORD, &current.recovery_key)
            .unwrap()
            .unwrap();
        publish(&mut source, &mut witness, &independent, 4);

        let mut recovered = AccountStore::open(&dir.path().join("clean"), &[24; 32]).unwrap();
        let stale = Opening::new(
            &first.file,
            PASSWORD,
            &first.recovery_key,
            Some(pin.clone()),
            6,
        )
        .unwrap();
        assert_eq!(&stale.read_archive(&segment).unwrap()[..], b"old history");
        let says_current = witness
            .answer(stale.request().unwrap(), &independent)
            .unwrap();
        assert!(matches!(
            recovered.restore(stale, &says_current, "New phone".into(), PASSWORD, 7),
            Err(AccountStoreError::Checkpoint)
        ));
        let open = Opening::new(&current.file, PASSWORD, &current.recovery_key, None, 8).unwrap();
        assert!(open.request().is_none());
        assert!(open.activation.is_none());
        assert_eq!(&open.read_archive(&segment).unwrap()[..], b"old history");
        assert!(recovered.active_id().unwrap().is_none());

        let substituted = WitnessPin {
            record: pin.record,
            key: HybridSecret::generate().unwrap().public_key().clone(),
        };
        let archive = Opening::new(
            &current.file,
            PASSWORD,
            &current.recovery_key,
            Some(substituted),
            9,
        )
        .unwrap();
        assert!(archive.request().is_none());
        assert!(archive.activation.is_none());
        assert_eq!(&archive.read_archive(&segment).unwrap()[..], b"old history");
        let restore = Opening::new(
            &current.file,
            PASSWORD,
            &current.recovery_key,
            Some(pin.clone()),
            10,
        )
        .unwrap();
        let witness_reply = witness
            .answer(restore.request().unwrap(), &independent)
            .unwrap();
        let replacement = recovered
            .restore(restore, &witness_reply, "Replacement".into(), PASSWORD, 11)
            .unwrap();
        let update = recovered
            .confirm_export(&replacement.file, PASSWORD, &replacement.recovery_key)
            .unwrap()
            .unwrap();
        assert!(recovered.active_id().unwrap().is_none());
        assert!(witness.advance(&change, &source.ledger().unwrap()).is_err());
        witness
            .advance(&update, &recovered.pending_ledger().unwrap())
            .unwrap();
        let challenge = recovered.confirmation_challenge(12).unwrap();
        let proof = witness.answer(challenge.request(), &independent).unwrap();
        recovered.confirm_witness(challenge, &proof, 13).unwrap();
        let replacement_account = recovered.active().unwrap();
        assert_eq!(replacement_account.id().unwrap(), id);
        assert_ne!(replacement_account.device_id().unwrap(), old_device);
        assert!(
            !replacement_account
                .ledger
                .state()
                .unwrap()
                .devices
                .contains_key(&old_device)
        );
    }

    #[test]
    fn authenticated_competing_kit_retires_confirmed_candidate_and_quarantines_previous_authority()
    {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("primary");
        let secondary_path = dir.path().join("secondary");
        let mut primary = AccountStore::open(&path, &KEY).unwrap();
        create(&mut primary, "Owner", None);
        let independent = HybridSecret::generate().unwrap();
        let (_, _, mut witness) = configure(&mut primary, &independent, 80);
        let root = primary.active().unwrap().id().unwrap();
        drop(primary);
        std::fs::copy(&path, &secondary_path).unwrap();
        let mut primary = AccountStore::open(&path, &KEY).unwrap();
        let mut secondary = AccountStore::open(&secondary_path, &KEY).unwrap();
        for store in [&mut primary, &mut secondary] {
            let candidate = store.refresh_recovery_kit(PASSWORD).unwrap();
            store
                .confirm_export(&candidate.file, PASSWORD, &candidate.recovery_key)
                .unwrap()
                .unwrap();
        }

        let before = secondary.confirmation_challenge(90).unwrap();
        let old_proof = witness.answer(before.request(), &independent).unwrap();
        assert_eq!(
            secondary.settle_witness(before, &old_proof, 91),
            Err(AccountStoreError::Checkpoint)
        );
        assert!(secondary.pending_export().unwrap().unwrap().confirmed);

        publish(&mut primary, &mut witness, &independent, 92);
        let losing = secondary.confirmation_challenge(94).unwrap();
        let fresh = witness.answer(losing.request(), &independent).unwrap();
        assert_eq!(
            secondary.settle_witness(losing, &fresh, 95),
            Ok(WitnessSettlement::Superseded)
        );
        drop(secondary);

        let mut secondary = AccountStore::open(&secondary_path, &KEY).unwrap();
        assert!(secondary.pending_export().unwrap().is_none());
        assert!(secondary.list().unwrap()[0].quarantined);
        assert_eq!(secondary.select(root), Err(AccountStoreError::Checkpoint));
        assert!(matches!(
            secondary.refresh_recovery_kit(PASSWORD),
            Err(AccountStoreError::Checkpoint)
        ));
    }
}
