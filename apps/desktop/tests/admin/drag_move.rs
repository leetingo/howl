//! A person dragged onto another channel in the column moves there: an
//! admin drags anyone from their row or their card, and anyone drags
//! themselves, which joins that channel. The chip follows the pointer
//! while the drag runs; Esc cancels it.

use std::net::SocketAddr;
use std::time::Duration;

use howl_client::{Action, Game, ServerKey, Token};
use howl_ui::theme;
use nsh_core::geometry::{point, px};
use nsh_testing::{DragOptions, Headless, TouchAction, TouchPointer};

use crate::support::drive::{Driver, copy_invite, named, start, until};
use crate::support::{CHANNELS, Peer, id_of, members_only_server, members_only_server_with};

/// Whether `who`'s row in the tree hangs under `channel`, before the
/// channel after it, if any.
fn under(app: &Headless, who: &str, channel: &str, next: Option<&str>) -> bool {
    let y = |s: &str| {
        let at = format!("id:tree >> role:button[{s}]");
        let row = app.screen().layout(&at).ok().flatten();
        row.map(|l| l.bounds.origin.y.0)
    };
    let next = next.map_or(Some(f32::MAX), y);
    match (y(who), y(channel), next) {
        (Some(w), Some(c), Some(n)) => c < w && w < n,
        _ => false,
    }
}

/// How far from the middle of `from` the middle of `to` is.
fn between(app: &Headless, from: &str, to: &str) -> nsh_core::geometry::Point<nsh_core::Points> {
    let mid = |s: &str| {
        let b = app.screen().layout(s).unwrap().expect(s).bounds;
        (
            b.origin.x.0 + b.size.width.0 / 2.0,
            b.origin.y.0 + b.size.height.0 / 2.0,
        )
    };
    let ((fx, fy), (tx, ty)) = (mid(from), mid(to));
    point(px(tx - fx), px(ty - fy))
}

const BOB: &str = "id:tree >> role:button[Bob]";

fn channel(name: &str) -> String {
    format!("id:tree >> role:button[{name}]")
}

#[test]
fn an_admin_drags_someone_onto_another_channel() {
    let (addr, key, admin) = members_only_server();
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(admin),
    ));
    until(&mut app, "the admin online", |a| {
        named(a, "林舟（你），管理员").is_some()
    });
    let _bob = Peer::join_with_invite(
        &dirs.path().join("bob"),
        addr,
        key,
        "Bob",
        0,
        false,
        crate::support::drive::copy_invite(&mut app),
    );
    until(&mut app, "Bob in 大厅", |a| {
        under(a, "Bob", "大厅", Some("游戏开黑"))
    });

    // Held over 游戏开黑, the chip shows Bob; Esc cancels and he stays.
    let by = between(&app, BOB, &channel("游戏开黑"));
    app.drag_and_hold(BOB, by, DragOptions::default()).unwrap();
    assert_eq!(app.screen().count("id:drag-chip").unwrap(), 1, "the chip");
    app.press_key("escape").unwrap();
    assert_eq!(app.screen().count("id:drag-chip").unwrap(), 0, "no chip");
    app.drop_held().unwrap();
    assert!(under(&app, "Bob", "大厅", Some("游戏开黑")), "Bob stays");

    // Dropped on 游戏开黑, he moves there.
    let by = between(&app, BOB, &channel("游戏开黑"));
    app.drag(BOB, by, DragOptions::default()).unwrap();
    until(&mut app, "Bob in 游戏开黑", |a| {
        under(a, "Bob", "游戏开黑", Some("自习室"))
    });
    assert_eq!(app.screen().count("id:drag-chip").unwrap(), 0);

    // His card on the stage of 游戏开黑 drags him on to 闲聊.
    app.press(&channel("游戏开黑")).unwrap();
    let card = "id:stage >> role:button[Bob]";
    app.wait_for_within(card, crate::support::drive::WAIT)
        .unwrap();
    let by = between(&app, card, &channel("闲聊"));
    app.drag(card, by, DragOptions::default()).unwrap();
    until(&mut app, "Bob in 闲聊", |a| under(a, "Bob", "闲聊", None));
}

