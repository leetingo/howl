//! A new message from someone else shows a system notification while the
//! window is in the back or settings have the focus, once the system lets
//! the app: the first one asks. A message the user sees arrive shows none,
//! a note goes once its conversation is seen, and pressing one opens its
//! own channel. Settings say when the system refuses, and 消息通知 turned
//! on asks.

use crate::support::drive::{Driver, engine, named, nodes, open_chat, start, to_front, until};
use crate::support::notes::{answer, asked, closed};
use crate::support::{Peer, Pipe, server};
use nsh_core::AccessibilityRole;
use nsh_core::PayloadValue;
use nsh_core::notifications::{Notification, NotificationCommand, NotificationEvent};
use nsh_core::platform::{Lifecycle, Os};
use nsh_testing::Headless;

#[test]
fn a_message_in_the_back_shows_a_note_that_shows_its_conversation() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let peer = Peer::join(&dirs.path().join("peer"), addr, key, "阿岚", 0, false);
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(crate::support::invite(addr)),
    ));
    open_chat(&mut app);
    app.set_environment("a platform that shows notifications", |e| {
        e.notifications = true;
    })
    .unwrap();
    until(&mut app, "the room", |a| {
        named(a, "离开语音").is_some() && named(a, "阿岚").is_some()
    });

    // In front, with the chat shown: nothing asks, nothing shows.
    peer.say("早");
    until(&mut app, "the message", |a| a.screen().shows("早"));
    assert_eq!(asked(&app), []);

    app.set_environment("the window in the back", |e| {
        e.lifecycle = Lifecycle::Inactive;
    })
    .unwrap();
    peer.say("在吗");
    until(&mut app, "the first note asks", |a| asked(a).len() == 1);
    let NotificationCommand::Permission { id, ask: true } = asked(&app)[0] else {
        panic!("{:?}", asked(&app));
    };
    answer(
        &mut app,
        vec![
            (NotificationEvent::ID, PayloadValue::Number(f64::from(id))),
            (
                NotificationEvent::PERMISSION,
                PayloadValue::Str("granted".into()),
            ),
        ],
    );
    until(&mut app, "the note", |a| asked(a).len() == 2);
    let NotificationCommand::Show { notification, .. } = asked(&app)[1].clone() else {
        panic!("{:?}", asked(&app));
    };
    let Notification {
        id, title, body, ..
    } = notification;
    assert_eq!(
        (title.as_str(), body.as_str()),
        ("大厅 / 杭州", "阿岚：在吗")
    );

    // Pressed while in another channel and on another page, the note
    // opens its own channel, 大厅, with its message.
    let selected = |a: &Headless, channel: &str| {
        nodes(a)
            .iter()
            .any(|n| n.role == Some(AccessibilityRole::Button) && n.name == channel && n.selected)
    };
    app.press("role:button[游戏开黑]").unwrap();
    until(&mut app, "in 游戏开黑", |a| selected(a, "游戏开黑"));
    let adding = |a: &Headless| a.screen().matches("role:button[加入]").unwrap();
    app.press("id:add").unwrap();
    until(&mut app, "the page to add a server", adding);
    answer(
        &mut app,
        vec![(NotificationEvent::PRESSED, PayloadValue::Str(id.clone()))],
    );
    until(&mut app, "大厅 again", |a| {
        !adding(a) && selected(a, "大厅") && a.screen().shows("在吗")
    });
    assert_eq!(closed(&app), Vec::<String>::new(), "seen in the back");

    // Seen in the main window in front, the note goes.
    app.set_environment("the window in front", |e| {
        e.lifecycle = Lifecycle::Active;
    })
    .unwrap();
    until(&mut app, "the note closed", |a| closed(a) == [id.clone()]);

    // Settings in front of the chat: a new message there notifies.
    app.press("id:settings").unwrap();
    app.wait_id("role:tab[通知]");
    let focused = app.window_state("settings").unwrap().map(|s| s.focused);
    assert_eq!(focused, Some(true), "settings have the focus");
    peer.say("还在");
    until(&mut app, "the note asks", |a| asked(a).len() == 3);
    let NotificationCommand::Permission { id, ask: true } = asked(&app)[2] else {
        panic!("{:?}", asked(&app));
    };
    answer(
        &mut app,
        vec![
            (NotificationEvent::ID, PayloadValue::Number(f64::from(id))),
            (
                NotificationEvent::PERMISSION,
                PayloadValue::Str("granted".into()),
            ),
        ],
    );
    until(&mut app, "the note over settings", |a| {
        matches!(
            asked(a).get(3),
            Some(NotificationCommand::Show { notification, .. })
                if notification.body == "阿岚：还在"
        )
    });

    // 通知 checks without asking; a refusal shows while the switch is on.
    app.press("role:tab[通知]").unwrap();
    until(&mut app, "the check", |a| asked(a).len() == 5);
    let NotificationCommand::Permission { id, ask: false } = asked(&app)[4] else {
        panic!("{:?}", asked(&app));
    };
    answer(
        &mut app,
        vec![
            (NotificationEvent::ID, PayloadValue::Number(f64::from(id))),
            (
                NotificationEvent::PERMISSION,
                PayloadValue::Str("denied".into()),
            ),
        ],
    );
    let refusal = |a: &Headless| a.screen().shows("请在系统设置中允许通知");
    until(&mut app, "the refusal", refusal);
    app.press("role:switch[消息通知]").unwrap();
    until(&mut app, "no refusal while off", |a| !refusal(a));
    assert_eq!(asked(&app).len(), 5, "turning off asks nothing");
    app.press("role:switch[消息通知]").unwrap();
    until(&mut app, "turning on asks", |a| {
        matches!(
            asked(a).get(5),
            Some(NotificationCommand::Permission { ask: true, .. })
        )
    });

    // The user allows it in the system's settings: back in front, the
    // page asks for nothing any more.
    until(&mut app, "the refusal again", refusal);
    to_front(&mut app, false);
    to_front(&mut app, true);
    until(&mut app, "the check again", |a| asked(a).len() == 7);
    let NotificationCommand::Permission { id, ask: false } = asked(&app)[6] else {
        panic!("{:?}", asked(&app));
    };
    answer(
        &mut app,
        vec![
            (NotificationEvent::ID, PayloadValue::Number(f64::from(id))),
            (
                NotificationEvent::PERMISSION,
                PayloadValue::Str("granted".into()),
            ),
        ],
    );
    until(&mut app, "no refusal", |a| !refusal(a));
}

