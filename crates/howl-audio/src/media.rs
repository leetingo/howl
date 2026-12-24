use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{
    AtomicBool, AtomicI8, AtomicU8, AtomicU32, AtomicU64,
    Ordering::{AcqRel, Acquire, Relaxed, Release},
};
use std::time::{Duration, Instant};
use std::{array, iter, mem};

use rtrb::{Consumer, Producer, RingBuffer};

use crate::agc::Agc;
use crate::gate::{LEVEL_FLOOR, MicLevel, PreRoll, Step, Threshold, level};
use crate::loopback::Loopback;
use crate::{
    Cue, DEFAULT_BITRATE, Decoder, Denoiser, Encoder, FRAME, Gate, MAX_PACKET, Mixer, OpusError,
    Pace, SAMPLE_RATE, Stereo, Track, Vad, mono,
};

/// Longer than a Track keeps a stream without packets, so a track is never
/// freed in the middle of a stream.
const RELEASE: u64 = SAMPLE_RATE as u64;
/// A callback of up to 40 ms takes two packets from each speaker: this holds
/// that for 64 tracks twice over. At 1.2 KB a message, it costs 300 KB.
const INBOX: usize = 256;
/// 320 ms of voice; a packet the network side leaves longer is too late.
const OUTBOX: usize = 16;
/// A callback or a collect that comes this long after the last one ends a
/// stall, as when the system sleeps: what was queued before it is stale.
/// Longer than any device period, 45 ms on the Android emulator.
const STALL: Duration = Duration::from_millis(250);
/// +10 dB, the top of the listener's range of -30 to +10 dB. The core
/// passes 10^(dB / 20), so -30 dB is about 0.0316, and its mute is 0.
pub const MAX_GAIN: f32 = 3.162_277_7;
/// Speakers decoded at once; a new one past these is not heard until one
/// goes quiet. A track costs the audio thread about 14 us per 20 ms in a
/// release build on the dev Mac, so 64 take 0.89 ms, 4 % of the time, and
/// a few servers connected at once, each at the cap, still fit.
const TRACKS: usize = 64;
/// Tracks that may conceal a lost frame with `Decoder::conceal_speech` in one
/// tick; the rest use `Decoder::conceal`. In a release build on the dev Mac
/// the first frame of a loss takes 0.42 ms and each later one 0.1 ms. A loss
/// on the listener's own link hits every speaker at once, and 64 took 27 ms,
/// more than the tick has. With 4, a tick of 64 tracks took 2.6 ms at most,
/// and 10 ms on that Mac's efficiency cores.
const NEURAL_TRACKS: usize = 4;
/// Samples a callback must play for each of those tracks: 3.3 ms, as the one
/// callback that starts a frame pays for all of it. A shorter one conceals
/// without the networks, and the 10 ms of Windows allow 3.
const NEURAL_PERIOD: usize = 160;
/// Frames that still go out after the talk key comes up, 200 ms, so the
/// end of the last word goes too.
const TAIL: u32 = 10;
/// The meter falls 30 dB a second, slow enough to read.
const METER_FALL: f32 = 0.6;
/// `Shared::threshold` for `Threshold::Auto`, below every level.
const AUTO: i8 = i8::MIN;

/// Who decides whether a captured frame goes out, as the talk switch was
/// when the microphone captured it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Talk {
    /// Voice activation: the audio thread's `Gate` stepped on the frame.
    Voice(Step),
    /// The talk key is down, or its release's tail runs: the frame goes.
    Held,
    /// The talk key is up: the frame stays.
    Idle,
}

/// `Shared::talk`, as `TalkSwitch::set` takes it.
const BY_VOICE: u8 = 0;
const KEY_UP: u8 = 1;
const KEY_DOWN: u8 = 2;

/// A device that starts later than this after a cue was asked plays none
/// of it: it marked something long past. Longer than a device takes to
/// open, so the cue of joining plays once the device runs.
pub const CUE_LATE: Duration = Duration::from_secs(1);
/// 5 ms, over which a cue that another takes the place of fades out, so
/// the change makes no click.
const CUE_FADE: usize = SAMPLE_RATE as usize / 200;

/// Fixed-size, so a lock-free queue carries it to and from the callback.
struct Packet {
    /// Capture epoch (outbox) or playback epoch (inbox) when this packet was
    /// built; packets from an older epoch are discarded.
    epoch: u64,
    frame: u32,
    talk: Talk,
    len: usize,
    data: [u8; MAX_PACKET],
}

impl Packet {
    fn new(epoch: u64, frame: u32, bytes: &[u8]) -> Option<Self> {
        let mut data = [0; MAX_PACKET];
        data.get_mut(..bytes.len())?.copy_from_slice(bytes);
        (!bytes.is_empty()).then_some(Self {
            epoch,
            frame,
            talk: Talk::Idle,
            len: bytes.len(),
            data,
        })
    }

    fn bytes(&self) -> &[u8] {
        &self.data[..self.len]
    }
}

struct Voice {
    speaker: u32,
    /// Its gain in `Shared::gains`.
    slot: usize,
    track: Track,
    frame: [Stereo; FRAME],
}

/// Boxed, so a swap moves pointers.
type Voices = Vec<Box<Voice>>;

/// One queue for both, so a new speaker's track arrives before its packets.
#[expect(
    clippy::large_enum_variant,
    reason = "a boxed packet would be freed on the audio thread"
)]
enum Msg {
    Packet(u32, Packet, Pace),
    /// The speaker set changed. The audio thread moves the voices it keeps
    /// into this list, which the Port sized for them, and hands the old list
    /// back with the released voice still in it: it frees nothing itself.
    Swap(Voices, Option<u32>),
    /// A new AGC, which the audio thread keeps for the next microphone.
    Agc(Box<Agc>),
}

