use super::*;

fn ended(sharer: UserId) -> ServerMsg {
    ServerMsg::ShareEnded {
        id: lobby_share(sharer).id,
        end: ShareEnd::Stopped,
    }
}

/// A share goes out once the device learned what it encodes. A device
/// that found nothing ends the share and says why, and learns again as
/// the next begins.
#[test]
fn a_share_goes_out_once_the_device_learned_it_encodes() {
    let mut t = T::unlearned(Store::open(":memory:".as_ref(), ME).unwrap(), ME);
    t.act(Action::Connect(A));
    let link = t.link(A);
    t.welcome(A, link, &["Lobby"]);
    assert!(!t.m.wants_encodes(), "no share");
    let share_test = Action::Share {
        server: A,
        channel: LOBBY,
        source: TEST,
    };
    assert_eq!(t.act(share_test.clone()), []);
    assert!(t.m.wants_encodes());
    t.m.learned_encodes(Codecs::default(), t.now);
    assert!(!shares(&t.m.take_out()));
    assert_eq!(t.room(A).share, None);
    assert_eq!(t.room(A).share_problem, Some(ShareProblem::Unsupported));
    assert!(!t.m.wants_encodes());

    assert_eq!(t.act(share_test.clone()), []);
    assert!(t.m.wants_encodes(), "it learns again");
    let h264 = [howl_proto::Codec::H264].into_iter().collect();
    t.m.learned_encodes(h264, t.now);
    assert_eq!(t.m.take_out(), [share_as(2, Some(TEST), 1)]);
    t.act(Action::StopShare(A));
    assert_eq!(t.act(share_test), [share_as(3, Some(TEST), 3)], "learned");
}

/// A share belongs to its channel: the user's move or disconnect ends it.
/// A dropped link shares again once the user is back in that channel, not
/// before, as a new session may land elsewhere first: one to a server
/// before wire revision 5 lands in the first channel. A pick that comes
/// with no room, as after the user left the call, or for a channel the
/// user is not in, shares nothing.
#[test]
fn a_share_ends_with_its_channel_and_outlives_a_dropped_link() {
    let mut t = T::new();
    let share_test = Action::Share {
        server: A,
        channel: LOBBY,
        source: TEST,
    };
    let in_side = Action::Share {
        server: A,
        channel: SIDE,
        source: TEST,
    };
    assert_eq!(t.act(share_test.clone()), [], "offline");
    t.act(Action::Connect(A));
    let link = t.link(A);
    let out = t.welcome(A, link, &["Lobby", "Side"]);
    assert!(!shares(&out), "kept from offline");
    assert_eq!(t.room(A).share, None);
    assert_eq!(t.act(share_test.clone()), [share(Some(TEST), 1)]);
    assert_eq!(t.act(share_test.clone()), [], "sent once");

    t.msg(A, link, started(ME));
    let room = t.room(A);
    let me = room.members.iter().find(|m| m.id == ME).unwrap();
    assert!(me.sharing.is_some());
    let to_side = Out::Send(A, ClientMsg::Move(ChannelId(2)));
    let out = t.act(Action::Join {
        server: A,
        channel: ChannelId(2),
    });
    assert!(
        out.contains(&share(None, 2)) && out.contains(&to_side),
        "{out:?}"
    );
    let moved = ServerMsg::Moved {
        id: ME,
        channel: ChannelId(2),
        by: None,
    };
    let out = t.msg(A, link, moved.clone());
    assert!(!shares(&out), "it stays ended");
    assert_eq!(t.act(share_test.clone()), [], "not in Lobby");
    assert_eq!(t.act(in_side), [share_as(2, Some(TEST), 3)], "a new share");

    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let out = t.pass(Duration::from_secs(1));
    let link = T::dialed(&out, A);
    let out = t.welcome(A, link, &["Lobby", "Side"]);
    assert!(!shares(&out) && out.contains(&to_side));
    assert!(
        t.msg(A, link, moved).contains(&share_as(2, Some(TEST), 1)),
        "in Side, as the same share"
    );

    t.act(Action::Disconnect(A));
    t.act(Action::Connect(A));
    let link = t.link(A);
    let out = t.welcome(A, link, &["Lobby", "Side"]);
    assert!(!shares(&out), "a disconnect ends it");
    assert_eq!(t.act(share_test), [share_as(3, Some(TEST), 1)]);

    let refused = ServerMsg::ShareRefused(ShareRefusal::TooManyShares);
    assert_eq!(
        t.msg(A, link, refused),
        [share_as(3, None, 2)],
        "a refusal ends the goal, and the plane lets go of the source"
    );
    assert_eq!(t.room(A).share_problem, Some(ShareProblem::TooManyShares));
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let out = t.pass(Duration::from_secs(1));
    let link = T::dialed(&out, A);
    assert!(!shares(&t.welcome(A, link, &["Lobby"])));
}

/// The user never chose a channel, and the server put another channel
/// first. Back, the session goes to the channel it was in, by id, and the
/// share waits until it is there. A channel deleted meanwhile ends it, and
/// the user hears why.
#[test]
fn a_share_goes_out_again_only_in_its_own_channel() {
    let mut t = T::new();
    t.act(Action::Connect(A));
    let link = t.link(A);
    t.welcome(A, link, &["Lobby", "Side"]);
    let share_test = Action::Share {
        server: A,
        channel: LOBBY,
        source: TEST,
    };
    assert_eq!(t.act(share_test), [share(Some(TEST), 1)], "in Lobby");

    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let out = t.retry(A);
    let link = T::dialed(&out, A);
    let out = t.welcome(A, link, &["Side", "Lobby"]);
    assert!(!shares(&out), "not in Side: {out:?}");
    assert!(out.contains(&Out::Send(A, ClientMsg::Move(LOBBY))));
    let moved = ServerMsg::Moved {
        id: ME,
        channel: LOBBY,
        by: None,
    };
    let again = t.msg(A, link, moved);
    assert!(again.contains(&share(Some(TEST), 1)), "the same share");

    // Another drop, in which an admin deletes Lobby.
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let out = t.retry(A);
    let link = T::dialed(&out, A);
    assert_eq!(t.m.share_goal(), Some(&TEST), "kept through the drop");
    let out = t.welcome(A, link, &["Side"]);
    assert!(!shares(&out), "Lobby is gone");
    assert_eq!(t.m.share_goal(), None, "and the share with it");
    let room = t.room(A);
    let ended = (room.share, room.share_problem);
    assert_eq!(ended, (None, Some(ShareProblem::NoChannel)));
    let window = ShareSource::Window(9);
    let in_side = Action::Share {
        server: A,
        channel: SIDE,
        source: window.clone(),
    };
    let out = t.act(in_side);
    assert_eq!(out, [share_as(2, Some(window), 1)], "a new share in Side");
}

/// The channel shared to may also go while the session is on its way back
/// there.
#[test]
fn a_share_ends_as_its_channel_goes_before_the_user_is_back_there() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.act(Action::Join {
        server: A,
        channel: SIDE,
    });
    t.msg(A, link, moved_by(SIDE, None));
    t.act(Action::Share {
        server: A,
        channel: SIDE,
        source: TEST,
    });
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let link = T::dialed(&t.retry(A), A);
    t.welcome(A, link, &["Lobby", "Side"]);
    assert_eq!(t.m.share_goal(), Some(&TEST), "on the way to Side");
    let left = ServerInfo {
        channels: vec![ChannelInfo::new(LOBBY, "Lobby")],
        ..ServerInfo::default()
    };
    t.msg(A, link, ServerMsg::Server(left));
    assert_eq!(t.m.share_goal(), None);
    let problem = t.room(A).share_problem;
    assert_eq!(problem, Some(ShareProblem::NoChannel));
}

/// The system stops a camera in the background, so the share pauses
/// there and goes on in front; a screen share runs on. The channel sees
/// the pause on the sharer's row.
#[test]
fn a_camera_share_pauses_in_the_background() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let camera = ShareSource::Camera(crate::view::Lens::Front);
    let paused = |paused, request| {
        Out::Plane(
            A,
            share::ToPlane::Share {
                share: Some((ShareId(1), camera.clone())),
                shape: crate::share::Shape::default(),
                paused,
                request,
            },
        )
    };
    let to = |source| Action::Share {
        server: A,
        channel: LOBBY,
        source,
    };
    let out = t.act(to(camera.clone()));
    assert_eq!(out, [paused(false, 1), viewers([2])]);
    assert_eq!(t.act(Action::Background(true)), [paused(true, 2)]);
    assert_eq!(t.act(Action::Background(true)), [], "once");
    assert_eq!(t.act(Action::Background(false)), [paused(false, 3)]);

    t.act(Action::Background(true));
    let screen = ShareSource::Screen(0);
    let out = t.act(to(screen.clone()));
    assert_eq!(out, [share_as(2, Some(screen), 5)], "another kind");
    assert_eq!(t.act(Action::Background(false)), [], "a screen runs on");

    let other = UserId([2; 32]);
    let away = ShareInfo {
        kind: ShareKind::Camera,
        paused: true,
        ..lobby_share(other)
    };
    t.msg(A, link, ServerMsg::ShareStarted(away));
    let room = t.room(A);
    let theirs = room.members.iter().find(|m| m.id == other).unwrap();
    let sharing = crate::view::Sharing {
        id: away.id,
        channel: LOBBY,
        kind: ShareKind::Camera,
        started_ms: away.started,
        paused: true,
        full: false,
    };
    assert_eq!(theirs.sharing, Some(sharing));
}

