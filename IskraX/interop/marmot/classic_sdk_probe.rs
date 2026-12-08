use std::{
    collections::BTreeSet,
    ffi::{CStr, CString},
    io::{Write, stdout},
    path::Path,
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use iskra_marmot_lifecycle::classic_api::{
    fail_outbox_for_test, iskra_x_classic_close, iskra_x_classic_free,
    iskra_x_classic_open_authorized, iskra_x_classic_request_authorized,
};
use nostr::prelude::Keys;
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::{
    Result,
    backend::{ensure, random_key},
    relay::Relay,
};

struct TestClient {
    handle: u64,
    identity: Zeroizing<[u8; 96]>,
}

impl TestClient {
    fn open(path: &Path, key: &[u8; 32], identity: &[u8; 96], config: &str) -> Result<Self> {
        let path = CString::new(path.to_str().ok_or("invalid test path")?)?;
        let handle = unsafe {
            iskra_x_classic_open_authorized(
                path.as_ptr(),
                key.as_ptr(),
                config.as_ptr(),
                config.len(),
                identity.as_ptr(),
            )
        };
        ensure(handle != 0, "could not open classic C ABI account")?;
        Ok(Self {
            handle,
            identity: Zeroizing::new(*identity),
        })
    }

    fn call(&self, request: Value) -> Result<Value> {
        self.call_as(request, &self.identity)
    }

    fn call_as(&self, request: Value, identity: &[u8; 96]) -> Result<Value> {
        let bytes = serde_json::to_vec(&request)?;
        let reply = unsafe {
            iskra_x_classic_request_authorized(
                self.handle,
                bytes.as_ptr(),
                bytes.len(),
                identity.as_ptr(),
            )
        };
        ensure(!reply.is_null(), "classic C ABI returned a null reply")?;
        let response = unsafe { serde_json::from_slice::<Value>(CStr::from_ptr(reply).to_bytes()) };
        unsafe { iskra_x_classic_free(reply) };
        let response = response?;
        ensure(
            response["version"] == 1,
            "wrong classic C ABI response version",
        )?;
        Ok(response)
    }
}

impl Drop for TestClient {
    fn drop(&mut self) {
        iskra_x_classic_close(self.handle);
    }
}

fn native_identity(id: [u8; 32], keys: &Keys) -> Zeroizing<[u8; 96]> {
    let mut identity = Zeroizing::new([0; 96]);
    identity[..32].copy_from_slice(&id);
    identity[32..64].copy_from_slice(&keys.public_key().to_bytes());
    identity[64..].copy_from_slice(keys.secret_key().as_secret_bytes());
    identity
}

fn required<'a>(response: &'a Value, key: &str) -> Result<&'a str> {
    response[key]
        .as_str()
        .ok_or_else(|| format!("classic response has no {key} ({})", response["result"]).into())
}

/// Disposable peer for a signed app smoke. Only the ready line is printed to
/// stdout, and contains a public key and public TLS certificate.
pub fn serve() -> Result<()> {
    let workspace = tempfile::tempdir()?;
    let relay = Relay::spawn()?;
    let keys = Keys::generate();
    let key = Zeroizing::new(random_key()?);
    let identity = native_identity(random_key()?, &keys);
    let config = json!({
        "relay": relay.url(),
        "consent": "marmot_classic",
        "tls_certificate": STANDARD.encode(relay.certificate()),
    });
    let peer = TestClient::open(workspace.path(), &key, &identity, &config.to_string())?;
    let published = peer.call(json!({"command":"publish_key_package"}))?;
    ensure(
        published["offline"] == false,
        "local fixture did not publish its KeyPackage",
    )?;
    println!(
        "{}",
        json!({
            "relay":config["relay"],
            "tls_certificate":config["tls_certificate"],
            "peer":keys.public_key().to_hex(),
        })
    );
    stdout().flush()?;
    let mut rooms = BTreeSet::new();
    let mut answered = BTreeSet::new();
    loop {
        let invited = peer.call(json!({"command":"invitations"}))?;
        if let Some(invitations) = invited["invitations"].as_array() {
            for invitation in invitations {
                let join = json!({"command":"join","event_id":invitation["event_id"],"inviter":invitation["inviter"],"consent":"marmot_classic"});
                let joined = peer.call(join)?;
                if let Some(room) = joined["room"].as_str() {
                    rooms.insert(room.to_owned());
                }
            }
        }
        for room in &rooms {
            let sync = json!({"command":"sync","room":room});
            let snapshot = peer.call(sync.clone())?;
            if let Some(messages) = snapshot["messages"].as_array() {
                for message in messages {
                    if message["outgoing"] == false {
                        let event_id = required(message, "id")?;
                        if !answered.contains(event_id) {
                            let reply = peer.call(json!({
                                "command":"send","room":room,"operation":format!("reply-{event_id}"),
                                "text":"Classic loopback received the message",
                            }))?;
                            if reply["result"] == "accepted" {
                                answered.insert(event_id.to_owned());
                            }
                        }
                    }
                }
            }
            peer.call(sync)?;
        }
        std::thread::park_timeout(Duration::from_millis(500));
    }
}

