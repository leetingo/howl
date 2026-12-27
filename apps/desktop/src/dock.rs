//! The dock at the window's bottom left, over the rail and the column's
//! foot: one capsule, this user's avatar over its left end, and in it the
//! call or, without one, this user's name, then the bell and the gear. The
//! phone's holds the same, in the same order.
//!
//! 1. One region, one action. No region is over or inside another.
//! 2. What can be pressed says so: a key with its icon, or a region that
//!    lights as a whole. Blank space does nothing.
//! 3. A press shows something. Only the call in view already, the current
//!    item, has nothing more to show, so it does not light.
//! 4. One thing does one action wherever it stands: this user's avatar and
//!    name open the status and the profile, the call goes to the call, the
//!    bell opens the notifications, the gear the settings. The signal here
//!    only shows; 网络 opens from the stage's title.
//! 5. The gear is the one way into settings in general that the window
//!    shows. The system's shortcut, the Mac's app menu and the tray open
//!    them too. Another control may open one page of them.
//! 6. A region is at least 24 points each way.
//! 7. Each is a stop of the keyboard and an element of the screen reader.
//! 8. The signal's color says how the link is, as on every screen.
//! 9. Nothing moves as a call starts or ends: the text's two lines change
//!    where they stand.
//!
//! `howl-checks` refuses a press the keyboard or the screen reader cannot
//! reach, and `tests/ui/dock.rs` measures the regions and presses them.

use howl_ui::core::Member;
use howl_ui::icons;
use howl_ui::live::core;
use howl_ui::motion::{self, Feedback, Presence};
use howl_ui::scene::{self, CallCapsule, CallLine};
use howl_ui::strings;
use howl_ui::theme::{self, colors};
use nsh_core::AccessibilityValue;
use nsh_core::desktop::MenuRole;
use nsh_core::element::desktop as system;
use nsh_core::keymap::When;
use nsh_core::prelude::*;

use crate::inbox;
use crate::look::{self, floating};
use crate::parts::{Face, Typeset, base_ring, fluent, sized_avatar, tip};
use crate::popup::{self, ActionMenu, MenuItem, Popover, Trigger, parted_menu};
use crate::state::{Page, State};

/// Whether the tour's step that points at settings shows: once online,
/// before settings open, with nothing over the window.
pub fn guided(state: State) -> bool {
    state.guide.settings()
        && state.live.phase().connected()
        && !state.settings_open.get()
        && !state.inbox_open.get()
        && state.network_open.get().is_none()
        && state.live.viewed().is_none()
}

pub fn dock(state: State) -> View {
    let at = element_ref();
    let bell = element_ref();
    let bottom = if fluent() {
        theme::DOCK_BOTTOM_FLUENT
    } else {
        theme::DOCK_BOTTOM
    };
    state.mover.part(crate::drag::Part::Cover, at);
    let light = Light::new();
    let calls = computed(move || call_says(state).is_some());
    view()
        .absolute()
        .left(px(theme::CARD_INSET))
        .bottom(px(bottom))
        .w(px(theme::DOCK_WIDTH))
        .h(px(theme::DOCK_BAR))
        .element_ref(&at)
        .test_id("own")
        .child(surface())
        .child(light.view(state, calls))
        .child(me(state, light, calls))
        .child(call(state, light))
        .child(
            keys(state, bell)
                .absolute()
                .right(px(theme::SPACE_4))
                .top(px(0.0))
                .h_full(),
        )
        .child(notes(state, Popover::Inbox, at, bell))
}

/// Where the text's region starts and ends, clear of the avatar's ring and
/// of the bell, and where the text in it starts.
const TEXT_LEFT: f32 = theme::DOCK_AVATAR + theme::DOCK_RING;
const TEXT_RIGHT: f32 = theme::DOCK_WIDTH - theme::SPACE_4 - KEYS;
const TEXT_START: f32 = theme::DOCK_AVATAR + theme::SPACE_6;
const KEYS: f32 = theme::HEADER_KEY + theme::SPACE_1 + theme::HEADER_KEY;

