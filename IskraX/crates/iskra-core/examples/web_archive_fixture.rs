//! Synthetic input for the browser SDK integration test. Never takes user data.

use iskra_x_core::accounts::{
    HybridSecret, digest,
    recovery::{ArchiveSegment, Material, RecoveryKey, seal},
    registry::{Authority, Change, Device, DeviceRole, Ledger},
};
use serde_json::{Value, json};

fn device(name: &str, role: DeviceRole) -> Device {
    Device {
        label: name.into(),
        key: HybridSecret::generate().unwrap().public_key().clone(),
        role,
    }
}

fn main() {
    let root = HybridSecret::generate().unwrap();
    let mut ledger = Ledger::new(
        &root,
        [7; 32],
        device("Synthetic laptop", DeviceRole::Manager),
    )
    .unwrap();
    let first = serde_json::to_value(&ledger).unwrap();
    let password = "synthetic browser fixture password";
    let key = RecoveryKey::generate().unwrap();
    let vault_key = [41; 32];
    let material = Material {
        name: "Synthetic browser archive".into(),
        root: root.clone(),
        nsec: [7; 32],
        vault_key,
        ledger: ledger.clone(),
        witness: None,
    };
    let kit = seal(&material, password.as_bytes(), &key).unwrap();
    let account = ledger.root_id().unwrap();
    let message = "synthetic archived text";
    let segment = ArchiveSegment::seal(account, &vault_key, [40; 32], message.as_bytes()).unwrap();
    let segment_bytes = serde_json::to_vec(&segment).unwrap();
    let adder = ledger
        .propose(
            Change::Add(device("Synthetic phone", DeviceRole::Member)),
            Authority::Root,
            &root,
            None,
        )
        .unwrap();
    let rotation = ledger
        .propose(Change::RefreshRecovery, Authority::Root, &root, None)
        .unwrap();
    let mut fork = ledger.clone();
    fork.observe(rotation).unwrap();
    ledger.observe(adder).unwrap();
    let extended = serde_json::to_value(&ledger).unwrap();
    let archive: Value = json!({
       "root": account,
       "first": first,
       "extended": extended,
       "fork": fork,
       "kit": kit,
       "password": password,
       "code": key.display().unwrap().as_str(),
       "segment": segment_bytes,
       "segmentHash": digest(&segment_bytes),
       "plaintext": message,
    });
    println!("{archive}");
}
