//! The sync: one `/sync` answer applied to the room cache, the reactions index and the state file,
//! and turned into bridge events; and the long-poll task that runs it for one connection.
//!
//! [`Sync::apply`] is the whole of the state machine and takes no socket, so it is tested with
//! fixed responses. [`run`] is the loop around it: it reports the lifecycle, backs off on transient
//! failures and stops when the session is dropped or the credentials are refused.

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use log::{debug, warn};
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;

use chirper_bridge::{ChatMeta, Error, Event, RemoteEventRef, RemoteUser, SessionState};

use crate::api::rooms::SYNC_TIMEOUT_MS;
use crate::api::wire::{Events, InvitedRoom, JoinedRoom, SyncResponse};
use crate::api::{Api, auth};
use crate::chats::RoomInfo;
use crate::convert::{Context, Converted, convert};
use crate::encryption::Encryption;
use crate::ids;
use crate::index::{Shared, lock};
use crate::store::{self, StateFile};

/// The filter of every sync: a bounded timeline, lazily loaded members, typing and receipts only.
pub const FILTER: &str = r#"{"room":{"timeline":{"limit":50},"state":{"lazy_load_members":true},"ephemeral":{"types":["m.typing","m.receipt"]}},"account_data":{"types":["m.direct"]},"presence":{"types":[]}}"#;
/// Joined rooms whose chats are emitted on an initial sync, newest first.
pub const CHAT_LIMIT: usize = 500;
/// The first wait after a transient failure, doubled up to [`MAX_BACKOFF`].
const MIN_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(60);

/// The state one login's sync works on.
pub struct Sync {
    pub api: Api,
    pub me: String,
    pub file: StateFile,
    pub index: Shared,
    pub crypto: Arc<dyn Encryption>,
    pub dir: PathBuf,
}

impl Sync {
    /// The chats of the cache, newest first. Emitted before the first sync comes back.
    pub fn cached_chats(&self) -> Vec<Event> {
        let mut rooms: Vec<(&String, &RoomInfo)> = self.file.rooms.iter().collect();
        rooms.sort_by_key(|(_, info)| Reverse(info.last_ts));
        rooms
            .into_iter()
            .take(CHAT_LIMIT)
            .filter(|(_, info)| !info.invite)
            .filter_map(|(room, _)| self.chat_event(room))
            .collect()
    }

    /// Apply one sync answer and return the events it produced. `live` is false for the initial
    /// sync, whose timeline is history rather than news.
    pub async fn apply(
        &mut self,
        response: &SyncResponse,
        live: bool,
    ) -> chirper_bridge::Result<Vec<Event>> {
        self.crypto.on_sync(response)?;
        let mut out = Vec::new();
        let direct = self.apply_direct(&response.account_data, &mut out);
        for (room, invite) in &response.rooms.invite {
            self.apply_invite(room, invite, direct.as_ref(), &mut out);
        }
        for room in response.rooms.leave.keys() {
            self.file.rooms.remove(room);
            out.push(Event::ChatRemoved(ids::portal(room)));
        }
        let mut joined: Vec<(&String, &JoinedRoom)> = response.rooms.join.iter().collect();
        joined.sort_by_key(|(_, room)| Reverse(newest(room)));
        let mut chats = 0;
        for (room, joined_room) in joined {
            let within_cap = live || chats < CHAT_LIMIT;
            if !within_cap {
                // History beyond the chat limit is cached but not shown.
                self.apply_state_only(room, joined_room);
                continue;
            }
            if self
                .apply_joined(room, joined_room, direct.as_ref(), live, &mut out)
                .await
            {
                chats += 1;
            }
        }
        if !response.next_batch.is_empty() {
            self.file.since = Some(response.next_batch.clone());
        }
        Ok(out)
    }

    /// Update the cache from a joined room's state, summary and timeline state, without events.
    fn apply_state_only(&mut self, room: &str, joined: &JoinedRoom) {
        let me = self.me.clone();
        let info = self.file.rooms.entry(room.to_owned()).or_default();
        info.invite = false;
        info.apply_summary(&joined.summary);
        for event in joined
            .state
            .events
            .iter()
            .chain(joined.timeline.events.iter())
        {
            if event.state_key.is_some() {
                info.apply_state(event, &me);
            }
        }
        if let Some(prev) = &joined.timeline.prev_batch {
            info.prev_batch = Some(prev.clone());
        }
    }

