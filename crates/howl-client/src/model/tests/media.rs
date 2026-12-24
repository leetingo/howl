use super::*;

#[test]
fn sound_off_mutes_and_sound_on_restores_the_mic_as_it_was() {
    let mut t = T::new();
    for muted_before in [false, true] {
        t.act(Action::SetMuted(muted_before));
        t.act(Action::SetSoundOff(true));
        let s = t.settings();
        assert!(s.sound_off && s.muted);
        t.act(Action::SetSoundOff(false));
        let s = t.settings();
        assert!(!s.sound_off);
        assert_eq!(s.muted, muted_before);
    }
}

#[test]
fn unmuting_while_sound_is_off_turns_sound_on() {
    let mut t = T::new();
    t.act(Action::SetMuted(true));
    t.act(Action::SetSoundOff(true));
    t.act(Action::SetMuted(false));
    let s = t.settings();
    assert!(!s.muted && !s.sound_off);
}

#[test]
fn muting_while_sound_is_off_keeps_sound_off() {
    let mut t = T::new();
    t.act(Action::SetSoundOff(true));
    t.act(Action::SetMuted(true));
    let s = t.settings();
    assert!(s.muted && s.sound_off);
}

#[test]
fn the_media_follows_sound_and_the_server_hears_the_state() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let out = t.act(Action::SetSoundOff(true));
    assert_eq!(
        out,
        [set_state(A, true, true), Out::Mic(false), Out::Sound(false)]
    );
    let me = |deafened| ServerMsg::State {
        id: ME,
        state: VoiceState {
            off: false,
            muted: deafened,
            deafened,
        },
    };
    t.msg(A, link, me(true));
    let out = t.act(Action::SetSoundOff(false));
    assert_eq!(out, [set_state(A, false, false), Out::Sound(true)]);
}

#[test]
fn every_connected_server_plays() {
    let mut t = T::new();
    let a = t.online(A, vec![user(2, 1)]);
    let b = t.online(B, vec![user(3, 1)]);
    let (sa, sb) = (t.m.speaker(A, a, VoiceId(2)), t.m.speaker(B, b, VoiceId(3)));
    assert!(sa.is_some() && sb.is_some() && sa != sb);
    // The same voice id on two servers is two speakers.
    let b2 = user(2, 1);
    t.msg(B, b, ServerMsg::Joined(b2));
    assert_ne!(t.m.speaker(B, b, VoiceId(2)), sa);
    assert_eq!(t.m.speaker(A, a + 100, VoiceId(2)), None, "a stale link");
}

#[test]
fn a_volume_in_db_becomes_a_gain_and_mute_for_me_silences() {
    let close = |v: Volume, gain: f32| assert!((v.gain() - gain).abs() < 1e-4, "{v:?}");
    let db = |db| Volume { db, muted: false };
    close(db(0), 1.0);
    close(db(-30), 0.031_623);
    close(db(10), 3.162_278);
    close(db(-6), 0.501_187);
    close(
        Volume {
            db: 10,
            muted: true,
        },
        0.0,
    );
}

#[test]
fn a_returning_user_gets_a_new_speaker_and_keeps_their_volume() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let first = t.m.speaker(A, link, VoiceId(2)).unwrap();
    let too_loud = Volume {
        db: 20,
        muted: false,
    };
    let out = t.act(Action::SetVolume {
        user: UserId([2; 32]),
        volume: too_loud,
    });
    let loudest = Volume {
        db: MAX_DB,
        muted: false,
    };
    let gain = loudest.gain();
    assert_eq!(
        out,
        [Out::Gain {
            speaker: first,
            gain
        }]
    );
    let out = t.msg(A, link, ServerMsg::Left(UserId([2; 32])));
    assert_eq!(out, [Out::Forget(first)]);
    let out = t.msg(A, link, ServerMsg::Joined(user(2, 1)));
    let again = t.m.speaker(A, link, VoiceId(2)).unwrap();
    assert_ne!(again, first);
    assert_eq!(
        out,
        [Out::Gain {
            speaker: again,
            gain
        }]
    );
    let room = t.room(A);
    let back = room.members.iter().find(|m| m.id == UserId([2; 32]));
    assert_eq!(back.unwrap().volume, loudest);
}