/// With the main window closed and the app in the menu bar or the tray,
/// a pressed note opens the window, with the focus, on its channel.
#[test]
fn a_note_pressed_with_the_window_closed_opens_the_window() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let peer = Peer::join(&dirs.path().join("peer"), addr, key, "阿岚", 0, false);
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(crate::support::invite(addr)),
    ));
    open_chat(&mut app);
    app.set_environment("a platform that shows notifications", |e| {
        e.notifications = true;
    })
    .unwrap();
    until(&mut app, "the room", |a| {
        named(a, "离开语音").is_some() && named(a, "阿岚").is_some()
    });
    app.press_window_close("main").unwrap();
    assert!(!app.quit(), "the app runs on");
    peer.say("在吗");
    until(&mut app, "the first note asks", |a| asked(a).len() == 1);
    let NotificationCommand::Permission { id, .. } = asked(&app)[0] else {
        panic!("{:?}", asked(&app));
    };
    answer(
        &mut app,
        vec![
            (NotificationEvent::ID, PayloadValue::Number(f64::from(id))),
            (
                NotificationEvent::PERMISSION,
                PayloadValue::Str("granted".into()),
            ),
        ],
    );
    until(&mut app, "the note", |a| asked(a).len() == 2);
    let NotificationCommand::Show { notification, .. } = asked(&app)[1].clone() else {
        panic!("{:?}", asked(&app));
    };
    answer(
        &mut app,
        vec![(
            NotificationEvent::PRESSED,
            PayloadValue::Str(notification.id),
        )],
    );
    until(&mut app, "the window on the message", |a| {
        a.screen().shows("在吗")
    });
    let focused = app.window_state("main").unwrap().map(|s| s.focused);
    assert_eq!(focused, Some(true), "the window has the focus");
}

