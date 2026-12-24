use super::*;

/// Images are made one at a time, in the order asked, as each takes the
/// memory of a whole photo. A later change to the same avatar makes an
/// earlier one moot; a later picture never does, even with the same text.
#[test]
fn images_are_made_one_at_a_time_and_a_later_change_wins() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    // Pictures all have the same, empty text.
    let first = t.ask();
    assert_eq!(t.ask(), [], "waits for the first");
    let (p, q) = (picture(1), picture(2));
    let made = |p| Ok(Made::Picture(p, [vec![1; 1000], vec![2; 100]]));
    let (_, second) = t.made(&first, made(p));
    t.made(&second, made(q));
    let mut sent = vec![];
    for blob in [p.full, p.thumb, q.full, q.thumb] {
        sent.extend(t.blob(A, link, BlobEvent::Stored(blob)));
    }
    let say = |image| ClientMsg::Say {
        channel: Some(LOBBY),
        say_id: ANY,
        text: "".into(),
        mentions: Vec::new(),
        image: Some(image),
        file: None,
        command: None,
        reply: None,
        sticker: None,
    };
    assert_eq!(masked(sent), [Out::Send(A, say(p)), Out::Send(A, say(q))]);

    // The avatar goes, then comes back: the first image is moot.
    let out = t.act(set_avatar(None));
    let none = Action::SetAvatar {
        server: None,
        image: None,
    };
    assert_eq!(t.act(none), [], "the server has none");
    let (_, out) = t.made(&out, Ok(face(3)));
    assert_eq!(out, []);
    assert_eq!(t.settings().avatar, None);
    // Of two avatars asked for, the last is the one kept.
    let first = t.act(set_avatar(None));
    let second = t.act(set_avatar(None));
    assert_eq!(second, [], "waits for the first");
    let (_, second) = t.made(&first, Ok(face(4)));
    let (_, out) = t.made(&second, Ok(face(5)));
    assert_eq!(out, [Out::Put(A, hash(5))]);
    assert_eq!(t.blob(A, link, BlobEvent::Stored(hash(5))), [set(Some(5))]);
    assert_eq!(t.settings().avatar.map(|i| i.hash), Some(hash(5)));
}

/// The picture a server already has as this user's becomes the one of that
/// server at once: nothing goes to it, so no answer would settle that.
#[test]
fn a_picture_the_server_already_has_becomes_its_own() {
    let mut t = T::new();
    online_with_avatar(&mut t);
    let own = |t: &T| {
        let servers = t.store.load(ME).unwrap().servers;
        servers.iter().find(|s| s.key == A).unwrap().avatar
    };
    let out = t.act(set_avatar(Some(A)));
    assert_eq!(t.made(&out, Ok(face(1))).1, []);
    assert_eq!(own(&t), Some(hash(1)), "kept for the next start");
    let out = t.act(set_avatar(None));
    assert_eq!(t.made(&out, Ok(face(2))).1, [], "it has its own");
    assert_eq!(t.settings().avatar.map(|i| i.hash), Some(hash(2)));
}

