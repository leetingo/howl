use sonora::config::{AdaptiveDigital, GainController2};
use sonora::{AudioProcessing, Config, StreamConfig};

use crate::{FRAME, SAMPLE_RATE};

/// The 10 ms that AGC2 takes at a time.
const CHUNK: usize = SAMPLE_RATE as usize / 100;
/// The most the gain moves, in dB a second of speech. AGC2's own 6 leaves a
/// very quiet microphone hard to hear for long: speech at -55 dBFS came
/// within 3 dB of its final gain after 20.5 s, and after 6.5 s at 30. The
/// level it settles at, and how much it moves from then on, were the same,
/// as its estimate of the speech level moves far slower than either.
const CLIMB: f32 = 30.0;

/// Automatic gain control: WebRTC's AGC2 as Sonora ports it, its adaptive
/// digital gain and limiter. It raises speech toward about -24 dBFS by at
/// most `CLIMB`, only once its own voice detector hears speech, and
/// never lowers what is already louder. It raises the noise between words
/// to about -50 dBFS at most. Its limiter keeps peaks under full scale.
///
/// It starts at 0 dB rather than AGC2's 15, so a loud microphone does not
/// go out limited until the gain has come down.
pub struct Agc {
    apm: AudioProcessing,
}

impl Default for Agc {
    fn default() -> Self {
        let config = Config {
            gain_controller2: Some(GainController2 {
                adaptive_digital: Some(AdaptiveDigital {
                    initial_gain_db: 0.0,
                    max_gain_change_db_per_second: CLIMB,
                    ..AdaptiveDigital::default()
                }),
                ..GainController2::default()
            }),
            ..Config::default()
        };
        let mono = StreamConfig::new(SAMPLE_RATE, 1);
        Self {
            apm: AudioProcessing::builder()
                .config(config)
                .capture_config(mono)
                .build(),
        }
    }
}

