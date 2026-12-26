//! The Steam game a person plays: on a line of its own under their name in
//! the tree, at the top of their card on the stage, whole in the row's
//! hover and in the card a press opens. The game moves neither the name
//! along the row nor the 直播 tag and the mark.

use std::sync::atomic::Ordering;

use crate::support::drive::{
    Driver, engine, ink_of_text, nodes, packed, palette, place, start, track_layout_motion, until,
};
use crate::support::{Peer, server, video::FakeVideo};
use howl_client::{Action, Availability, Game, ShareSource};
use howl_ui::theme;
use nsh_core::platform::Os;
use nsh_core::prelude::*;
use nsh_testing::{DragOptions, Headless};

const LONG: &str = "Warhammer 40,000: Space Marine 2";

fn play(peer: &Peer, game: Option<Game>) {
    peer.client.act(Action::SetShareGame(true));
    peer.client.act(Action::SetPlaying(game));
}

fn long_game() -> Option<Game> {
    Game::new(2183900, LONG, None)
}

/// How many games the tree shows.
fn games(app: &Headless) -> usize {
    app.screen().count("id:tree >> id:game").unwrap()
}

/// Whether the tree shows `game` alone.
fn shows(app: &Headless, game: &str) -> bool {
    let named = app.screen().count(&format!("id:tree >> text:{game}"));
    games(app) == 1 && named.unwrap() == 1
}

/// What assistive technology says that names `game`: each node's name or
/// value.
fn said(app: &Headless, game: &str) -> Vec<String> {
    let mut all: Vec<_> = (nodes(app).into_iter())
        .flat_map(|n| [Some(n.name), n.value])
        .flatten()
        .filter(|s| s.contains(game))
        .collect();
    all.sort();
    all
}

/// Drives `flows::NOW_PLAYING`.
#[test]
fn a_game_shows_under_the_name_and_whole_on_hover() {
    crate::support::drives(&[howl_ui::flows::NOW_PLAYING]);
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let lan = Peer::join(&dirs.path().join("lan"), addr, key, "阿岚", 0, false);
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(crate::support::invite(addr)),
    ));
    until(&mut app, "the room", |a| {
        said(a, "阿岚").contains(&"阿岚".to_owned())
    });
    assert_eq!(games(&app), 0, "no one plays");

    // Chinese shows the Chinese name; the row says it once, and so does
    // the card on the stage.
    play(
        &lan,
        Game::new(2358720, "Black Myth: Wukong", Some("黑神话：悟空")),
    );
    until(&mut app, "the game", |a| shows(a, "黑神话：悟空"));
    assert_eq!(
        said(&app, "黑神话"),
        ["在线 · 正在玩 黑神话：悟空", "正在玩 黑神话：悟空"]
    );
    assert_eq!(
        ink_of_text(&app, "id:tree >> text:黑神话：悟空"),
        packed(palette().text_tertiary)
    );
    assert_eq!(
        ink_of_text(&app, "id:people >> text:黑神话：悟空"),
        packed(palette().text_secondary)
    );

    // The hover says the status, and under it the game whole.
    lan.client.act(Action::SetAvailability(Availability::Busy));
    lan.client.act(Action::SetNote(Some("开会".into())));
    play(&lan, long_game());
    let whole = format!("正在玩 {LONG}");
    until(&mut app, "a game with no Chinese name", |a| {
        said(a, "Warhammer") == [whole.clone(), format!("请勿打扰 · 开会 · {whole}")]
    });
    app.hover("id:tree >> role:button[阿岚]").unwrap();
    until(&mut app, "the hover", |a| {
        let texts = a.screen().texts();
        texts.contains(&"请勿打扰 · 开会") && texts.contains(&whole.as_str())
    });

    // The game ends: the row says the status alone, the card nothing.
    play(&lan, None);
    until(&mut app, "no game", |a| {
        games(a) == 0 && said(a, "开会") == ["请勿打扰 · 开会"] && said(a, "正在玩").is_empty()
    });
}