#[test]
fn mute_for_me_keeps_the_level_for_when_it_ends() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let speaker = t.m.speaker(A, link, VoiceId(2)).unwrap();
    let user = UserId([2; 32]);
    let volume = Volume {
        db: -6,
        muted: true,
    };
    let out = t.act(Action::SetVolume { user, volume });
    assert_eq!(out, [Out::Gain { speaker, gain: 0.0 }]);
    assert_eq!(t.room(A).members[0].volume, volume);
    let volume = Volume {
        muted: false,
        ..volume
    };
    let out = t.act(Action::SetVolume { user, volume });
    assert_eq!(
        out,
        [Out::Gain {
            speaker,
            gain: volume.gain()
        }]
    );
}

#[test]
fn every_speaker_of_a_session_that_ended_is_forgotten() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1), user(3, 1)]);
    let speakers = [2, 3].map(|v| t.m.speaker(A, link, VoiceId(v)).unwrap());
    let replaced = t.msg(A, link, ServerMsg::Joined(user(3, 1)));
    assert_eq!(replaced, [Out::Forget(speakers[1])]);
    let again = t.m.speaker(A, link, VoiceId(3)).unwrap();
    let out = t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let forgotten: Vec<_> = (out.iter())
        .filter_map(|o| match o {
            Out::Forget(s) => Some(*s),
            _ => None,
        })
        .collect();
    assert_eq!(forgotten, [speakers[0], again]);
}

#[test]
fn only_the_users_own_speech_on_the_active_server_shows_as_speaking() {
    let mut t = T::new();
    let a = t.online(A, vec![user(2, 1)]);
    t.online(B, vec![]);
    let other = t.m.speaker(A, a, VoiceId(2)).unwrap();
    t.m.speaking(other, true);
    t.m.speaking(MIC, true);
    let speaking = |room: &Room, id: UserId| room.members.iter().any(|m| m.id == id && m.speaking);
    let room = t.room(A);
    assert!(speaking(&room, UserId([2; 32])) && speaking(&room, ME));
    assert!(!speaking(&t.room(B), ME));
    t.act(Action::SetMuted(true));
    assert!(!speaking(&t.room(A), ME), "a muted mic sends nothing");
    t.event(A, a, LinkEvent::Lost(Failure::Dropped));
    assert!(!speaking(&t.room(A), UserId([2; 32])));
}

