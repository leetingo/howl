//! Replies and recalls, seen from real sessions and from the database file.

use std::net::SocketAddr;
use std::path::Path;

use crate::common::{
    Session, blob_link, get, held, jpeg, open, put, released, run, start_at, start_running,
    start_with, wait_for,
};
use howl_proto::{
    BlobReply, ChannelId, Chat, ClientMsg, Denied, Excerpt, HISTORY, Hash, Keypair, Mention, Open,
    Picture, PublicKey, Quote, RATE_WINDOW, Recall, RecalledBy, SayId, ServerMsg, UserId,
};
use howl_server::Server;
use rusqlite::Connection;
use tokio::time::advance;

const LOBBY: ChannelId = ChannelId(1);
const SIDE: ChannelId = ChannelId(2);

fn text(text: &str, reply: Option<u64>) -> ClientMsg {
    ClientMsg::Say {
        channel: Some(LOBBY),
        say_id: SayId::generate(),
        text: text.into(),
        mentions: Vec::new(),
        image: None,
        file: None,
        command: None,
        reply,
        sticker: None,
    }
}

/// The next chat message `who` hears.
async fn heard(who: &mut Session) -> Chat {
    loop {
        if let ServerMsg::Chat { chat, .. } = who.next().await {
            return chat;
        }
    }
}

/// `who` says `said`, and gives it as the server echoes it.
async fn says(who: &mut Session, said: ClientMsg) -> Chat {
    who.send(said).await;
    heard(who).await
}

async fn recalls(who: &mut Session, channel: ChannelId, seq: u64) {
    who.send(ClientMsg::Recall { channel, seq }).await;
}

/// The next recall `who` hears of, which names one message.
async fn recalled(who: &mut Session) -> (Recall, u64) {
    loop {
        if let ServerMsg::Recalled {
            recalls,
            newest,
            cut,
        } = who.next().await
        {
            assert!(!cut);
            assert_eq!(recalls.len(), 1);
            return (recalls[0], newest);
        }
    }
}

/// The next refusal `who` hears; no recall comes before it.
async fn denied(who: &mut Session) -> Denied {
    loop {
        match who.next().await {
            ServerMsg::Denied(why) => return why,
            ServerMsg::Recalled { .. } => panic!("recalled"),
            _ => {}
        }
    }
}

fn quote(of: &Chat) -> Option<Quote> {
    Some(Quote {
        seq: of.seq,
        said: Some(Excerpt {
            from: of.from,
            name: of.name.clone(),
            color: of.color,
            text: of.text.clone(),
            picture: of.image.is_some(),
            file: of.file.as_ref().map(|f| f.name.clone()),
            sticker: false,
        }),
    })
}

fn blank(chat: &Chat, by: RecalledBy) -> Chat {
    let mut chat = chat.clone();
    chat.recall(by);
    chat
}

/// The channel's messages before `before`, as a page gives them.
async fn page(who: &mut Session, before: u64) -> (Vec<Chat>, bool) {
    let channel = LOBBY;
    who.send(ClientMsg::Page { channel, before }).await;
    loop {
        if let ServerMsg::Page { chats, start, .. } = who.next().await {
            return (chats, start);
        }
    }
}

/// Every text the database holds of messages: of the rows, the file names
/// and the commands.
fn kept_text(db: &Path) -> String {
    let file = Connection::open(db).unwrap();
    let mut rows = file
        .prepare(
            "SELECT text || coalesce(file_name, '') || coalesce(command_name, '') FROM chat
             ORDER BY id",
        )
        .unwrap();
    let rows = rows.query_map([], |row| row.get::<_, String>(0)).unwrap();
    rows.collect::<Result<Vec<_>, _>>().unwrap().join("|")
}

/// Ann, an admin, with Bob and Cy, members, and their keys.
struct Three {
    server: (SocketAddr, PublicKey),
    ann: Session,
    bob: Session,
    cy: Session,
    bob_key: Keypair,
}

async fn three(server: (SocketAddr, PublicKey), admin: howl_proto::Token) -> Three {
    let (addr, key) = server;
    let mut ann = Session::join(addr, &key, "Ann", admin).await;
    let bob_key = Keypair::generate();
    let invite = ann.invite(false).await;
    let bob = (Session::log_in(addr, &key, &bob_key, &open("Bob", Some(invite))).await).unwrap();
    let invite = ann.invite(false).await;
    let cy = Session::join(addr, &key, "Cy", invite).await;
    Three {
        server,
        ann,
        bob,
        cy,
        bob_key,
    }
}

