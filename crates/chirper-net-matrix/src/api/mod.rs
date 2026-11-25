//! The Matrix Client-Server API client: one place for the homeserver, the access token and its
//! refresh, rate limits, and the mapping of every answer onto the bridge's errors.
//!
//! Nothing here logs a token or a response body. Error messages carry the Matrix `errcode` only,
//! and only when it has the shape of an errcode, so a homeserver cannot smuggle text into them.

pub mod auth;
pub mod media;
pub mod rooms;
pub mod wire;

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use log::debug;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, RETRY_AFTER};
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use chirper_bridge::{Error, LoginCtx, Result, Secrets};

/// The secret that holds the [`Credentials`] of a login, as JSON.
pub const SECRET_SESSION: &str = "session";
/// The client API prefix every endpoint of this module is under.
pub const CLIENT: &str = "/_matrix/client/v3";
/// Times one request is repeated after a 429 whose wait is short enough to honour.
const MAX_RATE_RETRIES: u32 = 3;
/// The longest 429 wait the client sleeps through; longer ones go back to the caller.
const MAX_RETRY_WAIT_MS: u64 = 60_000;
/// Wait used when a 429 says nothing about how long to wait.
const DEFAULT_RETRY_MS: u64 = 1_000;
/// Largest body the client reads: a media download plus a little slack.
pub const MAX_BODY_BYTES: usize = media::MAX_MEDIA_BYTES + (1 << 20);

/// What a login holds: the homeserver, the identity, and the tokens. Stored as one JSON secret.
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Credentials {
    /// The homeserver base URL, without a trailing slash.
    pub homeserver: String,
    pub user_id: String,
    pub device_id: String,
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("homeserver", &self.homeserver)
            .field("user_id", &"[redacted]")
            .field("device_id", &"[redacted]")
            .field("access_token", &"[redacted]")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[redacted]"),
            )
            .finish()
    }
}

/// Where refreshed tokens are written back: the login's secret store.
#[derive(Clone)]
pub struct Store {
    secrets: Arc<dyn Secrets>,
    key: String,
}

impl Store {
    /// The store of a login's session secret.
    pub fn of(ctx: &LoginCtx) -> Self {
        Self {
            secrets: ctx.secrets.clone(),
            key: ctx.secret_key(SECRET_SESSION),
        }
    }
}

/// A request body. `Raw` is kept in an `Arc` so a retried request can send it again.
pub enum Body {
    Empty,
    Json(Value),
    Raw { data: Arc<Vec<u8>>, mime: String },
}

/// One answered request, before its status is mapped.
pub struct Reply {
    pub status: StatusCode,
    headers: HeaderMap,
    pub body: Vec<u8>,
}

/// A client for one homeserver, optionally with a login whose tokens it keeps fresh.
#[derive(Clone)]
pub struct Api {
    http: reqwest::Client,
    creds: Arc<Mutex<Credentials>>,
    store: Option<Store>,
}

impl fmt::Debug for Api {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Api").finish_non_exhaustive()
    }
}