struct Shared {
    muted: AtomicBool,
    deafened: AtomicBool,
    /// Whether the microphone's frames go out denoised.
    denoise: AtomicBool,
    /// The voice's Opus bitrate, which the Port stores and the audio
    /// thread applies at the next frame.
    bitrate: AtomicU32,
    /// `BY_VOICE`, `KEY_UP` or `KEY_DOWN`.
    talk: AtomicU8,
    /// The `Threshold::Level` in dBFS, or `AUTO`.
    threshold: AtomicI8,
    /// A meter reads the microphone, so it is rated while muted too.
    metering: AtomicBool,
    /// 试音: the output plays the microphone's frames as they would go out.
    loopback: AtomicBool,
    /// `MicLevel::db` and `open`, which the audio thread stores every
    /// other frame, 25 times a second.
    level: AtomicI8,
    open: AtomicBool,
    capture: Boundary,
    /// Bumped whenever playback stops (device failure, close, or a stall)
    /// so stale queued playback is discarded before audio resumes.
    playback_epoch: AtomicU64,
    /// The samples the audio thread has played, by which the Port times
    /// releases.
    played: AtomicU64,
    /// Each voice's gain as the bits of an f32, by its slot. The Port
    /// stores it directly, so a change needs no message that a full inbox
    /// could drop.
    gains: [AtomicU32; TRACKS],
    /// The cue asked last and not yet taken, 0 for none: its place in
    /// `Cue::ALL` plus one, below the ms after `born` it was asked at.
    cue: AtomicU64,
    born: Instant,
}

/// Builds the two halves of one call's media.
pub fn media() -> Result<(Media, Port), OpusError> {
    let (inbox, packets) = RingBuffer::new(INBOX);
    let (encoded, outbox) = RingBuffer::new(OUTBOX);
    // A list the Port has not taken back belongs to a swap that added or
    // released a voice, and that voice's slot stays taken until the list
    // with it comes back. So each slot has at most one add and one release
    // out, and the audio thread never drops a list.
    let (spent, returns) = RingBuffer::new(2 * TRACKS);
    // The audio thread hands back one AGC for each spare it got, and it
    // holds one spare at most.
    let (worn, worn_out) = RingBuffer::new(1);
    let shared = Arc::new(Shared {
        muted: AtomicBool::new(false),
        deafened: AtomicBool::new(false),
        denoise: AtomicBool::new(false),
        bitrate: AtomicU32::new(DEFAULT_BITRATE as u32),
        talk: AtomicU8::new(BY_VOICE),
        threshold: AtomicI8::new(AUTO),
        metering: AtomicBool::new(false),
        loopback: AtomicBool::new(false),
        level: AtomicI8::new(LEVEL_FLOOR),
        open: AtomicBool::new(false),
        capture: Boundary::default(),
        playback_epoch: AtomicU64::new(0),
        played: AtomicU64::new(0),
        gains: array::from_fn(|_| AtomicU32::new(0)),
        cue: AtomicU64::new(0),
        born: Instant::now(),
    });
    let media = Media {
        encoder: Encoder::new(DEFAULT_BITRATE)?,
        bitrate: DEFAULT_BITRATE as u32,
        denoiser: Denoiser::new(),
        vad: Vad::new(),
        agc: Box::new(Agc::new()),
        spare: Some(Box::new(Agc::new())),
        unit: 0,
        worn,
        leveled: false,
        looping: false,
        decoder: Decoder::new()?,
        held: PreRoll::new(),
        heard: Loopback::new(),
        captured: [0.0; FRAME],
        filled: 0,
        skipped_samples: 0,
        frame: 0,
        capture_epoch: 0,
        playback_epoch: 0,
        key_down: false,
        tail: 0,
        gate: Gate::new(),
        meter: f32::from(LEVEL_FLOOR),
        stalled: false,
        ended: None,
        voices: Vec::new(),
        mixer: Mixer::default(),
        mixed: [[0.0; 2]; FRAME],
        cursor: FRAME,
        cue: None,
        fading: None,
        played: 0,
        inbox: packets,
        outbox: encoded,
        returns: spent,
        shared: shared.clone(),
    };
    let port = Port {
        inbox,
        outbox,
        returns,
        worn: worn_out,
        owed: false,
        held: PreRoll::new(),
        held_epoch: shared.capture.epoch(),
        shared,
        speakers: HashMap::new(),
        free: (0..TRACKS).collect(),
        collected: None,
    };
    Ok((media, port))
}

