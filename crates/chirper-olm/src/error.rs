//! Error type for the crate.
//!
//! Display strings never include key material, message bodies, or account identifiers.

use std::fmt;

/// Result alias used throughout the crate.
pub type Result<T> = std::result::Result<T, Error>;

/// A failure in Olm, Megolm, SAS, pickling or key backup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// An argument is not valid for the operation. The string names the argument.
    InvalidInput(&'static str),
    /// Wire or pickle data is malformed or truncated. The string names the structure.
    Malformed(&'static str),
    /// A public key failed a validity check (non-canonical, small order, or all-zero agreement).
    InvalidKey(&'static str),
    /// A message authentication code did not verify.
    BadMac,
    /// A signature did not verify.
    BadSignature,
    /// The protocol version byte is not one this crate speaks.
    UnsupportedVersion(u8),
    /// No one-time or fallback key matches the pre-key message.
    UnknownOneTimeKey,
    /// The pre-key message names an identity key other than the one the caller expected.
    IdentityMismatch,
    /// The message key for this message was already used or was never stored.
    MessageKeyNotFound,
    /// The message index is too far from the ratchet state to be decrypted.
    MessageIndexOutOfRange(u32),
    /// The object is in a state where the operation is not allowed. The string says why.
    InvalidState(&'static str),
    /// The operating-system random source failed.
    Random,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::InvalidInput(what) => write!(f, "invalid input: {what}"),
            Error::Malformed(what) => write!(f, "malformed {what}"),
            Error::InvalidKey(what) => write!(f, "invalid key: {what}"),
            Error::BadMac => f.write_str("message authentication failed"),
            Error::BadSignature => f.write_str("signature verification failed"),
            Error::UnsupportedVersion(v) => write!(f, "unsupported version {v}"),
            Error::UnknownOneTimeKey => f.write_str("no one-time key matches the pre-key message"),
            Error::IdentityMismatch => {
                f.write_str("identity key does not match the pre-key message")
            }
            Error::MessageKeyNotFound => f.write_str("message key not found"),
            Error::MessageIndexOutOfRange(index) => {
                write!(f, "message index {index} is out of range")
            }
            Error::InvalidState(why) => write!(f, "invalid state: {why}"),
            Error::Random => f.write_str("the random source failed"),
        }
    }
}

impl std::error::Error for Error {}
