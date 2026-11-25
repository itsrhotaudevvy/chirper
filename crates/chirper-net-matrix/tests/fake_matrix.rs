//! End to end over real sockets: a local fake homeserver speaking HTTP/1.1. Logins (password with
//! `.well-known` discovery, SSO, access token, token refresh), the initial and incremental sync,
//! the timeline conversion, sends, edits, reactions, redactions, read markers, typing (with a 429
//! that must be retried), media both ways, encrypted rooms, backfill and the state file.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use chirper_bridge::model::{LoginStep, PortalRef, SessionState};
use chirper_bridge::{
    Command, Content, Error, Event, LoginCtx, LoginInput, Network, Result, Secrets, Session,
};
use chirper_net_matrix::Matrix;
use zeroize::Zeroizing;

const ADA: &str = "@ada:fake.test";
const BOB: &str = "@bob:fake.test";
const CAROL: &str = "@carol:fake.test";
const GENERAL: &str = "!general:fake.test";
const DM: &str = "!dm:fake.test";
const ENC: &str = "!enc:fake.test";
const ENCRYPTED: &str = "Encrypted message — end-to-end encryption arrives in the next step";

/// An in-memory credential store with the prefix move the runtime performs.
#[derive(Default)]
struct Memory(Mutex<BTreeMap<String, Vec<u8>>>);

impl Secrets for Memory {
    fn get(&self, key: &str) -> Result<Option<Zeroizing<Vec<u8>>>> {
        Ok(self.0.lock().unwrap().get(key).cloned().map(Zeroizing::new))
    }

    fn set(&self, key: &str, value: &[u8]) -> Result<()> {
        self.0
            .lock()
            .unwrap()
            .insert(key.to_owned(), value.to_vec());
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<()> {
        self.0.lock().unwrap().remove(key);
        Ok(())
    }

    fn move_prefix(&self, from: &str, to: &str) -> Result<()> {
        let mut map = self.0.lock().unwrap();
        let moved: Vec<String> = map
            .keys()
            .filter(|k| k.starts_with(from))
            .cloned()
            .collect();
        for key in moved {
            if let Some(value) = map.remove(&key) {
                map.insert(format!("{to}{}", &key[from.len()..]), value);
            }
        }
        Ok(())
    }
}

/// What the fake received: method, decoded path, query, JSON body.
#[derive(Clone, Debug)]
struct Recorded {
    method: String,
    path: String,
    query: BTreeMap<String, String>,
    body: Value,
}

/// The fake homeserver's state.
#[derive(Default)]
struct Fake {
    /// Sync answers, served one per sync call; an empty queue answers with nothing new.
    syncs: VecDeque<Value>,
    recorded: Vec<Recorded>,
    /// The first typing notice is answered with a 429.
    throttle_typing: bool,
    counter: u32,
}

type Shared = Arc<Mutex<Fake>>;

/// A running fake: its base URL and its state.
struct Server {
    base: String,
    fake: Shared,
}

impl Server {
    /// The server name as the user types it: host and port, no scheme.
    fn host(&self) -> &str {
        self.base.trim_start_matches("http://")
    }

    fn recorded(&self, method: &str, contains: &str) -> Vec<Recorded> {
        self.fake
            .lock()
            .unwrap()
            .recorded
            .iter()
            .filter(|r| r.method == method && r.path.contains(contains))
            .cloned()
            .collect()
    }
}

async fn start(syncs: Vec<Value>, throttle_typing: bool) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("address"));
    let fake: Shared = Arc::new(Mutex::new(Fake {
        syncs: syncs.into(),
        throttle_typing,
        ..Fake::default()
    }));
    let served = fake.clone();
    let server_base = base.clone();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(handle(socket, served.clone(), server_base.clone()));
        }
    });
    Server { base, fake }
}

struct Request {
    method: String,
    target: String,
    auth: Option<String>,
    body: Vec<u8>,
}

