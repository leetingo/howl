use std::f32::consts::TAU;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use std::thread;

use howl_audio::{
    DEFAULT_BITRATE, Decoder, Device, DeviceError, DeviceEvent, Direction, Encoder, FRAME, Mic,
    SAMPLE_RATE,
};

use super::worker::{AudioCb, DeviceHandle, EventCb, lock};
use super::*;

fn mic(boundary: &Boundary) -> Mic {
    Mic {
        epoch: boundary.epoch(),
        ..Mic::default()
    }
}

fn sine(frames: usize) -> Vec<f32> {
    (0..frames * FRAME)
        .map(|n| 0.4 * (TAU * 440.0 * n as f32 / SAMPLE_RATE as f32).sin())
        .collect()
}

/// The first `frames` frames, of 100, of howl-audio's Silero fixture: real
/// speech, which the voice gate opens on where a tone does not hold it
/// open.
fn speech(frames: usize) -> Vec<f32> {
    let pcm = include_bytes!("../../../howl-audio/silero/fixture.pcm");
    let samples = pcm.as_chunks::<2>().0.iter().take(frames * FRAME);
    let speech: Vec<f32> = samples
        .map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0)
        .collect();
    assert_eq!(speech.len(), frames * FRAME, "the fixture holds 100 frames");
    speech
}

fn noise(frames: usize) -> Vec<f32> {
    let mut x = 0x1234_5678_u32;
    (0..frames * FRAME)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            let u = (x as f32 / u32::MAX as f32) * 2.0 - 1.0;
            u * 0.05
        })
        .collect()
}

fn rms(samples: &[f32]) -> f32 {
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
}

/// What the model sends for these devices, with echo cancellation on.
fn choice(input: Option<&str>, output: Option<&str>) -> Choice {
    Choice {
        input: input.map(Into::into),
        output: output.map(Into::into),
        ..Choice::default()
    }
}

fn dev(uid: &str, name: &str, default: bool) -> Device {
    Device {
        uid: uid.into(),
        name: crate::DeviceName::Given(name.into()),
        default,
        playback: crate::view::AudioPlayback::Unknown,
    }
}

/// What the fake device was told: the choices of each open and of
/// `choose`, and how many handles dropped.
#[derive(Default)]
struct Told {
    choices: Mutex<Vec<Choice>>,
    opens: AtomicUsize,
    drops: AtomicUsize,
    audio_cb: Mutex<Option<AudioCb>>,
    event_cb: Mutex<Option<EventCb>>,
    boundary: Mutex<Option<Boundary>>,
}

/// Keeps the platform's contract: its drop drops the callbacks it got.
struct FakeHandle(Arc<Told>);

impl DeviceHandle for FakeHandle {
    fn choose(&self, choice: Choice) {
        lock(&self.0.choices).push(choice);
    }
}

impl Drop for FakeHandle {
    fn drop(&mut self) {
        *lock(&self.0.audio_cb) = None;
        *lock(&self.0.event_cb) = None;
        self.0.drops.fetch_add(1, Relaxed);
    }
}

/// Test harness exposing the real `AudioCb` and `EventCb` that `Voice`
/// passes to the platform `Duplex::open`, so every test drives `Voice`
/// end-to-end without bypassing it.
struct FakeRig(Arc<Told>);

impl FakeRig {
    fn build(list: Lister, overrides: Overrides, initial_refresh: bool) -> (Voice, Self) {
        let (voice, rig, _) = Self::with_control(list, overrides, initial_refresh);
        (voice, rig)
    }

    fn with_control(
        list: Lister,
        overrides: Overrides,
        initial_refresh: bool,
    ) -> (Voice, Self, Arc<WorkerControl>) {
        let told = Arc::new(Told::default());
        let device = Arc::clone(&told);
        let opener: Opener = Box::new(move |initial, boundary, on_event, cb| {
            lock(&device.choices).push(initial);
            *lock(&device.event_cb) = Some(on_event);
            *lock(&device.audio_cb) = Some(cb);
            *lock(&device.boundary) = Some(boundary);
            // Last, so a test that sees the open finds the callbacks.
            device.opens.fetch_add(1, Relaxed);
            Ok(Box::new(FakeHandle(Arc::clone(&device))))
        });
        let (voice, control) =
            Voice::build(opener, list, None, overrides, None, initial_refresh).unwrap();
        (voice, Self(told), control)
    }

    fn opens(&self) -> usize {
        self.0.opens.load(Relaxed)
    }

    fn wait_open(&self, count: usize) {
        wait_until(&format!("open #{count}"), || self.opens() >= count);
    }

    fn wait_choices(&self, count: usize) -> Vec<Choice> {
        wait_until(&format!("choice #{count}"), || {
            lock(&self.0.choices).len() >= count
        });
        lock(&self.0.choices).clone()
    }

    fn emit(&self, event: DeviceEvent) {
        if let Some(cb) = lock(&self.0.event_cb).as_mut() {
            cb(event);
        }
    }

    /// Runs a period as a Duplex does, with the capture boundary's epoch.
    /// Voices and cues play the same on both sides: `output` is one of them.
    fn process(&self, input: &[f32], output: &mut [f32]) {
        let mut played = vec![[0.0; 2]; output.len()];
        let epoch = lock(&self.0.boundary).as_ref().map_or(0, Boundary::epoch);
        if let Some(cb) = lock(&self.0.audio_cb).as_mut() {
            cb(
                input,
                Mic {
                    epoch,
                    ..Mic::default()
                },
                &mut played,
                None,
            );
        }
        for (output, [left, right]) in output.iter_mut().zip(played) {
            assert_eq!(left, right);
            *output = left;
        }
    }

    /// What a platform does when it starts a unit on a new microphone.
    fn new_unit(&self) {
        if let Some(boundary) = lock(&self.0.boundary).as_ref() {
            boundary.cross();
        }
    }

