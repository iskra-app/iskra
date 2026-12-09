use std::{
    ffi::{CStr, CString, c_char},
    fs,
    path::Path,
};

use iskra_x_core::{
    messages::ConversationId,
    vault::{Head, SnapshotValue},
};
use iskra_x_sdk::{accounts::Opening, vault_store::VaultFile};
use serde_json::{Value, json};

use super::{EDIT, PASSWORD};
use crate::{Account, iskra_x_group_workspace_close, iskra_x_group_workspace_open};

unsafe extern "C" {
    fn iskra_x_vault_capture_open(
        account: u64,
        group: u64,
        path: *const c_char,
        key: *const u8,
    ) -> u64;
    fn iskra_x_vault_capture_request(id: u64, bytes: *const u8, length: usize) -> *mut c_char;
    fn iskra_x_vault_capture_free(reply: *mut c_char);
    fn iskra_x_vault_capture_close(id: u64);
}

struct Workspace(u64);

impl Workspace {
    fn open(account: &Account, file: &Path) -> Self {
        let file = CString::new(file.to_str().unwrap()).unwrap();
        let handle =
            unsafe { iskra_x_group_workspace_open(account.0, file.as_ptr(), [4; 32].as_ptr()) };
        assert_ne!(handle, 0);
        Self(handle)
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        unsafe { iskra_x_group_workspace_close(self.0) };
    }
}

struct Journal(u64);

impl Journal {
    fn open(account: &Account, workspace: &Workspace, path: &Path, key: &[u8; 32]) -> Self {
        let path = CString::new(path.to_str().unwrap()).unwrap();
        Self(unsafe {
            iskra_x_vault_capture_open(account.0, workspace.0, path.as_ptr(), key.as_ptr())
        })
    }

    fn request(&self, command: Value) -> Value {
        let input = serde_json::to_vec(&command).unwrap();
        let result = unsafe { iskra_x_vault_capture_request(self.0, input.as_ptr(), input.len()) };
        assert!(!result.is_null());
        let output: Value =
            serde_json::from_slice(unsafe { CStr::from_ptr(result) }.to_bytes()).unwrap();
        unsafe { iskra_x_vault_capture_free(result) };
        assert_eq!(output["version"], 1);
        output
    }

    fn send(&self, command: Value) -> Value {
        let result = self.request(command);
        assert!(result["error"].is_null(), "{result}");
        result["data"].clone()
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        unsafe { iskra_x_vault_capture_close(self.0) };
    }
}

pub(super) fn capture_and_export(
    root: &Path,
    guest_path: &Path,
    owner: &Account,
    guest: &Account,
    room: ConversationId,
    opening: &Opening,
) {
    let path = root.join("guest-native-vault-abi");
    let key = [72; 32];
    let workspace = Workspace::open(guest, guest_path);
    assert_eq!(Journal::open(owner, &workspace, &path, &key).0, 0);
    assert!(!path.exists());
    let journal = Journal::open(guest, &workspace, &path, &key);
    assert_ne!(journal.0, 0);
    let empty = json!({"head": null, "pending": null, "complete": true, "webdav": true});
    assert_eq!(journal.send(json!({"command": "status"})), empty);
    let room = hex::encode(room.0);
    assert_eq!(
        journal.request(json!({"command": "step", "room": room}))["error"],
        "invalid_request",
    );
    let first = json!({"command": "step", "room": room, "expected": null});
    let partial = journal.send(first.clone());
    assert_eq!(partial["complete"], false);
    assert_eq!(partial["stored_records"], 16);
    assert_eq!(partial["pending"]["room"], room);
    assert_eq!(partial["pending"]["head"], partial["head"]);
    assert_eq!(partial["pending"]["cursor"].as_str().unwrap().len(), 64);
    let output_dir = root.join("chosen-export");
    fs::create_dir(&output_dir).unwrap();
    let output = output_dir.join("Archive.iskravault");
    assert_eq!(
        journal.request(json!({
            "command": "export", "expected": partial["head"], "destination": output,
        }))["error"],
        "checkpoint",
    );
    assert_eq!(fs::read_dir(&output_dir).unwrap().count(), 0);
    drop(journal);
    drop(workspace);

    let workspace = Workspace::open(guest, guest_path);
    assert_eq!(Journal::open(guest, &workspace, &path, &[73; 32]).0, 0);
    let journal = Journal::open(guest, &workspace, &path, &key);
    assert_ne!(journal.0, 0);
    let resumed = journal.send(json!({"command": "status"}));
    assert_eq!(resumed["pending"], partial["pending"]);
    let discarded = |cursor: &Value| json!({"command": "discard", "room": room, "expected": resumed["head"], "cursor": cursor});
    assert_eq!(
        journal.request(discarded(&json!("0".repeat(64))))["error"],
        "checkpoint",
    );
    assert_eq!(
        journal.send(discarded(&resumed["pending"]["cursor"])),
        empty
    );
    let next = journal.send(first);
    let completed = journal.send(json!({
        "command": "step", "room": room, "expected": next["head"],
    }));
    assert_eq!(completed["complete"], true);
    assert!(completed["pending"].is_null());
    assert_eq!(completed["stored_records"], 5);
    let export = json!({
        "command": "export", "expected": completed["head"], "destination": output,
    });
    assert_eq!(
        journal.request(json!({
            "command": "export", "expected": partial["head"], "destination": output,
        }))["error"],
        "checkpoint",
    );
    fs::write(&output, b"existing user file").unwrap();
    assert_eq!(journal.request(export.clone())["error"], "file_exists");
    assert_eq!(fs::read(&output).unwrap(), b"existing user file");
    fs::remove_file(&output).unwrap();
    let exported = journal.send(export.clone());
    assert_eq!(exported["head"], completed["head"]);
    assert_eq!(fs::read_dir(&output_dir).unwrap().count(), 1);
    let bytes = fs::read(&output).unwrap();
    assert!(
        !bytes
            .windows(EDIT.len())
            .any(|window| window == EDIT.as_bytes())
    );
    let head = Head {
        revision: exported["head"]["revision"].as_u64().unwrap(),
        hash: hex::decode(exported["head"]["hash"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap(),
    };
    let file = VaultFile::open(fs::File::open(&output).unwrap()).unwrap();
    let restored = opening.restore_vault_file(&file, head, &[]).unwrap();
    assert!(restored.missing.is_empty());
    assert!(
        restored
            .records()
            .any(|row| row.value == SnapshotValue::Text(EDIT.to_owned()))
    );

    let another = guest.request(json!({
        "command": "register", "name": "Second account", "device": "Phone", "password": PASSWORD,
    }));
    guest.request(json!({
        "command":"confirm_export", "file":another["file"],
        "recovery_key":another["recovery_key"], "password":PASSWORD,
    }));
    assert_eq!(
        journal.request(json!({"command": "status"}))["error"],
        "policy"
    );
    drop(workspace);
    assert_eq!(journal.request(export)["error"], "cancelled");
}
