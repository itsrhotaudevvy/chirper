//! Homeserver discovery and the login endpoints: password, login token (SSO) and whoami.

use reqwest::Method;
use serde::Deserialize;
use serde_json::json;

use chirper_bridge::{Error, Result};

use super::wire::{LoginAnswer, Profile, WhoAmI};
use super::{Api, Body, CLIENT, Credentials, Reply, check, network_error, parse};

/// The device name a login gives itself on the homeserver.
pub const DEVICE_NAME: &str = "Chirper";

/// Resolve what the user typed to a homeserver base URL.
///
/// A typed `https://` or `http://` URL is used as it is. A server name (or the server part of an
/// MXID) goes through `.well-known/matrix/client` on `scheme` (always `https` in production); a
/// missing or unusable discovery document falls back to the name itself, as clients do.
pub async fn discover(http: &reqwest::Client, scheme: &str, typed: &str) -> Result<String> {
    let typed = typed.trim().trim_end_matches('/');
    if typed.starts_with("https://") || typed.starts_with("http://") {
        return Ok(typed.to_owned());
    }
    let name = typed.split('/').next().unwrap_or_default();
    if name.is_empty() || name.contains(char::is_whitespace) {
        return Err(Error::Auth("that is not a homeserver name".to_owned()));
    }
    let url = format!("{scheme}://{name}/.well-known/matrix/client");
    let response = http.get(url).send().await.map_err(network_error)?;
    if response.status().is_success() {
        let bytes = response.bytes().await.map_err(network_error)?;
        if let Some(base) = well_known_base(&bytes) {
            return Ok(base);
        }
    }
    Ok(format!("{scheme}://{name}"))
}

#[derive(Deserialize)]
struct WellKnown {
    #[serde(rename = "m.homeserver")]
    homeserver: Option<Homeserver>,
}

#[derive(Deserialize)]
struct Homeserver {
    base_url: String,
}

/// The `m.homeserver.base_url` of a discovery document, when it is a usable absolute URL.
fn well_known_base(bytes: &[u8]) -> Option<String> {
    let document: WellKnown = serde_json::from_slice(bytes).ok()?;
    let base = document.homeserver?.base_url;
    let base = base.trim().trim_end_matches('/');
    let usable = base.starts_with("https://") || base.starts_with("http://");
    (usable && !base.contains(char::is_whitespace)).then(|| base.to_owned())
}

/// An unauthenticated client for `homeserver`, used by the login steps.
pub fn anonymous(http: reqwest::Client, homeserver: &str) -> Api {
    Api::new(
        http,
        Credentials {
            homeserver: homeserver.to_owned(),
            ..Credentials::default()
        },
        None,
    )
}

/// Map a login answer: bad credentials and deactivated accounts are auth failures, everything
/// else goes through the general mapping.
fn login_check(reply: &Reply) -> Result<()> {
    if matches!(reply.status.as_u16(), 401 | 403) {
        return Err(Error::Auth("Matrix refused these login details".to_owned()));
    }
    check(reply)
}

/// `m.login.password`. `user` may be a localpart or a full MXID.
pub async fn login_password(api: &Api, user: &str, password: &str) -> Result<LoginAnswer> {
    let body = Body::Json(json!({
        "type": "m.login.password",
        "identifier": { "type": "m.id.user", "user": user },
        "password": password,
        "initial_device_display_name": DEVICE_NAME,
        "refresh_token": true,
    }));
    login(api, body).await
}

/// `m.login.token`, with the token an SSO round trip returned.
pub async fn login_token(api: &Api, token: &str) -> Result<LoginAnswer> {
    let body = Body::Json(json!({
        "type": "m.login.token",
        "token": token,
        "initial_device_display_name": DEVICE_NAME,
        "refresh_token": true,
    }));
    login(api, body).await
}

async fn login(api: &Api, body: Body) -> Result<LoginAnswer> {
    let reply = api
        .request(Method::POST, &format!("{CLIENT}/login"), body)
        .await?;
    login_check(&reply)?;
    parse(&reply.body)
}

/// `GET /account/whoami`: validates the access token and names the device it belongs to.
pub async fn whoami(api: &Api) -> Result<WhoAmI> {
    api.json(
        Method::GET,
        &format!("{CLIENT}/account/whoami"),
        Body::Empty,
    )
    .await
}

/// `GET /profile/{user}`: the display name, best effort.
pub async fn profile(api: &Api, user_id: &str) -> Result<Profile> {
    let path = format!("{CLIENT}/profile/{}", super::rooms::segment(user_id));
    api.json(Method::GET, &path, Body::Empty).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_discovery_document_gives_its_base_url() {
        let doc = br#"{"m.homeserver":{"base_url":"https://matrix.example.org/"}}"#;
        assert_eq!(
            well_known_base(doc).as_deref(),
            Some("https://matrix.example.org")
        );
    }

    #[test]
    fn unusable_discovery_documents_are_ignored() {
        assert_eq!(well_known_base(b"not json"), None);
        assert_eq!(
            well_known_base(br#"{"m.homeserver":{"base_url":"ftp://x"}}"#),
            None
        );
        assert_eq!(well_known_base(br#"{"other":true}"#), None);
    }
}