    fn release_callbacks(&self) {
        *lock(&self.0.audio_cb) = None;
        *lock(&self.0.event_cb) = None;
    }
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(5));
    }
}

/// Polls `voice` as the client's loop does until the fake device dropped
/// `count` handles.
fn until_dropped(voice: &mut Voice, drops: &AtomicUsize, count: usize) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while drops.load(Relaxed) < count {
        assert!(Instant::now() < deadline, "the device never closed");
        voice.collect(&mut |_, _| {});
        thread::sleep(Duration::from_millis(5));
    }
}

/// A Voice with its device open and running on `mic-1`.
fn running() -> (Voice, FakeRig) {
    let (mut voice, rig) = FakeRig::build(
        Box::new(|| Ok((vec![], vec![]))),
        Overrides::default(),
        false,
    );
    voice.choose(&choice(None, None));
    rig.wait_open(1);
    rig.emit(DeviceEvent::Switched {
        input: dev("mic-1", "Mic", true),
        output: dev("spk-1", "Spk", true),
    });
    let _ = wait_events(&mut voice, 1);
    (voice, rig)
}

fn tone_packets(frames: usize) -> Vec<Vec<u8>> {
    let mut enc = Encoder::new(DEFAULT_BITRATE).unwrap();
    let mut pkt = [0u8; MAX_PACKET];
    let tone = sine(frames);
    let chunks = tone.as_chunks::<FRAME>().0;
    chunks
        .iter()
        .map(|chunk| {
            let n = enc.encode(chunk, &mut pkt).unwrap();
            pkt[..n].to_vec()
        })
        .collect()
}

fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0.0, |m, s| m.max(s.abs()))
}

fn reports(voice: &mut Voice) -> Vec<(u32, bool)> {
    let mut got = Vec::new();
    voice.speaking(&mut |s, on| got.push((s, on)));
    got
}

fn drain_events(voice: &mut Voice) -> Vec<AudioEvent> {
    let mut out = Vec::new();
    voice.events(&mut |e| out.push(e));
    out
}

fn wait_events(voice: &mut Voice, min: usize) -> Vec<AudioEvent> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut out = Vec::new();
    while out.len() < min {
        out.extend(drain_events(voice));
        if out.len() >= min {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {min} events"
        );
        thread::sleep(Duration::from_millis(5));
    }
    out
}

/// A panic as the worker lists or opens devices is told as a failure of
/// theirs, and the next choice still finds the worker and the media.
#[test]
fn a_panic_over_a_device_is_a_failure_and_the_next_choice_tries_again() {
    let list: Lister = Box::new(|| panic!("the fake list's own panic"));
    let mut opens = 0;
    let open: Opener = Box::new(move |_, _, _, _| {
        opens += 1;
        assert!(opens > 1, "the fake device's own panic");
        Err(DeviceError::NoVoiceProcessing)
    });
    let (mut voice, _) = Voice::build(open, list, None, Overrides::default(), None, true).unwrap();
    let mut failure = || match wait_events(&mut voice, 1).pop() {
        Some(AudioEvent::Failed(error)) => {
            voice.choose(&choice(None, None));
            error
        }
        other => panic!("{other:?}"),
    };
    let panicked = DeviceError::Os {
        step: "device worker",
        status: -1,
    };
    assert_eq!(failure(), panicked, "the list");
    assert_eq!(failure(), panicked, "the first open");
    assert_eq!(failure(), DeviceError::NoVoiceProcessing, "the second");
}

/// Drives `Voice::collect`, `Voice::deliver`, and `Voice::set_gain`
/// end-to-end through `Voice` and fake device callbacks (item 14).
#[test]
fn voice_collect_deliver_and_set_gain_work_through_device_callbacks() {
    let (mut voice, rig) = FakeRig::build(
        Box::new(|| Ok((vec![], vec![]))),
        Overrides::default(),
        false,
    );
    voice.choose(&choice(None, None));
    rig.wait_open(1);
    rig.emit(DeviceEvent::Switched {
        input: dev("mic-1", "Mic", true),
        output: dev("spk-1", "Spk", true),
    });
    let _ = wait_events(&mut voice, 1);

    // Collect: silence stays gated; speech passes through Voice::collect.
    voice.set_mic(true);
    let mut out = [0.0; FRAME];
    let mut sent = Vec::new();
    for _ in 0..15 {
        rig.process(&[0.0; FRAME], &mut out);
        voice.collect(&mut |f, p| sent.push((f, p.to_vec())));
    }
    assert!(sent.is_empty(), "silence must not send");
    for chunk in speech(20).as_chunks::<FRAME>().0 {
        rig.process(chunk, &mut out);
        voice.collect(&mut |f, p| sent.push((f, p.to_vec())));
    }
    assert!(!sent.is_empty(), "Voice::collect must forward speech");

    // Deliver + set_gain: remote speaker plays at gain 1, silenced at gain 0.
    let mut enc = Encoder::new(DEFAULT_BITRATE).unwrap();
    let mut pkt = [0u8; MAX_PACKET];
    let tone = sine(25);
    let mut peak_loud = 0.0_f32;
    for (i, chunk) in tone.as_chunks::<FRAME>().0.iter().enumerate() {
        let n = enc.encode(chunk, &mut pkt).unwrap();
        voice.deliver(7, i as u32, &pkt[..n]);
        rig.process(&[0.0; FRAME], &mut out);
        peak_loud = peak_loud.max(out.iter().fold(0.0_f32, |m, s| m.max(s.abs())));
    }
    assert!(
        peak_loud > 0.1,
        "speaker should be heard at gain 1: {peak_loud}"
    );

    voice.set_gain(7, 0.0);
    let mut peak_muted = 0.0_f32;
    for (i, chunk) in tone.as_chunks::<FRAME>().0.iter().enumerate() {
        let n = enc.encode(chunk, &mut pkt).unwrap();
        voice.deliver(7, 100 + i as u32, &pkt[..n]);
        rig.process(&[0.0; FRAME], &mut out);
        if i >= 5 {
            peak_muted = peak_muted.max(out.iter().fold(0.0_f32, |m, s| m.max(s.abs())));
        }
    }
    assert_eq!(peak_muted, 0.0, "Voice::set_gain(0.0) must silence speaker");
    rig.release_callbacks();
}