/// The voice goes at the quality of the channel the chosen server holds
/// this user in: it follows a move once the server echoes it and an
/// admin's change of that channel, never a channel elsewhere, and the
/// media changes it without a restart of the capture.
#[test]
fn the_voice_follows_the_quality_of_the_users_channel() {
    use VoiceQuality::{High, Highest, Standard};
    let mut t = T::new();
    let a = t.online(A, vec![]);
    let b = t.online(B, vec![]);
    let info = |quality: [VoiceQuality; 2]| {
        let mut info = two_channels();
        for (c, quality) in info.channels.iter_mut().zip(quality) {
            c.quality = quality;
        }
        ServerMsg::Server(info)
    };
    let bitrate = |out: &[Out]| {
        (out.iter())
            .filter_map(|o| match o {
                Out::Bitrate(b) => Some(*b),
                Out::Devices(_) | Out::CloseDevice | Out::Mic(_) => Some(0),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert!(bitrate(&t.msg(A, a, info([Standard, Highest]))).is_empty());
    assert!(bitrate(&t.msg(B, b, info([Highest, Standard]))).is_empty());
    t.act(Action::Join {
        server: A,
        channel: ChannelId(2),
    });
    let moved = ServerMsg::Moved {
        id: ME,
        channel: ChannelId(2),
        by: None,
    };
    assert_eq!(
        bitrate(&t.msg(A, a, moved)),
        [64_000, 0],
        "before the mic opens"
    );
    assert_eq!(bitrate(&t.msg(A, a, info([Standard, High]))), [48_000]);
    let out = t.act(Action::SetActive(B));
    assert_eq!(bitrate(&out), [64_000, 0], "B's Lobby");
    assert_eq!(bitrate(&t.msg(B, b, info([Standard, High]))), [32_000]);
}

/// A closed mic hears nothing, so it never reports the end of the speech
/// it heard last; a report from a link that has gone comes too late.
#[test]
fn speech_ends_when_the_mic_closes_or_the_link_goes() {
    let mut t = T::new();
    let a = t.online(A, vec![user(2, 1)]);
    let other = t.m.speaker(A, a, VoiceId(2)).unwrap();
    t.m.speaking(MIC, true);
    t.act(Action::SetMuted(true));
    t.act(Action::SetMuted(false));
    let held = ServerMsg::State {
        id: ME,
        state: VoiceState::default(),
    };
    t.msg(
        A,
        a,
        ServerMsg::State {
            id: ME,
            state: VoiceState {
                off: false,
                muted: true,
                deafened: false,
            },
        },
    );
    t.msg(A, a, held);
    assert_eq!(t.m.uplink(), Some(A));
    let speaking = |room: &Room, id: UserId| room.members.iter().any(|m| m.id == id && m.speaking);
    assert!(!speaking(&t.room(A), ME));
    t.event(A, a, LinkEvent::Lost(Failure::Dropped));
    t.m.speaking(other, true);
    assert!(!speaking(&t.room(A), UserId([2; 32])));
}

/// A server that sends this user's own voice back gets no speaker for it.
#[test]
fn this_users_own_voice_is_never_played() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    assert_eq!(t.m.speaker(A, link, VoiceId(99)), None);
    assert!(t.m.speaker(A, link, VoiceId(2)).is_some());
}

/// Speech the mic heard while closed never shows once it opens.
#[test]
fn speech_heard_while_the_mic_is_closed_never_shows() {
    let mut t = T::new();
    t.act(Action::SetMuted(true));
    let a = t.online(A, vec![]);
    t.m.speaking(MIC, true);
    t.act(Action::SetMuted(false));
    let held = |muted| ServerMsg::State {
        id: ME,
        state: VoiceState {
            off: false,
            muted,
            deafened: false,
        },
    };
    t.msg(A, a, held(true));
    t.msg(A, a, held(false));
    assert_eq!(t.m.uplink(), Some(A));
    let me = t.room(A).members.into_iter().find(|m| m.id == ME).unwrap();
    assert!(!me.speaking);
}

/// Device choices, noise suppression and echo cancellation default to
/// system, on and on, normalize
/// empty UIDs to system default, open the device while in a call (closing
/// it on leave), clear speaking on Failed, and survive restarts.
#[test]
fn audio_settings_and_device_events_update_model_and_persist() {
    use crate::view::{AudioDevice, AudioDirection, AudioError, AudioEvent};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("howl.db");
    let mut t = T::with(Store::open(&path, ME).unwrap());
    assert!(t.settings().denoise);
    assert!(t.settings().echo_cancel);
    assert_eq!(t.settings().input_device, None);
    assert_eq!(t.settings().output_device, None);

    // Offline: choosing devices saves them without opening the Duplex.
    assert!(
        t.act(Action::SetInputDevice(Some("mic-usb".into())))
            .is_empty()
    );
    assert_eq!(t.settings().input_device.as_deref(), Some("mic-usb"));
    // Empty UID normalizes to None (clears saved device back to system default).
    assert!(
        t.act(Action::SetInputDevice(Some(String::new())))
            .is_empty()
    );
    assert_eq!(t.settings().input_device, None);
    assert!(
        t.act(Action::SetOutputDevice(Some("spk-dac".into())))
            .is_empty()
    );
    assert!(
        t.act(Action::SetOutputDevice(Some(String::new())))
            .is_empty()
    );
    assert_eq!(t.settings().output_device, None);
    // Without backend constraints, an output named "receiver" keeps the
    // chosen input.
    t.act(Action::SetInputDevice(Some("hfp".into())));
    t.act(Action::SetOutputDevice(Some("receiver".into())));
    assert_eq!(t.settings().input_device.as_deref(), Some("hfp"));
    // When the backend marks an output as clearing the input, picking it
    // clears any chosen input.
    t.m.set_outputs_without_input(&["receiver"]);
    t.act(Action::SetOutputDevice(None));
    t.act(Action::SetOutputDevice(Some("receiver".into())));
    assert_eq!(t.settings().input_device, None);
    assert_eq!(t.settings().output_device.as_deref(), Some("receiver"));
    t.act(Action::SetOutputDevice(None));

    // Re-pick devices and go online: opening a channel emits Out::Devices once.
    t.act(Action::SetInputDevice(Some("mic-usb".into())));
    let a = t.online(A, vec![user(2, 1)]);
    let out = t.act(Action::SetOutputDevice(Some("spk-dac".into())));
    assert_eq!(
        out,
        [Out::Devices(Choice {
            input: Some("mic-usb".into()),
            output: Some("spk-dac".into()),
            ..Choice::default()
        })]
    );
    assert_eq!(t.act(Action::SetDenoise(false)), [Out::Denoise(false)]);
    // Idempotent repeats emit nothing more.
    assert!(t.act(Action::SetDenoise(false)).is_empty());
    // Echo cancellation is part of the audio path the device takes.
    assert_eq!(
        t.act(Action::SetEchoCancel(false)),
        [Out::Devices(Choice {
            input: Some("mic-usb".into()),
            output: Some("spk-dac".into()),
            cancel_echo: false,
        })]
    );
    assert!(t.act(Action::SetEchoCancel(false)).is_empty());
    assert!(!t.settings().echo_cancel);

    // Audio events produce Update::Audio blocks, Failed clears speaking, and
    // Switched clears Failed.
    let other = t.m.speaker(A, a, VoiceId(2)).unwrap();
    t.m.speaking(other, true);
    t.m.speaking(MIC, true);
    t.m.updates();
    let mic = AudioDevice {
        uid: "mic-usb".into(),
        name: crate::DeviceName::Given("USB Mic".into()),
        default: false,
        playback: AudioPlayback::Unknown,
    };
    let spk = AudioDevice {
        uid: "spk-dac".into(),
        name: crate::DeviceName::Given("DAC".into()),
        default: true,
        playback: AudioPlayback::Unknown,
    };
    t.m.on_audio(AudioEvent::Devices {
        inputs: vec![mic.clone()],
        outputs: vec![spk.clone()],
    });
    let updates = t.m.updates();
    assert!(matches!(
        updates.as_slice(),
        [Update::Audio(a)] if a.inputs == [mic.clone()] && a.outputs == [spk.clone()]
    ));
    let no_in = AudioError::NoDevice(AudioDirection::Input);
    t.m.on_audio(AudioEvent::Failed(no_in));
    let updates = t.m.updates();
    assert!(
        updates.iter().any(
            |u| matches!(u, Update::Audio(a) if a.error == Some(no_in) && a.active_input.is_none())
        ),
        "{updates:?}"
    );
    assert!(
        t.room(A).members.iter().all(|m| !m.speaking),
        "Failed must clear all speaking rings"
    );
    t.m.on_audio(AudioEvent::Switched {
        input: mic.clone(),
        output: spk.clone(),
    });
    let updates = t.m.updates();
    assert!(matches!(
        updates.as_slice(),
        [Update::Audio(a)] if a.error.is_none() && a.active_input == Some(mic) && a.active_output == Some(spk)
    ));

    // Leaving the last online server closes the Duplex.
    let out = t.act(Action::Disconnect(A));
    assert!(out.contains(&Out::CloseDevice), "{out:?}");
    drop(t);

    // Reload: saved choice, denoise and echo cancellation come back, but
    // Duplex stays closed until online.
    let store = Store::open(&path, ME).unwrap();
    let kept = store.load(ME).unwrap();
    assert!(!kept.prefs.echo_cancel);
    let mut m = Model::new(ME, kept, Cache::empty("/images".into()));
    let out = m.take_out();
    assert!(out.contains(&Out::Denoise(false)));
    assert!(
        !out.iter().any(|o| matches!(o, Out::Devices(_))),
        "Duplex must not open at startup before entering a channel: {out:?}"
    );
}

/// The threshold reaches the media at once and at the next start. A meter
/// opens the device out of a call and shows each new level until it ends.
#[test]
fn the_threshold_persists_and_a_meter_shows_the_level_out_of_a_call() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("howl.db");
    let mut t = T::with(Store::open(&path, ME).unwrap());
    assert_eq!(t.settings().threshold, Threshold::Auto);
    let at = |db| Threshold::Level(db);
    assert_eq!(
        t.act(Action::SetThreshold(at(-30))),
        [Out::Threshold(at(-30))]
    );
    assert!(t.act(Action::SetThreshold(at(-30))).is_empty());
    let floor = at(crate::view::LEVEL_FLOOR);
    assert_eq!(
        t.act(Action::SetThreshold(at(-90))),
        [Out::Threshold(floor)]
    );
    assert_eq!(t.settings().threshold, floor);
    t.act(Action::SetThreshold(at(-30)));

    let none = Out::Devices(Choice {
        input: None,
        output: None,
        ..Choice::default()
    });
    assert_eq!(t.act(Action::Meter(true)), [Out::Meter(true), none]);
    let loud = MicLevel {
        db: -20,
        open: true,
    };
    t.m.updates();
    t.m.on_level(loud);
    assert_eq!(t.m.updates(), [Update::Meter(loud)]);
    t.m.on_level(loud);
    assert_eq!(t.m.updates(), []);
    t.act(Action::Meter(true));
    assert_eq!(t.m.updates(), [], "a second page keeps the level shown");
    assert_eq!(
        t.act(Action::Meter(false)),
        [Out::Meter(false), Out::CloseDevice]
    );
    t.m.on_level(MicLevel::default());
    assert_eq!(t.m.updates(), []);
    drop(t);

    let store = Store::open(&path, ME).unwrap();
    let mut m = Model::new(ME, store.load(ME).unwrap(), Cache::empty("/images".into()));
    assert!(m.take_out().contains(&Out::Threshold(at(-30))));
    assert!(
        m.updates()
            .iter()
            .any(|u| matches!(u, Update::Settings(s) if s.threshold == at(-30)))
    );
}

/// After a failed open, choosing the same device again opens it again
/// (item 9).
#[test]
fn a_choice_after_a_failed_open_tries_again() {
    use crate::view::{AudioDevice, AudioDirection, AudioError, AudioEvent};

    let mut t = T::new();
    t.online(A, vec![]);
    let failed = AudioError::NoDevice(AudioDirection::Input);
    t.m.on_audio(AudioEvent::Failed(failed));
    let again = || {
        Out::Devices(Choice {
            input: None,
            output: None,
            ..Choice::default()
        })
    };
    assert_eq!(t.act(Action::SetInputDevice(None)), [again()]);
    // A failed open again; then a choice of the speaker retries too.
    t.m.on_audio(AudioEvent::Failed(failed));
    assert_eq!(t.act(Action::SetOutputDevice(None)), [again()]);
    // A working device is not opened again.
    t.m.on_audio(AudioEvent::Switched {
        input: AudioDevice {
            uid: "mic".into(),
            name: crate::DeviceName::Given("Mic".into()),
            default: true,
            playback: AudioPlayback::Unknown,
        },
        output: AudioDevice {
            uid: "spk".into(),
            name: crate::DeviceName::Given("Spk".into()),
            default: true,
            playback: AudioPlayback::Unknown,
        },
    });
    assert_eq!(t.act(Action::SetInputDevice(None)), []);
}

/// A microphone that fails while the speaker plays leaves everyone's rings
/// and the output, says why until it runs, and a choice tries it again.
#[test]
fn a_failed_microphone_keeps_the_sound_and_shows_why() {
    use crate::view::{Audio, AudioDirection, AudioError};

    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let AudioEvent::Switched { output: spk, .. } = output(false) else {
        unreachable!()
    };
    let shown = |t: &mut T| -> Audio {
        let mut audio = t.m.updates().into_iter().filter_map(|u| match u {
            Update::Audio(audio) => Some(audio),
            _ => None,
        });
        audio.next_back().expect("an audio block")
    };
    t.m.on_audio(output(false));
    let other = t.m.speaker(A, link, VoiceId(2)).unwrap();
    t.m.speaking(other, true);
    assert_eq!(shown(&mut t).error, None);
    let missing = AudioError::NoDevice(AudioDirection::Input);
    t.m.on_audio(AudioEvent::SpeakerOnly {
        output: spk.clone(),
        error: missing,
    });
    let audio = shown(&mut t);
    assert_eq!(audio.error, Some(missing));
    assert_eq!((audio.active_input, audio.active_output), (None, Some(spk)));
    assert!(
        t.room(A).members.iter().any(|m| m.speaking),
        "the ring of a voice that plays went"
    );
    let again = t.act(Action::SetInputDevice(None));
    assert!(matches!(again.as_slice(), [Out::Devices(_)]), "{again:?}");
    t.m.on_audio(output(false));
    assert_eq!(shown(&mut t).error, None);
}

/// A denied microphone shows until the device says it is allowed, outlives
/// a failure and a new switch of the same device, and goes with the
/// device, whose next one says it again.
#[test]
fn a_denied_microphone_shows_until_allowed_or_the_device_closes() {
    use crate::view::{AudioDevice, AudioError, AudioEvent};

    let mut t = T::new();
    t.online(A, vec![]);
    let denied = |t: &mut T| {
        let updates = t.m.updates();
        let audio: Vec<bool> = updates
            .iter()
            .filter_map(|u| match u {
                Update::Audio(a) => Some(a.mic_denied),
                _ => None,
            })
            .collect();
        assert!(audio.len() <= 1, "{updates:?}");
        audio.first().copied()
    };
    t.m.on_audio(AudioEvent::Microphone { allowed: false });
    assert_eq!(denied(&mut t), Some(true));
    t.m.on_audio(AudioEvent::Failed(AudioError::Interrupted));
    assert_eq!(denied(&mut t), Some(true), "a failure keeps it");
    let device = AudioDevice {
        uid: "1".into(),
        name: crate::DeviceName::Given("Mic".into()),
        default: true,
        playback: AudioPlayback::Unknown,
    };
    t.m.on_audio(AudioEvent::Switched {
        input: device.clone(),
        output: device,
    });
    assert_eq!(denied(&mut t), Some(true), "a switch keeps it");
    t.m.on_audio(AudioEvent::Microphone { allowed: true });
    assert_eq!(denied(&mut t), Some(false));
    t.m.on_audio(AudioEvent::Microphone { allowed: false });
    assert_eq!(denied(&mut t), Some(true));
    let out = t.act(Action::Disconnect(A));
    assert!(out.contains(&Out::CloseDevice), "{out:?}");
    assert_eq!(denied(&mut t), Some(false), "it goes with the device");
}

/// With the device closed, a failed listing shows why, and the next
/// listing that works clears it (item 10).
#[test]
fn a_failed_listing_shows_until_a_listing_works() {
    use crate::view::{AudioDirection, AudioError, AudioEvent};

    let mut t = T::new();
    let failed = AudioError::NoDevice(AudioDirection::Input);
    t.m.on_audio(AudioEvent::Failed(failed));
    assert!(
        t.m.updates()
            .iter()
            .any(|u| matches!(u, Update::Audio(a) if a.error == Some(failed))),
        "the error was not shown"
    );
    t.m.on_audio(AudioEvent::Devices {
        inputs: vec![],
        outputs: vec![],
    });
    assert!(
        t.m.updates()
            .iter()
            .any(|u| matches!(u, Update::Audio(a) if a.error.is_none())),
        "the error stayed"
    );
}

/// A call whose link drops keeps the device while it comes back, with
/// nobody shown speaking in the room that stays on screen; it closes once
/// the user leaves.
#[test]
fn a_call_on_its_way_back_keeps_the_device_and_shows_nobody_speaking() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let other = t.m.speaker(A, link, VoiceId(2)).unwrap();
    t.m.speaking(other, true);
    let speaking = |t: &mut T| t.room(A).members.iter().filter(|m| m.speaking).count();
    assert_eq!(speaking(&mut t), 1);
    let out = t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    assert!(!out.contains(&Out::CloseDevice), "{out:?}");
    assert!(out.contains(&Out::Mic(false)), "{out:?}");
    assert_eq!(speaking(&mut t), 0, "a ring stayed on");
    let out = t.act(Action::Disconnect(A));
    assert!(out.contains(&Out::CloseDevice), "{out:?}");
}

