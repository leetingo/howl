//! The client through its public API against real servers in this process.

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::common::{TestServer, User, WAIT};
use howl_client::harness::Pipe;
use howl_client::{
    Action, AdminChange, ChannelId, MicLevel, NotSent, NoticeKind, Refusal, ServerKey, Status,
    UserId,
};
use howl_proto::RATE_BURST;

/// Says numbered packets on `from` until `to` has heard one from a speaker
/// it did not hear before; returns that speaker. The listener's first
/// keepalive may reach the server after the first packets.
fn speaker_heard(from: &User, to: &User, text: &str) -> u32 {
    let before = to.media.heard().len();
    let start = Instant::now();
    for frame in 0.. {
        from.media.say(frame, format!("{text} {frame}").as_bytes());
        std::thread::sleep(Duration::from_millis(20));
        let heard = to.media.heard();
        if let Some((speaker, _, _)) = heard[before..]
            .iter()
            .find(|h| h.2.starts_with(text.as_bytes()))
        {
            return *speaker;
        }
        assert!(start.elapsed() < WAIT, "no voice arrived");
    }
    unreachable!()
}

/// Says packets on `from` for a while and checks `to` hears none of them.
fn hears_nothing(from: &User, to: &User, text: &str) {
    for frame in 0..15 {
        from.media.say(frame, text.as_bytes());
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(200));
    let heard = to.media.heard();
    assert!(
        !heard.iter().any(|h| h.2 == text.as_bytes()),
        "heard {text}"
    );
}

/// What a client whose thread panicked is asked is answered as not done.
#[tokio::test]
async fn a_dead_client_takes_no_message() {
    let dir = tempfile::tempdir().unwrap();
    let ann = User::start(dir.path(), "Ann", &[]);
    ann.media.die();
    ann.ended();
    let (server, channel) = (ServerKey([1; 32]), ChannelId(1));
    let said = (ann.client).say(server, channel, "hi".into(), None, None);
    assert_eq!(said.await, Err(NotSent::NotHere));
    assert_eq!(ann.client.resend(1).await, Err(NotSent::NotHere));
}

fn muted(user: &User, server: ServerKey, who: UserId) -> Option<(bool, bool)> {
    user.member(server, who).map(|m| (m.muted, m.deafened))
}

#[test]
fn every_connected_server_plays_and_the_mic_reaches_only_the_active_one() {
    let (one, two) = (TestServer::start(&["Lobby"]), TestServer::start(&["Lobby"]));
    let dirs: Vec<_> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
    let mut ann = User::start(dirs[0].path(), "Ann", &[&one, &two]);
    let mut bob = User::start(dirs[1].path(), "Bob", &[&one]);
    let mut cat = User::start(dirs[2].path(), "Cat", &[&two]);
    ann.act(Action::Connect(one.key()));
    ann.until("one online", |u| u.online(one.key()));
    ann.act(Action::Connect(two.key()));
    bob.act(Action::Connect(one.key()));
    cat.act(Action::Connect(two.key()));
    let a = ann.me();
    ann.until("both online", |u| {
        u.online(one.key()) && u.online(two.key())
    });
    assert_eq!(ann.settings.as_ref().unwrap().active, Some(one.key()));
    bob.until("Ann on one", |u| {
        muted(u, one.key(), a) == Some((false, false))
    });
    cat.until("Ann held muted on two", |u| {
        muted(u, two.key(), a) == Some((true, false))
    });

    let from_bob = speaker_heard(&bob, &ann, "bob");
    let from_cat = speaker_heard(&cat, &ann, "cat");
    assert_ne!(from_bob, from_cat);
    speaker_heard(&ann, &bob, "ann to one");
    hears_nothing(&ann, &cat, "ann not to two");

    ann.act(Action::SetActive(two.key()));
    bob.until("Ann held muted on one", |u| {
        muted(u, one.key(), a) == Some((true, false))
    });
    cat.until("Ann unmuted on two", |u| {
        muted(u, two.key(), a) == Some((false, false))
    });
    speaker_heard(&ann, &cat, "ann to two");
    hears_nothing(&ann, &bob, "ann not to one");
}

