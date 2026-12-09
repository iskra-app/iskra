use std::{io::Cursor, path::Path, sync::atomic::AtomicBool};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use iskra_x_core::{
    accounts::{digest, registry::Ledger},
    messages::{ActorId, ConversationId, MessageAction, MessageOperation},
    native_mls::group::TrustedLeaf,
    vault::{Head, SnapshotValue, VaultError},
};
use iskra_x_sdk::{
    SdkError, Store, SystemClock,
    accounts::Opening,
    group_workspace::{begin_selected_group, ingest_selected_group_event},
    native_delivery::seal_group_application,
    vault_store::{VaultFile, VaultStore, VaultStoreError},
};
use nostr::prelude::Event;
use serde_json::json;

use super::attachments::GroupFixture;

#[path = "vault_abi.rs"]
mod abi;

const PASSWORD: &str = "workspace fixture verified account password";
const EDIT: &str = "Authenticated edited text present in the portable Vault";
const EDIT_TIED_A: &str = "Authenticated tie candidate A";
const EDIT_TIED_B: &str = "Authenticated tie candidate B";

fn create(nonce: u8, clock: u64, text: &str) -> MessageOperation {
    operation(
        nonce,
        clock,
        MessageAction::Text {
            text: text.to_owned(),
            reply_to: None,
        },
    )
}

fn operation(nonce: u8, clock: u64, action: MessageAction) -> MessageOperation {
    MessageOperation::new([nonce; 32], clock, action).unwrap()
}

fn stage(
    sender: &mut Store<SystemClock>,
    proof: TrustedLeaf<'_>,
    room: ConversationId,
    operation: &MessageOperation,
) -> Event {
    let mut groups = sender.native_groups();
    let (mailbox, secret) = groups.application_route(room, proof).unwrap();
    let pending = groups
        .stage_application(room, proof, operation, |envelope| {
            seal_group_application(&mailbox, &secret, envelope, super::AT.unix)
        })
        .unwrap();
    serde_json::from_slice(pending.bytes()).unwrap()
}

fn portable(journal: &VaultStore) -> (Head, VaultFile<Cursor<Vec<u8>>>) {
    let mut bytes = Vec::new();
    let checkpoint = journal.export_file(&mut bytes).unwrap();
    let file = VaultFile::open(Cursor::new(bytes)).unwrap();
    (checkpoint, file)
}

fn settings_room(fixture: &GroupFixture<'_>, guest_path: &Path) -> ConversationId {
    let mut store = Store::open(guest_path, &[4; 32], SystemClock).unwrap();
    let settings = begin_selected_group(fixture.guest.0, &mut store, "Preferences").unwrap();
    drop(store);
    let path = std::ffi::CString::new(guest_path.to_str().unwrap()).unwrap();
    let group = unsafe {
        super::iskra_x_group_workspace_open(fixture.guest.0, path.as_ptr(), [4; 32].as_ptr())
    };
    assert_ne!(group, 0);
    unsafe extern "C" {
        fn iskra_x_group_workspace_request(
            id: u64,
            bytes: *const u8,
            length: usize,
        ) -> *mut std::ffi::c_char;
        fn iskra_x_group_workspace_free(reply: *mut std::ffi::c_char);
    }
    let bytes = serde_json::to_vec(
        &json!({"command":"enable_settings_sync","room":hex::encode(settings.0)}),
    )
    .unwrap();
    let output = unsafe { iskra_x_group_workspace_request(group, bytes.as_ptr(), bytes.len()) };
    assert!(!output.is_null());
    let json: serde_json::Value =
        serde_json::from_slice(unsafe { std::ffi::CStr::from_ptr(output) }.to_bytes()).unwrap();
    unsafe {
        iskra_x_group_workspace_free(output);
        super::iskra_x_group_workspace_close(group);
    }
    assert!(json["error"].is_null(), "{json}");
    settings
}

