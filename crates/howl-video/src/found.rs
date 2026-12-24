//! What a device's hardware encodes or decodes, learned by starting it.

use std::sync::Mutex;

use crate::Codec;

/// What a probe found of each codec, kept once it found one. One that
/// found none may have met the hardware busy or away for a moment, so the
/// next question probes again.
pub(crate) struct Found(Mutex<Option<[bool; 3]>>);

impl Found {
    pub(crate) const fn new() -> Self {
        Self(Mutex::new(None))
    }

    /// Whether `codec` was found, or `probe` finds it, which asks for each
    /// codec: one question at a time.
    pub(crate) fn get(&self, codec: Codec, probe: impl FnMut(Codec) -> bool) -> bool {
        let mut kept = crate::lock(&self.0);
        let found = kept.unwrap_or_else(|| [Codec::H264, Codec::H265, Codec::Av1].map(probe));
        if found.contains(&true) {
            *kept = Some(found);
        }
        found[codec as usize]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_probe_that_found_no_codec_runs_again() {
        let found = Found::new();
        let mut probes = 0;
        let mut ask = |codec, has: &[Codec]| {
            found.get(codec, |c| {
                probes += 1;
                has.contains(&c)
            })
        };
        assert!(!ask(Codec::H264, &[]), "busy");
        assert!(ask(Codec::H264, &[Codec::H264]), "asked again");
        assert!(ask(Codec::H264, &[]), "kept");
        assert!(!ask(Codec::Av1, &[Codec::Av1]), "kept, as it answered");
        assert_eq!(probes, 6);
    }
}
