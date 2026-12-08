mod adapter_probe;
mod backend;
mod classic_sdk_probe;
mod native;
mod relay;

use std::path::Path;

use backend::{
    decode_message, decode_package, encode_message, encode_package, ensure, group_request,
    open_engine, random_key,
};
use cgka_engine::{Ciphersuite, DEFAULT_CIPHERSUITE, Engine, canonicalization::ConvergenceStatus};
use cgka_traits::{
    app_event::{MARMOT_APP_EVENT_KIND_CHAT, MarmotAppEvent},
    engine::{
        CgkaEngine, GroupEvent, KeyPackage, OutboundWelcome, SealedWelcome, SendIntent, SendResult,
    },
    error::EngineError,
    ingest::{IngestOutcome, PeeledMessage},
    peeler::InboxSealer,
    storage::MessageStorage,
    transport::TransportMessage,
    types::{GroupId, MessageId},
};
use iskra_x_core::accounts::native_leaf::{ControlAuthorization, ControlKind};
use nostr::prelude::{EventId, Keys, Timestamp};
use storage_sqlite::SqliteAccountStorage;
use transport_nostr_peeler::NostrInboxSealer;
use zeroize::Zeroizing;

use native::{CommitAction, DeviceAuthority};
use relay::Relay;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

const NATIVE_SUITE: Ciphersuite =
    Ciphersuite::MLS_128_MLKEM768X25519_CHACHA20POLY1305_SHA384_MLDSA44;

#[derive(Clone, Copy)]
enum Mode {
    Classic,
    NativeSmoke,
}

impl Mode {
    fn suite(self) -> Ciphersuite {
        match self {
            Self::Classic => DEFAULT_CIPHERSUITE,
            Self::NativeSmoke => NATIVE_SUITE,
        }
    }

    fn expected_codepoint(self) -> u16 {
        match self {
            Self::Classic => 0x0001,
            Self::NativeSmoke => 0x0020,
        }
    }
}

struct Peer {
    engine: Engine<SqliteAccountStorage>,
    storage: SqliteAccountStorage,
    keys: Keys,
    inbox: NostrInboxSealer,
    mode: Mode,
}

impl Peer {
    fn open(db: &Path, storage_key: &[u8; 32], keys: Keys, mode: Mode) -> Result<Self> {
        let suite = mode.suite();
        ensure(
            u16::from(suite) == mode.expected_codepoint(),
            "unexpected MDK cipher suite codepoint",
        )?;
        let (engine, storage, inbox) = open_engine(db, storage_key, &keys, suite)?;
        Ok(Self {
            engine,
            storage,
            keys,
            inbox,
            mode,
        })
    }

    async fn publish_package(&mut self, relay: &Relay) -> Result<(KeyPackage, EventId)> {
        let package = self
            .engine
            .fresh_key_package_for_ciphersuite(self.mode.suite())
            .await?;
        let event = encode_package(
            &self.keys,
            self.engine.self_id(),
            package.clone(),
            &relay.url(),
        )?;
        relay.publish(&event)?;
        Ok((package, event.id))
    }

    fn fetch_package(&self, relay: &Relay, id: EventId, expected: &Keys) -> Result<KeyPackage> {
        decode_package(
            &self.engine,
            &relay.fetch(id)?,
            expected.public_key(),
            self.mode.expected_codepoint(),
        )
    }

    async fn create(
        &mut self,
        relay: &Relay,
        members: Vec<KeyPackage>,
    ) -> Result<(GroupId, Vec<OutboundWelcome>)> {
        let req = group_request("Synthetic Marmot group".to_owned(), members, &relay.url())?;
        let (group, result) = self.engine.create_group(req).await?;
        let SendResult::FoundingGroupCreated { welcomes } = result else {
            return Err("unexpected group creation result".into());
        };
        ensure(
            self.engine.group_ciphersuite(&group)? == self.mode.suite(),
            "creator suite mismatch",
        )?;
        Ok((group, welcomes))
    }

