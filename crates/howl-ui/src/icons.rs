//! The design's stroke icons as SVG markup on a 24 grid, stroked in
//! `currentColor`, for platforms without a system symbol set, the SF
//! Symbols that stand for them on Apple's, and the signal icon, which
//! every platform draws.

use nsh_core::canvas::LineCap;
use nsh_core::prelude::{Painter, Rgba};

use crate::scene::Signal;
use crate::theme::{Palette, colors};

/// The SF Symbol that stands for icon `name` where Apple's system draws
/// it, if it has one.
pub fn sf_symbol(name: &str) -> Option<&'static str> {
    Some(match name {
        "mic" => "mic",
        "mic-off" => "mic.slash",
        "headphones" => "headphones",
        "headphones-off" => "headphones.slash",
        "speaker" => "speaker.wave.2",
        "speaker-off" => "speaker.slash",
        "settings" => "gearshape",
        "chevrons-up-down" => "chevron.up.chevron.down",
        "chevron-down" => "chevron.down",
        "chevron-up" => "chevron.up",
        "message" => "bubble.left",
        "image" => "photo",
        "x" => "xmark",
        "plus" => "plus",
        "hang-up" => "phone.down",
        "users" => "person.2",
        "user-plus" => "person.badge.plus",
        "screen" => "display",
        "pop-out" => "pip.enter",
        "pin" => "pin",
        "pin-fill" => "pin.fill",
        "chevron-left" => "chevron.left",
        "file" => "doc",
        "channel" => "speaker.wave.1",
        "sliders" => "slider.horizontal.3",
        "leave" => "rectangle.portrait.and.arrow.right",
        "mic-fill" => "mic.fill",
        "alert" => "exclamationmark.triangle.fill",
        "user" => "person",
        "contrast" => "circle.lefthalf.filled",
        "info" => "info.circle",
        "shield" => "checkmark.shield",
        "shield-off" => "xmark.shield",
        "user-x" => "person.fill.xmark",
        "ban" => "nosign",
        "bell" => "bell",
        "check" => "checkmark",
        "sidebar-right" => "sidebar.right",
        "arrow-up" => "arrow.up",
        "copy" => "doc.on.doc",
        "rotate" => "arrow.clockwise",
        "server" => "server.rack",
        "pop-in" => "arrow.down.backward.square",
        "ellipsis" => "ellipsis",
        "plug" => "powerplug",
        "alert-triangle" => "exclamationmark.triangle",
        "globe" => "globe",
        "play" => "play.fill",
        "pause" => "pause.fill",
        "back-10" => "gobackward.10",
        "forward-10" => "goforward.10",
        "fullscreen" => "arrow.up.left.and.arrow.down.right",
        "fullscreen-exit" => "arrow.down.right.and.arrow.up.left",
        _ => return None,
    })
}

