use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    time::Duration,
};

use iskra_x_core::accounts::{
    Digest, HybridPublic, HybridSecret, live_head,
    recovery::{FreshnessProof, FreshnessRequest, WitnessPin, WitnessUpdate},
    registry::{Device, DeviceRole, Ledger},
};
use iskra_x_sdk::accounts::{AccountStore, AccountStoreError, Export, Opening};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

const PASSWORD: &[u8] = b"synthetic password for independent witness verification";

struct Witness {
    directory: PathBuf,
}

impl Witness {
    fn new(directory: PathBuf) -> Self {
        let witness = Self { directory };
        assert!(witness.command("init").output().unwrap().status.success());
        witness
    }

    fn command(&self, action: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_iskra-x-witness"));
        command
            .arg(&self.directory)
            .arg(action)
            .stdin(Stdio::null());
        command
    }

    fn pin(&self) -> WitnessPin {
        parse(self.command("provision").output().unwrap())
    }

    fn answer(&self, file: &Path, request: FreshnessRequest) -> FreshnessProof {
        fs::write(file, serde_json::to_vec(&request).unwrap()).unwrap();
        parse(self.command("answer").arg(file).output().unwrap())
    }
}

fn parse<T: DeserializeOwned>(output: Output) -> T {
    assert!(output.status.success());
    serde_json::from_slice(&output.stdout).unwrap()
}

#[derive(Serialize)]
struct Publication {
    witness_update: WitnessUpdate,
    ledger: Ledger,
}

fn prepare_publication(store: &mut AccountStore, path: &Path, export: &Export) {
    let update = store
        .confirm_export(&export.file, PASSWORD, &export.recovery_key)
        .unwrap()
        .unwrap();
    let bytes = serde_json::to_vec(&Publication {
        witness_update: update,
        ledger: store.pending_ledger().unwrap(),
    })
    .unwrap();
    fs::write(path, bytes).unwrap();
}

