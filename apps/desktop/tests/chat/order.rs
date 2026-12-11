//! People show by name in the channel tree, and in the same order on the
//! stage, whatever order the server lists them in, and the same order
//! holds after the link comes back.

use crate::support::drive::{named, start, until};
use crate::support::{Peer, Pipe, invite, server};

/// The names in `list`, top to bottom, then left to right.
fn order(app: &nsh_testing::Headless, list: &str, names: &[&str]) -> Vec<String> {
    let mut at: Vec<((f32, f32), String)> = (names.iter())
        .filter_map(|n| {
            let l = app
                .screen()
                .layout(&format!("id:{list} >> text:{n}"))
                .ok()??;
            let at = l.bounds.origin;
            Some(((at.y.0, at.x.0), (*n).to_owned()))
        })
        .collect();
    at.sort_by(|a, b| a.0.0.total_cmp(&b.0.0).then(a.0.1.total_cmp(&b.0.1)));
    at.into_iter().map(|(_, n)| n).collect()
}

#[test]
fn people_show_by_name_before_and_after_a_reconnect() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    // Joined in an order that is not by name.
    let _peers = ["苏苏", "阿岚", "Kai", "老许", "bob"]
        .map(|name| Peer::join(&dirs.path().join(name), addr, key, name, 0, false));
    let pipe = Pipe::to(addr);
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        pipe.addr,
        key,
        Some(invite(addr)),
    ));
    // This user's row shows its name and （你） as two texts. Chinese
    // names go by their pinyin, among the Latin ones.
    let names = ["阿岚", "bob", "Kai", "老许", "林舟", "苏苏"];
    let shown = |a: &nsh_testing::Headless| {
        let by_name = names.map(str::to_owned);
        order(a, "tree", &names) == by_name && order(a, "people", &names) == by_name
    };
    until(&mut app, "everyone by name", shown);

    // The server lists everyone again on the new link, in its own order;
    // every frame until well after it shows them by name.
    let links = pipe.accepted();
    let cut = std::time::Instant::now();
    pipe.cut(false);
    while cut.elapsed() < std::time::Duration::from_millis(1500) {
        app.wait(std::time::Duration::from_millis(10)).unwrap();
        assert!(shown(&app), "reordered {:?} after the cut", cut.elapsed());
    }
    assert!(pipe.accepted() > links, "the link came back");
    assert!(named(&app, "已连接，大厅 / 杭州").is_some());
}