async fn read_request(socket: &mut TcpStream) -> Option<Request> {
    let mut buffer = Vec::new();
    let head_end = loop {
        if let Some(position) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
            break position;
        }
        let mut chunk = [0u8; 4096];
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
    };
    let head = String::from_utf8_lossy(&buffer[..head_end]).to_string();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_owned();
    let target = first.next()?.to_owned();
    let mut length = 0usize;
    let mut auth = None;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            match name.trim().to_ascii_lowercase().as_str() {
                "content-length" => length = value.trim().parse().unwrap_or(0),
                "authorization" => auth = Some(value.trim().to_owned()),
                _ => {}
            }
        }
    }
    let mut body = buffer[head_end + 4..].to_vec();
    while body.len() < length {
        let mut chunk = [0u8; 4096];
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    Some(Request {
        method,
        target,
        auth,
        body,
    })
}

async fn handle(mut socket: TcpStream, fake: Shared, base: String) {
    let Some(request) = read_request(&mut socket).await else {
        return;
    };
    let (status, content_type, body) = route(&fake, &base, request).await;
    let head = format!(
        "HTTP/1.1 {status} X\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = socket.write_all(head.as_bytes()).await;
    let _ = socket.write_all(&body).await;
    let _ = socket.shutdown().await;
}

/// Percent-decode a path or query component.
fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or("zz");
            if let Ok(value) = u8::from_str_radix(hex, 16) {
                out.push(value);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn split_target(target: &str) -> (String, BTreeMap<String, String>) {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let query = query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| (decode(k), decode(v)))
        .collect();
    (decode(path), query)
}

fn json_reply(status: u16, value: Value) -> (u16, String, Vec<u8>) {
    (
        status,
        "application/json".to_owned(),
        value.to_string().into_bytes(),
    )
}

fn error_reply(status: u16, code: &str) -> (u16, String, Vec<u8>) {
    json_reply(status, json!({ "errcode": code, "error": "fake" }))
}

async fn route(fake: &Shared, base: &str, request: Request) -> (u16, String, Vec<u8>) {
    let (path, query) = split_target(&request.target);
    let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let token = request
        .auth
        .as_deref()
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or("");
    fake.lock().unwrap().recorded.push(Recorded {
        method: request.method.clone(),
        path: path.clone(),
        query: query.clone(),
        body: body.clone(),
    });
    let public = matches!(
        segments.as_slice(),
        [".well-known", ..]
            | ["_matrix", "client", "v3", "login", ..]
            | ["_matrix", "client", "v3", "refresh"]
    );
    if !public && !matches!(token, "tok1" | "tok2" | "tok-sso" | "tok-token") {
        if token == "expired" {
            return json_reply(
                401,
                json!({"errcode": "M_UNKNOWN_TOKEN", "soft_logout": true, "error": "expired"}),
            );
        }
        return error_reply(401, "M_UNKNOWN_TOKEN");
    }
    match (request.method.as_str(), segments.as_slice()) {
        ("GET", [".well-known", "matrix", "client"]) => {
            json_reply(200, json!({ "m.homeserver": { "base_url": base } }))
        }
        ("POST", ["_matrix", "client", "v3", "login"]) => login(&body),
        ("POST", ["_matrix", "client", "v3", "refresh"]) => {
            if body["refresh_token"] == "r1" {
                json_reply(200, json!({"access_token": "tok2", "refresh_token": "r2"}))
            } else {
                error_reply(401, "M_UNKNOWN_TOKEN")
            }
        }
        ("POST", ["_matrix", "client", "v3", "logout"]) => json_reply(200, json!({})),
        ("GET", ["_matrix", "client", "v3", "account", "whoami"]) => {
            json_reply(200, json!({ "user_id": ADA, "device_id": "DEV" }))
        }
        ("GET", ["_matrix", "client", "v3", "profile", _]) => {
            json_reply(200, json!({ "displayname": "Ada" }))
        }
        ("GET", ["_matrix", "client", "v3", "sync"]) => {
            let next = fake.lock().unwrap().syncs.pop_front();
            match next {
                Some(answer) => json_reply(200, answer),
                None => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    json_reply(200, json!({ "next_batch": "idle", "rooms": {} }))
                }
            }
        }
        ("GET", ["_matrix", "client", "v3", "rooms", room, "messages"]) => {
            history(query.get("from").map_or("", String::as_str), room)
        }
        (
            "GET",
            [
                "_matrix",
                "client",
                "v3",
                "rooms",
                room,
                "state",
                "m.room.encryption",
            ],
        ) => {
            if *room == ENC {
                json_reply(200, json!({ "algorithm": "m.megolm.v1.aes-sha2" }))
            } else {
                error_reply(404, "M_NOT_FOUND")
            }
        }
        ("PUT", ["_matrix", "client", "v3", "rooms", _, "send", _, _]) => {
            let id = next_id(fake, "sent");
            json_reply(200, json!({ "event_id": id }))
        }
        ("PUT", ["_matrix", "client", "v3", "rooms", _, "redact", _, _]) => {
            let id = next_id(fake, "redact");
            json_reply(200, json!({ "event_id": id }))
        }
        ("POST", ["_matrix", "client", "v3", "rooms", _, "read_markers"]) => {
            json_reply(200, json!({}))
        }
        ("PUT", ["_matrix", "client", "v3", "rooms", _, "typing", _]) => {
            let throttled = std::mem::replace(&mut fake.lock().unwrap().throttle_typing, false);
            if throttled {
                json_reply(
                    429,
                    json!({"errcode": "M_LIMIT_EXCEEDED", "retry_after_ms": 10}),
                )
            } else {
                json_reply(200, json!({}))
            }
        }
        ("POST", ["_matrix", "media", "v3", "upload"]) => {
            json_reply(200, json!({ "content_uri": "mxc://fake.test/UP1" }))
        }
        (
            "GET",
            [
                "_matrix",
                "client",
                "v1",
                "media",
                "download",
                "fake.test",
                "MEDIA1",
            ],
        ) => (
            200,
            "application/octet-stream".to_owned(),
            b"hello".to_vec(),
        ),
        _ => error_reply(404, "M_UNRECOGNIZED"),
    }
}

