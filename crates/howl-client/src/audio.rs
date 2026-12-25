//! The client's voice media on `howl-audio`: `Voice` owns `Port`,
//! wall-clock speaking state, and an off-loop worker that opens,
//! switches, refreshes, and closes the platform `Duplex` without blocking the
//! client thread.

mod worker;

use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use howl_audio::trigger::{Busy, Listener};
use howl_audio::{Boundary, Choice, Cue, MAX_PACKET, MicLevel, Mute, Port, TalkSwitch, Threshold};

use self::worker::{
    DeviceWorker, Lister, Opener, Overrides, ProcessTap, Tagged, WorkerControl, WorkerInit,
    platform_lister, platform_opener, spawn_worker,
};
use crate::client::{KeySink, Media, TalkKeys};
use crate::model::MIC;
use crate::view::AudioEvent;

/// Speaking lasts this long past the last packet (for both local `MIC` and
/// remote speakers), timed on the wall clock so a stopped device never freezes
/// a ring on.
const HOLD: Duration = Duration::from_millis(250);
/// How long the device stays open after the core closes it: the front end
/// asks for the cue that marks the end of a call once it sees the end,
/// after the close.
const TAIL: Duration = Duration::from_millis(500);

#[derive(Default)]
struct SpeakerState {
    last: Option<Instant>,
    shown: bool,
}

#[derive(Default)]
struct VoiceCounts {
    sent: AtomicU64,
    received: AtomicU64,
}

/// CLI handle beside `Voice`: reads packet counters for the exit line and
/// replaces a per-run `--input`/`--output` override when `/input` or
/// `/output` runs interactively.
#[cfg(feature = "cli")]
#[derive(Clone)]
pub struct VoiceControl {
    counts: Arc<VoiceCounts>,
    worker: Arc<WorkerControl>,
}

#[cfg(feature = "cli")]
impl VoiceControl {
    pub fn sent(&self) -> u64 {
        self.counts.sent.load(Relaxed)
    }

    pub fn received(&self) -> u64 {
        self.counts.received.load(Relaxed)
    }

    /// Ends the run's override for `direction` and switches to `uid` in
    /// one step; the action that saves `uid` follows.
    pub fn choose(&self, direction: crate::view::AudioDirection, uid: Option<String>) {
        self.worker.choose_for_run(direction, uid);
    }
}

/// Real platform voice media: owns `Port`, wall-clock speaking state, and an off-loop device worker that opens the platform's
/// `Duplex` while a call is online or has just dropped, and closes it
/// `TAIL` after, or once the last cue asked has played.
pub struct Voice {
    port: Port,
    mute: Mute,
    talk: TalkSwitch,
    boundary: Boundary,
    /// Wall-clock speaking state for `MIC` and remote speakers.
    speaking: HashMap<u32, SpeakerState>,
    /// Last observed `port.played()`, used to detect callback stalls/stops.
    played: u64,
    /// Wall-clock time playback was last known active (callback advanced or
    /// a `Switched` or `SpeakerOnly` just arrived).
    last_callback: Option<Instant>,
    /// True after `Switched` or `SpeakerOnly`, false before open, on
    /// `Failed`, or after close.
    device_running: bool,
    /// `None` for `Voice::from_port`, whose test drives the media itself.
    worker: Option<DeviceWorker>,
    /// When the device closes, once the core closed it.
    closing: Option<Instant>,
    events_rx: mpsc::Receiver<Tagged>,
    counts: Option<Arc<VoiceCounts>>,
}

impl Voice {
    /// Builds voice media backed by the platform's `Duplex`. Does not open a
    /// device until `choose` runs; refreshes device lists off-loop via
    /// `devices(direction)`. Fails only if Opus encoder initialization fails.
    pub fn new() -> io::Result<Self> {
        let (voice, _) = Self::build(
            platform_opener(),
            platform_lister(),
            None,
            Overrides::default(),
            None,
            true,
        )?;
        Ok(voice)
    }

    /// Builds voice media directly over an existing `Port` (no platform
    /// device worker), for tests that drive `howl_audio::Media::process`
    /// directly.
    pub fn from_port(port: Port) -> Self {
        Self::over(port, None, mpsc::channel().1, None)
    }

    /// CLI entry: like `new`, with an optional audio callback `tap` (`--tone`,
    /// `--meter`), packet counters, and per-run `--input`/`--output` overrides
    /// that take part in the first device choice without persisting to `howl.db`.
    #[cfg(feature = "cli")]
    pub fn with_cli(
        tap: Option<ProcessTap>,
        input_override: Option<String>,
        output_override: Option<String>,
    ) -> io::Result<(Self, VoiceControl)> {
        let counts = Arc::new(VoiceCounts::default());
        let overrides = Overrides {
            input: input_override,
            output: output_override,
        };
        let (voice, worker) = Self::build(
            platform_opener(),
            platform_lister(),
            tap,
            overrides,
            Some(Arc::clone(&counts)),
            false,
        )?;
        Ok((voice, VoiceControl { counts, worker }))
    }

