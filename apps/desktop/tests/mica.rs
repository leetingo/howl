//! Mica on Windows 11 22H2 and later: where the entry declares that the
//! system draws it, the main window asks for it and its base layer is
//! clear, so the material shows behind the rail; the card stays solid.
//! A ring cut out of the base takes Mica's solid fallback. In dark the
//! card is lifted above the material, and the rail's add key takes a
//! hairline so its fill does not vanish into it. Faint text on the
//! lifted card, such as a message's time, is lifted with it.
//! Under 暖纸, and where the system draws none, the window asks for no
//! backdrop and the base keeps its color.

mod support;

use howl_ui::theme::{Palette, Theme};
use nsh_core::Command;
use nsh_core::Rgba;
use nsh_core::desktop::{Backdrop, DesktopCommand};
use nsh_core::platform::Os;
use nsh_testing::Headless;
use support::drive::{Driver, packed, start_on, until};
use support::{config, invite, server};

/// The backdrop the app last asked the main window for: as it opened it,
/// or in a later change.
fn backdrop(app: &Headless) -> Option<Backdrop> {
    let mut main = None;
    let mut last = None;
    for (node, c) in app.screen().commands() {
        let Command::Desktop(d) = c else { continue };
        match &**d {
            DesktopCommand::OpenWindow(o) if o.options.id == "main" => {
                main = Some(*node);
                last = o.options.attributes.backdrop;
            }
            DesktopCommand::SetAttributes(a) if main == Some(*node) => {
                last = a.backdrop.or(last);
            }
            _ => {}
        }
    }
    last
}

/// The fill of the view with this id, as the screen draws it.
fn fill(app: &Headless, id: &str) -> Option<u32> {
    let style = app.screen().view_style(&format!("id:{id}")).unwrap();
    style.and_then(|s| s.background_color)
}

/// The color of the stroke all around the view with this id, if it has one.
fn stroke(app: &Headless, id: &str) -> Option<u32> {
    let style = app.screen().view_style(&format!("id:{id}")).unwrap()?;
    let around = style.border_widths.iter().all(|w| w.0 > 0.0);
    around.then_some(style.border_colors[0])
}

/// The view with this id draws no fill: what is under it shows.
fn clear(app: &Headless, id: &str) -> bool {
    fill(app, id).is_none_or(|c| c & 0xff == 0)
}

/// The app on Windows in the servers' view.
fn windows_app(dir: &std::path::Path, backdrop: bool) -> Driver {
    let (addr, key) = server();
    let mut config = config(dir, addr, key, Some(invite(addr)));
    config.host.backdrop = backdrop;
    let mut app = start_on(Os::Windows, config);
    app.wait_id("id:rail");
    app
}

/// The base shows `p`'s rail color, under a card of `p`'s window color.
fn solid_base(app: &Headless, p: &Palette) -> bool {
    backdrop(app) == Some(Backdrop::None)
        && fill(app, "rail") == Some(packed(p.surface_rail))
        && fill(app, "card") == Some(packed(p.surface_window))
        && fill(app, "dock-avatar") == Some(packed(p.surface_rail))
        && stroke(app, "add").is_none()
}

/// Sends a message in the open chat, so its time shows on the card.
fn say(app: &mut Driver) {
    app.open_chat();
    app.type_text("id:message", "云层很厚").unwrap();
    app.submit("id:message").unwrap();
}

/// The time of the message `say` sent shows in `ink`.
fn time_in(app: &Headless, ink: Rgba) -> bool {
    let style = app.screen().span_style(r"id:author >> text:/^\d+:\d\d$/");
    style.is_ok_and(|s| s.color.0 == packed(ink))
}

/// The pick in the open settings window.
fn pick(app: &mut Driver, name: &str) {
    app.press(&format!("role:radio[{name}]")).unwrap();
}

#[test]
fn the_base_shows_mica_where_the_system_draws_it_but_under_warm_paper() {
    let dirs = tempfile::tempdir().unwrap();
    let light = Theme::Light.palette();

    let dark = Theme::Dark.palette();

    let mut app = windows_app(&dirs.path().join("without"), false);
    assert!(solid_base(&app, &light), "the system draws none");
    app.press("id:settings").unwrap();
    app.press("role:tab[外观]").unwrap();
    pick(&mut app, "夜间");
    until(&mut app, "the dark card as on every platform", |a| {
        solid_base(a, &dark) && fill(a, "channel-highlight") == Some(packed(dark.fill_selected))
    });
    say(&mut app);
    until(&mut app, "the time in the usual tertiary", |a| {
        time_in(a, dark.text_tertiary)
    });
    drop(app);

    let mut app = windows_app(&dirs.path().join("with"), true);
    until(&mut app, "Mica", |a| backdrop(a) == Some(Backdrop::Window));
    assert!(clear(&app, "rail"));
    // The avatar's ring stays close to the material it is cut out of.
    assert_eq!(fill(&app, "dock-avatar"), Some(packed(light.surface_mica)));
    assert_eq!(fill(&app, "card"), Some(packed(light.surface_window)));
    assert_eq!(stroke(&app, "add"), Some(packed(light.line)));

    app.press("id:settings").unwrap();
    app.press("role:tab[外观]").unwrap();
    pick(&mut app, "夜间");
    until(&mut app, "the card above dark Mica", |a| {
        fill(a, "card") == Some(packed(dark.surface_window_mica))
            && fill(a, "channel-highlight") == Some(packed(dark.fill_selected_mica))
            && stroke(a, "add") == Some(packed(dark.line))
            && clear(a, "rail")
    });
    say(&mut app);
    until(&mut app, "the time lifted with the card", |a| {
        time_in(a, dark.text_tertiary_mica)
    });

    pick(&mut app, "暖纸");
    let warm = Theme::Warm.palette();
    until(&mut app, "the paper base", |a| solid_base(a, &warm));
    pick(&mut app, "清透");
    until(&mut app, "Mica again", |a| {
        backdrop(a) == Some(Backdrop::Window) && clear(a, "rail")
    });
}
