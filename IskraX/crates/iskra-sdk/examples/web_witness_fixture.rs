//! Synthetic stdio witness for browser tests. Returns only public fixture
//! material and responses from the same SQLCipher witness used on native.

use std::io::{self, BufRead, Write};

use iskra_x_core::accounts::{
    HybridSecret, live_head,
    registry::{Authority, Change, Device, DeviceRole, Ledger},
};
use iskra_x_sdk::witness_store::WitnessStore;
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    Current,
    DifferentKey,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    source: Source,
    request: live_head::Request,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let mut current = WitnessStore::open(&directory.path().join("current.sqlite3"), &[41; 32])?;
    let mut different_key =
        WitnessStore::open(&directory.path().join("other-key.sqlite3"), &[42; 32])?;
    let root = HybridSecret::generate()?;
    let manager = HybridSecret::generate()?;
    let first = Ledger::new(
        &root,
        [43; 32],
        Device {
            label: "Synthetic manager".into(),
            key: manager.public_key().clone(),
            role: DeviceRole::Manager,
        },
    )?;
    let account = first.root_id()?;
    let pin = current.provision_live(account)?;
    let other_pin = different_key.provision_live(account)?;
    let mut next = first.clone();
    let mut fork = first.clone();
    next.observe(first.propose(
        Change::RotateIdentity([44; 32]),
        Authority::Root,
        &root,
        None,
    )?)?;
    fork.observe(first.propose(
        Change::RotateIdentity([45; 32]),
        Authority::Root,
        &root,
        None,
    )?)?;
    for service in [&mut current, &mut different_key] {
        service.advance_live(&first)?;
        service.advance_live(&next)?;
    }
    let domain = b"iskra-x-group-contact-witness";
    let mut output = io::stdout().lock();
    writeln!(
        output,
        "{}",
        json!({
            "account": account,
            "first": first,
            "current": next,
            "fork": fork,
            "pin": pin.public_key(),
            "fingerprint": pin.public_key().fingerprint(domain)?,
            "otherPin": other_pin.public_key(),
            "otherFingerprint": other_pin.public_key().fingerprint(domain)?,
        })
    )?;
    output.flush()?;
    for line in io::stdin().lock().lines() {
        let line = line?;
        if line.len() > 4096 {
            break;
        }
        let request: Input = serde_json::from_str(&line)?;
        let proof = match request.source {
            Source::Current => current.answer_live(request.request)?,
            Source::DifferentKey => different_key.answer_live(request.request)?,
        };
        writeln!(output, "{}", serde_json::to_string(&proof)?)?;
        output.flush()?;
    }
    Ok(())
}
