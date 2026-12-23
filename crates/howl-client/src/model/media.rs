//! What the media was told of the microphone, the sound and the device,
//! and the speakers it plays.

use super::fx::Fx;
use super::{MIC, Out};
use crate::store::Prefs;
use crate::view::{
    Audio, AudioEvent, AudioPlayback, MicLevel, MicTest, MicTestBlock, Threshold, Update, UserId,
    Volume,
};
use howl_audio::Choice;
use howl_proto::VoiceQuality;

/// The audio path the user chose.
fn choice(prefs: &Prefs) -> Choice {
    Choice {
        input: prefs.input_device.clone(),
        output: prefs.output_device.clone(),
        cancel_echo: prefs.echo_cancel,
    }
}

fn sync<T: Copy + PartialEq>(slot: &mut T, val: T, fx: &mut Fx, out: impl FnOnce(T) -> Out) {
    if val != *slot {
        *slot = val;
        fx.out(out(val));
    }
}

/// 试音 as the user started it. It plays only on the output it runs on,
/// which the user confirmed or which plays at the ear.
struct Test {
    /// The uid of that output; `None` until the device reports one.
    output: Option<String>,
}

pub(super) struct Media {
    /// A page shows the meter.
    metering: bool,
    /// The meter as the media read it last, while `metering`.
    level: MicLevel,
    /// 试音, while it runs; nothing of it is kept.
    test: Option<Test>,
    /// The user is in voice on a server, which holds the device, as of the
    /// last reconcile.
    call: bool,
    /// Whether the microphone itself hears speech.
    mic_speaking: bool,
    /// What the media was last told.
    mic_open: bool,
    sound: bool,
    sent_denoise: bool,
    sent_threshold: Threshold,
    sent_metering: bool,
    sent_loopback: bool,
    /// The device thread stopped 试音's playback since the media was last
    /// told of it.
    loopback_stopped: bool,
    /// The media starts at the default quality's.
    sent_bitrate: u32,
    device_open: bool,
    sent_choice: Choice,
    /// Output UIDs that clear any chosen input on this audio backend.
    outputs_without_input: &'static [&'static str],
    audio: Audio,
    audio_changed: bool,
    /// The blocks as the front end last got them; only a change is sent.
    shown_audio: Option<Audio>,
    shown_level: Option<MicLevel>,
}

impl Media {
    /// The media starts closed and playing with the kept denoise and
    /// threshold; the device opens only once a server enters a channel
    /// or a meter reads it.
    pub(super) fn new(prefs: &Prefs, fx: &mut Fx) -> Self {
        let sound = !prefs.mic.sound_off();
        fx.extend([
            Out::Mic(false),
            Out::Sound(sound),
            Out::Denoise(prefs.denoise),
            Out::Threshold(prefs.threshold),
        ]);
        Self {
            metering: false,
            level: MicLevel::default(),
            test: None,
            call: false,
            mic_speaking: false,
            mic_open: false,
            sound,
            sent_denoise: prefs.denoise,
            sent_threshold: prefs.threshold,
            sent_metering: false,
            sent_loopback: false,
            loopback_stopped: false,
            sent_bitrate: VoiceQuality::default().bitrate(),
            device_open: false,
            sent_choice: choice(prefs),
            outputs_without_input: &[],
            audio: Audio::default(),
            audio_changed: true,
            shown_audio: None,
            shown_level: None,
        }
    }

    /// Applies an event reported by the audio device; whether the device
    /// failed, so no one shows as speaking. The media drops what a device
    /// closed since reports, so while closed only a listing reports: its
    /// error stays until a listing works.
    ///
    /// The device worker stopped 试音's playback before it reported what
    /// runs or a failure, so the output it plays on is known
    /// before it plays again: this tells the media again if it still may.
    pub(super) fn on_audio(&mut self, event: AudioEvent, fx: &mut Fx) -> bool {
        self.audio_changed = true;
        match event {
            AudioEvent::Devices { inputs, outputs } => {
                self.audio.inputs = inputs;
                self.audio.outputs = outputs;
                if !self.device_open {
                    self.audio.error = None;
                }
            }
            AudioEvent::Switched { input, output } => {
                self.audio.active_input = Some(input);
                self.audio.active_output = Some(output);
                self.audio.error = None;
                self.loopback_stopped = true;
            }
            AudioEvent::SpeakerOnly { output, error } => {
                self.audio.active_input = None;
                self.audio.active_output = Some(output);
                self.audio.error = Some(error);
                self.loopback_stopped = true;
            }
            AudioEvent::Failed(error) => {
                self.audio.error = Some(error);
                self.audio.active_input = None;
                self.audio.active_output = None;
                self.loopback_stopped = true;
                if std::mem::take(&mut self.mic_speaking) {
                    fx.server_changed();
                }
                self.settle_test(fx);
                return true;
            }
            AudioEvent::Microphone { allowed } => self.audio.mic_denied = !allowed,
        }
        self.settle_test(fx);
        false
    }