/// The second line of a person who plays is their channel's as the first
/// is: a drop on it lands there.
#[test]
fn a_drop_on_the_game_of_a_person_lands_in_their_channel() {
    let (addr, key, admin, mut invites) = members_only_server_with(1);
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        invites.pop(),
    ));
    let me = "id:tree >> label:林舟（你）";
    app.wait_id(me);
    let bob = dirs.path().join("bob");
    let bob = Peer::join_with_invite(&bob, addr, key, "Bob", 1, false, Some(admin));
    bob.client.act(Action::SetShareGame(true));
    bob.client
        .act(Action::SetPlaying(Game::new(730, "Counter-Strike 2", None)));
    let game = "id:tree >> id:game";
    app.wait_id(game);
    app.settle();
    let by = between(&app, me, game);
    app.drag(me, by, DragOptions::default()).unwrap();
    until(&mut app, "this user in 游戏开黑", |a| {
        under(a, "Bob，管理员", "游戏开黑", Some("自习室"))
            && a.screen().count("id:people >> text:林舟") == Ok(1)
            && a.screen().count("id:people >> text:Bob") == Ok(1)
    });
}

#[test]
fn a_member_drags_only_themselves() {
    let (addr, key, admin, mut invites) = members_only_server_with(1);
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        invites.pop(),
    ));
    let me = "id:tree >> label:林舟（你）";
    app.wait_for_within(me, crate::support::drive::WAIT)
        .unwrap();
    let _bob = Peer::join_with_invite(
        &dirs.path().join("bob"),
        addr,
        key,
        "Bob",
        0,
        false,
        Some(admin),
    );
    until(&mut app, "Bob in 大厅", |a| {
        under(a, "Bob，管理员", "大厅", Some("游戏开黑"))
    });

    // Bob does not move: the drag never starts.
    let bob = "id:tree >> role:button[Bob，管理员]";
    let by = between(&app, bob, &channel("游戏开黑"));
    app.drag_and_hold(bob, by, DragOptions::default()).unwrap();
    assert_eq!(app.screen().count("id:drag-chip").unwrap(), 0, "no chip");
    app.drop_held().unwrap();

    // This user drags themselves onto 自习室: they join it. The server
    // answers in order, so Bob would have moved before.
    let by = between(&app, me, &channel("自习室"));
    app.drag(me, by, DragOptions::default()).unwrap();
    until(&mut app, "this user in 自习室", |a| {
        let y = |s: &str| {
            a.screen()
                .layout(s)
                .ok()
                .flatten()
                .map(|l| l.bounds.origin.y.0)
        };
        y(&channel("自习室"))
            .zip(y(me))
            .zip(y(&channel("闲聊")))
            .is_some_and(|((c, m), n)| c < m && m < n)
    });
    assert!(
        under(&app, "Bob，管理员", "大厅", Some("游戏开黑")),
        "Bob stays"
    );
}

/// Where `selector` is: its top left corner and size.
fn bounds(app: &Headless, selector: &str) -> Option<(f32, f32, f32, f32)> {
    let b = app.screen().layout(selector).ok().flatten()?.bounds;
    Some((b.origin.x.0, b.origin.y.0, b.size.width.0, b.size.height.0))
}

fn mid(app: &Headless, selector: &str) -> (f32, f32) {
    let (x, y, w, h) = bounds(app, selector).expect(selector);
    (x + w / 2.0, y + h / 2.0)
}

fn row(name: &str) -> String {
    format!("id:tree >> role:button[{name}]")
}

/// The channel whose block holds the point at `y`: the last one whose
/// row starts above it.
fn block_at(app: &Headless, y: f32) -> Option<&'static str> {
    CHANNELS
        .into_iter()
        .filter(|c| bounds(app, &channel(c)).is_some_and(|b| b.1 <= y))
        .last()
}

/// The channel whose people `who`'s row hangs among.
fn channel_of(app: &Headless, who: &str) -> Option<&'static str> {
    block_at(app, bounds(app, &row(who))?.1)
}

const ME: &str = "id:tree >> label:林舟（你），管理员";

