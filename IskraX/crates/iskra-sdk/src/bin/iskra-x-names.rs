use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use iskra_x_core::accounts::{Digest, HybridPublic, names::SignedNameRecord, random};
use iskra_x_sdk::names_store::NamesStore;
use serde::{Deserialize, de::DeserializeOwned};
use zeroize::Zeroizing;

const USAGE: &str =
    "iskra-x-names <directory> <registrar-pin.json> <init|install page.json|serve loopback:port>";
const CONNECTION_LIMIT: Duration = Duration::from_secs(3);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistrarPin {
    registrar: HybridPublic,
    fingerprint: String,
}

fn main() {
    if let Err(message) = run() {
        eprintln!("{message}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), &'static str> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [directory, pin, command, rest @ ..] = args.as_slice() else {
        return Err(USAGE);
    };
    let directory = PathBuf::from(directory);
    let key_file = directory.join("local.key");
    let database = directory.join("names.sqlite3");
    let pin: RegistrarPin = read_json(Path::new(pin), 16 * 1024)?;
    let mut fingerprint = [0; 32];
    hex::decode_to_slice(pin.fingerprint, &mut fingerprint)
        .map_err(|_| "Invalid registrar fingerprint")?;
    if iskra_x_core::accounts::names::registrar_fingerprint(&pin.registrar).ok()
        != Some(fingerprint)
    {
        return Err("The registrar key does not match the pinned fingerprint");
    }
    let now = unix_time()?;
    let command = command.to_str().ok_or(USAGE)?;
    let key = if command == "init" && rest.is_empty() {
        initialize(&directory, &key_file)?
    } else {
        owner_only(&directory, true)?;
        owner_only(&key_file, false)?;
        owner_only(&database, false)?;
        read_key(&key_file)?
    };
    let mut store = NamesStore::open(&database, &key, pin.registrar, fingerprint, now)
        .map_err(|_| "Cannot open the Names mirror")?;
    match (command, rest) {
        ("init", []) => fs::set_permissions(database, fs::Permissions::from_mode(0o600))
            .map_err(|_| "Cannot protect the mirror database"),
        ("install", [page]) => {
            let page: Vec<SignedNameRecord> = read_json(Path::new(page), 2 * 1024 * 1024)?;
            let checkpoint = store
                .install_page(&page, now)
                .map_err(|_| "Mirror rejected the signed page")?;
            serde_json::to_writer(io::stdout(), &checkpoint)
                .map_err(|_| "Cannot write the checkpoint")
        }
        ("serve", [address]) => {
            let address: SocketAddr = address
                .to_str()
                .ok_or(USAGE)?
                .parse()
                .map_err(|_| "Invalid listen address")?;
            if !address.ip().is_loopback() {
                return Err("The Names listener requires a loopback address");
            }
            serve(address, &store)
        }
        _ => Err(USAGE),
    }
}

fn initialize(directory: &Path, key_file: &Path) -> Result<Zeroizing<Digest>, &'static str> {
    fs::DirBuilder::new()
        .mode(0o700)
        .create(directory)
        .map_err(|_| "Use a new private directory for the Names mirror")?;
    let key = Zeroizing::new(random().map_err(|_| "Cannot generate the mirror storage key")?);
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(key_file)
        .and_then(|mut file| file.write_all(&key[..]).and_then(|()| file.sync_all()))
        .map_err(|_| "Cannot persist the mirror storage key")?;
    Ok(key)
}

fn owner_only(path: &Path, directory: bool) -> Result<(), &'static str> {
    let metadata = path
        .symlink_metadata()
        .map_err(|_| "Cannot inspect the mirror storage")?;
    let expected_type = if directory {
        metadata.is_dir()
    } else {
        metadata.is_file()
    };
    if !expected_type || metadata.permissions().mode() & 0o077 != 0 {
        return Err("Mirror storage requires owner-only files and directories");
    }
    Ok(())
}

fn read_key(path: &Path) -> Result<Zeroizing<Digest>, &'static str> {
    let mut file = File::open(path).map_err(|_| "Cannot open the mirror storage key")?;
    if file
        .metadata()
        .map_err(|_| "Cannot inspect the mirror storage key")?
        .len()
        != 32
    {
        return Err("The mirror storage key must be 32 bytes");
    }
    let mut key = Zeroizing::new([0; 32]);
    file.read_exact(&mut *key)
        .map_err(|_| "Cannot read the mirror storage key")?;
    Ok(key)
}

fn read_json<T: DeserializeOwned>(path: &Path, limit: u64) -> Result<T, &'static str> {
    let mut data = Vec::new();
    File::open(path)
        .map_err(|_| "Cannot open input")?
        .take(limit + 1)
        .read_to_end(&mut data)
        .map_err(|_| "Cannot read input")?;
    if data.len() as u64 > limit {
        return Err("Input is too large");
    }
    serde_json::from_slice(&data).map_err(|_| "Invalid input")
}

fn unix_time() -> Result<u64, &'static str> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .map_err(|_| "Invalid system clock")
}

fn serve(address: SocketAddr, store: &NamesStore) -> Result<(), &'static str> {
    let listener = TcpListener::bind(address).map_err(|_| "Cannot bind the Names listener")?;
    println!(
        "{}",
        listener
            .local_addr()
            .map_err(|_| "Cannot read the listen address")?
    );
    for connection in listener.incoming() {
        let connection = connection.map_err(|_| "Cannot accept a Names connection")?;
        let mut bounded = Deadline {
            connection,
            end: Instant::now() + CONNECTION_LIMIT,
        };
        let _ = store.serve_http(&mut bounded, unix_time()?);
    }
    Ok(())
}

struct Deadline {
    connection: TcpStream,
    end: Instant,
}

impl Deadline {
    fn remaining(&self) -> io::Result<Option<Duration>> {
        let remaining = self.end.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(Some(remaining))
    }
}

impl Read for Deadline {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        self.connection.set_read_timeout(self.remaining()?)?;
        self.connection.read(data)
    }
}

impl Write for Deadline {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.connection.set_write_timeout(self.remaining()?)?;
        self.connection.write(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.connection.flush()
    }
}