    async fn publish_welcomes(
        &mut self,
        relay: &Relay,
        welcomes: Vec<OutboundWelcome>,
    ) -> Result<Vec<EventId>> {
        let mut sealed = Vec::new();
        for welcome in &welcomes {
            sealed.push(SealedWelcome {
                local_id: welcome.local_id.clone(),
                message: self.inbox.seal_welcome(welcome).await?,
            });
        }
        self.engine.bind_sealed_welcomes(&sealed, None)?;
        sealed
            .into_iter()
            .map(|welcome| publish(relay, &welcome.message))
            .collect()
    }

    async fn join(&mut self, relay: &Relay, id: EventId, group: &GroupId) -> Result<()> {
        let message = fetch(relay, id)?;
        let opened = self.inbox.unseal(&message).await?;
        self.join_opened(message, opened, group).await
    }

    async fn join_opened(
        &mut self,
        message: TransportMessage,
        opened: PeeledMessage,
        group: &GroupId,
    ) -> Result<()> {
        let joined = self.engine.join_welcome(message, opened).await?;
        ensure(&joined == group, "Welcome joined a different group")?;
        ensure(
            self.engine.group_ciphersuite(&joined)? == self.mode.suite(),
            "Welcome cipher suite mismatch",
        )
    }

    async fn send(&mut self, relay: &Relay, group: &GroupId, text: &str) -> Result<EventId> {
        let payload = MarmotAppEvent::new(
            hex::encode(self.engine.self_id().as_slice()),
            Timestamp::now().as_secs(),
            MARMOT_APP_EVENT_KIND_CHAT,
            vec![],
            text,
        )
        .encode()?;
        let result = self
            .engine
            .send(SendIntent::AppMessage {
                group_id: group.clone(),
                payload,
                expected_epoch: None,
                only_to_members: None,
            })
            .await?;
        let SendResult::ApplicationMessage { msg, .. } = result else {
            return Err("test app message unexpectedly deferred".into());
        };
        ensure(
            !msg.payload
                .windows(text.len())
                .any(|window| window == text.as_bytes()),
            "plaintext in relay envelope",
        )?;
        publish(relay, &msg)
    }

    async fn read(
        &mut self,
        relay: &Relay,
        group: &GroupId,
        id: EventId,
        expected: &str,
    ) -> Result<()> {
        let outcome = self.engine.ingest(fetch(relay, id)?).await?;
        if !matches!(outcome, IngestOutcome::Processed) {
            return Err(format!("message not ingested: {outcome:?}").into());
        }
        let messages = self.read_texts(group)?;
        let [(message_id, text)] = messages.as_slice() else {
            return Err(format!("expected one decrypted message, got {}", messages.len()).into());
        };
        ensure(text == expected, "decrypted message differs")?;
        ensure(
            message_id.as_slice() != id.as_bytes(),
            "CGKA content identity unexpectedly equals the Nostr envelope identity",
        )?;
        self.storage
            .delete_pending_application_events(std::slice::from_ref(message_id))?;
        Ok(())
    }

    fn read_texts(&mut self, group: &GroupId) -> Result<Vec<(MessageId, String)>> {
        let mut messages = Vec::new();
        for event in self.engine.drain_events() {
            if let GroupEvent::MessageReceived {
                group_id,
                message_id,
                payload,
                ..
            } = event
                && &group_id == group
            {
                messages.push((message_id, MarmotAppEvent::decode(&payload)?.content));
            }
        }
        Ok(messages)
    }

    async fn publish_commit(&mut self, relay: &Relay, intent: SendIntent) -> Result<EventId> {
        let SendResult::GroupEvolution { msg, pending, .. } = self.engine.send(intent).await?
        else {
            return Err("expected staged group commit".into());
        };
        let id = publish(relay, &msg)?;
        self.engine.confirm_published(pending).await?;
        Ok(id)
    }