/// An avatar or icon that no server stored changes nothing, and the user
/// learns it was not saved.
#[test]
fn an_avatar_or_icon_the_server_did_not_store_changes_nothing() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let out = t.act(set_avatar(None));
    t.made(&out, Ok(face(1)));
    t.blob(A, link, BlobEvent::Unstored(hash(1)));
    assert_eq!(t.settings().avatar, None);
    assert_eq!(t.bad_images(), [ImageError::NotSaved]);

    let out = t.act(server_icon(Some(vec![1])));
    t.made(&out, Ok(face(2)));
    let out = t.blob(A, link, BlobEvent::Unstored(hash(2)));
    assert!(!out.iter().any(|o| matches!(o, Out::Send(..))), "{out:?}");
    assert_eq!(t.bad_images(), [ImageError::NotSaved]);
    // A disk that takes no file saves no icon or avatar either.
    t.bad_files.extend([hash(3), hash(4)]);
    let out = t.act(server_icon(Some(vec![1])));
    let (_, out) = t.made(&out, Ok(face(3)));
    assert_eq!(out, []);
    assert_eq!(t.bad_images(), [ImageError::NotSaved]);
    let out = t.act(set_avatar(Some(B)));
    t.made(&out, Ok(face(4)));
    assert_eq!(t.server(B).avatar, None);
    assert_eq!(t.bad_images(), [ImageError::NotSaved]);

    // An avatar goes up again at a login; that failing says nothing, as
    // the user asked for nothing then.
    let out = t.act(set_avatar(Some(B)));
    t.made(&out, Ok(face(5)));
    let b = T::dialed(&t.act(Action::Connect(B)), B);
    let out = t.event(B, b, welcome(vec!["Lobby".into()], vec![]));
    assert!(out.contains(&Out::Put(B, hash(5))));
    t.blob(B, b, BlobEvent::Unstored(hash(5)));
    assert_eq!(t.bad_images(), []);
    assert_eq!(t.server(B).avatar.map(|i| i.hash), Some(hash(5)));
}

#[test]
fn the_chat_shown_fetches_its_thumbnails_and_a_full_picture_once_opened() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let p = picture(1);
    let out = t.msg(A, link, theirs(1, 1));
    assert_eq!(out, [get(p.thumb, Purpose::Thumb)]);
    assert_eq!(t.image(A, 0).thumb.state, ImgState::Loading);
    assert_eq!(t.blob(A, link, fetched(101, 100)), []);
    assert_eq!(t.image(A, 0).thumb.state, ready(&t, 101));
    let open = Action::OpenImage {
        server: A,
        image: p.full,
    };
    assert_eq!(t.act(open.clone()), [get(p.full, Purpose::Full)]);
    assert_eq!(t.act(open.clone()), [], "on its way");
    t.blob(A, link, BlobEvent::Missing(p.full));
    assert_eq!(t.image(A, 0).full.state, ImgState::Gone);
    // Each new ask is a new request: the server may have it by then.
    assert_eq!(t.act(open), [get(p.full, Purpose::Full)]);

    // A fetch that failed is tried again later, not at once.
    let q = picture(2);
    t.msg(A, link, theirs(2, 1));
    assert_eq!(t.blob(A, link, BlobEvent::Unfetched(q.thumb)), []);
    assert_eq!(t.pass(FETCH_RETRY - Duration::from_millis(1)), []);
    assert_eq!(
        t.pass(Duration::from_millis(1)),
        [get(q.thumb, Purpose::Thumb)]
    );
}

#[test]
fn avatars_and_icons_of_the_server_are_fetched() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let them = User {
        avatar: Some(hash(1)),
        ..user(2, 1)
    };
    let avatar = |n| get(hash(n), Purpose::Avatar);
    let joined = ServerMsg::Joined(them.clone());
    assert_eq!(t.msg(A, link, joined.clone()), [avatar(1)]);
    let mut info = ServerInfo {
        icon: Some(hash(2)),
        ..two_channels()
    };
    info.channels[1].icon = Some(hash(3));
    let out = t.msg(A, link, ServerMsg::Server(info));
    assert_eq!(out, [avatar(2), avatar(3)]);
    let news = ServerMsg::Avatar {
        id: UserId([2; 32]),
        avatar: Some(hash(4)),
    };
    assert_eq!(t.msg(A, link, news), [avatar(4)]);
    t.blob(A, link, fetched(3, 100));
    let room = t.room(A);
    let side = room.channels[1].icon.clone().unwrap();
    assert_eq!((side.hash, side.state), (hash(3), ready(&t, 3)));
    assert_eq!(room.icon.unwrap().state, ImgState::Loading);
    let avatar_4 = room.members.iter().find(|m| m.id == UserId([2; 32]));
    assert_eq!(avatar_4.unwrap().avatar.as_ref().unwrap().hash, hash(4));
    // A blob the server had not is asked for again once a message names
    // it again.
    t.blob(A, link, BlobEvent::Missing(hash(2)));
    assert_eq!(t.room(A).icon.unwrap().state, ImgState::Gone);
    t.msg(A, link, ServerMsg::Left(them.id));
    assert_eq!(t.msg(A, link, joined), [], "still on its way");
    let info = ServerInfo {
        icon: Some(hash(2)),
        ..two_channels()
    };
    assert_eq!(t.msg(A, link, ServerMsg::Server(info)), [avatar(2)]);
}

