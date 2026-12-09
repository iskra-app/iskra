use crate::native_mls::group::{MemberIdentity, TrustedLeaf};

use super::*;

const GRANT_LIFETIME: u64 = 30;

#[derive(Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReaderChallenge {
    pub channel: ChannelId,
    pub recipient: MemberIdentity,
    pub nonce: Digest,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct GrantBody {
    version: u8,
    challenge: ReaderChallenge,
    head: Checkpoint,
    epoch: EpochCommitment,
    issued: u64,
    expires: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SignedReaderGrant {
    body: GrantBody,
    proof: HybridSignature,
}

impl VerifiedHead {
    /// Prove the authoritative channel head and access epoch for a single
    /// Device and its one-time challenge. The channel key travels separately
    /// inside the same recipient-encrypted handoff.
    pub fn authorize_reader(
        &self,
        owner: &HybridSecret,
        challenge: ReaderChallenge,
        now: u64,
    ) -> Result<SignedReaderGrant, ChannelError> {
        if self.public || owner.public_key() != &self.owner {
            return Err(ChannelError::Authority);
        }
        if challenge.channel != self.checkpoint.channel || challenge.nonce == [0; 32] {
            return Err(ChannelError::Checkpoint);
        }
        let body = GrantBody {
            version: VERSION,
            challenge,
            head: self.checkpoint,
            epoch: self.epoch,
            issued: now,
            expires: now
                .checked_add(GRANT_LIFETIME)
                .ok_or(ChannelError::Format)?,
        };
        let proof = owner.sign(&statement(b"channel-reader-grant", &body)?)?;
        Ok(SignedReaderGrant { body, proof })
    }

    pub fn verify_reader(
        &self,
        grant: &SignedReaderGrant,
        expected: ReaderChallenge,
        key: &Digest,
        now: u64,
    ) -> Result<u64, ChannelError> {
        let body = &grant.body;
        if body.version != VERSION
            || body.challenge != expected
            || expected.channel != self.checkpoint.channel
            || expected.nonce == [0; 32]
            || body.head != self.checkpoint
            || body.epoch != self.epoch
            || !self.matches_content_key(key)
        {
            return Err(ChannelError::Checkpoint);
        }
        if !(body.issued..body.expires).contains(&now)
            || body.issued.checked_add(GRANT_LIFETIME) != Some(body.expires)
        {
            return Err(ChannelError::Authentication);
        }
        self.owner
            .verify(&statement(b"channel-reader-grant", body)?, &grant.proof)?;
        Ok(body.expires)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct AdminBody {
    version: u8,
    channel: ChannelId,
    device: MemberIdentity,
    checkpoint: super::super::registry::Checkpoint,
    public: HybridPublic,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AdminOffer {
    body: AdminBody,
    proof: HybridSignature,
}

impl AdminOffer {
    pub fn issue(
        channel: ChannelId,
        device: &HybridSecret,
        ledger: &super::super::registry::Ledger,
        admin: &HybridPublic,
    ) -> Result<Self, ChannelError> {
        if ledger.conflicted() {
            return Err(ChannelError::Authority);
        }
        admin.check()?;
        let current = ledger.state()?;
        let device_id = device.public_key().fingerprint(b"device-id")?;
        if !current.devices.contains_key(&device_id) || admin == device.public_key() {
            return Err(ChannelError::Authority);
        }
        let body = AdminBody {
            version: VERSION,
            channel,
            device: MemberIdentity {
                account: current.checkpoint.account,
                device: device_id,
            },
            checkpoint: current.checkpoint,
            public: admin.clone(),
        };
        let proof = device.sign(&statement(b"channel-admin-offer", &body)?)?;
        Ok(Self { body, proof })
    }

    pub fn verify(
        &self,
        expected: ChannelId,
        device: TrustedLeaf<'_>,
    ) -> Result<&HybridPublic, ChannelError> {
        let body = &self.body;
        if body.version != VERSION
            || body.channel != expected
            || body.device != device.identity()
            || body.checkpoint != device.checkpoint
            || device.leaf.checkpoint() != device.checkpoint
            || device.ledger.conflicted()
        {
            return Err(ChannelError::Authority);
        }
        let current = device.ledger.extends(device.checkpoint)?;
        if current.checkpoint != device.checkpoint {
            return Err(ChannelError::Checkpoint);
        }
        let signer = current
            .devices
            .get(&body.device.device)
            .ok_or(ChannelError::Authority)?;
        body.public.check()?;
        if body.public == signer.key {
            return Err(ChannelError::Authority);
        }
        signer
            .key
            .verify(&statement(b"channel-admin-offer", body)?, &self.proof)?;
        Ok(&body.public)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PublicationEndorsement {
    proof: HybridSignature,
}

impl VerifiedHead {
    /// The channel owner fixes the acceptance point for an independently
    /// signed administrator candidate after checking its exact authority.
    pub fn endorse_publication(
        &self,
        owner: &HybridSecret,
        publication: &VerifiedPublication,
    ) -> Result<PublicationEndorsement, ChannelError> {
        if owner.public_key() != &self.owner || publication.checkpoint != self.checkpoint {
            return Err(ChannelError::Authority);
        }
        let proof = owner.sign(&statement(
            b"channel-accepted-publication",
            &(self.checkpoint, publication.id),
        )?)?;
        Ok(PublicationEndorsement { proof })
    }

    pub fn verify_endorsement(
        &self,
        publication: &VerifiedPublication,
        endorsement: &PublicationEndorsement,
    ) -> Result<(), ChannelError> {
        if publication.checkpoint != self.checkpoint {
            return Err(ChannelError::Checkpoint);
        }
        self.owner.verify(
            &statement(
                b"channel-accepted-publication",
                &(self.checkpoint, publication.id),
            )?,
            &endorsement.proof,
        )?;
        Ok(())
    }
}
