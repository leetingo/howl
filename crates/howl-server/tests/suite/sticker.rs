//! Stickers in messages and in the server's set, seen from real sessions.

use std::path::Path;

use crate::common::{
    Bot, Session, bind, blob_link, get, held, jpeg, open, put, released, run, serve, start_running,
    webp,
};
use howl_proto::{
    BlobReply, ChannelId, Chat, ClientMsg, Denied, ExtEvent, Hash, Hello, KEPT_MENTIONS, Keypair,
    Picture, PublicKey, RATE_WINDOW, STICKERS_REV, SayId, Scopes, ServerMsg, Sticker, Wants,
};
use howl_server::Server;
use tokio::net::TcpStream;
use tokio::time::advance;

const LOBBY: ChannelId = ChannelId(1);

type Up = howl_proto::Link<TcpStream>;

fn say(sticker: Option<Sticker>, text: &str, reply: Option<u64>) -> ClientMsg {
    ClientMsg::Say {
        channel: Some(LOBBY),
        say_id: SayId::generate(),
        text: text.into(),
        mentions: Vec::new(),
        image: None,
        file: None,
        command: None,
        reply,
        sticker,
    }
}

fn stuck(sticker: Sticker) -> ClientMsg {
    say(Some(sticker), "", None)
}

/// Puts a sticker of these sides on the server.
async fn sticker(up: &mut Up, (width, height): (u16, u16), seed: u8) -> Sticker {
    let bytes = webp(width, height, 1000, seed);
    assert_eq!(put(up, &bytes).await, BlobReply::Stored);
    Sticker {
        hash: Hash::of(&bytes),
        width,
        height,
    }
}

/// What `who` hears next of chat or of the set.
async fn news(who: &mut Session) -> ServerMsg {
    loop {
        let msg = who.next().await;
        if matches!(
            msg,
            ServerMsg::Chat { .. }
                | ServerMsg::NotSaid(_)
                | ServerMsg::Stickers(_)
                | ServerMsg::Recalled { .. }
                | ServerMsg::Denied(_)
        ) {
            return msg;
        }
    }
}

async fn says(who: &mut Session, said: ClientMsg) -> Chat {
    who.send(said).await;
    match news(who).await {
        ServerMsg::Chat { chat, .. } => chat,
        other => panic!("{other:?}"),
    }
}

async fn recall(who: &mut Session, chat: &Chat) {
    let channel = LOBBY;
    let seq = chat.seq;
    who.send(ClientMsg::Recall { channel, seq }).await;
    assert!(matches!(news(who).await, ServerMsg::Recalled { .. }));
}

/// Ann, an admin, and Bob, a member, with a blob link each.
struct Two {
    server: (std::net::SocketAddr, PublicKey),
    ann: Session,
    bob: Session,
    ann_key: Keypair,
    bob_key: Keypair,
    ann_up: Up,
    bob_up: Up,
}

async fn two((addr, key): (std::net::SocketAddr, PublicKey), admin: howl_proto::Token) -> Two {
    let (ann_key, bob_key) = (Keypair::generate(), Keypair::generate());
    let ann = Session::log_in(addr, &key, &ann_key, &open("Ann", Some(admin))).await;
    let mut ann = ann.unwrap();
    let invite = ann.invite(false).await;
    let bob = Session::log_in(addr, &key, &bob_key, &open("Bob", Some(invite))).await;
    Two {
        server: (addr, key),
        ann,
        bob: bob.unwrap(),
        ann_up: blob_link(addr, &key, &ann_key).await,
        bob_up: blob_link(addr, &key, &bob_key).await,
        ann_key,
        bob_key,
    }
}

async fn start(quota: Option<u64>) -> Two {
    let mut server = bind(&["Lobby"], Path::new(":memory:")).await;
    if let Some(quota) = quota {
        server.set_blob_quota(quota);
    }
    let admin = server.admin_invite(true).unwrap().unwrap();
    two(serve(server), admin).await
}

