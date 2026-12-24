//! Extensions seen from their own links and from members' sessions.

use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use crate::common::{Bot, Session, held, id, open, released, start_at, start_with, wait_for};
use howl_proto::{
    ChannelId, ClientMsg, CloseReason, Command, Denied, EXTENSION_LOGIN_WINDOW, EXTENSION_LOGINS,
    ExtAct, ExtEvent, ExtensionInfo, HISTORY, Invoke, Keypair, MAX_ABOUT_CHARS, Mention, PublicKey,
    RATE_BURST, RATE_WINDOW, SayId, Scopes, ServerMsg, Token, User, UserId, Wants,
};
use tokio::time::{advance, timeout};

const LOBBY: ChannelId = ChannelId(1);
const SIDE: ChannelId = ChannelId(2);
const PRESENCE: Scopes = Scopes::PRESENCE;
const MENTIONS: Scopes = Scopes::CHAT_MENTIONS;
const READ: Scopes = Scopes::CHAT_READ;
const WRITE: Scopes = Scopes::CHAT_WRITE;

struct Setup {
    addr: SocketAddr,
    key: PublicKey,
    /// The admin.
    ann: Session,
}

impl Setup {
    async fn new(db: &Path) -> Self {
        let (addr, key, admin) = start_at(&["Lobby", "Side"], db).await;
        let ann = Session::join(addr, &key, "Ann", admin).await;
        Self { addr, key, ann }
    }

    async fn member(&mut self, name: &str) -> Session {
        let invite = self.ann.invite(false).await;
        Session::join(self.addr, &self.key, name, invite).await
    }

    /// An extension named `name` that wants `wants`, registered with a
    /// link of Ann's, which then grants it `grant`.
    async fn bot(&mut self, name: &str, wants: Scopes, grant: Scopes) -> (Bot, Keypair) {
        let me = Keypair::generate();
        let link = self.ann.extension_link().await;
        let mut bot = self.connect(&me, name, Some(link), wants).await.unwrap();
        assert_eq!(bot.grant, Scopes::NONE, "a new extension has no grant");
        if grant != Scopes::NONE {
            self.ann.grant(bot.id, grant).await;
            assert_eq!(bot.answer().await, ExtEvent::Granted(grant & wants));
        }
        (bot, me)
    }

    async fn connect(
        &self,
        me: &Keypair,
        name: &str,
        link: Option<Token>,
        wants: Scopes,
    ) -> Result<Bot, CloseReason> {
        Bot::connect(self.addr, &self.key, me, name, link, wants).await
    }
}

async fn setup() -> Setup {
    Setup::new(Path::new(":memory:")).await
}

fn say(re: u32, channel: ChannelId, text: &str, mentions: Vec<Mention>) -> ExtAct {
    ExtAct::Say {
        re,
        channel,
        say_id: SayId::generate(),
        text: text.into(),
        mentions,
    }
}

async fn member_says(who: &mut Session, text: &str, mentions: Vec<Mention>) {
    who.send(ClientMsg::Say {
        say_id: SayId::generate(),
        text: text.into(),
        mentions,
        image: None,
        file: None,
        channel: None,
        command: None,
        reply: None,
        sticker: None,
    })
    .await;
}

/// The next chat message the bot hears, and its channel.
async fn heard(bot: &mut Bot) -> (ChannelId, String) {
    loop {
        if let ExtEvent::Chat { channel, chat } = bot.next().await {
            return (channel, chat.text);
        }
    }
}

/// Whatever the bot heard before, a ping it sends now is answered next
/// but for news of the online list: it heard no chat meanwhile.
async fn hears_no_chat(bot: &mut Bot) {
    bot.act(ExtAct::Ping).await;
    assert_eq!(bot.answer().await, ExtEvent::Pong);
}

/// Reads up to the user `id` joining, and gives the user.
async fn joined(session: &mut Session, id: UserId) -> User {
    loop {
        if let ServerMsg::Joined(user) = session.next().await
            && user.id == id
        {
            return user;
        }
    }
}

