//! Compact native attachment metadata. The descriptor key has an explicit
//! MLS codec and is excluded from the separate presentation value.

use serde::{Deserialize, Serialize};
use zeroize::{ZeroizeOnDrop, Zeroizing};

use crate::{
    Profile,
    accounts::{
        Digest,
        delivery::{MAX_DELIVERY_BYTES, open_group_payload, seal_group_payload},
        digest, random,
    },
    media::{AttachmentError, MAX_ATTACHMENT_BYTES, Manifest},
    messages::ConversationId,
};

const VERSION: u8 = 1;
const AEAD_OVERHEAD: usize = 40;
pub const MAX_DESCRIPTOR_BYTES: usize = MAX_DELIVERY_BYTES + AEAD_OVERHEAD;
pub const MAX_MLS_ATTACHMENT_BYTES: usize = 1024;
const MAX_STICKER_BYTES: u64 = 512 * 1024;
type Result<T> = std::result::Result<T, AttachmentMessageError>;

#[derive(Debug, thiserror::Error)]
pub enum AttachmentMessageError {
    #[error("attachment message is malformed or unsupported")]
    Format,
    #[error("attachment descriptor authentication failed")]
    Integrity,
    #[error(transparent)]
    Attachment(#[from] AttachmentError),
}

#[derive(Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DescriptorBlob {
    sha256: Digest,
    size: u32,
}

impl DescriptorBlob {
    pub fn sha256(self) -> Digest {
        self.sha256
    }

    pub fn size(self) -> usize {
        self.size as usize
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct AttachmentDisplay<'a> {
    pub filename: &'a str,
    pub bytes: u64,
    #[serde(skip_serializing_if = "is_false")]
    pub sticker: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AttachmentMetadata {
    pub filename: String,
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub sticker: bool,
}

#[derive(Clone, Eq, PartialEq, ZeroizeOnDrop)]
pub struct AttachmentMessage {
    #[zeroize(skip)]
    blob: DescriptorBlob,
    #[zeroize(skip)]
    filename: String,
    #[zeroize(skip)]
    bytes: u64,
    #[zeroize(skip)]
    sticker: bool,
    key: Digest,
}

#[derive(Serialize)]
struct WireRef<'a> {
    version: u8,
    blob: DescriptorBlob,
    filename: &'a str,
    bytes: u64,
    #[serde(skip_serializing_if = "is_false")]
    sticker: bool,
    key: &'a Digest,
}

#[derive(Deserialize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
struct Wire {
    #[zeroize(skip)]
    version: u8,
    #[zeroize(skip)]
    blob: DescriptorBlob,
    #[zeroize(skip)]
    filename: String,
    #[zeroize(skip)]
    bytes: u64,
    #[zeroize(skip)]
    #[serde(default)]
    sticker: bool,
    key: Digest,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NamedDescriptor<M, N> {
    filename: N,
    manifest: M,
    #[serde(default, skip_serializing_if = "is_false")]
    sticker: bool,
}

fn is_false(value: &bool) -> bool {
    !value
}

fn valid_sticker(filename: &str, bytes: u64) -> bool {
    (1..=MAX_STICKER_BYTES).contains(&bytes) && filename.ends_with(".png")
}

pub fn valid_attachment_filename(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 96
        && !name.starts_with('.')
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
}

impl AttachmentMessage {
    pub fn display(&self) -> AttachmentDisplay<'_> {
        AttachmentDisplay {
            filename: &self.filename,
            bytes: self.bytes,
            sticker: self.sticker,
        }
    }

    pub fn metadata(&self) -> AttachmentMetadata {
        AttachmentMetadata {
            filename: self.filename.clone(),
            bytes: self.bytes,
            sticker: self.sticker,
        }
    }

    fn wire(&self) -> WireRef<'_> {
        WireRef {
            version: VERSION,
            blob: self.blob,
            filename: &self.filename,
            bytes: self.bytes,
            sticker: self.sticker,
            key: &self.key,
        }
    }

    pub fn blob(&self) -> DescriptorBlob {
        self.blob
    }

    /// Build the separately encrypted Blossom blob and its compact MLS
    /// capsule. Both refer to the same immutable name, size and room.
    pub fn stage(
        manifest: &Manifest,
        room: ConversationId,
        filename: String,
    ) -> Result<(Self, Vec<u8>)> {
        Self::stage_with_sticker(manifest, room, filename, false)
    }

