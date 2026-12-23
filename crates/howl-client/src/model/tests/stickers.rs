use howl_proto::{RecalledBy, STICKERS_REV};

use super::*;

const BOB: UserId = UserId([2; 32]);

fn sticker(n: u8) -> Sticker {
    Sticker {
        hash: hash(n),
        width: 320,
        height: 240,
    }
}

fn made(n: u8) -> Result<Made, ImageError> {
    Ok(Made::Sticker(sticker(n), vec![n; 100]))
}

fn set(stickers: impl IntoIterator<Item = u8>) -> ServerMsg {
    ServerMsg::Stickers(stickers.into_iter().map(sticker).collect())
}

/// Bob's message `seq` in Lobby with the sticker `n`.
fn stuck(seq: u64, n: u8) -> howl_proto::Chat {
    howl_proto::Chat {
        sticker: Some(sticker(n)),
        ..chat(BOB, seq, "")
    }
}

fn recall(seq: u64) -> ServerMsg {
    ServerMsg::Recalled {
        recalls: vec![howl_proto::Recall {
            channel: LOBBY,
            seq,
            by: RecalledBy::Author,
            last: 0,
        }],
        newest: seq + 1,
        cut: false,
    }
}

fn picked() -> NewSticker {
    NewSticker::Image(Source::Bytes(vec![1]))
}

/// Whether a `Say` in `out` holds a sticker, for each.
fn says(out: &[Out]) -> Vec<Option<Sticker>> {
    (out.iter())
        .filter_map(|o| match o {
            Out::Send(_, ClientMsg::Say { sticker, .. }) => Some(*sticker),
            _ => None,
        })
        .collect()
}

impl T {
    fn set_of(&self, server: Option<ServerKey>) -> Vec<(Sticker, ImgState)> {
        let shown = self.m.stickers(server).into_iter();
        shown.map(|s| (s.sticker, s.state)).collect()
    }

    /// 我的表情, each with its file here.
    fn mine(&self) -> Vec<Sticker> {
        let mine = self.set_of(None).into_iter().map(|(sticker, state)| {
            assert_eq!(state, ImgState::Ready(self.cache().path(sticker.hash)));
            sticker
        });
        mine.collect()
    }

    /// Adds the image that makes the sticker `n`. No answer yet while it is
    /// on its way.
    fn add(&mut self, to: Option<ServerKey>, n: u8) -> (Option<Added>, Vec<Out>) {
        self.m.add_sticker(to, picked());
        assert_eq!(self.added(), [], "to be made first");
        let out = self.step();
        let out = self.made(&out, made(n)).1;
        (self.added().pop(), out)
    }

    /// Adds `new`, which the model refuses or takes at once.
    fn add_now(&mut self, to: Option<ServerKey>, new: NewSticker) -> (Added, Vec<Out>) {
        let job = self.m.add_sticker(to, new);
        let out = self.step();
        let added = self.m.take_added();
        let [(answered, added)] = added[..] else {
            panic!("{added:?}")
        };
        assert_eq!(answered, job);
        (added, out)
    }

    /// The answers since the last call.
    fn added(&mut self) -> Vec<Added> {
        let added = self.m.take_added().into_iter();
        added.map(|(_, added)| added).collect()
    }

    /// Puts the sticker `n`, which a message or a set shows, in 我的表情.
    fn keep(&mut self, n: u8) {
        let shown = NewSticker::Shown(sticker(n));
        assert_eq!(self.add_now(None, shown).0, Ok(()));
    }

    fn stick(&mut self, n: u8) -> (Sent, Vec<Out>) {
        let sent = self.m.say_sticker(A, LOBBY, sticker(n), None);
        (sent, self.step())
    }

    fn admin(&mut self, link: u64) {
        let id = ME;
        self.msg(A, link, ServerMsg::Admin { id, admin: true });
    }
}

