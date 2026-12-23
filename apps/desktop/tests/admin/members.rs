//! Admin management flows on desktop: admin badge, invite copy with token,
//! person popover admin grant, server settings rename, member list admin
//! revoke, an offline member's last seen, and member removal.

use crate::support::drive::{WAIT, named, nodes, open_chat, place, start, until};
use crate::support::{Peer, members_only_server, members_only_server_with};
use howl_desktop::Invite;
use nsh_testing::{DialogAnswer, Headless};

/// ⋯ on Bob's row of 成员.
const BOB: &str = "Bob，更多";

/// What the menu of the key named `more` holds; it stays open.
fn actions(app: &mut Headless, more: &str) -> Vec<String> {
    app.press(&format!("role:button[{more}]")).unwrap();
    let items = app.menu().expect("the row's menu");
    items.into_iter().map(|e| e.label).collect()
}

/// Drives `flows::ADMIN_MANAGE`.
#[test]
fn admin_copies_invite_manages_members_and_updates_server_settings() {
    crate::support::drives(&[howl_ui::flows::ADMIN_MANAGE]);
    let (addr, key, admin_token, mut invites) = members_only_server_with(1);
    let dirs = tempfile::tempdir().unwrap();

    let mut app = start(crate::support::config(
        dirs.path().join("admin"),
        addr,
        key,
        Some(admin_token),
    ));
    app.answer_dialogs_myself();
    until(&mut app, "admin online with badge", |a| {
        named(a, "离开语音").is_some() && named(a, "林舟（你），管理员").is_some()
    });

    // The invite key copies a real tokenized invite link and shows confirmation notice.
    app.press("id:invite").unwrap();
    until(&mut app, "tokenized invite copied with notice", |a| {
        a.screen()
            .clipboard()
            .and_then(Invite::parse)
            .is_some_and(|i| i.key == key && i.token.is_some())
            && a.screen().texts().contains(&"已复制邀请链接")
    });
    until(&mut app, "the notice goes after its while", |a| {
        !a.screen().texts().contains(&"已复制邀请链接")
    });
    let invite = Invite::parse(app.screen().clipboard().unwrap()).unwrap();

    // Server settings opens on 概览, and 成员 offers the sole admin no
    // step down: the room says the server keeps its last admin.
    app.press("id:server").unwrap();
    app.choose_menu_item("服务器设置…").unwrap();
    app.wait_id("id:server-name");
    assert!(
        app.window_ids()
            .unwrap()
            .contains(&"server-settings".to_owned())
    );
    app.press("role:tab[成员]").unwrap();
    until(&mut app, "the member list", |a| {
        a.screen().texts().contains(&"林舟（你）")
    });
    assert!(named(&app, "取消管理员").is_none(), "the last admin stays");

    // Bob joins using that copied invite link.
    let _bob = Peer::join_with_invite(
        &dirs.path().join("bob"),
        addr,
        key,
        "Bob",
        0,
        false,
        invite.token,
    );
    until(&mut app, "Bob online", |a| named(a, "Bob").is_some());

    // Admin opens Bob's popover and grants admin.
    app.press("label:Bob >> nth=0").unwrap();
    app.wait_for_within("id:popover >> role:button[设为管理员]", WAIT)
        .unwrap();
    app.press("id:popover >> role:button[设为管理员]").unwrap();
    until(&mut app, "Bob becomes admin", |a| {
        named(a, "Bob，管理员").is_some()
    });

    // A removal chosen in a person's popover closes it, and the question,
    // confirmed, removes them.
    // Dan comes in with the same member link.
    let _dan = Peer::join_with_invite(
        &dirs.path().join("dan"),
        addr,
        key,
        "Dan",
        0,
        false,
        invite.token,
    );
    until(&mut app, "Dan online", |a| named(a, "Dan").is_some());
    open_chat(&mut app);
    app.press("label:Dan >> nth=0").unwrap();
    app.wait_for_within("id:popover >> role:button[移出服务器]", WAIT)
        .unwrap();
    app.press("id:popover >> role:button[移出服务器]").unwrap();
    until(&mut app, "the question on Dan", |a| {
        a.pending_dialog().is_some() && a.screen().count("id:popover").unwrap() == 0
    });
    app.answer_dialog(DialogAnswer::Press("移出服务器".into()))
        .unwrap();
    // The room hears why Dan left.
    until(&mut app, "Dan removed", |a| {
        named(a, "Dan").is_none() && named(a, "Dan 被移出了服务器").is_some()
    });

    // Rename server to 西湖.
    app.press("role:tab[概览]").unwrap();
    app.clear("id:server-name").unwrap();
    app.type_text("id:server-name", "西湖").unwrap();
    app.submit("id:server-name").unwrap();
    until(&mut app, "server renamed", |a| {
        a.screen().texts().contains(&"西湖")
    });

    // A channel's voice quality and the relay's bitrate go to the server,
    // which sends them back to every member.
    app.press("role:tab[频道]").unwrap();
    // A rule between rows, none over the first.
    app.wait_id("id:voice-quality-1");
    let rules = app.screen().count("id:channel-rule").unwrap();
    assert_eq!(rules, crate::support::CHANNELS.len() - 1);
    let (_, rule_y, _, _) = place(&app, "id:channel-rule >> nth=0");
    let (_, first_y, _, _) = place(&app, "id:voice-quality-1");
    assert!(
        rule_y > first_y,
        "the first rule is under the first channel"
    );
    app.press("id:voice-quality-1").unwrap();
    app.choose_menu_item("最高").unwrap();
    until(&mut app, "the first channel's voice at its highest", |a| {
        a.screen().texts().contains(&"音质：最高")
    });
    app.press("role:tab[概览]").unwrap();
    app.press("id:relay-limit").unwrap();
    app.choose_menu_item("8 Mbps（1080p）").unwrap();
    until(&mut app, "the relay at 8 Mbps", |a| {
        a.screen().texts().contains(&"8 Mbps")
    });

    // A member gone offline says when they were last online.
    let cy = Peer::join_with_invite(
        &dirs.path().join("cy"),
        addr,
        key,
        "Cy",
        0,
        false,
        invites.pop(),
    );
    until(&mut app, "Cy online", |a| named(a, "Cy").is_some());
    drop(cy);
    until(&mut app, "Cy offline", |a| named(a, "Cy").is_none());

    // Revoke Bob's admin from the server settings member list ("Bob" sorts before "林舟").
    app.press("role:tab[成员]").unwrap();
    until(&mut app, "Cy last seen today", |a| {
        (nodes(a).iter()).any(|n| n.name.starts_with("Cy，最后在线：今天 "))
    });
    until(&mut app, "member list has Bob as admin", |a| {
        a.screen().texts().contains(&"Bob") && named(a, BOB).is_some()
    });
    assert_eq!(
        actions(&mut app, BOB),
        ["取消管理员", "禁麦", "移出通话", "移出服务器", "封禁…"]
    );
    app.choose_menu_item("取消管理员").unwrap();
    until(
        &mut app,
        "Bob demoted live without extra list_members",
        |a| named(a, "Bob，管理员").is_none() && named(a, "Bob").is_some(),
    );

    // Removing Bob asks for confirmation first; cancel keeps Bob, confirm removes Bob.
    assert_eq!(actions(&mut app, BOB)[0], "设为管理员");
    app.choose_menu_item("移出服务器").unwrap();
    until(&mut app, "remove confirmation dialog shown", |a| {
        a.pending_dialog().is_some()
    });
    app.answer_dialog(DialogAnswer::Press("取消".into()))
        .unwrap();
    assert!(named(&app, "Bob").is_some());

    app.press_menu(&format!("role:button[{BOB}]"), "移出服务器");
    until(&mut app, "remove confirmation dialog shown again", |a| {
        a.pending_dialog().is_some()
    });
    app.answer_dialog(DialogAnswer::Press("移出服务器".into()))
        .unwrap();
    until(&mut app, "Bob removed live", |a| {
        named(a, "Bob，管理员").is_none() && named(a, "Bob").is_none()
    });

    // Switching away while server settings is open closes the dialog.
    assert!(
        app.window_ids()
            .unwrap()
            .contains(&"server-settings".to_owned())
    );
    app.press("id:add").unwrap();
    until(&mut app, "server settings closed on switch", |a| {
        a.screen().layout("id:server-name").unwrap().is_none()
    });
    assert!(
        !app.window_ids()
            .unwrap()
            .contains(&"server-settings".to_owned())
    );

    // Join a second server, copy an admin invite so Cy joins as second admin,
    // then demote self -> server settings dialog closes automatically.
    let (addr2, key2, token2) = members_only_server();
    let link2 = Invite {
        addr: addr2.to_string(),
        key: key2,
        token: Some(token2),
        channel: None,
    }
    .link();
    app.type_text("id:address", &link2).unwrap();
    app.press("role:button[加入]").unwrap();
    // No admin named server 2 yet, so it goes by its host.
    let host2 = addr2.ip().to_string();
    until(&mut app, "server 2 online as admin", |a| {
        a.screen().texts().contains(&host2.as_str()) && named(a, "林舟（你），管理员").is_some()
    });

    app.press("id:server").unwrap();
    app.choose_menu_item("复制管理员邀请链接").unwrap();
    until(&mut app, "admin invite copied", |a| {
        a.screen()
            .clipboard()
            .and_then(Invite::parse)
            .is_some_and(|i| i.key == key2 && i.token.is_some())
    });
    let admin_link = Invite::parse(app.screen().clipboard().unwrap()).unwrap();
    let _cy = Peer::join_with_invite(
        &dirs.path().join("cy"),
        addr2,
        key2,
        "Cy",
        0,
        false,
        admin_link.token,
    );
    until(&mut app, "Cy joined as admin", |a| {
        named(a, "Cy，管理员").is_some()
    });

    app.press("id:server").unwrap();
    app.choose_menu_item("服务器设置…").unwrap();
    app.wait_id("id:server-name");
    app.press("role:tab[成员]").unwrap();
    let own = "林舟（你），更多";
    app.wait_id(&format!("role:button[{own}]"));
    assert_eq!(actions(&mut app, own), ["取消管理员"]);
    app.choose_menu_item("取消管理员").unwrap();
    until(&mut app, "self demotion leaves only the member list", |a| {
        named(a, "林舟（你），管理员").is_none()
            && a.screen().layout("id:server-name").unwrap().is_none()
            && named(a, "林舟（你），在线").is_some()
    });
    assert!(
        app.window_ids()
            .unwrap()
            .contains(&"server-settings".to_owned())
    );
    let more = nodes(&app).iter().any(|n| n.name.ends_with("，更多"));
    assert!(!more, "no row has an action, so none has ⋯");
}
