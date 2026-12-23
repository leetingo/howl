//! The window's layout in a call: the rail marks the server shown and the
//! call's; the card holds the channel column, the stage with its people
//! and its call bar, and a chat that starts closed and keeps the user's
//! choice. The dock says who this user is and where the call is, and its
//! bell counts the notes not read. ⌃ opens the audio settings. Another
//! server in view only shows: the call stays until 加入.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::support::drive::{WAIT, named, nodes, place, pressed, start, until};
use crate::support::{Peer, named_server, server};
use howl_desktop::Invite;
use howl_ui::theme;
use nsh_core::prelude::*;
use nsh_core::{Checked, MountItem};
use nsh_testing::Headless;

fn shows(app: &Headless, selector: &str) -> bool {
    app.screen().layout(selector).unwrap().is_some()
}

pub(super) fn track_layout_motion(app: &mut Headless, selector: &str) -> Arc<AtomicBool> {
    let target = app.screen().id(selector).unwrap();
    let moved = Arc::new(AtomicBool::new(false));
    let seen = moved.clone();
    app.observe(move |_, batch| {
        // A batch can switch transitions before the target's frame.
        let mut animated = false;
        for item in &batch.items {
            match item {
                MountItem::LayoutAnimation(a) => {
                    animated = a.update.is_some_and(|t| t.run_ms() > 0.0);
                }
                MountItem::Frame { id, .. } if *id == target && animated => {
                    seen.store(true, Ordering::Relaxed);
                }
                _ => {}
            }
        }
    });
    moved
}

#[test]
fn window_resizing_follows_the_pointer_after_an_invitation_joins_an_existing_row() {
    use crate::support::video::{FakeVideo, config};
    use howl_client::ShareSource;
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let share = |name| {
        Peer::sharing(
            &dirs.path().join(name),
            addr,
            key,
            name,
            0,
            FakeVideo::default(),
            ShareSource::Window(7),
        )
    };
    let _first = share("Bob");
    let mut app = start(config(dirs.path(), addr, key, &FakeVideo::default()));
    app.wait_id("id:live-note");
    app.settle();
    let before = place(&app, "id:people-viewport");
    let _next = share("Amy");
    app.wait_id("id:live-note >> nth=1");
    app.settle();
    assert_eq!(place(&app, "id:people-viewport"), before);
    let card = "id:member-card >> nth=0";
    let moved = track_layout_motion(&mut app, card);
    let old = place(&app, card);
    app.set_viewport(size(px(1160.), px(740.))).unwrap();
    app.settle();
    assert_ne!(place(&app, card), old);
    assert!(!moved.load(Ordering::Relaxed));
}