/// 我的表情 holds each sticker once, the newest first, from an image or a
/// message, offline too, `MAX_STICKERS` at most, and holds the same after a
/// restart. One the core cannot make is refused with the reason, and one the
/// disk does not take does not stay.
#[test]
fn ones_own_stickers_last_newest_first_up_to_the_bound() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    assert_eq!(t.add(None, 1).0, Some(Ok(())));
    assert_eq!(t.add(None, 2).0, Some(Ok(())));
    let shown = NewSticker::Shown(sticker(3));
    let (added, _) = t.add_now(None, NewSticker::Shown(sticker(3)));
    assert_eq!(added, Err(NotAdded::NoFile), "not shown yet");
    t.msg(A, link, heard(1, stuck(5, 3)));
    t.blob(A, link, fetched(3, 100));
    assert_eq!(t.add_now(None, shown).0, Ok(()));
    assert_eq!(t.add(None, 1).0, Some(Ok(())), "there already");
    assert_eq!(t.mine(), [3, 2, 1].map(sticker));

    t.m.add_sticker(None, picked());
    let out = t.step();
    t.made(&out, Err(ImageError::TooLarge));
    let too_large = Err(NotAdded::Image(ImageError::TooLarge));
    assert_eq!(t.added(), [too_large]);
    t.bad_files.insert(hash(4));
    let not_saved = Err(NotAdded::Image(ImageError::NotSaved));
    assert_eq!(t.add(None, 4).0, Some(not_saved));
    assert_eq!(t.bad_images(), [], "no avatar's");

    let mut t = t.restart();
    t.act(Action::OpenStickers(A));
    assert_eq!(t.mine(), [3, 2, 1].map(sticker));
    t.act(Action::RemoveSticker(hash(2)));
    assert_eq!(t.add(None, 5).0, Some(Ok(())));
    assert_eq!(t.mine(), [5, 3, 1].map(sticker));

    for n in 6..=202 {
        assert_eq!(t.add(None, n).0, Some(Ok(())), "{n}");
    }
    assert_eq!(t.mine().len(), MAX_STICKERS);
    assert_eq!(t.add_now(None, picked()).0, Err(NotAdded::Full));
    let there = NewSticker::Shown(sticker(5));
    assert_eq!(t.add_now(None, there).0, Ok(()), "there already");
}

/// The files of 我的表情 leave with no eviction and no recall, but once the
/// user takes them out, unless a message names them.
#[test]
fn ones_own_sticker_keeps_its_file_until_taken_out() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    t.msg(A, link, heard(1, stuck(5, 1)));
    t.blob(A, link, fetched(1, 100));
    t.keep(1);
    t.msg(A, link, heard(1, stuck(6, 2)));
    t.blob(A, link, fetched(2, 100));
    t.keep(2);
    t.msg(A, link, recall(5));
    assert_eq!(t.chat(A).unwrap().messages[0].sticker, None);
    t.act(Action::Disconnect(A));
    t.act(Action::RemoveServer(B));
    let mut t = t.restart();
    t.cache_mut().set_quota(50);
    assert_eq!(t.add(None, 3).0, Some(Ok(())));
    assert_eq!(t.deleted(), [], "over the quota");
    t.act(Action::OpenStickers(A));
    assert_eq!(t.mine(), [3, 2, 1].map(sticker));
    t.act(Action::RemoveSticker(hash(1)));
    assert_eq!(t.deleted(), [hash(1)]);
    t.act(Action::RemoveSticker(hash(2)));
    assert_eq!(t.deleted(), [], "a message names it");
    // Nothing brings it back after another start.
    assert_eq!(t.restart().set_of(None).len(), 1);
}