/// The app in the back, in 大厅, with the note of 阿岚's 发错了 on screen,
/// and that note's id.
fn noted(config: howl_desktop::Config, peer: &Peer) -> (Driver, String) {
    let mut app = start(config);
    open_chat(&mut app);
    app.set_environment("the window in the back", |e| {
        e.notifications = true;
        e.lifecycle = Lifecycle::Inactive;
    })
    .unwrap();
    until(&mut app, "the room", |a| {
        named(a, "离开语音").is_some() && named(a, "阿岚").is_some()
    });
    peer.say("发错了");
    until(&mut app, "the note asks", |a| asked(a).len() == 1);
    let NotificationCommand::Permission { id, .. } = asked(&app)[0] else {
        panic!("{:?}", asked(&app));
    };
    answer(
        &mut app,
        vec![
            (NotificationEvent::ID, PayloadValue::Number(f64::from(id))),
            (
                NotificationEvent::PERMISSION,
                PayloadValue::Str("granted".into()),
            ),
        ],
    );
    until(&mut app, "the note", |a| asked(a).len() == 2);
    let NotificationCommand::Show { notification, .. } = asked(&app)[1].clone() else {
        panic!("{:?}", asked(&app));
    };
    assert_eq!(notification.body, "阿岚：发错了");
    (app, notification.id)
}

/// A message recalled takes its note away: while its chat shows, while
/// another channel's does, and at the login after a drop it missed the
/// recall in.
#[test]
fn a_recalled_message_takes_its_note() {
    for (switched, dropped) in [(false, false), (true, false), (true, true)] {
        let (addr, key) = server();
        let dirs = tempfile::tempdir().unwrap();
        let peer = Peer::join(&dirs.path().join("peer"), addr, key, "阿岚", 0, false);
        let pipe = Pipe::to(addr);
        let config = crate::support::config(
            dirs.path().join("me"),
            pipe.addr,
            key,
            Some(crate::support::invite(addr)),
        );
        let (mut app, note) = noted(config, &peer);
        if switched {
            app.press("role:button[游戏开黑]").unwrap();
            until(&mut app, "the other chat", |a| !a.screen().shows("发错了"));
        }
        if dropped {
            pipe.cut(true);
            until(&mut app, "offline", |a| {
                !a.screen().enabled("id:message").unwrap()
            });
        }
        assert_eq!(closed(&app), [""; 0], "it is still a message");
        let said = peer.sent();
        peer.recall("发错了");
        // The server takes them in turn: the recall came before this.
        peer.say("没事了");
        until(&mut app, "the recall kept", |_| peer.sent() > said);
        pipe.resume();
        until(&mut app, "the note closed", |a| closed(a) == [note.clone()]);
    }
}

/// A note that the app showed before it ended goes as the next run shows
/// its chat, once.
#[test]
fn a_note_of_an_earlier_run_goes_once_its_chat_is_seen() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let peer = Peer::join(&dirs.path().join("peer"), addr, key, "阿岚", 0, false);
    let config = || {
        let invite = Some(crate::support::invite(addr));
        crate::support::config(dirs.path().join("me"), addr, key, invite)
    };
    let (app, note) = noted(config(), &peer);
    drop(app);
    let mut engine = engine(Os::MacOs, config());
    engine.environment.notifications = true;
    let mut app = Driver::launch(engine);
    open_chat(&mut app);
    until(&mut app, "the message", |a| a.screen().shows("发错了"));
    until(&mut app, "the note closed", |a| closed(a) == [note.clone()]);
    peer.say("在吗");
    until(&mut app, "the next message", |a| a.screen().shows("在吗"));
    assert_eq!(closed(&app), [note], "no note shows since");
}
