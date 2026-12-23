//! Avatars, icons and chat pictures through the client's public API
//! against a real server: what one client sets or sends, the others see.

use std::io::Cursor;
use std::time::{Duration, Instant};

use crate::common::shaper::{Shape, Shaper};
use crate::common::{TestServer, User, photo};
use howl_client::{
    Action, AdminChange, ChannelId, Delivery, Hash, ImageError, Img, ImgState, MessageImage, Sent,
    ServerKey, Source,
};
use image::codecs::jpeg::JpegEncoder;
use image::{ImageFormat, ImageReader, Rgb, RgbImage};

/// A JPEG of noise, which takes about the most bytes a picture may.
fn noise(width: u32, height: u32) -> Vec<u8> {
    let mut seed = 1u32;
    let image = RgbImage::from_fn(width, height, |_, _| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let [r, g, b, _] = seed.to_le_bytes();
        Rgb([r, g, b])
    });
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, 95)
        .encode_image(&image)
        .unwrap();
    out
}

/// A JPEG whose header says 10,000 x 5,001 pixels, over `MAX_PIXELS`.
fn too_large() -> Vec<u8> {
    let mut jpeg = photo(16, 16, 0);
    let sof = jpeg.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
    jpeg[sof + 5..sof + 9].copy_from_slice(&[0x13, 0x89, 0x27, 0x10]);
    jpeg
}

fn answer(sent: impl Future<Output = Sent>) -> Sent {
    let rt = tokio::runtime::Builder::new_current_thread().build();
    rt.unwrap().block_on(sent)
}

fn attach(user: &User, key: ServerKey, name: &str, bytes: Vec<u8>) -> Sent {
    let source = Source::Bytes(bytes);
    answer(
        user.client
            .attach(key, ChannelId(1), name.into(), source, None),
    )
}

fn say(user: &User, key: ServerKey, text: &str) -> Sent {
    answer(user.client.say(key, ChannelId(1), text.into(), None, None))
}

/// Each message's file name, if it holds a file.
fn files(user: &User, key: ServerKey) -> Vec<Option<String>> {
    let chat = user.chats.get(&key).and_then(Option::as_ref);
    let messages = chat.into_iter().flat_map(|c| &c.messages);
    messages
        .map(|m| m.file.as_ref().map(|f| f.name.clone()))
        .collect()
}

/// The image's bytes once the client has the file, which must be the
/// blob its hash names.
fn bytes(img: Option<&Img>) -> Option<Vec<u8>> {
    let img = img?;
    let ImgState::Ready(path) = &img.state else {
        return None;
    };
    let bytes = std::fs::read(path).unwrap();
    assert_eq!(Hash::of(&bytes), img.hash);
    Some(bytes)
}

fn sides(jpeg: &[u8]) -> (u32, u32) {
    let reader = ImageReader::with_format(Cursor::new(jpeg), ImageFormat::Jpeg);
    reader.into_dimensions().unwrap()
}

fn online(user: &mut User, key: ServerKey) {
    user.connect(key);
}

fn picture(user: &User, key: ServerKey, i: usize) -> Option<MessageImage> {
    let chat = user.chats.get(&key)?.as_ref()?;
    chat.messages.get(i)?.image.clone()
}

/// Ann, who chose a global avatar and maybe one for the server, and Bob,
/// both online, with Bob seeing Ann's first avatar.
fn avatars(own: bool) -> (TestServer, [User; 2], [tempfile::TempDir; 2]) {
    let server = TestServer::start(&["Lobby"]);
    let key = server.key();
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let mut ann = User::start(dirs[0].path(), "Ann", &[&server]);
    let mut bob = User::start(dirs[1].path(), "Bob", &[&server]);
    ann.act(Action::SetAvatar {
        server: None,
        image: Some(photo(600, 400, 1)),
    });
    if own {
        ann.act(Action::SetAvatar {
            server: Some(key),
            image: Some(photo(300, 500, 2)),
        });
    }
    ann.until("the avatars", |u| {
        let global = u.settings.as_ref().and_then(|s| s.avatar.as_ref());
        let mine = u.server(key).and_then(|s| s.avatar.as_ref());
        bytes(global).is_some() && (!own || bytes(mine).is_some())
    });
    online(&mut ann, key);
    online(&mut bob, key);
    let first = shown(&ann, key);
    bob.until("Ann's avatar", |u| seen(u, &ann, key) == first);
    (server, [ann, bob], dirs)
}

