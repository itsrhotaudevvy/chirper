//! The account: the Ed25519 signing key and Curve25519 identity key, plus the one-time and
//! fallback keys that let other devices start Olm sessions with us.
//!
//! Port of goolm `account/account.go`. One-time keys are kept newest first and capped at
//! [`MAX_ONE_TIME_KEYS`] in total, as goolm and libolm do. A key is removed from the account when
//! a pre-key message consumes it. Fallback keys are never removed by use.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use crate::canonical_json::canonical_json;
use crate::error::{Error, Result};
use crate::keys::{
    Curve25519KeyPair, Curve25519PublicKey, Ed25519KeyPair, Ed25519PublicKey, KEY_LENGTH,
    decode_base64, encode_base64,
};
use crate::olm::{PreKeyMessage, Session};
use crate::pickle::{Parser, Writer};

/// The most one-time keys an account keeps, published or not.
pub const MAX_ONE_TIME_KEYS: usize = 100;

/// The unpadded base64 identifier of a key id: four big-endian bytes, so id 1 is `AAAAAQ`.
pub fn key_id_string(id: u32) -> String {
    encode_base64(&id.to_be_bytes())
}

/// A one-time or fallback key: a Curve25519 key pair with an id and a published flag.
#[derive(Clone)]
pub struct OneTimeKey {
    id: u32,
    published: bool,
    key: Curve25519KeyPair,
}

impl OneTimeKey {
    /// The numeric id, unique within the account.
    pub fn id(&self) -> u32 {
        self.id
    }

    /// The id in the unpadded base64 form used as the `signed_curve25519:<id>` key name.
    pub fn key_id(&self) -> String {
        key_id_string(self.id)
    }

    /// The public half.
    pub fn public_key(&self) -> Curve25519PublicKey {
        self.key.public_key()
    }

    /// Whether the key has been uploaded to the homeserver.
    pub fn is_published(&self) -> bool {
        self.published
    }

    pub(crate) fn key_pair(&self) -> &Curve25519KeyPair {
        &self.key
    }

    pub(crate) fn new(id: u32, published: bool, key: Curve25519KeyPair) -> Self {
        Self { id, published, key }
    }
}

impl std::fmt::Debug for OneTimeKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "OneTimeKey {{ id: {}, published: {}, key: [redacted] }}",
            self.id, self.published
        )
    }
}

/// The public identity keys of an account, as unpadded base64.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityKeys {
    /// The Ed25519 signing key.
    pub ed25519: String,
    /// The Curve25519 identity key.
    pub curve25519: String,
}

/// An Olm account. Holds secrets, so it is not `Debug`-printable and is zeroized on drop by its
/// key types.
pub struct Account {
    ed25519: Ed25519KeyPair,
    curve25519: Curve25519KeyPair,
    one_time_keys: Vec<OneTimeKey>,
    current_fallback: Option<OneTimeKey>,
    previous_fallback: Option<OneTimeKey>,
    next_key_id: u32,
}

/// The serialized size of one one-time key: id, published flag and secret.
const ONE_TIME_KEY_BYTES: usize = 4 + 1 + KEY_LENGTH;

fn write_one_time_key(writer: &mut Writer, key: &OneTimeKey) {
    writer.u32(key.id);
    writer.flag(key.published);
    writer.raw(key.key.secret_bytes());
}

fn read_one_time_key(parser: &mut Parser<'_>) -> Result<OneTimeKey> {
    let id = parser.u32()?;
    let published = parser.flag()?;
    let secret: [u8; KEY_LENGTH] = parser.array()?;
    Ok(OneTimeKey::new(
        id,
        published,
        Curve25519KeyPair::from_secret_bytes(secret),
    ))
}

impl Account {
    /// Writes the account state: both identity secrets, the key counter and the key lists.
    pub(crate) fn write_state(&self, writer: &mut Writer) {
        let (ed25519, curve25519, one_time_keys, current, previous, next_key_id) = self.parts();
        let seed = ed25519.seed();
        writer.raw(&seed[..]);
        writer.raw(curve25519.secret_bytes());
        writer.u32(next_key_id);
        writer.count(one_time_keys.len());
        for key in one_time_keys {
            write_one_time_key(writer, key);
        }
        writer.optional(current, write_one_time_key);
        writer.optional(previous, write_one_time_key);
    }

