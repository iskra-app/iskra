//! Recipient delivery encoding for a native group Welcome.

use crate::accounts::delivery::MAX_DELIVERY_BYTES;

use super::*;

const COMPACT_V2: &[u8] = b"IXW\x02";
const LENGTHS_BYTES: usize = 2 * size_of::<u32>();

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Metadata<Authorization> {
    anchor: GroupAnchor,
    sender: MemberIdentity,
    target: MemberIdentity,
    epoch: u64,
    authorization: Authorization,
}

impl WelcomeEnvelope {
    /// Keep the original JSON for welcomes within the existing HPKE bound.
    /// The compact encoding changes only how the signed bytes are carried.
    pub fn encode_delivery(&self) -> Result<Vec<u8>> {
        self.check_delivery_shape()?;
        // Even a one-digit element in the JSON array costs two bytes with its delimiter.
        if self.control.bytes.len() < MAX_DELIVERY_BYTES / 2 {
            let legacy = serde_json::to_vec(self).map_err(|_| NativeMlsError::Frame)?;
            if legacy.len() <= MAX_DELIVERY_BYTES {
                return Ok(legacy);
            }
        }

        let metadata = Metadata {
            anchor: self.anchor,
            sender: self.sender,
            target: self.target,
            epoch: self.epoch,
            authorization: &self.control.authorization,
        };
        let header = serde_json::to_vec(&metadata).map_err(|_| NativeMlsError::Frame)?;
        let message = &self.control.bytes;
        let total = COMPACT_V2.len() + LENGTHS_BYTES + header.len() + message.len();
        if total > MAX_DELIVERY_BYTES {
            return Err(NativeMlsError::Frame);
        }
        let mut wire = Vec::with_capacity(total);
        wire.extend_from_slice(COMPACT_V2);
        wire.extend_from_slice(&(header.len() as u32).to_be_bytes());
        wire.extend_from_slice(&(message.len() as u32).to_be_bytes());
        wire.extend_from_slice(&header);
        wire.extend_from_slice(message);
        Ok(wire)
    }

    /// Decode after the caller has authenticated the recipient and checked the
    /// Welcome purpose. MLS admission still authenticates the underlying bytes.
    pub fn decode_delivery(wire: &[u8]) -> Result<Self> {
        if wire.is_empty() || wire.len() > MAX_DELIVERY_BYTES {
            return Err(NativeMlsError::Frame);
        }
        let decoded: Self = if let Some(compact) = wire.strip_prefix(COMPACT_V2) {
            let (lengths, payload) = compact
                .split_at_checked(LENGTHS_BYTES)
                .ok_or(NativeMlsError::Frame)?;
            let (header_size, message_size) = lengths.split_at(size_of::<u32>());
            let (header, bytes) = payload
                .split_at_checked(read_length(header_size)?)
                .ok_or(NativeMlsError::Frame)?;
            if bytes.len() != read_length(message_size)? || bytes.len() > MAX_MLS_MESSAGE {
                return Err(NativeMlsError::Frame);
            }
            let metadata: Metadata<ControlAuthorization> =
                serde_json::from_slice(header).map_err(|_| NativeMlsError::Frame)?;
            Self {
                version: VERSION,
                anchor: metadata.anchor,
                sender: metadata.sender,
                target: metadata.target,
                epoch: metadata.epoch,
                control: SignedControl {
                    bytes: bytes.to_vec(),
                    authorization: metadata.authorization,
                },
            }
        } else {
            serde_json::from_slice(wire).map_err(|_| NativeMlsError::Frame)?
        };
        decoded.check_delivery_shape()?;
        Ok(decoded)
    }

    fn check_delivery_shape(&self) -> Result<()> {
        if self.version != VERSION
            || self.control.bytes.is_empty()
            || self.control.bytes.len() > MAX_MLS_MESSAGE
        {
            return Err(NativeMlsError::Frame);
        }
        Ok(())
    }
}