/// Only an admin changes the set, everyone hears it whole in the order
/// added, a change that changes nothing makes no news, and it outlasts a
/// restart with its blobs.
#[tokio::test]
async fn admins_keep_a_set_that_everyone_hears() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("chat.db");
    let (addr, key, admin, server) = start_running(&["Lobby"], &db).await;
    let mut t = two((addr, key), admin).await;
    assert_eq!(t.ann.stickers, []);
    let one = sticker(&mut t.ann_up, (320, 200), 9).await;
    let two = sticker(&mut t.ann_up, (1, 320), 1).await;
    let three = sticker(&mut t.ann_up, (64, 64), 5).await;

    t.bob.send(ClientMsg::AddSticker(one.hash)).await;
    t.bob.send(ClientMsg::RemoveSticker(one.hash)).await;
    for _ in 0..2 {
        assert_eq!(news(&mut t.bob).await, ServerMsg::Denied(Denied::NotAdmin));
    }
    for add in [one, two, one, three] {
        t.ann.send(ClientMsg::AddSticker(add.hash)).await;
    }
    t.ann.send(ClientMsg::RemoveSticker(two.hash)).await;
    t.ann.send(ClientMsg::RemoveSticker(two.hash)).await;
    t.ann.send(ClientMsg::AddSticker(two.hash)).await;
    let heard = [
        vec![one],
        vec![one, two],
        vec![one, two, three],
        vec![one, three],
        vec![one, three, two],
    ];
    for set in heard {
        assert_eq!(news(&mut t.ann).await, ServerMsg::Stickers(set.clone()));
        assert_eq!(news(&mut t.bob).await, ServerMsg::Stickers(set));
    }
    drop((t.ann, t.bob));
    server.stop().await.unwrap();

    let again = Server::bind(
        "127.0.0.1:0",
        Keypair::generate(),
        vec!["Lobby".into()],
        &db,
    );
    let (addr, key, _server) = run(again.await.unwrap());
    let bob = Session::log_in(addr, &key, &t.bob_key, &open("Bob", None)).await;
    let bob = bob.unwrap();
    assert_eq!(bob.stickers, [one, three, two]);
    let mut down = blob_link(addr, &key, &t.bob_key).await;
    assert!(get(&mut down, one.hash).await.is_some());
}

/// The server keeps in its set only what is a sticker: no blob it lacks, no
/// picture, and no WebP over the bounds.
#[tokio::test]
async fn a_set_takes_no_blob_that_is_no_sticker() {
    let mut t = start(None).await;
    let picture = jpeg(256, 256, 18_000, 1);
    let wide = webp(321, 1, 1000, 1);
    let heavy = webp(320, 320, howl_proto::MAX_STICKER + 2, 1);
    for bytes in [&picture, &wide, &heavy] {
        assert_eq!(put(&mut t.ann_up, bytes).await, BlobReply::Stored);
    }
    let lacks = webp(320, 320, 1000, 7);
    for bytes in [&picture, &wide, &heavy, &lacks] {
        t.ann.send(ClientMsg::AddSticker(Hash::of(bytes))).await;
        assert_eq!(news(&mut t.ann).await, ServerMsg::Denied(Denied::NoImage));
    }
}

/// Any member says any sticker they put there; one the server lacks or that
/// the message names wrongly is not said. A reply to it says it is one.
#[tokio::test]
async fn a_sticker_is_said_as_a_picture_is() {
    let mut t = start(None).await;
    let ours = sticker(&mut t.bob_up, (320, 200), 1).await;
    let picture = jpeg(256, 256, 18_000, 1);
    assert_eq!(put(&mut t.bob_up, &picture).await, BlobReply::Stored);
    let not_ours = |hash, width| Sticker {
        hash,
        width,
        height: 256,
    };
    for bad in [
        Sticker { width: 200, ..ours },
        not_ours(Hash::of(&picture), 256),
        not_ours(Hash([9; 32]), 100),
    ] {
        t.bob.send(stuck(bad)).await;
        assert!(matches!(news(&mut t.bob).await, ServerMsg::NotSaid(_)));
    }
    let said = says(&mut t.bob, stuck(ours)).await;
    assert_eq!((said.sticker, said.text.as_str()), (Some(ours), ""));
    let mut down = blob_link(t.server.0, &t.server.1, &t.ann_key).await;
    let bytes = get(&mut down, ours.hash).await.unwrap();
    assert_eq!(Hash::of(&bytes), ours.hash);

    let answer = says(&mut t.bob, say(None, "nice", Some(said.seq))).await;
    let quoted = answer.reply.clone().unwrap().said.unwrap();
    assert!(quoted.sticker && !quoted.picture && quoted.text.is_empty());
    // A picture's blob, however small, is no sticker, nor the reverse.
    let as_picture = ClientMsg::Say {
        channel: None,
        say_id: SayId::generate(),
        text: String::new(),
        mentions: Vec::new(),
        image: Some(Picture {
            full: ours.hash,
            thumb: ours.hash,
            width: 320,
            height: 200,
        }),
        file: None,
        command: None,
        reply: None,
        sticker: None,
    };
    t.bob.send(as_picture).await;
    assert!(matches!(news(&mut t.bob).await, ServerMsg::NotSaid(_)));
    let bob = Session::log_in(t.server.0, &t.server.1, &t.bob_key, &open("Bob", None)).await;
    assert_eq!(bob.unwrap().history, [said, answer]);
}

