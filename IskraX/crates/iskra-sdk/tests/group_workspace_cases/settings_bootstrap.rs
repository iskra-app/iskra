use iskra_x_core::{
    accounts::Digest,
    messages::{ConversationId, EventId},
    native_mls::group::{ApplicationEnvelope, TrustedLeaf},
    organization_sync::Change,
};
use iskra_x_sdk::group_workspace::{
    GroupInviteDescriptor, SettingsInviteAcceptance, SettingsInviteRequest,
    accept_selected_settings_invite, prepare_selected_settings_invite, selected_group_leaf,
    stage_selected_settings_snapshot,
};

use super::*;

unsafe extern "C" {
    fn iskra_x_group_workspace_request(id: u64, bytes: *const u8, length: usize) -> *mut c_char;
    fn iskra_x_group_workspace_free(reply: *mut c_char);
}

fn pair(owner: &Account, root: Digest, path: &Path, key: &[u8; 32], label: &str) -> Account {
    let path = CString::new(path.to_str().unwrap()).unwrap();
    let target = Account(unsafe { iskra_x_account_open(path.as_ptr(), key.as_ptr()) });
    assert_ne!(target.0, 0);
    let offer = target.request(json!({
        "command": "pair_offer", "root": hex::encode(root), "label": label,
    }));
    let approval = owner.request(json!({
        "command": "pair_approve", "offer": offer["offer"], "code": offer["pairing_code"],
    }));
    assert_eq!(
        target.request(json!({
            "command": "pair_finish", "session": offer["session"],
            "approval": approval["approval"], "code": approval["confirmation"],
        }))["selected"],
        hex::encode(root),
    );
    target
}

fn workspace(account: &Account, path: &Path, key: &[u8; 32], command: Value) -> Value {
    let path = CString::new(path.to_str().unwrap()).unwrap();
    let handle = unsafe { iskra_x_group_workspace_open(account.0, path.as_ptr(), key.as_ptr()) };
    assert_ne!(handle, 0);
    let bytes = serde_json::to_vec(&command).unwrap();
    let response = unsafe { iskra_x_group_workspace_request(handle, bytes.as_ptr(), bytes.len()) };
    let output: Value =
        serde_json::from_slice(unsafe { CStr::from_ptr(response) }.to_bytes()).unwrap();
    unsafe {
        iskra_x_group_workspace_free(response);
        iskra_x_group_workspace_close(handle);
    }
    assert!(output["error"].is_null(), "{output}");
    output["data"].clone()
}

struct Endpoints<'a> {
    owner: &'a Account,
    owner_store: &'a mut Store<SystemClock>,
    guest: &'a Account,
    guest_store: &'a mut Store<SystemClock>,
}

fn transfer_welcome(
    endpoints: Endpoints<'_>,
    room: ConversationId,
    contact: &CurrentContact<'_>,
    invite: &GroupInviteDescriptor,
) -> EventId {
    let Endpoints {
        owner,
        owner_store,
        guest,
        guest_store,
    } = endpoints;
    let route = GroupControlRoute {
        contact,
        package: &invite.package,
        advertisement: &invite.advertisement,
    };
    let add = || Action::Add {
        contact,
        package: &invite.package,
    };
    let staged =
        stage_selected_group_control(owner.0, owner_store, room, add(), &[route], AT).unwrap();
    assert_eq!(
        confirm_selected_group_control(owner.0, owner_store, room, staged.id, add(), AT.monotonic)
            .unwrap(),
        ControlOutcome::Applied { epoch: 1 },
    );
    let route = GroupControlRoute {
        contact,
        package: &invite.package,
        advertisement: &invite.advertisement,
    };
    let (relay, events, server) =
        acknowledgement_relay(&[RelayStep::Publish, RelayStep::HistoryOnce]);
    let publish = || GroupControlRelay {
        relay: &relay,
        clock: &|| Ok(AT),
        cancelled: &|| false,
    };
    assert!(
        publish_selected_group_control(owner.0, owner_store, room, staged.id, &route, publish())
            .unwrap()
    );
    assert!(finish_selected_group_control(owner.0, owner_store, room, staged.id).unwrap());
    assert!(
        owner_store
            .native_groups()
            .outgoing(room, staged.id)
            .unwrap()
            .is_none()
    );
    let event = events.recv_timeout(Duration::from_secs(3)).unwrap();
    let received =
        receive_selected_group_invites(guest.0, guest_store, invite.id, &relay, AT, &|| false)
            .unwrap();
    server.join().unwrap();
    assert_eq!(received.len(), 1);
    assert_eq!(received[0].id.0, event.id.to_bytes());
    received[0].id
}

