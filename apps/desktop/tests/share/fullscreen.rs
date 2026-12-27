//! 全屏 of a watched share: the picture covers the window that holds it,
//! which enters the system's full screen and goes back to the mode it had.

use crate::support::drive::{
    Driver, Silent, named, open_chat, place, point_at_picture, pressed, start_with, until,
};
use crate::support::keys::{Fake, open_voice_settings};
use crate::support::video::{FakeVideo, config};
use crate::support::{Peer, named_server, server};
use howl_client::{Action, ServerKey, ShareSource};
use howl_desktop::Invite;
use howl_ui::core::Media;
use nsh_core::desktop::{DesktopCommand, WindowEvent, WindowMode, WindowRequest, WindowState};
use nsh_core::prelude::{point, px};
use nsh_core::{Checked, Command, EventKind, EventPayload, NodeId};
use nsh_testing::{DragOptions, Headless};

fn count(app: &Headless, id: &str) -> usize {
    app.screen().count(&format!("id:{id}")).unwrap()
}

fn window(app: &mut Headless, id: &str) -> WindowState {
    app.window_state(id).unwrap().expect(id)
}

fn mode(app: &mut Headless, id: &str) -> WindowMode {
    window(app, id).mode
}

/// The app watching 老许's window on the stage.
fn watching(dir: &std::path::Path) -> (Driver, Peer, ServerKey) {
    watching_with(dir, Silent::default())
}

fn watching_with(dir: &std::path::Path, media: impl Media) -> (Driver, Peer, ServerKey) {
    let (addr, key) = server();
    let xu = Peer::sharing(
        &dir.join("xu"),
        addr,
        key,
        "老许",
        0,
        FakeVideo::default(),
        ShareSource::Window(7),
    );
    let mut app = start_with(config(dir, addr, key, &FakeVideo::default()), media);
    until(&mut app, "老许's badge", |a| {
        named(a, "观看老许的窗口").is_some()
    });
    app.press("id:tree >> role:button[观看老许的窗口]").unwrap();
    until(&mut app, "the picture", |a| count(a, "share-view") == 1);
    (app, xu, key)
}

/// The picture covers the window named `id`, which is in full screen.
fn covers(app: &mut Headless, id: &str) {
    app.settle();
    let state = window(app, id);
    assert_eq!(state.mode, WindowMode::FullScreen);
    let (x, y, w, h) = place(app, "id:share-view");
    let size = state.content_bounds.size;
    assert_eq!((x, y, w, h), (0.0, 0.0, size.width.0, size.height.0));
    assert!(named(app, "退出全屏").is_some());
}

/// The picture is back on the stage of a window in `before`.
fn back(app: &mut Headless, before: WindowMode) {
    app.settle();
    assert_eq!(mode(app, "main"), before);
    assert_eq!(count(app, "fullscreen"), 0);
    assert_eq!(count(app, "share-view"), 1);
    assert!(named(app, "全屏").is_some());
}

fn double_click(app: &mut Headless) {
    app.press("id:share-view").unwrap();
    app.press("id:share-view").unwrap();
}

/// The platform's part of a window's change the app did not ask for: the
/// window the app last put in a mode is in `mode` now.
fn system_puts(app: &mut Headless, id: &str, mode: WindowMode) {
    let mut state = window(app, id);
    state.mode = mode;
    let root: NodeId = app
        .screen()
        .commands()
        .iter()
        .rev()
        .find_map(|(id, c)| match c {
            Command::Desktop(d) => match &**d {
                DesktopCommand::Request(WindowRequest::SetMode(_)) => Some(*id),
                _ => None,
            },
            _ => None,
        })
        .expect("a window the app put in a mode");
    app.engine().control().dispatch_event(
        root,
        EventKind::Window,
        EventPayload::Window(Box::new(WindowEvent::State(Box::new(state)))),
    );
}

