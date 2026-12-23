//! Chat and its history, seen from real sessions and from the database file.

use std::net::SocketAddr;
use std::time::Duration;

use crate::common::{
    Session, handshake, held, open, start_at, start_running, start_with, wait_for,
};
use howl_proto::{
    ChannelId, ChannelRead, Chat, ClientMsg, CloseReason, HISTORY, KEPT_MENTIONS, Keypair,
    MAX_CHAT_CHARS, Mention, PAGE, PAGE_BURST, PAGE_WINDOW, Posted, PublicKey, RATE_BURST,
    RATE_WINDOW, SayId, ServerMsg, Token, UserId, now_ms,
};
use howl_server::Server;
use rusqlite::Connection;
use tokio::time::advance;

const LOBBY: ChannelId = ChannelId(1);
const SIDE: ChannelId = ChannelId(2);

/// `who` in `channel` says `text`; it and each of `seen` read up to it.
/// Returns the chat as the server stamped it.
async fn says(
    who: &mut Session,
    channel: ChannelId,
    text: &str,
    seen: &mut [&mut Session],
) -> Chat {
    who.send(ClientMsg::Say {
        channel: None,
        say_id: SayId::generate(),
        text: text.into(),
        mentions: Vec::new(),
        image: None,
        file: None,
        command: None,
        reply: None,
        sticker: None,
    })
    .await;
    let mut stamped = None;
    for member in std::iter::once(who).chain(seen.iter_mut().map(|m| &mut **m)) {
        loop {
            if let ServerMsg::Chat { channel: c, chat } = member.next().await
                && chat.text == text
            {
                assert_eq!(c, channel, "the chat came with the wrong channel");
                stamped.get_or_insert(chat);
                break;
            }
        }
    }
    stamped.unwrap()
}

async fn moves(who: &mut Session, channel: ChannelId) -> Vec<Chat> {
    who.send(ClientMsg::Move(channel)).await;
    who.until(&ServerMsg::Moved {
        id: who.id,
        channel,
        by: None,
    })
    .await;
    match who.next().await {
        ServerMsg::History {
            channel: c, chats, ..
        } if c == channel => chats,
        other => panic!("no History after the move: {other:?}"),
    }
}

/// Every member reads every channel: a chat reaches all those online, with
/// its channel and the server's stamp.
#[tokio::test(start_paused = true)]
async fn chat_reaches_every_member_with_its_channel_and_the_servers_stamp() {
    held(async {
        let (addr, key, admin) = start_with(&["Lobby", "Side"]).await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let bob_inv = ann.invite(false).await;
        let cy_inv = ann.invite(false).await;
        let mut bob = Session::join(addr, &key, "Bob", bob_inv).await;
        let mut cy = Session::join(addr, &key, "Cy", cy_inv).await;
        moves(&mut cy, SIDE).await;

        let before = now_ms();
        let chat = says(&mut bob, LOBBY, "hi", &mut [&mut ann, &mut cy]).await;
        assert_eq!((chat.from, chat.name.as_str()), (bob.id, "Bob"));
        assert!((before..=now_ms()).contains(&chat.at));
        says(&mut cy, SIDE, "side", &mut [&mut ann, &mut bob]).await;
    })
    .await;
}

