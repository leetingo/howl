//! Voice settings across platform shapes (Android empty lists, iOS route)
//! and persistence of device choice, noise suppression and echo
//! cancellation across restarts.

use std::sync::{Arc, Mutex};

use crate::support::drive::{WAIT, named, picked, place, start_with, until};
use crate::support::server;
use howl_client::Choice;
use howl_ui::core::{AudioDevice, AudioEvent, Media};
use howl_ui::theme;
use nsh_core::Checked;

#[derive(Default)]
struct FakeState {
    events: Vec<AudioEvent>,
    choices: Vec<Choice>,
    denoise: Vec<bool>,
}

#[derive(Clone, Default)]
struct FakeAudio(Arc<Mutex<FakeState>>);

impl FakeAudio {
    fn with_events(events: Vec<AudioEvent>) -> Self {
        Self(Arc::new(Mutex::new(FakeState {
            events,
            ..FakeState::default()
        })))
    }

    fn push(&self, event: AudioEvent) {
        self.0.lock().unwrap().events.push(event);
    }

    fn last_choice(&self) -> Option<(Option<String>, Option<String>)> {
        let state = self.0.lock().unwrap();
        state
            .choices
            .last()
            .map(|c| (c.input.clone(), c.output.clone()))
    }

    fn last_cancel_echo(&self) -> Option<bool> {
        self.0.lock().unwrap().choices.last().map(|c| c.cancel_echo)
    }

    fn last_denoise(&self) -> Option<bool> {
        self.0.lock().unwrap().denoise.last().copied()
    }
}