/// Once both reach each other, no packet gets lost, even in a burst of
/// nearly a whole link queue, and no one hears their own voice.
#[test]
fn voice_goes_through_the_server_to_the_others_only() {
    let server = TestServer::start(&["Lobby"]);
    let (d1, d2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut ann = User::start(d1.path(), "Ann", &[&server]);
    let mut bob = User::start(d2.path(), "Bob", &[&server]);
    for user in [&mut ann, &mut bob] {
        user.act(Action::Connect(server.key()));
        user.until("the mic open", |u| u.media.device(|d| d.mic));
    }
    let from_ann = speaker_heard(&ann, &bob, "from ann");
    let from_bob = speaker_heard(&bob, &ann, "from bob");
    let burst = |text: &str| -> Vec<(u32, Vec<u8>)> {
        (1000..1030)
            .map(|frame| (frame, format!("{text} {frame}").into_bytes()))
            .collect()
    };
    for (from, text) in [(&ann, "from ann"), (&bob, "from bob")] {
        for (frame, packet) in burst(text) {
            from.media.say(frame, &packet);
        }
    }
    for (to, speaker, text) in [(&bob, from_ann, "from ann"), (&ann, from_bob, "from bob")] {
        let start = Instant::now();
        while !to.media.heard().iter().any(|h| h.1 == 1029) {
            assert!(start.elapsed() < WAIT, "the burst did not arrive");
            std::thread::sleep(Duration::from_millis(10));
        }
        let heard = to.media.heard();
        assert!(heard.iter().all(|h| h.0 == speaker), "heard its own voice");
        let frames: Vec<_> = (heard.into_iter())
            .filter(|h| h.1 >= 1000)
            .map(|(_, frame, packet)| (frame, packet))
            .collect();
        assert_eq!(frames, burst(text));
    }
}

#[test]
fn sound_off_reaches_the_server_and_sound_on_brings_the_mic_back() {
    let server = TestServer::start(&["Lobby"]);
    let (d1, d2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut ann = User::start(d1.path(), "Ann", &[&server]);
    let mut bob = User::start(d2.path(), "Bob", &[&server]);
    let (key, a) = (server.key(), ann.me());
    ann.act(Action::Connect(key));
    bob.act(Action::Connect(key));
    bob.until("Ann online", |u| muted(u, key, a) == Some((false, false)));
    ann.until("the mic open", |u| u.media.device(|d| d.mic && d.sound));

    ann.act(Action::SetSoundOff(true));
    bob.until("Ann deafened", |u| muted(u, key, a) == Some((true, true)));
    ann.until("the device off", |u| u.media.device(|d| !d.mic && !d.sound));
    hears_nothing(&ann, &bob, "sound off");

    ann.act(Action::SetSoundOff(false));
    bob.until("Ann back", |u| muted(u, key, a) == Some((false, false)));
    speaker_heard(&ann, &bob, "sound on");

    ann.act(Action::SetMuted(true));
    ann.act(Action::SetSoundOff(true));
    ann.act(Action::SetSoundOff(false));
    bob.until("Ann still muted", |u| {
        muted(u, key, a) == Some((true, false))
    });
    ann.act(Action::SetSoundOff(true));
    ann.act(Action::SetMuted(false));
    bob.until("Ann unmuted, sound on", |u| {
        muted(u, key, a) == Some((false, false))
    });
    ann.until("the device on", |u| u.media.device(|d| d.mic && d.sound));
}

#[test]
fn a_restarted_server_gets_the_user_back_in_their_channel_and_state() {
    let mut server = TestServer::start(&["Lobby", "Side"]);
    let (d1, d2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut ann = User::start(d1.path(), "Ann", &[&server]);
    let (key, a) = (server.key(), ann.me());
    ann.connect(key);
    ann.act(Action::Join {
        server: key,
        channel: ChannelId(2),
    });
    ann.act(Action::SetMuted(true));
    let placed = |u: &User| {
        let me = u.member(key, a);
        me.is_some_and(|m| m.channel == ChannelId(2) && m.muted)
    };
    ann.until("Ann in Side, muted", placed);

    server.stop();
    ann.until("retrying", |u| {
        matches!(u.status(key), Some(Status::Retrying { .. }))
    });
    assert!(placed(&ann), "the room stays while retrying");
    server.run();
    ann.until("online again", |u| u.online(key));
    let mut bob = User::start(d2.path(), "Bob", &[&server]);
    bob.act(Action::Connect(key));
    bob.until("Ann in Side, muted, as the server holds her", placed);
    ann.until("Ann's own view agrees", placed);
}

/// A link whose way to the server is gone, with no word to this device,
/// ends some 3 s after the network change, and the user is back at once.
#[test]
fn a_network_change_ends_a_dead_link_and_the_user_comes_back() {
    let server = TestServer::start(&["Lobby"]);
    let pipe = Pipe::to(server.addr);
    let dir = tempfile::tempdir().unwrap();
    let mut ann = User::start(dir.path(), "Ann", &[]);
    let key = server.key();
    ann.act(Action::AddServer {
        key,
        addr: pipe.addr.to_string(),
        invite: server.invite(),
        channel: None,
    });
    ann.connect(key);
    ann.act(Action::NetworkChanged);
    let past_the_check = Duration::from_millis(3_500);
    ann.stays("online", past_the_check, |u| u.online(key));

    pipe.hold();
    ann.act(Action::NetworkChanged);
    ann.until("retrying", |u| {
        matches!(u.status(key), Some(Status::Retrying { .. }))
    });
    pipe.cut(false);
    ann.until("online again", |u| u.online(key));
}

#[test]
fn a_second_login_with_the_same_identity_ends_the_first_for_good() {
    let server = TestServer::start(&["Lobby"]);
    let (d1, d2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut first = User::start(d1.path(), "Ann", &[&server]);
    let key = server.key();
    first.connect(key);
    let identity = howl_client::IDENTITY_FILE;
    std::fs::copy(d1.path().join(identity), d2.path().join(identity)).unwrap();
    let mut second = User::start(d2.path(), "Ann", &[&server]);
    second.connect(key);
    let replaced = Status::Refused(Refusal::Replaced);
    first.until("replaced", |u| u.status(key) == Some(&replaced));
    assert_eq!(first.room(key), None);
    // Longer than the first retry would wait.
    let stays = |u: &User| u.status(key) == Some(&replaced);
    first.stays("refused", Duration::from_secs(1), stays);
    second.stays("online", Duration::from_millis(100), |u| u.online(key));
}

#[test]
fn a_server_key_not_the_saved_one_is_refused_and_not_retried() {
    let server = TestServer::start(&["Lobby"]);
    let dir = tempfile::tempdir().unwrap();
    let mut ann = User::start(dir.path(), "Ann", &[]);
    let wrong = ServerKey([7; 32]);
    ann.act(Action::AddServer {
        key: wrong,
        addr: server.addr.to_string(),
        invite: None,
        channel: None,
    });
    ann.act(Action::Connect(wrong));
    let changed = Status::Refused(Refusal::KeyChanged);
    ann.until("refused", |u| u.status(wrong) == Some(&changed));
    // Longer than the first retry would wait.
    let stays = |u: &User| u.status(wrong) == Some(&changed);
    ann.stays("refused", Duration::from_secs(1), stays);
}

#[test]
fn a_disconnect_leaves_the_server_and_stays_off() {
    let server = TestServer::start(&["Lobby"]);
    let (d1, d2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut ann = User::start(d1.path(), "Ann", &[&server]);
    let mut bob = User::start(d2.path(), "Bob", &[&server]);
    let (key, a) = (server.key(), ann.me());
    ann.act(Action::Connect(key));
    bob.act(Action::Connect(key));
    bob.until("Ann online", |u| u.member(key, a).is_some());
    ann.until("the device open", |u| {
        u.media.device(|d| !d.choices.is_empty())
    });
    ann.act(Action::Disconnect(key));
    bob.until("Ann gone", |u| u.member(key, a).is_none());
    bob.until("her speaker forgotten", |u| {
        u.media.device(|d| d.forgotten.len() == 1)
    });
    ann.until("off", |u| u.status(key) == Some(&Status::Off));
    assert_eq!(ann.room(key), None);
    ann.until("the device closed", |u| u.media.device(|d| d.closes == 1));
    // Longer than the first retry would wait.
    bob.stays("Ann away", Duration::from_secs(1), |u| {
        u.member(key, a).is_none()
    });
}

/// Settings ask the device for its lists through the client's loop.
#[test]
fn a_refresh_reaches_the_device() {
    let dir = tempfile::tempdir().unwrap();
    let mut ann = User::start(dir.path(), "Ann", &[]);
    ann.act(Action::RefreshAudio);
    // A refresh shows nothing, so a change that shows marks when the
    // loop has passed it.
    ann.act(Action::SetDenoise(false));
    ann.until("the denoise change", |u| {
        u.settings.as_ref().is_some_and(|s| !s.denoise)
    });
    assert_eq!(ann.media.device(|d| d.refreshes), 1);
}

/// A meter opens the device out of a call, rates the muted microphone,
/// and shows what the device reads until it ends.
#[test]
fn a_meter_shows_the_microphone_out_of_a_call() {
    let dir = tempfile::tempdir().unwrap();
    let mut ann = User::start(dir.path(), "Ann", &[]);
    let loud = MicLevel {
        db: -18,
        open: true,
    };
    ann.media.0.lock().unwrap().level = loud;
    ann.act(Action::Meter(true));
    ann.until("the meter", |u| u.meter == Some(loud));
    let told = |u: &User| u.media.device(|d| (d.metering, d.choices.len(), d.mic));
    assert_eq!(told(&ann), (Some(true), 1, false), "open, and still muted");
    let quiet = MicLevel {
        db: -50,
        open: false,
    };
    ann.media.0.lock().unwrap().level = quiet;
    ann.until("the next level", |u| u.meter == Some(quiet));
    ann.act(Action::Meter(false));
    // The meter's end shows nothing, so a change that shows marks when the
    // loop has passed it.
    let denoise = |ann: &mut User, on| {
        ann.act(Action::SetDenoise(on));
        ann.until("a later step", |u| {
            u.settings.as_ref().is_some_and(|s| s.denoise == on)
        });
    };
    denoise(&mut ann, false);
    let told = ann.media.device(|d| (d.metering, d.closes));
    assert_eq!(told, (Some(false), 1), "the device closed");
    ann.media.0.lock().unwrap().level = loud;
    denoise(&mut ann, true);
    assert_eq!(ann.meter, Some(quiet), "no level once the meter ended");
}

#[test]
fn a_dropped_client_leaves_every_server_and_turns_the_device_off() {
    let server = TestServer::start(&["Lobby"]);
    let (d1, d2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut ann = User::start(d1.path(), "Ann", &[&server]);
    let mut bob = User::start(d2.path(), "Bob", &[&server]);
    let (key, a) = (server.key(), ann.me());
    ann.act(Action::Connect(key));
    bob.act(Action::Connect(key));
    bob.until("Ann online", |u| u.member(key, a).is_some());
    ann.until("the device on", |u| u.media.device(|d| d.mic && d.sound));
    let media = ann.media.clone();
    drop(ann);
    assert!(media.device(|d| !d.mic && !d.sound), "the device stays on");
    bob.until("Ann gone", |u| u.member(key, a).is_none());
}

/// A drop does not wait for a name lookup, which nothing can cancel, nor
/// for the actions still queued; those are kept for the next start.
#[test]
fn a_drop_returns_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let slow = |_| std::thread::sleep(Duration::from_millis(5));
    let client = howl_client::Client::start(dir.path(), Box::new(()), Arc::new(()), slow).unwrap();
    let nowhere = ServerKey([9; 32]);
    client.act(Action::AddServer {
        key: nowhere,
        addr: "howl-test-nowhere.local:9999".into(),
        invite: None,
        channel: None,
    });
    client.act(Action::SetName("Ann".into()));
    client.act(Action::Connect(nowhere));
    std::thread::sleep(Duration::from_millis(100));
    for n in 0..400 {
        client.act(Action::SetName(format!("Ann {n}")));
    }
    let start = Instant::now();
    drop(client);
    assert!(
        start.elapsed() < Duration::from_millis(500),
        "{:?}",
        start.elapsed()
    );
    let mut ann = User::open(dir.path());
    ann.until("the last name", |u| {
        u.settings.as_ref().is_some_and(|s| s.name == "Ann 399")
    });
}

/// The mic goes only to the server the user chose. While that one has
/// refused the user, or the user left it, no one else hears them; they
/// talk on another server once they choose it.
#[test]
fn only_the_server_the_user_chose_hears_them() {
    let (one, two) = (TestServer::start(&["Lobby"]), TestServer::start(&["Lobby"]));
    let dirs: Vec<_> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
    let mut ann = User::start(dirs[0].path(), "Ann", &[&one, &two]);
    let mut cat = User::start(dirs[1].path(), "Cat", &[&two]);
    ann.act(Action::Connect(one.key()));
    ann.until("talking to one", |u| u.media.device(|d| d.mic));
    ann.act(Action::Connect(two.key()));
    cat.act(Action::Connect(two.key()));
    cat.until("Ann on two", |u| u.member(two.key(), ann.me()).is_some());
    ann.until("two online", |u| u.online(two.key()));
    let identity = howl_client::IDENTITY_FILE;
    std::fs::copy(dirs[0].path().join(identity), dirs[2].path().join(identity)).unwrap();
    let other = User::start(dirs[2].path(), "Ann", &[&one]);
    other.act(Action::Connect(one.key()));
    ann.until("refused by one", |u| {
        matches!(u.status(one.key()), Some(Status::Refused(_)))
    });
    hears_nothing(&ann, &cat, "after the refusal");
    drop(other);
    ann.act(Action::SetActive(two.key()));
    speaker_heard(&ann, &cat, "two chosen");
    ann.act(Action::Disconnect(two.key()));
    ann.until("two off", |u| u.status(two.key()) == Some(&Status::Off));
    ann.act(Action::Connect(one.key()));
    ann.until("one online", |u| u.online(one.key()));
    assert_eq!(ann.settings.as_ref().unwrap().talking_to, None);
}

/// What was said before a switch was said to the old server: the new one
/// never plays it.
#[test]
fn voice_said_before_a_switch_never_reaches_the_new_server() {
    let (one, two) = (TestServer::start(&["Lobby"]), TestServer::start(&["Lobby"]));
    let (d1, d2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut ann = User::start(d1.path(), "Ann", &[&one, &two]);
    let mut cat = User::start(d2.path(), "Cat", &[&two]);
    ann.act(Action::Connect(one.key()));
    ann.until("one online", |u| u.online(one.key()));
    ann.act(Action::Connect(two.key()));
    cat.act(Action::Connect(two.key()));
    cat.until("Ann on two", |u| u.member(two.key(), ann.me()).is_some());
    ann.until("two online", |u| u.online(two.key()));
    let talking_to = |key: ServerKey| {
        move |u: &User| u.settings.as_ref().and_then(|s| s.talking_to) == Some(key)
    };
    for round in 0..10 {
        ann.until("talking to one", talking_to(one.key()));
        for frame in 0..3 {
            ann.media.say(frame, b"old");
        }
        ann.act(Action::SetActive(two.key()));
        ann.until("talking to two", talking_to(two.key()));
        speaker_heard(&ann, &cat, &format!("new {round}"));
        ann.act(Action::SetActive(one.key()));
    }
    assert!(
        !cat.media.heard().iter().any(|h| h.2 == b"old"),
        "heard old voice"
    );
}

/// What was said in one channel was said to the people there: those in
/// the channel the user moves to never hear it.
#[test]
fn voice_said_before_a_move_never_reaches_the_new_channel() {
    let server = TestServer::start(&["Lobby", "Side"]);
    let (d1, d2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut ann = User::start(d1.path(), "Ann", &[&server]);
    let mut cat = User::start(d2.path(), "Cat", &[&server]);
    let (key, a, c) = (server.key(), ann.me(), cat.me());
    ann.act(Action::Connect(key));
    cat.act(Action::Connect(key));
    cat.until("Ann online", |u| u.member(key, a).is_some());
    ann.until("Cat online", |u| u.member(key, c).is_some());
    cat.act(Action::Join {
        server: key,
        channel: ChannelId(2),
    });
    ann.until("Cat in Side", |u| {
        u.member(key, c).is_some_and(|m| m.channel == ChannelId(2))
    });
    let talking = |u: &User| u.settings.as_ref().and_then(|s| s.talking_to) == Some(key);
    for round in 0..2 {
        ann.until("talking in Lobby", talking);
        for frame in 0..3 {
            ann.media.say(frame, b"lobby");
        }
        ann.act(Action::Join {
            server: key,
            channel: ChannelId(2),
        });
        ann.until("talking in Side", |u| {
            talking(u) && u.member(key, a).is_some_and(|m| m.channel == ChannelId(2))
        });
        speaker_heard(&ann, &cat, &format!("side {round}"));
        ann.act(Action::Join {
            server: key,
            channel: ChannelId(1),
        });
        ann.until("back in Lobby", |u| {
            u.member(key, a).is_some_and(|m| m.channel == ChannelId(1))
        });
    }
    assert!(
        !cat.media.heard().iter().any(|h| h.2 == b"lobby"),
        "Cat in Side heard what Ann said in Lobby"
    );
}

/// While the server has a move to read, the user is not yet where the mic
/// should go, so no voice leaves, though the link is up and unmuted.
#[test]
fn no_voice_leaves_while_a_move_is_on_its_way() {
    let server = TestServer::start(&["Lobby", "Side"]);
    let dirs: Vec<_> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
    let mut ann = User::start(dirs[0].path(), "Ann", &[&server]);
    let mut cat = User::start(dirs[1].path(), "Cat", &[&server]);
    let mut dan = User::start(dirs[2].path(), "Dan", &[&server]);
    let (key, a, d) = (server.key(), ann.me(), dan.me());
    for u in [&mut ann, &mut cat, &mut dan] {
        u.act(Action::Connect(key));
        u.until("online", |u| u.online(key));
    }
    cat.until("Ann online", |u| u.member(key, a).is_some());
    let join = |ann: &mut User, channel| {
        ann.act(Action::Join {
            server: key,
            channel: ChannelId(channel),
        });
    };
    // Whichever channel the moves the server took have led to, someone
    // there listens.
    join(&mut dan, 2);
    ann.until("Dan in Side", |u| {
        u.member(key, d).is_some_and(|m| m.channel == ChannelId(2))
    });
    speaker_heard(&ann, &cat, "before");
    // The server reads the last of them four seconds after the first, and
    // until then the user is on the way.
    for n in 0..=4 * RATE_BURST {
        join(&mut ann, [2, 1][n % 2]);
    }
    let waits = |u: &User| u.settings.as_ref().is_some_and(|s| s.talking_to.is_none());
    ann.until("the mic waits", waits);
    hears_nothing(&ann, &cat, "held");
    hears_nothing(&ann, &dan, "held");
    ann.stays("waiting", Duration::ZERO, waits);
}

/// A server keeps its channels through a restart, whatever channels its
/// command line names, and the user is back in the channel chosen.
#[test]
fn a_user_returns_to_the_channel_chosen_after_a_restart() {
    let mut server = TestServer::start(&["Lobby", "Side"]);
    let (d1, d2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut ann = User::start(d1.path(), "Ann", &[&server]);
    let (key, a) = (server.key(), ann.me());
    ann.connect(key);
    ann.act(Action::Join {
        server: key,
        channel: ChannelId(2),
    });
    let in_channel = |channel| {
        move |u: &User| {
            u.member(key, a)
                .is_some_and(|m| m.channel == ChannelId(channel))
        }
    };
    ann.until("Ann in Side", in_channel(2));
    server.stop();
    ann.until("retrying", |u| !u.online(key));
    server.set_channels(&["Other"]);
    server.run();
    ann.until("Ann in Side again", in_channel(2));
    let mut bob = User::start(d2.path(), "Bob", &[&server]);
    bob.act(Action::Connect(key));
    bob.until("Ann in Side, as the server holds her", in_channel(2));
}

/// An admin's move is the moved user's choice from then on: they see who
/// moved them, and a reconnect returns them there.
#[test]
fn an_admins_move_holds_through_a_reconnect() {
    let mut server = TestServer::members_only(&["Lobby", "Side"]);
    let key = server.key();
    let (d1, d2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut ann = User::start(d1.path(), "Ann", &[]);
    ann.act(server.add_with(server.admin));
    ann.connect(key);
    ann.act(Action::CreateInvite {
        server: key,
        days: 1,
        admin: false,
        request: 0,
    });
    ann.until("an invite", |u| !u.invites.is_empty());
    let mut bob = User::start(d2.path(), "Bob", &[]);
    bob.act(server.add_with(ann.invites[0].token));
    bob.connect(key);
    let (a, b) = (ann.me(), bob.me());
    let side = ChannelId(2);
    ann.until("Bob online", |u| u.member(key, b).is_some());
    ann.act(Action::Admin {
        server: key,
        change: AdminChange::MoveUser {
            user: b,
            channel: side,
        },
    });
    let in_side = move |u: &User| u.member(key, b).is_some_and(|m| m.channel == side);
    bob.until("Bob in Side, told by Ann", |u| {
        let notice = u.room(key).and_then(|r| r.notice.clone());
        in_side(u) && notice.is_some_and(|n| n.kind == NoticeKind::Moved(side) && n.user == a)
    });
    ann.until("Ann sees Bob in Side", in_side);

    server.stop();
    bob.until("retrying", |u| !u.online(key));
    server.run();
    bob.until("online again", |u| u.online(key));
    bob.until("Bob back in Side", in_side);
    ann.until("Ann sees Bob back in Side", |u| u.online(key) && in_side(u));
}

/// What the microphone captured in one channel never plays in the next,
/// whoever moves the user: they themselves, an admin, or an admin who
/// deletes the channel.
#[test]
fn a_move_carries_no_voice_into_the_next_channel() {
    let server = TestServer::start(&["Lobby", "Side"]);
    let (key, lobby, side) = (server.key(), ChannelId(1), ChannelId(2));
    let dirs: Vec<_> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
    let mut ann = User::start(dirs[0].path(), "Ann", &[]);
    ann.act(server.add_with(server.admin));
    ann.act(Action::SetActive(key));
    let mut bob = User::start(dirs[1].path(), "Bob", &[&server]);
    let mut cat = User::start(dirs[2].path(), "Cat", &[&server]);
    for user in [&mut ann, &mut bob, &mut cat] {
        user.connect(key);
    }
    let (b, c) = (bob.me(), cat.me());
    let is_in =
        |who, channel| move |u: &User| u.member(key, who).is_some_and(|m| m.channel == channel);
    let to_side = || Action::Join {
        server: key,
        channel: side,
    };
    cat.act(to_side());
    ann.until("Bob in Lobby", is_in(b, lobby));
    ann.until("Cat in Side", is_in(c, side));

    let heard = |u: &User, text: &str| u.media.heard().iter().any(|h| h.2 == text.as_bytes());
    speaker_heard(&bob, &ann, "before");
    bob.media.begin(1000, b"no move");
    bob.media.finish();
    speaker_heard(&bob, &ann, "after");
    assert!(
        heard(&ann, "no move"),
        "a packet with no move in it is lost"
    );

    let admin = |change| Action::Admin {
        server: key,
        change,
    };
    let put = |channel| admin(AdminChange::MoveUser { user: b, channel });
    let moves = [
        ("Bob's own move", to_side(), side),
        ("an admin's move", put(lobby), lobby),
        ("an admin's move back", put(side), side),
        (
            "a deleted channel",
            admin(AdminChange::DeleteChannel(side)),
            lobby,
        ),
    ];
    let mut leaked = Vec::new();
    for (what, action, to) in moves {
        bob.media.begin(1000, what.as_bytes());
        match action {
            Action::Join { .. } => bob.act(action),
            _ => ann.act(action),
        }
        bob.until(what, is_in(b, to));
        bob.media.finish();
        let there = if to == side { &cat } else { &ann };
        speaker_heard(&bob, there, &format!("after {what}"));
        if heard(there, what) {
            leaked.push(what);
        }
    }
    assert!(leaked.is_empty(), "the next channel heard: {leaked:?}");
}