#[test]
fn independent_witness_serializes_competing_recoveries_from_the_same_export() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let witness = Witness::new(root.join("independent-witness"));
    let pin = witness.pin();
    let request_file = root.join("request.json");

    let mut original = AccountStore::open(&root.join("original.sqlite3"), &[41; 32]).unwrap();
    let initial = original
        .register(
            "Fixture account".into(),
            "First device".into(),
            None,
            PASSWORD,
        )
        .unwrap();
    original
        .confirm_export(&initial.file, PASSWORD, &initial.recovery_key)
        .unwrap();
    let primary_id = original.active_id().unwrap().unwrap();
    let old_device_id = original.list().unwrap()[0].devices[0].id.clone();
    let anchor = original.configure_witness(pin.clone(), PASSWORD).unwrap();
    let original_update = root.join("original-publication.json");
    prepare_publication(&mut original, &original_update, &anchor);
    assert!(
        witness
            .command("publish")
            .arg(&original_update)
            .output()
            .unwrap()
            .status
            .success()
    );
    let provision = original.confirmation_challenge(1).unwrap();
    let proof = witness.answer(&request_file, provision.request());
    original.confirm_witness(provision, &proof, 2).unwrap();
    drop(original);

    let mut candidates: Vec<_> = (0..2)
        .map(|index| {
            let mut store = AccountStore::open(
                &root.join(format!("installation-{index}.sqlite3")),
                &[42 + index; 32],
            )
            .unwrap();
            let opening = Opening::new(
                &anchor.file,
                PASSWORD,
                &anchor.recovery_key,
                Some(pin.clone()),
                3,
            )
            .unwrap();
            let proof = witness.answer(&request_file, opening.request().unwrap());
            let replacement = store
                .restore(opening, &proof, format!("Replacement {index}"), PASSWORD, 4)
                .unwrap();
            let publication = root.join(format!("replacement-{index}.json"));
            prepare_publication(&mut store, &publication, &replacement);
            assert!(store.active_id().unwrap().is_none());
            (store, publication)
        })
        .collect();

    // Both clients produced valid successors of the same checkpoint. The CLI
    // opens separate connections and permits exactly one persisted successor.
    let mut writers: Vec<_> = candidates
        .iter()
        .map(|(_, file)| {
            witness
                .command("publish")
                .arg(file)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    let statuses: Vec<_> = writers
        .iter_mut()
        .map(|child| child.wait().unwrap().success())
        .collect();
    assert_eq!(statuses.iter().filter(|&&success| success).count(), 1);
    assert!(
        !witness
            .command("publish")
            .arg(original_update)
            .output()
            .unwrap()
            .status
            .success()
    );

    for ((store, _), accepts) in candidates.iter_mut().zip(statuses) {
        let challenge = store.confirmation_challenge(5).unwrap();
        // A fresh answer signed by the real witness may still refer to the
        // other candidate at the same revision. The exact Kit must match.
        let proof = witness.answer(&request_file, challenge.request());
        let decision = store.confirm_witness(challenge, &proof, 6);
        if accepts {
            decision.unwrap();
            assert_eq!(
                store.active_id().unwrap().as_deref(),
                Some(primary_id.as_str())
            );
            let devices = &store.list().unwrap()[0].devices;
            assert_eq!(devices.len(), 1);
            assert_ne!(devices[0].id, old_device_id);
        } else {
            assert_eq!(decision.unwrap_err(), AccountStoreError::Checkpoint);
            assert!(store.active_id().unwrap().is_none());
        }
    }

    let stale = Opening::new(&anchor.file, PASSWORD, &anchor.recovery_key, Some(pin), 7).unwrap();
    let proof = witness.answer(&request_file, stale.request().unwrap());
    let mut stale_recovery = AccountStore::open(&root.join("stale.sqlite3"), &[44; 32]).unwrap();
    assert!(matches!(
        stale_recovery.restore(stale, &proof, "Another device".into(), PASSWORD, 8),
        Err(AccountStoreError::Checkpoint)
    ));
}

struct WitnessServer(Child);

impl Drop for WitnessServer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn live_witness_cli_serves_an_independent_signed_checkpoint() {
    #[derive(Deserialize)]
    struct PinFile {
        account: Digest,
        key: HybridPublic,
    }

    let temp = tempfile::tempdir().unwrap();
    let witness = Witness::new(temp.path().join("witness"));
    let owner = HybridSecret::generate().unwrap();
    let device = HybridSecret::generate().unwrap();
    let ledger = Ledger::new(
        &owner,
        [1; 32],
        Device {
            label: "Fixture device".into(),
            key: device.public_key().clone(),
            role: DeviceRole::Manager,
        },
    )
    .unwrap();
    let checkpoint = ledger.state().unwrap().checkpoint;
    let pin: PinFile = parse(
        witness
            .command("provision-live")
            .arg(hex::encode(checkpoint.account))
            .output()
            .unwrap(),
    );
    let pin = live_head::WitnessPin::new(pin.account, pin.key).unwrap();
    let publication = temp.path().join("ledger.json");
    fs::write(&publication, serde_json::to_vec(&ledger).unwrap()).unwrap();
    let published = witness
        .command("publish-live")
        .arg(publication)
        .output()
        .unwrap();
    assert!(published.status.success());

    let mut server = WitnessServer(
        witness
            .command("serve-live")
            .arg("127.0.0.1:0")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut address = String::new();
    BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut address)
        .unwrap();
    let address: SocketAddr = address.trim().parse().unwrap();
    let timeout = Duration::from_secs(3);
    let mut stream = TcpStream::connect_timeout(&address, timeout).unwrap();
    stream.set_read_timeout(Some(timeout)).unwrap();
    stream.set_write_timeout(Some(timeout)).unwrap();
    let challenge = live_head::Challenge::start(&pin, checkpoint, 1).unwrap();
    let request = serde_json::to_vec(&challenge.request()).unwrap();
    write!(
        stream,
        "POST /iskra-x/live-head HTTP/1.1\r\nHost: local\r\nContent-Length: {}\r\n\r\n",
        request.len()
    )
    .unwrap();
    stream.write_all(&request).unwrap();

    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let (header, body) = response.split_once("\r\n\r\n").unwrap();
    assert!(header.starts_with("HTTP/1.1 200 OK\r\n"));
    let proof: live_head::Proof = serde_json::from_str(body).unwrap();
    let verified = challenge
        .verify(&pin, checkpoint, &ledger, Some(&proof), 2)
        .unwrap();
    assert_eq!(
        verified.into_checkpoint(&pin, checkpoint, 2).unwrap(),
        checkpoint
    );
}