/// The audio-thread half. All it holds is allocated before it gets it, and
/// what it lets go goes back to the Port to be freed, so `process` allocates
/// and frees nothing, takes no lock and makes no system call. Its thread
/// needs the stack `Denoiser` needs.
pub struct Media {
    encoder: Encoder,
    /// The bitrate `encoder` runs at.
    bitrate: u32,
    denoiser: Denoiser,
    vad: Vad,
    /// Levels what goes out unless the platform did. Not reset at a
    /// crossing, so each mute and press of the talk key keeps the gain it
    /// learned. A new microphone gets `spare`, which has learned nothing.
    agc: Box<Agc>,
    /// Built by the Port, as building one allocates.
    spare: Option<Box<Agc>>,
    /// `Mic::unit` as of the last call.
    unit: u64,
    /// Where `agc` goes once `spare` takes its place, for the Port to free.
    worn: Producer<Box<Agc>>,
    /// `Mic::leveled` of the samples in `captured`.
    leveled: bool,
    /// `Shared::loopback` as of this call.
    looping: bool,
    /// Decodes what `encoder` made, so 试音 plays the codec's sound too.
    decoder: Decoder,
    /// The decoded frames the voice gate holds, which 试音 plays when it
    /// opens, as the Port sends them.
    held: PreRoll<[f32; FRAME]>,
    heard: Loopback,
    captured: [f32; FRAME],
    filled: usize,
    /// Remainder samples skipped while muted or stalled, so `frame` advances
    /// with wall-time sample count without running RNNoise or Opus.
    skipped_samples: usize,
    /// Counts 20 ms of input, whether or not a packet goes out.
    frame: u32,
    capture_epoch: u64,
    playback_epoch: u64,
    /// The talk key was down at the last frame.
    key_down: bool,
    /// Frames the talk key's release still sends.
    tail: u32,
    /// Decides here, so the meter shows what the Port's pre-roll then
    /// does.
    gate: Gate,
    /// The meter's level in dBFS.
    meter: f32,
    stalled: bool,
    /// When the last call returned.
    ended: Option<Instant>,
    voices: Voices,
    mixer: Mixer,
    mixed: [Stereo; FRAME],
    cursor: usize,
    cue: Option<Playing>,
    /// The cue the one playing took the place of, fading out.
    fading: Option<Playing>,
    played: u64,
    inbox: Consumer<Msg>,
    outbox: Producer<Packet>,
    returns: Producer<Voices>,
    shared: Arc<Shared>,
}

/// A cue as it plays.
#[derive(Clone, Copy)]
struct Playing {
    cue: Cue,
    /// Its next sample.
    next: usize,
    /// When it was asked, in ms after `Shared::born`.
    asked: u64,
}

impl Playing {
    fn done(&self) -> bool {
        self.next >= self.cue.samples()
    }

    fn take(&mut self) -> f32 {
        self.next += 1;
        self.cue.sample(self.next - 1)
    }
}

/// Takes only what `queue` holds now: the other side may refill it faster
/// than the loop empties it.
fn drain<T>(queue: &mut Consumer<T>) -> impl Iterator<Item = T> + '_ {
    let held = queue.slots();
    iter::from_fn(|| queue.pop().ok()).take(held)
}

impl Media {
    /// `input` and `output` may have any length, and the encoding and
    /// mixing grow with them. One call takes only the messages queued when
    /// it begins, at most 256 packets and speaker changes, even while the
    /// Port keeps sending. Each walks the voice list once, so that work is
    /// bounded by 256 times 64 voices.
    ///
    /// `mic` says what `input` is, as the Duplex gives it: a crossing after
    /// the Duplex read its epoch counts from the next call, as it does for
    /// the Duplex.
    ///
    /// `own`, where the Duplex gives it, is as long as `output` and silent:
    /// this adds to it the part of each side of `output` that is the user's
    /// own voice in 试音, which a canceller must not take for echo.
    pub fn process(
        &mut self,
        input: &[f32],
        mic: Mic,
        output: &mut [Stereo],
        mut own: Option<&mut [f32]>,
    ) {
        // From the last call's end, so a slow call is no stall.
        if self.ended.is_some_and(|at| at.elapsed() >= STALL) {
            self.shared.playback_epoch.fetch_add(1, AcqRel);
            self.shared.capture.cross();
            // What is left of a cue marked something long past.
            if self.cue.is_some_and(|p| self.late(p.asked)) {
                (self.cue, self.fading) = (None, None);
            }
        }
        // Before the inbox: `input` was captured before this call began, so
        // an unmute or reset that lands during the call must not send it.
        let muted = self.shared.muted.load(Acquire);
        let playback_epoch = self.shared.playback_epoch.load(Acquire);
        let deafened = self.shared.deafened.load(Relaxed);
        let looping = self.shared.loopback.load(Relaxed);
        if looping != self.looping {
            self.looping = looping;
            self.held.clear();
            self.heard.clear();
            self.decoder.reset();
        }
        let asked = self.shared.cue.swap(0, Acquire);
        if asked != 0 {
            self.start_cue(asked);
        }

        if playback_epoch != self.playback_epoch {
            self.playback_epoch = playback_epoch;
            for voice in &mut self.voices {
                voice.track.reset();
                voice.frame.fill([0.0; 2]);
            }
            self.mixer.reset();
            // The next sample mixes a frame anew.
            self.cursor = FRAME;
        }

        for msg in drain(&mut self.inbox) {
            match msg {
                Msg::Packet(speaker, packet, pace) => {
                    if packet.epoch == self.playback_epoch
                        && let Some(voice) = self.voices.iter_mut().find(|v| v.speaker == speaker)
                    {
                        voice.track.set_pace(pace);
                        voice.track.push(self.played, packet.frame, packet.bytes());
                    }
                }
                Msg::Swap(voices, release) => {
                    let mut old = mem::replace(&mut self.voices, voices);
                    let kept = old.extract_if(.., |v| Some(v.speaker) != release);
                    self.voices.extend(kept);
                    let _ = self.returns.push(old);
                }
                // The Port sends one only for an AGC handed back, which
                // took the last spare.
                Msg::Agc(agc) => self.spare = Some(agc),
            }
        }

        if mic.epoch != self.capture_epoch {
            self.capture_epoch = mic.epoch;
            self.reset_capture();
        }
        // A gain learned on another microphone would raise this one's
        // noise until speech on this one taught a new gain.
        if mic.unit != self.unit {
            self.unit = mic.unit;
            if let Some(spare) = self.spare.take() {
                let worn = mem::replace(&mut self.agc, spare);
                // The queue is empty while a spare is here.
                let _ = self.worn.push(worn);
            }
        }
        // Only a crossing changes it, and the crossing dropped the half
        // frame.
        self.leveled = mic.leveled;
        // Each mute and the overflow crossed the boundary, so nothing is
        // left to reset when capture resumes.
        let metering = self.shared.metering.load(Relaxed);
        if (muted && !metering && !looping) || (self.stalled && self.outbox.is_full()) {
            self.skip_input(input.len());
        } else {
            self.stalled = false;
            if self.skipped_samples > 0 {
                // Advance past any partial muted/stalled frame so post-boundary
                // sequence numbers never appear late to a receiver's jitter buffer.
                self.skipped_samples = 0;
                self.frame = self.frame.wrapping_add(1);
            }
            for (i, &sample) in input.iter().enumerate() {
                if self.stalled {
                    self.skip_input(input.len() - i);
                    break;
                }
                // libopus mutes a whole frame for one non-finite sample.
                self.captured[self.filled] = if sample.is_finite() { sample } else { 0.0 };
                self.filled += 1;
                if self.filled == FRAME {
                    self.filled = 0;
                    self.send(!muted);
                }
            }
        }

        let len = output.len() as u64;
        self.heard.begin(output.len());
        let neural = (output.len() / NEURAL_PERIOD).min(NEURAL_TRACKS);
        for (i, sample) in output.iter_mut().enumerate() {
            if self.cursor == FRAME {
                self.tick(neural);
            }
            let [left, right] = if deafened {
                [0.0; 2]
            } else {
                self.mixed[self.cursor]
            };
            // A cue adds to the voice before the limit, so a loud voice
            // with a cue over it turns down rather than clips. The user's
            // own voice plays deafened too: they asked for it.
            let cue = self.next_cue();
            let mine = self.heard.next();
            let sum = [left + cue + mine, right + cue + mine];
            let sum = if mic.mix { [mono(sum); 2] } else { sum };
            *sample = self.mixer.limit(sum);
            if let Some(own) = own.as_mut().and_then(|own| own.get_mut(i)) {
                *own += mine * self.mixer.gain();
            }
            self.cursor += 1;
        }
        // Only once it is played: the Port frees a track by this clock.
        self.played += len;
        self.shared.played.store(self.played, Relaxed);
        self.ended = Some(Instant::now());
    }

