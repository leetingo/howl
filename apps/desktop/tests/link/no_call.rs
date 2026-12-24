//! A server in view that holds no call, and that this run of the app has
//! not reached: its strip says so on the stage, where nothing else shows.

use crate::support::drive::{Driver, named, seconds_left, start, until};
use crate::support::{config, first_launch, invite, named_server, stoppable_server};
use howl_desktop::Invite;
use nsh_testing::Headless;

#[test]
fn a_server_down_since_the_start_says_so_while_the_call_is_elsewhere() {
    let (down, down_key, stop) = stoppable_server();
    let (up, up_key) = named_server("上海");
    let dirs = tempfile::tempdir().unwrap();
    let dir = dirs.path().join("me");
    let in_voice = |app: &mut Driver, server: &str| {
        let title = format!("{server}，服务器菜单");
        until(app, "in the voice of the server", |a: &Headless| {
            named(a, &title).is_some() && named(a, "离开语音").is_some()
        });
    };
    let mut app = start(config(&dir, down, down_key, Some(invite(down))));
    in_voice(&mut app, "杭州");
    app.press("id:add").unwrap();
    app.wait_id("id:address");
    let link = Invite {
        addr: up.to_string(),
        key: up_key,
        token: Some(invite(up)),
        channel: None,
    }
    .link();
    app.type_text("id:address", &link).unwrap();
    app.press("role:button[加入]").unwrap();
    in_voice(&mut app, "上海");
    drop(app);
    drop(stop);

    let mut app = start(first_launch(&dir));
    in_voice(&mut app, "上海");
    app.press("role:button[杭州]").unwrap();
    until(&mut app, "why 杭州 shows nothing, and the retry", |a| {
        let retry = "id:link-strip >> role:button[立即重试]";
        a.screen().count(retry).unwrap() == 1 && seconds_left(a).is_some()
    });
    assert_eq!(app.count("id:call"), 0, "the call bar stays with 上海");
}
