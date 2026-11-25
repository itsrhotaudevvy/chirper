//! The GraphQL requests of Instagram's web client: persisted queries and mutations sent as form
//! posts, with their session tokens and their variables.
//!
//! The document table, the form fields and the variable shapes are the reference's
//! `pkg/messagix/graphql/docs.go`, `pkg/messagix/httpclient/graphql.go` and `http.go`, and
//! `pkg/instameow/slidetypes/requests.go` (AGPL-3.0, mautrix-meta).

use std::collections::BTreeMap;

use chirper_bridge::Error;
use serde::Serialize;
use serde_json::{Value, json};

/// A persisted GraphQL document the driver sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Doc {
    /// The friendly name, which is also the `fb_api_req_friendly_name` the server checks.
    pub friendly_name: &'static str,
    pub doc_id: &'static str,
}

pub const INBOX: Doc = Doc {
    friendly_name: "PolarisDirectInboxQuery",
    doc_id: "27262915580045003",
};
pub const MESSAGE_LIST: Doc = Doc {
    friendly_name: "IGDMessageListOffMsysQuery",
    doc_id: "27502152406082940",
};
pub const TEXT_SEND: Doc = Doc {
    friendly_name: "IGDirectTextSendMutation",
    doc_id: "26911679871773184",
};
pub const EDIT_MESSAGE: Doc = Doc {
    friendly_name: "IGDirectEditMessageMutation",
    doc_id: "32480262318254796",
};
pub const UNSEND_MESSAGE: Doc = Doc {
    friendly_name: "IGDMessageUnsendDialogOffMsysMutation",
    doc_id: "26948700068153789",
};
pub const REACTION_SEND: Doc = Doc {
    friendly_name: "IGDirectReactionSendMutation",
    doc_id: "24374451552236906",
};
pub const MARK_READ: Doc = Doc {
    friendly_name: "useIGDMarkThreadAsReadMutation",
    doc_id: "27356881703909995",
};

/// The session values of the bootstrap page that every GraphQL form carries.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tokens {
    /// The account id of the requests (`__user`).
    pub user_id: String,
    /// The `lsd` token (`LSD.token`).
    pub lsd: String,
    /// The `fb_dtsg` token (`DTSGInitData.token`).
    pub dtsg: String,
    pub spin_r: i64,
    pub spin_t: i64,
    pub spin_b: String,
    pub haste_session: String,
    pub hsi: String,
    pub pr: f64,
    pub connection_class: String,
}