    fn start_cue(&mut self, asked: u64) {
        let Some(&cue) = ((asked & 0xff) as usize)
            .checked_sub(1)
            .and_then(|i| Cue::ALL.get(i))
        else {
            return;
        };
        let new = Playing {
            cue,
            next: 0,
            asked: asked >> 8,
        };
        if self.late(new.asked) {
            return;
        }
        match self.cue {
            Some(p) if p.cue == cue && !p.done() => {}
            Some(p) if !p.done() => {
                self.fading = Some(p);
                self.cue = Some(new);
            }
            _ => self.cue = Some(new),
        }
    }

    /// Whether a cue asked `asked` ms after `Shared::born` marked
    /// something long past.
    fn late(&self, asked: u64) -> bool {
        let at = Duration::from_millis(asked);
        self.shared.born.elapsed().saturating_sub(at) >= CUE_LATE
    }

    fn next_cue(&mut self) -> f32 {
        let mut sum = 0.0;
        if let Some(p) = &mut self.cue {
            if p.done() {
                self.cue = None;
            } else {
                sum += p.take();
            }
        }
        if let Some(p) = &mut self.fading {
            let into = self.cue.map_or(CUE_FADE, |c| c.next);
            if p.done() || into >= CUE_FADE {
                self.fading = None;
            } else {
                sum += p.take() * (1.0 - into as f32 / CUE_FADE as f32);
            }
        }
        sum
    }

    fn reset_capture(&mut self) {
        if self.filled > 0 {
            self.skipped_samples += self.filled;
            self.filled = 0;
        }
        self.captured.fill(0.0);
        self.encoder.reset();
        self.decoder.reset();
        self.held.clear();
        self.denoiser.reset();
        self.vad.reset();
        self.gate.close();
        // A release before a boundary is no reason to send after it.
        self.key_down = false;
        self.tail = 0;
    }

    fn skip_input(&mut self, samples: usize) {
        self.skipped_samples += samples;
        let frames = self.skipped_samples / FRAME;
        self.skipped_samples %= FRAME;
        self.frame = self.frame.wrapping_add(frames as u32);
    }

    /// Rates the frame and, `sending` or looping, encodes it: muted, only a
    /// meter or 试音 reads it. With the talk key up, only 试音 needs the
    /// packet.
    fn send(&mut self, sending: bool) {
        let mut clean = self.captured;
        // Rated also when the frame goes out as captured: the rating decides
        // whether it goes out at all.
        let voice = self.denoiser.process(&mut clean);
        let level = level(&clean);
        let talk = self.talk(voice, level);
        self.show(level, talk);
        if !sending && !self.looping {
            self.frame = self.frame.wrapping_add(1);
            return;
        }
        let mut pcm = match self.shared.denoise.load(Relaxed) {
            true => {
                self.denoiser.restore(&mut clean);
                clean
            }
            false => self.captured,
        };
        // After the gate, which rates the frame as its constants were
        // measured, and after noise suppression where it runs, as WebRTC
        // orders them.
        if !self.leveled {
            self.agc.process(&mut pcm);
        }
        // The AGC heard the frame all the same, so a talk starts at the gain
        // learned since the last one.
        if talk == Talk::Idle && !self.looping {
            self.frame = self.frame.wrapping_add(1);
            return;
        }
        let bitrate = self.shared.bitrate.load(Relaxed);
        if bitrate != self.bitrate && self.encoder.set_bitrate(bitrate as i32).is_ok() {
            self.bitrate = bitrate;
        }
        let mut packet = Packet {
            epoch: self.capture_epoch,
            frame: self.frame,
            talk,
            len: 0,
            data: [0; MAX_PACKET],
        };
        let encoded = self.encoder.encode(&pcm, &mut packet.data);
        if self.looping {
            self.hear(encoded.as_ref().ok().map(|&len| &packet.data[..len]), talk);
        }
        if let (true, Ok(len)) = (sending, encoded) {
            packet.len = len;
            if self.outbox.push(packet).is_err() {
                // Outbox overflow: the network side stalled. Crossing the
                // boundary makes Port::collect drop the stale backlog
                // instead of sending late packets.
                self.stalled = true;
                self.shared.capture.cross();
                self.capture_epoch = self.shared.capture.epoch();
                self.reset_capture();
            }
        }
        self.frame = self.frame.wrapping_add(1);
    }

