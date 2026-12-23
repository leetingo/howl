//! Blobs, avatars, icons, chat pictures and chat files, seen from real
//! links.

use std::net::SocketAddr;
use std::path::Path;

use crate::common::{
    Session, bind, blob_link, get, held, id, jpeg, put, put_as, run, serve, start_running,
};
use howl_proto::{
    BLOBS_IN_FLIGHT, BlobRefusal, BlobReply, BlobReq, ChannelId, ChatFile, ClientMsg, CloseReason,
    Denied, Hash, IDLE_TIMEOUT, Keypair, Link, LinkError, MAX_FILE, MAX_PICTURE, Open, PART,
    PING_INTERVAL, PUT_REFILL, Picture, PublicKey, SayId, ServerInfo, ServerMsg, Token,
};
use howl_server::MIN_BLOB_KBPS;
use howl_server::testing::spawn;
use tokio::net::TcpStream;
use tokio::time::{Duration, Instant, advance, timeout};

type Server = (SocketAddr, PublicKey);

/// Serves `server`, with member invites for the users a test lets in.
fn host(mut server: howl_server::Server) -> (Server, Vec<Token>) {
    let invites = server.member_invites(8).unwrap();
    (serve(server), invites)
}

async fn start() -> (Server, Vec<Token>) {
    host(bind(&["Lobby"], Path::new(":memory:")).await)
}

/// A session of `me`, whom the server lets in.
async fn log_in(
    (addr, key): Server,
    me: &Keypair,
    avatar: Option<Hash>,
    invite: Option<Token>,
) -> Session {
    let open = Open::Session {
        name: "u".into(),
        avatar,
        invite,
        off: false,
        channel: None,
        recalled: 0,
    };
    Session::log_in(addr, &key, me, &open).await.unwrap()
}

fn avatar(seed: u8) -> Vec<u8> {
    jpeg(256, 256, 18_000, seed)
}

/// Whether the server ends the link at once, well before it would end an
/// idle one.
async fn ends(link: &mut Link<TcpStream>) -> bool {
    matches!(
        timeout(IDLE_TIMEOUT / 6, link.recv::<BlobReply>()).await,
        Ok(Err(LinkError::Closed | LinkError::Io(_)))
    )
}

#[tokio::test]
async fn a_blob_one_user_puts_any_other_fetches_whole() {
    let (server, mut invites) = start().await;
    let (ann, bob) = (Keypair::generate(), Keypair::generate());
    let _a = log_in(server, &ann, None, invites.pop()).await;
    let _b = log_in(server, &bob, None, invites.pop()).await;
    let mut up = blob_link(server.0, &server.1, &ann).await;
    let bytes = jpeg(2048, 1536, 2 * PART + 7, 1);
    assert_eq!(put(&mut up, &bytes).await, BlobReply::Stored);
    let mut down = blob_link(server.0, &server.1, &bob).await;
    assert_eq!(get(&mut down, Hash::of(&bytes)).await, Some(bytes.clone()));
    assert_eq!(get(&mut down, Hash([9; 32])).await, None);
    // A blob the server has already is stored again, not refused.
    assert_eq!(put(&mut up, &bytes).await, BlobReply::Stored);
}

/// Any bytes are stored, as any may be a file; only bytes other than the
/// blob named are refused.
#[tokio::test]
async fn a_put_of_any_bytes_is_stored_but_not_one_of_other_bytes_than_named() {
    let (server, mut invites) = start().await;
    let ann = Keypair::generate();
    let _a = log_in(server, &ann, None, invites.pop()).await;
    let mut up = blob_link(server.0, &server.1, &ann).await;
    let png = b"\x89PNG\r\n\x1a\n and more".to_vec();
    assert_eq!(put(&mut up, &png).await, BlobReply::Stored);
    let tall = jpeg(100, 4000, 6_000, 1);
    assert_eq!(put(&mut up, &tall).await, BlobReply::Stored);
    let named = Hash::of(b"other");
    let wrong = put_as(&mut up, named, &jpeg(10, 10, 500, 1)).await;
    assert_eq!(wrong, BlobReply::Refused(BlobRefusal::WrongHash));
    // A refusal keeps the link.
    let file = vec![7; MAX_FILE];
    assert_eq!(put(&mut up, &file).await, BlobReply::Stored);
}

#[tokio::test]
async fn a_put_beyond_the_largest_blob_or_in_odd_parts_ends_the_link() {
    let (server, mut invites) = start().await;
    let ann = Keypair::generate();
    let _a = log_in(server, &ann, None, invites.pop()).await;
    let mut up = blob_link(server.0, &server.1, &ann).await;
    let size = MAX_FILE as u32 + 1;
    let hash = Hash::of(&vec![7; MAX_FILE + 1]);
    up.send(&BlobReq::Put { hash, size }).await.unwrap();
    assert!(ends(&mut up).await, "a file above MAX_FILE");

    let mut up = blob_link(server.0, &server.1, &ann).await;
    let bytes = jpeg(100, 100, PART + 10, 1);
    let size = bytes.len() as u32;
    let hash = Hash::of(&bytes);
    up.send(&BlobReq::Put { hash, size }).await.unwrap();
    up.send(&BlobReq::Data(bytes[..10].to_vec())).await.unwrap();
    assert!(ends(&mut up).await, "a short part before the last");

    let mut up = blob_link(server.0, &server.1, &ann).await;
    up.send(&BlobReq::Data(vec![1])).await.unwrap();
    assert!(ends(&mut up).await, "Data outside a Put");
}

