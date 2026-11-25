//! Curve25519 and Ed25519 keys, and the unpadded base64 that Matrix uses for them.
//!
//! Secret material is held in [`Zeroizing`] buffers or in `ed25519-dalek`'s own zeroizing
//! signing key. `Debug` on every secret-holding type prints `[redacted]`.

use base64::Engine;
use base64::engine::general_purpose::STANDARD_NO_PAD;
use curve25519_dalek::edwards::CompressedEdwardsY;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use rand::RngCore;
use rand::rngs::OsRng;
use x25519_dalek::{PublicKey as DalekPublic, SharedSecret, StaticSecret};
use zeroize::Zeroizing;

use crate::error::{Error, Result};

/// Length of a Curve25519 or Ed25519 public key.
pub const KEY_LENGTH: usize = 32;
/// Length of an Ed25519 signature.
pub const SIGNATURE_LENGTH: usize = 64;

/// Fills `buf` from the operating-system random source.
pub(crate) fn random_bytes(buf: &mut [u8]) -> Result<()> {
    OsRng.try_fill_bytes(buf).map_err(|_| Error::Random)
}

/// Encodes bytes as unpadded standard base64, the form Matrix uses for keys and signatures.
pub fn encode_base64(bytes: &[u8]) -> String {
    STANDARD_NO_PAD.encode(bytes)
}

/// Decodes unpadded standard base64.
pub fn decode_base64(text: &str) -> Result<Vec<u8>> {
    STANDARD_NO_PAD
        .decode(text)
        .map_err(|_| Error::Malformed("base64"))
}

/// A 32-byte Curve25519 public key.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Curve25519PublicKey([u8; KEY_LENGTH]);

impl Curve25519PublicKey {
    /// Parses a public key from exactly 32 bytes.
    pub fn from_slice(bytes: &[u8]) -> Result<Self> {
        <[u8; KEY_LENGTH]>::try_from(bytes)
            .map(Self)
            .map_err(|_| Error::Malformed("curve25519 public key"))
    }

    /// Parses a public key from its unpadded base64 form.
    pub fn from_base64(text: &str) -> Result<Self> {
        Self::from_slice(&decode_base64(text)?)
    }

    /// The raw 32 bytes.
    pub fn as_bytes(&self) -> &[u8; KEY_LENGTH] {
        &self.0
    }

    /// The unpadded base64 form.
    pub fn to_base64(&self) -> String {
        encode_base64(&self.0)
    }
}

impl std::fmt::Debug for Curve25519PublicKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Curve25519PublicKey({})", self.to_base64())
    }
}

/// A Curve25519 key pair. The secret is kept as bytes in a zeroizing buffer.
#[derive(Clone)]
pub struct Curve25519KeyPair {
    secret: Zeroizing<[u8; KEY_LENGTH]>,
    public: Curve25519PublicKey,
}

impl Curve25519KeyPair {
    /// Generates a fresh key pair from the operating-system random source.
    pub fn generate() -> Result<Self> {
        let mut secret = Zeroizing::new([0u8; KEY_LENGTH]);
        random_bytes(&mut *secret)?;
        Ok(Self::from_secret(secret))
    }

    /// Rebuilds a key pair from its 32-byte secret.
    pub fn from_secret_bytes(secret: [u8; KEY_LENGTH]) -> Self {
        Self::from_secret(Zeroizing::new(secret))
    }

    fn from_secret(secret: Zeroizing<[u8; KEY_LENGTH]>) -> Self {
        let public =
            Curve25519PublicKey(DalekPublic::from(&StaticSecret::from(*secret)).to_bytes());
        Self { secret, public }
    }

    /// The public half.
    pub fn public_key(&self) -> Curve25519PublicKey {
        self.public
    }

    /// The secret bytes, for pickling only.
    pub(crate) fn secret_bytes(&self) -> &[u8; KEY_LENGTH] {
        &self.secret
    }

