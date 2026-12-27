//! Stickers in the chat: the picker its key in the field opens, one sent,
//! one of another's kept, and one taken out of 我的表情.

use howl_client::harness::moving_face;
use howl_client::{Action, AdminChange};
use howl_ui::flows;
use nsh_core::prelude::{Point, px, size};
use nsh_core::{EventKind, EventPayload};
use nsh_testing::{Headless, TouchAction, TouchPointer};

use crate::support::drive::{Driver, named, nodes, open_chat, place, start, until};
use crate::support::pictures::{chooses, open_dialogs, picked, png, sources};
use crate::support::{Peer, Pipe, config, drives, id_of, members_only_server_with};

fn count(app: &Headless, id: &str) -> usize {
    app.screen().count(&format!("id:{id}")).unwrap()
}

/// 阿岚, an admin whose server has two stickers, and this user online there
/// with the chat open.
fn joined(dir: &std::path::Path) -> (Peer, Driver) {
    let (peer, app, _) = joined_with(dir, &[png(300, 200), png(40, 30)]);
    (peer, app)
}

/// As `joined`, with `stickers` in the server's set, and the pipe this user's
/// links go through.
fn joined_with(dir: &std::path::Path, stickers: &[Vec<u8>]) -> (Peer, Driver, Pipe) {
    let (addr, key, admin, mut invites) = members_only_server_with(1);
    let peer = Peer::join_with_invite(&dir.join("peer"), addr, key, "阿岚", 0, false, Some(admin));
    for sticker in stickers {
        peer.add_sticker(sticker.clone());
    }
    let pipe = Pipe::to(addr);
    let mut app = start(config(dir.join("me"), pipe.addr, key, invites.pop()));
    app.answer_picks_myself();
    open_chat(&mut app);
    app.wait_id("id:stickers");
    (peer, app, pipe)
}

/// How many of the images shown are a sticker's file, which plays if it
/// moves, and not its first picture alone.
fn files_shown(app: &Headless) -> usize {
    let still = |s: &String| s.starts_with("data:");
    sources(app).iter().filter(|s| !still(s)).count()
}

fn open_picker(app: &mut Driver, tab: &str) {
    app.press("id:stickers").unwrap();
    app.wait_id("id:sticker-picker");
    app.press(&format!("id:sticker-picker >> role:radio[{tab}]"))
        .unwrap();
}

/// Drives `flows::STICKER_SEND`.
#[test]
fn a_press_on_a_sticker_sends_it_and_keeps_the_text() {
    drives(&[flows::STICKER_SEND]);
    let dirs = tempfile::tempdir().unwrap();
    let (peer, mut app) = joined(dirs.path());
    peer.say("人齐了吗？");
    until(&mut app, "the message", |a| {
        a.screen().texts().contains(&"人齐了吗？")
    });
    app.right_click("text:人齐了吗？").unwrap();
    app.choose_menu_item("回复").unwrap();
    app.wait_id("id:reply-bar");
    app.type_text("id:message", "先说一句").unwrap();

    let key = place(&app, "id:stickers");
    open_picker(&mut app, "服务器");
    until(&mut app, "the server's stickers", |a| {
        count(a, "sticker-cell") == 2 && files_shown(a) == 2
    });
    for name in ["表情 1", "表情 2"] {
        assert!(named(&app, name).is_some(), "a screen reader tells {name}");
    }
    let over = place(&app, "id:sticker-picker");
    assert!(over.1 + over.3 <= key.1, "over its key");
    for tab in ["我的", "服务器"] {
        app.press(&format!("id:sticker-picker >> role:radio[{tab}]"))
            .unwrap();
        let same = place(&app, "id:sticker-picker");
        assert_eq!(same, over, "one place and size for both sets");
    }
    assert_eq!(count(&app, "add-stickers"), 0, "admins fill it elsewhere");

    // The server's set shows in the order added: the small one is second.
    app.press("id:sticker-cell >> nth=1").unwrap();
    until(&mut app, "the sticker sent and the picker closed", |a| {
        count(a, "sticker") == 1 && count(a, "sticker-picker") == 0
    });
    let (_, _, w, h) = place(&app, "id:sticker");
    assert_eq!((w, h), (40.0, 30.0), "a small one keeps its size");
    until(&mut app, "the reply gone with it", |a| {
        count(a, "quote") == 1 && count(a, "reply-bar") == 0
    });
    let text = app.screen().input_text("id:message").unwrap();
    assert_eq!(text, Some("先说一句"), "the text stays");
}