/// While the disk refuses the membership, an extension it holds still
/// links, whatever its link changed.
#[tokio::test]
async fn an_extension_the_disk_holds_links_while_it_refuses_writes() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("server.db");
    let mut s = Setup::new(&db).await;
    let (bot, me) = s.bot("Dice", READ, READ).await;
    drop(bot);
    wait_for(&db, "SELECT count(*) = 1 FROM extension WHERE granted != 0").await;
    let side = rusqlite::Connection::open(&db).unwrap();
    side.execute_batch(
        "CREATE TRIGGER refuse BEFORE INSERT ON extension
         BEGIN SELECT RAISE(ABORT, 'disk error'); END;",
    )
    .unwrap();
    let back = s.connect(&me, "Dice", None, READ | WRITE);
    let back = timeout(Duration::from_secs(5), back).await;
    assert_eq!(back.expect("it waits for the disk").unwrap().grant, READ);
}

/// Without `PRESENCE` an extension is in no list and may not move; with it
/// everyone sees it join, move and leave, marked as a bot.
#[tokio::test(start_paused = true)]
async fn presence_shows_a_bot_online_and_lets_it_move() {
    held(async {
        let mut s = setup().await;
        let (mut bot, _) = s.bot("Dice", Scopes::ALL, Scopes::NONE).await;
        let mut bob = s.member("Bob").await;
        assert!(!bob.users.iter().any(|u| u.id == bot.id), "hidden");
        assert!(!bot.users.iter().any(|u| u.id == bot.id));
        bot.act(ExtAct::Move {
            re: 1,
            channel: SIDE,
        })
        .await;
        let denied = ExtEvent::Denied {
            re: 1,
            why: Denied::NoScope,
        };
        assert_eq!(bot.answer().await, denied);

        s.ann.grant(bot.id, PRESENCE).await;
        assert_eq!(bot.answer().await, ExtEvent::Granted(PRESENCE));
        let shown = joined(&mut bob, bot.id).await;
        assert!(shown.bot && !shown.admin, "{shown:?}");
        assert_eq!((shown.name.as_str(), shown.channel), ("Dice", LOBBY));

        bot.act(ExtAct::Move {
            re: 2,
            channel: SIDE,
        })
        .await;
        loop {
            if let ExtEvent::Moved { id, channel, .. } = bot.next().await
                && (id, channel) == (bot.id, SIDE)
            {
                break;
            }
        }
        assert_eq!(bot.next().await, ExtEvent::Done { re: 2, seq: None });
        let seen = ServerMsg::Moved {
            id: bot.id,
            channel: SIDE,
            by: None,
        };
        bob.until(&seen).await;
        let cy = s.member("Cy").await;
        let listed = cy.users.iter().find(|u| u.id == bot.id).unwrap();
        assert!(listed.bot && listed.channel == SIDE);

        let gone = bot.id;
        drop(bot);
        bob.until(&ServerMsg::Left(gone)).await;
    })
    .await;
}

/// `CHAT_MENTIONS` hears only the messages that mention the bot;
/// `CHAT_READ` hears every one, in every channel.
#[tokio::test(start_paused = true)]
async fn a_bot_hears_its_mentions_or_every_message_as_its_scopes_say() {
    held(async {
        let mut s = setup().await;
        let (mut dice, _) = s.bot("Dice", MENTIONS, MENTIONS).await;
        let (mut log, _) = s.bot("Log", READ, READ).await;
        let at_dice = Mention {
            user: dice.id,
            start: 0,
            end: 5,
        };
        member_says(&mut s.ann, "hello", Vec::new()).await;
        assert_eq!(heard(&mut log).await, (LOBBY, "hello".into()));
        member_says(&mut s.ann, "@Dice roll", vec![at_dice]).await;
        assert_eq!(heard(&mut dice).await, (LOBBY, "@Dice roll".into()));
        assert_eq!(heard(&mut log).await, (LOBBY, "@Dice roll".into()));

        s.ann.send(ClientMsg::Move(SIDE)).await;
        member_says(&mut s.ann, "aside", Vec::new()).await;
        assert_eq!(heard(&mut log).await, (SIDE, "aside".into()));
        hears_no_chat(&mut dice).await;
    })
    .await;
}