#[test]
fn an_image_the_core_cannot_use_changes_nothing_and_says_why() {
    let mut t = T::new();
    t.online(A, vec![]);
    let out = t.act(set_avatar(None));
    t.made(&out, Err(ImageError::Unreadable));
    assert_eq!(t.settings().avatar, None);
    assert_eq!(t.bad_images(), [ImageError::Unreadable]);
}

/// What the core made of a file the user chose: a picture, a file under
/// a name another device saves under, or why nothing went. The answer
/// names the reason, and no image line says it again.
#[test]
fn an_attachment_answers_with_what_went_or_why_not() {
    let mut t = T::new();
    t.online(A, vec![]);
    let attach = |t: &mut T, name: &str, bytes: Vec<u8>| {
        t.m.attach(A, LOBBY, name.into(), Source::Bytes(bytes), None)
    };
    assert_eq!(
        attach(&mut t, "a", vec![]),
        Answer::Now(Err(NotSent::EmptyFile))
    );
    let gone =
        t.m.attach(A, ChannelId(9), "a".into(), Source::Bytes(vec![1]), None);
    assert_eq!(gone, Answer::Now(Err(NotSent::NotHere)), "no such channel");
    let out = t.ask();
    let large = t.made(&out, Err(ImageError::FileTooLarge)).0;
    assert_eq!(
        large,
        Some(Err(NotSent::TooLarge {
            max: MAX_FILE as u64
        }))
    );
    attach(&mut t, "photo", vec![1]);
    let out = t.step();
    let photo = t.made(&out, Err(ImageError::TooLarge)).0;
    assert_eq!(photo, Some(Err(NotSent::ImageTooLarge)));
    attach(&mut t, "gone", vec![1]);
    let out = t.step();
    let gone = t.made(&out, Err(ImageError::Unreadable)).0;
    assert_eq!(gone, Some(Err(NotSent::Unreadable)));
    attach(&mut t, "full", vec![1]);
    let out = t.step();
    let full = t.made(&out, Err(ImageError::NotSaved)).0;
    assert_eq!(full, Some(Err(NotSent::NotSaved)));
    attach(&mut t, "..", vec![1]);
    let out = t.step();
    let file = Ok(Made::File(hash(7), Content::Bytes(vec![1])));
    assert_eq!(t.made(&out, file).0, Some(Err(NotSent::BadName)));
    assert_eq!((t.said(A), t.bad_images()), (vec![], vec![]));
    attach(&mut t, "notes\\old.txt", vec![1]);
    let out = t.step();
    let (kept, out) = t.made(&out, Ok(Made::File(hash(7), Content::Bytes(vec![1]))));
    assert_eq!(kept, Some(Ok(())));
    assert_eq!(out, [Out::Put(A, hash(7))]);
    let file = t.chat(A).unwrap().messages[0].file.clone().unwrap();
    assert_eq!((file.name.as_str(), file.size), ("notes_old.txt", 1));
}

