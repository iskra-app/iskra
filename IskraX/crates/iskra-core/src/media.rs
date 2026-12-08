//! Native attachment preparation. The manifest is intended for the encrypted
//! application message. Blob servers receive only content-addressed ciphertext.

use std::io::{self, Read, Write};

use chacha20poly1305::{
    XChaCha20Poly1305,
    aead::stream::{NewStream, StreamBE32, StreamPrimitive},
};
use serde::{Deserialize, Serialize};
use zeroize::{ZeroizeOnDrop, Zeroizing};

use crate::{
    Profile,
    accounts::{Digest, digest, random},
};

pub const CHUNK_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_ATTACHMENT_BYTES: u64 = 10_000_000_000;
const TAG_BYTES: usize = 16;
const FORMAT: u8 = 1;

#[derive(thiserror::Error, Debug)]
pub enum AttachmentError {
    #[error("attachment format, profile or size is invalid")]
    Format,
    #[error("the attachment was interrupted")]
    Cancelled,
    #[error("attachment ciphertext is missing")]
    Missing,
    #[error("attachment integrity verification failed")]
    Integrity,
    #[error("attachment I/O failed")]
    Io(#[from] io::Error),
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Context {
    version: u8,
    group: Digest,
    transfer: Digest,
    size: u64,
}

impl Context {
    fn count(self) -> Result<u32, AttachmentError> {
        if self.version != FORMAT || self.size > MAX_ATTACHMENT_BYTES {
            return Err(AttachmentError::Format);
        }
        u32::try_from(self.size.div_ceil(CHUNK_BYTES as u64).max(1))
            .map_err(|_| AttachmentError::Format)
    }

    fn length(self, index: u32) -> Result<(usize, bool), AttachmentError> {
        let count = self.count()?;
        if index >= count {
            return Err(AttachmentError::Format);
        }
        let start = u64::from(index) * CHUNK_BYTES as u64;
        Ok((
            (self.size - start).min(CHUNK_BYTES as u64) as usize,
            index + 1 == count,
        ))
    }

    fn aad(self) -> Vec<u8> {
        let mut bytes = b"Iskra X native attachment v1\0".to_vec();
        bytes.push(self.version);
        bytes.extend_from_slice(&self.group);
        bytes.extend_from_slice(&self.transfer);
        bytes.extend_from_slice(&self.size.to_be_bytes());
        bytes
    }
}

#[derive(Serialize, Deserialize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    #[zeroize(skip)]
    context: Context,
    #[zeroize(skip)]
    chunks: Vec<Digest>,
    key: Digest,
    nonce: [u8; 19],
}

/// Content addresses support idempotent partial upload. Implementations must
/// bound reads to the given size and preserve the configured transport route.
pub trait ChunkStore {
    fn put(&mut self, hash: Digest, ciphertext: &[u8]) -> io::Result<()>;
    fn get(&self, hash: &Digest, length: usize) -> io::Result<Option<Vec<u8>>>;

