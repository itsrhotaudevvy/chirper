//! Megolm key backup (`m.megolm_backup.v1.curve25519-aes-sha2`) and recovery keys.
//!
//! A backup is encrypted to the backup public key. The sender makes an ephemeral X25519 key,
//! derives an AES-256-CBC key, IV and MAC key from the shared secret, and encrypts the session
//! data. The MAC is the empty-string compatibility MAC that libolm and vodozemac produce. It
//! therefore does not cover the ciphertext, a weakness the Matrix spec describes but does not
//! fix, so a backup's integrity depends on the server and on the session data being verified
//! when it is imported. The interoperable format cannot change, so this is documented rather than
//! worked around.
//!
//! A recovery key is the 32-byte private backup key in base58, with the prefix `0x8B 0x01`
//! and a parity byte, grouped in fours with spaces.

use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::kdf::AesSha2;
use crate::keys::{
    Curve25519KeyPair, Curve25519PublicKey, KEY_LENGTH, decode_base64, encode_base64,
};

/// The two-byte prefix of a recovery key.
const RECOVERY_PREFIX: [u8; 2] = [0x8b, 0x01];
/// Prefix, key and parity byte.
const RECOVERY_LENGTH: usize = 2 + KEY_LENGTH + 1;

/// The private half of a backup key. Its recovery-key form is what the user keeps.
#[derive(Clone)]
pub struct BackupKey(Curve25519KeyPair);

impl std::fmt::Debug for BackupKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "BackupKey {{ public: {:?}, secret: [redacted] }}",
            self.public_key()
        )
    }
}

impl BackupKey {
    /// Generates a fresh backup key.
    pub fn generate() -> Result<Self> {
        Ok(Self(Curve25519KeyPair::generate()?))
    }

    /// Rebuilds a backup key from its 32-byte secret.
    pub fn from_secret_bytes(secret: [u8; KEY_LENGTH]) -> Self {
        Self(Curve25519KeyPair::from_secret_bytes(secret))
    }

    /// The public key that backups are encrypted to.
    pub fn public_key(&self) -> Curve25519PublicKey {
        self.0.public_key()
    }

    /// The recovery key: base58 of `0x8B 0x01 || secret || parity`, grouped in fours.
    pub fn to_recovery_key(&self) -> String {
        let secret = self.0.secret_bytes();
        let mut bytes = Zeroizing::new([0u8; RECOVERY_LENGTH]);
        bytes[..2].copy_from_slice(&RECOVERY_PREFIX);
        bytes[2..34].copy_from_slice(secret);
        bytes[34] = parity(&bytes[..34]);
        let encoded = bs58::encode(&bytes[..]).into_string();
        group_in_fours(&encoded)
    }

    /// Parses a recovery key. Spaces are ignored. The prefix and parity must be correct.
    pub fn from_recovery_key(recovery_key: &str) -> Result<Self> {
        let compact: String = recovery_key.chars().filter(|c| *c != ' ').collect();
        let decoded = Zeroizing::new(
            bs58::decode(&compact)
                .into_vec()
                .map_err(|_| Error::Malformed("recovery key"))?,
        );
        if decoded.len() != RECOVERY_LENGTH
            || decoded[..2] != RECOVERY_PREFIX
            || decoded[34] != parity(&decoded[..34])
        {
            return Err(Error::Malformed("recovery key"));
        }
        let mut secret = [0u8; KEY_LENGTH];
        secret.copy_from_slice(&decoded[2..34]);
        Ok(Self::from_secret_bytes(secret))
    }
}

/// The XOR of the bytes, which is the parity byte of a recovery key.
fn parity(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0, |acc, byte| acc ^ byte)
}

/// Inserts a space after every four characters, as Element displays recovery keys.
fn group_in_fours(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 4);
    for (index, ch) in text.chars().enumerate() {
        if index > 0 && index % 4 == 0 {
            out.push(' ');
        }
        out.push(ch);
    }
    out
}

/// One encrypted backup session: the ephemeral public key, the ciphertext and the MAC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncryptedSessionData {
    ciphertext: Vec<u8>,
    mac: [u8; 8],
    ephemeral: Curve25519PublicKey,
}

impl EncryptedSessionData {
    /// Encrypts `plaintext` (the JSON of the session data, as the caller serializes it) to the
    /// backup public key.
    pub fn encrypt(backup_public_key: &Curve25519PublicKey, plaintext: &[u8]) -> Result<Self> {
        let ephemeral = Curve25519KeyPair::generate()?;
        let shared = ephemeral.agree(backup_public_key)?;
        let cipher = AesSha2::new(shared.as_bytes(), &[])?;
        Ok(Self {
            ciphertext: cipher.encrypt(plaintext)?,
            mac: cipher.empty_mac()?,
            ephemeral: ephemeral.public_key(),
        })
    }

    /// Decrypts with the backup key. The MAC is checked before any decryption.
    pub fn decrypt(&self, key: &BackupKey) -> Result<Vec<u8>> {
        let shared = key.0.agree(&self.ephemeral)?;
        let cipher = AesSha2::new(shared.as_bytes(), &[])?;
        if cipher.empty_mac()? != self.mac {
            return Err(Error::BadMac);
        }
        cipher.decrypt(&self.ciphertext)
    }

