use super::*;

#[test]
fn a_server_name_wins_over_the_global_one_and_a_bad_name_is_refused_unsent() {
    let mut t = T::new();
    let server = A;
    let name = Some("Annie".into());
    t.act(Action::SetServerName { server, name });
    let out = t.act(Action::Connect(A));
    assert!(matches!(&out[0], Out::Dial { name, .. } if name == "Annie"));
    t.act(Action::Disconnect(A));
    t.act(Action::SetServerName { server, name: None });
    t.act(Action::SetName(" ".into()));
    let out = t.act(Action::Connect(A));
    assert!(!out.iter().any(|o| matches!(o, Out::Dial { .. })));
    assert_eq!(t.server(A).status, Status::Refused(Refusal::BadName));
}

/// Adding a saved server again moves it to the new address and keeps the
/// user's name there. Until the server names itself, it goes by the new
/// host, after a restart too; a named server keeps its name.
#[test]
fn adding_a_saved_server_again_keeps_its_name() {
    let mut t = T::new();
    let name = Some("Ann on A".to_string());
    t.act(Action::SetServerName {
        server: A,
        name: name.clone(),
    });
    let again = |t: &mut T, addr: &str| {
        t.act(Action::AddServer {
            key: A,
            addr: addr.into(),
            invite: None,
            channel: None,
        })
    };
    again(&mut t, "new:1");
    let a = t.server(A);
    assert_eq!(
        (a.addr.as_str(), a.label.as_str(), a.name),
        ("new:1", "new", name)
    );
    let restarted = Model::new(
        ME,
        t.store.load(ME).unwrap(),
        Cache::empty("/images".into()),
    );
    let a = restarted.servers.iter().find(|e| e.saved.key == A).unwrap();
    assert_eq!(restarted.server(a).label, "new");

    let link = t.online(A, vec![]);
    let named = ServerInfo {
        name: Some("西湖".into()),
        ..two_channels()
    };
    t.msg(A, link, ServerMsg::Server(named));
    again(&mut t, "other:1");
    assert_eq!(t.server(A).label, "西湖");
}

/// The choice lasts across starts: the servers kept connected come back
/// and the mic goes to the one chosen, not to the first online.
#[test]
fn the_server_chosen_for_the_mic_is_kept_across_starts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("howl.db");
    let mut t = T::with(Store::open(&path, ME).unwrap());
    t.online(A, vec![]);
    t.online(B, vec![]);
    t.act(Action::SetActive(B));
    drop(t);
    let store = Store::open(&path, ME).unwrap();
    let mut t = T {
        m: Model::new(ME, store.load(ME).unwrap(), Cache::empty("/images".into())),
        store,
        now: Instant::now(),
        files: Vec::new(),
        bad_files: HashSet::new(),
        news: Vec::new(),
    };
    assert_eq!(t.active(), Some(B));
    let out = t.m.take_out();
    let a = T::dialed(&out, A);
    assert_eq!(
        t.welcome(A, a, &["Lobby"]),
        [
            Out::Send(A, ClientMsg::Extensions),
            set_state(A, true, false),
            Out::Devices(Choice {
                input: None,
                output: None,
                ..Choice::default()
            }),
        ]
    );
}

/// Every setting the user changes comes back the same after a restart.
#[test]
fn every_setting_lasts_across_a_restart() {
    use howl_audio::trigger::{Bindings, Hotkey, Key, Trigger};

    use crate::view::Transmit;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("howl.db");
    let mut t = T::with(Store::open(&path, ME).unwrap());
    let quiet = Volume {
        db: -6,
        muted: false,
    };
    let key = Trigger::Key(Key::from_usage(0x68).unwrap());
    let out = t.act(set_avatar(None));
    t.made(&out, Ok(face(1)));
    for action in [
        Action::SetName("Bo".into()),
        Action::SetActive(B),
        Action::SetInputDevice(Some("mic-usb".into())),
        Action::SetOutputDevice(Some("spk-dac".into())),
        Action::SetDenoise(false),
        Action::SetTransmit(Transmit::Key),
        Action::SetThreshold(Threshold::Level(-30)),
        Action::SetKey(Hotkey::Talk, Some(key)),
        Action::SetKey(
            Hotkey::Deafen,
            Some(Trigger::Key(Key::from_usage(0x69).unwrap())),
        ),
        Action::SetCues(false),
        Action::SetNotify(false),
        Action::ShareQuality(ShareQuality::P720),
        Action::ShareFps(ShareFps::F30),
        Action::ShareBitrate(ShareBitrate::M4),
        Action::SetShareVolume(quiet),
        Action::SetShareSound(false),
        Action::SetMuted(true),
        Action::SetAvailability(Availability::Busy),
        Action::SetNote(Some("开会".into())),
        Action::SetShareGame(true),
    ] {
        t.act(action);
    }
    let set = Settings {
        me: ME,
        name: "Bo".into(),
        muted: true,
        sound_off: false,
        active: Some(B),
        talking_to: None,
        input_device: Some("mic-usb".into()),
        output_device: Some("spk-dac".into()),
        denoise: false,
        echo_cancel: true,
        cues: false,
        notify: false,
        availability: Availability::Busy,
        note: Some("开会".into()),
        share_game: true,
        avatar: None,
        transmit: Transmit::Key,
        threshold: Threshold::Level(-30),
        keys: {
            let mut keys = Bindings::default();
            keys.set(Hotkey::Talk, Some(key));
            keys.set(
                Hotkey::Deafen,
                Some(Trigger::Key(Key::from_usage(0x69).unwrap())),
            );
            keys
        },
        share_quality: ShareQuality::P720,
        share_fps: ShareFps::F30,
        share_bitrate: ShareBitrate::M4,
        share_volume: quiet,
        share_sound: false,
        preview: false,
    };
    let avatar = |s: &Settings| s.avatar.as_ref().map(|i| i.hash);
    let no_avatar = |s: Settings| Settings { avatar: None, ..s };
    let before = t.settings();
    assert_eq!(avatar(&before), Some(hash(1)));
    assert_eq!(no_avatar(before), set);
    drop(t);
    let store = Store::open(&path, ME).unwrap();
    let mut t = T {
        m: Model::new(ME, store.load(ME).unwrap(), Cache::empty("/images".into())),
        store,
        now: Instant::now(),
        files: Vec::new(),
        bad_files: HashSet::new(),
        news: Vec::new(),
    };
    let after = t.settings();
    assert_eq!(avatar(&after), Some(hash(1)));
    assert_eq!(no_avatar(after), set);
}
