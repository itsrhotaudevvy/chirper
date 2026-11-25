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
    fn both_networks_claim_the_reference_capabilities_and_stay_unavailable() {
        for caps in [
            Messenger::new().capabilities(),
            Instagram::new().capabilities(),
        ] {
            assert!(caps.edits && caps.reactions && caps.replies && caps.redactions);
            assert!(caps.typing && caps.read_receipts && caps.stickers);
            assert!(!caps.voice);
        }
        assert!(Messenger::new().unavailable().is_some());
        assert!(Instagram::new().unavailable().is_some());
    }
}
