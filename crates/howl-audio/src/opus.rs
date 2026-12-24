#![warn(clippy::undocumented_unsafe_blocks)]

use std::ffi::c_int;
use std::ptr::{self, NonNull};
use std::sync::Once;

use opusic_sys as sys;

use crate::{FRAME, SAMPLE_RATE};

pub const DEFAULT_BITRATE: i32 = 32_000;
/// A share's sound: stereo music, not a voice.
pub const SHARE_BITRATE: i32 = 128_000;
/// The largest Opus packet: what a voice datagram has room for. libopus
/// writes far less at voice bitrates.
pub const MAX_PACKET: usize = 1164;
/// libopus 1.6 adds in-band FEC only from about 20 kb/s, and it may code a
/// tonal frame in CELT-only mode, which has no FEC. Measured at 32 kb/s: at
/// 5 % a 440 Hz tone had FEC in 17 of 100 packets, at 10 % in 99.
const EXPECTED_LOSS_PERC: c_int = 10;
/// The least decoder complexity at which libopus conceals a loss with its
/// neural networks. Nothing else in this build's decoder reads it.
const NEURAL: c_int = 5;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum OpusError {
    #[error("libopus error {0}")]
    Code(i32),
    #[error("the packet is not one 20 ms frame")]
    NotOneFrame,
}

fn check(ret: c_int) -> Result<usize, OpusError> {
    usize::try_from(ret).map_err(|_| OpusError::Code(ret))
}

pub struct Encoder {
    raw: NonNull<sys::OpusEncoder>,
    channels: usize,
}

// SAFETY: the state is heap memory that only this value owns, and libopus
// keeps no thread-affine state. Every method takes `&mut self`.
unsafe impl Send for Encoder {}

impl Encoder {
    /// VoIP mode with in-band FEC and no DTX: the jitter buffer relies on a
    /// packet every 20 ms and on the next packet carrying the previous one.
    pub fn new(bitrate: i32) -> Result<Self, OpusError> {
        Self::create(
            1,
            sys::OPUS_APPLICATION_VOIP,
            &[
                (sys::OPUS_SET_BITRATE_REQUEST, bitrate),
                (sys::OPUS_SET_INBAND_FEC_REQUEST, 1),
                (sys::OPUS_SET_PACKET_LOSS_PERC_REQUEST, EXPECTED_LOSS_PERC),
                (sys::OPUS_SET_DTX_REQUEST, 0),
            ],
        )
    }

    /// A share's sound: stereo, tuned for music and games, at
    /// `SHARE_BITRATE`. No DTX, for the jitter buffer's packet every 20 ms;
    /// no FEC, which only the speech modes carry.
    pub fn share() -> Result<Self, OpusError> {
        Self::create(
            2,
            sys::OPUS_APPLICATION_AUDIO,
            &[
                (sys::OPUS_SET_BITRATE_REQUEST, SHARE_BITRATE),
                (sys::OPUS_SET_DTX_REQUEST, 0),
            ],
        )
    }

    fn create(
        channels: usize,
        application: c_int,
        ctls: &[(c_int, i32)],
    ) -> Result<Self, OpusError> {
        let mut err = sys::OPUS_OK;
        // SAFETY: valid rate, channel count and application; `err` outlives
        // the call.
        let raw = unsafe {
            sys::opus_encoder_create(SAMPLE_RATE as i32, channels as c_int, application, &mut err)
        };
        check(err)?;
        let raw = NonNull::new(raw).ok_or(OpusError::Code(sys::OPUS_ALLOC_FAIL))?;
        let enc = Self { raw, channels };
        for &(request, value) in ctls {
            // SAFETY: each request takes one opus_int32 argument.
            check(unsafe { sys::opus_encoder_ctl(enc.raw.as_ptr(), request, value) })?;
        }
        Ok(enc)
    }

    /// Writes one packet of at most `MAX_PACKET` bytes from one 20 ms frame,
    /// each sample of it with a value for every channel, left first.
    pub fn encode(&mut self, pcm: &[f32], out: &mut [u8]) -> Result<usize, OpusError> {
        if pcm.len() != FRAME * self.channels {
            return Err(OpusError::NotOneFrame);
        }
        let max = out.len().min(MAX_PACKET);
        // SAFETY: `pcm` holds FRAME samples of each channel, and `out` has
        // at least `max` writable bytes.
        check(unsafe {
            sys::opus_encode_float(
                self.raw.as_ptr(),
                pcm.as_ptr(),
                FRAME as c_int,
                out.as_mut_ptr(),
                max as i32,
            )
        })
    }