/// A reply shows one line of its original, one level deep, live, in a
/// history and in a page; one to a message its channel lacks is a plain
/// message.
#[tokio::test]
async fn a_reply_quotes_its_original_in_its_channel() {
    let (addr, key, admin) = start_with(&["Lobby", "Side"]).await;
    let Three {
        mut ann, mut bob, ..
    } = three((addr, key), admin).await;
    let first = says(&mut ann, text("when?", None)).await;
    let second = says(&mut bob, text("at 8", Some(first.seq))).await;
    // Bob hears Ann's own message first.
    let second = match second.seq == first.seq {
        true => heard(&mut bob).await,
        false => second,
    };
    assert_eq!(second.reply, quote(&first));
    let third = says(&mut ann, text("good", Some(second.seq))).await;
    let third = match third.seq == second.seq {
        true => heard(&mut ann).await,
        false => third,
    };
    assert_eq!(third.reply, quote(&second), "one level");
    let lost = says(&mut ann, text("to no one", Some(7))).await;
    assert_eq!(lost.reply, None);
    ann.send(ClientMsg::Say {
        channel: Some(SIDE),
        say_id: SayId::generate(),
        text: "elsewhere".into(),
        mentions: Vec::new(),
        image: None,
        file: None,
        command: None,
        reply: Some(first.seq),
        sticker: None,
    })
    .await;
    assert_eq!(heard(&mut ann).await.reply, None, "of another channel");

    let all = [first, second, third, lost];
    let invite = ann.invite(false).await;
    let mut dan = Session::join(addr, &key, "Dan", invite).await;
    assert_eq!(dan.history, all);
    assert_eq!(page(&mut dan, u64::MAX).await, (all.to_vec(), true));
}

/// Its author and an admin may recall a message, and no one else. Everyone
/// hears of it once, the quotes of it go, and the database keeps nothing it
/// said.
#[tokio::test]
async fn a_recall_takes_a_message_from_everyone_and_from_the_disk() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("chat.db");
    let (addr, key, admin) = start_at(&["Lobby"], &db).await;
    let Three {
        mut ann,
        mut bob,
        mut cy,
        ..
    } = three((addr, key), admin).await;
    let mine = says(&mut bob, text("secret of Bob", None)).await;
    let reply = says(&mut bob, text("more", Some(mine.seq))).await;
    let other = says(&mut bob, text("spam of Bob", None)).await;

    recalls(&mut cy, LOBBY, mine.seq).await;
    assert_eq!(denied(&mut cy).await, Denied::NotAdmin);
    // One the server lacks, and one named in the wrong channel.
    recalls(&mut bob, LOBBY, 7).await;
    recalls(&mut bob, SIDE, mine.seq).await;
    recalls(&mut bob, LOBBY, mine.seq).await;
    recalls(&mut bob, LOBBY, mine.seq).await;
    // Ann's comes second, whichever link the server reads first.
    wait_for(&db, "SELECT count(*) FROM chat WHERE recalled IS NOT NULL").await;
    recalls(&mut ann, LOBBY, other.seq).await;
    let of = |chat: &Chat, by, last: &Chat| Recall {
        channel: LOBBY,
        seq: chat.seq,
        by,
        last: last.seq,
    };
    let mut newest = 0;
    for who in [&mut ann, &mut bob, &mut cy] {
        let mut two = [recalled(who).await, recalled(who).await];
        assert!(two[0].1 < two[1].1, "the numbers go up");
        newest = two[1].1;
        two.sort_by_key(|(r, _)| r.seq);
        assert_eq!(two[0].0, of(&mine, RecalledBy::Author, &other));
        assert_eq!(two[1].0, of(&other, RecalledBy::Admin, &reply));
    }
    let left = vec![
        blank(&mine, RecalledBy::Author),
        Chat {
            reply: Some(Quote {
                seq: mine.seq,
                said: None,
            }),
            ..reply.clone()
        },
        blank(&other, RecalledBy::Admin),
    ];
    assert_eq!(page(&mut cy, u64::MAX).await, (left.clone(), true));
    assert_eq!(kept_text(&db), "|more|");

    let invite = ann.invite(false).await;
    let mut dan = Session::join(addr, &key, "Dan", invite).await;
    assert_eq!(dan.history, left);
    assert!(matches!(
        &dan.recalled,
        Some(ServerMsg::Recalled { recalls, newest: n, cut: false })
            if recalls.len() == 2 && *n == newest
    ));
    // A reply to it all the same: said, with a recalled quote.
    let late = says(&mut dan, text("what was it?", Some(mine.seq))).await;
    assert_eq!(
        late.reply,
        Some(Quote {
            seq: mine.seq,
            said: None
        })
    );
}

