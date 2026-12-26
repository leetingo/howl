//! The pictures of the game played: the name goes first, the pictures follow
//! once each server has them.

use std::sync::Arc;

use super::*;
use crate::view::{Game, Playing};

const BOB: UserId = UserId([2; 32]);

/// Dota 2 with an icon and a wide picture whose files hold these bytes.
fn dota(icon: Option<u8>, wide: Option<u8>) -> Action {
    game(570, icon, wide)
}

fn game(app: u32, icon: Option<u8>, wide: Option<u8>) -> Action {
    let file = |n: u8| Arc::from([n; 9]);
    let mut game = Game::new(app, "Dota 2", None).unwrap();
    (game.icon, game.wide) = (icon.map(file), wide.map(file));
    Action::SetPlaying(Some(game))
}

fn wire(app: u32, icon: Option<u8>, wide: Option<u8>) -> Option<howl_proto::Game> {
    let game = howl_proto::Game::new(app, "Dota 2", None).unwrap();
    Some(howl_proto::Game {
        icon: icon.map(hash),
        wide: wide.map(hash),
        ..game
    })
}

/// The message to `key` of a game with the blobs of these numbers.
fn tells(key: ServerKey, icon: Option<u8>, wide: Option<u8>) -> Out {
    Out::Send(key, ClientMsg::SetPlaying(wire(570, icon, wide)))
}

fn put(key: ServerKey, n: u8) -> Out {
    Out::Put(key, hash(n))
}

fn told(id: UserId, playing: Option<howl_proto::Game>) -> ServerMsg {
    ServerMsg::Playing { id, playing }
}

impl T {
    /// The job in `out` makes the blob `n` of a game's picture.
    fn drawn(&mut self, out: &[Out], n: u8) -> Vec<Out> {
        self.made(out, Ok(Made::Game(hash(n), vec![n; 100]))).1
    }

    fn stored(&mut self, key: ServerKey, n: u8) -> Vec<Out> {
        let link = self.link(key);
        self.blob(key, link, BlobEvent::Stored(hash(n)))
    }

    /// Plays Dota 2 with the pictures 1 and 2, whose blobs are 11 and 12,
    /// until each of `servers` has them.
    fn plays(&mut self, servers: &[ServerKey]) {
        self.act(Action::SetShareGame(true));
        let out = self.act(dota(Some(1), Some(2)));
        let out = self.drawn(&out, 11);
        self.drawn(&out, 12);
        for key in servers {
            self.stored(*key, 11);
            let out = self.stored(*key, 12);
            assert_eq!(out, [tells(*key, Some(11), Some(12))]);
        }
    }
}

fn shapes(out: &[Out]) -> Vec<Shape> {
    (out.iter())
        .filter_map(|o| match o {
            Out::Make { shape, .. } => Some(*shape),
            _ => None,
        })
        .collect()
}

/// The name waits for nothing, and both pictures go in one message once the
/// server has both.
#[test]
fn the_name_goes_first_and_the_pictures_once_stored() {
    let mut t = T::new();
    t.online(A, vec![]);
    t.act(Action::SetShareGame(true));
    let out = t.act(dota(None, None));
    assert_eq!(out, [tells(A, None, None)]);
    let out = t.act(dota(Some(1), Some(2)));
    assert_eq!(shapes(&out), [Shape::GameIcon]);
    assert_eq!(out.len(), 1, "the name went already");
    let out = t.drawn(&out, 11);
    assert_eq!(shapes(&out), [Shape::GameWide]);
    assert_eq!(out[1..], [put(A, 11)]);
    assert_eq!(t.drawn(&out, 12), [put(A, 12)]);
    assert_eq!(t.stored(A, 11), [], "the wide one is on its way");
    assert_eq!(t.stored(A, 12), [tells(A, Some(11), Some(12))]);
    // The device says so again at each look.
    assert_eq!(t.act(dota(Some(1), Some(2))), []);
}

