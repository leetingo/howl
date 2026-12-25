//! A server the core reconnects at start, while the user never chose one
//! for the microphone: its room shows with 加入 and no call, and the
//! microphone goes nowhere until 加入.

use std::sync::Arc;

use crate::support::drive::{named, start, until};
use crate::support::server;
use howl_client::{Action, Client};

#[test]
fn a_start_picks_no_server_for_the_microphone() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let dir = dirs.path().join("me");
    {
        let client = Client::start(&dir, Box::new(()), Arc::new(()), |_| {}).unwrap();
        client.act(Action::SetName("林舟".into()));
        client.act(Action::AddServer {
            key,
            addr: addr.to_string(),
            invite: Some(crate::support::invite(addr)),
            channel: None,
        });
        client.act(Action::Connect(key));
    }
    let mut app = start(crate::support::first_launch(dir));
    until(&mut app, "杭州's room", |a| {
        a.screen().layout("id:join").unwrap().is_some()
    });
    until(&mut app, "this user's row", |a| {
        named(a, "林舟（你），已闭麦").is_some()
    });
    app.wait(std::time::Duration::from_millis(300)).unwrap();
    assert!(named(&app, "林舟（你），已闭麦").is_some(), "still nowhere");
    assert!(named(&app, "离开语音").is_none(), "no call");
    assert!(app.screen().layout("id:dock-call").unwrap().is_none());

    app.press("id:join").unwrap();
    until(&mut app, "the call in 杭州", |a| {
        named(a, "离开语音").is_some() && named(a, "林舟（你）").is_some()
    });
}