impl Media for FakeAudio {
    fn set_denoise(&mut self, on: bool) {
        self.0.lock().unwrap().denoise.push(on);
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

fn dev(uid: &str, name: &str, default: bool) -> AudioDevice {
    AudioDevice {
        uid: uid.into(),
        name: howl_ui::core::DeviceName::Given(name.into()),
        default,
    }
}

#[test]
fn voice_settings_adapt_to_android_and_ios_and_persist_across_restart() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let dir = dirs.path().join("me");
    let fake = FakeAudio::with_events(vec![AudioEvent::Devices {
        inputs: Vec::new(),
        outputs: Vec::new(),
    }]);
    let mut app = start_with(
        crate::support::config(dir.clone(), addr, key, Some(crate::support::invite(addr))),
        fake.clone(),
    );
    until(&mut app, "the room", |a| named(a, "离开").is_some());
    app.press("id:settings").unwrap();
    app.wait_id("role:tab[语音]");

    // Empty lists: pickers hidden, 降噪 and 回声消除 switches still present.
    assert!(named(&app, "输入设备").is_none());
    assert!(named(&app, "输出设备").is_none());
    for name in ["降噪", "回声消除"] {
        assert_eq!(
            named(&app, name).and_then(|n| n.checked),
            Some(Checked::True),
            "{name}"
        );
    }

    // Desktop pickers appear once devices arrive.
    let mic_i = dev("mic-i", "内置麦克风", true);
    let mic_bt = dev("mic-bt", "AirPods 麦", false);
    fake.push(AudioEvent::Devices {
        inputs: vec![mic_i.clone(), mic_bt.clone()],
        outputs: vec![dev("spk-i", "扬声器", true)],
    });
    fake.push(AudioEvent::Switched {
        input: mic_i.clone(),
        output: dev("spk-i", "扬声器", true),
    });
    until(&mut app, "input and output pickers", |a| {
        picked(a, "输入设备").as_deref() == Some("跟随系统（内置麦克风）")
            && picked(a, "输出设备").as_deref() == Some("跟随系统（扬声器）")
    });

    // Pick input and turn off 降噪 and 回声消除, then restart and confirm
    // all three survive.
    app.press("id:input-device >> role:radio[AirPods 麦]")
        .unwrap();
    app.press("role:switch[降噪]").unwrap();
    app.press("role:switch[回声消除]").unwrap();
    until(&mut app, "picked input, denoise and echo off", |a| {
        picked(a, "输入设备").as_deref() == Some("AirPods 麦")
            && named(a, "降噪").and_then(|n| n.checked) == Some(Checked::False)
            && named(a, "回声消除").and_then(|n| n.checked) == Some(Checked::False)
    });
    app.press_window_close("settings").unwrap();
    app.press_window_close("main").unwrap();
    drop(app);

    let fake2 = FakeAudio::with_events(vec![AudioEvent::Devices {
        inputs: vec![mic_i, mic_bt],
        outputs: vec![dev("spk-i", "扬声器", true)],
    }]);
    let mut app2 = start_with(crate::support::first_launch(dir), fake2.clone());
    until(&mut app2, "restarted room", |a| named(a, "离开").is_some());
    app2.press("id:settings").unwrap();
    app2.wait_for_within("role:tab[语音]", WAIT).unwrap();
    until(&mut app2, "persisted voice settings restored", |a| {
        picked(a, "输入设备").as_deref() == Some("AirPods 麦")
            && named(a, "降噪").and_then(|n| n.checked) == Some(Checked::False)
            && named(a, "回声消除").and_then(|n| n.checked) == Some(Checked::False)
    });
    assert_eq!(fake2.last_choice(), Some((Some("mic-bt".into()), None)));
    assert_eq!(fake2.last_cancel_echo(), Some(false));
    assert_eq!(fake2.last_denoise(), Some(false));
}

/// Long device names, as Windows gives them, stay in their own list: the
/// two lists keep the gap between them, and a name too long ends short.
#[test]
fn long_device_names_keep_the_lists_apart() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let mic = dev(
        "mic",
        "Headset Microphone (DualSense Wireless Controller)",
        true,
    );
    let spk = dev("spk", "Realtek Digital Output (Realtek(R) Audio)", true);
    let fake = FakeAudio::with_events(vec![
        AudioEvent::Devices {
            inputs: vec![
                mic.clone(),
                dev("mic-2", "Headset Microphone (INZONE H5 - Chat)", false),
            ],
            outputs: vec![
                spk.clone(),
                dev("spk-2", "PG27UCDM (NVIDIA High Definition Audio)", false),
            ],
        },
        AudioEvent::Switched {
            input: mic,
            output: spk,
        },
    ]);
    let mut app = start_with(
        crate::support::config(
            dirs.path().join("me"),
            addr,
            key,
            Some(crate::support::invite(addr)),
        ),
        fake,
    );
    until(&mut app, "the room", |a| named(a, "离开").is_some());
    app.press("id:settings").unwrap();
    app.wait_id("role:tab[语音]");
    until(&mut app, "both lists", |a| {
        picked(a, "输入设备").is_some() && picked(a, "输出设备").is_some()
    });

    let (input_x, _, input_w, _) = place(&app, "id:input-device");
    let (output_x, _, output_w, _) = place(&app, "id:output-device");
    assert!(
        output_x - (input_x + input_w) >= theme::SPACE_12,
        "the gap: input {input_x}+{input_w}, output {output_x}"
    );
    for (list, x, w, names) in [
        (
            "input-device",
            input_x,
            input_w,
            [
                "Headset Microphone (DualSense Wireless Controller)",
                "Headset Microphone (INZONE H5 - Chat)",
            ],
        ),
        (
            "output-device",
            output_x,
            output_w,
            [
                "Realtek Digital Output (Realtek(R) Audio)",
                "PG27UCDM (NVIDIA High Definition Audio)",
            ],
        ),
    ] {
        for name in names {
            let (tx, _, tw, _) = place(&app, &format!("id:{list} >> text:{name}"));
            assert!(
                tx >= x && tx + tw <= x + w + 0.5,
                "{name} at {tx}+{tw} in {list} at {x}+{w}"
            );
        }
    }
}
