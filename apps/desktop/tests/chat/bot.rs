//! A bot, which the server marks: 机器人 after its name in the tree's
//! group of bots, after the people, and on its messages, which keep it
//! and open its card after it goes; its coming and going shows no notice.

use howl_client::Scopes;
use howl_client::harness::Extension;
use howl_server::Keypair;
use nsh_testing::Headless;

use crate::support::drive::{message_row, named, open_chat, start, until};
use crate::support::{Peer, id_of, members_only_server_granting};

/// Drives `flows::BOT_MARK`.
#[test]
fn a_bot_shows_its_mark_in_its_group_and_on_its_messages() {
    crate::support::drives(&[howl_ui::flows::BOT_MARK]);
    let keys = Keypair::generate();
    let scopes = Scopes(Scopes::PRESENCE.0 | Scopes::CHAT_WRITE.0);
    let (addr, key, admin, invites) =
        members_only_server_granting(1, Some((*keys.public(), "Dice", scopes)));
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(admin),
    ));
    until(&mut app, "the room", |a| named(a, "离开语音").is_some());
    // Eve's name sorts after Dice's, so only the mark puts Dice last.
    let _eve = Peer::join_with_invite(
        &dirs.path().join("eve"),
        addr,
        key,
        "Eve",
        0,
        false,
        Some(invites[0]),
    );
    until(&mut app, "Eve in", |a| named(a, "Eve").is_some());
    open_chat(&mut app);
    let group = |a: &Headless| a.screen().count("id:bots").unwrap();
    assert_eq!(group(&app), 0, "no bot, no group");

    let dice = Extension::open(addr, key, keys, None, "Dice", scopes);
    until(&mut app, "Dice in the bots' group with its mark", |a| {
        a.screen()
            .count("id:bots >> role:button[Dice，机器人]")
            .unwrap()
            == 1
    });
    assert_eq!(
        (app.screen().count("id:tree >> role:button[Dice，机器人]")).unwrap(),
        1,
        "in no channel too"
    );
    let texts = app.screen().texts();
    let at = |t: &str| texts.iter().position(|s| *s == t).unwrap();
    assert!(
        at("Eve") < at("Dice") && at("林舟") < at("Dice"),
        "after the people"
    );

    // The message comes after Dice's coming, which showed no notice.
    dice.say(id_of(0), "掷出 4");
    until(&mut app, "Dice's message", |a| {
        message_row(a, "掷出 4").is_some()
    });
    let said = message_row(&app, "掷出 4").unwrap();
    assert!(said.starts_with("Dice 机器人 "), "{said}");
    assert!(named(&app, "Dice 进入了频道").is_none(), "no notice");
    // In its group and on its message, the tag follows its name; the
    // stage gives a bot that only chats no card.
    let texts = app.screen().texts();
    let tags = (texts.iter().enumerate())
        .filter(|(_, t)| **t == "Dice")
        .map(|(i, _)| texts[i + 1..].iter().find(|t| !t.is_empty()))
        .collect::<Vec<_>>();
    assert_eq!(tags, [Some(&"机器人"); 2], "{texts:?}");

    drop(dice);
    until(&mut app, "Dice and its group gone", |a| group(a) == 0);
    assert!(named(&app, "Dice 离开了频道").is_none(), "no notice");
    let said = message_row(&app, "掷出 4").unwrap();
    assert!(said.starts_with("Dice 机器人 "), "the mark stays: {said}");
    app.press("id:bot-author").unwrap();
    until(&mut app, "its card, from its avatar on the message", |a| {
        a.screen()
            .count("id:bot-card >> role:header[Dice，机器人，离线，]")
            .unwrap()
            == 1
    });
}