    fn build(
        open: Opener,
        list: Lister,
        tap: Option<ProcessTap>,
        overrides: Overrides,
        counts: Option<Arc<VoiceCounts>>,
        initial_refresh: bool,
    ) -> io::Result<(Self, Arc<WorkerControl>)> {
        let (media, port) = howl_audio::media().map_err(io::Error::other)?;
        let (events, events_rx) = mpsc::channel();
        let control = Arc::new(WorkerControl::new(overrides, initial_refresh));
        let worker = spawn_worker(
            Arc::clone(&control),
            WorkerInit {
                open,
                list,
                media: Box::new(media),
                tap,
                boundary: port.boundary(),
                loopback: port.loopback_stop(),
                events,
            },
        );
        let voice = Self::over(port, Some(worker), events_rx, counts);
        Ok((voice, control))
    }

    /// Muted, denoising, and with no one speaking. The worker opens no
    /// device before `choose`, so it may start before the mute is set.
    fn over(
        port: Port,
        worker: Option<DeviceWorker>,
        events_rx: mpsc::Receiver<Tagged>,
        counts: Option<Arc<VoiceCounts>>,
    ) -> Self {
        let mute = port.mute();
        mute.set(true);
        port.set_denoise(true);
        let boundary = port.boundary();
        Self {
            talk: port.talk(),
            mute,
            boundary,
            speaking: HashMap::new(),
            played: port.played(),
            last_callback: None,
            // With no worker, nothing opens or closes a device.
            device_running: worker.is_none(),
            worker,
            closing: None,
            events_rx,
            counts,
            port,
        }
    }

    /// Callbacks that stop leave playback inactive; the media itself drops
    /// what it queued once they resume.
    fn poll_playback_liveness(&mut self) {
        let now_played = self.port.played();
        if now_played != self.played {
            self.played = now_played;
            if self.worker.is_none() || self.device_running {
                self.last_callback = Some(Instant::now());
            }
        } else if self.last_callback.is_some_and(|at| at.elapsed() >= HOLD) {
            self.last_callback = None;
        }
    }

    fn playback_active(&self) -> bool {
        (self.worker.is_none() || self.device_running)
            && self.last_callback.is_some_and(|at| at.elapsed() < HOLD)
    }

    /// The model clears everyone's speaking at the same time, so the next
    /// packet of anyone reports them again.
    fn stop_playback(&mut self) {
        self.device_running = false;
        self.last_callback = None;
        self.port.reset_playback();
        self.speaking.clear();
    }
}

// A method with a default counts too: left out, it does nothing, in silence.
#[deny(clippy::missing_trait_methods)]
impl Media for Voice {
    fn output_carries_mic(&self) -> bool {
        howl_audio::OUTPUT_CARRIES_MIC
    }