pub fn svg(name: &str) -> Option<&'static str> {
    Some(match name {
        "user" => include_str!("../icons/user.svg"),
        "contrast" => include_str!("../icons/contrast.svg"),
        "info" => include_str!("../icons/info.svg"),
        "shield" => include_str!("../icons/shield.svg"),
        "shield-off" => include_str!("../icons/shield-off.svg"),
        "user-x" => include_str!("../icons/user-x.svg"),
        "ban" => include_str!("../icons/ban.svg"),
        "mic" => include_str!("../icons/mic.svg"),
        "mic-off" => include_str!("../icons/mic-off.svg"),
        "headphones" => include_str!("../icons/headphones.svg"),
        "headphones-off" => include_str!("../icons/headphones-off.svg"),
        "speaker" => include_str!("../icons/speaker.svg"),
        "speaker-off" => include_str!("../icons/speaker-off.svg"),
        "user-plus" => include_str!("../icons/user-plus.svg"),
        "settings" => include_str!("../icons/settings.svg"),
        "chevrons-up-down" => include_str!("../icons/chevrons-up-down.svg"),
        "chevron-down" => include_str!("../icons/chevron-down.svg"),
        "chevron-up" => include_str!("../icons/chevron-up.svg"),
        "chevron-right" => include_str!("../icons/chevron-right.svg"),
        "chevron-left" => include_str!("../icons/chevron-left.svg"),
        "screen" => include_str!("../icons/screen.svg"),
        "pop-out" => include_str!("../icons/pop-out.svg"),
        "pin" => include_str!("../icons/pin.svg"),
        "pin-fill" => include_str!("../icons/pin-fill.svg"),
        "camera" => include_str!("../icons/camera.svg"),
        "message" => include_str!("../icons/message.svg"),
        "file" => include_str!("../icons/file.svg"),
        "x" => include_str!("../icons/x.svg"),
        "check" => include_str!("../icons/check.svg"),
        "plus" => include_str!("../icons/plus.svg"),
        "paste" => include_str!("../icons/paste.svg"),
        "clock" => include_str!("../icons/clock.svg"),
        "alert" => include_str!("../icons/alert.svg"),
        "wave" => include_str!("../icons/wave.svg"),
        "speaker-wave" => include_str!("../icons/speaker-wave.svg"),
        "hang-up" => include_str!("../icons/hang-up.svg"),
        "users" => include_str!("../icons/users.svg"),
        "broadcast" => include_str!("../icons/broadcast.svg"),
        "log-out" => include_str!("../icons/log-out.svg"),
        "ellipsis" => include_str!("../icons/ellipsis.svg"),
        "ellipsis-vertical" => include_str!("../icons/ellipsis-vertical.svg"),
        "bell" => include_str!("../icons/bell.svg"),
        "at" => include_str!("../icons/at.svg"),
        "image" => include_str!("../icons/image.svg"),
        "channel" => include_str!("../icons/speaker.svg"),
        "sliders" => include_str!("../icons/sliders.svg"),
        "leave" => include_str!("../icons/leave.svg"),
        "mic-fill" => include_str!("../icons/mic-fill.svg"),
        "sidebar-right" => include_str!("../icons/sidebar-right.svg"),
        "arrow-up" => include_str!("../icons/arrow-up.svg"),
        "send" => include_str!("../icons/send.svg"),
        "copy" => include_str!("../icons/copy.svg"),
        "rotate" => include_str!("../icons/rotate.svg"),
        "server" => include_str!("../icons/server.svg"),
        "pop-in" => include_str!("../icons/pop-in.svg"),
        "plug" => include_str!("../icons/plug.svg"),
        "alert-triangle" => include_str!("../icons/alert-triangle.svg"),
        "spinner" => include_str!("../icons/spinner.svg"),
        "globe" => include_str!("../icons/globe.svg"),
        "play" => include_str!("../icons/play.svg"),
        "pause" => include_str!("../icons/pause.svg"),
        "back-10" => include_str!("../icons/back-10.svg"),
        "forward-10" => include_str!("../icons/forward-10.svg"),
        "fullscreen" => include_str!("../icons/fullscreen.svg"),
        "fullscreen-exit" => include_str!("../icons/fullscreen-exit.svg"),
        _ => return None,
    })
}

/// The server's signal as three bars on the 24 grid, `size` across:
/// neutral when good or measuring, two in warning when poor, unlit with a
/// cross while down. With `ring`, an open ring while it first connects.
pub fn signal(signal: Signal, size: f32, ring: bool) -> Painter {
    let p = colors();
    let painter = Painter::new().scale(size / 24.0, size / 24.0);
    if ring && signal == Signal::Connecting {
        return painter
            .stroke_color(p.text_secondary)
            .line_width(2.2)
            .line_cap(LineCap::Round)
            .stroke_svg("M12 3a9 9 0 1 0 9 9");
    }
    let mut painter = painter;
    for (i, (x, h)) in [(2.0, 8.0), (10.0, 13.0), (18.0, 19.0)]
        .into_iter()
        .enumerate()
    {
        painter = painter
            .fill_color(bar_color(signal, i, &p))
            .fill_svg(&format!("M{x} {}h4v{h}h-4z", 22.0 - h));
    }
    if signal.is_down() {
        painter = painter
            .stroke_color(p.text_secondary)
            .line_width(2.4)
            .line_cap(LineCap::Round)
            .stroke_svg("M2 2l6 6M8 2l-6 6");
    }
    painter
}

/// The fill of bar `i` of the three, by `Signal::bars`.
fn bar_color(signal: Signal, i: usize, p: &Palette) -> Rgba {
    match signal {
        Signal::Poor(_) if i < signal.bars() => p.warning,
        s if i < s.bars() => p.text_secondary,
        _ => p.line_strong,
    }
}

#[cfg(test)]
mod tests {
    use howl_client::Refusal;

    use super::*;
    use crate::theme::Theme;

    #[test]
    fn signal_bars_follow_the_scene_rule() {
        let p = Theme::Light.palette();
        let bars = |s| [0, 1, 2].map(|i| bar_color(s, i, &p));
        let lit = p.text_secondary;
        assert_eq!(bars(Signal::Measuring), [lit; 3]);
        assert_eq!(bars(Signal::Good(24)), [lit; 3]);
        assert_eq!(
            bars(Signal::Poor(260)),
            [p.warning, p.warning, p.line_strong]
        );
        for down in [
            Signal::Reconnecting,
            Signal::Refused(Refusal::Full),
            Signal::Off,
        ] {
            assert_eq!(bars(down), [p.line_strong; 3]);
        }
    }
}