    /// Reads the state written by [`Account::write_state`]. Counts are checked before allocating.
    pub(crate) fn read_state(parser: &mut Parser<'_>) -> Result<Self> {
        let seed: [u8; KEY_LENGTH] = parser.array()?;
        let secret: [u8; KEY_LENGTH] = parser.array()?;
        let next_key_id = parser.u32()?;
        let count = parser.count(MAX_ONE_TIME_KEYS, ONE_TIME_KEY_BYTES)?;
        let mut one_time_keys = Vec::with_capacity(count);
        for _ in 0..count {
            one_time_keys.push(read_one_time_key(parser)?);
        }
        let current = parser.optional(read_one_time_key)?;
        let previous = parser.optional(read_one_time_key)?;
        Ok(Self::from_parts(
            Ed25519KeyPair::from_seed(&seed),
            Curve25519KeyPair::from_secret_bytes(secret),
            one_time_keys,
            current,
            previous,
            next_key_id,
        ))
    }
}

impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Account {{ identity: {:?}, keys: {} [redacted] }}",
            self.identity_keys(),
            self.one_time_keys.len()
        )
    }
}

impl Account {
    /// Creates an account with fresh identity keys and no one-time keys.
    pub fn new() -> Result<Self> {
        Ok(Self {
            ed25519: Ed25519KeyPair::generate()?,
            curve25519: Curve25519KeyPair::generate()?,
            one_time_keys: Vec::new(),
            current_fallback: None,
            previous_fallback: None,
            next_key_id: 0,
        })
    }

    pub(crate) fn from_parts(
        ed25519: Ed25519KeyPair,
        curve25519: Curve25519KeyPair,
        one_time_keys: Vec<OneTimeKey>,
        current_fallback: Option<OneTimeKey>,
        previous_fallback: Option<OneTimeKey>,
        next_key_id: u32,
    ) -> Self {
        Self {
            ed25519,
            curve25519,
            one_time_keys,
            current_fallback,
            previous_fallback,
            next_key_id,
        }
    }

    pub(crate) fn parts(
        &self,
    ) -> (
        &Ed25519KeyPair,
        &Curve25519KeyPair,
        &[OneTimeKey],
        Option<&OneTimeKey>,
        Option<&OneTimeKey>,
        u32,
    ) {
        (
            &self.ed25519,
            &self.curve25519,
            &self.one_time_keys,
            self.current_fallback.as_ref(),
            self.previous_fallback.as_ref(),
            self.next_key_id,
        )
    }

    /// The public identity keys.
    pub fn identity_keys(&self) -> IdentityKeys {
        IdentityKeys {
            ed25519: self.ed25519.public_key().to_base64(),
            curve25519: self.curve25519.public_key().to_base64(),
        }
    }

    /// The identity keys as the JSON object `/keys/upload` takes under `device_keys`.
    pub fn identity_keys_json(&self) -> Value {
        let keys = self.identity_keys();
        json!({"ed25519": keys.ed25519, "curve25519": keys.curve25519})
    }

    /// Signs `message` with the Ed25519 identity key and returns the unpadded base64 signature.
    pub fn sign(&self, message: &[u8]) -> Result<String> {
        if message.is_empty() {
            return Err(Error::InvalidInput("empty message"));
        }
        Ok(encode_base64(&self.ed25519.sign(message)))
    }

    /// Signs a JSON object: the top-level `unsigned` and `signatures` members are removed, the
    /// rest is canonicalized, and the result is signed. Returns unpadded base64.
    pub fn sign_json(&self, value: &Value) -> Result<String> {
        let mut object = value
            .as_object()
            .cloned()
            .ok_or(Error::InvalidInput("signed value must be a JSON object"))?;
        object.remove("unsigned");
        object.remove("signatures");
        let canonical = canonical_json(&Value::Object(object))?;
        self.sign(canonical.as_bytes())
    }

