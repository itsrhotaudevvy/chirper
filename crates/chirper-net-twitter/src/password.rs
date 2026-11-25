//! The password login: X's own sign-in (JetFuel), with the Castle anti-bot tokens that the app's
//! web view produces. Steps: credentials, browser identity, Castle tokens, then the JetFuel
//! identifier and password, with a verification-code round when X asks for one.
//!
//! Reference: `connector/login.go` (password steps and step ids), `connector/castle_token_webview.go`,
//! `connector/castle_token.js` (copied, see its header), `twittermeow/login_jetfuel.go`,
//! `twittermeow/castle_token.go`. Not ported: the auth-method chooser (X offers several
//! verification methods; the driver takes the code challenge X sends) and the Juicebox PIN, which
//! belongs to XChat.

use std::collections::VecDeque;

use async_trait::async_trait;
use regex::Regex;
use reqwest::Method;
use reqwest::header::SET_COOKIE;

use chirper_bridge::model::{CookieField, CookieSource, InputField, LoginStep};
use chirper_bridge::{Error, LoginCtx, LoginInput, LoginProcess, Result};

use crate::api::cookies::{AUTH_TOKEN, Cookies};
use crate::api::query::Query;
use crate::api::transaction::ondemand_url;
use crate::api::{Api, Bases, Body, Opts, USER_AGENT, check};
use crate::ids;
use crate::login::store_cookies;

const STEP_CREDENTIALS: &str = "fi.mau.twitter.login.enter_credentials";
const STEP_BROWSER: &str = "fi.mau.twitter.login.browser_identity";
const STEP_CASTLE: &str = "fi.mau.twitter.login.castle_token";
const STEP_VERIFICATION: &str = "fi.mau.twitter.login.enter_verification";
const ROBOTS_URL: &str = "https://x.com/robots.txt";
const ROBOTS_PATTERN: &str = r"^https://x\.com/robots\.txt$";
const CONTEXT_URL: &str = "https://x.com/i/jf/onboarding/web?mode=login";
const LOGIN_DOCUMENT: &str = "/i/jfapi/onboarding/web?mode=login";
/// How many Castle tokens the web view produces, as the reference asks for.
const CASTLE_BATCH: usize = 8;
/// Cookies the web view copies into the login, as the reference's list.
const CASTLE_COOKIES: [&str; 7] = [
    "__cf_bm",
    "__cuid",
    "gt",
    "guest_id",
    "guest_id_ads",
    "guest_id_marketing",
    "personalization_id",
];
/// The browser fingerprint fields, and whether each is required.
const BROWSER_FIELDS: [(&str, bool); 4] = [
    ("browser_user_agent", true),
    ("browser_sec_ch_ua", false),
    ("browser_sec_ch_ua_platform", false),
    ("browser_sec_ch_ua_mobile", false),
];
const FIELD_IDENTIFIER: &str = "identifier";
const FIELD_PASSWORD: &str = "password";
const FIELD_CODE: &str = "verification_code";
const BEGIN_LOGIN: &str = "/onboarding/web/actions/begin_login";
const ENTER_PASSWORD: &str = "/onboarding/web/actions/login_enter_password";
const BEGIN_TWO_FACTOR: &str = "/onboarding/web/actions/begin_two_factor_auth";
/// The action names X sometimes sends bare, and the paths they stand for.
const ALIASES: [(&str, &str); 5] = [
    ("begin_login", BEGIN_LOGIN),
    ("login_enter_password", ENTER_PASSWORD),
    ("begin_two_factor_auth", BEGIN_TWO_FACTOR),
    (
        "finish_two_factor_auth",
        "/onboarding/web/actions/finish_two_factor_auth",
    ),
    ("two_factor_code", "/onboarding/web/actions/two_factor_code"),
];
/// Verification fields the reference prefers, in order.
const PREFERRED_FIELDS: [&str; 5] = [
    "challenge_response",
    "verification_code",
    "two_factor_code",
    "code",
    "token",
];
/// Verification fields used when the response names none.
const DEFAULT_FIELDS: [&str; 5] = [
    "challenge_response",
    "verification_code",
    "two_factor_code",
    "backup_code",
    "code",
];
const CASTLE_PLACEHOLDER: &str = "__MAUTRIX_TWITTER_CASTLE_CONFIG__";
const BROWSER_PLACEHOLDER: &str = "__MAUTRIX_TWITTER_BROWSER_HEADERS__";
const CASTLE_JS: &str = include_str!("castle_token.js");
const BROWSER_HEADERS_JS: &str = include_str!("browser_headers.js");
const BROWSER_IDENTITY_JS: &str = include_str!("browser_identity.js");