    /// Apply a joined room and emit its chat and its timeline. Returns whether a chat was emitted.
    async fn apply_joined(
        &mut self,
        room: &str,
        joined: &JoinedRoom,
        direct: Option<&BTreeSet<String>>,
        live: bool,
        out: &mut Vec<Event>,
    ) -> bool {
        let me = self.me.clone();
        let was_known = self.file.rooms.contains_key(room);
        let info = self.file.rooms.entry(room.to_owned()).or_default();
        info.invite = false;
        mark_direct(info, room, direct);
        // The summary first: member names are kept only for the heroes it names.
        let summary = &joined.summary;
        let changed = !joined.state.events.is_empty()
            || !joined.timeline.events.is_empty()
            || !summary.heroes.is_empty()
            || summary.joined_member_count.is_some();
        info.apply_summary(summary);
        for event in joined
            .state
            .events
            .iter()
            .chain(joined.timeline.events.iter())
        {
            if event.state_key.is_some() {
                info.apply_state(event, &me);
            }
        }
        if let Some(prev) = &joined.timeline.prev_batch {
            info.prev_batch = Some(prev.clone());
            lock(&self.index).set_prev_batch(room, prev);
        }
        if let Some(newest) = joined
            .timeline
            .events
            .iter()
            .filter_map(|e| e.origin_server_ts)
            .max()
        {
            info.last_ts = info.last_ts.max(newest);
        }
        let names = info.names.clone();
        let emit_chat = changed || !was_known;
        if emit_chat {
            out.extend(self.chat_event(room));
        }
        for event in &joined.timeline.events {
            if let Some(id) = &event.event_id {
                lock(&self.index).note_event(room, id);
            }
        }
        let cx = Context {
            api: &self.api,
            room,
            me: &me,
            names: &names,
            crypto: self.crypto.as_ref(),
            live,
        };
        for event in &joined.timeline.events {
            let converted = convert(&cx, event).await;
            self.emit_converted(room, converted, out);
        }
        self.emit_ephemeral(room, &joined.ephemeral, out);
        emit_chat
    }

    /// Turn one converted event into bridge events, updating the reactions index on the way.
    fn emit_converted(&self, room: &str, converted: Converted, out: &mut Vec<Event>) {
        let portal = ids::portal(room);
        match converted {
            Converted::Message(message) => out.push(Event::Message(*message)),
            Converted::Member { member } => out.push(Event::Member { portal, member }),
            Converted::Reaction { event, entry } => {
                let target = entry.target.clone();
                let mut index = lock(&self.index);
                index.add_reaction(&event, entry);
                let reactions = index.reactions_of(&target, &self.me);
                drop(index);
                out.push(Event::Reactions {
                    portal,
                    target: RemoteEventRef::new(target),
                    reactions,
                });
            }
            Converted::Redaction(target) => {
                let mut index = lock(&self.index);
                match index.remove_reaction(&target) {
                    Some(entry) => {
                        let reactions = index.reactions_of(&entry.target, &self.me);
                        drop(index);
                        out.push(Event::Reactions {
                            portal,
                            target: RemoteEventRef::new(entry.target),
                            reactions,
                        });
                    }
                    None => {
                        drop(index);
                        out.push(Event::Redact {
                            portal,
                            event: RemoteEventRef::new(target),
                        });
                    }
                }
            }
            Converted::Skip => {}
        }
    }

