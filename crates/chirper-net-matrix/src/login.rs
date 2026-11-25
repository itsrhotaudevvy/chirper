//! The login flows of Matrix: a password on a homeserver, single sign-on through the homeserver's
//! login page, and an access token the user already has. Every flow ends in [`Credentials`] stored
//! under the session secret, and in a login id derived from the MXID.

use chirper_bridge::model::{CookieField, CookieSource, InputField, LoginStep};
use chirper_bridge::{Error, LoginCtx, LoginInput, LoginProcess, Result};

use crate::api::auth::{self, anonymous};
use crate::api::rooms::segment;
use crate::api::{Api, CLIENT, Credentials, SECRET_SESSION};
use crate::ids;

/// The flow ids the UI shows, unchanged from the first release of this driver.
pub const FLOW_PASSWORD: &str = "password";
pub const FLOW_SSO: &str = "sso";
pub const FLOW_TOKEN: &str = "token";

const PASSWORD_STEP: &str = "fi.chirper.matrix.login.password";
const HOMESERVER_STEP: &str = "fi.chirper.matrix.login.homeserver";
const SSO_STEP: &str = "fi.chirper.matrix.login.sso";
const TOKEN_STEP: &str = "fi.chirper.matrix.login.token";
const FIELD_HOMESERVER: &str = "homeserver";
const FIELD_USER: &str = "user";
const FIELD_PASSWORD: &str = "password";
const FIELD_TOKEN: &str = "token";
/// The cookies-step field that carries the login token the redirect returns.
const FIELD_LOGIN_TOKEN: &str = "loginToken";
/// Where the homeserver sends the browser after sign-in. The webview never has to load it: the
/// login token is read from the URL the navigation reaches.
const SSO_CALLBACK: &str = "http://localhost/chirper-matrix-sso";
/// Matches the navigation to the callback, which carries the login token in its query.
const SSO_DONE_PATTERN: &str = r"localhost/chirper-matrix-sso\?loginToken=";
/// Reads the login token from the callback URL.
const SSO_EXTRACT_JS: &str = r#"new Promise(resolve => {
  const token = new URL(location.href).searchParams.get('loginToken')
  resolve(token ? { loginToken: token } : {})
})"#;
/// The browser identity the SSO page is shown with.
const SSO_USER_AGENT: &str = "Mozilla/5.0 (compatible; Chirper)";

/// The three ways in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    Password,
    Sso,
    Token,
}

/// The flow a flow id names, if it is one of ours.
pub fn flow_of(id: &str) -> Option<Flow> {
    match id {
        FLOW_PASSWORD => Some(Flow::Password),
        FLOW_SSO => Some(Flow::Sso),
        FLOW_TOKEN => Some(Flow::Token),
        _ => None,
    }
}

/// One login process. It keeps only the homeserver between steps; no secret is stored until the
/// login is complete.
pub struct MatrixLogin {
    ctx: LoginCtx,
    scheme: &'static str,
    flow: Flow,
    base: Option<String>,
    done: bool,
}

impl MatrixLogin {
    /// A process for `flow`. `scheme` is `https` in production (see [`auth::discover`]).
    pub fn new(flow: Flow, ctx: LoginCtx, scheme: &'static str) -> Self {
        Self {
            ctx,
            scheme,
            flow,
            base: None,
            done: false,
        }
    }

    async fn password(&self, input: &LoginInput) -> Result<LoginStep> {
        if input.values.is_empty() {
            return Ok(password_step());
        }
        let user = required(input, FIELD_USER, "enter your username")?;
        let password = input
            .values
            .get(FIELD_PASSWORD)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| Error::Auth("enter your password".to_owned()))?;
        let typed = field(input, FIELD_HOMESERVER);
        let server = match typed {
            Some(server) => server.to_owned(),
            None => ids::server_of(user).map(str::to_owned).ok_or_else(|| {
                Error::Auth("enter your homeserver, or a full @user:server ID".to_owned())
            })?,
        };
        let base = auth::discover(&self.ctx.http, self.scheme, &server).await?;
        let api = anonymous(self.ctx.http.clone(), &base);
        let answer = auth::login_password(&api, user, password).await?;
        self.store(Credentials {
            homeserver: base,
            user_id: answer.user_id,
            device_id: answer.device_id,
            access_token: answer.access_token,
            refresh_token: answer.refresh_token,
        })
    }

    async fn token(&self, input: &LoginInput) -> Result<LoginStep> {
        if input.values.is_empty() {
            return Ok(token_step());
        }
        let typed = required(input, FIELD_HOMESERVER, "enter your homeserver")?;
        let token = input
            .values
            .get(FIELD_TOKEN)
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .ok_or_else(|| Error::Auth("enter an access token".to_owned()))?;
        let base = auth::discover(&self.ctx.http, self.scheme, typed).await?;
        let api = Api::new(
            self.ctx.http.clone(),
            Credentials {
                homeserver: base.clone(),
                access_token: token.clone(),
                ..Credentials::default()
            },
            None,
        );
        let who = match auth::whoami(&api).await {
            Ok(who) => who,
            Err(Error::Auth(_)) => {
                return Err(Error::Auth("Matrix refused this access token".to_owned()));
            }
            Err(other) => return Err(other),
        };
        self.store(Credentials {
            homeserver: base,
            user_id: who.user_id,
            device_id: who.device_id.unwrap_or_default(),
            access_token: token,
            refresh_token: None,
        })
    }

    async fn sso(&mut self, input: &LoginInput) -> Result<LoginStep> {
        let Some(base) = self.base.clone() else {
            if input.values.is_empty() {
                return Ok(homeserver_step());
            }
            let typed = required(input, FIELD_HOMESERVER, "enter your homeserver")?;
            let base = auth::discover(&self.ctx.http, self.scheme, typed).await?;
            self.base = Some(base.clone());
            return Ok(sso_step(&base));
        };
        let Some(token) = input
            .cookies
            .get(FIELD_LOGIN_TOKEN)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
        else {
            return Ok(sso_step(&base));
        };
        let api = anonymous(self.ctx.http.clone(), &base);
        let answer = auth::login_token(&api, token).await?;
        self.store(Credentials {
            homeserver: base,
            user_id: answer.user_id,
            device_id: answer.device_id,
            access_token: answer.access_token,
            refresh_token: answer.refresh_token,
        })
    }

    /// Store the credentials under the session secret and complete the login under the MXID.
    fn store(&self, creds: Credentials) -> Result<LoginStep> {
        if !ids::is_user_id(&creds.user_id) {
            return Err(Error::Protocol(
                "Matrix answered with a malformed user ID".to_owned(),
            ));
        }
        let bytes = serde_json::to_vec(&creds)
            .map_err(|e| Error::Internal(format!("credentials do not encode: {e}")))?;
        self.ctx.set_secret(SECRET_SESSION, &bytes)?;
        Ok(LoginStep::Complete {
            login_id: ids::login_id(&creds.user_id),
        })
    }
}

