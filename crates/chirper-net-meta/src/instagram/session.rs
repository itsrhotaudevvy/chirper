//! The Instagram session: the mailbox, the realtime stream, the commands and the history.
//!
//! The flow is the reference's `pkg/igconnector/login.go` (`connectWithMailbox`) and
//! `pkg/instameow/client.go` / `socket.go` (AGPL-3.0, mautrix-meta), for the web client:
//!
//! 1. the inbox page gives the viewer, the session tokens and the device id;
//! 2. `PolarisDirectInboxQuery` gives the mailbox: its threads and the sequence number to resume from;
//! 3. the DGW websocket opens, and a `type 2` stream init (database 223) asks for the operations
//!    after that sequence number;
//! 4. every push is a JSON envelope of protobuf operations, whose deltas become events.
//!
//! Commands are GraphQL mutations over HTTP, as in the reference; the typing indicator (a Thrift
//! publish on mqttbypass) is not ported, so it stays unsupported.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use chirper_bridge::model::{
    Ack, BackfillPage, ChatMeta, DeliveryStatus, PortalRef, RemoteUser, SessionState,
};
use chirper_bridge::{Command, Error, Event, LoginCtx, Result, Session};
use reqwest::header::{CONTENT_TYPE, COOKIE, ORIGIN, REFERER, USER_AGENT as USER_AGENT_HEADER};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::delta::{self, Delta, Threads};
use super::frame;
use super::graphql::{self, Tokens};
use super::inbox::{self, Mailbox};
use super::proto::{self, Operation};
use crate::http::{cookie_header, get_page, status_error};
use crate::ids;
use crate::login;
use crate::page::{self, USER_AGENT};
use crate::tasks::EpochClock;
use crate::transport::{self, Handle};

/// The database the realtime stream syncs (the reference's `Database: 223`).
const STREAM_DATABASE: i64 = 223;
/// The prevalidated GraphQL document of the stream (`IGDSlideDeltaProcessorQuery`).
const STREAM_DOC_ID: &str = "27931342966497053";
/// The user agent the stream identifies with.
const STREAM_USER_AGENT: &str = "WMI Web";
/// The Instagram web session's ASBD id, sent with every request that carries cookies.
const ASBD_ID: &str = "359341";

/// Where the Instagram web and realtime endpoints are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoints {
    /// The origin of the web app, without a trailing slash.
    pub www: String,
    /// The websocket of the realtime stream, with its path.
    pub gateway: String,
}

impl Endpoints {
    /// The production endpoints.
    pub fn production() -> Self {
        Self {
            www: "https://www.instagram.com".to_owned(),
            gateway: "wss://gateway.instagram.com/ws/lightspeed".to_owned(),
        }
    }
}

/// The web client's side: the cookies, the tokens and the HTTP calls.
struct Web {
    http: reqwest::Client,
    www: String,
    cookies: BTreeMap<String, String>,
    tokens: Tokens,
    app_id: String,
    requests: AtomicU64,
}

impl Web {
    /// One GraphQL call. Errors are the bridge's; a response without data is a protocol error.
    async fn graphql(&self, doc: graphql::Doc, variables: Value) -> Result<Value> {
        let req = self.requests.fetch_add(1, Ordering::Relaxed);
        let body = graphql::form_body(doc, &variables, &self.tokens, req);
        let mut request = self
            .http
            .post(format!("{}/api/graphql", self.www))
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(COOKIE, cookie_header(&self.cookies))
            .header(USER_AGENT_HEADER, USER_AGENT)
            .header("x-fb-friendly-name", doc.friendly_name)
            .header("x-ig-app-id", self.app_id.as_str())
            .header("x-asbd-id", ASBD_ID)
            .header("x-ig-max-touch-points", "0")
            .header(ORIGIN, self.www.as_str())
            .header(REFERER, format!("{}/direct/inbox/", self.www))
            .header("sec-fetch-dest", "empty")
            .header("sec-fetch-mode", "cors")
            .header("sec-fetch-site", "same-origin")
            .body(body);
        if let Some(csrf) = self.cookies.get("csrftoken") {
            request = request.header("x-csrftoken", csrf.as_str());
        }
        if let Some(mid) = self.cookies.get("mid") {
            request = request.header("x-mid", mid.as_str());
        }
        let response = request.send().await.map_err(|err| {
            Error::Network(format!("GraphQL request {}: {err}", doc.friendly_name))
        })?;
        if let Some(err) = status_error(response.status(), response.headers()) {
            return Err(err);
        }
        let bytes = response
            .bytes()
            .await
            .map_err(|err| Error::Network(format!("reading GraphQL answer: {err}")))?;
        graphql::data(&bytes)
    }
}