#[tokio::test]
async fn a_blob_link_needs_the_users_session_and_ends_with_it() {
    let (server, mut invites) = start().await;
    let ann = Keypair::generate();
    let mut alone = blob_link(server.0, &server.1, &ann).await;
    assert!(ends(&mut alone).await, "no session");

    let session = log_in(server, &ann, None, invites.pop()).await;
    let mut first = blob_link(server.0, &server.1, &ann).await;
    let mut second = blob_link(server.0, &server.1, &ann).await;
    let mut third = blob_link(server.0, &server.1, &ann).await;
    let mut fourth = blob_link(server.0, &server.1, &ann).await;
    assert!(ends(&mut fourth).await, "three at most");
    assert_eq!(get(&mut first, Hash([1; 32])).await, None);
    assert_eq!(get(&mut second, Hash([1; 32])).await, None);
    assert_eq!(get(&mut third, Hash([1; 32])).await, None);
    drop(session);
    assert!(ends(&mut first).await);
    assert!(ends(&mut second).await);
    assert!(ends(&mut third).await);
}

#[tokio::test]
async fn an_avatar_counts_once_the_server_has_it_and_it_fits() {
    let (server, mut invites) = start().await;
    let (ann, bob) = (Keypair::generate(), Keypair::generate());
    let face = avatar(1);
    let hash = Hash::of(&face);
    let mut a = log_in(server, &ann, Some(hash), invites.pop()).await;
    let me = a.users.iter().find(|u| u.id == id(&ann)).unwrap();
    assert_eq!(me.avatar, None, "a blob the server lacks counts as none");
    let mut b = log_in(server, &bob, None, invites.pop()).await;

    let mut up = blob_link(server.0, &server.1, &ann).await;
    assert_eq!(put(&mut up, &face).await, BlobReply::Stored);
    a.send(ClientMsg::SetAvatar(Some(hash))).await;
    let news = ServerMsg::Avatar {
        id: id(&ann),
        avatar: Some(hash),
    };
    a.until(&news).await;
    b.until(&news).await;

    let wide = jpeg(300, 300, 18_000, 2);
    assert_eq!(put(&mut up, &wide).await, BlobReply::Stored);
    a.send(ClientMsg::SetAvatar(Some(Hash::of(&wide)))).await;
    assert_eq!(a.answer().await, ServerMsg::Denied(Denied::NoImage));
    a.send(ClientMsg::SetAvatar(Some(Hash([7; 32])))).await;
    assert_eq!(a.answer().await, ServerMsg::Denied(Denied::NoImage));

    drop((a, up));
    let again = log_in(server, &ann, Some(hash), None).await;
    let me = again.users.iter().find(|u| u.id == id(&ann)).unwrap();
    assert_eq!(me.avatar, Some(hash));
    loop {
        if let ServerMsg::Joined(user) = b.next().await {
            assert_eq!(user.avatar, Some(hash));
            break;
        }
    }
}

/// A full picture and its thumbnail, stored by `who`.
async fn picture(server: Server, who: &Keypair, seed: u8) -> Picture {
    let mut up = blob_link(server.0, &server.1, who).await;
    let full = jpeg(1600, 1200, 300_000, seed);
    let thumb = jpeg(480, 360, 24_000, seed);
    assert_eq!(put(&mut up, &full).await, BlobReply::Stored);
    assert_eq!(put(&mut up, &thumb).await, BlobReply::Stored);
    Picture {
        full: Hash::of(&full),
        thumb: Hash::of(&thumb),
        width: 1600,
        height: 1200,
    }
}

#[tokio::test]
async fn a_picture_reaches_the_channel_and_stays_in_its_history() {
    let (server, mut invites) = start().await;
    let (ann, bob, cy) = (
        Keypair::generate(),
        Keypair::generate(),
        Keypair::generate(),
    );
    let mut a = log_in(server, &ann, None, invites.pop()).await;
    let mut b = log_in(server, &bob, None, invites.pop()).await;
    let image = picture(server, &ann, 1).await;
    a.send(ClientMsg::Say {
        channel: None,
        say_id: SayId::generate(),
        text: String::new(),
        mentions: Vec::new(),
        image: Some(image),
        file: None,
        command: None,
        reply: None,
        sticker: None,
    })
    .await;
    let ServerMsg::Chat { chat, .. } = b.answer().await else {
        panic!("no Chat")
    };
    assert_eq!((chat.text.as_str(), chat.image), ("", Some(image)));
    let ServerMsg::Chat { chat: echo, .. } = a.answer().await else {
        panic!("no echo")
    };
    assert_eq!(echo, chat);
    let c = log_in(server, &cy, None, invites.pop()).await;
    assert_eq!(c.history, [chat]);
    // Text alone may not be empty.
    a.send(ClientMsg::Say {
        channel: None,
        say_id: SayId::generate(),
        text: String::new(),
        mentions: Vec::new(),
        image: None,
        file: None,
        command: None,
        reply: None,
        sticker: None,
    })
    .await;
    assert_eq!(a.closed().await, CloseReason::BadMessage);
}

