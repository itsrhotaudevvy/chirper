//! The Olm Double Ratchet (`olm/ratchet.rs` in libolm; `ratchet/olm.go` and `chain.go` in goolm).
//!
//! The root key steps with HKDF over X25519 agreements, and each chain steps with HMAC-SHA256.
//! Five receiving chains are kept, and up to 40 skipped message keys. Decryption is transactional:
//! it runs on a copy of the affected chain and commits only once the MAC verifies. A failed
//! attempt therefore leaves the ratchet exactly as it was.

use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::kdf::{AesSha2, hkdf, hmac_sha256};
use crate::keys::{Curve25519KeyPair, Curve25519PublicKey, KEY_LENGTH};
use crate::olm::wire::Message;
use crate::pickle::{Parser, Writer};

/// Receiving chains kept at once.
pub(crate) const MAX_RECEIVER_CHAINS: usize = 5;
/// Skipped message keys kept at once.
pub(crate) const MAX_SKIPPED_MESSAGE_KEYS: usize = 40;
/// How far ahead a message counter may be before we refuse to derive keys for it.
const MAX_MESSAGE_GAP: u32 = 2000;

const ROOT_INFO: &[u8] = b"OLM_ROOT";
const RATCHET_INFO: &[u8] = b"OLM_RATCHET";
const MESSAGE_KEYS_INFO: &[u8] = b"OLM_KEYS";
const CHAIN_STEP: u8 = 0x02;
const MESSAGE_KEY_STEP: u8 = 0x01;

/// A chain key and the index of the message it will produce next.
#[derive(Clone)]
pub(crate) struct ChainKey {
    index: u32,
    key: Zeroizing<[u8; KEY_LENGTH]>,
}

impl ChainKey {
    fn new(index: u32, key: [u8; KEY_LENGTH]) -> Self {
        Self {
            index,
            key: Zeroizing::new(key),
        }
    }

    /// The message key for the current index.
    fn message_key(&self) -> Result<MessageKey> {
        let key = hmac_sha256(&self.key[..], &[&[MESSAGE_KEY_STEP]])?;
        Ok(MessageKey {
            index: self.index,
            key,
        })
    }

    fn advance(&mut self) -> Result<()> {
        self.key = hmac_sha256(&self.key[..], &[&[CHAIN_STEP]])?;
        self.index = self.index.wrapping_add(1);
        Ok(())
    }
}

/// A message key with the counter it belongs to.
#[derive(Clone)]
struct MessageKey {
    index: u32,
    key: Zeroizing<[u8; 32]>,
}

#[derive(Clone)]
struct SenderChain {
    ratchet: Curve25519KeyPair,
    chain: ChainKey,
}

#[derive(Clone)]
struct ReceiverChain {
    ratchet_key: Curve25519PublicKey,
    chain: ChainKey,
}

#[derive(Clone)]
struct SkippedKey {
    ratchet_key: Curve25519PublicKey,
    message: MessageKey,
}

/// The Olm ratchet state.
#[derive(Clone)]
pub(crate) struct Ratchet {
    root_key: Zeroizing<[u8; KEY_LENGTH]>,
    sender: Option<SenderChain>,
    receivers: Vec<ReceiverChain>,
    skipped: Vec<SkippedKey>,
}

/// Serialized size of a receiving or skipped key: a public key, an index and a key.
const CHAIN_ENTRY_BYTES: usize = KEY_LENGTH + 4 + KEY_LENGTH;

/// Splits 64 bytes of HKDF output into a root key and a chain key.
fn split_derived(derived: &[u8; 64]) -> (Zeroizing<[u8; 32]>, [u8; 32]) {
    let mut root = Zeroizing::new([0u8; 32]);
    root.copy_from_slice(&derived[..32]);
    let mut chain = [0u8; 32];
    chain.copy_from_slice(&derived[32..]);
    (root, chain)
}

/// Steps the root key with a Diffie-Hellman output, returning the new root and a chain key.
fn step_root(
    root: &[u8; KEY_LENGTH],
    ours: &Curve25519KeyPair,
    theirs: Curve25519PublicKey,
) -> Result<(Zeroizing<[u8; 32]>, [u8; 32])> {
    let shared = ours.agree(&theirs)?;
    let mut derived = Zeroizing::new([0u8; 64]);
    hkdf(shared.as_bytes(), Some(root), RATCHET_INFO, &mut *derived)?;
    Ok(split_derived(&derived))
}

impl Ratchet {
    /// Initializes the ratchet on the sending side, from the first shared secret.
    pub(crate) fn init_alice(secret: &[u8], our_ratchet: Curve25519KeyPair) -> Result<Self> {
        let mut derived = Zeroizing::new([0u8; 64]);
        hkdf(secret, None, ROOT_INFO, &mut *derived)?;
        let (root_key, chain_key) = split_derived(&derived);
        Ok(Self {
            root_key,
            sender: Some(SenderChain {
                ratchet: our_ratchet,
                chain: ChainKey::new(0, chain_key),
            }),
            receivers: Vec::new(),
            skipped: Vec::new(),
        })
    }