/// A picture that does not read, or that the server did not store, leaves
/// the other one. No one hears of an error, and none goes up again.
#[test]
fn a_picture_that_fails_leaves_the_other() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.act(Action::SetShareGame(true));
    let out = t.act(dota(Some(1), Some(2)));
    let (_, out) = t.made(&out, Err(ImageError::Unreadable));
    assert_eq!(t.drawn(&out, 12), [put(A, 12)]);
    assert_eq!(t.stored(A, 12), [tells(A, None, Some(12))]);
    assert_eq!(t.bad_images(), []);

    let out = t.act(dota(Some(3), Some(2)));
    assert_eq!(out[1..], [tells(A, None, None)]);
    assert_eq!(t.drawn(&out, 13), [put(A, 13)]);
    let out = t.blob(A, link, BlobEvent::Unstored(hash(13)));
    assert_eq!(out, [tells(A, None, Some(12))]);
    assert_eq!(t.bad_images(), []);
    assert_eq!(t.act(dota(Some(3), Some(2))), []);
}

/// What an earlier game's pictures still do, being made or on their way up,
/// changes nothing of the game played now, or of none.
#[test]
fn a_game_that_changed_takes_no_picture_of_the_one_before() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.act(Action::SetShareGame(true));
    let making = t.act(dota(Some(1), None));
    let out = t.act(game(730, Some(3), None));
    let new = |icon| Out::Send(A, ClientMsg::SetPlaying(wire(730, icon, None)));
    assert_eq!(out, [new(None)]);
    let out = t.drawn(&making, 11);
    assert_eq!(shapes(&out), [Shape::GameIcon]);
    assert_eq!(out.len(), 1, "nothing goes up for the game before");
    assert_eq!(t.drawn(&out, 13), [put(A, 13)]);

    // The next one starts while that picture goes up.
    let out = t.act(dota(Some(4), None));
    assert_eq!(out[1..], [tells(A, None, None)]);
    assert_eq!(t.stored(A, 13), []);
    t.drawn(&out, 14);
    let none = Out::Send(A, ClientMsg::SetPlaying(None));
    assert_eq!(t.act(Action::SetShareGame(false)), [none]);
    assert_eq!(t.stored(A, 14), [], "shared no more");

    // Both are there by now, and go at once with their games.
    t.act(Action::SetShareGame(true));
    assert_eq!(t.act(game(730, Some(3), None)), [new(Some(13))]);
    // A link that drops takes the upload with it.
    let out = t.act(dota(Some(5), None));
    t.drawn(&out, 15);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    assert_eq!(t.blob(A, link, BlobEvent::Stored(hash(15))), []);
}

/// Each server has its own uploads, and one before wire revision 10 hears
/// of the name alone.
#[test]
fn each_server_hears_of_what_it_has() {
    let mut t = T::new();
    t.online(A, vec![]);
    t.online_at(B, vec![], howl_proto::GAME_ART_REV - 1);
    t.act(Action::SetShareGame(true));
    let out = t.act(dota(Some(1), Some(2)));
    assert_eq!(out[1..], [tells(A, None, None), tells(B, None, None)]);
    let out = t.drawn(&out, 11);
    assert_eq!(out[1..], [put(A, 11)]);
    assert_eq!(t.drawn(&out, 12), [put(A, 12)]);
    t.stored(A, 11);
    assert_eq!(t.stored(A, 12), [tells(A, Some(11), Some(12))]);
}

/// A new session names what the server stored before, at once. A server
/// that lost a picture meanwhile gets it once more.
#[test]
fn a_new_session_uploads_only_what_the_server_lost() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.plays(&[A]);
    let mut link = link;
    let mut again = |t: &mut T| {
        t.event(A, link, LinkEvent::Lost(Failure::Dropped));
        link = T::dialed(&t.retry(A), A);
        let out = t.welcome(A, link, &["Lobby", "Side"]);
        let ours = |o: &Out| matches!(o, Out::Put(..) | Out::Send(_, ClientMsg::SetPlaying(_)));
        (link, out.into_iter().filter(ours).collect::<Vec<_>>())
    };
    let (link, out) = again(&mut t);
    assert_eq!(out, [tells(A, Some(11), Some(12))]);
    let whole = told(ME, wire(570, Some(11), Some(12)));
    assert_eq!(t.msg(A, link, whole), []);

    let (link, _) = again(&mut t);
    let out = t.msg(A, link, told(ME, wire(570, None, Some(12))));
    assert_eq!(out, [put(A, 11), tells(A, None, None)]);
    assert_eq!(t.msg(A, link, told(ME, wire(570, None, None))), []);
    assert_eq!(t.stored(A, 11), [tells(A, Some(11), Some(12))]);
    // One that a server drops right after it stored it does not go forever.
    assert_eq!(t.msg(A, link, told(ME, wire(570, None, Some(12)))), []);
}