    pub fn stage_with_sticker(
        manifest: &Manifest,
        room: ConversationId,
        filename: String,
        sticker: bool,
    ) -> Result<(Self, Vec<u8>)> {
        if room.0 == [0; 32]
            || !valid_attachment_filename(&filename)
            || (sticker && !valid_sticker(&filename, manifest.plaintext_len()))
        {
            return Err(AttachmentMessageError::Format);
        }
        manifest.validate_context(Profile::Native, room.0)?;
        let clear = Zeroizing::new(
            serde_json::to_vec(&NamedDescriptor {
                filename: filename.as_str(),
                manifest,
                sticker,
            })
            .map_err(|_| AttachmentMessageError::Format)?,
        );
        if clear.len() > MAX_DELIVERY_BYTES {
            return Err(AttachmentMessageError::Format);
        }
        let key = Zeroizing::new(random::<32>().map_err(|_| AttachmentMessageError::Integrity)?);
        let cipher = seal_group_payload(&descriptor_context(room), &key, &clear)
            .map_err(|_| AttachmentMessageError::Integrity)?;
        let blob = DescriptorBlob {
            sha256: digest(&cipher),
            size: u32::try_from(cipher.len()).map_err(|_| AttachmentMessageError::Format)?,
        };
        Ok((
            Self {
                blob,
                filename,
                bytes: manifest.plaintext_len(),
                sticker,
                key: *key,
            },
            cipher,
        ))
    }

    /// Encode secret-bearing fields for MLS or an encrypted local journal.
    pub fn encode_for_mls(&self) -> Result<Zeroizing<Vec<u8>>> {
        let bytes = Zeroizing::new(
            serde_json::to_vec(&self.wire()).map_err(|_| AttachmentMessageError::Format)?,
        );
        if bytes.len() > MAX_MLS_ATTACHMENT_BYTES {
            return Err(AttachmentMessageError::Format);
        }
        Ok(bytes)
    }

    /// Read a bounded capsule from an MLS plaintext or a protected journal.
    /// Decoding alone admits no author or room authority.
    pub fn decode_mls(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_MLS_ATTACHMENT_BYTES {
            return Err(AttachmentMessageError::Format);
        }
        let wire = serde_json::from_slice(bytes).map_err(|_| AttachmentMessageError::Format)?;
        Self::from_wire(wire)
    }

    fn from_wire(mut wire: Wire) -> Result<Self> {
        if wire.version != VERSION
            || wire.blob.size() <= AEAD_OVERHEAD
            || wire.blob.size() > MAX_DESCRIPTOR_BYTES
            || wire.blob.sha256 == [0; 32]
            || wire.key == [0; 32]
            || wire.bytes > MAX_ATTACHMENT_BYTES
            || !valid_attachment_filename(&wire.filename)
            || (wire.sticker && !valid_sticker(&wire.filename, wire.bytes))
        {
            return Err(AttachmentMessageError::Format);
        }
        Ok(Self {
            blob: wire.blob,
            filename: std::mem::take(&mut wire.filename),
            bytes: wire.bytes,
            sticker: wire.sticker,
            key: wire.key,
        })
    }

    pub fn open_descriptor(&self, room: ConversationId, cipher: &[u8]) -> Result<Manifest> {
        if cipher.len() != self.blob.size() || digest(cipher) != self.blob.sha256 {
            return Err(AttachmentMessageError::Integrity);
        }
        let clear = open_group_payload(&descriptor_context(room), &self.key, cipher)
            .map_err(|_| AttachmentMessageError::Integrity)?;
        let inner: NamedDescriptor<Manifest, String> =
            serde_json::from_slice(&clear).map_err(|_| AttachmentMessageError::Format)?;
        inner.manifest.validate_context(Profile::Native, room.0)?;
        if inner.filename != self.filename
            || inner.manifest.plaintext_len() != self.bytes
            || inner.sticker != self.sticker
        {
            return Err(AttachmentMessageError::Integrity);
        }
        Ok(inner.manifest)
    }
}

/// Only the authenticated MessageOperation representation opts into this
/// secret-bearing codec. Projected metadata uses AttachmentMetadata.
pub(crate) mod mls_fields {
    use serde::{Deserializer, Serializer, de::Error as _};

    use super::*;

    pub fn serialize<S: Serializer>(
        value: &AttachmentMessage,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        value.wire().serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<AttachmentMessage, D::Error> {
        AttachmentMessage::from_wire(Wire::deserialize(deserializer)?).map_err(D::Error::custom)
    }
}

fn descriptor_context(room: ConversationId) -> Digest {
    let mut scoped = b"Iskra X native attachment MLS descriptor v1\0".to_vec();
    scoped.extend_from_slice(&room.0);
    digest(&scoped)
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, io};