/// A picture whose blobs the server does not hold as the `Say` names
/// them is not said; the sender hears so, and its link stays.
#[tokio::test]
async fn a_picture_that_does_not_fit_is_not_said() {
    let (server, mut invites) = start().await;
    let ann = Keypair::generate();
    let good = {
        let _a = log_in(server, &ann, None, invites.pop()).await;
        picture(server, &ann, 1).await
    };
    let full_as_thumb = Picture {
        thumb: good.full,
        ..good
    };
    let wrong_sides = Picture {
        width: 1200,
        height: 1600,
        ..good
    };
    let unknown = Picture {
        full: Hash([3; 32]),
        ..good
    };
    let (not_jpeg, too_wide) = {
        let _a = log_in(server, &ann, None, None).await;
        let mut up = blob_link(server.0, &server.1, &ann).await;
        let png = b"\x89PNG\r\n\x1a\n and more".to_vec();
        let wide = jpeg(2049, 100, 5_000, 1);
        assert_eq!(put(&mut up, &png).await, BlobReply::Stored);
        assert_eq!(put(&mut up, &wide).await, BlobReply::Stored);
        let not_jpeg = Picture {
            full: Hash::of(&png),
            width: 0,
            height: 0,
            ..good
        };
        let too_wide = Picture {
            full: Hash::of(&wide),
            width: 2049,
            height: 100,
            ..good
        };
        (not_jpeg, too_wide)
    };
    let mut a = log_in(server, &ann, None, None).await;
    for bad in [full_as_thumb, wrong_sides, unknown, not_jpeg, too_wide] {
        let say_id = SayId::generate();
        a.send(ClientMsg::Say {
            channel: None,
            say_id,
            text: "look".into(),
            mentions: Vec::new(),
            image: Some(bad),
            file: None,
            command: None,
            reply: None,
            sticker: None,
        })
        .await;
        assert_eq!(a.answer().await, ServerMsg::NotSaid(say_id), "{bad:?}");
    }
    a.send(ClientMsg::Ping).await;
    assert_eq!(a.answer().await, ServerMsg::Pong);
}

/// A file stored by `who`, named `name`.
async fn file(server: Server, who: &Keypair, name: &str, bytes: &[u8]) -> ChatFile {
    let mut up = blob_link(server.0, &server.1, who).await;
    assert_eq!(put(&mut up, bytes).await, BlobReply::Stored);
    ChatFile {
        hash: Hash::of(bytes),
        name: name.into(),
        size: bytes.len() as u32,
    }
}

/// A file goes as a picture does: to the channel, into its history, and
/// to anyone who fetches its blob, of any bytes and up to `MAX_FILE`.
#[tokio::test]
async fn a_file_reaches_the_channel_and_anyone_fetches_it() {
    let (server, mut invites) = start().await;
    let (ann, bob, cy) = (
        Keypair::generate(),
        Keypair::generate(),
        Keypair::generate(),
    );
    let mut a = log_in(server, &ann, None, invites.pop()).await;
    let mut b = log_in(server, &bob, None, invites.pop()).await;
    let bytes: Vec<u8> = (0..MAX_FILE).map(|i| (i % 251) as u8).collect();
    let sent = file(server, &ann, "日志 2026.zip", &bytes).await;
    a.send(ClientMsg::Say {
        channel: None,
        say_id: SayId::generate(),
        text: String::new(),
        mentions: Vec::new(),
        image: None,
        file: Some(sent.clone()),
        command: None,
        reply: None,
        sticker: None,
    })
    .await;
    let ServerMsg::Chat { chat, .. } = b.answer().await else {
        panic!("no Chat")
    };
    assert_eq!((chat.text.as_str(), chat.file.as_ref()), ("", Some(&sent)));
    let c = log_in(server, &cy, None, invites.pop()).await;
    assert_eq!(c.history, [chat]);
    let mut down = blob_link(server.0, &server.1, &cy).await;
    assert_eq!(get(&mut down, sent.hash).await, Some(bytes));
}

/// A file the server lacks, or of another size, is not said. A name no
/// device saves under is a fault, as is a message with a picture and a
/// file.
#[tokio::test]
async fn a_file_that_does_not_fit_is_not_said() {
    let (server, mut invites) = start().await;
    let ann = Keypair::generate();
    let (good, image) = {
        let _a = log_in(server, &ann, None, invites.pop()).await;
        let good = file(server, &ann, "a.txt", b"hello").await;
        (good, picture(server, &ann, 1).await)
    };
    let unknown = ChatFile {
        hash: Hash([3; 32]),
        ..good.clone()
    };
    let other_size = ChatFile {
        size: 6,
        ..good.clone()
    };
    let path = ChatFile {
        name: "../a.txt".into(),
        ..good.clone()
    };
    let mut a = log_in(server, &ann, None, None).await;
    for bad in [unknown, other_size] {
        let say_id = SayId::generate();
        a.send(ClientMsg::Say {
            channel: None,
            say_id,
            text: String::new(),
            mentions: Vec::new(),
            image: None,
            file: Some(bad.clone()),
            command: None,
            reply: None,
            sticker: None,
        })
        .await;
        assert_eq!(a.answer().await, ServerMsg::NotSaid(say_id), "{bad:?}");
    }
    drop(a);
    for (image, bad) in [(None, path), (Some(image), good.clone())] {
        let bob = Keypair::generate();
        let mut watcher = log_in(server, &bob, None, invites.pop()).await;
        let mut a = log_in(server, &ann, None, None).await;
        a.send(ClientMsg::Say {
            channel: None,
            say_id: SayId::generate(),
            text: String::new(),
            mentions: Vec::new(),
            image,
            file: Some(bad.clone()),
            command: None,
            reply: None,
            sticker: None,
        })
        .await;
        assert_eq!(a.closed().await, CloseReason::BadMessage, "{bad:?}");
        watcher.until(&ServerMsg::Left(id(&ann))).await;
    }
}

