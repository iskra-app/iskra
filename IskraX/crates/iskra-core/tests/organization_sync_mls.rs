use iskra_x_core::{
    accounts::{
        HybridSecret,
        native_leaf::{AuthorizedLeaf, BasicIdentity, LeafAttestation},
        pairing::PreparedLeaf,
        registry::{Authority, Change as LedgerChange, Device, DeviceRole, Ledger},
    },
    messages::{ConversationId, EventId},
    native_mls::group::{GroupAction, Invitation, NativeGroup, TrustedLeaf},
    organization_sync::{Change, Merged, OrganizationSync, SyncError},
};

const ROOM: ConversationId = ConversationId([31; 32]);
const OTHER_ROOM: ConversationId = ConversationId([32; 32]);
const MESSAGE: EventId = EventId([33; 32]);
const FOLDER: [u8; 32] = [34; 32];

struct Member {
    key: HybridSecret,
    permit: AuthorizedLeaf,
    package: Vec<u8>,
    prepared: Option<PreparedLeaf>,
}

fn device(name: &str, key: &HybridSecret, role: DeviceRole) -> Device {
    Device {
        label: name.into(),
        key: key.public_key().clone(),
        role,
    }
}

impl Member {
    fn new(key: HybridSecret, ledger: &Ledger) -> Self {
        let prepared = PreparedLeaf::generate(&key).unwrap();
        let package = prepared.key_package().unwrap();
        let floor = ledger.state().unwrap().checkpoint;
        let permit = LeafAttestation::issue(floor, &key, BasicIdentity::Device, &package, ledger)
            .unwrap()
            .verify(floor, &package, ledger)
            .unwrap();
        Self {
            key,
            permit,
            package,
            prepared: Some(prepared),
        }
    }

    fn trusted<'a>(&'a self, ledger: &'a Ledger) -> TrustedLeaf<'a> {
        TrustedLeaf {
            leaf: &self.permit,
            checkpoint: ledger.state().unwrap().checkpoint,
            ledger,
        }
    }
}

struct Devices {
    root: HybridSecret,
    ledger: Ledger,
    a: Member,
    b: Member,
}

impl Devices {
    fn new() -> Self {
        let root = HybridSecret::generate().unwrap();
        let a = HybridSecret::generate().unwrap();
        let b = HybridSecret::generate().unwrap();
        let mut ledger =
            Ledger::new(&root, [35; 32], device("Laptop", &a, DeviceRole::Manager)).unwrap();
        let add = ledger
            .propose(
                LedgerChange::Add(device("Phone", &b, DeviceRole::Member)),
                Authority::Root,
                &root,
                None,
            )
            .unwrap();
        ledger.observe(add).unwrap();
        let a = Member::new(a, &ledger);
        let b = Member::new(b, &ledger);
        Self { root, ledger, a, b }
    }

    fn join(&mut self) -> (NativeGroup, NativeGroup) {
        let prepared = self.a.prepared.take().unwrap();
        let a = self.a.trusted(&self.ledger);
        let b = self.b.trusted(&self.ledger);
        let group = NativeGroup::create(prepared, a).unwrap();
        let (group, add) = group
            .prepare(
                a,
                &self.a.key,
                GroupAction::Add {
                    leaf: b,
                    package: &self.b.package,
                },
            )
            .unwrap();
        let prepared = self.b.prepared.take().unwrap();
        let welcome = add.welcome_envelope().unwrap();
        let second = NativeGroup::join(
            prepared,
            self.b.trusted(&self.ledger),
            Invitation {
                welcome: &welcome,
                roster: &[a, self.b.trusted(&self.ledger)],
            },
        )
        .unwrap();
        (group, second)
    }
}