/// A login tells each channel's newest message, the newest its user read
/// there, and the messages after that which mention them. A new member
/// has read all before them, a member their own messages; a mark never
/// goes past the channel's newest, and stays through a restart.
#[tokio::test]
async fn a_login_tells_what_its_user_read_and_the_mentions_they_did_not() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("chat.db");
    let (addr, key, admin, server) = start_running(&["Lobby", "Side"], &db).await;
    let mut ann = Session::join(addr, &key, "Ann", admin).await;
    let first = says(&mut ann, LOBBY, "before Bob", &mut []).await;
    let bob_inv = ann.invite(false).await;
    let bob_key = Keypair::generate();
    let log_in = |invite| {
        let open = open("Bob", invite);
        let key = &key;
        let bob_key = &bob_key;
        async move { Session::log_in(addr, key, bob_key, &open).await.unwrap() }
    };
    let bob = log_in(Some(bob_inv)).await;
    // Presence lines move each channel's tail, which this test leaves out.
    let read = |channel, last, read| (channel, last, read);
    let reads = |reads: &[ChannelRead]| -> Vec<_> {
        (reads.iter())
            .map(|r| (r.channel, r.last, r.read))
            .collect()
    };
    assert_eq!(
        reads(&bob.reads),
        [read(LOBBY, first.seq, first.seq), read(SIDE, 0, 0)]
    );
    let at_bob = Mention {
        user: bob.id,
        start: 0,
        end: 4,
    };
    let to_bob = |text: &str| ClientMsg::Say {
        channel: None,
        say_id: SayId::generate(),
        text: text.into(),
        mentions: vec![at_bob],
        image: None,
        file: None,
        command: None,
        reply: None,
        sticker: None,
    };
    moves(&mut ann, SIDE).await;
    let mut mentioned = Vec::new();
    for text in ["@Bob one", "@Bob two"] {
        ann.send(to_bob(text)).await;
        mentioned.push(loop {
            if let ServerMsg::Chat { chat, .. } = ann.next().await {
                break chat;
            }
        });
    }
    let last = says(&mut ann, SIDE, "plain", &mut []).await;
    let mut bob = bob;
    bob.send(ClientMsg::Read {
        channel: SIDE,
        seq: mentioned[0].seq,
    })
    .await;
    bob.send(ClientMsg::Ping).await;
    bob.until(&ServerMsg::Pong).await;
    drop(bob);
    let mut bob = log_in(None).await;
    let posted = |chat: &Chat| Posted {
        channel: SIDE,
        chat: chat.clone(),
    };
    assert_eq!(
        reads(&bob.reads),
        [
            read(LOBBY, first.seq, first.seq),
            read(SIDE, last.seq, mentioned[0].seq)
        ]
    );
    assert_eq!(bob.mentions, [posted(&mentioned[1])], "the one not read");
    bob.send(ClientMsg::Read {
        channel: LOBBY,
        seq: u64::MAX,
    })
    .await;
    wait_for(
        &db,
        &format!("SELECT count(*) FROM read WHERE seq = {}", first.seq),
    )
    .await;
    drop((ann, bob));
    server.stop().await.unwrap();

    let (addr, key, _, _server) = start_running(&["Lobby", "Side"], &db).await;
    let bob = Session::log_in(addr, &key, &bob_key, &open("Bob", None))
        .await
        .unwrap();
    assert_eq!(
        reads(&bob.reads),
        [
            read(LOBBY, first.seq, first.seq),
            read(SIDE, last.seq, mentioned[0].seq)
        ],
        "kept, and the Lobby's at its newest"
    );
    assert_eq!(
        bob.mentions,
        [posted(&mentioned[1])],
        "read back from the database"
    );
}

/// `who` says `n` messages in their channel that mention `whom`, within the
/// rate, and gets them back as the server stamped them.
async fn mentions(who: &mut Session, whom: UserId, text: &str, n: usize) -> Vec<Chat> {
    let mut stamped = Vec::new();
    for i in 0..n {
        if i % RATE_BURST == 0 {
            advance(RATE_WINDOW).await;
        }
        who.send(ClientMsg::Say {
            channel: None,
            say_id: SayId::generate(),
            text: format!("@Bob {text} {i}"),
            mentions: vec![Mention {
                user: whom,
                start: 0,
                end: 4,
            }],
            image: None,
            file: None,
            command: None,
            reply: None,
            sticker: None,
        })
        .await;
        stamped.push(loop {
            if let ServerMsg::Chat { chat, .. } = who.next().await {
                break chat;
            }
        });
    }
    advance(RATE_WINDOW).await;
    stamped
}

