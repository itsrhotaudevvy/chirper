//! Timeline events to the bridge model: messages (text, media, locations, edits, replies),
//! member changes, reactions and redactions. Encrypted events go through the [`Encryption`] seam
//! first; without a key they become an `Unsupported` message.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::Value;

use chirper_bridge::{Content, MediaInfo, Member, RemoteMessage, RemoteUser};

use crate::api::Api;
use crate::api::media::MAX_MEDIA_BYTES;
use crate::api::wire::Event;
use crate::encryption::Encryption;
use crate::html;
use crate::ids;
use crate::index::ReactionEntry;

/// What an encrypted event shows until end-to-end encryption exists.
pub const ENCRYPTED: &str = "Encrypted message — end-to-end encryption arrives in the next step";
/// What an encrypted attachment shows until end-to-end encryption exists.
const ENCRYPTED_FILE: &str =
    "Encrypted attachment — end-to-end encryption arrives in the next step";
/// The HTML format a `formatted_body` must declare (or omit, which the spec allows).
const HTML_FORMAT: &str = "org.matrix.custom.html";

/// The room an event belongs to, and what converting it needs.
pub struct Context<'a> {
    pub api: &'a Api,
    pub room: &'a str,
    pub me: &'a str,
    /// Display names known for users in this room, by MXID.
    pub names: &'a BTreeMap<String, String>,
    pub crypto: &'a dyn Encryption,
    /// True for a message that arrived in real time, false for history.
    pub live: bool,
}

/// The outcome of one event.
#[derive(Debug)]
pub enum Converted {
    Message(Box<RemoteMessage>),
    Member { member: Member },
    Reaction { event: String, entry: ReactionEntry },
    Redaction(String),
    Skip,
}

/// Convert one timeline event of a room.
pub async fn convert(cx: &Context<'_>, event: &Event) -> Converted {
    if event.is_redacted() {
        return match event.event_id.as_deref() {
            Some(id) => Converted::Redaction(id.to_owned()),
            None => Converted::Skip,
        };
    }
    if event.kind == "m.room.encrypted" {
        return match cx.crypto.decrypt(cx.room, event) {
            Some(clear) => clear_event(cx, &clear).await,
            None => {
                let content = Content::Unsupported {
                    body: ENCRYPTED.to_owned(),
                };
                message(cx, event, content, reply_target(&event.content), None)
            }
        };
    }
    clear_event(cx, event).await
}

async fn clear_event(cx: &Context<'_>, event: &Event) -> Converted {
    match event.kind.as_str() {
        "m.room.message" => message_event(cx, event).await,
        "m.sticker" => {
            let content = media_content(cx.api, "m.sticker", &event.content).await;
            message(cx, event, content, reply_target(&event.content), None)
        }
        "m.reaction" => reaction(event),
        "m.room.redaction" => match event.redacted_target() {
            Some(target) => Converted::Redaction(target.to_owned()),
            None => Converted::Skip,
        },
        "m.room.member" => member(cx, event),
        _ => Converted::Skip,
    }
}

async fn message_event(cx: &Context<'_>, event: &Event) -> Converted {
    let relates = event.content.get("m.relates_to");
    if str_at(relates, "rel_type") == Some("m.replace") {
        let Some(target) = str_at(relates, "event_id") else {
            return Converted::Skip;
        };
        let Some(new) = event.content.get("m.new_content") else {
            return Converted::Skip;
        };
        let content = content_of(cx.api, new, false).await;
        return message(cx, event, content, None, Some(target.to_owned()));
    }
    let reply = reply_target(&event.content);
    let content = content_of(cx.api, &event.content, reply.is_some()).await;
    message(cx, event, content, reply, None)
}

/// The content of a message body, by its `msgtype`. `reply` strips the quoted fallback.
async fn content_of(api: &Api, value: &Value, reply: bool) -> Content {
    let msgtype = str_at(Some(value), "msgtype").unwrap_or_default();
    match msgtype {
        "m.text" => text_content(value, reply),
        "m.notice" => Content::Notice {
            body: body_of(value, reply),
        },
        "m.emote" => Content::Emote {
            body: body_of(value, reply),
        },
        "m.image" | "m.video" | "m.audio" | "m.file" => media_content(api, msgtype, value).await,
        "m.location" => Content::Location {
            body: body_of(value, false),
        },
        _ => Content::Unsupported {
            body: non_empty(body_of(value, false), "Unsupported message type"),
        },
    }
}

/// Text with its sanitised HTML, when there is HTML worth showing.
fn text_content(value: &Value, reply: bool) -> Content {
    let body = body_of(value, reply);
    let formatted = str_at(Some(value), "formatted_body")
        .filter(|_| str_at(Some(value), "format").is_none_or(|format| format == HTML_FORMAT))
        .map(html::sanitize)
        .filter(|html| !html.is_empty());
    Content::Text { body, formatted }
}

