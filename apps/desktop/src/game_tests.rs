//! The pictures of the game a friend plays, as each of them comes, fails or
//! is not there at all, in the tree, on the stage and in the person's card.

use howl_ui::core::{Hash, Img, ImgState, Member, Playing, ServerKey, Status, Update};
use howl_ui::fixture::{member, room, server};
use howl_ui::theme;
use nsh_core::element::{Root, desktop};
use nsh_core::prelude::*;
use nsh_engine::EngineConfig;
use nsh_testing::Headless;

use crate::popup::At;
use crate::state::State;
use crate::{column, stage, volume};

const NAME: &str = "Hades";

/// What the core says of both pictures, in the order the key goes through.
fn steps() -> [Option<ImgState>; 5] {
    [
        None,
        Some(ImgState::Loading),
        Some(ImgState::Ready("/i/art.jpg".into())),
        Some(ImgState::Gone),
        None,
    ]
}

fn friend(state: Option<ImgState>) -> Member {
    let img = state.map(|state| Img {
        hash: Hash([7; 32]),
        state,
    });
    Member {
        playing: Some(Playing {
            name: NAME.into(),
            name_zh: None,
            icon: img.clone(),
            wide: img,
        }),
        ..member(2, 1)
    }
}

/// The three views with the friend's card open, and a key that takes the
/// next of `steps`.
#[component]
fn Views() -> impl IntoElement {
    desktop::window().id("main").content(|| {
        let state = State::new(signal(false), signal(false), "/nowhere".into());
        let show = move |step: usize| {
            let room = room(vec![member(1, 1), friend(steps()[step].clone())]);
            let server = server(ServerKey([1; 32]), Status::Online, Some(room));
            state.live.apply(state, Update::Servers(vec![server]));
            // A press on the key closed the card, as one outside it does.
            state.open_volume(&friend(None), At::Pointer(point(px(300.0), px(40.0))));
        };
        show(0);
        let step = stored(0);
        view()
            .flex_1()
            .flex_row()
            .child(
                view()
                    .w(px(theme::COLUMN_WIDTH))
                    .test_id("tree")
                    .child(column::column(state)),
            )
            .child(stage::stage(state))
            .child(volume::popover(state))
            .child(
                view()
                    .absolute()
                    .right(px(0.0))
                    .bottom(px(0.0))
                    .size(px(1.0))
                    .test_id("next")
                    .on_press(move || {
                        step.replace(step.get() + 1);
                        show(step.get());
                    }),
            )
    })
}

fn place(app: &Headless, selector: &str) -> Option<Bounds<Points>> {
    let layout = app.screen().layout(selector).unwrap();
    layout.map(|l| l.bounds)
}

/// A picture on its way has its place, so the name beside it moves once at
/// most; one that failed or was never there leaves the name alone.
#[test]
fn the_name_makes_room_for_a_picture_once() {
    let mut app = Headless::start(EngineConfig {
        viewport: size(px(1280.0), px(800.0)),
        ..EngineConfig::new(Root::of::<Views>())
    })
    .unwrap();
    app.first_render().unwrap();
    app.settle();
    let card = (
        theme::game_width(theme::GAME_WIDE_POPOVER),
        theme::GAME_WIDE_POPOVER,
        theme::SPACE_6,
    );
    let wide = (
        theme::game_width(theme::GAME_WIDE),
        theme::GAME_WIDE,
        theme::SPACE_4,
    );
    assert_eq!((card.0, wide.0), (103.0, 60.0));
    let views = [
        (
            "id:tree >> id:game",
            (theme::GAME_ICON, theme::GAME_ICON, theme::SPACE_3),
        ),
        ("id:card-game", wide),
        ("id:popover >> id:now-playing", card),
    ];
    let names = views.map(|(at, _)| format!("{at} >> text:{NAME}"));
    let alone = names
        .clone()
        .map(|name| place(&app, &name).expect("the name").origin.x.0);
    for (n, step) in steps().into_iter().enumerate() {
        if n > 0 {
            app.press("id:next").unwrap();
            app.settle();
        }
        let kept = matches!(step, Some(ImgState::Loading | ImgState::Ready(_)));
        let here = matches!(step, Some(ImgState::Ready(_)));
        for (((at, (wide, high, gap)), name), alone) in views.iter().zip(&names).zip(alone) {
            let what = format!("{at} at {step:?}");
            let picture = place(&app, &format!("{at} >> id:game-picture"));
            assert_eq!(picture.is_some(), kept, "{what}");
            let art = app.screen().count(&format!("{at} >> id:game-art"));
            assert_eq!(art, Ok(usize::from(here)), "{what}");
            let name = place(&app, name).expect("the name");
            let by = if kept { wide + gap } else { 0.0 };
            assert_eq!(name.origin.x.0, alone + by, "{what}");
            if let Some(b) = picture {
                assert_eq!((b.size.width.0, b.size.height.0), (*wide, *high), "{what}");
                assert_eq!(b.origin.x.0, alone, "{what}");
            }
        }
    }
}
