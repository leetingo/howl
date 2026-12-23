//! A menu by mouse and keys, and at each edge of its window.

use nsh_core::element::Root;
use nsh_core::platform::{Languages, Locale, Os};
use nsh_engine::{Clock, EngineConfig};
use nsh_testing::{DragOptions, Headless};

use howl_ui::core::VoiceQuality;
use howl_ui::{scene, strings};

use super::*;

const NAMES: [&str; 6] = ["Alpha", "Bravo", "Beta", "Delta", "Echo", "Foxtrot"];
/// Wider than the widest menu.
const LONG: &str = "A name that no menu has room for, whichever way its words are put";

fn board(left: f32, top: f32, key: View) -> View {
    view().absolute().left(px(left)).top(px(top)).child(key)
}

fn open_window(root: Root, viewport: Size<Points>) -> Headless {
    open_window_on(Os::MacOs, root, viewport)
}

fn open_window_on(os: Os, root: Root, viewport: Size<Points>) -> Headless {
    let mut config = EngineConfig {
        viewport,
        ..EngineConfig::new(root)
    };
    config.environment.os = os;
    config.clock = Clock::manual(std::time::SystemTime::UNIX_EPOCH);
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

/// A field, a menu and a card in a page that scrolls. F5 takes `Echo` away
/// and sets `Alpha`, F6 takes away both keys, F7 opens the card.
#[component]
fn Scrolled() -> impl IntoElement {
    desktop::window().id("main").content(|| {
        let names = signal(NAMES.to_vec());
        let set = signal("Delta");
        let (there, card) = (signal(true), signal(false));
        let said = signal(String::new());
        on_key("m", move |_| said.update(|s| s.push('m')));
        on_key("escape", move |_| said.update(|s| s.push('e')));
        on_key("mod+shift+m", move |_| said.update(|s| s.push('!')));
        on_key("f5", move |_| {
            names.update(|names| names.retain(|n| *n != "Echo"));
            set.set("Alpha");
        });
        on_key("f6", move |_| there.set(false));
        on_key("f7", move |_| card.set(true));
        let items = move || {
            let row = |name: &'static str| {
                let item = MenuItem::new(name).checked(set.get() == name);
                item.on_select(move || set.set(name))
            };
            names.get().into_iter().map(row).collect()
        };
        let at = element_ref();
        let keys = move || {
            let button = value_menu(
                ValueMenu::InputDevice,
                || "Letter".into(),
                move || set.get().to_owned(),
                items,
            );
            view()
                .child(button)
                .child(view().size(px(28.0)).test_id("card-key").element_ref(&at))
        };
        let opened = Presence::while_open(move || card.get());
        let press = move || said.update(|s| s.push('c'));
        let content = move || view().size(px(80.0)).test_id("in-card").on_press(press);
        // Not a part of what it hangs on, as the stage's.
        let popup = when(
            move || opened.mounted(),
            move || {
                let close = move || card.set(false);
                popover(
                    Popover::Person,
                    opened,
                    Trigger::Key(at),
                    close,
                    None,
                    content(),
                )
            },
        );
        let (draft, editing) = (signal(String::new()), signal(false));
        let field = theme::field()
            .w(px(200.0))
            .h(px(28.0))
            .test_id("draft")
            .value(move || draft.get())
            .on_change(move |text: &str| draft.set(text.to_owned()))
            .on_focus(move || editing.set(true))
            .on_blur(move || editing.set(false));
        let page = view()
            .h(px(900.0))
            .pt(px(60.0))
            .child(when(move || there.get(), keys));
        view()
            .size_full()
            .child(field)
            .child(text(move || format!("said {}", said.get())))
            .child(when(move || editing.get(), || text("editing")))
            .child(scroll().h(px(200.0)).test_id("page").child(page))
            .child(popup)
    })
}

fn page() -> Headless {
    open_window(Root::of::<Scrolled>(), size(px(600.0), px(500.0)))
}

#[test]
fn a_menu_closes_as_its_key_moves_and_a_card_follows() {
    let mut app = page();
    app.press("id:input-device").unwrap();
    app.settle();
    assert!(is_open(&app));
    app.scroll("id:page", px(20.0)).unwrap();
    close_and_wait(&mut app);

    app.press_key("f7").unwrap();
    app.settle();
    let gap =
        |app: &Headless| sides(app, "id:popover").origin.y.0 - sides(app, "id:card-key").bottom().0;
    let (at, before) = (sides(&app, "id:popover").origin.y.0, gap(&app));
    app.scroll("id:page", px(20.0)).unwrap();
    app.settle();
    assert_eq!(sides(&app, "id:popover").origin.y.0, at - 20.0);
    assert_eq!(gap(&app), before, "with its key");
}

#[test]
fn a_popup_goes_with_its_key() {
    let mut app = page();
    app.press("id:input-device").unwrap();
    app.press_key("f6").unwrap();
    close_and_wait(&mut app);

    let mut app = page();
    app.press_key("f7").unwrap();
    app.wait_for("id:popover").unwrap();
    app.press_key("f6").unwrap();
    app.wait_for_gone("id:popover", Duration::from_secs(5))
        .unwrap();
}