/// A camera paused in the background goes out paused again after a
/// dropped link.
#[test]
fn a_paused_camera_goes_out_paused_again_after_a_drop() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let camera = ShareSource::Camera(crate::view::Lens::Back);
    let paused = |paused, request| {
        Out::Plane(
            A,
            share::ToPlane::Share {
                share: Some((ShareId(1), camera.clone())),
                shape: crate::share::Shape::default(),
                paused,
                request,
            },
        )
    };
    t.act(Action::Share {
        server: A,
        channel: LOBBY,
        source: camera.clone(),
    });
    assert_eq!(t.act(Action::Background(true)), [paused(true, 2)]);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let out = t.pass(Duration::from_secs(1));
    let link = T::dialed(&out, A);
    let out = t.welcome(A, link, &["Lobby", "Side"]);
    assert!(out.contains(&paused(true, 1)), "{out:?}");
    assert_eq!(t.act(Action::Background(false)), [paused(false, 2)]);
}

/// The goal the device holds a capture for lasts while the link is down,
/// and a capture the system ended ends the goal it was for, not a newer
/// one.
#[test]
fn a_capture_the_system_ended_ends_its_goal() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let screen = ShareSource::Screen(1);
    t.act(Action::Share {
        server: A,
        channel: LOBBY,
        source: screen.clone(),
    });
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    assert_eq!(t.m.share_goal(), Some(&screen), "while the link is down");
    let out = t.pass(Duration::from_secs(1));
    let link = T::dialed(&out, A);
    t.welcome(A, link, &["Lobby", "Side"]);

    t.m.hold_stopped(&TEST, ShareProblem::Stopped, t.now);
    assert_eq!(t.m.share_goal(), Some(&screen), "another source");
    t.m.hold_stopped(&screen, ShareProblem::Stopped, t.now);
    assert_eq!(t.step(), [share(None, 2)]);
    assert_eq!(t.m.share_goal(), None);
    assert_eq!(t.room(A).share_problem, Some(ShareProblem::Stopped));
}

/// Another window changes the share, so its watchers keep it; after a
/// stop, the same window is a new share.
#[test]
fn another_source_of_a_kind_keeps_the_share_and_a_stop_ends_it() {
    let mut t = T::new();
    t.online(A, vec![]);
    let to = |source| Action::Share {
        server: A,
        channel: LOBBY,
        source,
    };
    let (one, two) = (ShareSource::Window(1), ShareSource::Window(2));
    assert_eq!(t.act(to(one.clone())), [share(Some(one), 1)]);
    assert_eq!(t.act(to(two.clone())), [share(Some(two.clone()), 2)]);
    assert_eq!(t.act(Action::StopShare(A)), [share(None, 3)]);
    assert_eq!(t.act(to(two.clone())), [share_as(2, Some(two), 4)]);
}

/// A failure of a share the user has replaced since leaves the new one.
#[test]
fn only_the_end_of_the_newest_share_ends_the_goal() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let to = |source| Action::Share {
        server: A,
        channel: LOBBY,
        source,
    };
    assert_eq!(t.act(to(TEST)), [share(Some(TEST), 1)]);
    let window = ShareSource::Window(77);
    let out = t.act(to(window.clone()));
    assert_eq!(out, [share_as(2, Some(window), 2)], "another kind");
    let ended = |request| {
        let problem = ShareProblem::NoWindow;
        plane(PlaneEvent::ShareEnded { problem, request })
    };
    assert_eq!(t.event(A, link, ended(1)), [], "the old one");
    assert_eq!(t.room(A).share_problem, None);
    assert_eq!(t.event(A, link, ended(2)), [share(None, 3)]);
    assert_eq!(t.room(A).share_problem, Some(ShareProblem::NoWindow));
}

/// Only a share in this user's channel is watched, one that ended as the
/// user asked included; the watch ends with its share, and the room says
/// whose stopped, by the name from when the watch began, for 3 s.
#[test]
fn a_watch_goes_out_while_its_sharer_shares_here() {
    let mut t = T::new();
    let other = user(2, 1);
    let link = t.online(A, vec![other.clone()]);
    let want = Action::Watch {
        server: A,
        share: Some(lobby_share(other.id).id),
    };
    assert_eq!(t.act(want.clone()), [], "not sharing");
    assert_eq!(t.msg(A, link, started(other.id)), [], "not asked");
    assert_eq!(t.room(A).watch.map(|w| w.sharer), None);
    assert_eq!(t.act(want.clone()), [watch(Some(other.id), 1)]);
    assert_eq!(t.room(A).watching, None, "until its lane opens");
    t.event(A, link, watching(Some(other.id)));
    assert_eq!(t.room(A).watching, feed(other.id));

    // The plane, whose lane the server closed, sends nothing of it.
    let renamed = ServerMsg::Renamed {
        id: other.id,
        name: "Bea".into(),
    };
    t.msg(A, link, renamed);
    t.event(A, link, watching(None));
    let gone = ended(other.id);
    assert_eq!(t.msg(A, link, gone), [watch(None, 2)]);
    let room = t.room(A);
    assert_eq!(
        room.watch.map(|w| w.sharer),
        None,
        "the share ended the watch"
    );
    let notice = room.notice.unwrap();
    assert_eq!(
        (notice.kind, notice.user, notice.name.as_str()),
        (NoticeKind::StoppedSharing, other.id, "user 2")
    );
    assert_eq!(t.msg(A, link, started(other.id)), [], "the goal is gone");
    t.pass(Duration::from_millis(2_999));
    assert!(t.room(A).notice.is_some());
    t.pass(Duration::from_millis(1));
    assert_eq!(t.room(A).notice, None, "3 s");

    let none = Action::Watch {
        server: A,
        share: None,
    };
    assert_eq!(t.act(none), []);
    assert_eq!(t.act(want), [watch(Some(other.id), 3)]);
    let why = ShareRefusal::TooManyWatchers(lobby_share(other.id).id);
    let refused = plane(PlaneEvent::WatchRefused { why, request: 3 });
    assert_eq!(t.event(A, link, refused), [], "a refusal ends the goal");
    assert_eq!(t.room(A).watch.map(|w| w.sharer), None);
    t.msg(A, link, ended(other.id));
    assert_eq!(t.msg(A, link, started(other.id)), []);
}

/// The room tells what this user asked to share and to watch before the
/// server answers. A watch belongs to the channel it began in: a move to
/// another or a disconnect ends it, and a join of the channel the user is
/// in keeps it.
#[test]
fn a_watch_ends_with_its_channel_and_the_room_tells_both_goals() {
    let mut t = T::new();
    let other = user(2, 1);
    let link = t.online(A, vec![other.clone()]);
    let watch_other = Action::Watch {
        server: A,
        share: Some(lobby_share(other.id).id),
    };
    t.msg(A, link, started(other.id));
    t.act(Action::Share {
        server: A,
        channel: LOBBY,
        source: TEST,
    });
    t.act(watch_other.clone());
    let room = t.room(A);
    assert_eq!(
        (room.share, room.watch.map(|w| w.sharer)),
        (Some(TEST), Some(other.id))
    );

    let here = Action::Join {
        server: A,
        channel: ChannelId(1),
    };
    t.act(here);
    assert_eq!(
        t.room(A).watch.map(|w| w.sharer),
        Some(other.id),
        "the channel it is in"
    );
    t.act(Action::Join {
        server: A,
        channel: ChannelId(2),
    });
    let room = t.room(A);
    assert_eq!(
        (room.share, room.watch.map(|w| w.sharer)),
        (None, None),
        "another channel"
    );

    t.act(watch_other);
    assert_eq!(t.room(A).watch.map(|w| w.sharer), Some(other.id));
    t.act(Action::Disconnect(A));
    t.act(Action::Connect(A));
    let link_again = t.link(A);
    assert_ne!(link, link_again);
    t.event(
        A,
        link_again,
        welcome(vec!["Lobby".into()], vec![other.clone()]),
    );
    assert_eq!(
        t.room(A).watch.map(|w| w.sharer),
        None,
        "a disconnect ends it"
    );
    assert_eq!(t.msg(A, link_again, started(other.id)), []);
}

/// What the room shows of a lane to `sharer` that a path carries.
fn feed(sharer: UserId) -> Option<Feed> {
    Some(Feed {
        sharer,
        ready: true,
    })
}

