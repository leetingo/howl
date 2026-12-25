//! `/` at the start of the message field lists the commands of the bots
//! that hear them, and a pick sends the message to the bot picked, even
//! when two bots declare the name. The command shows as a chip. The
//! headless driver hovers views, not spans, so the chip's tooltip goes
//! untested here.

use howl_client::harness::{Extension, Wants};
use howl_client::{Command, Scopes};
use howl_server::Keypair;
use nsh_core::prelude::AccessibilityRole;
use nsh_testing::Headless;

use crate::support::drive::{message_row, named, open_chat, start, until};
use crate::support::members_only_server_linking;

/// The rows of the list, in its order, each with whether it is
/// highlighted.
fn listed(app: &Headless) -> Vec<(String, bool)> {
    let root = app
        .screen()
        .accessibility(Some("id:commands"))
        .ok()
        .flatten();
    let mut stack: Vec<_> = root.into_iter().collect();
    let mut out = Vec::new();
    while let Some(n) = stack.pop() {
        if n.role == Some(AccessibilityRole::Button) {
            out.push((n.name.clone(), n.selected));
        }
        stack.extend(n.children.into_iter().rev());
    }
    out
}

fn names(app: &Headless) -> Vec<String> {
    listed(app).into_iter().map(|(n, _)| n).collect()
}

fn on(app: &Headless) -> Option<String> {
    listed(app).into_iter().find(|(_, on)| *on).map(|(n, _)| n)
}

fn shown(app: &Headless) -> usize {
    app.screen().count("id:commands").unwrap()
}

fn field(app: &Headless) -> String {
    let text = app.screen().input_text("id:message").unwrap();
    text.unwrap_or_default().to_owned()
}

/// The message shows and its draft left the field, which would lead the
/// next one typed.
fn went(app: &Headless, text: &str) -> bool {
    message_row(app, text).is_some() && field(app).is_empty()
}

/// A bot that shows in the tree, hears its commands and says, and
/// declares `commands`.
fn wants(commands: &[(&str, &str, &str)]) -> Wants {
    let commands = (commands.iter())
        .map(|(name, args, about)| Command {
            name: (*name).into(),
            args: (*args).into(),
            about: (*about).into(),
        })
        .collect();
    Wants {
        api: 1,
        version: "1.0".into(),
        scopes: SCOPES,
        about: String::new(),
        commands,
    }
}

const SCOPES: Scopes = Scopes(Scopes::PRESENCE.0 | Scopes::CHAT_COMMANDS.0 | Scopes::CHAT_WRITE.0);

