use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::{
    AccountError, Digest, HybridPublic, HybridSecret, HybridSignature, crypto::statement, digest,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceRole {
    Member,
    Manager,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Device {
    pub label: String,
    pub key: HybridPublic,
    pub role: DeviceRole,
}

impl Device {
    pub fn id(&self) -> Result<Digest, AccountError> {
        if self.label.trim().is_empty() || self.label.len() > 128 {
            return Err(AccountError::Format);
        }
        self.key.fingerprint(b"device-id")
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Authority {
    Root,
    Device(Digest),
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    Genesis {
        root: HybridPublic,
        npub: Digest,
        device: Device,
    },
    Add(Device),
    Revoke(Digest),
    RevokeOthers {
        retain: Digest,
    },
    RotateIdentity(Digest),
    RotateRoot(HybridPublic),
    RefreshRecovery,
    Recover(Device),
    Resolve {
        other: Box<Update>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Body {
    version: u8,
    account: Digest,
    revision: u64,
    parent: Digest,
    authority: Authority,
    change: Change,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Update {
    body: Body,
    signature: HybridSignature,
    successor: Option<HybridSignature>,
}

impl Update {
    fn signed(
        body: Body,
        signer: &HybridSecret,
        successor: Option<&HybridSecret>,
    ) -> Result<Self, AccountError> {
        let bytes = statement(b"registry-update", &body)?;
        Ok(Self {
            signature: signer.sign(&bytes)?,
            successor: successor
                .map(|key| key.sign(&statement(b"root-succession", &body)?))
                .transpose()?,
            body,
        })
    }

    fn hash(&self) -> Result<Digest, AccountError> {
        Ok(digest(&statement(b"registry-head", &self.body)?))
    }

    fn verify(&self, key: &HybridPublic) -> Result<(), AccountError> {
        key.verify(&statement(b"registry-update", &self.body)?, &self.signature)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Checkpoint {
    pub account: Digest,
    pub revision: u64,
    pub head: Digest,
}

#[derive(Clone, Debug)]
pub struct State {
    pub checkpoint: Checkpoint,
    pub root: HybridPublic,
    pub npub: Digest,
    pub devices: BTreeMap<Digest, Device>,
    retired: BTreeSet<Digest>,
}

impl State {
    fn from_genesis(update: &Update, trusted_id: Digest) -> Result<Self, AccountError> {
        let Body {
            version: 1,
            revision: 1,
            account,
            parent,
            authority: Authority::Root,
            change: Change::Genesis { root, npub, device },
        } = &update.body
        else {
            return Err(AccountError::Format);
        };
        if *account != trusted_id
            || root.fingerprint(b"root-id")? != trusted_id
            || *parent != [0; 32]
            || device.role != DeviceRole::Manager
            || update.successor.is_some()
        {
            return Err(AccountError::Authentication);
        }
        update.verify(root)?;
        Ok(Self {
            checkpoint: Checkpoint {
                account: trusted_id,
                revision: 1,
                head: update.hash()?,
            },
            root: root.clone(),
            npub: *npub,
            devices: [(device.id()?, device.clone())].into(),
            retired: BTreeSet::new(),
        })
    }

    fn apply(
        &mut self,
        update: &Update,
        common: Option<(&State, &Update)>,
    ) -> Result<(), AccountError> {
        let body = &update.body;
        if body.version != 1 {
            return Err(AccountError::Format);
        }
        if body.account != self.checkpoint.account
            || body.parent != self.checkpoint.head
            || self.checkpoint.revision.checked_add(1) != Some(body.revision)
        {
            return Err(AccountError::Checkpoint);
        }
        let key = match body.authority {
            Authority::Root => &self.root,
            Authority::Device(id) => {
                let device = self.devices.get(&id).ok_or(AccountError::Authority)?;
                if device.role != DeviceRole::Manager {
                    return Err(AccountError::Authority);
                }
                &device.key
            }
        };
        update.verify(key)?;
        let is_root = body.authority == Authority::Root;
        if !matches!(body.change, Change::RotateRoot(_)) && update.successor.is_some() {
            return Err(AccountError::Format);
        }
        match &body.change {
            Change::Genesis { .. } => return Err(AccountError::Format),
            Change::Add(device) => {
                let id = device.id()?;
                if (!is_root && device.role != DeviceRole::Member)
                    || self.devices.contains_key(&id)
                    || self.retired.contains(&id)
                    || device.key == self.root
                {
                    return Err(AccountError::Authority);
                }
                self.devices.insert(id, device.clone());
            }
            Change::Revoke(id) => {
                let removed = self.devices.get(id).ok_or(AccountError::Authority)?;
                if (!is_root && removed.role != DeviceRole::Member) || self.devices.len() < 2 {
                    return Err(AccountError::Authority);
                }
                self.devices.remove(id);
                self.retired.insert(*id);
            }
            Change::RevokeOthers { retain } if is_root => {
                let keep = self
                    .devices
                    .get(retain)
                    .cloned()
                    .ok_or(AccountError::Authority)?;
                self.retired
                    .extend(self.devices.keys().copied().filter(|id| id != retain));
                self.devices = [(*retain, keep)].into();
            }
            Change::RotateIdentity(npub) if is_root && *npub != self.npub => self.npub = *npub,
            Change::RotateRoot(root) if is_root && root != &self.root => {
                if root.suite() < self.root.suite()
                    || self.devices.values().any(|device| &device.key == root)
                {
                    return Err(AccountError::Authority);
                }
                root.verify(
                    &statement(b"root-succession", body)?,
                    update
                        .successor
                        .as_ref()
                        .ok_or(AccountError::Authentication)?,
                )?;
                self.root = root.clone();
            }
            Change::RefreshRecovery if is_root => {}
            Change::Recover(device) if is_root && device.role == DeviceRole::Manager => {
                let id = device.id()?;
                if self.devices.contains_key(&id)
                    || self.retired.contains(&id)
                    || device.key == self.root
                {
                    return Err(AccountError::Authority);
                }
                self.retired.extend(self.devices.keys().copied());
                self.devices = [(id, device.clone())].into();
            }
            Change::Resolve { other } if is_root => {
                let (parent, winner) = common.ok_or(AccountError::Conflict)?;
                if winner.body.parent != parent.checkpoint.head
                    || other.body.parent != parent.checkpoint.head
                    || other.hash()? == winner.hash()?
                    || matches!(other.body.change, Change::Resolve { .. })
                    || matches!(winner.body.change, Change::Resolve { .. })
                {
                    return Err(AccountError::Conflict);
                }
                // Require the Root at the shared parent as well as the Root after the
                // selected branch. A branch that rotated Root needs an explicit anchor.
                if self.root != parent.root {
                    return Err(AccountError::Conflict);
                }
                parent.clone().apply(other, None)?;
            }
            _ => return Err(AccountError::Authority),
        }
        self.checkpoint = Checkpoint {
            account: body.account,
            revision: body.revision,
            head: update.hash()?,
        };
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Ledger {
    entries: Vec<Update>,
    conflict: Option<Update>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Observed {
    Accepted,
    Known,
    Conflict,
}

impl Ledger {
    pub fn new(root: &HybridSecret, npub: Digest, device: Device) -> Result<Self, AccountError> {
        let account = root.public_key().fingerprint(b"root-id")?;
        if root.public_key() == &device.key {
            return Err(AccountError::Authority);
        }
        let genesis = Update::signed(
            Body {
                version: 1,
                account,
                revision: 1,
                parent: [0; 32],
                authority: Authority::Root,
                change: Change::Genesis {
                    root: root.public_key().clone(),
                    npub,
                    device,
                },
            },
            root,
            None,
        )?;
        State::from_genesis(&genesis, account)?;
        Ok(Self {
            entries: vec![genesis],
            conflict: None,
        })
    }

    pub fn root_id(&self) -> Result<Digest, AccountError> {
        self.entries
            .first()
            .map(|u| u.body.account)
            .ok_or(AccountError::Format)
    }

    fn verified_entries(entries: &[Update], pinned: Digest) -> Result<State, AccountError> {
        let (first, rest) = entries.split_first().ok_or(AccountError::Format)?;
        let mut state = State::from_genesis(first, pinned)?;
        let mut before_last = state.clone();
        let mut previous = first;
        for update in rest {
            let before = state.clone();
            state.apply(update, Some((&before_last, previous)))?;
            before_last = before;
            previous = update;
        }
        Ok(state)
    }

    pub fn verify(&self, pinned: Digest) -> Result<State, AccountError> {
        let state = Self::verified_entries(&self.entries, pinned)?;
        if let Some(other) = &self.conflict {
            let prefix = self.entries.split_last().ok_or(AccountError::Format)?.1;
            let mut parent = Self::verified_entries(prefix, pinned)?;
            if other.hash()? == state.checkpoint.head
                || matches!(other.body.change, Change::Resolve { .. })
            {
                return Err(AccountError::Conflict);
            }
            parent.apply(other, None)?;
        }
        Ok(state)
    }

    pub fn state(&self) -> Result<State, AccountError> {
        self.verify(self.root_id()?)
    }

    pub fn conflicted(&self) -> bool {
        self.conflict.is_some()
    }

    pub fn propose(
        &self,
        change: Change,
        authority: Authority,
        signer: &HybridSecret,
        successor: Option<&HybridSecret>,
    ) -> Result<Update, AccountError> {
        let state = self.state()?;
        if self.conflicted() && !matches!(change, Change::Resolve { .. }) {
            return Err(AccountError::Conflict);
        }
        let checkpoint = state.checkpoint;
        Update::signed(
            Body {
                version: 1,
                account: checkpoint.account,
                revision: checkpoint
                    .revision
                    .checked_add(1)
                    .ok_or(AccountError::Format)?,
                parent: checkpoint.head,
                authority,
                change,
            },
            signer,
            successor,
        )
    }

    pub fn observe(&mut self, update: Update) -> Result<Observed, AccountError> {
        let pinned = self.root_id()?;
        let mut state = self.verify(pinned)?;
        if update.hash()? == state.checkpoint.head {
            return Ok(Observed::Known);
        }
        let (last, prefix) = self.entries.split_last().ok_or(AccountError::Format)?;
        if state.checkpoint.revision == update.body.revision && !prefix.is_empty() {
            let mut parent = Self::verified_entries(prefix, pinned)?;
            if matches!(last.body.change, Change::Resolve { .. })
                || matches!(update.body.change, Change::Resolve { .. })
            {
                return Err(AccountError::Conflict);
            }
            parent.apply(&update, None)?;
            if let Some(other) = &self.conflict {
                if other.hash()? != update.hash()? {
                    return Err(AccountError::Conflict);
                }
            } else {
                self.conflict = Some(update);
            }
            return Ok(Observed::Conflict);
        }
        if let Some(other) = &self.conflict {
            let Change::Resolve { other: resolved } = &update.body.change else {
                return Err(AccountError::Conflict);
            };
            if other.hash()? != resolved.hash()? {
                return Err(AccountError::Conflict);
            }
        }
        let parent = (!prefix.is_empty())
            .then(|| Self::verified_entries(prefix, pinned))
            .transpose()?;
        state.apply(&update, parent.as_ref().map(|parent| (parent, last)))?;
        self.entries.push(update);
        self.conflict = None;
        Ok(Observed::Accepted)
    }

    pub fn resolve(&mut self, root: &HybridSecret) -> Result<(), AccountError> {
        let other = self.conflict.clone().ok_or(AccountError::Conflict)?;
        let change = Change::Resolve {
            other: Box::new(other),
        };
        let resolution = self.propose(change, Authority::Root, root, None)?;
        self.observe(resolution)?;
        Ok(())
    }

    pub fn extends(&self, trusted: Checkpoint) -> Result<State, AccountError> {
        let state = self.verify(trusted.account)?;
        let index = trusted
            .revision
            .checked_sub(1)
            .ok_or(AccountError::Checkpoint)?;
        let at_checkpoint = self
            .entries
            .get(usize::try_from(index).map_err(|_| AccountError::Checkpoint)?)
            .ok_or(AccountError::Checkpoint)?;
        if trusted.head != at_checkpoint.hash()? || self.conflicted() {
            return Err(AccountError::Checkpoint);
        }
        Ok(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(label: &str, key: &HybridSecret, role: DeviceRole) -> Device {
        Device {
            label: label.into(),
            key: key.public_key().clone(),
            role,
        }
    }

    #[test]
    fn delegation_nostr_key_compromise_fork_and_root_rotation_remain_separate() {
        let root =
            HybridSecret::generate_for(crate::accounts::HybridSuite::Ed25519MlDsa44).unwrap();
        let manager = HybridSecret::generate().unwrap();
        let outsider = HybridSecret::generate().unwrap();
        let member = HybridSecret::generate().unwrap();
        let mut ledger = Ledger::new(
            &root,
            [30; 32],
            device("First", &manager, DeviceRole::Manager),
        )
        .unwrap();
        let first = ledger.state().unwrap().checkpoint;
        let manager_id = device("First", &manager, DeviceRole::Manager).id().unwrap();
        assert!(ledger.verify([0; 32]).is_err());
        let forged = ledger
            .propose(
                Change::RotateIdentity([31; 32]),
                Authority::Root,
                &outsider,
                None,
            )
            .unwrap();
        assert_eq!(ledger.observe(forged), Err(AccountError::Authentication));
        let manager_claim = ledger
            .propose(
                Change::Add(device("Manager", &outsider, DeviceRole::Manager)),
                Authority::Device(manager_id),
                &manager,
                None,
            )
            .unwrap();
        assert_eq!(ledger.observe(manager_claim), Err(AccountError::Authority));
        let left = ledger
            .propose(
                Change::Add(device("Second", &member, DeviceRole::Member)),
                Authority::Device(manager_id),
                &manager,
                None,
            )
            .unwrap();
        let right = ledger
            .propose(
                Change::Add(device("Different", &outsider, DeviceRole::Member)),
                Authority::Device(manager_id),
                &manager,
                None,
            )
            .unwrap();
        let mut stale = ledger.clone();
        assert_eq!(ledger.observe(left), Ok(Observed::Accepted));
        assert_eq!(ledger.observe(right), Ok(Observed::Conflict));
        assert!(
            ledger
                .propose(
                    Change::RotateIdentity([31; 32]),
                    Authority::Root,
                    &root,
                    None
                )
                .is_err()
        );
        ledger.resolve(&root).unwrap();
        assert!(!ledger.conflicted());
        let retired = device("Second", &member, DeviceRole::Member).id().unwrap();
        let revoke = ledger
            .propose(Change::Revoke(retired), Authority::Root, &root, None)
            .unwrap();
        ledger.observe(revoke).unwrap();
        let new_root = HybridSecret::generate().unwrap();
        let succession = ledger
            .propose(
                Change::RotateRoot(new_root.public_key().clone()),
                Authority::Root,
                &root,
                Some(&new_root),
            )
            .unwrap();
        ledger.observe(succession).unwrap();
        let rotate = ledger
            .propose(
                Change::RotateIdentity([31; 32]),
                Authority::Root,
                &new_root,
                None,
            )
            .unwrap();
        ledger.observe(rotate).unwrap();
        let state = ledger.extends(first).unwrap();
        assert_eq!(state.checkpoint.account, first.account);
        assert_eq!(state.root, *new_root.public_key());
        assert!(state.root.suite() > root.public_key().suite());
        assert_eq!(state.npub, [31; 32]);
        let replay = ledger
            .propose(
                Change::Add(device("Replay", &member, DeviceRole::Member)),
                Authority::Root,
                &new_root,
                None,
            )
            .unwrap();
        assert_eq!(ledger.observe(replay), Err(AccountError::Authority));
        assert!(stale.extends(state.checkpoint).is_err());
        assert!(
            stale
                .observe(revoke_only_for_new_head(&ledger, &new_root))
                .is_err()
        );
    }

    fn revoke_only_for_new_head(ledger: &Ledger, signer: &HybridSecret) -> Update {
        ledger
            .propose(Change::RefreshRecovery, Authority::Root, signer, None)
            .unwrap()
    }
}
