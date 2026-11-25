//! The room cache: what the account knows about each room, built from state events and summaries,
//! and the chat metadata the bridge model is made of. It is persisted, so a restart can list the
//! chats before the first sync comes back.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use chirper_bridge::{ChatMeta, RemoteUser};

use crate::api::wire::{Event, Summary};
use crate::ids;

/// Everything the driver knows about one room.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RoomInfo {
    pub name: String,
    pub alias: String,
    pub topic: String,
    /// The `mxc://` URI of the room avatar.
    pub avatar: String,
    pub is_dm: bool,
    pub is_space: bool,
    pub parent: Option<String>,
    /// Rooms this space lists as children.
    pub children: BTreeSet<String>,
    pub member_count: i64,
    /// The summary's heroes: the people named when a room has no name.
    pub heroes: Vec<String>,
    /// Display names of the heroes, by MXID.
    pub names: BTreeMap<String, String>,
    /// The history cursor: the `prev_batch` of the last timeline.
    pub prev_batch: Option<String>,
    /// Timestamp of the newest timeline event, for ordering the chat list.
    pub last_ts: i64,
    pub invite: bool,
    /// Who invited the user, for an invite.
    pub invited_by: Option<String>,
}

impl RoomInfo {
    /// Apply a state event (or a stripped invite state event). Returns whether it was one this
    /// driver reads.
    pub fn apply_state(&mut self, event: &Event, me: &str) -> bool {
        let content = &event.content;
        match event.kind.as_str() {
            "m.room.name" => {
                self.name = text_of(content, "name");
            }
            "m.room.canonical_alias" => {
                self.alias = text_of(content, "alias");
            }
            "m.room.topic" => {
                self.topic = text_of(content, "topic");
            }
            "m.room.avatar" => {
                self.avatar = text_of(content, "url");
            }
            "m.room.create" => {
                self.is_space = content.get("type").and_then(Value::as_str) == Some("m.space");
            }
            "m.space.child" => {
                if let Some(child) = event.state_key.as_deref().filter(|id| !id.is_empty()) {
                    if has_via(content) {
                        self.children.insert(child.to_owned());
                    } else {
                        self.children.remove(child);
                    }
                }
            }
            "m.space.parent" => {
                if let Some(parent) = event.state_key.as_deref().filter(|id| !id.is_empty()) {
                    if has_via(content) {
                        self.parent = Some(parent.to_owned());
                    } else if self.parent.as_deref() == Some(parent) {
                        self.parent = None;
                    }
                }
            }
            "m.room.member" => {
                let Some(user) = event.state_key.as_deref() else {
                    return false;
                };
                if user == me {
                    if event.content.get("membership").and_then(Value::as_str) == Some("join") {
                        self.invite = false;
                    }
                    return true;
                }
                if self.heroes.iter().any(|hero| hero == user) {
                    match content.get("displayname").and_then(Value::as_str) {
                        Some(name) if !name.is_empty() => {
                            self.names.insert(user.to_owned(), name.to_owned());
                        }
                        _ => {
                            self.names.remove(user);
                        }
                    }
                }
            }
            _ => return false,
        }
        true
    }

    /// Apply the summary a joined room carries.
    pub fn apply_summary(&mut self, summary: &Summary) {
        if !summary.heroes.is_empty() {
            self.heroes = summary.heroes.clone();
        }
        if let Some(count) = summary.joined_member_count {
            self.member_count = count;
        }
    }

    /// The name shown for the room: its name, else its alias, else the people in it, else its id.
    pub fn display_name(&self, room: &str, me: &str) -> String {
        if !self.name.is_empty() {
            return self.name.clone();
        }
        if !self.alias.is_empty() {
            return self.alias.clone();
        }
        let people: Vec<String> = self
            .heroes
            .iter()
            .filter(|id| id.as_str() != me)
            .map(|id| self.names.get(id).cloned().unwrap_or_else(|| id.clone()))
            .collect();
        if people.is_empty() {
            room.to_owned()
        } else {
            people.join(", ")
        }
    }

