//! Remote id formats of the Matrix driver.
//!
//! The Go build had no Matrix network, so there is no reference bridge to copy these from. They
//! are defined here and pinned by the tests below, because the engine keys stored rows by them and
//! a later change would orphan history:
//!
//! - portal id: the room id itself (`!opaque:server`), receiver empty;
//! - message id: the event id (`$opaque`), part empty;
//! - user id: the MXID (`@localpart:server`);
//! - login id: `matrix_` followed by the MXID without its `@`, where every byte that is not an ASCII
//!   letter, a digit or `-` becomes `_` and two lowercase hex digits. The escape is injective
//!   (`_` itself is escaped), so two accounts never share a login id.

use chirper_bridge::model::PortalRef;

/// The prefix of every login id this driver creates.
pub const LOGIN_PREFIX: &str = "matrix_";

/// The portal of a room.
pub fn portal(room_id: &str) -> PortalRef {
    PortalRef {
        id: room_id.to_owned(),
        receiver: String::new(),
    }
}

/// The login id of a Matrix account, from its MXID.
pub fn login_id(user_id: &str) -> String {
    let mut id = String::from(LOGIN_PREFIX);
    for byte in user_id.trim_start_matches('@').bytes() {
        if byte.is_ascii_alphanumeric() || byte == b'-' {
            id.push(char::from(byte));
        } else {
            id.push_str(&format!("_{byte:02x}"));
        }
    }
    id
}

/// The server part of an MXID (`@user:server` gives `server`).
pub fn server_of(user_id: &str) -> Option<&str> {
    let rest = user_id.strip_prefix('@')?;
    let (local, server) = rest.split_once(':')?;
    (!local.is_empty() && !server.is_empty()).then_some(server)
}

/// Whether a string has the shape of an MXID (`@localpart:server`).
pub fn is_user_id(id: &str) -> bool {
    server_of(id).is_some() && !id.contains(char::is_whitespace)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_room_is_its_own_portal() {
        let portal = portal("!abc123:matrix.example");
        assert_eq!(portal.id, "!abc123:matrix.example");
        assert_eq!(portal.receiver, "");
    }

    #[test]
    fn login_ids_are_pinned() {
        assert_eq!(login_id("@alice:matrix.org"), "matrix_alice_3amatrix_2eorg");
        assert_eq!(login_id("@a-b:x"), "matrix_a-b_3ax");
    }

    #[test]
    fn login_ids_never_collide_on_underscores() {
        // Without the escape of `_`, these two accounts would share a login id.
        assert_ne!(login_id("@a_b:x"), login_id("@a:b_x"));
        assert_eq!(login_id("@a_b:x"), "matrix_a_5fb_3ax");
    }

    #[test]
    fn mxids_split_into_localpart_and_server() {
        assert_eq!(server_of("@alice:matrix.org"), Some("matrix.org"));
        assert_eq!(server_of("alice:matrix.org"), None);
        assert_eq!(server_of("@:matrix.org"), None);
        assert_eq!(server_of("@alice"), None);
    }

    #[test]
    fn mxid_shapes_are_checked() {
        assert!(is_user_id("@ada:example.org"));
        assert!(!is_user_id("@ada example:org"));
    }
}
