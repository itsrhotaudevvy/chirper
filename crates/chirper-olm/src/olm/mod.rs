//! Olm sessions: the Double Ratchet with the X3DH-style triple Diffie-Hellman that starts it.
//!
//! Port of goolm `session/olm_session.go`. A session is created from an account, either as the
//! sender ([`Session::outbound`] via [`crate::account::Account::outbound_session`]) or as the
//! receiver from a pre-key message ([`crate::account::Account::inbound_session`]). Until the
//! receiver replies, every message is a [`MessageType::PreKey`] message.

mod ratchet;
mod wire;

use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::keys::{Curve25519KeyPair, Curve25519PublicKey, decode_base64, encode_base64};
use ratchet::Ratchet;

use crate::keys::KEY_LENGTH;
use crate::pickle::{Parser, Writer};

pub use wire::PreKeyMessage;

/// The type of an Olm ciphertext, as Matrix's `m.olm.v1` payload labels it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageType {
    /// Type 0: a pre-key message that carries the session setup.
    PreKey,
    /// Type 1: an ordinary ratchet message.
    Normal,
}

impl MessageType {
    /// The Matrix wire number.
    pub fn as_u8(self) -> u8 {
        match self {
            MessageType::PreKey => 0,
            MessageType::Normal => 1,
        }
    }

    /// Parses the Matrix wire number.
    pub fn from_u8(value: u8) -> Result<Self> {
        match value {
            0 => Ok(MessageType::PreKey),
            1 => Ok(MessageType::Normal),
            _ => Err(Error::Malformed("olm message type")),
        }
    }
}

/// An Olm session with one peer device.
#[derive(Clone)]
pub struct Session {
    received_message: bool,
    alice_identity: Curve25519PublicKey,
    alice_base: Curve25519PublicKey,
    bob_one_time: Curve25519PublicKey,
    ratchet: Ratchet,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Session {{ id: {}, received: {} }}",
            self.session_id(),
            self.received_message
        )
    }
}

/// The triple Diffie-Hellman secret, zeroized on drop: the three agreements concatenated.
fn triple_dh(first: [&[u8; 32]; 3]) -> Zeroizing<Vec<u8>> {
    let mut secret = Zeroizing::new(Vec::with_capacity(96));
    for part in first {
        secret.extend_from_slice(part);
    }
    secret
}

impl Session {
    /// Starts a session as the sender. `our_identity` is our Curve25519 identity key.
    pub(crate) fn outbound(
        our_identity: &Curve25519KeyPair,
        their_identity: Curve25519PublicKey,
        their_one_time: Curve25519PublicKey,
    ) -> Result<Self> {
        let base = Curve25519KeyPair::generate()?;
        let ratchet_key = Curve25519KeyPair::generate()?;
        let id_one_time = our_identity.agree(&their_one_time)?;
        let base_identity = base.agree(&their_identity)?;
        let base_one_time = base.agree(&their_one_time)?;
        let secret = triple_dh([
            id_one_time.as_bytes(),
            base_identity.as_bytes(),
            base_one_time.as_bytes(),
        ]);
        Ok(Self {
            received_message: false,
            alice_identity: our_identity.public_key(),
            alice_base: base.public_key(),
            bob_one_time: their_one_time,
            ratchet: Ratchet::init_alice(&secret[..], ratchet_key)?,
        })
    }

    /// Starts a session as the receiver from a pre-key message. `one_time` is the key pair the
    /// message names, and `their_identity`, when given, must match the message's identity key.
    pub(crate) fn inbound(
        our_identity: &Curve25519KeyPair,
        their_identity: Option<Curve25519PublicKey>,
        pre_key: &PreKeyMessage,
        one_time: &Curve25519KeyPair,
    ) -> Result<Self> {
        if their_identity.is_some_and(|expected| expected != pre_key.identity_key()) {
            return Err(Error::IdentityMismatch);
        }
        let inner = wire::Message::decode(pre_key.message())?;
        let id_one_time = one_time.agree(&pre_key.identity_key())?;
        let base_identity = our_identity.agree(&pre_key.base_key())?;
        let base_one_time = one_time.agree(&pre_key.base_key())?;
        let secret = triple_dh([
            id_one_time.as_bytes(),
            base_identity.as_bytes(),
            base_one_time.as_bytes(),
        ]);
        Ok(Self {
            received_message: false,
            alice_identity: pre_key.identity_key(),
            alice_base: pre_key.base_key(),
            bob_one_time: one_time.public_key(),
            ratchet: Ratchet::init_bob(&secret[..], inner.ratchet_key)?,
        })
    }