fn read_length(bytes: &[u8]) -> Result<usize> {
    let bytes = bytes.try_into().map_err(|_| NativeMlsError::Frame)?;
    usize::try_from(u32::from_be_bytes(bytes)).map_err(|_| NativeMlsError::Frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::{
        native_leaf::{BasicIdentity, LeafAttestation},
        registry::{Device, DeviceRole},
    };

    fn fixture() -> WelcomeEnvelope {
        let root = HybridSecret::generate().unwrap();
        let device = HybridSecret::generate().unwrap();
        let ledger = Ledger::new(
            &root,
            [6; 32],
            Device {
                label: "Sender fixture".into(),
                key: device.public_key().clone(),
                role: DeviceRole::Manager,
            },
        )
        .unwrap();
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
        let anchor = GroupAnchor {
            room: ConversationId([7; 32]),
            owner: checkpoint.account,
        };
        let epoch = 1;
        // This fixture tests envelope framing. The SDK load test joins with a real MLS Welcome.
        let bytes = vec![0xf5; 64];
        let authorization = leaf
            .authorize_control(
                checkpoint,
                &ledger,
                &device,
                control_context(anchor, epoch, ControlKind::Welcome),
                &bytes,
            )
            .unwrap();
        WelcomeEnvelope {
            version: VERSION,
            anchor,
            sender: MemberIdentity {
                account: checkpoint.account,
                device: leaf.device(),
            },
            target: MemberIdentity {
                account: [8; 32],
                device: [9; 32],
            },
            epoch,
            control: SignedControl {
                bytes,
                authorization,
            },
        }
    }

    #[test]
    fn delivery_keeps_legacy_encoding_and_rejects_malformed_compact_frames() {
        let mut welcome = fixture();
        let legacy = serde_json::to_vec(&welcome).unwrap();
        assert_eq!(welcome.encode_delivery().unwrap(), legacy);
        assert_eq!(
            serde_json::to_vec(&WelcomeEnvelope::decode_delivery(&legacy).unwrap()).unwrap(),
            legacy
        );

        welcome.control.bytes.resize(MAX_DELIVERY_BYTES / 2, 0xf5);
        let encoded = welcome.encode_delivery().unwrap();
        assert!(encoded.starts_with(COMPACT_V2));
        let decoded = WelcomeEnvelope::decode_delivery(&encoded).unwrap();
        assert_eq!(
            serde_json::to_vec(&decoded).unwrap(),
            serde_json::to_vec(&welcome).unwrap()
        );

        for end in [
            0,
            COMPACT_V2.len() - 1,
            COMPACT_V2.len() + LENGTHS_BYTES - 1,
            encoded.len() - 1,
        ] {
            assert!(matches!(
                WelcomeEnvelope::decode_delivery(&encoded[..end]),
                Err(NativeMlsError::Frame)
            ));
        }
        let mut trailing = encoded.clone();
        trailing.push(0);
        let mut version = encoded.clone();
        version[COMPACT_V2.len() - 1] = 3;
        let mut invalid_length = encoded.clone();
        invalid_length[COMPACT_V2.len()..COMPACT_V2.len() + size_of::<u32>()].fill(0xff);
        let mut invalid_header = encoded;
        invalid_header[COMPACT_V2.len() + LENGTHS_BYTES] = b'[';
        for bad in [trailing, version, invalid_length, invalid_header] {
            assert!(matches!(
                WelcomeEnvelope::decode_delivery(&bad),
                Err(NativeMlsError::Frame)
            ));
        }
    }

    #[test]
    fn compact_welcome_rejects_every_truncation_and_length_bit_change() {
        let mut welcome = fixture();
        welcome.control.bytes.resize(MAX_DELIVERY_BYTES / 2, 0xf5);
        let mut frame = welcome.encode_delivery().unwrap();
        assert!(frame.starts_with(COMPACT_V2));
        for end in 0..frame.len() {
            assert!(
                matches!(
                    WelcomeEnvelope::decode_delivery(&frame[..end]),
                    Err(NativeMlsError::Frame)
                ),
                "accepted a prefix of {end} bytes"
            );
        }
        for offset in COMPACT_V2.len()..COMPACT_V2.len() + LENGTHS_BYTES {
            for bit in 0..u8::BITS {
                frame[offset] ^= 1 << bit;
                assert!(
                    matches!(
                        WelcomeEnvelope::decode_delivery(&frame),
                        Err(NativeMlsError::Frame)
                    ),
                    "accepted a changed length at byte {offset}, bit {bit}"
                );
                frame[offset] ^= 1 << bit;
            }
        }
        assert!(WelcomeEnvelope::decode_delivery(&frame).is_ok());
    }

    #[test]
    fn delivery_budget_is_exact_and_checked_before_accepting_a_frame() {
        let mut welcome = fixture();
        welcome.control.bytes.resize(MAX_DELIVERY_BYTES / 2, 0xf5);
        let overhead = welcome.encode_delivery().unwrap().len() - welcome.control.bytes.len();
        welcome
            .control
            .bytes
            .resize(MAX_DELIVERY_BYTES - overhead, 0xf5);
        let mut at_limit = welcome.encode_delivery().unwrap();
        assert_eq!(at_limit.len(), MAX_DELIVERY_BYTES);
        assert!(WelcomeEnvelope::decode_delivery(&at_limit).is_ok());
        at_limit.push(0);
        assert!(matches!(
            WelcomeEnvelope::decode_delivery(&at_limit),
            Err(NativeMlsError::Frame)
        ));
        welcome.control.bytes.push(0);
        assert!(matches!(
            welcome.encode_delivery(),
            Err(NativeMlsError::Frame)
        ));
    }
}