    async fn receive_commit(&mut self, relay: &Relay, group: &GroupId, id: EventId) -> Result<()> {
        self.receive_commit_message(group, fetch(relay, id)?).await
    }

    async fn receive_commit_message(
        &mut self,
        group: &GroupId,
        message: TransportMessage,
    ) -> Result<()> {
        let outcome = self.engine.ingest(message).await?;
        if !matches!(outcome, IngestOutcome::Buffered { .. }) {
            return Err(format!("expected buffered commit: {outcome:?}").into());
        }
        let outcome = self
            .engine
            .converge_stored_openmls_messages_at(group, u64::MAX)?;
        ensure(
            outcome.convergence_status == ConvergenceStatus::Settled,
            "commit did not converge",
        )
    }
}

fn publish(relay: &Relay, message: &TransportMessage) -> Result<EventId> {
    let event = encode_message(message)?;
    relay.publish(&event)?;
    Ok(event.id)
}

fn fetch(relay: &Relay, id: EventId) -> Result<TransportMessage> {
    decode_message(&relay.fetch(id)?)
}

async fn join_native(
    peer: &mut Peer,
    relay: &Relay,
    id: EventId,
    group: &GroupId,
    proof: &ControlAuthorization,
    roster: &[&DeviceAuthority; 3],
) -> Result<()> {
    let message = fetch(relay, id)?;
    let opened = peer.inbox.unseal(&message).await?;
    let bytes = native::welcome_bytes(&opened)?;
    let control = native::inspect_welcome(peer, group, bytes, roster)?;
    let [inviter, other, wrong_signer] = *roster;
    let epoch = peer
        .engine
        .group_record(group)
        .ok()
        .map(|record| record.epoch);
    let wrong = wrong_signer.sign(control.context(), bytes)?;
    ensure(
        wrong_signer.verify(&wrong, &control, bytes).is_err(),
        "Welcome accepted an authorization from a different MLS signer",
    )?;
    ensure(
        native::inspect_welcome(peer, group, bytes, &[inviter, other]).is_err(),
        "Welcome accepted a leaf outside the trusted roster",
    )?;
    inviter.reject_revocation(proof, &control, bytes)?;
    ensure(
        peer.engine
            .group_record(group)
            .ok()
            .map(|record| record.epoch)
            == epoch,
        "rejected Welcome changed the local group",
    )?;
    inviter.verify(proof, &control, bytes)?;
    peer.join_opened(message, opened, group).await
}

struct NativeCommit<'a> {
    intent: SendIntent,
    action: CommitAction<'a>,
    incorrect_action: Option<CommitAction<'a>>,
}

