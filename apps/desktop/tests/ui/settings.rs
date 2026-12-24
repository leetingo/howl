//! The settings window: it opens from this user's row, its pages switch,
//! 语音 shows each side's device and drives noise suppression, echo
//! cancellation and audio errors, 提示音 silences the cues and 消息通知 switches, the appearance
//! pick holds and is kept for the next start, the global name reaches the
//! core, and one server's own name can be set and cleared. 个人资料 follows a
//! server's name while it shows.

use std::sync::{Arc, Mutex};

use crate::support::drive::{named, packed, picked, place, start, start_on, start_with, until};
use crate::support::{Peer, members_only_server, server};
use howl_client::{Action, AdminChange, Choice};
use howl_ui::core::{AudioDevice, AudioDirection, AudioError, AudioEvent, Cue, Media};
use howl_ui::theme::Theme;
use nsh_core::platform::Os;
use nsh_core::{AccessibilityRole, Checked};
use nsh_testing::Headless;

#[derive(Default)]
struct FakeState {
    events: Vec<AudioEvent>,
    choices: Vec<Choice>,
    denoise: Vec<bool>,
    refreshes: usize,
    cues: Vec<Cue>,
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

    fn refreshes(&self) -> usize {
        self.0.lock().unwrap().refreshes
    }

