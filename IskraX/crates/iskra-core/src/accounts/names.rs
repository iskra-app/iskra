//! Signed, append-only registry for public Iskra Names. The registrar
//! authorizes mutations before signing; mirrors receive public records only.
//! A resolved name is never an authorization to replace a pinned contact.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::{
    AccountError, Digest, HybridPublic, HybridSecret, HybridSignature, crypto::statement, digest,
};

const VERSION: u8 = 1;
const DOMAIN: &[u8] = b"Iskra Names registry record v1";
const PIN_DOMAIN: &[u8] = b"Iskra Names registrar key v1";
const LEASE_SECONDS: u64 = 3600;
const MAX_CLOCK_SKEW: u64 = 60;
pub const MAX_PAGE_RECORDS: usize = 64;

type Result<T> = std::result::Result<T, AccountError>;

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum NameChange {
    Claim {
        account: Digest,
        npub: Digest,
        name: String,
    },
    Release {
        account: Digest,
        name: String,
    },
    Reserve {
        name: String,
        reserved: bool,
    },
    Verify {
        account: Digest,
        name: String,
        verified: bool,
    },
    Renew,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u8,
    revision: u64,
    previous: Digest,
    issued_at: u64,
    valid_until: u64,
    change: NameChange,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SignedNameRecord {
    record: Record,
    signature: HybridSignature,
}

impl SignedNameRecord {
    pub fn revision(&self) -> u64 {
        self.record.revision
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NamesCheckpoint {
    pub revision: u64,
    pub head: Digest,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct NameBinding {
    pub account: Digest,
    pub npub: Digest,
    pub verified_by_registrar: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Lookup {
    Current(Option<NameBinding>),
    Cached(Option<NameBinding>),
}

#[derive(Clone)]
pub struct NamesRegistry {
    key: HybridPublic,
    checkpoint: NamesCheckpoint,
    issued_at: u64,
    valid_until: u64,
    forked: bool,
    names: BTreeMap<String, NameBinding>,
    preferred: BTreeMap<Digest, String>,
    reserved: BTreeSet<String>,
}

pub fn registrar_fingerprint(key: &HybridPublic) -> Result<Digest> {
    key.fingerprint(PIN_DOMAIN)
}

fn check_name(name: &str) -> Result<()> {
    let bytes = name.as_bytes();
    if !(3..=32).contains(&bytes.len())
        || !bytes[0].is_ascii_lowercase()
        || !bytes.iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
        })
    {
        return Err(AccountError::Format);
    }
    Ok(())
}

impl NamesRegistry {
    /// The registrar fingerprint comes from app configuration or another
    /// independently trusted source, never from a mirror response.
    pub fn from_pin(key: HybridPublic, expected: Digest) -> Result<Self> {
        if registrar_fingerprint(&key)? != expected {
            return Err(AccountError::Authentication);
        }
        Ok(Self {
            key,
            checkpoint: NamesCheckpoint::default(),
            issued_at: 0,
            valid_until: 0,
            forked: false,
            names: BTreeMap::new(),
            preferred: BTreeMap::new(),
            reserved: BTreeSet::new(),
        })
    }

    pub fn checkpoint(&self) -> NamesCheckpoint {
        self.checkpoint
    }

    pub fn conflicted(&self) -> bool {
        self.forked
    }

    /// Authenticate one statement for comparison with the durable history.
    /// Installing it still requires continuity and valid registry changes.
    pub fn authenticate_record(&self, signed: &SignedNameRecord, now: u64) -> Result<Digest> {
        let record = &signed.record;
        if record.version != VERSION
            || record.revision == 0
            || record.issued_at == 0
            || record.issued_at > now.saturating_add(MAX_CLOCK_SKEW)
            || !record
                .valid_until
                .checked_sub(record.issued_at)
                .is_some_and(|age| (1..=LEASE_SECONDS).contains(&age))
        {
            return Err(AccountError::Format);
        }
        let message = statement(DOMAIN, record)?;
        self.key.verify(&message, &signed.signature)?;
        Ok(digest(&message))
    }

    /// Used by the trusted registrar after authenticating the account or
    /// authorizing an operator action. The service must persist and publish
    /// each record atomically before issuing another record.
    pub fn issue(
        &mut self,
        registrar: &HybridSecret,
        change: NameChange,
        now: u64,
    ) -> Result<SignedNameRecord> {
        if registrar.public_key() != &self.key {
            return Err(AccountError::Authentication);
        }
        let record = Record {
            version: VERSION,
            revision: self
                .checkpoint
                .revision
                .checked_add(1)
                .ok_or(AccountError::Checkpoint)?,
            previous: self.checkpoint.head,
            issued_at: now,
            valid_until: now.checked_add(LEASE_SECONDS).ok_or(AccountError::Format)?,
            change,
        };
        let signature = registrar.sign(&statement(DOMAIN, &record)?)?;
        let signed = SignedNameRecord { record, signature };
        self.install(std::slice::from_ref(&signed), now)?;
        Ok(signed)
    }

    /// Authenticate a bounded contiguous page atomically. Historical pages
    /// can be installed from a mirror while catching up. Their names are
    /// returned as cached until an unexpired lease is reached.
    pub fn install(&mut self, records: &[SignedNameRecord], now: u64) -> Result<()> {
        if self.forked {
            return Err(AccountError::Conflict);
        }
        if records.is_empty() || records.len() > MAX_PAGE_RECORDS {
            return Err(AccountError::Format);
        }
        let mut next = self.clone();
        for signed in records {
            let record = &signed.record;
            let head = self.authenticate_record(signed, now)?;
            if (record.revision == self.checkpoint.revision && head != self.checkpoint.head)
                || (record.revision == next.checkpoint.revision && head != next.checkpoint.head)
            {
                self.forked = true;
                return Err(AccountError::Conflict);
            }
            if record.revision == next.checkpoint.revision && head == next.checkpoint.head {
                continue;
            }
            if record.revision.checked_sub(1) != Some(next.checkpoint.revision)
                || record.previous != next.checkpoint.head
                || record.issued_at < next.issued_at
            {
                return Err(AccountError::Checkpoint);
            }
            next.apply(&record.change)?;
            next.checkpoint = NamesCheckpoint {
                revision: record.revision,
                head,
            };
            next.issued_at = record.issued_at;
            next.valid_until = record.valid_until;
        }
        *self = next;
        Ok(())
    }

    pub fn resolve(&self, name: &str, now: u64) -> Result<Lookup> {
        check_name(name)?;
        if self.forked {
            return Err(AccountError::Conflict);
        }
        let binding = self.names.get(name).copied();
        if self.checkpoint.revision > 0
            && now.saturating_add(MAX_CLOCK_SKEW) >= self.issued_at
            && now < self.valid_until
        {
            Ok(Lookup::Current(binding))
        } else {
            Ok(Lookup::Cached(binding))
        }
    }

    fn apply(&mut self, change: &NameChange) -> Result<()> {
        match change {
            NameChange::Claim {
                account,
                npub,
                name,
            } => {
                check_name(name)?;
                if *account == [0; 32] || *npub == [0; 32] {
                    return Err(AccountError::Format);
                }
                if self.reserved.contains(name)
                    || self
                        .names
                        .get(name)
                        .is_some_and(|old| old.account != *account)
                {
                    return Err(AccountError::Authority);
                }
                if let Some(old) = self.preferred.insert(*account, name.clone())
                    && old != *name
                {
                    self.names.remove(&old);
                }
                let verified_by_registrar = self
                    .names
                    .get(name)
                    .is_some_and(|binding| binding.npub == *npub && binding.verified_by_registrar);
                self.names.insert(
                    name.clone(),
                    NameBinding {
                        account: *account,
                        npub: *npub,
                        verified_by_registrar,
                    },
                );
            }
            NameChange::Release { account, name } => {
                check_name(name)?;
                if self.preferred.get(account) != Some(name) {
                    return Err(AccountError::Authority);
                }
                self.preferred.remove(account);
                self.names.remove(name);
            }
            NameChange::Reserve { name, reserved } => {
                check_name(name)?;
                if *reserved {
                    if self.names.contains_key(name) {
                        return Err(AccountError::Authority);
                    }
                    self.reserved.insert(name.clone());
                } else {
                    self.reserved.remove(name);
                }
            }
            NameChange::Verify {
                account,
                name,
                verified,
            } => {
                check_name(name)?;
                let binding = self
                    .names
                    .get_mut(name)
                    .filter(|binding| binding.account == *account)
                    .ok_or(AccountError::Authority)?;
                binding.verified_by_registrar = *verified;
            }
            NameChange::Renew => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claim(name: &str, account: u8) -> NameChange {
        NameChange::Claim {
            name: name.into(),
            account: [account; 32],
            npub: [account + 20; 32],
        }
    }

    #[test]
    fn mirrors_apply_the_same_ordered_log_and_never_rebind_a_pinned_contact() {
        let signer = HybridSecret::generate().unwrap();
        let key = signer.public_key().clone();
        let pin = registrar_fingerprint(&key).unwrap();
        let mut writer = NamesRegistry::from_pin(key.clone(), pin).unwrap();
        let mut reader = NamesRegistry::from_pin(key, pin).unwrap();
        let first = writer.issue(&signer, claim("aurora", 1), 100).unwrap();
        let verified = writer
            .issue(
                &signer,
                NameChange::Verify {
                    account: [1; 32],
                    name: "aurora".into(),
                    verified: true,
                },
                101,
            )
            .unwrap();
        reader.install(&[first.clone(), verified], 101).unwrap();
        let Lookup::Current(Some(original)) = reader.resolve("aurora", 101).unwrap() else {
            panic!("verified public binding")
        };
        assert!(original.verified_by_registrar);
        assert_eq!(
            writer.issue(&signer, claim("aurora", 2), 102),
            Err(AccountError::Authority)
        );
        let rename = writer.issue(&signer, claim("spark", 1), 103).unwrap();
        let reused = writer.issue(&signer, claim("aurora", 2), 104).unwrap();
        assert_eq!(reader.install(&[first], 104), Err(AccountError::Checkpoint));
        reader.install(&[rename, reused.clone()], 104).unwrap();
        reader.install(&[reused], 104).unwrap();
        let Lookup::Current(Some(replacement)) = reader.resolve("aurora", 104).unwrap() else {
            panic!("reused name")
        };
        assert_ne!(replacement.account, original.account);
        assert!(!replacement.verified_by_registrar);
        assert_eq!(
            reader.resolve("aurora", 104 + LEASE_SECONDS).unwrap(),
            Lookup::Cached(Some(replacement))
        );
        assert_eq!(reader.resolve("Aurora", 104), Err(AccountError::Format));
    }

    #[test]
    fn invalid_pages_are_atomic_and_a_signed_equivocation_freezes_the_cache() {
        let signer = HybridSecret::generate().unwrap();
        let key = signer.public_key().clone();
        let pin = registrar_fingerprint(&key).unwrap();
        let mut writer = NamesRegistry::from_pin(key.clone(), pin).unwrap();
        let mut reader = NamesRegistry::from_pin(key, pin).unwrap();
        let reserved = writer
            .issue(
                &signer,
                NameChange::Reserve {
                    name: "iskra".into(),
                    reserved: true,
                },
                15,
            )
            .unwrap();
        assert_eq!(
            writer.issue(&signer, claim("iskra", 1), 16),
            Err(AccountError::Authority)
        );
        let mut competing = writer.clone();
        let correct = writer.issue(&signer, claim("alice", 1), 16).unwrap();
        let switched = competing.issue(&signer, claim("alice", 2), 16).unwrap();
        let mut tampered = correct.clone();
        tampered.record.change = claim("diana", 2);
        assert_eq!(
            reader.install(&[reserved.clone(), tampered], 16),
            Err(AccountError::Authentication)
        );
        assert_eq!(reader.checkpoint(), NamesCheckpoint::default());
        reader.install(&[reserved, correct], 16).unwrap();
        assert_eq!(reader.install(&[switched], 16), Err(AccountError::Conflict));
        assert!(reader.conflicted());
        assert_eq!(reader.resolve("alice", 16), Err(AccountError::Conflict));
        let renew = writer.issue(&signer, NameChange::Renew, 17).unwrap();
        assert_eq!(reader.install(&[renew], 17), Err(AccountError::Conflict));
    }
}
