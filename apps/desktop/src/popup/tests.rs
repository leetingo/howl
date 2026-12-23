//! A menu by mouse and keys, and at each edge of its window.

use nsh_core::element::Root;
use nsh_core::platform::Os;
use nsh_engine::EngineConfig;
use nsh_testing::{DragOptions, Headless};

use super::*;

const NAMES: [&str; 6] = ["Alpha", "Bravo", "Beta", "Delta", "Echo", "Foxtrot"];
/// Wider than the widest menu.
const LONG: &str = "A name that no menu has room for, whichever way its words are put";

fn board(left: f32, top: f32, key: View) -> View {
    view().absolute().left(px(left)).top(px(top)).child(key)
}

fn open_window(root: Root, viewport: Size<Points>) -> Headless {
    let mut config = EngineConfig {
        viewport,
        ..EngineConfig::new(root)
    };
    config.environment.os = Os::MacOs;
    let mut app = Headless::start(config).unwrap();
    app.first_render().unwrap();
    app
}

/// A value button that opens on `Delta`, `Beta` disabled.
#[component]
fn Values() -> impl IntoElement {
    desktop::window().id("main").content(|| {
        let set = signal(3_usize);
        let items = move || {
            (NAMES.iter().enumerate())
                .map(|(at, name)| {
                    MenuItem::new(*name)
                        .checked(untracked(|| set.get()) == at)
                        .disabled(*name == "Beta")
                        .on_select(move || set.set(at))
                })
                .collect()
        };
        let button = value_menu(
            ValueMenu::InputDevice,
            || "Letter".into(),
            move || NAMES[set.get()].to_owned(),
            items,
        );
        let elsewhere = view().size(px(20.0)).test_id("elsewhere").on_press(|| {});
        view()
            .size_full()
            .child(board(40.0, 40.0, button))
            .child(board(400.0, 400.0, elsewhere))
    })
}

fn start() -> Headless {
    open_window(Root::of::<Values>(), size(px(600.0), px(500.0)))
}

fn is_open(app: &Headless) -> bool {
    app.screen().count("id:menu").unwrap() == 1
}

fn close_and_wait(app: &mut Headless) {
    app.wait_for_gone("id:menu", Duration::from_secs(5))
        .unwrap();
}

/// The item the screen reader is on.
fn lit(app: &Headless) -> Option<String> {
    let at = app.screen().active_descendant("id:input-device").unwrap()?;
    NAMES
        .iter()
        .find(|name| app.screen().id(&item(name)) == Ok(at))
        .map(|name| (*name).to_owned())
}

fn item(name: &str) -> String {
    format!("role:menuitemradio[{name}]")
}

/// What the button shows; its menu is closed.
fn shows(app: &Headless, name: &str) -> bool {
    app.screen().texts().contains(&name)
}

#[test]
fn a_menu_opens_on_its_value_and_answers_the_keys() {
    let mut app = start();
    app.press_key("tab").unwrap();
    app.press_key("return").unwrap();
    assert!(is_open(&app));
    assert_eq!(lit(&app).as_deref(), Some("Delta"), "the one set");
    app.press_key("up").unwrap();
    assert_eq!(lit(&app).as_deref(), Some("Bravo"), "past a disabled one");
    app.press_key("end").unwrap();
    assert_eq!(lit(&app).as_deref(), Some("Foxtrot"));
    app.press_key("down").unwrap();
    assert_eq!(lit(&app).as_deref(), Some("Foxtrot"), "it ends there");
    app.press_key("home").unwrap();
    assert_eq!(lit(&app).as_deref(), Some("Alpha"));
    app.press_char("e").unwrap();
    assert_eq!(lit(&app).as_deref(), Some("Echo"), "typed");
    app.press_key("escape").unwrap();
    close_and_wait(&mut app);
    assert!(shows(&app, "Delta"), "Escape chooses nothing");

    // The focus never left the button.
    app.press_key("down").unwrap();
    assert!(is_open(&app));
    app.press_char("b").unwrap();
    app.press_key("return").unwrap();
    close_and_wait(&mut app);
    assert!(shows(&app, "Bravo"), "chosen");
}

#[test]
fn a_menu_takes_two_clicks_or_one_drag() {
    let mut app = start();
    app.press("id:input-device").unwrap();
    assert!(is_open(&app), "a click leaves it open");
    app.press(&item("Bravo")).unwrap();
    close_and_wait(&mut app);
    assert!(shows(&app, "Bravo"));

    app.press("id:input-device").unwrap();
    app.press("id:input-device").unwrap();
    close_and_wait(&mut app);
    app.press("id:input-device").unwrap();
    app.press("id:elsewhere").unwrap();
    close_and_wait(&mut app);

    // From the button to a row in one press.
    let button = sides(&app, "id:input-device");
    let rows = theme::ROW_MENU * 4.5 + theme::SPACE_2 + theme::SPACE_3;
    let by = point(px(0.0), px(button.size.height.0 / 2.0 + rows));
    app.drag("id:input-device", by, DragOptions::default())
        .unwrap();
    close_and_wait(&mut app);
    assert!(shows(&app, "Echo"), "chosen by the drag");
}

fn sides(app: &Headless, selector: &str) -> Bounds<Points> {
    app.screen()
        .layout(selector)
        .unwrap()
        .expect(selector)
        .bounds
}

/// Two keys with menus of more and longer items than the window has room
/// for, one at its end edge, near its foot.
#[component]
fn Edges() -> impl IntoElement {
    desktop::window().id("main").content(|| {
        let items = || {
            let more = (0..30).map(|n| MenuItem::new(format!("{n}")));
            std::iter::once(MenuItem::new(LONG)).chain(more).collect()
        };
        let key = |id: &str| view().size(px(28.0)).test_id(id);
        let menu = |which, id| action_menu(which, signal(false), key(id), items);
        view()
            .size_full()
            .child(board(4.0, 100.0, menu(ActionMenu::Server, "start")))
            .child(board(568.0, 300.0, menu(ActionMenu::Channel, "end")))
    })
}

#[test]
fn a_menu_with_too_much_in_it_scrolls_in_the_room_there_is() {
    let window = size(px(600.0), px(400.0));
    let mut app = open_window(Root::of::<Edges>(), window);
    for id in ["id:start", "id:end"] {
        app.press(id).unwrap();
        app.settle();
        let (menu, key) = (sides(&app, "id:menu"), sides(&app, id));
        assert_eq!(menu.size.width.0, theme::MENU_MAX_WIDTH, "{id}");
        let (left, right) = (menu.origin.x.0, menu.right().0);
        let edge = theme::POPUP_MARGIN;
        if id == "id:start" {
            assert_eq!(left, edge, "off the edge its key is nearer to");
            assert_eq!(menu.origin.y.0, key.bottom().0 + theme::SPACE_2);
            assert_eq!(menu.bottom().0, window.height.0 - edge);
        } else {
            assert_eq!(right, window.width.0 - edge);
            assert_eq!(menu.bottom().0, key.origin.y.0 - theme::SPACE_2, "over it");
            assert_eq!(menu.origin.y.0, edge);
        }
        // Cut to its row, whole for the screen reader.
        let text = sides(&app, &format!("id:menu >> text:{LONG}"));
        assert!(text.right().0 < right, "{text:?} in {menu:?}");
        app.press_key("end").unwrap();
        app.settle();
        let last = sides(&app, "role:menuitem[29]");
        assert!(last.bottom().0 <= menu.bottom().0, "scrolled to {last:?}");
        app.press_key("escape").unwrap();
        close_and_wait(&mut app);
    }
}