/// The capsule under everything else, whose left end the avatar covers.
/// It takes no press.
fn surface() -> View {
    let shape = view()
        .absolute()
        .left(px(theme::DOCK_BAR_START))
        .right(px(0.0))
        .top(px(0.0))
        .h(px(theme::DOCK_BAR));
    floating(if fluent() {
        shape.rounded(px(theme::RADIUS_FLUENT))
    } else {
        shape.rounded_full()
    })
}

/// The part of the capsule the text stands on.
fn text_part() -> View {
    view()
        .absolute()
        .left(px(TEXT_LEFT))
        .w(px(TEXT_RIGHT - TEXT_LEFT))
        .top(px(0.0))
        .h(px(theme::DOCK_BAR))
        .pl(px(TEXT_START - TEXT_LEFT))
        .pr(px(theme::SPACE_3))
        .justify_center()
        .gap(px(theme::SPACE_HAIRLINE))
}

/// What lights under the text: the capsule's shape a step in, whose left end
/// the avatar covers. It is under both regions the text can be of, so it
/// hears of the pointer from them.
#[derive(Clone, Copy)]
struct Light {
    on_me: Signal<bool>,
    on_call: Signal<bool>,
    call_down: Signal<bool>,
    /// The status menu is open.
    menu: Signal<bool>,
}

impl Light {
    fn new() -> Self {
        Self {
            on_me: signal(false),
            on_call: signal(false),
            call_down: signal(false),
            menu: signal(false),
        }
    }

    fn fill(self, state: State, calls: Memo<bool>) -> Rgba {
        let (hovered, down) = if calls.get() {
            // The current item does not light.
            let away = !state.call_here();
            (away && self.on_call.get(), away && self.call_down.get())
        } else {
            (self.on_me.get(), self.menu.get())
        };
        if down {
            colors().fill_track
        } else if hovered {
            colors().fill_pressed
        } else {
            colors().clear
        }
    }

    fn view(self, state: State, calls: Memo<bool>) -> View {
        // A region that goes under the pointer says no leave.
        effect(move || {
            calls.get();
            self.on_call.set(false);
            self.call_down.set(false);
        });
        view()
            .absolute()
            .left(px(theme::DOCK_BAR_START + theme::SPACE_2))
            .w(px(TEXT_RIGHT - theme::DOCK_BAR_START - theme::SPACE_2))
            .top(px(theme::SPACE_2))
            .h(px(theme::DOCK_BAR - theme::SPACE_4))
            .rounded(px(if fluent() {
                theme::RADIUS_FLUENT_ROW
            } else {
                theme::half(theme::DOCK_BAR) - theme::SPACE_2
            }))
            .pointer_events(PointerEvents::None)
            .test_id("dock-light")
            .bg(move || self.fill(state, calls))
            .transition_colors()
            .duration(|| motion::duration(theme::DURATION_FAST))
            .ease_out()
    }
}

/// The first line, 17 points high as the second is 14, so both keep their
/// places whatever they say.
fn first(content: impl Fn() -> String + 'static) -> Text {
    text(content)
        .font(theme::FONT_BODY_STRONG)
        .text_color(move || colors().text_primary)
        .one_line()
        .accessibility_elements_hidden(true)
}

fn second(content: impl Fn() -> String + 'static) -> Text {
    text(content)
        .font(theme::FONT_META)
        .tabular_nums()
        .one_line()
        .accessibility_elements_hidden(true)
}

/// The dock's keys while there is no server yet, and so no dock.
pub fn welcome_tools(state: State) -> View {
    let at = element_ref();
    let bell = element_ref();
    keys(state, bell)
        .absolute()
        .top(px(theme::SPACE_8))
        .right(px(theme::SPACE_10))
        .test_id("own")
        .element_ref(&at)
        .child(notes(state, Popover::WelcomeInbox, at, bell))
}

/// The bell and the gear, of one size.
fn keys(state: State, trigger: ElementRef) -> View {
    view()
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_1))
        .child(bell(state, trigger))
        .child(gear(state))
}