/// Local and remote speaking rings time out on the wall clock after HOLD
/// (250 ms), killing a 250 ms -> 2500 ms mutation (items 5 and 15).
#[test]
fn local_and_remote_speaking_expire_after_hold_on_wall_clock() {
    let (mut voice, rig) = FakeRig::build(
        Box::new(|| Ok((vec![], vec![]))),
        Overrides::default(),
        false,
    );
    voice.choose(&choice(None, None));
    rig.wait_open(1);
    rig.emit(DeviceEvent::Switched {
        input: dev("mic-1", "Mic", true),
        output: dev("spk-1", "Spk", true),
    });
    let _ = wait_events(&mut voice, 1);

    voice.set_mic(true);
    let mut out = [0.0; FRAME];
    for chunk in speech(10).as_chunks::<FRAME>().0 {
        rig.process(chunk, &mut out);
        voice.collect(&mut |_, _| {});
    }
    let mut enc = Encoder::new(DEFAULT_BITRATE).unwrap();
    let mut pkt = [0u8; MAX_PACKET];
    let n = enc.encode(&[0.0; FRAME], &mut pkt).unwrap();
    voice.deliver(42, 0, &pkt[..n]);

    let mut reports = Vec::new();
    voice.speaking(&mut |s, on| reports.push((s, on)));
    assert!(reports.contains(&(MIC, true)), "{reports:?}");
    assert!(reports.contains(&(42, true)), "{reports:?}");

    // Still speaking before HOLD (250 ms) elapses.
    thread::sleep(Duration::from_millis(80));
    rig.process(&[0.0; FRAME], &mut out);
    reports.clear();
    voice.speaking(&mut |s, on| reports.push((s, on)));
    assert!(reports.is_empty(), "rings dropped too early: {reports:?}");

    // After HOLD (total > 280 ms, well under 2500 ms), both turn off
    // even without any audio callback running!
    thread::sleep(Duration::from_millis(220));
    reports.clear();
    voice.speaking(&mut |s, on| reports.push((s, on)));
    assert!(
        reports.contains(&(MIC, false)),
        "local ring stuck: {reports:?}"
    );
    assert!(
        reports.contains(&(42, false)),
        "remote ring stuck: {reports:?}"
    );
    rig.release_callbacks();
}

/// A failed device stops playback with what it queued; the model clears
/// every ring at the same time, so a quick recovery shows the next packet's
/// speaker again (item 8).
#[test]
fn a_device_that_fails_and_returns_plays_nothing_old_and_shows_new_speech() {
    let (mut voice, rig) = running();
    let packets = tone_packets(15);
    let mut out = [0.0; FRAME];
    for (i, packet) in packets.iter().enumerate() {
        voice.deliver(9, i as u32, packet);
        if i < 4 {
            rig.process(&[0.0; FRAME], &mut out);
        }
    }
    assert_eq!(reports(&mut voice), [(9, true)]);

    rig.emit(DeviceEvent::Failed(DeviceError::NoDevice(
        Direction::Output,
    )));
    let _ = wait_events(&mut voice, 1);
    voice.deliver(9, 50, &packets[0]);
    assert!(
        reports(&mut voice).is_empty(),
        "a failed device shows speech"
    );

    rig.emit(DeviceEvent::Switched {
        input: dev("mic-1", "Mic", true),
        output: dev("spk-1", "Spk", true),
    });
    let _ = wait_events(&mut voice, 1);
    let mut heard = 0.0_f32;
    for _ in 0..10 {
        rig.process(&[0.0; FRAME], &mut out);
        heard = heard.max(peak(&out));
    }
    assert_eq!(heard, 0.0, "what came before the failure played");
    voice.deliver(9, 60, &packets[0]);
    assert_eq!(reports(&mut voice), [(9, true)], "the ring stayed off");
    rig.release_callbacks();
}

/// A speaker hushed at 离开语音 plays and shows again once their packets
/// come back, as a rejoin in the same channel brings them.
#[test]
fn a_hushed_speaker_plays_and_shows_again() {
    let (mut voice, rig) = running();
    let packets = tone_packets(15);
    let mut out = [0.0; FRAME];
    for (i, packet) in packets.iter().take(4).enumerate() {
        voice.deliver(4, i as u32, packet);
        rig.process(&[0.0; FRAME], &mut out);
    }
    assert_eq!(reports(&mut voice), [(4, true)]);

    voice.hush(4);
    assert!(reports(&mut voice).is_empty(), "the client clears the ring");
    let mut heard = 0.0_f32;
    for (i, packet) in packets.iter().enumerate().skip(4) {
        voice.deliver(4, 100 + i as u32, packet);
        rig.process(&[0.0; FRAME], &mut out);
        heard = heard.max(peak(&out));
    }
    assert_eq!(reports(&mut voice), [(4, true)], "the ring stayed off");
    assert!(heard > 0.1, "the speaker stayed silent: {heard}");
    rig.release_callbacks();
}

