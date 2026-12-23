//! Extensions through the client's public API against a real server: the
//! list every member sees, the link an admin makes, and the bot mark.

use howl_client::harness::Extension;
use howl_client::{Action, AdminChange, ChannelId, Denied, Scopes, UserId};
use howl_proto::{Command, ExtEvent, Keypair, Open, Wants};
use tokio::net::TcpStream;

use crate::common::{TestServer, User};

/// Every member sees the extensions; only an admin's link registers one,
/// and an admin's grant and removal reach everyone. The extension shows
/// as a bot once its grant lets it be seen.
#[test]
fn members_see_the_extensions_an_admin_manages() {
    let server = TestServer::start(&["Lobby"]);
    let key = server.key();
    let dirs: Vec<_> = (0..2).map(|_| tempfile::tempdir().unwrap()).collect();
    let mut ann = User::start(dirs[0].path(), "Ann", &[]);
    ann.act(server.add_with(server.admin));
    ann.act(Action::Connect(key));
    ann.until("Ann online", |u| u.online(key));
    let mut bob = User::start(dirs[1].path(), "Bob", &[&server]);
    bob.act(Action::Connect(key));
    bob.until("Bob online", |u| u.online(key));
    assert!(bob.room(key).unwrap().extensions);

    bob.act(Action::ListExtensions(key));
    bob.until("no extensions", |u| u.extensions == Some(Vec::new()));
    bob.act(Action::CreateExtensionLink {
        server: key,
        request: 1,
    });
    bob.until("a refusal", |u| {
        u.extension_links.get(&1) == Some(&Err(Denied::NotAdmin))
    });
    ann.act(Action::CreateExtensionLink {
        server: key,
        request: 2,
    });
    ann.until("a link", |u| u.extension_links.contains_key(&2));
    let link = ann.extension_links[&2].clone().unwrap();
    assert_eq!(
        (link.key, link.addr.clone()),
        (key, server.addr.to_string())
    );

    // An extension's runner registers with the link.
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let dice = Keypair::generate();
    let id = UserId(*dice.public());
    let _held = runtime.block_on(async {
        let stream = TcpStream::connect(server.addr).await.unwrap();
        let mut conn = howl_proto::connect(stream, &dice, &key.0).await.unwrap();
        let wants = Wants {
            api: 1,
            version: "1.0".into(),
            scopes: Scopes::PRESENCE | Scopes::CHAT_WRITE,
            about: String::new(),
            commands: Vec::new(),
        };
        let open = Open::Extension {
            name: "Dice".into(),
            avatar: None,
            link: link.token,
            wants,
        };
        conn.send(&open).await.unwrap();
        let welcome = conn.recv::<ExtEvent>().await.unwrap();
        assert!(matches!(welcome, ExtEvent::Welcome { .. }), "{welcome:?}");
        conn
    });
    bob.until("Dice waits for an admin", |u| {
        u.extensions.as_ref().is_some_and(|l| {
            l.len() == 1 && l[0].id == id && l[0].name == "Dice" && l[0].online && l[0].by.is_none()
        })
    });
    assert!(bob.member(key, id).is_none(), "not seen without a grant");

    let set = AdminChange::SetExtension {
        id,
        scopes: Scopes::PRESENCE,
        enabled: true,
        wants: Scopes::ALL,
        name: String::new(),
    };
    ann.act(Action::Admin {
        server: key,
        change: set,
    });
    let admin = ann.me();
    bob.until("Dice approved", |u| {
        u.extensions.as_ref().is_some_and(|l| {
            l.len() == 1 && l[0].grant == Scopes::PRESENCE && l[0].by == Some(admin)
        })
    });
    bob.until("Dice a bot in the room", |u| {
        u.member(key, id).is_some_and(|m| m.bot)
    });
    assert!(!bob.member(key, bob.me()).unwrap().bot);

    ann.act(Action::Admin {
        server: key,
        change: AdminChange::RemoveExtension(id),
    });
    bob.until("Dice gone", |u| {
        u.extensions == Some(Vec::new()) && u.member(key, id).is_none()
    });
}

/// A member who types a bot's command reaches that bot, which hears it
/// as its command, once the member's client knows the bot's commands.
#[test]
fn a_typed_command_reaches_its_bot() {
    let server = TestServer::start(&["Lobby"]);
    let key = server.key();
    let dir = tempfile::tempdir().unwrap();
    let mut ann = User::start(dir.path(), "Ann", &[]);
    ann.act(server.add_with(server.admin));
    ann.act(Action::Connect(key));
    ann.until("Ann online", |u| u.online(key));
    ann.act(Action::CreateExtensionLink {
        server: key,
        request: 1,
    });
    ann.until("a link", |u| u.extension_links.contains_key(&1));
    let link = ann.extension_links[&1].clone().unwrap();
    let wants = Wants {
        api: 1,
        version: "1.0".into(),
        scopes: Scopes::CHAT_COMMANDS | Scopes::CHAT_WRITE,
        about: "掷骰子".into(),
        commands: vec![Command {
            name: "roll".into(),
            args: "[NdM]".into(),
            about: "掷骰子，默认 1d6".into(),
        }],
    };
    let me = Keypair::generate();
    let id = UserId(*me.public());
    let dice = Extension::open_with(server.addr, key, me, link.token, "Dice", wants);
    ann.act(Action::Admin {
        server: key,
        change: AdminChange::SetExtension {
            id,
            scopes: Scopes::CHAT_COMMANDS,
            enabled: true,
            wants: Scopes::ALL,
            name: String::new(),
        },
    });
    ann.until("Dice hears its commands", |u| {
        u.extensions.as_ref().is_some_and(|l| {
            l.iter().any(|e| {
                e.id == id
                    && e.online
                    && e.grant.contains(Scopes::CHAT_COMMANDS)
                    && e.about == "掷骰子"
                    && e.commands.len() == 1
            })
        })
    });
    drop(
        ann.client
            .say(key, ChannelId(1), "/roll 2d20".into(), None, None),
    );
    let heard = dice.command();
    assert_eq!(heard, Some(("roll".into(), "/roll 2d20".into())));
}