/// Drives `flows::STICKER_KEEP`.
#[test]
fn another_s_sticker_joins_mine_and_goes_by_its_menu() {
    drives(&[flows::STICKER_KEEP]);
    let dirs = tempfile::tempdir().unwrap();
    let (peer, mut app) = joined(dirs.path());
    open_picker(&mut app, "我的");
    until(&mut app, "no sticker of mine", |a| {
        count(a, "sticker-cell") == 0 && a.screen().texts().contains(&"没有表情")
    });
    // A file that is no image says so and joins nothing.
    chooses(&mut app, dirs.path(), &[b"no image".to_vec()]);
    app.press("id:add-stickers").unwrap();
    until(&mut app, "why it did not join", |a| {
        a.screen().texts().contains(&"无法读取这张图片")
    });
    app.press_key("escape").unwrap();
    until(&mut app, "the picker closed", |a| {
        count(a, "sticker-picker") == 0
    });

    peer.say_sticker(peer.add_sticker(png(500, 500)));
    until(&mut app, "her sticker", |a| count(a, "sticker") == 1);
    let (_, _, w, h) = place(&app, "id:sticker");
    assert_eq!((w, h), (120.0, 120.0));
    let menu = |app: &mut Headless| {
        app.right_click("id:sticker").unwrap();
        let items = app.menu().expect("the message's menu");
        (items.into_iter().map(|e| (e.label, e.disabled))).collect::<Vec<_>>()
    };
    let keep = ("添加到我的表情".to_owned(), false);
    crate::support::drive::until_step(&mut app, "its file here", |a| menu(a).contains(&keep));
    app.choose_menu_item("添加到我的表情").unwrap();
    crate::support::drive::until_step(&mut app, "it is kept", |a| {
        menu(a).iter().all(|(label, _)| *label != keep.0)
    });

    open_picker(&mut app, "我的");
    until(&mut app, "it under 我的", |a| {
        count(a, "sticker-cell") == 1
    });
    app.right_click("id:sticker-cell").unwrap();
    app.choose_menu_item("删除表情").unwrap();
    until(&mut app, "it gone", |a| count(a, "sticker-cell") == 0);
    let hers = |a: &Headless| nodes(a).iter().any(|n| n.name.ends_with("：表情"));
    assert!(hers(&app), "her message says it");
}

fn press_outside(app: &mut Driver) {
    let down = TouchAction::Down {
        target: "id:message".into(),
        position: None,
    };
    app.touch(&[TouchPointer::new(1, vec![down, TouchAction::Up])])
        .unwrap();
}

/// Presses the key `id`. The app hears what a test sends next before the
/// answer to a dialog this opens, which comes as the test waits.
fn press_now(app: &Driver, id: &str) {
    let key = app.screen().id(&format!("id:{id}")).unwrap();
    let control = app.engine().control();
    control.dispatch_event(key, EventKind::Press, EventPayload::None);
}

/// What a system tells the window as a dialog opens over it, or at a press in
/// another app.
fn press_beyond(app: &Driver) {
    let far = Point::new(px(-1.0), px(-1.0));
    app.engine().control().press_beyond_root(far);
}

/// The system's dialog takes the window's focus and the presses, which count
/// as presses outside the stickers: they stay, and show what joined. One
/// dialog shows at a time, however often its key is pressed.
#[test]
fn the_picker_stays_while_files_are_chosen() {
    let dirs = tempfile::tempdir().unwrap();
    let (_peer, mut app) = joined(dirs.path());
    open_picker(&mut app, "我的");
    until(&mut app, "no sticker of mine", |a| {
        a.screen().texts().contains(&"没有表情")
    });
    chooses(&mut app, dirs.path(), &[png(80, 80)]);
    press_now(&app, "add-stickers");
    press_beyond(&app);
    press_now(&app, "add-stickers");
    until(&mut app, "the new sticker under 我的", |a| {
        count(a, "sticker-cell") == 1
    });
    assert_eq!(open_dialogs(&app).len(), 1, "one dialog at a time");
    // One on its way out still shows its stickers.
    app.settle();
    assert_eq!(count(&app, "sticker-picker"), 1, "it stays");
    app.press("id:add-stickers").unwrap();
    assert_eq!(open_dialogs(&app).len(), 2, "the key acts again");

    press_beyond(&app);
    until(&mut app, "the picker closed by a press outside", |a| {
        count(a, "sticker-picker") == 0
    });
}

