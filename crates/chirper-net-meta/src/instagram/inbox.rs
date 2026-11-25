//! The inbox and message-page answers of the GraphQL API: the mailbox the realtime stream starts
//! from, and a page of one thread's history.
//!
//! Paths follow the reference's `pkg/instameow/slidetypes/mailbox.go`, `thread.go` and `responses.go`
//! (AGPL-3.0, mautrix-meta): a mailbox is `get_slide_mailbox_for_iris_subscription`, each thread sits
//! under `edges[].node.as_ig_direct_thread`, and a page under `slide_messages.edges[].node`.

use chirper_bridge::Error;
use serde_json::Value;

use super::delta::Message;

/// The mailbox: the sequence number the stream resumes from, and the threads in it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mailbox {
    pub uq_seq_id: i64,
    pub threads: Vec<Thread>,
}

/// One thread of the mailbox.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Thread {
    /// The Instagram id of the thread (the id the deltas carry).
    pub igid: String,
    /// The FB thread key (the portal id).
    pub thread_key: i64,
    pub title: String,
    pub is_group: bool,
    pub last_activity_ms: i64,
    /// The newest messages the mailbox carries for the thread, oldest first.
    pub messages: Vec<Message>,
}

/// A page of one thread's history.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MessagePage {
    /// Oldest first.
    pub messages: Vec<Message>,
    pub has_previous: bool,
    /// The cursor of the page's oldest message, for the next (older) page.
    pub start_cursor: Option<String>,
}

fn protocol(message: &str) -> Error {
    Error::Protocol(message.to_owned())
}

fn text(value: &Value, key: &str) -> String {
    match &value[key] {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => String::new(),
    }
}

fn integer(value: &Value, key: &str) -> i64 {
    match &value[key] {
        Value::String(text) => text.parse().unwrap_or(0),
        Value::Number(number) => number.as_i64().unwrap_or(0),
        _ => 0,
    }
}

/// The messages under `slide_messages`, oldest first, skipping nodes that do not parse.
fn messages_of(thread: &Value) -> Vec<Message> {
    let mut out: Vec<Message> = thread["slide_messages"]["edges"]
        .as_array()
        .map(|edges| {
            edges
                .iter()
                .filter_map(|edge| Message::from_value(&edge["node"]).ok())
                .collect()
        })
        .unwrap_or_default();
    out.sort_by_key(|message| message.timestamp_ms);
    out
}

/// Parse the answer of `PolarisDirectInboxQuery` (the `data` of the response).
pub fn parse_mailbox(data: &Value) -> Result<Mailbox, Error> {
    let mailbox = &data["get_slide_mailbox_for_iris_subscription"];
    if mailbox.is_null() {
        return Err(protocol("the answer has no mailbox"));
    }
    let uq_seq_id = integer(mailbox, "iris_inactive_subscription_uq_seq_id");
    let mut threads = Vec::new();
    for edge in mailbox["threads_by_folder"]["edges"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        let wrapped = &edge["node"];
        let info = &wrapped["as_ig_direct_thread"];
        if info.is_null() {
            continue;
        }
        let igid = {
            let id = text(info, "id");
            if id.is_empty() {
                text(wrapped, "id")
            } else {
                id
            }
        };
        threads.push(Thread {
            igid,
            thread_key: integer(info, "thread_key"),
            title: text(info, "thread_title"),
            is_group: info["is_group"].as_bool().unwrap_or(false),
            last_activity_ms: integer(info, "last_activity_timestamp_ms"),
            messages: messages_of(info),
        });
    }
    Ok(Mailbox { uq_seq_id, threads })
}

/// Parse the answer of `IGDMessageListOffMsysQuery` (the `data` of the response).
pub fn parse_message_page(data: &Value) -> Result<MessagePage, Error> {
    let thread = &data["fetch__SlideThread"]["as_ig_direct_thread"];
    if thread.is_null() {
        return Err(protocol("the answer has no thread"));
    }
    let slide = &thread["slide_messages"];
    let info = &slide["page_info"];
    let messages = messages_of(thread);
    let start_cursor = info["start_cursor"]
        .as_str()
        .filter(|cursor| !cursor.is_empty())
        .map(str::to_owned);
    Ok(MessagePage {
        messages,
        has_previous: info["has_previous_page"].as_bool().unwrap_or(false),
        start_cursor,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn node(id: &str, ts: &str, text: &str) -> Value {
        json!({"node": {
            "message_id": id, "id": id, "sender_fbid": "555", "timestamp_ms": ts,
            "content": {"__typename": "SlideMessageText", "text_body": text}
        }})
    }

    #[test]
    fn the_mailbox_lists_threads_by_their_instagram_id_with_their_fb_key() {
        let data = json!({"get_slide_mailbox_for_iris_subscription": {
            "iris_inactive_subscription_uq_seq_id": "900",
            "threads_by_folder": {"edges": [{"node": {
                "id": "wrapper-1",
                "as_ig_direct_thread": {
                    "id": "igid-1", "thread_key": "146", "thread_title": "Ada", "is_group": false,
                    "last_activity_timestamp_ms": "1700000000000",
                    "slide_messages": {"edges": [node("mid.2", "2000", "second"), node("mid.1", "1000", "first")]}
                }
            }}]}
        }});
        let mailbox = parse_mailbox(&data).expect("parses");
        assert_eq!(mailbox.uq_seq_id, 900);
        assert_eq!(mailbox.threads.len(), 1);
        let thread = &mailbox.threads[0];
        assert_eq!(thread.igid, "igid-1");
        assert_eq!(thread.thread_key, 146);
        assert_eq!(thread.title, "Ada");
        assert_eq!(
            thread
                .messages
                .iter()
                .map(|m| m.text.as_str())
                .collect::<Vec<_>>(),
            ["first", "second"]
        );
    }

    #[test]
    fn a_page_reports_its_cursor_and_whether_older_history_exists() {
        let data = json!({"fetch__SlideThread": {"as_ig_direct_thread": {
            "id": "igid-1",
            "slide_messages": {
                "edges": [node("mid.1", "1000", "old")],
                "page_info": {"has_previous_page": true, "start_cursor": "cursor-1"}
            }
        }}});
        let page = parse_message_page(&data).expect("parses");
        assert!(page.has_previous);
        assert_eq!(page.start_cursor.as_deref(), Some("cursor-1"));
        assert_eq!(page.messages[0].text, "old");
    }

    #[test]
    fn an_answer_without_its_record_is_a_protocol_error() {
        assert!(matches!(parse_mailbox(&json!({})), Err(Error::Protocol(_))));
        assert!(matches!(
            parse_message_page(&json!({})),
            Err(Error::Protocol(_))
        ));
    }
}