/// A sticker goes out at once, as the server mostly has it, and is uploaded
/// once the server says it lacks it. One a lost link failed goes again by
/// hand, and one said offline is kept so too.
#[test]
fn a_sticker_is_uploaded_only_to_a_server_that_lacks_it() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    assert_eq!(t.add(None, 1).0, Some(Ok(())));
    let (sent, out) = t.stick(1);
    assert_eq!((sent, says(&out)), (Ok(()), vec![Some(sticker(1))]));
    assert_eq!(out.len(), 1, "no upload: {out:?}");
    let first = echo(&out, 5);
    assert_eq!(first.sticker, Some(sticker(1)));
    assert_eq!(
        t.msg(A, link, ServerMsg::NotSaid(first.say_id)),
        [Out::Put(A, hash(1))]
    );
    let out = t.blob(A, link, BlobEvent::Stored(hash(1)));
    assert_eq!(says(&out), [Some(sticker(1))]);
    t.msg(A, link, heard(1, echo(&out, 5)));
    let line = &t.chat(A).unwrap().messages[0];
    assert_eq!(line.delivery, Delivery::Sent);
    let shown = line.sticker.clone().unwrap();
    assert_eq!((shown.sticker, shown.state), (sticker(1), ready(&t, 1)));

    assert_eq!(t.stick(1).0, Ok(()));
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let (sent, out) = t.stick(1);
    assert_eq!((sent, says(&out).len()), (Ok(()), 0));
    let ids: Vec<_> = (t.chat(A).unwrap().messages.iter())
        .filter(|m| m.delivery == Delivery::Failed)
        .map(|m| m.id)
        .collect();
    assert_eq!(ids.len(), 2);
    let old = at_rev(
        welcome(vec!["Lobby".into()], vec![user(2, 1)]),
        STICKERS_REV - 1,
    );
    let link = T::dialed(&t.retry(A), A);
    t.event(A, link, old);
    assert_eq!(t.resend(ids[0]), [], "an older server takes none");
    assert_eq!(t.stick(1), (Err(NotSent::NotHere), vec![]));
    assert!(!t.room(A).rights.send_stickers);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let link = T::dialed(&t.retry(A), A);
    t.event(A, link, welcome(vec!["Lobby".into()], vec![user(2, 1)]));
    assert_eq!(says(&t.resend(ids[0])), [Some(sticker(1))]);
}

/// Only an admin of an online server that takes stickers adds one to its
/// set, up to `MAX_STICKERS`: the server gets the blob, then the request,
/// and once more when the blob went meanwhile.
#[test]
fn an_admin_adds_to_the_servers_set() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let refused = |t: &mut T| t.add_now(Some(A), picked()).0;
    assert_eq!(refused(&mut t), Err(NotAdded::NotAdmin));
    let rights = t.room(A).rights;
    assert!(rights.send_stickers && !rights.manage_stickers);
    t.admin(link);
    assert!(t.room(A).rights.manage_stickers);

    let ask = || Out::Send(A, ClientMsg::AddSticker(hash(1)));
    let (added, out) = t.add(Some(A), 1);
    assert_eq!((added, out), (None, vec![Out::Put(A, hash(1))]));
    let out = t.blob(A, link, BlobEvent::Stored(hash(1)));
    assert_eq!(out, [ask()]);
    let gone = ServerMsg::Denied(Denied::NoImage);
    assert_eq!(t.msg(A, link, gone), [Out::Put(A, hash(1))]);
    assert_eq!(t.blob(A, link, BlobEvent::Stored(hash(1))), [ask()]);
    assert_eq!((t.set_of(Some(A)), t.added()), (vec![], vec![]));
    t.msg(A, link, set([1]));
    assert_eq!(t.added(), [Ok(())], "once the server says so");
    assert_eq!(t.set_of(Some(A)), [(sticker(1), ready(&t, 1))]);
    let shown = || NewSticker::Shown(sticker(1));
    assert_eq!(t.add_now(Some(A), shown()), (Ok(()), vec![]));
    assert_eq!(t.add_now(None, shown()).0, Ok(()), "from the server's set");
    let remove = Action::Admin {
        server: A,
        change: AdminChange::RemoveSticker(hash(1)),
    };
    let out = t.act(remove);
    assert_eq!(out, [Out::Send(A, ClientMsg::RemoveSticker(hash(1)))]);

    t.msg(A, link, set(2..=201));
    assert_eq!(refused(&mut t), Err(NotAdded::Full));
    t.msg(A, link, set([]));
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    assert_eq!(refused(&mut t), Err(NotAdded::Unavailable));
}

/// The link that drops takes the additions on their way with it, asked for
/// or not yet, made or not yet, and each is answered so. One the set shows is
/// there, and one for 我的表情 goes on.
#[test]
fn a_sticker_lost_on_its_way_to_the_set_is_answered() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.admin(link);
    for n in 1..=3 {
        assert_eq!(t.add(Some(A), n).0, None);
    }
    for n in 1..=2 {
        let out = t.blob(A, link, BlobEvent::Stored(hash(n)));
        assert_eq!(out, [Out::Send(A, ClientMsg::AddSticker(hash(n)))]);
    }
    t.msg(A, link, set([1]));
    assert_eq!(t.added(), [Ok(())]);
    t.m.add_sticker(Some(A), picked());
    let making = t.step();
    t.m.add_sticker(Some(A), picked());
    t.m.add_sticker(None, picked());
    assert_eq!(t.step(), [], "one sticker is made at a time");
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    assert_eq!(t.added(), [Err(NotAdded::Unavailable); 4]);
    assert_eq!(t.bad_images(), [], "no avatar's");
    let out = t.made(&making, made(4)).1;
    assert_eq!(t.added(), [], "answered already");
    t.made(&out, made(5));
    assert_eq!((t.added(), t.mine()), (vec![Ok(())], vec![sticker(5)]));
}

