//! The wire types of the client API. Content stays as JSON: each event type is read where it is
//! converted, so an event this driver does not know cannot fail a whole sync.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;

/// One event of a room or of account data. Stripped invite state has no `event_id` or `sender`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Event {
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub event_id: Option<String>,
    #[serde(default)]
    pub sender: Option<String>,
    #[serde(default)]
    pub origin_server_ts: Option<i64>,
    #[serde(default)]
    pub state_key: Option<String>,
    #[serde(default)]
    pub content: Value,
    #[serde(default)]
    pub unsigned: Value,
    /// Room versions before 11 carry the redacted event id here, not in `content`.
    #[serde(default)]
    pub redacts: Option<String>,
}

impl Event {
    /// The event this one redacts, in either placement.
    pub fn redacted_target(&self) -> Option<&str> {
        self.content
            .get("redacts")
            .and_then(Value::as_str)
            .or(self.redacts.as_deref())
    }

    /// Whether the server stripped this event (it was redacted and then kept as a tombstone).
    pub fn is_redacted(&self) -> bool {
        self.unsigned.get("redacted_because").is_some()
    }
}

/// A list of events, as sync and `m.room.*` answers wrap them.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Events {
    #[serde(default)]
    pub events: Vec<Event>,
}

/// The timeline of one joined room.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Timeline {
    #[serde(default)]
    pub events: Vec<Event>,
    #[serde(default)]
    pub prev_batch: Option<String>,
}

/// The summary the server attaches to a joined room: heroes and member count.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Summary {
    #[serde(rename = "m.heroes", default)]
    pub heroes: Vec<String>,
    #[serde(rename = "m.joined_member_count", default)]
    pub joined_member_count: Option<i64>,
}

/// One joined room of a sync.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct JoinedRoom {
    #[serde(default)]
    pub state: Events,
    #[serde(default)]
    pub timeline: Timeline,
    #[serde(default)]
    pub ephemeral: Events,
    #[serde(default)]
    pub summary: Summary,
}

/// One room the user was invited to.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct InvitedRoom {
    #[serde(default)]
    pub invite_state: Events,
}

/// The rooms of a sync response.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Rooms {
    #[serde(default)]
    pub join: BTreeMap<String, JoinedRoom>,
    #[serde(default)]
    pub invite: BTreeMap<String, InvitedRoom>,
    /// Left rooms carry nothing the driver needs; only their ids matter.
    #[serde(default)]
    pub leave: BTreeMap<String, Value>,
}

/// A `/sync` response.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct SyncResponse {
    #[serde(default)]
    pub next_batch: String,
    #[serde(default)]
    pub rooms: Rooms,
    #[serde(default)]
    pub account_data: Events,
}

/// A `/messages` page.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Messages {
    #[serde(default)]
    pub chunk: Vec<Event>,
    #[serde(default)]
    pub end: Option<String>,
}

/// The answer of `POST /login`, and of `POST /login` with a login token.
#[derive(Clone, Debug, Deserialize)]
pub struct LoginAnswer {
    pub user_id: String,
    pub access_token: String,
    #[serde(default)]
    pub device_id: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
}

/// The answer of `GET /account/whoami`.
#[derive(Clone, Debug, Deserialize)]
pub struct WhoAmI {
    pub user_id: String,
    #[serde(default)]
    pub device_id: Option<String>,
}

/// The answer of `POST /refresh`.
#[derive(Clone, Debug, Deserialize)]
pub struct Refreshed {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
}

/// The answer of `GET /profile/{user}`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Profile {
    #[serde(default)]
    pub displayname: Option<String>,
}

/// The answer of an upload.
#[derive(Clone, Debug, Deserialize)]
pub struct Uploaded {
    pub content_uri: String,
}

/// The answer of a sent event.
#[derive(Clone, Debug, Deserialize)]
pub struct Sent {
    pub event_id: String,
}