/// Bob, a member who is offline, has one mention in the Lobby and then
/// `KEPT_MENTIONS` in Side: his key, Ann online in Side, the Lobby one.
async fn mentioned_in_two_channels(
    addr: SocketAddr,
    key: &PublicKey,
    admin: Token,
) -> (Keypair, Session, Chat) {
    let mut ann = Session::join(addr, key, "Ann", admin).await;
    let bob_key = Keypair::generate();
    let bob_inv = ann.invite(false).await;
    let bob = Session::log_in(addr, key, &bob_key, &open("Bob", Some(bob_inv)))
        .await
        .unwrap();
    let bob_id = bob.id;
    drop(bob);
    let lobby = mentions(&mut ann, bob_id, "lobby", 1).await.remove(0);
    moves(&mut ann, SIDE).await;
    mentions(&mut ann, bob_id, "side", KEPT_MENTIONS).await;
    (bob_key, ann, lobby)
}

/// Once its user read the channel of their newest mentions, a login still
/// tells the older one they did not read in another channel.
#[tokio::test(start_paused = true)]
async fn a_login_tells_a_mention_older_than_the_newest_ones_read() {
    held(async {
        let (addr, key, admin) = start_with(&["Lobby", "Side"]).await;
        let (bob_key, _ann, lobby) = mentioned_in_two_channels(addr, &key, admin).await;
        let mut bob = Session::log_in(addr, &key, &bob_key, &open("Bob", None))
            .await
            .unwrap();
        bob.send(ClientMsg::Read {
            channel: SIDE,
            seq: u64::MAX,
        })
        .await;
        bob.send(ClientMsg::Ping).await;
        bob.until(&ServerMsg::Pong).await;
        drop(bob);

        let bob = Session::log_in(addr, &key, &bob_key, &open("Bob", None))
            .await
            .unwrap();
        let unread = Posted {
            channel: LOBBY,
            chat: lobby,
        };
        assert_eq!(bob.mentions, [unread], "the Lobby's, still unread");
    })
    .await;
}