/// Leaving and joining again at once plays nothing that came before the
/// leave.
#[test]
fn a_quick_reopen_plays_nothing_from_before_the_close() {
    let (mut voice, rig) = running();
    let mut out = [0.0; FRAME];
    for (i, packet) in tone_packets(15).iter().enumerate() {
        voice.deliver(9, i as u32, packet);
        if i < 2 {
            rig.process(&[0.0; FRAME], &mut out);
        }
    }
    voice.close_device();
    voice.choose(&choice(None, None));
    // The worker either reopens or, still open, chooses again.
    rig.wait_choices(2);
    rig.emit(DeviceEvent::Switched {
        input: dev("mic-1", "Mic", true),
        output: dev("spk-1", "Spk", true),
    });
    assert_eq!(wait_events(&mut voice, 1).len(), 1);
    let mut heard = 0.0_f32;
    for _ in 0..10 {
        rig.process(&[0.0; FRAME], &mut out);
        heard = heard.max(peak(&out));
    }
    assert_eq!(heard, 0.0, "what came before the close played");
    rig.release_callbacks();
}

/// What a closed device reports later, as a Switched its thread sent on
/// the way out, is over: Voice neither reports it nor plays again.
#[test]
fn a_closed_device_reports_nothing_after_the_close() {
    let (mut voice, rig) = running();
    let mut old = lock(&rig.0.event_cb).take().unwrap();
    voice.close_device();
    old(DeviceEvent::Switched {
        input: dev("mic-1", "Mic", true),
        output: dev("spk-1", "Spk", true),
    });
    old(DeviceEvent::Failed(DeviceError::NoDevice(Direction::Input)));
    until_dropped(&mut voice, &rig.0.drops, 1);
    assert_eq!(drain_events(&mut voice), []);
    voice.deliver(9, 0, &tone_packets(1)[0]);
    assert!(reports(&mut voice).is_empty(), "a closed device plays");
}

/// Packets that keep coming after the callbacks stopped show nobody
/// speaking once playback counts as stopped.
#[test]
fn rings_go_off_when_the_callbacks_stop_while_packets_still_come() {
    let (mut voice, rig) = running();
    let packets = tone_packets(1);
    rig.process(&[0.0; FRAME], &mut [0.0; FRAME]);
    let stopped = Instant::now();
    voice.deliver(9, 0, &packets[0]);
    assert_eq!(reports(&mut voice), [(9, true)]);
    thread::sleep(Duration::from_millis(200));
    voice.deliver(9, 1, &packets[0]);
    thread::sleep(
        (stopped + HOLD + Duration::from_millis(30)).saturating_duration_since(Instant::now()),
    );
    assert_eq!(
        reports(&mut voice),
        [(9, false)],
        "a stopped device shows speech"
    );
    rig.release_callbacks();
}

/// Mute and unmute between two speaking polls resets Voice's MIC state so
/// subsequent speech reports `(MIC, true)` again (item 6).
#[test]
fn mute_and_unmute_between_polls_reports_local_speaking_again() {
    let (mut voice, rig) = FakeRig::build(
        Box::new(|| Ok((vec![], vec![]))),
        Overrides::default(),
        false,
    );
    voice.choose(&choice(None, None));
    rig.wait_open(1);
    rig.emit(DeviceEvent::Switched {
        input: dev("mic-1", "Mic", true),
        output: dev("spk-1", "Spk", true),
    });
    let _ = wait_events(&mut voice, 1);

    voice.set_mic(true);
    let mut out = [0.0; FRAME];
    for chunk in speech(10).as_chunks::<FRAME>().0 {
        rig.process(chunk, &mut out);
        voice.collect(&mut |_, _| {});
    }
    let mut reports = Vec::new();
    voice.speaking(&mut |s, on| reports.push((s, on)));
    assert_eq!(reports, [(MIC, true)]);

    // Mute and immediately unmute before the next speaking() poll.
    voice.set_mic(false);
    voice.set_mic(true);
    for chunk in speech(10).as_chunks::<FRAME>().0 {
        rig.process(chunk, &mut out);
        voice.collect(&mut |_, _| {});
    }
    reports.clear();
    voice.speaking(&mut |s, on| reports.push((s, on)));
    assert_eq!(
        reports,
        [(MIC, true)],
        "local ring must report true again after mute/unmute between polls"
    );
    rig.release_callbacks();
}

/// A new unit on another microphone crosses the capture boundary before
/// its first period, so nothing from the old one goes out; a Switched that
/// confirms the same microphone keeps continuity (item 3).
#[test]
fn a_new_microphone_sends_nothing_of_the_old_while_the_same_one_keeps_continuity() {
    let (mut voice, rig) = running();
    voice.set_mic(true);
    let mut out = [0.0; FRAME];
    // Talk on mic 1 and leave a half frame, queued packets and gate state.
    let tone = sine(8);
    for chunk in tone.as_chunks::<FRAME>().0 {
        rig.process(chunk, &mut out);
        voice.collect(&mut |_, _| {});
    }
    rig.process(&tone[..FRAME + FRAME / 2], &mut [0.0; FRAME + FRAME / 2]);

    let epoch = voice.boundary.epoch();
    rig.emit(DeviceEvent::Switched {
        input: dev("mic-1", "Mic", true),
        output: dev("spk-1", "Spk", true),
    });
    let _ = wait_events(&mut voice, 1);
    assert_eq!(voice.boundary.epoch(), epoch, "a confirmation cut the talk");

    rig.new_unit();
    rig.emit(DeviceEvent::Switched {
        input: dev("mic-b", "Mic B", false),
        output: dev("spk-1", "Spk", true),
    });
    let _ = wait_events(&mut voice, 1);
    let mut leaked = Vec::new();
    for _ in 0..10 {
        rig.process(&[0.0; FRAME], &mut out);
        voice.collect(&mut |f, p| leaked.push((f, p.to_vec())));
    }
    assert!(
        leaked.is_empty(),
        "old mic frames leaked across switch: {:?}",
        leaked.iter().map(|(f, _)| f).collect::<Vec<_>>()
    );
    rig.release_callbacks();
}