    /// Generates `count` one-time keys. New keys go to the front of the list. The list is then
    /// truncated to [`MAX_ONE_TIME_KEYS`], which drops the oldest keys.
    pub fn generate_one_time_keys(&mut self, count: usize) -> Result<()> {
        for _ in 0..count {
            let key = self.next_key()?;
            self.one_time_keys
                .insert(0, OneTimeKey::new(key.0, false, key.1));
        }
        self.one_time_keys.truncate(MAX_ONE_TIME_KEYS);
        Ok(())
    }

    /// Generates the next fallback key. The current fallback becomes the previous one, which is
    /// still accepted for inbound sessions until [`Account::forget_old_fallback_key`].
    pub fn generate_fallback_key(&mut self) -> Result<()> {
        let (id, key) = self.next_key()?;
        self.previous_fallback = self.current_fallback.take();
        self.current_fallback = Some(OneTimeKey::new(id, false, key));
        Ok(())
    }

    fn next_key(&mut self) -> Result<(u32, Curve25519KeyPair)> {
        let id = self
            .next_key_id
            .checked_add(1)
            .ok_or(Error::InvalidState("one-time key ids exhausted"))?;
        self.next_key_id = id;
        Ok((id, Curve25519KeyPair::generate()?))
    }

    /// Marks every one-time and the current fallback key as uploaded.
    pub fn mark_keys_as_published(&mut self) {
        for key in &mut self.one_time_keys {
            key.published = true;
        }
        if let Some(fallback) = self.current_fallback.as_mut() {
            fallback.published = true;
        }
    }

    /// The unpublished one-time keys, keyed by key id, valued by the unpadded base64 public key.
    pub fn one_time_keys_unpublished(&self) -> BTreeMap<String, String> {
        self.one_time_keys
            .iter()
            .filter(|key| !key.published)
            .map(|key| (key.key_id(), key.public_key().to_base64()))
            .collect()
    }

    /// The unpublished fallback key in the same form as [`Account::one_time_keys_unpublished`].
    pub fn fallback_keys_unpublished(&self) -> BTreeMap<String, String> {
        match &self.current_fallback {
            Some(key) if !key.published => {
                BTreeMap::from([(key.key_id(), key.public_key().to_base64())])
            }
            _ => BTreeMap::new(),
        }
    }

    /// The unpublished one-time keys in the `/keys/upload` form: `signed_curve25519:<id>` mapped
    /// to `{"key", "signatures"}`, each signed by this device.
    pub fn signed_one_time_keys(
        &self,
        user_id: &str,
        device_id: &str,
    ) -> Result<Map<String, Value>> {
        let mut out = Map::new();
        for key in self.one_time_keys.iter().filter(|key| !key.published) {
            out.insert(
                format!("signed_curve25519:{}", key.key_id()),
                self.signed_key(key, user_id, device_id)?,
            );
        }
        Ok(out)
    }

    /// The unpublished fallback key in the `/keys/upload` form, for `fallback_keys`.
    pub fn signed_fallback_keys(
        &self,
        user_id: &str,
        device_id: &str,
    ) -> Result<Map<String, Value>> {
        let mut out = Map::new();
        if let Some(key) = self.current_fallback.as_ref().filter(|key| !key.published) {
            out.insert(
                format!("signed_curve25519:{}", key.key_id()),
                self.signed_key(key, user_id, device_id)?,
            );
        }
        Ok(out)
    }

    fn signed_key(&self, key: &OneTimeKey, user_id: &str, device_id: &str) -> Result<Value> {
        let body = json!({"key": key.public_key().to_base64()});
        let signature = self.sign_json(&body)?;
        Ok(json!({
            "key": key.public_key().to_base64(),
            "signatures": {user_id: {format!("ed25519:{device_id}"): signature}},
        }))
    }

    /// Drops the previous fallback key. The current fallback is kept.
    pub fn forget_old_fallback_key(&mut self) {
        self.previous_fallback = None;
    }