/// A link down for `DEVICE_HOLD` closes the device, so the microphone and
/// the system's light for it go off, and the front end hears that no call
/// holds it; the link back opens it again.
#[test]
fn a_call_down_for_30_s_closes_the_device_until_it_is_back() {
    let mut t = T::new();
    // Whether a call holds the device, where an update says so.
    let call = |t: &mut T| {
        let updates = t.m.updates();
        let mut audio = updates.iter().filter_map(|u| match u {
            Update::Audio(a) => Some(a.call),
            _ => None,
        });
        audio.next_back()
    };
    assert_eq!(call(&mut t), Some(false));
    let link = t.online(A, vec![user(2, 1)]);
    assert_eq!(call(&mut t), Some(true));
    let out = t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    assert!(!out.contains(&Out::CloseDevice), "{out:?}");
    let out = t.pass(DEVICE_HOLD - Duration::from_millis(1));
    assert!(!out.contains(&Out::CloseDevice), "{out:?}");
    assert_eq!(call(&mut t), None, "held");
    let link = T::dialed(&out, A);
    let out = t.pass(Duration::from_millis(1));
    assert!(out.contains(&Out::CloseDevice), "{out:?}");
    assert_eq!(call(&mut t), Some(false));
    assert_eq!(t.m.deadline(), None, "nothing more to wake for");
    let out = t.event(A, link, welcome(vec!["Lobby".into()], vec![user(2, 1)]));
    let opened = out.iter().any(|o| matches!(o, Out::Devices(_)));
    assert!(opened, "{out:?}");
    assert_eq!(call(&mut t), Some(true));
}

