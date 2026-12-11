//! 语言 in 设置 › 通用. On an English system 跟随系统 speaks English in
//! every window and in the menu bar icon's menu. 中文 turns all of them to
//! Chinese at once and holds at the next start. Under 跟随系统 a change of
//! the system's language shows at once. A switch back leaves no word in
//! the language before it, on a person's volume popover and on the card
//! that adds a server too. Drives `flows::LANGUAGE`.

use crate::support::drive::{Driver, named, nodes, start_speaking, until};
use crate::support::tray::Icon;
use crate::support::{Peer, server};
use howl_desktop::Config;
use nsh_core::Checked;
use nsh_core::platform::{Languages, Locale};
use nsh_testing::Headless;

/// The words of this test's user, server and channels, which stay as
/// their users wrote them, and the name of the choice 中文.
const NOT_TRANSLATED: [&str; 7] = ["林舟", "杭州", "大厅", "游戏开黑", "自习室", "闲聊", "中文"];

fn chinese(s: &str) -> bool {
    // An avatar shows its name's first character.
    if NOT_TRANSLATED.iter().any(|k| k.starts_with(s)) {
        return false;
    }
    let mut rest = s.to_owned();
    for kept in NOT_TRANSLATED {
        rest = rest.replace(kept, "");
    }
    rest.chars()
        .any(|c| matches!(c, '\u{2e80}'..='\u{9fff}' | '\u{ff00}'..='\u{ffef}'))
}

/// What the open windows and the icon's menu show or say in Chinese,
/// besides `NOT_TRANSLATED`.
fn chinese_shown(app: &Headless, icon: &Icon) -> Vec<String> {
    let said = nodes(app).into_iter().flat_map(|n| [Some(n.name), n.value]);
    let shown = app.screen().texts().into_iter().map(|t| Some(t.to_owned()));
    let menu = icon.labels().into_iter().map(Some);
    said.chain(shown)
        .chain(menu)
        .flatten()
        .filter(|s| chinese(s))
        .collect()
}

/// 通用 in settings, opened from the dock, in English.
fn general(app: &mut Driver) {
    app.wait_id("id:settings");
    app.press("id:settings").unwrap();
    app.wait_id("role:tab[General]");
    app.press("role:tab[General]").unwrap();
    app.wait_id("id:language");
}

#[test]
fn a_pick_changes_every_word_at_once_and_holds() {
    crate::support::drives(&[howl_ui::flows::LANGUAGE]);
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let dir = dirs.path().join("me");
    let _bob = Peer::join(&dirs.path().join("bob"), addr, key, "Bob", 0, false);
    let config = crate::support::config(&dir, addr, key, Some(crate::support::invite(addr)));
    let mut app = start_speaking("en-US", config);
    let icon = Icon::watch(&mut app);
    until(&mut app, "the room in English", |a| {
        named(a, "大厅").is_some() && named(a, "Leave").is_some()
    });
    until(&mut app, "the icon's menu", |_| {
        icon.labels().iter().any(|l| l == "Quit Howl")
    });
    general(&mut app);
    assert_eq!(chinese_shown(&app, &icon), Vec::<String>::new());
    assert_eq!(
        named(&app, "System").and_then(|n| n.checked),
        Some(Checked::True),
        "the system's language by default"
    );

    // 中文: the main window, settings and the icon's menu at once.
    app.press("role:radio[中文]").unwrap();
    until(&mut app, "Chinese at once", |a| {
        named(a, "离开").is_some()
            && named(a, "语言").is_some()
            && a.screen().count("role:tab[通用]").unwrap() == 1
            && icon.labels().iter().any(|l| l == "退出 Howl")
    });
    assert!(named(&app, "Leave").is_none() && named(&app, "Language").is_none());
    assert_eq!(std::fs::read_to_string(dir.join("language")).unwrap(), "zh");

    // 跟随系统 follows the system as it changes, and a popover open then
    // changes with it.
    app.press("role:radio[跟随系统]").unwrap();
    until(&mut app, "English again", |a| named(a, "Leave").is_some());
    assert_eq!(chinese_shown(&app, &icon), Vec::<String>::new());
    app.press("id:tree >> role:button[Bob]").unwrap();
    until(&mut app, "Bob's popover", |a| {
        named(a, "Volume of Bob").is_some()
    });
    let zh = Locale::parse("zh-Hans-CN").unwrap();
    app.set_environment("the system speaks Chinese", |e| {
        e.locale = zh;
        e.locale_settings.languages = Languages::one(zh);
    })
    .unwrap();
    until(&mut app, "the system's Chinese", |a| {
        named(a, "离开").is_some()
    });
    assert!(named(&app, "Bob的音量").is_some(), "the popover in Chinese");
    app.press_key("escape").unwrap();

    // 中文 holds at the next start on an English system.
    app.press("role:radio[中文]").unwrap();
    until(&mut app, "the pick", |a| {
        named(a, "中文").and_then(|n| n.checked) == Some(Checked::True)
    });
    drop(app);
    let again = Config {
        server: None,
        ..crate::support::config(&dir, addr, key, None)
    };
    let mut app = start_speaking("en-US", again);
    let icon = Icon::watch(&mut app);
    until(&mut app, "Chinese at the next start", |a| {
        named(a, "大厅").is_some() && named(a, "离开").is_some()
    });
    app.press("id:add").unwrap();
    until(&mut app, "the card that adds a server", |a| {
        named(a, "加入").is_some()
    });

    // Back to English: no word built in Chinese stays.
    app.press("id:settings").unwrap();
    app.wait_id("role:tab[通用]");
    app.press("role:tab[通用]").unwrap();
    app.press("id:language >> role:radio[跟随系统]").unwrap();
    until(&mut app, "English at once", |a| {
        named(a, "Language").is_some() && icon.labels().iter().any(|l| l == "Quit Howl")
    });
    assert_eq!(chinese_shown(&app, &icon), Vec::<String>::new());
}
