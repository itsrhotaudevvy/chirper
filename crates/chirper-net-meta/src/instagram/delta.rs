//! Instagram's slide deltas: the JSON inside a mailbox operation, and their conversion to events.
//!
//! The field names and the `__typename` dispatch are the reference's `pkg/instameow/slidetypes/
//! event.go`, `message.go`, `thread.go` and `user.go` (AGPL-3.0, mautrix-meta). Only the deltas the
//! driver turns into events are typed; the others are counted and skipped.

use std::collections::{BTreeMap, HashMap};

use chirper_bridge::model::{Content, Reaction, RemoteEventRef, RemoteMessage, RemoteUser};
use chirper_bridge::{Error, Event};
use serde::Deserialize;
use serde_json::Value;

/// Parse the `[{"data": {"slide_delta_processor": [...]}}]` list of one mailbox operation.
pub fn parse_list(json: &str) -> Result<Vec<Delta>, Error> {
    #[derive(Deserialize)]
    struct Wrapper {
        data: Data,
    }
    #[derive(Deserialize)]
    struct Data {
        #[serde(default)]
        slide_delta_processor: Vec<Value>,
    }
    let wrappers: Vec<Wrapper> = serde_json::from_str(json)
        .map_err(|err| Error::Protocol(format!("delta list is not JSON: {err}")))?;
    let mut out = Vec::new();
    for wrapper in wrappers {
        for raw in wrapper.data.slide_delta_processor {
            out.push(Delta::from_value(raw)?);
        }
    }
    Ok(out)
}

/// One delta: its sequence number, the thread it concerns and what it says.
#[derive(Clone, Debug, PartialEq)]
pub struct Delta {
    pub seq_id: i64,
    /// The thread's Instagram id (the `thread_fbid` of the delta, see [`super::session`]).
    pub thread_igid: String,
    pub kind: DeltaKind,
}

/// What a delta says, for the kinds the driver acts on.
#[derive(Clone, Debug, PartialEq)]
pub enum DeltaKind {
    NewMessage(Message),
    AdminMessage(Message),
    CreateReaction {
        message_id: String,
        emoji: String,
        sender: i64,
        timestamp_ms: i64,
    },
    DeleteReaction {
        message_id: String,
        emoji: String,
        sender: i64,
    },
    EditMessage {
        message_id: String,
        text: String,
    },
    DeleteMessage {
        message_id: String,
    },
    ReadReceipt {
        participant: i64,
        watermark_ms: i64,
    },
    DeleteThread,
    /// A delta type the driver does not act on, by its `__typename`.
    Other(String),
}

impl Delta {
    fn from_value(raw: Value) -> Result<Self, Error> {
        let typename = text(&raw, "__typename");
        let seq_id = number(&raw, "uq_seq_id");
        let thread_igid = text(&raw, "thread_fbid");
        let kind = match typename.as_str() {
            "SlideUQPPNewMessage" | "SlideUQPPNewRavenMessage" | "SlideUQPPNewGenieMessage" => {
                DeltaKind::NewMessage(Message::from_value(&raw["message"])?)
            }
            "SlideUQPPAdminTextMessage" => {
                DeltaKind::AdminMessage(Message::from_value(&raw["message"])?)
            }
            "SlideUQPPCreateReaction" => {
                let reaction = &raw["reaction"];
                DeltaKind::CreateReaction {
                    message_id: text(&raw, "message_id"),
                    emoji: text(reaction, "reaction"),
                    sender: number(reaction, "sender_fbid"),
                    timestamp_ms: number(reaction, "reaction_timestamp_ms"),
                }
            }
            "SlideUQPPDeleteReaction" => DeltaKind::DeleteReaction {
                message_id: text(&raw, "message_id"),
                emoji: text(&raw["reaction"], "reaction"),
                sender: number(&raw["reaction"], "sender_fbid"),
            },
            "SlideUQPPEditMessage" => DeltaKind::EditMessage {
                message_id: text(&raw, "message_id"),
                text: text(&raw, "text_body"),
            },
            "SlideUQPPDeleteMessage" => DeltaKind::DeleteMessage {
                message_id: text(&raw, "message_id"),
            },
            "SlideUQPPReadReceipt" => DeltaKind::ReadReceipt {
                participant: number(&raw["read_receipt"], "participant_fbid"),
                watermark_ms: number(&raw["read_receipt"], "watermark_timestamp_ms"),
            },
            "SlideUQPPDeleteThread" => DeltaKind::DeleteThread,
            _ => DeltaKind::Other(typename),
        };
        Ok(Self {
            seq_id,
            thread_igid,
            kind,
        })
    }
}