#[test]
fn organization_delivers_and_converges_over_two_real_mls_devices() {
    let mut devices = Devices::new();
    let (mut group_a, mut group_b) = devices.join();
    let a = devices.a.trusted(&devices.ledger);
    let b = devices.b.trusted(&devices.ledger);
    let mut desktop = OrganizationSync::new(&group_a, a).unwrap();
    let mut phone = OrganizationSync::new(&group_b, b).unwrap();
    for change in [
        Change::Folder {
            id: FOLDER,
            name: Some("Работа".into()),
        },
        Change::FolderRoom {
            folder: FOLDER,
            room: ROOM,
            present: true,
        },
        Change::Favorite {
            room: ROOM,
            message: MESSAGE,
            present: true,
        },
        Change::Draft {
            room: ROOM,
            text: Some("Черновик 🧑‍💻".into()),
        },
        Change::Archive {
            room: ROOM,
            archived: true,
        },
        Change::OrderedPins {
            rooms: vec![OTHER_ROOM, ROOM],
        },
        Change::ManualUnread {
            room: ROOM,
            unread: true,
        },
        Change::ReadAnchor {
            room: ROOM,
            message: Some(MESSAGE),
        },
    ] {
        let wire = desktop.seal(&mut group_a, a, change).unwrap();
        assert_eq!(phone.open(&mut group_b, b, a, &wire), Ok(Merged::Applied));
    }
    assert_eq!(phone.folder_name(FOLDER), Some("Работа"));
    assert_eq!(phone.folder_rooms(FOLDER), vec![ROOM]);
    assert!(phone.favorite(ROOM, MESSAGE));
    assert_eq!(phone.pins(), &[OTHER_ROOM, ROOM]);
    let read = phone.preferences(ROOM);
    assert_eq!(read.draft, Some("Черновик 🧑‍💻"));
    assert!(read.archived);
    assert!(read.manual_unread);
    assert_eq!(read.read_anchor, Some(MESSAGE));

    let rewrite = desktop
        .seal(
            &mut group_a,
            a,
            Change::Draft {
                room: ROOM,
                text: Some("old revision".into()),
            },
        )
        .unwrap();
    let clear = phone
        .seal(
            &mut group_b,
            b,
            Change::Draft {
                room: ROOM,
                text: None,
            },
        )
        .unwrap();
    assert_eq!(
        desktop.open(&mut group_a, a, b, &clear),
        Ok(Merged::Applied)
    );
    assert_eq!(
        phone.open(&mut group_b, b, a, &rewrite),
        Ok(Merged::Superseded)
    );
    assert_eq!(desktop.preferences(ROOM).draft, None);
    assert_eq!(phone.preferences(ROOM).draft, None);

    let obsolete = desktop
        .seal(
            &mut group_a,
            a,
            Change::FolderRoom {
                folder: FOLDER,
                room: OTHER_ROOM,
                present: true,
            },
        )
        .unwrap();
    let removed = phone
        .seal(
            &mut group_b,
            b,
            Change::Folder {
                id: FOLDER,
                name: None,
            },
        )
        .unwrap();
    desktop.open(&mut group_a, a, b, &removed).unwrap();
    phone.open(&mut group_b, b, a, &obsolete).unwrap();
    let resurrection = desktop
        .seal(
            &mut group_a,
            a,
            Change::Folder {
                id: FOLDER,
                name: Some("Obsolete folder".into()),
            },
        )
        .unwrap();
    assert_eq!(
        phone.open(&mut group_b, b, a, &resurrection),
        Ok(Merged::Superseded)
    );
    assert!(phone.folder_name(FOLDER).is_none());
    assert!(phone.folder_rooms(FOLDER).is_empty());
    assert!(phone.winning_changes().any(|change| matches!(
        change,
        Change::Folder { id, name: None } if id == &FOLDER
    )));

    let unfavorite = phone
        .seal(
            &mut group_b,
            b,
            Change::Favorite {
                room: ROOM,
                message: MESSAGE,
                present: false,
            },
        )
        .unwrap();
    desktop.open(&mut group_a, a, b, &unfavorite).unwrap();
    let unpin = desktop
        .seal(&mut group_a, a, Change::OrderedPins { rooms: Vec::new() })
        .unwrap();
    phone.open(&mut group_b, b, a, &unpin).unwrap();
    assert!(!phone.favorite(ROOM, MESSAGE));
    assert!(phone.pins().is_empty());
    assert_eq!(
        desktop.snapshot().unwrap().as_slice(),
        phone.snapshot().unwrap().as_slice()
    );
    let persisted = phone.snapshot().unwrap();
    let mut resumed = OrganizationSync::restore(group_b.anchor(), &persisted).unwrap();
    let mls = group_b.snapshot().unwrap();
    let mut resumed_group = NativeGroup::restore(&mls).unwrap();
    assert!(resumed.open(&mut resumed_group, b, a, &unpin).is_err());
    assert_eq!(resumed.snapshot().unwrap().as_slice(), persisted.as_slice());
    let fresh = desktop
        .seal(
            &mut group_a,
            a,
            Change::Archive {
                room: ROOM,
                archived: false,
            },
        )
        .unwrap();
    assert_eq!(
        resumed.open(&mut resumed_group, b, a, &fresh),
        Ok(Merged::Applied)
    );
    assert!(!resumed.preferences(ROOM).archived);
}