/// One the server did not store, or whose bytes it lost twice, is answered
/// too.
#[test]
fn a_sticker_the_server_does_not_store_is_answered() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.admin(link);
    let not_saved = [Err(NotAdded::Image(ImageError::NotSaved))];
    t.add(Some(A), 1);
    t.blob(A, link, BlobEvent::Unstored(hash(1)));
    assert_eq!(t.added(), not_saved);
    t.add(Some(A), 2);
    for _ in 0..2 {
        assert_eq!(t.added(), []);
        t.blob(A, link, BlobEvent::Stored(hash(2)));
        t.msg(A, link, ServerMsg::Denied(Denied::NoImage));
    }
    assert_eq!(t.added(), not_saved);
    assert_eq!(t.bad_images(), []);
}

/// A picture for the chat is made beside a sticker, and before the stickers
/// that wait.
#[test]
fn a_picture_does_not_wait_for_the_stickers() {
    let mut t = T::new();
    t.online(A, vec![]);
    t.m.add_sticker(None, picked());
    t.m.add_sticker(None, picked());
    let shapes = |out: Vec<Out>| -> Vec<Shape> {
        (out.into_iter())
            .filter_map(|o| match o {
                Out::Make { shape, .. } => Some(shape),
                _ => None,
            })
            .collect()
    };
    let stickers = t.step();
    let picture = t.ask();
    assert_eq!(shapes(picture), [Shape::Attachment]);
    assert_eq!(shapes(t.ask()), [], "one picture at a time");
    assert_eq!(shapes(stickers), [Shape::Sticker]);
}

/// A sticker the server refused for its set is answered with the reason, and
/// stays refused: neither another one's lost blob nor the end of the link
/// brings it up again. One it has not answered yet goes on.
#[test]
fn a_sticker_the_set_refused_is_done() {
    let whys = [
        (Denied::TooManyStickers, NotAdded::Full),
        (Denied::NotAdmin, NotAdded::NotAdmin),
    ];
    for (why, answer) in whys {
        let mut t = T::new();
        let link = t.online(A, vec![]);
        t.admin(link);
        for n in 1..=2 {
            assert_eq!(t.add(Some(A), n).0, None);
            t.blob(A, link, BlobEvent::Stored(hash(n)));
        }
        assert_eq!(t.msg(A, link, ServerMsg::Denied(why)), []);
        assert_eq!(t.added(), [Err(answer)]);
        let gone = ServerMsg::Denied(Denied::NoImage);
        assert_eq!(t.msg(A, link, gone), [Out::Put(A, hash(2))]);
        t.blob(A, link, BlobEvent::Stored(hash(2)));
        t.msg(A, link, ServerMsg::Denied(why));
        assert_eq!(t.added(), [Err(answer)]);
        t.event(A, link, LinkEvent::Lost(Failure::Dropped));
        assert_eq!((t.added(), t.bad_images()), (vec![], vec![]));
    }
}

/// A sticker of sides none may have is refused, not sent or kept.
#[test]
fn a_sticker_out_of_bounds_is_refused() {
    let mut t = T::new();
    t.online(A, vec![user(2, 1)]);
    assert_eq!(t.add(None, 1).0, Some(Ok(())));
    for (width, height) in [(0, 240), (320, 321)] {
        let bad = Sticker {
            width,
            height,
            ..sticker(1)
        };
        let said = t.m.say_sticker(A, LOBBY, bad, None);
        assert_eq!((said, t.step()), (Err(NotSent::Unreadable), vec![]));
        let (added, out) = t.add_now(None, NewSticker::Shown(bad));
        let unreadable = NotAdded::Image(ImageError::Unreadable);
        assert_eq!((added, out), (Err(unreadable), vec![]));
    }
}