fn next_id(fake: &Shared, prefix: &str) -> String {
    let mut guard = fake.lock().unwrap();
    guard.counter += 1;
    format!("${prefix}{}", guard.counter)
}

fn login(body: &Value) -> (u16, String, Vec<u8>) {
    let ok = match body["type"].as_str() {
        Some("m.login.password") => body["password"] == "pw" && body["identifier"]["user"] == "ada",
        Some("m.login.token") => body["token"] == "lt-1",
        _ => false,
    };
    if !ok {
        return error_reply(403, "M_FORBIDDEN");
    }
    let token = if body["type"] == "m.login.token" {
        "tok-sso"
    } else {
        "tok1"
    };
    json_reply(
        200,
        json!({
            "user_id": ADA,
            "access_token": token,
            "device_id": "DEV",
            "refresh_token": "r1",
        }),
    )
}

/// The `/messages` pages: the first one holds two older messages, the next holds one more.
fn history(from: &str, room: &str) -> (u16, String, Vec<u8>) {
    if room != GENERAL {
        return json_reply(200, json!({ "chunk": [] }));
    }
    match from {
        "p1" => json_reply(
            200,
            json!({
                "chunk": [msg("$old2", BOB, 90, text("two")), msg("$old1", BOB, 80, text("one"))],
                "end": "e1"
            }),
        ),
        "e1" => json_reply(
            200,
            json!({ "chunk": [msg("$old0", BOB, 70, text("zero"))] }),
        ),
        _ => json_reply(200, json!({ "chunk": [] })),
    }
}

fn text(body: &str) -> Value {
    json!({ "msgtype": "m.text", "body": body })
}