async fn native_evolve(
    relay: &Relay,
    group: &GroupId,
    alice: &mut Peer,
    receivers: &mut [&mut Peer],
    authorities: [&DeviceAuthority; 2],
    commit: NativeCommit<'_>,
) -> Result<Vec<OutboundWelcome>> {
    let NativeCommit {
        intent,
        action,
        incorrect_action,
    } = commit;
    let [authority, wrong_signer] = authorities;
    let before = alice.engine.group_record(group)?.epoch;
    let next = before.next().ok_or("epoch overflow")?;
    let source = native::group_snapshot(alice, group)?;
    let SendResult::GroupEvolution {
        msg,
        pending,
        welcomes,
        ..
    } = alice.engine.send(intent).await?
    else {
        return Err("expected staged native group commit".into());
    };
    let bytes = native::commit_bytes(&source, &msg)?;
    let context = native::context(group, before.0, ControlKind::Commit);
    let proof = authority.sign(context, &bytes)?;
    let wrong_epoch =
        authority.sign(native::context(group, next.0, ControlKind::Commit), &bytes)?;
    let mut changed_group = context;
    changed_group.group[0] ^= 1;
    let wrong_group = authority.sign(changed_group, &bytes)?;
    let wrong_leaf = wrong_signer.sign(context, &bytes)?;
    let mut changed_bytes = bytes;
    changed_bytes.push(0);
    let wrong_message = authority.sign(context, &changed_bytes)?;
    let id = publish(relay, &msg)?;
    for peer in receivers {
        let incoming = fetch(relay, id)?;
        let peeled = native::commit_bytes(&native::group_snapshot(peer, group)?, &incoming)?;
        let control = native::inspect_commit(peer, group, &peeled, action)?;
        if let Some(incorrect) = incorrect_action {
            ensure(
                native::inspect_commit(peer, group, &peeled, incorrect).is_err(),
                "Add accepted a different attested KeyPackage for the same Device",
            )?;
        }
        ensure(
            authority.verify(&wrong_epoch, &control, &peeled).is_err(),
            "Commit accepted a Device authorization for another epoch",
        )?;
        ensure(
            authority.verify(&wrong_group, &control, &peeled).is_err(),
            "Commit accepted a Device authorization for another group",
        )?;
        ensure(
            wrong_signer.verify(&wrong_leaf, &control, &peeled).is_err(),
            "Commit accepted an authorization from a different MLS signer",
        )?;
        ensure(
            authority.verify(&wrong_message, &control, &peeled).is_err(),
            "Commit accepted a Device authorization for different MLS bytes",
        )?;
        authority.reject_revocation(&proof, &control, &peeled)?;
        ensure(
            peer.engine.group_record(group)?.epoch == before,
            "rejected Commit changed the local epoch",
        )?;
        authority.verify(&proof, &control, &peeled)?;
        peer.receive_commit_message(group, incoming).await?;
        ensure(
            peer.engine.group_record(group)?.epoch == next,
            "authorized control did not advance to the next epoch",
        )?;
        ensure(
            native::inspect_commit(peer, group, &peeled, action).is_err(),
            "a previous-epoch Commit still passed control admission",
        )?;
    }
    alice.engine.confirm_published(pending).await?;
    ensure(
        alice.engine.group_record(group)?.epoch == next,
        "commit author did not advance to the same epoch",
    )?;
    Ok(welcomes)
}

async fn invite_native(
    relay: &Relay,
    group: &GroupId,
    alice: &mut Peer,
    carol: &mut Peer,
    dave: &mut Peer,
    authorities: [&DeviceAuthority; 2],
) -> Result<()> {
    let [inviter, existing] = authorities;
    let (other_package, _) = dave.publish_package(relay).await?;
    let (_, source) = dave.publish_package(relay).await?;
    let package = alice.fetch_package(relay, source, &dave.keys)?;
    ensure(
        other_package.bytes() != package.bytes(),
        "alternate KeyPackage must have distinct bytes",
    )?;
    let target = DeviceAuthority::new(&package, &dave.keys)?;
    let wrong_permit = target.attest(&other_package)?;
    let before = carol.engine.group_record(group)?;
    let before_epoch_state = carol.engine.epoch_state(group);
    let intent = SendIntent::Invite {
        group_id: group.clone(),
        key_packages: vec![package],
        initial_admins: vec![],
    };
    ensure(
        matches!(
            carol.engine.send(intent.clone()).await,
            Err(EngineError::NotGroupAdmin { group_id }) if group_id == *group
        ),
        "a regular group member staged an Add",
    )?;
    ensure(
        carol.engine.group_record(group)? == before
            && carol.engine.epoch_state(group) == before_epoch_state,
        "denied Add changed the local group",
    )?;
    let welcomes = native_evolve(
        relay,
        group,
        alice,
        &mut [carol],
        authorities,
        NativeCommit {
            intent,
            action: target.add_action(),
            incorrect_action: Some(CommitAction::Add(&target, &wrong_permit)),
        },
    )
    .await?;
    let [welcome] = welcomes.as_slice() else {
        return Err("native Add did not produce exactly one Welcome".into());
    };
    ensure(
        welcome.recipient == dave.engine.self_id(),
        "Add Welcome is addressed to another member",
    )?;
    let context = native::context(
        group,
        alice.engine.group_record(group)?.epoch.0,
        ControlKind::Welcome,
    );
    let proof = inviter.sign(context, &welcome.payload.ciphertext)?;
    let welcome_ids = alice.publish_welcomes(relay, welcomes).await?;
    join_native(
        dave,
        relay,
        welcome_ids[0],
        group,
        &proof,
        &[inviter, existing, &target],
    )
    .await?;

    let added = alice.send(relay, group, "Native authorized Add").await?;
    dave.read(relay, group, added, "Native authorized Add")
        .await?;
    carol
        .read(relay, group, added, "Native authorized Add")
        .await
}

