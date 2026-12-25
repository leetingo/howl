//! The design's stroke icons as SVG markup on a 24 grid, stroked in
//! `currentColor`, for platforms without a system symbol set, the SF
//! Symbols that stand for them on Apple's, and the signal icon, which
//! every platform draws.

use nsh_core::canvas::LineCap;
use nsh_core::prelude::*;

use crate::scene::Signal;
use crate::theme::{
    DURATION_BREATHE, DURATION_SWEEP, DURATION_SWEEP_STEP, OPACITY_BREATHE, OPACITY_UNLIT, Palette,
    colors,
};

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
        "chevron-right" => "chevron.right",
        "file" => "doc",
        "channel" => "speaker.wave.1",
        "sliders" => "slider.horizontal.3",
        "leave" => "rectangle.portrait.and.arrow.right",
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
        "copy" => "doc.on.doc",
        "reply" => "arrowshape.turn.up.left",
        "smile" => "face.smiling",
        "undo" => "arrow.uturn.backward",
        "trash" => "trash",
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
        "arrow-down-left" => "arrow.down.left",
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
        "log-in" => include_str!("../icons/log-in.svg"),
        "ellipsis" => include_str!("../icons/ellipsis.svg"),
        "ellipsis-vertical" => include_str!("../icons/ellipsis-vertical.svg"),
        "bell" => include_str!("../icons/bell.svg"),
        "at" => include_str!("../icons/at.svg"),
        "image" => include_str!("../icons/image.svg"),
        "channel" => include_str!("../icons/speaker.svg"),
        "sliders" => include_str!("../icons/sliders.svg"),
        "leave" => include_str!("../icons/leave.svg"),
        "send" => include_str!("../icons/send.svg"),
        "copy" => include_str!("../icons/copy.svg"),
        "reply" => include_str!("../icons/reply.svg"),
        "smile" => include_str!("../icons/smile.svg"),
        "undo" => include_str!("../icons/undo.svg"),
        "trash" => include_str!("../icons/trash.svg"),
        "message-x" => include_str!("../icons/message-x.svg"),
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
        "arrow-down-left" => include_str!("../icons/arrow-down-left.svg"),
        _ => return None,
    })
}

/// An open ring on the 24 grid, `size` across, that a spinner turns.
pub fn ring(size: f32) -> Painter {
    Painter::new()
        .scale(size / 24.0, size / 24.0)
        .stroke_color(colors().text_secondary)
        .line_width(2.2)
        .line_cap(LineCap::Round)
        .stroke_svg("M12 3a9 9 0 1 0 9 9")
}

/// The signal's three bars, `size` across, in [`signal_ink`], and unlit
/// bars in the same ink, fainter. While it connects the bars light one
/// after another; while it measures they breathe. With less motion they
/// stand still. A screen reader never meets them: every control that
/// shows them says the state in its own label.
pub fn signal_glyph(signal: impl Fn() -> Signal + 'static, size: f32) -> CanvasView {
    let shown = computed(move || bars(signal(), &colors()));
    let motion = computed(move || shown.with(|b| (b.pulse, b.rest)));
    let alpha = [(); 3].map(|()| animated_value(1.0));
    effect(move || {
        let (pulse, rest) = motion.get();
        let still = pulse == Pulse::Still || reduce_motion();
        for (i, value) in alpha.iter().enumerate() {
            value.set(rest[i]);
            if !still {
                let _ = value.keyframes(pulse.frames(), pulse.timing(i));
            }
        }
    });
    canvas(move || {
        let ink = shown.with(|b| b.ink);
        // The 14 × 12 drawing sits in the middle of a square.
        let mut painter = Painter::new()
            .scale(size / 14.0, size / 14.0)
            .translate(0.0, 1.0)
            .fill_color(ink);
        for (i, (x, h)) in [(0.4, 4.6), (5.4, 8.0), (10.4, 11.2)]
            .into_iter()
            .enumerate()
        {
            painter = painter
                .global_alpha(&alpha[i])
                .fill_svg(&capsule(x, 11.6 - h, h));
        }
        painter
    })
    .w(px(size))
    .h(px(size))
    .flex_none()
    .accessibility_elements_hidden(true)
}

/// A bar 3.2 wide with round ends, its top left at `x`, `y`.
fn capsule(x: f32, y: f32, h: f32) -> String {
    format!(
        "M{x} {}a1.6 1.6 0 0 1 3.2 0v{}a1.6 1.6 0 0 1 -3.2 0z",
        y + 1.6,
        h - 3.2
    )
}

/// The color that says how the link is, on every screen: the accent while
/// it is good or measured, warning when it is poor or voice is blocked,
/// else the secondary text's.
pub fn signal_ink(signal: Signal, p: &Palette) -> Rgba {
    match signal {
        Signal::Good(_) | Signal::Measuring => p.accent_text,
        Signal::Poor(..) | Signal::NoVoice => p.warning,
        _ => p.text_secondary,
    }
}