/// A login hears of the recalls after the last one it knows, also of those
/// from before the server started again, and the numbers go on from there.
#[tokio::test]
async fn a_login_hears_of_the_recalls_it_missed() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("chat.db");
    let (addr, key, admin, server) = start_running(&["Lobby"], &db).await;
    let t = three((addr, key), admin).await;
    let (mut ann, mut bob) = (t.ann, t.bob);
    let one = says(&mut bob, text("one", None)).await;
    let two = says(&mut bob, text("two", None)).await;
    recalls(&mut bob, LOBBY, one.seq).await;
    let (_, known) = recalled(&mut bob).await;
    drop(bob);
    recalls(&mut ann, LOBBY, two.seq).await;
    let newest = loop {
        let (recall, number) = recalled(&mut ann).await;
        if recall.seq == two.seq {
            break number;
        }
    };
    server.stop().await.unwrap();

    let again = Server::bind(
        "127.0.0.1:0",
        Keypair::generate(),
        vec!["Lobby".into()],
        &db,
    );
    let (addr, key, _server) = run(again.await.unwrap());
    let back = |recalled| {
        let open = Open::Session {
            name: "Bob".into(),
            avatar: None,
            invite: None,
            off: false,
            channel: None,
            recalled,
        };
        let me = &t.bob_key;
        async move { Session::log_in(addr, &key, me, &open).await.unwrap() }
    };
    let missed = ServerMsg::Recalled {
        recalls: vec![Recall {
            channel: LOBBY,
            seq: two.seq,
            by: RecalledBy::Admin,
            last: 0,
        }],
        newest,
        cut: false,
    };
    assert_eq!(back(known).await.recalled, Some(missed));
    let mut bob = back(newest).await;
    assert_eq!(bob.recalled, None);
    assert_eq!(
        bob.history,
        [
            blank(&one, RecalledBy::Author),
            blank(&two, RecalledBy::Admin)
        ]
    );
    let three = says(&mut bob, text("three", None)).await;
    assert!(three.seq > newest);
    recalls(&mut bob, LOBBY, three.seq).await;
    assert!(recalled(&mut bob).await.1 > three.seq);
}

/// A reply calls on its original's author as a mention does. A recall
/// takes a message from those it called on, and the channel's newest
/// message to read goes back to the one before.
#[tokio::test]
async fn a_login_reads_replies_to_it_and_no_recalled_mention() {
    let (addr, key, admin) = start_with(&["Lobby"]).await;
    let mut t = three((addr, key), admin).await;
    let mine = says(&mut t.bob, text("who comes?", None)).await;
    let own = says(&mut t.bob, text("I do", Some(mine.seq))).await;
    drop(t.bob);
    let at_bob = |words: &str| ClientMsg::Say {
        channel: Some(LOBBY),
        say_id: SayId::generate(),
        text: format!("@Bob {words}"),
        mentions: vec![Mention {
            user: UserId(*t.bob_key.public()),
            start: 0,
            end: 4,
        }],
        image: None,
        file: None,
        command: None,
        reply: None,
        sticker: None,
    };
    let mut said = Vec::new();
    for msg in [
        text("me", Some(mine.seq)),
        at_bob("yes"),
        at_bob("no"),
        text("later", Some(own.seq)),
    ] {
        t.cy.send(msg).await;
        said.push(loop {
            let chat = heard(&mut t.cy).await;
            if chat.from == t.cy.id {
                break chat;
            }
        });
    }
    // The mention, the newest message, and an original of a reply.
    for chat in [&said[2], &said[3], &own] {
        recalls(&mut t.ann, LOBBY, chat.seq).await;
    }
    while recalled(&mut t.ann).await.0.seq != own.seq {}
    let bob = Session::log_in(t.server.0, &t.server.1, &t.bob_key, &open("Bob", None)).await;
    let bob = bob.unwrap();
    let mentions: Vec<_> = bob.mentions.iter().map(|p| p.chat.seq).collect();
    assert_eq!(mentions, [said[0].seq, said[1].seq]);
    let read = bob.reads[0];
    assert_eq!((read.last, read.read), (said[1].seq, own.seq));
    assert!(
        read.tail >= said[3].seq,
        "the recalled line is still a line"
    );
}