/// A bot that hears only its mentions gets no words of the message a reply
/// quotes; one with `CHAT_READ` does.
#[tokio::test(start_paused = true)]
async fn a_bot_hears_a_quote_only_with_chat_read() {
    held(async {
        let mut s = setup().await;
        let (mut dice, _) = s.bot("Dice", MENTIONS, MENTIONS).await;
        let (mut log, _) = s.bot("Log", READ, READ).await;
        member_says(&mut s.ann, "between us", Vec::new()).await;
        let original = loop {
            if let ServerMsg::Chat { chat, .. } = s.ann.next().await {
                break chat.seq;
            }
        };
        assert_eq!(heard(&mut log).await, (LOBBY, "between us".into()));
        s.ann
            .send(ClientMsg::Say {
                channel: Some(LOBBY),
                say_id: SayId::generate(),
                text: "@Dice roll".into(),
                mentions: vec![Mention {
                    user: dice.id,
                    start: 0,
                    end: 5,
                }],
                image: None,
                file: None,
                command: None,
                reply: Some(original),
                sticker: None,
            })
            .await;
        let mut quotes = Vec::new();
        for bot in [&mut dice, &mut log] {
            quotes.push(loop {
                if let ExtEvent::Chat { chat, .. } = bot.next().await {
                    assert_eq!(chat.text, "@Dice roll");
                    break chat.reply.and_then(|q| q.said).map(|s| s.text);
                }
            });
        }
        assert_eq!(quotes, [None, Some("between us".into())]);
    })
    .await;
}

/// With `CHAT_WRITE` a bot says a message to any channel: everyone gets it
/// marked as a bot's, the disk keeps the mark, and `Done` names its seq.
/// No extension hears it, its own author included.
#[tokio::test(start_paused = true)]
async fn a_bot_says_with_chat_write_and_no_extension_hears_it() {
    held(async {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("server.db");
        let mut s = Setup::new(&db).await;
        let all = Scopes::ALL;
        let (mut dice, _) = s.bot("Dice", all, PRESENCE | READ).await;
        let (mut log, _) = s.bot("Log", READ, READ).await;
        dice.act(say(1, SIDE, "4", Vec::new())).await;
        let denied = ExtEvent::Denied {
            re: 1,
            why: Denied::NoScope,
        };
        assert_eq!(dice.answer().await, denied);

        s.ann.grant(dice.id, PRESENCE | READ | WRITE).await;
        assert_eq!(
            dice.answer().await,
            ExtEvent::Granted(PRESENCE | READ | WRITE)
        );
        let at_ann = Mention {
            user: s.ann.id,
            start: 0,
            end: 4,
        };
        let said = say(2, SIDE, "@Ann 4", vec![at_ann]);
        dice.act(said.clone()).await;
        let ExtEvent::Done {
            re: 2,
            seq: Some(seq),
        } = dice.answer().await
        else {
            panic!("no Done")
        };
        let chat = loop {
            if let ServerMsg::Chat { channel, chat } = s.ann.next().await {
                assert_eq!(channel, SIDE);
                break chat;
            }
        };
        assert_eq!((chat.seq, chat.from, chat.bot), (seq, dice.id, true));
        assert_eq!((chat.name.as_str(), chat.mentions), ("Dice", vec![at_ann]));
        wait_for(&db, "SELECT count(*) FROM chat WHERE bot = 1").await;
        hears_no_chat(&mut log).await;
        hears_no_chat(&mut dice).await;

        dice.act(said).await;
        let again = ExtEvent::Done {
            re: 2,
            seq: Some(seq),
        };
        assert_eq!(
            dice.answer().await,
            again,
            "the same say_id, the same message"
        );
        dice.act(say(3, ChannelId(99), "4", Vec::new())).await;
        let nowhere = ExtEvent::Denied {
            re: 3,
            why: Denied::NoChannel,
        };
        assert_eq!(dice.answer().await, nowhere);
        dice.act(ExtAct::Say {
            re: 4,
            channel: LOBBY,
            say_id: SayId::generate(),
            text: " ".into(),
            mentions: Vec::new(),
        })
        .await;
        assert_eq!(dice.closed().await, CloseReason::BadMessage);
    })
    .await;
}