/// The row grows by a line for the game, over its whole width: under 直播
/// and the mark too, and beside a name as long as the row.
#[test]
fn a_game_has_the_width_of_the_row_under_the_name_and_the_marks() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let zhou = Peer::sharing(
        &dirs.path().join("zhou"),
        addr,
        key,
        "小周",
        0,
        FakeVideo::default(),
        ShareSource::Window(7),
    );
    zhou.client.act(Action::SetMuted(true));
    let long = "一个名字特别特别特别特别特别长的朋友他的名字真的很长";
    let friend = Peer::join(&dirs.path().join("long"), addr, key, long, 0, false);
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(crate::support::invite(addr)),
    ));
    let name = |who: &str| format!("id:tree >> text:{who}");
    let row = |who: &str| format!("id:tree >> role:button[{who}]");
    let (live, mark) = ("id:tree >> id:live", "id:tree >> id:mic-off");
    let (long_name, long_row) = (name(long), row(long));
    let zhou_row = row("小周，已闭麦");
    until(&mut app, "both in the tree", |a| {
        [live, mark, &long_name, &zhou_row]
            .iter()
            .all(|s| a.screen().layout(s).unwrap().is_some())
    });
    let still = [name("小周"), live.into(), mark.into()];
    let across = |a: &Headless| still.clone().map(|s| (place(a, &s).0, place(a, &s).2));
    let before = across(&app);
    let cut = place(&app, &long_name);
    assert_eq!(place(&app, &zhou_row).3, theme::ROW_MEMBER);

    play(&zhou, long_game());
    until(&mut app, "小周's game", |a| games(a) == 1);
    app.settle();
    assert_eq!(
        across(&app),
        before,
        "the name, 直播 and the mark keep their x"
    );
    let (left, top, wide, high) = place(&app, &zhou_row);
    assert_eq!(high, theme::ROW_TWO_LINE);
    let (x, y, width, line) = place(&app, "id:tree >> id:game");
    assert_eq!(x, before[0].0, "under the name's start");
    assert_eq!(x + width, left + wide - theme::SPACE_4, "to the row's end");
    for s in &still {
        let (_, over, _, h) = place(&app, s);
        assert!(over >= top && over + h <= y, "{s} over the game");
    }
    assert!(y + line <= top + high, "in the row");
    let (_, face, _, side) = place(&app, &format!("{zhou_row} >> nth=0 >> text:周"));
    assert_eq!(
        face + side / 2.0,
        top + high / 2.0,
        "the avatar in the middle"
    );

    // The new line is the row's to press as well.
    let low = point(px(wide / 2.0), px(high - 2.0));
    app.press_at(&zhou_row, low).unwrap();
    app.wait_id("id:popover");
    app.press_key("escape").unwrap();

    play(&zhou, None);
    until(&mut app, "no game", |a| games(a) == 0);
    app.settle();
    assert_eq!(
        place(&app, &zhou_row).3,
        theme::ROW_MEMBER,
        "one line again"
    );
    play(&friend, long_game());
    until(&mut app, "the friend's game", |a| games(a) == 1);
    app.settle();
    let (left, _, wide, high) = place(&app, &long_row);
    assert_eq!(high, theme::ROW_TWO_LINE);
    let now = place(&app, &long_name);
    assert_eq!((now.0, now.2), (cut.0, cut.2), "the name keeps its room");
    let (x, _, width, _) = place(&app, "id:tree >> id:game");
    assert_eq!((x, x + width), (now.0, left + wide - theme::SPACE_4));
}

/// The row of a person who starts or ends a game glides to its new height,
/// and jumps there with reduced motion; the rows under it move along.
#[test]
fn a_row_grows_for_a_game_with_the_trees_motion() {
    for reduced in [false, true] {
        let (addr, key) = server();
        let dirs = tempfile::tempdir().unwrap();
        let lan = Peer::join(&dirs.path().join("lan"), addr, key, "阿岚", 0, false);
        let mut window = engine(
            Os::MacOs,
            crate::support::config(
                dirs.path().join("me"),
                addr,
                key,
                Some(crate::support::invite(addr)),
            ),
        );
        window.environment.reduce_motion = reduced;
        let mut app = Driver::launch(window);
        let row = "id:tree >> role:button[阿岚]";
        // The channel after this one.
        let under = "id:tree >> role:button[游戏开黑]";
        app.wait_id(row);
        app.wait_id("id:tree >> label:林舟（你）");
        app.settle();
        let before = place(&app, under).1;
        let moved = track_layout_motion(&mut app, row);
        let grown = theme::ROW_TWO_LINE - theme::ROW_MEMBER;
        for (game, by) in [(long_game(), grown), (None, 0.0)] {
            let shown = usize::from(game.is_some());
            play(&lan, game);
            until(&mut app, "the change", |a| games(a) == shown);
            app.settle();
            assert_eq!(place(&app, under).1, before + by);
            assert_eq!(moved.swap(false, Ordering::Relaxed), !reduced);
        }
    }
}