async fn update_epoch(
    relay: &Relay,
    group: &GroupId,
    alice: &mut Peer,
    bob: &mut Peer,
    carol: &mut Peer,
) -> Result<()> {
    let before = alice.engine.group_record(group)?.epoch;
    let update = alice
        .publish_commit(
            relay,
            SendIntent::SelfUpdate {
                group_id: group.clone(),
            },
        )
        .await?;
    bob.receive_commit(relay, group, update).await?;
    carol.receive_commit(relay, group, update).await?;
    let after = alice.engine.group_record(group)?.epoch;
    ensure(
        after > before
            && bob.engine.group_record(group)?.epoch == after
            && carol.engine.group_record(group)?.epoch == after,
        "peers did not reach the same new epoch",
    )
}

async fn run(mode: Mode) -> Result<()> {
    let work = tempfile::tempdir()?;
    let relay = Relay::spawn()?;
    let alice_path = work.path().join("alice.sqlite3");
    let bob_path = work.path().join("bob.sqlite3");
    let carol_path = work.path().join("carol.sqlite3");
    let alice_keys = Keys::generate();
    let bob_keys = Keys::generate();
    let carol_keys = Keys::generate();
    let alice_db_key = Zeroizing::new(random_key()?);
    let bob_db_key = Zeroizing::new(random_key()?);
    let carol_db_key = Zeroizing::new(random_key()?);
    let mut alice = Peer::open(&alice_path, &alice_db_key, alice_keys.clone(), mode)?;
    let mut bob = Peer::open(&bob_path, &bob_db_key, bob_keys.clone(), mode)?;
    let mut carol = Peer::open(&carol_path, &carol_db_key, carol_keys.clone(), mode)?;

    let (_, bob_source) = bob.publish_package(&relay).await?;
    let (_, carol_source) = carol.publish_package(&relay).await?;
    let bob_package = alice.fetch_package(&relay, bob_source, &bob_keys)?;
    let carol_package = alice.fetch_package(&relay, carol_source, &carol_keys)?;
    let authorities = if matches!(mode, Mode::NativeSmoke) {
        let (alice_package, _) = alice.publish_package(&relay).await?;
        let mut classic = Peer::open(
            &work.path().join("different-profile.sqlite3"),
            &random_key()?,
            Keys::generate(),
            Mode::Classic,
        )?;
        let (_, source) = classic.publish_package(&relay).await?;
        classic.fetch_package(&relay, source, &classic.keys)?;
        ensure(
            alice.fetch_package(&relay, source, &classic.keys).is_err(),
            "native accepted classical KeyPackage",
        )?;
        Some([
            DeviceAuthority::new(&alice_package, &alice_keys)?,
            DeviceAuthority::new(&bob_package, &bob_keys)?,
            DeviceAuthority::new(&carol_package, &carol_keys)?,
        ])
    } else {
        None
    };

    let (group, welcomes) = alice
        .create(&relay, vec![bob_package, carol_package])
        .await?;
    let mut destinations = welcomes.iter().map(|welcome| welcome.recipient.clone());
    let bob_destination = destinations
        .position(|recipient| recipient == bob.engine.self_id())
        .ok_or("missing Bob Welcome")?;
    let carol_destination = welcomes
        .iter()
        .position(|welcome| welcome.recipient == carol.engine.self_id())
        .ok_or("missing Carol Welcome")?;
    if let Some([actor, bob_authority, carol_authority]) = &authorities {
        let context = native::context(
            &group,
            alice.engine.group_record(&group)?.epoch.0,
            ControlKind::Welcome,
        );
        let bob_proof = actor.sign(context, &welcomes[bob_destination].payload.ciphertext)?;
        let carol_proof = actor.sign(context, &welcomes[carol_destination].payload.ciphertext)?;
        let welcome_ids = alice.publish_welcomes(&relay, welcomes).await?;
        let roster = [actor, bob_authority, carol_authority];
        join_native(
            &mut bob,
            &relay,
            welcome_ids[bob_destination],
            &group,
            &bob_proof,
            &roster,
        )
        .await?;
        join_native(
            &mut carol,
            &relay,
            welcome_ids[carol_destination],
            &group,
            &carol_proof,
            &roster,
        )
        .await?;
    } else {
        let welcome_ids = alice.publish_welcomes(&relay, welcomes).await?;
        bob.join(&relay, welcome_ids[bob_destination], &group)
            .await?;
        carol
            .join(&relay, welcome_ids[carol_destination], &group)
            .await?;
    }

    let from_alice = alice.send(&relay, &group, "Alice to Bob").await?;
    bob.read(&relay, &group, from_alice, "Alice to Bob").await?;
    carol
        .read(&relay, &group, from_alice, "Alice to Bob")
        .await?;
    let from_bob = bob.send(&relay, &group, "Bob to Alice").await?;
    alice.read(&relay, &group, from_bob, "Bob to Alice").await?;
    carol.read(&relay, &group, from_bob, "Bob to Alice").await?;

    if let Some([actor, _, wrong_signer]) = &authorities {
        native_evolve(
            &relay,
            &group,
            &mut alice,
            &mut [&mut bob, &mut carol],
            [actor, wrong_signer],
            NativeCommit {
                intent: SendIntent::SelfUpdate {
                    group_id: group.clone(),
                },
                action: CommitAction::Update,
                incorrect_action: None,
            },
        )
        .await?;
        let updated = alice.send(&relay, &group, "Native next epoch").await?;
        bob.read(&relay, &group, updated, "Native next epoch")
            .await?;
        carol
            .read(&relay, &group, updated, "Native next epoch")
            .await?;
        let removed = bob.engine.self_id();
        native_evolve(
            &relay,
            &group,
            &mut alice,
            &mut [&mut bob, &mut carol],
            [actor, wrong_signer],
            NativeCommit {
                intent: SendIntent::RemoveMembers {
                    group_id: group.clone(),
                    members: vec![removed],
                },
                action: CommitAction::Remove(bob_keys.public_key().to_bytes()),
                incorrect_action: None,
            },
        )
        .await?;
        ensure(
            bob.engine.group_record(&group)?.removed,
            "native Remove did not revoke the peer",
        )?;
        let after_remove = alice.send(&relay, &group, "Native after removal").await?;
        carol
            .read(&relay, &group, after_remove, "Native after removal")
            .await?;
        let _ = bob.engine.ingest(fetch(&relay, after_remove)?).await;
        ensure(
            bob.read_texts(&group)?.is_empty(),
            "native removed peer decrypted a new message",
        )?;
        let dave_key = Zeroizing::new(random_key()?);
        let mut dave = Peer::open(
            &work.path().join("dave.sqlite3"),
            &dave_key,
            Keys::generate(),
            mode,
        )?;
        invite_native(
            &relay,
            &group,
            &mut alice,
            &mut carol,
            &mut dave,
            [actor, wrong_signer],
        )
        .await?;
        println!(
            "native smoke: MDK 0x0020 Device attestation, downgrade rejection, authorized Welcome/Update/Remove/Add and WSS messages verified"
        );
        return Ok(());
    }

    drop(bob);
    let offline = alice.send(&relay, &group, "While Bob is offline").await?;
    ensure(
        Peer::open(&bob_path, &random_key()?, bob_keys.clone(), mode).is_err(),
        "SQLCipher opened with wrong key",
    )?;
    let mut bob = Peer::open(&bob_path, &bob_db_key, bob_keys.clone(), mode)?;
    bob.read(&relay, &group, offline, "While Bob is offline")
        .await?;
    let _ = bob.engine.ingest(fetch(&relay, offline)?).await?;
    ensure(
        bob.read_texts(&group)?.is_empty(),
        "replayed message delivered again",
    )?;
    carol
        .read(&relay, &group, offline, "While Bob is offline")
        .await?;

    update_epoch(&relay, &group, &mut alice, &mut bob, &mut carol).await?;
    let remove = alice
        .publish_commit(
            &relay,
            SendIntent::RemoveMembers {
                group_id: group.clone(),
                members: vec![bob.engine.self_id()],
            },
        )
        .await?;
    bob.receive_commit(&relay, &group, remove).await?;
    carol.receive_commit(&relay, &group, remove).await?;
    ensure(
        bob.engine.group_record(&group)?.removed,
        "removed peer is still locally active",
    )?;
    let after_remove = alice.send(&relay, &group, "After removing Bob").await?;
    carol
        .read(&relay, &group, after_remove, "After removing Bob")
        .await?;
    ensure(
        !matches!(
            bob.engine.ingest(fetch(&relay, after_remove)?).await,
            Ok(IngestOutcome::Processed)
        ),
        "removed peer processed a future epoch message",
    )?;
    ensure(
        bob.read_texts(&group)?.is_empty(),
        "removed peer decrypted future plaintext",
    )?;

    let (_, rejoin_source) = bob.publish_package(&relay).await?;
    let rejoin_package = alice.fetch_package(&relay, rejoin_source, &bob_keys)?;
    let rejoin = alice
        .engine
        .send(SendIntent::Invite {
            group_id: group.clone(),
            key_packages: vec![rejoin_package],
            initial_admins: vec![],
        })
        .await?;
    let SendResult::GroupEvolution {
        msg,
        welcomes,
        pending,
        ..
    } = rejoin
    else {
        return Err("expected rejoin commit and Welcome".into());
    };
    let rejoin_commit = publish(&relay, &msg)?;
    alice.engine.confirm_published(pending).await?;
    carol.receive_commit(&relay, &group, rejoin_commit).await?;
    let welcome_ids = alice.publish_welcomes(&relay, welcomes).await?;
    ensure(welcome_ids.len() == 1, "wrong number of rejoin Welcomes")?;
    bob.join(&relay, welcome_ids[0], &group).await?;
    ensure(
        !bob.engine.group_record(&group)?.removed,
        "authorized rejoin did not reactivate the group",
    )?;
    let after_rejoin = alice
        .send(&relay, &group, "After authorized return")
        .await?;
    bob.read(&relay, &group, after_rejoin, "After authorized return")
        .await?;
    println!(
        "classic: MDK 0x0001 WSS delivery, SQLCipher reopen, duplicate rejection, Update, Remove and rejoin verified"
    );
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let result = match std::env::args().nth(1).as_deref() {
        Some("classic") => run(Mode::Classic).await,
        Some("classic-adapter") => adapter_probe::run().await,
        Some("classic-sdk") => classic_sdk_probe::run(),
        Some("serve-sdk-fixture") => classic_sdk_probe::serve(),
        Some("native-smoke") => run(Mode::NativeSmoke).await,
        _ => Err("choose classic, classic-adapter, classic-sdk, serve-sdk-fixture or native-smoke explicitly".into()),
    };
    if let Err(error) = result {
        eprintln!("Marmot lifecycle verification failed: {error}");
        std::process::exit(1);
    }
}