/// With the talk key the gate is out of the way: quiet frames go while the
/// key is down and for the tail after it, none while it is up, and speech
/// the gate held from before the key took over never goes.
#[test]
fn the_talk_key_sends_quiet_frames_and_drops_the_gate_pre_roll() {
    let (mut voice, rig) = FakeRig::build(
        Box::new(|| Ok((vec![], vec![]))),
        Overrides::default(),
        false,
    );
    voice.choose(&choice(None, None));
    rig.wait_open(1);
    rig.emit(DeviceEvent::Switched {
        input: dev("mic-1", "Mic", true),
        output: dev("spk-1", "Spk", true),
    });
    let _ = wait_events(&mut voice, 1);
    voice.set_mic(true);
    let mut out = [0.0; FRAME];
    let mut frames = |voice: &mut Voice, input: &[f32]| {
        let mut sent: Vec<u32> = Vec::new();
        for chunk in input.as_chunks::<FRAME>().0 {
            rig.process(chunk, &mut out);
            voice.collect(&mut |f, _| sent.push(f));
        }
        sent
    };
    // Silero has no full window after one frame, so the gate holds it.
    assert!(frames(&mut voice, &speech(1)).is_empty());
    voice.set_talk(Some(false));
    assert!(frames(&mut voice, &sine(3)).is_empty(), "the key is up");
    voice.set_talk(Some(true));
    assert_eq!(frames(&mut voice, &[0.0; 3 * FRAME]), [4, 5, 6]);
    voice.set_talk(Some(false));
    let tail: Vec<u32> = (7..17).collect();
    assert_eq!(frames(&mut voice, &[0.0; 12 * FRAME]), tail);
    voice.set_talk(None);
    let gated = frames(&mut voice, &[0.0; 3 * FRAME]);
    assert!(gated.is_empty(), "the gate is back");
    rig.release_callbacks();
}

/// Switching to the key drops what the voice gate holds and what waits in
/// the queue at once: none of it goes out with the key up, nor after a
/// quick switch back to the gate.
#[test]
fn switching_to_the_key_drops_the_gate_pre_roll_and_the_queue_at_once() {
    let (mut media, port) = howl_audio::media().unwrap();
    let boundary = port.boundary();
    let mut voice = Voice::from_port(port);
    voice.set_mic(true);
    let mut out = [[0.0; 2]; FRAME];
    let mut sent: Vec<u32> = Vec::new();
    let talk = speech(6);
    let mut talk = talk.as_chunks::<FRAME>().0.iter();
    // Frame 0: Silero has no full window yet, so the gate holds it.
    media.process(talk.next().unwrap(), mic(&boundary), &mut out, None);
    voice.collect(&mut |f, _| sent.push(f));
    assert!(sent.is_empty());
    // Frame 1 waits in the queue.
    media.process(talk.next().unwrap(), mic(&boundary), &mut out, None);
    voice.set_talk(Some(false));
    voice.collect(&mut |f, _| sent.push(f));
    assert!(sent.is_empty(), "the key is up: {sent:?}");
    voice.set_talk(None);
    for chunk in talk {
        media.process(chunk, mic(&boundary), &mut out, None);
        voice.collect(&mut |f, _| sent.push(f));
    }
    assert!(!sent.is_empty(), "the gate sends speech again");
    assert!(sent.iter().all(|&f| f >= 2), "{sent:?}");
}

/// `reset_capture` (used on a change of audience) drops the frames the gate
/// holds, so nothing captured for the old audience leaks to the new one.
#[test]
fn reset_capture_drops_held_gate_frames_across_an_audience_change() {
    let (mut voice, rig) = FakeRig::build(
        Box::new(|| Ok((vec![], vec![]))),
        Overrides::default(),
        false,
    );
    voice.choose(&choice(None, None));
    rig.wait_open(1);
    rig.emit(DeviceEvent::Switched {
        input: dev("mic-1", "Mic", true),
        output: dev("spk-1", "Spk", true),
    });
    let _ = wait_events(&mut voice, 1);

    voice.set_mic(true);
    let mut out = [0.0; FRAME];
    // Feed 1 frame of speech (held in the gate's pre-roll) + half frame.
    let talk = speech(4);
    rig.process(&talk[..FRAME], &mut out);
    voice.collect(&mut |_, _| {});
    rig.process(&talk[..FRAME / 2], &mut [0.0; FRAME / 2]);

    // The change crosses the capture boundary, which the platform's
    // backlog reads too.
    voice.reset_capture();

    // Now speak to the new audience: every packet sent must have a frame
    // number strictly after the reset (no frames of the old one).
    let mut sent = Vec::new();
    for chunk in speech(10).as_chunks::<FRAME>().0 {
        rig.process(chunk, &mut out);
        voice.collect(&mut |f, p| sent.push((f, p.to_vec())));
    }
    assert!(!sent.is_empty());
    assert!(
        sent.iter().all(|(f, _)| *f >= 2),
        "a frame for the old audience leaked: {:?}",
        sent.iter().map(|(f, _)| f).collect::<Vec<_>>()
    );
    rig.release_callbacks();
}