/// This user joins `name`, and the server answered: it answers in order,
/// so a move sent before has landed.
fn join_and_settle(app: &mut Headless, name: &str) {
    app.press(&channel(name)).unwrap();
    until(app, "this user in the channel", |a| {
        bounds(a, ME).is_some_and(|b| block_at(a, b.1) == Some(name))
    });
}

fn chips(app: &Headless) -> usize {
    app.screen().count("id:drag-chip").unwrap()
}

/// Where members join: the server, a member invite, and a place for
/// their folders.
struct Room {
    addr: SocketAddr,
    key: ServerKey,
    invite: Option<Token>,
    dirs: tempfile::TempDir,
}

/// The admin's app on a server that members join with an invite.
fn admin_app() -> (Driver, Room) {
    let (addr, key, admin) = members_only_server();
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(admin),
    ));
    until(&mut app, "the admin online", |a| {
        named(a, "林舟（你），管理员").is_some()
    });
    let invite = copy_invite(&mut app);
    (
        app,
        Room {
            addr,
            key,
            invite,
            dirs,
        },
    )
}

/// `name` joins channel `at`.
fn member(app: &mut Headless, room: &Room, name: &str, at: u16) -> Peer {
    let dir = room.dirs.path().join(name);
    let invite = room.invite;
    let peer = Peer::join_with_invite(&dir, room.addr, room.key, name, at, false, invite);
    until(app, "the member in their channel", |a| {
        channel_of(a, name) == Some(CHANNELS[usize::from(at)])
    });
    peer
}

/// Someone joins 大厅 while Bob is held over 自习室, which pushes the
/// rows down: the drop lands on what is under the pointer then.
#[test]
fn a_drop_lands_on_the_channel_under_the_pointer_now() {
    let (mut app, room) = admin_app();
    let _bob = member(&mut app, &room, "Bob", 0);
    let to = mid(&app, &channel("自习室"));
    let by = between(&app, BOB, &channel("自习室"));
    app.drag_and_hold(BOB, by, DragOptions::default()).unwrap();
    let _carol = Peer::join_with_invite(
        &room.dirs.path().join("Carol"),
        room.addr,
        room.key,
        "Carol",
        0,
        false,
        room.invite,
    );
    until(&mut app, "the rows pushed down", |a| {
        block_at(a, to.1) == Some("游戏开黑")
    });
    app.drop_held().unwrap();
    until(&mut app, "Bob in 游戏开黑", |a| {
        channel_of(a, "Bob") == Some("游戏开黑")
    });
}

/// The list scrolls under a held drag: the drop lands on what is under
/// the pointer then.
#[test]
fn a_drop_follows_the_list_as_it_scrolls() {
    let (mut app, room) = admin_app();
    let _crowd: Vec<_> = (1..=14)
        .map(|i| member(&mut app, &room, &format!("M{i:02}"), 0))
        .collect();
    let to = mid(&app, &channel("游戏开黑"));
    let by = between(&app, &row("M01"), &channel("游戏开黑"));
    app.drag_and_hold(&row("M01"), by, DragOptions::default())
        .unwrap();
    let one_channel = theme::ROW_CHANNEL + theme::SPACE_HAIRLINE;
    app.wheel("id:tree", point(px(0.0), px(one_channel)))
        .unwrap();
    until(&mut app, "the list scrolled", |a| {
        block_at(a, to.1) == Some("自习室")
    });
    app.drop_held().unwrap();
    until(&mut app, "M01 in 自习室", |a| {
        channel_of(a, "M01") == Some("自习室")
    });
}

