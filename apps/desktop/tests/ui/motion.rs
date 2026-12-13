use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use howl_ui::motion::Presence;
use howl_ui::task::owned;
use nsh_core::MountItem;
use nsh_core::platform::Os;
use nsh_core::prelude::*;
use nsh_core::time::Clock;
use nsh_engine::{EngineConfig, Root};
use nsh_testing::Headless;

#[component]
fn Layers() -> impl IntoElement {
    nsh_core::element::desktop::window().id("main").content(|| {
        let target = signal(Some("old"));
        let panel = Presence::new(move || target.get());
        view()
            .flex_1()
            .child(view().size(px(50.)).test_id("swap").on_press(move || {
                target.set(None);
                owned(async move {
                    timer(Duration::from_millis(40)).await;
                    target.set(Some("new"));
                });
            }))
            .child(
                view()
                    .size(px(50.))
                    .test_id("dismiss")
                    .on_press(move || target.set(None)),
            )
            .child(when(
                move || panel.mounted(),
                move || {
                    panel
                        .layer(view())
                        .test_id("panel")
                        .child(text(move || panel.get().unwrap_or_default()))
                },
            ))
    })
}

#[test]
fn reopening_during_dismissal_keeps_the_layer_unless_motion_is_reduced() {
    for reduced in [false, true] {
        let mut config = EngineConfig::new(Root::of::<Layers>());
        config.clock = Clock::manual(SystemTime::UNIX_EPOCH);
        config.viewport = size(px(480.), px(320.));
        config.environment.os = Os::MacOs;
        config.environment.reduce_motion = reduced;
        let mut app = Headless::start(config).unwrap();
        app.first_render().unwrap();
        app.run_for(Duration::from_secs(1)).unwrap();
        let original = app.screen().id("id:panel").unwrap();
        let retired = Arc::new(AtomicBool::new(false));
        let seen = retired.clone();
        app.observe(move |_, batch| {
            for item in &batch.items {
                if let MountItem::ViewProps { id, props } = item
                    && *id == original
                    && props.pointer_events == PointerEvents::None
                    && props.accessibility.hidden
                {
                    seen.store(true, Ordering::Relaxed);
                }
            }
        });
        app.press("id:swap").unwrap();
        app.run_for(Duration::from_secs(1)).unwrap();
        assert_eq!(retired.load(Ordering::Relaxed), !reduced);
        assert_eq!(app.screen().id("id:panel").unwrap() == original, !reduced);
        assert_eq!(app.screen().count("id:panel >> text:new").unwrap(), 1);
        app.press("id:dismiss").unwrap();
        app.run_for(Duration::from_secs(1)).unwrap();
        assert_eq!(app.screen().count("id:panel").unwrap(), 0);
    }
}