/// A message as the delta carries it.
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    /// The message's `id`, the remote id the Go bridge used.
    pub id: String,
    pub message_id: String,
    pub sender: i64,
    pub timestamp_ms: i64,
    pub text: String,
    pub replied_to: String,
    pub sender_name: String,
}

impl Message {
    /// Read a message object (a delta's message or a page node).
    pub fn from_value(value: &Value) -> Result<Self, Error> {
        if value.is_null() {
            return Err(Error::Protocol("a message delta has no message".to_owned()));
        }
        let content_text = text(&value["content"], "text_body");
        let body = if content_text.is_empty() {
            text(value, "text_body")
        } else {
            content_text
        };
        let id = text_or(value, "id", "message_id");
        Ok(Self {
            message_id: text(value, "message_id"),
            id,
            sender: number(value, "sender_fbid"),
            timestamp_ms: number(value, "timestamp_ms"),
            text: body,
            replied_to: text(value, "replied_to_message_id"),
            sender_name: text(&value["sender"], "name"),
        })
    }
}

fn text(value: &Value, key: &str) -> String {
    match &value[key] {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => String::new(),
    }
}

fn text_or(value: &Value, first: &str, second: &str) -> String {
    let first = text(value, first);
    if first.is_empty() {
        text(value, second)
    } else {
        first
    }
}

/// Integers arrive as quoted strings or as numbers; anything else is zero.
fn number(value: &Value, key: &str) -> i64 {
    match &value[key] {
        Value::String(text) => text.parse().unwrap_or(0),
        Value::Number(number) => number.as_i64().unwrap_or(0),
        _ => 0,
    }
}

/// The reactions of one emoji on one message: how many reacted, whether the account is one of them,
/// and who they are.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub count: i64,
    pub from_me: bool,
    pub reactors: Vec<i64>,
}

/// What the driver knows about the chats it has seen: the Instagram id of each thread and its FB
/// thread key, and the latest messages per chat (for read receipts).
#[derive(Debug, Default)]
pub struct Threads {
    pub key_by_igid: HashMap<String, i64>,
    pub igid_by_key: HashMap<i64, String>,
    pub recent: HashMap<i64, Vec<(i64, String)>>,
    /// The reaction set of each message, per chat: emoji to (count, reacted by me, reactors).
    pub reactions: HashMap<(i64, String), BTreeMap<String, Tally>>,
}

const RECENT: usize = 200;

