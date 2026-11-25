//! The cookie logins of the Meta drivers: the user signs in in a web view, the cookies come back, and
//! the driver checks them against the account's bootstrap page before the login exists.
//!
//! The steps, cookie names, URLs and wait patterns are the reference's (`pkg/connector/login.go`,
//! `pkg/igconnector/login.go`, `pkg/messagix/cookies/cookies.go`, AGPL-3.0, mautrix-meta). The
//! stored secret is `cookies`: `{"platform": …, "cookies": {…}}`.

use std::collections::BTreeMap;

use async_trait::async_trait;
use chirper_bridge::model::{CookieField, CookieSource, LoginStep};
use chirper_bridge::network::LoginInput;
use chirper_bridge::{Error, LoginCtx, LoginProcess, Result};
use serde::{Deserialize, Serialize};

use crate::http::get_page;
use crate::page::{self, USER_AGENT};

/// The step id of the cookie step, from the reference's `LoginStepIDCookies`.
pub const STEP_COOKIES: &str = "fi.mau.meta.cookies";
/// The step id of the completed login, from the reference's `LoginStepIDComplete`.
pub const STEP_COMPLETE: &str = "fi.mau.meta.complete";
/// The secret the cookies are stored under.
pub const SECRET: &str = "cookies";

/// Which account page a cookie login is checked against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Viewer {
    /// Facebook or Messenger: the account's user id must equal the `c_user` cookie.
    Messenger,
    /// Instagram: the inbox names a viewer whose id is the `ds_user_id` cookie.
    Instagram,
}

/// Everything one cookie flow asks and checks.
#[derive(Clone, Copy, Debug)]
pub struct CookieSpec {
    /// The platform name stored with the cookies.
    pub platform: &'static str,
    /// The cookie domain the fields are read from.
    pub domain: &'static str,
    /// The page the web view opens.
    pub url: &'static str,
    /// The URL pattern that means the user has finished logging in.
    pub wait_for_url_pattern: &'static str,
    /// The page the cookies are checked against.
    pub check_url: &'static str,
    /// The cookies every login needs.
    pub required: &'static [&'static str],
    /// The cookies sent along when present.
    pub optional: &'static [&'static str],
    pub viewer: Viewer,
}

/// The facebook.com flow.
pub const FACEBOOK: CookieSpec = CookieSpec {
    platform: "facebook",
    domain: "facebook.com",
    url: "https://www.facebook.com/",
    wait_for_url_pattern: r"^https://www\.facebook\.com/(?:messages/(?:e2ee/)?(?:t/[0-9]+/?)?)?(?:\?.*)?$",
    check_url: "https://www.facebook.com/messages",
    required: &["xs", "c_user", "datr"],
    optional: &[],
    viewer: Viewer::Messenger,
};

/// The messenger.com flow.
pub const MESSENGER: CookieSpec = CookieSpec {
    platform: "messenger",
    domain: "messenger.com",
    url: "https://www.messenger.com/?no_redirect=true",
    wait_for_url_pattern: r"^https://www\.messenger\.com/(?:e2ee/)?(?:t/[0-9]+/?)?(?:\?.*)?$",
    check_url: "https://www.messenger.com/",
    required: &["xs", "c_user", "datr"],
    optional: &[],
    viewer: Viewer::Messenger,
};

/// The instagram.com flow.
pub const INSTAGRAM: CookieSpec = CookieSpec {
    platform: "instagram",
    domain: "instagram.com",
    url: "https://www.instagram.com/accounts/login/",
    wait_for_url_pattern: r"^https://www\.instagram\.com/(?:direct/(?:inbox/|t/[0-9]+/)?|accounts/onetap/)?(?:\?.*)?$",
    check_url: "https://www.instagram.com/direct/inbox/",
    required: &["sessionid", "csrftoken", "ds_user_id"],
    optional: &["rur", "shbid", "shbts", "mid", "ig_did"],
    viewer: Viewer::Instagram,
};

/// The stored cookies of one login.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Stored {
    pub platform: String,
    pub cookies: BTreeMap<String, String>,
}