    fn cues(&self) -> Vec<Cue> {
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

fn dev(uid: &str, name: &str, default: bool) -> AudioDevice {
    AudioDevice {
        uid: uid.into(),
        name: howl_ui::core::DeviceName::Given(name.into()),
        default,
        playback: howl_ui::core::AudioPlayback::Unknown,
    }
}

/// A Mac or PC whose microphone the user denied: the call says so in place
/// of the mic key, and 语音 opens the system's page for it until it is
/// allowed.
#[test]
fn a_denied_microphone_shows_in_the_call_and_opens_the_system_settings() {
    for (os, url) in [
        (
            Os::MacOs,
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone",
        ),
        (Os::Windows, "ms-settings:privacy-microphone"),
    ] {
        let (addr, key) = server();
        let dirs = tempfile::tempdir().unwrap();
        let fake = FakeAudio::with_events(vec![]);
        let invite = Some(crate::support::invite(addr));
        let mut config = crate::support::config(dirs.path().join("me"), addr, key, invite);
        config.media = Some(Box::new(fake.clone()));
        let mut app = start_on(os, config);
        until(&mut app, "the room", |a| named(a, "离开语音").is_some());
        fake.push(AudioEvent::Switched {
            input: dev("mic", "麦克风阵列", true),
            output: dev("spk", "扬声器", true),
        });
        fake.push(AudioEvent::Microphone { allowed: false });
        until(&mut app, "the denial in the call", |a| {
            named(a, "未允许使用麦克风").is_some() && named(a, "闭麦").is_none()
        });

        app.press("id:mic").unwrap();
        app.wait_id("id:allow-mic");
        app.press("id:allow-mic").unwrap();
        until(&mut app, "the system's page", |a| {
            a.screen().opened_urls().iter().any(|u| u == url)
        });

        fake.push(AudioEvent::Microphone { allowed: true });
        until(&mut app, "the microphone back", |a| {
            named(a, "未允许使用麦克风").is_none() && named(a, "打开系统设置").is_none()
        });
        assert!(named(&app, "闭麦").is_some(), "{os:?}");
    }
}

#[test]
fn settings_open_from_the_own_row_and_each_tab_applies() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let dir = dirs.path().join("me");
    let mic_builtin = dev("mic-builtin", "内置麦克风", true);
    let mic_usb = dev("mic-usb", "USB 麦", false);
    let spk_builtin = dev("spk-builtin", "内置扬声器", true);
    let spk_hp = dev("spk-hp", "耳机", false);
    let fake = FakeAudio::with_events(vec![AudioEvent::Devices {
        inputs: vec![mic_builtin.clone(), mic_usb.clone()],
        outputs: vec![spk_builtin.clone(), spk_hp.clone()],
    }]);
    let mut app = start_with(
        crate::support::config(dir.clone(), addr, key, Some(crate::support::invite(addr))),
        fake.clone(),
    );
    until(&mut app, "the room", |a| named(a, "离开语音").is_some());
    until(&mut app, "the cue of joining", |_| {
        fake.cues() == [Cue::Join]
    });

    // Audio failure shows in the user panel (mic button + alert)
    // before opening settings, and clears when Switched arrives.
    fake.push(AudioEvent::Failed(AudioError::NoDevice(
        AudioDirection::Input,
    )));
    until(&mut app, "audio failure in the user panel", |a| {
        let nodes = crate::support::drive::nodes(a);
        nodes
            .iter()
            .any(|n| n.role == Some(AccessibilityRole::Alert) && n.name == "未找到输入设备")
            && nodes
                .iter()
                .any(|n| n.role == Some(AccessibilityRole::Button) && n.name == "未找到输入设备")
    });
    // The broken mic opens settings, which list the devices anew.
    let before = fake.refreshes();
    app.press("id:mic").unwrap();
    app.wait_id("role:tab[语音]");
    until(&mut app, "a refresh from the mic", |_| {
        fake.refreshes() == before + 1
    });
    app.press_window_close("settings").unwrap();
    fake.push(AudioEvent::Switched {
        input: mic_builtin.clone(),
        output: spk_builtin.clone(),
    });
    until(&mut app, "audio failure cleared in the user panel", |a| {
        named(a, "未找到输入设备").is_none() && named(a, "闭麦").is_some()
    });

    app.press("id:settings").unwrap();
    app.wait_id("role:tab[语音]");
    assert!(app.window_ids().unwrap().contains(&"settings".to_owned()));
    until(&mut app, "a refresh from the settings button", |_| {
        fake.refreshes() == before + 2
    });

    // 语音 first: both devices follow the system, and 降噪 and 回声消除
    // start on.
    until(&mut app, "input and output pickers", |a| {
        picked(a, "输入设备").as_deref() == Some("跟随系统（内置麦克风）")
            && picked(a, "输出设备").as_deref() == Some("跟随系统（内置扬声器）")
    });
    assert_eq!(
        named(&app, "降噪").and_then(|n| n.checked),
        Some(Checked::True)
    );
    assert_eq!(fake.last_denoise(), Some(true));
    assert_eq!(
        named(&app, "回声消除").and_then(|n| n.checked),
        Some(Checked::True)
    );

    // Picking input and output reaches the media and shows the device.
    app.press_menu("id:input-device", "USB 麦");
    until(&mut app, "USB mic selected", |a| {
        picked(a, "输入设备").as_deref() == Some("USB 麦")
    });
    assert_eq!(fake.last_choice(), Some((Some("mic-usb".into()), None)));

    app.press_menu("id:output-device", "耳机");
    until(&mut app, "headphones selected", |a| {
        picked(a, "输出设备").as_deref() == Some("耳机")
    });
    assert_eq!(
        fake.last_choice(),
        Some((Some("mic-usb".into()), Some("spk-hp".into())))
    );

    // Toggling 降噪 off reaches the media.
    app.press("role:switch[降噪]").unwrap();
    until(&mut app, "denoise off", |a| {
        named(a, "降噪").and_then(|n| n.checked) == Some(Checked::False)
    });
    assert_eq!(fake.last_denoise(), Some(false));

    // Toggling 回声消除 off reaches the device.
    assert_eq!(fake.last_cancel_echo(), Some(true));
    app.press("role:switch[回声消除]").unwrap();
    until(&mut app, "echo cancellation off", |a| {
        named(a, "回声消除").and_then(|n| n.checked) == Some(Checked::False)
            && fake.last_cancel_echo() == Some(false)
    });

    // Unplugging the chosen mic shows the device that runs instead and,
    // under the row's name, 原设备已断开, while the saved choice stays: the
    // menu checks none.
    fake.push(AudioEvent::Devices {
        inputs: vec![mic_builtin.clone()],
        outputs: vec![spk_builtin.clone(), spk_hp.clone()],
    });
    until(&mut app, "the running mic and the note", |a| {
        picked(a, "输入设备").as_deref() == Some("内置麦克风") && a.screen().shows("原设备已断开")
    });
    let (_, name_y, _, _) = place(&app, "text:输入设备");
    let (_, note_y, _, _) = place(&app, "text:原设备已断开");
    assert!(note_y > name_y, "the note under the row's name");
    // The call bar has no place for a note: one line says both.
    app.press("id:audio").unwrap();
    until(&mut app, "both in one line in the call bar", |a| {
        a.screen().shows("原设备已断开（当前：内置麦克风）")
    });
    app.press("id:audio").unwrap();
    app.press("id:input-device").unwrap();
    let items = app.menu().expect("the menu");
    assert!(items.iter().all(|e| e.checked != Some(true)), "{items:?}");
    app.choose_menu_item("跟随系统").unwrap();
    until(&mut app, "the system's mic, no note", |a| {
        picked(a, "输入设备").as_deref() == Some("跟随系统（内置麦克风）")
            && !a.screen().shows("原设备已断开")
    });

    // Audio failure shows an alert, and Switched clears it.
    fake.push(AudioEvent::Failed(AudioError::NoDevice(
        AudioDirection::Input,
    )));
    until(&mut app, "audio failure alert", |a| {
        named(a, "未找到输入设备").is_some()
    });
    fake.push(AudioEvent::Switched {
        input: mic_builtin,
        output: spk_hp,
    });
    until(&mut app, "audio failure cleared", |a| {
        named(a, "未找到输入设备").is_none()
    });

    // 通知: both on; with 提示音 off a mute plays nothing.
    app.press("role:tab[通知]").unwrap();
    let checked = |a: &Headless, name| named(a, name).and_then(|n| n.checked);
    until(&mut app, "both switches on", |a| {
        checked(a, "提示音") == Some(Checked::True) && checked(a, "消息通知") == Some(Checked::True)
    });
    app.press("role:switch[提示音]").unwrap();
    until(&mut app, "提示音 off", |a| {
        checked(a, "提示音") == Some(Checked::False)
    });
    app.press("role:switch[消息通知]").unwrap();
    until(&mut app, "消息通知 off", |a| {
        checked(a, "消息通知") == Some(Checked::False)
    });
    app.press("id:mic").unwrap();
    until(&mut app, "muted", |a| named(a, "取消闭麦").is_some());
    assert_eq!(fake.cues(), [Cue::Join], "a cue with 提示音 off");
    app.press("role:switch[提示音]").unwrap();
    until(&mut app, "提示音 on", |a| {
        checked(a, "提示音") == Some(Checked::True)
    });
    app.press("id:mic").unwrap();
    until(&mut app, "the cue of unmuting", |_| {
        fake.cues() == [Cue::Join, Cue::Unmute]
    });

    // 外观: the pick holds and is kept beside the client's files.
    app.press("role:tab[外观]").unwrap();
    app.press("role:radio[夜间]").unwrap();
    until(&mut app, "the dark pick", |a| {
        named(a, "夜间").is_some_and(|n| n.checked == Some(Checked::True))
    });
    assert_eq!(
        std::fs::read_to_string(dir.join("appearance")).unwrap(),
        "dark"
    );
    assert!(named(&app, "清透").is_some_and(|n| n.checked == Some(Checked::False)));
    // The fill under the pointer is the new theme's in a window open since
    // before the pick.
    let fill = |a: &Headless| {
        let style = a.screen().view_style("id:add").unwrap();
        style.unwrap().background_color
    };
    let dark = Theme::Dark.palette();
    assert_eq!(fill(&app), Some(packed(dark.fill_selected)));
    app.hover("id:add").unwrap();
    until(&mut app, "the dark fill under the pointer", |a| {
        fill(a) == Some(packed(dark.fill_key))
    });

    // 个人资料: the global name applies on Enter. The servers are closed at
    // first and say how many differ; a server's own name is empty while it
    // is the global one.
    app.press("role:tab[个人资料]").unwrap();
    app.wait_id("id:server-names");
    let differ = |a: &Headless| picked(a, "在各服务器显示为");
    assert_eq!(differ(&app).as_deref(), Some("与全局相同"));
    assert_eq!(app.count("label:杭州的名字"), 0, "closed");
    assert!(
        named(&app, "显示正在玩的游戏").is_none(),
        "nothing here reads the game"
    );
    app.clear("label:名字").unwrap();
    app.type_text("label:名字", "林舟舟").unwrap();
    app.submit("label:名字").unwrap();
    until(&mut app, "the global name on the card", |a| {
        a.screen().input_text("label:名字").unwrap() == Some("林舟舟") && a.screen().shows("林舟舟")
    });
    app.press("id:server-names").unwrap();
    assert_eq!(
        app.screen().input_text("label:杭州的名字").unwrap(),
        Some("")
    );
    app.type_text("label:杭州的名字", "舟").unwrap();
    app.submit("label:杭州的名字").unwrap();
    until(&mut app, "the server's name", |a| {
        a.screen().input_text("label:杭州的名字").unwrap() == Some("舟")
            && differ(a).as_deref() == Some("1 个不同")
    });
    app.clear("label:杭州的名字").unwrap();
    app.submit("label:杭州的名字").unwrap();
    until(&mut app, "the server's name cleared", |a| {
        a.screen().input_text("label:杭州的名字").unwrap() == Some("")
            && differ(a).as_deref() == Some("与全局相同")
    });
    // Closed again each time the page shows.
    app.press("role:tab[外观]").unwrap();
    app.press("role:tab[个人资料]").unwrap();
    app.wait_id("id:server-names");
    assert_eq!(app.count("label:杭州的名字"), 0, "closed again");
}

/// A server that names itself while 个人资料 shows has its name there at
/// once: in the row and in what a screen reader hears of the row's field.
#[test]
fn the_profile_follows_a_server_name() {
    let (addr, key, admin) = members_only_server();
    let dirs = tempfile::tempdir().unwrap();
    let boss = Peer::join_with_invite(
        &dirs.path().join("boss"),
        addr,
        key,
        "老许",
        0,
        false,
        Some(admin),
    );
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(boss.invite()),
    ));
    until(&mut app, "the room", |a| named(a, "离开语音").is_some());
    app.press("id:settings").unwrap();
    app.press("role:tab[个人资料]").unwrap();
    app.press("id:server-names").unwrap();
    // Unnamed, the server goes by its host.
    let host = addr.ip().to_string();
    let field = |a: &Headless, server: &str| {
        a.screen()
            .input_text(&format!("label:{server}的名字"))
            .unwrap()
            .is_some()
    };
    until(&mut app, "the row by the host", |a| field(a, &host));
    boss.client.act(Action::Admin {
        server: key,
        change: AdminChange::ServerName("西湖".into()),
    });
    until(&mut app, "the row by the name", |a| {
        field(a, "西湖") && a.screen().count(&format!("text:{host}")) == Ok(0)
    });
}
