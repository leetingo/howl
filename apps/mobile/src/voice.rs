//! The audio panel under the call bar's keys: noise suppression, echo
//! cancellation, and the devices: input and output, or the one audio
//! device that carries both.

use howl_ui::core::Core;
use howl_ui::language::Word;
use howl_ui::live::core;
use howl_ui::scene::{DeviceControl, DeviceOption, VoiceSettings};
use howl_ui::strings;
use howl_ui::theme::{PHONE, SPACE_3, colors};
use nsh_base::MenuButtonItem;
use nsh_core::prelude::*;

use crate::look::{icon, ios, label, styled};
use crate::parts::{menu_key, toggle};
use crate::state::State;

/// A switch above the device rows: its name, its value, and how the user
/// sets it.
struct Switch {
    name: Word,
    on: fn(&VoiceSettings) -> bool,
    set: fn(&Core, bool),
}

/// `page` builds a row for each switch and `height` counts them, so the
/// panel's travel fits every row.
const SWITCHES: [Switch; 2] = [
    Switch {
        name: strings::NOISE_SUPPRESSION,
        on: |v| v.denoise,
        set: Core::set_denoise,
    },
    Switch {
        name: strings::ECHO_CANCELLATION,
        on: |v| v.echo_cancel,
        set: Core::set_echo_cancel,
    },
];

/// The panel: the switches, then each side's device, whose row opens the
/// system's menu of 跟随系统 and the devices.
pub fn page(state: State) -> impl IntoElement {
    let l = &PHONE;
    let switches = SWITCHES.map(|Switch { name, on, set }| {
        row().child(label(name, l.row_title).flex_1()).child(toggle(
            name,
            move || on(&state.live.voice_settings()),
            move |turn| {
                core(|c| set(c, turn));
            },
        ))
    });
    view()
        .test_id("panel")
        .children(switches)
        .child(device_row(state, true))
        .child(device_row(state, false))
}

fn row_height() -> f32 {
    styled(PHONE.item, PHONE.material_item)
}

pub fn height(state: State) -> f32 {
    let settings = state.live.voice_settings();
    let devices = [settings.input, settings.output]
        .into_iter()
        .filter(|d| !matches!(d, DeviceControl::Hidden))
        .count();
    (SWITCHES.len() + devices) as f32 * row_height()
}

fn row() -> View {
    view()
        .h(px(row_height()))
        .px(px(PHONE.page))
        .flex_row()
        .items_center()
        .gap(px(SPACE_3))
        .when(ios(), |v| {
            v.border_t(px(PHONE.hairline))
                .border_color(|| colors().line)
        })
}

/// One side's device (input when `input`): its name and the device in
/// use; its menu offers 跟随系统, with the device the system picks while
/// the user follows it, then each device, the chosen one checked.
fn device_row(state: State, input: bool) -> impl IntoElement {
    let l = &PHONE;
    let control = move || {
        let v = state.live.voice_settings();
        if input { v.input } else { v.output }
    };
    let options = move || match control() {
        DeviceControl::Picker { options, .. } => options,
        DeviceControl::Hidden => Vec::new(),
    };
    let name = move || picker_name(control());
    let current = move || match control() {
        DeviceControl::Picker { current, .. } => current,
        DeviceControl::Hidden => String::new(),
    };
    let spoken = move || strings::spoken(&[name(), &current()]);
    when(
        move || control() != DeviceControl::Hidden,
        move || {
            menu_key()
                .items(move || {
                    let each = options().iter().map(device_item).collect::<Vec<_>>();
                    vec![MenuButtonItem::section("", each).single_selection(true)]
                })
                .title(move || Some(SharedString::from(name())))
                .accessibility_label(move || Some(SharedString::from(spoken())))
                .test_id(if input {
                    "input-device"
                } else {
                    "output-device"
                })
                .on_select(move |id: &SharedString| {
                    let chosen = untracked(options)
                        .into_iter()
                        .find(|o| device_id(o) == id.as_ref());
                    if let Some(o) = chosen {
                        core(|c| {
                            if input {
                                c.set_input_device(o.uid);
                            } else {
                                c.set_output_device(o.uid);
                            }
                        });
                    }
                })
                // The row keeps the button's words for finding it.
                .child(
                    row()
                        .label(spoken)
                        .accessibility_elements_hidden(true)
                        .child(label(name, l.row_title).flex_1())
                        .child(
                            label(current, l.body)
                                .text_color(move || colors().text_secondary)
                                .truncate()
                                .flex_shrink(1.0),
                        )
                        .child(
                            view()
                                .text_color(move || colors().text_secondary)
                                .child(icon("chevrons-up-down", l.chevron)),
                        ),
                )
        },
    )
}

/// A device's item: 跟随系统 says the device the system picks.
fn device_item(o: &DeviceOption) -> MenuButtonItem {
    let label = match &o.detail {
        Some(system) => strings::follow_system_device(system),
        None => o.label.clone(),
    };
    MenuButtonItem::new(device_id(o), label).checked(o.selected)
}

/// A device's item id: none for 跟随系统, which no device uid is.
fn device_id(o: &DeviceOption) -> String {
    o.uid
        .as_ref()
        .map_or_else(String::new, |uid| format!("device:{uid}"))
}

/// A row's name in the language shown; a hidden row shows none.
fn picker_name(control: DeviceControl) -> &'static str {
    match control {
        DeviceControl::Picker { name, .. } => name.get(),
        DeviceControl::Hidden => "",
    }
}
