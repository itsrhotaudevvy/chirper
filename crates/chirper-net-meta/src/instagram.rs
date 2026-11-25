//! The Instagram driver: login with the instagram.com cookies.
//!
//! Instagram's realtime protocol is not the Messenger one: its envelopes are FlatBuffers, its
//! payloads are MDCore protobufs and its sends go through Thrift on the mqttbypass socket. None of
//! that is ported yet, so the network stays unavailable and cannot connect.

pub mod delta;
pub mod flat;
pub mod frame;
pub mod graphql;
pub mod inbox;
pub mod proto;
pub mod session;

use async_trait::async_trait;
use chirper_bridge::model::{Capabilities, LoginFlow};
use chirper_bridge::{Error, LoginCtx, LoginProcess, Network, Result, Session};

use crate::login::{CookieLogin, INSTAGRAM};
use session::Endpoints;

/// The network id of Instagram, used in settings, account ids and every stored row. Never changes.
pub const INSTAGRAM_ID: &str = "instagram";

/// The Instagram driver.
#[derive(Debug, Clone)]
pub struct Instagram {
    endpoints: Endpoints,
}

impl Instagram {
    /// The driver against Instagram's production endpoints.
    pub fn new() -> Self {
        Self::with_endpoints(Endpoints::production())
    }

    /// The driver against other endpoints (a local server in tests).
    pub fn with_endpoints(endpoints: Endpoints) -> Self {
        Self { endpoints }
    }
}

impl Default for Instagram {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Network for Instagram {
    fn id(&self) -> &'static str {
        INSTAGRAM_ID
    }

    fn name(&self) -> &'static str {
        "Instagram"
    }

    fn color(&self) -> &'static str {
        "#E1306C"
    }

    fn capabilities(&self) -> Capabilities {
        // Edits, reactions, replies and unsends are sent and received. Read receipts are received
        // only: marking chats as read is not ported. Typing, stickers and voice are not ported.
        Capabilities {
            edits: true,
            reactions: true,
            replies: true,
            redactions: true,
            ..Capabilities::default()
        }
    }

    fn login_flows(&self) -> Vec<LoginFlow> {
        vec![
            LoginFlow {
                id: "android".to_owned(),
                name: "Native Android".to_owned(),
                description:
                    "Log in with your username and password using the Instagram Android API"
                        .to_owned(),
            },
            LoginFlow {
                id: "instagram".to_owned(),
                name: "Cookies".to_owned(),
                description: "Login using cookies from instagram.com".to_owned(),
            },
            LoginFlow {
                id: "instagram-password".to_owned(),
                name: "Native Web".to_owned(),
                description: "Log in with your username and password using the Instagram web API"
                    .to_owned(),
            },
        ]
    }

    fn unavailable(&self) -> Option<String> {
        None
    }

    async fn start_login(&self, flow_id: &str, ctx: LoginCtx) -> Result<Box<dyn LoginProcess>> {
        match flow_id {
            "instagram" => Ok(Box::new(CookieLogin::new(ctx, INSTAGRAM))),
            "android" | "instagram-password" => Err(Error::Unsupported(
                "logging in to Instagram with a password",
            )),
            _ => Err(Error::Unsupported("this login flow")),
        }
    }

    async fn connect(&self, ctx: LoginCtx) -> Result<Box<dyn Session>> {
        session::connect(&ctx, &self.endpoints).await
    }

    fn supports_remote_logout(&self) -> bool {
        false
    }
}
