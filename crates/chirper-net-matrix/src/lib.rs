//! The Matrix driver for Chirper's unified bridge runtime: our own client of the Matrix
//! Client-Server API (v1.12), with no SDK. Logins are password, SSO through the homeserver's page,
//! and an access token. Sync is a long-poll that keeps a room cache and a state file. End-to-end
//! encryption is the seam in [`encryption`] and arrives in the next step.
//!
//! Remote ids: portal = room id, message = event id, user = MXID, login = [`ids::login_id`]. See
//! `ids.rs` for the pinned formats.

#![forbid(unsafe_code)]

mod api;
mod chats;
mod convert;
mod encryption;
mod html;
mod ids;
mod index;
mod login;
mod session;
mod store;
mod sync;

use async_trait::async_trait;

use chirper_bridge::model::{Capabilities, LoginFlow};
use chirper_bridge::{Error, LoginCtx, LoginProcess, Network, Result, Session};

/// The network id used in settings, account ids and every stored row.
pub const NETWORK_ID: &str = "matrix";
/// The bright value of the spectrum slot Matrix takes (OKLCH 161.4°, between WhatsApp and
/// Google Messages). Banners use the dark column of DESIGN.md §3.2.
pub const NETWORK_COLOR: &str = "#00C284";
/// The homeserver scheme in production. Tests use `http` against a local fake.
const HTTPS: &str = "https";

/// The Matrix driver.
#[derive(Debug, Clone, Copy)]
pub struct Matrix {
    scheme: &'static str,
}

impl Matrix {
    /// A driver that talks to real homeservers over HTTPS.
    pub fn new() -> Self {
        Self { scheme: HTTPS }
    }

    /// A driver whose `.well-known` discovery uses `scheme`. For tests against a local fake
    /// homeserver; production always uses [`Matrix::new`].
    pub fn with_scheme(scheme: &'static str) -> Self {
        Self { scheme }
    }
}

impl Default for Matrix {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Network for Matrix {
    fn id(&self) -> &'static str {
        NETWORK_ID
    }

    fn name(&self) -> &'static str {
        "Matrix"
    }

    fn color(&self) -> &'static str {
        NETWORK_COLOR
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            edits: true,
            reactions: true,
            replies: true,
            redactions: true,
            typing: true,
            read_receipts: true,
            stickers: true,
            // Voice notes are sent and received as audio with the MSC3245 marker; the capability
            // stays off until the UI has a recorder for them.
            voice: false,
        }
    }

    fn login_flows(&self) -> Vec<LoginFlow> {
        vec![
            flow(
                login::FLOW_PASSWORD,
                "Password",
                "Sign in with a username and password on your homeserver.",
            ),
            flow(
                login::FLOW_SSO,
                "Single sign-on",
                "Sign in on your homeserver's own login page.",
            ),
            flow(
                login::FLOW_TOKEN,
                "Access token",
                "Use an access token from a session you already have.",
            ),
        ]
    }

    async fn start_login(&self, flow_id: &str, ctx: LoginCtx) -> Result<Box<dyn LoginProcess>> {
        let flow = login::flow_of(flow_id).ok_or(Error::Unsupported("this login flow"))?;
        Ok(Box::new(login::MatrixLogin::new(flow, ctx, self.scheme)))
    }

    async fn connect(&self, ctx: LoginCtx) -> Result<Box<dyn Session>> {
        session::connect(&ctx).await
    }
}

/// A login flow entry.
fn flow(id: &str, name: &str, description: &str) -> LoginFlow {
    LoginFlow {
        id: id.to_owned(),
        name: name.to_owned(),
        description: description.to_owned(),
    }
}