#[async_trait::async_trait]
impl LoginProcess for MatrixLogin {
    async fn next(&mut self, input: LoginInput) -> Result<LoginStep> {
        if self.done {
            return Err(Error::Protocol("the login already finished".to_owned()));
        }
        let step = match self.flow {
            Flow::Password => self.password(&input).await?,
            Flow::Token => self.token(&input).await?,
            Flow::Sso => self.sso(&input).await?,
        };
        if step.is_complete() {
            self.done = true;
        }
        Ok(step)
    }
}

/// A submitted value, as given (passwords are never trimmed).
fn field<'a>(input: &'a LoginInput, id: &str) -> Option<&'a str> {
    input
        .values
        .get(id)
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
}

fn required<'a>(input: &'a LoginInput, id: &str, message: &str) -> Result<&'a str> {
    field(input, id).ok_or_else(|| Error::Auth(message.to_owned()))
}

fn text_field(id: &str, name: &str, description: &str) -> InputField {
    InputField {
        id: id.to_owned(),
        name: name.to_owned(),
        kind: "text".to_owned(),
        description: description.to_owned(),
        ..InputField::default()
    }
}

fn password_field(id: &str, name: &str, description: &str) -> InputField {
    InputField {
        kind: "password".to_owned(),
        ..text_field(id, name, description)
    }
}

fn homeserver_field() -> InputField {
    text_field(
        FIELD_HOMESERVER,
        "Homeserver",
        "The address of your homeserver, for example matrix.org.",
    )
}

fn password_step() -> LoginStep {
    LoginStep::UserInput {
        step_id: PASSWORD_STEP.to_owned(),
        instructions: "Sign in with your username and password. A full @user:server ID needs no \
            homeserver."
            .to_owned(),
        fields: vec![
            InputField {
                description: "Optional when the username is a full @user:server ID.".to_owned(),
                ..homeserver_field()
            },
            text_field(FIELD_USER, "Username", "Your username or full Matrix ID."),
            password_field(FIELD_PASSWORD, "Password", "Your account password."),
        ],
    }
}

fn homeserver_step() -> LoginStep {
    LoginStep::UserInput {
        step_id: HOMESERVER_STEP.to_owned(),
        instructions: "Enter the address of the homeserver your account is on.".to_owned(),
        fields: vec![homeserver_field()],
    }
}

fn token_step() -> LoginStep {
    LoginStep::UserInput {
        step_id: TOKEN_STEP.to_owned(),
        instructions: "Paste an access token from a session you already have.".to_owned(),
        fields: vec![
            homeserver_field(),
            password_field(
                FIELD_TOKEN,
                "Access token",
                "A token from an existing session.",
            ),
        ],
    }
}

/// The homeserver's SSO page, shown in the login webview.
fn sso_step(base: &str) -> LoginStep {
    LoginStep::Cookies {
        step_id: SSO_STEP.to_owned(),
        instructions:
            "Sign in on your homeserver's page. The window closes by itself once you are \
            signed in."
                .to_owned(),
        url: format!(
            "{base}{CLIENT}/login/sso/redirect?redirectUrl={}",
            segment(SSO_CALLBACK)
        ),
        user_agent: SSO_USER_AGENT.to_owned(),
        fields: vec![CookieField {
            id: FIELD_LOGIN_TOKEN.to_owned(),
            required: true,
            sources: vec![CookieSource {
                kind: "javascript".to_owned(),
                name: FIELD_LOGIN_TOKEN.to_owned(),
                cookie_domain: String::new(),
            }],
        }],
        extract_js: SSO_EXTRACT_JS.to_owned(),
        wait_for_url_pattern: SSO_DONE_PATTERN.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flow_ids_are_stable() {
        assert_eq!(flow_of("password"), Some(Flow::Password));
        assert_eq!(flow_of("sso"), Some(Flow::Sso));
        assert_eq!(flow_of("token"), Some(Flow::Token));
        assert_eq!(flow_of("qr"), None);
    }

    #[test]
    fn the_sso_page_returns_to_our_callback() {
        match sso_step("https://matrix.example") {
            LoginStep::Cookies { url, fields, .. } => {
                assert!(url.starts_with(
                    "https://matrix.example/_matrix/client/v3/login/sso/redirect?redirectUrl="
                ));
                assert!(url.contains("chirper-matrix-sso"));
                assert_eq!(fields[0].id, FIELD_LOGIN_TOKEN);
            }
            other => panic!("expected a cookies step, got {other:?}"),
        }
    }
}