fn notes(state: State, which: Popover, at: ElementRef, trigger: ElementRef) -> impl IntoElement {
    let visible = Presence::while_open(move || state.inbox_open.get());
    when(
        move || visible.mounted(),
        move || {
            popup::popover(
                which,
                visible,
                Trigger::Within(at, trigger),
                move || state.inbox_open.set(false),
                strings::NOTIFICATIONS,
                inbox::popover(state),
            )
        },
    )
}

/// What the text says of the call, while there is one to go to.
fn call_says(state: State) -> Option<CallCapsule> {
    let error = state.live.voice_status().error;
    CallCapsule::of(&state.live.call()?, error, state.live.now.get())
}

/// This user: the avatar and, without a call, the name and the status by
/// it, one button. It opens the status menu, or 个人资料 where no server
/// knows a status.
fn me(state: State, light: Light, calls: Memo<bool>) -> impl IntoElement {
    let status = move || {
        let me = member(state);
        let word = (state.live.settings).with(|s| scene::status_word(me.as_ref(), s.as_ref()));
        state.live.shows_status().then_some(word)
    };
    // In a call the dock draws no name. Where there is no status, the word
    // says what a press opens.
    let says = move || {
        let word = status().unwrap_or(strings::PROFILE);
        match state.own_name().as_str() {
            "" => word.get().to_owned(),
            name => strings::spoken(&[name, word.get()]),
        }
    };
    let key = move || {
        view()
            .absolute()
            .left(px(0.0))
            .top(px(0.0))
            .w(move || {
                px(if calls.get() {
                    theme::DOCK_AVATAR
                } else {
                    TEXT_RIGHT
                })
            })
            .h(px(theme::DOCK_BAR))
            .group()
            .on_mouse_enter(move |_: &MouseEvent| light.on_me.set(true))
            .on_mouse_leave(move |_: &MouseEvent| light.on_me.set(false))
            // The parts take the pointer, and nothing between them does.
            .pointer_events(PointerEvents::BoxNone)
            .role(AccessibilityRole::Button)
            .label(says)
            .tooltip(tip(says))
            .test_id("me")
            .child(when(
                move || !calls.get(),
                move || {
                    text_part()
                        .cursor_pointer()
                        // A press keeps the focus in the field that has it.
                        .focusable(false)
                        .test_id("me-name")
                        .child(
                            first(move || {
                                let name = state.own_name();
                                if name.is_empty() {
                                    strings::NAME.get().to_owned()
                                } else {
                                    name
                                }
                            })
                            .map(fade),
                        )
                        .child(dynamic(move || {
                            let word = status()?;
                            Some(
                                second(move || word.get().to_owned())
                                    .text_color(move || colors().text_secondary)
                                    .map(fade),
                            )
                        }))
                },
            ))
            .child(face(state))
    };
    when(
        move || state.live.shows_status(),
        move || {
            let key = key().hint(strings::STATUS);
            parted_menu(ActionMenu::Status, light.menu, key, move || {
                status_menu(state)
            })
        },
    )
    .otherwise(move || key().on_press(move || state.open_settings_at(Page::Profile)))
}

fn fade<T: Element>(v: T) -> T {
    motion::enter(v, 0.0, 1.0)
}

/// This user as others see them, in the call or on the server in view.
fn member(state: State) -> Option<Member> {
    let server = state.live.call().or_else(|| state.live.server())?;
    scene::me(server.room.as_ref()?).cloned()
}

/// The avatar, ringed in the base's color so it stands off the capsule,
/// with the status dot others see, and the speaking ring while this
/// user's voice goes out.
fn face(state: State) -> View {
    let face = move || {
        let server = state.live.call().or_else(|| state.live.server());
        Face {
            dot: member(state).as_ref().and_then(scene::status_dot),
            ..state.my_face(server.as_ref(), &state.own_name())
        }
    };
    let speaking = move || state.live.call_phase().connected() && state.live.sending();
    view()
        .absolute()
        .left(px(-theme::DOCK_RING))
        .top(px(-theme::DOCK_RING))
        .p(px(theme::DOCK_RING))
        .rounded_full()
        .bg(base_ring)
        .key_feedback()
        .group_focus_ring()
        .focusable(false)
        .test_id("dock-avatar")
        .child(sized_avatar(
            face,
            || theme::DOCK_AVATAR,
            speaking,
            base_ring,
        ))
}