#[test]
fn people_fill_the_available_stage_on_join_resize_and_leave() {
    use crate::support::drive::{Driver, engine, open_chat};
    use nsh_core::platform::Os;

    for (os, reduced) in [(Os::MacOs, false), (Os::Windows, false), (Os::MacOs, true)] {
        let (addr, key) = server();
        let dirs = tempfile::tempdir().unwrap();
        let mut window = engine(
            os,
            crate::support::config(
                dirs.path().join("me"),
                addr,
                key,
                Some(crate::support::invite(addr)),
            ),
        );
        window.environment.reduce_motion = reduced;
        let mut app = Driver::launch(window);
        let wait = |app: &mut Headless, count| {
            until(app, "expected number of people", |a| {
                a.screen().count("id:member-card").unwrap() == count
            });
            app.settle();
        };
        let first = "id:member-card >> nth=0";
        let second = "id:member-card >> nth=1";
        wait(&mut app, 1);
        let full = place(&app, "id:people-viewport");
        assert_eq!(place(&app, first), full, "{os:?} alone");
        assert!(full.1 + full.3 <= place(&app, "id:call").1);
        let solo = place(&app, "id:stage-avatar").2;
        let moved = track_layout_motion(&mut app, first);
        let check_motion = |step| {
            assert_eq!(
                moved.swap(false, Ordering::Relaxed),
                !reduced,
                "{os:?} {step}"
            );
        };
        let join = |name| Peer::join(&dirs.path().join(name), addr, key, name, 0, false);
        let bob = join("Bob");
        wait(&mut app, 2);
        check_motion("split");
        let (x, y, w, h) = full;
        let (left, top, a, height) = place(&app, first);
        let (right, _, b, _) = place(&app, second);
        assert_eq!((left, top, height), (x, y, h));
        assert_eq!(right + b, x + w);
        assert_eq!(right - left - a, theme::SPACE_4);
        assert!((a - b).abs() <= 1.);

        let target = "id:people >> role:button[Bob]";
        app.press_at(target, point(px(40.), px(56.))).unwrap();
        app.wait_id("id:popover");
        app.settle();
        // Wherever on the card the press was, its avatar has the popover.
        let (left, top, wide, high) = place(&app, &format!("{target} >> id:stage-avatar"));
        let (menu, below, width, height) = place(&app, "id:popover");
        assert!((menu..=menu + width).contains(&(left + wide / 2.)));
        assert!(
            (below - top - high).abs() < 1. || (below + height - top).abs() < 1.,
            "{os:?}: {below}, {height} high, at {top}, {high} high"
        );
        app.press_key("escape").unwrap();
        app.wait_for_gone("id:popover", WAIT).unwrap();

        let amy = join("Amy");
        wait(&mut app, 3);
        check_motion("second row");
        let last = place(&app, "id:member-card >> nth=2");
        assert_eq!((last.0, last.2), (x, w), "the last row spans both columns");
        assert_eq!(last.1 + last.3, y + h);
        assert!(place(&app, "id:stage-avatar >> nth=0").2 < solo);
        drop(amy);
        wait(&mut app, 2);
        check_motion("merge");
        open_chat(&mut app);
        app.settle();
        check_motion("open chat");
        app.set_viewport(size(px(980.), px(870.))).unwrap();
        app.settle();
        assert!(!moved.load(Ordering::Relaxed), "{os:?} follow resize");
        let (x, y, w, h) = place(&app, "id:people-viewport");
        let (left, top, width, a) = place(&app, first);
        let (_, lower, _, b) = place(&app, second);
        assert_eq!((left, top, width), (x, y, w));
        assert_eq!(lower + b, y + h);
        assert_eq!(lower - top - a, theme::SPACE_4);
        assert!((a - b).abs() <= 1.);
        drop(bob);
        wait(&mut app, 1);
        check_motion("fill again");
        assert_eq!(place(&app, first), (x, y, w, h));
    }
}

/// The people viewport's offset as the macOS and Windows hosts keep it:
/// moved by the core's scrolls, and pulled back only when the content
/// size changes, not when the frame does. The headless screen also pulls
/// back on a frame, which would hide a missing clamp.
#[derive(Default)]
struct DesktopOffset {
    y: f32,
    frame: f32,
    content: f32,
}

impl DesktopOffset {
    fn end(&self) -> f32 {
        (self.content - self.frame).max(0.)
    }

    fn apply(&mut self, id: u32, item: &MountItem) {
        match item {
            MountItem::Frame { id: at, frame } if *at == id => self.frame = frame.size.height.0,
            MountItem::ScrollContent { id: at, size } if *at == id => {
                self.content = size.height.0;
                self.y = self.y.min(self.end());
            }
            MountItem::ScrollBy { id: at, dy, .. } if *at == id => self.y += dy.0,
            MountItem::Command {
                id: at,
                command: nsh_core::Command::ScrollTo { y, .. },
            } if *at == id => self.y = y.0.clamp(0., self.end()),
            _ => {}
        }
    }
}