/// A peer of revision 7 reads neither recalled messages nor recalls, and a
/// reply as a plain message. More recalled ones than a history holds hide
/// none of the messages before them, nor the newest message left.
#[tokio::test(start_paused = true)]
async fn a_revision_7_peer_reads_past_what_was_recalled() {
    held(async {
        let (addr, key, admin) = start_with(&["Lobby"]).await;
        let mut t = three((addr, key), admin).await;
        let dan = open("Dan", Some(t.ann.invite(false).await));
        let first = says(&mut t.cy, text("first", None)).await;
        let mut gone = Vec::new();
        for n in 0..HISTORY + 2 {
            gone.push(says(&mut t.cy, text(&format!("gone {n}"), None)).await);
            // Within the pace of reads.
            advance(RATE_WINDOW).await;
        }
        let last = says(&mut t.cy, text("last", Some(first.seq))).await;
        for chat in &gone {
            recalls(&mut t.cy, LOBBY, chat.seq).await;
            recalled(&mut t.cy).await;
            advance(RATE_WINDOW).await;
        }
        drop(t.bob);
        let (addr, key) = t.server;
        let mut bob = Session::log_in_as(addr, &key, &t.bob_key, &open("Bob", None), released(7))
            .await
            .unwrap();
        let plain = Chat {
            reply: None,
            ..last.clone()
        };
        assert_eq!(bob.history, [first.clone(), plain]);
        assert_eq!(bob.recalled, None);
        assert_eq!(page(&mut bob, last.seq).await, (vec![first.clone()], true));
        // Now all the lines the server keeps at hand are recalled ones.
        recalls(&mut t.cy, LOBBY, last.seq).await;
        assert_eq!(recalled(&mut t.cy).await.0.last, first.seq);
        let dan = Session::log_in(addr, &key, &Keypair::generate(), &dan).await;
        assert_eq!(dan.unwrap().reads[0].last, first.seq);
        recalls(&mut t.cy, LOBBY, first.seq).await;
        assert_eq!(recalled(&mut t.cy).await.0.last, 0);
        bob.send(ClientMsg::Members).await;
        loop {
            match bob.next().await {
                ServerMsg::Recalled { .. } => panic!("told of a recall"),
                ServerMsg::Members(_) => break,
                _ => {}
            }
        }
    })
    .await;
}

/// A message its author sends again after its recall, as when the link
/// dropped before the echo, comes to no one: the author gets it back
/// recalled, or refused before revision 8. That holds past the channel's
/// last messages too.
#[tokio::test(start_paused = true)]
async fn a_recalled_message_sent_again_is_not_said_again() {
    held(async {
        let (addr, key, admin) = start_with(&["Lobby"]).await;
        let mut t = three((addr, key), admin).await;
        let words = text("once", None);
        let once = says(&mut t.bob, words.clone()).await;
        recalls(&mut t.ann, LOBBY, once.seq).await;
        recalled(&mut t.bob).await;
        let blank = blank(&once, RecalledBy::Admin);
        assert_eq!(says(&mut t.bob, words.clone()).await, blank);
        for n in 0..HISTORY {
            says(&mut t.cy, text(&format!("{n}"), None)).await;
            advance(RATE_WINDOW).await;
        }
        drop(t.bob);
        let log_in = |hello| {
            let (addr, key) = t.server;
            let me = &t.bob_key;
            async move {
                let open = open("Bob", None);
                (Session::log_in_as(addr, &key, me, &open, hello).await).unwrap()
            }
        };
        let mut bob = log_in(howl_proto::Hello::ours()).await;
        assert_eq!(says(&mut bob, words.clone()).await, blank);
        drop(bob);
        let mut bob = log_in(released(7)).await;
        let ClientMsg::Say { say_id, .. } = words else {
            unreachable!()
        };
        bob.send(words.clone()).await;
        loop {
            match bob.next().await {
                ServerMsg::NotSaid(id) if id == say_id => break,
                ServerMsg::Chat { chat, .. } => panic!("said again: {chat:?}"),
                _ => {}
            }
        }
    })
    .await;
}