impl Api {
    /// A client for `creds`. `store` is where a refreshed token is saved; without it a refresh
    /// still works for this client but is not remembered.
    pub fn new(http: reqwest::Client, creds: Credentials, store: Option<Store>) -> Self {
        Self {
            http,
            creds: Arc::new(Mutex::new(creds)),
            store,
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, Credentials>> {
        self.creds
            .lock()
            .map_err(|_| Error::Internal("the Matrix credentials are unavailable".to_owned()))
    }

    /// A copy of the credentials as they are now.
    pub fn credentials(&self) -> Result<Credentials> {
        Ok(self.lock()?.clone())
    }

    /// Send one request, repeating it after a short 429 wait or once after a token refresh.
    /// The answer comes back unmapped; [`check`] decides what it means.
    pub async fn request(&self, method: Method, path: &str, body: Body) -> Result<Reply> {
        let mut rate_retries = 0;
        let mut refreshed = false;
        loop {
            let creds = self.credentials()?;
            let auth = (!creds.access_token.is_empty()).then_some(creds.access_token.as_str());
            let reply = self
                .send_once(&method, &creds.homeserver, path, &body, auth)
                .await?;
            if reply.status == StatusCode::TOO_MANY_REQUESTS && rate_retries < MAX_RATE_RETRIES {
                let wait = retry_after_ms(&reply);
                if wait <= MAX_RETRY_WAIT_MS {
                    debug!("matrix: rate limited on {method} {path}, retrying in {wait} ms");
                    rate_retries += 1;
                    tokio::time::sleep(Duration::from_millis(wait)).await;
                    continue;
                }
            }
            let soft_logout = error_code(&reply.body).as_deref() == Some("M_UNKNOWN_TOKEN");
            if reply.status == StatusCode::UNAUTHORIZED
                && soft_logout
                && !refreshed
                && creds.refresh_token.is_some()
            {
                self.refresh().await?;
                refreshed = true;
                continue;
            }
            return Ok(reply);
        }
    }

    async fn send_once(
        &self,
        method: &Method,
        base: &str,
        path: &str,
        body: &Body,
        auth: Option<&str>,
    ) -> Result<Reply> {
        let mut request = self.http.request(method.clone(), format!("{base}{path}"));
        if let Some(token) = auth {
            request = request.header(AUTHORIZATION, format!("Bearer {token}"));
        }
        request = match body {
            Body::Empty => request,
            Body::Json(value) => request.json(value),
            Body::Raw { data, mime } => request
                .header(CONTENT_TYPE, mime.as_str())
                .body(data.to_vec()),
        };
        let mut response = request.send().await.map_err(network_error)?;
        let status = response.status();
        let headers = response.headers().clone();
        let (body, truncated) = read_capped(&mut response).await?;
        if truncated && status.is_success() {
            return Err(Error::Protocol("the Matrix answer is too large".to_owned()));
        }
        Ok(Reply {
            status,
            headers,
            body,
        })
    }

    /// A request whose answer is a JSON document.
    pub async fn json<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Body,
    ) -> Result<T> {
        let reply = self.request(method, path, body).await?;
        check(&reply)?;
        parse(&reply.body)
    }

    /// A request whose answer is not used.
    pub async fn empty(&self, method: Method, path: &str, body: Body) -> Result<()> {
        let reply = self.request(method, path, body).await?;
        check(&reply)
    }

    /// Exchange the refresh token for a new access token, and keep the one the server returns.
    async fn refresh(&self) -> Result<()> {
        let creds = self.credentials()?;
        let refresh = creds
            .refresh_token
            .clone()
            .ok_or_else(|| Error::Auth("no refresh token is stored".to_owned()))?;
        let body = Body::Json(json!({ "refresh_token": refresh }));
        let reply = self
            .send_once(
                &Method::POST,
                &creds.homeserver,
                &format!("{CLIENT}/refresh"),
                &body,
                None,
            )
            .await?;
        if reply.status == StatusCode::UNAUTHORIZED {
            return Err(Error::Auth("Matrix refused the refresh token".to_owned()));
        }
        check(&reply)?;
        let fresh: wire::Refreshed = parse(&reply.body)?;
        let updated = {
            let mut guard = self.lock()?;
            guard.access_token = fresh.access_token;
            if let Some(token) = fresh.refresh_token {
                guard.refresh_token = Some(token);
            }
            guard.clone()
        };
        self.persist(&updated)
    }

    /// Write the credentials to the login's secret store, when there is one.
    pub fn persist(&self, creds: &Credentials) -> Result<()> {
        let Some(store) = &self.store else {
            return Ok(());
        };
        let bytes = serde_json::to_vec(creds)
            .map_err(|e| Error::Internal(format!("credentials do not encode: {e}")))?;
        store.secrets.set(&store.key, &bytes)
    }
}

/// Map an answer onto the bridge's errors. Only a 2xx answer passes.
pub fn check(reply: &Reply) -> Result<()> {
    if reply.status.is_success() {
        return Ok(());
    }
    let code = error_code(&reply.body).unwrap_or_else(|| "no errcode".to_owned());
    match reply.status.as_u16() {
        401 => Err(Error::Auth(format!(
            "Matrix refused the access token ({code})"
        ))),
        // A missing permission is about one room, so it must not log the whole account out.
        403 => Err(Error::Protocol(format!(
            "Matrix did not allow this action ({code})"
        ))),
        429 => Err(Error::RateLimited {
            retry_after_ms: retry_after_ms(reply),
        }),
        500..=599 => Err(Error::Network(format!("Matrix answered {}", reply.status))),
        status => Err(Error::Protocol(format!(
            "Matrix answered {status} ({code})"
        ))),
    }
}

/// Decode a JSON answer. A body that does not parse is a protocol error.
pub fn parse<T: DeserializeOwned>(body: &[u8]) -> Result<T> {
    serde_json::from_slice(body).map_err(|_| Error::Protocol("unreadable Matrix answer".to_owned()))
}

/// The `errcode` of an error body, when it has the shape of one (`M_LIMIT_EXCEEDED`).
pub fn error_code(body: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(body).ok()?;
    let code = value.get("errcode")?.as_str()?;
    let shaped = code.len() <= 48 && code.bytes().all(|b| b.is_ascii_uppercase() || b == b'_');
    shaped.then(|| code.to_owned())
}

/// How long a 429 asks to wait, in milliseconds: the body's `retry_after_ms`, else `Retry-After`.
pub fn retry_after_ms(reply: &Reply) -> u64 {
    let from_body = serde_json::from_slice::<Value>(&reply.body)
        .ok()
        .and_then(|value| value.get("retry_after_ms").and_then(Value::as_u64));
    let from_header = reply
        .headers
        .get(RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|text| text.trim().parse::<u64>().ok())
        .map(|secs| secs.saturating_mul(1000));
    from_body.or(from_header).unwrap_or(DEFAULT_RETRY_MS)
}

/// Read a body up to [`MAX_BODY_BYTES`]. The flag says whether it was cut short.
async fn read_capped(response: &mut reqwest::Response) -> Result<(Vec<u8>, bool)> {
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network_error)? {
        let room = MAX_BODY_BYTES.saturating_sub(data.len());
        if chunk.len() > room {
            data.extend_from_slice(chunk.get(..room).unwrap_or_default());
            return Ok((data, true));
        }
        data.extend_from_slice(&chunk);
    }
    Ok((data, false))
}

