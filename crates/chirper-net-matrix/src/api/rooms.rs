//! Room endpoints: sync, history, sends, redactions, read markers, typing and room state.

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

use chirper_bridge::Result;
use chirper_bridge::ids::random_hex;

use super::wire::{Messages, Sent, SyncResponse};
use super::{Api, Body, CLIENT, check, parse};

/// Everything outside the unreserved set is escaped in a path segment or a query value.
const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// Percent-encode one path segment or query value (room ids contain `!` and `:`).
pub fn segment(value: &str) -> String {
    utf8_percent_encode(value, SEGMENT).to_string()
}

/// How long one long-poll waits for news, in milliseconds.
pub const SYNC_TIMEOUT_MS: u64 = 30_000;
/// How long a typing notice lasts on the homeserver, in milliseconds.
const TYPING_TIMEOUT_MS: u64 = 30_000;

/// A fresh transaction id for an idempotent PUT.
pub fn txn_id() -> String {
    format!("chirper{}", random_hex(12))
}

impl Api {
    /// `GET /sync`. Without `since` this is the initial sync. `filter` is inline JSON.
    pub async fn sync(
        &self,
        since: Option<&str>,
        timeout_ms: u64,
        filter: &str,
    ) -> Result<SyncResponse> {
        let mut path = format!(
            "{CLIENT}/sync?timeout={timeout_ms}&filter={}",
            segment(filter)
        );
        if let Some(since) = since {
            path.push_str("&since=");
            path.push_str(&segment(since));
        }
        self.json(Method::GET, &path, Body::Empty).await
    }

    /// One page of history, newest first, from the token `from`.
    pub async fn messages(&self, room: &str, from: &str, limit: usize) -> Result<Messages> {
        let path = format!(
            "{CLIENT}/rooms/{}/messages?dir=b&limit={}&from={}",
            segment(room),
            limit.clamp(1, 100),
            segment(from)
        );
        self.json(Method::GET, &path, Body::Empty).await
    }

    /// Send an event of `kind` and return its event id. The transaction id makes a retry of the
    /// same send land as one event.
    pub async fn send_event(
        &self,
        room: &str,
        kind: &str,
        txn: &str,
        content: Value,
    ) -> Result<String> {
        let path = format!(
            "{CLIENT}/rooms/{}/send/{}/{}",
            segment(room),
            segment(kind),
            segment(txn)
        );
        let sent: Sent = self.json(Method::PUT, &path, Body::Json(content)).await?;
        Ok(sent.event_id)
    }

    /// Redact an event and return the redaction's event id.
    pub async fn redact(&self, room: &str, event: &str, txn: &str) -> Result<String> {
        let path = format!(
            "{CLIENT}/rooms/{}/redact/{}/{}",
            segment(room),
            segment(event),
            segment(txn)
        );
        let sent: Sent = self.json(Method::PUT, &path, Body::Json(json!({}))).await?;
        Ok(sent.event_id)
    }

    /// Move the user's read marker and read receipt to `event`.
    pub async fn read_markers(&self, room: &str, event: &str) -> Result<()> {
        let path = format!("{CLIENT}/rooms/{}/read_markers", segment(room));
        let body = json!({ "m.fully_read": event, "m.read": event });
        self.empty(Method::POST, &path, Body::Json(body)).await
    }

    /// Tell the room whether the user is typing.
    pub async fn typing(&self, room: &str, user: &str, typing: bool) -> Result<()> {
        let path = format!("{CLIENT}/rooms/{}/typing/{}", segment(room), segment(user));
        let body = if typing {
            json!({ "typing": true, "timeout": TYPING_TIMEOUT_MS })
        } else {
            json!({ "typing": false })
        };
        self.empty(Method::PUT, &path, Body::Json(body)).await
    }

    /// The content of a state event, or `None` when the room has no such state.
    pub async fn room_state(&self, room: &str, kind: &str) -> Result<Option<Value>> {
        let path = format!("{CLIENT}/rooms/{}/state/{}", segment(room), segment(kind));
        let reply = self.request(Method::GET, &path, Body::Empty).await?;
        if reply.status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        check(&reply)?;
        parse(&reply.body).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_ids_are_escaped_in_paths() {
        assert_eq!(segment("!abc:matrix.org"), "%21abc%3Amatrix.org");
        assert_eq!(segment("$ev/ent"), "%24ev%2Fent");
        assert_eq!(segment("plain-text_1.x~"), "plain-text_1.x~");
    }

    #[test]
    fn transaction_ids_are_distinct() {
        let (a, b) = (txn_id(), txn_id());
        assert!(a.starts_with("chirper"));
        assert_ne!(a, b);
    }
}
