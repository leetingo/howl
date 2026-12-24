//! What the client keeps in its config directory across restarts.

use std::sync::Arc;

use crate::common::{TestServer, User};
use howl_client::trigger::Bindings;
use howl_client::{
    Action, AudioDevice, AudioDirection, AudioError, AudioEvent, ChannelId, Choice, Draft,
    Settings, ShareBitrate, ShareFps, ShareQuality, Threshold, Transmit, Volume,
};

/// Servers, names, volumes, the mic and every setting, the share's
/// included, survive a restart.
#[test]
fn servers_names_volumes_and_the_mic_survive_a_restart() {
    let (one, two) = (TestServer::start(&["Lobby"]), TestServer::start(&["Lobby"]));
    let (d1, d2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut bob = User::start(d2.path(), "Bob", &[&one]);
    bob.act(Action::Connect(one.key()));
    bob.until("online", |u| u.online(one.key()));
    let b = bob.me();

    let ann = User::start(d1.path(), "Ann", &[&one, &two]);
    let name = Some("Annie".to_string());
    ann.act(Action::SetServerName {
        server: two.key(),
        name: name.clone(),
    });
    let volume = Volume {
        db: -6,
        muted: true,
    };
    ann.act(Action::SetVolume { user: b, volume });
    ann.act(Action::SetMuted(true));
    ann.act(Action::SetSoundOff(true));
    ann.act(Action::SetInputDevice(Some("mic-usb".into())));
    ann.act(Action::SetOutputDevice(Some("spk-dac".into())));
    ann.act(Action::SetDenoise(false));
    ann.act(Action::SetEchoCancel(false));
    ann.act(Action::SetThreshold(Threshold::Level(-35)));
    ann.act(Action::SetCues(false));
    ann.act(Action::SetNotify(false));
    let share_volume = Volume {
        db: -12,
        muted: true,
    };
    ann.act(Action::ShareQuality(ShareQuality::P720));
    ann.act(Action::ShareFps(ShareFps::F30));
    ann.act(Action::ShareBitrate(ShareBitrate::M4));
    ann.act(Action::SetShareVolume(share_volume));
    ann.act(Action::SetShareSound(false));
    ann.act(Action::RemoveServer(one.key()));
    ann.act(one.add());
    drop(ann);

    let mut ann = User::open(d1.path());
    ann.until("both servers", |u| u.servers.len() == 2);
    let kept: Vec<_> = (ann.servers.iter())
        .map(|s| (s.key, s.addr.clone(), s.name.clone()))
        .collect();
    let removed_and_added_again = (one.key(), one.addr.to_string(), None);
    assert_eq!(
        kept,
        [
            (two.key(), two.addr.to_string(), name),
            removed_and_added_again
        ]
    );
    let me = ann.me();
    let settings = |muted, sound_off| Settings {
        me,
        name: "Ann".into(),
        muted,
        sound_off,
        active: None,
        talking_to: None,
        input_device: Some("mic-usb".into()),
        output_device: Some("spk-dac".into()),
        denoise: false,
        echo_cancel: false,
        avatar: None,
        transmit: Transmit::Voice,
        threshold: Threshold::Level(-35),
        keys: Bindings::default(),
        cues: false,
        notify: false,
        availability: howl_client::Availability::Online,
        note: None,
        share_game: false,
        share_quality: ShareQuality::P720,
        share_fps: ShareFps::F30,
        share_bitrate: ShareBitrate::M4,
        share_volume,
        share_sound: false,
        preview: false,
    };
    ann.until("the settings", |u| u.settings == Some(settings(true, true)));
    ann.until("the device silent", |u| u.media.device(|d| !d.sound));
    ann.until(
        "persisted denoise and threshold reached media without opening device",
        |u| {
            u.media.device(|d| {
                d.denoise == Some(false)
                    && d.threshold == Some(Threshold::Level(-35))
                    && d.choices.is_empty()
            })
        },
    );
    ann.act(Action::SetSoundOff(false));
    ann.until("muted as before", |u| {
        u.settings == Some(settings(true, false))
    });

    ann.act(Action::Connect(one.key()));
    ann.until("Bob at -6 dB, muted for Ann", |u| {
        u.member(one.key(), b).is_some_and(|m| m.volume == volume)
    });
    ann.until(
        "persisted device choice reached media on entering channel",
        |u| {
            u.media.device(|d| {
                d.choices.first()
                    == Some(&Choice {
                        input: Some("mic-usb".into()),
                        output: Some("spk-dac".into()),
                        cancel_echo: false,
                    })
            })
        },
    );
    let to_media = ann.media.device(|d| d.gains.clone());
    assert_eq!(to_media.iter().map(|g| g.1).collect::<Vec<_>>(), [0.0]);
}

/// A draft is on the disk once the app is in the background, where the
/// system may end it without a word, and one typed right before the client
/// ends is there too. The next start tells both.
#[test]
fn a_draft_survives_a_kill_in_the_background_and_a_restart() {
    let server = TestServer::start(&["Lobby"]);
    let dir = tempfile::tempdir().unwrap();
    let key = server.key();
    let mut ann = User::start(dir.path(), "Ann", &[&server]);
    ann.until("the server", |u| u.server(key).is_some());
    let draft = |text: &str| Draft {
        text: text.into(),
        command: None,
        reply: None,
    };
    let (one, two) = (ChannelId(1), ChannelId(2));
    ann.client.set_draft(key, one, Some(draft("before")));
    ann.act(Action::Background(true));
    // What another process reads is what a kill leaves.
    let db = rusqlite::Connection::open(dir.path().join(howl_client::STORE_FILE)).unwrap();
    let deadline = std::time::Instant::now() + crate::common::WAIT;
    let on_disk = || {
        db.query_row("SELECT text FROM draft", [], |row| row.get::<_, String>(0))
            .ok()
    };
    while on_disk().is_none() {
        assert!(std::time::Instant::now() < deadline, "no draft on the disk");
        std::thread::yield_now();
    }
    assert_eq!(on_disk().as_deref(), Some("before"));
    drop(db);

    ann.client.set_draft(key, two, Some(draft("last")));
    drop(ann);
    let mut ann = User::open(dir.path());
    ann.until("the drafts", |u| !u.drafts.is_empty());
    let kept = [(key, one, draft("before")), (key, two, draft("last"))];
    assert_eq!(ann.drafts, kept);
}

/// Two clients on one directory would overwrite each other's state, so
/// the second fails at its start.
#[test]
fn a_second_client_on_the_same_directory_fails_at_its_start() {
    let dir = tempfile::tempdir().unwrap();
    let first = User::open(dir.path());
    let second = howl_client::Client::start(dir.path(), Box::new(()), Arc::new(()), |_| {});
    assert_eq!(
        second.err().map(|e| e.kind()),
        Some(std::io::ErrorKind::ResourceBusy)
    );
    drop(first);
    User::open(dir.path());
}

/// Another process may hold the store's file. The device and the server
/// still follow the user at once, and the change is kept once the file
/// is free.
#[test]
fn a_locked_store_delays_no_change() {
    let server = TestServer::start(&["Lobby"]);
    let dir = tempfile::tempdir().unwrap();
    let mut ann = User::start(dir.path(), "Ann", &[&server]);
    ann.act(Action::Connect(server.key()));
    ann.until("the mic open", |u| u.media.device(|d| d.mic));
    let other = rusqlite::Connection::open(dir.path().join(howl_client::STORE_FILE)).unwrap();
    other.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let start = std::time::Instant::now();
    ann.act(Action::SetMuted(true));
    ann.until("the mic closed", |u| u.media.device(|d| !d.mic));
    assert!(start.elapsed() < std::time::Duration::from_secs(1));
    std::thread::sleep(std::time::Duration::from_millis(200));
    other.execute_batch("COMMIT").unwrap();
    drop(ann);
    let mut ann = User::open(dir.path());
    ann.until("muted as left", |u| {
        u.settings.as_ref().is_some_and(|s| s.muted)
    });
}

/// A store from a newer client is left exactly as it was.
#[test]
fn a_store_from_a_newer_client_is_refused_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(howl_client::STORE_FILE);
    let newer = rusqlite::Connection::open(&path).unwrap();
    newer.execute_batch("PRAGMA user_version = 99").unwrap();
    drop(newer);
    let start = howl_client::Client::start(dir.path(), Box::new(()), Arc::new(()), |_| {});
    assert_eq!(
        start.err().map(|e| e.kind()),
        Some(std::io::ErrorKind::InvalidData)
    );
    let newer = rusqlite::Connection::open(&path).unwrap();
    let mode: String = newer
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "delete");
}