/// A transport failure is worth retrying; anything the request itself got wrong is not.
pub fn network_error(err: reqwest::Error) -> Error {
    if err.is_timeout() || err.is_connect() || err.is_request() {
        Error::Network(err.to_string())
    } else {
        Error::Protocol(err.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(status: u16, headers: HeaderMap, body: &str) -> Reply {
        Reply {
            status: StatusCode::from_u16(status).expect("valid status"),
            headers,
            body: body.as_bytes().to_vec(),
        }
    }

    #[test]
    fn status_mapping_follows_the_bridge_rules() {
        let none = HeaderMap::new();
        assert!(check(&reply(200, none.clone(), "{}")).is_ok());
        assert!(matches!(
            check(&reply(401, none.clone(), r#"{"errcode":"M_UNKNOWN_TOKEN"}"#)),
            Err(Error::Auth(message)) if message.contains("M_UNKNOWN_TOKEN")
        ));
        // A 403 is about one room, never the account.
        assert!(matches!(
            check(&reply(403, none.clone(), r#"{"errcode":"M_FORBIDDEN"}"#)),
            Err(Error::Protocol(_))
        ));
        assert!(matches!(
            check(&reply(503, none.clone(), "")),
            Err(Error::Network(_))
        ));
        assert!(matches!(
            check(&reply(400, none, "not json")),
            Err(Error::Protocol(_))
        ));
    }

    #[test]
    fn rate_limits_read_the_body_then_the_header() {
        let none = HeaderMap::new();
        let body = reply(
            429,
            none.clone(),
            r#"{"errcode":"M_LIMIT_EXCEEDED","retry_after_ms":2500}"#,
        );
        assert!(matches!(
            check(&body),
            Err(Error::RateLimited {
                retry_after_ms: 2500
            })
        ));
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, "3".parse().expect("header value"));
        assert_eq!(retry_after_ms(&reply(429, headers, "")), 3000);
        assert_eq!(retry_after_ms(&reply(429, none, "")), DEFAULT_RETRY_MS);
    }

    #[test]
    fn only_errcode_shaped_codes_reach_messages() {
        assert_eq!(
            error_code(br#"{"errcode":"M_FORBIDDEN"}"#).as_deref(),
            Some("M_FORBIDDEN")
        );
        assert_eq!(error_code(br#"{"errcode":"see me: token=abc"}"#), None);
        assert_eq!(error_code(b"not json"), None);
    }

    #[test]
    fn credentials_never_print_their_tokens() {
        let creds = Credentials {
            homeserver: "https://matrix.example".to_owned(),
            user_id: "@ada:matrix.example".to_owned(),
            device_id: "DEV".to_owned(),
            access_token: "syt_secret".to_owned(),
            refresh_token: Some("refresh_secret".to_owned()),
        };
        let shown = format!("{creds:?}");
        assert!(!shown.contains("syt_secret"));
        assert!(!shown.contains("refresh_secret"));
        assert!(shown.contains("https://matrix.example"));
    }
}
