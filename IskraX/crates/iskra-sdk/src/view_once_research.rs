//! Local consume-before-release experiment. No app entry point, relay command,
//! or persistent attachment key is introduced by this test fixture.

use std::{
    collections::BTreeMap,
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Barrier, mpsc},
    thread,
    time::Duration,
};

use iskra_x_core::{
    Profile,
    accounts::{
        Digest, HybridSecret,
        delivery::{DeliverySecret, Purpose},
        native_leaf::{BasicIdentity, LeafAttestation},
        pairing::PreparedLeaf,
        registry::{Authority, Change, Device, DeviceRole, Ledger},
    },
    attachment_message::AttachmentMessage,
    media::{ChunkStore, Manifest},
    vault::{MessageSnapshot, Mirror, SnapshotValue, Vault},
};
use rusqlite::{Connection, TransactionBehavior, params};
use zeroize::Zeroizing;

use crate::{
    attachment_store::{AttachmentJobs, AttachmentStore},
    storage::apply_key,
};

#[path = "view_once_group_tests.rs"]
mod group;

const JOURNAL_KEY: Digest = [21; 32];
const ROOM: Digest = [22; 32];
const OFFER_ID: Digest = [23; 32];
const CRASH_BINDING: Binding = Binding {
    root: [24; 32],
    device: [25; 32],
};
const MEDIA: &[u8] = b"synthetic one-view media marker";
const CHILD_PATH: &str = "ISKRA_X_VIEW_ONCE_RESEARCH_DB";
const CHILD_PHASE: &str = "ISKRA_X_VIEW_ONCE_RESEARCH_PHASE";
const CHILD_READY: &str = "view once crash boundary reached";

#[derive(Clone, Copy, PartialEq)]
enum Boundary {
    BeforeCommit,
    AfterCommit,
}

#[derive(Clone, Copy)]
struct Binding {
    root: Digest,
    device: Digest,
}

fn journal(path: &Path) -> Connection {
    let db = Connection::open(path).unwrap();
    db.busy_timeout(Duration::from_secs(3)).unwrap();
    apply_key(&db, &JOURNAL_KEY).unwrap();
    db.execute_batch("PRAGMA synchronous=FULL; PRAGMA temp_store=MEMORY;")
        .unwrap();
    db
}

fn issue(path: &Path, recipient: Binding) {
    let db = journal(path);
    db.execute_batch(
        "CREATE TABLE offers (
            id BLOB PRIMARY KEY CHECK(length(id)=32),
            account BLOB NOT NULL CHECK(length(account)=32),
            device BLOB NOT NULL CHECK(length(device)=32),
            spent INTEGER NOT NULL DEFAULT 0 CHECK(spent IN (0,1))
         ) STRICT;",
    )
    .unwrap();
    db.execute(
        "INSERT INTO offers(id,account,device) VALUES(?1,?2,?3)",
        params![&OFFER_ID[..], &recipient.root[..], &recipient.device[..]],
    )
    .unwrap();
}

fn consume<T>(
    db: &mut Connection,
    recipient: Binding,
    mut cancelled: impl FnMut(Boundary) -> bool,
    release: impl FnOnce() -> T,
) -> Option<T> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let updated = tx
        .execute(
            "UPDATE offers SET spent=1 WHERE id=?1 AND account=?2 AND device=?3 AND spent=0",
            params![&OFFER_ID[..], &recipient.root[..], &recipient.device[..]],
        )
        .unwrap();
    if updated != 1 || cancelled(Boundary::BeforeCommit) {
        return None;
    }
    tx.commit().unwrap();
    (!cancelled(Boundary::AfterCommit)).then(release)
}

fn assert_refused(path: &Path, recipient: Binding) {
    assert!(consume::<()>(&mut journal(path), recipient, |_| false, || unreachable!()).is_none());
}

#[derive(Default)]
struct MemoryChunks(BTreeMap<Digest, Vec<u8>>);

impl ChunkStore for MemoryChunks {
    fn put(&mut self, hash: Digest, ciphertext: &[u8]) -> io::Result<()> {
        self.0.insert(hash, ciphertext.to_owned());
        Ok(())
    }

    fn get(&self, hash: &Digest, length: usize) -> io::Result<Option<Vec<u8>>> {
        Ok(self
            .0
            .get(hash)
            .filter(|bytes| bytes.len() == length)
            .cloned())
    }
}

