//! The corner the floating window rests in, which the phone keeps across
//! launches in a file of its own beside the client's.

use std::cell::Cell;
use std::path::Path;

use nsh_core::prelude::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Corner {
    TopLeft,
    #[default]
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Corner {
    pub fn top(self) -> bool {
        matches!(self, Corner::TopLeft | Corner::TopRight)
    }

    pub fn left(self) -> bool {
        matches!(self, Corner::TopLeft | Corner::BottomLeft)
    }

    /// The corner of the screen's quarter that a point at (`x`, `y`) falls
    /// in, on a screen `width` by `height`.
    pub fn nearest(x: f32, y: f32, width: f32, height: f32) -> Corner {
        match (y < height / 2.0, x < width / 2.0) {
            (true, true) => Corner::TopLeft,
            (true, false) => Corner::TopRight,
            (false, true) => Corner::BottomLeft,
            (false, false) => Corner::BottomRight,
        }
    }

    /// The corner a window let go with its center at (`x`, `y`), moving at
    /// (`vx`, `vy`) points per second, goes to: the one where it would
    /// glide to, so a flick carries it on.
    pub fn flung(x: f32, y: f32, vx: f32, vy: f32, width: f32, height: f32) -> Corner {
        use crate::gesture::projected;
        Corner::nearest(projected(x, vx), projected(y, vy), width, height)
    }

    fn key(self) -> &'static str {
        match self {
            Corner::TopLeft => "top-left",
            Corner::TopRight => "top-right",
            Corner::BottomLeft => "bottom-left",
            Corner::BottomRight => "bottom-right",
        }
    }

    fn from_key(key: &str) -> Option<Corner> {
        [
            Corner::TopLeft,
            Corner::TopRight,
            Corner::BottomLeft,
            Corner::BottomRight,
        ]
        .into_iter()
        .find(|c| c.key() == key.trim())
    }
}

/// The corner kept in `dir`, as a signal that keeps each change there. A
/// change that fails to save still shows; the next launch shows the old
/// one.
pub fn start(dir: &Path) -> Signal<Corner> {
    let file = dir.join("float-corner");
    let kept = std::fs::read_to_string(&file)
        .ok()
        .and_then(|k| Corner::from_key(&k))
        .unwrap_or_default();
    let corner = signal(kept);
    // Each change is kept, also one back to the corner read at launch;
    // only the effect's first run, which reads that corner, writes nothing.
    let first = Cell::new(true);
    effect(move || {
        let now = corner.get();
        if !first.replace(false) {
            let _ = std::fs::write(&file, now.key());
        }
    });
    corner
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_point_snaps_to_the_corner_of_its_quarter() {
        let at = |x, y| Corner::nearest(x, y, 390.0, 844.0);
        assert_eq!(at(10.0, 10.0), Corner::TopLeft);
        assert_eq!(at(300.0, 100.0), Corner::TopRight);
        assert_eq!(at(100.0, 700.0), Corner::BottomLeft);
        assert_eq!(at(380.0, 800.0), Corner::BottomRight);
    }

    #[test]
    fn a_flick_carries_the_window_on_to_the_corner_it_aims_at() {
        let at = |x, y, vx, vy| Corner::flung(x, y, vx, vy, 390.0, 844.0);
        assert_eq!(at(300.0, 100.0, 0.0, 0.0), Corner::TopRight, "a still drop");
        assert_eq!(
            at(300.0, 100.0, -800.0, 0.0),
            Corner::TopLeft,
            "flicked left"
        );
        assert_eq!(
            at(300.0, 300.0, 0.0, 600.0),
            Corner::BottomRight,
            "flicked down"
        );
        assert_eq!(
            at(100.0, 700.0, 100.0, -100.0),
            Corner::BottomLeft,
            "a slow drift"
        );
    }

    #[test]
    fn each_corner_reads_back_from_its_key() {
        for c in [
            Corner::TopLeft,
            Corner::TopRight,
            Corner::BottomLeft,
            Corner::BottomRight,
        ] {
            assert_eq!(Corner::from_key(c.key()), Some(c));
        }
        assert_eq!(Corner::from_key("middle"), None);
    }
}
