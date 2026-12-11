//! A picture's frame number and time, drawn into the picture as a row of
//! black and white blocks along its top, so whoever shows it can read when
//! it was made. Each block is a 120th of the width, flat and square, so the
//! stamp survives encoding and scaling.

use std::ops::Range;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub frame: u32,
    /// When the picture was made: microseconds since the Unix epoch, which
    /// two processes on one machine read alike.
    pub micros: u64,
}

const COLUMNS: usize = 120;
/// The frame, the time, and a check over both.
const BITS: usize = 32 + 64 + 16;
const _: () = assert!(BITS <= COLUMNS);

impl Stamp {
    pub fn now(frame: u32) -> Self {
        Self {
            frame,
            micros: now_micros(),
        }
    }

    /// The height of the stamped band in a picture `width` pixels wide.
    pub fn height(width: usize) -> usize {
        width / COLUMNS
    }

    /// Draws the stamp: `fill(x, y, on)` paints one block white when on,
    /// black when not.
    pub fn draw(&self, width: usize, mut fill: impl FnMut(Range<usize>, Range<usize>, bool)) {
        for (i, on) in self.bits().into_iter().enumerate() {
            fill(
                i * width / COLUMNS..(i + 1) * width / COLUMNS,
                0..Self::height(width),
                on,
            );
        }
    }

    /// Reads a stamp from a picture `width` wide, where `luma(x, y)` is the
    /// brightness of one pixel; `None` where no stamp is.
    pub fn read(width: usize, luma: impl Fn(usize, usize) -> u8) -> Option<Self> {
        let y = Self::height(width) / 2;
        let mut bits = [false; BITS];
        for (i, bit) in bits.iter_mut().enumerate() {
            *bit = luma((2 * i + 1) * width / (2 * COLUMNS), y) >= 128;
        }
        Self::from_bits(&bits)
    }

    fn bits(&self) -> [bool; BITS] {
        let word = (u128::from(self.frame) << 80)
            | (u128::from(self.micros) << 16)
            | u128::from(check(self.frame, self.micros));
        std::array::from_fn(|i| word >> (BITS - 1 - i) & 1 == 1)
    }

    fn from_bits(bits: &[bool; BITS]) -> Option<Self> {
        let word = bits.iter().fold(0u128, |w, &b| w << 1 | u128::from(b));
        let stamp = Self {
            frame: (word >> 80) as u32,
            micros: (word >> 16) as u64,
        };
        (check(stamp.frame, stamp.micros) == word as u16).then_some(stamp)
    }
}

/// Paints test picture number `frame`, `width` x `height`: moving stripes
/// and a moving block, which an encoder must work for, under the stamp
/// where the picture is tall enough for it. `fill(y, xs, luma)` paints
/// the pixels `xs` of row `y`.
pub(crate) fn paint(
    frame: u32,
    width: usize,
    height: usize,
    mut fill: impl FnMut(usize, Range<usize>, u8),
) {
    let shift = frame as usize * 4;
    let block = (frame as usize * 12) % width.saturating_sub(height / 4).max(1);
    for y in 0..height {
        let stripe = if ((y + shift) / 24).is_multiple_of(2) {
            70
        } else {
            170
        };
        fill(y, 0..width, stripe);
        if (height * 3 / 8..height * 5 / 8).contains(&y) {
            fill(y, block..(block + height / 4).min(width), 230);
        }
    }
    if Stamp::height(width) <= height {
        Stamp::now(frame).draw(width, |xs, ys, on| {
            for y in ys {
                fill(y, xs.clone(), if on { 235 } else { 16 });
            }
        });
    }
}

pub fn now_micros() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_micros() as u64)
}

/// The constant keeps an all-zero stamp's check nonzero, so a black band
/// reads as none.
fn check(frame: u32, micros: u64) -> u16 {
    let mixed = (u64::from(frame) ^ micros ^ 0x5bd1_e995).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (mixed >> 48) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A luma plane of `width` by the band's height.
    fn drawn(stamp: Stamp, width: usize) -> Vec<u8> {
        let height = Stamp::height(width);
        let mut plane = vec![60; width * height];
        stamp.draw(width, |xs, ys, on| {
            for y in ys {
                plane[y * width..][xs.clone()].fill(if on { 235 } else { 16 });
            }
        });
        plane
    }

    #[test]
    fn a_stamp_reads_back_at_any_width() {
        let stamp = Stamp {
            frame: 0xdead_beef,
            micros: 1_765_000_000_123_456,
        };
        for width in [3840, 1920, 1280, 640] {
            let plane = drawn(stamp, width);
            assert_eq!(Stamp::read(width, |x, y| plane[y * width + x]), Some(stamp));
        }
    }

    #[test]
    fn a_damaged_or_missing_stamp_reads_as_none() {
        let width = 1920;
        let mut plane = drawn(Stamp::now(7), width);
        let block = Stamp::height(width);
        for y in 0..block {
            for x in 40 * block..41 * block {
                plane[y * width + x] ^= 0xff;
            }
        }
        assert_eq!(Stamp::read(width, |x, y| plane[y * width + x]), None);
        assert_eq!(Stamp::read(width, |_, _| 0), None, "black");
        assert_eq!(Stamp::read(width, |_, _| 255), None, "white");
    }
}