/// Drives `flows::COMMAND_LIST`.
#[test]
fn slash_lists_the_bots_commands_and_a_pick_reaches_that_bot() {
    crate::support::drives(&[howl_ui::flows::COMMAND_LIST]);
    let (dice_keys, coin_keys) = (Keypair::generate(), Keypair::generate());
    let granted = vec![
        (*dice_keys.public(), "Dice", SCOPES),
        (*coin_keys.public(), "Coin", SCOPES),
    ];
    let (addr, key, admin, _, _) = members_only_server_linking(0, granted, 0);
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(admin),
    ));
    let roll = ("roll", "[NdM]", "掷骰子，默认 1d6");
    let dice = Extension::open_with(addr, key, dice_keys, None, "Dice", wants(&[roll]));
    open_chat(&mut app);
    until(&mut app, "Dice in", |a| named(a, "Dice，机器人").is_some());

    // One bot's command: the list, then a pick and a send.
    app.type_text("id:message", "/").unwrap();
    until(&mut app, "the list", |a| shown(a) == 1);
    assert_eq!(names(&app), ["/roll [NdM]，掷骰子，默认 1d6，Dice"]);
    app.type_text("id:message", "x").unwrap();
    until(&mut app, "no command starts so", |a| shown(a) == 0);
    app.press_key("backspace").unwrap();
    app.type_text("id:message", "ro").unwrap();
    until(&mut app, "/ro finds it", |a| names(a).len() == 1);
    app.press_key("escape").unwrap();
    until(&mut app, "closed by Escape", |a| shown(a) == 0);
    app.type_text("id:message", "l").unwrap();
    until(&mut app, "open again", |a| shown(a) == 1);
    app.press_key("enter").unwrap();
    until(&mut app, "the command written", |a| field(a) == "/roll ");
    assert_eq!(shown(&app), 0, "the list goes");
    assert!(message_row(&app, "/roll").is_none(), "nothing sent");
    app.type_text("id:message", "2d20").unwrap();
    app.press_key("enter").unwrap();
    until(&mut app, "the message sent", |a| went(a, "/roll 2d20"));
    assert_eq!(dice.command(), Some(("roll".into(), "/roll 2d20".into())));

    // The chip, bold on its fill.
    let chip = app.screen().span_style("id:command").unwrap();
    let args = app.screen().span_style("text: 2d20").unwrap();
    assert!(chip.font_weight > args.font_weight, "bold");
    assert!(
        chip.background.is_some() && args.background.is_none(),
        "on a fill"
    );
    // Typed whole, the name of one bot's command goes to it as well.
    app.type_text("id:message", "/roll").unwrap();
    until(&mut app, "the list for the name", |a| shown(a) == 1);
    app.press_key("escape").unwrap();
    until(&mut app, "closed", |a| shown(a) == 0);
    app.press_key("enter").unwrap();
    until(&mut app, "sent", |a| went(a, "/roll"));
    assert_eq!(dice.command(), Some(("roll".into(), "/roll".into())));

    // Two bots declare `roll`: a row each, and the pick decides.
    let coin = Extension::open_with(
        addr,
        key,
        coin_keys,
        None,
        "Coin",
        wants(&[("roll", "", "抛硬币"), ("flip", "", "")]),
    );
    until(&mut app, "Coin in", |a| named(a, "Coin，机器人").is_some());
    app.type_text("id:message", "/r").unwrap();
    until(&mut app, "both", |a| {
        names(a) == ["/roll，抛硬币，Coin", "/roll [NdM]，掷骰子，默认 1d6，Dice"]
    });
    assert_eq!(on(&app).as_deref(), Some("/roll，抛硬币，Coin"));
    app.press_key("down").unwrap();
    until(&mut app, "Down moves it", |a| {
        on(a).as_deref() == Some("/roll [NdM]，掷骰子，默认 1d6，Dice")
    });
    app.press_key("tab").unwrap();
    until(&mut app, "Dice's written", |a| field(a) == "/roll ");
    app.type_text("id:message", "3d6").unwrap();
    app.press_key("enter").unwrap();
    until(&mut app, "sent to Dice", |a| went(a, "/roll 3d6"));
    assert_eq!(dice.command(), Some(("roll".into(), "/roll 3d6".into())));

    // Typed whole with no pick, the name two bots declare keeps the list
    // open: Return picks, and the next Return sends.
    app.type_text("id:message", "/roll 1d4").unwrap();
    until(&mut app, "the list stays", |a| names(a).len() == 2);
    // Escape closes it, and Return sends nothing: the list opens again.
    app.press_key("escape").unwrap();
    until(&mut app, "closed", |a| shown(a) == 0);
    app.press_key("enter").unwrap();
    until(&mut app, "the list again, the draft kept", |a| {
        names(a).len() == 2 && field(a) == "/roll 1d4"
    });
    app.press("id:commands >> role:button[/roll，抛硬币，Coin]")
        .unwrap();
    until(&mut app, "Coin's, the arguments kept", |a| {
        field(a) == "/roll 1d4" && shown(a) == 0
    });
    app.press_key("enter").unwrap();
    until(&mut app, "sent to Coin", |a| went(a, "/roll 1d4"));
    assert_eq!(coin.command(), Some(("roll".into(), "/roll 1d4".into())));

    // An `@` in the arguments of a command that waits for a pick: the @
    // list takes the place of the / list, which comes back after it.
    app.type_text("id:message", "/roll ").unwrap();
    until(&mut app, "the list waits", |a| names(a).len() == 2);
    app.type_text("id:message", "@").unwrap();
    until(&mut app, "the @ list", |a| {
        a.screen().count("id:mentions").unwrap() == 1
    });
    assert_eq!(shown(&app), 0, "one list at a time");
    // Escape closes the @ list alone.
    app.press_key("escape").unwrap();
    until(&mut app, "the / list after Escape", |a| names(a).len() == 2);
    app.press_key("backspace").unwrap();
    app.type_text("id:message", "@").unwrap();
    until(&mut app, "the @ list again", |a| shown(a) == 0);
    app.press_key("enter").unwrap();
    until(&mut app, "the mention, and the / list again", |a| {
        field(a) == "/roll @Coin " && names(a).len() == 2
    });
}
