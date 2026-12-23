//! Someone comes into this user's channel or goes. With the chat closed,
//! the room's notice floats under the stage's header. With it open, the
//! chat says so in a quiet row of their own, never unread, and the strip
//! between the chat and the message field stays empty; past three people a
//! key folds all but the newest. A server of wire revision 4 or older
//! writes no presence lines, so its strip keeps the notice, as
//! `howl-ui`'s `the_strip_leaves_comings_and_goings_to_the_chat_that_shows_them`
//! checks.

use std::cell::Cell;
use std::time::Duration;

use crate::support::drive::{join_server, named, nodes, open_chat, place, start, until};
use crate::support::{Peer, config, id_of, members_only_server_with};
use howl_client::{Action, AdminChange};
use nsh_core::prelude::AccessibilityRole;
use nsh_testing::Headless;

/// What a screen reader hears of each presence row under `top`, without
/// the time, top to bottom.
fn rows_under(app: &Headless, top: f32) -> Vec<String> {
    let mut rows: Vec<_> = (nodes(app).into_iter())
        .filter(|n| n.role == Some(AccessibilityRole::Text))
        .filter_map(|n| {
            let (did, at) = n.name.rsplit_once('，')?;
            let time = at.len() == 5 && at.as_bytes()[2] == b':';
            time.then(|| (place(app, &format!("label:{}", n.name)).1, did.to_owned()))
        })
        .collect();
    rows.retain(|(y, _)| *y > top);
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    rows.into_iter().map(|(_, did)| did).collect()
}

fn rows(app: &Headless) -> Vec<String> {
    rows_under(app, f32::NEG_INFINITY)
}

/// Whether the row of channel `name` says it has a message not read.
fn marked(app: &Headless, name: &str) -> bool {
    (nodes(app).into_iter())
        .find(|n| n.role == Some(AccessibilityRole::Button) && n.name == name)
        .and_then(|n| n.value)
        .is_some_and(|v| v.contains("有新消息"))
}

#[test]
fn a_presence_row_tells_in_the_chat_what_the_strip_told() {
    let dirs = tempfile::tempdir().unwrap();
    let (addr, key, mut app) = join_server(dirs.path());
    // In the room, not only dialing: else 阿岚 would be in its first
    // snapshot, which comes with no notice.
    until(&mut app, "the room", |a| {
        nodes(a)
            .iter()
            .any(|n| n.role == Some(AccessibilityRole::Header) && n.name == "大厅")
    });

    // The chat closed: the notice floats under the stage's header.
    let peer = Peer::join(&dirs.path().join("peer"), addr, key, "阿岚", 0, false);
    until(&mut app, "the notice", |a| {
        named(a, "阿岚 进入了频道").is_some()
    });

    // Open, the chat has a row of it, and the strip says nothing.
    open_chat(&mut app);
    let hers = |a: &Headless| -> Vec<String> {
        (rows(a).into_iter())
            .filter(|r| r.starts_with("阿岚 "))
            .collect()
    };
    until(&mut app, "her row", |a| hers(a) == ["阿岚 加入语音"]);
    assert!(named(&app, "阿岚 进入了频道").is_none(), "no notice");
    assert_eq!(app.screen().count("id:notice").unwrap(), 0);

    // Under settings the chat is out of sight. 阿岚 leaves voice: her row
    // says so, and 大厅 stays unmarked.
    app.press("id:settings").unwrap();
    app.wait(Duration::from_millis(100)).unwrap();
    peer.client.act(Action::LeaveVoice(key));
    until(&mut app, "阿岚 out of voice", |_| {
        peer.sees_in_voice("阿岚") == Some(false)
    });
    assert!(!marked(&app, "大厅"), "a presence row is never unread");
    assert!(named(&app, "阿岚 离开了频道").is_none(), "no notice");
    app.press_window_close("settings").unwrap();

    until(&mut app, "her one row", |a| hers(a) == ["阿岚 离开语音"]);
}

/// A move to or from a channel with the longest name still says who moved.
#[test]
fn a_long_channel_name_leaves_room_for_the_person() {
    let dirs = tempfile::tempdir().unwrap();
    let (addr, key, admin, mut invites) = members_only_server_with(1);
    let mut app = start(config(dirs.path().join("me"), addr, key, invites.pop()));
    open_chat(&mut app);
    let peer = Peer::join_with_invite(
        &dirs.path().join("peer"),
        addr,
        key,
        "阿岚",
        0,
        false,
        Some(admin),
    );
    peer.client.act(Action::Admin {
        server: key,
        change: AdminChange::RenameChannel {
            channel: id_of(1),
            name: "远".repeat(32),
        },
    });
    let mut name_width = |words: &str| {
        until(&mut app, words, |a| {
            nodes(a).iter().any(|n| n.name.starts_with(words))
        });
        app.settle();
        let label = (nodes(&app).into_iter())
            .map(|n| n.name)
            .find(|n| n.starts_with(words))
            .unwrap();
        place(&app, &format!("label:{label} >> text:阿岚")).2
    };
    let whole = name_width("阿岚 加入语音");
    for (to, words) in [(1, "阿岚 移至 远"), (0, "阿岚 从 远")] {
        peer.client.act(Action::Join {
            server: key,
            channel: id_of(to),
        });
        assert_eq!(name_width(words), whole, "{words}");
    }
}