/// A channel block counts only where the list shows it: not below the
/// list's end, and not under the server's header once scrolled there.
#[test]
fn nothing_lands_outside_the_visible_list() {
    let (mut app, room) = admin_app();
    let _bob = member(&mut app, &room, "Bob", 1);
    let _crowd: Vec<_> = (1..=16)
        .map(|i| member(&mut app, &room, &format!("M{i:02}"), 0))
        .collect();

    // 闲聊's row lies below the list's end.
    let (_, tree_y, _, tree_h) = bounds(&app, "id:tree").unwrap();
    let hidden = bounds(&app, &channel("闲聊")).unwrap();
    assert!(hidden.1 >= tree_y + tree_h, "闲聊 below the list");
    let by = between(&app, &row("M01"), &channel("闲聊"));
    app.drag_and_hold(&row("M01"), by, DragOptions::default())
        .unwrap();
    app.drop_held().unwrap();

    // 大厅's row scrolled up under the header; its people still reach
    // under it.
    app.wheel("id:tree", point(px(0.0), px(60.0))).unwrap();
    let header = mid(&app, "id:server");
    until(&mut app, "大厅 under the header", |a| {
        bounds(a, &channel("大厅")).is_some_and(|b| b.1 + b.3 <= tree_y && b.1 < header.1)
    });
    let by = between(&app, &row("Bob"), "id:server");
    app.drag_and_hold(&row("Bob"), by, DragOptions::default())
        .unwrap();
    app.drop_held().unwrap();

    join_and_settle(&mut app, "游戏开黑");
    assert_eq!(channel_of(&app, "M01"), Some("大厅"), "M01 stays");
    assert_eq!(channel_of(&app, "Bob"), Some("游戏开黑"), "Bob stays");
}

/// Once the guide is gone the list runs on under the dock: a block
/// counts not where the dock covers it.
#[test]
fn nothing_lands_under_the_dock() {
    let (mut app, room) = admin_app();
    app.press("id:guide-skip").unwrap();
    let _bob = member(&mut app, &room, "Bob", 1);
    // 闲聊's people reach under the dock.
    let _crowd: Vec<_> = (1..=18)
        .map(|i| member(&mut app, &room, &format!("M{i:02}"), 3))
        .collect();
    let (dock_x, dock_y, ..) = bounds(&app, "id:own").unwrap();
    let (_, tree_y, _, tree_h) = bounds(&app, "id:tree").unwrap();
    let (lx, ..) = bounds(&app, &channel("闲聊")).unwrap();
    let (_, last_y, _, last_h) = bounds(&app, &row("M18")).unwrap();
    let at = (lx.max(dock_x) + 40.0, dock_y + 4.0);
    assert!(
        at.1 < last_y + last_h && at.1 < tree_y + tree_h,
        "闲聊's people in the list under the dock"
    );
    let (fx, fy) = mid(&app, BOB);
    let by = point(px(at.0 - fx), px(at.1 - fy));
    app.drag_and_hold(BOB, by, DragOptions::default()).unwrap();
    app.drop_held().unwrap();
    join_and_settle(&mut app, "自习室");
    assert_eq!(channel_of(&app, "Bob"), Some("游戏开黑"), "Bob stays");
}

/// Bob joins another channel himself while he is held: the drag ends at
/// once, chip and all, and the drop moves no one.
#[test]
fn the_drag_ends_when_the_dragged_person_moves() {
    let (mut app, room) = admin_app();
    let bob = member(&mut app, &room, "Bob", 0);
    let by = between(&app, BOB, &channel("游戏开黑"));
    app.drag_and_hold(BOB, by, DragOptions::default()).unwrap();
    assert_eq!(chips(&app), 1, "the chip");
    bob.client.act(Action::Join {
        server: room.key,
        channel: id_of(2),
    });
    until(&mut app, "Bob in 自习室", |a| {
        channel_of(a, "Bob") == Some("自习室")
    });
    until(&mut app, "no chip", |a| chips(a) == 0);
    app.drop_held().unwrap();
    join_and_settle(&mut app, "闲聊");
    assert_eq!(channel_of(&app, "Bob"), Some("自习室"), "Bob stays");
}

/// Bob leaves while he is held: the drag ends at once.
#[test]
fn the_drag_ends_when_the_dragged_person_leaves() {
    let (mut app, room) = admin_app();
    let bob = member(&mut app, &room, "Bob", 0);
    let by = between(&app, BOB, &channel("游戏开黑"));
    app.drag_and_hold(BOB, by, DragOptions::default()).unwrap();
    assert_eq!(chips(&app), 1, "the chip");
    drop(bob);
    until(&mut app, "Bob gone", |a| bounds(a, BOB).is_none());
    until(&mut app, "no chip", |a| chips(a) == 0);
    app.drop_held().unwrap();
    assert_eq!(chips(&app), 0);
}

