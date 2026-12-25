//! Devices that report what a test gives them, and keep what the app asked.

use std::sync::{Arc, Mutex};

use howl_client::Choice;
use howl_ui::core::{AudioDevice, AudioEvent, Cue, Media};

#[derive(Default)]
struct FakeState {
    events: Vec<AudioEvent>,
    choices: Vec<Choice>,
    denoise: Vec<bool>,
    refreshes: usize,
    cues: Vec<Cue>,
}

#[derive(Clone, Default)]
pub struct FakeAudio(Arc<Mutex<FakeState>>);

impl FakeAudio {
    pub fn with_events(events: Vec<AudioEvent>) -> Self {
        Self(Arc::new(Mutex::new(FakeState {
            events,
            ..FakeState::default()
        })))
    }

    pub fn push(&self, event: AudioEvent) {
        self.0.lock().unwrap().events.push(event);
    }

    pub fn last_choice(&self) -> Option<(Option<String>, Option<String>)> {
        let state = self.0.lock().unwrap();
        state
            .choices
            .last()
            .map(|c| (c.input.clone(), c.output.clone()))
    }

    pub fn last_cancel_echo(&self) -> Option<bool> {
        self.0.lock().unwrap().choices.last().map(|c| c.cancel_echo)
    }

    pub fn last_denoise(&self) -> Option<bool> {
        self.0.lock().unwrap().denoise.last().copied()
    }

    pub fn refreshes(&self) -> usize {
        self.0.lock().unwrap().refreshes
    }

    pub fn cues(&self) -> Vec<Cue> {
        self.0.lock().unwrap().cues.clone()
    }
}

impl Media for FakeAudio {
    fn set_denoise(&mut self, on: bool) {
        self.0.lock().unwrap().denoise.push(on);
    }

    fn cue(&mut self, cue: Cue) {
        self.0.lock().unwrap().cues.push(cue);
    }

    fn refresh_devices(&mut self) {
        self.0.lock().unwrap().refreshes += 1;
    }

    fn choose(&mut self, choice: &Choice) {
        self.0.lock().unwrap().choices.push(choice.clone());
    }

    fn events(&mut self, report: &mut dyn FnMut(AudioEvent)) {
        let pending = std::mem::take(&mut self.0.lock().unwrap().events);
        for e in pending {
            report(e);
        }
    }
}

pub fn dev(uid: &str, name: &str, default: bool) -> AudioDevice {
    AudioDevice {
        uid: uid.into(),
        name: howl_ui::core::DeviceName::Given(name.into()),
        default,
        playback: howl_ui::core::AudioPlayback::Unknown,
    }
}
