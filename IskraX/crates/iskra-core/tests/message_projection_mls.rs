use iskra_x_core::{
    Profile,
    messages::{
        ActorId, Applied, ConversationId, MessageAction, MessageOperation, OutgoingStatus,
        Projection, ReceiptPolicy, RelayEventId, VerifiedSender,
    },
};
use openmls::prelude::*;
use openmls_basic_credential::SignatureKeyPair;
use openmls_rust_crypto::OpenMlsRustCrypto;
use tls_codec::Deserialize as _;

const ALICE: ActorId = ActorId([1; 32]);
const BOB: ActorId = ActorId([2; 32]);

struct Member {
    actor: ActorId,
    provider: OpenMlsRustCrypto,
    signer: SignatureKeyPair,
    group: MlsGroup,
}

fn credential(actor: ActorId, signer: &SignatureKeyPair) -> CredentialWithKey {
    CredentialWithKey {
        credential: BasicCredential::new(actor.0.to_vec()).into(),
        signature_key: signer.to_public_vec().into(),
    }
}

fn joined_members() -> (Member, Member) {
    let suite = Profile::Native.suite();
    let alice_provider = OpenMlsRustCrypto::default();
    let bob_provider = OpenMlsRustCrypto::default();
    let alice_signer = SignatureKeyPair::new(suite.signature_algorithm()).unwrap();
    let bob_signer = SignatureKeyPair::new(suite.signature_algorithm()).unwrap();
    let config = MlsGroupCreateConfig::builder()
        .ciphersuite(suite)
        .use_ratchet_tree_extension(true)
        .build();
    let mut alice_group = MlsGroup::new(
        &alice_provider,
        &alice_signer,
        &config,
        credential(ALICE, &alice_signer),
    )
    .unwrap();
    // This fixture's roster maps only the two independently generated and
    // explicitly invited credentials. Real contacts resolve these via the
    // verified Root/Device binding from the account layer.
    let package = KeyPackage::builder()
        .build(
            suite,
            &bob_provider,
            &bob_signer,
            credential(BOB, &bob_signer),
        )
        .unwrap();
    let (_, welcome, _) = alice_group
        .add_members(
            &alice_provider,
            &alice_signer,
            &[package.key_package().clone()],
        )
        .unwrap();
    alice_group.merge_pending_commit(&alice_provider).unwrap();
    let wire = welcome.to_bytes().unwrap();
    let MlsMessageBodyIn::Welcome(welcome) = MlsMessageIn::tls_deserialize_exact(&wire)
        .unwrap()
        .extract()
    else {
        panic!("expected Welcome")
    };
    let bob_group = StagedWelcome::new_from_welcome(
        &bob_provider,
        &MlsGroupJoinConfig::default(),
        welcome,
        None,
    )
    .unwrap()
    .into_group(&bob_provider)
    .unwrap();
    (
        Member {
            actor: ALICE,
            provider: alice_provider,
            signer: alice_signer,
            group: alice_group,
        },
        Member {
            actor: BOB,
            provider: bob_provider,
            signer: bob_signer,
            group: bob_group,
        },
    )
}

impl Member {
    fn conversation(&self) -> ConversationId {
        ConversationId::from_mls_group(Profile::Native, self.group.group_id().as_slice())
    }

    fn encrypt(&mut self, operation: &MessageOperation) -> Vec<u8> {
        self.group
            .create_message(&self.provider, &self.signer, &operation.encode().unwrap())
            .unwrap()
            .to_bytes()
            .unwrap()
    }

    fn apply_from_mls(&mut self, projection: &mut Projection, wire: &[u8]) -> Applied {
        let protocol = MlsMessageIn::tls_deserialize_exact(wire)
            .unwrap()
            .try_into_protocol_message()
            .unwrap();
        let verified = self
            .group
            .process_message(&self.provider, protocol)
            .unwrap();
        let Sender::Member(_) = verified.sender() else {
            panic!("expected a verified member")
        };
        let author = [ALICE, BOB]
            .into_iter()
            .find(|actor| actor.0 == verified.credential().serialized_content())
            .unwrap();
        assert_ne!(author, self.actor);
        let conversation =
            ConversationId::from_mls_group(Profile::Native, verified.group_id().as_slice());
        let ProcessedMessageContent::ApplicationMessage(payload) = verified.into_content() else {
            panic!("expected an authenticated application payload");
        };
        projection
            .ingest(
                VerifiedSender::from_mls_member(conversation, author),
                &payload.into_bytes(),
            )
            .unwrap()
    }
}

#[test]
fn native_mls_sender_drives_projection_while_relay_ack_remains_independent() {
    let (mut alice, mut bob) = joined_members();
    let room = alice.conversation();
    let mut alice_view = Projection::new(room, ALICE, ReceiptPolicy::Direct { peer: BOB });
    let mut bob_view = Projection::new(room, BOB, ReceiptPolicy::Direct { peer: ALICE });
    let sent = MessageOperation::new(
        [1; 32],
        1,
        MessageAction::Text {
            text: "Synthetic encrypted application message".into(),
            reply_to: None,
        },
    )
    .unwrap();
    let relay = RelayEventId([8; 32]);
    let target = alice_view.queue_outgoing(sent.clone(), relay).unwrap();
    assert_eq!(
        alice_view.messages()[0].outgoing_status,
        Some(OutgoingStatus::Queued)
    );
    let encrypted = alice.encrypt(&sent);
    bob.apply_from_mls(&mut bob_view, &encrypted);
    assert_eq!(bob_view.messages()[0].reference.author, ALICE);
    assert_eq!(bob_view.messages()[0].reference, target);
    assert!(alice_view.acknowledge(target, relay));
    assert_eq!(
        alice_view.messages()[0].outgoing_status,
        Some(OutgoingStatus::Sent)
    );

    let receipt = MessageOperation::new([2; 32], 2, MessageAction::Read { target }).unwrap();
    let receipt = bob.encrypt(&receipt);
    alice.apply_from_mls(&mut alice_view, &receipt);
    assert_eq!(
        alice_view.messages()[0].outgoing_status,
        Some(OutgoingStatus::Read)
    );

    let later = MessageOperation::new(
        [3; 32],
        3,
        MessageAction::Text {
            text: "Content destined for deletion".into(),
            reply_to: Some(target),
        },
    )
    .unwrap();
    let removed = later.message_ref(room, BOB).unwrap();
    let create = bob.encrypt(&later);
    let deletion =
        MessageOperation::new([4; 32], 4, MessageAction::Delete { target: removed }).unwrap();
    let deletion = bob.encrypt(&deletion);
    alice.apply_from_mls(&mut alice_view, &deletion);
    let state = alice_view.snapshot().unwrap();
    let mut alice_view = Projection::restore(room, ALICE, &state).unwrap();
    alice.apply_from_mls(&mut alice_view, &create);
    let rows = alice_view.messages();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].reference, removed);
    assert!(rows[1].deleted && rows[1].text.is_none());
}