/// Convert one delta into the events it implies. `me` is the logged-in account's FB id.
pub fn events(delta: &Delta, threads: &mut Threads, me: i64) -> Vec<Event> {
    let Some(&chat) = threads.key_by_igid.get(&delta.thread_igid) else {
        return Vec::new();
    };
    let portal = crate::ids::portal(chat);
    match &delta.kind {
        DeltaKind::NewMessage(message) | DeltaKind::AdminMessage(message) => {
            let remote = crate::ids::message(&message.id);
            threads
                .recent
                .entry(chat)
                .or_default()
                .push((message.timestamp_ms, remote.clone()));
            trim(threads.recent.entry(chat).or_default());
            vec![Event::Message(RemoteMessage {
                portal,
                id: remote,
                part: String::new(),
                sender: RemoteUser {
                    id: crate::ids::user(message.sender),
                    display_name: message.sender_name.clone(),
                    ..RemoteUser::default()
                },
                timestamp_ms: message.timestamp_ms,
                content: Content::Text {
                    body: message.text.clone(),
                    formatted: None,
                },
                reply_to: (!message.replied_to.is_empty())
                    .then(|| crate::ids::message(&message.replied_to)),
                edit_of: None,
                live: true,
                from_me: message.sender == me,
            })]
        }
        DeltaKind::EditMessage { message_id, text } => vec![Event::Message(RemoteMessage {
            portal,
            id: String::new(),
            part: String::new(),
            sender: RemoteUser::default(),
            timestamp_ms: 0,
            content: Content::Text {
                body: text.clone(),
                formatted: None,
            },
            reply_to: None,
            edit_of: Some(crate::ids::message(message_id)),
            live: true,
            from_me: false,
        })],
        DeltaKind::DeleteMessage { message_id } => vec![Event::Redact {
            portal,
            event: RemoteEventRef::new(crate::ids::message(message_id)),
        }],
        DeltaKind::CreateReaction {
            message_id,
            emoji,
            sender,
            ..
        } => {
            let reactions = threads
                .reactions
                .entry((chat, message_id.clone()))
                .or_default();
            let entry = reactions.entry(emoji.clone()).or_default();
            if !entry.reactors.contains(sender) {
                entry.reactors.push(*sender);
                entry.count += 1;
            }
            entry.from_me |= *sender == me;
            reaction_event(portal, message_id, threads, chat)
        }
        DeltaKind::DeleteReaction {
            message_id,
            emoji,
            sender,
        } => {
            if let Some(reactions) = threads.reactions.get_mut(&(chat, message_id.clone())) {
                if let Some(entry) = reactions.get_mut(emoji) {
                    entry.reactors.retain(|reactor| reactor != sender);
                    entry.count = entry.reactors.len() as i64;
                    entry.from_me = entry.reactors.contains(&me);
                }
                reactions.retain(|_, entry| entry.count > 0);
            }
            reaction_event(portal, message_id, threads, chat)
        }
        DeltaKind::ReadReceipt {
            participant,
            watermark_ms,
        } => {
            let target = threads
                .recent
                .get(&chat)
                .and_then(|recent| recent.iter().rev().find(|(ts, _)| ts <= watermark_ms))
                .map(|(_, id)| id.clone());
            match target {
                Some(target) => vec![Event::ReadReceipt {
                    portal,
                    user: RemoteUser {
                        id: crate::ids::user(*participant),
                        ..RemoteUser::default()
                    },
                    event: RemoteEventRef::new(target),
                }],
                None => Vec::new(),
            }
        }
        DeltaKind::DeleteThread => vec![Event::ChatRemoved(portal)],
        DeltaKind::Other(_) => Vec::new(),
    }
}

/// A message of a chat as the event the runtime stores. `live` is false for history.
pub fn remote_message(
    portal: chirper_bridge::model::PortalRef,
    message: &Message,
    me: i64,
    live: bool,
) -> RemoteMessage {
    RemoteMessage {
        portal,
        id: crate::ids::message(&message.id),
        part: String::new(),
        sender: RemoteUser {
            id: crate::ids::user(message.sender),
            display_name: message.sender_name.clone(),
            ..RemoteUser::default()
        },
        timestamp_ms: message.timestamp_ms,
        content: Content::Text {
            body: message.text.clone(),
            formatted: None,
        },
        reply_to: (!message.replied_to.is_empty())
            .then(|| crate::ids::message(&message.replied_to)),
        edit_of: None,
        live,
        from_me: message.sender == me,
    }
}

fn reaction_event(
    portal: chirper_bridge::model::PortalRef,
    message_id: &str,
    threads: &Threads,
    chat: i64,
) -> Vec<Event> {
    let reactions: Vec<Reaction> = threads
        .reactions
        .get(&(chat, message_id.to_owned()))
        .map(|set| {
            set.iter()
                .map(|(emoji, tally)| Reaction {
                    key: emoji.clone(),
                    count: tally.count,
                    from_me: tally.from_me,
                    senders: Vec::new(),
                })
                .collect()
        })
        .unwrap_or_default();
    vec![Event::Reactions {
        portal,
        target: RemoteEventRef::new(crate::ids::message(message_id)),
        reactions,
    }]
}

