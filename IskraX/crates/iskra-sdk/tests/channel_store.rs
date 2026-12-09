use std::{
    cell::Cell,
    ffi::{CStr, CString, c_char},
    path::Path,
};

use iskra_x_core::{
    accounts::{
        channel::{Observed, PostAction, Rights},
        registry::Ledger,
    },
    native_mls::group::MemberIdentity,
};
use iskra_x_sdk::{
    Store, SystemClock,
    channel_store::{
        AdminGrant, ChannelDelivery, ChannelRelay, ChannelStore, ChannelTime, ClosedPublication,
    },
    group_workspace::{PreparedGroupJoin, prepare_selected_group_join},
    native_contacts::CurrentContact,
    witness_store::WitnessStore,
};
use serde_json::{Value, json};
use tempfile::tempdir;

#[path = "channel_cases/relay.rs"]
mod relay;
#[path = "channel_cases/public.rs"]
mod public;

unsafe extern "C" {
    fn iskra_x_account_open(path: *const c_char, key: *const u8) -> u64;
    fn iskra_x_account_close(id: u64);
    fn iskra_x_account_request(id: u64, bytes: *const u8, length: usize) -> *mut c_char;
    fn iskra_x_account_free(reply: *mut c_char);
}

struct Account(u64);

impl Account {
    fn register(path: &Path, key: u8, name: &str) -> (Self, Ledger, PreparedGroupJoin) {
        let path = CString::new(path.to_str().unwrap()).unwrap();
        let account = Self(unsafe { iskra_x_account_open(path.as_ptr(), [key; 32].as_ptr()) });
        assert_ne!(account.0, 0);
        let password = "closed channel synthetic account password";
        let kit = account.request(json!({
            "command":"register", "name":name, "device":"Phone", "password":password,
        }));
        let confirmed = account.request(json!({
            "command":"confirm_export",
            "file":kit["file"], "recovery_key":kit["recovery_key"], "password":password,
        }));
        assert!(confirmed["selected"].as_str().is_some());
        let ledger = account.request(json!({"command":"export_ledger"}))["ledger"].clone();
        let leaf = prepare_selected_group_join(account.0).unwrap();
        (account, serde_json::from_value(ledger).unwrap(), leaf)
    }

    fn request(&self, command: Value) -> Value {
        let bytes = serde_json::to_vec(&command).unwrap();
        let ptr = unsafe { iskra_x_account_request(self.0, bytes.as_ptr(), bytes.len()) };
        assert!(!ptr.is_null());
        let value: Value =
            serde_json::from_slice(unsafe { CStr::from_ptr(ptr) }.to_bytes()).unwrap();
        unsafe { iskra_x_account_free(ptr) };
        assert!(value["error"].is_null(), "{value}");
        value["data"].clone()
    }
}

impl Drop for Account {
    fn drop(&mut self) {
        unsafe { iskra_x_account_close(self.0) };
    }
}

fn contact<'a>(
    store: &mut Store<SystemClock>,
    witness: &mut WitnessStore,
    ledger: &'a Ledger,
    presented: &PreparedGroupJoin,
) -> (MemberIdentity, CurrentContact<'a>) {
    let head = ledger.state().unwrap().checkpoint;
    let leaf = presented
        .attestation
        .verify(head, &presented.package, ledger)
        .unwrap();
    let identity = MemberIdentity {
        account: head.account,
        device: leaf.device(),
    };
    let pin = witness.provision_live(head.account).unwrap();
    witness.advance_live(ledger).unwrap();
    store
        .pin_native_contact(head.account, ledger, &pin)
        .unwrap();
    let challenge = store.start_native_contact(head.account, 100).unwrap();
    let response = witness.answer_live(challenge.request()).unwrap();
    let live = store
        .finish_native_contact(
            challenge,
            ledger,
            &presented.package,
            &presented.attestation,
            &response,
            START.monotonic,
        )
        .unwrap();
    (identity, live)
}

const START: ChannelTime = ChannelTime {
    unix: 200,
    monotonic: 101,
};

