//! Generate neutral provider payloads for a local notification fixture.
//! The caller sets provider authentication and destination outside this tool.

use serde_json::{Value, json};

fn apns() -> Value {
    json!({
        "aps": {
            "alert": {"title-loc-key": "push.newMessage.title", "loc-key": "push.newMessage.body"},
            "mutable-content": 1,
        },
    })
}

fn fcm_data() -> Value {
    json!({"iskra_x": "new_message"})
}

fn main() -> Result<(), &'static str> {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    let [provider] = arguments.as_slice() else {
        return Err("Usage: iskra-x-push-payload apns|fcm-data");
    };
    let payload = match provider.to_str() {
        Some("apns") => apns(),
        Some("fcm-data") => fcm_data(),
        _ => return Err("Usage: iskra-x-push-payload apns|fcm-data"),
    };
    serde_json::to_writer(std::io::stdout(), &payload).map_err(|_| "Cannot write payload")
}
