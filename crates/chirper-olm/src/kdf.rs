//! HKDF-SHA256, HMAC-SHA256, and the AES-256-CBC construction that Olm and Megolm build on.
//!
//! [`AesSha2`] is Matrix's `aes-sha2` construction: HKDF expands a message key into an AES key,
//! an HMAC key and an IV, and the MAC is HMAC truncated to 8 bytes. Key buffers are zeroized.

use aes::Aes256;
use cbc::cipher::block_padding::Pkcs7;
use cbc::cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyIvInit};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::error::{Error, Result};

/// AES block size, also the IV length.
const BLOCK_LENGTH: usize = 16;
/// Length of the truncated MAC that Olm and Megolm append to each message.
pub(crate) const MAC_LENGTH: usize = 8;

/// HKDF-SHA256 with an optional salt (`None` means a zero-filled salt) into `out`.
pub(crate) fn hkdf(ikm: &[u8], salt: Option<&[u8]>, info: &[u8], out: &mut [u8]) -> Result<()> {
    Hkdf::<Sha256>::new(salt, ikm)
        .expand(info, out)
        .map_err(|_| Error::InvalidInput("hkdf output length"))
}

/// HMAC-SHA256 over the concatenation of `parts`.
pub(crate) fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> Result<Zeroizing<[u8; 32]>> {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(key).map_err(|_| Error::InvalidInput("hmac key"))?;
    for part in parts {
        mac.update(part);
    }
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(&mac.finalize().into_bytes());
    Ok(out)
}

/// AES-256-CBC with PKCS#7 padding.
fn aes_cbc_encrypt(key: &[u8; 32], iv: &[u8; BLOCK_LENGTH], plaintext: &[u8]) -> Result<Vec<u8>> {
    let encryptor = cbc::Encryptor::<Aes256>::new_from_slices(key, iv)
        .map_err(|_| Error::InvalidInput("aes-cbc key or iv"))?;
    let len = plaintext.len();
    let mut buf = vec![0u8; (len / BLOCK_LENGTH + 1) * BLOCK_LENGTH];
    buf[..len].copy_from_slice(plaintext);
    let ciphertext = encryptor
        .encrypt_padded::<Pkcs7>(&mut buf, len)
        .map_err(|_| Error::InvalidInput("aes-cbc buffer"))?;
    Ok(ciphertext.to_vec())
}

/// AES-256-CBC decryption with PKCS#7 unpadding. Rejects lengths that are not whole blocks.
fn aes_cbc_decrypt(key: &[u8; 32], iv: &[u8; BLOCK_LENGTH], ciphertext: &[u8]) -> Result<Vec<u8>> {
    if ciphertext.is_empty() || !ciphertext.len().is_multiple_of(BLOCK_LENGTH) {
        return Err(Error::Malformed("aes-cbc ciphertext"));
    }
    let decryptor = cbc::Decryptor::<Aes256>::new_from_slices(key, iv)
        .map_err(|_| Error::InvalidInput("aes-cbc key or iv"))?;
    let mut buf = ciphertext.to_vec();
    let len = decryptor
        .decrypt_padded::<Pkcs7>(&mut buf)
        .map_err(|_| Error::Malformed("aes-cbc padding"))?
        .len();
    buf.truncate(len);
    Ok(buf)
}

/// Matrix's `aes-sha2` cipher for one message key: AES-256-CBC for the payload, HMAC-SHA256
/// truncated to 8 bytes for the MAC. The three derived secrets are zeroized on drop.
pub(crate) struct AesSha2 {
    aes_key: Zeroizing<[u8; 32]>,
    mac_key: Zeroizing<[u8; 32]>,
    iv: Zeroizing<[u8; BLOCK_LENGTH]>,
}

impl AesSha2 {
    /// Derives the cipher from `secret` with the given HKDF `info`.
    pub(crate) fn new(secret: &[u8], info: &[u8]) -> Result<Self> {
        let mut material = Zeroizing::new([0u8; 80]);
        hkdf(secret, None, info, &mut *material)?;
        let mut aes_key = Zeroizing::new([0u8; 32]);
        let mut mac_key = Zeroizing::new([0u8; 32]);
        let mut iv = Zeroizing::new([0u8; BLOCK_LENGTH]);
        aes_key.copy_from_slice(&material[..32]);
        mac_key.copy_from_slice(&material[32..64]);
        iv.copy_from_slice(&material[64..80]);
        Ok(Self {
            aes_key,
            mac_key,
            iv,
        })
    }

    /// Encrypts `plaintext`.
    pub(crate) fn encrypt(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        aes_cbc_encrypt(&self.aes_key, &self.iv, plaintext)
    }