/// The threads and history state, shared with the stream pump.
type Shared = Arc<Mutex<Threads>>;

fn lock(shared: &Shared) -> MutexGuard<'_, Threads> {
    shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The config value of a bootstrap page, or the empty string.
fn config_text(configs: &BTreeMap<String, Value>, name: &str, key: &str) -> String {
    configs
        .get(name)
        .and_then(|value| value.get(key))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64)
}

/// The query string of the realtime websocket, keys in the order the reference encodes them.
fn gateway_url(endpoints: &Endpoints, app_id: &str, device_id: &str, viewer_id: &str) -> String {
    let logging_id = format!("{:x}", now_millis());
    let query = [
        ("x-dgw-appid", app_id.to_owned()),
        ("x-dgw-appversion", "0".to_owned()),
        ("x-dgw-authtype", "6:0".to_owned()),
        ("x-dgw-deviceid", device_id.to_owned()),
        ("x-dgw-loggingid", logging_id),
        ("x-dgw-tier", "prod".to_owned()),
        ("x-dgw-uuid", viewer_id.to_owned()),
        ("x-dgw-version", "5".to_owned()),
    ];
    let encoded: Vec<String> = query
        .iter()
        .map(|(name, value)| format!("{}={}", graphql::encode(name), graphql::encode(value)))
        .collect();
    format!("{}?{}", endpoints.gateway, encoded.join("&"))
}

/// The stream init: the `type 2` request for database 223 from the given sequence number.
pub fn connect_payload(app_id: &str, device_id: &str, seq_id: i64, now_ms: i64) -> String {
    let sync_params = json!({
        "user_agent": STREAM_USER_AGENT,
        "snapshot_at_ms": now_ms,
        "prevalidated_graphql_doc_id": STREAM_DOC_ID,
    })
    .to_string();
    let cursor = json!({ "seq_id": seq_id }).to_string();
    let query = json!({
        "database": STREAM_DATABASE,
        "last_applied_cursor": cursor,
        "sync_params": sync_params,
        "epoch_id": 0,
        "version": -3,
        "failure_count": 0,
    })
    .to_string();
    json!({
        "app_id": app_id,
        "device_id": device_id,
        "payload": query,
        "request_id": 4,
        "type": 2,
    })
    .to_string()
}

/// The mailbox query's variables, as the reference's `MakeMailboxRequest` sets them.
fn mailbox_variables(device_id: &str) -> Value {
    json!({
        "device_id_for_iris_subscription": device_id,
        "__relay_internal__pv__IGDIsProfessionalAccountGKrelayprovider": false,
        "__relay_internal__pv__IGDPinnedThreadsRenderEnabledGKrelayprovider": true,
        "__relay_internal__pv__IGDMaxUnreadMessagesCountrelayprovider": 5,
        "__relay_internal__pv__PolarisAIGMAccountLabelEnabledrelayprovider": false,
        "__relay_internal__pv__IGDThreadListActionsEnabledGKrelayprovider": true,
    })
}