/// Members see the extensions; only admins make links, grant and remove.
#[tokio::test(start_paused = true)]
async fn only_admins_manage_extensions_and_every_member_sees_them() {
    held(async {
        let mut s = setup().await;
        let (bot, _) = s.bot("Dice", Scopes::ALL, MENTIONS).await;
        let mut bob = s.member("Bob").await;
        for request in [
            ClientMsg::ExtensionLink,
            ClientMsg::SetExtension {
                id: bot.id,
                scopes: Scopes::ALL,
                enabled: true,
                wants: Scopes::ALL,
                name: String::new(),
            },
            ClientMsg::RemoveExtension(bot.id),
        ] {
            bob.send(request).await;
            bob.until(&ServerMsg::Denied(Denied::NotAdmin)).await;
        }
        bob.send(ClientMsg::Extensions).await;
        let list = loop {
            if let ServerMsg::Extensions(list) = bob.next().await {
                break list;
            }
        };
        let [dice] = &list[..] else {
            panic!("{list:?}")
        };
        assert_eq!((dice.id, dice.name.as_str()), (bot.id, "Dice"));
        assert_eq!((dice.wants, dice.grant), (Scopes::ALL, MENTIONS));
        assert!(dice.online && dice.enabled && dice.by == Some(s.ann.id));
    })
    .await;
}

/// An extension link registers one new key; members' and extensions' keys
/// never open each other's links.
#[tokio::test(start_paused = true)]
async fn an_extension_link_registers_one_key_and_keys_stay_apart() {
    held(async {
        let mut s = setup().await;
        let link = s.ann.extension_link().await;
        let all = Scopes::ALL;
        let stranger = Keypair::generate();
        let no_link = s.connect(&stranger, "X", None, all).await.err();
        assert_eq!(no_link, Some(CloseReason::NotMember));
        let bogus = s.connect(&stranger, "X", Some(Token([7; 16])), all).await;
        assert_eq!(bogus.err(), Some(CloseReason::BadInvite));

        let ann = Keypair::generate();
        let invite = s.ann.invite(false).await;
        Session::log_in(s.addr, &s.key, &ann, &open("Ann2", Some(invite)))
            .await
            .unwrap();
        let member = s.connect(&ann, "X", Some(link), all).await.err();
        assert_eq!(member, Some(CloseReason::NotMember), "a member's key");

        let dice = Keypair::generate();
        s.connect(&dice, "Dice", Some(link), all).await.unwrap();
        let used = s.connect(&stranger, "X", Some(link), all).await.err();
        assert_eq!(used, Some(CloseReason::BadInvite), "used up");
        let session = Session::log_in(s.addr, &s.key, &dice, &open("Dice", Some(invite))).await;
        assert_eq!(
            session.err(),
            Some(CloseReason::NotMember),
            "an extension's key"
        );
        let mut back = s.connect(&dice, "Dice", None, all).await.unwrap();
        assert_eq!(back.id, id(&dice));
        back.act(ExtAct::Ping).await;
        assert_eq!(back.answer().await, ExtEvent::Pong);
    })
    .await;
}

