//! The Olm wire format: the `Message` that carries a ratchet step, and the `PreKeyMessage` that
//! wraps the first message of a session with the keys the receiver needs.
//!
//! Layout matches libolm and goolm byte for byte. Both are protobuf-style: a version byte, then
//! tagged fields. A `Message` ends with an 8-byte MAC that covers everything before it. A
//! `PreKeyMessage` has no MAC of its own, since the `Message` inside it carries one.
//!
//! The parsers never trust a length. Every read is bounds-checked, and a single byte flip or
//! truncation makes decoding or MAC verification fail.

use crate::codec::{Reader, put_bytes, put_varint};
use crate::error::{Error, Result};
use crate::kdf::{AesSha2, MAC_LENGTH};
use crate::keys::Curve25519PublicKey;

/// The Olm protocol version written into every message.
pub(crate) const PROTOCOL_VERSION: u8 = 3;

const RATCHET_KEY_TAG: u64 = 0x0a;
const COUNTER_TAG: u64 = 0x10;
const CIPHERTEXT_TAG: u64 = 0x22;

const PRE_KEY_ONE_TIME_TAG: u64 = 0x0a;
const PRE_KEY_BASE_TAG: u64 = 0x12;
const PRE_KEY_IDENTITY_TAG: u64 = 0x1a;
const PRE_KEY_MESSAGE_TAG: u64 = 0x22;

/// One ratchet message: the sender's ratchet key, the message counter, and the ciphertext.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Message {
    pub(crate) ratchet_key: Curve25519PublicKey,
    pub(crate) counter: u32,
    pub(crate) ciphertext: Vec<u8>,
}

impl Message {
    /// Parses a message with its trailing MAC. The MAC is not checked here, because the key to
    /// check it with may not be known yet. Use [`Message::verify_mac`] for that.
    pub(crate) fn decode(input: &[u8]) -> Result<Self> {
        if input.len() < MAC_LENGTH {
            return Err(Error::Malformed("olm message"));
        }
        let body = &input[..input.len() - MAC_LENGTH];
        let mut reader = Reader::new(body, "olm message");
        let version = reader.byte()?;
        if version != PROTOCOL_VERSION {
            return Err(Error::UnsupportedVersion(version));
        }
        let mut ratchet_key = None;
        let mut counter = None;
        let mut ciphertext = None;
        while !reader.is_empty() {
            let key = reader.varint()?;
            match key & 0b111 {
                0 => {
                    let value = reader.varint()?;
                    if key == COUNTER_TAG {
                        counter = Some(
                            u32::try_from(value).map_err(|_| Error::Malformed("olm counter"))?,
                        );
                    }
                }
                2 => {
                    let value = reader.var_bytes()?;
                    match key {
                        RATCHET_KEY_TAG => ratchet_key = Some(value),
                        CIPHERTEXT_TAG => ciphertext = Some(value),
                        _ => {}
                    }
                }
                _ => return Err(Error::Malformed("olm message field")),
            }
        }
        let ratchet_key = ratchet_key.ok_or(Error::Malformed("olm message"))?;
        let counter = counter.ok_or(Error::Malformed("olm message"))?;
        let ciphertext = ciphertext.ok_or(Error::Malformed("olm message"))?;
        if ciphertext.is_empty() {
            return Err(Error::Malformed("olm message"));
        }
        Ok(Self {
            ratchet_key: Curve25519PublicKey::from_slice(ratchet_key)?,
            counter,
            ciphertext: ciphertext.to_vec(),
        })
    }

    /// Encodes the message and appends the MAC computed with `cipher`.
    pub(crate) fn encode_with_mac(&self, cipher: &AesSha2) -> Result<Vec<u8>> {
        let mut out = vec![PROTOCOL_VERSION];
        put_varint(&mut out, RATCHET_KEY_TAG);
        put_bytes(&mut out, self.ratchet_key.as_bytes());
        put_varint(&mut out, COUNTER_TAG);
        put_varint(&mut out, u64::from(self.counter));
        put_varint(&mut out, CIPHERTEXT_TAG);
        put_bytes(&mut out, &self.ciphertext);
        let mac = cipher.mac(&out)?;
        out.extend_from_slice(&mac);
        Ok(out)
    }

    /// Checks the trailing MAC of `input` against `cipher`. Returns `false` if `input` is too
    /// short to carry one.
    pub(crate) fn verify_mac(cipher: &AesSha2, input: &[u8]) -> bool {
        let Some(split) = input.len().checked_sub(MAC_LENGTH) else {
            return false;
        };
        cipher.verify_mac(&input[..split], &input[split..])
    }
}