/// Once the channel of a user's newest mentions is deleted, a login still
/// tells the older one in another channel.
#[tokio::test(start_paused = true)]
async fn a_login_tells_a_mention_older_than_those_of_a_channel_deleted() {
    held(async {
        let (addr, key, admin) = start_with(&["Lobby", "Side"]).await;
        let (bob_key, mut ann, lobby) = mentioned_in_two_channels(addr, &key, admin).await;
        ann.send(ClientMsg::DeleteChannel(SIDE)).await;
        ann.send(ClientMsg::Ping).await;
        ann.until(&ServerMsg::Pong).await;

        let bob = Session::log_in(addr, &key, &bob_key, &open("Bob", None))
            .await
            .unwrap();
        let unread = Posted {
            channel: LOBBY,
            chat: lobby,
        };
        assert_eq!(bob.mentions, [unread], "the Lobby's, still unread");
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn history_on_entry_is_the_channels_last_messages_in_order() {
    held(async {
        let (addr, key, admin) = start_with(&["Lobby", "Side"]).await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let sent: Vec<String> = (0..HISTORY + 3).map(|n| format!("m{n}")).collect();
        let mut stamped = Vec::new();
        for batch in sent.chunks(RATE_BURST) {
            for text in batch {
                stamped.push(says(&mut ann, LOBBY, text, &mut []).await);
            }
            advance(RATE_WINDOW).await;
        }
        let last = stamped[3..].to_vec();

        let bob_inv = ann.invite(false).await;
        let mut bob = Session::join(addr, &key, "Bob", bob_inv).await;
        assert_eq!(bob.history, last, "the history on login");
        assert!(bob.history.is_sorted_by_key(|c| c.at));
        assert_eq!(moves(&mut bob, SIDE).await, []);
        let side = says(&mut bob, SIDE, "side", &mut []).await;
        assert_eq!(moves(&mut ann, SIDE).await, [side]);
        assert_eq!(moves(&mut bob, LOBBY).await, last, "the history on a move");
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_chat_out_of_bounds_ends_the_link() {
    held(async {
        let (addr, key, admin) = start_with(&["Lobby"]).await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        for bad in [
            "a".repeat(MAX_CHAT_CHARS + 1),
            String::new(),
            " \n ".into(),
            "a\u{7}b".into(),
        ] {
            let bob_inv = ann.invite(false).await;
            let mut bob = Session::join(addr, &key, "Bob", bob_inv).await;
            bob.send(ClientMsg::Say {
                channel: None,
                say_id: SayId::generate(),
                text: bad,
                mentions: Vec::new(),
                image: None,
                file: None,
                command: None,
                reply: None,
                sticker: None,
            })
            .await;
            assert_eq!(bob.next().await, ServerMsg::Closed(CloseReason::BadMessage));
            ann.until(&ServerMsg::Left(bob.id)).await;
        }
        let longest = "名".repeat(MAX_CHAT_CHARS);
        says(&mut ann, LOBBY, &longest, &mut []).await;
    })
    .await;
}

#[tokio::test]
async fn history_and_seqs_survive_a_restart_and_follow_the_channel_name() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("chat.db");
    let (addr, key, admin, running) = start_running(&["Lobby", "Side"], &db).await;
    // Three senders, each within its own rate.
    let mut ann = Session::join(addr, &key, "Ann", admin).await;
    let bob_inv = ann.invite(false).await;
    let cy_inv = ann.invite(false).await;
    let mut senders = [
        ann,
        Session::join(addr, &key, "Bob", bob_inv).await,
        Session::join(addr, &key, "Cy", cy_inv).await,
    ];
    let mut sent = Vec::new();
    for n in 0..HISTORY + 2 {
        let who = &mut senders[n % 3];
        sent.push(says(who, LOBBY, &format!("kept {n}"), &mut []).await);
    }
    let last = format!(
        "SELECT count(*) FROM chat WHERE text = 'kept {}'",
        HISTORY + 1
    );
    wait_for(&db, &last).await;
    drop(senders);
    running.stop().await.unwrap();

    // A second server on the same file: the database keeps its channels,
    // as the flags only make those of a new one.
    let (addr, key, dee_inv) = start_at(&["Other"], &db).await;
    let mut dee = Session::join(addr, &key, "Dee", dee_inv).await;
    let names: Vec<_> = dee
        .server
        .channels
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(names, ["Lobby", "Side"]);
    assert_eq!(dee.history, sent[2..]);
    // The seq names a message for good: it rises, and a restart never
    // gives one again.
    assert!(sent.windows(2).all(|w| w[0].seq < w[1].seq));
    let after = says(&mut dee, LOBBY, "after", &mut []).await;
    assert!(after.seq > sent.last().unwrap().seq);
}

/// A client sends a message again when its link dropped before the echo.
/// The server took it once: the sender alone gets that copy back, also
/// after a restart. The same `say_id` from another member is a message
/// of its own.
#[tokio::test]
async fn a_say_sent_again_gets_back_the_message_taken_before() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("chat.db");
    let (addr, key, admin, running) = start_running(&["Lobby"], &db).await;
    let ann_key = Keypair::generate();
    let log_in = |addr, key, invite| {
        let ann_key = &ann_key;
        async move {
            let open = open("Ann", invite);
            Session::log_in(addr, &key, ann_key, &open).await.unwrap()
        }
    };
    let mut ann = log_in(addr, key, Some(admin)).await;
    let bob_inv = ann.invite(false).await;
    let mut bob = Session::join(addr, &key, "Bob", bob_inv).await;
    let say_id = SayId::generate();
    let say = |text: &str| ClientMsg::Say {
        channel: None,
        say_id,
        text: text.into(),
        mentions: Vec::new(),
        image: None,
        file: None,
        command: None,
        reply: None,
        sticker: None,
    };
    ann.send(say("once")).await;
    let taken = loop {
        if let ServerMsg::Chat { chat, .. } = ann.next().await {
            break chat;
        }
    };
    assert_eq!((taken.from, taken.say_id), (ann.id, say_id));
    let again = ServerMsg::Chat {
        channel: LOBBY,
        chat: taken.clone(),
    };
    bob.until(&again).await;

    ann.send(say("once")).await;
    assert_eq!(ann.answer().await, again);
    bob.send(ClientMsg::Ping).await;
    assert_eq!(bob.answer().await, ServerMsg::Pong, "no second message");
    bob.send(say("bob's")).await;
    let ServerMsg::Chat { chat: bobs, .. } = bob.answer().await else {
        panic!("no Chat");
    };
    assert_eq!((bobs.from, bobs.say_id), (bob.id, say_id));
    assert!(bobs.seq > taken.seq);

    wait_for(&db, "SELECT count(*) FROM chat WHERE text = 'bob''s'").await;
    drop((ann, bob));
    running.stop().await.unwrap();
    let (addr, key, _) = start_at(&["Lobby"], &db).await;
    let mut ann = log_in(addr, key, None).await;
    ann.send(say("once")).await;
    assert_eq!(ann.answer().await, again, "the database keeps the say_id");
}

/// The chat messages the server holds for its database, which it does not
/// export.
const WRITES: usize = 128;

/// Sends a `Say` of `text` from `who`, and gives its `say_id`.
async fn send_say(who: &mut Session, text: &str) -> SayId {
    let say_id = SayId::generate();
    who.send(ClientMsg::Say {
        channel: None,
        say_id,
        text: text.into(),
        mentions: Vec::new(),
        image: None,
        file: None,
        command: None,
        reply: None,
        sticker: None,
    })
    .await;
    say_id
}

/// Reads `who`'s next `n` chat messages, and gives their texts.
async fn chat_texts(who: &mut Session, n: usize) -> Vec<String> {
    let mut texts = Vec::new();
    while texts.len() < n {
        if let ServerMsg::Chat { chat, .. } = who.next().await {
            texts.push(chat.text);
        }
    }
    texts
}

/// While the database stalls, voice still flows and the hub still answers.
/// It holds `WRITES` chat messages, which no one hears yet, and refuses
/// the rest with `SayBusy`. Once the database takes them, everyone hears
/// them in order.
#[tokio::test(start_paused = true)]
async fn a_stalled_database_holds_up_no_voice_and_chat_waits_for_it() {
    held(async {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("chat.db");
        let (addr, key, admin) = start_at(&["Lobby"], &db).await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let bob_inv = ann.invite(false).await;
        let mut bob = Session::join(addr, &key, "Bob", bob_inv).await;
        let lock = Connection::open(&db).unwrap();
        lock.execute_batch("BEGIN EXCLUSIVE").unwrap();

        // More than the hub holds. SQLite waits 5 s for a lock, so a
        // server that waits for the disk takes longer than this.
        let start = std::time::Instant::now();
        for n in 0..WRITES + RATE_BURST {
            // A Say and a Ping each: two links send at most four in a
            // window.
            if n % 4 == 0 {
                advance(RATE_WINDOW).await;
            }
            // Each takes turns, so neither link sits idle.
            let who = if n % 2 == 0 { &mut ann } else { &mut bob };
            let say_id = send_say(who, &format!("while stalled {n}")).await;
            if n >= WRITES {
                assert_eq!(who.answer().await, ServerMsg::SayBusy(say_id));
            }
            // The hub took the Say before the Ping, and answered it with
            // nothing while it waits for the disk.
            who.send(ClientMsg::Ping).await;
            assert_eq!(who.answer().await, ServerMsg::Pong);
        }
        // The clock passed the life of Bob's voice address, which a client
        // keeps alive every few seconds.
        bob.voice.keepalive().await;
        ann.voice.say("still talking").await;
        assert_eq!(
            bob.voice.hear().await,
            (ann.voice.id, "still talking".into())
        );
        assert!(start.elapsed() < Duration::from_secs(4));
        lock.execute_batch("COMMIT").unwrap();
        let sent: Vec<_> = (0..WRITES).map(|n| format!("while stalled {n}")).collect();
        assert_eq!(chat_texts(&mut ann, WRITES).await, sent);
        assert_eq!(chat_texts(&mut bob, WRITES).await, sent);
    })
    .await;
}

/// A message the database refuses alone reaches no one: its author hears
/// `SayBusy`. No session drops, and the next message lands, on the disk
/// before anyone hears of it.
#[tokio::test]
async fn a_failed_write_reaches_no_one_drops_no_session_and_later_writes_land() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("chat.db");
    let (addr, key, admin) = start_at(&["Lobby"], &db).await;
    let mut ann = Session::join(addr, &key, "Ann", admin).await;
    let bob_inv = ann.invite(false).await;
    let mut bob = Session::join(addr, &key, "Bob", bob_inv).await;
    let file = Connection::open(&db).unwrap();
    file.execute_batch(
        "CREATE TRIGGER refuse BEFORE INSERT ON chat
         WHEN NEW.text = 'lost'
         BEGIN
             SELECT RAISE(ABORT, 'refused by the test');
         END;",
    )
    .unwrap();

    let lost = send_say(&mut ann, "lost").await;
    assert_eq!(ann.answer().await, ServerMsg::SayBusy(lost));
    send_say(&mut ann, "saved").await;
    assert_eq!(chat_texts(&mut ann, 1).await, ["saved"]);
    assert_eq!(chat_texts(&mut bob, 1).await, ["saved"]);
    let count = |text: &str| -> i64 {
        let sql = format!("SELECT count(*) FROM chat WHERE text = '{text}'");
        file.query_row(&sql, [], |row| row.get(0)).unwrap()
    };
    assert_eq!((count("lost"), count("saved")), (0, 1));
    ann.voice.say("still talking").await;
    assert_eq!(
        bob.voice.hear().await,
        (ann.voice.id, "still talking".into())
    );
}

/// A mention names a member by id, and stays with its message in the
/// database; one of someone who is no member marks nothing.
#[tokio::test]
async fn mentions_of_members_stay_with_their_message() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("chat.db");
    let (addr, key, admin, server) = start_running(&["Lobby"], &db).await;
    let mut ann = Session::join(addr, &key, "Ann", admin).await;
    let bob_inv = ann.invite(false).await;
    let mut bob = Session::join(addr, &key, "Bob", bob_inv).await;
    let at = |user, start, end| Mention { user, start, end };
    let text = "@Bob @Zed hi";
    let stranger = UserId([9; 32]);
    ann.send(ClientMsg::Say {
        channel: None,
        say_id: SayId::generate(),
        text: text.into(),
        mentions: vec![at(bob.id, 0, 4), at(stranger, 5, 9)],
        image: None,
        file: None,
        command: None,
        reply: None,
        sticker: None,
    })
    .await;
    let chat = loop {
        if let ServerMsg::Chat { chat, .. } = bob.next().await {
            break chat;
        }
    };
    assert_eq!(chat.mentions, [at(bob.id, 0, 4)]);
    wait_for(&db, "SELECT count(*) FROM mention").await;
    drop((ann, bob));
    server.stop().await.unwrap();

    let (addr, key, admin, _server) = start_running(&["Lobby"], &db).await;
    let cy = Session::join(addr, &key, "Cy", admin).await;
    assert_eq!(cy.history, [chat], "read back from the database");
}

#[tokio::test]
async fn a_database_of_another_schema_is_refused_by_name() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("chat.db");
    let bind = || {
        let channels = vec!["Lobby".into()];
        Server::bind("127.0.0.1:0", Keypair::generate(), channels, &db)
    };
    let file = Connection::open(&db).unwrap();
    let schema = |file: &Connection| -> (i32, String, String) {
        let version = file.pragma_query_value(None, "user_version", |row| row.get(0));
        let sql = "SELECT group_concat(name) FROM sqlite_schema";
        let names = file.query_row(sql, [], |row| row.get(0));
        let journal = file.pragma_query_value(None, "journal_mode", |row| row.get(0));
        (version.unwrap(), names.unwrap(), journal.unwrap())
    };
    // A file with tables but no version is another program's. An older
    // version is from before the first release, a newer one from a later
    // server.
    file.execute_batch("CREATE TABLE note (text TEXT)").unwrap();
    for other in [0, -1, 6, 14] {
        file.pragma_update(None, "user_version", other).unwrap();
        let e = bind().await.err().unwrap();
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidData);
        assert!(e.to_string().contains(&db.display().to_string()), "{e}");
        let kept = (other, "note".into(), "delete".into());
        assert_eq!(schema(&file), kept, "left as it was");
    }
}