    fn outputs_without_input(&self) -> &'static [&'static str] {
        howl_audio::OUTPUTS_WITHOUT_INPUT
    }

    fn deliver(&mut self, speaker: u32, frame: u32, packet: &[u8]) {
        if let Some(counts) = &self.counts {
            counts.received.fetch_add(1, Relaxed);
        }
        self.poll_playback_liveness();
        if !self.playback_active() {
            return;
        }
        if !packet.is_empty() && packet.len() <= MAX_PACKET {
            self.port.deliver(speaker, frame, packet);
            self.speaking.entry(speaker).or_default().last = Some(Instant::now());
        }
    }

    /// Not in `speaking`: a share's sound lights no one's ring.
    fn deliver_share(&mut self, speaker: u32, frame: u32, packet: &[u8], picture: Duration) {
        self.poll_playback_liveness();
        if self.playback_active() && !packet.is_empty() && packet.len() <= MAX_PACKET {
            self.port.deliver_share(speaker, frame, packet, picture);
        }
    }

    fn collect(&mut self, send: &mut dyn FnMut(u32, &[u8])) {
        if let (Some(at), Some(worker)) = (self.closing, &self.worker)
            && at <= Instant::now()
        {
            self.closing = None;
            worker.control.close();
        }
        self.poll_playback_liveness();
        let Self {
            port,
            speaking,
            counts,
            ..
        } = self;
        port.collect(|frame, packet| {
            if let Some(counts) = counts {
                counts.sent.fetch_add(1, Relaxed);
            }
            send(frame, packet);
            speaking.entry(MIC).or_default().last = Some(Instant::now());
        });
    }

    /// The worker is told to close only once `closing` has passed.
    fn idle(&self) -> bool {
        (self.worker.as_ref()).is_some_and(|worker| worker.control.idle())
    }

    fn set_mic(&mut self, open: bool) {
        self.mute.set(!open);
        if !open {
            // Model clears `mic_speaking` on `Out::Mic(false)`; remove `MIC`
            // here so both reset together and a fast mute/unmute between polls
            // reports local speech again.
            self.speaking.remove(&MIC);
        }
    }

    fn set_sound(&mut self, on: bool) {
        self.port.set_deafened(!on);
    }

    fn set_gain(&mut self, speaker: u32, gain: f32) {
        self.port.set_gain(speaker, gain);
    }

    fn forget(&mut self, speaker: u32) {
        self.port.forget(speaker);
        self.speaking.remove(&speaker);
    }

    fn hush(&mut self, speaker: u32) {
        self.port.hush(speaker);
        self.speaking.remove(&speaker);
    }

    fn speaking(&mut self, report: &mut dyn FnMut(u32, bool)) {
        self.poll_playback_liveness();
        let active = self.playback_active();
        let now = Instant::now();
        for (&speaker, state) in &mut self.speaking {
            let on = active
                && state
                    .last
                    .is_some_and(|at| now.saturating_duration_since(at) < HOLD);
            if on != state.shown {
                state.shown = on;
                report(speaker, on);
            }
        }
        self.speaking.retain(|_, state| {
            state.shown
                || state
                    .last
                    .is_some_and(|at| now.saturating_duration_since(at) < HOLD)
        });
    }

    fn set_denoise(&mut self, on: bool) {
        self.port.set_denoise(on);
    }

    fn set_bitrate(&mut self, bitrate: u32) {
        self.port.set_bitrate(bitrate);
    }

    fn set_threshold(&mut self, threshold: Threshold) {
        self.port.set_threshold(threshold);
    }

    fn set_metering(&mut self, on: bool) {
        self.port.set_metering(on);
    }

    fn set_loopback(&mut self, on: bool) {
        self.port.set_loopback(on);
    }

    /// What the last frames read, while the callbacks run.
    fn level(&mut self) -> MicLevel {
        self.poll_playback_liveness();
        match self.playback_active() {
            true => self.port.level(),
            false => MicLevel::default(),
        }
    }

    fn set_talk(&mut self, key: Option<bool>) {
        self.talk.set(key);
    }

    fn listen(&mut self, sink: KeySink) -> Result<Box<dyn TalkKeys>, Busy> {
        Ok(Box::new(Listener::start(sink)?))
    }

    fn choose(&mut self, choice: &Choice) {
        self.closing = None;
        if let Some(worker) = &self.worker {
            worker.control.choose(choice.clone());
        }
    }

    fn events(&mut self, report: &mut dyn FnMut(AudioEvent)) {
        let device = self.worker.as_ref().map(|w| w.control.device());
        while let Ok((tag, event)) = self.events_rx.try_recv() {
            match &event {
                // Lists stay true whichever device reported them.
                AudioEvent::Devices { .. } => {}
                // From a device closed since: what it says is over.
                _ if Some(tag) != device => continue,
                AudioEvent::Switched { .. } | AudioEvent::SpeakerOnly { .. } => {
                    self.device_running = true;
                    self.last_callback = Some(Instant::now());
                }
                AudioEvent::Failed(_) => self.stop_playback(),
                AudioEvent::Microphone { .. } => {}
            }
            report(event);
        }
    }

    fn reset_capture(&mut self) {
        self.boundary.cross();
    }

    fn cue(&mut self, cue: Cue) {
        self.port.cue(cue);
        if let Some(at) = &mut self.closing {
            *at = (*at).max(Instant::now() + cue.duration());
        }
    }

    /// Nothing captured needs dropping: no call takes it, and the next
    /// device's first unit crosses the capture boundary. A device that runs
    /// plays on for `TAIL`, the voice silent, for the cue that marks the
    /// end; one still opening never opens.
    fn close_device(&mut self) {
        let running = self.device_running;
        self.stop_playback();
        let Some(worker) = &self.worker else { return };
        if running {
            worker.control.retire();
            self.closing = Some(Instant::now() + TAIL);
        } else {
            worker.control.close();
        }
    }

    fn refresh_devices(&mut self) {
        if let Some(worker) = &self.worker {
            worker.control.refresh();
        }
    }
}

#[cfg(test)]
mod tests;