/// A name too long for the row gives way: what the person did and the time
/// stay whole beside it, on one line.
#[test]
fn a_long_name_gives_way_to_what_the_person_did() {
    let dirs = tempfile::tempdir().unwrap();
    let (addr, key, mut app) = join_server(dirs.path());
    open_chat(&mut app);
    let name = "很长的名字".repeat(6);
    let _peer = Peer::join(&dirs.path().join("peer"), addr, key, &name, 0, false);
    until(&mut app, "the row", |a| {
        rows(a).contains(&format!("{name} 加入语音"))
    });
    app.settle();
    let label = (nodes(&app).into_iter())
        .map(|n| n.name)
        .find(|n| n.starts_with(&name))
        .unwrap();
    let row = format!("label:{label}");
    let (_, clock) = label.rsplit_once('，').unwrap();
    let name = place(&app, &format!("{row} >> text:{name}"));
    let did = place(&app, &format!("{row} >> text:加入语音"));
    let time = place(&app, &format!("{row} >> text:{clock}"));
    assert!(name.0 + name.2 <= did.0, "{name:?} runs into {did:?}");
    assert!(did.0 + did.2 <= time.0, "{did:?} runs into {time:?}");
    assert!(name.3 < 20.0, "one line: {name:?}");
}

/// Of four people the newest two show, under a key that says how many more
/// there are. A press or the keyboard opens it in place: it stays where the
/// pointer is, though the chat reads at its end, and its people show under
/// it. Another channel's chat starts with its folds closed, and so does
/// this one once back.
#[test]
fn a_long_run_folds_behind_a_key_that_opens_in_place() {
    let dirs = tempfile::tempdir().unwrap();
    let (addr, key, mut app) = join_server(dirs.path());
    open_chat(&mut app);
    let join = |name: &str| Peer::join(&dirs.path().join(name), addr, key, name, 0, false);
    let peer = join("阿岚");
    until(&mut app, "阿岚's row", |a| {
        rows(a).last().is_some_and(|r| r == "阿岚 加入语音")
    });
    assert_eq!(app.screen().count("id:fold").unwrap(), 0);
    // More than the list's height, so the chat scrolls.
    for i in 1..=60 {
        peer.say(&format!("第{i}条"));
    }
    until(&mut app, "the messages", |a| a.screen().shows("第60条"));
    let _others: Vec<_> = ["甲", "乙", "丙", "丁"]
        .into_iter()
        .map(|name| {
            let peer = join(name);
            let row = format!("{name} 加入语音");
            until(&mut app, "their row", |a| rows(a).contains(&row));
            peer
        })
        .collect();
    // The people right under the key.
    let names = |a: &Headless| -> Vec<String> {
        (rows_under(a, place(a, "id:fold").1).iter())
            .map(|r| r.split(' ').next().unwrap().to_owned())
            .collect()
    };
    assert_eq!(names(&app), ["丙", "丁"]);
    peer.say("人齐了");
    until(&mut app, "the last message", |a| a.screen().shows("人齐了"));

    let fold = |a: &Headless| {
        let n = a.screen().accessibility(Some("id:fold")).unwrap().unwrap();
        (n.role, n.name.clone(), n.expanded)
    };
    let button = Some(AccessibilityRole::Button);
    let closed = (button, "另有 2 人".to_owned(), Some(false));
    let open = (button, "收起".to_owned(), Some(true));
    assert_eq!(fold(&app), closed);
    // The list has come to its end.
    let seen = Cell::new(f32::NAN);
    until(&mut app, "the list at rest", |a| {
        let y = place(a, "id:fold").1;
        seen.replace(y) == y
    });
    let at = seen.get();
    app.press("id:fold").unwrap();
    until(&mut app, "the fold open", |a| fold(a) == open);
    assert_eq!(names(&app), ["甲", "乙", "丙", "丁"]);
    assert_eq!(place(&app, "id:fold").1, at, "it opens in place");

    // It is the stop before the message field.
    app.type_text("id:message", "在").unwrap();
    app.press_key("shift+tab").unwrap();
    app.press_key("space").unwrap();
    until(&mut app, "the fold closed", |a| fold(a) == closed);
    app.press_key("enter").unwrap();
    until(&mut app, "the fold open again", |a| fold(a) == open);

    app.press("role:button[游戏开黑]").unwrap();
    until(&mut app, "the other chat", |a| !a.screen().shows("人齐了"));
    app.press("role:button[大厅]").unwrap();
    until(&mut app, "back", |a| a.screen().shows("人齐了"));
    assert_eq!(fold(&app), closed);
}