use crate::view::{AudioEvent, AudioPlayback, MicTest, MicTestBlock};

/// 试音 as the voice settings show it: the last `Update::Audio`'s.
fn mic_test(t: &mut T) -> Option<MicTest> {
    let updates = t.m.updates();
    let mut audio = updates.iter().filter_map(|u| match u {
        Update::Audio(a) => Some(a.mic_test),
        _ => None,
    });
    audio.next_back()
}

/// The device runs on the output `uid`, which plays as `playback` says.
fn output_on(uid: &str, playback: AudioPlayback) -> AudioEvent {
    let device = |uid: &str, playback| crate::view::AudioDevice {
        uid: uid.into(),
        name: crate::DeviceName::Given(uid.into()),
        default: true,
        playback,
    };
    AudioEvent::Switched {
        input: device("mic", AudioPlayback::Unknown),
        output: device(uid, playback),
    }
}

/// Headphones, or the loudspeaker.
fn output(loudspeaker: bool) -> AudioEvent {
    match loudspeaker {
        true => output_on("out", AudioPlayback::Loudspeaker),
        false => output_on("out", AudioPlayback::Ear),
    }
}

/// 试音 runs only with the meter, and ends with it: a page that closes
/// leaves the media playing nothing back and the device closed.
#[test]
fn a_mic_test_runs_with_the_meter_and_ends_with_it() {
    let mut t = T::new();
    assert!(t.act(Action::MicTest(true)).is_empty(), "no meter");
    t.act(Action::Meter(true));
    t.m.on_audio(output(false));
    t.m.updates();
    assert_eq!(t.act(Action::MicTest(true)), [Out::Loopback(true)]);
    assert_eq!(mic_test(&mut t), Some(MicTest::Running));
    assert!(t.act(Action::MicTest(true)).is_empty(), "already running");
    assert_eq!(
        t.act(Action::Meter(false)),
        [Out::Loopback(false), Out::Meter(false), Out::CloseDevice]
    );
    assert_eq!(mic_test(&mut t), Some(MicTest::Ask), "no output known");
    assert!(
        !t.act(Action::Meter(true)).contains(&Out::Loopback(true)),
        "a new page starts without it"
    );
    t.m.on_audio(output(false));
    t.act(Action::MicTest(true));
    assert_eq!(t.act(Action::MicTest(false)), [Out::Loopback(false)]);
}

