//! Two independently authorized native MLS members for the on-device
//! Stage 3 harness. Its laboratory carrier never leaves this process.

use std::path::Path;

use iskra_x_core::{
    accounts::{
        Digest, HybridSecret, digest,
        native_leaf::{BasicIdentity, LeafAttestation},
        pairing::PreparedLeaf,
        registry::{Device, DeviceRole, Ledger},
    },
    messages::{ConversationId, MessageAction, MessageOperation},
    native_mls::{AuthorizedWelcome, NativeMls},
};
use nostr::prelude::Keys;
use zeroize::Zeroizing;

use crate::{Clock, SdkError, Store, SystemClock, native::TrustedRoomMember};

type Result<T> = std::result::Result<T, SdkError>;

struct Member {
    device: HybridSecret,
    ledger: Ledger,
    leaf: PreparedLeaf,
    package: Vec<u8>,
    attestation: LeafAttestation,
    name: String,
}

impl Member {
    fn new(name: &str) -> Result<Self> {
        let root = HybridSecret::generate().map_err(|_| SdkError::Mls)?;
        let device = HybridSecret::generate().map_err(|_| SdkError::Mls)?;
        let nostr = Keys::generate();
        let ledger = Ledger::new(
            &root,
            nostr.public_key().to_bytes(),
            Device {
                label: name.to_owned(),
                key: device.public_key().clone(),
                role: DeviceRole::Manager,
            },
        )
        .map_err(|_| SdkError::Mls)?;
        let leaf = PreparedLeaf::generate(&device).map_err(|_| SdkError::Mls)?;
        let package = leaf.key_package().map_err(|_| SdkError::Mls)?;
        let checkpoint = ledger.state().map_err(|_| SdkError::Mls)?.checkpoint;
        let attestation = LeafAttestation::issue(
            checkpoint,
            &device,
            BasicIdentity::Device,
            &package,
            &ledger,
        )
        .map_err(|_| SdkError::Policy)?;
        Ok(Self {
            device,
            ledger,
            leaf,
            package,
            attestation,
            name: name.to_owned(),
        })
    }

    fn trust(&self) -> Result<TrustedRoomMember> {
        let checkpoint = self.ledger.state().map_err(|_| SdkError::Mls)?.checkpoint;
        TrustedRoomMember::from_verified_account(
            checkpoint,
            self.ledger.clone(),
            self.attestation.clone(),
            self.package.clone(),
            self.name.clone(),
        )
    }
}

pub(crate) fn install_pair<L: Clock, R: Clock>(
    local: &mut Store<L>,
    remote: &mut Store<R>,
) -> Result<ConversationId> {
    install_pair_with_request(local, remote, false)
}

pub(crate) fn install_pair_with_request<L: Clock, R: Clock>(
    local: &mut Store<L>,
    remote: &mut Store<R>,
    requested: bool,
) -> Result<ConversationId> {
    let alice = Member::new("This device")?;
    let bob = Member::new("Native MLS fixture")?;
    let head_a = alice.ledger.state().map_err(|_| SdkError::Mls)?.checkpoint;
    let head_b = bob.ledger.state().map_err(|_| SdkError::Mls)?.checkpoint;
    let permit_a = alice
        .attestation
        .verify(head_a, &alice.package, &alice.ledger)
        .map_err(|_| SdkError::Policy)?;
    let permit_b = bob
        .attestation
        .verify(head_b, &bob.package, &bob.ledger)
        .map_err(|_| SdkError::Policy)?;
    let trust_a = alice.trust()?;
    let trust_b = bob.trust()?;
    let peer_a = alice.trust()?;
    let peer_b = bob.trust()?;
    let (active, bytes) = NativeMls::create_direct(alice.leaf, &permit_a, &bob.package, &permit_b)
        .map_err(|_| SdkError::Mls)?;
    let proof = active
        .authorize_welcome(&permit_a, &alice.ledger, &alice.device, &bytes)
        .map_err(|_| SdkError::Policy)?;
    let room = active.conversation();
    let receiver = NativeMls::join_direct(
        bob.leaf,
        &permit_b,
        &permit_a,
        AuthorizedWelcome {
            room,
            bytes: &bytes,
            authorization: &proof,
            inviter_ledger: &alice.ledger,
        },
    )
    .map_err(|_| SdkError::Policy)?;
    if requested {
        remote.install_native_request(receiver, trust_b, peer_a)?;
    } else {
        remote.install_native_room(receiver, trust_b, peer_a, true)?;
    }
    local.install_native_room(active, trust_a, peer_b, true)?;
    Ok(room)
}

pub(crate) struct NativeFixture {
    pub local: Store<SystemClock>,
    remote: Store<SystemClock>,
    pub offline: bool,
}

impl NativeFixture {
    pub fn open(path: &Path, key: &Digest) -> Result<Self> {
        let mut local = Store::open(path, key, SystemClock)?;
        let mut seed = Zeroizing::new(b"Iskra X native fixture peer storage v1\0".to_vec());
        seed.extend_from_slice(key);
        let other_key = Zeroizing::new(digest(&seed));
        let mut remote = Store::open(
            &path.with_extension("native-peer.sqlite3"),
            &other_key,
            SystemClock,
        )?;
        let local_rooms = local.native_rooms()?;
        let remote_rooms = remote.native_rooms()?;
        match (local_rooms.as_slice(), remote_rooms.as_slice()) {
            ([], []) => {
                install_pair(&mut local, &mut remote)?;
            }
            ([left], [right]) if left.id == right.id => {}
            _ => return Err(SdkError::Storage),
        }
        Ok(Self {
            local,
            remote,
            offline: false,
        })
    }

    pub fn refresh(&mut self, room: ConversationId) -> Result<()> {
        if self.offline {
            return Ok(());
        }
        for pending in self.local.pending_native(room)? {
            self.remote.receive_native(room, pending.bytes())?;
            self.local.acknowledge_native(room, pending.relay_id())?;
        }
        for message in self
            .remote
            .native_timeline(room)?
            .into_iter()
            .filter(|item| !item.outgoing && !item.deleted)
        {
            let mut identity = b"Iskra X native fixture answer v1\0".to_vec();
            identity.extend_from_slice(message.id.as_bytes());
            let nonce = digest(&identity);
            let operation = MessageOperation::new(
                nonce,
                self.remote.native_logical_time(room, nonce)?,
                MessageAction::Text {
                    text: "Authenticated native reply".into(),
                    reply_to: None,
                },
            )
            .map_err(|_| SdkError::InvalidRequest)?;
            self.remote.stage_native(room, &operation)?;
        }
        for pending in self.remote.pending_native(room)? {
            self.local.receive_native(room, pending.bytes())?;
            self.remote.acknowledge_native(room, pending.relay_id())?;
        }
        Ok(())
    }
}