    /// Typing notices and read receipts of a room. A typing notice with nobody in it stops typing.
    fn emit_ephemeral(&self, room: &str, ephemeral: &Events, out: &mut Vec<Event>) {
        let portal = ids::portal(room);
        for event in &ephemeral.events {
            match event.kind.as_str() {
                "m.typing" => {
                    let senders = string_list(event.content.get("user_ids"))
                        .into_iter()
                        .filter(|user| user != &self.me)
                        .map(user_of)
                        .collect();
                    out.push(Event::Typing {
                        portal: portal.clone(),
                        senders,
                    });
                }
                "m.receipt" => {
                    let Some(events) = event.content.as_object() else {
                        continue;
                    };
                    for (event_id, receipts) in events {
                        let readers = receipts.get("m.read").and_then(Value::as_object);
                        for user in readers.into_iter().flat_map(|users| users.keys()) {
                            out.push(Event::ReadReceipt {
                                portal: portal.clone(),
                                user: user_of(user.clone()),
                                event: RemoteEventRef::new(event_id.clone()),
                            });
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Record an invite: a chat whose topic says who sent it.
    fn apply_invite(
        &mut self,
        room: &str,
        invite: &InvitedRoom,
        direct: Option<&BTreeSet<String>>,
        out: &mut Vec<Event>,
    ) {
        let me = self.me.clone();
        let info = self.file.rooms.entry(room.to_owned()).or_default();
        info.invite = true;
        mark_direct(info, room, direct);
        for event in &invite.invite_state.events {
            info.apply_state(event, &me);
            let is_own_invite = event.kind == "m.room.member"
                && event.state_key.as_deref() == Some(me.as_str())
                && event.content.get("membership").and_then(Value::as_str) == Some("invite");
            if is_own_invite {
                info.invited_by = event.sender.clone();
            }
        }
        out.extend(self.chat_event(room));
    }

    /// Apply account data: the `m.direct` map decides which rooms are direct messages. Returns the
    /// rooms it names, when the sync carried it, so rooms in this sync can take the flag too.
    fn apply_direct(&mut self, account: &Events, out: &mut Vec<Event>) -> Option<BTreeSet<String>> {
        let direct = account
            .events
            .iter()
            .find(|event| event.kind == "m.direct")?;
        let partners: BTreeSet<String> = direct
            .content
            .as_object()
            .into_iter()
            .flat_map(|map| map.values())
            .flat_map(|rooms| string_list(Some(rooms)))
            .collect();
        let changed: Vec<String> = self
            .file
            .rooms
            .iter_mut()
            .filter_map(|(room, info)| {
                let flag = partners.contains(room);
                (info.is_dm != flag).then(|| {
                    info.is_dm = flag;
                    room.clone()
                })
            })
            .collect();
        for room in changed {
            out.extend(self.chat_event(&room));
        }
        Some(partners)
    }

    /// The chat event of a cached room, with its parent's name when it has one.
    fn chat_event(&self, room: &str) -> Option<Event> {
        let info = self.file.rooms.get(room)?;
        Some(Event::Chat(self.meta_of(room, info)))
    }

    fn meta_of(&self, room: &str, info: &RoomInfo) -> ChatMeta {
        let parent_name = info
            .parent
            .as_deref()
            .and_then(|parent| self.file.rooms.get_key_value(parent))
            .map(|(id, parent)| parent.display_name(id, &self.me))
            .unwrap_or_default();
        info.meta(room, &self.me, &parent_name)
    }
}

/// The newest timestamp in a joined room's timeline.
fn newest(room: &JoinedRoom) -> i64 {
    room.timeline
        .events
        .iter()
        .filter_map(|event| event.origin_server_ts)
        .max()
        .unwrap_or(0)
}

/// Set the direct-message flag of a room from the `m.direct` map, when the sync carried one.
fn mark_direct(info: &mut RoomInfo, room: &str, direct: Option<&BTreeSet<String>>) {
    if let Some(partners) = direct {
        info.is_dm = partners.contains(room);
    }
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn user_of(id: String) -> RemoteUser {
    RemoteUser {
        id,
        ..RemoteUser::default()
    }
}

/// Send one event; false when the session was dropped and the loop must stop.
fn send(tx: &UnboundedSender<Event>, event: Event) -> bool {
    tx.send(event).is_ok()
}

fn state(state: SessionState, error: &Error) -> Event {
    Event::State {
        state,
        error: error.to_string(),
        message: String::new(),
        profile: None,
    }
}

/// The long-poll loop of one connection. It ends when the session is dropped, after a terminal
/// state (credentials refused), or on a failure it cannot retry.
pub async fn run(mut sync: Sync, tx: UnboundedSender<Event>) {
    let connecting = Event::State {
        state: SessionState::Connecting,
        error: String::new(),
        message: String::new(),
        profile: None,
    };
    if !send(&tx, connecting) {
        return;
    }
    for chat in sync.cached_chats() {
        if !send(&tx, chat) {
            return;
        }
    }
    let mut backoff = MIN_BACKOFF;
    let mut running = false;
    loop {
        let since = sync.file.since.clone();
        let (timeout, live) = if since.is_some() {
            (SYNC_TIMEOUT_MS, true)
        } else {
            (0, false)
        };
        let answer = tokio::select! {
            () = tx.closed() => return,
            answer = sync.api.sync(since.as_deref(), timeout, FILTER) => answer,
        };
        let failure = match answer {
            Ok(response) => match sync.apply(&response, live).await {
                Ok(events) => {
                    if let Err(err) = store::save(&sync.dir, &sync.file) {
                        warn!("matrix: {err}");
                    }
                    backoff = MIN_BACKOFF;
                    for event in events {
                        if !send(&tx, event) {
                            return;
                        }
                    }
                    if !running {
                        running = true;
                        let profile = running_profile(&sync).await;
                        let event = Event::State {
                            state: SessionState::Running,
                            error: String::new(),
                            message: String::new(),
                            profile,
                        };
                        if !send(&tx, event) {
                            return;
                        }
                    }
                    continue;
                }
                Err(err) => err,
            },
            Err(err) => err,
        };
        match failure {
            Error::Network(_) | Error::RateLimited { .. } => {
                debug!("matrix: transient failure, retrying");
                running = false;
                if !send(&tx, state(SessionState::TransientDisconnect, &failure)) {
                    return;
                }
                let wait = match failure {
                    Error::RateLimited { retry_after_ms } => {
                        Duration::from_millis(retry_after_ms).max(backoff)
                    }
                    _ => backoff,
                };
                tokio::select! {
                    () = tx.closed() => return,
                    () = tokio::time::sleep(wait) => {}
                }
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }
            Error::Auth(_) => {
                send(&tx, state(SessionState::NeedsReauth, &failure));
                return;
            }
            other => {
                send(&tx, state(SessionState::UnknownError, &other));
                return;
            }
        }
    }
}

/// The profile reported with `Running`: the display name when the homeserver has one.
async fn running_profile(sync: &Sync) -> Option<RemoteUser> {
    let display_name = auth::profile(&sync.api, &sync.me)
        .await
        .ok()
        .and_then(|profile| profile.displayname)
        .unwrap_or_default();
    Some(RemoteUser {
        id: sync.me.clone(),
        display_name,
        ..RemoteUser::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_filter_is_valid_json() {
        let value: Value = serde_json::from_str(FILTER).expect("the filter parses");
        assert_eq!(value["room"]["timeline"]["limit"], 50);
    }
}