#[test]
fn a_taller_window_brings_the_scrolled_people_back_to_their_end() {
    use crate::support::video::{FakeVideo, config};
    use howl_client::ShareSource;
    use std::sync::Mutex;
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    // The live notes above the people leave them less than a min-size
    // window's height, so six people overflow.
    let mut peers: Vec<Peer> = ["Amy", "Bob", "Cid"]
        .iter()
        .map(|name| {
            let dir = dirs.path().join(name);
            let video = FakeVideo::default();
            Peer::sharing(&dir, addr, key, name, 0, video, ShareSource::Window(7))
        })
        .collect();
    for name in ["Dee", "Eve"] {
        peers.push(Peer::join(
            &dirs.path().join(name),
            addr,
            key,
            name,
            0,
            false,
        ));
    }
    let mut app = start(config(dirs.path(), addr, key, &FakeVideo::default()));
    until(&mut app, "everyone", |a| {
        a.screen().count("id:member-card").unwrap() == 6
    });
    crate::support::drive::open_chat(&mut app);
    let wide = theme::SIDEBAR_WIDTH + theme::STAGE_MIN + theme::CHAT_WIDTH + theme::CARD_INSET;
    let short = theme::WINDOW_MIN_HEIGHT;
    app.set_viewport(size(px(wide), px(short))).unwrap();
    app.settle();
    let (_, _, width, room) = place(&app, "id:people-viewport");
    let grid = place(&app, "id:people").3;
    let overflow = grid - room;
    assert!(overflow > 2., "the people overflow: {grid} in {room}");
    app.scroll("id:people-viewport", px(grid)).unwrap();
    app.settle();
    let id = app.screen().id("id:people-viewport").unwrap();
    let host = Arc::new(Mutex::new(DesktopOffset {
        y: overflow,
        frame: room,
        content: grid,
    }));
    let seen = host.clone();
    app.observe(move |_, batch| {
        let mut host = seen.lock().unwrap();
        for item in &batch.items {
            host.apply(id, item);
        }
    });
    let growth = (overflow / 2.).floor();
    app.set_viewport(size(px(wide), px(short + growth)))
        .unwrap();
    app.settle();
    let (_, top, w, taller) = place(&app, "id:people-viewport");
    assert_eq!((w, taller), (width, room + growth), "only the height grows");
    assert_eq!(
        place(&app, "id:people").3,
        grid,
        "the grid keeps its height"
    );
    let host = host.lock().unwrap();
    assert_eq!(host.y, host.end(), "the offset at the new end");
    let (_, last, _, h) = place(&app, "id:member-card >> nth=5");
    assert_eq!(last + h, top + taller, "no space under the last row");
}

#[test]
fn the_card_the_dock_and_the_audio_settings_in_a_call() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let peer = Peer::join(&dirs.path().join("peer"), addr, key, "阿岚", 0, false);
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(crate::support::invite(addr)),
    ));
    until(&mut app, "the room", |a| {
        named(a, "离开语音").is_some() && named(a, "阿岚").is_some()
    });

    // The rail: 杭州 shown, with the call's badge.
    let tile = (nodes(&app).into_iter())
        .find(|n| n.role == Some(AccessibilityRole::Button) && n.name == "杭州")
        .expect("杭州's tile");
    assert!(tile.selected, "杭州 shown");
    assert!(shows(&app, "id:in-call"), "the call's badge");

    // The chat starts closed; its toggle says so.
    assert!(!shows(&app, "id:chat-panel"));
    assert_eq!(pressed(&app, "显示聊天"), Some(Checked::False));

    // The stage: the channel's name, a card for each person in the
    // channel tree's order, and the call bar's keys.
    assert!(shows(&app, "id:stage >> role:header[大厅]"));
    let (_, first_y, _, _) = place(&app, "id:people >> text:林舟");
    let (_, other_y, _, _) = place(&app, "id:people >> text:阿岚");
    assert_eq!(first_y, other_y, "one row");
    assert!(
        place(&app, "id:people >> text:阿岚").0 < place(&app, "id:people >> text:林舟").0,
        "阿岚 before 林舟, as the tree lists them"
    );
    for key in ["闭麦", "关闭声音", "离开语音", "音频设置"] {
        let at = format!("id:call >> role:button[{key}]");
        assert!(shows(&app, &at), "{key} on the bar");
    }

    // The dock: the name, and where the call is in the accent.
    assert!(shows(&app, "id:own >> text:林舟"));
    assert!(named(&app, "已连接，大厅 / 杭州").is_some());
    assert!(shows(&app, "id:voice-line >> text:大厅 · 杭州"));

    // With no note, the notes offer no 全部已读.
    app.press("id:bell").unwrap();
    app.wait_id("id:inbox");
    assert!(!shows(&app, "id:read-all"));
    app.press_key("escape").unwrap();
    app.wait_for_gone("id:inbox", WAIT).unwrap();

    // A mention lands on the bell's count; the bell opens the notes, and
    // 全部已读 clears the count.
    assert!(!shows(&app, "id:bell-count"));
    peer.say_to("林舟", "@林舟 早");
    until(&mut app, "the bell's count", |a| {
        shows(a, "id:bell-count >> text:1")
    });
    app.press("id:bell").unwrap();
    app.wait_id("id:inbox");
    assert_eq!(app.screen().count("id:inbox >> id:note-row").unwrap(), 1);
    app.press("id:read-all").unwrap();
    until(&mut app, "no count", |a| !shows(a, "id:bell-count"));
    app.press_key("escape").unwrap();
    app.wait_for_gone("id:inbox", WAIT).unwrap();

    // ⌃: 降噪 and 回声消除, then 语音设置…, which opens the 语音 page.
    app.press("id:audio").unwrap();
    app.wait_id("id:audio-settings");
    assert_eq!(
        named(&app, "降噪").and_then(|n| n.checked),
        Some(Checked::True)
    );
    app.press("role:switch[降噪]").unwrap();
    until(&mut app, "降噪 off", |a| {
        named(a, "降噪").and_then(|n| n.checked) == Some(Checked::False)
    });
    assert_eq!(
        named(&app, "回声消除").and_then(|n| n.checked),
        Some(Checked::True)
    );
    app.press("id:echo >> role:switch[回声消除]").unwrap();
    until(&mut app, "回声消除 off", |a| {
        named(a, "回声消除").and_then(|n| n.checked) == Some(Checked::False)
    });
    app.press("id:voice-settings").unwrap();
    app.wait_id("role:tab[语音]");
    assert!(!shows(&app, "id:audio-settings"));
    app.press_window_close("settings").unwrap();
}