pub fn run() -> Result<()> {
    let workspace = tempfile::tempdir()?;
    let relay = Relay::spawn()?;
    let config = json!({
        "relay": relay.url(),
        "consent": "marmot_classic",
        "tls_certificate": STANDARD.encode(relay.certificate()),
    })
    .to_string();
    let alice_keys = Keys::generate();
    let bob_keys = Keys::generate();
    let alice_id = random_key()?;
    let alice_identity = native_identity(alice_id, &alice_keys);
    let bob_identity = native_identity(random_key()?, &bob_keys);
    let alice_key = Zeroizing::new(random_key()?);
    let bob_key = Zeroizing::new(random_key()?);
    let open_alice = || TestClient::open(workspace.path(), &alice_key, &alice_identity, &config);
    let mut alice = open_alice()?;
    let bob = TestClient::open(workspace.path(), &bob_key, &bob_identity, &config)?;

    let publish = bob.call(json!({"command":"publish_key_package"}))?;
    ensure(
        publish["result"] == "key_package" && publish["offline"] == false,
        "classic key package was not published",
    )?;
    let create = json!({
        "command":"create","operation":"creation-1","title":"Synthetic classic C ABI",
        "peers":[bob_keys.public_key().to_hex()],"consent":"marmot_classic",
    });
    let mut unconsented = create.clone();
    unconsented["consent"] = json!("native");
    ensure(
        alice.call(unconsented)?["result"] == "error",
        "classic C ABI ignored consent",
    )?;
    let group = alice.call(create.clone())?;
    let room = required(&group, "room")?;
    ensure(
        alice.call(create)?["room"] == room,
        "creation retry produced a new room",
    )?;
    let invitation = bob.call(json!({"command":"invitations"}))?;
    let event_id = required(&invitation["invitations"][0], "event_id")?;
    let mut join = json!({"command":"join","event_id":event_id,"inviter":alice_keys.public_key().to_hex(),"consent":"native"});
    ensure(
        bob.call(join.clone())?["result"] == "error",
        "classic Welcome was admitted without consent",
    )?;
    join["consent"] = json!("marmot_classic");
    ensure(
        bob.call(join.clone())?["room"] == room
            && bob.call(join)?["room"] == room
            && bob.call(json!({"command":"invitations"}))?["invitations"] == json!([]),
        "classic C ABI joined another room",
    )?;

    let rotate = native_identity(alice_id, &Keys::generate());
    let snapshot = json!({"command":"snapshot","room":room});
    ensure(
        alice.call_as(snapshot.clone(), &bob_identity)?["error"] == "unauthorized",
        "classic handle accepted another Iskra account",
    )?;
    ensure(
        alice.call_as(snapshot.clone(), &rotate)?["error"] == "unauthorized",
        "classic handle accepted a rotated Nostr identity",
    )?;

    let text = "Classic C ABI frozen publication";
    let send = json!({"command":"send","room":room,"operation":"message-1","text":text});
    fail_outbox_for_test(alice.handle, true)?;
    ensure(
        alice.call(send.clone())?["result"] == "error"
            && alice.call(snapshot.clone())?["messages"] == json!([])
            && relay.publications(445)?.is_empty(),
        "classic outbox failure did not roll back message staging",
    )?;
    fail_outbox_for_test(alice.handle, false)?;
    let sent = alice.call(send.clone())?;
    let message = required(&sent, "message")?;
    let mut reused = send.clone();
    reused["text"] = json!("Conflicting operation");
    ensure(
        alice.call(reused)?["result"] == "error",
        "classic send accepted a conflicting retry",
    )?;
    ensure(
        alice.call(snapshot.clone())?["messages"][0]["delivery"] == "queued",
        "classic outbox did not stage a queued message",
    )?;
    ensure(
        relay.publications(445)?.is_empty(),
        "classic send published before outbox replay",
    )?;

    relay.swap_next_ack();
    let sync = json!({"command":"sync","room":room});
    let wrong = alice.call(sync.clone())?;
    ensure(
        wrong["offline"] == true && wrong["messages"][0]["delivery"] == "queued",
        "wrong ACK completed the classic delivery",
    )?;
    let first = relay.publications(445)?;
    ensure(
        first.len() == 1,
        "classic relay did not receive the first frozen event",
    )?;
    drop(alice);
    alice = open_alice()?;
    ensure(
        alice.call(send)?["message"] == message,
        "classic operation ID did not survive reopen",
    )?;
    ensure(
        alice.call(sync.clone())?["messages"][0]["delivery"] == "sent",
        "classic replay did not finalize after exact relay ACK",
    )?;
    let attempts = relay.publications(445)?;
    ensure(
        attempts.as_slice() == [first[0].clone(), first[0].clone()],
        "classic replay changed the signed wire event",
    )?;
    ensure(
        !attempts[0].content.contains(text),
        "classic outbox leaked text to the relay",
    )?;

    let received = bob.call(sync.clone())?;
    ensure(
        received["messages"]
            .as_array()
            .is_some_and(|messages| messages.len() == 1)
            && received["messages"][0]["id"] == message
            && received["messages"][0]["text"] == text
            && received["messages"][0]["outgoing"] == false,
        "classic recipient did not project one authenticated message",
    )?;
    ensure(
        bob.call(sync)?["messages"]
            .as_array()
            .is_some_and(|messages| messages.len() == 1),
        "classic projection replayed the same text twice",
    )?;
    println!(
        "classic SDK: native authorization, room consent, standard WSS, transactional outbox and exact replay verified"
    );
    Ok(())
}
