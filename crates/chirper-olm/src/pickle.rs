//! Versioned pickles of every stateful object, for the driver to seal in its secrets store.
//!
//! The format is this crate's own, not libolm's pickle. Each pickle starts with a format version
//! byte and a kind byte, so a session cannot be read as an account. Fields are fixed-width or
//! length-prefixed. Counts are bounded before anything is allocated, and the reader rejects
//! trailing bytes. The last 32 bytes are the SHA-256 of everything before them, so any truncation
//! or bit flip is detected as corruption.
//!
//! The checksum is not authentication: anyone can recompute it. The pickle holds secret keys in
//! the clear, and its owner must seal it, for example with an authenticated cipher under a key in
//! the platform secret store.

use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::account::Account;
use crate::codec::Reader;
use crate::error::{Error, Result};
use crate::megolm::{InboundGroupSession, OutboundGroupSession};
use crate::olm::Session;

/// The format version this crate writes and reads.
pub(crate) const FORMAT_VERSION: u8 = 1;
/// Length of the SHA-256 checksum that ends every pickle.
const CHECKSUM_LENGTH: usize = 32;

/// What a pickle holds. The kind byte keeps one object type from being read as another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Account = 1,
    OlmSession = 2,
    MegolmOutbound = 3,
    MegolmInbound = 4,
}

/// Writes a pickle. The buffer is zeroized once it has been finished.
pub(crate) struct Writer {
    out: Vec<u8>,
}

impl Writer {
    /// Starts a pickle of `kind`, writing the version and kind bytes.
    pub(crate) fn new(kind: Kind) -> Self {
        Self {
            out: vec![FORMAT_VERSION, kind as u8],
        }
    }

    pub(crate) fn raw(&mut self, bytes: &[u8]) {
        self.out.extend_from_slice(bytes);
    }

    pub(crate) fn flag(&mut self, value: bool) {
        self.out.push(u8::from(value));
    }

    pub(crate) fn u32(&mut self, value: u32) {
        self.out.extend_from_slice(&value.to_be_bytes());
    }

    /// Writes a collection length as u32. Every collection here is bounded by construction, so
    /// the clamp only matters if that bound were ever broken, and then the pickle would fail to
    /// read back rather than panic.
    pub(crate) fn count(&mut self, len: usize) {
        self.u32(u32::try_from(len).unwrap_or(u32::MAX));
    }

    /// Writes a presence flag and, when present, the value.
    pub(crate) fn optional<T>(&mut self, value: Option<&T>, write: impl FnOnce(&mut Self, &T)) {
        match value {
            Some(value) => {
                self.flag(true);
                write(self, value);
            }
            None => self.flag(false),
        }
    }

    /// Appends the checksum and returns the finished pickle.
    pub(crate) fn finish(mut self) -> Zeroizing<Vec<u8>> {
        let checksum = Sha256::digest(&self.out);
        self.out.extend_from_slice(&checksum);
        Zeroizing::new(self.out)
    }
}

/// Reads a pickle, checking every length against what remains.
pub(crate) struct Parser<'a> {
    reader: Reader<'a>,
}

impl<'a> Parser<'a> {
    /// Verifies the checksum, then opens the body and checks the version and kind bytes.
    pub(crate) fn new(bytes: &'a [u8], kind: Kind) -> Result<Self> {
        let body_length = bytes
            .len()
            .checked_sub(CHECKSUM_LENGTH)
            .ok_or(Error::Malformed("pickle checksum"))?;
        let (body, checksum) = bytes.split_at(body_length);
        if Sha256::digest(body).as_slice() != checksum {
            return Err(Error::Malformed("pickle checksum"));
        }
        let mut reader = Reader::new(body, "pickle");
        let version = reader.byte()?;
        if version != FORMAT_VERSION {
            return Err(Error::UnsupportedVersion(version));
        }
        if reader.byte()? != kind as u8 {
            return Err(Error::Malformed("pickle kind"));
        }
        Ok(Self { reader })
    }

    pub(crate) fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.reader.array()
    }

    pub(crate) fn flag(&mut self) -> Result<bool> {
        match self.reader.byte()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Error::Malformed("pickle flag")),
        }
    }

    pub(crate) fn u32(&mut self) -> Result<u32> {
        self.reader.u32_be()
    }

    /// Reads a collection length and checks it against `max`. The length is also checked against
    /// the bytes left, so a corrupt count cannot cause a large allocation.
    pub(crate) fn count(&mut self, max: usize, min_item_bytes: usize) -> Result<usize> {
        let len = usize::try_from(self.u32()?).map_err(|_| Error::Malformed("pickle count"))?;
        if len > max || len.saturating_mul(min_item_bytes) > self.reader.remaining() {
            return Err(Error::Malformed("pickle count"));
        }
        Ok(len)
    }

    /// Reads a presence flag and, when set, the value.
    pub(crate) fn optional<T>(
        &mut self,
        read: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<Option<T>> {
        if self.flag()? {
            read(self).map(Some)
        } else {
            Ok(None)
        }
    }

    /// Fails if any bytes are left unread.
    pub(crate) fn finish(self) -> Result<()> {
        if self.reader.is_empty() {
            Ok(())
        } else {
            Err(Error::Malformed("pickle trailing bytes"))
        }
    }
}

