use std::{path::Path, sync::Arc};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use cgka_engine::{
    Ciphersuite, Engine, EngineBuilder, OsEntropy, SystemWallClock,
    account_identity_proof::{AccountIdentityProofRequest, AccountIdentityProofSigner},
    key_package_metadata,
};
use cgka_traits::{
    NOSTR_ROUTING_COMPONENT_ID, NostrRoutingV1,
    app_components::{
        AppComponentData, PRIVATE_USE_APP_COMPONENT_ID_START, default_group_components,
        encode_nostr_routing_v1,
    },
    engine::{CreateGroupRequest, KeyPackage},
    transport::TransportMessage,
    transport_adapter::TransportEndpoint,
    types::{MemberId, MessageId},
};
use nostr::{
    event::FinalizeEvent,
    prelude::{Event, Keys, PublicKey, UnsignedEvent},
};
use storage_sqlite::{SqlCipherKey, SqliteAccountStorage};
use transport_nostr_adapter::{KIND_MARMOT_KEY_PACKAGE, NostrKeyPackagePublication};
use transport_nostr_peeler::{NostrInboxSealer, NostrMlsPeeler, NostrTransportEvent};

use crate::Result;

pub(crate) fn ensure(condition: bool, failure: &'static str) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(failure.into())
    }
}

pub(crate) fn random_key() -> Result<[u8; 32]> {
    let mut key = [0; 32];
    getrandom::fill(&mut key)?;
    Ok(key)
}

struct AccountSigner(Keys);

impl AccountIdentityProofSigner for AccountSigner {
    fn sign_account_identity_proof(
        &self,
        request: &AccountIdentityProofRequest,
    ) -> std::result::Result<[u8; 64], String> {
        if self.0.public_key().to_bytes().as_slice() != request.account_identity {
            return Err("KeyPackage proof uses another account".to_owned());
        }
        let event = request
            .proof_event()?
            .finalize(&self.0)
            .map_err(|error| error.to_string())?;
        request.signature_from_signed_event(event)
    }
}

pub(crate) fn open_engine(
    db: &Path,
    storage_key: &[u8; 32],
    keys: &Keys,
    suite: Ciphersuite,
) -> Result<(
    Engine<SqliteAccountStorage>,
    SqliteAccountStorage,
    NostrInboxSealer,
)> {
    let storage = SqliteAccountStorage::open_encrypted(db, &SqlCipherKey::raw(*storage_key))?;
    let (engine, inbox) = attach_engine(&storage, keys, suite)?;
    Ok((engine, storage, inbox))
}

pub(crate) fn attach_engine(
    storage: &SqliteAccountStorage,
    keys: &Keys,
    suite: Ciphersuite,
) -> Result<(Engine<SqliteAccountStorage>, NostrInboxSealer)> {
    let mut engine = EngineBuilder::new(storage.clone())
        .identity(keys.public_key().to_bytes().to_vec())
        .account_identity_proof_signer(Arc::new(AccountSigner(keys.clone())))
        .peeler(Box::new(NostrMlsPeeler::new(
            Arc::new(OsEntropy),
            Arc::new(SystemWallClock),
        )))
        .supported_app_components(
            default_group_components()
                .into_iter()
                .chain([NOSTR_ROUTING_COMPONENT_ID]),
        )
        .ciphersuite(suite)
        .supported_ciphersuites([suite])
        .build()?;
    engine.hydrate_all_stored_groups()?;
    let inbox = NostrInboxSealer::new(Arc::new(keys.clone()), Arc::new(SystemWallClock));
    Ok((engine, inbox))
}

pub(crate) fn encode_package(
    keys: &Keys,
    owner: MemberId,
    package: KeyPackage,
    endpoint: &str,
) -> Result<Event> {
    let metadata = key_package_metadata(&package)?;
    let hex_ids = |ids: &[u16]| ids.iter().map(|value| format!("0x{value:04x}")).collect();
    let publication = NostrKeyPackagePublication {
        client_name: None,
        account_id: owner,
        key_package: package,
        key_package_slot_id: metadata.key_package_ref_hex.clone(),
        key_package_ref: metadata.key_package_ref_hex,
        mls_ciphersuite: format!("0x{:04x}", metadata.ciphersuite),
        mls_extensions: hex_ids(&metadata.mls_extensions),
        mls_proposals: hex_ids(&metadata.mls_proposals),
        app_components: hex_ids(
            &metadata
                .app_components
                .into_iter()
                .filter(|value| *value >= PRIVATE_USE_APP_COMPONENT_ID_START)
                .collect::<Vec<_>>(),
        ),
        publish_endpoints: vec![TransportEndpoint(endpoint.to_owned())],
    };
    let event: UnsignedEvent =
        serde_json::from_value(serde_json::to_value(publication.to_event()?)?)?;
    Ok(event.finalize(keys)?)
}

pub(crate) fn decode_package(
    engine: &Engine<SqliteAccountStorage>,
    event: &Event,
    expected: PublicKey,
    suite_codepoint: u16,
) -> Result<KeyPackage> {
    event.verify()?;
    ensure(
        u64::from(event.kind.as_u16()) == KIND_MARMOT_KEY_PACKAGE,
        "wrong KeyPackage kind",
    )?;
    ensure(event.pubkey == expected, "wrong KeyPackage publisher")?;
    let candidate = KeyPackage::with_source_event_id(
        STANDARD.decode(&event.content)?,
        MessageId::new(event.id.as_bytes().to_vec()),
    )
    .with_protocol_profile(engine.new_protocol_profile());
    let metadata = key_package_metadata(&candidate)?;
    ensure(
        metadata.ciphersuite == suite_codepoint,
        "KeyPackage cipher suite mismatch",
    )?;
    ensure(
        metadata.credential_identity_hex == expected.to_hex(),
        "KeyPackage MLS credential differs from its Nostr publisher",
    )?;
    Ok(candidate)
}

pub(crate) fn group_request(
    title: String,
    members: Vec<KeyPackage>,
    endpoint: &str,
) -> Result<CreateGroupRequest> {
    let routing = NostrRoutingV1::new(random_key()?, vec![endpoint.to_owned()])?;
    Ok(CreateGroupRequest {
        name: title,
        description: String::new(),
        members,
        required_features: vec![],
        app_components: vec![AppComponentData {
            component_id: NOSTR_ROUTING_COMPONENT_ID,
            data: encode_nostr_routing_v1(&routing)?,
        }],
        initial_admins: vec![],
    })
}

pub(crate) fn encode_message(message: &TransportMessage) -> Result<Event> {
    Ok(NostrTransportEvent::from_transport_message(message)?.to_verified_nostr_event()?)
}

pub(crate) fn decode_message(event: &Event) -> Result<TransportMessage> {
    event.verify()?;
    Ok(NostrTransportEvent::from_nostr_event(event)?.to_transport_message()?)
}