/// Voice on a server takes the microphone: 试音 ends as the user goes
/// into voice, and cannot start again while they are there.
#[test]
fn voice_ends_the_mic_test_and_blocks_it() {
    let mut t = T::new();
    t.act(Action::Meter(true));
    t.m.on_audio(output(false));
    t.act(Action::MicTest(true));
    t.m.updates();
    let mut out = t.act(Action::Connect(A));
    let link = t.link(A);
    out.extend(t.event(A, link, welcome(vec!["Lobby".into()], vec![])));
    out.extend(t.msg(A, link, ServerMsg::Shares(Vec::new())));
    let stop = out.iter().position(|o| *o == Out::Loopback(false));
    let open = out.iter().position(|o| *o == Out::Mic(true));
    assert!(stop.is_some(), "{out:?}");
    assert!(open.is_none_or(|open| stop < Some(open)), "{out:?}");
    let in_voice = Some(MicTest::Blocked(MicTestBlock::InVoice));
    assert_eq!(mic_test(&mut t), in_voice);
    assert!(t.act(Action::MicTest(true)).is_empty());
    t.act(Action::Disconnect(A));
    assert_eq!(mic_test(&mut t), Some(MicTest::Off));
}

/// A server the user stays connected to out of voice holds no call: 试音
/// runs there. Voice on any server blocks it, and going back into voice
/// ends it.
#[test]
fn out_of_voice_the_mic_test_runs_and_voice_anywhere_blocks_it() {
    let mut t = T::new();
    t.online(A, vec![]);
    t.online(B, vec![]);
    t.act(Action::LeaveVoice(A));
    t.act(Action::Meter(true));
    t.m.on_audio(output(false));
    t.step();
    let in_voice = Some(MicTest::Blocked(MicTestBlock::InVoice));
    assert_eq!(mic_test(&mut t), in_voice, "still in B's voice");
    assert!(t.act(Action::MicTest(true)).is_empty());

    t.act(Action::LeaveVoice(B));
    assert_eq!(mic_test(&mut t), Some(MicTest::Off));
    let out = t.act(Action::MicTest(true));
    assert!(out.contains(&Out::Loopback(true)), "{out:?}");
    assert_eq!(mic_test(&mut t), Some(MicTest::Running));

    let out = t.act(Action::JoinVoice {
        server: A,
        channel: LOBBY,
    });
    assert!(out.contains(&Out::Loopback(false)), "{out:?}");
    assert_eq!(mic_test(&mut t), in_voice);
}