fn trim(recent: &mut Vec<(i64, String)>) {
    if recent.len() > RECENT {
        let excess = recent.len() - RECENT;
        recent.drain(..excess);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A delta list of the shape the reference's `DeltaWrapper` reads.
    const LIST: &str = r#"[{"data":{"slide_delta_processor":[
        {"__typename":"SlideUQPPNewMessage","uq_seq_id":"10","thread_fbid":"igid-1",
         "thread_fbid_extra":null,
         "message":{"id":"mid.1","message_id":"mid.1","sender_fbid":"555","timestamp_ms":"1700000000000",
                    "content":{"__typename":"SlideMessageText","text_body":"hello"},
                    "sender":{"name":"Ada","id":"555"}}},
        {"__typename":"SlideUQPPCreateReaction","uq_seq_id":"11","thread_fbid":"igid-1",
         "message_id":"mid.1","reaction":{"reaction":"👍","sender_fbid":"777","reaction_timestamp_ms":"1700000000500"}},
        {"__typename":"SlideUQPPEditMessage","uq_seq_id":"12","thread_fbid":"igid-1","message_id":"mid.1","text_body":"edited"},
        {"__typename":"SlideUQPPNotYetImplementedMutation","uq_seq_id":"13","thread_fbid":"igid-1"}
    ]}}]"#;

    fn threads() -> Threads {
        let mut threads = Threads::default();
        threads.key_by_igid.insert("igid-1".to_owned(), 146);
        threads
    }

    #[test]
    fn the_delta_list_parses_into_typed_kinds() {
        let deltas = parse_list(LIST).expect("parses");
        assert_eq!(deltas.len(), 4);
        assert_eq!(deltas[0].seq_id, 10);
        let DeltaKind::NewMessage(message) = &deltas[0].kind else {
            panic!("expected a message");
        };
        assert_eq!(message.id, "mid.1");
        assert_eq!(message.text, "hello");
        assert_eq!(message.sender, 555);
        assert_eq!(message.sender_name, "Ada");
        assert_eq!(message.timestamp_ms, 1_700_000_000_000);
        assert_eq!(
            deltas[3].kind,
            DeltaKind::Other("SlideUQPPNotYetImplementedMutation".to_owned())
        );
    }

    #[test]
    fn a_message_becomes_a_live_event_on_its_chat() {
        let deltas = parse_list(LIST).expect("parses");
        let mut threads = threads();
        let events = events(&deltas[0], &mut threads, 42);
        let [Event::Message(message)] = events.as_slice() else {
            panic!("expected one message event");
        };
        assert_eq!(message.portal.id, "146");
        assert_eq!(message.id, "fb:mid.1");
        assert!(message.live && !message.from_me);
        assert_eq!(message.content.body(), "hello");
    }

    #[test]
    fn reactions_are_sent_as_the_full_set_and_edits_name_their_target() {
        let deltas = parse_list(LIST).expect("parses");
        let mut threads = threads();
        let reaction = events(&deltas[1], &mut threads, 42);
        let [
            Event::Reactions {
                reactions, target, ..
            },
        ] = reaction.as_slice()
        else {
            panic!("expected reactions");
        };
        assert_eq!(target.id, "fb:mid.1");
        assert_eq!(reactions.len(), 1);
        assert_eq!(reactions[0].count, 1);
        assert!(!reactions[0].from_me);
        let edit = events(&deltas[2], &mut threads, 42);
        let [Event::Message(edited)] = edit.as_slice() else {
            panic!("expected an edit");
        };
        assert_eq!(edited.edit_of.as_deref(), Some("fb:mid.1"));
    }

    #[test]
    fn a_thread_the_driver_has_not_seen_produces_nothing() {
        let deltas = parse_list(LIST).expect("parses");
        let mut threads = Threads::default();
        assert!(events(&deltas[0], &mut threads, 42).is_empty());
    }

    #[test]
    fn a_malformed_list_is_a_protocol_error() {
        assert!(matches!(parse_list("{"), Err(Error::Protocol(_))));
        assert!(matches!(
            parse_list(
                r#"[{"data":{"slide_delta_processor":[{"__typename":"SlideUQPPNewMessage"}]}}]"#
            ),
            Err(Error::Protocol(_))
        ));
    }
}