#[test]
fn icons_go_once_stored_and_only_to_an_online_server() {
    let mut t = T::new();
    assert_eq!(t.act(server_icon(Some(vec![1]))), [], "offline");
    let link = t.online(A, vec![]);
    let out = t.act(server_icon(Some(vec![1])));
    assert_eq!(t.made(&out, Ok(face(1))).1, [Out::Put(A, hash(1))]);
    let set = ClientMsg::SetServerIcon(Some(hash(1)));
    assert_eq!(
        t.blob(A, link, BlobEvent::Stored(hash(1))),
        [Out::Send(A, set)]
    );
    let channel = |n, image| Action::Admin {
        server: A,
        change: AdminChange::ChannelIcon {
            channel: ChannelId(n),
            image,
        },
    };
    assert_eq!(t.act(channel(3, None)), [], "no such channel");
    let none = ClientMsg::SetChannelIcon {
        channel: ChannelId(2),
        icon: None,
    };
    assert_eq!(t.act(channel(2, None)), [Out::Send(A, none)]);
    assert_eq!(
        t.act(server_icon(None)),
        [Out::Send(A, ClientMsg::SetServerIcon(None))]
    );
}

#[test]
fn the_cache_lets_go_of_the_images_no_block_names() {
    let mut t = T::new();
    t.cache_mut().set_quota(250);
    let out = t.act(set_avatar(None));
    t.made(&out, Ok(face(1)));
    let link = t.online(A, vec![user(2, 1)]);
    t.msg(A, link, theirs(2, 1));
    t.blob(A, link, fetched(102, 100));
    t.join(link, 2);
    t.msg(A, link, theirs(3, 2));
    // Over the quota, the thumbnail of a channel left goes; the avatar and
    // the one shown stay, though the rest is still over.
    t.deleted();
    t.blob(A, link, fetched(103, 200));
    assert_eq!(t.deleted(), [hash(102)]);
    assert_eq!(t.settings().avatar.unwrap().state, ready(&t, 1));
    assert_eq!(t.image(A, 0).thumb.state, ready(&t, 103));
}

/// The user is in Lobby and looks at Side: the thumbnails that stay are
/// the ones on the screen.
#[test]
fn the_cache_keeps_the_thumbnails_of_the_channel_viewed() {
    let mut t = T::new();
    t.cache_mut().set_quota(250);
    let link = t.online(A, vec![user(2, 1)]);
    t.act(Action::ViewChat {
        server: A,
        channel: Some(SIDE),
    });
    for n in [2, 3] {
        t.msg(A, link, theirs(n, 2));
    }
    for n in [102, 103] {
        t.blob(A, link, fetched(n, 200));
    }
    assert_eq!(t.deleted(), []);
}

/// What waits to go or failed to, this server's own avatar and the
/// picture open stay in the cache; a picture opened before goes as any
/// other.
#[test]
fn the_cache_keeps_what_waits_to_go_and_the_picture_open() {
    let mut t = T::new();
    t.cache_mut().set_quota(1500);
    let link = t.online(A, vec![user(2, 1)]);
    let out = t.act(set_avatar(Some(A)));
    t.made(&out, Ok(face(1)));
    t.blob(A, link, BlobEvent::Stored(hash(1)));
    let p = picture(2);
    t.show(p);
    t.blob(A, link, BlobEvent::Unstored(p.full));
    let out = t.act(server_icon(Some(vec![1])));
    t.made(&out, Ok(face(3)));
    for n in [4, 5] {
        t.msg(A, link, theirs(n, 1));
        let image = hash(n);
        t.act(Action::OpenImage { server: A, image });
        t.blob(A, link, fetched(n, 400));
    }
    assert_eq!(t.deleted(), [hash(4)]);
    let left = [1, 2, 102, 3, 5].map(|n| t.cache().ready(hash(n)));
    assert_eq!(left, [true; 5]);
}

