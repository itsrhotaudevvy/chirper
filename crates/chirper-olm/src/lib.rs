//! Chirper's own implementation of Olm and Megolm, the end-to-end encryption of Matrix.
//!
//! Pure, synchronous and storage-agnostic. The driver owns persistence: it seals the bytes that
//! [`pickle`] produces in its secrets store. Nothing here touches the network or a file.
//!
//! Implemented:
//!
//! * Canonical JSON and the account: identity keys, one-time and fallback keys, signing
//!   ([`canonical_json`], [`account`]).
//! * Olm sessions: triple Diffie-Hellman in both roles, the Double Ratchet, skipped message
//!   keys, and the Olm wire format ([`olm`]).
//! * Megolm: the ratchet, outbound and inbound group sessions, session sharing and export
//!   ([`megolm`]).
//! * Pickling of every stateful object, versioned ([`pickle`]).
//! * Key backup encryption and recovery keys ([`pk`]).
//! * SAS verification: X25519, HKDF, emoji and decimal output, and MACs ([`sas`]).
//!
//! Secret material lives in zeroizing buffers and `Debug` prints `[redacted]`. No `unsafe`.

#![forbid(unsafe_code)]

pub mod account;
pub mod canonical_json;
pub mod error;
pub mod keys;
pub mod megolm;
pub mod olm;
pub mod pickle;
pub mod pk;
pub mod sas;

mod codec;
mod kdf;

pub use error::{Error, Result};