    /// Hands 试音 the frame as a receiver would play it. The voice gate
    /// holds it as the Port does, and when the gate opens the pre-roll
    /// plays before the opening frame. So the frames that follow play up
    /// to `PRE_ROLL` frames later, until the loopback runs dry. A receiver
    /// catches up within the first words; here nothing does.
    fn hear(&mut self, packet: Option<&[u8]>, talk: Talk) {
        let mut frame = [0.0; FRAME];
        // Every frame, so the decoder follows the encoder.
        let decoded = match packet {
            Some(packet) => self.decoder.decode(packet, &mut frame),
            None => self.decoder.conceal(&mut frame),
        };
        if decoded.is_err() {
            frame.fill(0.0);
        }
        let heard = &mut self.heard;
        match talk {
            Talk::Voice(step) => self.held.take(frame, step, |frame| heard.push(&frame)),
            Talk::Held | Talk::Idle => {
                self.held.clear();
                heard.push(&frame);
            }
        }
    }

    /// Every other frame, so a meter's reader gets 25 a second.
    fn show(&mut self, level: f32, talk: Talk) {
        self.meter = level.max(self.meter - METER_FALL);
        if self.frame.is_multiple_of(2) {
            let db = self.meter.clamp(f32::from(LEVEL_FLOOR), 0.0).round() as i8;
            self.shared.level.store(db, Relaxed);
            let open = matches!(talk, Talk::Voice(Step::Open | Step::Pass));
            self.shared.open.store(open, Relaxed);
        }
    }

    /// Only a real release starts the tail: a press ends it, and switching
    /// to the key, or a boundary, starts none. `voice` is RNNoise's rating
    /// and `level` the denoised level.
    fn talk(&mut self, voice: f32, level: f32) -> Talk {
        match self.shared.talk.load(Acquire) {
            KEY_DOWN => {
                self.gate.close();
                self.key_down = true;
                Talk::Held
            }
            KEY_UP => {
                self.gate.close();
                if mem::take(&mut self.key_down) {
                    self.tail = TAIL;
                }
                match self.tail.checked_sub(1) {
                    Some(left) => {
                        self.tail = left;
                        Talk::Held
                    }
                    None => Talk::Idle,
                }
            }
            _ => {
                self.key_down = false;
                self.tail = 0;
                // Only the gate reads Silero. A switch to or from the key
                // crosses the capture boundary, which resets it, so the
                // gate starts on a fresh one. On the captured frame, as
                // the gate's constants were measured.
                let silero = self.vad.process(&self.captured);
                let threshold = match self.shared.threshold.load(Relaxed) {
                    AUTO => Threshold::Auto,
                    db => Threshold::Level(db),
                };
                Talk::Voice(self.gate.step(threshold.hears(voice, silero, level)))
            }
        }
    }

    /// Mixes the next frame, with up to `neural` tracks on the networks.
    fn tick(&mut self, mut neural: usize) {
        // A track with no stream renders silence, so every track is mixed.
        // Deafened, the tracks still play out what arrives, so sound comes
        // back with the talk as it is then, not with what queued up.
        for voice in &mut self.voices {
            let gain = f32::from_bits(self.shared.gains[voice.slot].load(Relaxed));
            // One the listener muted takes no place from one they hear.
            let neural = if gain == 0.0 { &mut 0 } else { &mut neural };
            voice.track.render_within(&mut voice.frame, neural);
            let samples = voice.frame.as_flattened_mut();
            samples.iter_mut().for_each(|s| *s *= gain);
        }
        Mixer::sum(self.voices.iter().map(|v| &v.frame), &mut self.mixed);
        self.cursor = 0;
    }
}

#[derive(Clone)]
pub struct Mute(Arc<Shared>);

impl Mute {
    /// Takes effect at the next callback, which reads it before it takes
    /// its input. Every transition crosses the capture boundary.
    pub fn set(&self, muted: bool) {
        if self.0.muted.swap(muted, AcqRel) != muted {
            self.0.capture.cross();
        }
    }
}

/// The call's push-to-talk switch, shared as `Mute` is.
#[derive(Clone)]
pub struct TalkSwitch(Arc<Shared>);

impl TalkSwitch {
    /// `None`: the voice gate decides. `Some(down)`: the talk key decides,
    /// down or up. Each frame reads it as the microphone captures it.
    /// Every change but a release crosses the capture boundary, so a press
    /// sends nothing captured before it, not even through the encoder's
    /// history, and a new mode sends nothing queued in the old one. A
    /// release keeps what was captured: its tail sends it.
    pub fn set(&self, key: Option<bool>) {
        let talk = match key {
            None => BY_VOICE,
            Some(false) => KEY_UP,
            Some(true) => KEY_DOWN,
        };
        let was = self.0.talk.swap(talk, AcqRel);
        if was != talk && (was, talk) != (KEY_DOWN, KEY_UP) {
            self.0.capture.cross();
        }
    }
}