    /// Starts an outbound session to a device with `their_identity_key` and one of its one-time
    /// or fallback keys. Both keys are unpadded base64.
    pub fn outbound_session(
        &self,
        their_identity_key: &str,
        their_one_time_key: &str,
    ) -> Result<Session> {
        Session::outbound(
            &self.curve25519,
            Curve25519PublicKey::from_base64(their_identity_key)?,
            Curve25519PublicKey::from_base64(their_one_time_key)?,
        )
    }

    /// Starts an inbound session from a pre-key message (unpadded base64).
    ///
    /// The one-time key the message names is removed from the account when the session is
    /// created. A fallback key is kept. `their_identity_key`, when given, must match the identity
    /// key inside the message.
    pub fn inbound_session(
        &mut self,
        their_identity_key: Option<&str>,
        pre_key_message: &str,
    ) -> Result<Session> {
        let their_identity = match their_identity_key {
            Some(key) => Some(Curve25519PublicKey::from_base64(key)?),
            None => None,
        };
        let bytes = decode_base64(pre_key_message)?;
        let pre_key = PreKeyMessage::decode(&bytes)?;
        let wanted = pre_key.one_time_key();

        let position = self
            .one_time_keys
            .iter()
            .position(|key| key.public_key() == wanted);
        let (session, consumed) = match position {
            Some(index) => {
                let key = self.one_time_keys[index].key_pair();
                let session = Session::inbound(&self.curve25519, their_identity, &pre_key, key)?;
                (session, Some(index))
            }
            None => {
                let fallback = [
                    self.current_fallback.as_ref(),
                    self.previous_fallback.as_ref(),
                ]
                .into_iter()
                .flatten()
                .find(|key| key.public_key() == wanted)
                .ok_or(Error::UnknownOneTimeKey)?;
                let session = Session::inbound(
                    &self.curve25519,
                    their_identity,
                    &pre_key,
                    fallback.key_pair(),
                )?;
                (session, None)
            }
        };
        if let Some(index) = consumed {
            self.one_time_keys.remove(index);
        }
        Ok(session)
    }

    /// The Ed25519 public identity key.
    pub fn ed25519_public_key(&self) -> Ed25519PublicKey {
        self.ed25519.public_key()
    }