impl Account {
    /// Serializes the account, including its secret keys.
    pub fn pickle(&self) -> Zeroizing<Vec<u8>> {
        let mut writer = Writer::new(Kind::Account);
        self.write_state(&mut writer);
        writer.finish()
    }

    /// Restores an account from [`Account::pickle`] output.
    pub fn unpickle(bytes: &[u8]) -> Result<Self> {
        let mut parser = Parser::new(bytes, Kind::Account)?;
        let account = Account::read_state(&mut parser)?;
        parser.finish()?;
        Ok(account)
    }
}

impl Session {
    /// Serializes the Olm session, including its ratchet secrets.
    pub fn pickle(&self) -> Zeroizing<Vec<u8>> {
        let mut writer = Writer::new(Kind::OlmSession);
        self.write_state(&mut writer);
        writer.finish()
    }

    /// Restores an Olm session from [`Session::pickle`] output.
    pub fn unpickle(bytes: &[u8]) -> Result<Self> {
        let mut parser = Parser::new(bytes, Kind::OlmSession)?;
        let session = Session::read_state(&mut parser)?;
        parser.finish()?;
        Ok(session)
    }
}

impl OutboundGroupSession {
    /// Serializes the outbound Megolm session, including its signing seed and ratchet.
    pub fn pickle(&self) -> Zeroizing<Vec<u8>> {
        let mut writer = Writer::new(Kind::MegolmOutbound);
        self.write_state(&mut writer);
        writer.finish()
    }

    /// Restores an outbound Megolm session from [`OutboundGroupSession::pickle`] output.
    pub fn unpickle(bytes: &[u8]) -> Result<Self> {
        let mut parser = Parser::new(bytes, Kind::MegolmOutbound)?;
        let session = OutboundGroupSession::read_state(&mut parser)?;
        parser.finish()?;
        Ok(session)
    }
}

impl InboundGroupSession {
    /// Serializes the inbound Megolm session.
    pub fn pickle(&self) -> Zeroizing<Vec<u8>> {
        let mut writer = Writer::new(Kind::MegolmInbound);
        self.write_state(&mut writer);
        writer.finish()
    }

