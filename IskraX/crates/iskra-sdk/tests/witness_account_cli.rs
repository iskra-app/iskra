use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

use iskra_x_core::accounts::{
    recovery::{FreshnessProof, FreshnessRequest, WitnessPin, WitnessUpdate},
    registry::Ledger,
};
use iskra_x_sdk::accounts::{AccountStore, AccountStoreError, Export, Opening};
use serde::{Serialize, de::DeserializeOwned};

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
