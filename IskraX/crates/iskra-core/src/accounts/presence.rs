//! Short-lived, recipient-bound Device signals. The transport must encrypt the
//! entire frame and use a live subscription.

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::native_mls::group::{GroupAnchor, MemberIdentity, TrustedLeaf};

use super::{
    AccountError, HybridSecret, HybridSignature,
    crypto::statement,
    registry::{Checkpoint, Ledger},
};

const VERSION: u8 = 1;
pub const FRAME_BYTES: usize = 16 * 1024;
type Result<T> = std::result::Result<T, AccountError>;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Activity {
    Online,
    Typing { active: bool },
}

impl Activity {
    pub fn ttl(self) -> u64 {
        match self {
            Self::Online => 45,
            Self::Typing { .. } => 10,
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Scope {
    pub room: GroupAnchor,
    pub epoch: u64,
    pub recipient: MemberIdentity,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Signal {
    version: u8,
    checkpoint: Checkpoint,
    sender: MemberIdentity,
    recipient: MemberIdentity,
    room: GroupAnchor,
    epoch: u64,
    activity: Activity,
    issued: u64,
    expires: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SignedSignal {
    signal: Signal,
    signature: HybridSignature,
}

#[derive(Clone, Copy)]
pub struct VerifiedActivity {
    activity: Activity,
    issued: u64,
    expires: u64,
}

impl VerifiedActivity {
    pub fn activity(self) -> Activity {
        self.activity
    }

    pub fn issued(self) -> u64 {
        self.issued
    }

    pub fn expires(self) -> u64 {
        self.expires
    }
}

pub fn sign(
    ledger: &Ledger,
    device: &HybridSecret,
    scope: Scope,
    activity: Activity,
    now: u64,
) -> Result<Zeroizing<Vec<u8>>> {
    if ledger.conflicted() {
        return Err(AccountError::Conflict);
    }
    let current = ledger.state()?;
    let device_id = device.public_key().fingerprint(b"device-id")?;
    if !current.devices.contains_key(&device_id) {
        return Err(AccountError::Authority);
    }
    let sender = MemberIdentity {
        account: current.checkpoint.account,
        device: device_id,
    };
    if sender == scope.recipient {
        return Err(AccountError::Authority);
    }
    let signal = Signal {
        version: VERSION,
        checkpoint: current.checkpoint,
        sender,
        recipient: scope.recipient,
        room: scope.room,
        epoch: scope.epoch,
        activity,
        issued: now,
        expires: now
            .checked_add(activity.ttl())
            .ok_or(AccountError::Format)?,
    };
    let signature = device.sign(&statement(b"native-ephemeral-activity", &signal)?)?;
    let encoded = Zeroizing::new(
        serde_json::to_vec(&SignedSignal { signal, signature })
            .map_err(|_| AccountError::Format)?,
    );
    let len = u16::try_from(encoded.len()).map_err(|_| AccountError::Format)?;
    if encoded.len() > FRAME_BYTES - 2 {
        return Err(AccountError::Format);
    }
    let mut padded = Zeroizing::new(vec![0; FRAME_BYTES]);
    padded[..2].copy_from_slice(&len.to_be_bytes());
    padded[2..2 + encoded.len()].copy_from_slice(&encoded);
    Ok(padded)
}

pub fn verify(
    frame: &[u8],
    sender: TrustedLeaf<'_>,
    scope: Scope,
    now: u64,
) -> Result<VerifiedActivity> {
    if frame.len() != FRAME_BYTES {
        return Err(AccountError::Format);
    }
    let used = usize::from(u16::from_be_bytes([frame[0], frame[1]]));
    let body = frame.get(2..2 + used).ok_or(AccountError::Format)?;
    if frame[2 + used..].iter().any(|byte| *byte != 0) {
        return Err(AccountError::Format);
    }
    let SignedSignal { signal, signature } =
        serde_json::from_slice(body).map_err(|_| AccountError::Format)?;
    if signal.version != VERSION
        || signal.sender != sender.identity()
        || signal.sender == scope.recipient
        || signal.recipient != scope.recipient
        || signal.room != scope.room
        || signal.epoch != scope.epoch
        || signal.checkpoint != sender.checkpoint
    {
        return Err(AccountError::Authority);
    }
    if signal.issued > now
        || now >= signal.expires
        || signal.issued.checked_add(signal.activity.ttl()) != Some(signal.expires)
    {
        return Err(AccountError::Expired);
    }
    if sender.ledger.conflicted() {
        return Err(AccountError::Conflict);
    }
    let current = sender.ledger.extends(sender.checkpoint)?;
    if current.checkpoint != sender.checkpoint || sender.leaf.checkpoint() != sender.checkpoint {
        return Err(AccountError::Checkpoint);
    }
    let authorized = current
        .devices
        .get(&signal.sender.device)
        .ok_or(AccountError::Authority)?;
    authorized.key.verify(
        &statement(b"native-ephemeral-activity", &signal)?,
        &signature,
    )?;
    Ok(VerifiedActivity {
        activity: signal.activity,
        issued: signal.issued,
        expires: signal.expires,
    })
}

#[cfg(test)]
mod tests {
    use crate::{
        accounts::{
            native_leaf::{BasicIdentity, LeafAttestation},
            pairing::PreparedLeaf,
            registry::{Authority, Change, Device, DeviceRole},
        },
        messages::ConversationId,
    };

    use super::*;

    #[test]
    fn activity_binds_recipient_room_epoch_freshness_and_current_device_registry() {
        let root = HybridSecret::generate().unwrap();
        let device = HybridSecret::generate().unwrap();
        let spare = HybridSecret::generate().unwrap();
        let descriptor = |key: &HybridSecret, label: &str| Device {
            key: key.public_key().clone(),
            label: label.to_owned(),
            role: DeviceRole::Manager,
        };
        let mut ledger = Ledger::new(&root, [21; 32], descriptor(&device, "sender")).unwrap();
        let add = ledger
            .propose(
                Change::Add(descriptor(&spare, "spare")),
                Authority::Root,
                &root,
                None,
            )
            .unwrap();
        ledger.observe(add).unwrap();
        let checkpoint = ledger.state().unwrap().checkpoint;
        let package = PreparedLeaf::generate(&device)
            .unwrap()
            .key_package()
            .unwrap();
        let leaf = LeafAttestation::issue(
            checkpoint,
            &device,
            BasicIdentity::Device,
            &package,
            &ledger,
        )
        .unwrap()
        .verify(checkpoint, &package, &ledger)
        .unwrap();
        let scope = Scope {
            room: GroupAnchor {
                room: ConversationId([22; 32]),
                owner: checkpoint.account,
            },
            epoch: 5,
            recipient: MemberIdentity {
                account: [23; 32],
                device: [24; 32],
            },
        };
        let activity = Activity::Typing { active: true };
        let frame = sign(&ledger, &device, scope, activity, 200).unwrap();
        assert_eq!(frame.len(), FRAME_BYTES);
        let sender = TrustedLeaf {
            leaf: &leaf,
            checkpoint,
            ledger: &ledger,
        };
        assert_eq!(
            verify(&frame, sender, scope, 200).unwrap().activity(),
            activity
        );
        assert!(matches!(
            verify(&frame, sender, scope, 199),
            Err(AccountError::Expired)
        ));
        assert!(matches!(
            verify(&frame, sender, scope, 210),
            Err(AccountError::Expired)
        ));
        assert!(matches!(
            verify(&frame, sender, Scope { epoch: 6, ..scope }, 200),
            Err(AccountError::Authority)
        ));
        let wrong_recipient = MemberIdentity {
            device: [25; 32],
            ..scope.recipient
        };
        assert!(matches!(
            verify(
                &frame,
                sender,
                Scope {
                    recipient: wrong_recipient,
                    ..scope
                },
                200
            ),
            Err(AccountError::Authority),
        ));

        let size = usize::from(u16::from_be_bytes([frame[0], frame[1]]));
        let mut changed: SignedSignal = serde_json::from_slice(&frame[2..2 + size]).unwrap();
        changed.signal.activity = Activity::Typing { active: false };
        let changed = serde_json::to_vec(&changed).unwrap();
        let mut forged = vec![0; FRAME_BYTES];
        forged[..2].copy_from_slice(&u16::try_from(changed.len()).unwrap().to_be_bytes());
        forged[2..2 + changed.len()].copy_from_slice(&changed);
        assert!(matches!(
            verify(&forged, sender, scope, 200),
            Err(AccountError::Authentication)
        ));

        let revoked = ledger
            .propose(Change::Revoke(leaf.device()), Authority::Root, &root, None)
            .unwrap();
        ledger.observe(revoked).unwrap();
        let stale_sender = TrustedLeaf {
            leaf: &leaf,
            checkpoint,
            ledger: &ledger,
        };
        assert!(matches!(
            verify(&frame, stale_sender, scope, 200),
            Err(AccountError::Checkpoint)
        ));
        assert!(matches!(
            sign(&ledger, &device, scope, activity, 200),
            Err(AccountError::Authority)
        ));
    }
}
