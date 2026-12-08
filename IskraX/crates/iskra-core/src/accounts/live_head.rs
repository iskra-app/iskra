//! Candidate live-head proof for native contact authorization.
//!
//! The caller supplies an independently verified contact checkpoint and
//! separately pins the witness for that account. Freshness depends on whether
//! the witness learns and retains newer heads. A candidate witness would learn
//! which account is being checked and when. Discovery, request privacy,
//! witness rollback resistance, and pin custody need their own verification.
//! The proof covers the contact ledger head. Recovery uses its own statement.

use serde::{Deserialize, Serialize};

#[cfg(not(target_arch = "wasm32"))]
use super::HybridSecret;
use super::{
    AccountError, Digest, HybridPublic, HybridSignature,
    crypto::statement,
    random,
    registry::{Checkpoint, Ledger},
};

const VERSION: u8 = 1;
pub const MAX_PROOF_AGE_SECONDS: u64 = 30;
const DOMAIN: &[u8] = b"live-contact-head-response-v1";

#[derive(Clone, Eq, PartialEq)]
pub struct WitnessPin {
    account: Digest,
    key: HybridPublic,
}

impl WitnessPin {
    /// Accept only a pin authenticated separately from the contact and the
    /// prospective response.
    pub fn new(account: Digest, key: HybridPublic) -> Result<Self, AccountError> {
        key.check()?;
        if account == [0; 32] {
            return Err(AccountError::Format);
        }
        if key.fingerprint(b"root-id")? == account {
            return Err(AccountError::Authority);
        }
        Ok(Self { account, key })
    }

    pub fn account(&self) -> Digest {
        self.account
    }