/// On the smallest card too, the game stays over the avatar with its
/// speaking ring and ends before the mark.
#[test]
fn a_game_on_the_smallest_card_clears_the_avatar_and_the_mark() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let peers: Vec<_> = ["Amy", "Bob", "Cid", "Dee", "Eve"]
        .iter()
        .map(|name| Peer::join(&dirs.path().join(name), addr, key, name, 0, false))
        .collect();
    peers[0].client.act(Action::SetMuted(true));
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(crate::support::invite(addr)),
    ));
    let card = "id:people >> role:button[Amy，已闭麦]";
    until(&mut app, "everyone", |a| {
        a.screen().count("id:member-card").unwrap() == 6
            && a.screen().layout(card).unwrap().is_some()
    });
    let still = ["text:Amy", "id:mic-off"].map(|s| format!("{card} >> {s}"));
    let game = format!("{card} >> id:card-game");
    let beside = theme::SIDEBAR_WIDTH + theme::CARD_INSET;
    let small = size(
        px(beside + theme::STAGE_MIN),
        px(theme::WINDOW_MIN_HEIGHT - theme::ROW_CHANNEL),
    );
    for (window, smallest) in [(size(px(1280.0), px(800.0)), false), (small, true)] {
        app.set_viewport(window).unwrap();
        app.settle();
        let before = still.clone().map(|s| place(&app, &s));
        play(&peers[0], long_game());
        until(&mut app, "the game", |a| a.screen().count(&game) == Ok(1));
        app.settle();
        assert_eq!(still.clone().map(|s| place(&app, &s)), before);
        let (left, top, wide, high) = place(&app, card);
        let least = (theme::MEMBER_CARD_MIN_WIDTH, theme::MEMBER_CARD_MIN_HEIGHT);
        assert_eq!((wide, high) == least, smallest, "{wide} x {high}");
        let (x, y, width, line) = place(&app, &game);
        let (_, face, side, _) = place(&app, &format!("{card} >> id:stage-avatar"));
        let (gap, ring) = theme::ring(side);
        assert!(y > top && y + line <= face - gap - ring, "over the ring");
        assert_eq!(x, before[0].0, "over the start of the name");
        let (mark, over, _, tall) = before[1];
        assert!(x > left && x + width < mark, "before the mark");
        if !smallest {
            assert_eq!(y + line / 2.0, over + tall / 2.0, "level with the mark");
        }
        play(&peers[0], None);
        until(&mut app, "no game", |a| a.screen().count(&game) == Ok(0));
    }
}

/// The card a press opens has the whole name, on more than one line if it
/// needs them. A game that starts or ends while the pointer is down on
/// the card moves nothing under it until the pointer lifts.
#[test]
fn the_persons_card_names_the_game_and_holds_still_under_a_press() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let lan = Peer::join(&dirs.path().join("lan"), addr, key, "阿岚", 0, false);
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(crate::support::invite(addr)),
    ));
    let row = "id:tree >> role:button[阿岚]";
    app.wait_id(row);
    app.press(row).unwrap();
    app.wait_id("id:popover");
    app.settle();
    let part = "id:popover >> id:now-playing";
    let controls = "id:popover >> id:volume";
    let parts = |a: &Headless| a.screen().count(part).unwrap();
    assert_eq!(parts(&app), 0, "no game, no part for one");

    let long = "The Elder Scrolls V: Skyrim Special Edition Anniversary Upgrade";
    let mut at = place(&app, controls);
    for (game, shown) in [(Game::new(489830, long, None), 1), (None, 0)] {
        let nudge = point(px(12.0), px(0.0));
        app.drag_and_hold(
            "id:popover >> id:slider-thumb",
            nudge,
            DragOptions::default(),
        )
        .unwrap();
        play(&lan, game);
        until(&mut app, "the row's change", |a| games(a) == shown);
        app.settle();
        assert_eq!(parts(&app), 1 - shown, "held");
        assert_eq!(place(&app, controls), at, "under the pointer");
        app.drop_held().unwrap();
        until(&mut app, "the card's change", |a| parts(a) == shown);
        app.settle();
        let now = place(&app, controls);
        assert_eq!(now.1 > at.1, shown == 1, "{at:?} to {now:?}");
        at = now;
        if shown == 1 {
            let (_, _, wide, high) = place(&app, &format!("{part} >> text:{long}"));
            assert_eq!(high, 2.0 * theme::FONT_BODY.line, "whole, on two lines");
            assert!(wide <= theme::POPOVER_WIDTH - 2.0 * theme::SPACE_8);
            let whole = format!("正在玩 {long}");
            // The card on the stage, this card, and the row.
            assert_eq!(
                said(&app, long),
                [format!("在线 · {whole}"), whole.clone(), whole]
            );
        }
    }
}