    /// The chat metadata of this room, as the runtime and the engine consume it.
    pub fn meta(&self, room: &str, me: &str, parent_name: &str) -> ChatMeta {
        let dm_user = self.is_dm.then(|| {
            let partner = self
                .heroes
                .iter()
                .find(|id| id.as_str() != me)
                .cloned()
                .unwrap_or_default();
            RemoteUser {
                display_name: self.names.get(&partner).cloned().unwrap_or_default(),
                id: partner,
                ..RemoteUser::default()
            }
        });
        let topic = match &self.invited_by {
            Some(inviter) if self.invite => format!("Invitation from {inviter}"),
            _ => self.topic.clone(),
        };
        ChatMeta {
            portal: ids::portal(room),
            name: self.display_name(room, me),
            topic,
            avatar_url: String::new(),
            is_dm: self.is_dm,
            is_space: self.is_space,
            member_count: self.member_count,
            parent: self.parent.as_deref().map(ids::portal),
            parent_name: parent_name.to_owned(),
            dm_user,
        }
    }
}

fn text_of(content: &Value, key: &str) -> String {
    content
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// A space relation is live when it names at least one server.
fn has_via(content: &Value) -> bool {
    content
        .get("via")
        .and_then(Value::as_array)
        .is_some_and(|via| !via.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(kind: &str, state_key: Option<&str>, content: Value) -> Event {
        Event {
            kind: kind.to_owned(),
            state_key: state_key.map(str::to_owned),
            content,
            ..Event::default()
        }
    }

    #[test]
    fn a_named_room_is_its_name() {
        let mut room = RoomInfo::default();
        room.apply_state(
            &state(
                "m.room.name",
                Some(""),
                serde_json::json!({"name": "Kitchen"}),
            ),
            "@me:x",
        );
        room.apply_state(
            &state(
                "m.room.canonical_alias",
                Some(""),
                serde_json::json!({"alias": "#k:x"}),
            ),
            "@me:x",
        );
        assert_eq!(room.display_name("!k:x", "@me:x"), "Kitchen");
    }

    #[test]
    fn an_unnamed_room_falls_back_to_alias_then_people_then_id() {
        let mut room = RoomInfo::default();
        assert_eq!(room.display_name("!k:x", "@me:x"), "!k:x");
        room.heroes = vec!["@me:x".to_owned(), "@ada:x".to_owned()];
        room.names.insert("@ada:x".to_owned(), "Ada".to_owned());
        assert_eq!(room.display_name("!k:x", "@me:x"), "Ada");
        room.alias = "#k:x".to_owned();
        assert_eq!(room.display_name("!k:x", "@me:x"), "#k:x");
    }

    #[test]
    fn a_direct_message_names_its_partner() {
        let mut room = RoomInfo {
            is_dm: true,
            heroes: vec!["@me:x".to_owned(), "@ada:x".to_owned()],
            ..RoomInfo::default()
        };
        room.names.insert("@ada:x".to_owned(), "Ada".to_owned());
        let meta = room.meta("!dm:x", "@me:x", "");
        assert!(meta.is_dm);
        let partner = meta.dm_user.expect("partner");
        assert_eq!(partner.id, "@ada:x");
        assert_eq!(partner.display_name, "Ada");
    }

    #[test]
    fn space_relations_need_a_via() {
        let mut space = RoomInfo::default();
        space.apply_state(
            &state(
                "m.room.create",
                Some(""),
                serde_json::json!({"type": "m.space"}),
            ),
            "@me:x",
        );
        space.apply_state(
            &state(
                "m.space.child",
                Some("!c:x"),
                serde_json::json!({"via": ["x"]}),
            ),
            "@me:x",
        );
        assert!(space.is_space);
        assert!(space.children.contains("!c:x"));
        space.apply_state(
            &state("m.space.child", Some("!c:x"), serde_json::json!({})),
            "@me:x",
        );
        assert!(space.children.is_empty());

        let mut child = RoomInfo::default();
        child.apply_state(
            &state(
                "m.space.parent",
                Some("!s:x"),
                serde_json::json!({"via": ["x"]}),
            ),
            "@me:x",
        );
        assert_eq!(
            child
                .meta("!c:x", "@me:x", "Space")
                .parent
                .expect("parent")
                .id,
            "!s:x"
        );
    }

    #[test]
    fn an_invite_says_who_sent_it() {
        let room = RoomInfo {
            invite: true,
            invited_by: Some("@ada:x".to_owned()),
            ..RoomInfo::default()
        };
        assert_eq!(
            room.meta("!i:x", "@me:x", "").topic,
            "Invitation from @ada:x"
        );
    }
}