fn msg(id: &str, sender: &str, ts: i64, content: Value) -> Value {
    json!({
        "type": "m.room.message",
        "event_id": id,
        "sender": sender,
        "origin_server_ts": ts,
        "content": content,
    })
}

fn member(sender: &str, user: &str, name: &str, id: &str, ts: i64) -> Value {
    json!({
        "type": "m.room.member",
        "state_key": user,
        "sender": sender,
        "event_id": id,
        "origin_server_ts": ts,
        "content": { "membership": "join", "displayname": name },
    })
}

/// The first sync: a named room, a direct message, an encrypted room and an invite.
fn initial_sync() -> Value {
    json!({
        "next_batch": "s1",
        "account_data": { "events": [
            { "type": "m.direct", "content": { BOB: [DM] } }
        ] },
        "rooms": {
            "join": {
                GENERAL: {
                    "state": { "events": [
                        { "type": "m.room.name", "state_key": "", "sender": BOB, "event_id": "$name", "origin_server_ts": 5, "content": { "name": "General" } },
                        member(BOB, BOB, "Bob", "$mb", 6),
                    ] },
                    "timeline": {
                        "prev_batch": "p1",
                        "events": [
                            msg("$msg1", BOB, 100, json!({
                                "msgtype": "m.text",
                                "body": "hello <world>",
                                "format": "org.matrix.custom.html",
                                "formatted_body": "<strong>hello</strong> <script>x()</script>world",
                            })),
                            msg("$msg2", CAROL, 200, json!({
                                "msgtype": "m.text",
                                "body": "> <@bob:fake.test> hello\n\nreply text",
                                "m.relates_to": { "m.in_reply_to": { "event_id": "$msg1" } },
                            })),
                        ]
                    },
                    "summary": { "m.joined_member_count": 2 }
                },
                DM: {
                    "state": { "events": [ member(BOB, BOB, "Bob", "$mdm", 7) ] },
                    "timeline": { "events": [] },
                    "summary": { "m.heroes": [ADA, BOB], "m.joined_member_count": 2 }
                },
                ENC: {
                    "state": { "events": [
                        { "type": "m.room.encryption", "state_key": "", "sender": BOB, "event_id": "$enc0", "origin_server_ts": 1, "content": { "algorithm": "m.megolm.v1.aes-sha2" } }
                    ] },
                    "timeline": { "events": [] },
                    "summary": { "m.joined_member_count": 2 }
                }
            },
            "invite": {
                "!party:fake.test": { "invite_state": { "events": [
                    { "type": "m.room.name", "state_key": "", "sender": CAROL, "content": { "name": "Party" } },
                    { "type": "m.room.member", "state_key": ADA, "sender": CAROL, "content": { "membership": "invite" } },
                ] } }
            }
        }
    })
}

/// The first incremental sync: a live message, a typing notice and a read receipt.
fn live_one() -> Value {
    json!({
        "next_batch": "s2",
        "rooms": { "join": { GENERAL: {
            "timeline": { "events": [ msg("$live1", BOB, 300, text("hello live")) ] },
            "ephemeral": { "events": [
                { "type": "m.typing", "content": { "user_ids": [BOB, ADA] } },
                { "type": "m.receipt", "content": { "$live1": { "m.read": { BOB: { "ts": 301 } } } } },
            ] }
        } } }
    })
}

