//! The JSON envelope of a web realtime frame: `{"request_id": n?, "payload": "<base64>"}`.
//!
//! Reference: `IGFrame` in `pkg/instameow/socket.go` (AGPL-3.0, mautrix-meta). Go's `[]byte` JSON
//! encoding is standard base64, and `request_id` is absent on pushes.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chirper_bridge::Error;
use serde::Deserialize;

/// One decoded web frame: the request it answers (for responses) and its protobuf payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebFrame {
    pub request_id: Option<i64>,
    pub payload: Vec<u8>,
}

#[derive(Deserialize)]
struct Envelope {
    #[serde(default)]
    request_id: Option<i64>,
    #[serde(default)]
    payload: String,
}

/// Decode a web frame's JSON envelope.
pub fn decode(data: &[u8]) -> Result<WebFrame, Error> {
    let envelope: Envelope = serde_json::from_slice(data)
        .map_err(|err| Error::Protocol(format!("frame envelope is not JSON: {err}")))?;
    let payload = STANDARD
        .decode(envelope.payload.as_bytes())
        .map_err(|_| Error::Protocol("frame payload is not base64".to_owned()))?;
    Ok(WebFrame {
        request_id: envelope.request_id,
        payload,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_push_frame_has_no_request_id_and_base64_payload() {
        let frame = decode(br#"{"payload":"aGk="}"#).expect("decodes");
        assert_eq!(frame.request_id, None);
        assert_eq!(frame.payload, b"hi");
    }

    #[test]
    fn a_response_frame_keeps_its_request_id() {
        let frame = decode(br#"{"request_id":4,"payload":""}"#).expect("decodes");
        assert_eq!(frame.request_id, Some(4));
        assert!(frame.payload.is_empty());
    }

    #[test]
    fn bad_json_and_bad_base64_are_protocol_errors() {
        assert!(matches!(decode(b"{"), Err(Error::Protocol(_))));
        assert!(matches!(
            decode(br#"{"payload":"!!"}"#),
            Err(Error::Protocol(_))
        ));
    }
}