/// The server goes away while this user holds themselves over a
/// channel: the drag ends at once.
#[test]
fn the_drag_ends_when_the_server_goes_away() {
    let (addr, key, stop) = crate::support::stoppable_server();
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(crate::support::invite(addr)),
    ));
    let me = "id:tree >> label:林舟（你）";
    app.wait_for_within(me, crate::support::drive::WAIT)
        .unwrap();
    let by = between(&app, me, &channel("游戏开黑"));
    app.drag_and_hold(me, by, DragOptions::default()).unwrap();
    assert_eq!(chips(&app), 1, "the chip");
    drop(stop);
    until(&mut app, "no chip", |a| chips(a) == 0);
    app.drop_held().unwrap();
}

/// A drag that started never opens the person's popover on release,
/// also after Esc; a short nudge still does.
#[test]
fn a_drag_is_no_click() {
    let (mut app, room) = admin_app();
    let _bob = member(&mut app, &room, "Bob", 0);
    let popovers = |a: &Headless| a.screen().count("id:volume").unwrap();
    let settle = |a: &mut Driver| a.wait(Duration::from_millis(300)).unwrap();

    // 3 pt: a click.
    app.drag(BOB, point(px(3.0), px(0.0)), DragOptions::default())
        .unwrap();
    settle(&mut app);
    assert_eq!((popovers(&app), chips(&app)), (1, 0), "the popover");
    app.press_key("escape").unwrap();
    until(&mut app, "the popover closed", |a| popovers(a) == 0);

    // 6 pt: a drag, dropped on nothing.
    app.drag(BOB, point(px(6.0), px(0.0)), DragOptions::default())
        .unwrap();
    settle(&mut app);
    assert_eq!(popovers(&app), 0, "no popover after a drag");

    // 6 pt, Esc, then the release.
    app.drag_and_hold(BOB, point(px(6.0), px(0.0)), DragOptions::default())
        .unwrap();
    assert_eq!(chips(&app), 1, "the chip");
    app.press_key("escape").unwrap();
    assert_eq!(chips(&app), 0, "Esc ends the drag");
    app.drop_held().unwrap();
    settle(&mut app);
    assert_eq!(popovers(&app), 0, "no popover after a cancelled drag");
    assert_eq!(channel_of(&app, "Bob"), Some("大厅"));
}

/// A second finger going down ends the drag; no drag starts again until
/// every finger lifted, and the last lift drops nothing.
#[test]
fn a_second_finger_cancels_the_drag() {
    let (mut app, room) = admin_app();
    let _bob = member(&mut app, &room, "Bob", 0);
    let _ann = member(&mut app, &room, "Ann", 1);
    let (bx, by, ..) = bounds(&app, BOB).unwrap();
    let (fx, fy) = mid(&app, BOB);
    let (tx, ty) = mid(&app, &channel("自习室"));
    let (lx, ly) = mid(&app, &channel("闲聊"));
    let at = |x: f32, y: f32| TouchAction::Move {
        position: point(px(x - bx), px(y - by)),
    };
    let rest = || TouchAction::Pause { duration: None };

    // Bob held over 自习室.
    app.touch(&[TouchPointer::new(
        1,
        vec![
            TouchAction::Down {
                target: BOB.into(),
                position: None,
            },
            at(fx, fy + 10.0),
            at(tx, ty),
            rest(),
        ],
    )])
    .unwrap();
    assert_eq!(chips(&app), 1, "the chip");

    // A second finger on Ann ends it; the first moves on, no drag again.
    app.touch(&[
        TouchPointer::new(1, vec![rest(), at(lx, ly), rest()]),
        TouchPointer::new(
            2,
            vec![TouchAction::Down {
                target: row("Ann"),
                position: None,
            }],
        ),
    ])
    .unwrap();
    assert_eq!(chips(&app), 0, "no chip");

    // The first lifts, then the second over 游戏开黑.
    app.touch(&[
        TouchPointer::new(1, vec![TouchAction::Up, rest()]),
        TouchPointer::new(2, vec![rest(), TouchAction::Up]),
    ])
    .unwrap();
    join_and_settle(&mut app, "闲聊");
    assert_eq!(channel_of(&app, "Bob"), Some("大厅"), "Bob stays");
}