/// On the loudspeaker the microphone would hear itself: 试音 does not
/// start there, and ends when the output moves there.
#[test]
fn the_loudspeaker_refuses_and_ends_the_mic_test() {
    let mut t = T::new();
    t.act(Action::Meter(true));
    t.m.on_audio(output(true));
    let blocked = Some(MicTest::Blocked(MicTestBlock::Loudspeaker));
    assert_eq!(mic_test(&mut t), blocked);
    assert!(t.act(Action::MicTest(true)).is_empty());
    t.m.on_audio(output(false));
    assert_eq!(t.act(Action::MicTest(true)), [Out::Loopback(true)]);
    t.m.updates();
    t.m.on_audio(output(true));
    assert_eq!(t.step(), [Out::Loopback(false)]);
    assert_eq!(mic_test(&mut t), blocked);
}

/// A device that fails, or a microphone the user takes away, ends 试音:
/// the button no longer says it runs, and it does not come back by
/// itself once the device works again.
#[test]
fn a_failed_device_or_a_denied_microphone_ends_the_mic_test_for_good() {
    let mut t = T::new();
    t.act(Action::Meter(true));
    t.m.on_audio(output(false));
    t.act(Action::MicTest(true));
    t.m.updates();
    let interrupted = crate::view::AudioError::Interrupted;
    t.m.on_audio(AudioEvent::Failed(interrupted));
    assert_eq!(t.step(), [Out::Loopback(false)]);
    let device = Some(MicTest::Blocked(MicTestBlock::Device));
    assert_eq!(mic_test(&mut t), device);
    assert!(
        t.act(Action::MicTest(true)).is_empty(),
        "no start meanwhile"
    );
    t.m.on_audio(output(false));
    assert!(!t.step().contains(&Out::Loopback(true)), "no resume");
    assert_eq!(mic_test(&mut t), Some(MicTest::Off));

    t.act(Action::MicTest(true));
    t.m.updates();
    t.m.on_audio(AudioEvent::Microphone { allowed: false });
    assert_eq!(t.step(), [Out::Loopback(false)]);
    assert_eq!(mic_test(&mut t), device);
    t.m.on_audio(AudioEvent::Microphone { allowed: true });
    assert!(t.step().is_empty(), "no resume");
    assert_eq!(mic_test(&mut t), Some(MicTest::Off));
}