/// A full budget takes a whole file and 20 MiB more at once; the next
/// `MAX_PICTURE` waits for it to refill one `PUT_REFILL`.
#[tokio::test(start_paused = true)]
async fn a_whole_file_goes_at_once_and_the_puts_past_the_budget_wait() {
    held(async {
        let (server, mut invites) = start().await;
        let ann = Keypair::generate();
        let mut a = log_in(server, &ann, None, invites.pop()).await;
        let mut up = blob_link(server.0, &server.1, &ann).await;
        let whole = |seed: u8, size| vec![seed; size];
        assert_eq!(put(&mut up, &whole(1, MAX_FILE)).await, BlobReply::Stored);
        for seed in 2..22 {
            let more = whole(seed, MAX_PICTURE);
            assert_eq!(put(&mut up, &more).await, BlobReply::Stored);
        }
        let past = whole(22, MAX_PICTURE);
        let mut late = tokio::spawn(async move { put(&mut up, &past).await });
        advance(PUT_REFILL - Duration::from_millis(10)).await;
        // The session stays online meanwhile, as a client's does.
        a.send(ClientMsg::Ping).await;
        a.until(&ServerMsg::Pong).await;
        assert!(!late.is_finished(), "a put past the budget went at once");
        advance(Duration::from_millis(20)).await;
        let stored = timeout(Duration::from_secs(5), &mut late).await;
        assert_eq!(stored.unwrap().unwrap(), BlobReply::Stored);
    })
    .await;
}

#[tokio::test]
async fn icons_are_for_admins_to_set_and_outlast_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("chat.db");
    let mut server = bind(&["Lobby", "Games"], &db).await;
    let token = server.admin_invite(false).unwrap();
    let (addr, key, running) = run(server);
    let server = (addr, key);
    let (ann, bob) = (Keypair::generate(), Keypair::generate());
    let mut a = log_in(server, &ann, None, token).await;
    let mut up = blob_link(addr, &key, &ann).await;
    let (icon, wide) = (avatar(1), jpeg(300, 300, 9_000, 1));
    assert_eq!(put(&mut up, &icon).await, BlobReply::Stored);
    assert_eq!(put(&mut up, &wide).await, BlobReply::Stored);
    let icon = Hash::of(&icon);

    a.send(ClientMsg::SetServerIcon(Some(icon))).await;
    let mut info = ServerInfo {
        icon: Some(icon),
        ..a.server.clone()
    };
    assert_eq!(a.answer().await, ServerMsg::Server(info.clone()));
    a.send(ClientMsg::SetChannelIcon {
        channel: ChannelId(2),
        icon: Some(icon),
    })
    .await;
    info.channels[1].icon = Some(icon);
    assert_eq!(a.answer().await, ServerMsg::Server(info.clone()));
    a.send(ClientMsg::SetServerIcon(Some(Hash::of(&wide))))
        .await;
    assert_eq!(a.answer().await, ServerMsg::Denied(Denied::NoImage));

    let invite = a.invite(false).await;
    let mut b = log_in(server, &bob, None, Some(invite)).await;
    assert_eq!(b.server, info);
    b.send(ClientMsg::SetServerIcon(None)).await;
    assert_eq!(b.answer().await, ServerMsg::Denied(Denied::NotAdmin));
    a.send(ClientMsg::SetChannelIcon {
        channel: ChannelId(3),
        icon: None,
    })
    .await;
    assert_eq!(a.answer().await, ServerMsg::Denied(Denied::NoChannel));

    drop((a, b, up));
    running.stop().await.unwrap();
    let (addr, key, _running) = run(bind(&["Lobby", "Games"], &db).await);
    let a = log_in((addr, key), &ann, None, None).await;
    assert_eq!(a.server, info);
    let mut down = blob_link(addr, &key, &ann).await;
    assert!(get(&mut down, icon).await.is_some());
}