/// The second incremental sync: an image, a reaction, a redaction, and an encrypted message.
fn live_two() -> Value {
    json!({
        "next_batch": "s3",
        "rooms": { "join": {
            GENERAL: { "timeline": { "events": [
                msg("$img1", BOB, 400, json!({
                    "msgtype": "m.image",
                    "body": "photo.jpg",
                    "url": "mxc://fake.test/MEDIA1",
                    "info": { "mimetype": "image/jpeg", "size": 5, "w": 2, "h": 3 },
                })),
                { "type": "m.reaction", "event_id": "$r1", "sender": BOB, "origin_server_ts": 401, "content": {
                    "m.relates_to": { "rel_type": "m.annotation", "event_id": "$msg1", "key": "👍" } } },
                { "type": "m.room.redaction", "event_id": "$red1", "sender": BOB, "origin_server_ts": 402, "redacts": "$live1", "content": {} },
            ] } },
            ENC: { "timeline": { "events": [
                { "type": "m.room.encrypted", "event_id": "$cipher1", "sender": BOB, "origin_server_ts": 403, "content": {
                    "algorithm": "m.megolm.v1.aes-sha2", "ciphertext": "AwgAEnACgAkLmt6qF84IK" } },
            ] } }
        } }
    })
}

/// Collect every event that arrives within a quiet window.
async fn collect(session: &mut Box<dyn Session>) -> Vec<Event> {
    let mut out = Vec::new();
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(600), session.next()).await
    {
        out.push(event);
    }
    out
}

fn ctx(secrets: &Arc<Memory>, login_id: &str, dir: &Path) -> LoginCtx {
    LoginCtx {
        network: "matrix".to_owned(),
        login_id: login_id.to_owned(),
        data_dir: dir.to_path_buf(),
        secrets: secrets.clone(),
        http: reqwest::Client::new(),
    }
}

fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("chirper-matrix-it-{name}-{nanos}"));
    std::fs::create_dir_all(&dir).expect("scratch directory");
    dir
}

fn values(pairs: &[(&str, &str)]) -> LoginInput {
    LoginInput::values(
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
    )
}

/// Log in with the password flow against the fake and return the login id, after moving the
/// secrets from the provisional login id to the final one, as the runtime does.
async fn password_login(
    matrix: &Matrix,
    server: &Server,
    secrets: &Arc<Memory>,
    dir: &Path,
) -> String {
    let provisional = ctx(secrets, "matrix_provisional", dir);
    let mut process = matrix
        .start_login("password", provisional)
        .await
        .expect("login starts");
    let first = process.next(LoginInput::start()).await.expect("first step");
    assert_eq!(first.step_id(), "fi.chirper.matrix.login.password");
    let done = process
        .next(values(&[
            ("homeserver", server.host()),
            ("user", "ada"),
            ("password", "pw"),
        ]))
        .await
        .expect("login completes");
    let LoginStep::Complete { login_id } = done else {
        panic!("expected completion, got {done:?}");
    };
    secrets
        .move_prefix("matrix/matrix_provisional", &format!("matrix/{login_id}"))
        .expect("secrets move");
    login_id
}

#[tokio::test]
async fn password_login_discovers_the_homeserver_and_rejects_bad_passwords() {
    let server = start(Vec::new(), false).await;
    let matrix = Matrix::with_scheme("http");
    let secrets = Arc::new(Memory::default());
    let dir = scratch("login");
    let login_id = password_login(&matrix, &server, &secrets, &dir).await;
    assert!(login_id.starts_with("matrix_"), "login id {login_id}");
    assert!(
        secrets
            .get(&format!("matrix/{login_id}/session"))
            .unwrap()
            .is_some()
    );

    let mut process = matrix
        .start_login("password", ctx(&secrets, "matrix_bad", &dir))
        .await
        .expect("login starts");
    process.next(LoginInput::start()).await.expect("first step");
    let refused = process
        .next(values(&[
            ("homeserver", server.host()),
            ("user", "ada"),
            ("password", "nope"),
        ]))
        .await;
    assert!(matches!(refused, Err(Error::Auth(_))), "got {refused:?}");
}