    /// Initializes the ratchet on the receiving side, from the first shared secret and the
    /// sender's ratchet key.
    pub(crate) fn init_bob(secret: &[u8], their_ratchet_key: Curve25519PublicKey) -> Result<Self> {
        let mut derived = Zeroizing::new([0u8; 64]);
        hkdf(secret, None, ROOT_INFO, &mut *derived)?;
        let (root_key, chain_key) = split_derived(&derived);
        Ok(Self {
            root_key,
            sender: None,
            receivers: vec![ReceiverChain {
                ratchet_key: their_ratchet_key,
                chain: ChainKey::new(0, chain_key),
            }],
            skipped: Vec::new(),
        })
    }

    /// Encrypts `plaintext` and returns the encoded, MAC-tagged message.
    pub(crate) fn encrypt(&mut self, plaintext: &[u8]) -> Result<Vec<u8>> {
        if self.sender.is_none() {
            let their_key = self
                .receivers
                .first()
                .map(|receiver| receiver.ratchet_key)
                .ok_or(Error::InvalidState("no receiving chain to ratchet from"))?;
            let new_ratchet = Curve25519KeyPair::generate()?;
            let (root, chain_key) = step_root(&self.root_key, &new_ratchet, their_key)?;
            self.root_key = root;
            self.sender = Some(SenderChain {
                ratchet: new_ratchet,
                chain: ChainKey::new(0, chain_key),
            });
        }
        let sender = self
            .sender
            .as_mut()
            .ok_or(Error::InvalidState("no sending chain"))?;
        let message_key = sender.chain.message_key()?;
        sender.chain.advance()?;
        let cipher = AesSha2::new(&message_key.key[..], MESSAGE_KEYS_INFO)?;
        let message = Message {
            ratchet_key: sender.ratchet.public_key(),
            counter: message_key.index,
            ciphertext: cipher.encrypt(plaintext)?,
        };
        message.encode_with_mac(&cipher)
    }

    /// Decrypts an encoded, MAC-tagged message. On error the ratchet is unchanged.
    pub(crate) fn decrypt(&mut self, input: &[u8]) -> Result<Vec<u8>> {
        let message = Message::decode(input)?;
        let position = self
            .receivers
            .iter()
            .position(|receiver| receiver.ratchet_key == message.ratchet_key);
        match position {
            None => self.decrypt_new_chain(&message, input),
            Some(position) => {
                let chain_index = self.receivers[position].chain.index;
                if chain_index > message.counter {
                    self.decrypt_skipped(&message, input)
                } else {
                    let mut chain = self.receivers[position].clone();
                    let (plaintext, skipped) = decrypt_existing_chain(&mut chain, &message, input)?;
                    self.receivers[position] = chain;
                    self.store_skipped(skipped);
                    Ok(plaintext)
                }
            }
        }
    }

    /// A message from a ratchet key we have no chain for. Steps the root key with our current
    /// sending ratchet, and commits only if the MAC verifies.
    fn decrypt_new_chain(&mut self, message: &Message, input: &[u8]) -> Result<Vec<u8>> {
        let sender = self.sender.as_ref().ok_or(Error::InvalidState(
            "peer started a new chain before we replied",
        ))?;
        if message.counter > MAX_MESSAGE_GAP {
            return Err(Error::MessageIndexOutOfRange(message.counter));
        }
        let (new_root, chain_key) =
            step_root(&self.root_key, &sender.ratchet, message.ratchet_key)?;
        let mut chain = ReceiverChain {
            ratchet_key: message.ratchet_key,
            chain: ChainKey::new(0, chain_key),
        };
        let (plaintext, skipped) = decrypt_existing_chain(&mut chain, message, input)?;
        self.root_key = new_root;
        self.receivers.insert(0, chain);
        self.receivers.truncate(MAX_RECEIVER_CHAINS);
        self.sender = None;
        self.store_skipped(skipped);
        Ok(plaintext)
    }

    /// A message whose counter is behind its chain: its key must have been skipped earlier.
    fn decrypt_skipped(&mut self, message: &Message, input: &[u8]) -> Result<Vec<u8>> {
        let position = self
            .skipped
            .iter()
            .position(|key| {
                key.message.index == message.counter && key.ratchet_key == message.ratchet_key
            })
            .ok_or(Error::MessageKeyNotFound)?;
        let cipher = AesSha2::new(&self.skipped[position].message.key[..], MESSAGE_KEYS_INFO)?;
        if !Message::verify_mac(&cipher, input) {
            return Err(Error::BadMac);
        }
        let plaintext = cipher.decrypt(&message.ciphertext)?;
        self.skipped.remove(position);
        Ok(plaintext)
    }