    /// The JSON object that the backup stores as `session_data`. Byte fields are unpadded base64.
    pub fn to_json(&self) -> Value {
        json!({
            "ciphertext": encode_base64(&self.ciphertext),
            "mac": encode_base64(&self.mac),
            "ephemeral": self.ephemeral.to_base64(),
        })
    }

    /// Parses the JSON that [`EncryptedSessionData::to_json`] writes.
    pub fn from_json(value: &Value) -> Result<Self> {
        let field = |name: &str| {
            value
                .get(name)
                .and_then(Value::as_str)
                .ok_or(Error::Malformed("backup session data"))
        };
        let ciphertext = decode_base64(field("ciphertext")?)?;
        let mac = decode_base64(field("mac")?)?;
        let mac: [u8; 8] = mac
            .try_into()
            .map_err(|_| Error::Malformed("backup session data mac"))?;
        let ephemeral = Curve25519PublicKey::from_base64(field("ephemeral")?)?;
        if ciphertext.is_empty() {
            return Err(Error::Malformed("backup session data"));
        }
        Ok(Self {
            ciphertext,
            mac,
            ephemeral,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The recovery key for secret bytes 0x00..0x1f, computed with an independent base58
    /// implementation (Bitcoin alphabet) over `8b 01 || secret || parity`.
    #[test]
    fn recovery_key_matches_reference_encoding() {
        let mut secret = [0u8; 32];
        for (index, byte) in secret.iter_mut().enumerate() {
            *byte = index as u8;
        }
        let key = BackupKey::from_secret_bytes(secret);
        assert_eq!(
            key.to_recovery_key(),
            include_str!("testdata/recovery_key.txt").trim()
        );
    }

    #[test]
    fn recovery_key_round_trips_and_ignores_spaces() {
        let key = BackupKey::generate().unwrap();
        let text = key.to_recovery_key();
        assert!(text.contains(' '));
        let restored = BackupKey::from_recovery_key(&text).unwrap();
        assert_eq!(restored.public_key(), key.public_key());
        let compact: String = text.chars().filter(|c| *c != ' ').collect();
        assert_eq!(
            BackupKey::from_recovery_key(&compact).unwrap().public_key(),
            key.public_key()
        );
    }

    #[test]
    fn recovery_key_rejects_bad_parity_prefix_and_length() {
        let key = BackupKey::generate().unwrap();
        let mut bytes = vec![0x8b, 0x01];
        bytes.extend_from_slice(&[7u8; 32]);
        bytes.push(parity(&bytes[..34]) ^ 1);
        let bad_parity = bs58::encode(&bytes).into_string();
        assert!(BackupKey::from_recovery_key(&bad_parity).is_err());
        let mut bytes = bytes.clone();
        bytes[0] = 0x8c;
        bytes[34] = parity(&bytes[..34]);
        assert!(BackupKey::from_recovery_key(&bs58::encode(&bytes).into_string()).is_err());
        assert!(BackupKey::from_recovery_key(&key.to_recovery_key()[..20]).is_err());
        assert!(BackupKey::from_recovery_key("not base58 0OIl").is_err());
    }

    /// Ciphertext produced by the Go standard library, using the same derivation as mautrix-go's
    /// backup code. The backup key, ephemeral key and plaintext are fixed.
    #[test]
    fn decrypts_reference_session_data() {
        let key = BackupKey::from_secret_bytes(
            hex::decode("0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20")
                .unwrap()
                .try_into()
                .unwrap(),
        );
        let data = EncryptedSessionData::from_json(&json!({
            "ciphertext": include_str!("testdata/backup_ciphertext.txt").trim(),
            "mac": include_str!("testdata/backup_mac.txt").trim(),
            "ephemeral": include_str!("testdata/backup_ephemeral.txt").trim(),
        }))
        .unwrap();
        assert_eq!(
            data.decrypt(&key).unwrap(),
            br#"{"algorithm":"m.megolm.v1.aes-sha2","session_key":"test"}"#
        );
    }

    #[test]
    fn round_trips_and_checks_the_mac_first() {
        let key = BackupKey::generate().unwrap();
        let plaintext = br#"{"session_key":"abc"}"#;
        let encrypted = EncryptedSessionData::encrypt(&key.public_key(), plaintext).unwrap();
        assert_eq!(encrypted.decrypt(&key).unwrap(), plaintext);
        let json_form = encrypted.to_json();
        assert_eq!(
            EncryptedSessionData::from_json(&json_form).unwrap(),
            encrypted
        );
        let other = BackupKey::generate().unwrap();
        assert!(encrypted.decrypt(&other).is_err());

        let mut wrong_mac = encrypted.clone();
        wrong_mac.mac[0] ^= 1;
        assert_eq!(wrong_mac.decrypt(&key), Err(Error::BadMac));
    }

    #[test]
    fn from_json_rejects_malformed_fields() {
        let good =
            EncryptedSessionData::encrypt(&BackupKey::generate().unwrap().public_key(), b"x")
                .unwrap()
                .to_json();
        let mut missing = good.clone();
        missing.as_object_mut().unwrap().remove("mac");
        assert!(EncryptedSessionData::from_json(&missing).is_err());
        let mut short_mac = good.clone();
        short_mac["mac"] = json!(encode_base64(&[1u8; 7]));
        assert!(EncryptedSessionData::from_json(&short_mac).is_err());
        let mut empty = good;
        empty["ciphertext"] = json!("");
        assert!(EncryptedSessionData::from_json(&empty).is_err());
    }
}