/// A recall takes a sticker's bytes off the server, unless its set or
/// another message still names them. A sticker taken out of the set stays
/// in the messages that hold it.
#[tokio::test]
async fn a_recalled_stickers_bytes_go_unless_something_names_them() {
    let mut t = start(None).await;
    let once = sticker(&mut t.bob_up, (100, 100), 1).await;
    let twice = sticker(&mut t.bob_up, (100, 100), 2).await;
    let of_set = sticker(&mut t.ann_up, (100, 100), 3).await;
    // Bob's last blobs stay for him to name: these two take their place.
    for seed in 4..6 {
        sticker(&mut t.bob_up, (100, 100), seed).await;
    }
    t.ann.send(ClientMsg::AddSticker(of_set.hash)).await;
    assert_eq!(news(&mut t.bob).await, ServerMsg::Stickers(vec![of_set]));
    let mut said = Vec::new();
    for sticker in [once, twice, twice, of_set] {
        said.push(says(&mut t.bob, stuck(sticker)).await);
    }
    for chat in [&said[0], &said[1], &said[3]] {
        recall(&mut t.bob, chat).await;
    }
    let mut down = blob_link(t.server.0, &t.server.1, &t.bob_key).await;
    assert_eq!(get(&mut down, once.hash).await, None);
    assert!(get(&mut down, twice.hash).await.is_some());
    assert!(get(&mut down, of_set.hash).await.is_some());

    let kept = says(&mut t.bob, stuck(of_set)).await;
    t.ann.send(ClientMsg::RemoveSticker(of_set.hash)).await;
    assert_eq!(news(&mut t.bob).await, ServerMsg::Stickers(vec![]));
    let ann = Session::log_in(t.server.0, &t.server.1, &t.ann_key, &open("Ann", None)).await;
    assert_eq!(ann.unwrap().history.last(), Some(&kept));
    assert!(get(&mut down, of_set.hash).await.is_some());
}

/// The set's blobs stay under a quota that drops any other, until they
/// leave the set.
#[tokio::test]
async fn an_eviction_drops_no_sticker_of_the_set() {
    let mut t = start(Some(60_000)).await;
    let of_set = sticker(&mut t.ann_up, (320, 320), 1).await;
    t.ann.send(ClientMsg::AddSticker(of_set.hash)).await;
    assert_eq!(news(&mut t.bob).await, ServerMsg::Stickers(vec![of_set]));
    let mut fill = async |seeds: std::ops::Range<u8>| {
        for seed in seeds {
            let bytes = jpeg(100, 100, 20_000, seed);
            assert_eq!(put(&mut t.bob_up, &bytes).await, BlobReply::Stored);
        }
    };
    fill(1..8).await;
    let mut down = blob_link(t.server.0, &t.server.1, &t.ann_key).await;
    assert!(get(&mut down, of_set.hash).await.is_some());
    // One leaves the set, and the next blobs take its room.
    t.ann.send(ClientMsg::RemoveSticker(of_set.hash)).await;
    assert_eq!(news(&mut t.bob).await, ServerMsg::Stickers(vec![]));
    fill(8..15).await;
    assert_eq!(get(&mut down, of_set.hash).await, None);
}