/// A press on another server on the rail only shows it: the call stays,
/// the stage previews this user's channel there with 加入, and the dock's
/// voice line still says where the call is. ⇧⌘M mutes the call from any
/// server in view. A press on the voice line goes back to the call; 加入
/// brings the call to the server in view, and so does opening a channel.
#[test]
fn the_rail_only_shows_a_server_and_the_call_moves_with_a_join() {
    let (hz, hz_key) = server();
    let (sh, sh_key) = named_server("上海");
    let dirs = tempfile::tempdir().unwrap();
    let in_hz = Peer::join(&dirs.path().join("hz"), hz, hz_key, "阿岚", 0, false);
    let in_sh = Peer::join(&dirs.path().join("sh"), sh, sh_key, "Bob", 0, false);
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        hz,
        hz_key,
        Some(crate::support::invite(hz)),
    ));
    until(&mut app, "the call in 杭州", |a| {
        named(a, "已连接，大厅 / 杭州").is_some()
    });
    // 上海, added, takes the call: joining a server is 加入.
    app.press("id:add").unwrap();
    app.wait_id("id:address");
    let invite = Invite {
        addr: sh.to_string(),
        key: sh_key,
        token: Some(crate::support::invite(sh)),
        channel: None,
    };
    app.type_text("id:address", &invite.link()).unwrap();
    app.press("role:button[加入]").unwrap();
    let call_in =
        |place: &'static str| move |a: &Headless| named(a, &format!("已连接，{place}")).is_some();
    until(&mut app, "the call in 上海", call_in("大厅 / 上海"));
    let (hz_peer, sh_peer) = (&in_hz, &in_sh);
    let hears = |peer: &'static str, want: bool| {
        let p = if peer == "杭州" { hz_peer } else { sh_peer };
        move |_: &Headless| p.sees_muted("林舟") == Some(!want)
    };
    until(&mut app, "上海 hears this user", hears("上海", true));
    until(&mut app, "杭州 does not", hears("杭州", false));

    // 杭州 on the rail: its room, with 加入 and no call bar; the call and
    // the voice line stay 上海's.
    let marker = track_layout_motion(&mut app, "id:marker");
    app.press("role:button[杭州]").unwrap();
    until(&mut app, "杭州's room in view", |a| {
        shows(a, "id:people >> text:阿岚") && shows(a, "id:join")
    });
    assert!(marker.swap(false, Ordering::Relaxed), "上海 to 杭州");
    assert!(!shows(&app, "id:call"), "no call bar here");
    assert!(shows(&app, "id:voice-line >> text:大厅 · 上海"));
    app.wait(Duration::from_millis(300)).unwrap();
    assert_eq!(in_sh.sees_muted("林舟"), Some(false), "the call stays");
    assert_eq!(in_hz.sees_muted("林舟"), Some(true));

    // ⇧⌘M mutes the call, with no call bar in view, and unmutes it.
    app.press_key("mod+shift+m").unwrap();
    until(&mut app, "muted in 上海", hears("上海", false));
    app.press_key("mod+shift+m").unwrap();
    until(&mut app, "unmuted in 上海", hears("上海", true));

    // The voice line goes back to the call.
    app.press("id:voice-line").unwrap();
    until(&mut app, "上海 in view with its call bar", |a| {
        shows(a, "id:call") && shows(a, "id:people >> text:Bob")
    });

    assert!(marker.load(Ordering::Relaxed), "杭州 to 上海");

    // 加入 on 杭州's preview brings the call there.
    app.press("role:button[杭州]").unwrap();
    app.wait_id("id:join");
    app.press("id:join").unwrap();
    until(&mut app, "the call in 杭州", call_in("大厅 / 杭州"));
    until(&mut app, "杭州 hears this user", hears("杭州", true));
    until(&mut app, "上海 does not", hears("上海", false));
    app.wait_id("id:call");
    assert!(!shows(&app, "id:join"));

    // Opening a channel of 上海, in view, joins it: the call comes along.
    app.press("role:button[上海]").unwrap();
    app.wait_id("id:join");
    app.press("role:button[游戏开黑]").unwrap();
    until(
        &mut app,
        "the call in 上海's 游戏开黑",
        call_in("游戏开黑 / 上海"),
    );
    until(&mut app, "上海 hears this user again", hears("上海", true));
    app.wait_id("id:call");
}

