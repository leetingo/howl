//! 试音 beside 激活阈值's meter: in voice and on the loudspeaker the
//! reason stands in its place; out of voice, still connected,
//! on headphones, a press plays the microphone back until a second press
//! or the page closes. On an output whose type does not say where it
//! plays, a press asks first.

use std::sync::{Arc, Mutex};

use crate::support::drive::{named, start_with, until};
use crate::support::server;
use howl_client::Choice;
use howl_ui::core::{AudioDevice, AudioEvent, AudioPlayback, DeviceName, Media, MicLevel};
use nsh_testing::DialogAnswer;

#[derive(Default)]
struct Heard {
    metering: bool,
    loopback: bool,
    /// Where the output the next open runs on plays.
    playback: AudioPlayback,
    events: Vec<AudioEvent>,
}

/// A microphone at -20 dBFS on an output the test names, and what the
/// core asked of it.
#[derive(Clone, Default)]
struct Mic(Arc<Mutex<Heard>>);

impl Mic {
    fn loopback(&self) -> bool {
        self.0.lock().unwrap().loopback
    }

    fn metering(&self) -> bool {
        self.0.lock().unwrap().metering
    }

    /// The device runs on the output `uid`, which plays as `playback` says.
    fn output(&self, uid: &str, playback: AudioPlayback) {
        let mut heard = self.0.lock().unwrap();
        heard.playback = playback;
        heard.events.push(running(uid, playback));
    }
}

fn running(uid: &str, playback: AudioPlayback) -> AudioEvent {
    let device = |uid: &str, playback| AudioDevice {
        uid: uid.into(),
        name: DeviceName::Given(uid.into()),
        default: true,
        playback,
    };
    AudioEvent::Switched {
        input: device("mic", AudioPlayback::Unknown),
        output: device(uid, playback),
    }
}

impl Media for Mic {
    fn set_metering(&mut self, on: bool) {
        self.0.lock().unwrap().metering = on;
    }

    fn set_loopback(&mut self, on: bool) {
        self.0.lock().unwrap().loopback = on;
    }

    fn level(&mut self) -> MicLevel {
        MicLevel {
            db: -20,
            open: true,
        }
    }

    fn choose(&mut self, _: &Choice) {
        let mut heard = self.0.lock().unwrap();
        let event = running("out", heard.playback);
        heard.events.push(event);
    }

    fn events(&mut self, report: &mut dyn FnMut(AudioEvent)) {
        let pending = std::mem::take(&mut self.0.lock().unwrap().events);
        pending.into_iter().for_each(report);
    }
}

/// `why` stands in the button's place.
fn off(app: &nsh_testing::Headless, why: &str) -> bool {
    named(app, "试音").is_none() && app.screen().texts().contains(&why)
}

/// Drives `flows::MIC_TEST`.
#[test]
fn the_mic_test_plays_out_of_voice_on_headphones_until_it_ends() {
    crate::support::drives(&[howl_ui::flows::MIC_TEST]);
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let mic = Mic::default();
    mic.0.lock().unwrap().playback = AudioPlayback::Loudspeaker;
    let mut app = start_with(
        crate::support::config(
            dirs.path().join("me"),
            addr,
            key,
            Some(crate::support::invite(addr)),
        ),
        mic.clone(),
    );
    until(&mut app, "the room", |a| named(a, "离开语音").is_some());
    app.press("id:settings").unwrap();
    app.wait_id("role:tab[语音]");
    until(&mut app, "off in voice", |a| off(a, "语音中无法试音"));
    // 离开语音 keeps the server connected: 试音 needs no disconnect.
    app.press("role:button[离开语音]").unwrap();
    until(&mut app, "out of voice, connected", |a| {
        named(a, "加入语音").is_some()
    });
    until(&mut app, "off on the loudspeaker", |a| {
        mic.metering() && off(a, "请戴上耳机再试音")
    });
    mic.output("out", AudioPlayback::Ear);
    until(&mut app, "on with headphones", |a| {
        named(a, "试音").is_some_and(|n| !n.disabled) && named(a, "请戴上耳机再试音").is_none()
    });
    app.press("role:button[试音]").unwrap();
    until(&mut app, "the test runs", |a| {
        mic.loopback() && named(a, "停止试音").is_some()
    });
    app.press("role:button[停止试音]").unwrap();
    until(&mut app, "a press ends it", |a| {
        !mic.loopback() && named(a, "试音").is_some()
    });
    app.press("role:button[试音]").unwrap();
    until(&mut app, "the test runs again", |_| mic.loopback());
    // Headphones out: the loudspeaker ends it.
    mic.output("out", AudioPlayback::Loudspeaker);
    until(&mut app, "the loudspeaker ends it", |a| {
        !mic.loopback() && off(a, "请戴上耳机再试音")
    });
    // An output of no known type: a press asks, and only a yes starts it.
    app.answer_dialogs_myself();
    mic.output("jack", AudioPlayback::Unknown);
    until(&mut app, "on again", |a| {
        named(a, "试音").is_some_and(|n| !n.disabled)
    });
    app.press("role:button[试音]").unwrap();
    until(&mut app, "the question", |a| a.pending_dialog().is_some());
    assert_eq!(
        app.pending_dialog().unwrap().title.as_deref(),
        Some("请先戴上耳机")
    );
    app.answer_dialog(DialogAnswer::Press("取消".into()))
        .unwrap();
    until(&mut app, "a no starts nothing", |a| {
        a.pending_dialog().is_none() && named(a, "试音").is_some()
    });
    assert!(!mic.loopback());
    app.press("role:button[试音]").unwrap();
    until(&mut app, "the question again", |a| {
        a.pending_dialog().is_some()
    });
    app.answer_dialog(DialogAnswer::Press("开始试音".into()))
        .unwrap();
    until(&mut app, "the test runs once more", |a| {
        mic.loopback() && named(a, "停止试音").is_some()
    });
    app.press_window_close("settings").unwrap();
    until(&mut app, "the closed page ends it", |_| {
        !mic.loopback() && !mic.metering()
    });
}