impl Mirror for MemoryChunks {
    fn get(&self, hash: &Digest, limit: usize) -> Option<Vec<u8>> {
        self.0
            .get(hash)
            .filter(|bytes| bytes.len() <= limit)
            .cloned()
    }
}

#[test]
fn exact_same_root_device_and_concurrent_claim_are_enforced() {
    let root = HybridSecret::generate().unwrap();
    let phone = HybridSecret::generate().unwrap();
    let tablet = HybridSecret::generate().unwrap();
    let mut ledger = Ledger::new(
        &root,
        [7; 32],
        Device {
            label: "Synthetic phone".into(),
            key: phone.public_key().clone(),
            role: DeviceRole::Manager,
        },
    )
    .unwrap();
    let add = ledger
        .propose(
            Change::Add(Device {
                label: "Synthetic tablet".into(),
                key: tablet.public_key().clone(),
                role: DeviceRole::Member,
            }),
            Authority::Root,
            &root,
            None,
        )
        .unwrap();
    ledger.observe(add).unwrap();
    let checkpoint = ledger.state().unwrap().checkpoint;
    let package = |device| {
        PreparedLeaf::generate(device)
            .unwrap()
            .key_package()
            .unwrap()
    };
    let phone_package = package(&phone);
    let tablet_package = package(&tablet);
    let attest = |device, package: &[u8]| {
        LeafAttestation::issue(checkpoint, device, BasicIdentity::Device, package, &ledger)
            .unwrap()
            .verify(checkpoint, package, &ledger)
            .unwrap()
    };
    let phone_leaf = attest(&phone, &phone_package);
    let tablet_leaf = attest(&tablet, &tablet_package);
    let phone_secret = DeliverySecret::generate().unwrap();
    let tablet_secret = DeliverySecret::generate().unwrap();
    let phone_address = phone_secret
        .advertise(&phone_leaf, &phone_package, &phone, [31; 32], 100, 120)
        .unwrap();
    let tablet_address = tablet_secret
        .advertise(&tablet_leaf, &tablet_package, &tablet, [32; 32], 100, 120)
        .unwrap();
    let recipient = phone_address
        .verify(&phone_leaf, &phone_package, &ledger, 104)
        .unwrap();
    let sibling = tablet_address
        .verify(&tablet_leaf, &tablet_package, &ledger, 104)
        .unwrap();
    let phone_binding = Binding {
        root: checkpoint.account,
        device: phone_leaf.device(),
    };
    let tablet_binding = Binding {
        root: checkpoint.account,
        device: tablet_leaf.device(),
    };

    let mut chunks = MemoryChunks::default();
    let manifest =
        Manifest::prepare(MEDIA, ROOM, MEDIA.len() as u64, &mut chunks, &|| false).unwrap();
    let descriptor = Zeroizing::new(serde_json::to_vec(&manifest).unwrap());
    // Exercise the existing recipient primitive in memory. Application is the
    // test's generic purpose and no production transport parses this descriptor.
    let sealed = recipient
        .seal(Purpose::Application, &descriptor, 105)
        .unwrap();
    assert!(tablet_secret.open(&sibling, &sealed, 106).is_err());
    assert!(AttachmentMessage::decode_mls(&sealed).is_err());

    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("view-once.sqlite3");
    issue(&path, phone_binding);
    let ordinary_cache = folder.path().join("ordinary-ciphertext");
    let _ordinary_store = AttachmentStore::open(&ordinary_cache).unwrap();
    let ordinary_jobs =
        AttachmentJobs::open(&folder.path().join("ordinary-jobs.sqlite3"), &JOURNAL_KEY).unwrap();
    assert_refused(&path, tablet_binding);
    let unrelated = Binding {
        root: [33; 32],
        device: phone_leaf.device(),
    };
    assert_refused(&path, unrelated);

    let first_db = journal(&path);
    let second_db = journal(&path);
    let barrier = Barrier::new(2);
    thread::scope(|scope| {
        let race = |mut db| {
            barrier.wait();
            consume(
                &mut db,
                phone_binding,
                |_| false,
                || {
                    let (purpose, body) = phone_secret.open(&recipient, &sealed, 106).unwrap();
                    assert_eq!(purpose, Purpose::Application);
                    let manifest: Manifest = serde_json::from_slice(&body).unwrap();
                    let released = manifest
                        .read_chunk(Profile::Native, ROOM, 0, &chunks)
                        .unwrap();
                    assert_eq!(&released[..], MEDIA);
                },
            )
            .is_some()
        };
        let first = scope.spawn(move || race(first_db));
        let second = scope.spawn(move || race(second_db));
        assert_ne!(first.join().unwrap(), second.join().unwrap());
    });
    assert_refused(&path, phone_binding);
    assert!(
        Connection::open(&path)
            .unwrap()
            .query_row("SELECT count(*) FROM offers", [], |row| row
                .get::<_, i64>(0))
            .is_err()
    );
    assert!(ordinary_jobs.load(OFFER_ID).unwrap().is_none());
    assert_eq!(ordinary_cache.read_dir().unwrap().count(), 0);

    let vault = Vault::new(checkpoint.account, [34; 32]);
    let page = vault
        .append(
            None,
            vec![vec![
                MessageSnapshot {
                    id: OFFER_ID,
                    revision: 1,
                    value: SnapshotValue::ViewOnce,
                },
                MessageSnapshot {
                    id: [35; 32],
                    revision: 1,
                    value: SnapshotValue::Text("regular archive control".into()),
                },
            ]],
        )
        .unwrap();
    let vault_objects = MemoryChunks(page.objects.into_iter().collect());
    let archive = vault
        .restore(page.head, page.head, &[&vault_objects])
        .unwrap();
    assert!(archive.missing.is_empty());
    let records: Vec<_> = archive.records().collect();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].id, [35; 32]);
}

