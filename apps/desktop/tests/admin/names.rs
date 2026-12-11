//! Two people of the same name: each shows the core's suffix after the
//! name, in the channel column and in their popover.

use crate::support::drive::{nodes, start, until};
use crate::support::{Peer, server};

#[test]
fn people_of_the_same_name_show_the_suffix() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let _a = Peer::join(&dirs.path().join("a"), addr, key, "小周", 0, false);
    let _b = Peer::join(&dirs.path().join("b"), addr, key, "小周", 0, false);
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(crate::support::invite(addr)),
    ));
    // The name before any mark, such as "，已闭麦".
    let names = |a: &nsh_testing::Headless| -> Vec<String> {
        let name = |n: String| n.split('，').next().unwrap_or_default().to_owned();
        nodes(a).into_iter().map(|n| name(n.name)).collect()
    };
    let suffixed = |name: &str| {
        name.strip_prefix("小周 #")
            .is_some_and(|t| t.len() == 4 && t.bytes().all(|b| b.is_ascii_hexdigit()))
    };
    until(&mut app, "two suffixed rows", |a| {
        names(a).iter().filter(|n| suffixed(n)).count() >= 2
    });
    assert!(
        !names(&app).iter().any(|n| n == "小周"),
        "no bare name while two share it"
    );

    // One person's popover names them whole: its title and its slider.
    app.press("id:tree >> role:button[/^小周 #/] >> nth=0")
        .unwrap();
    until(&mut app, "the popover", |a| {
        nodes(a).iter().any(|n| n.name.ends_with("的音量"))
    });
    let slider = nodes(&app).into_iter().find(|n| n.name.ends_with("的音量"));
    assert!(suffixed(slider.unwrap().name.trim_end_matches("的音量")));
    let tail = app.screen().layout("id:popover >> text:/^ ?#[0-9a-f]{4}$/");
    assert!(tail.unwrap().is_some(), "the title's suffix");
}