/// The quality is the user's choice for every share: a share that runs
/// goes to the plane again at the new size, and with none nothing goes
/// out. It shows in the settings.
#[test]
fn a_new_share_quality_goes_to_a_running_share() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let quality = |q| Action::ShareQuality(q);
    let sent = |quality, request| {
        Out::Plane(
            A,
            share::ToPlane::Share {
                share: Some((ShareId(1), TEST)),
                shape: crate::share::Shape {
                    quality,
                    ..Default::default()
                },
                paused: false,
                request,
            },
        )
    };
    assert_eq!(t.settings().share_quality, ShareQuality::P1080);
    assert_eq!(t.act(quality(ShareQuality::P720)), [], "no share");
    assert_eq!(t.settings().share_quality, ShareQuality::P720);
    let share_test = Action::Share {
        server: A,
        channel: LOBBY,
        source: TEST,
    };
    assert_eq!(t.act(share_test), [sent(ShareQuality::P720, 1)]);
    t.msg(A, link, started(ME));
    let to_original = t.act(quality(ShareQuality::Original));
    assert_eq!(to_original, [sent(ShareQuality::Original, 2)]);
    assert_eq!(t.act(quality(ShareQuality::Original)), [], "sent once");
}

/// A frame rate and a bitrate go to a running share as a quality does,
/// and are kept.
#[test]
fn a_new_share_frame_rate_or_bitrate_goes_to_a_running_share() {
    use crate::view::{ShareBitrate, ShareFps};
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.act(Action::Share {
        server: A,
        channel: LOBBY,
        source: TEST,
    });
    t.msg(A, link, started(ME));
    let sent = |fps, bitrate, request| {
        Out::Plane(
            A,
            share::ToPlane::Share {
                share: Some((ShareId(1), TEST)),
                shape: crate::share::Shape {
                    quality: ShareQuality::default(),
                    fps,
                    bitrate,
                },
                paused: false,
                request,
            },
        )
    };
    let to_30 = t.act(Action::ShareFps(ShareFps::F30));
    assert_eq!(to_30, [sent(ShareFps::F30, ShareBitrate::Auto, 2)]);
    let to_4 = t.act(Action::ShareBitrate(ShareBitrate::M4));
    assert_eq!(to_4, [sent(ShareFps::F30, ShareBitrate::M4, 3)]);
    let settings = t.settings();
    assert_eq!(
        (settings.share_fps, settings.share_bitrate),
        (ShareFps::F30, ShareBitrate::M4)
    );
}

/// The layer chosen goes to the plane while the watch lasts; a new watch
/// starts at 自动. What the plane offers shows in the room, until the
/// watch ends.
#[test]
fn a_watch_layer_goes_to_the_plane_and_a_new_watch_starts_at_auto() {
    let mut t = T::new();
    let (two, three) = (user(2, 0), user(3, 0));
    let link = t.online(A, vec![two.clone(), three.clone()]);
    t.msg(A, link, started(two.id));
    t.msg(A, link, started(three.id));
    let pick = |layer| Action::WatchLayer { server: A, layer };
    assert_eq!(t.act(pick(Some(1))), [], "no watch, no layer");
    t.act(Action::Watch {
        server: A,
        share: Some(lobby_share(two.id).id),
    });
    let to_plane = |layer| Out::Plane(A, share::ToPlane::Layer(layer));
    assert_eq!(t.act(pick(Some(1))), [to_plane(Some(1))]);
    assert_eq!(t.act(pick(Some(1))), [], "sent once");
    // The plane offers the layers of a lane it opened.
    t.event(A, link, watching(Some(two.id)));
    let offer = PlaneEvent::Offer {
        layers: vec![(1920, 1080), (1280, 720)],
        on: Some(1),
    };
    t.event(A, link, plane(offer));
    let layers = t.room(A).watch_layers;
    assert_eq!(layers.offered.len(), 2);
    assert_eq!((layers.getting, layers.chosen), (Some(1), Some(1)));
    let other = t.act(Action::Watch {
        server: A,
        share: Some(lobby_share(three.id).id),
    });
    assert!(other.contains(&to_plane(None)), "{other:?}");
    assert_eq!(t.room(A).watch_layers.chosen, None);
    t.event(A, link, plane(PlaneEvent::Watching(None)));
    assert_eq!(t.room(A).watch_layers, WatchLayers::default());
}

/// The user chooses a picture's size, not a place in the list: as the
/// sharer's quality changes the layers, the plane hears that size's new
/// place once, also while the first offers list only the largest layers.
/// The menu marks the size, or the one below it that comes in its place.
#[test]
fn a_chosen_size_stays_as_the_sharer_changes_the_layers() {
    const P2160: (u32, u32) = (3840, 2160);
    const P1080: (u32, u32) = (1920, 1080);
    const P720: (u32, u32) = (1280, 720);
    let mut t = T::new();
    let two = user(2, 1);
    let link = watching_on_a_path(&mut t, &two);
    let offers = |t: &mut T, sizes: &[(u32, u32)]| -> Vec<Out> {
        let part = |n| PlaneEvent::Offer {
            layers: sizes[..n].to_vec(),
            on: Some(0),
        };
        (1..=sizes.len())
            .flat_map(|n| t.event(A, link, plane(part(n))))
            .collect()
    };
    let marked = |t: &mut T| {
        let layers = t.room(A).watch_layers;
        let marked = layers.offered.get(usize::from(layers.chosen?))?;
        Some((marked.width, marked.height))
    };
    let to_plane = |layer| Out::Plane(A, share::ToPlane::Layer(layer));
    let pick = |layer| Action::WatchLayer { server: A, layer };

    assert_eq!(offers(&mut t, &[P1080, P720]), []);
    assert_eq!(t.act(pick(Some(1))), [to_plane(Some(1))]);
    assert_eq!(offers(&mut t, &[P2160, P1080, P720]), [to_plane(Some(2))]);
    assert_eq!(marked(&mut t), Some(P720));
    assert_eq!(offers(&mut t, &[P1080, P720]), [to_plane(Some(1))]);
    assert_eq!(marked(&mut t), Some(P720));

    offers(&mut t, &[P2160, P1080, P720]);
    assert_eq!(t.act(pick(Some(0))), [to_plane(Some(0))]);
    assert_eq!(offers(&mut t, &[P1080, P720]), [], "the largest below it");
    assert_eq!(marked(&mut t), Some(P1080));
    assert_eq!(offers(&mut t, &[P2160, P1080, P720]), []);
    assert_eq!(marked(&mut t), Some(P2160), "its own again");

    assert_eq!(t.act(pick(Some(2))), [to_plane(Some(2))]);
    assert_eq!(offers(&mut t, &[P2160, P1080]), []);
    assert_eq!(
        marked(&mut t),
        Some(P1080),
        "none so small, so the smallest"
    );
    assert_eq!(t.act(pick(None)), [to_plane(None)]);
    assert_eq!(offers(&mut t, &[P1080, P720]), []);
    assert_eq!(marked(&mut t), None, "自动 stays");
}

/// The size of the watched picture stays over a dropped link, so nothing
/// turns until a new picture comes, and a watch of another share starts
/// without one.
#[test]
fn the_size_of_the_watched_picture_stays_over_a_drop_and_goes_with_the_watch() {
    let mut t = T::new();
    let (two, three) = (user(2, 0), user(3, 0));
    let link = t.online(A, vec![two.clone(), three.clone()]);
    t.msg(A, link, started(two.id));
    t.msg(A, link, started(three.id));
    let watch = |t: &mut T, sharer| {
        t.act(Action::Watch {
            server: A,
            share: Some(lobby_share(sharer).id),
        })
    };
    let size = |t: &mut T| t.room(A).watch.and_then(|w| w.size);
    let upright = ShareLayer {
        width: 1080,
        height: 1920,
    };
    watch(&mut t, two.id);
    t.event(A, link, watching(Some(two.id)));
    assert_eq!(size(&mut t), None);
    t.event(A, link, plane(PlaneEvent::Size(1080, 1920)));
    assert_eq!(size(&mut t), Some(upright));

    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    assert_eq!(size(&mut t), Some(upright), "the last picture stays");

    let out = t.retry(A);
    let link = T::dialed(&out, A);
    let channels = vec!["Lobby".into(), "Side".into()];
    let members = vec![two.clone(), three.clone()];
    t.event(A, link, welcome(channels, members));
    let shares = [two.id, three.id].map(lobby_share);
    t.msg(A, link, ServerMsg::Shares(shares.into()));
    t.event(A, link, watching(Some(two.id)));
    assert_eq!(size(&mut t), Some(upright), "until a new one comes");

    watch(&mut t, three.id);
    assert_eq!(size(&mut t), None);
    t.event(A, link, plane(PlaneEvent::Size(1080, 1920)));
    assert_eq!(size(&mut t), None, "of the picture still on its way out");
}