/// Connect an Instagram login: load its inbox, fetch the mailbox and open the realtime stream.
pub async fn connect(ctx: &LoginCtx, endpoints: &Endpoints) -> Result<Box<dyn Session>> {
    let stored = login::load(ctx)?;
    if stored.platform != "instagram" {
        return Err(Error::Auth(
            "the stored login is not an Instagram login".to_owned(),
        ));
    }
    let inbox_url = format!("{}/direct/inbox/", endpoints.www);
    let html = get_page(&ctx.http, &inbox_url, &stored.cookies).await?;
    let viewer = page::parse_instagram(&html)?;
    if viewer.own_fbid == 0 {
        return Err(Error::Auth("the account has no own Facebook id".to_owned()));
    }
    let configs = page::configs(&html).0;
    let device_id = config_text(&configs, "IGDMqttWebDeviceID", "clientId");
    let socket_app_id = config_text(&configs, "DGWWebConfig", "appId");
    let web = Web {
        http: ctx.http.clone(),
        www: endpoints.www.clone(),
        cookies: stored.cookies.clone(),
        tokens: Tokens::from_configs(&configs, &viewer.id),
        app_id: viewer.app_id.clone(),
        requests: AtomicU64::new(1),
    };
    let (events, receiver) = mpsc::unbounded_channel();
    let _ = events.send(Event::State {
        state: SessionState::Connecting,
        error: String::new(),
        message: String::new(),
        profile: None,
    });
    let me = RemoteUser {
        id: ids::user(viewer.own_fbid),
        display_name: viewer.full_name.clone(),
        username: viewer.username.clone(),
        ..RemoteUser::default()
    };
    let threads: Shared = Arc::default();

    let data = web
        .graphql(graphql::INBOX, mailbox_variables(&device_id))
        .await?;
    let mailbox = inbox::parse_mailbox(&data)?;
    absorb_mailbox(&mailbox, &threads, viewer.own_fbid, &events);

    let headers = [
        (COOKIE.as_str(), cookie_header(&stored.cookies)),
        (USER_AGENT_HEADER.as_str(), USER_AGENT.to_owned()),
        (ORIGIN.as_str(), endpoints.www.clone()),
        ("sec-fetch-dest", "empty".to_owned()),
        ("sec-fetch-mode", "websocket".to_owned()),
        ("sec-fetch-site", "same-site".to_owned()),
    ];
    let url = gateway_url(endpoints, &socket_app_id, &device_id, &viewer.id);
    let handle = transport::dial(&url, &headers).await?;
    let payload = connect_payload(&viewer.app_id, &device_id, mailbox.uq_seq_id, now_millis());
    let (pushes_tx, pushes) = mpsc::unbounded_channel();
    handle.open(payload.into_bytes(), pushes_tx).await?;
    tokio::spawn(pump(
        pushes,
        threads.clone(),
        events.clone(),
        viewer.own_fbid,
        me.clone(),
    ));
    Ok(Box::new(IgSession {
        web,
        _transport: handle,
        me,
        own_fbid: viewer.own_fbid,
        threads,
        events,
        receiver,
        clock: EpochClock::default(),
    }))
}

/// Record the mailbox's threads and emit them, with their newest messages as history.
fn absorb_mailbox(
    mailbox: &Mailbox,
    threads: &Shared,
    me: i64,
    events: &mpsc::UnboundedSender<Event>,
) {
    let mut state = lock(threads);
    for thread in &mailbox.threads {
        state
            .key_by_igid
            .insert(thread.igid.clone(), thread.thread_key);
        state
            .igid_by_key
            .insert(thread.thread_key, thread.igid.clone());
        let portal = ids::portal(thread.thread_key);
        let _ = events.send(Event::Chat(ChatMeta {
            portal: portal.clone(),
            name: thread.title.clone(),
            topic: String::new(),
            avatar_url: String::new(),
            is_dm: !thread.is_group,
            is_space: false,
            member_count: 0,
            parent: None,
            parent_name: String::new(),
            dm_user: None,
        }));
        for message in &thread.messages {
            let event = delta::remote_message(portal.clone(), message, me, false);
            let _ = events.send(Event::Message(event));
        }
    }
}

