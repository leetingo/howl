//! Each page of the settings and the server's settings fits its window, the
//! least one and a large one. What shows words or takes a press stays
//! between the sides of every view around it, and in what those that clip
//! show, unless it can scroll there; and no two controls lie on each other.
//! Words that end short with an ellipsis fit their view, so this test does
//! not see them.

use std::iter::successors;

use nsh_testing::LayoutNode;
use support::drive::nodes;

use super::*;

impl Sides {
    fn of_node(n: &LayoutNode) -> Self {
        let (at, size) = (n.bounds.origin, n.bounds.size);
        Self {
            left: at.x.0,
            top: at.y.0,
            right: at.x.0 + size.width.0,
            bottom: at.y.0 + size.height.0,
        }
    }

    /// Past the left or the right side of `around`.
    fn wider(self, around: Self) -> bool {
        self.left < around.left - 0.6 || self.right > around.right + 0.6
    }

    /// Past the top or the bottom of `around`.
    fn higher(self, around: Self) -> bool {
        self.top < around.top - 0.6 || self.bottom > around.bottom + 0.6
    }

    fn meet(self, other: Self) -> Self {
        Self {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        }
    }

    fn overlaps(self, other: Self) -> bool {
        let both = self.meet(other);
        both.left + 0.6 < both.right && both.top + 0.6 < both.bottom
    }
}

fn describe(n: &LayoutNode) -> String {
    let words = n.text.as_ref().map(|t| &t.text.text);
    let sides = Sides::of_node(n);
    format!("{:?} {:?} {words:?} {sides:?}", n.kind, n.test_id)
}

/// What does not fit in the window that holds the view `selector`, and how
/// many views were looked at.
fn faults(app: &Driver, selector: &str) -> (usize, Vec<String>) {
    let screen = app.screen();
    let nodes = screen.layout_nodes();
    let find = |id| nodes.iter().find(|n| n.id == id);
    // The views around `n`, from the nearest out.
    let around = |n: &LayoutNode| -> Vec<&LayoutNode> {
        successors(find(n.parent), |n| find(n.parent)).collect()
    };
    let main = around(find(screen.id("id:dock-avatar").unwrap()).unwrap());
    let mut window = around(find(screen.id(selector).unwrap()).unwrap());
    window.retain(|n| main.iter().all(|m| m.id != n.id));
    let window = window.last().unwrap().id;

    let (mut looked, mut out, mut controls) = (0, Vec::new(), Vec::new());
    for n in nodes.iter().filter(|n| !n.hidden && !n.bounds.is_empty()) {
        let around = around(n);
        let Some(top) = around.iter().position(|p| p.id == window) else {
            continue;
        };
        let around = &around[..=top];
        let pressed = screen.press_target(&format!("view:{}", n.id)) == Ok(Some(n.id));
        if !pressed && n.text.is_none() {
            continue;
        }
        looked += 1;
        let sides = Sides::of_node(n);
        let (mut shown, mut scrolls_x, mut scrolls_y) = (sides, false, false);
        for p in around.iter().filter(|p| !p.bounds.is_empty()) {
            let theirs = Sides::of_node(p);
            let cuts = p.clips || p.scroll.is_some() || p.id == window;
            match &p.scroll {
                Some(scroll) if scroll.horizontal => scrolls_x = true,
                Some(_) => scrolls_y = true,
                None => {}
            }
            if !scrolls_x && sides.wider(theirs) || cuts && !scrolls_y && sides.higher(theirs) {
                out.push(format!("{} leaves {}", describe(n), describe(p)));
                break;
            }
            if cuts {
                shown = shown.meet(theirs);
            }
        }
        if pressed {
            controls.push((n, around.to_vec(), shown));
        }
    }
    for (i, (a, a_in, a_shown)) in controls.iter().enumerate() {
        for (b, b_in, b_shown) in &controls[i + 1..] {
            let inside = a_in.iter().any(|p| p.id == b.id) || b_in.iter().any(|p| p.id == a.id);
            if !inside && a_shown.overlaps(*b_shown) {
                out.push(format!("{} and {} overlap", describe(a), describe(b)));
            }
        }
    }
    (looked, out)
}

fn check_pages(app: &mut Driver, what: &str) {
    let mut tabs = nodes(app);
    tabs.retain(|n| n.role == Some(AccessibilityRole::Tab));
    assert!(tabs.len() > 4, "{what} has the pages {tabs:?}");
    for tab in tabs {
        let key = format!("role:tab[{}]", tab.name);
        app.press(&key).unwrap();
        for window in settings_windows() {
            app.set_viewport(window).unwrap();
            app.settle();
            let (looked, faults) = faults(app, &key);
            let at = format!("{what}, {} in {window:?}", tab.name);
            assert!(looked > 10, "{at} shows {looked} views");
            assert!(faults.is_empty(), "{at}:\n{}", faults.join("\n"));
        }
    }
}

#[test]
fn each_page_of_the_settings_fits_its_window() {
    for case in &CASES {
        let mut room = room(case);
        let app = &mut room.app;
        app.press("id:settings").unwrap();
        app.wait_id("role:tab");
        check_pages(app, "the settings");
        app.press_window_close("settings").unwrap();
        app.set_viewport(main_windows()[1]).unwrap();
        app.press("id:server").unwrap();
        app.choose_menu_item(case.say("服务器设置…", "Server settings…"))
            .unwrap();
        app.wait_id("id:server-name");
        check_pages(app, "the server's settings");
    }
}