/// The user's transport keys go to the plane, and where the watch plays
/// shows in the room until another watch starts live.
#[test]
fn the_transport_goes_to_the_plane_and_a_new_watch_plays_live() {
    let mut t = T::new();
    let (two, three) = (user(2, 0), user(3, 0));
    let link = t.online(A, vec![two.clone(), three.clone()]);
    t.msg(A, link, started(two.id));
    t.msg(A, link, started(three.id));
    t.act(Action::Watch {
        server: A,
        share: Some(lobby_share(two.id).id),
    });
    t.event(A, link, watching(Some(two.id)));
    let back = Action::Transport {
        server: A,
        transport: Transport::Back,
    };
    let to_plane = Out::Plane(A, share::ToPlane::Transport(Transport::Back));
    assert_eq!(t.act(back), [to_plane]);
    let behind = Playback::Behind {
        seconds: 10,
        paused: false,
    };
    t.event(A, link, plane(PlaneEvent::Playback(behind)));
    t.event(A, link, plane(PlaneEvent::Reach(25)));
    assert_eq!((t.room(A).playback, t.room(A).reach), (behind, 25));
    t.act(Action::Watch {
        server: A,
        share: Some(lobby_share(three.id).id),
    });
    t.event(A, link, watching(Some(three.id)));
    assert_eq!((t.room(A).playback, t.room(A).reach), (Playback::Live, 0));
    t.event(A, link, plane(PlaneEvent::Reach(3)));
    t.event(A, link, plane(PlaneEvent::Watching(None)));
    assert_eq!(t.room(A).reach, 0, "the watch ended");
}

/// Each link reads its stats only while the front end shows them, and
/// what it reads goes out once each.
#[test]
fn stats_come_only_while_shown() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let stats = crate::view::ShareStats::default();
    t.event(A, link, plane(PlaneEvent::Stats(stats.clone())));
    let answers = |t: &mut T| {
        (t.m.updates().into_iter())
            .filter(|u| matches!(u, Update::Stats { .. }))
            .count()
    };
    assert_eq!(answers(&mut t), 0, "not shown");
    assert_eq!(
        t.act(Action::ShowStats(true)),
        [Out::Plane(A, share::ToPlane::Stats(true))]
    );
    t.event(A, link, plane(PlaneEvent::Stats(stats)));
    assert_eq!(answers(&mut t), 1);
    assert_eq!(answers(&mut t), 0, "once");
    assert_eq!(
        t.act(Action::ShowStats(false)),
        [Out::Plane(A, share::ToPlane::Stats(false))]
    );
}

/// Who watches this user's share is what the plane last said, until the
/// link drops.
#[test]
fn the_watchers_follow_the_plane_until_the_link_drops() {
    let mut t = T::new();
    let (two, three) = (user(2, 1), user(3, 1));
    let link = t.online(A, vec![two.clone(), three.clone()]);
    let watchers = |ids: &[UserId]| plane(PlaneEvent::Watchers(ids.to_vec()));
    t.event(A, link, watchers(&[two.id, three.id]));
    assert_eq!(t.room(A).watchers, [two.id, three.id]);
    t.event(A, link, watchers(&[three.id]));
    assert_eq!(t.room(A).watchers, [three.id]);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    assert_eq!(t.room(A).watchers, []);
}

/// The server keeps the lane it had when it refuses a new watch, so the
/// model goes back to it; a refusal of an older request changes nothing,
/// even one for the sharer asked for again since.
#[test]
fn a_refused_watch_falls_back_to_the_share_still_watched() {
    let mut t = T::new();
    let (two, three) = (user(2, 1), user(3, 1));
    let link = t.online(A, vec![two.clone(), three.clone()]);
    t.msg(A, link, started(two.id));
    t.msg(A, link, started(three.id));
    let to = |user| Action::Watch {
        server: A,
        share: Some(lobby_share(user).id),
    };
    let refused = |why, request| plane(PlaneEvent::WatchRefused { why, request });
    assert_eq!(t.act(to(two.id)), [watch(Some(two.id), 1)]);
    t.event(A, link, watching(Some(two.id)));
    assert_eq!(t.act(to(three.id)), [watch(Some(three.id), 2)]);
    assert_eq!(t.act(to(two.id)), [watch(Some(two.id), 3)]);
    assert_eq!(t.act(to(three.id)), [watch(Some(three.id), 4)]);
    let late = refused(ShareRefusal::NotSharing(lobby_share(three.id).id), 2);
    assert_eq!(t.event(A, link, late), [], "not the newest request");
    assert_eq!(t.room(A).share_problem, None);

    let full = refused(ShareRefusal::TooManyWatchers(lobby_share(three.id).id), 4);
    assert_eq!(t.event(A, link, full), []);
    let room = t.room(A);
    assert_eq!(room.watching, feed(two.id));
    assert_eq!(room.share_problem, Some(ShareProblem::TooManyWatchers));
    let stop = Action::Watch {
        server: A,
        share: None,
    };
    assert_eq!(t.act(stop), [watch(None, 5)], "the kept lane closes");
}

/// Each watch plays its sound in a speaker never used before, at the
/// share volume, which applies at once to the watch in progress.
#[test]
fn a_watched_shares_sound_has_a_new_speaker_at_the_share_volume() {
    let mut t = T::new();
    let other = user(2, 1);
    let link = t.online(A, vec![other.clone()]);
    let voice = t.m.speaker(A, link, VoiceId(2)).unwrap();
    assert_eq!(t.m.share_speaker(A, link), None, "no watch");
    assert_eq!(t.event(A, link, watching(Some(other.id))), []);
    let first = t.m.share_speaker(A, link).unwrap();
    assert_ne!(first, voice);
    assert_eq!(t.m.share_speaker(A, link + 1), None, "an older link");

    let quiet = Volume {
        db: -6,
        muted: false,
    };
    let gain = quiet.gain();
    let out = t.act(Action::SetShareVolume(quiet));
    assert_eq!(
        out,
        [Out::Gain {
            speaker: first,
            gain
        }]
    );
    assert_eq!(t.settings().share_volume, quiet);
    assert_eq!(t.event(A, link, watching(None)), [Out::Forget(first)]);
    assert_eq!(t.m.share_speaker(A, link), None);

    assert_eq!(t.event(A, link, watching(Some(other.id))).len(), 1);
    let again = t.m.share_speaker(A, link).unwrap();
    assert_ne!(again, first);
    let out = t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    assert!(out.contains(&Out::Forget(again)), "{out:?}");
}

/// The share's sound is on until the user turns it off; each link hears
/// of a change once, and a new link only of a sound that is off.
#[test]
fn the_share_sound_switch_reaches_every_link_once() {
    let mut t = T::new();
    assert!(t.settings().share_sound);
    let link = t.online(A, vec![]);
    let sound = |on| Out::Plane(A, share::ToPlane::Sound(on));
    assert_eq!(t.act(Action::SetShareSound(false)), [sound(false)]);
    assert_eq!(t.act(Action::SetShareSound(false)), []);
    assert!(!t.settings().share_sound);

    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let out = t.pass(Duration::from_secs(1));
    let link = T::dialed(&out, A);
    let out = t.welcome(A, link, &["Lobby"]);
    assert!(out.contains(&sound(false)), "{out:?}");
    let on = sound(true);
    assert_eq!(t.act(Action::SetShareSound(true)), [on]);
}

/// The preview is off until the user asks for it, and not kept; each link
/// hears of a change once, a new link only of a preview that is on, and
/// the room shows what the plane says the screen shows.
#[test]
fn the_preview_reaches_every_link_once_and_the_room_shows_the_planes_word() {
    let mut t = T::new();
    assert!(!t.settings().preview);
    let link = t.online(A, vec![]);
    let preview = |on| Out::Plane(A, share::ToPlane::Preview(on));
    assert_eq!(t.act(Action::Preview(true)), [preview(true)]);
    assert_eq!(t.act(Action::Preview(true)), []);
    assert!(t.settings().preview);
    assert!(!t.room(A).previewing, "until the plane says so");
    t.event(A, link, plane(PlaneEvent::Previewing(true)));
    assert!(t.room(A).previewing);

    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    assert!(!t.room(A).previewing, "its plane is gone");
    let out = t.pass(Duration::from_secs(1));
    let link = T::dialed(&out, A);
    let out = t.welcome(A, link, &["Lobby"]);
    assert!(out.contains(&preview(true)), "{out:?}");
    assert!(!t.room(A).previewing, "a new plane");
    assert_eq!(t.act(Action::Preview(false)), [preview(false)]);
}

/// A watch goes on with its picture off, as the room shows it. Each link hears of a change once, a new link only of
/// a picture that is off.
#[test]
fn a_watch_with_no_picture_goes_on() {
    let mut t = T::new();
    let two = user(2, 0);
    let link = t.online(A, vec![two.clone()]);
    t.msg(A, link, started(two.id));
    t.act(Action::Watch {
        server: A,
        share: Some(lobby_share(two.id).id),
    });
    t.event(A, link, watching(Some(two.id)));
    let picture = |on| Out::Plane(A, share::ToPlane::Picture(on));
    assert_eq!(t.act(Action::ShowWatch(true)), [], "on at first");
    let watch = t.room(A).watch.clone();
    assert!(watch.is_some());
    assert_eq!(t.act(Action::ShowWatch(false)), [picture(false)]);
    assert_eq!(t.act(Action::ShowWatch(false)), []);
    assert_eq!(t.room(A).watch, watch);

    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let out = t.pass(Duration::from_secs(1));
    let link = T::dialed(&out, A);
    let out = t.welcome(A, link, &["Lobby"]);
    assert!(out.contains(&picture(false)), "{out:?}");
    assert_eq!(t.act(Action::ShowWatch(true)), [picture(true)]);
}