/// Turn one realtime push into events. Pushes that are not operations are protocol errors.
fn process_push(
    bytes: &[u8],
    threads: &Shared,
    me: i64,
    profile: &RemoteUser,
) -> Result<Vec<Event>> {
    let envelope = frame::decode(bytes)?;
    let response = proto::decode_response(&envelope.payload)?;
    let mut out = Vec::new();
    for operation in response.operations {
        match operation {
            Operation::Subscribe(_) => out.push(Event::State {
                state: SessionState::Running,
                error: String::new(),
                message: String::new(),
                profile: Some(profile.clone()),
            }),
            Operation::Delta(list) => {
                let deltas: Vec<Delta> = delta::parse_list(&list.delta)?;
                let mut state = lock(threads);
                for item in &deltas {
                    out.extend(delta::events(item, &mut state, me));
                }
            }
            Operation::Resnapshot(resnapshot) => out.push(Event::Error(format!(
                "the realtime stream needs a resnapshot: {}",
                resnapshot.error_message
            ))),
            Operation::Failure(failure) => out.push(Event::Error(format!(
                "realtime sync failure for group {}: {}",
                failure.group_id, failure.error_message
            ))),
            Operation::Noop | Operation::Unknown(_) => {}
        }
    }
    Ok(out)
}

/// Forward every push to the event channel until the stream ends.
async fn pump(
    mut pushes: mpsc::UnboundedReceiver<Vec<u8>>,
    threads: Shared,
    events: mpsc::UnboundedSender<Event>,
    me: i64,
    profile: RemoteUser,
) {
    while let Some(bytes) = pushes.recv().await {
        let batch = match process_push(&bytes, &threads, me, &profile) {
            Ok(batch) => batch,
            Err(err) => vec![Event::Error(err.to_string())],
        };
        for event in batch {
            if events.send(event).is_err() {
                return;
            }
        }
    }
    let _ = events.send(Event::State {
        state: SessionState::TransientDisconnect,
        error: "the realtime connection closed".to_owned(),
        message: String::new(),
        profile: None,
    });
}

/// One live Instagram login.
pub struct IgSession {
    web: Web,
    /// Keeps the realtime transport open: dropping the handle closes the websocket.
    _transport: Handle,
    me: RemoteUser,
    own_fbid: i64,
    threads: Shared,
    events: mpsc::UnboundedSender<Event>,
    receiver: mpsc::UnboundedReceiver<Event>,
    clock: EpochClock,
}

impl IgSession {
    /// The Instagram id of a chat, or an error when the chat has not been seen in the mailbox.
    fn igid(&self, portal: &PortalRef) -> Result<String> {
        let key = ids::thread_key(&portal.id)?;
        lock(&self.threads)
            .igid_by_key
            .get(&key)
            .cloned()
            .ok_or_else(|| Error::Protocol(format!("chat {key} is not in the mailbox")))
    }

    fn delivered(&self, portal: &PortalRef, txn_id: String, status: DeliveryStatus, error: String) {
        let _ = self.events.send(Event::Delivery {
            portal: portal.clone(),
            txn_id,
            status,
            error,
        });
    }
}

#[async_trait]
impl Session for IgSession {
    async fn next(&mut self) -> Option<Event> {
        self.receiver.recv().await
    }