/// The key, F and a double click each take the picture into full screen
/// and back; Escape goes back too, and does nothing outside it. What is
/// under the picture takes no presses and no focus meanwhile.
#[test]
fn a_key_f_a_double_click_and_escape_enter_and_leave() {
    let dirs = tempfile::tempdir().unwrap();
    let (mut app, _xu, _) = watching(dirs.path());
    app.press_key("escape").unwrap();
    back(&mut app, WindowMode::Normal);

    app.press("id:fullscreen-key").unwrap();
    covers(&mut app, "main");
    assert!(app.press("id:leave").is_err(), "the call bar is under it");
    app.press("id:fullscreen-key").unwrap();
    back(&mut app, WindowMode::Normal);

    app.press_key("f").unwrap();
    covers(&mut app, "main");
    app.press_key("f").unwrap();
    back(&mut app, WindowMode::Normal);

    double_click(&mut app);
    covers(&mut app, "main");
    double_click(&mut app);
    back(&mut app, WindowMode::Normal);

    app.press_key("f").unwrap();
    app.press_key("escape").unwrap();
    back(&mut app, WindowMode::Normal);
}

/// F writes in the chat's field, and Escape there leaves the field first.
#[test]
fn a_field_with_the_focus_keeps_the_keys() {
    let dirs = tempfile::tempdir().unwrap();
    let (mut app, _xu, _) = watching(dirs.path());
    open_chat(&mut app);
    app.type_text("id:message", "左").unwrap();
    app.press_key("f").unwrap();
    back(&mut app, WindowMode::Normal);
    assert_eq!(app.screen().input_text("id:message").unwrap(), Some("左f"));
    // A press on the picture gives the keys back to it.
    app.press("id:share-view").unwrap();
    app.press_key("f").unwrap();
    until(&mut app, "full screen", |a| count(a, "fullscreen") == 1);
    app.type_text("id:message", "左").unwrap();
    app.press_key("escape").unwrap();
    assert_eq!(mode(&mut app, "main"), WindowMode::FullScreen);
    app.press_key("escape").unwrap();
    back(&mut app, WindowMode::Normal);
}

/// The chat panel is beside the picture in full screen, one panel with
/// the stage's: open there, it stays open here, with what was typed.
#[test]
fn the_chat_opens_beside_the_picture() {
    use howl_ui::theme;
    let dirs = tempfile::tempdir().unwrap();
    let (mut app, _xu, _) = watching(dirs.path());
    open_chat(&mut app);
    app.type_text("id:message", "看左边").unwrap();
    app.press("id:share-view").unwrap();
    app.press_key("f").unwrap();
    app.settle();
    let full = window(&mut app, "main").content_bounds.size;
    let (x, y, w, h) = place(&app, "id:share-view");
    assert_eq!(
        (x, y, w, h),
        (0.0, 0.0, full.width.0 - theme::CHAT_WIDTH, full.height.0)
    );
    assert_eq!(count(&app, "chat-panel"), 1);
    assert_eq!(
        app.screen().input_text("id:message").unwrap(),
        Some("看左边")
    );
}

/// A window the user had in full screen, or maximized, is so again after.
#[test]
fn the_window_goes_back_to_the_mode_it_had() {
    for before in [WindowMode::FullScreen, WindowMode::Maximized] {
        let dirs = tempfile::tempdir().unwrap();
        let (mut app, _xu, _) = watching(dirs.path());
        // Known to the test only from a request of the app's own.
        app.press_key("f").unwrap();
        app.press_key("f").unwrap();
        back(&mut app, WindowMode::Normal);
        system_puts(&mut app, "main", before);
        app.settle();
        app.press_key("f").unwrap();
        covers(&mut app, "main");
        app.clear_commands();
        app.press_key("escape").unwrap();
        app.settle();
        assert_eq!(count(&app, "fullscreen"), 0);
        assert_eq!(mode(&mut app, "main"), before);
    }
}

/// The picture is back on the stage once the window leaves full screen by
/// the system's own control, and stays there.
#[test]
fn leaving_by_the_system_brings_the_picture_back() {
    let dirs = tempfile::tempdir().unwrap();
    let (mut app, _xu, _) = watching(dirs.path());
    app.press_key("f").unwrap();
    covers(&mut app, "main");
    system_puts(&mut app, "main", WindowMode::Normal);
    until(&mut app, "the stage", |a| count(a, "fullscreen") == 0);
    assert_eq!(count(&app, "share-view"), 1);
    app.press_key("f").unwrap();
    until(&mut app, "full screen again", |a| {
        count(a, "fullscreen") == 1
    });
}