    /// Whether the peer has sent us a message, after which replies are ordinary messages.
    pub fn has_received_message(&self) -> bool {
        self.received_message
    }

    /// The type the next [`Session::encrypt`] call will produce.
    pub fn next_message_type(&self) -> MessageType {
        if self.received_message {
            MessageType::Normal
        } else {
            MessageType::PreKey
        }
    }

    /// Encrypts `plaintext`. Returns the message type and the unpadded base64 ciphertext.
    pub fn encrypt(&mut self, plaintext: &[u8]) -> Result<(MessageType, String)> {
        if plaintext.is_empty() {
            return Err(Error::InvalidInput("empty plaintext"));
        }
        let message_type = self.next_message_type();
        let inner = self.ratchet.encrypt(plaintext)?;
        let body = if self.received_message {
            inner
        } else {
            PreKeyMessage::new(
                self.bob_one_time,
                self.alice_identity,
                self.alice_base,
                inner,
            )
            .encode()
        };
        Ok((message_type, encode_base64(&body)))
    }

    /// Decrypts an unpadded base64 ciphertext of the given type.
    pub fn decrypt(&mut self, ciphertext: &str, message_type: MessageType) -> Result<Vec<u8>> {
        if ciphertext.is_empty() {
            return Err(Error::InvalidInput("empty ciphertext"));
        }
        let bytes = decode_base64(ciphertext)?;
        let inner = match message_type {
            MessageType::PreKey => PreKeyMessage::decode(&bytes)?.message().to_vec(),
            MessageType::Normal => bytes,
        };
        let plaintext = self.ratchet.decrypt(&inner)?;
        self.received_message = true;
        Ok(plaintext)
    }

    /// Whether a pre-key message belongs to this session. Used to route a repeated pre-key
    /// message to the session it already created, rather than making a second one.
    pub fn matches_inbound(&self, their_identity: Option<&str>, pre_key: &str) -> Result<bool> {
        if pre_key.is_empty() {
            return Err(Error::InvalidInput("empty pre-key message"));
        }
        let pre = PreKeyMessage::decode(&decode_base64(pre_key)?)?;
        let identity_matches = match their_identity {
            Some(key) => Curve25519PublicKey::from_base64(key)? == self.alice_identity,
            None => true,
        };
        Ok(identity_matches
            && pre.identity_key() == self.alice_identity
            && pre.base_key() == self.alice_base
            && pre.one_time_key() == self.bob_one_time)
    }

    /// The session id: unpadded base64 of SHA-256 over the three public keys that created it.
    /// Both ends compute the same value.
    pub fn session_id(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(self.alice_identity.as_bytes());
        hasher.update(self.alice_base.as_bytes());
        hasher.update(self.bob_one_time.as_bytes());
        encode_base64(&hasher.finalize())
    }
}

impl Session {
    /// Writes the session: the flags, the three public keys that created it, and the ratchet.
    pub(crate) fn write_state(&self, writer: &mut Writer) {
        writer.flag(self.received_message);
        writer.raw(self.alice_identity.as_bytes());
        writer.raw(self.alice_base.as_bytes());
        writer.raw(self.bob_one_time.as_bytes());
        self.ratchet.write_state(writer);
    }