    /// Encodes the next frame on at `bitrate`, keeping the stream: no
    /// allocation and no system call, so the audio thread may call it.
    pub fn set_bitrate(&mut self, bitrate: i32) -> Result<(), OpusError> {
        // SAFETY: OPUS_SET_BITRATE_REQUEST takes one opus_int32 argument.
        check(unsafe {
            sys::opus_encoder_ctl(self.raw.as_ptr(), sys::OPUS_SET_BITRATE_REQUEST, bitrate)
        })?;
        Ok(())
    }

    /// Forgets prior frames so neither encoder prediction nor in-band FEC
    /// carries audio across a capture boundary. Keeps bitrate and FEC settings.
    pub fn reset(&mut self) {
        // SAFETY: OPUS_RESET_STATE takes no argument and cannot fail on a
        // valid encoder.
        unsafe { sys::opus_encoder_ctl(self.raw.as_ptr(), sys::OPUS_RESET_STATE) };
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: created by opus_encoder_create and freed only here.
        unsafe { sys::opus_encoder_destroy(self.raw.as_ptr()) }
    }
}

pub struct Decoder {
    raw: NonNull<sys::OpusDecoder>,
    channels: usize,
}

// SAFETY: as for Encoder.
unsafe impl Send for Decoder {}

impl Decoder {
    /// A voice: mono. libopus mixes a stereo packet down as it decodes it.
    pub fn new() -> Result<Self, OpusError> {
        // The networks' weights are mapped from the binary and paged in on
        // first read. Concealing here moves those page faults out of the
        // first loss on the audio thread.
        static WEIGHTS: Once = Once::new();
        WEIGHTS.call_once(|| {
            let _ = Self::page_weights_in();
        });
        Self::create(1)
    }

    fn page_weights_in() -> Result<(), OpusError> {
        let (mut packet, mut frame) = ([0; MAX_PACKET], [0.0; FRAME]);
        let len = Encoder::new(DEFAULT_BITRATE)?.encode(&frame, &mut packet)?;
        let mut decoder = Self::create(1)?;
        decoder.decode(&packet[..len], &mut frame)?;
        decoder.conceal_speech(&mut frame)
    }

    /// A share's sound: stereo. libopus gives a mono packet to both sides.
    pub fn share() -> Result<Self, OpusError> {
        Self::create(2)
    }

    fn create(channels: usize) -> Result<Self, OpusError> {
        let mut err = sys::OPUS_OK;
        // SAFETY: valid rate and channel count; `err` outlives the call.
        let raw =
            unsafe { sys::opus_decoder_create(SAMPLE_RATE as i32, channels as c_int, &mut err) };
        check(err)?;
        let raw = NonNull::new(raw).ok_or(OpusError::Code(sys::OPUS_ALLOC_FAIL))?;
        Ok(Self { raw, channels })
    }

    pub(crate) fn is_voice(&self) -> bool {
        self.channels == 1
    }

    /// The length every `out` here has: `FRAME` samples, each with a value
    /// for every channel, left first.
    pub fn samples(&self) -> usize {
        FRAME * self.channels
    }

    pub fn decode(&mut self, packet: &[u8], out: &mut [f32]) -> Result<(), OpusError> {
        self.run(Some(one_frame(packet)?), false, out)
    }

    /// Rebuilds the lost frame from the FEC data in the packet after it.
    pub fn decode_fec(&mut self, next: &[u8], out: &mut [f32]) -> Result<(), OpusError> {
        self.run(Some(one_frame(next)?), true, out)
    }

    /// Extrapolates a lost frame from the signal before it, whatever it is.
    pub fn conceal(&mut self, out: &mut [f32]) -> Result<(), OpusError> {
        self.run(None, false, out)
    }

    /// Speaks a lost frame on with libopus's neural vocoder, which holds a
    /// voice for longer than `conceal` does and costs far more: `NEURAL_TRACKS`
    /// has the numbers. For speech alone: it knows no other sound, and none
    /// over 8 kHz.
    pub fn conceal_speech(&mut self, out: &mut [f32]) -> Result<(), OpusError> {
        // Only for this call: libopus also conceals inside a decode, when a
        // packet holds no frame, and a sender must not choose the cost.
        self.set_complexity(NEURAL)?;
        let concealed = self.run(None, false, out);
        self.set_complexity(0)?;
        concealed
    }