/// The window comes back once the share ends, or a move to another server
/// takes the view.
#[test]
fn the_end_of_the_watch_ends_full_screen() {
    let dirs = tempfile::tempdir().unwrap();
    let (mut app, xu, key) = watching(dirs.path());
    app.press_key("f").unwrap();
    covers(&mut app, "main");
    xu.client.act(Action::StopShare(key));
    until(&mut app, "the watch ended", |a| count(a, "share-view") == 0);
    app.settle();
    assert_eq!(count(&app, "fullscreen"), 0);
    assert_eq!(mode(&mut app, "main"), WindowMode::Normal);
    app.press("id:leave").unwrap();
}

/// The share's own window goes in and out by the same keys, the main one
/// stays as it is, and 收回 ends it.
#[test]
fn the_shares_own_window_goes_full_screen() {
    let dirs = tempfile::tempdir().unwrap();
    let (mut app, _xu, _) = watching(dirs.path());
    app.press("id:pop-out").unwrap();
    until(&mut app, "its own window", |a| count(a, "popped") == 1);
    app.press_key("f").unwrap();
    covers(&mut app, "share");
    assert_eq!(mode(&mut app, "main"), WindowMode::Normal);
    assert_eq!(count(&app, "popped"), 1, "the main window as it was");
    app.press_key("escape").unwrap();
    app.settle();
    assert_eq!(mode(&mut app, "share"), WindowMode::Normal);
    double_click(&mut app);
    covers(&mut app, "share");
    app.press("id:pop-in-window").unwrap();
    until(&mut app, "the stage", |a| count(a, "popped") == 0);
    back(&mut app, WindowMode::Normal);
}

/// The share's own window closes while the system still takes it out of
/// full screen: 全屏 works on the stage after it.
#[test]
fn a_window_closed_on_its_way_out_leaves_full_screen_to_the_stage() {
    let dirs = tempfile::tempdir().unwrap();
    let (mut app, _xu, _) = watching(dirs.path());
    app.press("id:pop-out").unwrap();
    until(&mut app, "its own window", |a| count(a, "popped") == 1);
    app.press_key("f").unwrap();
    covers(&mut app, "share");
    // Both presses come before the system says that the window left, as
    // macOS says it only once its animation ends.
    for id in ["id:fullscreen-key", "id:pop-in-window"] {
        let key = app.screen().id(id).unwrap();
        (app.engine().control()).dispatch_event(key, EventKind::Press, EventPayload::None);
    }
    until(&mut app, "the stage", |a| count(a, "popped") == 0);
    back(&mut app, WindowMode::Normal);

    app.press_key("f").unwrap();
    covers(&mut app, "main");
    app.press_key("escape").unwrap();
    back(&mut app, WindowMode::Normal);
}

/// The bar in full screen has the call's keys, which do and say what the
/// call bar's do, and the chat's, with the dot of a message not read.
#[test]
fn the_bar_has_the_calls_and_the_chats_keys() {
    let dirs = tempfile::tempdir().unwrap();
    let (mut app, xu, _) = watching(dirs.path());
    assert_eq!(count(&app, "chat-toggle"), 1);
    app.press_key("f").unwrap();
    covers(&mut app, "main");
    let on = |app: &mut Headless, id: &str| {
        point_at_picture(app);
        app.press(&format!("id:fullscreen >> id:{id}")).unwrap();
    };
    on(&mut app, "mic");
    until(&mut app, "muted", |a| named(a, "取消闭麦").is_some());
    on(&mut app, "headphones");
    until(&mut app, "the sound off", |a| {
        named(a, "打开声音").is_some()
    });
    xu.say("看左边");
    until(&mut app, "the dot", |a| {
        a.screen().count("id:fullscreen >> id:chat-unread").unwrap() == 1
    });
    on(&mut app, "chat-toggle");
    until(&mut app, "the chat read", |a| {
        count(a, "chat-panel") == 1 && count(a, "chat-unread") == 0
    });
    assert_eq!(pressed(&app, "隐藏聊天"), Some(Checked::True));
}

