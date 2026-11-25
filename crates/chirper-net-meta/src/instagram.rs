//! The Instagram driver: login with the instagram.com cookies.
//!
//! Instagram's realtime protocol is not the Messenger one: its envelopes are FlatBuffers, its
//! payloads are MDCore protobufs and its sends go through Thrift on the mqttbypass socket. None of
//! that is ported yet, so the network stays unavailable and cannot connect.

use async_trait::async_trait;
use chirper_bridge::model::{Capabilities, LoginFlow};
use chirper_bridge::{Error, LoginCtx, LoginProcess, Network, Result, Session};

use crate::login::{self, CookieLogin, INSTAGRAM};

/// The network id of Instagram, used in settings, account ids and every stored row. Never changes.
pub const INSTAGRAM_ID: &str = "instagram";

/// The Instagram driver.
#[derive(Debug, Default, Clone)]
pub struct Instagram {}

impl Instagram {
    pub fn new() -> Self {
        Self {}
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
        Capabilities::ALL.with_voice(false)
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
        Some("Instagram's realtime connection is not ported to the unified runtime yet.".to_owned())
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
        let _stored = login::load(&ctx)?;
        Err(Error::Unsupported("connecting to Instagram"))
    }

    fn supports_remote_logout(&self) -> bool {
        false
    }
}