/// The cache lets go first of what was used longest ago: an image shown
/// again counts as used.
#[test]
fn an_image_shown_again_is_kept_over_one_shown_since() {
    let mut t = T::new();
    t.cache_mut().set_quota(250);
    let link = t.online(A, vec![user(2, 1)]);
    for n in [1, 2] {
        t.msg(A, link, theirs(n, 1));
    }
    let open = |n| Action::OpenImage {
        server: A,
        image: hash(n),
    };
    t.act(open(1));
    t.blob(A, link, fetched(1, 100));
    t.act(open(2));
    t.blob(A, link, fetched(2, 100));
    t.act(open(1));
    t.msg(A, link, theirs(3, 1));
    t.act(open(3));
    t.deleted();
    t.blob(A, link, fetched(3, 100));
    assert_eq!(t.deleted(), [hash(2)]);
}

/// A file found at the start shows once it is checked, which its first
/// use asks for; one that changed since is fetched again.
#[test]
fn a_file_found_at_the_start_is_checked_on_first_use() {
    let dir = tempfile::tempdir().unwrap();
    for n in [1, 3] {
        std::fs::write(crate::cache::path(dir.path(), hash(n)), b"x").unwrap();
    }
    let mut t = T::new();
    *t.cache_mut() = Cache::open(dir.path()).unwrap();
    t.bad_files.insert(hash(3));
    let link = t.online(A, vec![]);
    t.files.clear();
    let mut out = Vec::new();
    for n in [1, 3] {
        let them = User {
            avatar: Some(hash(n)),
            ..user(n + 1, 0)
        };
        out.extend(t.msg(A, link, ServerMsg::Joined(them)));
    }
    assert_eq!(out, [get(hash(3), Purpose::Avatar)]);
    let checks = [1, 3].map(|n| FileJob::Check(hash(n)));
    assert_eq!(t.files, checks);
    let room = t.room(A);
    let avatar = |n: u8| {
        let m = room.members.iter().find(|m| m.id == UserId([n + 1; 32]));
        m.unwrap().avatar.clone().unwrap().state
    };
    assert_eq!(avatar(1), ready(&t, 1));
    assert_eq!(avatar(3), ImgState::Loading);
}

/// What someone else says in Lobby: the file `hash(n)`, of `size` bytes.
fn their_file(n: u8, size: u32) -> ServerMsg {
    let file = howl_proto::ChatFile {
        hash: hash(n),
        name: format!("{n}.zip"),
        size,
    };
    let chat = howl_proto::Chat {
        file: Some(file),
        ..chat(UserId([2; 32]), n.into(), "")
    };
    heard(1, chat)
}

/// An older peer, or one that means harm, sends a file under a name that
/// Windows refuses or that text turned around makes read as another type:
/// each place that names the file shows it under a safe one.
#[test]
fn a_file_from_a_peer_shows_under_a_name_any_device_saves_under() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let name = "why?\u{202E}fdp.exe";
    let ServerMsg::Chat { channel, mut chat } = their_file(1, 100) else {
        unreachable!();
    };
    chat.file.as_mut().unwrap().name = name.into();
    let excerpt = chat.excerpt();
    assert_eq!(excerpt.as_ref().unwrap().file.as_deref(), Some(name));
    chat.reply = Some(howl_proto::Quote {
        seq: 1,
        said: excerpt.map(|said| howl_proto::Excerpt { from: ME, ..said }),
    });
    t.msg(A, link, ServerMsg::Chat { channel, chat });
    let m = t.chat(A).unwrap().messages[0].clone();
    assert_eq!(m.file.unwrap().name, "why__fdp.exe");
    let quoted = m.reply.unwrap().said.unwrap();
    assert_eq!(quoted.file.as_deref(), Some("why__fdp.exe"));
    let noted = t.room(A).mentions;
    assert_eq!(noted[0].file.as_deref(), Some("why__fdp.exe"));
}

