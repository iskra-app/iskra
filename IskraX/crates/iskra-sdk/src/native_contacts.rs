//! Durable contact pins and independently witnessed native Device leases.

use iskra_x_core::{
    accounts::{
        Digest, HybridPublic,
        live_head::{Challenge, MAX_PROOF_AGE_SECONDS, Proof, WitnessPin},
        native_leaf::{AuthorizedLeaf, LeafAttestation},
        registry::{Checkpoint, Ledger},
    },
    native_mls::group::{MemberIdentity, TrustedLeaf},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::{Clock, SdkError, Store};

type Result<T> = std::result::Result<T, SdkError>;

pub(super) fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch("CREATE TABLE native_contact_pins (
         account BLOB PRIMARY KEY CHECK(length(account)=32), floor BLOB NOT NULL, witness BLOB NOT NULL
     ) STRICT;")?;
    Ok(())
}

fn pinned(db: &Connection, account: Digest) -> Result<Option<(Checkpoint, WitnessPin)>> {
    let existing = db
        .query_row(
            "SELECT floor,witness FROM native_contact_pins WHERE account=?1",
            [&account[..]],
            |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?)),
        )
        .optional()?;
    existing
        .map(|(floor, witness)| {
            let floor: Checkpoint =
                serde_json::from_slice(&floor).map_err(|_| SdkError::Storage)?;
            let witness: HybridPublic =
                serde_json::from_slice(&witness).map_err(|_| SdkError::Storage)?;
            if floor.account != account {
                return Err(SdkError::Storage);
            }
            let witness = WitnessPin::new(account, witness).map_err(|_| SdkError::Storage)?;
            Ok((floor, witness))
        })
        .transpose()
}

pub struct PendingContact {
    account: Digest,
    challenge: Challenge,
}

impl PendingContact {
    pub fn request(&self) -> iskra_x_core::accounts::live_head::Request {
        self.challenge.request()
    }
}

/// A checked binding to this exact public package and a fresh, accepted remote
/// registry snapshot. Recheck the local floor when using the lease for MLS.
pub struct CurrentContact<'a> {
    leaf: AuthorizedLeaf,
    ledger: &'a Ledger,
    witness: WitnessPin,
    started: u64,
    checked: u64,
}

impl CurrentContact<'_> {
    pub(crate) fn identity(&self) -> MemberIdentity {
        MemberIdentity {
            account: self.leaf.account(),
            device: self.leaf.device(),
        }
    }
}

impl<C: Clock> Store<C> {
    pub fn pin_native_contact(
        &self,
        independently_checked_root: Digest,
        ledger: &Ledger,
        witness: &WitnessPin,
    ) -> Result<()> {
        if witness.account() != independently_checked_root || ledger.conflicted() {
            return Err(SdkError::Policy);
        }
        let state = ledger
            .verify(independently_checked_root)
            .map_err(|_| SdkError::Policy)?;
        if let Some((floor, stored)) = pinned(&self.db, independently_checked_root)? {
            if stored != *witness || ledger.extends(floor).is_err() {
                return Err(SdkError::Policy);
            }
            return Ok(());
        }
        let floor = serde_json::to_vec(&state.checkpoint).map_err(|_| SdkError::Storage)?;
        let key = serde_json::to_vec(witness.public_key()).map_err(|_| SdkError::Storage)?;
        self.db.execute(
            "INSERT INTO native_contact_pins VALUES(?1,?2,?3)",
            params![&independently_checked_root[..], floor, key],
        )?;
        Ok(())
    }

    pub fn start_native_contact(&self, account: Digest, now: u64) -> Result<PendingContact> {
        let (floor, pin) = pinned(&self.db, account)?.ok_or(SdkError::Policy)?;
        let challenge = Challenge::start(&pin, floor, now).map_err(|_| SdkError::Policy)?;
        Ok(PendingContact { account, challenge })
    }

    pub fn finish_native_contact<'a>(
        &mut self,
        pending: PendingContact,
        ledger: &'a Ledger,
        package: &[u8],
        attestation: &LeafAttestation,
        proof: &Proof,
        now: u64,
    ) -> Result<CurrentContact<'a>> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (floor, witness) = pinned(&tx, pending.account)?.ok_or(SdkError::Policy)?;
        let checked = pending
            .challenge
            .verify(&witness, floor, ledger, Some(proof), now)
            .map_err(|_| SdkError::Policy)?;
        let (checkpoint, started) = checked
            .into_checkpoint_with_start(&witness, floor, now)
            .map_err(|_| SdkError::Policy)?;
        let leaf = attestation
            .verify(checkpoint, package, ledger)
            .map_err(|_| SdkError::Policy)?;
        let encoded = serde_json::to_vec(&checkpoint).map_err(|_| SdkError::Storage)?;
        tx.execute(
            "UPDATE native_contact_pins SET floor=?2 WHERE account=?1",
            params![&pending.account[..], encoded],
        )?;
        tx.commit()?;
        Ok(CurrentContact {
            leaf,
            ledger,
            witness,
            started,
            checked: now,
        })
    }

    pub fn authorize_native_contact<'a>(
        &self,
        contact: &'a CurrentContact<'_>,
        now: u64,
    ) -> Result<TrustedLeaf<'a>> {
        if now < contact.checked
            || now
                .checked_sub(contact.started)
                .is_none_or(|age| age >= MAX_PROOF_AGE_SECONDS)
        {
            return Err(SdkError::Policy);
        }
        let (floor, witness) = pinned(&self.db, contact.leaf.account())?.ok_or(SdkError::Policy)?;
        if witness != contact.witness || floor != contact.leaf.checkpoint() {
            return Err(SdkError::Policy);
        }
        Ok(TrustedLeaf {
            leaf: &contact.leaf,
            checkpoint: floor,
            ledger: contact.ledger,
        })
    }
}