/// The chat panel opens and closes as the user last left it, across
/// launches; with no room yet, it neither shows nor offers its toggle.
#[test]
fn the_chat_panel_keeps_its_choice_and_shows_only_over_a_room() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let me = dirs.path().join("me");
    let mut app = start(crate::support::config(
        me.clone(),
        addr,
        key,
        Some(crate::support::invite(addr)),
    ));
    app.wait_id("id:chat-toggle");
    assert!(!shows(&app, "id:chat-panel"), "closed at first");
    app.press("id:chat-toggle").unwrap();
    app.wait_id("id:chat-panel");
    drop(app);

    // Open again at the next launch; before the room, no panel.
    let (gone, gone_key, stop) = crate::support::stoppable_server();
    drop(stop);
    let again = Some(crate::support::invite(addr));
    let mut app = start(crate::support::config(me.clone(), addr, key, again));
    until(&mut app, "the room again", |a| {
        named(a, "离开语音").is_some()
    });
    app.wait_id("id:chat-panel");
    app.press("id:add").unwrap();
    app.wait_id("id:address");
    let unreachable = Invite {
        addr: gone.to_string(),
        key: gone_key,
        token: None,
        channel: None,
    };
    app.type_text("id:address", &unreachable.link()).unwrap();
    app.press("role:button[加入]").unwrap();
    until(&mut app, "the server that never answers", |a| {
        named(a, "立即重试").is_some()
    });
    assert!(!shows(&app, "id:chat-panel"), "no room, no chat");
    assert!(!shows(&app, "id:chat-toggle"));

    // Closed, it stays closed.
    app.press("role:button[杭州]").unwrap();
    app.wait_id("id:chat-panel");
    app.press("id:chat-toggle").unwrap();
    app.wait_for_gone("id:chat-panel", WAIT).unwrap();
    drop(app);
    let again = Some(crate::support::invite(addr));
    let mut app = start(crate::support::config(me, addr, key, again));
    until(&mut app, "the room once more", |a| {
        named(a, "离开语音").is_some()
    });
    app.wait(Duration::from_millis(300)).unwrap();
    assert!(!shows(&app, "id:chat-panel"));
}

/// The card sits inset and rounded on macOS's base, and flush with the
/// window's right and bottom on Windows; the call bar's keys follow each
/// platform's size.
#[test]
fn the_card_and_the_keys_follow_the_platform() {
    use crate::support::drive::{HEIGHT, WIDTH, start_on};
    use nsh_core::platform::Os;
    let (addr, key) = server();
    for (os, inset, call_key) in [
        (Os::MacOs, theme::CARD_INSET, theme::CALL_KEY),
        (Os::Windows, 0.0, theme::CALL_KEY_FLUENT),
    ] {
        let dirs = tempfile::tempdir().unwrap();
        let config = crate::support::config(
            dirs.path().join("me"),
            addr,
            key,
            Some(crate::support::invite(addr)),
        );
        let mut app = start_on(os, config);
        until(&mut app, "the room", |a| named(a, "离开语音").is_some());
        let (x, y, w, h) = place(&app, "id:card");
        assert_eq!(x, theme::RAIL_WIDTH, "{os:?}: the card by the rail");
        assert_eq!(x + w, WIDTH - inset, "{os:?}: the card's right");
        assert_eq!(y + h, HEIGHT - inset, "{os:?}: the card's bottom");
        let (_, _, kw, kh) = place(&app, "id:mic");
        assert_eq!((kw, kh), (call_key, call_key), "{os:?}: the keys");
    }
}