/// Each file asked for is answered once by its hash, whatever channel
/// the chat shows by then: here, gone, or failed with the link.
#[test]
fn a_file_asked_for_is_answered_by_its_hash_after_a_move() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    t.msg(A, link, their_file(1, 100));
    t.msg(A, link, their_file(2, 100));
    t.fetch_file(1);
    t.fetch_file(2);
    t.updates();
    t.join(link, 2);
    t.blob(A, link, fetched(1, 100));
    let path = t.cache().path(hash(1));
    assert_eq!(t.fetched(), [(hash(1), Ok(path.clone()))]);
    t.blob(A, link, BlobEvent::Missing(hash(2)));
    assert_eq!(t.fetched(), [(hash(2), Err(Unfetched::Gone))]);
    // One here already is answered at once.
    t.fetch_file(1);
    assert_eq!(t.fetched(), [(hash(1), Ok(path))]);
    t.msg(A, link, their_file(3, 100));
    t.fetch_file(3);
    t.act(Action::RemoveServer(A));
    assert_eq!(t.fetched(), [(hash(3), Err(Unfetched::Failed))]);
}

/// A file the disk could not keep ends its request: it is not fetched
/// again until the user asks, and the front end hears why.
#[test]
fn a_file_the_disk_could_not_keep_waits_for_the_user_to_ask_again() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    t.msg(A, link, their_file(1, 100));
    t.updates();
    assert_eq!(t.fetch_file(1), [get(hash(1), Purpose::File)]);
    t.bad_files.insert(hash(1));
    t.blob(A, link, fetched(1, 100));
    assert_eq!(t.file_state(A, 1), FileState::Remote);
    assert_eq!(t.fetched(), [(hash(1), Err(Unfetched::Failed))]);
    t.now += FETCH_RETRY * 3;
    t.m.on_time(t.now);
    assert_eq!(t.step(), [], "not fetched again");
    t.bad_files.clear();
    assert_eq!(t.fetch_file(1), [get(hash(1), Purpose::File)]);
    t.blob(A, link, fetched(1, 100));
    assert_eq!(
        t.file_state(A, 1),
        FileState::Ready(t.cache().path(hash(1)))
    );
}

/// A disk that takes no more of a file ends its request as well: the user
/// hears it at once, nothing repeats the download, and asking again starts
/// it at once.
#[test]
fn a_file_the_disk_takes_no_more_of_is_not_fetched_again_until_asked_for() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    t.msg(A, link, their_file(1, 100));
    t.updates();
    for _ in 0..3 {
        assert_eq!(t.fetch_file(1), [get(hash(1), Purpose::File)]);
        assert_eq!(t.blob(A, link, BlobEvent::Unwritten(hash(1))), []);
        assert_eq!(t.fetched(), [(hash(1), Err(Unfetched::Failed))]);
        assert_eq!(t.file_state(A, 1), FileState::Remote);
    }
    assert_eq!(t.pass(Duration::from_secs(3600)), [], "not fetched again");
}

/// A picture the disk does not take is a whole download each time, so each
/// wait before the next one is twice the last, to 5 min 20 s. The user who
/// opens it has it fetched at once.
#[test]
fn a_picture_the_disk_does_not_take_is_fetched_again_ever_more_rarely() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let full = picture(1).full;
    let again = [get(full, Purpose::Full)];
    t.msg(A, link, theirs(1, 1));
    t.blob(A, link, fetched(101, 100));
    t.bad_files.insert(full);
    let open = Action::OpenImage {
        server: A,
        image: full,
    };
    assert_eq!(t.act(open.clone()), again);
    for wait in [5, 10, 20, 40, 80, 160, 320, 320] {
        assert_eq!(t.blob(A, link, fetched(1, 100)), []);
        let wait = Duration::from_secs(wait);
        assert_eq!(t.pass(wait - Duration::from_millis(1)), [], "{wait:?}");
        assert_eq!(t.pass(Duration::from_millis(1)), again, "{wait:?}");
    }
    t.blob(A, link, fetched(1, 100));
    t.bad_files.clear();
    assert_eq!(t.act(open), again);
    t.blob(A, link, fetched(1, 100));
    assert_eq!(t.image(A, 0).full.state, ready(&t, 1));
}