/// Where the login is in its steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Credentials,
    Browser,
    Castle,
    Verification,
    Finished,
}

/// What X said the next actions are, carried from one answer to the next.
#[derive(Clone, Debug, Default)]
struct Flow {
    session_token: String,
    prelude_dispatch_id: String,
    password_action: String,
    verification_action: String,
    verification_fields: Vec<String>,
}

/// The password login process.
pub struct PasswordLogin {
    ctx: LoginCtx,
    bases: Bases,
    stage: Stage,
    identifier: String,
    password: String,
    user_agent: String,
    /// The Castle script address and public key, from X's login document.
    castle: Option<(String, String)>,
    tokens: VecDeque<String>,
    cookies: Cookies,
    flow: Flow,
}

impl PasswordLogin {
    /// A login that signs in against `bases`.
    pub fn new(ctx: LoginCtx, bases: Bases) -> Self {
        Self {
            ctx,
            bases,
            stage: Stage::Credentials,
            identifier: String::new(),
            password: String::new(),
            user_agent: String::new(),
            castle: None,
            tokens: VecDeque::new(),
            cookies: Cookies::default(),
            flow: Flow::default(),
        }
    }

    /// The API client with this login's cookies and browser.
    fn api(&self) -> Api {
        Api::new(
            self.ctx.http.clone(),
            self.cookies.clone(),
            self.bases.clone(),
        )
        .with_user_agent(&self.user_agent)
    }

    /// One JetFuel action: the form plus the next Castle token, then the answer parsed.
    async fn post(&mut self, action: &str, mut form: Query) -> Result<Answer> {
        let token = self.tokens.pop_front().ok_or_else(|| {
            Error::Auth("the sign-in web view did not produce a Castle token".to_owned())
        })?;
        form.push("$castle_token", token);
        let url = format!("{}{action}", self.bases.jetfuel);
        let api = self.api();
        let opts = Opts {
            referer: Some("https://x.com/"),
            client_uuid: false,
        };
        let reply = api
            .send(Method::POST, &url, Body::Form(form.encode()), &opts)
            .await?;
        check(reply.status, &reply.headers, &reply.body)?;
        for value in reply.headers.get_all(SET_COOKIE) {
            let pair = value
                .to_str()
                .unwrap_or_default()
                .split(';')
                .next()
                .unwrap_or_default();
            if let Some((name, value)) = pair.split_once('=') {
                self.cookies.set(name.trim(), value.trim());
            }
        }
        Ok(Answer::parse(&reply.body))
    }

