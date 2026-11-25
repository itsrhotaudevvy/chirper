//! SAS verification (`m.sas.v1`): the short authentication string that two devices compare
//! to confirm they share a key, and the MACs that then authenticate the keys.
//!
//! Port of the algorithms in the Matrix specification (section 11.12.2.2) as mautrix-go's
//! `verificationhelper/sas.go` implements them. The key agreement is X25519, the SAS bytes come
//! from HKDF-SHA256 with the spec's info strings, and the MACs are `hkdf-hmac-sha256.v2`. The
//! `hkdf-hmac-sha256` (v1) MAC is not implemented: it depends on a base64 bug in libolm, and
//! current clients negotiate v2.
//!
//! Storage and the message exchange belong to the driver. This module holds only the key material
//! for one transaction and computes what the transaction needs.

mod emoji;

use base64::Engine;
use base64::engine::general_purpose::STANDARD_NO_PAD;
use sha2::{Digest, Sha256};

pub use emoji::{EMOJI, Emoji};

use crate::error::{Error, Result};
use crate::kdf::{hkdf, hmac_sha256};
use crate::keys::{Curve25519KeyPair, Curve25519PublicKey, SharedKey};

/// The user and device that a SAS message is attributed to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceRef {
    /// The Matrix user id.
    pub user_id: String,
    /// The device id.
    pub device_id: String,
}

/// The state of one SAS transaction on our side.
pub struct Sas {
    ephemeral: Curve25519KeyPair,
    their_public: Option<Curve25519PublicKey>,
    shared: Option<SharedKey>,
    transaction_id: String,
    ours: DeviceRef,
    theirs: DeviceRef,
    started_by_us: bool,
}

impl std::fmt::Debug for Sas {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Sas {{ transaction: {}, keys_exchanged: {}, secret: [redacted] }}",
            self.transaction_id,
            self.shared.is_some()
        )
    }
}

/// The commitment hash that the accepting device sends: SHA-256 over the unpadded base64 of its
/// ephemeral public key followed by the canonical JSON of the `m.key.verification.start` content.
pub fn commitment(ephemeral: &Curve25519PublicKey, start_canonical_json: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(STANDARD_NO_PAD.encode(ephemeral.as_bytes()).as_bytes());
    hasher.update(start_canonical_json.as_bytes());
    hasher.finalize().into()
}

/// The three decimal numbers of the SAS display, each in 1000..=9191.
fn decimals_from(sas: &[u8; 6]) -> [u16; 3] {
    let b = sas.map(u16::from);
    [
        ((b[0] << 5) | (b[1] >> 3)) + 1000,
        (((b[1] & 0x07) << 10) | (b[2] << 2) | (b[3] >> 6)) + 1000,
        (((b[3] & 0x3f) << 7) | (b[4] >> 1)) + 1000,
    ]
}

/// The seven emoji of the SAS display: six bits at a time from the 48-bit big-endian value.
fn emojis_from(sas: &[u8; 6]) -> [Emoji; 7] {
    let value = sas
        .iter()
        .fold(0u64, |acc, byte| (acc << 8) | u64::from(*byte));
    std::array::from_fn(|i| {
        let index = ((value >> (48 - (i + 1) * 6)) & 0x3f) as usize;
        EMOJI[index]
    })
}

/// Derives the six SAS bytes from the shared secret and the info string.
fn derive_sas_bytes(shared: &[u8; 32], info: &[u8]) -> Result<[u8; 6]> {
    let mut out = [0u8; 6];
    hkdf(shared, None, info, &mut out)?;
    Ok(out)
}

/// Constant-time equality for MACs.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

impl Sas {
    /// Starts a transaction with a fresh ephemeral key.
    pub fn new(
        transaction_id: impl Into<String>,
        ours: DeviceRef,
        theirs: DeviceRef,
        started_by_us: bool,
    ) -> Result<Self> {
        Ok(Self::with_ephemeral(
            transaction_id,
            ours,
            theirs,
            started_by_us,
            Curve25519KeyPair::generate()?,
        ))
    }