/// 试音's stop, shared as `Mute` is, so the thread that hears of a new
/// output stops the user's voice there before anyone decides whether it
/// may play on.
#[derive(Clone)]
pub struct LoopbackStop(Arc<Shared>);

impl LoopbackStop {
    /// From the next callback on; only `Port::set_loopback` starts it
    /// again.
    pub fn stop(&self) {
        self.0.loopback.store(false, Relaxed);
    }
}

/// One call's capture boundary, which every layer reads, so nothing
/// captured before it goes out after it: `Media` drops its half frame and
/// resets the encoder, denoiser and VAD, `Port::collect` drops older packets,
/// and a Duplex drops the microphone samples it buffered. Mute, a change of
/// server or channel, an outbox overflow, a stall, each new device unit, a
/// press of the talk key and a switch between the voice gate and the key
/// cross it.
/// Any thread may cross it, without a lock.
#[derive(Clone, Default)]
pub struct Boundary(Arc<AtomicU64>);

impl Boundary {
    pub fn cross(&self) {
        self.0.fetch_add(1, AcqRel);
    }

    /// Counts the crossings.
    pub fn epoch(&self) -> u64 {
        self.0.load(Acquire)
    }
}

/// What the Duplex says of a period: what its microphone samples are, and
/// how its speaker plays.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mic {
    /// The capture boundary's epoch the Duplex read for the samples.
    pub epoch: u64,
    /// The platform's voice processing already levels them (AGC), so
    /// `Media` sends them at the level they have.
    pub leveled: bool,
    /// The unit that captured them, counted from 1 over every Duplex of the
    /// process. A new one is a new microphone, whose level `Media` learns
    /// anew.
    pub unit: u64,
    /// The speaker plays the mix of both sides. `Media` makes it before it
    /// limits: a loud sound on one side alone would turn the voices down
    /// for a peak that never plays.
    pub mix: bool,
}

/// The network half. It may allocate and never blocks: a full queue drops,
/// since voice that waits is late.
pub struct Port {
    inbox: Producer<Msg>,
    outbox: Consumer<Packet>,
    returns: Consumer<Voices>,
    /// AGCs the audio thread is done with.
    worn: Consumer<Box<Agc>>,
    /// The audio thread has no spare AGC, and a full inbox kept one back.
    owed: bool,
    /// The packets the audio thread's gate holds back.
    held: PreRoll<Packet>,
    /// The capture epoch of the packets in `held`.
    held_epoch: u64,
    shared: Arc<Shared>,
    /// Each speaker with a track or a gain other than 1, as of the last
    /// collect.
    speakers: HashMap<u32, Speaker>,
    /// The gain slots no voice holds. A released voice's slot is free only
    /// once its list is back, so a gain stored for a new voice never reaches
    /// one still on the audio thread.
    free: Vec<usize>,
    /// When the last collect began.
    collected: Option<Instant>,
}

struct Speaker {
    /// The playback clock at their last valid packet, also one dropped.
    last: Option<u64>,
    /// The gain their next track starts at. After `forget`, not the gain of
    /// the track they still have.
    gain: f32,
    /// Their voice's slot while they have a track. The audio thread holds
    /// the same voices once it takes every swap sent, so a released track
    /// never gets a packet.
    slot: Option<usize>,
}

impl Default for Speaker {
    fn default() -> Self {
        Self {
            last: None,
            gain: 1.0,
            slot: None,
        }
    }
}

impl Port {
    /// A packet from `speaker` (the sender's VoiceId number). A new speaker's
    /// track reaches the audio thread before its packets. Past 64 tracks, a
    /// new speaker's packets are dropped until a track is free.
    pub fn deliver(&mut self, speaker: u32, frame: u32, packet: &[u8]) {
        self.deliver_paced(speaker, frame, packet, Pace::Voice);
    }

    /// A packet of a share's sound, which `speaker` names as it names a
    /// voice, by a number no voice has. It plays in stereo, mixed with the
    /// voices at its gain. Its picture shows
    /// `picture` after the first of its packets came, and the sound waits
    /// for it, as `Pace::Share` says.
    pub fn deliver_share(&mut self, speaker: u32, frame: u32, packet: &[u8], picture: Duration) {
        self.deliver_paced(speaker, frame, packet, Pace::Share { picture });
    }

    fn deliver_paced(&mut self, speaker: u32, frame: u32, packet: &[u8], pace: Pace) {
        let epoch = self.shared.playback_epoch.load(Relaxed);
        let Some(packet) = Packet::new(epoch, frame, packet) else {
            return;
        };
        let known = self.speakers.entry(speaker).or_default();
        known.last = Some(self.shared.played.load(Relaxed));
        if known.slot.is_none() {
            // Checked before the track is built: one that cannot be sent
            // would cost some 140 KB of heap for nothing.
            let Some(&slot) = self.free.last() else {
                return;
            };
            if self.inbox.slots() < 2 {
                return;
            }
            let track = match pace {
                Pace::Voice => Track::new(),
                Pace::Share { .. } => Track::share(),
            };
            let Ok(track) = track else {
                return;
            };
            self.free.pop();
            // The swap's push publishes this to the audio thread.
            self.shared.gains[slot].store(known.gain.to_bits(), Relaxed);
            let mut voices = Vec::with_capacity(TRACKS);
            voices.push(Box::new(Voice {
                speaker,
                slot,
                track,
                frame: [[0.0; 2]; FRAME],
            }));
            let sent = self.inbox.push(Msg::Swap(voices, None));
            debug_assert!(sent.is_ok(), "only the Port pushes");
            known.slot = Some(slot);
        }
        let _ = self.inbox.push(Msg::Packet(speaker, packet, pace));
    }