    fn set_complexity(&mut self, complexity: c_int) -> Result<(), OpusError> {
        // SAFETY: OPUS_SET_COMPLEXITY_REQUEST takes one opus_int32 argument.
        check(unsafe {
            sys::opus_decoder_ctl(
                self.raw.as_ptr(),
                sys::OPUS_SET_COMPLEXITY_REQUEST,
                complexity,
            )
        })?;
        Ok(())
    }

    /// Forgets the last stream, so concealment and FEC never draw on it. As
    /// a new decoder, in its own memory: OPUS_RESET_STATE leaves the neural
    /// vocoder what it last spoke.
    pub fn reset(&mut self) {
        // SAFETY: `raw` is a decoder that opus_decoder_create made for this
        // rate and these channels, which `opus_decoder_init` accepted then.
        unsafe {
            sys::opus_decoder_init(
                self.raw.as_ptr(),
                SAMPLE_RATE as i32,
                self.channels as c_int,
            )
        };
    }

    fn run(&mut self, packet: Option<&[u8]>, fec: bool, out: &mut [f32]) -> Result<(), OpusError> {
        if out.len() != self.samples() {
            return Err(OpusError::NotOneFrame);
        }
        let (data, len) = packet.map_or((ptr::null(), 0), |p| (p.as_ptr(), p.len() as i32));
        // SAFETY: `data` is null with length 0 or points to `len` bytes, and
        // `out` has room for FRAME samples of each channel.
        let n = check(unsafe {
            sys::opus_decode_float(
                self.raw.as_ptr(),
                data,
                len,
                out.as_mut_ptr(),
                FRAME as c_int,
                c_int::from(fec),
            )
        })?;
        if n != FRAME {
            return Err(OpusError::NotOneFrame);
        }
        Ok(())
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: created by opus_decoder_create and freed only here.
        unsafe { sys::opus_decoder_destroy(self.raw.as_ptr()) }
    }
}

/// libopus decodes a 10 ms packet into half of `out` and fails on a 40 ms
/// one, yet FEC from either claims a whole 20 ms frame.
fn one_frame(packet: &[u8]) -> Result<&[u8], OpusError> {
    // SAFETY: `packet` points to `packet.len()` readable bytes.
    let n = unsafe {
        sys::opus_packet_get_nb_samples(packet.as_ptr(), packet.len() as i32, SAMPLE_RATE as i32)
    };
    if n != FRAME as c_int {
        return Err(OpusError::NotOneFrame);
    }
    Ok(packet)
}