/// `choose` opens off the client loop (never blocking the caller), `close_device`
/// drops the Duplex, and an open failure is retried on the next `choose` (items 7, 8, 9).
#[test]
fn voice_opens_off_loop_closes_on_leave_and_retries_after_open_failure() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let told = Arc::new(Told::default());
    let (gate_tx, gate_rx) = mpsc::channel::<()>();
    let gate_rx = Arc::new(Mutex::new(gate_rx));
    let attempts_c = Arc::clone(&attempts);
    let told_c = Arc::clone(&told);
    let gate_c = Arc::clone(&gate_rx);

    let opener: Opener = Box::new(move |_choice, _boundary, mut on_event, _cb| {
        let n = attempts_c.fetch_add(1, Relaxed) + 1;
        if n <= 2 {
            // Block to prove Voice::choose never blocks the client loop, then fail.
            let _ = lock(&gate_c).recv_timeout(Duration::from_secs(2));
            return Err(DeviceError::NoDevice(Direction::Input));
        }
        on_event(DeviceEvent::Switched {
            input: dev("mic-1", "Mic", true),
            output: dev("spk-1", "Spk", true),
        });
        Ok(Box::new(FakeHandle(Arc::clone(&told_c))))
    });

    let listed = dev("mic-0", "Listed Mic", true);
    let listed_c = listed.clone();
    let (mut voice, _) = Voice::build(
        opener,
        Box::new(move || Ok((vec![listed_c.clone()], vec![]))),
        None,
        Overrides::default(),
        None,
        true,
    )
    .unwrap();

    // Initial device list arrives from devices(direction) with NO open Duplex.
    let evs = wait_events(&mut voice, 1);
    assert_eq!(
        evs,
        [AudioEvent::Devices {
            inputs: vec![listed],
            outputs: vec![],
        }]
    );
    assert_eq!(attempts.load(Relaxed), 0, "no Duplex open before choose");

    // First choose returns immediately even while opener is blocked.
    let t0 = Instant::now();
    voice.choose(&choice(None, None));
    assert!(
        t0.elapsed() < Duration::from_millis(50),
        "choose blocked the client loop: {:?}",
        t0.elapsed()
    );
    // Release the blocked failing open.
    let _ = gate_tx.send(());
    let evs = wait_events(&mut voice, 1);
    assert_eq!(
        evs,
        [AudioEvent::Failed(DeviceError::NoDevice(Direction::Input))]
    );

    // The same choice again retries the open (item 9).
    voice.choose(&choice(None, None));
    let _ = gate_tx.send(());
    let evs = wait_events(&mut voice, 1);
    assert_eq!(
        evs,
        [AudioEvent::Failed(DeviceError::NoDevice(Direction::Input))]
    );

    // Another choice retries open instead of staying permanently Failed.
    voice.choose(&choice(Some("mic-1"), None));
    let evs = wait_events(&mut voice, 1);
    assert!(
        matches!(evs.as_slice(), [AudioEvent::Switched { .. }]),
        "retry should succeed: {evs:?}"
    );
    assert_eq!(attempts.load(Relaxed), 3);

    // Leaving all channels closes (drops) the Duplex off-loop.
    voice.close_device();
    until_dropped(&mut voice, &told.drops, 1);
}

/// A running device the core closes plays on, the voice silent, so the
/// cue that marks the end of the call, asked after the close, is heard.
/// It closes `TAIL` after, or once a cue asked late in the tail ends; a
/// join meanwhile keeps it open.
#[test]
fn a_closed_device_plays_the_cue_that_ends_the_call() {
    let (mut voice, rig) = running();
    let closed = Instant::now();
    voice.close_device();
    voice.cue(Cue::Leave);
    let mut out = vec![0.0; Cue::Leave.samples()];
    rig.process(&[], &mut out);
    assert!(peak(&out) > 0.03, "the cue did not play: {}", peak(&out));
    until_dropped(&mut voice, &rig.0.drops, 1);
    assert!(
        closed.elapsed() >= TAIL,
        "closed after {:?}",
        closed.elapsed()
    );

    let (mut voice, rig) = running();
    let closed = Instant::now();
    voice.close_device();
    thread::sleep(TAIL);
    voice.cue(Cue::Drop);
    voice.collect(&mut |_, _| {});
    assert_eq!(rig.0.drops.load(Relaxed), 0, "closed under the cue");
    until_dropped(&mut voice, &rig.0.drops, 1);
    assert!(closed.elapsed() >= TAIL + Cue::Drop.duration());

    let (mut voice, rig) = running();
    voice.close_device();
    voice.choose(&choice(None, None));
    rig.wait_choices(2);
    thread::sleep(TAIL);
    voice.collect(&mut |_, _| {});
    // Time for the worker to drop it, had the tail not ended with the join.
    thread::sleep(Duration::from_millis(100));
    assert_eq!(rig.0.drops.load(Relaxed), 0, "a join closed the device");
    assert_eq!(rig.opens(), 1, "a join opened it again");
    rig.release_callbacks();
}

/// The loop polls an idle voice slowly, so it is idle only while there is
/// nothing to play, to send or to close.
#[test]
fn the_voice_is_idle_until_a_choice_and_after_the_tail() {
    let (voice, _rig) = FakeRig::build(
        Box::new(|| Ok((vec![], vec![]))),
        Overrides::default(),
        false,
    );
    assert!(voice.idle(), "before any call");
    let (mut voice, rig) = running();
    assert!(!voice.idle(), "in a call");
    voice.close_device();
    assert!(!voice.idle(), "in the tail");
    until_dropped(&mut voice, &rig.0.drops, 1);
    assert!(voice.idle(), "after the call");
}

/// A leave while the system lists devices wins over the join before it:
/// the worker reads what the client wants after each step (item 5).
#[test]
fn a_leave_during_a_listing_opens_nothing() {
    use std::sync::atomic::AtomicBool;

    let (release, wait) = mpsc::channel::<()>();
    let (listing, listed) = mpsc::channel::<()>();
    let left = Arc::new(AtomicBool::new(false));
    let opened_after_leave = Arc::new(AtomicBool::new(false));
    let opens = Arc::new(AtomicUsize::new(0));
    let (gone, late, opened) = (
        Arc::clone(&left),
        Arc::clone(&opened_after_leave),
        Arc::clone(&opens),
    );
    // Every open fails, so no device stops the next listing.
    let opener: Opener = Box::new(move |_, _, _, _| {
        opened.fetch_add(1, Relaxed);
        if gone.load(Relaxed) {
            late.store(true, Relaxed);
        }
        Err(DeviceError::NoDevice(Direction::Input))
    });
    let lister: Lister = Box::new(move || {
        let _ = listing.send(());
        let _ = wait.recv_timeout(Duration::from_secs(2));
        Ok((vec![], vec![]))
    });
    let (mut voice, _) =
        Voice::build(opener, lister, None, Overrides::default(), None, true).unwrap();
    listed.recv_timeout(Duration::from_secs(2)).unwrap();
    // A join and a refresh wait together behind the first listing.
    voice.choose(&choice(None, None));
    voice.refresh_devices();
    release.send(()).unwrap();
    listed.recv_timeout(Duration::from_secs(2)).unwrap();
    left.store(true, Relaxed);
    voice.close_device();
    release.send(()).unwrap();
    // Two listings; the failed open's report is over with the leave.
    assert_eq!(wait_events(&mut voice, 2).len(), 2);
    drop(voice);
    assert_eq!(opens.load(Relaxed), 1, "the join never opened");
    assert!(
        !opened_after_leave.load(Relaxed),
        "a device opened after the leave"
    );
}