    /// The Castle script address and public key, from X's login document.
    async fn load_castle(&self) -> Option<(String, String)> {
        let page = self
            .api()
            .call(
                Method::GET,
                &format!("{}{LOGIN_DOCUMENT}", self.bases.web),
                Body::None,
                &Opts::default(),
            )
            .await
            .ok()?;
        let html = String::from_utf8_lossy(&page).to_string();
        let script = ondemand_url(&html, "castle", &self.bases.scripts)?;
        let key =
            Regex::new(r#""responsive_web_castle_public_key"\s*:\s*\{\s*"value"\s*:\s*"([^"]+)""#)
                .ok()?
                .captures(&html)?[1]
                .to_owned();
        Some((script, key))
    }

    /// Whether the answers so far have started a session.
    fn logged_in(&self) -> bool {
        !self.cookies.get(AUTH_TOKEN).is_empty()
    }

    fn credentials_step(&self, error: &str) -> LoginStep {
        let mut instructions = String::new();
        if !error.is_empty() {
            instructions.push_str(error);
            instructions.push_str("\n\n");
        }
        instructions.push_str("Enter your X username, email, or phone number and password.");
        LoginStep::UserInput {
            step_id: STEP_CREDENTIALS.to_owned(),
            instructions,
            fields: vec![
                input(
                    FIELD_IDENTIFIER,
                    "Username, email, or phone",
                    "text",
                    "The identifier you use to sign in to X.",
                ),
                input(FIELD_PASSWORD, "Password", "password", ""),
            ],
        }
    }

    fn browser_step(&self) -> LoginStep {
        LoginStep::Cookies {
            step_id: STEP_BROWSER.to_owned(),
            instructions: "Preparing the X sign-in.".to_owned(),
            url: ROBOTS_URL.to_owned(),
            user_agent: USER_AGENT.to_owned(),
            fields: BROWSER_FIELDS
                .iter()
                .map(|(id, required)| javascript_field(id, *required))
                .collect(),
            extract_js: BROWSER_IDENTITY_JS.to_owned(),
            wait_for_url_pattern: ROBOTS_PATTERN.to_owned(),
        }
    }

    /// The Castle step: the config the web view needs, and the tokens and cookies it returns.
    fn castle_step(&self) -> LoginStep {
        let (script, key) = self.castle.clone().unwrap_or_default();
        let config = serde_json::json!({
            "scriptURL": script,
            "publicKey": key,
            "cookieNames": CASTLE_COOKIES,
            "contextURL": CONTEXT_URL,
            "identifier": self.identifier,
            "castleTokenBatchSize": CASTLE_BATCH,
        });
        let extract_js = CASTLE_JS
            .replace(CASTLE_PLACEHOLDER, &config.to_string())
            .replace(BROWSER_PLACEHOLDER, BROWSER_HEADERS_JS);
        let mut fields = vec![javascript_field("castle_token", true)];
        fields.extend(
            (2..=CASTLE_BATCH).map(|n| javascript_field(&format!("castle_token_{n}"), false)),
        );
        fields.extend(
            BROWSER_FIELDS
                .iter()
                .map(|(id, required)| javascript_field(id, *required)),
        );
        fields.extend(
            CASTLE_COOKIES
                .iter()
                .map(|name| javascript_field(name, false)),
        );
        LoginStep::Cookies {
            step_id: STEP_CASTLE.to_owned(),
            instructions: "Completing the X sign-in in the background.".to_owned(),
            url: ROBOTS_URL.to_owned(),
            user_agent: self.user_agent_or_default(),
            fields,
            extract_js,
            wait_for_url_pattern: ROBOTS_PATTERN.to_owned(),
        }
    }

    fn user_agent_or_default(&self) -> String {
        if self.user_agent.is_empty() {
            USER_AGENT.to_owned()
        } else {
            self.user_agent.clone()
        }
    }

    fn verification_step(&self, error: &str) -> LoginStep {
        let mut instructions = String::new();
        if !error.is_empty() {
            instructions.push_str(error);
            instructions.push_str("\n\n");
        }
        instructions.push_str("X sent a verification code. Enter it to finish signing in.");
        LoginStep::UserInput {
            step_id: STEP_VERIFICATION.to_owned(),
            instructions,
            fields: vec![input(
                FIELD_CODE,
                "Verification code",
                "text",
                "The code X sent you.",
            )],
        }
    }

    /// Back to the credentials step, with the reason, once X refused what was sent.
    fn back_to_credentials(&mut self, error: &str) -> LoginStep {
        self.stage = Stage::Credentials;
        self.tokens.clear();
        self.credentials_step(error)
    }

    /// Note the session token, the dispatch id and the actions X named in an answer.
    fn remember(&mut self, reply: &Answer) {
        if let Some(token) = reply.uuid_of("session_token") {
            self.flow.session_token = token;
        }
        if let Some(id) = reply.uuid_of("prelude_dispatch_id") {
            self.flow.prelude_dispatch_id = id;
        }
        if let Some(action) = reply.password_action() {
            self.flow.password_action = action;
        }
        if let Some(action) = reply.verification_action() {
            self.flow.verification_action = action;
            self.flow.verification_fields = reply.verification_fields();
        }
    }

    /// A verification challenge: remember its action and fields, and ask the user for the code.
    fn ask_verification(&mut self, action: String, fields: Vec<String>) -> LoginStep {
        self.flow.verification_action = action;
        self.flow.verification_fields = fields;
        self.stage = Stage::Verification;
        self.verification_step("")
    }

    /// Finish the login: the cookies must name the account and carry a session.
    fn finish(&mut self) -> Result<LoginStep> {
        if self.cookies.get(AUTH_TOKEN).is_empty() {
            return Err(Error::Auth(
                "X did not start a session for this account".to_owned(),
            ));
        }
        let user_id = self
            .cookies
            .user_id()
            .ok_or_else(|| Error::Auth("X did not name the account".to_owned()))?;
        store_cookies(
            &self.ctx,
            &self.cookies,
            Some(&self.user_agent_or_default()),
        )?;
        self.stage = Stage::Finished;
        Ok(LoginStep::Complete {
            login_id: ids::login_id(&user_id),
        })
    }

    /// Identifier, then password, then whatever X asks for next.
    async fn sign_in(&mut self) -> Result<LoginStep> {
        let mut form = Query::new();
        form.push("username_or_email", self.identifier.clone());
        let reply = self.post(BEGIN_LOGIN, form).await?;
        if let Some(error) = reply.login_error() {
            return Ok(self.back_to_credentials(&error));
        }
        self.remember(&reply);
        if reply.is_complete() || self.logged_in() {
            return self.finish();
        }
        if reply.password_action().is_some() {
            return self.submit_password().await;
        }
        if reply.verification_action().is_some() {
            let action = self.flow.verification_action.clone();
            let fields = self.flow.verification_fields.clone();
            return Ok(self.ask_verification(action, fields));
        }
        Err(Error::Protocol(
            "X's sign-in asked for a step this driver does not know".to_owned(),
        ))
    }

    async fn submit_password(&mut self) -> Result<LoginStep> {
        let mut form = Query::new();
        form.push(FIELD_PASSWORD, self.password.clone());
        form.push_some("username", &self.identifier);
        form.push_some("session_token", &self.flow.session_token);
        let action = self.flow.password_action.clone();
        let reply = self.post(&action, form).await?;
        if let Some(error) = reply.login_error() {
            return Ok(self.back_to_credentials(&error));
        }
        self.remember(&reply);
        if reply.is_complete() || self.logged_in() {
            return self.finish();
        }
        if reply.has_path(&action) {
            return Ok(self.back_to_credentials("X did not accept this password. Try again."));
        }
        if reply.two_factor_action().is_some() {
            return self.begin_two_factor(BEGIN_TWO_FACTOR).await;
        }
        if reply.verification_action().is_some() {
            let action = self.flow.verification_action.clone();
            let fields = self.flow.verification_fields.clone();
            return Ok(self.ask_verification(action, fields));
        }
        Err(Error::Protocol(
            "X's password step gave an answer this driver does not know".to_owned(),
        ))
    }

    async fn begin_two_factor(&mut self, action: &str) -> Result<LoginStep> {
        let mut form = Query::new();
        form.push_some("prelude_dispatch_id", &self.flow.prelude_dispatch_id);
        form.push_some("session_token", &self.flow.session_token);
        let reply = self.post(action, form).await?;
        if let Some(error) = reply.login_error() {
            return Ok(self.back_to_credentials(&error));
        }
        self.remember(&reply);
        if reply.is_complete() || self.logged_in() {
            return self.finish();
        }
        if reply.verification_action().is_some() {
            let action = self.flow.verification_action.clone();
            let fields = self.flow.verification_fields.clone();
            return Ok(self.ask_verification(action, fields));
        }
        Err(Error::Protocol(
            "X's two-factor step gave an answer this driver does not know".to_owned(),
        ))
    }

    async fn submit_verification(&mut self, input: &LoginInput) -> Result<LoginStep> {
        let code = input
            .values
            .get(FIELD_CODE)
            .map(|c| c.trim().to_owned())
            .unwrap_or_default();
        if code.is_empty() {
            return Ok(self.verification_step("Enter the verification code."));
        }
        let posted = self.flow.verification_action.clone();
        let mut form = Query::new();
        for field in self.flow.verification_fields.clone() {
            form.push(&field, code.clone());
        }
        form.push_some("session_token", &self.flow.session_token);
        form.push_some("prelude_dispatch_id", &self.flow.prelude_dispatch_id);
        let reply = self.post(&posted, form).await?;
        if let Some(error) = reply.login_error() {
            return Ok(self.back_to_credentials(&error));
        }
        self.remember(&reply);
        if reply.is_complete() || self.logged_in() {
            return self.finish();
        }
        if reply.password_action().is_some() {
            return self.submit_password().await;
        }
        if reply.two_factor_action().is_some() {
            return self.begin_two_factor(BEGIN_TWO_FACTOR).await;
        }
        if let Some(action) = reply.verification_action() {
            if action == posted && !reply.is_phone_challenge() {
                return Ok(self.verification_step("Incorrect code. Try again."));
            }
            let fields = reply.verification_fields();
            return Ok(self.ask_verification(action, fields));
        }
        if reply.is_actionless_rejection() {
            return Ok(self.verification_step("Incorrect code. Try again."));
        }
        Err(Error::Protocol(
            "X's verification step gave an answer this driver does not know".to_owned(),
        ))
    }
}

fn input(id: &str, name: &str, kind: &str, description: &str) -> InputField {
    InputField {
        id: id.to_owned(),
        name: name.to_owned(),
        kind: kind.to_owned(),
        description: description.to_owned(),
        options: Vec::new(),
        pattern: String::new(),
    }
}

fn javascript_field(id: &str, required: bool) -> CookieField {
    CookieField {
        id: id.to_owned(),
        required,
        sources: vec![CookieSource {
            kind: "javascript".to_owned(),
            name: id.to_owned(),
            cookie_domain: String::new(),
        }],
    }
}

#[async_trait]
impl LoginProcess for PasswordLogin {
    async fn next(&mut self, input: LoginInput) -> Result<LoginStep> {
        match self.stage {
            Stage::Finished => Err(Error::Protocol("the login already finished".to_owned())),
            Stage::Credentials => {
                if input.values.is_empty() {
                    return Ok(self.credentials_step(""));
                }
                let identifier = input
                    .values
                    .get(FIELD_IDENTIFIER)
                    .map(|v| v.trim().to_owned())
                    .unwrap_or_default();
                let password = input
                    .values
                    .get(FIELD_PASSWORD)
                    .cloned()
                    .unwrap_or_default();
                if identifier.is_empty() || password.is_empty() {
                    return Ok(self.credentials_step("X username and password are required."));
                }
                self.identifier = identifier;
                self.password = password;
                self.stage = Stage::Browser;
                Ok(self.browser_step())
            }
            Stage::Browser => {
                let agent = input
                    .cookies
                    .get("browser_user_agent")
                    .cloned()
                    .unwrap_or_default();
                if agent.trim().is_empty() {
                    return Ok(self.browser_step());
                }
                self.user_agent = agent.trim().to_owned();
                let Some(castle) = self.load_castle().await else {
                    return Ok(self.back_to_credentials(
                        "X did not provide the browser-token metadata needed for this sign-in. Try again.",
                    ));
                };
                self.castle = Some(castle);
                self.stage = Stage::Castle;
                Ok(self.castle_step())
            }
            Stage::Castle => {
                let first = input
                    .cookies
                    .get("castle_token")
                    .cloned()
                    .unwrap_or_default();
                if first.is_empty() {
                    return Ok(self.castle_step());
                }
                self.tokens =
                    std::iter::once(first)
                        .chain((2..=CASTLE_BATCH).filter_map(|n| {
                            input.cookies.get(&format!("castle_token_{n}")).cloned()
                        }))
                        .filter(|t| !t.is_empty())
                        .collect();
                for name in CASTLE_COOKIES {
                    if let Some(value) = input.cookies.get(name) {
                        self.cookies.set(name, value);
                    }
                }
                if let Some(agent) = input
                    .cookies
                    .get("browser_user_agent")
                    .map(|a| a.trim())
                    .filter(|a| !a.is_empty())
                {
                    self.user_agent = agent.to_owned();
                }
                self.sign_in_after_castle().await
            }
            Stage::Verification => self.submit_verification(&input).await,
        }
    }

