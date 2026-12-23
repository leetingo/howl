//! A reply and a recall, as two members see them: the menu and the keys
//! over a message, the line over the field that says what the draft
//! answers, the quote over a reply and the way back to its original, and
//! the gray line in place of a message recalled.

use howl_ui::{flows, theme};
use nsh_core::prelude::{AccessibilityRole, Points, px, size};
use nsh_testing::Headless;

use crate::support::drive::{
    Driver, HEIGHT, join_dir, named, nodes, open_chat, packed, palette, place, until, until_step,
};
use crate::support::{Peer, Pipe, drives, server, server_with_history};

/// The name of the row that says `text`, after any quote of it.
fn row(app: &Headless, text: &str) -> Option<String> {
    (nodes(app).into_iter())
        .filter(|n| n.role == Some(AccessibilityRole::Group))
        .map(|n| n.name)
        .filter(|n| !n.starts_with("正在回复 "))
        .find(|n| n.ends_with(&format!("：{text}")) || n.ends_with(&format!("，{text}")))
}

fn rows(app: &mut Headless, text: &str) -> String {
    until(app, text, |a| row(a, text).is_some());
    format!("label:{}", row(app, text).unwrap())
}

/// The items of the menu a right click on `text` opens, a disabled one in
/// parentheses.
fn menu(app: &mut Headless, text: &str) -> Vec<String> {
    let row = rows(app, text);
    app.right_click(&row).unwrap();
    let items = app.menu().expect("the message's menu");
    let items = items.iter().map(|e| match e.disabled {
        true => format!("({})", e.label),
        false => e.label.clone(),
    });
    items.collect()
}

fn reply_bar(app: &Headless) -> Option<String> {
    nodes(app)
        .into_iter()
        .map(|n| n.name)
        .find(|n| n.starts_with("正在回复 "))
}

fn joined(dir: &std::path::Path) -> (Peer, Driver) {
    let (addr, key) = server();
    let peer = Peer::join(&dir.join("peer"), addr, key, "阿岚", 0, false);
    let mut app = join_dir(dir, addr, key);
    open_chat(&mut app);
    until(&mut app, "the room", |a| {
        named(a, "离开语音").is_some() && named(a, "阿岚").is_some()
    });
    (peer, app)
}

/// Drives `flows::REPLY`.
#[test]
fn a_reply_says_what_it_answers_while_written_and_once_sent() {
    drives(&[flows::REPLY]);
    let dirs = tempfile::tempdir().unwrap();
    let (peer, mut app) = joined(dirs.path());
    peer.say("人齐了吗？");
    let asked = rows(&mut app, "人齐了吗？");
    app.type_text("id:message", "先说一句").unwrap();
    app.submit("id:message").unwrap();
    rows(&mut app, "先说一句");

    // The keys over a message: 回复 first, then 复制.
    app.hover(&asked).unwrap();
    app.wait_id("id:message-keys");
    let left = |a: &Headless, key: &str| place(a, key).0;
    assert!(left(&app, "id:reply-key") < left(&app, "id:copy-key"));
    let field = place(&app, "id:message");
    app.press("id:reply-key").unwrap();
    app.wait_id("id:reply-bar");
    assert_eq!(
        reply_bar(&app).as_deref(),
        Some("正在回复 阿岚：人齐了吗？")
    );
    assert_eq!(place(&app, "id:message"), field, "the field stays");
    let bar = place(&app, "id:reply-bar");
    assert!(bar.1 + bar.3 <= field.1, "over the field");

    // Escape closes the list open over the field, then drops the reply.
    // The keys go to whatever has the focus.
    until_step(&mut app, "the field focused", |a| {
        a.press_keys(&["a"]).is_ok() && a.screen().input_text("id:message").unwrap() == Some("a")
    });
    app.clear("id:message").unwrap();
    app.type_text("id:message", "@").unwrap();
    app.wait_id("id:mentions");
    let list = place(&app, "id:mentions");
    assert!(list.1 + list.3 <= bar.1, "the list over the reply's line");
    app.press_key("escape").unwrap();
    until(&mut app, "the list closed", |a| {
        a.screen().count("id:mentions").unwrap() == 0
    });
    assert!(reply_bar(&app).is_some(), "the list took it");
    app.press_key("escape").unwrap();
    until(&mut app, "the reply dropped", |a| reply_bar(a).is_none());
    assert_eq!(
        app.screen().input_text("id:message").unwrap(),
        Some("@"),
        "the text stays"
    );

    // From the menu, then the × of the line, then for good.
    assert_eq!(menu(&mut app, "人齐了吗？"), ["回复", "复制"]);
    app.choose_menu_item("回复").unwrap();
    app.clear("id:message").unwrap();
    app.wait_id("id:cancel-reply");
    app.press("id:cancel-reply").unwrap();
    until(&mut app, "the reply dropped", |a| reply_bar(a).is_none());
    menu(&mut app, "人齐了吗？");
    app.choose_menu_item("回复").unwrap();
    app.wait_id("id:reply-bar");
    app.type_text("id:message", "快了").unwrap();
    app.submit("id:message").unwrap();
    until(&mut app, "the reply sent", |a| {
        row(a, "快了").is_some_and(|r| r.ends_with("：回复 阿岚：人齐了吗？，快了"))
    });
    assert!(reply_bar(&app).is_none(), "it went with the draft");
    let quote = "role:button[回复 阿岚：人齐了吗？，跳到原消息]";
    app.wait_id(quote);
    let reply = rows(&mut app, "快了");
    let author = place(&app, &format!("{reply} >> id:author"));
    let (quoted, body) = (
        place(&app, quote),
        place(&app, &format!("{reply} >> id:body")),
    );
    assert!(
        author.1 < quoted.1 && quoted.1 < body.1,
        "after this user's own message, a reply says again who it is from"
    );
}

