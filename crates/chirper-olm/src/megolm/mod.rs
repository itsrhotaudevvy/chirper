//! Megolm group sessions: an outbound session that a device uses to send to a room, and the
//! inbound session that the other members hold for it.
//!
//! Port of goolm `session/megolm_outbound_session.go`, `session/megolm_inbound_session.go` and
//! `megolm/megolm.go`. An inbound session decrypts any message from its ratchet range. It advances
//! a copy of the ratchet to the message index and commits only once the signature and MAC verify.

mod ratchet;
mod wire;

use crate::error::{Error, Result};
use crate::keys::{Ed25519KeyPair, Ed25519PublicKey, KEY_LENGTH, decode_base64, encode_base64};
use crate::pickle::{Parser, Writer};
use ratchet::Ratchet;
use wire::GroupMessage;

/// The index and plaintext of a decrypted group message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decrypted {
    /// The decrypted bytes. Once returned, the caller owns them.
    pub plaintext: Vec<u8>,
    /// The message index, for the driver's replay detection.
    pub message_index: u32,
}

/// The sending side of a Megolm session.
pub struct OutboundGroupSession {
    ratchet: Ratchet,
    signing: Ed25519KeyPair,
}

impl std::fmt::Debug for OutboundGroupSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "OutboundGroupSession {{ id: {}, index: {} }}",
            self.id(),
            self.message_index()
        )
    }
}

impl OutboundGroupSession {
    /// Creates a session with fresh random ratchet state and a fresh signing key.
    pub fn new() -> Result<Self> {
        Ok(Self {
            ratchet: Ratchet::random(0)?,
            signing: Ed25519KeyPair::generate()?,
        })
    }

    pub(crate) fn from_parts(ratchet: Ratchet, signing: Ed25519KeyPair) -> Self {
        Self { ratchet, signing }
    }

    /// The session id: the unpadded base64 of the signing public key.
    pub fn id(&self) -> String {
        self.signing.public_key().to_base64()
    }

    /// The index the next message will carry.
    pub fn message_index(&self) -> u32 {
        self.ratchet.counter()
    }

    /// Encrypts `plaintext` and advances the ratchet. Returns the unpadded base64 message.
    pub fn encrypt(&mut self, plaintext: &[u8]) -> Result<String> {
        if plaintext.is_empty() {
            return Err(Error::InvalidInput("empty plaintext"));
        }
        let cipher = self.ratchet.cipher()?;
        let message = GroupMessage {
            index: self.ratchet.counter(),
            ciphertext: cipher.encrypt(plaintext)?,
        };
        let encoded = message.encode_mac_sign(&cipher, &self.signing)?;
        self.ratchet.advance()?;
        Ok(encode_base64(&encoded))
    }

    /// The session-sharing message for the current ratchet state, base64. Send it to each
    /// device that should be able to read messages from here on.
    pub fn session_key(&self) -> String {
        encode_base64(&wire::encode_sharing(
            self.ratchet.counter(),
            self.ratchet.data(),
            &self.signing,
        ))
    }
}

/// The receiving side of a Megolm session.
#[derive(Clone)]
pub struct InboundGroupSession {
    latest: Ratchet,
    initial: Ratchet,
    signing_key: Ed25519PublicKey,
    verified: bool,
}

impl std::fmt::Debug for InboundGroupSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "InboundGroupSession {{ id: {}, first_index: {}, verified: {} }}",
            self.id(),
            self.first_known_index(),
            self.verified
        )
    }
}

impl InboundGroupSession {
    /// Imports a session-sharing message. The sender's signature is checked, so the session is
    /// verified from the start.
    pub fn from_session_key(session_key: &str) -> Result<Self> {
        let (counter, data, key) = wire::decode_sharing(&decode_base64(session_key)?)?;
        let ratchet = Ratchet::new(counter, data);
        Ok(Self {
            latest: ratchet.clone(),
            initial: ratchet,
            signing_key: key,
            verified: true,
        })
    }

    /// Imports an exported session. The export is unsigned, so the session is unverified until
    /// its first successful decryption.
    pub fn from_export(export: &str) -> Result<Self> {
        let (counter, data, key) = wire::decode_export(&decode_base64(export)?)?;
        let ratchet = Ratchet::new(counter, data);
        Ok(Self {
            latest: ratchet.clone(),
            initial: ratchet,
            signing_key: key,
            verified: false,
        })
    }

    /// The session id: the unpadded base64 of the signing public key.
    pub fn id(&self) -> String {
        self.signing_key.to_base64()
    }

    /// The Ed25519 key that signs this session's messages.
    pub fn signing_key(&self) -> Ed25519PublicKey {
        self.signing_key
    }

