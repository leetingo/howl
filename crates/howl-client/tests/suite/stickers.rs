//! Stickers between clients of a real server.

use crate::common::{TestServer, User, photo};
use howl_client::{
    Action, AdminChange, ChannelId, ImgState, Message, NewSticker, NotAdded, ServerKey, Source,
    Sticker, Token,
};
use howl_proto::{Hello, Keypair, Open, RELEASES, STICKERS_REV, ServerMsg};

const LOBBY: ChannelId = ChannelId(1);

fn answer<T>(told: impl Future<Output = T>) -> T {
    let rt = tokio::runtime::Builder::new_current_thread().build();
    rt.unwrap().block_on(told)
}

/// Adds the sticker the core makes of a photo, to a server's set or to
/// 我的表情.
fn add(user: &User, to: Option<ServerKey>, seed: u8) -> Result<(), NotAdded> {
    let image = NewSticker::Image(Source::Bytes(photo(640, 400, seed)));
    answer(user.client.add_sticker(to, image))
}

/// The set of `of`, or 我的表情, of which every file is here.
fn ready(user: &User, of: Option<ServerKey>) -> Option<Vec<Sticker>> {
    let set = user.stickers.get(&of).map_or(&[][..], |s| s);
    let here = |s: &howl_client::ShownSticker| {
        matches!(&s.state, ImgState::Ready(path) if path.exists()).then_some(s.sticker)
    };
    set.iter().map(here).collect()
}

fn messages(user: &User, key: ServerKey) -> &[Message] {
    (user.chats.get(&key).and_then(Option::as_ref)).map_or(&[], |c| &c.messages)
}

/// The stickers of the messages the server has, each with its file here;
/// `None` for a message without one.
fn said(user: &User, key: ServerKey) -> Vec<Option<Sticker>> {
    let sent = messages(user, key).iter().filter(|m| m.seq.is_some());
    sent.map(|m| {
        let sticker = m.sticker.as_ref()?;
        matches!(sticker.state, ImgState::Ready(_)).then_some(sticker.sticker)
    })
    .collect()
}

fn say(user: &mut User, key: ServerKey, sticker: Sticker) {
    let before = said(user, key).len();
    let kept = answer(user.client.say_sticker(key, LOBBY, sticker, None));
    assert_eq!(kept, Ok(()));
    user.until("the sticker sent", |u| {
        let all = said(u, key);
        all.len() > before && all.last() == Some(&Some(sticker))
    });
}

