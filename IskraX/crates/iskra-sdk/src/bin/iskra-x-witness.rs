use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    net::{SocketAddr, TcpListener},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use iskra_x_core::accounts::{
    Digest, live_head, random,
    recovery::{FreshnessRequest, WitnessUpdate},
    registry::Ledger,
};
use iskra_x_sdk::witness_store::WitnessStore;
use serde::{Deserialize, de::DeserializeOwned};
use zeroize::Zeroizing;

const MAX_FILE: u64 = 16 * 1024 * 1024;
const USAGE: &str = "iskra-x-witness <directory> <init|provision|publish update.json|answer request.json|provision-live root-id|publish-live ledger.json|answer-live request.json|serve-live loopback:port>";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Publication {
    witness_update: WitnessUpdate,
    ledger: Ledger,
}

fn main() {
    if let Err(message) = run() {
        eprintln!("{message}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), &'static str> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [directory, operation, rest @ ..] = args.as_slice() else {
        return Err(USAGE);
    };
    let directory = PathBuf::from(directory);
    let secret_path = directory.join("local.key");
    let database = directory.join("witness.sqlite3");
    let operation = operation.to_str().ok_or(USAGE)?;
    if operation == "init" && rest.is_empty() {
        initialize(&directory, &secret_path, &database)?;
        println!("Witness storage initialized");
        return Ok(());
    }
    let key_file = File::open(secret_path).map_err(|_| "Cannot open the local storage key")?;
    let metadata = key_file
        .metadata()
        .map_err(|_| "Cannot inspect the local storage key")?;
    if metadata.len() != 32 || metadata.permissions().mode() & 0o077 != 0 {
        return Err("The local storage key must be 32 bytes and readable only by its owner");
    }
    let mut key = Zeroizing::new([0; 32]);
    (&key_file)
        .read_exact(&mut *key)
        .map_err(|_| "Cannot read the local storage key")?;
    let mut store =
        WitnessStore::open(&database, &key).map_err(|_| "Cannot open witness storage")?;
    match (operation, rest) {
        ("provision", []) => serde_json::to_writer(
            std::io::stdout(),
            &store.provision().map_err(|_| "Cannot provision a record")?,
        )
        .map_err(|_| "Cannot write pin"),
        ("publish", [file]) => {
            let update: Publication = read(Path::new(file))?;
            store
                .publish(&update.witness_update, &update.ledger)
                .map_err(|_| "Witness rejected the account update")
        }
        ("answer", [file]) => {
            let request: FreshnessRequest = read(Path::new(file))?;
            let proof = store
                .answer(request)
                .map_err(|_| "There is no matching published checkpoint")?;
            serde_json::to_writer(std::io::stdout(), &proof).map_err(|_| "Cannot write proof")
        }
        ("provision-live", [account]) => {
            let mut id = [0; 32];
            hex::decode_to_slice(account.to_str().ok_or(USAGE)?, &mut id)
                .map_err(|_| "Invalid Root ID")?;
            let pin = store
                .provision_live(id)
                .map_err(|_| "Cannot provision a live record")?;
            serde_json::to_writer(
                std::io::stdout(),
                &serde_json::json!({"account": pin.account(), "key": pin.public_key()}),
            )
            .map_err(|_| "Cannot write live pin")
        }
        ("publish-live", [file]) => {
            let ledger: Ledger = read(Path::new(file))?;
            store
                .advance_live(&ledger)
                .map_err(|_| "Witness rejected the live update")?;
            Ok(())
        }
        ("answer-live", [file]) => {
            let request: live_head::Request = read(Path::new(file))?;
            let proof = store
                .answer_live(request)
                .map_err(|_| "Live checkpoint unavailable")?;
            serde_json::to_writer(std::io::stdout(), &proof).map_err(|_| "Cannot write live proof")
        }
        ("serve-live", [address]) => {
            let address: SocketAddr = address
                .to_str()
                .ok_or(USAGE)?
                .parse()
                .map_err(|_| "Invalid listen address")?;
            if !address.ip().is_loopback() {
                return Err("The witness listener requires a loopback address");
            }
            let listener =
                TcpListener::bind(address).map_err(|_| "Cannot bind witness listener")?;
            println!(
                "{}",
                listener
                    .local_addr()
                    .map_err(|_| "Cannot read listener address")?
            );
            for mut connection in listener.incoming().flatten() {
                let timeout = Some(std::time::Duration::from_secs(3));
                if connection.set_read_timeout(timeout).is_ok()
                    && connection.set_write_timeout(timeout).is_ok()
                {
                    let _ = store.serve_live_http(&mut connection);
                }
            }
            Ok(())
        }
        _ => Err(USAGE),
    }
}

fn initialize(directory: &Path, secret_path: &Path, database: &Path) -> Result<(), &'static str> {
    if database.exists() {
        return Err("Witness storage already exists");
    }
    let mut builder = std::fs::DirBuilder::new();
    use std::os::unix::fs::DirBuilderExt;
    builder
        .mode(0o700)
        .create(directory)
        .map_err(|_| "Use a new directory for the witness")?;
    let key: Zeroizing<Digest> =
        Zeroizing::new(random().map_err(|_| "Cannot generate a storage key")?);
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(secret_path)
        .map_err(|_| "Cannot create the local storage key")?;
    file.write_all(&key[..])
        .and_then(|_| file.sync_all())
        .map_err(|_| "Cannot persist the local storage key")?;
    WitnessStore::open(database, &key).map_err(|_| "Cannot initialize witness storage")?;
    Ok(())
}

fn read<T: DeserializeOwned>(path: &Path) -> Result<T, &'static str> {
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|_| "Cannot open input")?
        .take(MAX_FILE + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Cannot read input")?;
    if bytes.len() as u64 > MAX_FILE {
        return Err("Input is too large");
    }
    serde_json::from_slice(&bytes).map_err(|_| "Invalid input")
}