/// 在线, 暂离 and 请勿打扰, the user's choice checked, then the status
/// text's field and 个人资料.
fn status_menu(state: State) -> Vec<MenuItem> {
    let chosen = state
        .live
        .settings
        .with(|s| scene::status_choices(s.as_ref()));
    let mut items: Vec<_> = (chosen.into_iter())
        .map(|choice| {
            let item = MenuItem::new(choice.label.get()).checked(choice.chosen);
            let item = match choice.detail {
                Some(detail) => item.subtitle(detail.get()),
                None => item,
            };
            item.on_select(move || {
                core(|c| c.set_availability(choice.availability));
            })
        })
        .collect();
    items.push(MenuItem::separator());
    items.push(
        MenuItem::new(strings::SET_STATUS_TEXT.get()).on_select(move || {
            state.note_asked.set(true);
            state.open_settings_at(Page::Profile);
        }),
    );
    items.push(
        MenuItem::new(strings::PROFILE_MENU.get())
            .on_select(move || state.open_settings_at(Page::Profile)),
    );
    items
}

/// The call, which a press shows: the channel, and under it the signal with
/// the server, the link's state or why this user cannot talk. With the call
/// in view it is the current item.
fn call(state: State, light: Light) -> impl IntoElement {
    let says = computed(move || call_says(state));
    let title = move || says.with(|c| c.as_ref().map(|c| c.title.clone()).unwrap_or_default());
    let line = move || {
        let text = |c: &CallCapsule| c.line.text().to_owned();
        says.with(|c| c.as_ref().map(text).unwrap_or_default())
    };
    let ink = move || {
        says.with(|c| match c.as_ref().map(|c| &c.line) {
            Some(CallLine::Place(_)) => colors().accent_text,
            Some(CallLine::Problem(_)) => colors().danger,
            _ => colors().text_secondary,
        })
    };
    let signal = move || {
        let call = state.live.call();
        call.map_or(scene::Signal::Off, |s| scene::Signal::of(&s))
    };
    let spoken = move || strings::spoken(&[&title(), &line()]);
    let here = computed(move || state.call_here());
    let cursor = move || {
        if here.get() {
            Cursor::Default
        } else {
            Cursor::Pointer
        }
    };
    when(
        move || says.with(Option::is_some),
        move || {
            text_part()
                .on_mouse_enter(move |_: &MouseEvent| light.on_call.set(true))
                .on_mouse_leave(move |_: &MouseEvent| {
                    light.on_call.set(false);
                    light.call_down.set(false);
                })
                .on_press_down(move |_: &PressEvent| light.call_down.set(true))
                .on_press_up(move |_: &PressEvent| light.call_down.set(false))
                .focus_ring()
                .rounded(px(look::radius_row()))
                .role(AccessibilityRole::Button)
                .label(spoken)
                .accessibility_value(move || {
                    Some(AccessibilityValue {
                        text: Some(signal().spoken().into()),
                        ..AccessibilityValue::default()
                    })
                })
                .hint(move || {
                    if here.get() {
                        ""
                    } else {
                        strings::BACK_TO_CALL.get()
                    }
                })
                .accessibility_state(move || AccessibilityState {
                    selected: here.get(),
                    ..AccessibilityState::default()
                })
                // Here it says what the names' cut hides; away, what a press
                // does.
                .tooltip(tip(move || {
                    if here.get() {
                        spoken()
                    } else {
                        strings::BACK_TO_CALL.get().to_owned()
                    }
                }))
                .test_id("dock-call")
                .on_press(move || state.back_to_call())
                .child(first(title).map(fade))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(theme::SPACE_2))
                        .h(px(theme::FONT_META.line))
                        .map(fade)
                        .child(icons::signal_glyph(signal, theme::DOCK_SIGNAL))
                        .child(second(line).text_color(ink).flex_shrink(1.0).min_w(px(0.0))),
                )
                // Over the text, so a press keeps the focus in the field that
                // has it.
                .child(view().absolute().inset_0().cursor(cursor).focusable(false))
        },
    )
}

