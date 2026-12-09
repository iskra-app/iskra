//! Synthetic input for the browser SDK integration test. Never takes user data.

use std::io::{self, Read};

use iskra_x_core::{
    accounts::{
        Digest, HybridSecret, digest,
        pairing::Offer,
        recovery::{ArchiveSegment, Material, RecoveryKey, seal},
        registry::{Authority, Change, Device, DeviceRole, Ledger},
    },
    vault::{Head, MessageSnapshot, SnapshotValue, Vault},
    vault_file::{write_entry, write_header},
};
use serde_json::{Value, json};

fn verify_pairing_offer() -> Result<(), Box<dyn std::error::Error>> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        root: Digest,
        now: u64,
        offer: Offer,
    }

    const LIMIT: u64 = 128 * 1024;
    let mut bytes = Vec::new();
    io::stdin().take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err("synthetic pairing offer exceeds the fixture limit".into());
    }
    let input: Input = serde_json::from_slice(&bytes)?;
    input.offer.verify(input.root, input.now)?;
    Ok(())
}

fn device(name: &str, role: DeviceRole) -> Device {
    Device {
        label: name.into(),
        key: HybridSecret::generate().unwrap().public_key().clone(),
        role,
    }
}

fn portable_file(head: Head, objects: &[(Digest, Vec<u8>)]) -> Vec<u8> {
    let mut objects: Vec<_> = objects.iter().collect();
    objects.sort_by_key(|(hash, _)| hash);
    let mut bytes = Vec::new();
    let mut offset = write_header(&mut bytes, head, objects.len() as u64).unwrap();
    for (hash, object) in &objects {
        offset = write_entry(&mut bytes, *hash, offset, object.len() as u32).unwrap();
    }
    for (_, object) in objects {
        bytes.extend_from_slice(object);
    }
    bytes
}

fn portable_fixture(account: Digest, vault_key: Digest) -> Value {
    let vault = Vault::new(account, vault_key);
    let first = vault
        .append(
            None,
            vec![vec![
                MessageSnapshot {
                    id: [2; 32],
                    revision: 1,
                    value: SnapshotValue::Text("deleted portable text".into()),
                },
                MessageSnapshot {
                    id: [3; 32],
                    revision: 1,
                    value: SnapshotValue::Text("verified portable text".into()),
                },
                MessageSnapshot {
                    id: [4; 32],
                    revision: 1,
                    value: SnapshotValue::ViewOnce,
                },
            ]],
        )
        .unwrap();
    let mut changes = vec![
        MessageSnapshot {
            id: [1; 32],
            revision: 2,
            value: SnapshotValue::Text("🔒".repeat(2_001)),
        },
        MessageSnapshot {
            id: [2; 32],
            revision: 2,
            value: SnapshotValue::Deleted,
        },
    ];
    for index in 0..50 {
        let mut id = [25; 32];
        id[31] = index;
        changes.push(MessageSnapshot {
            id,
            revision: 2,
            value: SnapshotValue::Text(format!("portable text {index}")),
        });
    }
    let latest = vault.append(Some(first.head), vec![changes]).unwrap();
    let mut objects = first.objects.clone();
    objects.extend(latest.objects.iter().cloned());
    let current_bytes = portable_file(latest.head, &objects);
    // Missing the newest segment must suppress even otherwise decryptable previous text.
    objects.retain(|(hash, _)| {
        *hash == latest.head.hash || first.objects.iter().any(|(old, _)| hash == old)
    });
    json!({
       "head": latest.head,
       "bytes": current_bytes,
       "previous": portable_file(first.head, &first.objects),
       "partial": portable_file(latest.head, &objects),
    })
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--verify-pairing-offer") {
        if verify_pairing_offer().is_err() {
            std::process::exit(1);
        }
        return;
    }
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
       "portable": portable_fixture(account, vault_key),
    });
    println!("{archive}");
}
