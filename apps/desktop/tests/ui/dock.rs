//! The dock's rules, as `src/dock.rs` lists them: its regions stand apart,
//! each large enough and with its one action, and nothing else on it takes
//! a press. `voice/keys.rs` has the keyboard's way through them.

use nsh_core::platform::Os;

use crate::support::drive::{Driver, WAIT, named, place, start_on, until};
use crate::support::{config, invite, server};

/// The least a pointer's target is, each way (WCAG 2.2, 2.5.8).
const LEAST: f32 = 24.0;

/// What each region that opens something opens in a call.
const OPENS: [(&str, &str); 3] = [
    ("id:dock-avatar", "id:menu"),
    ("id:bell", "id:inbox"),
    ("id:settings", "role:tab[语音]"),
];

/// The dock's regions in a call, and without one, where the avatar and the
/// name by it are one button.
const IN_CALL: [&str; 4] = ["id:dock-avatar", "id:dock-call", "id:bell", "id:settings"];
const OUT: [&str; 4] = ["id:dock-avatar", "id:me-name", "id:bell", "id:settings"];

fn in_call(os: Os, dir: &std::path::Path) -> Driver {
    let (addr, key) = server();
    let mut app = start_on(os, config(dir.join("me"), addr, key, Some(invite(addr))));
    until(&mut app, "the call and this user's status", |a| {
        named(a, "大厅，杭州").is_some() && named(a, "林舟，在线").is_some()
    });
    app
}

/// Ends the call, and with it the server's room: no server knows a status.
fn disconnect(app: &mut Driver) {
    app.press_menu("id:server", "断开连接");
    until(app, "the call over", |a| {
        named(a, "林舟，个人资料").is_some() && a.screen().count("id:dock-call").unwrap() == 0
    });
}

/// `regions` are all that takes a press on the dock, none meets another,
/// and each is large enough. What lies between and under them takes none.
fn stand_apart(app: &Driver, regions: &[&str]) {
    let screen = app.screen();
    let nodes = screen.layout_nodes();
    let takes = |id| screen.press_target(&format!("view:{id}")) == Ok(Some(id));
    let dock = screen.id("id:own").unwrap();
    let mut around = vec![dock];
    while let Some(n) = nodes.iter().find(|n| n.id == *around.last().unwrap()) {
        if n.parent == n.id {
            break;
        }
        around.push(n.parent);
    }
    assert!(
        !around.iter().any(|&id| takes(id)),
        "a press on the blank dock does something"
    );
    let mut pressed: Vec<_> = (nodes.iter())
        .filter(|n| {
            let mut at = n.parent;
            while at != dock {
                match nodes.iter().find(|p| p.id == at) {
                    Some(p) if p.parent != at => at = p.parent,
                    _ => return false,
                }
            }
            takes(n.id)
        })
        .map(|n| n.id)
        .collect();
    let mut wanted: Vec<_> = (regions.iter())
        .map(|r| screen.press_target(r).unwrap().expect(r))
        .collect();
    pressed.sort_unstable();
    wanted.sort_unstable();
    wanted.dedup();
    assert_eq!(pressed, wanted, "what takes a press on the dock");

    for (i, one) in regions.iter().enumerate() {
        let (x, y, w, h) = place(app, one);
        assert!(w >= LEAST && h >= LEAST, "{one} is {w} x {h}");
        for other in &regions[i + 1..] {
            let (x2, y2, w2, h2) = place(app, other);
            assert!(
                x + w <= x2 || x2 + w2 <= x || y + h <= y2 || y2 + h2 <= y,
                "{one} and {other} overlap"
            );
        }
    }
}