/// A disabled extension's link closes, and it is refused until enabled; a
/// removed one's closes, and its key needs a new link.
#[tokio::test(start_paused = true)]
async fn a_disabled_extension_is_refused_and_a_removed_one_needs_a_new_link() {
    held(async {
        let mut s = setup().await;
        let all = Scopes::ALL;
        let (mut bot, me) = s.bot("Dice", all, PRESENCE).await;
        let mut bob = s.member("Bob").await;
        let set = |enabled| ClientMsg::SetExtension {
            id: id(&me),
            scopes: PRESENCE,
            enabled,
            wants: Scopes::ALL,
            name: String::new(),
        };
        s.ann.send(set(false)).await;
        assert_eq!(bot.closed().await, CloseReason::Disabled);
        bob.until(&ServerMsg::Left(id(&me))).await;
        let refused = s.connect(&me, "Dice", None, all).await.err();
        assert_eq!(refused, Some(CloseReason::Disabled));

        s.ann.send(set(true)).await;
        let enabled =
            |list: &[howl_proto::ExtensionInfo]| list.iter().any(|e| e.enabled && !e.online);
        loop {
            if let ServerMsg::Extensions(list) = s.ann.next().await
                && enabled(&list)
            {
                break;
            }
        }
        let mut bot = s.connect(&me, "Dice", None, all).await.unwrap();
        assert_eq!(bot.grant, PRESENCE, "it kept its grant");
        s.ann.send(ClientMsg::RemoveExtension(id(&me))).await;
        assert_eq!(bot.closed().await, CloseReason::Removed);
        let gone = s.connect(&me, "Dice", None, all).await.err();
        assert_eq!(gone, Some(CloseReason::NotMember));
        let link = s.ann.extension_link().await;
        let again = s.connect(&me, "Dice", Some(link), all).await.unwrap();
        assert_eq!(again.grant, Scopes::NONE);
    })
    .await;
}

/// A link that wants more keeps the old grant; one that wants less gets
/// less; an admin's grant stays within what it wants.
#[tokio::test(start_paused = true)]
async fn a_bot_gets_its_grant_within_what_its_link_wants() {
    held(async {
        let mut s = setup().await;
        let few = PRESENCE | WRITE;
        let (bot, me) = s.bot("Dice", few, few).await;
        drop(bot);
        let more = s.connect(&me, "Dice", None, Scopes::ALL).await.unwrap();
        assert_eq!(more.grant, few, "asks for more, keeps its grant");
        drop(more);
        let mut less = s.connect(&me, "Dice", None, WRITE).await.unwrap();
        assert_eq!(less.grant, WRITE);
        less.act(ExtAct::Move {
            re: 1,
            channel: SIDE,
        })
        .await;
        let denied = ExtEvent::Denied {
            re: 1,
            why: Denied::NoScope,
        };
        assert_eq!(less.answer().await, denied);
        s.ann.send(ClientMsg::Extensions).await;
        let list = loop {
            if let ServerMsg::Extensions(list) = s.ann.next().await
                && list.iter().any(|e| e.wants == WRITE)
            {
                break list;
            }
        };
        assert_eq!(list[0].grant, few, "the grant stays as the admin set it");
        // It reads up to a list whose grant is `ALL & WRITE`.
        s.ann.grant(id(&me), Scopes::ALL).await;
    })
    .await;
}

/// The list keeps what a bot wanted when an admin last set its grant: a
/// grant the admin narrowed asks for nothing, and a link that later wants
/// more asks again.
#[tokio::test(start_paused = true)]
async fn a_narrowed_grant_asks_nothing_and_wider_wants_ask_again() {
    held(async {
        let mut s = setup().await;
        let few = PRESENCE | MENTIONS;
        let (mut bot, me) = s.bot("Dice", few, few).await;
        s.ann.grant(bot.id, MENTIONS).await;
        assert_eq!(bot.answer().await, ExtEvent::Granted(MENTIONS));
        s.ann.send(ClientMsg::Extensions).await;
        let dice = listed(&mut s.ann, |e| e.grant == MENTIONS).await;
        assert_eq!((dice.wants, dice.decided), (few, few), "nothing new");
        drop(bot);
        let more = s.connect(&me, "Dice", None, Scopes::ALL).await.unwrap();
        assert_eq!(more.grant, MENTIONS);
        let dice = listed(&mut s.ann, |e| e.wants == Scopes::ALL).await;
        assert_eq!((dice.grant, dice.decided), (MENTIONS, few), "asks again");
    })
    .await;
}