/// An output whose type does not say where it plays asks the user first;
/// their word holds for that output alone. Another output takes the test
/// over only if it plays at the ear.
#[test]
fn an_output_of_no_known_type_asks_first_and_another_one_ends_the_test() {
    let mut t = T::new();
    t.act(Action::Meter(true));
    t.m.on_audio(output_on("jack", AudioPlayback::Unknown));
    assert_eq!(mic_test(&mut t), Some(MicTest::Ask));
    assert_eq!(t.act(Action::MicTest(true)), [Out::Loopback(true)]);
    assert_eq!(mic_test(&mut t), Some(MicTest::Running));
    // The same output again keeps it.
    t.m.on_audio(output_on("jack", AudioPlayback::Unknown));
    assert_eq!(t.step(), [Out::Loopback(true)], "played again");
    // Headphones take it over.
    t.m.on_audio(output_on("usb", AudioPlayback::Ear));
    assert_eq!(t.step(), [Out::Loopback(true)]);
    assert_eq!(mic_test(&mut t), Some(MicTest::Running));
    // An output of no known type the user did not confirm ends it.
    t.m.on_audio(output_on("display", AudioPlayback::Unknown));
    assert_eq!(t.step(), [Out::Loopback(false)]);
    assert_eq!(mic_test(&mut t), Some(MicTest::Ask));
}

/// A start before the device reports its output plays nothing until it
/// does, and then plays on any output that is no loudspeaker: the user
/// confirmed when none was known.
#[test]
fn a_mic_test_waits_for_the_output_before_it_plays() {
    let mut t = T::new();
    t.act(Action::Meter(true));
    assert_eq!(mic_test(&mut t), Some(MicTest::Ask));
    assert!(t.act(Action::MicTest(true)).is_empty());
    assert_eq!(mic_test(&mut t), Some(MicTest::Running));
    t.m.on_audio(output_on("jack", AudioPlayback::Unknown));
    assert_eq!(t.step(), [Out::Loopback(true)]);
}

/// A phone that goes to the background ends 试音.
#[test]
fn the_background_ends_the_mic_test() {
    let mut t = T::new();
    t.act(Action::Meter(true));
    t.m.on_audio(output(false));
    t.act(Action::MicTest(true));
    assert_eq!(t.act(Action::Background(true)), [Out::Loopback(false)]);
    assert!(t.act(Action::Background(false)).is_empty());
}