/// A recalled picture's files leave the server, but not one that another
/// message still names.
#[tokio::test]
async fn a_recalled_pictures_files_go_unless_another_message_names_them() {
    let (addr, key, admin) = start_with(&["Lobby"]).await;
    let mut t = three((addr, key), admin).await;
    let mut blobs = blob_link(addr, &key, &t.bob_key).await;
    let full = jpeg(640, 480, 9_000, 1);
    let thumbs = [2, 3].map(|seed| jpeg(320, 240, 3_000, seed));
    let mut said = Vec::new();
    // Two messages of one full picture, each with a thumbnail of its own.
    for thumb in &thumbs {
        for bytes in [&full, thumb] {
            assert_eq!(put(&mut blobs, bytes).await, BlobReply::Stored);
        }
        let ClientMsg::Say {
            say_id, channel, ..
        } = text("", None)
        else {
            unreachable!()
        };
        let picture = ClientMsg::Say {
            channel,
            say_id,
            text: String::new(),
            mentions: Vec::new(),
            image: Some(Picture {
                full: Hash::of(&full),
                thumb: Hash::of(thumb),
                width: 640,
                height: 480,
            }),
            file: None,
            command: None,
            reply: None,
            sticker: None,
        };
        said.push(says(&mut t.bob, picture).await);
    }
    let reply = says(&mut t.bob, text("look", Some(said[0].seq))).await;
    assert!(reply.reply.unwrap().said.unwrap().picture);
    let mut left = async |hash| get(&mut blobs, hash).await.is_some();
    recalls(&mut t.bob, LOBBY, said[0].seq).await;
    recalled(&mut t.bob).await;
    assert!(!left(Hash::of(&thumbs[0])).await);
    assert!(left(Hash::of(&full)).await, "the second message names it");
    recalls(&mut t.bob, LOBBY, said[1].seq).await;
    recalled(&mut t.bob).await;
    assert!(!left(Hash::of(&full)).await);
    assert!(!left(Hash::of(&thumbs[1])).await);
}

/// A deleted channel takes its messages along: a recall there finds nothing,
/// and one from before does no harm to a login, here or after a restart.
#[tokio::test]
async fn a_recall_in_a_deleted_channel_harms_no_one() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("chat.db");
    let (addr, key, admin, server) = start_running(&["Lobby", "Side"], &db).await;
    let mut ann = Session::join(addr, &key, "Ann", admin).await;
    let mut said = Vec::new();
    for words in ["one", "two"] {
        let ClientMsg::Say { say_id, text, .. } = text(words, None) else {
            unreachable!()
        };
        let aside = ClientMsg::Say {
            channel: Some(SIDE),
            say_id,
            text,
            mentions: Vec::new(),
            image: None,
            file: None,
            command: None,
            reply: None,
            sticker: None,
        };
        said.push(says(&mut ann, aside).await);
    }
    recalls(&mut ann, SIDE, said[0].seq).await;
    recalled(&mut ann).await;
    ann.send(ClientMsg::DeleteChannel(SIDE)).await;
    recalls(&mut ann, SIDE, said[1].seq).await;
    let here = says(&mut ann, text("here", None)).await;
    recalls(&mut ann, LOBBY, here.seq).await;
    let (last, newest) = recalled(&mut ann).await;
    assert_eq!((last.channel, last.seq), (LOBBY, here.seq));
    let open_dan = open("Dan", Some(ann.invite(false).await));
    let dan = Keypair::generate();
    let first = Session::log_in(addr, &key, &dan, &open_dan).await.unwrap();
    let blank = blank(&here, RecalledBy::Author);
    assert_eq!(first.history, std::slice::from_ref(&blank));
    drop((ann, first));
    server.stop().await.unwrap();

    let again = Server::bind(
        "127.0.0.1:0",
        Keypair::generate(),
        vec!["Lobby".into()],
        &db,
    );
    let (addr, key, _server) = run(again.await.unwrap());
    let back = Session::log_in(addr, &key, &dan, &open("Dan", None)).await;
    let back = back.unwrap();
    assert_eq!(back.history, [blank]);
    assert_eq!(
        back.recalled,
        Some(ServerMsg::Recalled {
            recalls: vec![last],
            newest,
            cut: false
        })
    );
}