/// The first extension in a list `who` reads that `matches`.
async fn listed(who: &mut Session, matches: impl Fn(&ExtensionInfo) -> bool) -> ExtensionInfo {
    loop {
        if let ServerMsg::Extensions(list) = who.next().await
            && let Some(e) = list.into_iter().find(&matches)
        {
            return e;
        }
    }
}

/// A session of revision 2 sees a bot as a user, and its messages as
/// anyone's, and never hears of extensions.
#[tokio::test(start_paused = true)]
async fn an_older_session_sees_a_bot_as_a_user() {
    held(async {
        let (addr, key, admin) = start_with(&["Lobby", "Side"]).await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let invite = ann.invite(false).await;
        let open = open("Old", Some(invite));
        let mut old = Session::log_in_as(addr, &key, &Keypair::generate(), &open, released(2))
            .await
            .unwrap();
        let link = ann.extension_link().await;
        let me = Keypair::generate();
        let mut bot = Bot::connect(addr, &key, &me, "Dice", Some(link), Scopes::ALL)
            .await
            .unwrap();
        ann.grant(bot.id, PRESENCE | WRITE).await;
        let shown = joined(&mut old, bot.id).await;
        assert!(!shown.bot, "the field is not on its wire");
        bot.act(say(1, LOBBY, "4", Vec::new())).await;
        let chat = loop {
            if let ServerMsg::Chat { chat, .. } = old.next().await {
                break chat;
            }
        };
        assert_eq!((chat.from, chat.bot), (bot.id, false));
        // An extension message it could not read would have failed its
        // link before this.
        old.send(ClientMsg::Ping).await;
        old.until(&ServerMsg::Pong).await;
    })
    .await;
}

/// Reads up to the answer to a ping, and says whether `id` left meanwhile.
async fn left_before_pong(session: &mut Session, id: UserId) -> bool {
    session.send(ClientMsg::Ping).await;
    let mut left = false;
    loop {
        match session.next().await {
            ServerMsg::Left(gone) if gone == id => left = true,
            ServerMsg::Pong => return left,
            _ => {}
        }
    }
}

/// A shown bot replaced by a link of its key that wants no `PRESENCE`
/// leaves the list for everyone who saw it.
#[tokio::test(start_paused = true)]
async fn a_bot_replaced_by_a_link_that_wants_less_leaves_the_list() {
    held(async {
        let mut s = setup().await;
        let (mut bot, me) = s.bot("Dice", Scopes::ALL, PRESENCE).await;
        let mut bob = s.member("Bob").await;
        assert!(bob.users.iter().any(|u| u.id == bot.id), "shown");
        let _second = s.connect(&me, "Dice", None, WRITE).await.unwrap();
        assert_eq!(bot.closed().await, CloseReason::Replaced);
        assert!(left_before_pong(&mut bob, bot.id).await, "Bob saw it leave");
        let cy = s.member("Cy").await;
        assert!(cy.users.iter().all(|u| u.id != bot.id), "Cy sees no bot");
    })
    .await;
}