    /// Hands over the packets to send that the audio thread encoded before
    /// this call, oldest first: `send(frame, opus_bytes)`. The talk switch,
    /// as it was when each frame was captured, decides: the voice gate, or
    /// the talk key and its tail. A packet from before the capture
    /// boundary's last crossing is dropped, also one that a crossing during
    /// this call made stale, and the gate lets go of what it holds. A
    /// collect that comes after a stall crosses it. It also frees what the
    /// audio thread handed back, builds the AGC it keeps for the next
    /// microphone, and releases the tracks of speakers gone quiet, so call
    /// it on a timer.
    pub fn collect(&mut self, mut send: impl FnMut(u32, &[u8])) {
        let now = Instant::now();
        if self
            .collected
            .is_some_and(|at| now.duration_since(at) >= STALL)
        {
            self.shared.capture.cross();
        }
        self.collected = Some(now);
        let mut sent = |packet: Packet| send(packet.frame, packet.bytes());
        for packet in drain(&mut self.outbox) {
            let epoch = self.shared.capture.epoch();
            if packet.epoch != epoch {
                continue;
            }
            if epoch != self.held_epoch {
                self.held.clear();
                self.held_epoch = epoch;
            }
            match packet.talk {
                Talk::Voice(step) => self.held.take(packet, step, &mut sent),
                // The gate's pre-roll is from before the key took over.
                Talk::Held => {
                    self.held.clear();
                    sent(packet);
                }
                Talk::Idle => self.held.clear(),
            }
        }
        for voices in drain(&mut self.returns) {
            self.free.extend(voices.iter().map(|v| v.slot));
        }
        self.owed |= drain(&mut self.worn).count() > 0;
        if self.owed && self.inbox.slots() > 0 {
            let sent = self.inbox.push(Msg::Agc(Box::new(Agc::new())));
            debug_assert!(sent.is_ok(), "only the Port pushes");
            self.owed = false;
        }
        let now = self.shared.played.load(Relaxed);
        let inbox = &mut self.inbox;
        self.speakers.retain(|&speaker, known| {
            let quiet = known.last.is_some_and(|at| now - at >= RELEASE);
            // With no room, a release waits for a later collect.
            if known.slot.is_some() && quiet && inbox.slots() > 0 {
                let sent = inbox.push(Msg::Swap(Vec::with_capacity(TRACKS), Some(speaker)));
                debug_assert!(sent.is_ok(), "only the Port pushes");
                known.slot = None;
            }
            known.slot.is_some() || known.gain != 1.0
        });
        // A burst of speakers leaves a table sized for it.
        if self.speakers.capacity() > 4 * self.speakers.len().max(TRACKS) {
            self.speakers.shrink_to(TRACKS);
        }
    }

    /// Scales what `speaker` plays, for this listener alone: 0 silences it,
    /// 1 leaves it as sent. Clamped to [0, MAX_GAIN], with NaN as 0. It
    /// holds from the next tick, and for a speaker not heard yet from its
    /// first packet, also after its track is freed and made anew.
    pub fn set_gain(&mut self, speaker: u32, gain: f32) {
        // Also maps NaN and -0.0 to 0.
        let gain = if gain > 0.0 { gain.min(MAX_GAIN) } else { 0.0 };
        let known = self.speakers.entry(speaker).or_default();
        known.gain = gain;
        if let Some(slot) = known.slot {
            self.shared.gains[slot].store(gain.to_bits(), Relaxed);
        }
    }

    /// The session behind `speaker` left: a later session given the same
    /// number starts at gain 1. What their track still holds plays out at
    /// their gain, so one muted stays silent. Their track ends as anyone's
    /// does when they go quiet.
    pub fn forget(&mut self, speaker: u32) {
        if let Some(known) = self.speakers.get_mut(&speaker) {
            known.gain = 1.0;
        }
    }

    /// Drops `speaker`'s track now, and what it holds to play, as their
    /// going quiet does a second later: the user left the call they speak
    /// in. Their gain stays. With no room in the inbox the track goes at a
    /// later collect, once quiet.
    pub fn hush(&mut self, speaker: u32) {
        let Some(known) = self.speakers.get_mut(&speaker) else {
            return;
        };
        if known.slot.is_some() && self.inbox.slots() > 0 {
            let sent = (self.inbox).push(Msg::Swap(Vec::with_capacity(TRACKS), Some(speaker)));
            debug_assert!(sent.is_ok(), "only the Port pushes");
            known.slot = None;
        }
    }

    /// Total output samples the audio callback has played so far.
    pub fn played(&self) -> u64 {
        self.shared.played.load(Relaxed)
    }

    /// The call's capture boundary, which a Duplex also reads.
    pub fn boundary(&self) -> Boundary {
        self.shared.capture.clone()
    }

    /// Discards all queued playback packets and resets active tracks and mixer
    /// on the next audio callback, keeping speaker gains. Each track is still
    /// released a second after its speaker's last packet.
    pub fn reset_playback(&mut self) {
        self.shared.playback_epoch.fetch_add(1, AcqRel);
    }

    /// Plays `cue` over the voice from the next callback on, deafened too:
    /// the caller decides what plays. The newest cue asked takes the place
    /// of the one playing, which fades out, but one asked again while it
    /// plays goes on. A device that starts `CUE_LATE` or more after the ask
    /// plays none of it, nor the rest of one it stopped in.
    pub fn cue(&self, cue: Cue) {
        let place = Cue::ALL.iter().position(|&c| c == cue).unwrap_or(0) as u64;
        let ms = self.shared.born.elapsed().as_millis() as u64;
        self.shared.cue.store(ms << 8 | (place + 1), Release);
    }