    /// X25519 agreement with `their_key`. Rejects the all-zero output of a small-order key.
    pub fn agree(&self, their_key: &Curve25519PublicKey) -> Result<SharedKey> {
        let shared: SharedSecret =
            StaticSecret::from(*self.secret).diffie_hellman(&DalekPublic::from(their_key.0));
        if !shared.was_contributory() {
            return Err(Error::InvalidKey("all-zero agreement"));
        }
        Ok(SharedKey(Zeroizing::new(*shared.as_bytes())))
    }
}

impl std::fmt::Debug for Curve25519KeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Curve25519KeyPair {{ public: {}, secret: [redacted] }}",
            self.public.to_base64()
        )
    }
}

/// The output of an X25519 agreement. Zeroized on drop.
pub struct SharedKey(Zeroizing<[u8; KEY_LENGTH]>);

impl SharedKey {
    /// The 32 shared bytes.
    pub fn as_bytes(&self) -> &[u8; KEY_LENGTH] {
        &self.0
    }
}

/// A 32-byte Ed25519 public key.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Ed25519PublicKey([u8; KEY_LENGTH]);

impl Ed25519PublicKey {
    /// Parses a public key from exactly 32 bytes. Validity is checked when a signature is verified.
    pub fn from_slice(bytes: &[u8]) -> Result<Self> {
        <[u8; KEY_LENGTH]>::try_from(bytes)
            .map(Self)
            .map_err(|_| Error::Malformed("ed25519 public key"))
    }

    /// Parses a public key from its unpadded base64 form.
    pub fn from_base64(text: &str) -> Result<Self> {
        Self::from_slice(&decode_base64(text)?)
    }

    /// The raw 32 bytes.
    pub fn as_bytes(&self) -> &[u8; KEY_LENGTH] {
        &self.0
    }

    /// The unpadded base64 form.
    pub fn to_base64(&self) -> String {
        encode_base64(&self.0)
    }

    /// Whether this is a usable public key: a canonical point of prime order (not small order).
    pub fn is_valid(&self) -> bool {
        let canonical = CompressedEdwardsY(self.0)
            .decompress()
            .is_some_and(|point| point.compress().to_bytes() == self.0);
        canonical && VerifyingKey::from_bytes(&self.0).is_ok_and(|key| !key.is_weak())
    }

    /// Verifies a signature over `message`.
    ///
    /// Rejects non-canonical point encodings and small-order keys, and rejects malleable
    /// signatures, as the strict Ed25519 check does.
    pub fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
        let Ok(signature) = Signature::from_slice(signature) else {
            return false;
        };
        if !self.is_valid() {
            return false;
        }
        match VerifyingKey::from_bytes(&self.0) {
            Ok(key) => key.verify_strict(message, &signature).is_ok(),
            Err(_) => false,
        }
    }
}

impl std::fmt::Debug for Ed25519PublicKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Ed25519PublicKey({})", self.to_base64())
    }
}

/// An Ed25519 signing key pair. The seed never leaves the `ed25519-dalek` signing key, which
/// zeroizes itself on drop.
#[derive(Clone)]
pub struct Ed25519KeyPair {
    signing: SigningKey,
    public: Ed25519PublicKey,
}

impl Ed25519KeyPair {
    /// Generates a fresh key pair from the operating-system random source.
    pub fn generate() -> Result<Self> {
        let mut seed = Zeroizing::new([0u8; KEY_LENGTH]);
        random_bytes(&mut *seed)?;
        Ok(Self::from_seed(&seed))
    }

    /// Rebuilds a key pair from its 32-byte seed.
    pub fn from_seed(seed: &[u8; KEY_LENGTH]) -> Self {
        let signing = SigningKey::from_bytes(seed);
        let public = Ed25519PublicKey(signing.verifying_key().to_bytes());
        Self { signing, public }
    }

    /// The public half.
    pub fn public_key(&self) -> Ed25519PublicKey {
        self.public
    }

    /// The 32-byte seed, for pickling only.
    pub(crate) fn seed(&self) -> Zeroizing<[u8; KEY_LENGTH]> {
        Zeroizing::new(self.signing.to_bytes())
    }

    /// Signs `message`.
    pub fn sign(&self, message: &[u8]) -> [u8; SIGNATURE_LENGTH] {
        self.signing.sign(message).to_bytes()
    }
}