    /// A choice after a device or its microphone failed tries again, also of
    /// the same device.
    pub(super) fn retry_failed_open(&mut self) {
        if self.audio.error.is_some() {
            self.device_open = false;
        }
    }

    /// Whether choosing the output `uid` clears any chosen input.
    pub(super) fn frees(&self, uid: Option<&str>) -> bool {
        uid.is_some_and(|u| self.outputs_without_input.contains(&u))
    }

    pub(super) fn set_outputs_without_input(&mut self, uids: &'static [&'static str]) {
        self.outputs_without_input = uids;
    }

    pub(super) fn set_output_carries_mic(&mut self, on: bool) {
        self.audio.output_carries_mic = on;
    }

    /// A page that asks again keeps the level shown. 试音 ends with the
    /// meter, as the page that shows it went.
    pub(super) fn meter(&mut self, on: bool) {
        if on != self.metering {
            self.metering = on;
            if !on {
                self.test = None;
            }
            self.level = MicLevel::default();
            self.shown_level = None;
        }
    }

    /// A start where it cannot run changes nothing: `Audio::mic_test`
    /// already says why. A start counts as the user's word for the output
    /// that runs then, or for the first one the device reports.
    pub(super) fn mic_test(&mut self, on: bool) {
        if !on {
            self.test = None;
        } else if self.test.is_none() && self.metering && self.test_blocked().is_none() {
            let output = self.audio.active_output.as_ref().map(|o| o.uid.clone());
            self.test = Some(Test { output });
        }
    }

    /// The app went to the background, where no one hears it.
    pub(super) fn background(&mut self) {
        self.test = None;
    }

    fn test_blocked(&self) -> Option<MicTestBlock> {
        let output = self.audio.active_output.as_ref();
        if self.call {
            Some(MicTestBlock::InVoice)
        } else if self.audio.error.is_some() || self.audio.mic_denied {
            Some(MicTestBlock::Device)
        } else if output.is_some_and(|o| o.playback == AudioPlayback::Loudspeaker) {
            Some(MicTestBlock::Loudspeaker)
        } else {
            None
        }
    }

    /// Ends 试音 where it can no longer run, and tells the media and the
    /// front end. An output other than the one it runs on takes it over
    /// only if it plays at the ear: the user's word was for the other.
    /// Until the device reports an output, it plays nothing.
    fn settle_test(&mut self, fx: &mut Fx) {
        let blocked = self.test_blocked();
        if !self.metering || blocked.is_some() {
            self.test = None;
        }
        let active = self.audio.active_output.as_ref();
        if let (Some(test), Some(output)) = (&mut self.test, active) {
            match &test.output {
                Some(uid) if *uid == output.uid => {}
                Some(_) if output.playback != AudioPlayback::Ear => self.test = None,
                _ => test.output = Some(output.uid.clone()),
            }
        }
        let playing = self.test.is_some() && active.is_some();
        // Said again where the device thread stopped it, also when it
        // stays off, so a media that did not stop it stops now.
        if std::mem::take(&mut self.loopback_stopped) && self.sent_loopback {
            self.sent_loopback = playing;
            fx.out(Out::Loopback(playing));
        }
        sync(&mut self.sent_loopback, playing, fx, Out::Loopback);
        let unknown = active.is_none_or(|o| o.playback == AudioPlayback::Unknown);
        let shown = match (&self.test, blocked) {
            (Some(_), _) => MicTest::Running,
            (None, Some(why)) => MicTest::Blocked(why),
            (None, None) if unknown => MicTest::Ask,
            (None, None) => MicTest::Off,
        };
        if self.audio.mic_test != shown {
            self.audio.mic_test = shown;
            self.audio_changed = true;
        }
    }

    pub(super) fn metering(&self) -> bool {
        self.metering
    }

    pub(super) fn on_level(&mut self, level: MicLevel) {
        if self.metering {
            self.level = level;
        }
    }

    pub(super) fn mic_speaking(&self) -> bool {
        self.mic_speaking
    }

    /// A closed mic hears no one.
    pub(super) fn set_mic_speaking(&mut self, on: bool, fx: &mut Fx) {
        self.mic_speaking = on && self.mic_open;
        fx.server_changed();
    }

    /// Before the mic opens, so its first frame goes at the quality of
    /// the channel the server holds this user in.
    pub(super) fn bitrate(&mut self, bitrate: u32, fx: &mut Fx) {
        sync(&mut self.sent_bitrate, bitrate, fx, Out::Bitrate);
    }

    /// Tells the media what differs from what it was told: whether the
    /// mic sends, the sound, the voice gate, the meter and the device a
    /// call or the meter needs.
    pub(super) fn reconcile(&mut self, prefs: &Prefs, open: bool, call: bool, fx: &mut Fx) {
        // First: a call's microphone never plays back to the user.
        self.call = call;
        self.settle_test(fx);
        if open != self.mic_open {
            self.mic_open = open;
            // A closed mic hears nothing, so it never reports the end of
            // the speech it heard last.
            self.mic_speaking &= open;
            fx.server_changed();
            fx.out(Out::Mic(open));
        }
        sync(&mut self.sound, !prefs.mic.sound_off(), fx, Out::Sound);
        sync(&mut self.sent_denoise, prefs.denoise, fx, Out::Denoise);
        sync(
            &mut self.sent_threshold,
            prefs.threshold,
            fx,
            Out::Threshold,
        );
        sync(&mut self.sent_metering, self.metering, fx, Out::Meter);
        // A meter needs the microphone out of a call too.
        if call || self.metering {
            let choice = choice(prefs);
            if !self.device_open || choice != self.sent_choice {
                self.device_open = true;
                self.sent_choice = choice.clone();
                fx.out(Out::Devices(choice));
            }
        } else if self.device_open {
            self.device_open = false;
            self.audio.active_input = None;
            self.audio.active_output = None;
            self.audio.error = None;
            // The next device says again what the system allows.
            self.audio.mic_denied = false;
            self.audio_changed = true;
            self.settle_test(fx);
            // Each server that went offline or out of voice cleared its
            // own rings.
            fx.out(Out::CloseDevice);
        }
    }

    pub(super) fn audio_update(&mut self) -> Option<Update> {
        if !std::mem::take(&mut self.audio_changed)
            || self.shown_audio.as_ref() == Some(&self.audio)
        {
            return None;
        }
        self.shown_audio = Some(self.audio.clone());
        Some(Update::Audio(self.audio.clone()))
    }

    pub(super) fn level_update(&mut self) -> Option<Update> {
        if !self.metering || self.shown_level == Some(self.level) {
            return None;
        }
        self.shown_level = Some(self.level);
        Some(Update::Meter(self.level))
    }
}

