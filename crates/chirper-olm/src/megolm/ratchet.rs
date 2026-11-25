//! The Megolm ratchet: 128 bytes of state (four 32-byte parts) and a counter.
//!
//! Part `R(i)` is rehashed from `R(i-1)` with HMAC-SHA256 keyed by the previous part, using the
//! seeds `0x00` to `0x03`. Advancing by one rekeys the lowest parts whose bytes of the counter
//! have just rolled over, so that any later message key can be derived from an earlier state but
//! not the reverse. Port of goolm `megolm/megolm.go`.

use hmac::{Hmac, Mac};
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::kdf::AesSha2;
use crate::pickle::{Parser, Writer};

/// Number of 32-byte parts in the ratchet.
const PARTS: usize = 4;
/// Length of one part.
const PART_LENGTH: usize = 32;
/// Length of the full ratchet state.
pub(crate) const STATE_LENGTH: usize = PARTS * PART_LENGTH;
/// HKDF info for the message keys derived from the ratchet state.
pub(crate) const MESSAGE_KEYS_INFO: &[u8] = b"MEGOLM_KEYS";

/// The Megolm ratchet state.
#[derive(Clone)]
pub(crate) struct Ratchet {
    data: Zeroizing<[u8; STATE_LENGTH]>,
    counter: u32,
}

impl Ratchet {
    /// A ratchet from explicit state, as in goolm's `megolm.New`.
    pub(crate) fn new(counter: u32, data: [u8; STATE_LENGTH]) -> Self {
        Self {
            data: Zeroizing::new(data),
            counter,
        }
    }

    /// A ratchet with fresh random state at `counter`.
    pub(crate) fn random(counter: u32) -> Result<Self> {
        let mut data = Zeroizing::new([0u8; STATE_LENGTH]);
        crate::keys::random_bytes(&mut *data)?;
        Ok(Self { data, counter })
    }

    /// The current counter, which is the index of the next message.
    pub(crate) fn counter(&self) -> u32 {
        self.counter
    }

    /// The 128 bytes of state.
    pub(crate) fn data(&self) -> &[u8; STATE_LENGTH] {
        &self.data
    }

    /// The cipher for the message at this state.
    pub(crate) fn cipher(&self) -> Result<AesSha2> {
        AesSha2::new(&self.data[..], MESSAGE_KEYS_INFO)
    }

    /// Rehashes part `to` from part `from`.
    fn rehash(&mut self, from: usize, to: usize) -> Result<()> {
        let key = self.data[from * PART_LENGTH..(from + 1) * PART_LENGTH].to_vec();
        let mut mac = Hmac::<Sha256>::new_from_slice(&key)
            .map_err(|_| Error::InvalidInput("megolm ratchet key"))?;
        mac.update(&[to as u8]);
        let out = mac.finalize().into_bytes();
        self.data[to * PART_LENGTH..(to + 1) * PART_LENGTH].copy_from_slice(&out);
        Ok(())
    }

    /// Advances the ratchet by one message.
    pub(crate) fn advance(&mut self) -> Result<()> {
        let mut mask: u32 = 0x00ff_ffff;
        let mut height = 0usize;
        self.counter = self.counter.wrapping_add(1);
        while height < PARTS {
            if self.counter & mask == 0 {
                break;
            }
            height += 1;
            mask >>= 8;
        }
        for part in (height..PARTS).rev() {
            self.rehash(height, part)?;
        }
        Ok(())
    }

    /// Advances the ratchet until its counter equals `target`. Works across the 32-bit wrap.
    pub(crate) fn advance_to(&mut self, target: u32) -> Result<()> {
        for part in 0..PARTS {
            let shift = ((PARTS - part - 1) * 8) as u32;
            let mask = u32::MAX << shift;
            let mut steps = (target >> shift).wrapping_sub(self.counter >> shift) & 0xff;
            if steps == 0 {
                if target < self.counter {
                    // The counter has wrapped, so part 0 must advance a full cycle.
                    steps = 0x100;
                } else {
                    continue;
                }
            }
            while steps > 1 {
                self.rehash(part, part)?;
                steps -= 1;
            }
            for lower in (part..PARTS).rev() {
                self.rehash(part, lower)?;
            }
            self.counter = target & mask;
        }
        Ok(())
    }
}