/// Device events (Devices while offline, Switched/Failed while online) flow
/// through Client updates.
#[test]
fn audio_events_flow_through_client_updates() {
    let server = TestServer::start(&["Lobby"]);
    let dir = tempfile::tempdir().unwrap();
    let mut user = User::open(dir.path());
    let mic = AudioDevice {
        uid: "m1".into(),
        name: howl_client::DeviceName::Given("Built-in Mic".into()),
        default: true,
        playback: howl_client::AudioPlayback::Unknown,
    };
    let spk = AudioDevice {
        uid: "s1".into(),
        name: howl_client::DeviceName::Given("Built-in Speakers".into()),
        default: true,
        playback: howl_client::AudioPlayback::Unknown,
    };
    user.media.push_event(AudioEvent::Devices {
        inputs: vec![mic.clone()],
        outputs: vec![spk.clone()],
    });
    user.until("devices listed", |u| {
        u.audio.inputs == [mic.clone()] && u.audio.outputs == [spk.clone()]
    });

    // Join a channel so the core opens the device.
    user.act(Action::SetName("Alice".into()));
    user.act(server.add());
    user.act(Action::SetActive(server.key()));
    user.act(Action::Connect(server.key()));
    user.until("online", |u| u.servers.iter().any(|s| s.room.is_some()));

    user.media.push_event(AudioEvent::Switched {
        input: mic.clone(),
        output: spk.clone(),
    });
    user.until("switched", |u| {
        u.audio.active_input == Some(mic.clone()) && u.audio.active_output == Some(spk.clone())
    });
    user.media
        .push_event(AudioEvent::Failed(AudioError::NoDevice(
            AudioDirection::Output,
        )));
    user.until("failed", |u| {
        u.audio.error == Some(AudioError::NoDevice(AudioDirection::Output))
            && u.audio.active_output.is_none()
    });
}
