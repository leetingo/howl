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
use nsh_core::prelude::{px, size};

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
        playback: howl_ui::core::AudioPlayback::Unknown,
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
    until(&mut app, "the room", |a| named(a, "离开语音").is_some());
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
    app.press_menu("id:input-device", "AirPods 麦");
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
    until(&mut app2, "restarted room", |a| {
        named(a, "离开语音").is_some()
    });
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

/// Long device names, as Windows gives them, end short in the button,
/// which stays in its row clear of the row's name. The menu has them whole.
#[test]
fn a_long_device_name_stays_in_its_row() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let long = "Headset Microphone (DualSense Wireless Controller, 2.4 GHz USB dongle)";
    let mic = dev("mic", long, true);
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
    until(&mut app, "the room", |a| named(a, "离开语音").is_some());
    app.press("id:settings").unwrap();
    app.wait_id("role:tab[语音]");
    until(&mut app, "both rows", |a| {
        picked(a, "输入设备").is_some() && picked(a, "输出设备").is_some()
    });

    app.press("id:input-device").unwrap();
    let items: Vec<_> = (app.menu().expect("the menu").into_iter())
        .map(|e| e.label)
        .collect();
    assert_eq!(
        items,
        ["跟随系统", long, "Headset Microphone (INZONE H5 - Chat)"]
    );
    app.choose_menu_item(long).unwrap();
    until(&mut app, "the long one chosen", |a| {
        picked(a, "输入设备").as_deref() == Some(long)
    });

    // The switch rows share the box's sides.
    let (switch_x, _, switch_w, _) = place(&app, "role:switch[降噪]");
    let end = switch_x + switch_w;
    for (id, label) in [("input-device", "输入设备"), ("output-device", "输出设备")] {
        let (x, _, w, _) = place(&app, &format!("id:{id}"));
        let (label_x, _, _, _) = place(&app, &format!("text:{label}"));
        assert!(
            (x + w - end).abs() < 0.5,
            "{id} ends at {}, not {end}",
            x + w
        );
        assert_eq!(w, theme::VALUE_WIDTH, "{id}");
        assert!(x > label_x + theme::SPACE_12, "{id} at {x} over its name");
    }
    let (x, _, w, _) = place(&app, "id:input-device");
    let (tx, _, tw, _) = place(&app, &format!("id:input-device >> text:{long}"));
    assert!(tx >= x && tx + tw <= x + w, "{tx}+{tw} in {x}+{w}");
}

/// In the smallest window a long device name ends short, and the row's name
/// stays whole on its line.
#[test]
fn a_long_device_name_leaves_the_row_its_name() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let mic = dev("mic", &"Headset Microphone ".repeat(4), true);
    let fake = FakeAudio::with_events(vec![AudioEvent::Devices {
        inputs: vec![mic.clone()],
        outputs: vec![mic],
    }]);
    let token = Some(crate::support::invite(addr));
    let config = crate::support::config(dirs.path().join("me"), addr, key, token);
    let mut app = start_with(config, fake);
    until(&mut app, "the room", |a| named(a, "离开语音").is_some());
    app.press("id:settings").unwrap();
    app.wait_id("id:input-device");
    let names = ["text:输入设备", "text:输出设备"];
    let whole = names.map(|n| place(&app, n));
    let least = size(
        px(theme::SETTINGS_MIN_WIDTH),
        px(theme::SETTINGS_MIN_HEIGHT),
    );
    app.set_viewport(least).unwrap();
    app.settle();
    let (x, _, w, _) = place(&app, "id:input-device");
    for (name, whole) in names.into_iter().zip(whole) {
        let (left, _, wide, high) = place(&app, name);
        assert_eq!(high, whole.3, "{name} on one line");
        assert!(left + wide < x, "{name} ends at {}", left + wide);
    }
    assert!(x + w <= least.width.0, "the button ends at {}", x + w);
    assert_eq!(w, theme::VALUE_WIDTH);
}

/// The menu stays open while a device comes, and a pick from it holds.
#[test]
fn an_open_device_menu_outlives_a_device_change() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let (mic, usb) = (dev("mic", "内置麦克风", true), dev("usb", "USB 麦", false));
    let outputs = vec![dev("spk", "扬声器", true)];
    let fake = FakeAudio::with_events(vec![AudioEvent::Devices {
        inputs: vec![mic.clone(), usb.clone()],
        outputs: outputs.clone(),
    }]);
    let mut app = start_with(
        crate::support::config(
            dirs.path().join("me"),
            addr,
            key,
            Some(crate::support::invite(addr)),
        ),
        fake.clone(),
    );
    until(&mut app, "the room", |a| named(a, "离开语音").is_some());
    app.press("id:settings").unwrap();
    app.wait_id("id:input-device");
    app.press("id:input-device").unwrap();
    assert!(app.menu().is_some(), "the menu");
    let renamed = dev("mic", "内置麦克风 2", true);
    fake.push(AudioEvent::Devices {
        inputs: vec![renamed, usb, dev("bt", "AirPods 麦", false)],
        outputs,
    });
    until(&mut app, "the change", |a| {
        picked(a, "输入设备").as_deref() == Some("跟随系统（内置麦克风 2）")
    });
    app.choose_menu_item("USB 麦").unwrap();
    until(&mut app, "the pick", |a| {
        picked(a, "输入设备").as_deref() == Some("USB 麦")
    });
}