    /// Restores an inbound Megolm session from [`InboundGroupSession::pickle`] output.
    pub fn unpickle(bytes: &[u8]) -> Result<Self> {
        let mut parser = Parser::new(bytes, Kind::MegolmInbound)?;
        let session = InboundGroupSession::read_state(&mut parser)?;
        parser.finish()?;
        Ok(session)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account::Account;
    use crate::megolm::{InboundGroupSession, OutboundGroupSession};
    use crate::olm::MessageType;

    /// One pickle of each kind, with state that exercises every field: a fallback key, a
    /// one-time key, a live Olm session with skipped keys, and a Megolm pair.
    fn samples() -> Vec<(&'static str, Zeroizing<Vec<u8>>)> {
        let alice = Account::new().unwrap();
        let mut bob = Account::new().unwrap();
        bob.generate_one_time_keys(2).unwrap();
        bob.generate_fallback_key().unwrap();
        let one_time = bob
            .one_time_keys_unpublished()
            .into_values()
            .next()
            .unwrap();
        let mut outbound = alice
            .outbound_session(&bob.identity_keys().curve25519, &one_time)
            .unwrap();
        let (_, first) = outbound.encrypt(b"hello").unwrap();
        let mut inbound = bob
            .inbound_session(Some(&alice.identity_keys().curve25519), &first)
            .unwrap();
        inbound.decrypt(&first, MessageType::PreKey).unwrap();
        let (_, reply) = inbound.encrypt(b"reply").unwrap();
        outbound.decrypt(&reply, MessageType::Normal).unwrap();
        outbound.encrypt(b"skipped").unwrap();
        outbound.encrypt(b"later").unwrap();

        let mut group = OutboundGroupSession::new().unwrap();
        group.encrypt(b"x").unwrap();
        let receiver = InboundGroupSession::from_session_key(&group.session_key()).unwrap();

        vec![
            ("account", alice.pickle()),
            ("olm session", outbound.pickle()),
            ("megolm outbound", group.pickle()),
            ("megolm inbound", receiver.pickle()),
        ]
    }

    #[test]
    fn every_kind_round_trips_to_identical_bytes() {
        let account = Account::new().unwrap();
        let restored = Account::unpickle(&account.pickle()).unwrap();
        assert_eq!(restored.identity_keys(), account.identity_keys());
        assert_eq!(restored.pickle(), account.pickle());
        for (name, bytes) in samples() {
            let again = match name {
                "account" => Account::unpickle(&bytes).unwrap().pickle(),
                "olm session" => Session::unpickle(&bytes).unwrap().pickle(),
                "megolm outbound" => OutboundGroupSession::unpickle(&bytes).unwrap().pickle(),
                _ => InboundGroupSession::unpickle(&bytes).unwrap().pickle(),
            };
            assert_eq!(again, bytes, "{name} is not stable across a round trip");
        }
    }

    #[test]
    fn restored_olm_session_keeps_working() {
        let alice = Account::new().unwrap();
        let mut bob = Account::new().unwrap();
        bob.generate_fallback_key().unwrap();
        let fallback = bob
            .fallback_keys_unpublished()
            .into_values()
            .next()
            .unwrap();
        let mut outbound = alice
            .outbound_session(&bob.identity_keys().curve25519, &fallback)
            .unwrap();
        let (_, first) = outbound.encrypt(b"a").unwrap();
        let mut inbound = bob.inbound_session(None, &first).unwrap();
        inbound.decrypt(&first, MessageType::PreKey).unwrap();
        let mut restored = Session::unpickle(&inbound.pickle()).unwrap();
        let (_, reply) = restored.encrypt(b"after restore").unwrap();
        assert_eq!(
            outbound.decrypt(&reply, MessageType::Normal).unwrap(),
            b"after restore"
        );
    }

    #[test]
    fn restored_group_session_keeps_its_index() {
        let mut group = OutboundGroupSession::new().unwrap();
        group.encrypt(b"one").unwrap();
        let mut restored = OutboundGroupSession::unpickle(&group.pickle()).unwrap();
        assert_eq!(restored.message_index(), 1);
        let encoded = restored.encrypt(b"two").unwrap();
        let mut receiver = InboundGroupSession::from_session_key(&group.session_key()).unwrap();
        assert_eq!(receiver.decrypt(&encoded).unwrap().plaintext, b"two");
    }

    /// Every truncation of every kind is rejected.
    #[test]
    fn every_truncation_is_rejected() {
        for (name, bytes) in samples() {
            for len in 0..bytes.len() {
                let truncated = &bytes[..len];
                let ok = match name {
                    "account" => Account::unpickle(truncated).is_ok(),
                    "olm session" => Session::unpickle(truncated).is_ok(),
                    "megolm outbound" => OutboundGroupSession::unpickle(truncated).is_ok(),
                    _ => InboundGroupSession::unpickle(truncated).is_ok(),
                };
                assert!(!ok, "{name} truncated to {len} bytes was accepted");
            }
        }
    }

    /// Recomputes the checksum over an edited body, so that a test reaches the check it targets
    /// and not the checksum.
    fn reseal(body: &[u8]) -> Vec<u8> {
        let mut out = body.to_vec();
        out.extend_from_slice(&Sha256::digest(body));
        out
    }

    /// Trailing bytes, and a pickle read as the wrong kind, are rejected.
    #[test]
    fn trailing_bytes_and_wrong_kind_are_rejected() {
        let samples = samples();
        let (_, account) = &samples[0];
        let body = &account[..account.len() - CHECKSUM_LENGTH];
        let mut extended = body.to_vec();
        extended.push(0);
        assert_eq!(
            Account::unpickle(&reseal(&extended)).err(),
            Some(Error::Malformed("pickle trailing bytes"))
        );
        assert!(Session::unpickle(account).is_err());
        assert!(OutboundGroupSession::unpickle(account).is_err());
    }

    /// Every single-bit flip of every kind is rejected, whether it lands in the header, a key or
    /// the checksum itself.
    #[test]
    fn every_bit_flip_is_rejected() {
        for (name, bytes) in samples() {
            for index in 0..bytes.len() {
                for bit in 0..8 {
                    let mut flipped = bytes.to_vec();
                    flipped[index] ^= 1 << bit;
                    let result = match name {
                        "account" => Account::unpickle(&flipped).is_ok(),
                        "olm session" => Session::unpickle(&flipped).is_ok(),
                        "megolm outbound" => OutboundGroupSession::unpickle(&flipped).is_ok(),
                        _ => InboundGroupSession::unpickle(&flipped).is_ok(),
                    };
                    assert!(!result, "{name} flip {index}:{bit} accepted");
                }
            }
        }
    }

    /// The one-time key count sits after the header, the two 32-byte secrets and the next id.
    /// A count larger than the key limit is rejected before anything is allocated.
    #[test]
    fn corrupt_counts_are_rejected_before_allocating() {
        let mut account = Account::new().unwrap();
        account.generate_one_time_keys(1).unwrap();
        let pickled = account.pickle();
        let mut body = pickled[..pickled.len() - CHECKSUM_LENGTH].to_vec();
        let count_at = 2 + 32 + 32 + 4;
        body[count_at..count_at + 4].copy_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(
            Account::unpickle(&reseal(&body)).err(),
            Some(Error::Malformed("pickle count"))
        );
    }
}