/// The word on a game's name, still on its way as the pictures went, says
/// nothing of them.
#[test]
fn a_late_word_on_the_name_loses_no_picture() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.plays(&[A]);
    t.act(Action::SetPlaying(None));
    t.act(dota(None, None));
    assert_eq!(
        t.act(dota(Some(1), Some(2))),
        [tells(A, Some(11), Some(12))]
    );
    for playing in [
        wire(570, None, None),
        wire(570, Some(11), Some(12)),
        None,
        wire(570, None, None),
        wire(570, Some(11), Some(12)),
    ] {
        assert_eq!(t.msg(A, link, told(ME, playing)), []);
    }
}

/// What the user sends goes up before a game's pictures.
#[test]
fn a_chat_picture_goes_up_before_a_games() {
    let mut t = T::new();
    t.online(A, vec![]);
    t.act(Action::SetShareGame(true));
    let out = t.ask();
    t.act(dota(Some(1), None));
    let made = Made::Picture(picture(20), [vec![1; 1000], vec![2; 100]]);
    let (_, out) = t.made(&out, Ok(made));
    assert_eq!(shapes(&out), [Shape::GameIcon]);
    assert_eq!(out[1..], [put(A, 20), put(A, 120)]);
    assert_eq!(t.drawn(&out, 11), [], "the picture is on its way");
    t.stored(A, 20);
    let out = t.stored(A, 120);
    assert!(matches!(
        out[..],
        [Out::Send(A, ClientMsg::Say { .. }), Out::Put(..)]
    ));
    assert_eq!(out[1], put(A, 11));
}

/// The pictures of the games others play come by their hashes, each once,
/// and stay in the cache while one of them plays.
#[test]
fn the_pictures_of_a_game_in_the_room_are_fetched_and_kept() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let bob = User {
        playing: wire(570, Some(1), Some(2)),
        ..user(2, 1)
    };
    let both = [
        get(hash(1), Purpose::GameIcon),
        get(hash(2), Purpose::GameWide),
    ];
    assert_eq!(t.msg(A, link, ServerMsg::Joined(bob)), both);
    t.msg(A, link, ServerMsg::Joined(user(3, 1)));
    let same = told(UserId([3; 32]), wire(570, Some(1), Some(2)));
    assert_eq!(t.msg(A, link, same), []);
    t.blob(A, link, fetched(1, 100));
    t.blob(A, link, BlobEvent::Missing(hash(2)));
    let img = |n, state| {
        Some(Img {
            hash: hash(n),
            state,
        })
    };
    let shows = Some(Playing {
        name: "Dota 2".into(),
        name_zh: None,
        icon: img(1, ready(&t, 1)),
        wide: img(2, ImgState::Gone),
    });
    assert_eq!(member(&t.room(A), BOB).playing, shows);
    // A message that names a picture again asks for it again.
    let news = told(BOB, wire(570, None, Some(2)));
    assert_eq!(t.msg(A, link, news), [get(hash(2), Purpose::GameWide)]);

    t.cache_mut().set_quota(50);
    t.blob(A, link, fetched(2, 100));
    assert!(t.cache().has(hash(1)), "the other one plays on");
    t.msg(A, link, told(UserId([3; 32]), None));
    t.blob(A, link, fetched(9, 100));
    assert!(!t.cache().has(hash(1)), "no one plays it with an icon");
    assert!(t.cache().has(hash(2)));
}