/// The first message of a session: the sender's identity key and base key, the receiver's
/// one-time key, and the ratchet message that follows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreKeyMessage {
    one_time_key: Curve25519PublicKey,
    identity_key: Curve25519PublicKey,
    base_key: Curve25519PublicKey,
    message: Vec<u8>,
}

impl PreKeyMessage {
    pub(crate) fn new(
        one_time_key: Curve25519PublicKey,
        identity_key: Curve25519PublicKey,
        base_key: Curve25519PublicKey,
        message: Vec<u8>,
    ) -> Self {
        Self {
            one_time_key,
            identity_key,
            base_key,
            message,
        }
    }

    /// Parses a pre-key message. Unknown fields are skipped. Missing or wrong-length keys are
    /// errors.
    pub fn decode(input: &[u8]) -> Result<Self> {
        let mut reader = Reader::new(input, "pre-key message");
        let version = reader.byte()?;
        if version != PROTOCOL_VERSION {
            return Err(Error::UnsupportedVersion(version));
        }
        let mut one_time = None;
        let mut identity = None;
        let mut base = None;
        let mut message = None;
        while !reader.is_empty() {
            let key = reader.varint()?;
            match key & 0b111 {
                0 => {
                    reader.varint()?;
                }
                2 => {
                    let value = reader.var_bytes()?;
                    match key {
                        PRE_KEY_ONE_TIME_TAG => one_time = Some(value),
                        PRE_KEY_BASE_TAG => base = Some(value),
                        PRE_KEY_IDENTITY_TAG => identity = Some(value),
                        PRE_KEY_MESSAGE_TAG => message = Some(value),
                        _ => {}
                    }
                }
                _ => return Err(Error::Malformed("pre-key message field")),
            }
        }
        let message = message.ok_or(Error::Malformed("pre-key message"))?;
        if message.is_empty() {
            return Err(Error::Malformed("pre-key message"));
        }
        Ok(Self {
            one_time_key: Curve25519PublicKey::from_slice(
                one_time.ok_or(Error::Malformed("pre-key message"))?,
            )?,
            identity_key: Curve25519PublicKey::from_slice(
                identity.ok_or(Error::Malformed("pre-key message"))?,
            )?,
            base_key: Curve25519PublicKey::from_slice(
                base.ok_or(Error::Malformed("pre-key message"))?,
            )?,
            message: message.to_vec(),
        })
    }