/// A user watches one share at a time, across servers.
#[test]
fn watching_on_one_server_ends_the_watch_on_another() {
    let mut t = T::new();
    let (two, three) = (user(2, 1), user(3, 1));
    let a = t.online(A, vec![two.clone()]);
    let b = t.online(B, vec![three.clone()]);
    t.msg(A, a, started(two.id));
    t.msg(B, b, started(three.id));
    let on = |server, sharer| Action::Watch {
        server,
        share: Some(lobby_share(sharer).id),
    };
    assert_eq!(t.act(on(A, two.id)), [watch(Some(two.id), 1)]);
    let out = t.act(on(B, three.id));
    let on_b = Out::Plane(
        B,
        share::ToPlane::Watch {
            watch: Some(target(three.id)),
            request: 1,
        },
    );
    assert!(
        out.contains(&watch(None, 2)) && out.contains(&on_b),
        "{out:?}"
    );
    let off_b = Action::Watch {
        server: B,
        share: None,
    };
    assert_eq!(t.act(off_b).len(), 1, "A stays off");
}

/// A watch the plane ends before a path carried it, as no path reaches
/// the sharer, the relay is full or the path is too slow, ends the goal,
/// and the user hears why.
#[test]
fn a_watch_the_plane_ends_ends_the_goal() {
    for problem in [
        ShareProblem::Unreachable,
        ShareProblem::RelayFull,
        ShareProblem::TooSlow,
    ] {
        let mut t = T::new();
        let other = user(2, 1);
        let link = t.online(A, vec![other.clone()]);
        t.msg(A, link, started(other.id));
        let want = Action::Watch {
            server: A,
            share: Some(lobby_share(other.id).id),
        };
        assert_eq!(t.act(want), [watch(Some(other.id), 1)]);
        let sharer = other.id;
        let lost = LinkEvent::Plane(PlaneEvent::WatchEnded { sharer, problem });
        assert_eq!(t.event(A, link, lost), [watch(None, 2)]);
        assert_eq!(t.room(A).share_problem, Some(problem));
        assert_eq!(t.msg(A, link, started(other.id)), [], "the goal is gone");
    }
}

/// Watches `other`'s share on A, carried by a path, and returns the link.
fn watching_on_a_path(t: &mut T, other: &User) -> u64 {
    let link = t.online(A, vec![other.clone()]);
    t.msg(A, link, started(other.id));
    t.act(Action::Watch {
        server: A,
        share: Some(lobby_share(other.id).id),
    });
    t.event(A, link, watching(Some(other.id)));
    link
}

/// What the plane says when the lane to `sharer` finds no path.
fn unreachable(sharer: UserId) -> LinkEvent {
    plane(PlaneEvent::WatchEnded {
        sharer,
        problem: ShareProblem::Unreachable,
    })
}

/// A path that carried the share and is lost, as the sharer's network
/// drops for a moment, keeps the watch while the share runs: the plane
/// gets a new lane each time one finds no path, and once a path carries
/// the share again, a later drop waits anew.
#[test]
fn a_watch_outlives_its_sharers_short_network_drop() {
    let mut t = T::new();
    let other = user(2, 1);
    let link = watching_on_a_path(&mut t, &other);
    assert_eq!(
        t.event(A, link, unreachable(other.id)),
        [watch(Some(other.id), 2)]
    );
    t.event(A, link, plane(PlaneEvent::Watching(None)));
    let room = t.room(A);
    assert_eq!(room.watch.map(|w| w.share), Some(lobby_share(other.id).id));
    assert_eq!(room.share_problem, None);
    t.pass(Duration::from_secs(7));
    assert_eq!(
        t.event(A, link, unreachable(other.id)),
        [watch(Some(other.id), 3)]
    );
    t.pass(Duration::from_secs(7));
    t.event(A, link, watching(Some(other.id)));
    t.pass(Duration::from_secs(10));
    assert!(t.room(A).watch.is_some(), "the wait ended with the path");
    assert_eq!(
        t.event(A, link, unreachable(other.id)),
        [watch(Some(other.id), 4)]
    );
    t.pass(Duration::from_secs(19));
    assert!(t.room(A).watch.is_some(), "a new wait");
    assert!(!stopped_sharing(&mut t));
}

/// A sharer still away when the wait is over ends the watch, and the
/// user hears that no path reached them: their share still runs. A
/// change of the share meanwhile does not wait anew.
#[test]
fn a_watch_whose_sharer_stays_unreachable_ends_after_the_wait() {
    let mut t = T::new();
    let other = user(2, 1);
    let link = watching_on_a_path(&mut t, &other);
    t.event(A, link, unreachable(other.id));
    t.pass(Duration::from_secs(1));
    let full = ServerMsg::ShareChanged {
        id: lobby_share(other.id).id,
        paused: false,
        full: true,
    };
    t.msg(A, link, full);
    t.pass(Duration::from_secs(18));
    assert_eq!(
        t.event(A, link, unreachable(other.id)),
        [watch(Some(other.id), 3)]
    );
    assert_eq!(t.pass(Duration::from_secs(1)), [watch(None, 4)]);
    let room = t.room(A);
    assert_eq!(room.watch, None);
    assert_eq!(room.share_problem, Some(ShareProblem::Unreachable));
    assert!(!stopped_sharing(&mut t));
}

/// A share that stops for good while the watch waits for a path ends the
/// watch at once.
#[test]
fn a_watch_waiting_for_a_path_ends_at_once_when_the_share_stops() {
    let mut t = T::new();
    let other = user(2, 1);
    let link = watching_on_a_path(&mut t, &other);
    t.event(A, link, unreachable(other.id));
    t.msg(A, link, ended(other.id));
    assert_eq!(t.room(A).watch, None);
    assert!(stopped_sharing(&mut t));
}

/// Choosing the watched share again changes nothing: the layer chosen
/// stays, a path lost later still waits for the sharer, and a choice
/// during the wait does not start it anew.
#[test]
fn choosing_the_watched_share_again_keeps_the_watch() {
    let mut t = T::new();
    let other = user(2, 1);
    let link = watching_on_a_path(&mut t, &other);
    let again = Action::Watch {
        server: A,
        share: Some(lobby_share(other.id).id),
    };
    assert_eq!(t.act(again.clone()), [], "nothing new for the plane");
    assert_eq!(
        t.event(A, link, unreachable(other.id)),
        [watch(Some(other.id), 2)]
    );
    t.pass(Duration::from_secs(10));
    t.act(Action::WatchLayer {
        server: A,
        layer: Some(1),
    });
    assert_eq!(t.act(again), []);
    assert_eq!(t.room(A).watch_layers.chosen, Some(1));
    assert!(t.pass(Duration::from_secs(10)).contains(&watch(None, 3)));
    assert_eq!(t.room(A).share_problem, Some(ShareProblem::Unreachable));
}

/// A switch the server refuses goes back to the watch as it was: a path
/// lost on its lane, also one lost while the switch was asked, still
/// waits for the sharer, and the layer chosen comes back.
#[test]
fn a_refused_switch_keeps_the_watch_it_falls_back_to() {
    let mut t = T::new();
    let (two, three) = (user(2, 1), user(3, 1));
    let link = t.online(A, vec![two.clone(), three.clone()]);
    t.msg(A, link, started(two.id));
    t.msg(A, link, started(three.id));
    let to = |user| Action::Watch {
        server: A,
        share: Some(lobby_share(user).id),
    };
    t.act(to(two.id));
    t.event(A, link, watching(Some(two.id)));
    t.act(Action::WatchLayer {
        server: A,
        layer: Some(1),
    });
    assert!(t.act(to(three.id)).contains(&watch(Some(three.id), 2)));
    let hunting = PlaneEvent::Watching(Some((two.id, false)));
    t.event(A, link, plane(hunting));
    let why = ShareRefusal::TooManyWatchers(lobby_share(three.id).id);
    let back = t.event(A, link, plane(PlaneEvent::WatchRefused { why, request: 2 }));
    assert_eq!(
        t.event(A, link, unreachable(two.id)),
        [watch(Some(two.id), 3)]
    );
    let room = t.room(A);
    assert_eq!(room.watch.map(|w| w.share), Some(lobby_share(two.id).id));
    assert_eq!(room.share_problem, Some(ShareProblem::TooManyWatchers));
    assert_eq!(room.watch_layers.chosen, Some(1));
    let layer = Out::Plane(A, share::ToPlane::Layer(Some(1)));
    assert!(back.contains(&layer), "{back:?}");
}