    /// Decrypts `ciphertext`. The MAC must have been checked first.
    pub(crate) fn decrypt(&self, ciphertext: &[u8]) -> Result<Vec<u8>> {
        aes_cbc_decrypt(&self.aes_key, &self.iv, ciphertext)
    }

    /// The truncated MAC over `data`.
    pub(crate) fn mac(&self, data: &[u8]) -> Result<[u8; MAC_LENGTH]> {
        let full = hmac_sha256(&self.mac_key[..], &[data])?;
        let mut out = [0u8; MAC_LENGTH];
        out.copy_from_slice(&full[..MAC_LENGTH]);
        Ok(out)
    }

    /// The MAC over the empty string, truncated. Megolm key backups use this value: libolm and
    /// vodozemac compute it over nothing rather than over the ciphertext, and the Matrix spec
    /// (1.10 and later) describes that behaviour. It does not authenticate the ciphertext.
    pub(crate) fn empty_mac(&self) -> Result<[u8; MAC_LENGTH]> {
        self.mac(&[])
    }

    /// Checks `tag` against the truncated MAC of `data` in constant time. The tag must be exactly
    /// [`MAC_LENGTH`] bytes: a shorter prefix of the MAC is not accepted.
    pub(crate) fn verify_mac(&self, data: &[u8], tag: &[u8]) -> bool {
        if tag.len() != MAC_LENGTH {
            return false;
        }
        match Hmac::<Sha256>::new_from_slice(&self.mac_key[..]) {
            Ok(mut mac) => {
                mac.update(data);
                mac.verify_truncated_left(tag).is_ok()
            }
            Err(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 5869 test case 1.
    #[test]
    fn hkdf_rfc5869_case_1() {
        let ikm = [0x0bu8; 22];
        let salt = hex::decode("000102030405060708090a0b0c").unwrap();
        let info = hex::decode("f0f1f2f3f4f5f6f7f8f9").unwrap();
        let mut okm = [0u8; 42];
        hkdf(&ikm, Some(&salt), &info, &mut okm).unwrap();
        assert_eq!(
            hex::encode(okm),
            "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865"
        );
    }

    /// goolm's aescbc test case 1: a zero key, a zero IV and 16 zero bytes of plaintext.
    #[test]
    fn aes_cbc_matches_goolm_vector() {
        let key = [0u8; 32];
        let iv = [0u8; BLOCK_LENGTH];
        let ciphertext = aes_cbc_encrypt(&key, &iv, &[0u8; 16]).unwrap();
        assert_eq!(
            hex::encode(&ciphertext),
            "dc95c078a2408989ad48a21492842087f3c003ddc4a7b8a94baedffc3d214c38"
        );
        assert_eq!(aes_cbc_decrypt(&key, &iv, &ciphertext).unwrap(), [0u8; 16]);
    }

    #[test]
    fn aes_cbc_rejects_bad_lengths_and_padding() {
        let key = [1u8; 32];
        let iv = [2u8; BLOCK_LENGTH];
        assert!(aes_cbc_decrypt(&key, &iv, &[]).is_err());
        assert!(aes_cbc_decrypt(&key, &iv, &[0u8; 15]).is_err());
        assert!(aes_cbc_decrypt(&key, &iv, &[0u8; 16]).is_err());
    }

    #[test]
    fn aes_sha2_round_trip_and_mac_check() {
        let cipher = AesSha2::new(b"secret", b"INFO").unwrap();
        for len in [0usize, 1, 15, 16, 17, 100] {
            let plaintext = vec![0x5a; len];
            let ciphertext = cipher.encrypt(&plaintext).unwrap();
            assert_eq!(cipher.decrypt(&ciphertext).unwrap(), plaintext);
        }
        let tag = cipher.mac(b"data").unwrap();
        assert!(cipher.verify_mac(b"data", &tag));
        assert!(!cipher.verify_mac(b"datA", &tag));
        assert!(!cipher.verify_mac(b"data", &tag[..7]));
    }

    /// goolm's TestMessageEncode derives its MAC from an empty secret and empty info. The 8
    /// bytes below are the MAC of that encoding.
    #[test]
    fn aes_sha2_empty_secret_mac_matches_goolm() {
        let cipher = AesSha2::new(&[], &[]).unwrap();
        let encoded = [
            0x03, 0x0a, 0x0a, b'r', b'a', b't', b'c', b'h', b'e', b't', b'k', b'e', b'y', 0x10,
            0x01, 0x22, 0x0a, b'c', b'i', b'p', b'h', b'e', b'r', b't', b'e', b'x', b't',
        ];
        let tag = cipher.mac(&encoded).unwrap();
        assert_eq!(hex::encode(tag), "95959272047056cd");
    }
}
