//! Joining a closed (members-only) server: uninvited refusal copy, invalid
//! invite refusal copy, pasting a real invite link to join, seeing the
//! admin mark, opening a link that no longer works as a member, and seeing the removed refusal copy after being removed.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::support::drive::{WAIT, named, start, until};
use crate::support::members_only_server;
use howl_client::{Action, AdminChange, Client, Invite as CoreInvite, Token, Update, UserId};
use howl_desktop::Invite;

/// Drives `flows::INVITE_JOIN`.
#[test]
fn invite_join_refusals_and_removal_copy() {
    crate::support::drives(&[howl_ui::flows::INVITE_JOIN]);
    let (addr, key, admin_token) = members_only_server();
    let dirs = tempfile::tempdir().unwrap();

    // Start an admin peer to issue an invite link and later remove the desktop user.
    let (tx, rx) = std::sync::mpsc::channel::<CoreInvite>();
    let seen_users: Arc<Mutex<Vec<(UserId, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let users_sink = seen_users.clone();
    let admin = Client::start(
        &dirs.path().join("admin"),
        Box::new(()),
        Arc::new(()),
        move |blocks| {
            for b in blocks {
                match b {
                    Update::Invite {
                        invite: Ok(invite), ..
                    } => {
                        let _ = tx.send(invite);
                    }
                    Update::Servers(all) => {
                        if let Some(room) = all
                            .iter()
                            .find(|s| s.key == key)
                            .and_then(|s| s.room.as_ref())
                        {
                            *users_sink.lock().unwrap() = room
                                .members
                                .iter()
                                .map(|m| (m.id, m.name.clone()))
                                .collect();
                        }
                    }
                    _ => {}
                }
            }
        },
    )
    .unwrap();
    admin.act(Action::SetName("阿岚".into()));
    admin.act(Action::AddServer {
        key,
        addr: addr.to_string(),
        invite: Some(admin_token),
        channel: None,
    });
    admin.act(Action::Connect(key));
    admin.act(Action::SetActive(key));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while seen_users.lock().unwrap().is_empty() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    admin.act(Action::CreateInvite {
        server: key,
        days: 7,
        admin: false,
        request: 0,
    });
    let member_invite = rx.recv_timeout(Duration::from_secs(10)).unwrap();

    // Desktop user starts without an invite -> refused with NotMember copy and paste box.
    let mut app = start(crate::support::config(
        dirs.path().join("bob"),
        addr,
        key,
        None,
    ));
    until(&mut app, "not-member refusal and invite box", |a| {
        a.screen().texts().contains(&"此服务器仅限受邀加入")
            && a.screen().layout("id:invite").unwrap().is_some()
    });

    // Pasting another server's invite link on A's refusal card is rejected
    // cleanly. Neither server let this user in, so each goes by its host.
    let host = addr.ip().to_string();
    let wrong_server = Invite {
        addr: "shanghai.example:7878".into(),
        key: howl_client::ServerKey([0xBB; 32]),
        token: Some(Token([0x44; 16])),
        channel: None,
    };
    app.type_text("id:invite", &wrong_server.link()).unwrap();
    app.press("role:button[加入]").unwrap();
    until(&mut app, "wrong-server link error", |a| {
        a.screen().texts().contains(&"此邀请链接属于其他服务器")
            && named(a, &host).is_some()
            && !a.screen().texts().contains(&"shanghai.example")
    });

    // Pasting an unknown/expired invite link -> refused with BadInvite copy.
    let bogus = Invite {
        addr: addr.to_string(),
        key,
        token: Some(Token([0x55; 16])),
        channel: None,
    };
    app.clear("id:invite").unwrap();
    app.type_text("id:invite", &bogus.link()).unwrap();
    app.press("role:button[加入]").unwrap();
    until(&mut app, "bad-invite refusal", |a| {
        a.screen().texts().contains(&"邀请链接无效或已过期")
    });

    // Pasting the valid invite link -> joins the room and sees 阿岚 marked as admin.
    app.clear("id:invite").unwrap();
    app.type_text("id:invite", &member_invite.link()).unwrap();
    app.press("role:button[加入]").unwrap();
    until(&mut app, "joined room and sees admin mark", |a| {
        named(a, "离开语音").is_some() && named(a, "阿岚，管理员").is_some()
    });
    assert!(app.screen().texts().contains(&"管理员"));

    // A member who opens a link that no longer works stays in and hears so.
    app.open_with_url(&bogus.link()).unwrap();
    until(&mut app, "the dead link in the card", |a| {
        a.screen().input_text("id:address").unwrap() == Some(bogus.link().as_str())
    });
    app.press("role:button[加入]").unwrap();
    until(&mut app, "the word that the link is gone", |a| {
        named(a, "邀请链接已失效，成员身份不变").is_some()
    });
    assert!(named(&app, "离开语音").is_some());

    // Non-admin does not see 服务器设置… in the server menu.
    app.press("id:server").unwrap();
    assert!(app.choose_menu_item("服务器设置…").is_err());

    // Admin removes 林舟 -> 林舟 immediately drops out and sees Removed copy.
    let bob_id = seen_users
        .lock()
        .unwrap()
        .iter()
        .find(|(_, n)| n == "林舟")
        .map(|(id, _)| *id)
        .expect("林舟 online");
    admin.act(Action::Admin {
        server: key,
        change: AdminChange::Remove(bob_id),
    });
    app.wait_for_within("text:你已被移出此服务器", WAIT)
        .unwrap();
    assert!(app.screen().layout("id:invite").unwrap().is_some());
}