#[tokio::test]
async fn a_stop_ends_every_link_and_first_saves_the_chat_waiting_for_the_disk() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("chat.db");
    let (addr, key, admin, server) = start_running(&["Lobby"], &db).await;
    let mut ann = Session::join(addr, &key, "Ann", admin).await;
    // Holds the writes back until just before the stop.
    let file = Connection::open(&db).unwrap();
    file.execute_batch("BEGIN IMMEDIATE").unwrap();
    for n in 0..3 {
        send_say(&mut ann, &format!("kept {n}")).await;
    }
    ann.send(ClientMsg::Ping).await;
    assert_eq!(ann.answer().await, ServerMsg::Pong, "the hub took them");
    let mut logging_in = handshake(addr, &key, &Keypair::generate()).await;
    file.execute_batch("COMMIT").unwrap();
    server.stop().await.unwrap();

    // The disk may keep them before the stop, and Ann hear of them.
    loop {
        match ann.link.recv::<ServerMsg>().await {
            Ok(ServerMsg::Chat { .. }) => {}
            Ok(other) => panic!("{other:?}"),
            Err(_) => break,
        }
    }
    // A live link would answer this with `Closed(BadMessage)`.
    let _ = logging_in.send(&ClientMsg::Ping).await;
    assert!(logging_in.recv::<ServerMsg>().await.is_err());
    let kept: i64 = file
        .query_row("SELECT count(*) FROM chat", [], |row| row.get(0))
        .unwrap();
    assert_eq!(kept, 3);
    let wal = std::fs::metadata(dir.path().join("chat.db-wal")).map_or(0, |m| m.len());
    assert_eq!(wal, 0, "the history is not all in the main file");
}