/// A device that runs reports its own lists, so a refresh lists nothing
/// while it is open.
#[test]
fn an_open_device_is_not_listed_again() {
    let lists = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&lists);
    let (mut voice, rig) = FakeRig::build(
        Box::new(move || {
            counted.fetch_add(1, Relaxed);
            Ok((vec![], vec![]))
        }),
        Overrides::default(),
        false,
    );
    voice.choose(&choice(None, None));
    rig.wait_open(1);
    voice.refresh_devices();
    voice.choose(&choice(Some("mic-2"), None));
    rig.wait_choices(2);
    // A step after the refresh: the worker went past it.
    voice.choose(&choice(Some("mic-3"), None));
    rig.wait_choices(3);
    assert_eq!(lists.load(Relaxed), 0, "an open device was listed");
    rig.release_callbacks();
}

/// A refresh asked for together with a close is served once the device
/// is closed, and a failed listing says why (item 10).
#[test]
fn a_refresh_with_a_close_lists_and_a_failed_listing_says_why() {
    let fail = Arc::new(AtomicUsize::new(0));
    let fails = Arc::clone(&fail);
    let told = Arc::new(Told::default());
    let device = Arc::clone(&told);
    let (release, wait) = mpsc::channel::<()>();
    let opener: Opener = Box::new(move |_, _, _, _| {
        device.opens.fetch_add(1, Relaxed);
        // Holds the worker, so the close and the refresh wait together.
        let _ = wait.recv_timeout(Duration::from_secs(2));
        Ok(Box::new(FakeHandle(Arc::clone(&device))))
    });
    let (mut voice, _) = Voice::build(
        opener,
        Box::new(move || match fails.load(Relaxed) {
            0 => Ok((vec![dev("mic-1", "Mic", true)], vec![])),
            _ => Err(DeviceError::NoDevice(Direction::Input)),
        }),
        None,
        Overrides::default(),
        None,
        false,
    )
    .unwrap();
    voice.choose(&choice(None, None));
    wait_until("the open", || told.opens.load(Relaxed) == 1);
    voice.close_device();
    voice.refresh_devices();
    release.send(()).unwrap();
    let evs = wait_events(&mut voice, 1);
    assert!(
        matches!(evs.as_slice(), [AudioEvent::Devices { inputs, .. }] if inputs.len() == 1),
        "{evs:?}"
    );
    assert_eq!(told.drops.load(Relaxed), 1);
    fail.store(1, Relaxed);
    voice.refresh_devices();
    assert_eq!(
        wait_events(&mut voice, 1),
        [AudioEvent::Failed(DeviceError::NoDevice(Direction::Input))]
    );
}

/// A drop returns while the system hangs in an enumeration (item 7).
#[test]
fn a_drop_returns_while_a_listing_hangs() {
    let (listing, listed) = mpsc::channel::<()>();
    let (voice, _rig) = FakeRig::build(
        Box::new(move || {
            let _ = listing.send(());
            thread::sleep(Duration::from_secs(30));
            Ok((vec![], vec![]))
        }),
        Overrides::default(),
        true,
    );
    listed.recv_timeout(Duration::from_secs(2)).unwrap();
    let start = Instant::now();
    drop(voice);
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "the drop waited {:?}",
        start.elapsed()
    );
}

/// `forget` removes the speaker from the speaking table so it is never
/// reported false later and a reused speaker reports true again (item 16).
#[test]
fn forget_removes_speaker_from_speaking_table() {
    let (mut voice, rig) = FakeRig::build(
        Box::new(|| Ok((vec![], vec![]))),
        Overrides::default(),
        false,
    );
    voice.choose(&choice(None, None));
    rig.wait_open(1);
    rig.emit(DeviceEvent::Switched {
        input: dev("mic-1", "Mic", true),
        output: dev("spk-1", "Spk", true),
    });
    let _ = wait_events(&mut voice, 1);

    let mut enc = Encoder::new(DEFAULT_BITRATE).unwrap();
    let mut pkt = [0u8; MAX_PACKET];
    let n = enc.encode(&[0.0; FRAME], &mut pkt).unwrap();
    voice.deliver(7, 0, &pkt[..n]);
    let mut reports = Vec::new();
    voice.speaking(&mut |s, on| reports.push((s, on)));
    assert_eq!(reports, [(7, true)]);

    voice.forget(7);
    // After HOLD, a forgotten speaker must NOT emit (7, false).
    thread::sleep(Duration::from_millis(280));
    reports.clear();
    voice.speaking(&mut |s, on| reports.push((s, on)));
    assert!(
        reports.is_empty(),
        "forgotten speaker reported: {reports:?}"
    );
    rig.release_callbacks();
}

