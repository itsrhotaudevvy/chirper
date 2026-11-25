//! The seam for end-to-end encryption.
//!
//! Phase 1 has no encryption: every hook answers "not mine", so encrypted events stay
//! `Unsupported` and encrypted rooms refuse sends. Phase 2 implements [`Encryption`] on top of
//! `chirper-olm` and hands it to the session; the sync and the session call the same hooks, so
//! nothing else changes shape.

use chirper_bridge::{Error, Result};

use crate::api::wire::{Event, SyncResponse};

/// The end-to-end encryption hooks a session calls.
pub trait Encryption: Send + Sync {
    /// Called with every sync response before its rooms are converted. Phase 2 reads the
    /// to-device events, `device_lists` and the one-time key counts from it.
    fn on_sync(&self, sync: &SyncResponse) -> Result<()> {
        let _ = sync;
        Ok(())
    }

    /// The clear event of an `m.room.encrypted` event, or `None` when no key is known.
    fn decrypt(&self, room_id: &str, event: &Event) -> Option<Event> {
        let _ = (room_id, event);
        None
    }

    /// Refuse a plaintext send to a room that encrypts, so a send never leaks past ciphertext.
    fn check_send(&self, room_id: &str, encrypted: bool) -> Result<()> {
        let _ = room_id;
        if encrypted {
            Err(Error::Unsupported(
                "sending to an encrypted room (end-to-end encryption arrives in the next step)",
            ))
        } else {
            Ok(())
        }
    }
}

/// The phase 1 implementation: no keys, no encryption.
#[derive(Debug, Default)]
pub struct Plaintext;

impl Encryption for Plaintext {}