/// Whether `packet` carries the frame before it as FEC.
pub(crate) fn has_fec(packet: &[u8]) -> bool {
    // libopus reads the first byte before it checks the length.
    // SAFETY: `packet` points to `packet.len()` readable bytes, at least one.
    !packet.is_empty()
        && unsafe { sys::opus_packet_has_lbrr(packet.as_ptr(), packet.len() as i32) == 1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Frame `i` of a 440 Hz sine.
    fn tone(i: usize) -> [f32; FRAME] {
        std::array::from_fn(|n| {
            let t = (i * FRAME + n) as f32 / SAMPLE_RATE as f32;
            0.5 * (2.0 * std::f32::consts::PI * 440.0 * t).sin()
        })
    }

    /// The packets of 2 s of recorded speech, and what they decode to.
    fn speech() -> (Vec<Vec<u8>>, Vec<[f32; FRAME]>) {
        let pcm = include_bytes!("../silero/fixture.pcm").as_chunks().0.iter();
        let pcm: Vec<f32> = pcm
            .map(|&s| f32::from(i16::from_le_bytes(s)) / 32768.0)
            .collect();
        let mut enc = Encoder::new(DEFAULT_BITRATE).unwrap();
        let mut dec = Decoder::new().unwrap();
        let (mut out, mut heard) = ([0u8; MAX_PACKET], [0.0; FRAME]);
        pcm.as_chunks::<FRAME>()
            .0
            .iter()
            .map(|frame| {
                let len = enc.encode(frame, &mut out).unwrap();
                dec.decode(&out[..len], &mut heard).unwrap();
                (out[..len].to_vec(), heard)
            })
            .unzip()
    }

    fn power(frame: &[f32; FRAME]) -> f32 {
        frame.iter().map(|s| s * s).sum::<f32>() / FRAME as f32
    }

    /// A decoder that heard `packets`.
    fn heard(packets: &[Vec<u8>]) -> Decoder {
        let mut dec = Decoder::new().unwrap();
        for packet in packets {
            dec.decode(packet, &mut [0.0; FRAME]).unwrap();
        }
        dec
    }

    /// In the middle of a word the listener still hears the voice in the
    /// fifth lost frame in a row, where `conceal` has long faded.
    #[test]
    fn concealed_speech_holds_the_voice_for_five_frames() {
        let (packets, truth) = speech();
        let (mut before, mut spoken, mut faded) = (0.0, 0.0, 0.0);
        let mut losses = 0;
        for at in (10..packets.len() - 5).filter(|&at| power(&truth[at - 1]) > 1e-3) {
            losses += 1;
            before += power(&truth[at - 1]);
            let mut out = [0.0; FRAME];
            let mut dec = heard(&packets[..at]);
            (0..5).for_each(|_| dec.conceal_speech(&mut out).unwrap());
            spoken += power(&out);
            let mut dec = heard(&packets[..at]);
            (0..5).for_each(|_| dec.conceal(&mut out).unwrap());
            faded += power(&out);
        }
        let db = |power: f32| 10.0 * (power / before).log10();
        assert!(losses > 20, "{losses} losses in speech");
        assert!(
            db(spoken) > db(faded) + 15.0,
            "spoken on at {:.1} dB, faded to {:.1} dB",
            db(spoken),
            db(faded)
        );
    }

    /// libopus conceals inside a decode when a packet holds no frame. A
    /// sender of such packets must not run the networks: their cost is only
    /// bounded where the caller asks for them.
    #[test]
    fn a_packet_without_a_frame_runs_no_network() {
        let (packets, truth) = speech();
        let at = (10..packets.len())
            .find(|&at| power(&truth[at - 1]) > 1e-3)
            .unwrap();
        let empty = &packets[at][..1];
        let mut out = [[0.0; FRAME]; 3];
        heard(&packets[..at]).decode(empty, &mut out[0]).unwrap();
        heard(&packets[..at]).conceal(&mut out[1]).unwrap();
        heard(&packets[..at]).conceal_speech(&mut out[2]).unwrap();
        assert!(out[0] == out[1], "not what `conceal` gives");
        assert!(out[0] != out[2], "what `conceal_speech` gives");
    }

    /// After a reset nothing of the speech before it is heard, not even
    /// from the networks' memory.
    #[test]
    fn decoder_reset_leaves_no_speech_to_conceal_with() {
        let (packets, _) = speech();
        let mut dec = heard(&packets[..60]);
        let mut out = [0.0; FRAME];
        (0..3).for_each(|_| dec.conceal_speech(&mut out).unwrap());
        assert!(power(&out) > 1e-6, "nothing to leave behind");
        dec.reset();
        let mut quiet = [0u8; MAX_PACKET];
        let len = Encoder::new(DEFAULT_BITRATE)
            .unwrap()
            .encode(&[0.0; FRAME], &mut quiet)
            .unwrap();
        for lost in 0..6 {
            dec.conceal_speech(&mut out).unwrap();
            assert!(power(&out) < 1e-9, "{lost} right after the reset");
        }
        dec.reset();
        dec.decode(&quiet[..len], &mut out).unwrap();
        for lost in 0..6 {
            dec.conceal_speech(&mut out).unwrap();
            assert!(power(&out) < 1e-9, "{lost} after silence: {}", power(&out));
        }
    }

    /// What a decoder conceals after a reset depends on the stream since
    /// then alone.
    #[test]
    fn decoder_reset_leaves_nothing_of_an_earlier_concealment() {
        let (packets, _) = speech();
        let after = |past: usize, since: usize| {
            let mut dec = heard(&packets[..past]);
            let mut out = [0.0; FRAME];
            (0..3).for_each(|_| dec.conceal_speech(&mut out).unwrap());
            dec.reset();
            for packet in &packets[60..60 + since] {
                dec.decode(packet, &mut out).unwrap();
            }
            dec.conceal_speech(&mut out).unwrap();
            out
        };
        for since in [1, 2, 5, 10] {
            assert!(after(30, since) == after(60, since), "{since} frames on");
        }
    }

    /// Run it with `cargo test --release -- --ignored --nocapture reset_cost`.
    #[test]
    #[ignore = "a measurement that asserts nothing"]
    fn reset_cost() {
        let (packets, _) = speech();
        let mut dec = heard(&packets[..60]);
        let mut took: Vec<_> = (0..2000)
            .map(|_| {
                dec.decode(&packets[60], &mut [0.0; FRAME]).unwrap();
                let at = std::time::Instant::now();
                dec.reset();
                at.elapsed()
            })
            .collect();
        took.sort();
        println!("reset: median {:?}, p99 {:?}", took[1000], took[1980]);
    }

    /// Each side of a share's sound comes out where it went in, at its
    /// level.
    #[test]
    fn a_share_keeps_its_sides_apart() {
        let mut enc = Encoder::share().unwrap();
        let mut dec = Decoder::share().unwrap();
        let (mut out, mut heard) = ([0u8; MAX_PACKET], [0.0; 2 * FRAME]);
        let half = Err(OpusError::NotOneFrame);
        assert_eq!(enc.encode(&tone(0), &mut out), half);
        let mut energy = [0.0; 3];
        for i in 0..20 {
            let left = tone(i);
            let pcm: Vec<f32> = left.iter().flat_map(|&l| [l, 0.0]).collect();
            let len = enc.encode(&pcm, &mut out).unwrap();
            assert!(len <= MAX_PACKET);
            let mono = &mut heard[..FRAME];
            assert_eq!(dec.decode(&out[..len], mono), Err(OpusError::NotOneFrame));
            dec.decode(&out[..len], &mut heard).unwrap();
            if i >= 10 {
                energy[0] += left.iter().map(|s| s * s).sum::<f32>();
                for frame in heard.as_chunks::<2>().0 {
                    energy[1] += frame[0] * frame[0];
                    energy[2] += frame[1] * frame[1];
                }
            }
        }
        let [left, right] = [1, 2].map(|i| (energy[i] / energy[0]).sqrt());
        assert!((0.9..1.1).contains(&left), "the left at {left}");
        assert!(right < 0.01, "the right at {right}");
    }

    #[test]
    fn an_empty_packet_carries_no_fec() {
        assert!(!has_fec(&[]));
    }

    /// A receiver can rebuild a lost frame only if the next packet carries it.
    #[test]
    fn packets_carry_fec_at_voice_bitrates() {
        for bitrate in [20_000, DEFAULT_BITRATE, 64_000] {
            let mut enc = Encoder::new(bitrate).unwrap();
            let mut out = [0u8; MAX_PACKET];
            let mut with_fec = 0;
            for i in 0..50 {
                let pcm = tone(i);
                let len = enc.encode(&pcm, &mut out).unwrap();
                with_fec += usize::from(has_fec(&out[..len]));
            }
            assert!(with_fec >= 45, "{bitrate} b/s: {with_fec} of 50 carry FEC");
        }
    }

    /// Resetting drops prior frame history (no FEC leak) while keeping FEC on.
    #[test]
    fn encoder_reset_clears_history_and_keeps_fec() {
        let mut enc = Encoder::new(DEFAULT_BITRATE).unwrap();
        let mut out = [0u8; MAX_PACKET];
        for i in 0..10 {
            let pcm = tone(i);
            enc.encode(&pcm, &mut out).unwrap();
        }
        enc.reset();
        let len = enc.encode(&[0.0; FRAME], &mut out).unwrap();
        let mut dec = Decoder::new().unwrap();
        let mut decoded = [0.0; FRAME];
        dec.decode(&out[..len], &mut decoded).unwrap();
        let peak = decoded.iter().fold(0.0_f32, |m, s| m.max(s.abs()));
        assert!(peak < 1e-4, "pre-reset audio leaked into decode: {peak}");
        let mut fec = [0.0; FRAME];
        dec.decode_fec(&out[..len], &mut fec).unwrap();
        let fec_peak = fec.iter().fold(0.0_f32, |m, s| m.max(s.abs()));
        assert!(
            fec_peak < 1e-4,
            "pre-reset audio leaked into FEC: {fec_peak}"
        );

        // Subsequent speech still carries FEC after reset.
        let mut with_fec = 0;
        for i in 0..30 {
            let pcm = tone(i);
            let len = enc.encode(&pcm, &mut out).unwrap();
            with_fec += usize::from(has_fec(&out[..len]));
        }
        assert!(with_fec >= 25, "FEC lost after reset: {with_fec}/30");
    }
}