    async fn cancel(&mut self) {
        let _ = self.ctx.delete_secret(crate::session::SECRET_COOKIES);
        let _ = self.ctx.delete_secret(crate::session::SECRET_SESSION);
    }
}

impl PasswordLogin {
    /// After the Castle step the sign-in runs at once; a failure goes back to the credentials.
    async fn sign_in_after_castle(&mut self) -> Result<LoginStep> {
        let outcome = self.sign_in().await;
        if outcome.is_err() {
            self.stage = Stage::Credentials;
        }
        outcome
    }
}

/// One JetFuel answer, read the way the reference reads it: every printable string of the body,
/// and the action paths and field names among them.
#[derive(Debug, Default)]
struct Answer {
    strings: Vec<String>,
    paths: Vec<String>,
    fields: Vec<String>,
    empty: bool,
}

impl Answer {
    fn parse(body: &[u8]) -> Self {
        let text = String::from_utf8_lossy(body);
        let mut strings: Vec<String> = Vec::new();
        let mut current = String::new();
        for ch in text.chars() {
            let printable =
                ch == '\n' || ch == '\r' || ch == '\t' || (ch >= ' ' && ch != '\u{FFFD}');
            if printable {
                current.push(ch);
            } else {
                push_string(&mut strings, &mut current);
            }
        }
        push_string(&mut strings, &mut current);

        let action_re = Regex::new(r"/onboarding/web/actions/[A-Za-z0-9_./-]+").ok();
        let field_re = Regex::new(r"^[A-Za-z_$][A-Za-z0-9_$-]{1,80}$").ok();
        let mut paths: Vec<String> = Vec::new();
        let mut fields: Vec<String> = Vec::new();
        for s in &strings {
            if let Some(re) = &action_re {
                for m in re.find_iter(s) {
                    push_unique(&mut paths, m.as_str());
                }
            }
            if let Some(path) = canonical_path(s) {
                push_unique(&mut paths, &path);
            }
            if field_re.as_ref().is_some_and(|re| re.is_match(s)) {
                push_unique(&mut fields, s);
            }
        }
        let empty = body.is_empty();
        Self {
            strings,
            paths,
            fields,
            empty,
        }
    }