#[test]
fn revoked_writer_and_reader_cannot_join_new_epoch_and_broadcast_has_no_audience() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    let (owner, _, _) = Account::register(&root.join("owner-account"), 1, "Owner");
    let (writer, writer_ledger, writer_leaf) =
        Account::register(&root.join("writer-account"), 2, "Writer");
    let (reader, reader_ledger, reader_leaf) =
        Account::register(&root.join("reader-account"), 3, "Reader");
    let owner_path = root.join("owner-channels");
    let writer_path = root.join("writer-channels");
    let reader_path = root.join("reader-channels");
    let mut owned = ChannelStore::open(&owner_path, &[4; 32]).unwrap();
    let mut written = ChannelStore::open(&writer_path, &[5; 32]).unwrap();
    let mut received = ChannelStore::open(&reader_path, &[6; 32]).unwrap();
    let mut contacts = Store::open(&root.join("owner-contacts"), &[7; 32], SystemClock).unwrap();
    let mut witness = WitnessStore::open(&root.join("trusted-witness"), &[8; 32]).unwrap();
    let (_, writer_proof) = contact(&mut contacts, &mut witness, &writer_ledger, &writer_leaf);
    let (reader_identity, reader_proof) =
        contact(&mut contacts, &mut witness, &reader_ledger, &reader_leaf);

    let pin = owned.create(owner.0).unwrap();
    let channel = pin.channel;
    assert!(owned.checkpoint(reader.0, channel).is_err());
    owned
        .allow_reader(owner.0, channel, &contacts, &writer_proof, START.monotonic)
        .unwrap();
    owned
        .allow_reader(owner.0, channel, &contacts, &reader_proof, START.monotonic)
        .unwrap();
    let offer = written.prepare_admin(writer.0, channel).unwrap();
    let rights = Rights {
        publish: true,
        edit: true,
        delete: false,
        manage: false,
    };
    assert!(
        owned
            .grant_admin(
                owner.0,
                channel,
                &contacts,
                &reader_proof,
                AdminGrant {
                    offer: &offer,
                    rights
                },
                START.monotonic
            )
            .is_err()
    );
    let admin = owned
        .grant_admin(
            owner.0,
            channel,
            &contacts,
            &writer_proof,
            AdminGrant {
                offer: &offer,
                rights,
            },
            START.monotonic,
        )
        .unwrap();
    let initial_writer = written
        .prepare_reader(writer.0, pin, &writer_leaf.package, START)
        .unwrap();
    let initial_reader = received
        .prepare_reader(reader.0, pin, &reader_leaf.package, START)
        .unwrap();
    let writer_grant = owned
        .issue_reader_grant(owner.0, &initial_writer, &contacts, &writer_proof, START)
        .unwrap();
    let reader_grant = owned
        .issue_reader_grant(owner.0, &initial_reader, &contacts, &reader_proof, START)
        .unwrap();
    assert!(
        owned
            .issue_reader_grant(owner.0, &initial_reader, &contacts, &writer_proof, START)
            .is_err()
    );
    assert!(
        received
            .accept_reader_grant(reader.0, channel, &writer_grant, START)
            .is_err()
    );
    drop(written);
    let mut written = ChannelStore::open(&writer_path, &[5; 32]).unwrap();
    let stale_clock = ChannelTime {
        monotonic: START.monotonic + 30,
        ..START
    };
    assert!(
        written
            .accept_reader_grant(writer.0, channel, &writer_grant, stale_clock)
            .is_err()
    );
    let current = written
        .accept_reader_grant(writer.0, channel, &writer_grant, START)
        .unwrap();
    assert!(
        written
            .accept_reader_grant(writer.0, channel, &writer_grant, START)
            .is_err()
    );
    assert_eq!(
        received
            .accept_reader_grant(reader.0, channel, &reader_grant, START)
            .unwrap(),
        current
    );

    let (pool, relay_fixture) = relay::pinned_relay();
    let clock = Cell::new(START);
    let now = || clock.get();
    let route = ChannelRelay {
        relay: &pool,
        now: &now,
        cancelled: &|| false,
    };

    let (notice, packet) = owned
        .publish(
            owner.0,
            channel,
            PostAction::Publish,
            b"owner notice",
            START,
        )
        .unwrap();
    let wire = serde_json::to_value(&packet).unwrap();
    assert!(wire.get("proof").is_some());
    assert!(wire.get("endorsement").is_some());
    assert_eq!(wire.as_object().unwrap().len(), 3);
    assert!(!wire.to_string().contains("owner notice"));
    let grant_wire = serde_json::to_value(&reader_grant).unwrap();
    assert_eq!(grant_wire.as_object().unwrap().len(), 2);
    assert!(!grant_wire["manifest"].to_string().contains("recipient"));
    assert!(
        owned
            .deliver_publication(owner.0, channel, notice, route)
            .is_err()
    );
    drop(owned);
    let mut owned = ChannelStore::open(&owner_path, &[4; 32]).unwrap();
    assert_eq!(
        owned
            .deliver_publication(owner.0, channel, notice, route)
            .unwrap(),
        ChannelDelivery::Published
    );
    assert_eq!(
        owned
            .deliver_publication(owner.0, channel, notice, route)
            .unwrap(),
        ChannelDelivery::AlreadyAcknowledged
    );
    clock.set(stale_clock);
    assert!(
        received
            .sync_publications(reader.0, channel, 0, route)
            .is_err()
    );
    clock.set(START);
    let first = received
        .sync_publications(reader.0, channel, 0, route)
        .unwrap();
    assert_eq!((first.accepted, first.rejected), (1, 1));
    assert_eq!(
        written.ingest(writer.0, channel, &packet, START).unwrap(),
        Observed::Accepted
    );
    assert_eq!(
        received
            .read_cached(reader.0, channel, notice)
            .unwrap()
            .unwrap()
            .as_slice(),
        b"owner notice"
    );

    let (published, candidate) = written
        .publish(
            writer.0,
            channel,
            PostAction::Publish,
            b"writer's first post",
            START,
        )
        .unwrap();
    assert!(
        received
            .ingest(reader.0, channel, &candidate, START)
            .is_err()
    );
    assert!(
        written
            .read_cached(writer.0, channel, published)
            .unwrap()
            .is_none()
    );
    drop(written);
    let mut written = ChannelStore::open(&writer_path, &[5; 32]).unwrap();
    assert!(
        written
            .deliver_publication(writer.0, channel, published, route)
            .is_err()
    );
    let repeated = written
        .publication(writer.0, channel, published, START)
        .unwrap();
    let exact = serde_json::to_vec(&candidate).unwrap();
    assert_eq!(serde_json::to_vec(&repeated).unwrap(), exact);
    let (endorsed_id, activity) = owned
        .approve_publication(owner.0, channel, candidate)
        .unwrap();
    assert_eq!(endorsed_id, published);
    let mut mismatched = serde_json::to_value(&activity).unwrap();
    mismatched["endorsement"] = serde_json::to_value(&packet).unwrap()["endorsement"].clone();
    let mismatched = serde_json::from_value(mismatched).unwrap();
    assert!(
        received
            .ingest(reader.0, channel, &mismatched, START)
            .is_err()
    );

    let retry: ClosedPublication = serde_json::from_slice(&exact).unwrap();
    let (_, same) = owned.approve_publication(owner.0, channel, retry).unwrap();
    assert_eq!(
        serde_json::to_vec(&same).unwrap(),
        serde_json::to_vec(&activity).unwrap()
    );
    assert_eq!(
        owned
            .deliver_publication(owner.0, channel, published, route)
            .unwrap(),
        ChannelDelivery::Published
    );
    let updated = received
        .sync_publications(reader.0, channel, 0, route)
        .unwrap();
    assert_eq!(
        (updated.accepted, updated.known, updated.rejected),
        (1, 1, 0)
    );
    assert_eq!(
        received
            .ingest(reader.0, channel, &activity, START)
            .unwrap(),
        Observed::Known
    );

    let (_, backdated) = written
        .publish(
            writer.0,
            channel,
            PostAction::Publish,
            b"unapproved after revocation",
            START,
        )
        .unwrap();
    owned.revoke_admin(owner.0, channel, admin).unwrap();
    assert!(
        received
            .ingest(reader.0, channel, &backdated, START)
            .is_err()
    );
    assert!(
        owned
            .approve_publication(owner.0, channel, backdated)
            .is_err()
    );
    let next = owned
        .revoke_reader(owner.0, channel, reader_identity)
        .unwrap();
    assert_ne!(current, next);
    let later = ChannelTime {
        unix: START.unix + 5,
        monotonic: START.monotonic + 5,
    };
    clock.set(later);
    assert!(
        owned
            .deliver_publication(owner.0, channel, published, route)
            .is_err()
    );
    let stale = received
        .prepare_reader(reader.0, current, &reader_leaf.package, later)
        .unwrap();
    assert!(
        owned
            .issue_reader_grant(owner.0, &stale, &contacts, &reader_proof, later)
            .is_err()
    );
    let fresh = written
        .prepare_reader(writer.0, current, &writer_leaf.package, later)
        .unwrap();
    let renewed = owned
        .issue_reader_grant(owner.0, &fresh, &contacts, &writer_proof, later)
        .unwrap();
    assert_eq!(
        written
            .accept_reader_grant(writer.0, channel, &renewed, later)
            .unwrap(),
        next
    );
    assert!(
        written
            .publish(
                writer.0,
                channel,
                PostAction::Publish,
                b"revoked writer",
                later
            )
            .is_err()
    );
    assert!(
        written
            .prepare_reader(writer.0, current, &writer_leaf.package, later)
            .is_err()
    );

    let largest_post = vec![b'X'; 96 * 1024];
    let (new_id, new_post) = owned
        .publish(owner.0, channel, PostAction::Publish, &largest_post, later)
        .unwrap();
    assert_eq!(
        owned
            .deliver_publication(owner.0, channel, new_id, route)
            .unwrap(),
        ChannelDelivery::Published
    );
    let prior_epoch = received
        .sync_publications(reader.0, channel, 0, route)
        .unwrap();
    assert_eq!((prior_epoch.accepted, prior_epoch.known), (0, 2));
    assert!(
        received
            .ingest(reader.0, channel, &new_post, later)
            .is_err()
    );
    assert!(
        received
            .read_cached(reader.0, channel, new_id)
            .unwrap()
            .is_none()
    );
    assert!(
        received
            .read_cached(reader.0, channel, notice)
            .unwrap()
            .is_some()
    );
    assert_eq!(
        written
            .sync_publications(writer.0, channel, 0, route)
            .unwrap()
            .accepted,
        1
    );
    assert_eq!(
        written
            .read_cached(writer.0, channel, new_id)
            .unwrap()
            .unwrap()
            .as_slice(),
        largest_post
    );
    let (removed, _) = owned
        .publish(
            owner.0,
            channel,
            PostAction::Delete { target: new_id },
            b"",
            later,
        )
        .unwrap();
    assert_eq!(
        owned
            .deliver_publication(owner.0, channel, removed, route)
            .unwrap(),
        ChannelDelivery::Published
    );
    assert_eq!(
        written
            .sync_publications(writer.0, channel, 0, route)
            .unwrap()
            .accepted,
        1
    );
    assert!(owned.publication(owner.0, channel, new_id, later).is_err());
    drop(written);
    let mut written = ChannelStore::open(&writer_path, &[5; 32]).unwrap();
    assert!(
        written
            .read_cached(writer.0, channel, new_id)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        written.ingest(writer.0, channel, &new_post, later).unwrap(),
        Observed::Known
    );
    assert!(
        written
            .read_cached(writer.0, channel, new_id)
            .unwrap()
            .is_none()
    );
    relay_fixture.join().unwrap();
}