impl Ratchet {
    /// Writes the counter and the 128 bytes of state.
    pub(crate) fn write_state(&self, writer: &mut Writer) {
        writer.u32(self.counter);
        writer.raw(&self.data[..]);
    }

    /// Reads the state written by [`Ratchet::write_state`].
    pub(crate) fn read_state(parser: &mut Parser<'_>) -> Result<Self> {
        let counter = parser.u32()?;
        let data: [u8; STATE_LENGTH] = parser.array()?;
        Ok(Self::new(counter, data))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// goolm's `startData`: the 32-byte string "0123456789ABCDEF0123456789ABCDEF" four times.
    fn start_data() -> [u8; STATE_LENGTH] {
        b"0123456789ABCDEF0123456789ABCDEF"
            .repeat(PARTS)
            .try_into()
            .unwrap()
    }

    fn state_from_hex(text: &str) -> [u8; STATE_LENGTH] {
        hex::decode(text.trim()).unwrap().try_into().unwrap()
    }

    /// goolm TestAdvance: one step from the start state.
    #[test]
    fn advance_matches_goolm() {
        let mut ratchet = Ratchet::new(0, start_data());
        ratchet.advance().unwrap();
        assert_eq!(
            *ratchet.data(),
            state_from_hex(include_str!("testdata/advance_1.hex"))
        );
        assert_eq!(ratchet.counter(), 1);
    }

    /// goolm TestAdvance: AdvanceTo 0x1000000, then 0x1041506, from the start state.
    #[test]
    fn advance_to_matches_goolm() {
        let mut ratchet = Ratchet::new(0, start_data());
        ratchet.advance_to(0x0100_0000).unwrap();
        assert_eq!(
            *ratchet.data(),
            state_from_hex(include_str!("testdata/advance_to_1000000.hex"))
        );
        assert_eq!(ratchet.counter(), 0x0100_0000);
        ratchet.advance_to(0x0104_1506).unwrap();
        assert_eq!(
            *ratchet.data(),
            state_from_hex(include_str!("testdata/advance_to_1041506.hex"))
        );
        assert_eq!(ratchet.counter(), 0x0104_1506);
    }

    /// goolm TestAdvanceWraparound.
    #[test]
    fn advance_to_wraps_around_the_counter() {
        let mut wrapped = Ratchet::new(0xffff_ffff, start_data());
        wrapped.advance_to(0x0100_0000).unwrap();
        assert_eq!(wrapped.counter(), 0x0100_0000);
        let mut direct = Ratchet::new(0, start_data());
        direct.advance_to(0x0200_0000).unwrap();
        assert_eq!(direct.counter(), 0x0200_0000);
        assert_eq!(wrapped.data(), direct.data());
    }

    /// goolm TestAdvanceOverflowByOne: advancing past 0xffffffff lands on 0.
    #[test]
    fn advance_past_max_counter_wraps_to_zero() {
        let mut to_target = Ratchet::new(0xffff_ffff, start_data());
        to_target.advance_to(0).unwrap();
        let mut stepped = Ratchet::new(0xffff_ffff, start_data());
        stepped.advance().unwrap();
        assert_eq!(stepped.counter(), 0);
        assert_eq!(to_target.counter(), 0);
        assert_eq!(to_target.data(), stepped.data());
    }

    /// goolm TestAdvanceOverflow.
    #[test]
    fn advance_to_zero_across_a_long_jump_matches_direct_path() {
        let mut long = Ratchet::new(1, start_data());
        long.advance_to(0x8000_0000).unwrap();
        long.advance_to(0).unwrap();
        let mut direct = Ratchet::new(1, start_data());
        direct.advance_to(0).unwrap();
        assert_eq!(long.counter(), 0);
        assert_eq!(long.data(), direct.data());
    }

    #[test]
    fn advance_by_one_equals_advance_to_next_counter() {
        for start in [0u32, 0xfe, 0xff, 0xffff, 0x00ff_ffff] {
            let mut stepped = Ratchet::new(start, start_data());
            stepped.advance().unwrap();
            let mut jumped = Ratchet::new(start, start_data());
            jumped.advance_to(start.wrapping_add(1)).unwrap();
            assert_eq!(stepped.data(), jumped.data(), "start {start:#x}");
        }
    }

    #[test]
    fn random_ratchets_differ() {
        let first = Ratchet::random(0).unwrap();
        let second = Ratchet::random(0).unwrap();
        assert_ne!(first.data(), second.data());
    }
}