/// A channel keeps its icon through restarts, whatever channels the
/// operator names: the flags only make those of a new database, and no
/// quota drops an icon a channel shows.
#[tokio::test]
async fn a_channel_keeps_its_icon_through_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("chat.db");
    let mut server = bind(&["Lobby", "Games"], &db).await;
    let token = server.admin_invite(false).unwrap();
    let (addr, key, running) = run(server);
    let ann = Keypair::generate();
    let mut a = log_in((addr, key), &ann, None, token).await;
    let mut up = blob_link(addr, &key, &ann).await;
    let icon = avatar(1);
    assert_eq!(put(&mut up, &icon).await, BlobReply::Stored);
    let icon = Hash::of(&icon);
    a.send(ClientMsg::SetChannelIcon {
        channel: ChannelId(2),
        icon: Some(icon),
    })
    .await;
    let mut info = a.server.clone();
    info.channels[1].icon = Some(icon);
    assert_eq!(a.answer().await, ServerMsg::Server(info.clone()));
    drop((a, up));
    running.stop().await.unwrap();

    // With other flags, and with room for no blob at all.
    let mut server = bind(&["Lobby"], &db).await;
    server.set_blob_quota(0);
    let (_, _, running) = run(server);
    running.stop().await.unwrap();

    let (addr, key, _running) = run(bind(&["Lobby", "Games"], &db).await);
    let a = log_in((addr, key), &ann, None, None).await;
    assert_eq!(a.server, info);
    let mut down = blob_link(addr, &key, &ann).await;
    assert!(get(&mut down, icon).await.is_some());
}

#[tokio::test]
async fn the_blobs_used_longest_ago_go_but_not_those_people_see() {
    let mut server = bind(&["Lobby"], Path::new(":memory:")).await;
    let token = server.admin_invite(false).unwrap();
    server.set_blob_quota(116_000);
    let server = serve(server);
    let ann = Keypair::generate();
    let (face, icon, lobby) = (avatar(1), avatar(2), avatar(3));
    let mut a = log_in(server, &ann, None, token).await;
    let mut up = blob_link(server.0, &server.1, &ann).await;
    for blob in [&face, &icon, &lobby] {
        assert_eq!(put(&mut up, blob).await, BlobReply::Stored);
    }
    a.send(ClientMsg::SetAvatar(Some(Hash::of(&face)))).await;
    a.answer().await;
    a.send(ClientMsg::SetServerIcon(Some(Hash::of(&icon))))
        .await;
    a.answer().await;
    a.send(ClientMsg::SetChannelIcon {
        channel: ChannelId(1),
        icon: Some(Hash::of(&lobby)),
    })
    .await;
    a.answer().await;
    let blobs: Vec<_> = (1..=4).map(|n| jpeg(400, 300, 20_000, n)).collect();
    for blob in &blobs {
        assert_eq!(put(&mut up, blob).await, BlobReply::Stored);
    }
    // The avatar and the icons (18 000 each) and three of the four fit.
    let mut down = blob_link(server.0, &server.1, &ann).await;
    assert_eq!(get(&mut down, Hash::of(&blobs[0])).await, None);
    for kept in [&face, &icon, &lobby, &blobs[1], &blobs[2], &blobs[3]] {
        assert!(get(&mut down, Hash::of(kept)).await.is_some());
    }
    // A fetch is a use: the next to go is the one fetched longest ago.
    assert!(get(&mut down, Hash::of(&blobs[1])).await.is_some());
    assert_eq!(put(&mut up, &blobs[0]).await, BlobReply::Stored);
    assert_eq!(get(&mut down, Hash::of(&blobs[2])).await, None);
    assert!(get(&mut down, Hash::of(&blobs[1])).await.is_some());
}

/// Saying a picture is a use of its blobs, so they outlast a blob stored
/// after them but not used since.
#[tokio::test]
async fn a_picture_said_outlasts_a_blob_stored_before_it_was_said() {
    let mut server = bind(&["Lobby"], Path::new(":memory:")).await;
    server.set_blob_quota(524_000);
    let (server, mut invites) = host(server);
    let (ann, bob) = (Keypair::generate(), Keypair::generate());
    let mut a = log_in(server, &ann, None, invites.pop()).await;
    let mut b = log_in(server, &bob, None, invites.pop()).await;
    let image = picture(server, &ann, 1).await;
    let mut up = blob_link(server.0, &server.1, &bob).await;
    let blobs: Vec<_> = (1..=3).map(|n| jpeg(400, 300, 100_000, n)).collect();
    assert_eq!(put(&mut up, &blobs[0]).await, BlobReply::Stored);
    a.send(ClientMsg::Say {
        channel: None,
        say_id: SayId::generate(),
        text: String::new(),
        mentions: Vec::new(),
        image: Some(image),
        file: None,
        command: None,
        reply: None,
        sticker: None,
    })
    .await;
    a.answer().await;
    // Ann's last blobs stay only while she is online.
    drop(a);
    b.until(&ServerMsg::Left(id(&ann))).await;
    for blob in &blobs[1..] {
        assert_eq!(put(&mut up, blob).await, BlobReply::Stored);
    }
    let mut down = blob_link(server.0, &server.1, &bob).await;
    assert_eq!(get(&mut down, Hash::of(&blobs[0])).await, None);
    assert!(get(&mut down, image.full).await.is_some());
}

