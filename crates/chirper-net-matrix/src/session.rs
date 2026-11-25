//! One live connection of a Matrix login: the sync task's events, and the commands and history
//! that go over the client API. Sends into an encrypted room are refused until phase 2.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use reqwest::Method;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use chirper_bridge::model::{Ack, BackfillPage, PortalRef, RemoteUser};
use chirper_bridge::{Command, Error, Event, LoginCtx, Result, Session};

use crate::api::media::MAX_MEDIA_BYTES;
use crate::api::rooms::txn_id;
use crate::api::{Api, Body, CLIENT, Credentials, SECRET_SESSION, Store, auth};
use crate::convert::{Context, Converted, convert};
use crate::encryption::{Encryption, Plaintext};
use crate::index::{self, ReactionEntry, Shared, lock};
use crate::store;
use crate::sync::{self, Sync};

/// The session the runtime holds for one live login.
pub struct MatrixSession {
    api: Api,
    me: RemoteUser,
    events: mpsc::UnboundedReceiver<Event>,
    index: Shared,
    crypto: Arc<dyn Encryption>,
}

/// Connect a stored login: check the token, then start the sync task that feeds the session.
pub async fn connect(ctx: &LoginCtx) -> Result<Box<dyn Session>> {
    let creds = load_credentials(ctx)?;
    let api = Api::new(ctx.http.clone(), creds.clone(), Some(Store::of(ctx)));
    let who = auth::whoami(&api).await?;
    if who.user_id != creds.user_id {
        return Err(Error::Auth(
            "the stored Matrix login belongs to another account".to_owned(),
        ));
    }
    let file = store::load(&ctx.data_dir);
    let index = index::shared();
    {
        let mut shared = lock(&index);
        for (room, info) in &file.rooms {
            if let Some(batch) = &info.prev_batch {
                shared.set_prev_batch(room, batch);
            }
        }
    }
    let crypto: Arc<dyn Encryption> = Arc::new(Plaintext);
    let (tx, rx) = mpsc::unbounded_channel();
    let me = who.user_id;
    let sync = Sync {
        api: api.clone(),
        me: me.clone(),
        file,
        index: index.clone(),
        crypto: crypto.clone(),
        dir: ctx.data_dir.clone(),
    };
    tokio::spawn(sync::run(sync, tx));
    Ok(Box::new(MatrixSession {
        api,
        me: RemoteUser {
            id: me,
            ..RemoteUser::default()
        },
        events: rx,
        index,
        crypto,
    }))
}

fn load_credentials(ctx: &LoginCtx) -> Result<Credentials> {
    let secret = ctx
        .get_secret(SECRET_SESSION)?
        .ok_or_else(|| Error::Auth("no Matrix session is stored".to_owned()))?;
    serde_json::from_slice(&secret)
        .map_err(|_| Error::Auth("the stored Matrix session is unreadable".to_owned()))
}

/// A transaction id for a send: the engine's id when it gave one, so a retry lands as one event.
fn txn_of(engine: &str) -> String {
    if engine.is_empty() {
        txn_id()
    } else {
        format!("chirper{engine}")
    }
}

/// Attach the reply relation, when there is a message to reply to.
fn reply_to(content: &mut Value, target: Option<&str>) {
    if let Some(target) = target {
        content["m.relates_to"] = json!({ "m.in_reply_to": { "event_id": target } });
    }
}

impl MatrixSession {
    /// Refuse a send into a room that encrypts. The room's state decides, not the cache, so this
    /// holds after a restart too.
    async fn guard(&self, room: &str) -> Result<()> {
        let encrypted = self
            .api
            .room_state(room, "m.room.encryption")
            .await?
            .is_some();
        self.crypto.check_send(room, encrypted)
    }

    async fn send_media(&self, room: &str, media: MediaSend<'_>) -> Result<Ack> {
        self.guard(room).await?;
        let size = media.data.len();
        let uri = self
            .api
            .upload(media.data, media.mime, media.file_name)
            .await?;
        let body = if media.caption.is_empty() {
            media.file_name.to_owned()
        } else {
            media.caption.to_owned()
        };
        let info = json!({ "mimetype": media.mime, "size": size });
        let (kind, mut content) = match media.kind {
            "sticker" => (
                "m.sticker",
                json!({ "body": body, "url": uri, "info": info }),
            ),
            kind => {
                let msgtype = match kind {
                    "image" => "m.image",
                    "video" => "m.video",
                    "audio" | "voice" => "m.audio",
                    _ => "m.file",
                };
                let mut content = json!({
                    "msgtype": msgtype,
                    "body": body,
                    "url": uri,
                    "info": info,
                });
                if !media.caption.is_empty() {
                    content["filename"] = json!(media.file_name);
                }
                if kind == "voice" {
                    content["org.matrix.msc3245.voice"] = json!({});
                }
                ("m.room.message", content)
            }
        };
        reply_to(&mut content, media.reply_to);
        let event = self
            .api
            .send_event(room, kind, &txn_of(media.txn), content)
            .await?;
        Ok(Ack {
            remote_event_id: Some(event),
        })
    }