#[tokio::test]
async fn sso_and_token_logins_store_the_session() {
    let server = start(Vec::new(), false).await;
    let matrix = Matrix::with_scheme("http");
    let secrets = Arc::new(Memory::default());
    let dir = scratch("sso");

    let mut sso = matrix
        .start_login("sso", ctx(&secrets, "matrix_sso", &dir))
        .await
        .expect("sso starts");
    sso.next(LoginInput::start())
        .await
        .expect("homeserver step");
    let page = sso
        .next(values(&[("homeserver", server.base.as_str())]))
        .await
        .expect("sso page");
    let LoginStep::Cookies {
        url,
        wait_for_url_pattern,
        fields,
        ..
    } = page
    else {
        panic!("expected the SSO page");
    };
    assert!(url.starts_with(&format!(
        "{}/_matrix/client/v3/login/sso/redirect?redirectUrl=",
        server.base
    )));
    assert!(wait_for_url_pattern.contains("loginToken"));
    assert_eq!(fields[0].id, "loginToken");
    let mut cookies = BTreeMap::new();
    cookies.insert("loginToken".to_owned(), "lt-1".to_owned());
    let done = sso
        .next(LoginInput::cookies(cookies))
        .await
        .expect("sso completes");
    assert!(done.is_complete());

    let mut token = matrix
        .start_login("token", ctx(&secrets, "matrix_tok", &dir))
        .await
        .expect("token starts");
    token.next(LoginInput::start()).await.expect("token step");
    let done = token
        .next(values(&[("homeserver", server.host()), ("token", "tok1")]))
        .await
        .expect("token completes");
    assert!(done.is_complete());
    assert!(matrix.unavailable().is_none());
    assert_eq!(matrix.login_flows().len(), 3);
}

#[tokio::test]
async fn an_expired_token_is_refreshed_and_remembered() {
    let server = start(Vec::new(), false).await;
    let matrix = Matrix::with_scheme("http");
    let secrets = Arc::new(Memory::default());
    let dir = scratch("refresh");
    let stored = json!({
        "homeserver": server.base, "userId": ADA, "deviceId": "DEV",
        "accessToken": "expired", "refreshToken": "r1",
    });
    secrets
        .set("matrix/matrix_ada/session", stored.to_string().as_bytes())
        .expect("stored");
    let mut session = matrix
        .connect(ctx(&secrets, "matrix_ada", &dir))
        .await
        .expect("connects after a refresh");
    let events = collect(&mut session).await;
    assert!(events.iter().any(|e| matches!(
        e,
        Event::State {
            state: SessionState::Running,
            ..
        }
    )));
    let saved = secrets
        .get("matrix/matrix_ada/session")
        .unwrap()
        .expect("saved");
    let saved: Value = serde_json::from_slice(&saved).expect("json");
    assert_eq!(saved["accessToken"], "tok2");
    assert_eq!(saved["refreshToken"], "r2");
}