/// The page that `who` gets for `channel` before `before`.
async fn page(who: &mut Session, channel: ChannelId, before: u64) -> (Vec<Chat>, bool) {
    who.send(ClientMsg::Page { channel, before }).await;
    match who.answer().await {
        ServerMsg::Page {
            channel: c,
            before: b,
            chats,
            start,
            ..
        } if (c, b) == (channel, before) => (chats, start),
        other => panic!("no Page: {other:?}"),
    }
}

/// Pages back from the history reach the channel's first message, each
/// oldest first and with no gap or overlap, in any channel; more pages
/// than the budget wait for the window.
#[tokio::test(start_paused = true)]
async fn pages_reach_back_to_the_first_message_within_a_budget() {
    held(async {
        let (addr, key, admin) = start_with(&["Lobby", "Side"]).await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let total = HISTORY + 2 * PAGE + 3;
        let mut stamped = Vec::new();
        for batch in (0..total).collect::<Vec<_>>().chunks(RATE_BURST) {
            for n in batch {
                stamped.push(says(&mut ann, LOBBY, &format!("m{n}"), &mut []).await);
            }
            advance(RATE_WINDOW).await;
        }
        let bob_inv = ann.invite(false).await;
        let mut bob = Session::join(addr, &key, "Bob", bob_inv).await;
        assert_eq!(bob.history, stamped[total - HISTORY..]);
        moves(&mut bob, SIDE).await;

        let mut seen = bob.history.clone();
        let mut pages = 0;
        loop {
            let (chats, start) = page(&mut bob, LOBBY, seen[0].seq).await;
            pages += 1;
            seen.splice(0..0, chats);
            if start {
                break;
            }
        }
        assert_eq!(pages, 3);
        assert_eq!(seen, stamped);
        assert_eq!(page(&mut bob, LOBBY, stamped[0].seq).await, (vec![], true));
        assert_eq!(
            page(&mut bob, ChannelId(99), u64::MAX).await,
            (vec![], true)
        );

        // Bob spent 5 pages within the window. The rest of the budget goes
        // at once, and the page after waits for the window.
        let last = stamped[total - 1].seq;
        for _ in 5..PAGE_BURST {
            assert_eq!(page(&mut bob, LOBBY, last).await.0.len(), PAGE);
        }
        bob.send(ClientMsg::Page {
            channel: LOBBY,
            before: last,
        })
        .await;
        let pause = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(200)));
        tokio::select! {
            msg = bob.next() => panic!("a page beyond the budget went at once: {msg:?}"),
            _ = pause => {}
        }
        advance(PAGE_WINDOW).await;
        assert!(matches!(bob.answer().await, ServerMsg::Page { .. }));
    })
    .await;
}
