//! 激活阈值 in the 语音 settings: 自动 on its own row, a meter that runs
//! the microphone only while the group shows, and a mark whose drag sets
//! the threshold.

use std::sync::{Arc, Mutex};

use crate::support::drive::{named, nodes, place, start_with, until};
use crate::support::server;
use howl_ui::core::{Media, MicLevel, Threshold};
use nsh_core::Checked;
use nsh_core::platform::Lifecycle;
use nsh_core::prelude::*;

/// A microphone that reads -20 dBFS with the gate open, and what the core
/// asked of it.
#[derive(Clone, Default)]
struct Metered(Arc<Mutex<(Vec<bool>, Vec<Threshold>)>>);

impl Metered {
    fn metering(&self) -> bool {
        self.0.lock().unwrap().0.last().copied().unwrap_or(false)
    }

    fn threshold(&self) -> Option<Threshold> {
        self.0.lock().unwrap().1.last().copied()
    }
}

impl Media for Metered {
    fn set_metering(&mut self, on: bool) {
        self.0.lock().unwrap().0.push(on);
    }

    fn set_threshold(&mut self, threshold: Threshold) {
        self.0.lock().unwrap().1.push(threshold);
    }

    fn level(&mut self) -> MicLevel {
        MicLevel {
            db: -20,
            open: true,
        }
    }
}

fn auto(app: &nsh_testing::Headless) -> Option<Checked> {
    let switch = |n: &crate::support::drive::Node| n.role == Some(AccessibilityRole::Switch);
    nodes(app)
        .into_iter()
        .find(|n| switch(n) && n.name == "自动")
        .and_then(|n| n.checked)
}

/// In 语音激活 the row shows 自动 on, and its meter fills to the level as
/// the microphone runs for it. A drag on the mark sets a threshold and
/// turns 自动 off; 自动 on again gives the gate back. 按键说话 hides the
/// row, and the meter stops with it, as it does while the app is hidden
/// and when settings close.
/// Drives `flows::VOICE_THRESHOLD`.
#[test]
fn the_threshold_row_meters_while_it_shows_and_its_mark_sets_the_level() {
    crate::support::drives(&[howl_ui::flows::VOICE_THRESHOLD]);
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let mic = Metered::default();
    let mut app = start_with(
        crate::support::config(
            dirs.path().join("me"),
            addr,
            key,
            Some(crate::support::invite(addr)),
        ),
        mic.clone(),
    );
    until(&mut app, "the room", |a| named(a, "离开").is_some());
    assert!(!mic.metering(), "no meter before the page");
    app.press("id:settings").unwrap();
    app.wait_id("role:tab[语音]");
    until(&mut app, "the row and its meter", |a| {
        auto(a) == Some(Checked::True) && mic.metering()
    });
    let (_, _, track, _) = place(&app, "id:voice-threshold >> id:threshold");
    // -20 dBFS is two thirds along the meter, from -60 to 0.
    until(&mut app, "the level", |a| {
        let fill = a.screen().layout("id:meter").unwrap();
        fill.is_some_and(|l| (l.bounds.size.width.0 - track * 2.0 / 3.0).abs() < 2.0)
    });

    app.drag(
        "role:adjustable[激活阈值]",
        Point::new(Points(track / 2.0), Points(0.0)),
        nsh_testing::DragOptions::default(),
    )
    .unwrap();
    until(&mut app, "a threshold, 自动 off", |a| {
        auto(a) == Some(Checked::False)
            && matches!(mic.threshold(), Some(Threshold::Level(db)) if db > -50)
    });
    app.press("role:switch[自动]").unwrap();
    until(&mut app, "自动 again", |a| {
        auto(a) == Some(Checked::True) && mic.threshold() == Some(Threshold::Auto)
    });

    app.press("role:radio[按键说话]").unwrap();
    until(&mut app, "no row, no meter", |a| {
        auto(a).is_none() && !mic.metering()
    });
    app.press("role:radio[语音激活]").unwrap();
    until(&mut app, "the row again", |a| {
        auto(a).is_some() && mic.metering()
    });
    // Hidden with the app (⌘H), minimized or in the back: no meter, and
    // it comes back with the window.
    app.set_environment("the app hidden", |e| {
        e.lifecycle = Lifecycle::Background;
    })
    .unwrap();
    until(&mut app, "no meter while hidden", |_| !mic.metering());
    app.set_environment("the app shown", |e| e.lifecycle = Lifecycle::Active)
        .unwrap();
    until(&mut app, "the meter again", |_| mic.metering());
    app.press_window_close("settings").unwrap();
    until(&mut app, "the meter stopped", |_| !mic.metering());
}