    async fn command(&mut self, command: Command) -> Result<Ack> {
        match command {
            Command::SendText {
                portal,
                text,
                reply_to,
                txn_id,
            } => {
                let igid = self.igid(&portal)?;
                let offline = self.clock.next().to_string();
                let reply = reply_to
                    .as_deref()
                    .map(|id| ids::server_message(id).to_owned());
                let variables =
                    graphql::send_text_variables(&igid, &offline, &text, reply.as_deref());
                match self.web.graphql(graphql::TEXT_SEND, variables).await {
                    Ok(data) => {
                        let message = &data["xig_direct_text_send_with_slide_messaging_response"];
                        let id = message["message_id"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned();
                        self.delivered(&portal, txn_id, DeliveryStatus::Sent, String::new());
                        Ok(Ack {
                            remote_event_id: (!id.is_empty()).then(|| ids::message(&id)),
                        })
                    }
                    Err(err) => {
                        self.delivered(&portal, txn_id, DeliveryStatus::Failed, err.to_string());
                        Err(err)
                    }
                }
            }
            Command::Edit {
                portal,
                target,
                text,
            } => {
                let igid = self.igid(&portal)?;
                let offline = self.clock.next().to_string();
                let variables =
                    graphql::edit_variables(&igid, ids::server_message(&target), &text, &offline);
                self.web.graphql(graphql::EDIT_MESSAGE, variables).await?;
                Ok(Ack::default())
            }
            Command::Redact { target, .. } => {
                let variables = graphql::unsend_variables(ids::server_message(&target));
                self.web.graphql(graphql::UNSEND_MESSAGE, variables).await?;
                Ok(Ack::default())
            }
            Command::React {
                portal,
                target,
                key,
            } => self.react(&portal, &target, &key, true).await,
            Command::Unreact {
                portal,
                target,
                key,
            } => self.react(&portal, &target, &key, false).await,
            Command::SendMedia { .. } => Err(Error::Unsupported("sending files on Instagram")),
            Command::Read { .. } => Err(Error::Unsupported("marking Instagram chats as read")),
            Command::Typing { .. } => Err(Error::Unsupported("typing indicators on Instagram")),
        }
    }

    async fn backfill(
        &mut self,
        portal: &PortalRef,
        cursor: Option<String>,
        limit: usize,
    ) -> Result<BackfillPage> {
        let igid = self.igid(portal)?;
        let page_size = limit.clamp(1, 100);
        let variables = graphql::message_list_variables(&igid, page_size, cursor.as_deref());
        let data = self.web.graphql(graphql::MESSAGE_LIST, variables).await?;
        let page = inbox::parse_message_page(&data)?;
        let messages = page
            .messages
            .iter()
            .map(|message| delta::remote_message(portal.clone(), message, self.own_fbid, false))
            .collect();
        Ok(BackfillPage {
            messages,
            cursor: page.start_cursor.clone(),
            has_more: page.has_previous && page.start_cursor.is_some(),
        })
    }

    async fn logout_remote(&mut self) -> Result<()> {
        Err(Error::Unsupported(
            "logging out an Instagram login remotely",
        ))
    }

    fn user(&self) -> Option<RemoteUser> {
        Some(self.me.clone())
    }
}

impl IgSession {
    async fn react(&self, portal: &PortalRef, target: &str, key: &str, added: bool) -> Result<Ack> {
        let igid = self.igid(portal)?;
        let variables = graphql::reaction_variables(&igid, ids::server_message(target), key, added);
        self.web.graphql(graphql::REACTION_SEND, variables).await?;
        Ok(Ack::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gateway_url_carries_the_sorted_dgw_parameters() {
        let url = gateway_url(&Endpoints::production(), "936619743392459", "dev-1", "5551");
        assert!(url.starts_with("wss://gateway.instagram.com/ws/lightspeed?x-dgw-appid=936619743392459&x-dgw-appversion=0&x-dgw-authtype=6%3A0&x-dgw-deviceid=dev-1&x-dgw-loggingid="));
        assert!(url.ends_with("&x-dgw-tier=prod&x-dgw-uuid=5551&x-dgw-version=5"));
    }

    #[test]
    fn the_stream_init_asks_database_223_from_the_sequence_number() {
        let payload = connect_payload("936619743392459", "dev-1", 900, 1_700_000_000_000);
        let envelope: Value = serde_json::from_str(&payload).expect("json");
        assert_eq!(envelope["request_id"], 4);
        assert_eq!(envelope["type"], 2);
        assert_eq!(envelope["app_id"], "936619743392459");
        let query: Value =
            serde_json::from_str(envelope["payload"].as_str().expect("text")).expect("json");
        assert_eq!(query["database"], 223);
        assert_eq!(query["version"], -3);
        let cursor: Value =
            serde_json::from_str(query["last_applied_cursor"].as_str().expect("text"))
                .expect("json");
        assert_eq!(cursor["seq_id"], 900);
        let params: Value =
            serde_json::from_str(query["sync_params"].as_str().expect("text")).expect("json");
        assert_eq!(params["user_agent"], "WMI Web");
        assert_eq!(params["prevalidated_graphql_doc_id"], STREAM_DOC_ID);
    }
}

#[cfg(test)]
mod e2e {
    use std::sync::Arc;
    use std::time::Duration;

    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use chirper_bridge::Network;
    use chirper_bridge::model::{Content, DeliveryStatus};
    use chirper_bridge::network::Secrets as _;
    use futures_util::{SinkExt, StreamExt};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::mpsc::UnboundedSender;
    use tokio::time::timeout;
    use tokio_tungstenite::tungstenite::Message as WsMessage;

    use super::*;
    use crate::dgw::Frame as DgwFrame;
    use crate::instagram::Instagram;
    use crate::testutil::{MemorySecrets, login_ctx};

    /// Protobuf encoding of the message shapes the test pushes (the decoder is the reference's).
    fn varint(mut value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let byte = (value & 0x7f) as u8;
            value >>= 7;
            if value == 0 {
                out.push(byte);
                return out;
            }
            out.push(byte | 0x80);
        }
    }

    fn field_bytes(number: u32, bytes: &[u8]) -> Vec<u8> {
        let mut out = varint(u64::from(number) << 3 | 2);
        out.extend(varint(bytes.len() as u64));
        out.extend_from_slice(bytes);
        out
    }

    fn field_varint(number: u32, value: u64) -> Vec<u8> {
        let mut out = varint(u64::from(number) << 3);
        out.extend(varint(value));
        out
    }

    /// An `LSResponse` with a subscribe operation and a mailbox delta carrying `delta`.
    fn push_payload(delta: &str) -> String {
        let subscribe = field_bytes(
            1,
            &[field_varint(1, 1), field_varint(2, 5), field_varint(3, 9)].concat(),
        );
        let delta_op = field_bytes(
            3,
            &[field_varint(1, 1), field_bytes(2, delta.as_bytes())].concat(),
        );
        let response = [field_bytes(2, &subscribe), field_bytes(2, &delta_op)].concat();
        json!({ "payload": STANDARD.encode(response) }).to_string()
    }

    const LIVE_DELTA: &str = r#"[{"data":{"slide_delta_processor":[{"__typename":"SlideUQPPNewMessage","uq_seq_id":"10","thread_fbid":"igid-1","message":{"id":"mid.live","message_id":"mid.live","sender_fbid":"888","timestamp_ms":"1700000001000","content":{"__typename":"SlideMessageText","text_body":"hello from ada"}}}]}}]"#;

    const PAGE: &str = r#"<html><script>{"__bbox":{"define":[
        ["PolarisViewer",null,{"id":"5551","data":{"fbid":"777","username":"ada.ig","full_name":"Ada"}},1],
        ["CurrentUserInitialData",null,{"IG_USER_EIMU":"777","NON_FACEBOOK_USER_ID":"777","APP_ID":"936619743392459"},2],
        ["IGDMqttWebDeviceID",null,{"clientId":"dev-1"},3],
        ["DGWWebConfig",null,{"appId":"936619743392459"},4],
        ["LSD",null,{"token":"lsd-token"},5],
        ["DTSGInitData",null,{"token":"dtsg-token"},6],
        ["SiteData",null,{"__spin_r":1030000,"__spin_t":1,"__spin_b":"trunk","haste_session":"h","hsi":"1","pr":1.0},7]
    ]}}</script></html>"#;

    /// The GraphQL answer for each friendly name the driver sends.
    fn answer(friendly: &str) -> Value {
        match friendly {
            "PolarisDirectInboxQuery" => {
                json!({"data": {"get_slide_mailbox_for_iris_subscription": {
                    "iris_inactive_subscription_uq_seq_id": "900",
                    "threads_by_folder": {"edges": [{"node": {"id": "wrap-1", "as_ig_direct_thread": {
                        "id": "igid-1", "thread_key": "146", "thread_title": "Ada", "is_group": false,
                        "last_activity_timestamp_ms": "1700000000000",
                        "slide_messages": {"edges": [{"node": {
                            "id": "mid.earlier", "message_id": "mid.earlier", "sender_fbid": "777",
                            "timestamp_ms": "1699999999000",
                            "content": {"__typename": "SlideMessageText", "text_body": "earlier"}
                        }}]}
                    }}}]}
                }}})
            }
            "IGDirectTextSendMutation" => json!({"data": {
                "xig_direct_text_send_with_slide_messaging_response": {
                    "message_id": "mid.sent", "timestamp_ms": "1700000002000", "id": "sent-1"
                }
            }}),
            "IGDMessageListOffMsysQuery" => {
                json!({"data": {"fetch__SlideThread": {"as_ig_direct_thread": {
                    "id": "igid-1",
                    "slide_messages": {
                        "edges": [{"node": {
                            "id": "mid.older", "message_id": "mid.older", "sender_fbid": "777",
                            "timestamp_ms": "1699990000000",
                            "content": {"__typename": "SlideMessageText", "text_body": "older text"}
                        }}],
                        "page_info": {"has_previous_page": true, "start_cursor": "cur-1"}
                    }
                }}}})
            }
            _ => json!({"data": {"ok": true}}),
        }
    }

    /// Percent-decode one form field of a form body.
    fn form_value(body: &str, name: &str) -> Option<String> {
        let (_, value) = body
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .find(|(key, _)| *key == name)?;
        let bytes = value.replace('+', " ").into_bytes();
        let mut out = Vec::new();
        let mut index = 0;
        while index < bytes.len() {
            if bytes[index] == b'%' && index + 2 < bytes.len() {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                index += 3;
            } else {
                out.push(bytes[index]);
                index += 1;
            }
        }
        String::from_utf8(out).ok()
    }

    /// Read one HTTP request: method, path and body.
    async fn read_http(stream: &mut TcpStream) -> Option<(String, String, String)> {
        let mut buffer = Vec::new();
        let mut chunk = [0_u8; 2048];
        let head_end = loop {
            if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
                break position;
            }
            let read = stream.read(&mut chunk).await.ok()?;
            if read == 0 {
                return None;
            }
            buffer.extend_from_slice(&chunk[..read]);
        };
        let head = String::from_utf8_lossy(&buffer[..head_end]).into_owned();
        let length = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        let body_start = head_end + 4;
        while buffer.len() < body_start + length {
            let read = stream.read(&mut chunk).await.ok()?;
            if read == 0 {
                return None;
            }
            buffer.extend_from_slice(&chunk[..read]);
        }
        let mut first = head.lines().next()?.split(' ');
        let method = first.next()?.to_owned();
        let path = first.next()?.to_owned();
        let body = String::from_utf8_lossy(&buffer[body_start..body_start + length]).into_owned();
        Some((method, path, body))
    }

    /// The fake Instagram web app: the inbox page and the GraphQL endpoint. Every GraphQL call's
    /// friendly name and variables are sent to `calls`.
    async fn serve_web(calls: UnboundedSender<(String, Value)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let Some((method, path, body)) = read_http(&mut stream).await else {
                    continue;
                };
                let (status, content_type, reply) =
                    if method == "GET" && path.starts_with("/direct/inbox/") {
                        ("200 OK", "text/html", PAGE.to_owned())
                    } else if method == "POST" && path == "/api/graphql" {
                        let friendly =
                            form_value(&body, "fb_api_req_friendly_name").unwrap_or_default();
                        let variables = form_value(&body, "variables")
                            .and_then(|text| serde_json::from_str(&text).ok())
                            .unwrap_or(Value::Null);
                        let _ = calls.send((friendly.clone(), variables));
                        ("200 OK", "application/json", answer(&friendly).to_string())
                    } else {
                        ("404 Not Found", "text/plain", String::new())
                    };
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });
        format!("http://{address}")
    }

    /// The fake realtime gateway: it acknowledges the stream init and then pushes one live delta.
    async fn serve_gateway() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        tokio::spawn(async move {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let Ok(mut socket) = tokio_tungstenite::accept_async(stream).await else {
                return;
            };
            while let Some(Ok(WsMessage::Binary(bytes))) = socket.next().await {
                let Ok(frames) = DgwFrame::decode_all(&bytes) else {
                    continue;
                };
                for frame in frames {
                    let DgwFrame::Data {
                        stream, payload, ..
                    } = frame
                    else {
                        continue;
                    };
                    if !payload.starts_with(b"{")
                        || !String::from_utf8_lossy(&payload).contains("request_id")
                    {
                        continue;
                    }
                    let answers = [
                        DgwFrame::EstablishStream {
                            stream,
                            parameters: b"{\"code\":200}".to_vec(),
                        },
                        DgwFrame::Ack { stream, ack_id: 0 },
                        DgwFrame::Data {
                            stream,
                            ack_id: 7,
                            requires_ack: true,
                            content_type: None,
                            payload: push_payload(LIVE_DELTA).into_bytes(),
                        },
                    ];
                    let _ = socket
                        .send(WsMessage::Binary(
                            DgwFrame::encode_all(&answers, false).into(),
                        ))
                        .await;
                }
            }
        });
        format!("ws://{address}/ws/lightspeed")
    }

    #[tokio::test]
    async fn instagram_receives_a_live_message_sends_a_reply_and_pages_history() {
        let (calls_tx, mut calls) = tokio::sync::mpsc::unbounded_channel();
        let www = serve_web(calls_tx).await;
        let gateway = serve_gateway().await;
        let secrets = Arc::new(MemorySecrets::default());
        let stored = json!({"platform": "instagram", "cookies": {
            "sessionid": "s", "csrftoken": "c", "ds_user_id": "5551", "mid": "m"
        }});
        secrets
            .set("instagram/777/cookies", stored.to_string().as_bytes())
            .expect("stores");
        let network = Instagram::with_endpoints(Endpoints { www, gateway });
        assert!(network.unavailable().is_none());

        let mut session = timeout(
            Duration::from_secs(10),
            network.connect(login_ctx("instagram", "777", secrets)),
        )
        .await
        .expect("connect finishes")
        .expect("connects");

        let mut seen = Vec::new();
        loop {
            let event = timeout(Duration::from_secs(10), session.next())
                .await
                .expect("an event arrives")
                .expect("the session stays open");
            let live = matches!(&event, Event::Message(message) if message.live);
            seen.push(event);
            if live {
                break;
            }
        }
        assert!(seen.iter().any(|event| matches!(event, Event::Chat(chat) if chat.portal.id == "146" && chat.name == "Ada")));
        assert!(
            seen.iter()
                .any(|event| matches!(event, Event::Message(message)
            if !message.live && message.content.body() == "earlier"))
        );
        assert!(seen.iter().any(|event| matches!(
            event,
            Event::State {
                state: SessionState::Running,
                ..
            }
        )));
        let Some(Event::Message(live)) = seen.last() else {
            panic!("the live message comes last");
        };
        assert_eq!(live.id, "fb:mid.live");
        assert_eq!(live.portal.id, "146");
        assert!(matches!(&live.content, Content::Text { body, .. } if body == "hello from ada"));
        assert!(!live.from_me);

        let ack = session
            .command(Command::SendText {
                portal: ids::portal(146),
                text: "hi there".to_owned(),
                reply_to: Some("fb:mid.live".to_owned()),
                txn_id: "txn-1".to_owned(),
            })
            .await
            .expect("sends");
        assert_eq!(ack.remote_event_id.as_deref(), Some("fb:mid.sent"));
        let delivery = timeout(Duration::from_secs(5), session.next())
            .await
            .expect("a delivery arrives")
            .expect("open");
        assert!(matches!(
            delivery,
            Event::Delivery { ref txn_id, status: DeliveryStatus::Sent, .. } if txn_id == "txn-1"
        ));

        let page = session
            .backfill(&ids::portal(146), None, 50)
            .await
            .expect("pages");
        assert_eq!(page.messages.len(), 1);
        assert_eq!(page.messages[0].content.body(), "older text");
        assert_eq!(page.cursor.as_deref(), Some("cur-1"));
        assert!(page.has_more);

        let mut sent = None;
        let mut backfilled = None;
        while let Ok(Some((friendly, variables))) =
            timeout(Duration::from_millis(200), calls.recv()).await
        {
            match friendly.as_str() {
                "IGDirectTextSendMutation" => sent = Some(variables),
                "IGDMessageListOffMsysQuery" => backfilled = Some(variables),
                _ => {}
            }
        }
        let sent = sent.expect("the send was a GraphQL mutation");
        assert_eq!(sent["ig_thread_igid"], "igid-1");
        assert_eq!(sent["text"]["sensitive_string_value"], "hi there");
        assert_eq!(sent["reply_to_message_id"], "mid.live");
        assert!(backfilled.is_some(), "the history page was a GraphQL query");
    }
}