/// What a client of the release before stickers reads of Lobby at its
/// login: each message's text and whether it has a picture, in order. The
/// server closes no link and sends nothing it cannot read.
fn an_older_client_reads(server: &TestServer, invite: Token) -> Vec<(String, bool)> {
    let last = RELEASES.iter().rev().find(|r| r.rev == STICKERS_REV - 1);
    let first = RELEASES.iter().find(|r| r.rev == STICKERS_REV - 1);
    let hello = Hello {
        rev: STICKERS_REV - 1,
        min_rev: STICKERS_REV - 1,
        version: last.unwrap().version,
        min_version: first.unwrap().version,
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    rt.unwrap().block_on(async {
        let stream = tokio::net::TcpStream::connect(server.addr).await.unwrap();
        let me = Keypair::generate();
        let link = howl_proto::connect_as(stream, &me, &server.key().0, hello).await;
        let mut link = link.unwrap();
        let open = Open::Session {
            name: "Old".into(),
            avatar: None,
            invite: Some(invite),
            off: false,
            channel: None,
            recalled: 0,
        };
        link.send(&open).await.unwrap();
        loop {
            if let ServerMsg::History { chats, .. } = link.recv().await.unwrap() {
                let read = chats.into_iter().map(|c| (c.text, c.image.is_some()));
                return read.collect();
            }
        }
    })
}

/// Ann, an admin, keeps the server's set, and Bob, a member, says one of it
/// and one of his own, which Ann keeps. His recall takes neither from her,
/// nor a sticker out of the set from the messages. Both hold the same after
/// the server and they start again, the set's bytes outlast an eviction, and
/// a client from before stickers reads the rest of the chat.
#[test]
fn stickers_reach_everyone_and_last_where_they_are_kept() {
    let mut server = TestServer::members_only(&["Lobby"]);
    let key = server.key();
    let dirs = [(); 3].map(|()| tempfile::tempdir().unwrap());
    let mut ann = User::start(dirs[0].path(), "Ann", &[]);
    ann.act(server.add_with(server.admin));
    ann.connect(key);
    let mut invites: Vec<Token> = Vec::new();
    for n in 1..=3 {
        ann.act(Action::CreateInvite {
            server: key,
            days: 1,
            admin: false,
            request: 0,
        });
        ann.until("an invite", |u| u.invites.len() == n);
        invites.extend(ann.invites.last().unwrap().token);
    }
    let mut bob = User::start(dirs[1].path(), "Bob", &[]);
    bob.act(server.add_with(invites.pop()));
    bob.connect(key);

    let rights = |u: &User| u.room(key).unwrap().rights;
    assert!(rights(&ann).manage_stickers);
    assert!(rights(&bob).send_stickers && !rights(&bob).manage_stickers);
    assert_eq!(add(&bob, Some(key), 1), Err(NotAdded::NotAdmin));
    let text = NewSticker::Image(Source::Bytes(b"no image".to_vec()));
    let refused = answer(ann.client.add_sticker(Some(key), text));
    assert!(matches!(refused, Err(NotAdded::Image(_))), "{refused:?}");
    for seed in [1, 2] {
        assert_eq!(add(&ann, Some(key), seed), Ok(()));
    }
    bob.until("the set", |u| {
        u.stickers.get(&Some(key)).is_some_and(|s| s.len() == 2)
    });
    assert_eq!(ready(&bob, Some(key)), None, "not opened yet");
    bob.act(Action::OpenStickers(key));
    for user in [&mut ann, &mut bob] {
        user.until("the set's files", |u| {
            ready(u, Some(key)).is_some_and(|s| s.len() == 2)
        });
    }
    let set = ready(&bob, Some(key)).unwrap();
    assert_eq!(ready(&ann, Some(key)).unwrap(), set);

    say(&mut bob, key, set[0]);
    assert_eq!(add(&bob, None, 3), Ok(()));
    bob.until("his own", |u| ready(u, None).is_some_and(|s| s.len() == 1));
    let his = ready(&bob, None).unwrap()[0];
    say(&mut bob, key, his);
    ann.until("both stickers", |u| {
        said(u, key) == [Some(set[0]), Some(his)]
    });
    let shown = NewSticker::Shown(his);
    assert_eq!(answer(ann.client.add_sticker(None, shown)), Ok(()));
    ann.until("his among hers", |u| ready(u, None) == Some(vec![his]));

    let mine = messages(&bob, key).iter().filter(|m| m.sticker.is_some());
    for id in mine.map(|m| m.id) {
        bob.act(Action::Recall(id));
    }
    let remove = AdminChange::RemoveSticker(set[1].hash);
    ann.act(Action::Admin {
        server: key,
        change: remove,
    });
    for user in [&mut ann, &mut bob] {
        user.until("the recalls and the change", |u| {
            said(u, key) == [None, None] && ready(u, Some(key)) == Some(vec![set[0]])
        });
    }
    // The server let his go with its message: she uploads it again.
    say(&mut ann, key, his);
    let kept = answer(ann.client.say(key, LOBBY, "hi".into(), None, None));
    assert_eq!(kept, Ok(()));

    let both = |u: &User| said(u, key) == [None, None, Some(his), None];
    bob.until("hers", both);
    drop((ann, bob));
    server.stop();
    // Room for the set and two pictures or so.
    server.blob_quota = Some(150_000);
    server.run();
    let [mut ann, mut bob] = [0, 1].map(|n| User::open(dirs[n].path()));
    for user in [&mut ann, &mut bob] {
        user.connect(key);
        user.act(Action::OpenStickers(key));
        user.until("all as it was", |u| {
            both(u)
                && ready(u, Some(key)) == Some(vec![set[0]])
                && ready(u, None) == Some(vec![his])
        });
    }

    for n in 0..6 {
        let picture = Source::Bytes(photo(1600, 1200, n));
        let sent = bob.client.attach(key, LOBBY, "p.jpg".into(), picture, None);
        assert_eq!(answer(sent), Ok(()));
        let pictures = 4 + usize::from(n) + 1;
        bob.until("a picture sent", |u| said(u, key).len() == pictures);
    }
    let mut cy = User::start(dirs[2].path(), "Cy", &[]);
    cy.act(server.add_with(invites.pop()));
    cy.connect(key);
    cy.act(Action::OpenStickers(key));
    cy.until("the set, and hers gone from the server", |u| {
        let last = messages(u, key).iter().find_map(|m| m.sticker.as_ref());
        ready(u, Some(key)) == Some(vec![set[0]]) && last.is_some_and(|s| s.state == ImgState::Gone)
    });
    // It goes out all the same, uploaded by who has it.
    say(&mut bob, key, his);

    let read = an_older_client_reads(&server, invites.pop().unwrap());
    let mut rest = vec![("hi".to_owned(), false)];
    rest.resize(1 + 6, (String::new(), true));
    assert_eq!(read, rest);
}