    /// The first message index this session can decrypt.
    pub fn first_known_index(&self) -> u32 {
        self.initial.counter()
    }

    /// Whether the session's signing key has been proven by a signature check.
    pub fn is_verified(&self) -> bool {
        self.verified
    }

    /// The ratchet at `index`, and whether it is the latest state (so a success should commit).
    fn ratchet_at(&self, index: u32) -> Result<(Ratchet, bool)> {
        // Half the counter space: a difference under 2^31 counts as ahead, as goolm decides.
        const HALF: u32 = 1 << 31;
        if index.wrapping_sub(self.latest.counter()) < HALF {
            let mut ratchet = self.latest.clone();
            ratchet.advance_to(index)?;
            return Ok((ratchet, true));
        }
        if index.wrapping_sub(self.initial.counter()) >= HALF {
            return Err(Error::MessageIndexOutOfRange(index));
        }
        let mut ratchet = self.initial.clone();
        ratchet.advance_to(index)?;
        Ok((ratchet, false))
    }

    /// Decrypts an unpadded base64 group message.
    pub fn decrypt(&mut self, ciphertext: &str) -> Result<Decrypted> {
        if ciphertext.is_empty() {
            return Err(Error::InvalidInput("empty ciphertext"));
        }
        let bytes = decode_base64(ciphertext)?;
        let message = GroupMessage::decode(&bytes)?;
        if !GroupMessage::verify_signature(&self.signing_key, &bytes) {
            return Err(Error::BadSignature);
        }
        let (candidate, is_latest) = self.ratchet_at(message.index)?;
        let cipher = candidate.cipher()?;
        if !GroupMessage::verify_mac(&cipher, &bytes) {
            return Err(Error::BadMac);
        }
        let plaintext = cipher.decrypt(&message.ciphertext)?;
        if is_latest {
            self.latest = candidate;
        }
        self.verified = true;
        Ok(Decrypted {
            plaintext,
            message_index: message.index,
        })
    }

    /// The session export at `index`, base64, for sharing a single past range of messages.
    pub fn export_at(&self, index: u32) -> Result<String> {
        let (ratchet, _) = self.ratchet_at(index)?;
        Ok(encode_base64(&wire::encode_export(
            ratchet.counter(),
            ratchet.data(),
            &self.signing_key,
        )))
    }
}

impl OutboundGroupSession {
    /// Writes the ratchet and the signing seed.
    pub(crate) fn write_state(&self, writer: &mut Writer) {
        self.ratchet.write_state(writer);
        let seed = self.signing.seed();
        writer.raw(&seed[..]);
    }

    /// Reads the state written by [`OutboundGroupSession::write_state`].
    pub(crate) fn read_state(parser: &mut Parser<'_>) -> Result<Self> {
        let ratchet = Ratchet::read_state(parser)?;
        let seed: [u8; KEY_LENGTH] = parser.array()?;
        Ok(Self::from_parts(ratchet, Ed25519KeyPair::from_seed(&seed)))
    }
}

impl InboundGroupSession {
    /// Writes both ratchets, the signing key and the verified flag.
    pub(crate) fn write_state(&self, writer: &mut Writer) {
        self.latest.write_state(writer);
        self.initial.write_state(writer);
        writer.raw(self.signing_key.as_bytes());
        writer.flag(self.verified);
    }