    /// Silences playback from the next callback on, for this listener alone.
    pub fn set_deafened(&self, deafened: bool) {
        self.shared.deafened.store(deafened, Relaxed);
    }

    /// Whether the microphone's frames go out with the noise removed, from
    /// the next frame on. Off at first: frames go out as captured. Either
    /// way the voice gate's rating comes from its noisy version.
    pub fn set_denoise(&self, on: bool) {
        self.shared.denoise.store(on, Relaxed);
    }

    /// The voice's Opus bitrate from the next frame on, without a break in
    /// the stream; `DEFAULT_BITRATE` at first.
    pub fn set_bitrate(&self, bitrate: u32) {
        self.shared.bitrate.store(bitrate, Relaxed);
    }

    /// How loud speech must be for the voice gate to open, from the next
    /// frame on; `Threshold::Auto` at first.
    pub fn set_threshold(&self, threshold: Threshold) {
        let code = match threshold.clamped() {
            Threshold::Auto => AUTO,
            Threshold::Level(db) => db,
        };
        self.shared.threshold.store(code, Relaxed);
    }

    /// While on, the audio thread rates the microphone also while muted,
    /// for `level`, and sends nothing more. Off at first, when a muted
    /// microphone costs nothing.
    pub fn set_metering(&self, on: bool) {
        if !self.shared.metering.swap(on, Relaxed) {
            self.shared.level.store(LEVEL_FLOOR, Relaxed);
            self.shared.open.store(false, Relaxed);
        }
    }

    /// 试音: while on, the output plays each frame of the microphone as a
    /// receiver would, after the voice gate, noise suppression, AGC and
    /// Opus, muted too, behind by the frame it waits for, up to a frame of
    /// lead (`Loopback`) and the codec's delay. The voice gate holds frames
    /// and lets its pre-roll go as for a receiver, but the rest of the talk
    /// plays up to `PRE_ROLL` frames later, where a receiver catches up. A frame in the key mode
    /// plays as if the key were down. It sends nothing the microphone would
    /// not send anyway. Off at first.
    pub fn set_loopback(&self, on: bool) {
        self.shared.loopback.store(on, Relaxed);
    }

    /// The microphone as of the frames the audio thread rated last: those
    /// sent, or while `set_metering` is on, also those muted.
    pub fn level(&self) -> MicLevel {
        MicLevel {
            db: self.shared.level.load(Relaxed),
            open: self.shared.open.load(Relaxed),
        }
    }

    /// The call's mute switch. The handle outlives a move of the Port into
    /// the network task, so the user's side keeps it.
    pub fn mute(&self) -> Mute {
        Mute(self.shared.clone())
    }

    /// The call's talk switch, which starts at `None`.
    pub fn talk(&self) -> TalkSwitch {
        TalkSwitch(self.shared.clone())
    }

    /// 试音's stop, for the thread that hears of the device.
    pub fn loopback_stop(&self) -> LoopbackStop {
        LoopbackStop(self.shared.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A burst on the listener's own link hits every speaker at once. No more
    /// of them than the tick allows run the networks, the rest are concealed
    /// all the same, and a share's sound, which is no speech, never takes a
    /// place.
    #[test]
    fn a_loss_on_every_track_runs_the_networks_for_a_bounded_number() {
        let tone = |k: usize| -> [f32; FRAME] {
            array::from_fn(|i| 0.3 * ((k * FRAME + i) as f32 * 0.03).sin())
        };
        let mut encoder = Encoder::new(DEFAULT_BITRATE).unwrap();
        let mut tracks: Vec<_> = (0..NEURAL_TRACKS + 3)
            .map(|_| Track::new().unwrap())
            .collect();
        tracks[0] = Track::share().unwrap();
        tracks[0].set_pace(Pace::Share {
            picture: Duration::ZERO,
        });
        let mut out = [[0.0; 2]; FRAME];
        for k in 0..20 {
            let mut packet = [0; MAX_PACKET];
            let len = encoder.encode(&tone(k), &mut packet).unwrap();
            for track in &mut tracks {
                track.push((k * FRAME) as u64, k as u32, &packet[..len]);
                track.render(&mut out);
            }
        }
        // Frame 19 plays at tick 20, and 20 is lost.
        for track in &mut tracks {
            assert!(track.render(&mut out));
        }
        let mut left = NEURAL_TRACKS;
        let mut lost = Vec::new();
        for track in &mut tracks {
            assert!(track.render_within(&mut out, &mut left));
            assert!(level(&out.map(mono)) > -30.0, "a track went quiet");
            lost.push((left, out));
        }
        let places: Vec<_> = lost.iter().map(|l| l.0).collect();
        assert_eq!(places, [4, 3, 2, 1, 0, 0, 0]);
        // Equal streams, so equal ways to conceal give equal frames.
        assert!(lost[1].1 == lost[4].1 && lost[5].1 == lost[6].1);
        assert!(lost[4].1 != lost[5].1);
    }

    /// With the talk key down, then up, nothing reads Silero's score, so
    /// it hears nothing.
    #[test]
    fn the_talk_key_leaves_silero_idle() {
        let (mut media, mut port) = media().unwrap();
        let tone: [f32; FRAME] = array::from_fn(|i| 0.1 * (i as f32 * 0.13).sin());
        for key in [true, false] {
            port.talk().set(Some(key));
            for _ in 0..20 {
                let epoch = media.shared.capture.epoch();
                media.process(
                    &tone,
                    Mic {
                        epoch,
                        ..Mic::default()
                    },
                    &mut [[0.0; 2]; FRAME],
                    None,
                );
                port.collect(|_, _| {});
            }
            assert!(media.vad.is_fresh(), "key down {key}");
        }
    }
}