    async fn backfill_page(
        &self,
        portal: &PortalRef,
        cursor: Option<String>,
        limit: usize,
    ) -> Result<BackfillPage> {
        let room = portal.id.as_str();
        let from = match cursor {
            Some(cursor) => cursor,
            None => match lock(&self.index).prev_batch(room) {
                Some(batch) => batch.to_owned(),
                None => {
                    return Ok(BackfillPage {
                        messages: Vec::new(),
                        cursor: None,
                        has_more: false,
                    });
                }
            },
        };
        let page = self.api.messages(room, &from, limit).await?;
        let names = BTreeMap::new();
        let cx = Context {
            api: &self.api,
            room,
            me: &self.me.id,
            names: &names,
            crypto: self.crypto.as_ref(),
            live: false,
        };
        // The server lists newest first; the page is handed over oldest first.
        let mut messages = Vec::new();
        for event in page.chunk.iter().rev() {
            if let Converted::Message(message) = convert(&cx, event).await {
                messages.push(*message);
            }
        }
        Ok(BackfillPage {
            messages,
            has_more: page.end.is_some(),
            cursor: page.end,
        })
    }
}

/// The parts of an outgoing attachment.
struct MediaSend<'a> {
    data: Arc<Vec<u8>>,
    mime: &'a str,
    file_name: &'a str,
    caption: &'a str,
    kind: &'a str,
    reply_to: Option<&'a str>,
    txn: &'a str,
}

#[async_trait]
impl Session for MatrixSession {
    async fn next(&mut self) -> Option<Event> {
        self.events.recv().await
    }

    async fn command(&mut self, command: Command) -> Result<Ack> {
        match command {
            Command::SendText {
                portal,
                text,
                reply_to: target,
                txn_id: txn,
            } => {
                self.guard(&portal.id).await?;
                let mut content = json!({ "msgtype": "m.text", "body": text });
                reply_to(&mut content, target.as_deref());
                let event = self
                    .api
                    .send_event(&portal.id, "m.room.message", &txn_of(&txn), content)
                    .await?;
                Ok(Ack {
                    remote_event_id: Some(event),
                })
            }
            Command::SendMedia {
                portal,
                data,
                mime,
                file_name,
                caption,
                kind,
                reply_to: target,
                txn_id: txn,
            } => {
                if data.len() > MAX_MEDIA_BYTES {
                    return Err(Error::Unsupported("attachments larger than 100 MiB"));
                }
                let media = MediaSend {
                    data,
                    mime: &mime,
                    file_name: &file_name,
                    caption: &caption,
                    kind: &kind,
                    reply_to: target.as_deref(),
                    txn: &txn,
                };
                self.send_media(&portal.id, media).await
            }
            Command::Edit {
                portal,
                target,
                text,
            } => {
                self.guard(&portal.id).await?;
                let content = json!({
                    "msgtype": "m.text",
                    "body": format!("* {text}"),
                    "m.new_content": { "msgtype": "m.text", "body": text },
                    "m.relates_to": { "rel_type": "m.replace", "event_id": target },
                });
                let event = self
                    .api
                    .send_event(&portal.id, "m.room.message", &txn_id(), content)
                    .await?;
                Ok(Ack {
                    remote_event_id: Some(event),
                })
            }
            Command::Redact { portal, target } => {
                self.api.redact(&portal.id, &target, &txn_id()).await?;
                Ok(Ack::default())
            }
            Command::React {
                portal,
                target,
                key,
            } => {
                self.guard(&portal.id).await?;
                let content = json!({
                    "m.relates_to": { "rel_type": "m.annotation", "event_id": target, "key": key }
                });
                let event = self
                    .api
                    .send_event(&portal.id, "m.reaction", &txn_id(), content)
                    .await?;
                lock(&self.index).add_reaction(
                    &event,
                    ReactionEntry {
                        target,
                        key,
                        sender: self.me.id.clone(),
                    },
                );
                Ok(Ack {
                    remote_event_id: Some(event),
                })
            }
            Command::Unreact {
                portal,
                target,
                key,
            } => {
                // The sync drops the reaction from the index when the redaction comes back.
                let known = lock(&self.index).reaction_event(&target, &key, &self.me.id);
                let event = known.ok_or(Error::Unsupported(
                    "removing a reaction this device has not seen",
                ))?;
                self.api.redact(&portal.id, &event, &txn_id()).await?;
                Ok(Ack::default())
            }
            Command::Read { portal, event } => {
                let target = match event {
                    Some(event) => Some(event),
                    None => lock(&self.index).last_event(&portal.id).map(str::to_owned),
                };
                if let Some(target) = target {
                    self.api.read_markers(&portal.id, &target).await?;
                }
                Ok(Ack::default())
            }
            Command::Typing { portal, typing } => {
                self.api.typing(&portal.id, &self.me.id, typing).await?;
                Ok(Ack::default())
            }
        }
    }

    async fn backfill(
        &mut self,
        portal: &PortalRef,
        cursor: Option<String>,
        limit: usize,
    ) -> Result<BackfillPage> {
        self.backfill_page(portal, cursor, limit).await
    }

    async fn logout_remote(&mut self) -> Result<()> {
        self.api
            .empty(Method::POST, &format!("{CLIENT}/logout"), Body::Empty)
            .await
    }

    fn user(&self) -> Option<RemoteUser> {
        Some(self.me.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_transaction_ids_are_prefixed_and_empty_ones_are_fresh() {
        assert_eq!(txn_of("42"), "chirper42");
        assert_ne!(txn_of(""), txn_of(""));
    }

    #[test]
    fn replies_carry_the_relation_only_when_there_is_a_target() {
        let mut plain = json!({"body": "x"});
        reply_to(&mut plain, None);
        assert!(plain.get("m.relates_to").is_none());
        reply_to(&mut plain, Some("$e"));
        assert_eq!(plain["m.relates_to"]["m.in_reply_to"]["event_id"], "$e");
    }
}