#[test]
fn revoked_roster_member_stops_sync_until_an_authenticated_remove() {
    let mut devices = Devices::new();
    let (mut group_a, mut group_b) = devices.join();
    let a = devices.a.trusted(&devices.ledger);
    let b = devices.b.trusted(&devices.ledger);
    let mut desktop = OrganizationSync::new(&group_a, a).unwrap();
    let mut phone = OrganizationSync::new(&group_b, b).unwrap();
    let old = phone
        .seal(
            &mut group_b,
            b,
            Change::Draft {
                room: ROOM,
                text: Some("previously staged".into()),
            },
        )
        .unwrap();

    let mut revoked = devices.ledger.clone();
    let revoke = revoked
        .propose(
            LedgerChange::Revoke(devices.b.permit.device()),
            Authority::Root,
            &devices.root,
            None,
        )
        .unwrap();
    revoked.observe(revoke).unwrap();
    let a_current = devices.a.trusted(&revoked);
    assert!(matches!(
        desktop.seal(
            &mut group_a,
            a_current,
            Change::Archive {
                room: ROOM,
                archived: true
            }
        ),
        Err(SyncError::Authority)
    ));
    assert_eq!(
        desktop.open(&mut group_a, a_current, b, &old),
        Err(SyncError::Authority)
    );
    let (updated, _) = group_a
        .prepare(
            a_current,
            &devices.a.key,
            GroupAction::Remove {
                member: b.identity(),
            },
        )
        .unwrap();
    assert!(matches!(
        desktop.seal(
            &mut NativeGroup::restore(&updated.snapshot().unwrap()).unwrap(),
            a,
            Change::Archive {
                room: ROOM,
                archived: true
            }
        ),
        Err(SyncError::Mls(_)) | Err(SyncError::Authority)
    ));
    group_a = updated;
    let current = desktop
        .seal(
            &mut group_a,
            a_current,
            Change::Archive {
                room: ROOM,
                archived: true,
            },
        )
        .unwrap();
    assert!(desktop.preferences(ROOM).archived);
    assert!(phone.open(&mut group_b, b, a, &current).is_err());
    assert!(!phone.preferences(ROOM).archived);
}

#[test]
fn mixed_accounts_and_nonsync_payloads_are_refused() {
    let mut devices = Devices::new();
    let (mut group_a, mut group_b) = devices.join();
    let a = devices.a.trusted(&devices.ledger);
    let b = devices.b.trusted(&devices.ledger);
    let mut desktop = OrganizationSync::new(&group_a, a).unwrap();
    let pure_message = group_b
        .seal_application(b, b"authenticated ordinary group message")
        .unwrap();
    let before = group_a.snapshot().unwrap();
    assert_eq!(
        desktop.open(&mut group_a, a, b, &pure_message),
        Err(SyncError::Format)
    );
    assert!(group_a.snapshot().unwrap().as_slice() == before.as_slice());
    assert!(desktop.preferences(ROOM).draft.is_none());

    let root = HybridSecret::generate().unwrap();
    let foreign = HybridSecret::generate().unwrap();
    let other_ledger = Ledger::new(
        &root,
        [36; 32],
        device("Other account", &foreign, DeviceRole::Manager),
    )
    .unwrap();
    let other = Member::new(foreign, &other_ledger);
    let (mut mixed, _) = group_a
        .prepare(
            a,
            &devices.a.key,
            GroupAction::Add {
                leaf: other.trusted(&other_ledger),
                package: &other.package,
            },
        )
        .unwrap();
    assert!(matches!(
        OrganizationSync::new(&mixed, a),
        Err(SyncError::Authority)
    ));
    assert!(matches!(
        desktop.seal(
            &mut mixed,
            a,
            Change::Draft {
                room: ROOM,
                text: Some("device-only draft".into())
            }
        ),
        Err(SyncError::Authority)
    ));
}

#[test]
fn organization_refuses_a_competing_branch_at_the_same_epoch() {
    let mut devices = Devices::new();
    let (base, _) = devices.join();
    let local = devices.a.trusted(&devices.ledger);
    let (canonical, _) = base
        .prepare(local, &devices.a.key, GroupAction::Update)
        .unwrap();
    let (mut other, _) = base
        .prepare(local, &devices.a.key, GroupAction::Update)
        .unwrap();
    assert_eq!(canonical.epoch(), other.epoch());
    assert_eq!(canonical.anchor(), other.anchor());
    let mut sync = OrganizationSync::new(&canonical, local).unwrap();
    assert!(matches!(
        sync.seal(
            &mut other,
            local,
            Change::ManualUnread {
                room: ROOM,
                unread: true
            }
        ),
        Err(SyncError::Authority)
    ));
}