/// The body of a message. A reply's quoted fallback is removed when `reply` says there is one.
fn body_of(value: &Value, reply: bool) -> String {
    let body = str_at(Some(value), "body").unwrap_or_default();
    if reply {
        html::strip_reply_body(body).to_owned()
    } else {
        body.to_owned()
    }
}

/// Download an attachment, or describe why it cannot be shown.
async fn media_content(api: &Api, msgtype: &str, value: &Value) -> Content {
    let kind = match msgtype {
        "m.image" => "image",
        "m.video" => "video",
        "m.audio" if value.get("org.matrix.msc3245.voice").is_some() => "voice",
        "m.audio" => "audio",
        "m.sticker" => "sticker",
        _ => "file",
    };
    let Some(url) = str_at(Some(value), "url") else {
        return Content::Unsupported {
            body: ENCRYPTED_FILE.to_owned(),
        };
    };
    let body = str_at(Some(value), "body").unwrap_or_default().to_owned();
    let file_name = str_at(Some(value), "filename").unwrap_or(&body).to_owned();
    let caption = if str_at(Some(value), "filename").is_some() && body != file_name {
        body
    } else {
        String::new()
    };
    let info = value.get("info");
    let declared = info
        .and_then(|i| i.get("size"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if usize::try_from(declared).unwrap_or(usize::MAX) > MAX_MEDIA_BYTES {
        return Content::Unsupported {
            body: format!("{kind} larger than 100 MiB"),
        };
    }
    match api.download(url).await {
        Ok(data) => Content::Media {
            kind: kind.to_owned(),
            caption,
            info: MediaInfo {
                mime: str_at(info, "mimetype")
                    .unwrap_or("application/octet-stream")
                    .to_owned(),
                file_name,
                size: data.len(),
                width: int_at(info, "w"),
                height: int_at(info, "h"),
                duration_ms: int_at(info, "duration"),
                blurhash: String::new(),
            },
            data: Arc::new(data),
            thumbnail: None,
        },
        Err(err) => Content::Unsupported {
            body: format!("{kind} could not be downloaded ({err})"),
        },
    }
}

fn reaction(event: &Event) -> Converted {
    let relates = event.content.get("m.relates_to");
    let (Some(event_id), Some(target), Some(key), Some(sender)) = (
        event.event_id.clone(),
        str_at(relates, "event_id"),
        str_at(relates, "key"),
        event.sender.clone(),
    ) else {
        return Converted::Skip;
    };
    Converted::Reaction {
        event: event_id,
        entry: ReactionEntry {
            target: target.to_owned(),
            key: key.to_owned(),
            sender,
        },
    }
}

fn member(cx: &Context<'_>, event: &Event) -> Converted {
    let Some(user) = event.state_key.clone().filter(|id| !id.is_empty()) else {
        return Converted::Skip;
    };
    let membership = match str_at(Some(&event.content), "membership") {
        Some(m @ ("join" | "invite" | "ban")) => m,
        Some("leave") => "leave",
        _ => return Converted::Skip,
    };
    let display_name = str_at(Some(&event.content), "displayname")
        .map(str::to_owned)
        .or_else(|| cx.names.get(&user).cloned())
        .unwrap_or_default();
    Converted::Member {
        member: Member {
            user: RemoteUser {
                id: user,
                display_name,
                ..RemoteUser::default()
            },
            membership: membership.to_owned(),
        },
    }
}

/// Build a message of the room, or skip an event without an id.
fn message(
    cx: &Context<'_>,
    event: &Event,
    content: Content,
    reply_to: Option<String>,
    edit_of: Option<String>,
) -> Converted {
    let Some(id) = event.event_id.clone() else {
        return Converted::Skip;
    };
    let sender_id = event.sender.clone().unwrap_or_default();
    let display_name = cx.names.get(&sender_id).cloned().unwrap_or_default();
    Converted::Message(Box::new(RemoteMessage {
        portal: ids::portal(cx.room),
        id,
        part: String::new(),
        from_me: sender_id == cx.me,
        sender: RemoteUser {
            id: sender_id,
            display_name,
            ..RemoteUser::default()
        },
        timestamp_ms: event.origin_server_ts.unwrap_or(0),
        content,
        reply_to,
        edit_of,
        live: cx.live,
    }))
}

/// The event a message replies to, from its `m.in_reply_to`.
fn reply_target(content: &Value) -> Option<String> {
    let reply = content.get("m.relates_to")?.get("m.in_reply_to")?;
    reply
        .get("event_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn str_at<'a>(value: Option<&'a Value>, key: &str) -> Option<&'a str> {
    value?.get(key)?.as_str()
}

fn int_at(value: Option<&Value>, key: &str) -> i64 {
    value
        .and_then(|v| v.get(key))
        .and_then(Value::as_i64)
        .unwrap_or(0)
}

fn non_empty(text: String, fallback: &str) -> String {
    if text.is_empty() {
        fallback.to_owned()
    } else {
        text
    }
}