    use crate::media::ChunkStore;

    use super::*;
    use serde_json::{Value, json};

    struct Chunks(BTreeMap<Digest, Vec<u8>>);

    impl ChunkStore for Chunks {
        fn put(&mut self, hash: Digest, cipher: &[u8]) -> io::Result<()> {
            self.0.insert(hash, cipher.to_vec());
            Ok(())
        }

        fn get(&self, hash: &Digest, size: usize) -> io::Result<Option<Vec<u8>>> {
            Ok(self
                .0
                .get(hash)
                .filter(|cipher| cipher.len() == size)
                .cloned())
        }
    }

    #[test]
    fn sticker_flag_is_bound_to_the_uploaded_descriptor() {
        let room = ConversationId([31; 32]);
        let mut chunks = Chunks(BTreeMap::new());
        let manifest =
            Manifest::prepare(&b"sealed"[..], room.0, 6, &mut chunks, &|| false).unwrap();
        let (sticker, encrypted) =
            AttachmentMessage::stage_with_sticker(&manifest, room, "sticker.png".into(), true)
                .unwrap();
        let raw = sticker.encode_for_mls().unwrap();
        let decoded = AttachmentMessage::decode_mls(&raw).unwrap();
        assert!(decoded.display().sticker);
        assert!(decoded.open_descriptor(room, &encrypted).is_ok());
        assert!(
            AttachmentMessage::stage_with_sticker(&manifest, room, "sticker.zip".into(), true)
                .is_err()
        );
        let mut changed: Value = serde_json::from_slice(&raw).unwrap();
        changed.as_object_mut().unwrap().remove("sticker");
        let altered =
            AttachmentMessage::decode_mls(&serde_json::to_vec(&changed).unwrap()).unwrap();
        assert!(!altered.display().sticker);
        assert!(matches!(
            altered.open_descriptor(room, &encrypted),
            Err(AttachmentMessageError::Integrity)
        ));
    }

    #[test]
    fn capsule_validates_version_bounds_and_authenticated_descriptor_metadata() {
        let room = ConversationId([31; 32]);
        let mut chunks = Chunks(BTreeMap::new());
        let manifest =
            Manifest::prepare(&b"sealed"[..], room.0, 6, &mut chunks, &|| false).unwrap();
        let (message, sealed) =
            AttachmentMessage::stage(&manifest, room, "экспорт.txt".to_owned()).unwrap();
        let wire = message.encode_for_mls().unwrap();
        let parsed = AttachmentMessage::decode_mls(&wire).unwrap();
        assert_eq!(
            serde_json::to_value(parsed.metadata()).unwrap(),
            json!({"filename":"экспорт.txt","bytes":6}),
        );
        assert_eq!(
            parsed
                .open_descriptor(room, &sealed)
                .unwrap()
                .plaintext_len(),
            6
        );
        assert!(
            parsed
                .open_descriptor(ConversationId([32; 32]), &sealed)
                .is_err()
        );
        assert!(
            parsed
                .open_descriptor(room, &sealed[..sealed.len() - 1])
                .is_err()
        );
        let mut tampered = sealed.clone();
        tampered[0] ^= 1;
        assert!(matches!(
            parsed.open_descriptor(room, &tampered),
            Err(AttachmentMessageError::Integrity)
        ));
        let original: Value = serde_json::from_slice(&wire).unwrap();
        for (field, invalid) in [
            ("version", json!(2)),
            ("filename", json!("../x")),
            ("bytes", json!(MAX_ATTACHMENT_BYTES + 1)),
        ] {
            let mut altered = original.clone();
            altered[field] = invalid;
            assert!(AttachmentMessage::decode_mls(&serde_json::to_vec(&altered).unwrap()).is_err());
        }
        let mut oversize = original.clone();
        oversize["blob"]["size"] = json!(MAX_DESCRIPTOR_BYTES + 1);
        assert!(AttachmentMessage::decode_mls(&serde_json::to_vec(&oversize).unwrap()).is_err());
        for (field, different) in [("filename", json!("other.txt")), ("bytes", json!(5))] {
            let mut altered = original.clone();
            altered[field] = different;
            let altered =
                AttachmentMessage::decode_mls(&serde_json::to_vec(&altered).unwrap()).unwrap();
            assert!(matches!(
                altered.open_descriptor(room, &sealed),
                Err(AttachmentMessageError::Integrity)
            ));
        }
        assert!(AttachmentMessage::decode_mls(&vec![0; MAX_MLS_ATTACHMENT_BYTES + 1]).is_err());
    }
}