/// The avatar Ann shows on the server: its own, else the global one.
fn shown(ann: &User, key: ServerKey) -> Option<Hash> {
    let own = ann.server(key).and_then(|s| s.avatar.as_ref());
    let global = ann.settings.as_ref().and_then(|s| s.avatar.as_ref());
    own.or(global).map(|a| a.hash)
}

/// Ann's avatar as Bob has it, once its file is here.
fn seen(bob: &User, ann: &User, key: ServerKey) -> Option<Hash> {
    let avatar = bob.member(key, ann.me())?.avatar.as_ref();
    bytes(avatar).map(|_| avatar.unwrap().hash)
}

#[test]
fn an_avatar_reaches_the_others_and_a_servers_own_takes_its_place() {
    let (server, [ann, mut bob], _dirs) = avatars(false);
    let key = server.key();
    let global = ann.settings.as_ref().unwrap().avatar.clone().unwrap();
    assert_eq!(sides(&bytes(Some(&global)).unwrap()), (256, 256));
    ann.act(Action::SetAvatar {
        server: Some(key),
        image: Some(photo(300, 500, 2)),
    });
    let mut ann = ann;
    ann.until("its own", |u| shown(u, key) != Some(global.hash));
    let own = shown(&ann, key);
    bob.until("Ann's own", |u| seen(u, &ann, key) == own);
}

#[test]
fn without_its_own_avatar_a_server_shows_the_global_one() {
    let (server, [ann, mut bob], _dirs) = avatars(true);
    let key = server.key();
    let global = ann
        .settings
        .as_ref()
        .unwrap()
        .avatar
        .as_ref()
        .map(|a| a.hash);
    assert_ne!(shown(&ann, key), global);
    ann.act(Action::SetAvatar {
        server: Some(key),
        image: None,
    });
    bob.until("the global one", |u| seen(u, &ann, key) == global);
}

#[test]
fn without_any_avatar_the_others_see_none() {
    let (server, [ann, mut bob], _dirs) = avatars(false);
    let key = server.key();
    ann.act(Action::SetAvatar {
        server: None,
        image: None,
    });
    let me = ann.me();
    bob.until("none", |u| {
        u.member(key, me).is_some_and(|m| m.avatar.is_none())
    });
}