/// A file found at the start is not on its way until asked for; asked
/// for offline, the copy is checked and shows.
#[test]
fn a_file_found_at_the_start_shows_offline_once_asked_for() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(crate::cache::path(dir.path(), hash(1)), b"x").unwrap();
    let mut t = T::new();
    *t.cache_mut() = Cache::open(dir.path()).unwrap();
    let link = t.online(A, vec![user(2, 1)]);
    t.msg(A, link, their_file(1, 1));
    assert_eq!(t.file_state(A, 1), FileState::Remote);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    t.files.clear();
    t.fetch_file(1);
    assert_eq!(t.files, [FileJob::Check(hash(1))]);
    assert_eq!(
        t.file_state(A, 1),
        FileState::Ready(t.cache().path(hash(1)))
    );
}

/// A file asked for stays in the cache only until it is ready: then the
/// cache lets it go as any other, so files opened one after another
/// never take more than its quota.
#[test]
fn files_opened_one_after_another_keep_within_the_cache() {
    let mut t = T::new();
    t.cache_mut().set_quota(250);
    let link = t.online(A, vec![user(2, 1)]);
    for n in 1..=3 {
        t.msg(A, link, their_file(n, 100));
        t.fetch_file(n);
        t.blob(A, link, fetched(n, 100));
        assert_eq!(
            t.file_state(A, n),
            FileState::Ready(t.cache().path(hash(n)))
        );
    }
    assert_eq!(t.deleted(), [hash(1)]);
    assert_eq!(t.file_state(A, 1), FileState::Remote);
}

/// A online with avatar 1 on the server.
fn online_with_avatar(t: &mut T) -> u64 {
    let out = t.act(set_avatar(None));
    t.made(&out, Ok(face(1)));
    let a = t.online(A, vec![]);
    t.blob(A, a, BlobEvent::Stored(hash(1)));
    t.msg(
        A,
        a,
        ServerMsg::Avatar {
            id: ME,
            avatar: Some(hash(1)),
        },
    );
    a
}

/// A new avatar the disk did not keep: avatar 1 goes up again at the next
/// action that settles the servers, and only then.
fn avatar_kept_back(t: &mut T) {
    t.bad_files.insert(hash(4));
    let out = t.act(set_avatar(None));
    let (_, out) = t.made(&out, Ok(face(4)));
    assert_eq!(out, []);
}

#[test]
fn an_older_page_already_asked_for_settles_nothing() {
    let mut t = T::new();
    online_with_avatar(&mut t);
    t.act(Action::Older(A));
    t.act(Action::ViewChat {
        server: A,
        channel: Some(SIDE),
    });
    avatar_kept_back(&mut t);
    assert_eq!(t.act(Action::Older(A)), []);
    assert_eq!(
        t.act(Action::RefreshAudio),
        [Out::RefreshAudio, Out::Put(A, hash(1))]
    );
}

#[test]
fn a_layer_for_a_server_gone_settles_nothing() {
    let mut t = T::new();
    t.act(Action::RemoveServer(B));
    online_with_avatar(&mut t);
    avatar_kept_back(&mut t);
    let layer = Action::WatchLayer {
        server: B,
        layer: None,
    };
    assert_eq!(t.act(layer), []);
    assert_eq!(
        t.act(Action::RefreshAudio),
        [Out::RefreshAudio, Out::Put(A, hash(1))]
    );
}

#[test]
fn an_invite_for_an_offline_server_still_settles_the_rest() {
    let mut t = T::new();
    online_with_avatar(&mut t);
    avatar_kept_back(&mut t);
    let invite = Action::CreateInvite {
        server: B,
        days: 1,
        admin: false,
        request: 1,
    };
    assert_eq!(t.act(invite), [Out::Put(A, hash(1))]);
}