/// The server keeps on its disk when each blob was last used and which
/// ones an eviction dropped, so a restart keeps both; a quota made smaller
/// meanwhile applies at once.
#[tokio::test]
async fn the_order_of_use_and_the_blobs_dropped_outlast_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("chat.db");
    let blobs: Vec<_> = (1..=4).map(|n| jpeg(400, 300, 20_000, n)).collect();
    let ann = Keypair::generate();
    let any = ([127, 0, 0, 1], 0).into();
    let first = spawn(any, Keypair::generate(), &["Lobby"], &db, |server| {
        server.admin_invite(true)
    });
    let (addr, key) = (first.addr, first.key);
    {
        let _a = log_in((addr, key), &ann, None, first.setup).await;
        let mut up = blob_link(addr, &key, &ann).await;
        for blob in &blobs[..3] {
            assert_eq!(put(&mut up, blob).await, BlobReply::Stored);
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let mut down = blob_link(addr, &key, &ann).await;
        assert!(get(&mut down, Hash::of(&blobs[0])).await.is_some());
    }
    first.stop.send(()).unwrap();
    first.thread.join().unwrap();

    // Room for two: the one used longest ago goes as the server starts.
    let second = spawn(any, Keypair::generate(), &["Lobby"], &db, |server| {
        server.set_blob_quota(45_000);
        Ok(())
    });
    let (addr, key) = (second.addr, second.key);
    {
        let _a = log_in((addr, key), &ann, None, None).await;
        let mut up = blob_link(addr, &key, &ann).await;
        let mut down = blob_link(addr, &key, &ann).await;
        assert_eq!(get(&mut down, Hash::of(&blobs[1])).await, None);
        assert!(get(&mut down, Hash::of(&blobs[2])).await.is_some());
        assert!(get(&mut down, Hash::of(&blobs[0])).await.is_some());
        assert_eq!(put(&mut up, &blobs[3]).await, BlobReply::Stored);
    }
    second.stop.send(()).unwrap();
    second.thread.join().unwrap();

    let third = spawn(any, Keypair::generate(), &["Lobby"], &db, |_| Ok(()));
    let (addr, key) = (third.addr, third.key);
    let _a = log_in((addr, key), &ann, None, None).await;
    let mut down = blob_link(addr, &key, &ann).await;
    for (blob, kept) in blobs.iter().zip([true, false, false, true]) {
        assert_eq!(get(&mut down, Hash::of(blob)).await.is_some(), kept);
    }
}

/// The blobs a user just stored stay through an eviction until the
/// message that names them comes: an older blob goes in their place.
#[tokio::test]
async fn a_picture_just_stored_outlasts_an_eviction_until_named() {
    let mut server = bind(&["Lobby"], Path::new(":memory:")).await;
    // The full picture and the thumbnail that `picture` stores, and no
    // more.
    server.set_blob_quota(300_000 + 24_000);
    let (server, mut invites) = host(server);
    let ann = Keypair::generate();
    let mut a = log_in(server, &ann, None, invites.pop()).await;
    let mut up = blob_link(server.0, &server.1, &ann).await;
    let older = jpeg(10, 10, 500, 9);
    assert_eq!(put(&mut up, &older).await, BlobReply::Stored);
    let image = picture(server, &ann, 1).await;
    assert_eq!(
        get(&mut up, Hash::of(&older)).await,
        None,
        "it went instead"
    );
    a.send(ClientMsg::Say {
        channel: None,
        say_id: SayId::generate(),
        text: "look".into(),
        mentions: Vec::new(),
        image: Some(image),
        file: None,
        command: None,
        reply: None,
        sticker: None,
    })
    .await;
    let ServerMsg::Chat { chat, .. } = a.answer().await else {
        panic!("no echo")
    };
    assert_eq!(chat.image, Some(image));
}

/// Each large `Put` (`> MAX_PICTURE`) waits in a file of up to `MAX_FILE`,
/// so the server takes no more than `BLOBS_IN_FLIGHT` at once; a ninth large
/// `Put` waits for one to end, while neither a small `Put` nor a `Get` waits
/// behind them.
#[tokio::test]
async fn puts_beyond_those_in_flight_wait_but_hold_up_no_get() {
    let (server, mut invites) = start().await;
    let mut sessions = Vec::new();
    let mut links = Vec::new();
    for _ in 0..5 {
        let me = Keypair::generate();
        sessions.push(log_in(server, &me, None, invites.pop()).await);
        for _ in 0..2 {
            links.push(blob_link(server.0, &server.1, &me).await);
        }
    }
    let kept = jpeg(10, 10, 500, 3);
    let mut down = links.pop().unwrap();
    assert_eq!(put(&mut down, &kept).await, BlobReply::Stored);
    let big = vec![9u8; MAX_PICTURE + PART];
    let (hash, size) = (Hash::of(&big), big.len() as u32);
    for link in &mut links[..BLOBS_IN_FLIGHT] {
        link.send(&BlobReq::Put { hash, size }).await.unwrap();
        link.send(&BlobReq::Data(big[..PART].to_vec()))
            .await
            .unwrap();
    }
    let small = jpeg(10, 10, 500, 2);
    let small_on_side = jpeg(10, 10, 500, 4);
    assert_eq!(
        timeout(Duration::from_secs(5), put(&mut down, &small_on_side))
            .await
            .unwrap(),
        BlobReply::Stored,
        "a small Put does not wait behind large Puts"
    );
    let mut late = links.swap_remove(BLOBS_IN_FLIGHT);
    let big2 = vec![8u8; MAX_PICTURE + 1];
    let put_waiting = tokio::spawn(async move { put(&mut late, &big2).await });
    let got = timeout(Duration::from_secs(5), get(&mut down, Hash::of(&kept))).await;
    assert_eq!(got.unwrap(), Some(kept), "the Get waited behind the Puts");
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!put_waiting.is_finished(), "a ninth large Put went at once");
    assert_eq!(
        timeout(Duration::from_secs(5), put(&mut down, &small))
            .await
            .unwrap(),
        BlobReply::Stored
    );
    let mut rest = &big[PART..];
    while !rest.is_empty() {
        let take = rest.len().min(PART);
        links[0]
            .send(&BlobReq::Data(rest[..take].to_vec()))
            .await
            .unwrap();
        rest = &rest[take..];
    }
    assert_eq!(
        links[0].recv::<BlobReply>().await.unwrap(),
        BlobReply::Stored
    );
    assert_eq!(put_waiting.await.unwrap(), BlobReply::Stored);
}