    /// Encodes the message in the same field order as libolm.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![PROTOCOL_VERSION];
        put_varint(&mut out, PRE_KEY_ONE_TIME_TAG);
        put_bytes(&mut out, self.one_time_key.as_bytes());
        put_varint(&mut out, PRE_KEY_IDENTITY_TAG);
        put_bytes(&mut out, self.identity_key.as_bytes());
        put_varint(&mut out, PRE_KEY_BASE_TAG);
        put_bytes(&mut out, self.base_key.as_bytes());
        put_varint(&mut out, PRE_KEY_MESSAGE_TAG);
        put_bytes(&mut out, &self.message);
        out
    }

    /// The one-time key the sender used.
    pub fn one_time_key(&self) -> Curve25519PublicKey {
        self.one_time_key
    }

    /// The sender's identity key.
    pub fn identity_key(&self) -> Curve25519PublicKey {
        self.identity_key
    }

    /// The sender's base key.
    pub fn base_key(&self) -> Curve25519PublicKey {
        self.base_key
    }

    /// The ratchet message inside, with its MAC.
    pub fn message(&self) -> &[u8] {
        &self.message
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(byte: u8) -> Curve25519PublicKey {
        Curve25519PublicKey::from_slice(&[byte; 32]).unwrap()
    }

    /// The field layout of goolm's TestPreKeyMessageEncode, with 32-byte keys (the length that
    /// `PreKeyMessage` requires). Tags come out in the same order as goolm writes them.
    #[test]
    fn pre_key_encode_has_goolm_field_order() {
        let message = PreKeyMessage::new(key(0x11), key(0x22), key(0x33), b"message".to_vec());
        let mut expected = vec![0x03, 0x0a, 0x20];
        expected.extend_from_slice(&[0x11; 32]);
        expected.extend_from_slice(&[0x1a, 0x20]);
        expected.extend_from_slice(&[0x22; 32]);
        expected.extend_from_slice(&[0x12, 0x20]);
        expected.extend_from_slice(&[0x33; 32]);
        expected.extend_from_slice(&[0x22, 0x07]);
        expected.extend_from_slice(b"message");
        assert_eq!(message.encode(), expected);
        assert_eq!(PreKeyMessage::decode(&expected).unwrap(), message);
    }

    #[test]
    fn pre_key_round_trip() {
        let original = PreKeyMessage::new(key(1), key(2), key(3), b"inner".to_vec());
        let encoded = original.encode();
        assert_eq!(encoded[0], PROTOCOL_VERSION);
        assert_eq!(PreKeyMessage::decode(&encoded).unwrap(), original);
    }

    /// Every truncation of a pre-key message is rejected. A flip may still parse, because a changed
    /// key is a different valid key. The session then rejects it, but the parser must not panic.
    #[test]
    fn pre_key_truncations_are_rejected_and_flips_do_not_panic() {
        let encoded = PreKeyMessage::new(key(1), key(2), key(3), b"inner".to_vec()).encode();
        for len in 0..encoded.len() {
            assert!(
                PreKeyMessage::decode(&encoded[..len]).is_err(),
                "truncation {len}"
            );
        }
        for index in 0..encoded.len() {
            for bit in 0..8 {
                let mut flipped = encoded.clone();
                flipped[index] ^= 1 << bit;
                let _ = PreKeyMessage::decode(&flipped);
            }
        }
    }

    #[test]
    fn pre_key_skips_unknown_fields() {
        let mut encoded = PreKeyMessage::new(key(1), key(2), key(3), b"inner".to_vec()).encode();
        let mut extended = encoded.clone();
        put_varint(&mut extended, 0x18);
        put_varint(&mut extended, 99);
        assert_eq!(
            PreKeyMessage::decode(&extended).unwrap(),
            PreKeyMessage::decode(&encoded).unwrap()
        );
        encoded.truncate(encoded.len() - 1);
        assert!(PreKeyMessage::decode(&encoded).is_err());
    }

    #[test]
    fn message_decode_matches_goolm_fields() {
        // The field layout of goolm's TestMessageDecode, with a 32-byte ratchet key.
        let mut raw = vec![0x03, 0x0a, 0x20];
        raw.extend_from_slice(&[7u8; 32]);
        raw.extend_from_slice(&[0x10, 0x01, 0x22, 0x0a]);
        raw.extend_from_slice(b"ciphertext");
        raw.extend_from_slice(b"hmacsha2");
        let decoded = Message::decode(&raw).unwrap();
        assert_eq!(decoded.counter, 1);
        assert_eq!(decoded.ratchet_key, key(7));
        assert_eq!(decoded.ciphertext, b"ciphertext");
    }

    #[test]
    fn message_round_trip_with_mac() {
        let cipher = AesSha2::new(b"secret", b"OLM_KEYS").unwrap();
        let message = Message {
            ratchet_key: key(9),
            counter: 1234,
            ciphertext: vec![0xaa; 32],
        };
        let encoded = message.encode_with_mac(&cipher).unwrap();
        assert!(Message::verify_mac(&cipher, &encoded));
        assert_eq!(Message::decode(&encoded).unwrap(), message);
    }

    /// Every truncation and every single-bit flip of a valid message must fail to decode or fail
    /// the MAC. Nothing may panic.
    #[test]
    fn every_truncation_and_bit_flip_is_rejected() {
        let cipher = AesSha2::new(b"secret", b"OLM_KEYS").unwrap();
        let message = Message {
            ratchet_key: key(9),
            counter: 7,
            ciphertext: vec![0x42; 48],
        };
        let encoded = message.encode_with_mac(&cipher).unwrap();
        for len in 0..encoded.len() {
            let truncated = &encoded[..len];
            let accepted =
                Message::decode(truncated).is_ok() && Message::verify_mac(&cipher, truncated);
            assert!(!accepted, "truncation to {len} accepted");
        }
        for index in 0..encoded.len() {
            for bit in 0..8 {
                let mut flipped = encoded.clone();
                flipped[index] ^= 1 << bit;
                let accepted =
                    Message::decode(&flipped).is_ok() && Message::verify_mac(&cipher, &flipped);
                assert!(!accepted, "flip at byte {index} bit {bit} accepted");
            }
        }
    }

    #[test]
    fn message_rejects_wrong_version_and_wire_type() {
        let mut raw = vec![0x02];
        raw.extend_from_slice(&[0u8; 20]);
        assert!(matches!(
            Message::decode(&raw),
            Err(Error::UnsupportedVersion(2))
        ));
        let bad_wire_type = [0x03, 0x0b, 0, 0, 0, 0, 0, 0, 0, 0];
        assert!(Message::decode(&bad_wire_type).is_err());
    }
}
