//! Chat files through the client's public API against a real server: what
//! one client sends, another fetches on demand.

use crate::common::{TestServer, User};
use howl_client::{
    Action, Delivery, FileState, Hash, MAX_FILE, MessageFile, NotSent, Sent, ServerKey, Source,
    Unfetched,
};

fn send(user: &User, key: ServerKey, name: &str, bytes: Vec<u8>) -> Sent {
    send_from(user, key, name, Source::Bytes(bytes))
}

fn send_from(user: &User, key: ServerKey, name: &str, source: Source) -> Sent {
    let sent = (user.client).attach(key, howl_client::ChannelId(1), name.into(), source, None);
    let rt = tokio::runtime::Builder::new_current_thread().build();
    rt.unwrap().block_on(sent)
}

fn online(user: &mut User, key: ServerKey) {
    user.connect(key);
}

fn file(user: &User, key: ServerKey, i: usize) -> Option<MessageFile> {
    let chat = user.chats.get(&key)?.as_ref()?;
    chat.messages.get(i)?.file.clone()
}

/// The file's bytes once the client has it, which must be the blob its
/// hash names.
fn bytes(file: Option<MessageFile>) -> Option<Vec<u8>> {
    let file = file?;
    let FileState::Ready(path) = &file.state else {
        return None;
    };
    let bytes = std::fs::read(path).unwrap();
    assert_eq!(Hash::of(&bytes), file.hash);
    Some(bytes)
}

/// A whole `MAX_FILE`, which the sender gives by its path, goes through a
/// real server to another client, which keeps it on its disk.
#[test]
fn a_file_reaches_the_channel_and_another_client_fetches_it_on_demand() {
    let server = TestServer::start(&["Lobby", "Side"]);
    let key = server.key();
    let dirs: Vec<_> = (0..2).map(|_| tempfile::tempdir().unwrap()).collect();
    let mut ann = User::start(dirs[0].path(), "Ann", &[&server]);
    let mut bob = User::start(dirs[1].path(), "Bob", &[&server]);
    online(&mut ann, key);
    online(&mut bob, key);
    let sent: Vec<u8> = (0..MAX_FILE).map(|i| (i % 253) as u8).collect();
    let chosen = dirs[0].path().join("chosen.zip");
    std::fs::write(&chosen, &sent).unwrap();
    let source = Source::Path(chosen);
    assert_eq!(send_from(&ann, key, "日志 2026.zip", source), Ok(()));
    // The sender has its own file from the start.
    ann.until("the file", |u| bytes(file(u, key, 0)).is_some());
    ann.until("sent", |u| u.said(key) == [(String::new(), Delivery::Sent)]);
    let mine = file(&ann, key, 0).unwrap();
    assert_eq!(
        (mine.name.as_str(), mine.size),
        ("日志 2026.zip", MAX_FILE as u64)
    );

    // Others see it at once, and fetch it only when asked.
    bob.until("the message", |u| file(u, key, 0).is_some());
    let theirs = file(&bob, key, 0).unwrap();
    assert_eq!(
        (theirs.hash, &theirs.name, theirs.size),
        (mine.hash, &mine.name, mine.size)
    );
    assert_eq!(theirs.state, FileState::Remote);
    bob.act(Action::FetchFile {
        server: key,
        file: theirs.hash,
    });
    // The answer comes by the file's hash, whatever chat shows by then.
    let side = howl_client::ChannelId(2);
    bob.act(Action::Join {
        server: key,
        channel: side,
    });
    bob.until("the answer", |u| !u.fetched.is_empty());
    let (hash, got) = bob.fetched[0].clone();
    assert_eq!(hash, theirs.hash);
    assert_eq!(std::fs::read(got.unwrap()).unwrap(), sent);
}

/// The core answers each file with why it went nowhere, and sends a name
/// with a path under one another device saves.
#[test]
fn a_file_empty_too_large_or_badly_named_says_why_and_a_path_is_cut() {
    let server = TestServer::start(&["Lobby"]);
    let key = server.key();
    let dir = tempfile::tempdir().unwrap();
    let mut ann = User::start(dir.path(), "Ann", &[&server]);
    online(&mut ann, key);
    let send = |name: &str, bytes: Vec<u8>| send(&ann, key, name, bytes);
    assert_eq!(send("a.txt", Vec::new()), Err(NotSent::EmptyFile));
    let large = vec![1; MAX_FILE + 1];
    let max = MAX_FILE as u64;
    assert_eq!(send("a.bin", large), Err(NotSent::TooLarge { max }));
    assert_eq!(send("..", b"a".to_vec()), Err(NotSent::BadName));
    let at = howl_client::ChannelId(2);
    let elsewhere = (ann.client).attach(key, at, "a".into(), Source::Bytes(vec![1]), None);
    let rt = tokio::runtime::Builder::new_current_thread().build();
    assert_eq!(rt.unwrap().block_on(elsewhere), Err(NotSent::NotHere));
    assert_eq!(send("notes\\old.txt", b"a".to_vec()), Ok(()));
    ann.until("sent", |u| u.said(key) == [(String::new(), Delivery::Sent)]);
    assert_eq!(file(&ann, key, 0).unwrap().name, "notes_old.txt");
}

