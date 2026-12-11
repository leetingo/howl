//! The menu bar or tray icon as the platform gets it: the headless driver
//! keeps no icon, so the batches tell what the app set, and a choice
//! reaches the app as the platform reports one.

use std::sync::{Arc, Mutex};

use nsh_core::desktop::{DesktopCommand, MenuItem, Tray};
use nsh_core::{Command, EventKind, EventPayload, MountItem, PayloadValue, ROOT_ID};
use nsh_testing::Headless;

#[derive(Clone, Default)]
pub struct Icon(Arc<Mutex<Option<Tray>>>);

/// An item of the icon's menu: its label, and whether it can be chosen. A
/// separator has no label.
pub type Entry = (String, bool);

impl Icon {
    /// The icon the app sets from the batches applied after this call.
    pub fn watch(app: &mut Headless) -> Icon {
        let icon = Icon::default();
        let seen = icon.0.clone();
        app.observe(move |_, batch| {
            for item in &batch.items {
                if let MountItem::Command {
                    command: Command::Desktop(command),
                    ..
                } = item
                    && let DesktopCommand::SetTray(tray) = &**command
                {
                    *seen.lock().unwrap() = tray.clone();
                }
            }
        });
        icon
    }

    pub fn get(&self) -> Option<Tray> {
        self.0.lock().unwrap().clone()
    }

    /// The icon's source by its key: an SVG's names its markup.
    pub fn source(&self) -> Option<String> {
        Some(self.get()?.icon?.uri.to_string())
    }

    /// The color and pixels of a bitmap icon; `None` for a template (an
    /// SVG, drawn in the bar's text color) or the app's own icon.
    pub fn bitmap(&self) -> Option<([u8; 3], Vec<u8>)> {
        let icon = self.get()?.icon?;
        let (_, _, pixels) = icon.data.as_ref()?.rgba()?;
        Some(([pixels[0], pixels[1], pixels[2]], pixels.to_vec()))
    }

    pub fn menu(&self) -> Vec<Entry> {
        let Some(tray) = self.get() else {
            return Vec::new();
        };
        tray.menu
            .iter()
            .map(|item| match item {
                MenuItem::Action(a) => (a.label.clone(), a.enabled),
                _ => (String::new(), false),
            })
            .collect()
    }

    pub fn labels(&self) -> Vec<String> {
        self.menu().into_iter().map(|(label, _)| label).collect()
    }

    /// Chooses the item labelled `label`, as a click on it does; the
    /// caller waits for what it does.
    pub fn choose(&self, app: &mut Headless, label: &str) {
        let tray = self.get().expect("an icon");
        let id = tray
            .menu
            .iter()
            .find_map(|item| match item {
                MenuItem::Action(a) if a.label == label && a.enabled => Some(a.id),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no {label} in {:?}", self.labels()));
        menu_event(app, id);
    }

    /// A primary click on the icon, which only Windows reports to the app.
    pub fn click(&self, app: &mut Headless) {
        let tray = self.get().expect("an icon");
        assert_ne!(tray.click, 0, "a click opens the menu");
        menu_event(app, tray.click);
    }
}

fn menu_event(app: &mut Headless, id: u32) {
    let id = PayloadValue::Number(f64::from(id));
    app.engine().control().dispatch_event(
        ROOT_ID,
        EventKind::Menu,
        EventPayload::Map(vec![("id", id)]),
    );
}