/// Read the cookies a login stored. Missing or unreadable cookies are an authentication failure.
pub fn load(ctx: &LoginCtx) -> Result<Stored> {
    let bytes = ctx
        .get_secret(SECRET)?
        .ok_or_else(|| Error::Auth("no cookies are stored for this login".to_owned()))?;
    serde_json::from_slice(&bytes)
        .map_err(|_| Error::Auth("the stored cookies cannot be read".to_owned()))
}

/// The cookie login: one cookie step, then the account is checked and the login completes.
pub struct CookieLogin {
    ctx: LoginCtx,
    spec: CookieSpec,
    /// The page the cookies are checked against; the spec's page unless a test points it elsewhere.
    check_url: String,
    finished: bool,
}

impl CookieLogin {
    pub fn new(ctx: LoginCtx, spec: CookieSpec) -> Self {
        Self {
            ctx,
            check_url: spec.check_url.to_owned(),
            spec,
            finished: false,
        }
    }

    /// Check the cookies against another page (a local test server).
    pub fn with_check_url(mut self, url: impl Into<String>) -> Self {
        self.check_url = url.into();
        self
    }

    fn cookie_step(&self) -> LoginStep {
        let field = |name: &&str, required: bool| CookieField {
            id: (*name).to_owned(),
            required,
            sources: vec![CookieSource {
                kind: "cookie".to_owned(),
                name: (*name).to_owned(),
                cookie_domain: self.spec.domain.to_owned(),
            }],
        };
        let fields = self
            .spec
            .required
            .iter()
            .map(|name| field(name, true))
            .chain(self.spec.optional.iter().map(|name| field(name, false)))
            .collect();
        LoginStep::Cookies {
            step_id: STEP_COOKIES.to_owned(),
            instructions: format!(
                "Log in to {} in the window. The cookies are stored in the system credential store.",
                self.spec.domain
            ),
            url: self.spec.url.to_owned(),
            user_agent: USER_AGENT.to_owned(),
            fields,
            extract_js: String::new(),
            wait_for_url_pattern: self.spec.wait_for_url_pattern.to_owned(),
        }
    }

    /// Check the cookies against the account page and return the login id they belong to.
    async fn verify(&self, cookies: &BTreeMap<String, String>) -> Result<String> {
        let html = get_page(&self.ctx.http, &self.check_url, cookies).await?;
        match self.spec.viewer {
            Viewer::Messenger => {
                let bootstrap = page::parse(&html)?;
                let c_user = cookies.get("c_user").map_or("", String::as_str);
                if bootstrap.user_id != c_user {
                    return Err(Error::Auth(
                        "the logged-in account does not match the cookies".to_owned(),
                    ));
                }
                Ok(bootstrap.user_id)
            }
            Viewer::Instagram => {
                let viewer = page::parse_instagram(&html)?;
                let ds_user_id = cookies.get("ds_user_id").map_or("", String::as_str);
                if viewer.id != ds_user_id {
                    return Err(Error::Auth(
                        "the logged-in account does not match the cookies".to_owned(),
                    ));
                }
                if viewer.own_fbid == 0 {
                    return Err(Error::Protocol(
                        "the account has no own Facebook id".to_owned(),
                    ));
                }
                Ok(viewer.own_fbid.to_string())
            }
        }
    }
}

