//! Offline MLS and SQLCipher coverage for the experimental, explicitly addressed offer.

use std::{
    ffi::{CStr, CString},
    io::Cursor,
    sync::atomic::AtomicBool,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use iskra_x_core::{
    accounts::{digest, recovery::ArchiveSegment},
    messages::{ConversationId, MessageAction, MessageOperation},
    native_mls::group::{GroupAction, Invitation, NativeGroup, TrustedLeaf},
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    SdkError, Store, SystemClock,
    account_api::{iskra_x_account_close, iskra_x_account_open, with_selected_native},
    accounts::Opening,
    attachment_api::{
        iskra_x_attachment_close, iskra_x_attachment_free, iskra_x_attachment_open_for_group,
        iskra_x_attachment_request,
    },
    group_workspace::{begin_selected_group, selected_group_leaf},
    group_workspace_api::{
        ACCOUNT_FIXTURES, fixture_account_request, iskra_x_group_workspace_close,
        iskra_x_group_workspace_open,
    },
    vault_store::{VaultFile, VaultStore},
};

use super::*;

const PASSWORD: &str = "synthetic one-view Vault capture password";
const TEXT: &str = "ordinary authenticated text survives one-view fixture";
const GROUP_KEY: Digest = [82; 32];
const VAULT_KEY: Digest = [83; 32];
const CACHE_KEY: Digest = [87; 32];

struct SelectedAccount(u64);

impl Drop for SelectedAccount {
    fn drop(&mut self) {
        iskra_x_account_close(self.0);
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FixtureOffer {
    version: u8,
    offer: Digest,
    capsule: Vec<u8>,
}

fn assert_no_media(data: &[u8], markers: &[&[u8]]) {
    assert!(
        markers
            .iter()
            .all(|marker| !data.windows(marker.len()).any(|part| part == *marker))
    );
}

fn assert_chat_is_clean(store: &mut Store<SystemClock>, room: ConversationId, markers: &[&[u8]]) {
    let groups = store.native_groups();
    let projection = groups.projection(room).unwrap();
    assert_eq!(projection.messages().len(), 1);
    assert_no_media(&projection.snapshot().unwrap(), markers);
    let counts = groups
        .db
        .query_row(
            "SELECT (SELECT count(*) FROM native_group_attachments WHERE room=?1),
                (SELECT count(*) FROM native_group_app_seen WHERE room=?1)",
            [&room.0[..]],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )
        .unwrap();
    assert_eq!(counts, (0, 1));
}

fn assert_normal_restore_refused(
    selected: &SelectedAccount,
    workspace_path: &Path,
    cache: &Path,
    room: ConversationId,
) {
    let workspace_path = CString::new(workspace_path.to_str().unwrap()).unwrap();
    let cache = CString::new(cache.to_str().unwrap()).unwrap();
    let group = unsafe {
        iskra_x_group_workspace_open(selected.0, workspace_path.as_ptr(), GROUP_KEY.as_ptr())
    };
    assert_ne!(group, 0);
    let attachment = unsafe {
        iskra_x_attachment_open_for_group(selected.0, group, cache.as_ptr(), CACHE_KEY.as_ptr())
    };
    assert_ne!(attachment, 0);
    let request = serde_json::to_vec(&json!({
        "command":"restore_mls", "group_handle":group, "room":hex::encode(room.0),
        "event_id":hex::encode(OFFER_ID), "routes":[],
    }))
    .unwrap();
    let reply = unsafe { iskra_x_attachment_request(attachment, request.as_ptr(), request.len()) };
    assert!(!reply.is_null());
    let reply_value: serde_json::Value =
        serde_json::from_slice(unsafe { CStr::from_ptr(reply) }.to_bytes()).unwrap();
    unsafe { iskra_x_attachment_free(reply) };
    iskra_x_attachment_close(attachment);
    iskra_x_group_workspace_close(group);
    assert_eq!(reply_value["error"], json!(SdkError::InvalidRequest));
}

#[test]
fn addressed_mls_offer_stays_out_of_the_durable_chat_and_incremental_vault() {
    let _fixture = ACCOUNT_FIXTURES.lock().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let account_path =
        CString::new(folder.path().join("selected-account").to_str().unwrap()).unwrap();
    let selected =
        SelectedAccount(unsafe { iskra_x_account_open(account_path.as_ptr(), [81; 32].as_ptr()) });
    assert_ne!(selected.0, 0);
    let kit = fixture_account_request(
        selected.0,
        json!({
            "command":"register", "name":"Synthetic receiver", "device":"Synthetic tablet", "password":PASSWORD,
        }),
    );
    assert!(kit["error"].is_null());
    let kit = &kit["data"];
    let confirm = fixture_account_request(
        selected.0,
        json!({
            "command":"confirm_export", "file":kit["file"], "password":PASSWORD, "recovery_key":kit["recovery_key"],
        }),
    );
    assert!(confirm["error"].is_null());
    let opening = Opening::new(
        &STANDARD.decode(kit["file"].as_str().unwrap()).unwrap(),
        PASSWORD.as_bytes(),
        kit["recovery_key"].as_str().unwrap(),
        None,
        100,
    )
    .unwrap();
    assert!(opening.request().is_none());

    let workspace_path = folder.path().join("workspace.sqlite3");
    let vault_path = folder.path().join("vault.sqlite3");
    let mut store = Store::open(&workspace_path, &GROUP_KEY, SystemClock).unwrap();
    let mut vault = VaultStore::open_selected(selected.0, &vault_path, &VAULT_KEY).unwrap();
    let room = begin_selected_group(selected.0, &mut store, "Synthetic one-view group").unwrap();
    let owner_leaf = selected_group_leaf(selected.0, &mut store, room).unwrap();

    let sender_root = HybridSecret::generate().unwrap();
    let sender_device = HybridSecret::generate().unwrap();
    let sender_ledger = Ledger::new(
        &sender_root,
        [84; 32],
        Device {
            label: "Synthetic sending device".into(),
            key: sender_device.public_key().clone(),
            role: DeviceRole::Manager,
        },
    )
    .unwrap();
    let sender_prepared = PreparedLeaf::generate(&sender_device).unwrap();
    let sender_package = sender_prepared.key_package().unwrap();
    let sender_checkpoint = sender_ledger.state().unwrap().checkpoint;
    let sender_proof = LeafAttestation::issue(
        sender_checkpoint,
        &sender_device,
        BasicIdentity::Device,
        &sender_package,
        &sender_ledger,
    )
    .unwrap()
    .verify(sender_checkpoint, &sender_package, &sender_ledger)
    .unwrap();
    let sender = TrustedLeaf {
        leaf: &sender_proof,
        checkpoint: sender_checkpoint,
        ledger: &sender_ledger,
    };
    let add = GroupAction::Add {
        leaf: sender,
        package: &sender_package,
    };
    let delivery = DeliverySecret::generate().unwrap();
    let (mut sending_group, owner_ledger, owner_proof, advertisement) =
        with_selected_native(selected.0, |identity| {
            let checkpoint = identity.ledger.state().unwrap().checkpoint;
            let owner_proof = owner_leaf
                .attestation
                .verify(checkpoint, &owner_leaf.package, identity.ledger)
                .unwrap();
            let owner = TrustedLeaf {
                leaf: &owner_proof,
                checkpoint,
                ledger: identity.ledger,
            };
            let mut groups = store.native_groups();
            let pending = groups.stage(room, owner, identity.device, add).unwrap();
            groups
                .confirm_local(room, pending.id(), owner, add)
                .unwrap();
            let welcome = pending.welcome_envelope().unwrap();
            let group = NativeGroup::join(
                sender_prepared,
                sender,
                Invitation {
                    welcome: &welcome,
                    roster: &[owner, sender],
                },
            )
            .unwrap();
            let advertisement = delivery
                .advertise(
                    owner.leaf,
                    &owner_leaf.package,
                    identity.device,
                    [85; 32],
                    100,
                    120,
                )
                .unwrap();
            (group, identity.ledger.clone(), owner_proof, advertisement)
        })
        .unwrap();
    let recipient = advertisement
        .verify(&owner_proof, &owner_leaf.package, &owner_ledger, 104)
        .unwrap();
    let binding = Binding {
        root: owner_proof.account(),
        device: owner_proof.device(),
    };

    let control = MessageOperation::new(
        [86; 32],
        1,
        MessageAction::Text {
            text: TEXT.into(),
            reply_to: None,
        },
    )
    .unwrap();
    let control = sending_group
        .seal_application(sender, &control.encode().unwrap())
        .unwrap();
    assert!(
        store
            .native_groups()
            .ingest_application(sender, &control)
            .unwrap()
    );
    let cancel = AtomicBool::new(false);
    let baseline = vault
        .capture_selected_room(selected.0, &mut store, room, None, &cancel)
        .unwrap();
    assert!(baseline.complete);
    assert_eq!(baseline.stored_records, 1);
    let head = baseline.head.unwrap();

    let mut chunks = MemoryChunks::default();
    let manifest =
        Manifest::prepare(MEDIA, room.0, MEDIA.len() as u64, &mut chunks, &|| false).unwrap();
    let address = *manifest.addresses().next().unwrap();
    let descriptor = Zeroizing::new(serde_json::to_vec(&manifest).unwrap());
    #[derive(Deserialize)]
    struct ManifestKey {
        key: Digest,
    }
    let key = Zeroizing::new(
        serde_json::from_slice::<ManifestKey>(&descriptor)
            .unwrap()
            .key,
    );
    let encoded_key = Zeroizing::new(serde_json::to_vec(&*key).unwrap());
    let encoded_address = serde_json::to_vec(&address).unwrap();
    let capsule = recipient
        .seal(Purpose::Application, &descriptor, 105)
        .unwrap();
    let payload = serde_json::to_vec(&FixtureOffer {
        version: 1,
        offer: OFFER_ID,
        capsule: capsule.clone(),
    })
    .unwrap();
    let envelope = sending_group.seal_application(sender, &payload).unwrap();
    let one_view_bytes = &chunks.0[&address];
    let markers: &[&[u8]] = &[
        MEDIA,
        &*key,
        &encoded_key,
        &descriptor,
        &address,
        &encoded_address,
        &capsule,
        &payload,
        one_view_bytes,
    ];

    assert!(matches!(
        store.native_groups().ingest_application(sender, &envelope),
        Err(SdkError::InvalidRequest)
    ));
    assert_chat_is_clean(&mut store, room, markers);
    let uncaptured = vault
        .capture_selected_room(selected.0, &mut store, room, Some(head), &cancel)
        .unwrap();
    assert!(uncaptured.complete);
    assert_eq!(uncaptured.head, Some(head));
    assert_eq!(uncaptured.stored_records, 0);

    // Only the isolated consumer checks this content type. The production
    // ingress refused it and left a usable MLS ratchet on disk.
    let mut receiving_group = store.native_groups().load_active(room).unwrap();
    assert_eq!(receiving_group.local().device, binding.device);
    let opened = receiving_group.open_application(sender, &envelope).unwrap();
    let (_, bytes) = opened.projection_input();
    let offer: FixtureOffer = serde_json::from_slice(bytes).unwrap();
    assert_eq!((offer.version, offer.offer), (1, OFFER_ID));
    let consume_path = folder.path().join("isolated-offer.sqlite3");
    issue(&consume_path, binding);
    assert_refused(
        &consume_path,
        Binding {
            root: binding.root,
            device: sender.leaf.device(),
        },
    );
    let released = consume(
        &mut journal(&consume_path),
        binding,
        |_| false,
        || {
            let (purpose, body) = delivery.open(&recipient, &offer.capsule, 106).unwrap();
            assert_eq!(purpose, Purpose::Application);
            let manifest: Manifest = serde_json::from_slice(&body).unwrap();
            manifest
                .read_chunk(Profile::Native, room.0, 0, &chunks)
                .unwrap()
        },
    )
    .unwrap();
    assert_eq!(&released[..], MEDIA);
    assert_refused(&consume_path, binding);
    drop(released);
    drop(receiving_group);
    drop(store);
    drop(vault);

    let mut store = Store::open(&workspace_path, &GROUP_KEY, SystemClock).unwrap();
    let vault = VaultStore::open_selected(selected.0, &vault_path, &VAULT_KEY).unwrap();
    assert_chat_is_clean(&mut store, room, markers);
    assert_eq!(vault.head().unwrap(), Some(head));
    drop(store);
    let cache_dir = folder.path().join("normal-attachment-session");
    assert_normal_restore_refused(&selected, &workspace_path, &cache_dir, room);
    let cache = AttachmentStore::open(&cache_dir.join("ciphertext")).unwrap();
    assert!(cache.get(&address, one_view_bytes.len()).unwrap().is_none());
    assert_eq!(cache_dir.join("ciphertext").read_dir().unwrap().count(), 0);
    for path in ["jobs.sqlite3", "mls-jobs.sqlite3"] {
        let db = Connection::open(cache_dir.join(path)).unwrap();
        apply_key(&db, &CACHE_KEY).unwrap();
        let jobs = db
            .query_row("SELECT count(*) FROM attachment_jobs", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap();
        assert_eq!(jobs, 0);
    }
    assert_eq!(
        cache_dir
            .join("verified-exports")
            .read_dir()
            .unwrap()
            .count(),
        0
    );

    let mut bytes = Vec::new();
    assert_eq!(vault.export_file(&mut bytes).unwrap(), head);
    assert_no_media(&bytes, markers);
    let file = VaultFile::open_with_max_entries(Cursor::new(bytes), 2).unwrap();
    let archive = opening.restore_vault_file(&file, head, &[]).unwrap();
    assert!(archive.missing.is_empty());
    let records: Vec<_> = archive.records().collect();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].value, SnapshotValue::Text(TEXT.into()));
    drop(vault);

    let db = Connection::open(&vault_path).unwrap();
    apply_key(&db, &VAULT_KEY).unwrap();
    let mut query = db
        .prepare("SELECT hash,bytes FROM vault_objects ORDER BY hash")
        .unwrap();
    let mut objects = query.query([]).unwrap();
    let mut count = 0;
    while let Some(row) = objects.next().unwrap() {
        let hash: Digest = row.get(0).unwrap();
        let bytes: Vec<u8> = row.get(1).unwrap();
        assert_eq!(digest(&bytes), hash);
        assert_ne!(hash, address);
        let segment: ArchiveSegment = serde_json::from_slice(&bytes).unwrap();
        assert_no_media(&opening.read_archive(&segment).unwrap(), markers);
        count += 1;
    }
    assert_eq!(count, 2);
    assert_refused(&consume_path, binding);
}