/// Escape closes the picker at any time, also while no answer to the dialog
/// came, and a press outside once the dialog closed, however long the files
/// take. What the user chose joins all the same, and the key acts again.
#[test]
fn the_picker_closes_before_the_chosen_files_joined() {
    let dirs = tempfile::tempdir().unwrap();
    let (_peer, mut app) = joined(dirs.path());
    // Enough to be on their way until the picker closed.
    let large = |sizes: std::ops::Range<u32>| -> Vec<_> { sizes.map(|w| png(w, 1500)).collect() };
    let [first, second] = ["first", "second"].map(|name| {
        let dir = dirs.path().join(name);
        std::fs::create_dir(&dir).unwrap();
        dir
    });
    chooses(&mut app, &first, &large(1500..1506));
    open_picker(&mut app, "我的");
    app.wait_id("id:add-stickers");
    press_now(&app, "add-stickers");
    app.press_key("escape").unwrap();
    assert_eq!(open_dialogs(&app).len(), 1);
    until(&mut app, "the picker closed by Escape", |a| {
        count(a, "sticker-picker") == 0
    });

    chooses(&mut app, &second, &large(1506..1518));
    open_picker(&mut app, "我的");
    app.press("id:add-stickers").unwrap();
    assert_eq!(open_dialogs(&app).len(), 2, "the key acts again");
    assert_eq!(count(&app, "stickers-left"), 1, "they did not join yet");
    press_outside(&mut app);
    until(&mut app, "the picker closed by a press outside", |a| {
        count(a, "sticker-picker") == 0
    });
    open_picker(&mut app, "我的");
    assert_eq!(count(&app, "stickers-left"), 1, "nor when it closed");
    until(&mut app, "those of both dialogs", |a| {
        count(a, "sticker-cell") == 18 && count(a, "stickers-left") == 0
    });
}

/// Where the system cannot start its dialog, no answer comes. The key that adds
/// acts again once the picker closed and opened.
#[test]
fn a_dialog_without_an_answer_blocks_no_other() {
    let dirs = tempfile::tempdir().unwrap();
    let (_peer, mut app) = joined(dirs.path());
    chooses(&mut app, dirs.path(), &[]);
    open_picker(&mut app, "我的");
    app.wait_id("id:add-stickers");
    for key in ["add-stickers", "stickers", "stickers", "add-stickers"] {
        press_now(&app, key);
    }
    until(&mut app, "the second dialog", |a| {
        open_dialogs(a).len() == 2
    });
}

/// An admin moves this user while the picker is open: it closes, as it
/// offered the stickers to the chat before.
#[test]
fn the_picker_closes_with_its_conversation() {
    let dirs = tempfile::tempdir().unwrap();
    let (peer, mut app) = joined(dirs.path());
    open_picker(&mut app, "服务器");
    until(&mut app, "the stickers", |a| count(a, "sticker-cell") == 2);
    peer.client.act(Action::Admin {
        server: peer.server,
        change: AdminChange::MoveUser {
            user: peer.user("林舟").unwrap(),
            channel: id_of(1),
        },
    });
    until(&mut app, "the picker closed", |a| {
        count(a, "sticker-picker") == 0
    });
    app.wait_id("id:stickers");
}