/// Choosing the watched share back before the server answers a switch
/// keeps the watch of it, whose lane the plane never left.
#[test]
fn choosing_the_watched_share_back_during_a_switch_keeps_the_watch() {
    let mut t = T::new();
    let (two, three) = (user(2, 1), user(3, 1));
    let link = t.online(A, vec![two.clone(), three.clone()]);
    t.msg(A, link, started(two.id));
    t.msg(A, link, started(three.id));
    let to = |user| Action::Watch {
        server: A,
        share: Some(lobby_share(user).id),
    };
    t.act(to(two.id));
    t.event(A, link, watching(Some(two.id)));
    assert_eq!(t.act(to(three.id)), [watch(Some(three.id), 2)]);
    assert_eq!(t.act(to(two.id)), [watch(Some(two.id), 3)]);
    assert_eq!(
        t.event(A, link, unreachable(two.id)),
        [watch(Some(two.id), 4)]
    );
}

/// A dropped link has no lanes, so the room shows no watch; the goal
/// stays, and goes out again on the next link.
#[test]
fn a_dropped_link_watches_nothing_until_it_is_back() {
    let mut t = T::new();
    let other = user(2, 1);
    let link = t.online(A, vec![other.clone()]);
    t.msg(A, link, started(other.id));
    let want = Action::Watch {
        server: A,
        share: Some(lobby_share(other.id).id),
    };
    t.act(want);
    t.event(A, link, watching(Some(other.id)));
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    assert_eq!(t.room(A).watching, None);
    let out = t.pass(Duration::from_secs(1));
    let link = T::dialed(&out, A);
    t.event(A, link, welcome(vec!["Lobby".into()], vec![other.clone()]));
    let running = ServerMsg::Shares(vec![lobby_share(other.id)]);
    assert_eq!(t.msg(A, link, running), [watch(Some(other.id), 1)]);
}

/// The front end hears of each start and stop at once, before any server
/// or media answers. One share at a time: a share on B ends the one on A.
#[test]
fn a_share_or_watch_shows_at_once_and_one_share_goes_at_a_time() {
    let mut t = T::new();
    let other = user(2, 1);
    sharing_and_watching(&mut t, &other);
    let told = |t: &mut T, action: Action| {
        t.m.updates();
        t.act(action);
        (t.m.updates().iter()).any(|u| matches!(u, Update::Servers(_)))
    };
    let stop_watch = Action::Watch {
        server: A,
        share: None,
    };
    assert!(told(&mut t, stop_watch), "stop watching");
    let watch_again = Action::Watch {
        server: A,
        share: Some(lobby_share(other.id).id),
    };
    assert!(told(&mut t, watch_again), "watch");
    let on_b = Action::Share {
        server: B,
        channel: LOBBY,
        source: TEST,
    };
    assert!(told(&mut t, on_b), "share");
    assert_eq!((t.room(A).share, t.room(B).share), (None, Some(TEST)));
    let stop = Action::StopShare(B);
    assert!(told(&mut t, stop), "stop sharing");
}

/// A move by an invite link is a move: to another channel it ends the
/// share and the watch, as the channel button does; to this one it keeps
/// them.
#[test]
fn a_move_by_invite_ends_the_share_and_the_watch() {
    let mut t = T::new();
    let other = user(2, 1);
    sharing_and_watching(&mut t, &other);
    let invite = |channel: &str| Action::AddServer {
        key: A,
        addr: "10:1".into(),
        invite: None,
        channel: Some(channel.into()),
    };
    t.act(invite("Lobby"));
    let room = t.room(A);
    assert_eq!(
        (room.share, room.watch.map(|w| w.sharer)),
        (Some(TEST), Some(other.id))
    );
    t.act(invite("Side"));
    let room = t.room(A);
    assert_eq!((room.share, room.watch.map(|w| w.sharer)), (None, None));
}

/// A server that removes or refuses this user ends the share and the
/// watch there: back in later, neither goes out again.
#[test]
fn a_removal_ends_the_share_and_the_watch() {
    let mut t = T::new();
    let other = user(2, 1);
    let link = sharing_and_watching(&mut t, &other);
    t.event(A, link, LinkEvent::Closed(CloseReason::Removed));
    t.act(Action::Connect(A));
    let link = t.link(A);
    let out = t.event(A, link, welcome(vec!["Lobby".into()], vec![other.clone()]));
    assert!(
        !out.iter()
            .any(|o| matches!(o, Out::Plane(_, share::ToPlane::Share { .. }))),
        "{out:?}"
    );
    assert_eq!(t.msg(A, link, started(other.id)), []);
    let room = t.room(A);
    assert_eq!((room.share, room.watch.map(|w| w.sharer)), (None, None));
}

/// Why a share or a watch ended shows for 3 s.
#[test]
fn a_share_problem_shows_for_3_s() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.act(Action::Share {
        server: A,
        channel: LOBBY,
        source: TEST,
    });
    let refused = ServerMsg::ShareRefused(ShareRefusal::TooManyShares);
    t.msg(A, link, refused);
    assert_eq!(t.room(A).share_problem, Some(ShareProblem::TooManyShares));
    t.pass(Duration::from_millis(2_999));
    assert_eq!(t.room(A).share_problem, Some(ShareProblem::TooManyShares));
    t.m.updates();
    t.pass(Duration::from_millis(1));
    assert_eq!(t.room(A).share_problem, None);
    assert!((t.m.updates().iter()).any(|u| matches!(u, Update::Servers(_))));
}

/// While the link is down, the user may still stop the share and the
/// watch, and neither goes out once it is back.
#[test]
fn a_share_and_a_watch_stop_while_the_link_is_down() {
    let mut t = T::new();
    let other = user(2, 1);
    let link = sharing_and_watching(&mut t, &other);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    t.act(Action::StopShare(A));
    t.act(Action::Watch {
        server: A,
        share: None,
    });
    let room = t.room(A);
    assert_eq!((room.share, room.watch.map(|w| w.sharer)), (None, None));
    let out = t.pass(Duration::from_secs(1));
    let link = T::dialed(&out, A);
    let out = t.welcome(A, link, &["Lobby"]);
    assert!(
        !out.iter()
            .any(|o| matches!(o, Out::Plane(_, share::ToPlane::Share { .. }))),
        "{out:?}"
    );
    assert_eq!(t.msg(A, link, started(other.id)), []);
}

/// The shares the server lists to a new session ran before it: they show
/// on their sharers with the server's start time, and none is news. A
/// share that begins later in this user's channel is news once, at its
/// time, until this user reads it; one in another channel is not.
#[test]
fn listed_shares_show_with_their_start_and_only_a_later_share_here_is_news() {
    let mut t = T::new();
    let (two, three, four) = (user(2, 1), user(3, 2), user(4, 1));
    t.act(Action::Connect(A));
    let link = t.link(A);
    let channels = vec!["Lobby".into(), "Side".into()];
    let others = vec![two.clone(), three.clone(), four.clone()];
    t.event(A, link, welcome(channels, others));
    assert!(!t.room(A).shares_known, "until the server lists them");

    let ran = ShareInfo {
        started: 5_000,
        ..lobby_share(two.id)
    };
    t.msg(A, link, ServerMsg::Shares(vec![ran]));
    assert_eq!(starts(&mut t), [], "a listed share is no start");
    let room = t.room(A);
    assert!(room.shares_known);
    assert_eq!(member(&room, two.id).sharing, Some(shown(ran)));

    let later = ShareInfo {
        id: ShareId(30),
        user: three.id,
        channel: SIDE,
        kind: ShareKind::Camera,
        started: 9_000,
        paused: false,
        full: false,
    };
    t.msg(A, link, ServerMsg::ShareStarted(later));
    assert_eq!(starts(&mut t), [], "in another channel");
    let room = t.room(A);
    assert_eq!(member(&room, three.id).sharing, Some(shown(later)));

    let here = ShareInfo {
        id: ShareId(40),
        started: 9_500,
        ..lobby_share(four.id)
    };
    t.msg(A, link, ServerMsg::ShareStarted(here));
    assert_eq!(starts(&mut t), [(four.id, here.id, 9_500, false)]);
    let (server, share) = (A, here.id);
    t.act(Action::ReadStart { server, share });
    assert_eq!(starts(&mut t), [(four.id, here.id, 9_500, true)]);
    t.msg(A, link, ServerMsg::ShareStarted(lobby_share(ME)));
    assert_eq!(starts(&mut t).len(), 1, "this user's own share is no news");
}

/// The client knows every share on the server: one in another channel
/// shows on its sharer, and this user's move there keeps it, so it may
/// be watched at once.
#[test]
fn a_share_in_another_channel_is_known_and_outlives_this_users_move() {
    let mut t = T::new();
    let other = user(2, 2);
    let link = t.online(A, vec![other.clone()]);
    let in_side = ShareInfo {
        channel: SIDE,
        ..lobby_share(other.id)
    };
    t.msg(A, link, ServerMsg::ShareStarted(in_side));
    let room = t.room(A);
    assert_eq!(member(&room, other.id).sharing, Some(shown(in_side)));
    let want = Action::Watch {
        server: A,
        share: Some(in_side.id),
    };
    assert_eq!(t.act(want.clone()), [], "not in this user's channel");

    t.act(Action::Join {
        server: A,
        channel: SIDE,
    });
    t.msg(A, link, moved_by(SIDE, None));
    let room = t.room(A);
    assert_eq!(member(&room, ME).channel, SIDE);
    assert_eq!(member(&room, other.id).sharing, Some(shown(in_side)));
    let target = share::Target {
        share: in_side.id,
        sharer: other.id,
    };
    let out = Out::Plane(
        A,
        share::ToPlane::Watch {
            watch: Some(target),
            request: 1,
        },
    );
    assert_eq!(t.act(want), [out]);
}