/// Presses `region`, which opens `opens` and nothing else, and closes it.
fn opens(app: &mut Driver, region: &str, opens: &str) {
    app.press(region).unwrap();
    app.wait_id(opens);
    let all = OPENS.map(|(_, opens)| opens);
    for other in all.into_iter().filter(|o| *o != opens) {
        assert_eq!(app.count(other), 0, "{region} opened {other} too");
    }
    if opens.starts_with("role:tab") {
        app.press_window_close("settings").unwrap();
    } else {
        app.press_key("escape").unwrap();
    }
    app.wait_for_gone(opens, WAIT).unwrap();
}

#[test]
fn each_region_of_the_dock_has_its_one_action() {
    for os in [Os::MacOs, Os::Windows] {
        let dirs = tempfile::tempdir().unwrap();
        let mut app = in_call(os, dirs.path());
        stand_apart(&app, &IN_CALL);
        // The avatar, the keys and the text's two lines.
        let places = |a: &Driver, text: &str, lines: [&str; 2]| {
            let ends = ["id:dock-avatar", "id:bell", "id:settings"].map(|part| place(a, part));
            let lines = lines.map(|line| place(a, &format!("{text} >> text:{line}")).1);
            (ends, place(a, text), lines)
        };
        let in_call = places(&app, "id:dock-call", ["大厅", "杭州"]);
        for (region, what) in OPENS {
            opens(&mut app, region, what);
        }

        // The call is the current item while it is in view, and the way back
        // to it while it is not.
        let selected = |a: &Driver| named(a, "大厅，杭州").unwrap().selected;
        assert!(selected(&app));
        assert!(!lights(&mut app, "id:dock-call"));
        app.press("id:dock-call").unwrap();
        app.settle();
        assert_eq!(app.count("id:call"), 1);
        app.press("id:add").unwrap();
        app.wait_for_gone("id:call", WAIT).unwrap();
        stand_apart(&app, &IN_CALL);
        assert!(!selected(&app));
        assert!(lights(&mut app, "id:dock-call"));
        assert!(!lights(&mut app, "id:dock-avatar"), "it is another region");
        app.press("id:dock-call").unwrap();
        app.wait_id("id:call");

        // Without a call this user's name and status stand there, on the same
        // lines, and do what the avatar does.
        app.press("role:button[离开语音]").unwrap();
        app.wait_id("id:me-name");
        app.settle();
        stand_apart(&app, &OUT);
        assert_eq!(places(&app, "id:me-name", ["林舟", "在线"]), in_call);
        for part in ["id:dock-avatar", "id:me-name"] {
            assert!(lights(&mut app, part), "{part}");
            opens(&mut app, part, "id:menu");
        }

        // Where no server knows a status there is the name alone.
        disconnect(&mut app);
        stand_apart(&app, &OUT);
        assert_eq!(app.count("id:me-name >> text:在线"), 0);
        for part in ["id:dock-avatar", "id:me-name"] {
            app.press(part).unwrap();
            app.wait_id("role:header[个人资料]");
            app.press_window_close("settings").unwrap();
            app.wait_for_gone("role:header[个人资料]", WAIT).unwrap();
        }
    }
}

/// Whether the pointer on `region` lights the text.
fn lights(app: &mut Driver, region: &str) -> bool {
    let fill = |a: &Driver| {
        let style = a.screen().view_style("id:dock-light").unwrap();
        style.expect("the light").background_color
    };
    app.hover("id:stage").unwrap();
    app.settle();
    let dark = fill(app);
    app.hover(region).unwrap();
    app.settle();
    fill(app) != dark
}

/// ⌘, on the Mac and Ctrl+, on Windows, also from the message field.
#[test]
fn the_shortcut_opens_the_settings() {
    for (os, keys) in [(Os::MacOs, "cmd+,"), (Os::Windows, "ctrl+,")] {
        let dirs = tempfile::tempdir().unwrap();
        let mut app = in_call(os, dirs.path());
        app.open_chat();
        app.type_text("id:message", "左").unwrap();
        app.press_key(keys).unwrap();
        app.wait_id("role:tab[语音]");
        assert_eq!(app.screen().input_text("id:message").unwrap(), Some("左"));
    }
}