pub(super) fn verified_native_history_opens_with_its_recovery_kit(
    fixture: GroupFixture<'_>,
    kit: &serde_json::Value,
) {
    let settings = settings_room(&fixture, fixture.guest_path);
    let GroupFixture {
        root,
        owner,
        guest,
        owner_path,
        guest_path,
        room,
        owner_leaf,
        sender,
        monotonic,
    } = fixture;
    let mut sending = Store::open(owner_path, &[3; 32], SystemClock).unwrap();
    let mut receiving = Store::open(guest_path, &[4; 32], SystemClock).unwrap();
    let mut vault =
        VaultStore::open_selected(guest.0, &root.join("guest-native-vault"), &[71; 32]).unwrap();
    let cancelled = AtomicBool::new(false);
    let opening = Opening::new(
        &STANDARD.decode(kit["file"].as_str().unwrap()).unwrap(),
        PASSWORD.as_bytes(),
        kit["recovery_key"].as_str().unwrap(),
        None,
        super::AT.unix,
    )
    .unwrap();
    assert!(opening.request().is_none());

    assert!(matches!(
        vault.capture_selected_room(owner.0, &mut receiving, room, None, &cancelled),
        Err(VaultStoreError::Local(SdkError::Policy)),
    ));
    assert!(matches!(
        vault.capture_selected_room(guest.0, &mut sending, room, None, &cancelled),
        Err(VaultStoreError::Local(SdkError::Policy)),
    ));
    assert!(matches!(
        vault.capture_selected_room(guest.0, &mut receiving, settings, None, &cancelled),
        Err(VaultStoreError::Local(SdkError::Policy)),
    ));

    let notify = |store: &mut Store<SystemClock>, event: &Event| {
        assert!(
            ingest_selected_group_event(guest.0, store, room, sender, event, monotonic).unwrap()
        );
    };
    let actor = ActorId(owner_leaf.leaf.account());
    let original = create(200, 200, "Original text replaced by an authenticated edit");
    let target = original.message_ref(room, actor).unwrap();
    notify(
        &mut receiving,
        &stage(&mut sending, owner_leaf, room, &original),
    );

    let stale = create(201, 201, "Creation that the recipient never observed");
    let unseen = stale.message_ref(room, actor).unwrap();
    let reader_ledger: Ledger =
        serde_json::from_value(guest.request(json!({"command":"export_ledger"}))["ledger"].clone())
            .unwrap();
    let mut scoped = b"Iskra X Vault native text v1\0".to_vec();
    scoped.extend_from_slice(&reader_ledger.state().unwrap().checkpoint.account);
    scoped.extend_from_slice(&room.0);
    scoped.extend_from_slice(&unseen.author.0);
    scoped.extend_from_slice(&unseen.event.0);
    let unseen_id = digest(&scoped);
    stage(&mut sending, owner_leaf, room, &stale);
    let erase = operation(202, 202, MessageAction::Delete { target: unseen });
    notify(
        &mut receiving,
        &stage(&mut sending, owner_leaf, room, &erase),
    );
    assert!(
        !receiving
            .native_groups()
            .projection(room)
            .unwrap()
            .messages()
            .iter()
            .any(|message| message.reference == unseen)
    );

    let mut tied = [EDIT_TIED_A, EDIT_TIED_B].map(|text| {
        operation(
            if text == EDIT_TIED_A { 203 } else { 204 },
            203,
            MessageAction::Edit {
                target,
                text: text.to_owned(),
            },
        )
    });
    tied.sort_by_key(|event| event.identity(room, actor).unwrap());
    notify(
        &mut receiving,
        &stage(&mut sending, owner_leaf, room, &tied[0]),
    );
    let captured = vault
        .capture_selected_room(guest.0, &mut receiving, room, None, &cancelled)
        .unwrap();
    assert!(captured.complete);
    let initial = captured.head.unwrap();
    let (_, file) = portable(&vault);
    let archived = opening.restore_vault_file(&file, initial, &[]).unwrap();
    assert!(archived.records().any(|row| matches!(&row.value, SnapshotValue::Text(text) if text == EDIT_TIED_A || text == EDIT_TIED_B)));
    assert!(archived.records().any(|row| row.id == unseen_id
        && row.value == SnapshotValue::Deleted
        && row.revision == 0));

    notify(
        &mut receiving,
        &stage(&mut sending, owner_leaf, room, &tied[1]),
    );
    drop(vault);
    let mut vault =
        VaultStore::open_selected(guest.0, &root.join("guest-native-vault"), &[71; 32]).unwrap();
    assert!(matches!(
        vault.capture_selected_room(guest.0, &mut receiving, room, Some(initial), &cancelled),
        Err(VaultStoreError::Archive(VaultError::Conflict)),
    ));
    assert_eq!(vault.head().unwrap(), Some(initial));
    let later = operation(
        205,
        204,
        MessageAction::Edit {
            target,
            text: EDIT.to_owned(),
        },
    );
    notify(
        &mut receiving,
        &stage(&mut sending, owner_leaf, room, &later),
    );

    for index in 0..18u8 {
        let text = format!("Authenticated extra text {index}");
        let next = create(210 + index, 210 + u64::from(index), &text);
        notify(
            &mut receiving,
            &stage(&mut sending, owner_leaf, room, &next),
        );
    }
    let partial = vault
        .capture_selected_room(guest.0, &mut receiving, room, Some(initial), &cancelled)
        .unwrap();
    assert!(!partial.complete);
    let stale_head = partial.head.unwrap();
    let mut output = Vec::new();
    assert!(matches!(
        vault.export_file(&mut output),
        Err(VaultStoreError::Archive(VaultError::Checkpoint))
    ));
    assert!(output.is_empty());

    drop(vault);
    let mut vault =
        VaultStore::open_selected(guest.0, &root.join("guest-native-vault"), &[71; 32]).unwrap();
    assert!(vault.export_file(&mut output).is_err());
    assert!(vault.head().is_err());
    let stale_cursor = vault.pending_history_capture().unwrap().unwrap();
    assert_eq!(stale_cursor.room, room);
    assert_eq!(stale_cursor.head, Some(stale_head));
    assert!(matches!(
        vault.discard_pending_history(owner.0, stale_cursor),
        Err(VaultStoreError::Local(SdkError::Policy)),
    ));
    assert_eq!(
        vault
            .discard_pending_history(guest.0, stale_cursor)
            .unwrap(),
        Some(initial),
    );
    assert_eq!(vault.head().unwrap(), Some(initial));
    assert!(
        vault
            .discard_pending_history(guest.0, stale_cursor)
            .is_err()
    );
    let again = vault
        .capture_selected_room(guest.0, &mut receiving, room, Some(initial), &cancelled)
        .unwrap();
    assert!(!again.complete);
    let pending = vault.pending_history_capture().unwrap().unwrap();
    assert_eq!(pending.head, again.head);
    assert!(
        vault
            .discard_pending_history(guest.0, stale_cursor)
            .is_err()
    );
    let interruption = create(240, 240, "Text admitted while backup was still incomplete");
    notify(
        &mut receiving,
        &stage(&mut sending, owner_leaf, room, &interruption),
    );
    let restarted = vault
        .capture_selected_room(guest.0, &mut receiving, room, pending.head, &cancelled)
        .unwrap();
    assert!(!restarted.complete);
    assert_ne!(restarted.head, Some(stale_head));
    let completed = vault
        .capture_selected_room(guest.0, &mut receiving, room, restarted.head, &cancelled)
        .unwrap();
    assert!(completed.complete);
    assert!(vault.pending_history_capture().unwrap().is_none());

    let (checkpoint, file) = portable(&vault);
    assert_eq!(completed.head, Some(checkpoint));
    let restored = opening.restore_vault_file(&file, checkpoint, &[]).unwrap();
    let all: Vec<_> = restored.records().collect();
    let texts: Vec<_> = all
        .iter()
        .filter_map(|record| match &record.value {
            SnapshotValue::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(texts.len(), 20);
    assert!(texts.contains(&EDIT));
    assert!(texts.contains(&"Text admitted while backup was still incomplete"));
    assert!(!texts.iter().any(|text| text.contains("Creation that")
        || text.contains("Original text")
        || text.contains("tie candidate")));
    assert!(restored.missing.is_empty());
    use iskra_x_core::vault::Mirror;
    assert!(file.get(&stale_head.hash, 8 * 1024 * 1024).is_none());
    assert!(
        file.get(&again.head.unwrap().hash, 8 * 1024 * 1024)
            .is_none()
    );
    drop(receiving);
    abi::capture_and_export(root, guest_path, owner, guest, room, &opening);
}