/// The files of a server's set come once the user opens it, and stay
/// through an eviction and a recall while the set holds them, also over a
/// restart. One taken out goes, unless something else names it.
#[test]
fn the_files_of_a_servers_set_stay_while_it_holds_them() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let get = |n| get(hash(n), Purpose::Sticker);
    assert_eq!(t.msg(A, link, set([1, 2, 3])), []);
    assert_eq!(t.act(Action::OpenStickers(A)), [1, 2, 3].map(get));
    assert_eq!(t.set_of(Some(A))[0], (sticker(1), ImgState::Loading));
    for n in 1..=3 {
        t.blob(A, link, fetched(n, 100));
    }
    assert_eq!(t.msg(A, link, set([1, 2, 3, 4])), [get(4)]);
    t.blob(A, link, fetched(4, 100));
    t.keep(3);
    for n in 1..=2 {
        t.msg(A, link, heard(1, stuck(5 + u64::from(n), n)));
    }
    t.cache_mut().set_quota(50);
    assert_eq!(t.add(None, 5).0, Some(Ok(())));
    assert_eq!(t.deleted(), []);

    // The recall comes before the set does at the next login.
    let mut t = t.restart();
    let link = t.online(A, vec![user(2, 1)]);
    t.msg(A, link, recall(6));
    assert_eq!(t.deleted(), [], "the set held it when last told");
    t.msg(A, link, set([4]));
    let mut gone = t.deleted();
    gone.sort();
    assert_eq!(gone, [hash(1)], "2 is in a message, 3 is one's own");

    // A server of an older build has no set.
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    assert_eq!(t.set_of(Some(A)).len(), 1, "the room stays as it was");
    let link = T::dialed(&t.retry(A), A);
    let old = welcome(vec!["Lobby".into()], vec![user(2, 1)]);
    t.event(A, link, at_rev(old, STICKERS_REV - 1));
    assert_eq!((t.set_of(Some(A)), t.deleted()), (vec![], vec![hash(4)]));
}

/// The front end hears of each set as it changes, and that a server's went
/// with its room or the server.
#[test]
fn each_set_is_told_as_it_changes() {
    let mut t = T::new();
    let told = |t: &mut T| -> Vec<_> {
        (t.m.updates().into_iter())
            .filter_map(|u| match u {
                Update::Stickers { server, stickers } => Some((server, stickers.len())),
                _ => None,
            })
            .collect()
    };
    let link = t.online(A, vec![]);
    let other = t.online(B, vec![]);
    assert_eq!(told(&mut t), []);
    t.msg(A, link, set([1, 2]));
    t.msg(B, other, set([1]));
    let mut both = told(&mut t);
    both.sort_by_key(|(_, len)| *len);
    assert_eq!(both, [(Some(B), 1), (Some(A), 2)]);
    assert_eq!(t.add(None, 1).0, Some(Ok(())));
    let mut mine = told(&mut t);
    mine.retain(|(server, _)| server.is_none());
    assert_eq!(mine, [(None, 1)]);
    t.act(Action::Disconnect(A));
    assert_eq!(told(&mut t), [(Some(A), 0)]);
    t.act(Action::RemoveServer(B));
    assert_eq!(told(&mut t), [(Some(B), 0)]);
}

/// A sticker that replies to this user's message is a note that says so.
#[test]
fn a_sticker_may_reply() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    assert_eq!(t.add(None, 1).0, Some(Ok(())));
    t.msg(A, link, heard(1, chat(BOB, 5, "who?")));
    t.m.say_sticker(A, LOBBY, sticker(1), Some(5)).unwrap();
    let out = t.step();
    let replies = matches!(
        &out[..],
        [Out::Send(A, ClientMsg::Say { reply: Some(5), .. })]
    );
    assert!(replies, "{out:?}");
    let mine = echo(&out, 6);
    t.msg(A, link, heard(1, mine.clone()));
    let reply = howl_proto::Quote {
        seq: 6,
        said: mine.excerpt(),
    };
    assert!(reply.said.as_ref().unwrap().sticker);
    let answer = howl_proto::Chat {
        reply: Some(reply),
        ..stuck(7, 2)
    };
    t.msg(A, link, heard(1, answer));
    let notes = t.room(A).mentions;
    assert_eq!(
        (notes.len(), &*notes[0].text, notes[0].sticker),
        (1, "", true)
    );
}