#[async_trait]
impl LoginProcess for CookieLogin {
    async fn next(&mut self, input: LoginInput) -> Result<LoginStep> {
        if self.finished {
            return Err(Error::Protocol("the login already finished".to_owned()));
        }
        if input.cookies.is_empty() {
            return Ok(self.cookie_step());
        }
        let cookies: BTreeMap<String, String> = input
            .cookies
            .into_iter()
            .map(|(name, value)| (name, value.trim().to_owned()))
            .filter(|(_, value)| !value.is_empty())
            .collect();
        let missing: Vec<&str> = self
            .spec
            .required
            .iter()
            .copied()
            .filter(|name| !cookies.contains_key(*name))
            .collect();
        if !missing.is_empty() {
            // The names are not secret; the values never appear in an error.
            return Err(Error::Auth(format!(
                "missing cookies: {}",
                missing.join(", ")
            )));
        }
        let login_id = self.verify(&cookies).await?;
        let stored = Stored {
            platform: self.spec.platform.to_owned(),
            cookies,
        };
        let bytes = serde_json::to_vec(&stored)
            .map_err(|err| Error::Internal(format!("cookies do not serialise: {err}")))?;
        self.ctx.set_secret(SECRET, &bytes)?;
        self.finished = true;
        Ok(LoginStep::Complete { login_id })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use chirper_bridge::network::{LoginInput, Secrets};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use zeroize::Zeroizing;

    use super::*;

    /// Secrets kept in memory, keyed like the runtime keys them.
    #[derive(Default)]
    struct MemorySecrets(Mutex<HashMap<String, Vec<u8>>>);

    impl Secrets for MemorySecrets {
        fn get(&self, key: &str) -> Result<Option<Zeroizing<Vec<u8>>>> {
            let map = self
                .0
                .lock()
                .map_err(|_| Error::Internal("poisoned".to_owned()))?;
            Ok(map.get(key).map(|value| Zeroizing::new(value.clone())))
        }

        fn set(&self, key: &str, value: &[u8]) -> Result<()> {
            let mut map = self
                .0
                .lock()
                .map_err(|_| Error::Internal("poisoned".to_owned()))?;
            map.insert(key.to_owned(), value.to_vec());
            Ok(())
        }

        fn delete(&self, key: &str) -> Result<()> {
            let mut map = self
                .0
                .lock()
                .map_err(|_| Error::Internal("poisoned".to_owned()))?;
            map.remove(key);
            Ok(())
        }
    }

    fn ctx(secrets: Arc<MemorySecrets>) -> LoginCtx {
        LoginCtx {
            network: "instagram".to_owned(),
            login_id: "new".to_owned(),
            data_dir: PathBuf::from("/nonexistent-test-dir"),
            secrets,
            http: reqwest::Client::new(),
        }
    }

    /// A local server that answers every request with `status` and `body`.
    async fn serve(status: u16, body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let mut request = Vec::new();
                let mut chunk = [0_u8; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    match stream.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(read) => request.extend_from_slice(&chunk[..read]),
                    }
                }
                let reply = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });
        format!("http://{address}/page")
    }

    const INBOX: &str = r#"<script>{"__bbox":{"define":[
        ["PolarisViewer",null,{"id":"5551","data":{"fbid":"777","username":"ada.ig","full_name":"Ada"}},1],
        ["CurrentUserInitialData",null,{"IG_USER_EIMU":"777","NON_FACEBOOK_USER_ID":"777"},2]
    ]}}</script>"#;

    const BOOTSTRAP: &str = r#"<script>{"__bbox":{"define":[
        ["CurrentUserInitialData",null,{"USER_ID":"100","NAME":"Ada","APP_ID":"1"},1]
    ]}}</script>"#;

    fn cookies(pairs: &[(&str, &str)]) -> LoginInput {
        LoginInput::cookies(
            pairs
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
        )
    }

    #[tokio::test]
    async fn the_first_step_asks_for_the_reference_cookies_on_the_reference_page() {
        let secrets = Arc::new(MemorySecrets::default());
        let mut login = CookieLogin::new(ctx(secrets), INSTAGRAM);
        let LoginStep::Cookies {
            step_id,
            url,
            fields,
            wait_for_url_pattern,
            ..
        } = login.next(LoginInput::start()).await.expect("first step")
        else {
            panic!("expected a cookie step");
        };
        assert_eq!(step_id, STEP_COOKIES);
        assert_eq!(url, "https://www.instagram.com/accounts/login/");
        assert!(wait_for_url_pattern.starts_with("^https://www\\.instagram\\.com/"));
        let required: Vec<&str> = fields
            .iter()
            .filter(|f| f.required)
            .map(|f| f.id.as_str())
            .collect();
        assert_eq!(required, ["sessionid", "csrftoken", "ds_user_id"]);
        let optional = fields.iter().filter(|f| !f.required).count();
        assert_eq!(optional, 5);
        assert_eq!(fields[0].sources[0].cookie_domain, "instagram.com");
    }

    #[tokio::test]
    async fn missing_required_cookies_name_them_and_store_nothing() {
        let secrets = Arc::new(MemorySecrets::default());
        let mut login = CookieLogin::new(ctx(secrets.clone()), INSTAGRAM);
        let err = login
            .next(cookies(&[("sessionid", "s"), ("ds_user_id", "5551")]))
            .await
            .expect_err("missing csrftoken");
        match err {
            Error::Auth(message) => assert_eq!(message, "missing cookies: csrftoken"),
            other => panic!("expected an auth error, got {other:?}"),
        }
        assert!(secrets.0.lock().expect("lock").is_empty());
    }

    #[tokio::test]
    async fn an_instagram_login_completes_with_the_own_facebook_id() {
        let url = serve(200, INBOX).await;
        let secrets = Arc::new(MemorySecrets::default());
        let mut login = CookieLogin::new(ctx(secrets.clone()), INSTAGRAM).with_check_url(url);
        let step = login
            .next(cookies(&[
                ("sessionid", "s"),
                ("csrftoken", "c"),
                ("ds_user_id", "5551"),
            ]))
            .await
            .expect("completes");
        let LoginStep::Complete { login_id } = step else {
            panic!("expected completion");
        };
        assert_eq!(login_id, "777");
        let stored = secrets
            .get("instagram/new/cookies")
            .expect("reads")
            .expect("stored");
        let stored: Stored = serde_json::from_slice(&stored).expect("json");
        assert_eq!(stored.platform, "instagram");
        assert_eq!(
            stored.cookies.get("ds_user_id").map(String::as_str),
            Some("5551")
        );
    }

    #[tokio::test]
    async fn cookies_of_another_account_are_refused() {
        let url = serve(200, INBOX).await;
        let secrets = Arc::new(MemorySecrets::default());
        let mut login = CookieLogin::new(ctx(secrets.clone()), INSTAGRAM).with_check_url(url);
        let err = login
            .next(cookies(&[
                ("sessionid", "s"),
                ("csrftoken", "c"),
                ("ds_user_id", "9999"),
            ]))
            .await
            .expect_err("different account");
        assert!(matches!(err, Error::Auth(_)));
        assert!(secrets.0.lock().expect("lock").is_empty());
    }

    #[tokio::test]
    async fn a_refused_page_is_an_authentication_failure() {
        let url = serve(401, "").await;
        let secrets = Arc::new(MemorySecrets::default());
        let mut login = CookieLogin::new(ctx(secrets), MESSENGER).with_check_url(url);
        let err = login
            .next(cookies(&[("xs", "x"), ("c_user", "100"), ("datr", "d")]))
            .await
            .expect_err("refused");
        assert!(matches!(err, Error::Auth(_)));
    }

    #[tokio::test]
    async fn a_messenger_login_completes_with_the_user_id() {
        let url = serve(200, BOOTSTRAP).await;
        let secrets = Arc::new(MemorySecrets::default());
        let mut login = CookieLogin::new(ctx(secrets), FACEBOOK).with_check_url(url);
        let step = login
            .next(cookies(&[("xs", "x"), ("c_user", "100"), ("datr", "d")]))
            .await
            .expect("completes");
        assert!(matches!(step, LoginStep::Complete { login_id } if login_id == "100"));
    }

    #[tokio::test]
    async fn a_finished_login_takes_no_more_input() {
        let url = serve(200, BOOTSTRAP).await;
        let secrets = Arc::new(MemorySecrets::default());
        let mut login = CookieLogin::new(ctx(secrets), FACEBOOK).with_check_url(url);
        let input = cookies(&[("xs", "x"), ("c_user", "100"), ("datr", "d")]);
        login.next(input.clone()).await.expect("completes");
        assert!(matches!(login.next(input).await, Err(Error::Protocol(_))));
    }
}
