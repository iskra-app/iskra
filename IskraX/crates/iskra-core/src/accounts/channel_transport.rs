//! Domain separation for the provisional private publication mailbox.

use hkdf::Hkdf;
use sha2::Sha256;
use zeroize::Zeroizing;

use super::{ChannelError, Digest, VerifiedHead};
use crate::accounts::delivery::{open_group_payload, seal_group_payload};

pub struct PublicationMailbox {
    address: Digest,
    key: Zeroizing<Digest>,
}

impl VerifiedHead {
    /// Scope the locator and envelope key separately to the exact authorized
    /// channel head. Channel content keys remain private to the local store.
    pub fn publication_mailbox(
        &self,
        content_key: &Digest,
    ) -> Result<PublicationMailbox, ChannelError> {
        if !self.matches_content_key(content_key) {
            return Err(ChannelError::Checkpoint);
        }
        let kdf = Hkdf::<Sha256>::new(Some(&self.checkpoint.head), content_key);
        let mut address = [0; 32];
        let mut key = Zeroizing::new([0; 32]);
        kdf.expand(b"Iskra X closed channel locator v1", &mut address)
            .map_err(|_| ChannelError::Format)?;
        kdf.expand(b"Iskra X closed channel envelope key v1", &mut *key)
            .map_err(|_| ChannelError::Format)?;
        Ok(PublicationMailbox { address, key })
    }
}

impl PublicationMailbox {
    pub fn address(&self) -> Digest {
        self.address
    }

    pub fn seal(&self, payload: &[u8]) -> Result<Vec<u8>, ChannelError> {
        Ok(seal_group_payload(&self.address, &self.key, payload)?)
    }

    pub fn open(&self, ciphertext: &[u8]) -> Result<Zeroizing<Vec<u8>>, ChannelError> {
        Ok(open_group_payload(&self.address, &self.key, ciphertext)?)
    }
}