    fn read_into(&self, hash: &Digest, length: usize, buffer: &mut Vec<u8>) -> io::Result<bool> {
        buffer.clear();
        let Some(ciphertext) = self.get(hash, length)? else {
            return Ok(false);
        };
        buffer.extend_from_slice(&ciphertext);
        Ok(true)
    }
}

impl Manifest {
    pub fn prepare(
        mut source: impl Read,
        group: Digest,
        size: u64,
        store: &mut impl ChunkStore,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Self, AttachmentError> {
        let context = Context {
            version: FORMAT,
            group,
            transfer: random().map_err(|_| AttachmentError::Integrity)?,
            size,
        };
        let count = context.count()?;
        let key = Zeroizing::new(random::<32>().map_err(|_| AttachmentError::Integrity)?);
        let nonce = random::<19>().map_err(|_| AttachmentError::Integrity)?;
        let stream = StreamBE32::<XChaCha20Poly1305>::new((&*key).into(), (&nonce).into());
        let mut chunks = Vec::with_capacity(count as usize);
        let mut chunk = Zeroizing::new(Vec::with_capacity(
            size.min(CHUNK_BYTES as u64) as usize + TAG_BYTES,
        ));
        let aad = context.aad();
        for index in 0..count {
            if cancelled() {
                return Err(AttachmentError::Cancelled);
            }
            let (length, last) = context.length(index)?;
            chunk.resize(length, 0);
            source.read_exact(&mut chunk)?;
            stream
                .encrypt_in_place(index, last, &aad, &mut *chunk)
                .map_err(|_| AttachmentError::Integrity)?;
            let address = digest(&chunk);
            store.put(address, &chunk)?;
            chunks.push(address);
        }
        if source.read(&mut [0])? != 0 {
            return Err(AttachmentError::Format);
        }
        Ok(Self {
            context,
            chunks,
            key: *key,
            nonce,
        })
    }

    pub fn addresses(&self) -> impl ExactSizeIterator<Item = &Digest> {
        self.chunks.iter()
    }

    pub fn validated_addresses(
        &self,
    ) -> Result<impl ExactSizeIterator<Item = &Digest>, AttachmentError> {
        if self.chunks.len() != self.context.count()? as usize {
            return Err(AttachmentError::Format);
        }
        Ok(self.addresses())
    }

    pub fn plaintext_len(&self) -> u64 {
        self.context.size
    }

    pub fn validate_context(&self, profile: Profile, group: Digest) -> Result<(), AttachmentError> {
        let count = self.context.count()?;
        if profile != Profile::Native
            || self.context.group != group
            || self.chunks.len() != count as usize
        {
            return Err(AttachmentError::Format);
        }
        Ok(())
    }

    pub fn ciphertext_len(&self, index: usize) -> Result<usize, AttachmentError> {
        let index = u32::try_from(index).map_err(|_| AttachmentError::Format)?;
        let (length, _) = self.context.length(index)?;
        Ok(length + TAG_BYTES)
    }

    /// Positional reads allow a later download to resume without opening or
    /// replaying plaintext from earlier chunks. The caller publishes output
    /// only after verifying all chunks in the declared attachment.
    pub fn read_chunk(
        &self,
        profile: Profile,
        group: Digest,
        index: u32,
        store: &impl ChunkStore,
    ) -> Result<Zeroizing<Vec<u8>>, AttachmentError> {
        let mut buffer = Zeroizing::new(Vec::new());
        self.read_chunk_into(profile, group, index, store, &mut buffer)?;
        Ok(buffer)
    }

    fn read_chunk_into(
        &self,
        profile: Profile,
        group: Digest,
        index: u32,
        store: &impl ChunkStore,
        buffer: &mut Vec<u8>,
    ) -> Result<(), AttachmentError> {
        self.validate_context(profile, group)?;
        let (length, last) = self.context.length(index)?;
        let address = &self.chunks[index as usize];
        buffer.clear();
        if !store.read_into(address, length + TAG_BYTES, buffer)? {
            return Err(AttachmentError::Missing);
        }
        if buffer.len() != length + TAG_BYTES || digest(buffer) != *address {
            return Err(AttachmentError::Integrity);
        }
        let stream = StreamBE32::<XChaCha20Poly1305>::new((&self.key).into(), (&self.nonce).into());
        let aad = self.context.aad();
        stream
            .decrypt_in_place(index, last, &aad, buffer)
            .map_err(|_| AttachmentError::Integrity)
    }

    pub fn restore(
        &self,
        profile: Profile,
        group: Digest,
        store: &impl ChunkStore,
        mut destination: impl Write,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), AttachmentError> {
        let mut buffer = Zeroizing::new(Vec::new());
        for index in 0..self.context.count()? {
            if cancelled() {
                return Err(AttachmentError::Cancelled);
            }
            self.read_chunk_into(profile, group, index, store, &mut buffer)?;
            destination.write_all(&buffer)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeMap, io::Cursor};

    type Memory = BTreeMap<Digest, Vec<u8>>;

    impl ChunkStore for Memory {
        fn put(&mut self, hash: Digest, ciphertext: &[u8]) -> io::Result<()> {
            self.insert(hash, ciphertext.to_vec());
            Ok(())
        }
        fn get(&self, hash: &Digest, length: usize) -> io::Result<Option<Vec<u8>>> {
            Ok(self
                .get(hash)
                .filter(|bytes| bytes.len() <= length)
                .cloned())
        }
    }

    #[test]
    fn spanning_chunks_resumes_and_rejects_reordering_wrong_group_and_downgrade() {
        let group = [1; 32];
        let mut storage = Memory::new();
        let mut clear = vec![3; CHUNK_BYTES];
        clear.extend_from_slice(b"last");
        let mut file = Manifest::prepare(
            Cursor::new(&clear),
            group,
            clear.len() as u64,
            &mut storage,
            &|| false,
        )
        .unwrap();
        assert_eq!(
            &file
                .read_chunk(Profile::Native, group, 1, &storage)
                .unwrap()[..],
            b"last"
        );
        assert!(
            file.read_chunk(Profile::Marmot, group, 1, &storage)
                .is_err()
        );
        assert!(
            file.read_chunk(Profile::Native, [2; 32], 1, &storage)
                .is_err()
        );
        let mut rebuilt = Vec::new();
        file.restore(Profile::Native, group, &storage, &mut rebuilt, &|| false)
            .unwrap();
        assert_eq!(rebuilt, clear);
        file.chunks.swap(0, 1);
        assert!(
            file.read_chunk(Profile::Native, group, 0, &storage)
                .is_err()
        );
    }

    #[test]
    fn descriptor_rejects_unexpected_tail_and_delivery_rejects_ciphertext_substitution() {
        let group = [2; 32];
        let mut storage = Memory::new();
        assert!(matches!(
            Manifest::prepare(&b"more"[..], group, 2, &mut storage, &|| false),
            Err(AttachmentError::Format)
        ));
        let file = Manifest::prepare(&b"fixture"[..], group, 7, &mut storage, &|| false).unwrap();
        storage.get_mut(file.addresses().next().unwrap()).unwrap()[0] ^= 1;
        assert!(matches!(
            file.read_chunk(Profile::Native, group, 0, &storage),
            Err(AttachmentError::Integrity)
        ));
    }
}