#[test]
fn selected_settings_invitation_assigns_only_the_verified_welcome_and_snapshot() {
    let _lab = super::group_lab();
    let scratch = tempdir().unwrap();
    let base = scratch.path();
    let (owner, initial, _) = Account::register(&base.join("owner"), &[81; 32], "Settings owner");
    let root = initial.state().unwrap().checkpoint.account;
    let target = pair(
        &owner,
        root,
        &base.join("target"),
        &[82; 32],
        "Target device",
    );
    let alternate = pair(
        &owner,
        root,
        &base.join("alternate"),
        &[83; 32],
        "Other device",
    );
    let ledger_wire = owner.request(json!({"command": "export_ledger"}))["ledger"].clone();
    target.request(json!({"command":"sync_ledger", "ledger":ledger_wire}));
    let ledger: Ledger = serde_json::from_value(ledger_wire).unwrap();
    let head = ledger.state().unwrap().checkpoint;
    let (outsider, foreign, _) =
        Account::register(&base.join("foreign"), &[84; 32], "Different account");
    let owner_path = base.join("owner-workspace");
    let target_path = base.join("target-workspace");
    let other_path = base.join("alternate-workspace");
    let foreign_path = base.join("foreign-workspace");
    let mut source = Store::open(&owner_path, &[85; 32], SystemClock).unwrap();
    let mut destination = Store::open(&target_path, &[86; 32], SystemClock).unwrap();
    let mut alternate_store = Store::open(&other_path, &[87; 32], SystemClock).unwrap();
    let mut foreign_store = Store::open(&foreign_path, &[88; 32], SystemClock).unwrap();
    let settings = begin_selected_group(owner.0, &mut source, "Account settings").unwrap();
    let ordinary = begin_selected_group(owner.0, &mut source, "Ordinary chat").unwrap();
    let local_chat =
        begin_selected_group(target.0, &mut destination, "Keep this local chat").unwrap();
    drop(source);
    workspace(
        &owner,
        &owner_path,
        &[85; 32],
        json!({
            "command": "enable_settings_sync", "room": hex::encode(settings.0),
        }),
    );
    let mut source = Store::open(&owner_path, &[85; 32], SystemClock).unwrap();

    let source_leaf = selected_group_leaf(owner.0, &mut source, settings).unwrap();
    let leaf = source_leaf
        .attestation
        .verify(head, &source_leaf.package, &ledger)
        .unwrap();
    let source_proof = TrustedLeaf {
        leaf: &leaf,
        ledger: &ledger,
        checkpoint: head,
    };
    let text = "Private folder transferred to this new device";
    let removed = "This old folder is deleted";
    let changes = [
        Change::Draft {
            room: local_chat,
            text: Some(text.to_owned()),
        },
        Change::Folder {
            id: [98; 32],
            name: Some(removed.to_owned()),
        },
        Change::Folder {
            id: [98; 32],
            name: None,
        },
    ];
    for (index, change) in [91, 92, 93].into_iter().zip(changes) {
        source
            .native_groups()
            .stage_organization_sync(settings, source_proof, [index; 32], change)
            .unwrap();
    }
    let kept = describe_selected_group_room_delivery(
        owner.0,
        &mut source,
        settings,
        AT.unix,
        AT.unix + 600,
    )
    .unwrap();
    let ordinary_owner = describe_selected_group_room_delivery(
        owner.0,
        &mut source,
        ordinary,
        AT.unix,
        AT.unix + 600,
    )
    .unwrap();
    let invited =
        prepare_selected_group_invite(target.0, &mut destination, AT, AT.unix + 600).unwrap();
    let other = prepare_selected_group_invite(alternate.0, &mut alternate_store, AT, AT.unix + 600)
        .unwrap();
    let outside =
        prepare_selected_group_invite(outsider.0, &mut foreign_store, AT, AT.unix + 600).unwrap();

    let mut witness = WitnessStore::open(&base.join("witness"), &[89; 32]).unwrap();
    let target_pin = current_contact(
        &mut source,
        &mut witness,
        &ledger,
        &invited.package,
        &invited.attestation,
    );
    let alternate_pin = current_contact(
        &mut source,
        &mut witness,
        &ledger,
        &other.package,
        &other.attestation,
    );
    let outsider_pin = current_contact(
        &mut source,
        &mut witness,
        &foreign,
        &outside.package,
        &outside.attestation,
    );
    let sender = current_contact(
        &mut destination,
        &mut witness,
        &ledger,
        &kept.package,
        &kept.attestation,
    );
    let outsider_sender = current_contact(
        &mut foreign_store,
        &mut witness,
        &ledger,
        &ordinary_owner.package,
        &ordinary_owner.attestation,
    );
    let outsider_event = transfer_welcome(
        Endpoints {
            owner: &owner,
            owner_store: &mut source,
            guest: &outsider,
            guest_store: &mut foreign_store,
        },
        ordinary,
        &outsider_pin,
        &outside,
    );
    assert!(
        prepare_selected_settings_invite(
            outsider.0,
            &mut foreign_store,
            outside.id,
            outsider_event,
            &[&outsider_sender],
            AT
        )
        .is_err()
    );
    assert_eq!(
        accept_selected_group_invite(
            outsider.0,
            &mut foreign_store,
            outside.id,
            outsider_event,
            "Ordinary",
            &[&outsider_sender],
            AT
        )
        .unwrap()
        .room,
        ordinary,
    );
    let event = transfer_welcome(
        Endpoints {
            owner: &owner,
            owner_store: &mut source,
            guest: &target,
            guest_store: &mut destination,
        },
        settings,
        &target_pin,
        &invited,
    );
    assert!(
        prepare_selected_settings_invite(target.0, &mut destination, invited.id, event, &[], AT)
            .is_err()
    );
    let request = prepare_selected_settings_invite(
        target.0,
        &mut destination,
        invited.id,
        event,
        &[&sender],
        AT,
    )
    .unwrap();
    assert_eq!(request.room(), settings);
    assert_eq!(request.target().account, root);
    drop(destination);
    let mut destination = Store::open(&target_path, &[86; 32], SystemClock).unwrap();
    assert!(
        request
            == prepare_selected_settings_invite(
                target.0,
                &mut destination,
                invited.id,
                event,
                &[&sender],
                AT,
            )
            .unwrap()
    );
    assert_eq!(
        destination.native_groups().status(settings).unwrap_err(),
        SdkError::UnknownRoom
    );
    assert!(
        stage_selected_settings_snapshot(owner.0, &mut source, &request, &alternate_pin, AT)
            .is_err()
    );
    assert!(
        stage_selected_settings_snapshot(owner.0, &mut source, &request, &outsider_pin, AT)
            .is_err()
    );
    let mut other_request = serde_json::to_value(&request).unwrap();
    other_request["room"] = serde_json::to_value(ordinary).unwrap();
    let other_request: SettingsInviteRequest = serde_json::from_value(other_request).unwrap();
    assert!(
        stage_selected_settings_snapshot(owner.0, &mut source, &other_request, &target_pin, AT)
            .is_err()
    );

    let packet =
        stage_selected_settings_snapshot(owner.0, &mut source, &request, &target_pin, AT).unwrap();
    let envelope = packet.envelope().unwrap();
    assert!(
        !packet
            .bytes()
            .windows(text.len())
            .any(|window| window == text.as_bytes())
    );
    assert!(
        source
            .native_groups()
            .pending_organization_sync(settings, source_proof)
            .unwrap()
            .is_empty()
    );
    drop(source);
    let mut source = Store::open(&owner_path, &[85; 32], SystemClock).unwrap();
    let retried =
        stage_selected_settings_snapshot(owner.0, &mut source, &request, &target_pin, AT).unwrap();
    assert_eq!(retried.bytes(), packet.bytes());
    let mut substituted = serde_json::to_value(&request).unwrap();
    substituted["challenge"] = json!([77_u8; 32].to_vec());
    let substituted = serde_json::from_value(substituted).unwrap();
    assert!(matches!(
        stage_selected_settings_snapshot(owner.0, &mut source, &substituted, &target_pin, AT),
        Err(WorkspaceError::Group(SdkError::OperationConflict)),
    ));
    let expired = GroupControlTime {
        monotonic: AT.monotonic,
        unix: AT.unix + 120,
    };
    assert!(
        stage_selected_settings_snapshot(owner.0, &mut source, &request, &target_pin, expired)
            .is_err()
    );

    let acceptance = |snapshot| SettingsInviteAcceptance {
        invite: invited.id,
        event,
        name: "Settings",
        snapshot,
    };
    let mut stale = serde_json::to_value(&envelope).unwrap();
    stale["epoch"] = json!(0);
    let stale: ApplicationEnvelope = serde_json::from_value(stale).unwrap();
    let mut unverified = serde_json::to_value(&envelope).unwrap();
    let byte = unverified["ciphertext"]
        .as_array_mut()
        .unwrap()
        .last_mut()
        .unwrap();
    *byte = json!(byte.as_u64().unwrap() ^ 1);
    let unverified: ApplicationEnvelope = serde_json::from_value(unverified).unwrap();
    assert!(
        accept_selected_settings_invite(
            target.0,
            &mut destination,
            acceptance(&stale),
            &[&sender],
            AT
        )
        .is_err()
    );
    assert!(
        accept_selected_settings_invite(
            alternate.0,
            &mut alternate_store,
            acceptance(&envelope),
            &[&sender],
            AT
        )
        .is_err()
    );
    assert!(
        accept_selected_settings_invite(
            target.0,
            &mut destination,
            acceptance(&unverified),
            &[&sender],
            AT,
        )
        .is_err()
    );
    assert!(
        accept_selected_settings_invite(
            outsider.0,
            &mut foreign_store,
            acceptance(&envelope),
            &[&outsider_sender],
            AT
        )
        .is_err()
    );
    assert_eq!(
        destination.native_groups().status(settings).unwrap_err(),
        SdkError::UnknownRoom
    );
    assert!(
        accept_selected_group_invite(
            target.0,
            &mut destination,
            invited.id,
            event,
            "Do not attach as an ordinary chat",
            &[&sender],
            AT,
        )
        .is_err()
    );
    assert_eq!(
        accept_selected_settings_invite(
            target.0,
            &mut destination,
            acceptance(&envelope),
            &[&sender],
            AT
        )
        .unwrap()
        .room,
        settings,
    );
    drop(destination);
    let status = workspace(
        &target,
        &target_path,
        &[86; 32],
        json!({"command":"settings_sync_status"}),
    );
    assert_eq!(status["settings_room"], hex::encode(settings.0));
    let rooms = workspace(&target, &target_path, &[86; 32], json!({"command":"list"}));
    assert_eq!(rooms["rooms"].as_array().unwrap().len(), 1);
    assert_eq!(rooms["rooms"][0]["id"], hex::encode(local_chat.0));
    let mut destination = Store::open(&target_path, &[86; 32], SystemClock).unwrap();
    assert!(
        accept_selected_settings_invite(
            target.0,
            &mut destination,
            acceptance(&envelope),
            &[&sender],
            AT
        )
        .is_err()
    );
    assert!(list_selected_group_invites(target.0, &mut destination, invited.id, AT.unix).is_err());
    let receiver_leaf = selected_group_leaf(target.0, &mut destination, settings).unwrap();
    let receiver = receiver_leaf
        .attestation
        .verify(head, &receiver_leaf.package, &ledger)
        .unwrap();
    let device = TrustedLeaf {
        leaf: &receiver,
        ledger: &ledger,
        checkpoint: head,
    };
    let state = destination
        .native_groups()
        .organization_sync(settings, device)
        .unwrap();
    assert_eq!(state.preferences(local_chat).draft, Some(text));
    assert!(
        state
            .winning_changes()
            .any(|change| matches!(change, Change::Folder { id, name: None } if id == &[98;32]))
    );

    let target_route = GroupControlRoute {
        contact: &target_pin,
        package: &invited.package,
        advertisement: &invited.advertisement,
    };
    let update = stage_selected_group_control(
        owner.0,
        &mut source,
        settings,
        Action::Update,
        &[target_route],
        AT,
    )
    .unwrap();
    assert_eq!(
        confirm_selected_group_control(
            owner.0,
            &mut source,
            settings,
            update.id,
            Action::Update,
            AT.monotonic
        )
        .unwrap(),
        ControlOutcome::Applied { epoch: 2 },
    );
    assert!(
        stage_selected_settings_snapshot(owner.0, &mut source, &request, &target_pin, AT).is_err()
    );
}