/// A bot disabled and stripped of `PRESENCE` by one request leaves the
/// list for everyone who saw it.
#[tokio::test(start_paused = true)]
async fn a_bot_disabled_and_hidden_at_once_leaves_the_list() {
    held(async {
        let mut s = setup().await;
        let (mut bot, _) = s.bot("Dice", Scopes::ALL, PRESENCE | WRITE).await;
        let mut bob = s.member("Bob").await;
        assert!(bob.users.iter().any(|u| u.id == bot.id), "shown");
        s.ann
            .send(ClientMsg::SetExtension {
                id: bot.id,
                scopes: WRITE,
                enabled: false,
                wants: Scopes::ALL,
                name: String::new(),
            })
            .await;
        assert_eq!(bot.closed().await, CloseReason::Disabled);
        assert!(left_before_pong(&mut bob, bot.id).await, "Bob saw it leave");
    })
    .await;
}

/// A key links at most `EXTENSION_LOGINS` times in any
/// `EXTENSION_LOGIN_WINDOW`, so linking again and again tells the members
/// of no more than that.
#[tokio::test(start_paused = true)]
async fn a_key_that_links_too_often_waits_for_its_window() {
    held(async {
        let mut s = setup().await;
        let (_bot, me) = s.bot("Dice", Scopes::ALL, PRESENCE).await;
        for _ in 1..EXTENSION_LOGINS {
            s.connect(&me, "Dice", None, Scopes::ALL).await.unwrap();
        }
        let refused = s.connect(&me, "Dice", None, Scopes::ALL).await.err();
        assert_eq!(refused, Some(CloseReason::TooOften));
        advance(EXTENSION_LOGIN_WINDOW).await;
        s.connect(&me, "Dice", None, Scopes::ALL).await.unwrap();
    })
    .await;
}

/// A `Say` sent again on a new link, as the runner does with one it heard
/// no answer to, is stored once, however many messages came between.
#[tokio::test(start_paused = true)]
async fn a_say_sent_again_on_a_new_link_is_stored_once() {
    held(async {
        let mut s = setup().await;
        let (mut dice, me) = s.bot("Dice", WRITE, WRITE).await;
        let said = say(1, LOBBY, "4", Vec::new());
        dice.act(said.clone()).await;
        let ExtEvent::Done { seq: Some(seq), .. } = dice.answer().await else {
            panic!("no Done")
        };
        for n in 0..=HISTORY {
            if n % RATE_BURST == 0 {
                advance(RATE_WINDOW).await;
            }
            member_says(&mut s.ann, &format!("{n}"), Vec::new()).await;
            while !matches!(s.ann.next().await, ServerMsg::Chat { chat, .. } if chat.from == s.ann.id) {}
        }
        let mut again = s.connect(&me, "Dice", None, WRITE).await.unwrap();
        again.act(said).await;
        let done = ExtEvent::Done {
            re: 1,
            seq: Some(seq),
        };
        assert_eq!(again.answer().await, done, "the first message's seq");
        s.ann.send(ClientMsg::Ping).await;
        let mut from_dice = 0;
        loop {
            match s.ann.next().await {
                ServerMsg::Chat { chat, .. } if chat.from == dice.id => from_dice += 1,
                ServerMsg::Pong => break,
                _ => {}
            }
        }
        assert_eq!(from_dice, 0, "no second message");
    })
    .await;
}

/// No extension takes a member's name or a suffix's form. An approved bot
/// that comes back with a new name shows by the approved one, with the new
/// one waiting, until an admin decides on it.
#[tokio::test(start_paused = true)]
async fn a_bot_takes_no_members_name_and_a_new_name_waits_for_an_admin() {
    held(async {
        let mut s = setup().await;
        for taken in ["ann", "Dice#3f2a"] {
            let link = s.ann.extension_link().await;
            let me = Keypair::generate();
            let refused = s.connect(&me, taken, Some(link), PRESENCE).await;
            assert_eq!(refused.err(), Some(CloseReason::BadName), "{taken}");
        }
        let (_bot, me) = s.bot("Dice", PRESENCE, PRESENCE).await;
        let mut bob = s.member("Bob").await;
        let again = s.connect(&me, "Dice 2", None, PRESENCE).await.unwrap();
        let shown = joined(&mut bob, again.id).await;
        assert_eq!(shown.name, "Dice", "the approved name");
        let e = listed(&mut bob, |e| e.new_name.is_some()).await;
        assert_eq!(
            (e.name.as_str(), e.new_name.as_deref()),
            ("Dice", Some("Dice 2"))
        );
        s.ann
            .send(ClientMsg::SetExtension {
                id: again.id,
                scopes: PRESENCE,
                enabled: true,
                wants: PRESENCE,
                name: "Dice 2".into(),
            })
            .await;
        loop {
            if let ServerMsg::Renamed { id, name } = bob.next().await {
                assert_eq!((id, name.as_str()), (again.id, "Dice 2"));
                break;
            }
        }
        let e = listed(&mut bob, |e| e.new_name.is_none()).await;
        assert_eq!(e.name, "Dice 2");
    })
    .await;
}