/// The bell, with the count of notes not read on the badge.
fn bell(state: State, trigger: ElementRef) -> impl IntoElement {
    let unread = move || {
        state
            .live
            .inbox
            .with(|i| i.entries().iter().filter(|e| !e.read).count())
    };
    let label = move || {
        let n = unread();
        if n == 0 {
            strings::NOTIFICATIONS.get().to_owned()
        } else {
            strings::spoken(&[
                strings::NOTIFICATIONS.get(),
                &strings::unread_n(&strings::count(n)),
            ])
        }
    };
    let open = move || state.inbox_open.get();
    look::dock_key(|| "bell", || strings::NOTIFICATIONS, open)
        .label(label)
        .accessibility_state(move || AccessibilityState {
            expanded: Some(open()),
            ..AccessibilityState::default()
        })
        .element_ref(&trigger)
        .test_id("bell")
        .on_press(move || {
            // A key press closes no other panel, as a click outside it does.
            state.network_open.set(None);
            state.inbox_open.update(|open| *open = !*open);
        })
        .child(when(
            move || unread() > 0,
            move || {
                view()
                    .absolute()
                    .top(px(-theme::SPACE_1))
                    .right(px(-theme::SPACE_1))
                    .min_w(px(theme::BADGE))
                    .h(px(theme::BADGE))
                    .px(px(theme::SPACE_2))
                    .rounded_full()
                    .items_center()
                    .justify_center()
                    .bg(move || colors().badge_bg)
                    .test_id("bell-count")
                    .map(|v| motion::enter(v, theme::SPACE_2, 0.65))
                    .accessibility_elements_hidden(true)
                    .child(
                        text(move || strings::count(unread()))
                            .font(theme::FONT_BADGE)
                            .tabular_nums()
                            .text_color(move || colors().badge_text),
                    )
            },
        ))
}

/// The one way into settings in general that the window shows.
fn gear(state: State) -> View {
    look::dock_key(|| "settings", || strings::SETTINGS, || false)
        .test_id("settings")
        .map(state.guide.anchor(howl_ui::onboarding::Target::Dock))
        .on_press(move || state.open_settings())
}

/// ⌘, on the Mac and Ctrl+, on Windows.
pub const SETTINGS_KEY: &str = "mod+,";

/// The settings' shortcut in the main window, also while a field has the
/// focus.
pub fn settings_key(state: State) {
    let keys = KeyOptions {
        when: When::Always,
        ..KeyOptions::default()
    };
    on_key_with(SETTINGS_KEY, keys, move |_| state.open_settings());
}

/// The Mac's app menu with 设置… in it, where every Mac app has it; NSH
/// adds the menus it leaves out, 编辑 and 窗口, as in its own menu bar. It
/// works from every window, and opens the main one if that is closed.
pub fn app_menu(state: State) {
    effect(move || {
        let settings = system::MenuItem::new(strings::SETTINGS_MENU.get())
            .shortcut(SETTINGS_KEY)
            .disabled(state.live.died.get())
            .on_select(move || {
                state.show_window();
                state.open_settings();
            });
        let items = [
            system::MenuItem::role(MenuRole::About),
            system::MenuItem::separator(),
            settings,
            system::MenuItem::separator(),
            system::MenuItem::role(MenuRole::Hide),
            system::MenuItem::role(MenuRole::HideOthers),
            system::MenuItem::role(MenuRole::ShowAll),
            system::MenuItem::separator(),
            system::MenuItem::role(MenuRole::Quit),
        ];
        let app = system::MenuItem::submenu(strings::APP_NAME, items);
        system::set_application_menu(vec![app]);
    });
}