#[test]
fn an_open_menu_lists_what_is_true_now() {
    let mut app = page();
    app.press("id:input-device").unwrap();
    app.press_key("end").unwrap();
    app.press_key("up").unwrap();
    assert_eq!(lit(&app).as_deref(), Some("Echo"));
    let checked = |app: &Headless, name| {
        let state = app.screen().accessibility_state(&item(name)).unwrap();
        state.checked == Some(Checked::True)
    };
    assert!(checked(&app, "Delta"));
    app.press_key("f5").unwrap();
    app.settle();
    assert!(is_open(&app));
    assert_eq!(app.screen().count(&item("Echo")).unwrap(), 0, "it is gone");
    assert!(checked(&app, "Alpha") && !checked(&app, "Delta"));
    app.press_key("return").unwrap();
    app.settle();
    assert!(!shows(&app, "Echo"), "what is gone cannot be chosen");
}

#[test]
fn a_menu_takes_the_letters_and_leaves_the_field_as_it_was() {
    for os in [Os::MacOs, Os::Windows] {
        let window = size(px(600.0), px(500.0));
        letters_leave_the_field(open_window_on(os, Root::of::<Scrolled>(), window));
    }
}

fn letters_leave_the_field(mut app: Headless) {
    app.type_text("id:draft", "dear ").unwrap();
    app.press("id:input-device").unwrap();
    app.press_key("b").unwrap();
    assert_eq!(lit(&app).as_deref(), Some("Bravo"), "found by its letter");
    app.press_key("m").unwrap();
    app.press_key("mod+shift+m").unwrap();
    assert!(shows(&app, "said !"), "only the shortcut goes on");
    app.press_key("escape").unwrap();
    close_and_wait(&mut app);
    let draft = app.screen().input_text("id:draft").unwrap();
    assert_eq!(draft, Some("dear "));
    assert!(shows(&app, "editing"), "its focus is where it was");
}

#[test]
fn a_press_let_go_off_the_menu_closes_it() {
    let mut app = page();
    let away = point(px(400.0), px(150.0));
    app.drag("id:input-device", away, DragOptions::default())
        .unwrap();
    close_and_wait(&mut app);
    assert!(shows(&app, "Delta"), "chosen nothing");
}

#[test]
fn a_popup_that_fades_out_takes_no_key_and_no_press() {
    let mut app = page();
    app.press("id:input-device").unwrap();
    app.settle();
    let row = sides(&app, &item("Bravo")).center();
    app.pause_clock().unwrap();
    app.press_key("escape").unwrap();
    assert!(is_open(&app), "it fades");
    app.press_key("m").unwrap();
    app.press_key("escape").unwrap();
    assert!(shows(&app, "said me"));
    app.press_key("return").unwrap();
    let _ = app.press_at("id:page", row - sides(&app, "id:page").origin);
    app.resume_clock().unwrap();
    close_and_wait(&mut app);
    assert!(shows(&app, "Delta"));

    app.press_key("f7").unwrap();
    app.wait_for("id:in-card").unwrap();
    app.settle();
    app.pause_clock().unwrap();
    app.press_key("escape").unwrap();
    app.press_key("escape").unwrap();
    assert!(shows(&app, "said mee"));
    let button = sides(&app, "id:in-card").center();
    let _ = app.press_at("id:page", button - sides(&app, "id:page").origin);
    app.resume_clock().unwrap();
    app.wait_for_gone("id:popover", Duration::from_secs(5))
        .unwrap();
    assert!(shows(&app, "said mee"));
}

/// The labels of a menu, one of them wider than the least width and
/// narrower than the most.
const MIDDLING: &str = "A name of a middling length";

/// Whether each voice quality shows whole in its button, and a menu as wide
/// as its longest item.
#[component]
fn Widths() -> impl IntoElement {
    desktop::window().id("main").content(|| {
        let room = Column::Channels.width() - BESIDE_VALUE;
        let whole = VoiceQuality::ALL.into_iter().all(|quality| {
            let word = scene::voice_quality_label(quality).get();
            width_of(theme::FONT_BODY, &strings::voice_quality_is(word)) <= room
        });
        let key = view().size(px(28.0)).test_id("key");
        let items = || vec![MenuItem::new("One"), MenuItem::new(MIDDLING)];
        let needs = width_of(theme::FONT_BODY, MIDDLING) + around(false);
        view()
            .child(text(if whole { "whole" } else { "cut" }))
            .child(text(format!("needs {needs}")))
            .child(action_menu(ActionMenu::Server, signal(false), key, items))
    })
}

#[test]
fn a_width_shows_what_it_is_for_whole() {
    for language in ["zh-Hans-CN", "en-US"] {
        let mut config = EngineConfig::new(Root::of::<Widths>());
        config.environment.locale = Locale::parse(language).unwrap();
        config.environment.locale_settings.languages = Languages::one(config.environment.locale);
        let mut app = Headless::start(config).unwrap();
        app.first_render().unwrap();
        assert!(shows(&app, "whole"), "a voice quality in {language}");
        app.press("id:key").unwrap();
        app.settle();
        let texts = app.screen().texts();
        let needs = texts.iter().find_map(|t| t.strip_prefix("needs "));
        let needs: f32 = needs.unwrap().parse().unwrap();
        let wide = sides(&app, "id:menu").size.width.0;
        assert!(needs > theme::MENU_MIN_WIDTH && (needs..=needs + 2.0).contains(&wide));
    }
}
