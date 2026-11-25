//! The Megolm wire formats: the group message, the session-sharing message that gives a device
//! the ratchet, and the session export that carries it at a chosen index.
//!
//! Layouts match libolm and goolm. The group message is `version | index | ciphertext | MAC(8) |
//! signature(64)`, with the MAC under the message's AES-SHA2 key and the signature under the
//! session's Ed25519 key. The sharing message is `version 2 | counter | state(128) | pubkey(32) |
//! signature(64)` and the export is `version 1 | counter | state(128) | pubkey(32)`.

use crate::codec::{Reader, put_bytes, put_varint};
use crate::error::{Error, Result};
use crate::kdf::{AesSha2, MAC_LENGTH};
use crate::keys::{Ed25519KeyPair, Ed25519PublicKey, KEY_LENGTH, SIGNATURE_LENGTH};
use crate::megolm::ratchet::STATE_LENGTH;

/// The Megolm protocol version written into group messages.
pub(crate) const GROUP_VERSION: u8 = 3;
const INDEX_TAG: u64 = 0x08;
const CIPHERTEXT_TAG: u64 = 0x12;

const SHARING_VERSION: u8 = 0x02;
const SHARING_LENGTH: usize = 1 + 4 + STATE_LENGTH + KEY_LENGTH + SIGNATURE_LENGTH;
const EXPORT_VERSION: u8 = 0x01;
const EXPORT_LENGTH: usize = 1 + 4 + STATE_LENGTH + KEY_LENGTH;

/// A decoded group message, before its MAC and signature are checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GroupMessage {
    pub(crate) index: u32,
    pub(crate) ciphertext: Vec<u8>,
}

impl GroupMessage {
    /// Parses the message body. The MAC and signature are not checked. Use
    /// [`GroupMessage::verify_signature`] and [`GroupMessage::verify_mac`] for that.
    pub(crate) fn decode(input: &[u8]) -> Result<Self> {
        let min = MAC_LENGTH + SIGNATURE_LENGTH;
        if input.len() < min + 1 {
            return Err(Error::Malformed("megolm message"));
        }
        let body = &input[..input.len() - min];
        let mut reader = Reader::new(body, "megolm message");
        let version = reader.byte()?;
        if version != GROUP_VERSION {
            return Err(Error::UnsupportedVersion(version));
        }
        let mut index = None;
        let mut ciphertext = None;
        while !reader.is_empty() {
            let key = reader.varint()?;
            match key & 0b111 {
                0 => {
                    let value = reader.varint()?;
                    if key == INDEX_TAG {
                        index = Some(
                            u32::try_from(value).map_err(|_| Error::Malformed("megolm index"))?,
                        );
                    }
                }
                2 => {
                    let value = reader.var_bytes()?;
                    if key == CIPHERTEXT_TAG {
                        ciphertext = Some(value);
                    }
                }
                _ => return Err(Error::Malformed("megolm message field")),
            }
        }
        let index = index.ok_or(Error::Malformed("megolm message"))?;
        let ciphertext = ciphertext.ok_or(Error::Malformed("megolm message"))?;
        if ciphertext.is_empty() {
            return Err(Error::Malformed("megolm message"));
        }
        Ok(Self {
            index,
            ciphertext: ciphertext.to_vec(),
        })
    }

    /// Encodes the message, appends the MAC under `cipher`, then appends the signature.
    pub(crate) fn encode_mac_sign(
        &self,
        cipher: &AesSha2,
        signing: &Ed25519KeyPair,
    ) -> Result<Vec<u8>> {
        let mut out = vec![GROUP_VERSION];
        put_varint(&mut out, INDEX_TAG);
        put_varint(&mut out, u64::from(self.index));
        put_varint(&mut out, CIPHERTEXT_TAG);
        put_bytes(&mut out, &self.ciphertext);
        let mac = cipher.mac(&out)?;
        out.extend_from_slice(&mac);
        let signature = signing.sign(&out);
        out.extend_from_slice(&signature);
        Ok(out)
    }