/// A peer before `STICKERS_REV` hears of no sticker, live, in its history,
/// in its pages or among what it has to read. More of them than a history or
/// the mentions of a login hold hide none of the messages before them, also
/// once the server starts again.
#[tokio::test(start_paused = true)]
async fn stickers_hide_no_message_from_an_older_peer() {
    held(async {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("chat.db");
        let (addr, key, admin, server) = start_running(&["Lobby"], &db).await;
        let mut t = two((addr, key), admin).await;
        let sticker = sticker(&mut t.ann_up, (320, 200), 1).await;
        let bobs = says(&mut t.bob, say(None, "who comes?", None)).await;
        assert!(matches!(news(&mut t.ann).await, ServerMsg::Chat { .. }));
        // It calls on Bob, as each sticker does.
        let mut first = says(&mut t.ann, say(None, "me", Some(bobs.seq))).await;
        for _ in 0..KEPT_MENTIONS {
            says(&mut t.ann, say(Some(sticker), "", Some(bobs.seq))).await;
            // Bob stays online, so no presence line comes after the stickers.
            t.bob.send(ClientMsg::Ping).await;
            advance(RATE_WINDOW).await;
        }
        first.reply = None;
        // What Bob's older client reads as it logs in, `chats` being all but
        // the stickers.
        let old = async |addr, key, chats: &[Chat]| {
            let old = released(STICKERS_REV - 1);
            let bob = Session::log_in_as(addr, &key, &t.bob_key, &open("Bob", None), old).await;
            let bob = bob.unwrap();
            assert_eq!(bob.history, chats);
            let mentions: Vec<_> = bob.mentions.iter().map(|p| p.chat.clone()).collect();
            assert_eq!(mentions, std::slice::from_ref(&first));
            let read = bob.reads[0];
            let last = chats.last().unwrap().seq;
            assert_eq!((read.last, read.read), (last, bobs.seq));
            bob
        };
        let mut chats = vec![bobs.clone(), first.clone()];
        let mut bob = old(addr, key, &chats).await;
        assert_eq!(bob.reads[0].tail, first.seq, "no line past those it reads");
        let (channel, before) = (LOBBY, u64::MAX);
        bob.send(ClientMsg::Page { channel, before }).await;
        let page = loop {
            if let ServerMsg::Page { chats, start, .. } = bob.next().await {
                break (chats, start);
            }
        };
        assert_eq!(page, (chats.clone(), true));

        t.ann.send(ClientMsg::AddSticker(sticker.hash)).await;
        t.ann.send(stuck(sticker)).await;
        t.ann.send(say(None, "last", None)).await;
        let ServerMsg::Chat { chat: last, .. } = news(&mut bob).await else {
            panic!("a sticker")
        };
        assert_eq!(last.text, "last");
        chats.push(last);
        drop(bob);

        drop((t.ann, t.bob));
        server.stop().await.unwrap();
        let again = Server::bind(
            "127.0.0.1:0",
            Keypair::generate(),
            vec!["Lobby".into()],
            &db,
        );
        let (addr, key, _server) = run(again.await.unwrap());
        old(addr, key, &chats).await;

        // One that knows of stickers has every one of them to read.
        let bob = Session::log_in(addr, &key, &t.bob_key, &open("Bob", None)).await;
        let bob = bob.unwrap();
        assert_eq!(bob.mentions.len(), KEPT_MENTIONS);
        assert!(bob.mentions.iter().all(|p| p.chat.sticker.is_some()));
        assert_eq!(bob.reads[0].last, chats[2].seq);
        assert_eq!(bob.stickers, [sticker]);
    })
    .await;
}

/// A bot that reads the chat hears of a sticker as of a picture alone: a
/// message with no text. One before `STICKERS_REV` hears nothing of it.
#[tokio::test]
async fn a_bot_hears_a_sticker_as_a_message_with_no_text() {
    let mut t = start(None).await;
    let (addr, key) = t.server;
    let sticker = sticker(&mut t.ann_up, (320, 200), 1).await;
    for (name, hello) in [("new", Hello::ours()), ("old", released(STICKERS_REV - 1))] {
        let old = hello.rev < STICKERS_REV;
        let link = Some(t.ann.extension_link().await);
        let me = Keypair::generate();
        let wants = Wants {
            api: 1,
            version: "0.1.0".into(),
            scopes: Scopes::CHAT_READ,
            about: String::new(),
            commands: Vec::new(),
        };
        let bot = Bot::connect_as(addr, &key, &me, name, link, wants, hello).await;
        let mut bot = bot.unwrap();
        t.ann.grant(bot.id, Scopes::CHAT_READ).await;
        t.ann.send(stuck(sticker)).await;
        t.ann.send(say(None, "last", None)).await;
        let mut heard = Vec::new();
        while heard.last().is_none_or(|c: &Chat| c.text != "last") {
            if let ExtEvent::Chat { chat, .. } = bot.next().await {
                heard.push(chat);
            }
        }
        let heard: Vec<_> = heard.iter().map(|c| (&*c.text, c.sticker)).collect();
        let (stuck, last) = (("", Some(sticker)), ("last", None));
        match old {
            true => assert_eq!(heard, [last]),
            false => assert_eq!(heard, [stuck, last]),
        }
    }
}