/// A watch names its share, not its sharer: when the sharer ends it and
/// starts another, the watch has ended, and a watch of the old share
/// does nothing.
#[test]
fn a_watch_ends_with_its_share_though_its_sharer_shares_again() {
    let mut t = T::new();
    let other = user(2, 1);
    let link = t.online(A, vec![other.clone()]);
    let first = lobby_share(other.id);
    t.msg(A, link, ServerMsg::ShareStarted(first));
    let watch_first = Action::Watch {
        server: A,
        share: Some(first.id),
    };
    assert_eq!(t.act(watch_first.clone()), [watch(Some(other.id), 1)]);

    let second = ShareInfo {
        id: ShareId(20),
        kind: ShareKind::Camera,
        ..first
    };
    let first_ended = ServerMsg::ShareEnded {
        id: first.id,
        end: ShareEnd::Stopped,
    };
    let mut out = t.msg(A, link, first_ended);
    out.extend(t.msg(A, link, ServerMsg::ShareStarted(second)));
    assert_eq!(out, [watch(None, 2)]);
    let room = t.room(A);
    assert_eq!(room.watch, None);
    let notice = room.notice.unwrap();
    assert_eq!(
        (notice.kind, notice.user),
        (NoticeKind::StoppedSharing, other.id)
    );
    assert_eq!(t.act(watch_first), [], "the old share is gone");
    assert_eq!(t.room(A).watch, None);
}

/// Whether the room says that a share this user watched stopped.
fn stopped_sharing(t: &mut T) -> bool {
    (t.room(A).notice).is_some_and(|n| n.kind == NoticeKind::StoppedSharing)
}

/// A sharer whose link drops leaves, and the server says their share is
/// lost with their link. Back, they share it again under its id: the watch waits for
/// it, and watches it again, with no notice that it stopped and no news
/// that it started.
#[test]
fn a_watch_outlives_its_sharers_dropped_link() {
    let mut t = T::new();
    let other = user(2, 1);
    let link = t.online(A, vec![other.clone()]);
    let share = lobby_share(other.id);
    t.msg(A, link, started(other.id));
    let watch_it = Action::Watch {
        server: A,
        share: Some(share.id),
    };
    assert_eq!(t.act(watch_it), [watch(Some(other.id), 1)]);

    let mut out = t.msg(A, link, ServerMsg::Left(other.id));
    out.extend(t.msg(A, link, lost(other.id)));
    assert!(out.contains(&watch(None, 2)), "the lane is gone: {out:?}");
    assert_eq!(t.room(A).watch.map(|w| w.share), Some(share.id));
    assert!(!stopped_sharing(&mut t));
    t.pass(Duration::from_secs(5));
    t.msg(A, link, ServerMsg::Joined(other.clone()));
    assert_eq!(t.room(A).watch.map(|w| w.share), Some(share.id));
    let out = t.msg(A, link, started(other.id));
    assert_eq!(out, [watch(Some(other.id), 3)], "watched again");
    assert!(!stopped_sharing(&mut t));
    assert_eq!(starts(&mut t).len(), 1, "the same share");
}

/// A share the login listed is no news when its sharer, back from a
/// drop, starts it again; a new share of theirs is.
#[test]
fn a_listed_share_started_again_is_no_news() {
    let mut t = T::new();
    let other = user(2, 1);
    t.act(Action::Connect(A));
    let link = t.link(A);
    t.event(A, link, welcome(vec!["Lobby".into()], vec![other.clone()]));
    t.msg(A, link, ServerMsg::Shares(vec![lobby_share(other.id)]));
    t.msg(A, link, ServerMsg::Left(other.id));
    t.msg(A, link, lost(other.id));
    t.msg(A, link, ServerMsg::Joined(other.clone()));
    t.msg(A, link, started(other.id));
    assert_eq!(starts(&mut t), [], "the same share");
    let new = ShareInfo {
        id: ShareId(77),
        ..lobby_share(other.id)
    };
    t.msg(A, link, ServerMsg::ShareStarted(new));
    assert_eq!(starts(&mut t), [(other.id, new.id, new.started, false)]);
}

/// A sharer who does not come back ends the watch once the wait is
/// over, and the room says whose share stopped.
#[test]
fn a_watch_ends_when_its_sharer_does_not_come_back() {
    let mut t = T::new();
    let other = user(2, 1);
    let link = t.online(A, vec![other.clone()]);
    t.msg(A, link, started(other.id));
    t.act(Action::Watch {
        server: A,
        share: Some(lobby_share(other.id).id),
    });
    t.msg(A, link, ServerMsg::Left(other.id));
    t.msg(A, link, lost(other.id));
    t.pass(Duration::from_secs(19));
    assert!(t.room(A).watch.is_some(), "still waits");
    assert_eq!(t.m.deadline(), Some(t.now + Duration::from_secs(1)));
    t.pass(Duration::from_secs(1));
    assert_eq!(t.room(A).watch, None);
    assert!(stopped_sharing(&mut t));
    t.msg(A, link, ServerMsg::Joined(other.clone()));
    assert_eq!(t.msg(A, link, started(other.id)), [], "too late");
    assert_eq!(t.room(A).watch, None);
}

/// A sharer who quits, disconnects, or is kicked, removed or banned is not
/// coming back: the watch ends at once.
#[test]
fn a_watch_ends_at_once_when_its_sharer_quits() {
    let mut t = T::new();
    let other = user(2, 1);
    let link = t.online(A, vec![other.clone()]);
    t.msg(A, link, started(other.id));
    t.act(Action::Watch {
        server: A,
        share: Some(lobby_share(other.id).id),
    });
    t.msg(A, link, ServerMsg::Left(other.id));
    t.msg(A, link, ended(other.id));
    assert_eq!(t.room(A).watch, None);
    assert!(stopped_sharing(&mut t));
}

/// After a server's restart, the list this user gets may come before the
/// sharer is back: the watch waits for the share as after the sharer's
/// own drop.
#[test]
fn after_a_restart_the_watch_waits_for_its_sharer() {
    let mut t = T::new();
    let other = user(2, 1);
    let link = t.online(A, vec![other.clone()]);
    t.msg(A, link, started(other.id));
    t.act(Action::Watch {
        server: A,
        share: Some(lobby_share(other.id).id),
    });
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let out = t.pass(Duration::from_secs(1));
    let link = T::dialed(&out, A);
    let channels = vec!["Lobby".into(), "Side".into()];
    t.event(A, link, welcome(channels, vec![]));
    assert_eq!(t.msg(A, link, ServerMsg::Shares(Vec::new())), []);
    assert!(t.room(A).watch.is_some());
    assert!(!stopped_sharing(&mut t));
    t.msg(A, link, ServerMsg::Joined(other.clone()));
    let out = t.msg(A, link, started(other.id));
    assert_eq!(out, [watch(Some(other.id), 1)]);
}

/// A new session knows no share until the server lists them, so the
/// watch waits with its kind; a list with another share of its sharer
/// ends it, and a list with it asks for it again.
#[test]
fn after_a_drop_the_watch_waits_for_the_servers_list_of_shares() {
    let mut t = T::new();
    let (other, third) = (user(2, 1), user(3, 2));
    let link = t.online(A, vec![other.clone(), third.clone()]);
    let camera = ShareInfo {
        kind: ShareKind::Camera,
        ..lobby_share(other.id)
    };
    t.msg(A, link, ServerMsg::ShareStarted(camera));
    t.act(Action::Watch {
        server: A,
        share: Some(camera.id),
    });
    let goal = Some(WatchGoal {
        share: camera.id,
        sharer: other.id,
        kind: ShareKind::Camera,
        name: other.name.clone(),
        suffix: None,
        size: None,
    });
    let drop_and_return = |t: &mut T, link| {
        t.event(A, link, LinkEvent::Lost(Failure::Dropped));
        let out = t.retry(A);
        let link = T::dialed(&out, A);
        let channels = vec!["Lobby".into(), "Side".into()];
        let out = t.event(
            A,
            link,
            welcome(channels, vec![other.clone(), third.clone()]),
        );
        assert!(
            !out.iter()
                .any(|o| matches!(o, Out::Plane(_, share::ToPlane::Watch { .. }))),
            "{out:?}"
        );
        link
    };

    let link = drop_and_return(&mut t, link);
    let room = t.room(A);
    assert!(!room.shares_known);
    assert_eq!(room.watch, goal, "the share may still run");
    // Another share that begins before the list says nothing of this one.
    let elsewhere = ShareInfo {
        channel: SIDE,
        ..lobby_share(third.id)
    };
    t.msg(A, link, ServerMsg::ShareStarted(elsewhere));
    assert_eq!(t.room(A).watch, goal);
    let listed = ServerMsg::Shares(vec![camera, elsewhere]);
    assert_eq!(t.msg(A, link, listed), [watch(Some(other.id), 1)]);
    assert_eq!(t.room(A).watch, goal);

    let link = drop_and_return(&mut t, link);
    let replaced = ShareInfo {
        id: ShareId(20),
        kind: ShareKind::Screen,
        ..camera
    };
    let listed = ServerMsg::Shares(vec![replaced]);
    assert_eq!(t.msg(A, link, listed), []);
    let room = t.room(A);
    assert_eq!(room.watch, None, "its share ended meanwhile");
    let notice = room.notice.unwrap();
    assert_eq!(
        (notice.kind, notice.user),
        (NoticeKind::StoppedSharing, other.id)
    );
}