/// A server that keeps fewer blob bytes than `MAX_FILE` takes smaller
/// files: the core refuses one over its limit before it goes, and sends
/// one within it.
#[test]
fn a_file_over_a_smaller_servers_limit_is_refused_before_it_goes() {
    let mut server = TestServer::start(&["Lobby"]);
    let quota = 4 * 1024 * 1024;
    server.stop();
    server.blob_quota = Some(quota);
    server.run();
    let key = server.key();
    let dir = tempfile::tempdir().unwrap();
    let mut ann = User::start(dir.path(), "Ann", &[&server]);
    online(&mut ann, key);
    let over = vec![1; quota as usize + 1];
    let max = quota;
    assert_eq!(
        send(&ann, key, "over.bin", over),
        Err(NotSent::TooLarge { max })
    );
    let within = vec![1; quota as usize / 2];
    assert_eq!(send(&ann, key, "within.bin", within), Ok(()));
    ann.until("sent", |u| u.said(key) == [(String::new(), Delivery::Sent)]);
}

/// A disk that takes no byte of a file ends the request, and the user may
/// ask again once it does.
#[test]
fn a_file_the_disk_does_not_take_says_so_and_comes_once_asked_for_again() {
    let server = TestServer::start(&["Lobby"]);
    let key = server.key();
    let dirs: Vec<_> = (0..2).map(|_| tempfile::tempdir().unwrap()).collect();
    let mut ann = User::start(dirs[0].path(), "Ann", &[&server]);
    let mut bob = User::start(dirs[1].path(), "Bob", &[&server]);
    online(&mut ann, key);
    online(&mut bob, key);
    assert_eq!(send(&ann, key, "notes.txt", b"kept".to_vec()), Ok(()));
    bob.until("the message", |u| file(u, key, 0).is_some());
    let hash = file(&bob, key, 0).unwrap().hash;
    let fetch = Action::FetchFile {
        server: key,
        file: hash,
    };
    let images = dirs[1].path().join("images");
    std::fs::remove_dir_all(&images).unwrap();
    bob.act(fetch.clone());
    bob.until("the answer", |u| !u.fetched.is_empty());
    assert_eq!(bob.fetched, [(hash, Err(Unfetched::Failed))]);
    bob.until("no longer on its way", |u| {
        file(u, key, 0).is_some_and(|f| f.state == FileState::Remote)
    });
    std::fs::create_dir(&images).unwrap();
    bob.act(fetch);
    bob.until("the file", |u| {
        bytes(file(u, key, 0)).is_some_and(|b| b == b"kept")
    });
}

#[test]
fn a_file_the_server_let_go_shows_as_gone_once_asked_for() {
    let mut server = TestServer::start(&["Lobby"]);
    let key = server.key();
    let dirs: Vec<_> = (0..2).map(|_| tempfile::tempdir().unwrap()).collect();
    let mut ann = User::start(dirs[0].path(), "Ann", &[&server]);
    online(&mut ann, key);
    assert_eq!(send(&ann, key, "notes.txt", b"soon gone".to_vec()), Ok(()));
    ann.until("sent", |u| u.said(key) == [(String::new(), Delivery::Sent)]);
    // A server with no room for blobs lets go of all at its start.
    server.stop();
    server.blob_quota = Some(0);
    server.run();
    let mut bob = User::start(dirs[1].path(), "Bob", &[&server]);
    online(&mut bob, key);
    bob.until("the message", |u| file(u, key, 0).is_some());
    let hash = file(&bob, key, 0).unwrap().hash;
    bob.act(Action::FetchFile {
        server: key,
        file: hash,
    });
    bob.until("gone", |u| {
        file(u, key, 0).is_some_and(|f| f.state == FileState::Gone)
    });
    bob.until("the answer", |u| !u.fetched.is_empty());
    assert_eq!(bob.fetched, [(hash, Err(Unfetched::Gone))]);
}