/// The keys stand over the top edge of their row. No row cuts them: the
/// chat's first message, one between others, and one that a recall over it
/// gave an author line, in a row used again too.
#[test]
fn the_keys_over_a_message_show_whole() {
    let dirs = tempfile::tempdir().unwrap();
    let (peer, mut app) = joined(dirs.path());
    for text in ["第一条", "第二条", "第三条", "第四条"] {
        peer.say(text);
    }
    rows(&mut app, "第四条");
    let whole = |app: &mut Driver, text: &str| {
        let over = rows(app, text);
        app.hover(&over).unwrap();
        app.settle();
        let keys = app.screen().layout("id:message-keys").unwrap().unwrap();
        let row = place(app, &over);
        assert!(keys.bounds.origin.y.0 < row.1, "{text}: {keys:?}");
        assert!(!keys.clipped, "{text}: {keys:?} on {row:?}");
    };
    whole(&mut app, "第一条");
    whole(&mut app, "第三条");
    peer.recall("第二条");
    until(&mut app, "the outgoing layer gone", |a| {
        !a.screen().shows("第二条")
    });
    whole(&mut app, "第三条");
    whole(&mut app, "第一条");
    whole(&mut app, "第四条");
}

/// Drives `flows::RECALL`.
#[test]
fn a_recalled_message_leaves_a_gray_line_and_no_quote() {
    drives(&[flows::RECALL]);
    let dirs = tempfile::tempdir().unwrap();
    let (peer, mut app) = joined(dirs.path());
    app.type_text("id:message", "发错了").unwrap();
    app.submit("id:message").unwrap();
    rows(&mut app, "发错了");
    peer.reply("发错了", "啥意思");
    rows(&mut app, "啥意思");
    assert_eq!(menu(&mut app, "啥意思"), ["回复", "复制"], "another's");
    app.choose_menu_item("回复").unwrap();
    app.wait_id("id:reply-bar");

    assert_eq!(menu(&mut app, "发错了"), ["回复", "复制", "撤回"]);
    app.choose_menu_item("撤回").unwrap();
    until(&mut app, "the gray line", |a| {
        nodes(a)
            .iter()
            .any(|n| n.name.starts_with("林舟 撤回了一条消息，"))
    });
    assert!(!nodes(&app).iter().any(|n| n.name.contains("发错了")));
    until(&mut app, "the outgoing layer gone", |a| {
        !a.screen().shows("发错了")
    });
    until(&mut app, "the reply to it", |a| {
        row(a, "啥意思").is_some_and(|r| r.ends_with("：原消息已撤回，啥意思"))
    });
    assert!(app.has_text("原消息已撤回"));
    assert!(
        !nodes(&app).iter().any(|n| n.name.contains("跳到原消息")),
        "nothing to go to"
    );

    // What the draft answers is recalled while it is written.
    assert!(reply_bar(&app).is_some());
    app.type_text("id:message", "没事").unwrap();
    peer.recall("啥意思");
    until(&mut app, "the other's gray line", |a| {
        nodes(a)
            .iter()
            .any(|n| n.name.starts_with("阿岚 撤回了一条消息，"))
    });
    assert!(reply_bar(&app).is_none());
    assert_eq!(app.screen().input_text("id:message").unwrap(), Some("没事"));
}