/// The speakers the media plays, and how loud each user plays.
pub(super) struct Voices {
    next_speaker: u32,
    /// Only the volumes that differ from the default.
    volumes: Vec<(UserId, Volume)>,
}

impl Voices {
    pub(super) fn new(volumes: Vec<(UserId, Volume)>) -> Self {
        Self {
            next_speaker: MIC,
            volumes,
        }
    }

    /// A speaker id never used before, at `volume`, so the media cannot
    /// mix a new session or watch into the stream of one that ended.
    pub(super) fn new_speaker(&mut self, volume: Volume, fx: &mut Fx) -> u32 {
        self.next_speaker = self.next_speaker.wrapping_add(1).max(MIC + 1);
        if volume != Volume::default() {
            let (speaker, gain) = (self.next_speaker, volume.gain());
            fx.out(Out::Gain { speaker, gain });
        }
        self.next_speaker
    }

    pub(super) fn volume(&self, user: UserId) -> Volume {
        let saved = self.volumes.iter().find(|(u, _)| *u == user);
        saved.map_or(Volume::default(), |(_, v)| *v)
    }

    /// Keeps `volume` for `user`, which is kept only if it is not the
    /// default.
    pub(super) fn set(&mut self, user: UserId, volume: Volume, fx: &mut Fx) {
        self.volumes.retain(|(u, _)| *u != user);
        let kept = (volume != Volume::default()).then_some(volume);
        self.volumes.extend(kept.map(|v| (user, v)));
        fx.write(crate::store::Write::Volume(user, kept));
    }
}