    /// Starts a transaction with the given ephemeral key pair. Used by tests with fixed keys.
    pub(crate) fn with_ephemeral(
        transaction_id: impl Into<String>,
        ours: DeviceRef,
        theirs: DeviceRef,
        started_by_us: bool,
        ephemeral: Curve25519KeyPair,
    ) -> Self {
        Self {
            ephemeral,
            their_public: None,
            shared: None,
            transaction_id: transaction_id.into(),
            ours,
            theirs,
            started_by_us,
        }
    }

    /// Our ephemeral public key, sent in `m.key.verification.key`.
    pub fn public_key(&self) -> Curve25519PublicKey {
        self.ephemeral.public_key()
    }

    /// Records the peer's ephemeral public key and computes the shared secret. Can be done once.
    pub fn set_their_public_key(&mut self, key: &[u8]) -> Result<()> {
        if self.shared.is_some() {
            return Err(Error::InvalidState("SAS key already set"));
        }
        let their = Curve25519PublicKey::from_slice(key)?;
        self.shared = Some(self.ephemeral.agree(&their)?);
        self.their_public = Some(their);
        Ok(())
    }

    fn shared(&self) -> Result<&SharedKey> {
        self.shared
            .as_ref()
            .ok_or(Error::InvalidState("SAS keys not yet exchanged"))
    }

    fn their_public(&self) -> Result<Curve25519PublicKey> {
        self.their_public
            .ok_or(Error::InvalidState("SAS keys not yet exchanged"))
    }

    /// The HKDF info for the SAS bytes, per section 11.12.2.2.4 of the spec. The order of the two
    /// parties depends on who sent the start event.
    fn sas_info(&self) -> Result<Vec<u8>> {
        let mine = format!(
            "{}|{}|{}",
            self.ours.user_id,
            self.ours.device_id,
            STANDARD_NO_PAD.encode(self.public_key().as_bytes())
        );
        let theirs = format!(
            "{}|{}|{}",
            self.theirs.user_id,
            self.theirs.device_id,
            STANDARD_NO_PAD.encode(self.their_public()?.as_bytes())
        );
        let (first, second) = if self.started_by_us {
            (mine, theirs)
        } else {
            (theirs, mine)
        };
        Ok(format!(
            "MATRIX_KEY_VERIFICATION_SAS|{first}|{second}|{}",
            self.transaction_id
        )
        .into_bytes())
    }

    /// The six SAS bytes. Both devices derive the same value once the keys are exchanged.
    pub fn sas_bytes(&self) -> Result<[u8; 6]> {
        derive_sas_bytes(self.shared()?.as_bytes(), &self.sas_info()?)
    }

    /// The three decimal numbers to show the user.
    pub fn decimals(&self) -> Result<[u16; 3]> {
        Ok(decimals_from(&self.sas_bytes()?))
    }

    /// The seven emoji to show the user.
    pub fn emojis(&self) -> Result<[Emoji; 7]> {
        Ok(emojis_from(&self.sas_bytes()?))
    }

    /// The MAC over `key` for `key_id`, from `sender` to `receiver`.
    fn mac_for(
        &self,
        sender: &DeviceRef,
        receiver: &DeviceRef,
        key_id: &str,
        key: &str,
    ) -> Result<[u8; 32]> {
        let mut info = Vec::new();
        info.extend_from_slice(b"MATRIX_KEY_VERIFICATION_MAC");
        info.extend_from_slice(sender.user_id.as_bytes());
        info.extend_from_slice(sender.device_id.as_bytes());
        info.extend_from_slice(receiver.user_id.as_bytes());
        info.extend_from_slice(receiver.device_id.as_bytes());
        info.extend_from_slice(self.transaction_id.as_bytes());
        info.extend_from_slice(key_id.as_bytes());
        let mut mac_key = [0u8; 32];
        hkdf(self.shared()?.as_bytes(), None, &info, &mut mac_key)?;
        let tag = hmac_sha256(&mac_key, &[key.as_bytes()])?;
        Ok(*tag)
    }

    /// Our MAC over one of our keys, for `m.key.verification.mac`.
    pub fn mac(&self, key_id: &str, key: &str) -> Result<[u8; 32]> {
        self.mac_for(&self.ours, &self.theirs, key_id, key)
    }

    /// Checks the peer's MAC over one of its keys.
    pub fn verify_mac(&self, key_id: &str, key: &str, tag: &[u8]) -> Result<bool> {
        let expected = self.mac_for(&self.theirs, &self.ours, key_id, key)?;
        Ok(ct_eq(&expected, tag))
    }