fn command(name: &str) -> Command {
    Command {
        name: name.into(),
        args: "[NdM]".into(),
        about: "掷骰子".into(),
    }
}

/// A bot's about and commands reach every member within their bounds,
/// with no admin; they stay while it is offline. A member's command
/// reaches the bot with `CHAT_COMMANDS` alone, as its command, and a
/// session of revision 3 reads the message as plain text.
#[tokio::test(start_paused = true)]
async fn a_bot_says_what_it_does_and_hears_its_commands() {
    held(async {
        let mut s = setup().await;
        let invite = s.ann.invite(false).await;
        let open = open("Old", Some(invite));
        let mut old = Session::log_in_as(s.addr, &s.key, &Keypair::generate(), &open, released(3))
            .await
            .unwrap();
        let link = s.ann.extension_link().await;
        let me = Keypair::generate();
        let wants = Wants {
            api: 1,
            version: "0.2.0".into(),
            scopes: Scopes::CHAT_COMMANDS | WRITE,
            about: format!("{}\n", "骰".repeat(MAX_ABOUT_CHARS)),
            commands: vec![
                command("Roll"),
                command("roll"),
                command("roll"),
                command("flip"),
            ],
        };
        let mut bot = Bot::connect_with(s.addr, &s.key, &me, "Dice", Some(link), wants)
            .await
            .unwrap();
        s.ann.grant(bot.id, Scopes::CHAT_COMMANDS).await;
        assert_eq!(bot.answer().await, ExtEvent::Granted(Scopes::CHAT_COMMANDS));
        s.ann.send(ClientMsg::Extensions).await;
        let e = listed(&mut s.ann, |e| e.id == bot.id).await;
        assert_eq!(e.about, "骰".repeat(MAX_ABOUT_CHARS));
        assert_eq!(e.commands, [command("roll"), command("flip")]);
        s.ann
            .send(ClientMsg::Say {
                say_id: SayId::generate(),
                text: "/roll 2d20".into(),
                mentions: Vec::new(),
                image: None,
                file: None,
                channel: None,
                command: Some(Invoke {
                    bot: bot.id,
                    name: "roll".into(),
                }),
                reply: None,
                sticker: None,
            })
            .await;
        let invoked = loop {
            if let ExtEvent::Chat { chat, .. } = bot.next().await {
                break chat;
            }
        };
        assert_eq!(invoked.text, "/roll 2d20");
        assert_eq!(
            invoked.command.map(|c| (c.bot, c.name)),
            Some((bot.id, "roll".into()))
        );
        let plain = loop {
            if let ServerMsg::Chat { chat, .. } = old.next().await {
                break chat;
            }
        };
        assert_eq!((plain.text.as_str(), plain.command), ("/roll 2d20", None));
        old.send(ClientMsg::Ping).await;
        old.until(&ServerMsg::Pong).await;
        drop(bot);
        let e = listed(&mut s.ann, |e| e.id == id(&me) && !e.online).await;
        assert_eq!(e.commands, [command("roll"), command("flip")]);
    })
    .await;
}
