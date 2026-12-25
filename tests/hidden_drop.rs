//! A drop both apps hide changes nothing on the screen. A test opens a
//! page and gives `Watch::holds_still` the link to cut.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use howl_client::harness::Pipe;
use nsh_core::{MountItem, NodeId};
use nsh_testing::Headless;

/// What an app drew: the words and the labels its views last had, and each
/// change since `changes` was last cleared.
#[derive(Default)]
struct Drawn {
    words: HashMap<NodeId, String>,
    changes: BTreeSet<String>,
}

impl Drawn {
    fn take(&mut self, item: &MountItem) {
        let (id, what) = match item {
            MountItem::Create { id, .. } => (id, "new"),
            MountItem::Delete { id } => (id, "gone"),
            MountItem::ViewStyle { id, .. } => (id, "another look"),
            MountItem::Image { id, .. } => (id, "another picture"),
            // A menu of the system's is a property of its view.
            MountItem::ComponentProps { id, .. } => (id, "other properties"),
            MountItem::Text { id, text, .. } => {
                self.words.insert(*id, text.text.clone());
                (id, "other words")
            }
            MountItem::AccessibilityLabel { id, label } => {
                self.words
                    .insert(*id, label.as_deref().unwrap_or("").into());
                (id, "another label")
            }
            _ => return,
        };
        let words = self.words.get(id).map_or("a view", String::as_str);
        self.changes.insert(format!("{words}: {what}"));
    }
}

/// Records what an app draws, from its start on.
pub struct Watch(Arc<Mutex<Drawn>>);

impl Watch {
    pub fn on(app: &mut Headless) -> Watch {
        let drawn = Arc::<Mutex<Drawn>>::default();
        let kept = drawn.clone();
        app.observe(move |_, batch| {
            let mut drawn = kept.lock().unwrap();
            batch.items.iter().for_each(|item| drawn.take(item));
        });
        Watch(drawn)
    }

    /// Asserts that nothing on the page open now changes from a drop of
    /// `link` until past its hold.
    pub fn holds_still(&self, app: &mut Headless, link: &Pipe) {
        // What the page opened with comes to rest.
        app.wait(Duration::from_millis(600)).unwrap();
        self.0.lock().unwrap().changes.clear();
        let (links, cut) = (link.accepted(), Instant::now());
        link.cut(false);
        while cut.elapsed() < Duration::from_millis(1300) {
            app.wait(Duration::from_millis(10)).unwrap();
        }
        assert_eq!(link.accepted(), links + 1, "the link came back");
        let mut changes = std::mem::take(&mut self.0.lock().unwrap().changes);
        // The new link's latency is measured anew, which only a screen
        // reader says.
        changes.retain(|c| !c.contains("延迟"));
        assert!(changes.is_empty(), "the drop shows: {changes:#?}");
    }
}