/// CLI per-run `--input`/`--output` overrides apply on the very first open
/// (no open-then-switch) (item 19).
#[test]
fn cli_overrides_apply_on_first_open() {
    let (mut voice, rig) = FakeRig::build(
        Box::new(|| Ok((vec![], vec![]))),
        Overrides {
            input: Some("cli-mic".into()),
            output: Some("cli-spk".into()),
        },
        false,
    );
    voice.choose(&choice(Some("saved-mic"), None));
    let choices = rig.wait_choices(1);
    assert_eq!(
        choices,
        [Choice {
            input: Some("cli-mic".into()),
            output: Some("cli-spk".into()),
            ..Choice::default()
        }]
    );
    rig.release_callbacks();
}

/// `/input NAME` with a run override switches straight to NAME: the saved
/// device never opens in between (item 11).
#[cfg(feature = "cli")]
#[test]
fn a_cli_choice_replaces_the_override_in_one_step() {
    let (mut voice, rig, control) = FakeRig::with_control(
        Box::new(|| Ok((vec![], vec![]))),
        Overrides {
            input: Some("cli-mic".into()),
            output: None,
        },
        false,
    );
    voice.choose(&choice(Some("saved-mic"), None));
    rig.wait_open(1);
    control.choose_for_run(Direction::Input, Some("new-mic".into()));
    let inputs = |choices: Vec<Choice>| choices.into_iter().map(|c| c.input).collect::<Vec<_>>();
    assert_eq!(
        inputs(rig.wait_choices(2)),
        [Some("cli-mic".into()), Some("new-mic".into())]
    );
    // The action that saves the choice follows.
    voice.choose(&choice(Some("new-mic"), None));
    assert_eq!(inputs(rig.wait_choices(3))[2].as_deref(), Some("new-mic"));
    rig.release_callbacks();
}

/// Noise suppression is on by default in Voice and toggles off.
#[test]
fn voice_denoises_by_default_and_toggles_off() {
    let run = |denoise: Option<bool>| {
        let (mut voice, rig) = FakeRig::build(
            Box::new(|| Ok((vec![], vec![]))),
            Overrides::default(),
            false,
        );
        voice.choose(&choice(None, None));
        rig.wait_open(1);
        rig.emit(DeviceEvent::Switched {
            input: dev("mic-1", "Mic", true),
            output: dev("spk-1", "Spk", true),
        });
        let _ = wait_events(&mut voice, 1);
        if let Some(on) = denoise {
            voice.set_denoise(on);
        }
        voice.set_mic(true);
        let input: Vec<f32> = noise(80)
            .into_iter()
            .zip(speech(80))
            .map(|(n, s)| n + s)
            .collect();
        let tail = noise(10);
        let mut out = [0.0; FRAME];
        let mut packets = Vec::new();
        let combined: Vec<f32> = input.iter().chain(&tail).copied().collect();
        for chunk in combined.as_chunks::<FRAME>().0 {
            rig.process(chunk, &mut out);
            voice.collect(&mut |_, p| packets.push(p.to_vec()));
        }
        rig.release_callbacks();
        let mut dec = Decoder::new().unwrap();
        let mut pcm = Vec::new();
        let mut buf = [0.0; FRAME];
        for p in &packets {
            dec.decode(p, &mut buf).unwrap();
            pcm.extend_from_slice(&buf);
        }
        let tail_start = pcm.len().saturating_sub(6 * FRAME);
        rms(&pcm[tail_start..])
    };
    let default_tail = run(None);
    let off_tail = run(Some(false));
    assert!(
        default_tail < off_tail * 0.25,
        "default denoise should suppress noise tail: default={default_tail}, off={off_tail}"
    );
}

/// A microphone that is missing or fails to open costs the user their
/// voice, not what others say or a share's sound.
#[test]
fn a_speaker_without_a_microphone_plays_voices_and_shares() {
    let (mut voice, rig) = running();
    let packets = tone_packets(20);
    let mut out = [0.0; FRAME];
    let mut heard = |voice: &mut Voice, share: bool| {
        let mut heard = 0.0_f32;
        for (i, packet) in packets.iter().enumerate() {
            match share {
                true => voice.deliver_share(8, i as u32, packet, Duration::ZERO),
                false => voice.deliver(9, i as u32, packet),
            }
            rig.process(&[0.0; FRAME], &mut out);
            heard = heard.max(peak(&out));
        }
        heard
    };
    rig.emit(DeviceEvent::SpeakerOnly {
        output: dev("spk-1", "Spk", true),
        error: DeviceError::NoDevice(Direction::Input),
    });
    let _ = wait_events(&mut voice, 1);
    assert!(heard(&mut voice, false) > 0.1, "a voice");
    assert_eq!(reports(&mut voice), [(9, true)]);
    voice.forget(9);
    assert!(heard(&mut voice, true) > 0.1, "a share's sound");
    rig.release_callbacks();
}

/// 试音 plays the microphone until the device reports a new output, and
/// stops there before the core hears of it: the core says again whether
/// it may play on.
#[test]
fn a_new_output_stops_the_mic_test_until_the_core_plays_it_again() {
    let (mut voice, rig) = running();
    voice.set_talk(Some(true));
    voice.set_loopback(true);
    let tone = sine(30);
    let mut played = Vec::new();
    for chunk in tone.as_chunks::<FRAME>().0[..15].iter() {
        let mut out = [0.0; FRAME];
        rig.process(chunk, &mut out);
        played.extend_from_slice(&out);
    }
    assert!(peak(&played) > 0.05, "the test plays: {}", peak(&played));
    rig.emit(DeviceEvent::Switched {
        input: dev("mic-1", "Mic", true),
        output: dev("spk-2", "Spk 2", true),
    });
    let mut stopped = Vec::new();
    for chunk in tone.as_chunks::<FRAME>().0[15..].iter() {
        let mut out = [0.0; FRAME];
        rig.process(chunk, &mut out);
        stopped.extend_from_slice(&out);
    }
    assert_eq!(peak(&stopped), 0.0, "before the core saw it");
    let _ = wait_events(&mut voice, 1);
}