    /// Puts newly skipped keys in front of the list, then keeps the first 40.
    fn store_skipped(&mut self, skipped: Vec<SkippedKey>) {
        let mut combined = skipped;
        combined.append(&mut self.skipped);
        combined.truncate(MAX_SKIPPED_MESSAGE_KEYS);
        self.skipped = combined;
    }
}

/// Advances `chain` to `message.counter`, saving the keys it passes, then decrypts. The chain is
/// left advanced past the message on success. The caller commits it only then.
fn decrypt_existing_chain(
    chain: &mut ReceiverChain,
    message: &Message,
    input: &[u8],
) -> Result<(Vec<u8>, Vec<SkippedKey>)> {
    if message.counter < chain.chain.index {
        return Err(Error::MessageIndexOutOfRange(message.counter));
    }
    let gap = message.counter - chain.chain.index;
    if gap > MAX_MESSAGE_GAP {
        return Err(Error::MessageIndexOutOfRange(message.counter));
    }
    let mut skipped = Vec::new();
    while chain.chain.index < message.counter {
        if message.counter - chain.chain.index <= MAX_SKIPPED_MESSAGE_KEYS as u32 {
            skipped.push(SkippedKey {
                ratchet_key: chain.ratchet_key,
                message: chain.chain.message_key()?,
            });
        }
        chain.chain.advance()?;
    }
    let message_key = chain.chain.message_key()?;
    chain.chain.advance()?;
    let cipher = AesSha2::new(&message_key.key[..], MESSAGE_KEYS_INFO)?;
    if !Message::verify_mac(&cipher, input) {
        return Err(Error::BadMac);
    }
    let plaintext = cipher.decrypt(&message.ciphertext)?;
    skipped.reverse();
    Ok((plaintext, skipped))
}

impl Ratchet {
    /// Writes the ratchet: the root key, the sending chain, the receiving chains and the skipped
    /// keys.
    pub(crate) fn write_state(&self, writer: &mut Writer) {
        writer.raw(&self.root_key[..]);
        writer.optional(self.sender.as_ref(), |writer, sender| {
            writer.raw(sender.ratchet.secret_bytes());
            writer.u32(sender.chain.index);
            writer.raw(&sender.chain.key[..]);
        });
        writer.count(self.receivers.len());
        for receiver in &self.receivers {
            writer.raw(receiver.ratchet_key.as_bytes());
            writer.u32(receiver.chain.index);
            writer.raw(&receiver.chain.key[..]);
        }
        writer.count(self.skipped.len());
        for skipped in &self.skipped {
            writer.raw(skipped.ratchet_key.as_bytes());
            writer.u32(skipped.message.index);
            writer.raw(&skipped.message.key[..]);
        }
    }

    /// Reads the ratchet written by [`Ratchet::write_state`].
    pub(crate) fn read_state(parser: &mut Parser<'_>) -> Result<Self> {
        let root_key = Zeroizing::new(parser.array::<KEY_LENGTH>()?);
        let sender = parser.optional(|parser| {
            let secret: [u8; KEY_LENGTH] = parser.array()?;
            let index = parser.u32()?;
            let key: [u8; KEY_LENGTH] = parser.array()?;
            Ok(SenderChain {
                ratchet: Curve25519KeyPair::from_secret_bytes(secret),
                chain: ChainKey::new(index, key),
            })
        })?;
        let receiver_count = parser.count(MAX_RECEIVER_CHAINS, CHAIN_ENTRY_BYTES)?;
        let mut receivers = Vec::with_capacity(receiver_count);
        for _ in 0..receiver_count {
            let ratchet_key = Curve25519PublicKey::from_slice(&parser.array::<KEY_LENGTH>()?)?;
            let index = parser.u32()?;
            let key: [u8; KEY_LENGTH] = parser.array()?;
            receivers.push(ReceiverChain {
                ratchet_key,
                chain: ChainKey::new(index, key),
            });
        }
        let skipped_count = parser.count(MAX_SKIPPED_MESSAGE_KEYS, CHAIN_ENTRY_BYTES)?;
        let mut skipped = Vec::with_capacity(skipped_count);
        for _ in 0..skipped_count {
            let ratchet_key = Curve25519PublicKey::from_slice(&parser.array::<KEY_LENGTH>()?)?;
            let index = parser.u32()?;
            let key: [u8; KEY_LENGTH] = parser.array()?;
            skipped.push(SkippedKey {
                ratchet_key,
                message: MessageKey {
                    index,
                    key: Zeroizing::new(key),
                },
            });
        }
        Ok(Self {
            root_key,
            sender,
            receivers,
            skipped,
        })
    }
}