/// In the narrowest window the app asks for and a narrower one, a long
/// name and long words of a message replied to end short: in the message's
/// column over the reply, and before the × over the field. A long name
/// leaves the words half the line.
#[test]
fn a_long_quote_ends_in_its_column() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let mut app = join_dir(dirs.path(), addr, key);
    open_chat(&mut app);
    let long_name = "岚".repeat(32);
    let long_words = "很长的一段话".repeat(20);
    let cases = [
        ("阿岚", &*long_words),
        ("小林小林小林小林", "短"),
        (&*long_name, "短"),
        (&*long_name, &*long_words),
    ];
    // How wide a quote draws one character of a name.
    let mut one = 0.0;
    for (i, (name, words)) in cases.into_iter().enumerate() {
        let peer = Peer::join(
            &dirs.path().join(format!("peer{i}")),
            addr,
            key,
            name,
            0,
            false,
        );
        let words = format!("{words}{i}");
        // As much of them as a quote holds.
        let shown: String = words.chars().take(64).collect();
        let answer = format!("收到{i}");
        peer.say(&words);
        menu(&mut app, &words);
        app.choose_menu_item("回复").unwrap();
        peer.reply(&words, &answer);
        let reply = rows(&mut app, &answer);
        app.wait_id("id:reply-bar");
        let narrowest =
            theme::SIDEBAR_WIDTH + theme::STAGE_MIN + theme::CHAT_WIDTH + theme::CARD_INSET;
        for width in [narrowest, 853.0] {
            app.set_viewport(size(px(width), px(HEIGHT))).unwrap();
            let quote = format!("{reply} >> id:quote");
            until(&mut app, "the window laid out", |a| {
                let (x, _, w, _) = place(a, "label:消息");
                x + w <= width && a.screen().count(&quote).unwrap() == 1
            });
            let at = format!("case {i} at {width}");
            let (x, _, w, _) = place(&app, "label:消息");
            let column = x + w - theme::SPACE_8;
            let (x, _, w, _) = place(&app, &quote);
            assert!(x + w <= column, "{at}: {} past {column}", x + w);
            for (line, most) in [
                (&*quote, column),
                ("id:reply-bar", place(&app, "id:cancel-reply").0),
            ] {
                let who = place(&app, &format!("{line} >> text:{name}"));
                let what = place(&app, &format!("{line} >> text:{shown}"));
                assert!(who.0 + who.2 <= what.0, "{at}: {who:?} over {what:?}");
                assert!(what.0 + what.2 <= most, "{at}: {what:?} past {most}");
                match i {
                    0 => one = who.2 / 2.0,
                    1 if line == quote => {
                        assert!(
                            who.2 > 7.0 * one,
                            "{at}: {who:?}, a name cut with room left"
                        );
                    }
                    _ => {}
                }
                if shown.chars().count() > 20 {
                    let gap = what.0 - who.0 - who.2;
                    assert!(what.2 + gap + 1.0 >= who.2, "{at}: {who:?} over {what:?}");
                }
            }
        }
    }
}