/// A server that lost its blobs lists the user without the avatar they
/// logged in with, so the client uploads it again.
#[test]
fn an_avatar_goes_up_again_to_a_server_that_lost_it() {
    let mut server = TestServer::start(&["Lobby"]);
    let key = server.key();
    let (d1, d2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut ann = User::start(d1.path(), "Ann", &[&server]);
    let mut bob = User::start(d2.path(), "Bob", &[&server]);
    ann.act(Action::SetAvatar {
        server: None,
        image: Some(photo(400, 400, 7)),
    });
    ann.until("the avatar", |u| {
        u.settings.as_ref().is_some_and(|s| s.avatar.is_some())
    });
    let hash = ann.settings.as_ref().unwrap().avatar.as_ref().unwrap().hash;
    online(&mut ann, key);
    online(&mut bob, key);
    let me = ann.me();
    let has = move |u: &User| {
        let avatar = u.member(key, me).and_then(|m| m.avatar.as_ref());
        avatar.is_some_and(|a| a.hash == hash) && bytes(avatar).is_some()
    };
    bob.until("Ann's avatar", has);
    server.restart_without_blobs();
    // Until it is online again, the room shown is the one from before.
    bob.until("offline", |u| !u.online(key));
    bob.until("online again", |u| u.online(key));
    bob.until("Ann's avatar again", has);
    ann.until("online again", |u| u.online(key));
    ann.until("her own", has);
}

#[test]
fn a_picture_reaches_the_channel_and_a_late_joiner_through_history() {
    let server = TestServer::start(&["Lobby"]);
    let key = server.key();
    let dirs: Vec<_> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
    let mut ann = User::start(dirs[0].path(), "Ann", &[&server]);
    let mut bob = User::start(dirs[1].path(), "Bob", &[&server]);
    online(&mut ann, key);
    online(&mut bob, key);
    assert_eq!(attach(&ann, key, "look.jpg", photo(3000, 2000, 3)), Ok(()));
    // The sender shows its own picture once written, before it is sent.
    let written =
        |p: MessageImage| bytes(Some(&p.thumb)).is_some() && bytes(Some(&p.full)).is_some();
    ann.until("the message", |u| picture(u, key, 0).is_some_and(written));
    let mine = picture(&ann, key, 0).unwrap();
    assert_eq!((mine.width, mine.height), (2048, 1365));
    assert_eq!(sides(&bytes(Some(&mine.thumb)).unwrap()), (480, 320));
    assert_eq!(sides(&bytes(Some(&mine.full)).unwrap()), (2048, 1365));
    ann.until("sent", |u| u.said(key) == [(String::new(), Delivery::Sent)]);

    // Others fetch the thumbnail at once, and the full picture on opening.
    bob.until("the thumbnail", |u| {
        picture(u, key, 0).is_some_and(|p| bytes(Some(&p.thumb)).is_some())
    });
    let theirs = picture(&bob, key, 0).unwrap();
    assert_eq!(
        (theirs.thumb.hash, theirs.full.hash),
        (mine.thumb.hash, mine.full.hash)
    );
    assert_eq!(theirs.full.state, ImgState::Loading);
    bob.act(Action::OpenImage {
        server: key,
        image: theirs.full.hash,
    });
    bob.until("the full picture", |u| {
        picture(u, key, 0).is_some_and(|p| bytes(Some(&p.full)).is_some())
    });

    let mut cy = User::start(dirs[2].path(), "Cy", &[&server]);
    online(&mut cy, key);
    cy.until("the thumbnail from history", |u| {
        picture(u, key, 0).is_some_and(|p| bytes(Some(&p.thumb)).is_some())
    });
}

/// The bytes decide: what makes no picture goes as a file under its name,
/// whatever the name says, while an avatar of it says why it is of no use.
#[test]
fn an_attachment_the_core_cannot_make_a_picture_of_goes_as_a_file() {
    let server = TestServer::start(&["Lobby"]);
    let key = server.key();
    let dir = tempfile::tempdir().unwrap();
    let mut ann = User::start(dir.path(), "Ann", &[&server]);
    online(&mut ann, key);
    assert_eq!(attach(&ann, key, "big.jpg", too_large()), Ok(()));
    let pdf = b"%PDF-1.7".to_vec();
    assert_eq!(attach(&ann, key, "scan.jpg", pdf), Ok(()));
    ann.act(Action::SetAvatar {
        server: None,
        image: Some(too_large()),
    });
    ann.until("the reason", |u| !u.bad_images.is_empty());
    assert_eq!(ann.bad_images, [ImageError::TooLarge]);
    let both = [Some("big.jpg".into()), Some("scan.jpg".into())];
    ann.until("two files", |u| files(u, key) == both);
    assert_eq!(picture(&ann, key, 0), None);
    assert_eq!(ann.settings.as_ref().unwrap().avatar, None);
}

#[test]
fn a_picture_the_server_let_go_shows_as_gone() {
    let mut server = TestServer::start(&["Lobby"]);
    let key = server.key();
    let dirs: Vec<_> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
    let mut ann = User::start(dirs[0].path(), "Ann", &[&server]);
    online(&mut ann, key);
    assert_eq!(
        attach(&ann, key, "soon gone.jpg", photo(800, 600, 4)),
        Ok(())
    );
    ann.until("sent", |u| u.said(key) == [(String::new(), Delivery::Sent)]);
    // A server with no room for blobs lets go of all at its start.
    server.stop();
    server.blob_quota = Some(0);
    server.run();
    let mut bob = User::start(dirs[1].path(), "Bob", &[&server]);
    online(&mut bob, key);
    bob.until("gone", |u| {
        picture(u, key, 0).is_some_and(|p| p.thumb.state == ImgState::Gone)
    });
    let full = picture(&bob, key, 0).unwrap().full.hash;
    bob.act(Action::OpenImage {
        server: key,
        image: full,
    });
    bob.until("gone", |u| {
        picture(u, key, 0).is_some_and(|p| p.full.state == ImgState::Gone)
    });
}

#[test]
fn icons_the_admin_sets_show_and_stay_across_a_restart() {
    let mut server = TestServer::members_only(&["Lobby", "Side"]);
    let key = server.key();
    let dir = tempfile::tempdir().unwrap();
    let mut ann = User::start(dir.path(), "Ann", &[]);
    ann.act(server.add_with(server.admin));
    online(&mut ann, key);
    let admin = |change| Action::Admin {
        server: key,
        change,
    };
    ann.act(admin(AdminChange::ServerIcon(Some(photo(512, 512, 5)))));
    ann.act(admin(AdminChange::ChannelIcon {
        channel: ChannelId(2),
        image: Some(photo(100, 200, 6)),
    }));
    let icons = |u: &User| {
        let room = u.room(key)?;
        let side = bytes(room.channels[1].icon.as_ref())?;
        Some((
            bytes(room.icon.as_ref())?,
            side,
            room.channels[0].icon.is_none(),
        ))
    };
    ann.until("both icons", |u| icons(u).is_some());
    let (icon, side, lobby_bare) = icons(&ann).unwrap();
    assert_eq!((sides(&icon), sides(&side)), ((256, 256), (256, 256)));
    assert!(lobby_bare);
    server.stop();
    server.run();
    ann.until("offline", |u| !u.online(key));
    ann.until("online again", |u| u.online(key));
    ann.until("the same icons", |u| {
        icons(u) == Some((icon.clone(), side.clone(), true))
    });
}

/// On a 2 Mbit/s uplink with fair queueing and 25 ms each way, text sent
/// while a picture of nearly 1 MiB goes up reaches the others within
/// 100 ms: the picture takes its own link, and the text does not wait.
#[test]
fn text_overtakes_a_large_picture_on_a_slow_uplink() {
    let server = TestServer::start(&["Lobby"]);
    let key = server.key();
    let shape = Shape {
        bits_per_sec: 2_000_000,
        delay: Duration::from_millis(25),
        buffer: 62_500,
    };
    let shaper = Shaper::start(server.addr, shape);
    let (d1, d2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut ann = User::start(d1.path(), "Ann", &[]);
    ann.act(Action::AddServer {
        key,
        addr: shaper.addr.to_string(),
        invite: server.invite(),
        channel: None,
    });
    let mut bob = User::start(d2.path(), "Bob", &[&server]);
    online(&mut ann, key);
    online(&mut bob, key);

    assert_eq!(attach(&ann, key, "noise.jpg", noise(2048, 1536)), Ok(()));
    ann.until("the picture", |u| {
        picture(u, key, 0).is_some_and(|p| bytes(Some(&p.full)).is_some())
    });
    let full = bytes(Some(&picture(&ann, key, 0).unwrap().full)).unwrap();
    assert!(full.len() > 700 << 10, "{} bytes", full.len());
    // About 3 s to go up.
    std::thread::sleep(Duration::from_millis(300));
    let start = Instant::now();
    assert_eq!(say(&ann, key, "now"), Ok(()));
    bob.until("the text", |u| u.said(key).iter().any(|(t, _)| t == "now"));
    let took = start.elapsed();
    assert!(took < Duration::from_millis(100), "{took:?}");
    assert_eq!(
        bob.said(key),
        [("now".into(), Delivery::Sent)],
        "before the picture"
    );
    bob.until("the picture after it", |u| u.said(key).len() == 2);
    eprintln!(
        "text {took:?}, picture of {} bytes after {:?}",
        full.len(),
        start.elapsed()
    );
}

/// A start deletes the files nothing names, and no others: the avatars this
/// user saw and their own are there offline.
#[test]
fn a_start_keeps_the_avatars_seen_and_drops_a_file_nothing_names() {
    let (server, mut users, dirs) = avatars(false);
    let key = server.key();
    let hers = shown(&users[0], key).unwrap();
    let old = Hash::of(b"old");
    // Offline as they stop, neither connects at the next start.
    for user in &mut users {
        user.act(Action::Disconnect(key));
        user.until("offline", |u| !u.online(key));
    }
    drop(users);
    for dir in &dirs {
        let images = dir.path().join("images");
        let path = |hash: Hash| images.join(format!("{hash}.jpg"));
        std::fs::write(path(old), b"old").unwrap();
        let user = User::open(dir.path());
        let deadline = Instant::now() + Duration::from_secs(20);
        while path(old).exists() {
            assert!(Instant::now() < deadline, "the file no one names stays");
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(user);
        assert!(path(hers).exists());
    }
}