    pub fn public_key(&self) -> &HybridPublic {
        &self.key
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    version: u8,
    account: Digest,
    nonce: Digest,
}

#[cfg(not(target_arch = "wasm32"))]
impl Request {
    pub fn account(&self) -> Digest {
        self.account
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Response {
    request: Request,
    checkpoint: Checkpoint,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Proof {
    response: Response,
    signature: HybridSignature,
}

#[cfg(not(target_arch = "wasm32"))]
impl Proof {
    /// Called only by the independent service after loading its durable head.
    pub fn issue(
        request: Request,
        checkpoint: Checkpoint,
        signer: &HybridSecret,
    ) -> Result<Self, AccountError> {
        if request.version != VERSION
            || request.nonce == [0; 32]
            || request.account != checkpoint.account
            || checkpoint.revision == 0
            || checkpoint.head == [0; 32]
        {
            return Err(AccountError::Format);
        }
        let response = Response {
            request,
            checkpoint,
        };
        let signature = signer.sign(&statement(DOMAIN, &response)?)?;
        Ok(Self {
            response,
            signature,
        })
    }
}

pub struct Challenge {
    trust: LocalTrust,
    request: Request,
    started: u64,
}

pub struct VerifiedLiveHead {
    trust: LocalTrust,
    checkpoint: Checkpoint,
    started: u64,
    checked: u64,
}

struct LocalTrust {
    pin: WitnessPin,
    floor: Checkpoint,
}

impl LocalTrust {
    fn check(&self, pin: &WitnessPin, floor: Checkpoint) -> Result<(), AccountError> {
        if pin != &self.pin {
            return Err(AccountError::Authentication);
        }
        if floor != self.floor {
            return Err(AccountError::Checkpoint);
        }
        Ok(())
    }
}

fn fresh(started: u64, now: u64) -> Result<(), AccountError> {
    if now
        .checked_sub(started)
        .is_some_and(|age| age < MAX_PROOF_AGE_SECONDS)
    {
        Ok(())
    } else {
        Err(AccountError::Expired)
    }
}

impl Challenge {
    /// Use monotonic seconds from the same running process throughout this
    /// challenge. The progress of another operation can invalidate its floor.
    pub fn start(pin: &WitnessPin, floor: Checkpoint, now: u64) -> Result<Self, AccountError> {
        if floor.account != pin.account || floor.revision == 0 || floor.head == [0; 32] {
            return Err(AccountError::Checkpoint);
        }
        Ok(Self {
            trust: LocalTrust {
                pin: pin.clone(),
                floor,
            },
            request: Request {
                version: VERSION,
                account: pin.account,
                nonce: random()?,
            },
            started: now,
        })
    }

    pub fn request(&self) -> Request {
        self.request
    }

    /// Consume the one-time challenge. Reload the current local pin and floor
    /// under the same authorization boundary that will use this result.
    pub fn verify(
        self,
        current_pin: &WitnessPin,
        current_floor: Checkpoint,
        ledger: &Ledger,
        proof: Option<&Proof>,
        now: u64,
    ) -> Result<VerifiedLiveHead, AccountError> {
        fresh(self.started, now)?;
        self.trust.check(current_pin, current_floor)?;
        let proof = proof.ok_or(AccountError::Authentication)?;
        if proof.response.request != self.request {
            return Err(AccountError::Authentication);
        }
        self.trust
            .pin
            .key
            .verify(&statement(DOMAIN, &proof.response)?, &proof.signature)?;
        let proposed = proof.response.checkpoint;
        if proposed.account != self.trust.pin.account
            || proposed.revision < self.trust.floor.revision
        {
            return Err(AccountError::Checkpoint);
        }
        if ledger.conflicted() {
            return Err(AccountError::Conflict);
        }
        let state = ledger.extends(self.trust.floor)?;
        if state.checkpoint != proposed {
            return Err(AccountError::Checkpoint);
        }
        if state.root == self.trust.pin.key
            || state
                .devices
                .values()
                .any(|device| device.key == self.trust.pin.key)
        {
            return Err(AccountError::Authority);
        }
        Ok(VerifiedLiveHead {
            trust: self.trust,
            checkpoint: state.checkpoint,
            started: self.started,
            checked: now,
        })
    }
}

impl VerifiedLiveHead {
    /// Consume the result under the caller's admission transaction, using its
    /// latest pin and checkpoint. A changed context requires a fresh proof.
    pub fn into_checkpoint(
        self,
        current_pin: &WitnessPin,
        current_floor: Checkpoint,
        now: u64,
    ) -> Result<Checkpoint, AccountError> {
        self.into_checkpoint_with_start(current_pin, current_floor, now)
            .map(|(checkpoint, _)| checkpoint)
    }

    pub fn into_checkpoint_with_start(
        self,
        current_pin: &WitnessPin,
        current_floor: Checkpoint,
        now: u64,
    ) -> Result<(Checkpoint, u64), AccountError> {
        if now < self.checked {
            return Err(AccountError::Expired);
        }
        fresh(self.started, now)?;
        self.trust.check(current_pin, current_floor)?;
        Ok((self.checkpoint, self.started))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::{
        HybridSecret,
        registry::{Authority, Change, Device, DeviceRole, Observed, Update},
    };

    struct Fixture {
        root: HybridSecret,
        witness: HybridSecret,
        manager: HybridSecret,
        ledger: Ledger,
        pin: WitnessPin,
    }

    impl Fixture {
        fn new() -> Self {
            let root = HybridSecret::generate().unwrap();
            let manager = HybridSecret::generate().unwrap();
            let witness = HybridSecret::generate().unwrap();
            let ledger = Ledger::new(
                &root,
                [28; 32],
                Device {
                    label: "Contact manager".into(),
                    key: manager.public_key().clone(),
                    role: DeviceRole::Manager,
                },
            )
            .unwrap();
            let account = ledger.state().unwrap().checkpoint.account;
            let pin = WitnessPin::new(account, witness.public_key().clone()).unwrap();
            Self {
                root,
                witness,
                manager,
                ledger,
                pin,
            }
        }

        fn rotate(&self, ledger: &Ledger, npub: Digest) -> Update {
            ledger
                .propose(
                    Change::RotateIdentity(npub),
                    Authority::Root,
                    &self.root,
                    None,
                )
                .unwrap()
        }

        fn signed(&self, challenge: &Challenge, checkpoint: Checkpoint) -> Proof {
            sign(challenge.request(), checkpoint, &self.witness, DOMAIN)
        }

        fn refusal(
            &self,
            challenge: Challenge,
            floor: Checkpoint,
            proof: Option<&Proof>,
            now: u64,
        ) -> Option<AccountError> {
            challenge
                .verify(&self.pin, floor, &self.ledger, proof, now)
                .err()
        }
    }

    fn sign(request: Request, checkpoint: Checkpoint, key: &HybridSecret, domain: &[u8]) -> Proof {
        let response = Response {
            request,
            checkpoint,
        };
        let signature = key.sign(&statement(domain, &response).unwrap()).unwrap();
        Proof {
            response,
            signature,
        }
    }

    #[test]
    fn exact_current_witnessed_head_extends_the_pinned_contact() {
        let contact = Fixture::new();
        let floor = contact.ledger.state().unwrap().checkpoint;
        let mut next = contact.ledger.clone();
        next.observe(contact.rotate(&next, [29; 32])).unwrap();
        let latest = next.state().unwrap().checkpoint;
        let challenge = Challenge::start(&contact.pin, floor, 100).unwrap();
        let proof = contact.signed(&challenge, latest);
        let encoded = serde_json::to_vec(&proof).unwrap();
        let decoded = serde_json::from_slice(&encoded).unwrap();
        let admitted = challenge
            .verify(&contact.pin, floor, &next, Some(&decoded), 104)
            .unwrap();
        assert_eq!(
            admitted.into_checkpoint(&contact.pin, floor, 129),
            Ok(latest)
        );

        let challenge = Challenge::start(&contact.pin, latest, 100).unwrap();
        let proof = contact.signed(&challenge, latest);
        let admitted = challenge
            .verify(&contact.pin, latest, &next, Some(&proof), 104)
            .unwrap();
        assert_eq!(
            admitted.into_checkpoint(&contact.pin, latest, 130),
            Err(AccountError::Expired)
        );

        let challenge = Challenge::start(&contact.pin, floor, 100).unwrap();
        let proof = contact.signed(&challenge, latest);
        let admitted = challenge
            .verify(&contact.pin, floor, &next, Some(&proof), 104)
            .unwrap();
        assert_eq!(
            admitted.into_checkpoint(&contact.pin, latest, 105),
            Err(AccountError::Checkpoint)
        );
    }

    #[test]
    fn stale_wrong_branch_and_concurrently_changed_floor_are_refused() {
        let contact = Fixture::new();
        let genesis = contact.ledger.state().unwrap().checkpoint;
        let left = contact.rotate(&contact.ledger, [30; 32]);
        let right = contact.rotate(&contact.ledger, [31; 32]);
        let mut first = contact.ledger.clone();
        first.observe(left).unwrap();
        let floor = first.state().unwrap().checkpoint;
        let mut fork = contact.ledger.clone();
        fork.observe(right.clone()).unwrap();
        let alternate = fork.state().unwrap().checkpoint;
        assert_eq!(alternate.revision, floor.revision);
        assert_ne!(alternate.head, floor.head);

        for (ledger, head, expected) in [
            (&contact.ledger, genesis, AccountError::Checkpoint),
            (&first, alternate, AccountError::Checkpoint),
            (&fork, alternate, AccountError::Checkpoint),
        ] {
            let challenge = Challenge::start(&contact.pin, floor, 600).unwrap();
            let proof = contact.signed(&challenge, head);
            assert_eq!(
                challenge
                    .verify(&contact.pin, floor, ledger, Some(&proof), 602)
                    .err(),
                Some(expected)
            );
        }
        let challenge = Challenge::start(&contact.pin, genesis, 600).unwrap();
        let stale_witness = contact.signed(&challenge, genesis);
        assert_eq!(
            challenge
                .verify(&contact.pin, genesis, &first, Some(&stale_witness), 602)
                .err(),
            Some(AccountError::Checkpoint)
        );
        let challenge = Challenge::start(&contact.pin, genesis, 600).unwrap();
        let proof = contact.signed(&challenge, floor);
        assert_eq!(
            challenge
                .verify(&contact.pin, floor, &first, Some(&proof), 602)
                .err(),
            Some(AccountError::Checkpoint)
        );
        assert_eq!(first.observe(right), Ok(Observed::Conflict));
        let challenge = Challenge::start(&contact.pin, floor, 600).unwrap();
        let proof = contact.signed(&challenge, floor);
        assert_eq!(
            challenge
                .verify(&contact.pin, floor, &first, Some(&proof), 602)
                .err(),
            Some(AccountError::Conflict)
        );
    }

    #[test]
    fn missing_replayed_wrong_witness_or_wrong_domain_proofs_are_refused() {
        let contact = Fixture::new();
        let floor = contact.ledger.state().unwrap().checkpoint;
        let challenge = || Challenge::start(&contact.pin, floor, 200).unwrap();
        assert_eq!(
            contact.refusal(challenge(), floor, None, 201),
            Some(AccountError::Authentication)
        );
        let begin = challenge();
        let replay = contact.signed(&begin, floor);
        assert!(
            begin
                .verify(&contact.pin, floor, &contact.ledger, Some(&replay), 201)
                .is_ok()
        );
        assert_eq!(
            contact.refusal(challenge(), floor, Some(&replay), 201),
            Some(AccountError::Authentication)
        );

        let wrong_key = HybridSecret::generate().unwrap();
        let begin = challenge();
        let impostor = sign(begin.request(), floor, &wrong_key, DOMAIN);
        assert_eq!(
            contact.refusal(begin, floor, Some(&impostor), 201),
            Some(AccountError::Authentication)
        );
        let begin = challenge();
        let old_domain = sign(begin.request(), floor, &contact.witness, b"freshness-proof");
        assert_eq!(
            contact.refusal(begin, floor, Some(&old_domain), 201),
            Some(AccountError::Authentication)
        );
        let wrong_pin = WitnessPin::new(floor.account, wrong_key.public_key().clone()).unwrap();
        let begin = challenge();
        let genuine = contact.signed(&begin, floor);
        assert_eq!(
            begin
                .verify(&wrong_pin, floor, &contact.ledger, Some(&genuine), 201)
                .err(),
            Some(AccountError::Authentication)
        );

        for now in [199, 230] {
            let begin = challenge();
            let genuine = contact.signed(&begin, floor);
            assert_eq!(
                contact.refusal(begin, floor, Some(&genuine), now),
                Some(AccountError::Expired)
            );
        }
    }

    #[test]
    fn a_valid_signature_cannot_rebind_the_pinned_account_or_version() {
        let contact = Fixture::new();
        let floor = contact.ledger.state().unwrap().checkpoint;
        let begin = Challenge::start(&contact.pin, floor, 300).unwrap();
        let head_from_other_account = Checkpoint {
            account: [41; 32],
            ..floor
        };
        let valid_proof_wrong_account = contact.signed(&begin, head_from_other_account);
        assert_eq!(
            begin
                .verify(
                    &contact.pin,
                    floor,
                    &contact.ledger,
                    Some(&valid_proof_wrong_account),
                    301
                )
                .err(),
            Some(AccountError::Checkpoint)
        );
        let begin = Challenge::start(&contact.pin, floor, 300).unwrap();
        let unsupported = Request {
            version: 2,
            ..begin.request()
        };
        let valid_proof_wrong_version = sign(unsupported, floor, &contact.witness, DOMAIN);
        assert_eq!(
            begin
                .verify(
                    &contact.pin,
                    floor,
                    &contact.ledger,
                    Some(&valid_proof_wrong_version),
                    301
                )
                .err(),
            Some(AccountError::Authentication)
        );
        let own_root = WitnessPin::new(floor.account, contact.root.public_key().clone());
        assert_eq!(own_root.err(), Some(AccountError::Authority));
        let own_device =
            WitnessPin::new(floor.account, contact.manager.public_key().clone()).unwrap();
        let begin = Challenge::start(&own_device, floor, 300).unwrap();
        let device_proof = sign(begin.request(), floor, &contact.manager, DOMAIN);
        assert_eq!(
            begin
                .verify(
                    &own_device,
                    floor,
                    &contact.ledger,
                    Some(&device_proof),
                    301
                )
                .err(),
            Some(AccountError::Authority)
        );
    }
}