/// A `Put` holds one of the places in flight while its bytes come, so they
/// must all come within `PUT_TIMEOUT`, 70 s for each MiB they begin; a
/// link that stalls longer ends.
#[tokio::test(start_paused = true)]
async fn a_put_whose_bytes_stall_for_a_minute_ends_its_link() {
    held(async {
        let (server, mut invites) = start().await;
        let ann = Keypair::generate();
        let mut a = log_in(server, &ann, None, invites.pop()).await;
        let mut up = blob_link(server.0, &server.1, &ann).await;
        // The session stays online meanwhile, as a client's does.
        let wait = async |a: &mut Session, d: Duration| {
            for _ in 0..d.as_secs() / PING_INTERVAL.as_secs() {
                advance(PING_INTERVAL).await;
                a.send(ClientMsg::Ping).await;
                a.until(&ServerMsg::Pong).await;
            }
        };
        let bytes = jpeg(100, 100, 2 * PART, 1);
        let (hash, size) = (Hash::of(&bytes), bytes.len() as u32);
        let start_put = async |up: &mut Link<TcpStream>| {
            up.send(&BlobReq::Put { hash, size }).await.unwrap();
            up.send(&BlobReq::Data(bytes[..PART].to_vec()))
                .await
                .unwrap();
        };
        start_put(&mut up).await;
        wait(&mut a, Duration::from_secs(60)).await;
        up.send(&BlobReq::Data(bytes[PART..].to_vec()))
            .await
            .unwrap();
        assert_eq!(up.recv::<BlobReply>().await.unwrap(), BlobReply::Stored);

        // The server may take the Put a little after the clock moved on.
        start_put(&mut up).await;
        wait(&mut a, Duration::from_secs(80)).await;
        assert!(matches!(
            up.recv::<BlobReply>().await,
            Err(LinkError::Closed | LinkError::Io(_))
        ));
    })
    .await;
}

/// An operator may pace the blobs a server sends, but not below the pace
/// at which every `Get` in flight keeps the time clients give it.
#[tokio::test]
async fn a_server_paces_the_blobs_it_sends_but_not_below_its_floor() {
    let mut server = bind(&["Lobby"], Path::new(":memory:")).await;
    assert!(server.set_blob_kbps(MIN_BLOB_KBPS - 1).is_err());
    server.set_blob_kbps(MIN_BLOB_KBPS).unwrap();
    let (server, mut invites) = host(server);
    let ann = Keypair::generate();
    let _a = log_in(server, &ann, None, invites.pop()).await;
    let mut up = blob_link(server.0, &server.1, &ann).await;
    // One part goes at once; the rest takes a second at 16 000 B/s.
    let blob = jpeg(400, 300, PART + 16_000, 1);
    assert_eq!(put(&mut up, &blob).await, BlobReply::Stored);
    let start = Instant::now();
    assert!(get(&mut up, Hash::of(&blob)).await.is_some());
    let took = start.elapsed();
    assert!(took >= Duration::from_millis(900), "{took:?}");
}

/// A blob the database fails to read may still be there, so the server
/// ends the link rather than answer that it has none.
#[tokio::test]
async fn a_blob_the_disk_fails_to_read_is_not_missing() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("chat.db");
    let (addr, key, token, _running) = start_running(&["Lobby"], &db).await;
    let ann = Keypair::generate();
    let _a = log_in((addr, key), &ann, None, Some(token)).await;
    let mut up = blob_link(addr, &key, &ann).await;
    let blob = jpeg(400, 300, 20_000, 1);
    assert_eq!(put(&mut up, &blob).await, BlobReply::Stored);
    let other = rusqlite::Connection::open(&db).unwrap();
    other.execute_batch("DROP TABLE blob_part").unwrap();
    up.send(&BlobReq::Get(Hash::of(&blob))).await.unwrap();
    assert!(ends(&mut up).await);
}

/// A file of `bytes`, as a message names it.
fn named(bytes: &[u8]) -> ChatFile {
    ChatFile {
        hash: Hash::of(bytes),
        name: "a.bin".into(),
        size: bytes.len() as u32,
    }
}

fn say(say_id: SayId, text: &str, file: Option<ChatFile>) -> ClientMsg {
    ClientMsg::Say {
        channel: None,
        say_id,
        text: text.into(),
        mentions: Vec::new(),
        image: None,
        file,
        command: None,
        reply: None,
        sticker: None,
    }
}