/// Escape takes away what is open over the picture before 全屏: here a
/// picture of the chat, opened whole.
#[test]
fn escape_closes_what_is_over_the_picture_first() {
    use crate::support::pictures::{pictures, png};
    use nsh_core::{PasteEvent, PastedFile};
    let dirs = tempfile::tempdir().unwrap();
    let (mut app, _xu, _) = watching(dirs.path());
    open_chat(&mut app);
    app.press("id:share-view").unwrap();
    app.press_key("f").unwrap();
    covers_beside_the_chat(&mut app);
    let mut paste = PasteEvent::new("");
    paste.files.push(PastedFile::image(png(64, 64)));
    app.paste("id:message", &paste).unwrap();
    until(&mut app, "the picture", |a| pictures(a) == 1);
    app.press("role:button[查看图片] >> nth=0").unwrap();
    app.wait_id("id:viewer");
    app.press_key("escape").unwrap();
    until(&mut app, "the viewer closed", |a| count(a, "viewer") == 0);
    assert_eq!(mode(&mut app, "main"), WindowMode::FullScreen);
    app.press("id:share-view").unwrap();
    app.press_key("escape").unwrap();
    back(&mut app, WindowMode::Normal);
}

fn covers_beside_the_chat(app: &mut Headless) {
    app.settle();
    assert_eq!(mode(app, "main"), WindowMode::FullScreen);
    assert_eq!(count(app, "chat-panel"), 1);
}

/// Another server comes into view, as a press on a notification brings
/// it: 全屏 ends, and the watch goes on where it is.
#[test]
fn another_server_in_view_ends_full_screen() {
    let (sh, sh_key) = named_server("上海");
    let dirs = tempfile::tempdir().unwrap();
    let (mut app, _xu, _) = watching(dirs.path());
    app.press("id:add").unwrap();
    app.wait_id("role:button[加入]");
    let invite = Invite {
        addr: sh.to_string(),
        key: sh_key,
        token: Some(crate::support::invite(sh)),
        channel: None,
    };
    app.type_text("id:address", &invite.link()).unwrap();
    app.press("role:button[加入]").unwrap();
    until(&mut app, "上海", |a| named(a, "正在观看 老许").is_some());
    app.press("role:button[正在观看 老许]").unwrap();
    until(&mut app, "the watch", |a| count(a, "share-view") == 1);
    let other = app.screen().id("role:button[上海]").unwrap();
    app.press_key("f").unwrap();
    covers(&mut app, "main");
    (app.engine().control()).dispatch_event(other, EventKind::Press, EventPayload::None);
    until(&mut app, "上海 in view", |a| {
        named(a, "正在观看 老许").is_some()
    });
    app.settle();
    assert_eq!(count(&app, "fullscreen"), 0);
    assert_eq!(mode(&mut app, "main"), WindowMode::Normal);
}

/// In the key mode the bar's mic key talks while held. A press let go
/// before the core said that it talks ends its talk too, and so does the
/// key as it goes with 全屏.
#[test]
fn a_talk_ends_with_the_press_that_began_it() {
    let dirs = tempfile::tempdir().unwrap();
    let fake = Fake::default();
    let (mut app, _xu, _) = watching_with(dirs.path(), fake.clone());
    open_voice_settings(&mut app);
    app.press("role:radio[按键说话]").unwrap();
    until(&mut app, "the key mode, silent", |_| {
        fake.told(|t| t.talk == Some(Some(false)))
    });
    app.press_window_close("settings").unwrap();
    app.press_key("f").unwrap();
    covers(&mut app, "main");
    point_at_picture(&mut app);
    app.press("id:fullscreen >> id:mic").unwrap();
    // The core does what it is asked in order, so once the share is muted
    // it heard the press and its end.
    app.press_key("m").unwrap();
    until(&mut app, "the share muted", |a| {
        named(a, "取消共享静音").is_some()
    });
    assert_eq!(fake.told(|t| t.talk), Some(Some(false)));

    point_at_picture(&mut app);
    let still = point(px(0.0), px(0.0));
    app.drag_and_hold("id:fullscreen >> id:mic", still, DragOptions::default())
        .unwrap();
    until(&mut app, "talking", |_| {
        fake.told(|t| t.talk == Some(Some(true)))
    });
    app.press_key("escape").unwrap();
    back(&mut app, WindowMode::Normal);
    until(&mut app, "silent", |_| {
        fake.told(|t| t.talk == Some(Some(false)))
    });
}
