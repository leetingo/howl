//! Where the first launch's guide stands, in both apps.

use nsh_core::prelude::{Bounds, Points};
use nsh_testing::Headless;

use super::place;

/// The guide points to `selector`, and its buttons leave every control
/// pressable.
pub fn points_to(app: &Headless, selector: &str) {
    let (x, y, _, _) = place(app, "id:guide-cursor");
    let (left, top, w, h) = place(app, selector);
    assert!(
        (left..left + w).contains(&x) && (top..top + h).contains(&y),
        "{selector}: ({x}, {y}) outside ({left}, {top}, {w}, {h})"
    );
    guide_clear(app);
}

/// Fails when a guide button covers a control: a view that takes presses
/// itself, in the view that holds the guide, where it shows. The tour must
/// leave every control pressable.
pub fn guide_clear(app: &Headless) {
    let screen = app.screen();
    let nodes = screen.layout_nodes();
    let Some(host) = (nodes.iter())
        .find(|n| n.test_id.as_deref() == Some("guide"))
        .map(|n| n.parent)
    else {
        return;
    };
    let under = |mut id, root| loop {
        if id == root {
            return true;
        }
        match nodes.iter().find(|n| n.id == id) {
            Some(n) => id = n.parent,
            None => return false,
        }
    };
    let overlap = |a: Bounds<Points>, b: Bounds<Points>| {
        !b.is_empty()
            && a.origin.x.0 < b.origin.x.0 + b.size.width.0
            && b.origin.x.0 < a.origin.x.0 + a.size.width.0
            && a.origin.y.0 < b.origin.y.0 + b.size.height.0
            && b.origin.y.0 < a.origin.y.0 + a.size.height.0
    };
    // What a scroll view or a clipping view around a view hides of it
    // takes no press.
    let shown = |n: &nsh_testing::LayoutNode| {
        let mut bounds = n.bounds;
        let mut at = n.parent;
        while let Some(p) = nodes.iter().find(|p| p.id == at) {
            if p.scroll.is_some() || p.clips {
                bounds = bounds.intersect(&p.bounds);
            }
            at = p.parent;
        }
        bounds
    };
    let buttons = (nodes.iter())
        .filter(|n| matches!(n.test_id.as_deref(), Some("guide-skip" | "guide-next")));
    let covered: Vec<_> = buttons
        .flat_map(|button| {
            (nodes.iter())
                .filter(|n| {
                    !n.hidden
                        && under(n.id, host)
                        && !under(n.id, button.id)
                        && overlap(button.bounds, shown(n))
                        && screen.press_target(&format!("view:{}", n.id)) == Ok(Some(n.id))
                })
                .map(|n| (button.test_id.clone(), n.test_id.clone(), shown(n)))
        })
        .collect();
    assert!(
        covered.is_empty(),
        "the guide covers controls: {covered:#?}"
    );
}