/// How the bars move.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pulse {
    Still,
    /// Each bar lights and fades, one after another.
    Sweep,
    /// All bars fade and come back together.
    Breathe,
}

impl Pulse {
    fn frames(self) -> Vec<Keyframe> {
        match self {
            Pulse::Still => Vec::new(),
            Pulse::Sweep => vec![
                Keyframe::at(0.0, OPACITY_UNLIT),
                Keyframe::at(0.3, 1.0),
                Keyframe::at(0.7, OPACITY_UNLIT),
                Keyframe::at(1.0, OPACITY_UNLIT),
            ],
            Pulse::Breathe => vec![
                Keyframe::at(0.0, 1.0),
                Keyframe::at(0.5, OPACITY_BREATHE),
                Keyframe::at(1.0, 1.0),
            ],
        }
    }

    fn timing(self, bar: usize) -> KeyframeTiming {
        let (ms, delay) = match self {
            Pulse::Sweep => (DURATION_SWEEP, DURATION_SWEEP_STEP * bar as f32),
            _ => (DURATION_BREATHE, 0.0),
        };
        KeyframeTiming::new(ms)
            .delay(delay)
            .easing(Easing::EaseInOut)
            .infinite()
    }
}

/// What the bars show of `signal` at rest: one ink, each bar's opacity,
/// and how they move.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Bars {
    ink: Rgba,
    rest: [f32; 3],
    pulse: Pulse,
}

fn bars(signal: Signal, p: &Palette) -> Bars {
    let lit = signal.bars();
    Bars {
        ink: signal_ink(signal, p),
        rest: [0, 1, 2].map(|i| if i < lit { 1.0 } else { OPACITY_UNLIT }),
        pulse: match signal {
            Signal::Measuring => Pulse::Breathe,
            Signal::Connecting | Signal::Reconnecting => Pulse::Sweep,
            _ => Pulse::Still,
        },
    }
}

#[cfg(test)]
mod tests {
    use howl_client::Refusal;

    use super::*;
    use crate::theme::Theme;

    /// A bot card's command row fills in, with its own arrow on every
    /// platform.
    #[test]
    fn the_fill_arrow_has_a_symbol_and_markup() {
        assert_eq!(sf_symbol("arrow-down-left"), Some("arrow.down.left"));
        assert!(svg("arrow-down-left").is_some_and(|m| m.contains("M17 17H7V7")));
    }

    #[test]
    fn signal_bars_follow_the_scene_rule() {
        let p = Theme::Dark.palette();
        let ink = p.accent_text;
        let of = |s| bars(s, &p);
        let unlit = OPACITY_UNLIT;
        assert!(unlit > 0.0 && unlit < 1.0);
        let good = of(Signal::Good(24));
        assert_eq!(
            (good.ink, good.rest, good.pulse),
            (ink, [1.0; 3], Pulse::Still)
        );
        let measuring = of(Signal::Measuring);
        assert_eq!(
            (measuring.ink, measuring.rest, measuring.pulse),
            (ink, [1.0; 3], Pulse::Breathe)
        );
        let poor = of(Signal::Poor(260, crate::scene::PoorBy::Latency));
        assert_eq!(
            (poor.ink, poor.rest, poor.pulse),
            (p.warning, [1.0, 1.0, unlit], Pulse::Still)
        );
        let blocked = of(Signal::NoVoice);
        assert_eq!(
            (blocked.ink, blocked.rest, blocked.pulse),
            (p.warning, [1.0, unlit, unlit], Pulse::Still)
        );
        for connecting in [Signal::Connecting, Signal::Reconnecting] {
            let b = of(connecting);
            assert_eq!(
                (b.ink, b.rest, b.pulse),
                (p.text_secondary, [unlit; 3], Pulse::Sweep)
            );
        }
        for off in [Signal::Refused(Refusal::Full), Signal::Off] {
            let b = of(off);
            assert_eq!(
                (b.ink, b.rest, b.pulse),
                (p.text_secondary, [unlit; 3], Pulse::Still)
            );
        }
    }

    /// The sweep lights each bar in turn from unlit; the breath dims all
    /// three together and comes back.
    #[test]
    fn the_bars_move_between_unlit_and_lit() {
        let values = |p: Pulse| p.frames().iter().map(|f| f.value).collect::<Vec<_>>();
        let sweep = values(Pulse::Sweep);
        assert_eq!(sweep.first(), Some(&OPACITY_UNLIT));
        assert_eq!(sweep.iter().copied().fold(0.0, f32::max), 1.0);
        let delays = [0, 1, 2].map(|i| Pulse::Sweep.timing(i).delay_ms);
        assert!(delays[0] == 0.0 && delays[0] < delays[1] && delays[1] < delays[2]);
        let breathe = values(Pulse::Breathe);
        assert_eq!((breathe[0], breathe[breathe.len() - 1]), (1.0, 1.0));
        assert!(breathe.contains(&OPACITY_BREATHE));
        assert!(Pulse::Still.frames().is_empty());
    }
}
