//! Messenger and Instagram drivers for Chirper's unified bridge runtime.
//!
//! Both networks log in with cookies and check the account against its web page. The realtime
//! protocol pieces (the DGW frame codec and transport, the lightspeed decoder and tables, the task
//! payloads and the conversions) are built and tested; the sessions that connect them are not yet,
//! so both networks report themselves unavailable.

#![forbid(unsafe_code)]

pub mod convert;
pub mod dgw;
pub mod http;
pub mod ids;
pub mod instagram;
pub mod login;
pub mod ls;
pub mod messenger;
pub mod page;
pub mod tasks;
pub mod transport;

pub use instagram::{INSTAGRAM_ID, Instagram};
pub use messenger::{MESSENGER_ID, Messenger};

#[cfg(test)]
mod tests {
    use chirper_bridge::Network;
    use chirper_bridge::model::Capabilities;

    use super::*;

    #[test]
    fn the_networks_keep_the_names_colours_and_flow_ids_of_the_reference() {
        let messenger = Messenger::new();
        assert_eq!(messenger.id(), "messenger");
        assert_eq!(messenger.name(), "Facebook Messenger");
        assert_eq!(messenger.color(), "#FF2542");
        let ids: Vec<String> = messenger
            .login_flows()
            .into_iter()
            .map(|flow| flow.id)
            .collect();
        assert_eq!(
            ids,
            [
                "facebook",
                "messenger",
                "messenger-lite",
                "messenger-lite-android"
            ]
        );

        let instagram = Instagram::new();
        assert_eq!(instagram.id(), "instagram");
        assert_eq!(instagram.name(), "Instagram");
        assert_eq!(instagram.color(), "#E1306C");
        let flows = instagram.login_flows();
        let ids: Vec<&str> = flows.iter().map(|flow| flow.id.as_str()).collect();
        assert_eq!(ids, ["android", "instagram", "instagram-password"]);
        assert_eq!(flows[1].name, "Cookies");
        assert_eq!(
            flows[1].description,
            "Login using cookies from instagram.com"
        );
    }

    #[test]
    fn capabilities_claim_only_what_is_implemented_and_messenger_stays_unavailable() {
        let instagram = Instagram::new().capabilities();
        assert!(
            instagram.edits && instagram.reactions && instagram.replies && instagram.redactions
        );
        assert!(
            !instagram.typing
                && !instagram.read_receipts
                && !instagram.stickers
                && !instagram.voice
        );
        assert_eq!(Messenger::new().capabilities(), Capabilities::default());
        assert!(Messenger::new().unavailable().is_some());
        assert!(Instagram::new().unavailable().is_none());
    }
}

/// Shared helpers of the tests: in-memory secrets and a login context.
#[cfg(test)]
pub(crate) mod testutil {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use chirper_bridge::network::Secrets;
    use chirper_bridge::{LoginCtx, Result};
    use zeroize::Zeroizing;

    /// Secrets kept in memory, keyed the way the runtime keys them.
    #[derive(Default)]
    pub struct MemorySecrets(pub Mutex<HashMap<String, Vec<u8>>>);

    impl Secrets for MemorySecrets {
        fn get(&self, key: &str) -> Result<Option<Zeroizing<Vec<u8>>>> {
            let map = self
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            Ok(map.get(key).map(|value| Zeroizing::new(value.clone())))
        }

        fn set(&self, key: &str, value: &[u8]) -> Result<()> {
            let mut map = self
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            map.insert(key.to_owned(), value.to_vec());
            Ok(())
        }

        fn delete(&self, key: &str) -> Result<()> {
            let mut map = self
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            map.remove(key);
            Ok(())
        }
    }

    /// A login context for `network` and `login_id` over the given secrets.
    pub fn login_ctx(network: &str, login_id: &str, secrets: Arc<MemorySecrets>) -> LoginCtx {
        LoginCtx {
            network: network.to_owned(),
            login_id: login_id.to_owned(),
            data_dir: PathBuf::from("/nonexistent-test-dir"),
            secrets,
            http: reqwest::Client::new(),
        }
    }
}