impl std::fmt::Debug for Ed25519KeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Ed25519KeyPair {{ public: {}, secret: [redacted] }}",
            self.public.to_base64()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Alice and Bob from goolm's curve25519 test; the agreement is the expected output.
    #[test]
    fn curve25519_agreement_matches_goolm_vector() {
        let alice = Curve25519KeyPair::from_secret_bytes(
            hex::decode("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a")
                .unwrap()
                .try_into()
                .unwrap(),
        );
        let bob = Curve25519KeyPair::from_secret_bytes(
            hex::decode("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb")
                .unwrap()
                .try_into()
                .unwrap(),
        );
        assert_eq!(
            hex::encode(alice.public_key().as_bytes()),
            "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a"
        );
        assert_eq!(
            hex::encode(bob.public_key().as_bytes()),
            "de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f"
        );
        let from_alice = alice.agree(&bob.public_key()).unwrap();
        let from_bob = bob.agree(&alice.public_key()).unwrap();
        assert_eq!(from_alice.as_bytes(), from_bob.as_bytes());
        assert_eq!(
            hex::encode(from_alice.as_bytes()),
            "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742"
        );
    }

    #[test]
    fn curve25519_rejects_all_zero_agreement() {
        let pair = Curve25519KeyPair::generate().unwrap();
        let zero = Curve25519PublicKey::from_slice(&[0u8; 32]).unwrap();
        assert!(matches!(pair.agree(&zero), Err(Error::InvalidKey(_))));
    }

    /// Seed and message from goolm's pk signing test. The expected signature was produced by
    /// Go's `crypto/ed25519` over the same inputs.
    #[test]
    fn ed25519_signature_matches_reference() {
        let seed: [u8; 32] =
            hex::decode("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a")
                .unwrap()
                .try_into()
                .unwrap();
        let message = b"We hold these truths to be self-evident, that all men are created equal, that they are endowed by their Creator with certain unalienable Rights, that among these are Life, Liberty and the pursuit of Happiness.";
        let pair = Ed25519KeyPair::from_seed(&seed);
        let signature = pair.sign(message);
        assert_eq!(
            hex::encode(signature),
            "700ea772a0461ccd195ef0c19828118f64bb24b85e5d00f09e7304a64cfa97d24511ae094960e8babb8999de1a928bbf586e98cae11932d6ddf3b79c0bd8400b"
        );
        assert!(pair.public_key().verify(message, &signature));
        assert!(!pair.public_key().verify(b"other", &signature));
    }

    #[test]
    fn strict_verify_rejects_small_order_key() {
        let mut key = [0u8; 32];
        key[0] = 0x01;
        let mut signature = [0u8; 64];
        signature[0] = 0x01;
        let public = Ed25519PublicKey::from_slice(&key).unwrap();
        assert!(!public.verify(b"test message for small-order key check", &signature));
    }

    #[test]
    fn strict_verify_rejects_non_canonical_key() {
        // y = p + 1 is not reduced modulo p, so the encoding is not canonical.
        let mut key = [0xffu8; 32];
        key[0] = 0xee;
        key[31] = 0x7f;
        let public = Ed25519PublicKey::from_slice(&key).unwrap();
        assert!(!public.verify(b"message", &[0u8; 64]));
    }

    #[test]
    fn debug_redacts_secrets() {
        let pair = Ed25519KeyPair::generate().unwrap();
        let text = format!("{pair:?}");
        assert!(text.contains("[redacted]"));
        assert!(!text.contains(&encode_base64(&pair.seed()[..])));
        let curve = Curve25519KeyPair::generate().unwrap();
        assert!(format!("{curve:?}").contains("[redacted]"));
    }

    #[test]
    fn public_key_base64_round_trips_and_rejects_bad_length() {
        let key = Curve25519KeyPair::generate().unwrap().public_key();
        assert_eq!(
            Curve25519PublicKey::from_base64(&key.to_base64()).unwrap(),
            key
        );
        assert!(Curve25519PublicKey::from_base64(&encode_base64(&[1u8; 31])).is_err());
        assert!(Curve25519PublicKey::from_base64("not base64!").is_err());
    }
}