    fn text(&self) -> String {
        self.strings.join("\n").to_lowercase()
    }

    fn has_path(&self, path: &str) -> bool {
        self.paths.iter().any(|p| p == path)
    }

    fn is_complete(&self) -> bool {
        let text = self.text();
        text.contains("/home") || text.contains("open_account")
    }

    fn is_phone_challenge(&self) -> bool {
        self.text().contains("phone")
    }

    fn is_actionless_rejection(&self) -> bool {
        !self.empty && self.paths.is_empty() && !self.fields.is_empty()
    }

    fn password_action(&self) -> Option<String> {
        if let Some(path) = self
            .paths
            .iter()
            .find(|p| p.to_lowercase().contains("password"))
        {
            return Some(path.clone());
        }
        let text = self.text();
        (self.fields.iter().any(|f| f == "password") || text.contains("password"))
            .then(|| ENTER_PASSWORD.to_owned())
    }

    fn two_factor_action(&self) -> Option<String> {
        self.paths
            .iter()
            .find(|p| p.to_lowercase().contains("begin_two_factor_auth"))
            .cloned()
    }

    fn verification_action(&self) -> Option<String> {
        self.paths
            .iter()
            .find(|p| {
                let lower = p.to_lowercase();
                !lower.contains("begin_two_factor_auth")
                    && ["two_factor", "2fa", "challenge", "verification"]
                        .iter()
                        .any(|word| lower.contains(word))
            })
            .cloned()
    }