    /// Reads the session written by [`Session::write_state`].
    pub(crate) fn read_state(parser: &mut Parser<'_>) -> Result<Self> {
        let received_message = parser.flag()?;
        let alice_identity = Curve25519PublicKey::from_slice(&parser.array::<KEY_LENGTH>()?)?;
        let alice_base = Curve25519PublicKey::from_slice(&parser.array::<KEY_LENGTH>()?)?;
        let bob_one_time = Curve25519PublicKey::from_slice(&parser.array::<KEY_LENGTH>()?)?;
        let ratchet = Ratchet::read_state(parser)?;
        Ok(Self {
            received_message,
            alice_identity,
            alice_base,
            bob_one_time,
            ratchet,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account::Account;

    /// Two accounts, one one-time key on Bob's side, and an established session each way.
    fn pair() -> (Session, Session) {
        let alice = Account::new().unwrap();
        let mut bob = Account::new().unwrap();
        bob.generate_one_time_keys(1).unwrap();
        let one_time = bob
            .one_time_keys_unpublished()
            .into_values()
            .next()
            .unwrap();
        let mut outbound = alice
            .outbound_session(&bob.identity_keys().curve25519, &one_time)
            .unwrap();
        let (kind, first) = outbound.encrypt(b"first").unwrap();
        assert_eq!(kind, MessageType::PreKey);
        let mut inbound = bob
            .inbound_session(Some(&alice.identity_keys().curve25519), &first)
            .unwrap();
        assert_eq!(
            inbound.decrypt(&first, MessageType::PreKey).unwrap(),
            b"first"
        );
        (outbound, inbound)
    }

    #[test]
    fn message_type_wire_numbers() {
        assert_eq!(MessageType::PreKey.as_u8(), 0);
        assert_eq!(MessageType::from_u8(1).unwrap(), MessageType::Normal);
        assert!(MessageType::from_u8(2).is_err());
    }

    #[test]
    fn session_round_trip_both_ways() {
        let (mut alice, mut bob) = pair();
        assert!(!alice.has_received_message());
        let (_, reply) = bob.encrypt(b"from bob").unwrap();
        assert_eq!(
            alice.decrypt(&reply, MessageType::Normal).unwrap(),
            b"from bob"
        );
        assert!(alice.has_received_message());
        assert_eq!(alice.next_message_type(), MessageType::Normal);
        let (kind, second) = alice.encrypt(b"second").unwrap();
        assert_eq!(kind, MessageType::Normal);
        assert_eq!(
            bob.decrypt(&second, MessageType::Normal).unwrap(),
            b"second"
        );
    }

    #[test]
    fn replayed_message_key_is_not_found() {
        let (mut alice, mut bob) = pair();
        let (_, reply) = bob.encrypt(b"x").unwrap();
        alice.decrypt(&reply, MessageType::Normal).unwrap();
        assert_eq!(
            alice.decrypt(&reply, MessageType::Normal),
            Err(Error::MessageKeyNotFound)
        );
    }

    /// Two messages per round from Alice, one reply from Bob, for 100 rounds. Within a chain,
    /// odd rounds deliver the second message first, so the first is recovered from the skipped
    /// keys. Every fourth round drops one message of the pair.
    #[test]
    fn hundred_rounds_each_way_with_reordering_and_drops() {
        let (mut alice, mut bob) = pair();
        let mut alice_delivered = 0usize;
        let mut bob_delivered = 0usize;
        for round in 0..100u32 {
            let first = format!("a{round}.0");
            let second = format!("a{round}.1");
            let (kind0, ciphertext0) = alice.encrypt(first.as_bytes()).unwrap();
            let (kind1, ciphertext1) = alice.encrypt(second.as_bytes()).unwrap();
            match round % 4 {
                0 => {
                    assert_eq!(bob.decrypt(&ciphertext0, kind0).unwrap(), first.as_bytes());
                    assert_eq!(bob.decrypt(&ciphertext1, kind1).unwrap(), second.as_bytes());
                    alice_delivered += 2;
                }
                1 => {
                    assert_eq!(bob.decrypt(&ciphertext1, kind1).unwrap(), second.as_bytes());
                    assert_eq!(bob.decrypt(&ciphertext0, kind0).unwrap(), first.as_bytes());
                    alice_delivered += 2;
                }
                2 => {
                    assert_eq!(bob.decrypt(&ciphertext0, kind0).unwrap(), first.as_bytes());
                    alice_delivered += 1;
                }
                _ => {
                    assert_eq!(bob.decrypt(&ciphertext1, kind1).unwrap(), second.as_bytes());
                    alice_delivered += 1;
                }
            }
            let reply = format!("b{round}");
            let (kind, ciphertext) = bob.encrypt(reply.as_bytes()).unwrap();
            assert_eq!(alice.decrypt(&ciphertext, kind).unwrap(), reply.as_bytes());
            bob_delivered += 1;
        }
        assert_eq!(alice_delivered, 150);
        assert_eq!(bob_delivered, 100);
    }

    #[test]
    fn matches_inbound_recognises_the_session_that_made_it() {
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
        let inbound = bob.inbound_session(None, &first).unwrap();
        let (_, second) = outbound.encrypt(b"b").unwrap();
        assert!(inbound.matches_inbound(None, &first).unwrap());
        assert!(inbound.matches_inbound(None, &second).unwrap());
        assert!(
            !inbound
                .matches_inbound(Some(&bob.identity_keys().curve25519), &first)
                .unwrap()
        );
        assert_eq!(inbound.session_id(), outbound.session_id());
    }

    #[test]
    fn empty_plaintext_and_ciphertext_are_rejected() {
        let (mut alice, mut bob) = pair();
        assert!(alice.encrypt(b"").is_err());
        assert!(bob.decrypt("", MessageType::Normal).is_err());
    }

    /// Every truncation and single-bit flip of a message is rejected, and the rejected attempts
    /// leave the receiving session able to decrypt the genuine message afterwards.
    #[test]
    fn corrupted_messages_fail_and_leave_state_intact() {
        let (mut alice, mut bob) = pair();
        let (_, reply) = bob.encrypt(b"integrity").unwrap();
        let bytes = decode_base64(&reply).unwrap();
        for len in 0..bytes.len() {
            let candidate = encode_base64(&bytes[..len]);
            assert!(
                alice
                    .clone()
                    .decrypt(&candidate, MessageType::Normal)
                    .is_err(),
                "len {len}"
            );
        }
        for index in 0..bytes.len() {
            for bit in 0..8 {
                let mut flipped = bytes.clone();
                flipped[index] ^= 1 << bit;
                let candidate = encode_base64(&flipped);
                assert!(
                    alice
                        .clone()
                        .decrypt(&candidate, MessageType::Normal)
                        .is_err(),
                    "flip {index}:{bit}"
                );
            }
        }
        assert_eq!(
            alice.decrypt(&reply, MessageType::Normal).unwrap(),
            b"integrity"
        );
    }

    /// A pre-key message that goolm (mautrix-go's pure-Go Olm) produced, with fixed receiver keys
    /// (`testdata/goolm_*.txt`). Decrypting it here checks the wire format and the triple
    /// Diffie-Hellman against an independent implementation.
    #[test]
    fn decrypts_goolm_pre_key_message() {
        let bob = Curve25519KeyPair::from_secret_bytes(
            hex::decode("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb")
                .unwrap()
                .try_into()
                .unwrap(),
        );
        let one_time = Curve25519KeyPair::from_secret_bytes(
            hex::decode("1f1e1d1c1b1a191817161514131211100f0e0d0c0b0a09080706050403020100")
                .unwrap()
                .try_into()
                .unwrap(),
        );
        let alice_identity = Curve25519PublicKey::from_base64(
            include_str!("testdata/goolm_alice_identity.txt").trim(),
        )
        .unwrap();
        assert_eq!(
            bob.public_key().to_base64(),
            include_str!("testdata/goolm_bob_identity.txt").trim()
        );
        assert_eq!(
            one_time.public_key().to_base64(),
            include_str!("testdata/goolm_bob_otk.txt").trim()
        );
        let ciphertext = include_str!("testdata/goolm_prekey.txt").trim();
        let pre_key = PreKeyMessage::decode(&decode_base64(ciphertext).unwrap()).unwrap();
        let mut session =
            Session::inbound(&bob, Some(alice_identity), &pre_key, &one_time).unwrap();
        assert_eq!(
            session.decrypt(ciphertext, MessageType::PreKey).unwrap(),
            b"hello from goolm"
        );
        assert!(session.has_received_message());
    }
}