impl Agc {
    /// Levels `frame` in place, with no delay: AGC2 runs on the full band,
    /// which Sonora does not split. Allocates nothing.
    pub fn process(&mut self, frame: &mut [f32; FRAME]) {
        for chunk in frame.as_chunks_mut::<CHUNK>().0 {
            let input = *chunk;
            // Fails only for a stream shape other than the one built.
            let _ = self.apm.process_capture_f32(&[&input], &mut [chunk]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gate::level;

    /// 2 s of recorded speech with a pause, 8 times: `silero/export.py
    /// fixture`.
    fn speech() -> Vec<f32> {
        let pcm = include_bytes!("../silero/fixture.pcm").as_chunks().0.iter();
        let once: Vec<f32> = pcm
            .map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0)
            .collect();
        once.repeat(8)
    }

    fn noise(len: usize, db: f32) -> Vec<f32> {
        let mut state = 0x2545_f491_u32;
        let noise: Vec<f32> = (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state as f32 / u32::MAX as f32 - 0.5
            })
            .collect();
        scaled(&noise, db - level(&noise))
    }

    fn scaled(samples: &[f32], db: f32) -> Vec<f32> {
        let gain = 10_f32.powf(db / 20.0);
        samples.iter().map(|s| s * gain).collect()
    }

    fn frames(samples: &[f32]) -> impl Iterator<Item = &[f32; FRAME]> {
        samples.as_chunks::<FRAME>().0.iter()
    }

    /// The level of `samples` over the frames in which `talk` speaks: those
    /// within 30 dB of its loudest. `talk` is the speech alone.
    fn speech_level(samples: &[f32], talk: &[f32]) -> f32 {
        let top = frames(talk).map(|f| level(f)).fold(f32::MIN, f32::max);
        let spoken = frames(talk).zip(frames(samples));
        let spoken: Vec<f32> = spoken
            .filter(|(t, _)| level(&t[..]) > top - 30.0)
            .flat_map(|(_, f)| *f)
            .collect();
        level(&spoken)
    }

    /// `speech` turned to the level `db`.
    fn at(speech: &[f32], db: f32) -> Vec<f32> {
        scaled(speech, db - speech_level(speech, speech))
    }

    fn agc(input: &[f32]) -> Vec<f32> {
        let mut agc = Agc::default();
        let mut out = input.to_vec();
        for frame in out.as_chunks_mut::<FRAME>().0 {
            agc.process(frame);
        }
        out
    }

    fn peak(samples: &[f32]) -> f32 {
        samples.iter().fold(0.0, |m, s| m.max(s.abs()))
    }

    /// The second half of `samples`, by when AGC2 has adapted.
    fn late(samples: &[f32]) -> &[f32] {
        &samples[samples.len() / 2..]
    }

    /// Speech at -40 and -30 dBFS comes up to about -24 dBFS within the
    /// 16 s. Speech at -20 dBFS stays as it is.
    #[test]
    fn quiet_speech_rises_toward_the_target() {
        let talk = speech();
        for (db, after) in [
            (-40.0, -27.0..=-21.0),
            (-30.0, -27.0..=-21.0),
            (-20.0, -20.5..=-19.5),
        ] {
            let input = at(&talk, db);
            let out = agc(&input);
            let level = speech_level(late(&out), late(&talk));
            println!("speech {db} dBFS: {level:.1} dBFS after 8 s");
            assert!(after.contains(&level), "{db}: {level}");
        }
    }

    /// Speech at -50 dBFS, some 26 dB under the target, is within 6 dB of it
    /// after 6 s.
    #[test]
    fn very_quiet_speech_is_loud_enough_within_seconds() {
        let talk = speech();
        let out = agc(&at(&talk, -50.0));
        let from = 6 * SAMPLE_RATE as usize;
        let level = speech_level(&out[from..], &talk[from..]);
        println!("speech -50 dBFS: {level:.1} dBFS from 6 s on");
        assert!(level > -30.0, "{level}");
    }

    /// Speech that peaks just under full scale is not raised, and speech
    /// that clips goes out under full scale.
    #[test]
    fn loud_speech_does_not_clip() {
        let talk = speech();
        let loud = scaled(&talk, -0.1 - 20.0 * peak(&talk).log10());
        let out = agc(&loud);
        let (before, after) = (speech_level(&loud, &talk), speech_level(&out, &talk));
        println!(
            "peak -0.1 dBFS: {before:.1} -> {after:.1} dBFS, peak {:.3} -> {:.3}",
            peak(&loud),
            peak(&out)
        );
        assert!(peak(&out) <= 1.0 && (after - before).abs() < 0.5);
        let clipping = at(&talk, -10.0);
        let out = agc(&clipping);
        println!("-10 dBFS: peak {:.3} -> {:.3}", peak(&clipping), peak(&out));
        assert!(peak(&clipping) > 1.0 && peak(&out) <= 1.0);
    }

    /// Without speech the gain stays at 0 dB, so silence and steady noise
    /// go out as they came, with no delay.
    #[test]
    fn noise_alone_is_not_raised() {
        for db in [-80.0, -60.0, -50.0, -40.0] {
            let mut input = noise(10 * SAMPLE_RATE as usize, db);
            input[SAMPLE_RATE as usize] = 0.5;
            let out = agc(&input);
            let (before, after) = (level(&input), level(&out));
            println!("noise {db} dBFS and a click: {before:.2} -> {after:.2} dBFS");
            assert!((after - before).abs() < 0.1, "{db}: {after}");
            let click = (0..out.len()).max_by(|&a, &b| out[a].abs().total_cmp(&out[b].abs()));
            assert_eq!(click, Some(SAMPLE_RATE as usize), "{db}");
        }
        assert_eq!(peak(&agc(&[0.0; 2 * FRAME])), 0.0);
    }

    /// Quiet speech in noise comes up only as far as keeps the noise
    /// between its words near -50 dBFS, AGC2's bound for steady noise:
    /// under -48.5 dBFS, as the pauses also hold the ends of words. A frame
    /// of it stays under -47 dBFS.
    #[test]
    fn noise_between_words_stays_near_minus_50_dbfs() {
        let talk = speech();
        let top = frames(&talk).map(|f| level(f)).fold(f32::MIN, f32::max);
        for (speech_db, noise_db) in [(-40.0, -70.0), (-40.0, -60.0), (-30.0, -55.0)] {
            let quiet = noise(talk.len(), noise_db);
            let voice = at(&talk, speech_db);
            let input: Vec<f32> = voice.iter().zip(&quiet).map(|(a, b)| a + b).collect();
            let out = agc(&input);
            let paused = frames(late(&talk)).zip(frames(late(&out)));
            let pauses: Vec<&[f32; FRAME]> = paused
                .filter(|(t, _)| level(&t[..]) < top - 35.0)
                .map(|(_, o)| o)
                .collect();
            let loudest = pauses
                .iter()
                .map(|f| level(&f[..]))
                .fold(f32::MIN, f32::max);
            let all: Vec<f32> = pauses.iter().flat_map(|f| **f).collect();
            let spoken = speech_level(late(&out), late(&talk));
            println!(
                "speech {speech_db}, noise {noise_db} dBFS: speech {spoken:.1}, {} pause frames {:.1}, loudest {loudest:.1} dBFS",
                pauses.len(),
                level(&all),
            );
            assert!(pauses.len() > 50 && level(&all) < -48.5, "{}", level(&all));
            assert!(loudest < -47.0, "{loudest}");
            assert!(spoken > speech_db + 5.0, "{spoken}");
        }
    }
}