/// A sticker whose picture did not come yet is not sent: the user did not
/// see it. The picker stays, and once the picture is here a press sends it.
#[test]
fn a_sticker_goes_only_once_its_picture_shows() {
    let dirs = tempfile::tempdir().unwrap();
    let (_peer, mut app, pipe) = joined_with(dirs.path(), &[png(300, 200)]);
    pipe.hold();
    open_picker(&mut app, "服务器");
    until(&mut app, "its place", |a| count(a, "sticker-cell") == 1);
    app.press("id:sticker-cell").unwrap();
    assert_eq!(files_shown(&app), 0, "no picture yet");
    let shown = |a: &Headless| (count(a, "sticker-picker"), count(a, "sticker"));
    assert_eq!(shown(&app), (1, 0), "nothing sent");

    // The next link hangs past the grace, so the drop shows.
    pipe.cut(false);
    pipe.hold();
    until(&mut app, "the picker closed with the link", |a| {
        count(a, "sticker-picker") == 0
    });
    pipe.cut(false);
    until(&mut app, "the link back", |a| {
        a.screen().enabled("id:stickers").unwrap_or(false)
    });
    open_picker(&mut app, "服务器");
    until(&mut app, "its picture", |a| files_shown(a) == 1);
    app.press("id:sticker-cell").unwrap();
    until(&mut app, "it sent", |a| shown(a) == (0, 1));
}

/// Only the sticker under the pointer plays: not once the grid scrolled, and
/// not another that takes its place.
#[test]
fn a_sticker_plays_only_under_the_pointer() {
    let dirs = tempfile::tempdir().unwrap();
    let set: Vec<_> = (0..24).map(|n| moving_face(n, 40, 3)).collect();
    let (peer, mut app, _pipe) = joined_with(dirs.path(), &set);
    open_picker(&mut app, "服务器");
    until(&mut app, "the first rows", |a| sources(a).len() >= 12);
    let playing = |app: &mut Driver, n: usize, what: &str| {
        until(app, what, |a| files_shown(a) == n);
    };
    playing(&mut app, 0, "none plays by itself");
    app.hover("id:sticker-cell >> nth=1").unwrap();
    playing(&mut app, 1, "the one under the pointer");
    let down = Point::new(px(0.0), px(40.0));
    app.wheel("id:sticker-grid", down).unwrap();
    playing(&mut app, 0, "none after a scroll");
    app.wheel("id:sticker-grid", -down).unwrap();

    app.hover("id:sticker-cell >> nth=0").unwrap();
    playing(&mut app, 1, "the first");
    peer.client.act(Action::Admin {
        server: peer.server,
        change: AdminChange::RemoveSticker(peer.stickers()[0].hash),
    });
    playing(&mut app, 0, "not the one in its place");
}

/// A picture takes the draft's reply as it goes, so the text sent right after
/// answers nothing.
#[test]
fn a_reply_goes_with_one_message_only() {
    let dirs = tempfile::tempdir().unwrap();
    let (peer, mut app) = joined(dirs.path());
    peer.say("人齐了吗？");
    until(&mut app, "the message", |a| {
        a.screen().texts().contains(&"人齐了吗？")
    });
    app.right_click("text:人齐了吗？").unwrap();
    app.choose_menu_item("回复").unwrap();
    app.wait_id("id:reply-bar");
    app.type_text("id:message", "跟一句").unwrap();
    app.press("label:发送图片").unwrap();
    until(&mut app, "the picker of photos", |a| {
        a.pending_pick().is_some()
    });
    app.answer_pick(vec![picked(png(1600, 1200))]).unwrap();
    app.submit("id:message").unwrap();
    until(&mut app, "both", |a| {
        count(a, "thumbnail") == 1 && a.screen().texts().contains(&"跟一句")
    });
    assert_eq!(count(&app, "quote"), 1);
}

#[path = "../../../../tests/moving_stickers.rs"]
mod moving_stickers;

#[test]
fn a_chat_s_sticker_plays_only_in_view() {
    let dirs = tempfile::tempdir().unwrap();
    let dir = dirs.path();
    let (addr, key, admin, mut invites) = members_only_server_with(1);
    let peer = Peer::join_with_invite(&dir.join("peer"), addr, key, "阿岚", 0, false, Some(admin));
    moving_stickers::fill(&peer);
    let mut app = start(config(dir.join("me"), addr, key, invites.pop()));
    open_chat(&mut app);
    let high =
        |high: f32| move |app: &mut Headless| app.set_viewport(size(px(1180.0), px(high))).unwrap();
    high(760.0)(&mut app);
    moving_stickers::check(&mut app, &peer, "label:消息", high(560.0), high(760.0));
}