/// A share goes only to the channel this user is in: a pick for another,
/// as one that comes after a move, shares nothing and leaves the share
/// that runs.
#[test]
fn a_share_for_a_channel_this_user_is_not_in_does_nothing() {
    let mut t = T::new();
    t.online(A, vec![]);
    let to = |channel, source| Action::Share {
        server: A,
        channel,
        source,
    };
    assert_eq!(t.act(to(SIDE, TEST)), []);
    assert_eq!(t.room(A).share, None);
    assert_eq!(t.act(to(LOBBY, TEST)), [share(Some(TEST), 1)]);
    let window = ShareSource::Window(5);
    assert_eq!(t.act(to(SIDE, window)), []);
    assert_eq!(t.room(A).share, Some(TEST));
}

/// A pick for the channel a move goes to, as a login goes back to its
/// channel, is kept and goes out once the server holds this user there;
/// one for the channel the move leaves shares nothing.
#[test]
fn a_share_for_the_channel_a_move_goes_to_waits_for_it() {
    let mut t = T::new();
    t.act(Action::Connect(A));
    let link = t.link(A);
    t.welcome(A, link, &["Lobby", "Side"]);
    t.act(Action::Join {
        server: A,
        channel: SIDE,
    });
    let to = |channel| Action::Share {
        server: A,
        channel,
        source: TEST,
    };
    assert_eq!(t.act(to(LOBBY)), [], "left");
    assert_eq!(t.room(A).share, None, "left");
    assert!(!shares(&t.act(to(SIDE))), "not there yet");
    assert_eq!(t.room(A).share, Some(TEST));
    let moved = ServerMsg::Moved {
        id: ME,
        channel: SIDE,
        by: None,
    };
    assert!(t.msg(A, link, moved).contains(&share(Some(TEST), 1)));
}

/// The room shows a lane to the sharer at once, as not ready, and ready
/// once a path carries it. The same lane keeps its sound track.
#[test]
fn a_watch_shows_ready_once_its_path_is_found_and_keeps_its_sound() {
    let mut t = T::new();
    let other = user(2, 1);
    let link = t.online(A, vec![other.clone()]);
    let feed = |ready| plane(PlaneEvent::Watching(Some((other.id, ready))));
    assert_eq!(t.event(A, link, feed(false)), []);
    let probing = Feed {
        sharer: other.id,
        ready: false,
    };
    assert_eq!(t.room(A).watching, Some(probing));
    let speaker = t.m.share_speaker(A, link);
    assert!(speaker.is_some());

    assert_eq!(t.event(A, link, feed(true)), [], "no new sound track");
    let ready = Feed {
        sharer: other.id,
        ready: true,
    };
    assert_eq!(t.room(A).watching, Some(ready));
    assert_eq!(t.m.share_speaker(A, link), speaker);
}

/// A share's member shows when its watchers fill it, and when it pauses.
#[test]
fn a_share_shows_full_and_paused_as_the_server_says() {
    let mut t = T::new();
    let other = user(2, 1);
    let link = t.online(A, vec![other.clone()]);
    let info = lobby_share(other.id);
    t.msg(A, link, ServerMsg::ShareStarted(info));
    let sharing = |t: &mut T| member(&t.room(A), other.id).sharing.unwrap();
    assert!(!sharing(&mut t).full);
    let changed = |paused, full| ServerMsg::ShareChanged {
        id: info.id,
        paused,
        full,
    };
    t.msg(A, link, changed(false, true));
    let full = sharing(&mut t);
    assert_eq!((full.full, full.paused), (true, false));
    t.msg(A, link, changed(true, false));
    let paused = sharing(&mut t);
    assert_eq!((paused.full, paused.paused), (false, true));
}

/// The server ends this user's share as an admin moves them, or deletes
/// their channel, and says so first: the share never goes out again in
/// the new channel.
#[test]
fn a_share_an_admins_move_ended_never_goes_out_in_the_new_channel() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let share_test = Action::Share {
        server: A,
        channel: LOBBY,
        source: TEST,
    };
    let out = t.act(share_test);
    assert_eq!(out, [share(Some(TEST), 1), viewers([2])]);
    t.msg(A, link, started(ME));
    let mut out = t.msg(A, link, ended(ME));
    out.extend(t.msg(A, link, moved_by(SIDE, Some(ADMIN))));
    assert_eq!(out, [share(None, 2)], "only the plane hears it end");
    assert_eq!(t.room(A).share, None);
}

/// The plane learns who may see pictures of the share: the people in its
/// channel, in its voice or not, as they come and go.
#[test]
fn a_sharers_plane_hears_who_is_in_the_channel() {
    let mut t = T::new();
    let bot = User {
        bot: true,
        ..user(4, 1)
    };
    let link = t.online(A, vec![user(3, 1), user(2, 1), user(5, 2), bot]);
    let share_test = Action::Share {
        server: A,
        channel: LOBBY,
        source: TEST,
    };
    let out = t.act(share_test.clone());
    assert_eq!(out, [share(Some(TEST), 1), viewers([2, 3])]);
    let left = ServerMsg::Left(UserId([3; 32]));
    assert!(t.msg(A, link, left).contains(&viewers([2])));
    let came = ServerMsg::Moved {
        id: UserId([5; 32]),
        channel: LOBBY,
        by: None,
    };
    assert_eq!(t.msg(A, link, came), [viewers([2, 5])]);

    // An older server takes no picture, so there is none to make.
    let mut t = T::new();
    t.online_at(A, vec![user(2, 1)], howl_proto::STILL_REV - 1);
    assert_eq!(t.act(share_test), [share(Some(TEST), 1)]);
}

/// A picture of the size `side` by 2 that a server passes on of `sharer`'s
/// share in Lobby.
fn still(sharer: UserId, side: u32) -> ServerMsg {
    let picture = crate::view::Still {
        width: side,
        height: 2,
        rgba: vec![255; side as usize * 8].into(),
    };
    ServerMsg::Still {
        share: lobby_share(sharer).id,
        jpeg: Some(crate::prepare::still(&picture).unwrap()),
    }
}

/// The newest picture of a share shows on its sharer while the share runs
/// and this user is in its channel.
#[test]
fn a_share_shows_its_newest_still_until_it_ends_or_this_user_leaves() {
    let other = UserId([2; 32]);
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let shown = |t: &mut T, id: UserId| {
        let room = t.room(A);
        let m = room.members.iter().find(|m| m.id == id).unwrap();
        m.still.as_ref().map(|s| s.width)
    };
    t.msg(A, link, still(other, 4));
    t.msg(A, link, started(other));
    assert_eq!(shown(&mut t, other), None, "none before the share");
    t.msg(A, link, still(other, 4));
    t.msg(A, link, still(other, 6));
    assert_eq!(shown(&mut t, other), Some(6), "the newest");
    let no_picture = ServerMsg::Still {
        share: lobby_share(other).id,
        jpeg: Some(vec![0xFF, 0xD8]),
    };
    t.msg(A, link, no_picture);
    assert_eq!(shown(&mut t, other), Some(6), "one that shows nothing");
    t.msg(A, link, changed_pause(other));
    assert_eq!(shown(&mut t, other), Some(6), "paused");
    t.msg(A, link, lost(other));
    t.msg(A, link, started(other));
    assert_eq!(shown(&mut t, other), None, "the server sends it again");
    t.msg(A, link, still(other, 4));
    let share = lobby_share(other).id;
    t.msg(A, link, ServerMsg::Still { share, jpeg: None });
    assert_eq!(shown(&mut t, other), None, "taken back");

    t.msg(A, link, still(other, 4));
    t.msg(A, link, moved_by(SIDE, None));
    assert_eq!(shown(&mut t, other), None, "elsewhere");
    t.msg(A, link, still(other, 4));
    assert_eq!(shown(&mut t, other), None, "not of another channel");
    t.msg(A, link, moved_by(LOBBY, None));
    assert_eq!(shown(&mut t, other), None);

    t.msg(A, link, started(ME));
    t.msg(A, link, still(ME, 4));
    assert_eq!(shown(&mut t, ME), None, "this user sees it already");

    t.msg(A, link, still(other, 4));
    assert_eq!(shown(&mut t, other), Some(4));
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    assert_eq!(shown(&mut t, other), None, "no one tells when it ends");
}

fn changed_pause(sharer: UserId) -> ServerMsg {
    ServerMsg::ShareChanged {
        id: lobby_share(sharer).id,
        paused: true,
        full: false,
    }
}
