use std::io::ErrorKind;
use tungstenite::{Error, Message};

use super::*;

impl PinnedTls {
    /// Listen to an opaque ephemeral mailbox for one bounded deadline. Frames
    /// preceding EOSE belong to relay history and cannot supply activity.
    pub(crate) fn next_ephemeral_mail(
        &self,
        mailbox: PublicKey,
        kind: Kind,
        since: Timestamp,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<Event>, RelayFailure> {
        if !(20_000..30_000).contains(&kind.as_u16()) {
            return Err(RelayFailure::Rejected);
        }
        let id = hex::encode(
            iskra_x_core::accounts::random::<16>().map_err(|_| RelayFailure::Unavailable)?,
        );
        let label = mailbox.to_hex();
        let filter =
            json!({"kinds":[kind.as_u16()], "#p":[label], "since":since.as_secs(), "limit":0});
        let mut socket = self.websocket(cancelled)?;
        socket
            .send(Message::Text(json!(["REQ", id, filter]).to_string().into()))
            .map_err(|_| connection_failed(cancelled))?;
        let mut live = false;
        for _ in 0..96 {
            if cancelled() {
                return Err(RelayFailure::Cancelled);
            }
            let frame = match socket.read() {
                Ok(Message::Text(frame)) => frame,
                Ok(_) => continue,
                Err(Error::Io(error))
                    if live
                        && !cancelled()
                        && matches!(error.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) =>
                {
                    return Ok(None);
                }
                Err(_) => return Err(connection_failed(cancelled)),
            };
            let response: Vec<Value> =
                serde_json::from_str(&frame).map_err(|_| RelayFailure::Rejected)?;
            if response.get(1).and_then(Value::as_str) != Some(&id) {
                continue;
            }
            match response.first().and_then(Value::as_str) {
                Some("EOSE") => live = true,
                Some("CLOSED") => return Err(RelayFailure::Rejected),
                Some("EVENT") if live && response.len() == 3 => {
                    let event: Event = serde_json::from_value(
                        response.into_iter().last().expect("three response fields"),
                    )
                    .map_err(|_| RelayFailure::Rejected)?;
                    if event.kind == kind && event.created_at >= since
                        && event.tags.len() == 1
                        && event.tags.iter().any(|entry| matches!(entry.as_slice(), [name, content] if name == "p" && content == &label))
                        && event.verify().is_ok()
                    {
                        let _ = socket.send(Message::Text(json!(["CLOSE", id]).to_string().into()));
                        return Ok(Some(event));
                    }
                }
                _ => {}
            }
        }
        Err(RelayFailure::Rejected)
    }
}