    /// The fields a verification answer is posted in: the preferred names X sent, then the
    /// code-like names, else the defaults.
    fn verification_fields(&self) -> Vec<String> {
        let mut out: Vec<String> = PREFERRED_FIELDS
            .iter()
            .filter(|f| self.fields.iter().any(|x| x == *f))
            .map(|f| (*f).to_owned())
            .collect();
        for field in &self.fields {
            if field != &field.to_lowercase()
                || [
                    "session_token",
                    "prelude_dispatch_id",
                    "csrf",
                    "oauth",
                    "castle",
                ]
                .iter()
                .any(|skip| field.contains(skip))
            {
                continue;
            }
            let lower = field.to_lowercase();
            let wanted = ["code", "otp", "challenge", "response", "token"];
            if wanted.iter().any(|w| lower.contains(w)) {
                push_unique(&mut out, field);
            }
        }
        if out.is_empty() {
            DEFAULT_FIELDS.iter().map(|f| (*f).to_owned()).collect()
        } else {
            out
        }
    }

    /// The login error X reported, in the reference's words, when the answer carries one.
    fn login_error(&self) -> Option<String> {
        let t = self.text();
        let message = if t.contains("official x apps") || t.contains("use x.com") {
            "Please use X.com or official X apps to proceed with log in/sign up."
        } else if t.contains("temporarily limited") || t.contains("try again later") {
            "We've temporarily limited your login. Please try again later."
        } else if t.contains("too many attempts") || t.contains("try again in a few minutes") {
            "Too many attempts. Try again in a few minutes."
        } else if t.contains("missing_account") || t.contains("not registered") {
            "This email or username is not registered yet."
        } else if bad_password(&t) {
            "Wrong password"
        } else if t.contains("could not log you in") || t.contains("couldn't log you in") {
            "Could not log you in now. Please try again later."
        } else {
            return None;
        };
        Some(message.to_owned())
    }