#[tokio::test]
async fn sync_receive_send_and_backfill_over_the_fake() {
    let server = start(vec![initial_sync(), live_one(), live_two()], true).await;
    let matrix = Matrix::with_scheme("http");
    let secrets = Arc::new(Memory::default());
    let dir = scratch("session");
    let login_id = password_login(&matrix, &server, &secrets, &dir).await;
    let mut session = matrix
        .connect(ctx(&secrets, &login_id, &dir))
        .await
        .expect("connects");
    let events = collect(&mut session).await;

    // The initial sync: connecting, then chats, then history, then running.
    let chat = |room: &str| {
        events.iter().find_map(|e| match e {
            Event::Chat(meta) if meta.portal.id == room => Some(meta),
            _ => None,
        })
    };
    assert!(matches!(
        events.first(),
        Some(Event::State {
            state: SessionState::Connecting,
            ..
        })
    ));
    let general = chat(GENERAL).expect("general chat");
    assert_eq!(general.name, "General");
    assert_eq!(general.member_count, 2);
    assert!(!general.is_dm);
    let dm = chat(DM).expect("dm chat");
    assert!(dm.is_dm);
    assert_eq!(dm.name, "Bob");
    assert_eq!(dm.dm_user.as_ref().map(|u| u.id.as_str()), Some(BOB));
    let party = chat("!party:fake.test").expect("invite chat");
    assert_eq!(party.topic, "Invitation from @carol:fake.test");
    assert!(events.iter().any(|e| matches!(
        e,
        Event::State { state: SessionState::Running, profile: Some(p), .. }
            if p.id == ADA && p.display_name == "Ada"
    )));

    let message = |id: &str| {
        events.iter().find_map(|e| match e {
            Event::Message(m) if m.id == id => Some(m),
            _ => None,
        })
    };
    let hello = message("$msg1").expect("history message");
    assert!(!hello.live);
    assert!(!hello.from_me);
    match &hello.content {
        Content::Text { body, formatted } => {
            assert_eq!(body, "hello <world>");
            assert_eq!(formatted.as_deref(), Some("<b>hello</b> world"));
        }
        other => panic!("expected text, got {other:?}"),
    }
    let reply = message("$msg2").expect("reply");
    assert_eq!(reply.reply_to.as_deref(), Some("$msg1"));
    match &reply.content {
        Content::Text { body, .. } => {
            assert_eq!(body, "reply text", "the reply fallback is stripped");
        }
        other => panic!("expected text, got {other:?}"),
    }

    // The incremental syncs: live text, typing, receipts, media, reactions, redactions, encryption.
    let live = message("$live1").expect("live message");
    assert!(live.live);
    assert!(events.iter().any(|e| matches!(
        e,
        Event::Typing { senders, .. } if senders.len() == 1 && senders[0].id == BOB
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        Event::ReadReceipt { user, event, .. } if user.id == BOB && event.id == "$live1"
    )));
    match &message("$img1").expect("image").content {
        Content::Media {
            kind, data, info, ..
        } => {
            assert_eq!(kind, "image");
            assert_eq!(data.as_slice(), b"hello");
            assert_eq!(info.file_name, "photo.jpg");
            assert_eq!(info.width, 2);
        }
        other => panic!("expected media, got {other:?}"),
    }
    assert!(events.iter().any(|e| matches!(
        e,
        Event::Reactions { target, reactions, .. }
            if target.id == "$msg1"
                && reactions.len() == 1
                && reactions[0].key == "👍"
                && reactions[0].count == 1
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        Event::Redact { event, .. } if event.id == "$live1"
    )));
    match &message("$cipher1").expect("encrypted").content {
        Content::Unsupported { body } => assert_eq!(body, ENCRYPTED),
        other => panic!("expected unsupported, got {other:?}"),
    }

    // Commands.
    let portal = PortalRef {
        id: GENERAL.to_owned(),
        receiver: String::new(),
    };
    let sent = session
        .command(Command::SendText {
            portal: portal.clone(),
            text: "hi there".to_owned(),
            reply_to: Some("$msg1".to_owned()),
            txn_id: "t1".to_owned(),
        })
        .await
        .expect("send");
    let sent_id = sent.remote_event_id.expect("event id");
    let sends = server.recorded("PUT", "/send/m.room.message/chirpert1");
    assert_eq!(sends.len(), 1);
    assert_eq!(sends[0].body["body"], "hi there");
    assert_eq!(
        sends[0].body["m.relates_to"]["m.in_reply_to"]["event_id"],
        "$msg1"
    );

    session
        .command(Command::Edit {
            portal: portal.clone(),
            target: sent_id.clone(),
            text: "fixed".to_owned(),
        })
        .await
        .expect("edit");
    let edits = server.recorded("PUT", "/send/m.room.message/");
    let edit = edits.last().expect("edit sent");
    assert_eq!(edit.body["m.new_content"]["body"], "fixed");
    assert_eq!(edit.body["m.relates_to"]["rel_type"], "m.replace");

    session
        .command(Command::React {
            portal: portal.clone(),
            target: "$msg1".to_owned(),
            key: "🎉".to_owned(),
        })
        .await
        .expect("react");
    session
        .command(Command::Unreact {
            portal: portal.clone(),
            target: "$msg1".to_owned(),
            key: "🎉".to_owned(),
        })
        .await
        .expect("unreact removes our own reaction");
    assert_eq!(server.recorded("PUT", "/send/m.reaction/").len(), 1);
    assert_eq!(server.recorded("PUT", "/redact/").len(), 1);

    session
        .command(Command::Redact {
            portal: portal.clone(),
            target: sent_id,
        })
        .await
        .expect("redact");
    assert_eq!(server.recorded("PUT", "/redact/").len(), 2);

    session
        .command(Command::Read {
            portal: portal.clone(),
            event: None,
        })
        .await
        .expect("read");
    let markers = server.recorded("POST", "/read_markers");
    assert_eq!(markers.last().expect("marker").body["m.read"], "$red1");

    session
        .command(Command::Typing {
            portal: portal.clone(),
            typing: true,
        })
        .await
        .expect("typing survives one 429");
    assert_eq!(
        server.recorded("PUT", "/typing/").len(),
        2,
        "the 429 was retried once"
    );

    session
        .command(Command::SendMedia {
            portal: portal.clone(),
            data: Arc::new(vec![1, 2, 3]),
            mime: "image/png".to_owned(),
            file_name: "a.png".to_owned(),
            caption: "pic".to_owned(),
            kind: "image".to_owned(),
            reply_to: None,
            txn_id: "t2".to_owned(),
        })
        .await
        .expect("media send");
    assert_eq!(server.recorded("POST", "/media/v3/upload").len(), 1);
    let image = server
        .recorded("PUT", "/send/m.room.message/")
        .pop()
        .expect("image message");
    assert_eq!(image.body["msgtype"], "m.image");
    assert_eq!(image.body["url"], "mxc://fake.test/UP1");
    assert_eq!(image.body["filename"], "a.png");

    let refused = session
        .command(Command::SendText {
            portal: PortalRef {
                id: ENC.to_owned(),
                receiver: String::new(),
            },
            text: "secret".to_owned(),
            reply_to: None,
            txn_id: "t3".to_owned(),
        })
        .await;
    assert!(
        matches!(refused, Err(Error::Unsupported(_))),
        "got {refused:?}"
    );

    // Backfill: from the initial sync's cursor, then from the page's end.
    let page = session
        .backfill(&portal, None, 50)
        .await
        .expect("first history page");
    let ids: Vec<&str> = page.messages.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["$old1", "$old2"], "oldest first inside the page");
    assert_eq!(page.cursor.as_deref(), Some("e1"));
    assert!(page.has_more);
    let older = session
        .backfill(&portal, page.cursor.clone(), 50)
        .await
        .expect("second page");
    assert_eq!(older.messages.len(), 1);
    assert!(!older.has_more);
    let pages = server.recorded("GET", "/messages");
    let froms: Vec<&str> = pages
        .iter()
        .filter_map(|page| page.query.get("from").map(String::as_str))
        .collect();
    assert_eq!(
        froms,
        ["p1", "e1"],
        "history pages follow the server's cursors"
    );
    assert!(
        pages
            .iter()
            .all(|page| page.query.get("dir").map(String::as_str) == Some("b"))
    );

    session.logout_remote().await.expect("logout");
    assert_eq!(session.user().map(|u| u.id), Some(ADA.to_owned()));

    // The state file survived, and a restart lists the cached chats right after connecting.
    assert!(dir.join("state.json").exists());
    drop(session);
    let mut again = matrix
        .connect(ctx(&secrets, &login_id, &dir))
        .await
        .expect("reconnects");
    let first = again.next().await.expect("connecting");
    assert!(matches!(
        first,
        Event::State {
            state: SessionState::Connecting,
            ..
        }
    ));
    let cached = collect(&mut again).await;
    assert!(cached.iter().any(|e| matches!(
        e,
        Event::Chat(meta) if meta.name == "General"
    )));
}