/// Whether the server ends the link once it has the whole of a `Put`.
async fn put_ends(up: &mut Link<TcpStream>, bytes: &[u8]) -> bool {
    let (hash, size) = (Hash::of(bytes), bytes.len() as u32);
    up.send(&BlobReq::Put { hash, size }).await.unwrap();
    for part in bytes.chunks(PART) {
        up.send(&BlobReq::Data(part.to_vec())).await.unwrap();
    }
    ends(up).await
}

/// A file the disk has no room for ends its own link, as one past the
/// quota does, and costs no one else: chat and logins go on, the server
/// keeps no message that names the file, and smaller blobs still land. A
/// stop then loses nothing.
#[tokio::test]
async fn a_file_a_full_disk_refuses_fails_alone() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("chat.db");
    let mut server = bind(&["Lobby"], &db).await;
    let mut invites = server.member_invites(2).unwrap();
    server.leave_room(1 << 20).unwrap();
    let (addr, key, running) = run(server);
    let (ann, bob) = (Keypair::generate(), Keypair::generate());
    let mut a = log_in((addr, key), &ann, None, invites.pop()).await;
    let bytes = vec![7; 4 << 20];
    let hash = Hash::of(&bytes);
    assert!(put_ends(&mut blob_link(addr, &key, &ann).await, &bytes).await);

    let (gone, kept) = (SayId::generate(), SayId::generate());
    a.send(say(gone, "", Some(named(&bytes)))).await;
    assert_eq!(a.answer().await, ServerMsg::NotSaid(gone));

    // A login waits for the disk to keep the new member.
    let mut b = log_in((addr, key), &bob, None, invites.pop()).await;
    a.send(say(kept, "still here", None)).await;
    let ServerMsg::Chat { chat, .. } = b.answer().await else {
        panic!("no Chat")
    };
    assert_eq!(chat.text, "still here");

    let mut up = blob_link(addr, &key, &ann).await;
    let small = avatar(1);
    assert_eq!(put(&mut up, &small).await, BlobReply::Stored);
    assert_eq!(get(&mut up, hash).await, None);
    running.stop().await.unwrap();
}

/// Stores each file and says it, so nothing but the quota keeps it.
async fn share(a: &mut Session, up: &mut Link<TcpStream>, files: &[Vec<u8>]) {
    for bytes in files {
        assert_eq!(put(up, bytes).await, BlobReply::Stored);
        a.send(say(SayId::generate(), "", Some(named(bytes)))).await;
        assert!(matches!(a.answer().await, ServerMsg::Chat { .. }));
    }
}

/// At the quota on a nearly full disk, a new file takes the room of the
/// one that goes for it.
#[tokio::test]
async fn a_file_takes_the_room_of_those_it_evicts_on_a_full_disk() {
    let dir = tempfile::tempdir().unwrap();
    let mut server = bind(&["Lobby"], &dir.path().join("chat.db")).await;
    let mut invites = server.member_invites(1).unwrap();
    server.set_blob_quota(5 << 19);
    server.leave_room(5 << 19).unwrap();
    let (addr, key, _running) = run(server);
    let ann = Keypair::generate();
    let mut a = log_in((addr, key), &ann, None, invites.pop()).await;
    let mut up = blob_link(addr, &key, &ann).await;
    let files: Vec<_> = (1..=3).map(|n| vec![n; 1 << 20]).collect();
    share(&mut a, &mut up, &files).await;
    assert_eq!(get(&mut up, Hash::of(&files[0])).await, None);
    for bytes in &files[1..] {
        assert!(get(&mut up, Hash::of(bytes)).await.as_ref() == Some(bytes));
    }
}

/// A file that a full disk refuses, even with the room of those that go for
/// it, costs none of them, also after a restart.
#[tokio::test]
async fn a_file_a_full_disk_refuses_costs_no_stored_file() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("chat.db");
    let mut server = bind(&["Lobby"], &db).await;
    let mut invites = server.member_invites(1).unwrap();
    server.set_blob_quota(7 << 19);
    server.leave_room(5 << 19).unwrap();
    let (addr, key, running) = run(server);
    let ann = Keypair::generate();
    let mut a = log_in((addr, key), &ann, None, invites.pop()).await;
    let mut up = blob_link(addr, &key, &ann).await;
    let files: Vec<_> = (1..=2).map(|n| vec![n; 1 << 20]).collect();
    share(&mut a, &mut up, &files).await;
    let large = vec![3; 3 << 20];
    assert!(put_ends(&mut blob_link(addr, &key, &ann).await, &large).await);
    for bytes in &files {
        assert!(get(&mut up, Hash::of(bytes)).await.as_ref() == Some(bytes));
    }
    share(&mut a, &mut up, &files[..1]).await;
    drop((a, up));
    running.stop().await.unwrap();

    let (addr, key, _running) = run(bind(&["Lobby"], &db).await);
    let _a = log_in((addr, key), &ann, None, None).await;
    let mut up = blob_link(addr, &key, &ann).await;
    for bytes in &files {
        assert!(get(&mut up, Hash::of(bytes)).await.as_ref() == Some(bytes));
    }
    assert_eq!(get(&mut up, Hash::of(&large)).await, None);
}