struct CrashProcess(Child);

impl Drop for CrashProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn crash_at(path: &Path, phase: &str) {
    let mut child = CrashProcess(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "view_once_research::crash_child",
                "--ignored",
                "--nocapture",
            ])
            .env(CHILD_PATH, path)
            .env(CHILD_PHASE, phase)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stdout = child.0.stdout.take().unwrap();
    let (send, receive) = mpsc::channel();
    let reader = thread::spawn(move || {
        if BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
            .any(|line| line.contains(CHILD_READY))
        {
            let _ = send.send(());
        }
    });
    receive.recv_timeout(Duration::from_secs(10)).unwrap();
    child.0.kill().unwrap();
    assert!(!child.0.wait().unwrap().success());
    reader.join().unwrap();
}

#[test]
fn process_kill_before_commit_rolls_back_and_after_commit_spends() {
    let folder = tempfile::tempdir().unwrap();
    let before = folder.path().join("before.sqlite3");
    issue(&before, CRASH_BINDING);
    crash_at(&before, "before");
    assert!(consume(&mut journal(&before), CRASH_BINDING, |_| false, || ()).is_some());

    let after = folder.path().join("after.sqlite3");
    issue(&after, CRASH_BINDING);
    crash_at(&after, "after");
    assert_refused(&after, CRASH_BINDING);
}

#[test]
fn cancellation_releases_no_bytes_and_only_the_commit_spends() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("cancel.sqlite3");
    issue(&path, CRASH_BINDING);
    for stop in [Boundary::BeforeCommit, Boundary::AfterCommit] {
        let mut reached = false;
        assert!(
            consume::<()>(
                &mut journal(&path),
                CRASH_BINDING,
                |phase| {
                    reached |= phase == stop;
                    reached
                },
                || unreachable!()
            )
            .is_none()
        );
        assert!(reached);
    }
    assert_refused(&path, CRASH_BINDING);
}

#[test]
#[ignore = "started by the parent fixture and killed at the commit boundary"]
fn crash_child() {
    let Some(path) = std::env::var_os(CHILD_PATH).map(PathBuf::from) else {
        return;
    };
    let stop = match std::env::var(CHILD_PHASE).unwrap().as_str() {
        "before" => Boundary::BeforeCommit,
        "after" => Boundary::AfterCommit,
        _ => unreachable!(),
    };
    consume(
        &mut journal(&path),
        CRASH_BINDING,
        |boundary| {
            if boundary == stop {
                println!("{CHILD_READY}");
                io::stdout().flush().unwrap();
                loop {
                    thread::park();
                }
            }
            false
        },
        || panic!("the crash fixture may never release bytes"),
    );
}