    /// The most one-time keys the account keeps.
    pub fn max_one_time_keys(&self) -> usize {
        MAX_ONE_TIME_KEYS
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::olm::MessageType;

    fn decoded_signature(text: &str) -> Vec<u8> {
        decode_base64(text).unwrap()
    }

    #[test]
    fn keys_are_unpublished_until_marked() {
        let mut account = Account::new().unwrap();
        account.generate_fallback_key().unwrap();
        account.generate_one_time_keys(2).unwrap();
        assert_eq!(account.one_time_keys_unpublished().len(), 2);
        assert_eq!(account.fallback_keys_unpublished().len(), 1);

        account.mark_keys_as_published();
        assert!(account.one_time_keys_unpublished().is_empty());
        assert!(account.fallback_keys_unpublished().is_empty());
        assert_eq!(account.one_time_keys.len(), 2);
    }

    #[test]
    fn key_ids_are_sequential_and_base64_encoded() {
        assert_eq!(key_id_string(1), "AAAAAQ");
        assert_eq!(key_id_string(0x0102_0304), "AQIDBA");
        let mut account = Account::new().unwrap();
        account.generate_one_time_keys(3).unwrap();
        let ids: Vec<u32> = account.one_time_keys.iter().map(OneTimeKey::id).collect();
        assert_eq!(ids, [3, 2, 1]);
    }

    #[test]
    fn one_time_keys_are_capped_keeping_the_newest() {
        let mut account = Account::new().unwrap();
        account.generate_one_time_keys(MAX_ONE_TIME_KEYS).unwrap();
        account.generate_one_time_keys(5).unwrap();
        assert_eq!(account.one_time_keys.len(), MAX_ONE_TIME_KEYS);
        assert_eq!(account.one_time_keys[0].id(), MAX_ONE_TIME_KEYS as u32 + 5);
        assert_eq!(account.one_time_keys.last().unwrap().id(), 6);
    }

    #[test]
    fn plain_signature_verifies_against_identity_key() {
        let account = Account::new().unwrap();
        let message = b"Hello, World";
        let signature = account.sign(message).unwrap();
        let public = account.ed25519_public_key();
        assert!(public.verify(message, &decoded_signature(&signature)));
        assert!(account.sign(b"").is_err());
    }

    #[test]
    fn sign_json_ignores_unsigned_and_signatures() {
        let account = Account::new().unwrap();
        let signed = json!({"b": 2, "a": "x", "unsigned": {"age": 1}, "signatures": {}});
        let signature = account.sign_json(&signed).unwrap();
        let canonical = br#"{"a":"x","b":2}"#;
        assert!(
            account
                .ed25519_public_key()
                .verify(canonical, &decoded_signature(&signature))
        );
        assert!(account.sign_json(&json!("not an object")).is_err());
    }

    #[test]
    fn signed_one_time_keys_verify() {
        let mut account = Account::new().unwrap();
        account.generate_one_time_keys(2).unwrap();
        account.generate_fallback_key().unwrap();
        let uploads = account
            .signed_one_time_keys("@alice:example.org", "DEVICE")
            .unwrap();
        assert_eq!(uploads.len(), 2);
        let identity = account.ed25519_public_key();
        for (name, value) in &uploads {
            assert!(name.starts_with("signed_curve25519:"));
            let key = value["key"].as_str().unwrap();
            let signature = value["signatures"]["@alice:example.org"]["ed25519:DEVICE"]
                .as_str()
                .unwrap();
            let body = canonical_json(&json!({"key": key})).unwrap();
            assert!(identity.verify(body.as_bytes(), &decoded_signature(signature)));
        }
        let fallback = account
            .signed_fallback_keys("@alice:example.org", "DEVICE")
            .unwrap();
        assert_eq!(fallback.len(), 1);
    }

    #[test]
    fn identity_keys_json_has_both_keys() {
        let account = Account::new().unwrap();
        let json = account.identity_keys_json();
        assert_eq!(json["ed25519"], account.identity_keys().ed25519);
        assert_eq!(json["curve25519"], account.identity_keys().curve25519);
    }

    /// Sessions through the account, mirroring goolm's TestFallbackKey and TestAccount: a
    /// one-time key is consumed by use, a fallback key is kept.
    #[test]
    fn one_time_key_is_consumed_and_fallback_is_kept() {
        let mut alice = Account::new().unwrap();
        let mut bob = Account::new().unwrap();
        bob.generate_one_time_keys(1).unwrap();
        bob.generate_fallback_key().unwrap();
        let bob_identity = bob.identity_keys().curve25519;
        let one_time = bob
            .one_time_keys_unpublished()
            .into_values()
            .next()
            .unwrap();
        let fallback = bob
            .fallback_keys_unpublished()
            .into_values()
            .next()
            .unwrap();

        let mut outbound = alice.outbound_session(&bob_identity, &one_time).unwrap();
        let (_, first) = outbound.encrypt(b"hello").unwrap();
        let mut inbound = bob
            .inbound_session(Some(&alice.identity_keys().curve25519), &first)
            .unwrap();
        assert_eq!(
            inbound.decrypt(&first, MessageType::PreKey).unwrap(),
            b"hello"
        );
        assert!(bob.one_time_keys.is_empty());
        assert!(matches!(
            bob.inbound_session(None, &first),
            Err(Error::UnknownOneTimeKey)
        ));

        let mut outbound = alice.outbound_session(&bob_identity, &fallback).unwrap();
        let (_, second) = outbound.encrypt(b"again").unwrap();
        let mut again = bob.inbound_session(None, &second).unwrap();
        assert_eq!(
            again.decrypt(&second, MessageType::PreKey).unwrap(),
            b"again"
        );
        assert!(bob.current_fallback.is_some());
        alice.forget_old_fallback_key();
    }

    #[test]
    fn inbound_session_rejects_wrong_identity_key() {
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
        let (_, message) = outbound.encrypt(b"x").unwrap();
        let stranger = Account::new().unwrap().identity_keys().curve25519;
        assert!(matches!(
            bob.inbound_session(Some(&stranger), &message),
            Err(Error::IdentityMismatch)
        ));
    }
}