    /// Reads the state written by [`InboundGroupSession::write_state`].
    pub(crate) fn read_state(parser: &mut Parser<'_>) -> Result<Self> {
        let latest = Ratchet::read_state(parser)?;
        let initial = Ratchet::read_state(parser)?;
        let signing_key = Ed25519PublicKey::from_slice(&parser.array::<KEY_LENGTH>()?)?;
        if !signing_key.is_valid() {
            return Err(Error::Malformed("pickled signing key"));
        }
        let verified = parser.flag()?;
        Ok(Self {
            latest,
            initial,
            signing_key,
            verified,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The goolm session key and ciphertext from TestGroupSessionExportImport.
    const SESSION_KEY: &str = include_str!("testdata/session_key.txt");
    const GROUP_MESSAGE: &str = include_str!("testdata/group_message.txt");

    fn fixture(text: &str) -> &str {
        text.trim()
    }

    #[test]
    fn decrypts_goolm_session_key_and_message() {
        let mut inbound = InboundGroupSession::from_session_key(fixture(SESSION_KEY)).unwrap();
        assert!(inbound.is_verified());
        let decrypted = inbound.decrypt(fixture(GROUP_MESSAGE)).unwrap();
        assert_eq!(decrypted.plaintext, b"Message");
        assert_eq!(decrypted.message_index, 0);
    }

    /// goolm TestGroupSessionExportImport: export at index 0 and re-import. The import is
    /// unverified until its first decryption succeeds.
    #[test]
    fn export_and_import_at_index() {
        let inbound = InboundGroupSession::from_session_key(fixture(SESSION_KEY)).unwrap();
        let exported = inbound.export_at(0).unwrap();
        let mut second = InboundGroupSession::from_export(&exported).unwrap();
        assert!(!second.is_verified());
        assert_eq!(
            second.decrypt(fixture(GROUP_MESSAGE)).unwrap().plaintext,
            b"Message"
        );
        assert!(second.is_verified());
    }

    /// goolm TestBadSignatureGroupMessage: changing the final byte breaks the signature.
    #[test]
    fn tampered_signature_is_rejected() {
        let mut inbound = InboundGroupSession::from_session_key(fixture(SESSION_KEY)).unwrap();
        let mut bytes = decode_base64(fixture(GROUP_MESSAGE)).unwrap();
        *bytes.last_mut().unwrap() ^= 0x01;
        let tampered = encode_base64(&bytes);
        assert_eq!(inbound.decrypt(&tampered).unwrap_err(), Error::BadSignature);
    }

    #[test]
    fn outbound_round_trip_with_session_key_and_index() {
        let mut outbound = OutboundGroupSession::new().unwrap();
        let mut inbound = InboundGroupSession::from_session_key(&outbound.session_key()).unwrap();
        assert_eq!(inbound.id(), outbound.id());
        let first = outbound.encrypt(b"one").unwrap();
        let second = outbound.encrypt(b"two").unwrap();
        assert_eq!(outbound.message_index(), 2);
        assert_eq!(inbound.decrypt(&second).unwrap().plaintext, b"two");
        assert_eq!(inbound.decrypt(&first).unwrap().plaintext, b"one");
        assert_eq!(inbound.decrypt(&second).unwrap().message_index, 1);
    }

    #[test]
    fn decrypts_across_many_ratchet_turns_and_out_of_order() {
        let mut outbound = OutboundGroupSession::new().unwrap();
        let mut inbound = InboundGroupSession::from_session_key(&outbound.session_key()).unwrap();
        let messages: Vec<(u32, String)> = (0..600u32)
            .map(|i| {
                let text = format!("message {i}");
                let encoded = outbound.encrypt(text.as_bytes()).unwrap();
                (i, encoded)
            })
            .collect();
        for (i, encoded) in messages.iter().rev().take(300) {
            let decrypted = inbound.decrypt(encoded).unwrap();
            assert_eq!(decrypted.message_index, *i);
            assert_eq!(decrypted.plaintext, format!("message {i}").as_bytes());
        }
        for (i, encoded) in messages.iter().take(300) {
            assert_eq!(inbound.decrypt(encoded).unwrap().message_index, *i);
        }
    }

    /// A message sent before the session was shared is outside the shared range, so it is
    /// refused, while messages from the shared point onward still decrypt.
    #[test]
    fn index_before_the_shared_range_is_refused() {
        let mut outbound = OutboundGroupSession::new().unwrap();
        let before_sharing = outbound.encrypt(b"before").unwrap();
        let mut inbound = InboundGroupSession::from_session_key(&outbound.session_key()).unwrap();
        assert_eq!(inbound.first_known_index(), 1);
        assert_eq!(
            inbound.decrypt(&before_sharing),
            Err(Error::MessageIndexOutOfRange(0))
        );
        let after = outbound.encrypt(b"after").unwrap();
        assert_eq!(inbound.decrypt(&after).unwrap().plaintext, b"after");
    }

    #[test]
    fn empty_inputs_are_rejected() {
        let mut outbound = OutboundGroupSession::new().unwrap();
        assert!(outbound.encrypt(b"").is_err());
        let mut inbound = InboundGroupSession::from_session_key(&outbound.session_key()).unwrap();
        assert!(inbound.decrypt("").is_err());
    }

    #[test]
    fn corrupted_group_messages_fail_and_leave_state_intact() {
        let mut outbound = OutboundGroupSession::new().unwrap();
        let mut inbound = InboundGroupSession::from_session_key(&outbound.session_key()).unwrap();
        let genuine = outbound.encrypt(b"integrity").unwrap();
        let bytes = decode_base64(&genuine).unwrap();
        for len in 0..bytes.len() {
            assert!(
                inbound
                    .clone()
                    .decrypt(&encode_base64(&bytes[..len]))
                    .is_err(),
                "len {len}"
            );
        }
        for index in 0..bytes.len() {
            let mut flipped = bytes.clone();
            flipped[index] ^= 0x10;
            assert!(
                inbound.clone().decrypt(&encode_base64(&flipped)).is_err(),
                "flip {index}"
            );
        }
        assert_eq!(inbound.decrypt(&genuine).unwrap().plaintext, b"integrity");
    }
}