    /// Checks the signature at the end of `input`.
    pub(crate) fn verify_signature(key: &Ed25519PublicKey, input: &[u8]) -> bool {
        let Some(split) = input.len().checked_sub(SIGNATURE_LENGTH) else {
            return false;
        };
        key.verify(&input[..split], &input[split..])
    }

    /// Checks the MAC that sits just before the signature in `input`.
    pub(crate) fn verify_mac(cipher: &AesSha2, input: &[u8]) -> bool {
        let Some(start) = input.len().checked_sub(MAC_LENGTH + SIGNATURE_LENGTH) else {
            return false;
        };
        let end = start + MAC_LENGTH;
        cipher.verify_mac(&input[..start], &input[start..end])
    }
}

/// Encodes a session-sharing message for the ratchet at `counter` with state `data`, signed by
/// the session key.
pub(crate) fn encode_sharing(
    counter: u32,
    data: &[u8; STATE_LENGTH],
    signing: &Ed25519KeyPair,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(SHARING_LENGTH);
    out.push(SHARING_VERSION);
    out.extend_from_slice(&counter.to_be_bytes());
    out.extend_from_slice(data);
    out.extend_from_slice(signing.public_key().as_bytes());
    let signature = signing.sign(&out);
    out.extend_from_slice(&signature);
    out
}

/// Decodes and verifies a session-sharing message. The signature is checked with the public key
/// the message carries, as goolm does.
pub(crate) fn decode_sharing(input: &[u8]) -> Result<(u32, [u8; STATE_LENGTH], Ed25519PublicKey)> {
    if input.len() != SHARING_LENGTH {
        return Err(Error::Malformed("session sharing message"));
    }
    let key = Ed25519PublicKey::from_slice(&input[133..165])?;
    if !key.verify(&input[..165], &input[165..]) {
        return Err(Error::BadSignature);
    }
    if input[0] != SHARING_VERSION {
        return Err(Error::UnsupportedVersion(input[0]));
    }
    let counter = u32::from_be_bytes(
        input[1..5]
            .try_into()
            .map_err(|_| Error::Malformed("counter"))?,
    );
    let mut data = [0u8; STATE_LENGTH];
    data.copy_from_slice(&input[5..133]);
    Ok((counter, data, key))
}

/// Encodes a session export for the ratchet at `counter`. The export is unsigned.
pub(crate) fn encode_export(
    counter: u32,
    data: &[u8; STATE_LENGTH],
    key: &Ed25519PublicKey,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(EXPORT_LENGTH);
    out.push(EXPORT_VERSION);
    out.extend_from_slice(&counter.to_be_bytes());
    out.extend_from_slice(data);
    out.extend_from_slice(key.as_bytes());
    out
}