    /// Our MAC over the list of key ids we sent MACs for. The ids are sorted and joined with
    /// commas, as the spec requires.
    pub fn key_list_mac(&self, key_ids: &[&str]) -> Result<[u8; 32]> {
        let joined = sorted_join(key_ids);
        self.mac_for(&self.ours, &self.theirs, "KEY_IDS", &joined)
    }

    /// Checks the peer's MAC over its key-id list.
    pub fn verify_key_list_mac(&self, key_ids: &[&str], tag: &[u8]) -> Result<bool> {
        let joined = sorted_join(key_ids);
        let expected = self.mac_for(&self.theirs, &self.ours, "KEY_IDS", &joined)?;
        Ok(ct_eq(&expected, tag))
    }

    /// The commitment for our own `m.key.verification.accept`, over our ephemeral key.
    pub fn commitment(&self, start_canonical_json: &str) -> [u8; 32] {
        commitment(&self.public_key(), start_canonical_json)
    }
}

fn sorted_join(key_ids: &[&str]) -> String {
    let mut sorted = key_ids.to_vec();
    sorted.sort_unstable();
    sorted.join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(user: &str, device: &str) -> DeviceRef {
        DeviceRef {
            user_id: user.to_owned(),
            device_id: device.to_owned(),
        }
    }

    /// Fixed ephemeral keys, so the reference values below are deterministic.
    fn fixed_pair() -> (Sas, Sas) {
        let alice_key = Curve25519KeyPair::from_secret_bytes(
            hex::decode("5152535455565758595a5b5c5d5e5f606162636465666768696a6b6c6d6e6f70")
                .unwrap()
                .try_into()
                .unwrap(),
        );
        let bob_key = Curve25519KeyPair::from_secret_bytes(
            hex::decode("6162636465666768696a6b6c6d6e6f707172737475767778797a7b7c7d7e7f80")
                .unwrap()
                .try_into()
                .unwrap(),
        );
        let mut alice = Sas::with_ephemeral(
            "txn1",
            device("@alice:example.org", "ALICEDEV"),
            device("@bob:example.org", "BOBDEV"),
            true,
            alice_key,
        );
        let mut bob = Sas::with_ephemeral(
            "txn1",
            device("@bob:example.org", "BOBDEV"),
            device("@alice:example.org", "ALICEDEV"),
            false,
            bob_key,
        );
        let alice_public = alice.public_key().as_bytes().to_vec();
        let bob_public = bob.public_key().as_bytes().to_vec();
        alice.set_their_public_key(&bob_public).unwrap();
        bob.set_their_public_key(&alice_public).unwrap();
        (alice, bob)
    }

    /// Two transactions with random keys, one from each side.
    fn pair(started_by_a: bool) -> (Sas, Sas) {
        let mut alice = Sas::new(
            "txn1",
            device("@alice:example.org", "ALICEDEV"),
            device("@bob:example.org", "BOBDEV"),
            started_by_a,
        )
        .unwrap();
        let mut bob = Sas::new(
            "txn1",
            device("@bob:example.org", "BOBDEV"),
            device("@alice:example.org", "ALICEDEV"),
            !started_by_a,
        )
        .unwrap();
        let alice_key = alice.public_key().as_bytes().to_vec();
        let bob_key = bob.public_key().as_bytes().to_vec();
        alice.set_their_public_key(&bob_key).unwrap();
        bob.set_their_public_key(&alice_key).unwrap();
        (alice, bob)
    }

    /// The two sides agree on the short authentication string, the decimals and the emoji.
    #[test]
    fn both_sides_show_the_same_short_string() {
        for started_by_a in [true, false] {
            let (alice, bob) = pair(started_by_a);
            assert_eq!(alice.sas_bytes().unwrap(), bob.sas_bytes().unwrap());
            assert_eq!(alice.decimals().unwrap(), bob.decimals().unwrap());
            assert_eq!(alice.emojis().unwrap(), bob.emojis().unwrap());
        }
    }

    #[test]
    fn decimals_are_in_range() {
        for sas in [[0u8; 6], [0xff; 6], [0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc]] {
            for value in decimals_from(&sas) {
                assert!((1000..=9191).contains(&value), "{value}");
            }
        }
    }

    /// Reference values from a Go program over the standard library, following mautrix-go's
    /// `verificationSASHKDF`, `verificationMACHKDF` and the decimal and emoji code, with the
    /// fixed keys above. Both sides must agree with it, not just with each other.
    #[test]
    fn fixed_pair_matches_go_reference() {
        let (alice, bob) = fixed_pair();
        assert_eq!(hex::encode(alice.sas_bytes().unwrap()), "8ae32e87a9c2");
        assert_eq!(alice.sas_bytes().unwrap(), bob.sas_bytes().unwrap());
        assert_eq!(alice.decimals().unwrap(), [5444, 4258, 1980]);
        let names: Vec<&str> = alice.emojis().unwrap().iter().map(|e| e.name).collect();
        let expected: Vec<&str> = [34usize, 46, 12, 46, 33, 58, 39]
            .iter()
            .map(|&i| EMOJI[i].name)
            .collect();
        assert_eq!(names, expected);
        assert_eq!(
            hex::encode(alice.mac("ed25519:ALICEDEV", "AAAAkey").unwrap()),
            "8064c73de06b42ce56edd1aef25d3819a45c7368dd37e87a90f8f6517a9cbadb"
        );
        assert_eq!(
            hex::encode(
                alice
                    .key_list_mac(&["ed25519:BOBDEV", "ed25519:ALICEDEV"])
                    .unwrap()
            ),
            "11ab38f02ea60a057b9116afebdbd0a5dd8e8026f14291ac9e530817c82fc560"
        );
        assert_eq!(
            hex::encode(alice.commitment(r#"{"from_device":"ALICEDEV"}"#)),
            "c5f0f7937df4ead0ee1113710f744f7908829335ec6a27642b8a98ba89b828dd"
        );
    }

    /// The MAC that Bob computes for Alice's key must verify on Alice's side too, in both
    /// directions. The key lists are sorted before they are joined.
    #[test]
    fn macs_verify_in_both_directions() {
        let (alice, bob) = fixed_pair();
        let tag = alice.mac("ed25519:ALICEDEV", "AAAAkey").unwrap();
        assert!(bob.verify_mac("ed25519:ALICEDEV", "AAAAkey", &tag).unwrap());
        assert!(!bob.verify_mac("ed25519:ALICEDEV", "BBBBkey", &tag).unwrap());
        let list = bob
            .key_list_mac(&["ed25519:ALICEDEV", "ed25519:BOBDEV"])
            .unwrap();
        assert!(
            alice
                .verify_key_list_mac(&["ed25519:BOBDEV", "ed25519:ALICEDEV"], &list)
                .unwrap()
        );
        assert!(
            !alice
                .verify_mac("ed25519:ALICEDEV", "AAAAkey", &tag[..31])
                .unwrap()
        );
    }

    /// The commitment is SHA-256 over the base64 of the ephemeral key and the start JSON.
    #[test]
    fn commitment_is_sha256_of_key_and_start_json() {
        let key = Curve25519PublicKey::from_slice(&[0x42u8; 32]).unwrap();
        let json = r#"{"from_device":"ALICEDEV"}"#;
        let encoded = STANDARD_NO_PAD.encode([0x42u8; 32]);
        let expected: [u8; 32] = Sha256::digest(format!("{encoded}{json}").as_bytes()).into();
        assert_eq!(commitment(&key, json), expected);
    }

    #[test]
    fn keys_cannot_be_set_twice_or_used_early() {
        let mut sas = Sas::new("txn2", device("@a:x", "A"), device("@b:x", "B"), true).unwrap();
        assert!(sas.sas_bytes().is_err());
        assert!(sas.mac("k", "v").is_err());
        let peer = Curve25519KeyPair::generate().unwrap().public_key();
        sas.set_their_public_key(peer.as_bytes()).unwrap();
        assert!(sas.set_their_public_key(peer.as_bytes()).is_err());
        assert!(sas.set_their_public_key(&[0u8; 31]).is_err());
    }

    #[test]
    fn emoji_table_has_the_spec_size_and_names() {
        assert_eq!(EMOJI.len(), 64);
        assert_eq!(EMOJI[0].name, "Dog");
        assert_eq!(EMOJI[63].name, "Pin");
    }
}