/// Offline, what needs the server waits in the menu and on the keys.
#[test]
fn offline_a_message_is_only_copied() {
    let dirs = tempfile::tempdir().unwrap();
    let (addr, key) = server();
    let pipe = Pipe::to(addr);
    let mut app = crate::support::drive::start(crate::support::config(
        dirs.path().join("me"),
        pipe.addr,
        key,
        Some(crate::support::invite(addr)),
    ));
    open_chat(&mut app);
    until(&mut app, "the room", |a| named(a, "离开语音").is_some());
    app.type_text("id:message", "在吗").unwrap();
    app.submit("id:message").unwrap();
    let row = rows(&mut app, "在吗");
    pipe.cut(true);
    until(&mut app, "offline", |a| {
        !a.screen().enabled("id:message").unwrap()
    });
    assert_eq!(menu(&mut app, "在吗"), ["(回复)", "复制", "(撤回)"]);
    app.close_menu().unwrap();
    app.hover(&row).unwrap();
    app.wait_id("id:message-keys");
    assert!(!app.screen().enabled("id:reply-key").unwrap());
    assert!(app.screen().enabled("id:copy-key").unwrap());
}

/// A press on a quote pages back to its original, which then stands in
/// the middle of the list on a fill of its own for a while.
#[test]
fn a_quote_leads_to_its_original_pages_back() {
    drives(&[flows::REPLY]);
    let said: Vec<(&str, u64, String)> = (1..=60_u64)
        .map(|i| {
            let who = if i % 2 == 0 { "阿岚" } else { "Bob" };
            // Rows of many heights: a page's are known only once laid out.
            let long = "很长的一段话，".repeat(if i % 3 == 0 { 20 } else { 0 });
            (
                who,
                1_700_000_000_000 + i * 60_000,
                format!("{long}第{i}条"),
            )
        })
        .collect();
    let said: Vec<(&str, u64, &str)> = (said.iter())
        .map(|(who, at, text)| (*who, *at, text.as_str()))
        .collect();
    let (addr, key, _stop, _db) = server_with_history(&said);
    let dirs = tempfile::tempdir().unwrap();
    let peer = Peer::join(&dirs.path().join("peer"), addr, key, "小林", 0, false);
    peer.reply_to(10, "说的是这条");
    let mut app = join_dir(dirs.path(), addr, key);
    open_chat(&mut app);
    rows(&mut app, "说的是这条");
    assert!(row(&app, "第10条").is_none(), "older than the last page");

    let fill = |a: &Headless, row: &str| {
        let style = a.screen().view_style(row).unwrap().unwrap();
        style.background_color
    };
    let flash = Some(packed(palette().fill_mention));
    let quote = "role:button[回复 阿岚：第10条，跳到原消息]";
    app.press(quote).unwrap();
    let original = rows(&mut app, "第10条");
    until(&mut app, "the original in the middle", |a| {
        let (_, top, _, height) = place(a, "label:消息");
        let (_, y, _, h) = place(a, &original);
        ((y + h / 2.0) - (top + height / 2.0)).abs() < 20.0
    });
    until(&mut app, "the original shown", |a| {
        fill(a, &original) == flash
    });
    until(&mut app, "as any other", |a| fill(a, &original) != flash);

    // At the end again, a second press goes there with a scroll.
    app.scroll("label:消息", Points(100_000.0)).unwrap();
    rows(&mut app, "说的是这条");
    app.press(quote).unwrap();
    until(&mut app, "the original again", |a| {
        row(a, "第10条").is_some()
    });
}

#[path = "../../../../tests/recall.rs"]
mod recall;

fn run_recall(position: recall::Position, lines: usize) {
    let dirs = tempfile::tempdir().unwrap();
    let (peer, mut app) = joined(dirs.path());
    recall::check(&mut app, &peer, "label:消息", position, lines);
}

#[test]
fn the_chat_follows_its_end_when_the_window_gets_shorter() {
    let dirs = tempfile::tempdir().unwrap();
    let (peer, mut app) = joined(dirs.path());
    for i in 1..=60 {
        peer.say(&format!("第{i}条"));
    }
    until(&mut app, "the last message", |a| a.screen().shows("第60条"));
    app.settle();
    let gap = |a: &Headless| {
        let (_, y, _, h) = place(a, "label:消息");
        let (_, last, _, height) = place(a, "text:第60条");
        y + h - last - height
    };
    let at_end = gap(&app);
    app.scroll("label:消息", px(-20.0)).unwrap();
    app.settle();
    assert_eq!(gap(&app), at_end - 20.0);
    app.set_viewport(size(px(crate::support::drive::WIDTH), px(HEIGHT - 160.0)))
        .unwrap();
    app.settle();
    assert_eq!(gap(&app), at_end);
}
