//! The Facebook Messenger driver: login with the facebook.com or messenger.com cookies.
//!
//! The realtime connection (the lightspeed socket, the sync and the conversions in [`crate::transport`],
//! [`crate::ls`], [`crate::tasks`] and [`crate::convert`]) is built and tested, but the session that
//! ties them together is not, so the network stays unavailable and cannot connect yet.

use async_trait::async_trait;
use chirper_bridge::model::{Capabilities, LoginFlow};
use chirper_bridge::{Error, LoginCtx, LoginProcess, Network, Result, Session};

use crate::login::{self, CookieLogin, FACEBOOK, MESSENGER};

/// The network id of Messenger, used in settings, account ids and every stored row. Never changes.
pub const MESSENGER_ID: &str = "messenger";

/// The Messenger driver.
#[derive(Debug, Default, Clone)]
pub struct Messenger {}

impl Messenger {
    pub fn new() -> Self {
        Self {}
    }
}

#[async_trait]
impl Network for Messenger {
    fn id(&self) -> &'static str {
        MESSENGER_ID
    }

    fn name(&self) -> &'static str {
        "Facebook Messenger"
    }

    fn color(&self) -> &'static str {
        "#FF2542"
    }

    fn capabilities(&self) -> Capabilities {
        // Nothing is claimed until a session can connect: the realtime session is not written yet.
        Capabilities::default()
    }

    fn login_flows(&self) -> Vec<LoginFlow> {
        vec![
            flow(
                "facebook",
                "facebook.com",
                "Login using cookies from facebook.com",
            ),
            flow(
                "messenger",
                "messenger.com",
                "Login using cookies from messenger.com",
            ),
            flow(
                "messenger-lite",
                "Messenger iOS",
                "Login with username/password using Messenger iOS API",
            ),
            flow(
                "messenger-lite-android",
                "Messenger Android",
                "Login with username/password using Messenger Android API",
            ),
        ]
    }

    fn unavailable(&self) -> Option<String> {
        Some(
            "Facebook Messenger's realtime connection is not ported to the unified runtime yet."
                .to_owned(),
        )
    }

    async fn start_login(&self, flow_id: &str, ctx: LoginCtx) -> Result<Box<dyn LoginProcess>> {
        match flow_id {
            "facebook" => Ok(Box::new(CookieLogin::new(ctx, FACEBOOK))),
            "messenger" => Ok(Box::new(CookieLogin::new(ctx, MESSENGER))),
            "messenger-lite" | "messenger-lite-android" => Err(Error::Unsupported(
                "logging in to Messenger with a password",
            )),
            _ => Err(Error::Unsupported("this login flow")),
        }
    }

    async fn connect(&self, ctx: LoginCtx) -> Result<Box<dyn Session>> {
        let _stored = login::load(&ctx)?;
        Err(Error::Unsupported("connecting to Facebook Messenger"))
    }

    fn supports_remote_logout(&self) -> bool {
        false
    }
}

fn flow(id: &str, name: &str, description: &str) -> LoginFlow {
    LoginFlow {
        id: id.to_owned(),
        name: name.to_owned(),
        description: description.to_owned(),
    }
}