/// Decodes a session export. The public key must be a valid Ed25519 key.
pub(crate) fn decode_export(input: &[u8]) -> Result<(u32, [u8; STATE_LENGTH], Ed25519PublicKey)> {
    if input.len() != EXPORT_LENGTH {
        return Err(Error::Malformed("session export"));
    }
    if input[0] != EXPORT_VERSION {
        return Err(Error::UnsupportedVersion(input[0]));
    }
    let counter = u32::from_be_bytes(
        input[1..5]
            .try_into()
            .map_err(|_| Error::Malformed("counter"))?,
    );
    let mut data = [0u8; STATE_LENGTH];
    data.copy_from_slice(&input[5..133]);
    let key = Ed25519PublicKey::from_slice(&input[133..165])?;
    if !key.is_valid() {
        return Err(Error::InvalidKey("ed25519 public key in export"));
    }
    Ok((counter, data, key))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// goolm TestGroupMessageEncode: index 200, ciphertext "ciphertext", a zero-secret cipher
    /// and an Ed25519 key from an all-zero seed. The expected bytes are the full message: the
    /// 8-byte MAC and the 64-byte signature.
    #[test]
    fn encode_matches_goolm_vector() {
        let cipher = AesSha2::new(&[], &[]).unwrap();
        let signing = Ed25519KeyPair::from_seed(&[0u8; 32]);
        let message = GroupMessage {
            index: 200,
            ciphertext: b"ciphertext".to_vec(),
        };
        let encoded = message.encode_mac_sign(&cipher, &signing).unwrap();
        let expected = "0308c801120a636970686572746578746f953551dcdbcb030b22a2a7a1b74f1aa3e95c055d56dc5b877305422a599a9a267a8dba65b21765516f37f38fa170d0c40605dc17715e6384beec7ba0c408b89bc50816ade5430c";
        assert_eq!(hex::encode(&encoded), expected);
        assert_eq!(GroupMessage::decode(&encoded).unwrap(), message);
        assert!(GroupMessage::verify_mac(&cipher, &encoded));
        assert!(GroupMessage::verify_signature(
            &signing.public_key(),
            &encoded
        ));
    }

    /// goolm TestGroupMessageDecode: the same layout with a dummy 64-byte signature suffix.
    #[test]
    fn decode_matches_goolm_fields() {
        let mut raw = vec![0x03, 0x08, 0xc8, 0x01, 0x12, 0x0a];
        raw.extend_from_slice(b"ciphertext");
        raw.extend_from_slice(b"hmacsha2");
        raw.extend_from_slice(&[0x55; 64]);
        let decoded = GroupMessage::decode(&raw).unwrap();
        assert_eq!(decoded.index, 200);
        assert_eq!(decoded.ciphertext, b"ciphertext");
    }

    #[test]
    fn sharing_round_trip_and_tamper_detection() {
        let signing = Ed25519KeyPair::from_seed(&[7u8; 32]);
        let data = [0x3c; STATE_LENGTH];
        let encoded = encode_sharing(42, &data, &signing);
        assert_eq!(encoded.len(), 229);
        let (counter, decoded, key) = decode_sharing(&encoded).unwrap();
        assert_eq!((counter, decoded, key), (42, data, signing.public_key()));
        let mut tampered = encoded;
        tampered[10] ^= 1;
        assert_eq!(decode_sharing(&tampered), Err(Error::BadSignature));
        assert!(decode_sharing(&tampered[..228]).is_err());
    }

    #[test]
    fn export_round_trip_and_version_check() {
        let signing = Ed25519KeyPair::from_seed(&[9u8; 32]);
        let data = [0x11; STATE_LENGTH];
        let encoded = encode_export(7, &data, &signing.public_key());
        assert_eq!(encoded.len(), 165);
        assert_eq!(
            decode_export(&encoded).unwrap(),
            (7, data, signing.public_key())
        );
        let mut wrong_version = encoded.clone();
        wrong_version[0] = 2;
        assert_eq!(
            decode_export(&wrong_version),
            Err(Error::UnsupportedVersion(2))
        );
        assert!(decode_export(&encoded[..164]).is_err());
    }

    #[test]
    fn export_rejects_small_order_key() {
        let mut encoded = encode_export(
            0,
            &[0u8; STATE_LENGTH],
            &Ed25519PublicKey::from_slice(&[0u8; 32]).unwrap(),
        );
        encoded[133] = 0x01;
        assert!(decode_export(&encoded).is_err());
    }

    /// Every truncation and single-bit flip of a valid group message fails, and nothing panics.
    #[test]
    fn every_truncation_and_bit_flip_is_rejected() {
        let cipher = AesSha2::new(b"secret", b"MEGOLM_KEYS").unwrap();
        let signing = Ed25519KeyPair::from_seed(&[3u8; 32]);
        let message = GroupMessage {
            index: 5,
            ciphertext: vec![0x77; 40],
        };
        let encoded = message.encode_mac_sign(&cipher, &signing).unwrap();
        let public = signing.public_key();
        let accepted = |bytes: &[u8]| {
            GroupMessage::decode(bytes).is_ok()
                && GroupMessage::verify_signature(&public, bytes)
                && GroupMessage::verify_mac(&cipher, bytes)
        };
        for len in 0..encoded.len() {
            assert!(!accepted(&encoded[..len]), "truncation {len}");
        }
        for index in 0..encoded.len() {
            for bit in 0..8 {
                let mut flipped = encoded.clone();
                flipped[index] ^= 1 << bit;
                assert!(!accepted(&flipped), "flip {index}:{bit}");
            }
        }
    }
}