impl Tokens {
    /// Read the tokens from the configs of a bootstrap page.
    pub fn from_configs(configs: &BTreeMap<String, Value>, user_id: &str) -> Self {
        let field = |name: &str, key: &str| {
            configs
                .get(name)
                .and_then(|value| value.get(key))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let site = configs.get("SiteData");
        let number = |key: &str| {
            site.and_then(|value| value.get(key))
                .and_then(Value::as_i64)
                .unwrap_or(0)
        };
        Self {
            user_id: user_id.to_owned(),
            lsd: field("LSD", "token"),
            dtsg: field("DTSGInitData", "token"),
            spin_r: number("__spin_r"),
            spin_t: number("__spin_t"),
            spin_b: site
                .and_then(|value| value.get("__spin_b"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            haste_session: site
                .and_then(|value| value.get("haste_session"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            hsi: site
                .and_then(|value| value.get("hsi"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            pr: site
                .and_then(|value| value.get("pr"))
                .and_then(Value::as_f64)
                .unwrap_or(1.0),
            connection_class: field("WebConnectionClassServerGuess", "connectionClass"),
        }
    }
}

/// Encode one GraphQL call as the form body the server expects.
///
/// `req` is the request counter of the session, written in base 36 as the reference does.
pub fn form_body(doc: Doc, variables: &Value, tokens: &Tokens, req: u64) -> String {
    let mut fields: Vec<(&str, String)> = vec![
        ("av", tokens.user_id.clone()),
        ("__user", tokens.user_id.clone()),
        ("__a", "1".to_owned()),
        ("__req", to_base36(req)),
        ("__hs", tokens.haste_session.clone()),
        ("dpr", format!("{}", tokens.pr)),
        ("__ccg", tokens.connection_class.clone()),
        ("__rev", tokens.spin_r.to_string()),
        ("__hsi", tokens.hsi.clone()),
        ("fb_dtsg", tokens.dtsg.clone()),
        ("lsd", tokens.lsd.clone()),
        ("__spin_r", tokens.spin_r.to_string()),
        ("__spin_b", tokens.spin_b.clone()),
        ("__spin_t", tokens.spin_t.to_string()),
        ("fb_api_caller_class", "RelayModern".to_owned()),
        ("fb_api_req_friendly_name", doc.friendly_name.to_owned()),
        ("variables", variables.to_string()),
        ("server_timestamps", "true".to_owned()),
        ("doc_id", doc.doc_id.to_owned()),
        ("d", "www".to_owned()),
        ("__jssesw", "1".to_owned()),
    ];
    fields.retain(|(_, value)| !value.is_empty());
    fields
        .iter()
        .map(|(name, value)| format!("{}={}", encode(name), encode(value)))
        .collect::<Vec<_>>()
        .join("&")
}

fn to_base36(mut value: u64) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if value == 0 {
        return "0".to_owned();
    }
    let mut out = Vec::new();
    while value > 0 {
        out.push(DIGITS[(value % 36) as usize]);
        value /= 36;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// `application/x-www-form-urlencoded` encoding of one component.
pub fn encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(byte));
            }
            b' ' => out.push('+'),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// The `data` of a GraphQL response. Errors without data are protocol errors, except the error
/// codes the reference maps to a reload of the page, which the caller decides on.
pub fn data(body: &[u8]) -> Result<Value, Error> {
    let value: Value = serde_json::from_slice(body)
        .map_err(|err| Error::Protocol(format!("GraphQL response is not JSON: {err}")))?;
    match value.get("data") {
        Some(data) if !data.is_null() => Ok(data.clone()),
        _ => {
            let summary = value
                .get("errorSummary")
                .or_else(|| value.get("error_summary"))
                .and_then(Value::as_str)
                .unwrap_or("no data");
            Err(Error::Protocol(format!(
                "GraphQL request failed: {summary}"
            )))
        }
    }
}

/// `SensitiveString`: a text the server must not log, sent under its own key.
#[derive(Serialize)]
struct SensitiveString {
    sensitive_string_value: String,
}

/// Variables of `IGDirectTextSendMutation` (`SendTextRequest`).
pub fn send_text_variables(
    thread_igid: &str,
    offline_threading_id: &str,
    text: &str,
    reply_to: Option<&str>,
) -> Value {
    json!({
        "ig_thread_igid": thread_igid,
        "offline_threading_id": offline_threading_id,
        "recipient_igids": [],
        "replied_to_client_context": null,
        "replied_to_item_id": null,
        "reply_to_message_id": reply_to,
        "sampled": null,
        "text": SensitiveString { sensitive_string_value: text.to_owned() },
        "mentions": [],
        "mentioned_user_ids": [],
        "commands": [],
        "forwarded_from_thread_id": null,
        "is_forwarded_from_own_message": null,
        "send_attribution": null,
    })
}

/// Variables of `IGDirectEditMessageMutation` (`EditMessageRequest`).
pub fn edit_variables(
    thread_igid: &str,
    message_id: &str,
    text: &str,
    offline_threading_id: &str,
) -> Value {
    json!({
        "thread_id": thread_igid,
        "target_item_id": message_id,
        "body": SensitiveString { sensitive_string_value: text.to_owned() },
        "offline_threading_id": offline_threading_id,
        "target_message_id": message_id,
    })
}

/// Variables of `IGDMessageUnsendDialogOffMsysMutation` (`UnsendMessageRequest`).
pub fn unsend_variables(message_id: &str) -> Value {
    json!({
        "message_id": message_id,
        "send_data": {},
    })
}

/// Variables of `IGDirectReactionSendMutation` (`CreateReactionRequest`).
pub fn reaction_variables(thread_igid: &str, message_id: &str, emoji: &str, added: bool) -> Value {
    json!({
        "input": {
            "emoji": emoji,
            "item_id": message_id,
            "message_id": message_id,
            "reaction_status": if added { "created" } else { "deleted" },
            "thread_id": thread_igid,
        }
    })
}

/// Variables of `IGDMessageListOffMsysQuery` (`PaginateMessagesRequest`): a page of a thread's
/// messages before the server cursor `before`, or the newest page when `before` is `None`.
pub fn message_list_variables(thread_igid: &str, page_size: usize, before: Option<&str>) -> Value {
    json!({
        "id": thread_igid,
        "first": page_size,
        "after": null,
        "before": before,
        "last": null,
        "newer_than_message_id": null,
        "older_than_message_id": null,
        "__relay_internal__pv__IGDInitialMessagePageCountrelayprovider": page_size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_form_names_the_document_and_carries_the_tokens() {
        let tokens = Tokens {
            user_id: "5551".to_owned(),
            lsd: "lsd-token".to_owned(),
            dtsg: "dtsg".to_owned(),
            spin_r: 1_030_000,
            ..Tokens::default()
        };
        let body = form_body(TEXT_SEND, &json!({"a": 1}), &tokens, 36);
        assert!(body.contains("fb_api_req_friendly_name=IGDirectTextSendMutation"));
        assert!(body.contains("doc_id=26911679871773184"));
        assert!(body.contains("lsd=lsd-token"));
        assert!(body.contains("fb_dtsg=dtsg"));
        assert!(
            body.contains("__req=10"),
            "36 is written as base 36, got {body}"
        );
        assert!(body.contains("variables=%7B%22a%22%3A1%7D"));
        assert!(!body.contains("__ccg="), "empty fields are left out");
    }

    #[test]
    fn base36_and_form_encoding_follow_the_standard() {
        assert_eq!(to_base36(0), "0");
        assert_eq!(to_base36(35), "z");
        assert_eq!(to_base36(36), "10");
        assert_eq!(encode("a b/é"), "a+b%2F%C3%A9");
    }

    #[test]
    fn a_text_send_carries_the_request_fields_of_the_reference() {
        let variables = send_text_variables("igid-1", "otid-9", "hi there", Some("mid.1"));
        assert_eq!(variables["ig_thread_igid"], "igid-1");
        assert_eq!(variables["offline_threading_id"], "otid-9");
        assert_eq!(variables["text"]["sensitive_string_value"], "hi there");
        assert_eq!(variables["reply_to_message_id"], "mid.1");
        assert_eq!(variables["recipient_igids"], json!([]));
    }

    #[test]
    fn reactions_use_the_reference_status_words() {
        let added = reaction_variables("igid-1", "mid.1", "👍", true);
        assert_eq!(added["input"]["reaction_status"], "created");
        let removed = reaction_variables("igid-1", "mid.1", "👍", false);
        assert_eq!(removed["input"]["reaction_status"], "deleted");
    }

    #[test]
    fn a_response_without_data_is_a_protocol_error() {
        assert_eq!(data(br#"{"data":{"x":1}}"#).expect("data"), json!({"x": 1}));
        assert!(matches!(
            data(br#"{"errorSummary":"nope"}"#),
            Err(Error::Protocol(message)) if message.contains("nope")
        ));
        assert!(matches!(data(b"<html>"), Err(Error::Protocol(_))));
    }

    #[test]
    fn tokens_come_from_the_bootstrap_configs() {
        let configs: BTreeMap<String, Value> = BTreeMap::from([
            ("LSD".to_owned(), json!({"token": "lsd-1"})),
            ("DTSGInitData".to_owned(), json!({"token": "dtsg-1"})),
            (
                "SiteData".to_owned(),
                json!({"__spin_r": 7, "__spin_t": 8, "__spin_b": "trunk", "pr": 2.0}),
            ),
        ]);
        let tokens = Tokens::from_configs(&configs, "5551");
        assert_eq!(tokens.user_id, "5551");
        assert_eq!(tokens.lsd, "lsd-1");
        assert_eq!(tokens.dtsg, "dtsg-1");
        assert_eq!(tokens.spin_r, 7);
        assert_eq!(tokens.pr, 2.0);
    }
}