    fn uuid_of(&self, field: &str) -> Option<String> {
        let re =
            Regex::new(r"(?i)[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").ok()?;
        self.value_near(field, |s| re.find(s).map(|m| m.as_str().to_owned()))
    }

    /// The value a field name is followed by: the first match in the string that names the field,
    /// or in the next few strings.
    fn value_near(&self, field: &str, find: impl Fn(&str) -> Option<String>) -> Option<String> {
        let field = field.to_lowercase();
        for (i, s) in self.strings.iter().enumerate() {
            if !s.to_lowercase().contains(&field) {
                continue;
            }
            if let Some(v) = find(s) {
                return Some(v);
            }
            for next in self.strings.iter().skip(i + 1).take(6) {
                if let Some(v) = find(next) {
                    return Some(v);
                }
            }
        }
        None
    }
}

fn bad_password(t: &str) -> bool {
    t.contains("wrong password")
        || t.contains("incorrect password")
        || t.contains("invalid password")
        || t.contains("password you entered")
        || t.contains("password is incorrect")
        || (t.contains("username and password") && t.contains("did not match"))
        || t.contains("invalid username or password")
        || t.contains("invalid credentials")
}

fn push_string(out: &mut Vec<String>, current: &mut String) {
    let trimmed = current.trim().to_owned();
    current.clear();
    if trimmed.len() >= 3 && !out.contains(&trimmed) {
        out.push(trimmed);
    }
}

fn push_unique(out: &mut Vec<String>, value: &str) {
    if !out.iter().any(|v| v == value) {
        out.push(value.to_owned());
    }
}

/// An action named by itself, such as `begin_login`, as its full path.
fn canonical_path(value: &str) -> Option<String> {
    let value = value.trim();
    if value.starts_with("/onboarding/web/actions/") {
        return Some(value.to_owned());
    }
    ALIASES
        .iter()
        .find(|(name, _)| *name == value)
        .map(|(_, path)| (*path).to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_yields_its_actions_fields_and_session_token() {
        let body = br#"{"next":"/onboarding/web/actions/login_enter_password","session_token":"5f1c2e7a-9b3d-4c2e-8f10-1234567890ab"}"#;
        let reply = Answer::parse(body);
        assert_eq!(
            reply.password_action().as_deref(),
            Some("/onboarding/web/actions/login_enter_password")
        );
        assert_eq!(
            reply.uuid_of("session_token").as_deref(),
            Some("5f1c2e7a-9b3d-4c2e-8f10-1234567890ab")
        );
        assert!(reply.verification_action().is_none());
    }

    #[test]
    fn bare_action_names_are_read_as_paths() {
        let reply = Answer::parse(b"begin_two_factor_auth\0verification_code\0");
        assert!(reply.has_path(BEGIN_TWO_FACTOR));
        assert_eq!(reply.two_factor_action().as_deref(), Some(BEGIN_TWO_FACTOR));
    }

    #[test]
    fn a_verification_challenge_prefers_the_names_x_sent() {
        let reply = Answer::parse(
            b"/onboarding/web/actions/two_factor_code challenge_response verification_code ",
        );
        assert_eq!(
            reply.verification_action().as_deref(),
            Some("/onboarding/web/actions/two_factor_code")
        );
        assert_eq!(
            reply.verification_fields(),
            ["challenge_response", "verification_code"]
        );
        let bare = Answer::parse(b"/onboarding/web/actions/two_factor_code");
        assert_eq!(bare.verification_fields().len(), DEFAULT_FIELDS.len());
    }

    #[test]
    fn login_errors_keep_the_reference_messages() {
        assert_eq!(
            Answer::parse(br#"{"error":"wrong password"}"#)
                .login_error()
                .as_deref(),
            Some("Wrong password")
        );
        assert_eq!(Answer::parse(br#"{"next":"/home"}"#).login_error(), None);
        assert!(Answer::parse(br#"{"next":"/home"}"#).is_complete());
    }

    #[test]
    fn bare_action_aliases_resolve() {
        assert_eq!(canonical_path("begin_login").as_deref(), Some(BEGIN_LOGIN));
        assert_eq!(canonical_path("nothing"), None);
    }
}
