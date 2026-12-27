//! The app in a real AppKit window, read and driven through
//! `NSAccessibility`, the interface VoiceOver and the AX API read. It opens
//! a window, so it runs only with `HOWL_APPKIT=1`. With `HOWL_SHOTS=<dir>`
//! it also saves the window in each state it reaches as
//! `<dir>/<appearance>-<state>.png`, as the window server composites it,
//! glass included: the screen must be unlocked, and the terminal allowed
//! to record it. `HOWL_APPEARANCE=light|dark|warm` picks the appearance.
//! AppKit runs one app per process, so each flow runs in a process of its
//! own: the first launch, a call, the settings window's pages, the
//! network, the dock, an admin dragging a person onto another channel with the
//! mouse, voice and status, the server's extensions, the popups, replies
//! and recalls, then stickers (`HOWL_APPKIT_FLOW` runs one).
//! The states saved: first, first-muted, inbox-empty (no note yet), welcome (no guide over it), room (the chat
//! closed), chat (presence rows, folded, over the peers' messages),
//! chat-fold (the fold open), watch, watch-full and
//! watch-full-chat (全屏, without and with the chat), watch-chat, on-top (the
//! share's own window, 总在最前 pressed), live (我的直播 open), notice, audio, inbox, away
//! (another server joined in view, the call still 杭州's), back (the dock's
//! call pressed), title and tooltip (the pointer resting on the stage's
//! title, then on the dock's call), away-hover (there on the way back), off (a
//! server never joined in view), retry, lobby, settings-<page>,
//! settings-device-menu (输入设备's menu, with the screen whole),
//! settings-voice-talk (按键说话), settings-voice-lost (the chosen
//! microphone gone), settings-voice-idle (out of voice),
//! settings-profile-picture (an avatar set), settings-profile-servers
//! (在各服务器显示为 open), settings-identity-export (身份文件's export
//! form), drag (Bob held over 游戏开黑), dropped, status (暂离 and
//! 请勿打扰 dots, and games with their pictures), status-menu (the dock's
//! menu, with the screen whole), status-tooltip (a status text and a game on
//! hover), voice-off (离开语音) and person-card (Kai's, with their game and
//! its picture). The extensions flow saves ext-bot (Dice's 机器人 tag in
//! the tree and the chat), then the server settings: ext-list (扩展, Echo
//! waiting over Dice approved), ext-page (Echo's page, waiting),
//! ext-page-active, ext-page-disabled, ext-wants-more (请求新权限) and
//! ext-members (成员's extensions), ext-channels (频道), ext-channel-more (a
//! channel's ⋯, with the screen whole), then ext-remove (移除扩展's
//! question). The popups flow saves popup-large-<what> and
//! popup-small-<what>, the menus over the main window and the settings
//! windows, with a long device name, at the opening size and at the least.
//! The dock flow saves the dock in each of its states: dock-call and
//! dock-here (the pointer on the call in view, which does not light),
//! dock-away and dock-away-lit (the card that adds a server in view),
//! dock-long (a long channel and server), dock-problem (no microphone),
//! dock-down (the link retries), dock-out, dock-out-lit and dock-menu (out
//! of the call), then dock-alone (no server knows a status).
//! The reply flow saves guide (the tour at the gear), reply (quotes,
//! recalled messages and the keys over a message), reply-menu (a message's menu, with the screen whole) and
//! reply-bar (a reply being written). The sticker flow saves
//! sticker-chat (one still, one moving, one small, and a reply to one),
//! sticker-server and sticker-mine (the picker's tabs, with stickers),
//! sticker-mine-empty, then sticker-set and sticker-adding (the server
//! settings page, at rest and while images join).
//! The network flow bends the path to its server, a ping each 10 s, for about
//! three minutes: net-good, net-poor and net-reconnecting (the
//! signals), then 网络 under the title as net-10m, net-tip (two more poor
//! pings, the pointer on one), net-1h and net-slow (one ping of 3 s).

#[cfg(target_os = "macos")]
mod support;

// The real app's icons: SF Symbols in native image views.
#[cfg(target_os = "macos")]
#[path = "../src/mac.rs"]
#[expect(dead_code, reason = "the test starts the app its own way")]
mod mac;

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    if std::env::var("HOWL_APPKIT").as_deref() != Ok("1") {
        println!("skipped: set HOWL_APPKIT=1 to open a window");
        return std::process::ExitCode::SUCCESS;
    }
    if let Ok(flow) = std::env::var("HOWL_APPKIT_FLOW") {
        return macos::run(&flow);
    }
    let mut failed = false;
    for flow in [
        "first",
        "call",
        "settings",
        "network",
        "dock",
        "drag",
        "presence",
        "extensions",
        "popups",
        "reply",
        "stickers",
    ] {
        let ok = std::process::Command::new(std::env::current_exe().unwrap())
            .env("HOWL_APPKIT_FLOW", flow)
            .status()
            .is_ok_and(|s| s.success());
        println!("{flow}: {}", if ok { "ok" } else { "FAILED" });
        failed |= !ok;
    }
    std::process::ExitCode::from(u8::from(failed))
}

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
mod macos {
    use std::fmt::Write;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use howl_desktop::{Config, Host, Invite, app, configure};
    use howl_ui::core::{AudioDevice, AudioEvent, DeviceName, Media};
    use howl_ui::link_chart::LinkChart;
    use howl_ui::live::core;
    use howl_ui::trend::{LinkTrend, Span};
    use nsh_core::prelude::*;
    use nsh_platform_macos::objc2::rc::Retained;
    use nsh_platform_macos::objc2::runtime::AnyObject;
    use nsh_platform_macos::objc2::{MainThreadMarker, Message, sel};
    use nsh_platform_macos::objc2_app_kit::NSObjectNSAccessibility;
    use nsh_platform_macos::objc2_app_kit::{
        NSAccessibility, NSAccessibilityElement, NSApplication, NSApplicationDelegate, NSButton,
        NSCell, NSEvent, NSEventModifierFlags, NSEventType, NSScreen, NSView, NSWindow,
        NSWindowStyleMask,
    };
    use nsh_platform_macos::objc2_foundation::{
        NSNumber, NSObjectProtocol, NSPoint, NSRect, NSString,
    };
    use nsh_platform_macos::{AppOptions, AppSource, Root, run_app};

    use howl_client::Scopes;
    use howl_client::harness::{Extension, face, moving_face};

    use crate::support::path::Path;
    use crate::support::video::FakeVideo;
    use crate::support::{
        Peer, members_only_server_with, named_server, server_with_history, stoppable_server,
    };

    /// The real app's icons, and nothing else of the system.
    const HOST: Host = Host {
        symbols: Some(crate::mac::SYMBOLS),
        ..Host::NONE
    };

    /// 上海's key.
    static SHANGHAI: Mutex<Option<howl_client::ServerKey>> = Mutex::new(None);
    /// What the media says next of its devices.
    static DEVICES: Mutex<Vec<AudioEvent>> = Mutex::new(Vec::new());

    /// Reports the events in `DEVICES`; the calls are silent.
    struct Listed;

    impl Media for Listed {
        fn events(&mut self, report: &mut dyn FnMut(AudioEvent)) {
            for e in std::mem::take(&mut *DEVICES.lock().unwrap()) {
                report(e);
            }
        }
    }

    fn devices(usb: bool) -> Vec<AudioEvent> {
        let device = |uid: &str, name: &str, default| AudioDevice {
            uid: uid.into(),
            name: DeviceName::Given(name.into()),
            default,
            playback: howl_ui::core::AudioPlayback::Unknown,
        };
        let mic = device("mic", "MacBook Pro 麦克风", true);
        let speaker = device("spk", "MacBook Pro 扬声器", true);
        let mut inputs = vec![mic.clone()];
        inputs.extend(usb.then(|| device("usb", "Yeti Stereo Microphone", false)));
        vec![
            AudioEvent::Devices {
                inputs,
                outputs: vec![speaker.clone()],
            },
            AudioEvent::Switched {
                input: mic,
                output: speaker,
            },
        ]
    }

    /// The popups flow's devices: one name short, one long.
    fn long_devices() -> Vec<AudioEvent> {
        let mut events = devices(true);
        let long = AudioDevice {
            uid: "long".into(),
            name: DeviceName::Given(
                "Studio Display Speakers, USB Audio Class 2.0, Front Left and Right (Meeting Room)"
                    .into(),
            ),
            default: false,
            playback: howl_ui::core::AudioPlayback::Unknown,
        };
        if let AudioEvent::Devices { outputs, .. } = &mut events[0] {
            outputs.push(long);
        }
        events
    }

    /// Stops the server, once the room has been checked.
    static STOP: Mutex<Option<tokio::sync::oneshot::Sender<()>>> = Mutex::new(None);
    /// The window's video device, whose picker the check answers.
    static VIDEO: Mutex<Option<FakeVideo>> = Mutex::new(None);
    /// Brings 老陈 into this user's channel, once the room has been shown.
    static LATE: Mutex<Option<Box<dyn FnOnce() + Send>>> = Mutex::new(None);
    /// The network flow's path to its server.
    static PATH: Mutex<Option<Path>> = Mutex::new(None);

    /// One accessibility element as AppKit gives it to assistive apps.
    #[derive(Clone, Debug)]
    struct Element {
        depth: usize,
        role: String,
        label: String,
        value: String,
        id: String,
        /// Where assistive apps say it is, in screen points.
        frame: NSRect,
    }

    fn text(object: Option<Retained<AnyObject>>) -> String {
        let Some(object) = object else {
            return String::new();
        };
        if let Some(s) = object.downcast_ref::<NSString>() {
            return s.to_string();
        }
        if let Some(n) = object.downcast_ref::<NSNumber>() {
            return n.stringValue().to_string();
        }
        String::new()
    }

    /// The main window, once AppKit shows it.
    fn window(mtm: MainThreadMarker) -> Option<Retained<NSWindow>> {
        titled(mtm, "Howl")
    }

    /// The main window, then its visible child windows: each popover shows
    /// in a panel of its own, one of them, as dialogs and tooltips do.
    fn panes(mtm: MainThreadMarker) -> Vec<Retained<NSWindow>> {
        let Some(w) = window(mtm) else {
            return Vec::new();
        };
        let mut all = vec![w.clone()];
        all.extend((w.childWindows().unwrap_or_default().iter()).filter(|c| c.isVisible()));
        all
    }

    fn titled(mtm: MainThreadMarker, title: &str) -> Option<Retained<NSWindow>> {
        NSApplication::sharedApplication(mtm)
            .windows()
            .iter()
            .find(|w| w.isVisible() && w.title().to_string() == title)
    }

    /// Every element under `windows`, in the order AppKit lists them;
    /// objects that are no element are walked through, as VoiceOver does.
    fn elements(windows: Vec<Retained<NSWindow>>) -> Vec<Element> {
        fn visit<T: NSAccessibility + Message>(e: &T, depth: usize, out: &mut Vec<Element>) {
            let element = e.isAccessibilityElement();
            if element {
                out.push(Element {
                    depth,
                    role: e
                        .accessibilityRole()
                        .map(|r| r.to_string())
                        .unwrap_or_default(),
                    label: e
                        .accessibilityLabel()
                        .map(|l| l.to_string())
                        .unwrap_or_default(),
                    value: text(e.accessibilityValue()),
                    id: e
                        .accessibilityIdentifier()
                        .map(|i| i.to_string())
                        .unwrap_or_default(),
                    frame: e.accessibilityFrame(),
                });
            }
            let depth = depth + usize::from(element);
            for child in e.accessibilityChildren().unwrap_or_default().iter() {
                if let Some(v) = child.downcast_ref::<NSView>() {
                    visit(v, depth, out);
                } else if let Some(c) = child.downcast_ref::<NSCell>() {
                    visit(c, depth, out);
                } else if let Some(a) = child.downcast_ref::<NSAccessibilityElement>() {
                    visit(a, depth, out);
                }
            }
        }
        let mut out = Vec::new();
        // The app mounts before AppKit shows the window: until then the
        // tree is empty, and `until` waits.
        for w in windows {
            visit(&*w.contentView().expect("content"), 0, &mut out);
        }
        out
    }

    /// The elements of the main window and its popovers.
    fn tree() -> Vec<Element> {
        elements(panes(MainThreadMarker::new().expect("main thread")))
    }

    /// The first view under `view` whose identifier or label is `id`.
    fn find(view: &NSView, id: &str) -> Option<Retained<NSView>> {
        let is = |s: Option<Retained<NSString>>| s.is_some_and(|s| s.to_string() == id);
        if is(view.accessibilityIdentifier()) || is(view.accessibilityLabel()) {
            return Some(view.retain());
        }
        view.subviews().iter().find_map(|c| find(&c, id))
    }

    /// The role and label of what assistive apps find at the middle of the
    /// view with this identifier.
    fn hit(id: &'static str) -> Option<(String, String)> {
        fn says<T: NSAccessibility + Message>(e: &T) -> (String, String) {
            let role = e.accessibilityRole().map(|r| r.to_string());
            let label = e.accessibilityLabel().map(|l| l.to_string());
            (role.unwrap_or_default(), label.unwrap_or_default())
        }
        let mtm = MainThreadMarker::new().expect("main thread");
        let w = window(mtm)?;
        let root = w.contentView()?;
        let view = find(&root, id)?;
        let f = w.convertRectToScreen(view.convertRect_toView(view.bounds(), None));
        let middle = NSPoint::new(
            f.origin.x + f.size.width / 2.0,
            f.origin.y + f.size.height / 2.0,
        );
        let found = w.accessibilityHitTest(middle)?;
        if let Some(v) = found.downcast_ref::<NSView>() {
            Some(says(v))
        } else if let Some(c) = found.downcast_ref::<NSCell>() {
            Some(says(c))
        } else {
            found.downcast_ref::<NSAccessibilityElement>().map(says)
        }
    }

    /// Presses the element with this identifier or label, in the window
    /// or a popover over it, through `AXPress`.
    fn press(id: &'static str) -> bool {
        anywhere(id).is_some_and(|(_, v)| v.accessibilityPerformPress())
    }

    /// Clicks the middle of the view with this identifier or label, as a
    /// mouse does: AppKit's own hit test picks the view the press goes to.
    /// The window gets the events straight, so the real pointer stays put.
    fn click(id: &'static str) -> bool {
        let mtm = MainThreadMarker::new().expect("main thread");
        click_in(&window(mtm).expect("the window"), id)
    }

    /// [`click`] in window `w`.
    fn click_in(w: &NSWindow, id: &str) -> bool {
        let root = w.contentView().expect("content");
        let Some(view) = find(&root, id) else {
            return false;
        };
        click_on(w, &view);
        true
    }

    /// Clicks the middle of `view`, in window `w`, as [`click`] does.
    fn click_on(w: &NSWindow, view: &NSView) {
        let at = middle_of(view);
        for kind in [NSEventType::LeftMouseDown, NSEventType::LeftMouseUp] {
            w.sendEvent(&mouse_event(kind, at, w.windowNumber()));
        }
    }

    /// The middle of `view`, in its window.
    fn middle_of(view: &NSView) -> NSPoint {
        let f = view.convertRect_toView(view.bounds(), None);
        NSPoint::new(
            f.origin.x + f.size.width / 2.0,
            f.origin.y + f.size.height / 2.0,
        )
    }

    fn mouse_event(kind: NSEventType, at: NSPoint, window: isize) -> Retained<NSEvent> {
        NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            kind,
            at,
            NSEventModifierFlags::empty(),
            0.0,
            window,
            None,
            0,
            1,
            1.0,
        )
        .expect("a mouse event")
    }

    /// The watched share's own window, once AppKit shows it.
    fn share_window(mtm: MainThreadMarker) -> Option<Retained<NSWindow>> {
        NSApplication::sharedApplication(mtm)
            .windows()
            .iter()
            .find(|w| w.isVisible() && w.contentView().and_then(|v| find(&v, "on-top")).is_some())
    }

    /// `NSNormalWindowLevel` and `NSFloatingWindowLevel`.
    const NORMAL: isize = 0;
    const FLOATING: isize = 3;

    /// Waits up to ten seconds for the share's window to show at `level`
    /// with its 总在最前 key's value `value`, as assistive apps read it.
    async fn until_on_top(what: &str, level: isize, value: &'static str) {
        let read = || {
            on_main(|| {
                let w = share_window(MainThreadMarker::new().expect("main thread"))?;
                let key = find(&*w.contentView()?, "on-top")?;
                Some((w.level(), text(key.accessibilityValue())))
            })
        };
        for _ in 0..100 {
            if read().await.is_some_and(|(l, v)| l == level && v == value) {
                return;
            }
            timer(Duration::from_millis(100)).await;
        }
        panic!("{what} never happened: {:?}", read().await);
    }

    /// [`click`] in the share's own window.
    fn click_share(id: &'static str) -> bool {
        let mtm = MainThreadMarker::new().expect("main thread");
        share_window(mtm).is_some_and(|w| click_in(&w, id))
    }

    /// [`press`] in the share's own window: a picture's keys take a click
    /// only for a while after the pointer moved over it.
    fn press_share(id: &'static str) -> bool {
        let mtm = MainThreadMarker::new().expect("main thread");
        share_window(mtm)
            .and_then(|w| find(&*w.contentView()?, id))
            .is_some_and(|v| v.accessibilityPerformPress())
    }

    /// [`press`] on the last view with this identifier: the picture that
    /// covers the main window comes after the page under it, which keeps a
    /// chat key of its own.
    fn press_full(id: &'static str) -> bool {
        fn last(view: &NSView, id: &str) -> Option<Retained<NSView>> {
            let under = view.subviews().iter().filter_map(|c| last(&c, id)).last();
            under.or_else(|| {
                (view.accessibilityIdentifier())
                    .is_some_and(|s| s.to_string() == id)
                    .then(|| view.retain())
            })
        }
        let mtm = MainThreadMarker::new().expect("main thread");
        let root = window(mtm).and_then(|w| w.contentView());
        root.and_then(|r| last(&r, id))
            .is_some_and(|v| v.accessibilityPerformPress())
    }

    /// macOS lets no window into full screen while the screen is locked.
    fn locked() -> bool {
        let out = std::process::Command::new("ioreg")
            .args(["-n", "Root", "-d1", "-a"])
            .output()
            .expect("ioreg");
        String::from_utf8_lossy(&out.stdout).contains("CGSSessionScreenIsLocked")
    }

    /// Waits up to ten seconds for the window `finds` finds to be in the
    /// system's full screen, or out of it.
    async fn until_full(finds: Finds, full: bool) {
        for _ in 0..100 {
            let now = on_main(move || {
                let w = finds(MainThreadMarker::new().unwrap()).expect("the window");
                w.styleMask().contains(NSWindowStyleMask::FullScreen)
            })
            .await;
            if now == full {
                // The system's animation ends a little after the mask.
                timer(Duration::from_millis(1000)).await;
                return;
            }
            timer(Duration::from_millis(100)).await;
        }
        panic!("the window never had full screen {full}");
    }

    /// How far below the content's top edge the view with this identifier
    /// starts, in points.
    fn top_of(id: &'static str) -> Option<f64> {
        let mtm = MainThreadMarker::new().expect("main thread");
        let root = window(mtm).unwrap().contentView().expect("content");
        let view = find(&root, id)?;
        let frame = view.convertRect_toView(view.bounds(), Some(&root));
        Some(if root.isFlipped() {
            frame.origin.y
        } else {
            root.bounds().size.height - frame.origin.y - frame.size.height
        })
    }

    /// Where the view with this identifier is, in screen points.
    fn screen_frame(id: &'static str) -> Option<NSRect> {
        let mtm = MainThreadMarker::new().expect("main thread");
        let w = window(mtm)?;
        let root = w.contentView()?;
        let view = find(&root, id)?;
        Some(w.convertRectToScreen(view.convertRect_toView(view.bounds(), None)))
    }

    /// Moves the real pointer to the middle of `at`, in AppKit's screen
    /// points, as a mouse would, so AppKit tracks it over the view. Quartz
    /// posts the event, through Python's ctypes: this crate's tests hold
    /// no `unsafe`.
    async fn hover(at: NSRect) {
        hover_at(at, 0.5).await;
    }

    /// Moves the real pointer onto `at`, `across` of its width from its
    /// left, at its middle's height. The main thread runs meanwhile, as
    /// under a real mouse: were it held, the window server would send the
    /// moves to the window under a popover the app has not yet let take
    /// the pointer, and the popover's view would never see the pointer rest.
    async fn hover_at(at: NSRect, across: f64) {
        let high = on_main(|| {
            let mtm = MainThreadMarker::new().expect("main thread");
            let screen = NSScreen::screens(mtm).firstObject().expect("a screen");
            screen.frame().size.height
        })
        .await;
        // AppKit counts up from the main screen's bottom; Quartz down
        // from its top.
        let (x, y) = (
            at.origin.x + at.size.width * across,
            high - (at.origin.y + at.size.height / 2.0),
        );
        let script = format!(
            "import ctypes,time\n\
             q=ctypes.cdll.LoadLibrary('/System/Library/Frameworks/ApplicationServices.framework/ApplicationServices')\n\
             class P(ctypes.Structure): _fields_=[('x',ctypes.c_double),('y',ctypes.c_double)]\n\
             q.CGEventCreateMouseEvent.restype=ctypes.c_void_p\n\
             q.CGEventCreateMouseEvent.argtypes=[ctypes.c_void_p,ctypes.c_uint32,P,ctypes.c_uint32]\n\
             q.CGEventPost.argtypes=[ctypes.c_uint32,ctypes.c_void_p]\n\
             for dx in (-4,0):\n\
             \x20e=q.CGEventCreateMouseEvent(None,5,P({x}+dx,{y}),0)\n\
             \x20q.CGEventPost(0,e)\n\
             \x20time.sleep(0.05)\n"
        );
        let moved = std::process::Command::new("python3")
            .args(["-I", "-c", &script])
            .status()
            .is_ok_and(|s| s.success());
        assert!(moved, "the pointer moved");
    }

    fn dump(tree: &[Element]) -> String {
        let mut s = String::new();
        for e in tree {
            let _ = writeln!(
                s,
                "{}{} \"{}\" value={:?} id={:?}",
                "  ".repeat(e.depth),
                e.role,
                e.label,
                e.value,
                e.id
            );
        }
        s
    }

    async fn on_main<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R {
        run_on_main_thread(f).await.expect("ran on the main thread")
    }

    /// Reads the tree until `done` holds, up to 100 times, 100 ms apart.
    async fn until(what: &str, done: impl Fn(&[Element]) -> bool) -> Vec<Element> {
        until_in(tree, what, done).await
    }

    /// Reads the tree `read` gives until `done` holds, up to 100 times,
    /// 100 ms apart.
    async fn until_in(
        read: fn() -> Vec<Element>,
        what: &str,
        done: impl Fn(&[Element]) -> bool,
    ) -> Vec<Element> {
        for _ in 0..100 {
            let t = on_main(read).await;
            if done(&t) {
                return t;
            }
            timer(Duration::from_millis(100)).await;
        }
        let t = on_main(read).await;
        panic!("{what} never happened; the tree:\n{}", dump(&t));
    }

    fn has(t: &[Element], role: &str, label: &str) -> bool {
        t.iter().any(|e| e.role == role && e.label == label)
    }

    /// The value of the first element labelled `label` that has one.
    fn value_of(t: &[Element], label: &str) -> Option<String> {
        (t.iter())
            .find(|e| e.label == label && !e.value.is_empty())
            .map(|e| e.value.clone())
    }

    /// A heading says its text as its value, as AppKit's do.
    fn has_heading(t: &[Element], text: &str) -> bool {
        t.iter().any(|e| e.role == "AXHeading" && e.value == text)
    }

    async fn check() {
        let shown = until("the room", |t| {
            ["大厅", "游戏开黑", "自习室", "闲聊"]
                .iter()
                .all(|c| has(t, "AXButton", c))
                && t.iter().any(|e| e.label == "阿岚，正在说话")
                && t.iter().any(|e| e.label == "Bob，已闭麦")
        })
        .await;
        println!(
            "the tree as AppKit gives it to assistive apps:\n{}",
            dump(&shown)
        );
        // The traffic lights sit in the rail's top inset, over the first
        // server; the call bar and the dock float at the window's foot.
        let tile = on_main(|| top_of("marker"))
            .await
            .expect("the shown server's mark");
        let call = on_main(|| top_of("call")).await.expect("the call bar");
        let own = on_main(|| top_of("own")).await.expect("the dock");
        assert!(
            call > 400.0 && own > 400.0,
            "the call bar at {call} pt and the dock at {own} pt"
        );
        assert!(
            tile >= 52.0,
            "the first server at {tile} pt, under the traffic lights"
        );
        // Assistive apps find this user's name where it is drawn, once the
        // window stops moving: both frames are read at one moment.
        let inside = |o: NSRect, n: NSRect| {
            n.origin.x >= o.origin.x
                && n.origin.y >= o.origin.y
                && n.origin.x + n.size.width <= o.origin.x + o.size.width
                && n.origin.y + n.size.height <= o.origin.y + o.size.height
        };
        let mut frames = None;
        for _ in 0..20 {
            let (own, t) = on_main(|| (screen_frame("own"), tree())).await;
            let name = (t.iter())
                .find(|e| e.role == "AXButton" && e.label == "林舟，在线")
                .map(|e| e.frame);
            frames = own.zip(name);
            if frames.is_some_and(|(o, n)| inside(o, n)) {
                break;
            }
            timer(Duration::from_millis(100)).await;
        }
        let (o, n) = frames.expect("the dock and the name");
        assert!(inside(o, n), "the name at {n:?}, outside its dock at {o:?}");
        // A point on an icon never finds the symbol's own English
        // description ("hang up"): the symbol takes no pointer, so the hit
        // test passes it as it passes the rest of nsh's views.
        for id in ["mic", "leave"] {
            let found = on_main(move || hit(id)).await;
            assert!(
                found.as_ref().is_none_or(|(role, _)| role != "AXImage"),
                "{id}: {found:?}"
            );
        }
        let mic = |t: &[Element]| t.iter().find(|e| e.id == "mic").cloned();
        let before = mic(&shown).expect("the mic button");
        assert_eq!(
            (before.label.as_str(), before.value.as_str()),
            ("闭麦", "0")
        );

        assert!(on_main(|| press("mic")).await, "AXPress on 闭麦");
        let after = until("the mic off", |t| {
            mic(t).is_some_and(|m| m.label == "取消闭麦" && m.value == "1")
        })
        .await;
        println!("after AXPress on 闭麦: {:?}", mic(&after).unwrap());
        assert!(on_main(|| press("mic")).await, "AXPress on 取消闭麦");
        until("the mic on again", |t| {
            mic(t).is_some_and(|m| m.label == "闭麦")
        })
        .await;

        assert!(on_main(|| top_of("people")).await.is_some());
        assert!(on_main(|| top_of("chat-panel")).await.is_none());
        shot("room").await;
        assert!(
            on_main(|| press("chat-toggle")).await,
            "AXPress on 显示聊天"
        );
        until("the chat", |t| has(t, "AXCheckBox", "隐藏聊天")).await;
        // Seven people came or went before the peers' messages: the newest
        // two show under a fold.
        let folds = |t: &[Element], label: &str| {
            (t.iter()).any(|e| e.id == "fold" && e.role == "AXButton" && e.label == label)
        };
        until("the fold", |t| {
            folds(t, "另有 5 人") && t.iter().any(|e| e.value.contains(" 加入语音，"))
        })
        .await;
        shot("chat").await;
        assert!(on_main(|| press("fold")).await, "AXPress on 另有 5 人");
        until("the fold open", |t| folds(t, "收起")).await;
        shot("chat-fold").await;
        assert!(
            on_main(|| press("chat-toggle")).await,
            "AXPress on 隐藏聊天"
        );
        until("the chat closed", |t| has(t, "AXCheckBox", "显示聊天")).await;

        // 小周 shares: his 直播 tag watches him in the main area, until
        // 停止观看.
        assert!(on_main(|| press("live")).await, "AXPress on 直播");
        until("the share", |t| has(t, "AXButton", "停止观看")).await;
        shot("watch").await;
        if locked() {
            println!("NOT RUN: 全屏, the screen is locked");
        } else {
            full_screen().await;
        }
        // In the share's own window, a click on 总在最前 floats the window
        // over other apps' at once and reads as pressed; a second press
        // takes it back.
        assert!(
            on_main(|| press("pop-out")).await,
            "AXPress on 在新窗口中打开"
        );
        until_on_top("the share's own window", NORMAL, "0").await;
        assert!(
            on_main(|| click_share("on-top")).await,
            "a click on 总在最前"
        );
        until_on_top("on top", FLOATING, "1").await;
        shot_of(share_window, "on-top").await;
        // Its own 全屏 works from there too, and it floats again after.
        if !locked() {
            for full in [true, false] {
                assert!(
                    on_main(|| press_share("fullscreen-key")).await,
                    "AXPress on 全屏 in the share's own window"
                );
                until_full(share_window, full).await;
            }
            until_on_top("on top again", FLOATING, "1").await;
        }
        assert!(
            on_main(|| press_share("on-top")).await,
            "AXPress on 总在最前"
        );
        until_on_top("no longer on top", NORMAL, "0").await;
        assert!(
            on_main(|| press_share("pop-in-window")).await,
            "AXPress on 收回"
        );
        until("the share back on the stage", |t| {
            has(t, "AXButton", "停止观看")
        })
        .await;
        assert!(
            on_main(|| press("stop-watching")).await,
            "AXPress on 停止观看"
        );
        until("the watch ended", |t| !has(t, "AXButton", "停止观看")).await;

        // This user shares a window from 共享屏幕's 共享; the key then
        // opens 我的直播.
        // A click on 共享屏幕's middle, its symbol, opens its popover.
        assert!(on_main(|| click("share")).await, "a click on 共享屏幕");
        until("the start popover", |t| has(t, "AXButton", "共享")).await;
        assert!(on_main(|| press("start-share")).await, "AXPress on 共享");
        let video = VIDEO.lock().unwrap().clone().expect("the video");
        until("the picker", |_| video.picking()).await;
        video.answer(Ok(Some(howl_client::ShareSource::Window(8))));
        until("the share", |t| has(t, "AXCheckBox", "我的直播")).await;
        assert!(on_main(|| press("share")).await, "AXPress on 我的直播");
        until("我的直播", |t| has(t, "AXButton", "停止共享")).await;
        shot("live").await;
        assert!(on_main(|| press("stop-share")).await, "AXPress on 停止共享");
        until("the share stopped", |t| has(t, "AXCheckBox", "共享屏幕")).await;

        // 老陈 comes into this user's channel: with the chat closed, a line
        // under the stage's header says so. He names this user, which the
        // bell counts.
        std::thread::spawn(LATE.lock().unwrap().take().expect("老陈"));
        until("the notice", |t| {
            t.iter().any(|e| e.label == "老陈 进入了频道")
        })
        .await;
        shot("notice").await;
        until("the bell's count", |t| {
            t.iter()
                .any(|e| e.id == "bell" && e.label.starts_with("通知，"))
        })
        .await;
        assert!(on_main(|| press("bell")).await, "AXPress on 通知");
        until("the notes", |t| {
            t.iter().any(|e| e.id == "inbox") && t.iter().any(|e| e.id == "read-all")
        })
        .await;
        shot("inbox").await;
        assert!(on_main(|| press("bell")).await, "AXPress on 通知 again");
        until("the notes closed", |t| !t.iter().any(|e| e.id == "inbox")).await;

        // ⌃ opens the audio settings over the call bar.
        assert!(on_main(|| click("audio")).await, "a click on 音频设置");
        until("the audio settings", |t| has(t, "AXCheckBox", "降噪")).await;
        shot("audio").await;
        assert!(
            on_main(|| press("audio")).await,
            "AXPress on 音频设置 again"
        );
        until("the audio settings closed", |t| {
            !has(t, "AXCheckBox", "降噪")
        })
        .await;

        // The window shows 上海, joined: its room with 加入, and no call
        // bar; the call and the dock's own stay 杭州's.
        assert!(on_main(|| press("上海")).await, "AXPress on 上海");
        until("上海's room beside 杭州's call", |t| {
            has(t, "AXButton", "加入")
                && !t.iter().any(|e| e.id == "call")
                && t.iter().any(|e| e.label.starts_with("Mia"))
                && t.iter()
                    .any(|e| e.id == "dock-call" && e.label == "大厅，杭州")
        })
        .await;
        shot("away").await;
        if std::env::var("HOWL_SHOTS").is_ok() {
            rest_on("dock-call", "away-hover").await;
        }
        // The dock's call goes back to it.
        assert!(on_main(|| click("dock-call")).await, "a click on the call");
        until("杭州's call again", |t| {
            has(t, "AXButton", "离开语音") && t.iter().any(|e| e.label.starts_with("阿岚"))
        })
        .await;
        shot("back").await;
        settings_menu().await;
        // Only while saving shots, as these move the real pointer.
        if std::env::var("HOWL_SHOTS").is_ok() {
            rest_on("stage-title", "title").await;
            rest_on("dock-call", "tooltip").await;
        }

        // The window shows the server never joined, off, which goes by its
        // host; the call stays in 杭州.
        assert!(
            on_main(|| press("127.0.0.1")).await,
            "AXPress on the off server"
        );
        until("the off server's card beside 杭州's call", |t| {
            has(t, "AXButton", "加入") && t.iter().any(|e| e.label.contains("大厅，杭州"))
        })
        .await;
        shot("off").await;
        assert!(on_main(|| press("杭州")).await, "AXPress on 杭州");
        // The page that fades out has a chat key too, which does nothing.
        until("杭州's room alone", |t| {
            has(t, "AXButton", "大厅") && t.iter().filter(|e| e.id == "chat-toggle").count() == 1
        })
        .await;

        // The link drops: the strip over the call bar says so and retries;
        // the chat stays where it was, dimmed.
        assert!(
            on_main(|| press("chat-toggle")).await,
            "AXPress on 显示聊天"
        );
        until("the chat", |t| has(t, "AXCheckBox", "隐藏聊天")).await;
        let chat = on_main(|| top_of("message")).await.expect("the field");
        drop(STOP.lock().unwrap().take());
        until("the retry", |t| {
            t.iter()
                .any(|e| e.id == "retry" && e.value.starts_with("正在重连"))
        })
        .await;
        assert_eq!(on_main(|| top_of("message")).await, Some(chat));
        shot("retry").await;

        assert!(on_main(|| press("leave")).await, "AXPress on 离开");
        until("this user's card", |t| has(t, "AXButton", "加入")).await;
        assert!(on_main(|| top_of("call")).await.is_none(), "no call bar");
        shot("lobby").await;
        println!("ok");
        std::process::exit(0);
    }

    /// Rests the real pointer on `id` until its tooltip shows, saved as
    /// `state`. A test binary is not the active app, and without that no
    /// bubble showed under the pointer.
    async fn rest_on(id: &'static str, state: &str) {
        on_main(|| {
            let mtm = MainThreadMarker::new().expect("main thread");
            NSApplication::sharedApplication(mtm).activate();
        })
        .await;
        let at = on_main(move || screen_frame(id)).await.expect(id);
        hover(at).await;
        for _ in 0..100 {
            if on_main(move || tooltip_at(at)).await {
                return shot(state).await;
            }
            timer(Duration::from_millis(100)).await;
        }
        panic!("no tooltip on {id}");
    }

    /// Whether a tooltip shows at `at`, by its panel over the main window:
    /// macOS gives a tooltip's words to no reader. The panel lets the
    /// pointer through, and NSH keeps it for a moment, empty, once the
    /// tooltip closed.
    fn tooltip_at(at: NSRect) -> bool {
        let mtm = MainThreadMarker::new().expect("main thread");
        let middle = at.origin.x + at.size.width / 2.0;
        panes(mtm).iter().skip(1).any(|w| {
            let over = w.frame();
            let near = (over.origin.x..over.origin.x + over.size.width).contains(&middle)
                && over.origin.y < at.origin.y + at.size.height
                && over.origin.y + over.size.height > at.origin.y;
            let filled = w.contentView().is_some_and(|v| !v.subviews().is_empty());
            near && filled && w.ignoresMouseEvents()
        })
    }

    /// Moves the real pointer off the dock, while saving shots.
    async fn rest_off() {
        if std::env::var("HOWL_SHOTS").is_ok() {
            let at = on_main(|| screen_frame("stage")).await.expect("the stage");
            hover(at).await;
            timer(Duration::from_millis(400)).await;
        }
    }

    /// ⌘, as a keyboard sends it: the app menu's 设置… opens the settings.
    async fn settings_menu() {
        on_main(|| {
            let mtm = MainThreadMarker::new().expect("main thread");
            let app = NSApplication::sharedApplication(mtm);
            let menu = app.mainMenu().and_then(|m| m.itemAtIndex(0)?.submenu());
            let menu = menu.expect("the app menu");
            let titles: Vec<_> = menu
                .itemArray()
                .iter()
                .map(|i| i.title().to_string())
                .collect();
            println!("the app menu: {titles:?}");
            let settings = titles.iter().position(|t| t == "设置…");
            let settings = menu.itemAtIndex(settings.expect("设置…") as isize);
            assert_eq!(settings.unwrap().keyEquivalent().to_string(), ",");
            let w = window(mtm).expect("the window");
            let comma = NSString::from_str(",");
            let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
                NSEventType::KeyDown,
                NSPoint::ZERO,
                NSEventModifierFlags::Command,
                0.0,
                w.windowNumber(),
                None,
                &comma,
                &comma,
                false,
                43,
            );
            app.sendEvent(&event.expect("a key event"));
        })
        .await;
        for _ in 0..100 {
            let closed = on_main(|| {
                let shown = settings_window(MainThreadMarker::new().expect("main thread"));
                shown.map(|w| w.performClose(None)).is_some()
            });
            if closed.await {
                return;
            }
            timer(Duration::from_millis(100)).await;
        }
        panic!("⌘, opened no settings");
    }

    /// A way to find one of the app's windows.
    type Finds = fn(MainThreadMarker) -> Option<Retained<NSWindow>>;

    /// 全屏 takes the window into the system's full screen, with the chat
    /// beside the picture, and back. Paused, the bar stays in view.
    async fn full_screen() {
        assert!(on_main(|| press("play-pause")).await, "AXPress on 暂停");
        assert!(on_main(|| press("fullscreen-key")).await, "AXPress on 全屏");
        until_full(window, true).await;
        shot("watch-full").await;
        assert!(
            on_main(|| press_full("chat-toggle")).await,
            "AXPress on 显示聊天 in 全屏"
        );
        until("the chat beside it", |t| {
            t.iter().any(|e| e.id == "chat-panel")
        })
        .await;
        shot("watch-full-chat").await;
        assert!(
            on_main(|| press_full("fullscreen-key")).await,
            "AXPress on 退出全屏"
        );
        until_full(window, false).await;
        until("the chat on the stage", |t| {
            has(t, "AXCheckBox", "隐藏聊天")
        })
        .await;
        shot("watch-chat").await;
        assert!(
            on_main(|| press("chat-toggle")).await,
            "AXPress on 隐藏聊天"
        );
        until("the chat closed again", |t| {
            has(t, "AXCheckBox", "显示聊天")
        })
        .await;
        assert!(on_main(|| press("play-pause")).await, "AXPress on 播放");
    }

    /// Saves the window as `<HOWL_SHOTS>/<appearance>-<state>.png`.
    async fn shot(state: &str) {
        shot_of(window, state).await;
    }

    /// Saves the window `finds` finds as
    /// `<HOWL_SHOTS>/<appearance>-<state>.png`.
    async fn shot_of(finds: Finds, state: &str) {
        let Ok(dir) = std::env::var("HOWL_SHOTS") else {
            return;
        };
        // Let the speaking rings and the chat settle before drawing.
        timer(Duration::from_millis(500)).await;
        let name = std::env::var("HOWL_APPEARANCE").unwrap_or_else(|_| "system".into());
        let path = format!("{dir}/{name}-{state}");
        let number = on_main(move || {
            finds(MainThreadMarker::new().unwrap())
                .unwrap()
                .windowNumber()
        })
        .await;
        let saved = std::process::Command::new("screencapture")
            .args(["-x", "-o", &format!("-l{number}"), &format!("{path}.png")])
            .status()
            .is_ok_and(|s| s.success());
        if saved {
            return;
        }
        // The window server shows nothing while the screen is locked: the
        // views draw themselves instead, without what only the window
        // server composites, as glass and the window's frame.
        let tiff = on_main(move || cached(finds)).await;
        let tiff = tiff.unwrap_or_else(|| panic!("no picture of {path}"));
        std::fs::write(format!("{path}-drawn.tiff"), tiff).unwrap();
    }

    /// The window's content as its views draw it, as TIFF bytes.
    fn cached(finds: Finds) -> Option<Vec<u8>> {
        use nsh_platform_macos::objc2_app_kit::NSBitmapImageRep;
        let w = finds(MainThreadMarker::new().unwrap())?;
        let view = w.contentView()?;
        let bounds = view.bounds();
        let rep: Retained<NSBitmapImageRep> = view.bitmapImageRepForCachingDisplayInRect(bounds)?;
        view.cacheDisplayInRect_toBitmapImageRep(bounds, &rep);
        rep.TIFFRepresentation().map(|data| data.to_vec())
    }

    /// The settings window, each page in turn, opened from the dock's
    /// gear.
    #[component]
    fn Settings() -> impl IntoElement {
        spawn(async {
            until("the room", |t| has(t, "AXButton", "离开语音")).await;
            assert!(on_main(|| press("settings")).await, "AXPress on 设置");
            let page = async |label: &'static str, state: &str| {
                press_in(settings_window, label).await;
                shot_of(settings_window, state).await;
            };
            press_in(settings_window, "语音").await;
            until_in(settings_elements, "both devices", |t| {
                value_of(t, "输入设备").as_deref() == Some("跟随系统（MacBook Pro 麦克风）")
                    && value_of(t, "输出设备").is_some()
            })
            .await;
            shot_of(settings_window, "settings-voice").await;
            menu_shot("settings-device-menu", async || {
                press_in(settings_window, "input-device").await;
            })
            .await;

            core(|c| c.set_transmit(howl_ui::core::Transmit::Key)).expect("the core");
            until_in(settings_elements, "按键说话", |t| {
                has(t, "AXButton", "说话按键")
            })
            .await;
            shot_of(settings_window, "settings-voice-talk").await;
            core(|c| c.set_transmit(howl_ui::core::Transmit::Voice)).expect("the core");

            core(|c| c.set_input_device(Some("usb".into()))).expect("the core");
            until_in(settings_elements, "the USB microphone", |t| {
                value_of(t, "输入设备").as_deref() == Some("Yeti Stereo Microphone")
            })
            .await;
            DEVICES.lock().unwrap().extend(devices(false));
            until_in(settings_elements, "the microphone that runs", |t| {
                value_of(t, "输入设备").as_deref() == Some("MacBook Pro 麦克风")
            })
            .await;
            shot_of(settings_window, "settings-voice-lost").await;
            core(|c| c.set_input_device(None)).expect("the core");

            page("通知", "settings-notify").await;
            page("外观", "settings-look").await;
            page("通用", "settings-general").await;
            page("个人资料", "settings-profile").await;
            let picture = crate::support::pictures::png(256, 256);
            core(|c| c.set_avatar(None, Some(picture))).expect("the core");
            until_in(settings_elements, "移除头像", |t| {
                has(t, "AXButton", howl_ui::strings::REMOVE_AVATAR.get())
            })
            .await;
            shot_of(settings_window, "settings-profile-picture").await;
            press_in(settings_window, "server-names").await;
            until_in(settings_elements, "the servers' names", |t| {
                has(t, "AXTextField", "杭州的名字")
            })
            .await;
            shot_of(settings_window, "settings-profile-servers").await;
            press_in(settings_window, "server-names").await;
            press_in(settings_window, howl_ui::strings::EXPORT_IDENTITY.get()).await;
            until_in(settings_elements, "the export form", |t| {
                t.iter()
                    .any(|e| e.label == howl_ui::strings::PASSPHRASE_AGAIN.get())
            })
            .await;
            shot_of(settings_window, "settings-identity-export").await;

            assert!(on_main(|| press("leave")).await, "AXPress on 离开语音");
            until("out of voice", |t| has_heading(t, "不在语音")).await;
            // Voice on any server takes the microphone from 试音.
            let shanghai = SHANGHAI.lock().unwrap().expect("上海");
            core(|c| c.leave_voice(shanghai)).expect("the core");
            press_in(settings_window, "语音").await;
            // The page opens the devices again for its meter.
            DEVICES.lock().unwrap().extend(devices(true));
            until_in(settings_elements, "试音", |t| has(t, "AXButton", "试音")).await;
            shot_of(settings_window, "settings-voice-idle").await;
            println!("ok");
            std::process::exit(0);
        });
        app()
    }

    fn settings_window(mtm: MainThreadMarker) -> Option<Retained<NSWindow>> {
        titled(mtm, howl_ui::strings::SETTINGS.get())
    }

    fn settings_elements() -> Vec<Element> {
        let mtm = MainThreadMarker::new().expect("main thread");
        elements(settings_window(mtm).into_iter().collect())
    }

    /// Presses, through `AXPress`, the view with this identifier or label
    /// in the window `finds` finds, once it shows.
    async fn press_in(finds: Finds, id: &'static str) {
        for _ in 0..100 {
            let pressed = on_main(move || {
                let w = finds(MainThreadMarker::new().expect("main thread"))?;
                let view = find(&*w.contentView()?, id)?;
                Some(view.accessibilityPerformPress())
            })
            .await;
            if let Some(done) = pressed {
                assert!(done, "AXPress on {id}");
                return;
            }
            timer(Duration::from_millis(100)).await;
        }
        panic!("{id} never showed");
    }

    /// The window that holds the app's own open menu.
    fn drawn_menu() -> Option<Retained<NSWindow>> {
        let mtm = MainThreadMarker::new().expect("main thread");
        NSApplication::sharedApplication(mtm)
            .windows()
            .iter()
            .find(|w| w.isVisible() && w.contentView().is_some_and(|v| find(&v, "menu").is_some()))
    }

    /// The open menu's panel could go past the window, as far as the screen
    /// has room; the menu does not.
    fn menu_is_in_its_window() {
        let panel = drawn_menu().expect("the menu");
        let view = find(&panel.contentView().expect("content"), "menu").expect("the menu");
        let menu = panel.convertRectToScreen(view.convertRect_toView(view.bounds(), None));
        let around = panel.parentWindow().expect("its window").frame();
        println!("menu {menu:?} in {around:?}");
        let far = |v: f64| v >= f64::from(howl_ui::theme::POPUP_MARGIN) - 0.5;
        assert!(
            far(menu.origin.x - around.origin.x)
                && far(menu.origin.y - around.origin.y)
                && far((around.origin.x + around.size.width) - (menu.origin.x + menu.size.width))
                && far((around.origin.y + around.size.height) - (menu.origin.y + menu.size.height)),
            "{menu:?} in {around:?}"
        );
    }

    /// Waits up to ten seconds for the app's own menu to show, or to go.
    async fn until_menu(shows: bool) {
        for _ in 0..100 {
            if on_main(|| drawn_menu().is_some()).await == shows {
                return;
            }
            timer(Duration::from_millis(100)).await;
        }
        panic!("the menu shows: {}", !shows);
    }

    /// Saves the screen whole while the app's own menu `open` opens
    /// shows, then closes it with Esc.
    async fn menu_shot(state: &str, open: impl AsyncFnOnce()) {
        let Ok(dir) = std::env::var("HOWL_SHOTS") else {
            return;
        };
        if locked() {
            println!("no {state}: the screen is locked, so no key closes a menu");
            return;
        }
        on_main(|| {
            let mtm = MainThreadMarker::new().expect("main thread");
            NSApplication::sharedApplication(mtm).activate();
        })
        .await;
        open().await;
        until_menu(true).await;
        // The menu fades in.
        timer(Duration::from_millis(400)).await;
        on_main(menu_is_in_its_window).await;
        let name = std::env::var("HOWL_APPEARANCE").unwrap_or_else(|_| "system".into());
        let saved = std::process::Command::new("screencapture")
            .args(["-x", &format!("{dir}/{name}-{state}.png")])
            .status();
        assert!(saved.is_ok_and(|s| s.success()), "the menu, saved");
        key_press(53);
        until_menu(false).await;
    }

    /// [`menu_shot`] of a system menu, which holds the main thread: another
    /// thread saves the screen and closes the menu, while the app's thread,
    /// which opens it, runs on.
    async fn system_menu_shot(state: &str, open: impl AsyncFnOnce()) {
        let Ok(dir) = std::env::var("HOWL_SHOTS") else {
            return;
        };
        if locked() {
            println!("no {state}: the screen is locked, so no key closes a menu");
            return;
        }
        on_main(|| {
            let mtm = MainThreadMarker::new().expect("main thread");
            NSApplication::sharedApplication(mtm).activate();
        })
        .await;
        let name = std::env::var("HOWL_APPEARANCE").unwrap_or_else(|_| "system".into());
        let path = format!("{dir}/{name}-{state}.png");
        let closer = std::thread::spawn(move || {
            let shown = (0..50).any(|_| {
                std::thread::sleep(Duration::from_millis(100));
                menu_shown()
            });
            // The menu fades in.
            std::thread::sleep(Duration::from_millis(400));
            let saved = std::process::Command::new("screencapture")
                .args(["-x", &path])
                .status()
                .is_ok_and(|s| s.success());
            key_press(53);
            (shown, saved)
        });
        open().await;
        while !closer.is_finished() {
            timer(Duration::from_millis(100)).await;
        }
        assert_eq!(closer.join().unwrap(), (true, true), "the menu, saved");
    }

    /// What the path does next: how late it answers and how much voice it
    /// loses, or that it cuts the link.
    fn bend(f: impl FnOnce(&Path)) {
        f(PATH.lock().unwrap().as_ref().expect("the path"));
    }

    /// The view with this identifier or label in the window or a popover
    /// over it, with its window.
    fn anywhere(id: &'static str) -> Option<(Retained<NSWindow>, Retained<NSView>)> {
        let mtm = MainThreadMarker::new().expect("main thread");
        panes(mtm).into_iter().find_map(|w| {
            let view = find(&*w.contentView()?, id)?;
            Some((w, view))
        })
    }

    /// Reads the window and its popovers until the view `id` shows, for up
    /// to ten seconds.
    async fn until_shown(id: &'static str) {
        for _ in 0..100 {
            if on_main(move || anywhere(id).is_some()).await {
                return;
            }
            timer(Duration::from_millis(100)).await;
        }
        panic!("{id} never showed");
    }

    /// The texts of `view` and the views in it, each once, in order.
    fn texts_in(view: &NSView, out: &mut Vec<String>) {
        let label = view.accessibilityLabel().map(|l| l.to_string());
        for t in [label.unwrap_or_default(), text(view.accessibilityValue())] {
            if !t.is_empty() && !out.contains(&t) {
                out.push(t);
            }
        }
        for child in view.subviews().iter() {
            texts_in(&child, out);
        }
    }

    /// The latency the dock's call says.
    fn latency(t: &[Element]) -> Option<u32> {
        let e = t.iter().find(|e| e.id == "dock-call")?;
        let (ms, _) = e.value.strip_prefix("延迟 ")?.split_once(" ms")?;
        ms.parse().ok()
    }

    /// Answers `ms` late, losing one in `lose` voice packets, until the
    /// next ping says so: up to 30 s, as a ping goes out each 10 s. One
    /// `ms` differs from the one before by 6 or more, so the last ping's
    /// round trip, a few ms over its delay, never passes for the next.
    async fn ping_at(ms: u64, lose: u64) {
        let wanted = ms as u32..ms as u32 + 6;
        let before = latency(&on_main(tree).await);
        assert!(
            !before.is_some_and(|ms| wanted.contains(&ms)),
            "{before:?} before {ms} is no new ping"
        );
        bend(|p| {
            p.delay(Duration::from_millis(ms));
            p.lose_one_in(lose);
        });
        for _ in 0..300 {
            let t = on_main(tree).await;
            if latency(&t).is_some_and(|ms| wanted.contains(&ms)) {
                return;
            }
            timer(Duration::from_millis(100)).await;
        }
        panic!(
            "no ping came {ms} ms late; the tree:\n{}",
            dump(&on_main(tree).await)
        );
    }

    async fn net_check() {
        until("the call", |t| has(t, "AXButton", "离开语音")).await;
        for (ms, lose) in [
            (28, 0),
            (34, 40),
            (26, 0),
            (32, 0),
            (45, 25),
            (38, 0),
            (29, 0),
        ] {
            ping_at(ms, lose).await;
        }
        shot("net-good").await;
        for (ms, lose) in [(190, 12), (240, 9)] {
            ping_at(ms, lose).await;
        }
        shot("net-poor").await;
        bend(Path::cut);
        until("the link down", |t| {
            t.iter()
                .any(|e| e.id == "dock-call" && e.value == "正在重连")
        })
        .await;
        shot("net-reconnecting").await;
        // Two pings' time down: the chart's gap.
        timer(Duration::from_secs(20)).await;
        bend(|p| {
            p.delay(Duration::from_millis(30));
            p.mend();
        });
        assert!(on_main(|| press("retry")).await, "AXPress on 立即重试");
        for (ms, lose) in [(30, 0), (38, 50), (31, 0)] {
            ping_at(ms, lose).await;
        }
        // A click, as a mouse opens it: AXPress would put the keyboard's
        // ring on the panel's first stop.
        assert!(
            on_main(|| click("stage-title")).await,
            "a click on the title"
        );
        until_shown("network").await;
        let size = on_main(|| anywhere("network").map(|(_, v)| v.frame().size)).await;
        let size = size.expect("the panel");
        println!("the network panel: {} × {} pt", size.width, size.height);
        shot("net-10m").await;
        if std::env::var("HOWL_SHOTS").is_ok() {
            // Two poor pings in a row, as the panel's chip says: the
            // newest point sits in the last slot until half a step after
            // it came, then one slot left, so the slot before the last
            // always holds one of the two, and the path keeps each next
            // ping as slow. The tip hides from VoiceOver, as the chart's
            // own label speaks, so the chip is what tells a poor point.
            for (ms, lose) in [(190, 12), (240, 9)] {
                ping_at(ms, lose).await;
            }
            let poor = || async {
                let grade = on_main(|| {
                    let mut out = Vec::new();
                    if let Some((_, chip)) = anywhere("network-grade") {
                        texts_in(&chip, &mut out);
                    }
                    out
                });
                let grade = grade.await;
                assert!(grade.iter().any(|t| t == "较差"), "the chip: {grade:?}");
            };
            poor().await;
            // The canvas, its first view: it runs on past the view's
            // right into the halo's room.
            let at = on_main(|| {
                let (w, chart) = anywhere("network-chart")?;
                let canvas = chart.subviews().firstObject()?;
                Some(w.convertRectToScreen(canvas.convertRect_toView(canvas.bounds(), None)))
            })
            .await
            .expect("the chart");
            on_main(|| {
                let mtm = MainThreadMarker::new().expect("main thread");
                NSApplication::sharedApplication(mtm).activate();
            })
            .await;
            // The pointer rests on the slot's middle, as the chart lays
            // its slots out at the canvas's width.
            let chart = LinkChart::of(
                &LinkTrend::of(&[], Span::TenMinutes, 0),
                at.size.width as f32,
                howl_ui::theme::NET_CHART,
            );
            let x = f64::from(chart.hover(howl_ui::trend::POINTS - 2).x);
            hover_at(at, x / at.size.width).await;
            until_shown("network-tip").await;
            shot("net-tip").await;
            poor().await;
        }
        let pressed =
            on_main(|| anywhere("1 小时").is_some_and(|(_, v)| v.accessibilityPerformPress()));
        assert!(pressed.await, "AXPress on 1 小时");
        for _ in 0..100 {
            let checked = on_main(|| {
                anywhere("1 小时").is_some_and(|(_, v)| text(v.accessibilityValue()) == "1")
            });
            if checked.await {
                break;
            }
            timer(Duration::from_millis(100)).await;
        }
        shot("net-1h").await;
        // One ping of 3 s, as when TCP sends it again: the scale stops at
        // 1000 ms and the grid stays apart.
        let pressed =
            on_main(|| anywhere("10 分钟").is_some_and(|(_, v)| v.accessibilityPerformPress()));
        assert!(pressed.await, "AXPress on 10 分钟");
        ping_at(3000, 0).await;
        shot("net-slow").await;
        println!("ok");
        std::process::exit(0);
    }

    #[component]
    fn Network() -> impl IntoElement {
        spawn(net_check());
        app()
    }

    /// The dock flow's server.
    static HANGZHOU: Mutex<Option<howl_client::ServerKey>> = Mutex::new(None);

    async fn dock_check() {
        let key = HANGZHOU.lock().unwrap().expect("the server");
        let call = |t: &[Element]| t.iter().find(|e| e.id == "dock-call").cloned();
        let hovers = std::env::var("HOWL_SHOTS").is_ok();
        // The server has no name yet, so its address stands for one.
        until("the call", |t| call(t).is_some()).await;
        core(|c| c.rename_server(key, "杭州").is_ok()).expect("the core");
        until("the call and its latency", |t| {
            call(t).is_some_and(|c| c.label == "大厅，杭州" && c.value.starts_with("延迟 "))
        })
        .await;
        rest_off().await;
        shot("dock-call").await;
        if hovers {
            rest_on("dock-call", "dock-here").await;
        }

        // A click on the call in view leaves the message being written alone.
        assert!(on_main(|| press("chat-toggle")).await);
        until("the chat", |t| has(t, "AXCheckBox", "隐藏聊天")).await;
        until_shown("message").await;
        assert!(on_main(edit_message).await);
        on_main(|| type_key("1", 18)).await;
        until("the draft", |t| {
            value_of(t, "发消息").as_deref() == Some("1")
        })
        .await;
        on_main(|| click_through_queue("dock-call")).await;
        timer(Duration::from_millis(300)).await;
        on_main(|| type_key("2", 19)).await;
        until("the draft going on", |t| {
            value_of(t, "发消息").as_deref() == Some("12")
        })
        .await;
        assert!(on_main(|| press("chat-toggle")).await);
        until("the chat closed", |t| has(t, "AXCheckBox", "显示聊天")).await;

        // Away from the call its text leads back.
        assert!(on_main(|| press("add")).await, "AXPress on 添加服务器");
        until("the card", |t| has(t, "AXButton", "加入")).await;
        rest_off().await;
        shot("dock-away").await;
        if hovers {
            rest_on("dock-call", "dock-away-lit").await;
        }
        assert!(on_main(|| click("dock-call")).await, "a click on the call");
        until("the call again", |t| t.iter().any(|e| e.id == "call")).await;

        // Long names, then the short ones again.
        let name = |channel: &'static str, server: &'static str| async move {
            let hall = howl_ui::core::ChannelId(1);
            core(|c| c.rename_channel(key, hall, channel).is_ok()).expect("the core");
            core(|c| c.rename_server(key, server).is_ok()).expect("the core");
            let label = format!("{channel}，{server}");
            until("the names", |t| call(t).is_some_and(|c| c.label == label)).await;
        };
        name(
            "周末下午一起打游戏聊天的大频道",
            "杭州老朋友们的私人语音服务器",
        )
        .await;
        rest_off().await;
        shot("dock-long").await;
        name("大厅", "杭州").await;

        // No microphone.
        let failed = howl_ui::core::AudioError::NoDevice(howl_ui::core::AudioDirection::Input);
        DEVICES.lock().unwrap().push(AudioEvent::Failed(failed));
        let why = howl_ui::strings::AUDIO_NO_INPUT.get();
        let label = format!("大厅，{why}");
        until("no microphone", |t| {
            call(t).is_some_and(|c| c.label == label)
        })
        .await;
        shot("dock-problem").await;
        DEVICES.lock().unwrap().extend(devices(true));
        until("the microphone", |t| {
            call(t).is_some_and(|c| c.label == "大厅，杭州")
        })
        .await;

        // The link down, counting to its next try.
        bend(Path::cut);
        for _ in 0..400 {
            let t = on_main(tree).await;
            if call(&t).is_some_and(|c| c.label.starts_with("大厅，正在重连，")) {
                break;
            }
            timer(Duration::from_millis(100)).await;
        }
        until("the retry's time", |t| {
            call(t).is_some_and(|c| c.label.starts_with("大厅，正在重连，"))
        })
        .await;
        shot("dock-down").await;
        bend(Path::mend);
        assert!(on_main(|| press("retry")).await, "AXPress on 立即重试");
        until("the link", |t| {
            call(t).is_some_and(|c| c.label == "大厅，杭州")
        })
        .await;

        // Out of the call: this user, one button with the avatar.
        assert!(on_main(|| press("leave")).await, "AXPress on 离开语音");
        until("this user", |t| {
            call(t).is_none() && has(t, "AXButton", "林舟，在线")
        })
        .await;
        for part in ["dock-avatar", "me-name"] {
            let found = on_main(move || hit(part)).await;
            let button = ("AXButton".to_owned(), "林舟，在线".to_owned());
            assert_eq!(found, Some(button), "{part}");
        }
        rest_off().await;
        shot("dock-out").await;
        if hovers {
            rest_on("me-name", "dock-out-lit").await;
        }
        menu_shot("dock-menu", async || {
            assert!(on_main(|| click("me-name")).await, "a click on the name");
        })
        .await;
        assert!(on_main(|| click("server")).await, "a click on 杭州");
        until_shown("断开连接").await;
        assert!(on_main(|| press("断开连接")).await, "AXPress on 断开连接");
        until("no server", |t| has(t, "AXButton", "林舟，个人资料")).await;
        rest_off().await;
        shot("dock-alone").await;
        println!("ok");
        std::process::exit(0);
    }

    #[component]
    fn Dock() -> impl IntoElement {
        spawn(dock_check());
        app()
    }

    /// The leftmost button labelled `label`, in screen points: a row of
    /// the tree, not a card on the stage.
    fn row(t: &[Element], label: &str) -> Option<NSRect> {
        (t.iter())
            .filter(|e| e.role == "AXButton" && e.label == label)
            .min_by(|a, b| a.frame.origin.x.total_cmp(&b.frame.origin.x))
            .map(|e| e.frame)
    }

    /// Sends the window the left button's events of `kind` at the middle
    /// of each of `at`, in screen points, as a mouse does. Each has a
    /// later time: the app ignores a move at the time of the last.
    fn mouse(kind: NSEventType, at: &[NSRect]) {
        use std::sync::atomic::{AtomicU32, Ordering};
        static EVENTS: AtomicU32 = AtomicU32::new(0);
        let mtm = MainThreadMarker::new().expect("main thread");
        let w = window(mtm).expect("the window");
        for r in at {
            let f = w.convertRectFromScreen(*r);
            let middle = NSPoint::new(
                f.origin.x + f.size.width / 2.0,
                f.origin.y + f.size.height / 2.0,
            );
            let n = EVENTS.fetch_add(1, Ordering::Relaxed);
            let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
                kind,
                middle,
                NSEventModifierFlags::empty(),
                1.0 + f64::from(n) * 0.016,
                w.windowNumber(),
                None,
                0,
                1,
                1.0,
            )
            .expect("a mouse event");
            w.sendEvent(&event);
        }
    }

    /// An admin drags Bob from his row in the tree onto 游戏开黑 with the
    /// mouse: the chip follows the pointer over the channel, and Bob lands
    /// there once the button lifts.
    #[component]
    fn Drag() -> impl IntoElement {
        spawn(async {
            until("Bob in the tree", |t| {
                row(t, "Bob").is_some() && row(t, "游戏开黑").is_some()
            })
            .await;
            // The first launch's guide dims the window: it goes first.
            if on_main(|| press("跳过引导")).await {
                until("the guide gone", |t| !has(t, "AXButton", "跳过引导")).await;
            }
            let t = on_main(tree).await;
            let (from, to) = (row(&t, "Bob").unwrap(), row(&t, "游戏开黑").unwrap());
            let path: Vec<NSRect> = (1..=12)
                .map(|i| {
                    let k = f64::from(i) / 12.0;
                    let mut r = from;
                    r.origin.x += (to.origin.x - from.origin.x) * k;
                    r.origin.y += (to.origin.y - from.origin.y) * k;
                    r
                })
                .collect();
            on_main(move || {
                mouse(NSEventType::LeftMouseDown, &[from]);
                mouse(NSEventType::LeftMouseDragged, &path);
            })
            .await;
            shot("drag").await;
            on_main(move || mouse(NSEventType::LeftMouseUp, &[to])).await;
            // Screen points count up: a lower row has a smaller y.
            until("Bob in 游戏开黑", |t| {
                let y = |l: &str| row(t, l).map(|r| r.origin.y);
                match (y("游戏开黑"), y("Bob"), y("自习室")) {
                    (Some(c), Some(b), Some(n)) => c > b && b > n,
                    _ => false,
                }
            })
            .await;
            shot("dropped").await;
            println!("ok");
            std::process::exit(0);
        });
        app()
    }

    /// Voice apart from being online, and the status: the peers' dots and
    /// text, this user's own, 离开语音 and 加入语音.
    #[component]
    fn Presence() -> impl IntoElement {
        spawn(voice_and_status());
        app()
    }

    async fn voice_and_status() {
        until("the room with the peers' status", |t| {
            has(t, "AXButton", "离开语音")
                && value_of(t, "Bob，已闭麦").as_deref() == Some("暂离")
                && value_of(t, "Kai").as_deref()
                    == Some("请勿打扰 · 开会 · 正在玩 Warhammer 40,000: Space Marine 2")
                && value_of(t, "小周").as_deref() == Some("在线 · 正在玩 艾尔登法环")
        })
        .await;
        // The core lives on the app's thread, where this task runs, not on
        // the platform's main thread.
        let set = core(|c| c.set_availability(howl_ui::core::Availability::Busy));
        assert!(set.is_some(), "the core");
        until("this user busy", |t| {
            value_of(t, "林舟（你）").as_deref() == Some("请勿打扰")
                && t.iter()
                    .any(|e| e.id == "me" && e.label == "林舟，请勿打扰")
        })
        .await;
        shot("status").await;
        if std::env::var("HOWL_SHOTS").is_ok() {
            on_main(|| {
                let mtm = MainThreadMarker::new().expect("main thread");
                NSApplication::sharedApplication(mtm).activate();
            })
            .await;
            menu_shot("status-menu", async || {
                assert!(on_main(|| click("dock-avatar")).await, "a click on 状态");
            })
            .await;
            rest_on("Kai", "status-tooltip").await;
        }

        // 离开语音 keeps the link: the bar goes, this user shows under
        // 不在语音, and 加入语音 waits in the column's header.
        assert!(on_main(|| press("leave")).await, "AXPress on 离开语音");
        until("out of voice", |t| {
            has(t, "AXButton", "加入语音")
                && has_heading(t, "不在语音")
                && !t.iter().any(|e| e.id == "call")
        })
        .await;
        shot("voice-off").await;
        // Out of voice a channel pressed joins its voice.
        assert!(on_main(|| press("游戏开黑")).await, "AXPress on 游戏开黑");
        until("游戏开黑's voice", |t| {
            has(t, "AXButton", "离开语音")
                && t.iter()
                    .any(|e| e.id == "dock-call" && e.label == "游戏开黑，杭州")
        })
        .await;
        // Kai's card says the game whole, as one text.
        assert!(on_main(|| press("Kai")).await, "AXPress on Kai");
        until("Kai's card with the game", |t| {
            t.iter().any(|e| {
                e.id == "now-playing" && e.value == "正在玩 Warhammer 40,000: Space Marine 2"
            })
        })
        .await;
        shot("person-card").await;
        println!("ok");
        std::process::exit(0);
    }

    /// Replies and recalls as another member sees them, then a reply of
    /// this user's as they write it.
    #[component]
    fn Reply() -> impl IntoElement {
        spawn(reply_check());
        app()
    }

    async fn reply_check() {
        until("the room", |t| has(t, "AXButton", "离开语音")).await;
        // The guide's ring moves onto the gear.
        until("the guide", |t| has(t, "AXButton", "跳过引导")).await;
        timer(Duration::from_millis(1500)).await;
        shot("guide").await;
        if on_main(|| press("跳过引导")).await {
            until("the guide gone", |t| !has(t, "AXButton", "跳过引导")).await;
        }
        assert!(
            on_main(|| press("chat-toggle")).await,
            "AXPress on 显示聊天"
        );
        let last = until("the last message", |t| {
            has(t, "AXButton", "回复 老陈：人齐了吗？，跳到原消息")
                && t.iter().any(|e| e.label.ends_with("，我可以"))
                && t.iter().any(|e| e.value.contains(" 撤回了一条消息，"))
                && t.iter()
                    .any(|e| e.value.contains(" 的消息已被管理员删除，"))
                && t.iter().any(|e| e.label.contains("：原消息已撤回，"))
                && t.iter().any(|e| e.label.ends_with("：来了，开吧"))
        })
        .await;
        let row = last.iter().find(|e| e.label.ends_with("：来了，开吧"));
        let row: &'static str = Box::leak(row.unwrap().label.clone().into_boxed_str());
        if std::env::var("HOWL_SHOTS").is_ok() {
            on_main(|| {
                let mtm = MainThreadMarker::new().expect("main thread");
                NSApplication::sharedApplication(mtm).activate();
            })
            .await;
            // The chat slides in: the pointer goes to the row once it rests.
            let mut at = on_main(move || screen_frame(row)).await;
            loop {
                timer(Duration::from_millis(100)).await;
                let now = on_main(move || screen_frame(row)).await;
                if std::mem::replace(&mut at, now) == now {
                    break;
                }
            }
            hover(at.expect("the row")).await;
            until("the keys over it", |t| {
                has(t, "AXButton", "回复") && has(t, "AXButton", "复制")
            })
            .await;
            shot("reply").await;
            system_menu_shot("reply-menu", async || {
                on_main(move || {
                    let w = window(MainThreadMarker::new().unwrap()).unwrap();
                    let root = w.contentView().unwrap();
                    right_click_on(&w, &find(&root, row).expect("the row"));
                })
                .await;
            })
            .await;
            assert!(on_main(|| press("reply-key")).await, "AXPress on 回复");
            until("the reply's line", |t| {
                t.iter().any(|e| e.label == "正在回复 阿岚：来了，开吧")
                    && has(t, "AXButton", "取消回复")
            })
            .await;
            shot("reply-bar").await;
        }
        println!("ok");
        std::process::exit(0);
    }

    /// A still face, and one that moves for 5 s, as the user chose them.
    fn chosen(seed: u8) -> howl_ui::files::Chosen {
        Ok((
            "face.png".into(),
            howl_client::Source::Bytes(face(seed, 320)),
        ))
    }

    fn chosen_long(seed: u8) -> howl_ui::files::Chosen {
        let gif = moving_face(seed, 320, 100);
        Ok(("face.gif".into(), howl_client::Source::Bytes(gif)))
    }

    /// Stickers as an admin sees them: in the chat, in the picker, and on
    /// the server settings page.
    #[component]
    fn Stickers() -> impl IntoElement {
        spawn(sticker_check());
        app()
    }

    async fn sticker_check() {
        until("the room", |t| has(t, "AXButton", "离开语音")).await;
        if on_main(|| press("跳过引导")).await {
            until("the guide gone", |t| !has(t, "AXButton", "跳过引导")).await;
        }
        assert!(
            on_main(|| press("chat-toggle")).await,
            "AXPress on 显示聊天"
        );
        until("the stickers and a reply to one", |t| {
            let said = |end: &str| t.iter().filter(|e| e.label.ends_with(end)).count();
            said("：表情") >= 3 && has(t, "AXButton", "回复 阿青：表情，跳到原消息")
        })
        .await;
        shot("sticker-chat").await;

        assert!(on_main(|| press("stickers")).await, "AXPress on 表情");
        let cells = |t: &[Element]| t.iter().filter(|e| e.id == "sticker-cell").count();
        until("the server's set", move |t| cells(t) >= 8).await;
        shot("sticker-server").await;
        assert!(on_main(|| press("我的")).await, "AXPress on 我的");
        until("no sticker of mine", |t| {
            t.iter().any(|e| e.id == "add-stickers") && t.iter().any(|e| e.value == "没有表情")
        })
        .await;
        shot("sticker-mine-empty").await;
        let live = howl_ui::live::running().expect("the app's state");
        live.add_stickers(None, (0..5).map(chosen).collect());
        until("five of mine", move |t| cells(t) == 5).await;
        shot("sticker-mine").await;
        // A press sends one and closes the picker.
        let sent = |t: &[Element]| t.iter().filter(|e| e.label.ends_with("：表情")).count();
        let before = sent(&on_main(tree).await);
        assert!(on_main(|| press("sticker-cell")).await, "AXPress on one");
        until("it sent and the picker closed", move |t| {
            sent(t) == before + 1 && !t.iter().any(|e| e.id == "sticker-picker")
        })
        .await;

        open_server_settings().await;
        press_setting("表情").await;
        let tiles = |t: &[Element]| t.iter().filter(|e| e.id == "remove-sticker").count();
        until_in(settings_tree, "the set", move |t| tiles(t) >= 8).await;
        settings_shot("sticker-set").await;
        let server = untracked(|| live.server()).expect("a server").key;
        live.add_stickers(Some(server), (20..26).map(chosen_long).collect());
        until_in(settings_tree, "how many are left", |t| {
            t.iter().any(|e| e.label.starts_with("正在添加表情，剩余 "))
        })
        .await;
        settings_shot("sticker-adding").await;
        println!("ok");
        std::process::exit(0);
    }

    /// The server's extensions as an admin sees them: Dice's 机器人 tag
    /// in the tree and on its message, then the server settings, opened
    /// from the server's menu as a mouse and keyboard do, with 扩展 and an
    /// extension's page in each of its states, and 成员's extensions.
    #[component]
    fn Extensions() -> impl IntoElement {
        spawn(extensions_check());
        app()
    }

    async fn extensions_check() {
        until("Dice in the tree", |t| {
            has(t, "AXButton", "离开语音") && t.iter().any(|e| e.label == "Dice，机器人")
        })
        .await;
        // The first launch's guide dims the window: it goes first.
        if on_main(|| press("跳过引导")).await {
            until("the guide gone", |t| !has(t, "AXButton", "跳过引导")).await;
        }
        assert!(
            on_main(|| press("chat-toggle")).await,
            "AXPress on 显示聊天"
        );
        until("the chat", |t| has(t, "AXCheckBox", "隐藏聊天")).await;
        dice(|d| d.say(crate::support::id_of(0), "掷出 4"));
        until("Dice's message with its tag", |t| {
            t.iter()
                .any(|e| e.label.starts_with("Dice 机器人 ") && e.label.ends_with("：掷出 4"))
        })
        .await;
        shot("ext-bot").await;

        open_server_settings().await;
        press_setting("扩展").await;
        let rows = |t: &[Element]| {
            let at = |p: &str| t.iter().position(|e| e.label.starts_with(p));
            (
                at("Echo，机器人，v1.0 · 待批准 · 在线"),
                at("Dice，机器人，v1.0 · "),
            )
        };
        until_in(settings_tree, "Dice and Echo on 扩展", |t| {
            matches!(rows(t), (Some(_), Some(_)))
        })
        .await;
        // 批准 on Dice's page: Dice then runs on the grant an admin set.
        press_setting("Dice，机器人，").await;
        until_in(settings_tree, "Dice's page", |t| has(t, "AXButton", "批准")).await;
        press_setting("批准").await;
        until_in(settings_tree, "Dice approved", |t| {
            has(t, "AXButton", "停用") && head(t).contains("已启用")
        })
        .await;
        press_setting("返回").await;
        // The one waiting for an admin first.
        until_in(settings_tree, "Echo waiting over Dice approved", |t| {
            let dice = t
                .iter()
                .position(|e| e.label == "Dice，机器人，v1.0 · 已启用 · 在线");
            matches!((rows(t).0, dice), (Some(e), Some(d)) if e < d)
        })
        .await;
        settings_shot("ext-list").await;

        // Echo's page: a switch for each scope it asks for, at what it
        // asks, and 批准.
        press_setting("Echo，机器人，").await;
        until_in(settings_tree, "Echo's page", |t| {
            has(t, "AXButton", "批准")
                && has(t, "AXButton", "移除扩展")
                && [
                    "显示在机器人列表",
                    "读取提到它的消息",
                    "发消息",
                    "读取成员上下线和语音状态",
                ]
                .iter()
                .all(|s| t.iter().any(|e| e.label == *s && e.value == "1"))
        })
        .await;
        settings_shot("ext-page").await;
        press_setting("返回").await;

        press_setting("Dice，机器人，").await;
        until_in(settings_tree, "Dice's page, active", |t| {
            has(t, "AXButton", "停用") && has(t, "AXButton", "移除扩展")
        })
        .await;
        settings_shot("ext-page-active").await;
        press_setting("停用").await;
        until_in(settings_tree, "Dice disabled", |t| {
            has(t, "AXButton", "启用") && head(t).contains("已停用 · 离线")
        })
        .await;
        settings_shot("ext-page-disabled").await;
        press_setting("启用").await;
        until_in(settings_tree, "Dice enabled", |t| {
            has(t, "AXButton", "停用") && head(t).contains("已启用 · 离线")
        })
        .await;
        // Its program comes back and asks to read every message too.
        reopen_dice(Scopes(DICE_ASKS.0 | Scopes::CHAT_READ.0));
        until_in(settings_tree, "Dice asks for more", |t| {
            head(t).contains("请求新权限 · 在线") && t.iter().any(|e| e.label == "读取所有消息")
        })
        .await;
        settings_shot("ext-wants-more").await;
        press_setting("返回").await;

        // 成员: the members, then the extensions apart.
        press_setting("成员").await;
        until_in(settings_tree, "the extensions on 成员", |t| {
            let at = |p: &str| t.iter().position(|e| e.label.starts_with(p));
            matches!(
                (at("林舟（你）"), at("Echo，机器人，"), at("Dice，机器人，")),
                (Some(me), Some(_), Some(d)) if me < d
            )
        })
        .await;
        settings_shot("ext-members").await;

        // 频道: each channel's ⋯ opens its menu under the key.
        press_setting("频道").await;
        until_in(settings_tree, "the channels", |t| {
            has(t, "AXButton", "大厅，更多")
        })
        .await;
        settings_shot("ext-channels").await;
        menu_shot("ext-channel-more", async || {
            press_in(server_settings, "大厅，更多").await;
        })
        .await;
        press_setting("成员").await;

        // 移除扩展 on Echo's page, opened from 成员, asks first; then 成员
        // lists Dice alone.
        press_setting("Echo，机器人，").await;
        until_in(settings_tree, "Echo's page", |t| {
            head(t).starts_with("Echo，")
        })
        .await;
        press_setting("移除扩展").await;
        for _ in 0..100 {
            if on_main(|| sheet_button("移除扩展").is_some()).await {
                break;
            }
            timer(Duration::from_millis(100)).await;
        }
        settings_shot("ext-remove").await;
        // The alert's own button answers no AXPress: a click, as a mouse.
        let clicked = on_main(|| sheet_button("移除扩展").map(|(w, b)| click_on(&w, &b)));
        assert!(
            clicked.await.is_some(),
            "a click on the question's 移除扩展"
        );
        until_in(settings_tree, "Echo removed", |t| {
            !t.iter().any(|e| e.label.starts_with("Echo，"))
                && t.iter().any(|e| e.label.starts_with("Dice，机器人，"))
        })
        .await;
        println!("ok");
        std::process::exit(0);
    }

    /// Every popup that a press on a key opens, over the main window and
    /// the settings windows, each at the size it opens with and at the
    /// smallest the system lets a user make it.
    #[component]
    fn Popups() -> impl IntoElement {
        spawn(popups_check());
        app()
    }

    /// Makes the window `finds` finds as small as a user can.
    async fn smallest(finds: Finds) {
        on_main(move || {
            let w = finds(MainThreadMarker::new().unwrap()).expect("the window");
            let (min, content) = (w.minSize(), w.contentMinSize());
            println!("smallest: {min:?} {content:?}");
            let least = |v: f64, least: f64| if v > 1.0 { v } else { least };
            w.setContentSize(nsh_platform_macos::objc2_foundation::NSSize::new(
                least(content.width, 640.0),
                least(content.height, 420.0),
            ));
        })
        .await;
        // The new size reaches the app in a later turn, and would close a
        // menu opened before it.
        timer(Duration::from_millis(300)).await;
    }

    async fn popups_check() {
        until("the room", |t| has(t, "AXButton", "离开语音")).await;
        if on_main(|| press("跳过引导")).await {
            until("the guide gone", |t| !has(t, "AXButton", "跳过引导")).await;
        }
        a_menu_leaves_the_draft_as_it_was().await;
        core(|c| c.set_output_device(Some("long".into()))).expect("the core");
        for size in ["large", "small"] {
            if size == "small" {
                smallest(window).await;
            }
            let name = |what: &str| format!("popup-{size}-{what}");
            menu_shot(&name("dock"), async || {
                assert!(on_main(|| click("dock-avatar")).await);
            })
            .await;
            menu_shot(&name("server"), async || {
                assert!(on_main(|| click("server")).await);
            })
            .await;
            system_menu_shot(&name("rail"), async || {
                on_main(|| {
                    let mtm = MainThreadMarker::new().unwrap();
                    let w = window(mtm).unwrap();
                    let root = w.contentView().unwrap();
                    let mut tiles = Vec::new();
                    tiles_in(&root, &mut tiles);
                    right_click_on(&w, tiles.first().expect("a server's tile"));
                })
                .await;
            })
            .await;
            assert!(on_main(|| press("audio")).await, "AXPress on 音频设置");
            until_shown("audio-output").await;
            shot(&name("audio")).await;
            menu_shot(&name("audio-output"), async || {
                assert!(on_main(|| press("audio-output")).await);
            })
            .await;
            on_main(|| press("audio")).await;
        }
        assert!(on_main(|| press("settings")).await, "AXPress on 设置");
        press_in(settings_window, "语音").await;
        for size in ["large", "small"] {
            if size == "small" {
                smallest(settings_window).await;
            }
            shot_of(settings_window, &format!("popup-{size}-voice")).await;
            menu_shot(&format!("popup-{size}-voice-output"), async || {
                press_in(settings_window, "output-device").await;
            })
            .await;
        }
        drag_to_an_item().await;
        on_main(|| {
            let w = settings_window(MainThreadMarker::new().unwrap()).unwrap();
            w.performClose(None);
        })
        .await;
        open_server_settings().await;
        press_setting("频道").await;
        until_in(settings_tree, "the channels", |t| {
            has(t, "AXButton", "大厅，更多")
        })
        .await;
        for size in ["large", "small"] {
            if size == "small" {
                smallest(server_settings).await;
            }
            settings_shot(&format!("popup-{size}-channels")).await;
            menu_shot(&format!("popup-{size}-channel-more"), async || {
                press_in(server_settings, "大厅，更多").await;
            })
            .await;
            menu_shot(&format!("popup-{size}-voice-quality"), async || {
                press_setting("大厅的音质").await;
            })
            .await;
        }
        println!("ok");
        std::process::exit(0);
    }

    /// What a menu opened by the mouse hears stays out of the message being
    /// written, whose caret is where it was once the menu closes. Digits, as
    /// an input method would keep letters to itself.
    async fn a_menu_leaves_the_draft_as_it_was() {
        assert!(on_main(|| press("chat-toggle")).await);
        until("the chat", |t| has(t, "AXCheckBox", "隐藏聊天")).await;
        until_shown("message").await;
        assert!(on_main(edit_message).await);
        for (typed, code) in [("1", 18), ("2", 19), ("\u{f702}", 123)] {
            on_main(move || type_key(typed, code)).await;
        }
        until("the draft", |t| {
            value_of(t, "发消息").as_deref() == Some("12")
        })
        .await;
        on_main(|| click_through_queue("server")).await;
        until_menu(true).await;
        for (typed, code) in [("4", 21), ("\u{1b}", 53)] {
            on_main(move || type_key(typed, code)).await;
        }
        until_menu(false).await;
        on_main(|| type_key("3", 20)).await;
        until("the draft's caret", |t| {
            value_of(t, "发消息").as_deref() == Some("132")
        })
        .await;
        assert!(on_main(|| press("chat-toggle")).await);
        until("the chat closed", |t| has(t, "AXCheckBox", "显示聊天")).await;
    }

    /// Gives the message's field the focus. A click would wait for its own
    /// release, which AppKit's text takes from the queue.
    fn edit_message() -> bool {
        fn field(view: &NSView) -> Option<Retained<NSView>> {
            if view.respondsToSelector(sel!(stringValue)) {
                return Some(view.retain());
            }
            view.subviews().iter().find_map(|v| field(&v))
        }
        let w = window(MainThreadMarker::new().expect("main thread")).expect("the window");
        let message = find(&w.contentView().expect("content"), "message");
        (message.and_then(|m| field(&m))).is_some_and(|f| w.makeFirstResponder(Some(&f)))
    }

    /// Puts `event` in the app's queue, where the system's come: a click so
    /// ends no editing that a real one does not, and a key is a shortcut
    /// first. Unlike [`key_press`] it also works with the screen locked.
    fn post(event: &NSEvent) {
        let mtm = MainThreadMarker::new().expect("main thread");
        NSApplication::sharedApplication(mtm).postEvent_atStart(event, false);
    }

    /// [`click`] through the app's queue, so the focus goes where a real
    /// click puts it.
    fn click_through_queue(id: &str) {
        let w = window(MainThreadMarker::new().expect("main thread")).expect("the window");
        let view = find(&w.contentView().expect("content"), id).expect(id);
        let at = middle_of(&view);
        for kind in [NSEventType::LeftMouseDown, NSEventType::LeftMouseUp] {
            post(&mouse_event(kind, at, w.windowNumber()));
        }
    }

    /// A key pressed in the main window.
    fn type_key(typed: &str, code: u16) {
        let mtm = MainThreadMarker::new().expect("main thread");
        let w = window(mtm).expect("the window");
        let text = NSString::from_str(typed);
        let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            NSEventType::KeyDown,
            NSPoint::ZERO,
            NSEventModifierFlags::empty(),
            0.0,
            w.windowNumber(),
            None,
            &text,
            &text,
            false,
            code,
        );
        post(&event.expect("a key event"));
    }

    /// One press from 输出设备 to its menu's second item and up chooses it.
    async fn drag_to_an_item() {
        let mouse = |kind, by: f64| {
            on_main(move || {
                let w = settings_window(MainThreadMarker::new().unwrap()).unwrap();
                let view = find(&w.contentView().unwrap(), "output-device").unwrap();
                let f = view.convertRect_toView(view.bounds(), None);
                let at = NSPoint::new(f.origin.x + 40.0, f.origin.y + f.size.height / 2.0 - by);
                w.sendEvent(&mouse_event(kind, at, w.windowNumber()));
            })
        };
        let row = f64::from(howl_ui::theme::ROW_MENU);
        let second = f64::from(howl_ui::theme::HIT_MIN) / 2.0 + row * 1.5 + 10.0;
        mouse(NSEventType::LeftMouseDown, 0.0).await;
        until_menu(true).await;
        for step in 1..=10 {
            mouse(
                NSEventType::LeftMouseDragged,
                second * f64::from(step) / 10.0,
            )
            .await;
            timer(Duration::from_millis(20)).await;
        }
        mouse(NSEventType::LeftMouseUp, second).await;
        until_menu(false).await;
        until_in(settings_elements, "the item under the release", |t| {
            value_of(t, "输出设备").as_deref() == Some("MacBook Pro 扬声器")
        })
        .await;
    }

    /// The servers' tiles: buttons whose label is a server's.
    fn tiles_in(view: &NSView, out: &mut Vec<Retained<NSView>>) {
        if view
            .accessibilityLabel()
            .is_some_and(|l| l.to_string().starts_with("127."))
        {
            out.push(view.retain());
        }
        view.subviews().iter().for_each(|c| tiles_in(&c, out));
    }

    /// Clicks the middle of `view` with the right button.
    fn right_click_on(w: &NSWindow, view: &NSView) {
        let at = middle_of(view);
        for kind in [NSEventType::RightMouseDown, NSEventType::RightMouseUp] {
            w.sendEvent(&mouse_event(kind, at, w.windowNumber()));
        }
    }

    /// What Dice's program asks for as the flow starts.
    const DICE_ASKS: Scopes = Scopes(Scopes::PRESENCE.0 | Scopes::CHAT_WRITE.0);

    /// Dice's program, its key and its server.
    struct Dice {
        addr: std::net::SocketAddr,
        server: howl_client::ServerKey,
        me: howl_server::Keypair,
        link: Option<Extension>,
    }

    static DICE: Mutex<Option<Dice>> = Mutex::new(None);

    fn dice(f: impl FnOnce(&Extension)) {
        let held = DICE.lock().unwrap();
        f(held.as_ref().and_then(|d| d.link.as_ref()).expect("Dice"));
    }

    /// Opens Dice's link again, its program asking for `scopes`.
    fn reopen_dice(scopes: Scopes) {
        let mut held = DICE.lock().unwrap();
        let d = held.as_mut().expect("Dice");
        let me = d.me.clone();
        d.link = Some(Extension::open(d.addr, d.server, me, None, "Dice", scopes));
    }

    fn server_settings(mtm: MainThreadMarker) -> Option<Retained<NSWindow>> {
        titled(mtm, howl_ui::strings::SERVER_SETTINGS_TITLE.get())
    }

    fn settings_tree() -> Vec<Element> {
        let mtm = MainThreadMarker::new().expect("main thread");
        elements(server_settings(mtm).into_iter().collect())
    }

    async fn settings_shot(state: &str) {
        shot_of(server_settings, state).await;
    }

    /// What the open extension page's head says.
    fn head(t: &[Element]) -> String {
        (t.iter().find(|e| e.id == "extension-head"))
            .map(|e| e.label.clone())
            .unwrap_or_default()
    }

    /// The first view under `view` whose label starts with `label`.
    fn find_starting(view: &NSView, label: &str) -> Option<Retained<NSView>> {
        let starts = view
            .accessibilityLabel()
            .is_some_and(|l| l.to_string().starts_with(label));
        if starts {
            return Some(view.retain());
        }
        view.subviews()
            .iter()
            .find_map(|c| find_starting(&c, label))
    }

    /// Presses, through `AXPress`, the first view in the server settings
    /// whose label starts with `label`, once it shows.
    async fn press_setting(label: &'static str) {
        let pressed = || {
            on_main(move || {
                let mtm = MainThreadMarker::new().expect("main thread");
                let w = server_settings(mtm)?;
                let view = find_starting(&*w.contentView()?, label)?;
                Some(view.accessibilityPerformPress())
            })
        };
        for _ in 0..100 {
            if let Some(done) = pressed().await {
                assert!(done, "AXPress on {label}");
                return;
            }
            timer(Duration::from_millis(100)).await;
        }
        panic!("{label} never showed in the server settings");
    }

    /// Opens 服务器设置… from the menu under the server's name.
    async fn open_server_settings() {
        on_main(|| {
            let mtm = MainThreadMarker::new().expect("main thread");
            NSApplication::sharedApplication(mtm).activate();
        })
        .await;
        assert!(on_main(|| click("server")).await, "a click on the server");
        until_menu(true).await;
        let chosen = on_main(|| {
            let menu = drawn_menu().and_then(|w| w.contentView());
            menu.and_then(|v| find(&v, "服务器设置…"))
                .is_some_and(|item| item.accessibilityPerformPress())
        });
        assert!(chosen.await, "AXPress on 服务器设置…");
        for _ in 0..100 {
            if on_main(|| server_settings(MainThreadMarker::new().unwrap()).is_some()).await {
                return;
            }
            timer(Duration::from_millis(100)).await;
        }
        panic!("the server settings never showed");
    }

    /// The button titled `title` on a sheet over one of the app's
    /// windows, with the sheet.
    fn sheet_button(title: &str) -> Option<(Retained<NSWindow>, Retained<NSButton>)> {
        fn under(view: &NSView, title: &str) -> Option<Retained<NSButton>> {
            if let Some(b) = view.downcast_ref::<NSButton>()
                && b.title().to_string() == title
            {
                return Some(b.retain());
            }
            view.subviews().iter().find_map(|c| under(&c, title))
        }
        let mtm = MainThreadMarker::new().expect("main thread");
        let windows = NSApplication::sharedApplication(mtm).windows();
        let sheet = windows.iter().find_map(|w| w.attachedSheet())?;
        let button = under(&*sheet.contentView()?, title)?;
        Some((sheet, button))
    }

    /// Whether a menu of this process shows: a window at
    /// `kCGPopUpMenuWindowLevel`, as the window server lists it. The
    /// window server, not AppKit, answers, as an open menu holds the main
    /// thread.
    fn menu_shown() -> bool {
        const SCRIPT: &str = r"
import ctypes, sys
cg = ctypes.cdll.LoadLibrary('/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics')
cf = ctypes.cdll.LoadLibrary('/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation')
P = ctypes.c_void_p
cg.CGWindowListCopyWindowInfo.restype = P
cg.CGWindowListCopyWindowInfo.argtypes = [ctypes.c_uint32, ctypes.c_uint32]
for f, r, a in [
    ('CFArrayGetCount', ctypes.c_long, [P]),
    ('CFArrayGetValueAtIndex', P, [P, ctypes.c_long]),
    ('CFStringCreateWithCString', P, [P, ctypes.c_char_p, ctypes.c_uint32]),
    ('CFDictionaryGetValue', P, [P, P]),
    ('CFNumberGetValue', ctypes.c_bool, [P, ctypes.c_int, P]),
]:
    g = getattr(cf, f)
    g.restype, g.argtypes = r, a
key = lambda s: cf.CFStringCreateWithCString(None, s, 0x08000100)
PID, LAYER = key(b'kCGWindowOwnerPID'), key(b'kCGWindowLayer')
def number(d, k):
    v = ctypes.c_int64()
    cf.CFNumberGetValue(cf.CFDictionaryGetValue(d, k), 4, ctypes.byref(v))
    return v.value
listed = cg.CGWindowListCopyWindowInfo(1, 0)
shown = (cf.CFArrayGetValueAtIndex(listed, i) for i in range(cf.CFArrayGetCount(listed)))
sys.exit(0 if any(number(d, PID) == int(sys.argv[1]) and number(d, LAYER) == 101 for d in shown) else 1)
";
        std::process::Command::new("python3")
            .args(["-I", "-c", SCRIPT, &std::process::id().to_string()])
            .status()
            .is_ok_and(|s| s.success())
    }

    /// Posts a key's press and release, as a keyboard does, through
    /// Python's ctypes, as `hover` does.
    fn key_press(code: u16) {
        let script = format!(
            "import ctypes\n\
             q=ctypes.cdll.LoadLibrary('/System/Library/Frameworks/ApplicationServices.framework/ApplicationServices')\n\
             q.CGEventCreateKeyboardEvent.restype=ctypes.c_void_p\n\
             q.CGEventCreateKeyboardEvent.argtypes=[ctypes.c_void_p,ctypes.c_uint16,ctypes.c_bool]\n\
             q.CGEventPost.argtypes=[ctypes.c_uint32,ctypes.c_void_p]\n\
             for down in (True,False):\n\
             \x20q.CGEventPost(0,q.CGEventCreateKeyboardEvent(None,{code},down))\n"
        );
        let posted = std::process::Command::new("python3")
            .args(["-I", "-c", &script])
            .status()
            .is_ok_and(|s| s.success());
        assert!(posted, "the key posted");
    }

    #[component]
    fn Probe() -> impl IntoElement {
        spawn(check());
        app()
    }

    /// The app's windows on screen, other than the menu bar's.
    fn on_screen(mtm: MainThreadMarker) -> Vec<Retained<NSWindow>> {
        let windows = NSApplication::sharedApplication(mtm).windows();
        let shown = |w: &Retained<NSWindow>| w.isVisible() && w.level() == NORMAL;
        windows.iter().filter(shown).collect()
    }

    async fn until_on_screen(count: usize) {
        let now = || on_main(|| on_screen(MainThreadMarker::new().expect("main thread")).len());
        for _ in 0..50 {
            if now().await == count {
                return;
            }
            timer(Duration::from_millis(100)).await;
        }
        panic!("{} windows on screen, not {count}", now().await);
    }

    /// With the main window closed, a Dock click, as AppKit tells the
    /// delegate of it, opens it again and no other: NSH's blank host window
    /// stays hidden.
    async fn reopened() {
        until_on_screen(1).await;
        on_main(|| {
            let mtm = MainThreadMarker::new().expect("main thread");
            on_screen(mtm)[0].performClose(None);
        })
        .await;
        until_on_screen(0).await;
        on_main(|| {
            let app =
                NSApplication::sharedApplication(MainThreadMarker::new().expect("main thread"));
            let delegate = app.delegate().expect("NSH's delegate");
            delegate.applicationShouldHandleReopen_hasVisibleWindows(&app, false);
        })
        .await;
        until("the welcome form again", |t| has(t, "AXButton", "加入")).await;
        until_on_screen(1).await;
    }

    #[component]
    fn First() -> impl IntoElement {
        spawn(async {
            until("the welcome form", |t| {
                has(t, "AXButton", "加入") && has(t, "AXTextField", "邀请链接或服务器地址")
            })
            .await;
            shot("first").await;
            assert!(on_main(|| click("加入时闭麦")).await);
            until("join muted", |t| {
                t.iter().any(|e| e.label == "加入时闭麦" && e.value == "1")
            })
            .await;
            shot("first-muted").await;
            assert!(on_main(|| press("加入时闭麦")).await);
            until("unmuted", |t| {
                t.iter().any(|e| e.label == "加入时闭麦" && e.value == "0")
            })
            .await;
            // No note yet: the notes offer no 全部已读.
            assert!(on_main(|| press("bell")).await, "AXPress on 通知");
            let notes = until("the empty notes", |t| t.iter().any(|e| e.id == "inbox")).await;
            assert!(!notes.iter().any(|e| e.id == "read-all"), "no 全部已读");
            shot("inbox-empty").await;
            assert!(on_main(|| press("bell")).await, "AXPress on 通知 again");
            until("the notes closed", |t| !t.iter().any(|e| e.id == "inbox")).await;
            assert!(on_main(|| press("跳过引导")).await, "AXPress on 跳过引导");
            until("the guide gone", |t| !has(t, "AXButton", "跳过引导")).await;
            // The guide fades out.
            timer(Duration::from_millis(600)).await;
            shot("welcome").await;
            reopened().await;
            println!("ok");
            std::process::exit(0);
        });
        app()
    }

    pub fn run(flow: &str) -> std::process::ExitCode {
        // A failed check ends the process, which closes the window.
        std::panic::set_hook(Box::new(|info| {
            eprintln!("{info}");
            std::process::exit(1);
        }));
        let dirs = tempfile::tempdir().unwrap();
        let dir = dirs.path().join("me");
        // The checks read the Chinese labels, whatever the system speaks.
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("language"), "zh").unwrap();
        let picked = std::env::var("HOWL_APPEARANCE").unwrap_or_default();
        if !picked.is_empty() {
            // The app's own pick, as the settings window keeps it: warm
            // paper is no system appearance.
            std::fs::write(dir.join("appearance"), &picked).unwrap();
        }
        // No appearance here: the app applies its pick as it starts, as the
        // real app does.
        let options = AppOptions {
            title: "Howl".to_owned(),
            size: (1280, 800),
            ..AppOptions::default()
        };
        nsh_platform_macos::set_components(crate::mac::register);
        crate::mac::reopen::keep_host_hidden();
        if flow == "network" {
            // An identity already here, as after the first launch: no
            // guide over the dock.
            drop(howl_client::Client::start(&dir, Box::new(()), Arc::new(()), |_| {}).unwrap());
            assert!(dir.join(howl_client::IDENTITY_FILE).exists());
            let (addr, key) = named_server("杭州");
            let path = Path::to(addr);
            let talker = Peer::join(&dirs.path().join("阿岚"), addr, key, "阿岚", 0, true);
            std::mem::forget(talker);
            configure(Config {
                host: HOST,
                dir,
                name: Some("林舟".into()),
                server: Some(Invite {
                    addr: path.addr.to_string(),
                    key,
                    token: Some(crate::support::invite(addr)),
                    channel: None,
                }),
                media: Some(Box::new(crate::support::drive::Silent::default())),
                video: None,
                at_login: Box::pin(std::future::ready(false)),
                check_updates: false,
            });
            *PATH.lock().unwrap() = Some(path);
            return run_app(AppSource::Rust(Root::of::<Network>()), options);
        }
        if flow == "dock" {
            // This user, whose identity is here already, is the admin.
            drop(howl_client::Client::start(&dir, Box::new(()), Arc::new(()), |_| {}).unwrap());
            let (addr, key, admin, _) = members_only_server_with(0);
            let path = Path::to(addr);
            *HANGZHOU.lock().unwrap() = Some(key);
            *DEVICES.lock().unwrap() = devices(true);
            let config = crate::support::config(dir, path.addr, key, Some(admin));
            configure(Config {
                host: HOST,
                media: Some(Box::new(Listed)),
                ..config
            });
            *PATH.lock().unwrap() = Some(path);
            return run_app(AppSource::Rust(Root::of::<Dock>()), options);
        }
        if flow == "first" {
            configure(Config {
                host: HOST,
                dir,
                name: None,
                server: None,
                media: Some(Box::new(crate::support::drive::Silent::default())),
                video: None,
                at_login: Box::pin(std::future::ready(false)),
                check_updates: false,
            });
            return run_app(AppSource::Rust(Root::of::<First>()), options);
        }
        if flow == "extensions" || flow == "popups" {
            // Dice, which the server's operator granted a place in a
            // channel and messages, waits in 大厅; Echo, registered with
            // a link, waits for an admin. This user is the admin.
            let me = howl_server::Keypair::generate();
            let granted = (*me.public(), "Dice", DICE_ASKS);
            let (addr, server, admin, _, links) =
                crate::support::members_only_server_linking(0, vec![granted], 1);
            let echo = Scopes(
                Scopes::PRESENCE.0
                    | Scopes::CHAT_MENTIONS.0
                    | Scopes::CHAT_WRITE.0
                    | Scopes::PRESENCE_READ.0,
            );
            let link = links.into_iter().next();
            let keys = howl_server::Keypair::generate();
            std::mem::forget(Extension::open(addr, server, keys, link, "Echo", echo));
            *DICE.lock().unwrap() = Some(Dice {
                addr,
                server,
                me,
                link: None,
            });
            reopen_dice(DICE_ASKS);
            let mut config = crate::support::config(dir, addr, server, Some(admin));
            config.media = Some(if flow == "popups" {
                *DEVICES.lock().unwrap() = long_devices();
                Box::new(Listed)
            } else {
                Box::new(crate::support::drive::Silent::default())
            });
            config.video = Some(Arc::new(FakeVideo::default()));
            configure(config);
            let root = match flow {
                "popups" => Root::of::<Popups>(),
                _ => Root::of::<Extensions>(),
            };
            return run_app(AppSource::Rust(root), options);
        }
        if flow == "drag" {
            // This user is the admin; Bob, a member, waits in 大厅.
            let (addr, key, admin, mut invites) = members_only_server_with(1);
            let bob = Peer::join_with_invite(
                &dirs.path().join("Bob"),
                addr,
                key,
                "Bob",
                0,
                false,
                invites.pop(),
            );
            std::mem::forget(bob);
            configure(crate::support::config(dir, addr, key, Some(admin)));
            return run_app(AppSource::Rust(Root::of::<Drag>()), options);
        }
        if flow == "reply" {
            // 老陈, the admin, and two members wrote what this user reads.
            let (addr, key, admin, mut invites) = members_only_server_with(3);
            let peer = |name: &str, invite| {
                let dir = dirs.path().join(name);
                Peer::join_with_invite(&dir, addr, key, name, 0, false, invite)
            };
            let chen = peer("老陈", Some(admin));
            let (qing, lan) = (peer("阿青", invites.pop()), peer("阿岚", invites.pop()));
            chen.say("人齐了吗？");
            qing.reply("人齐了吗？", "快了，等阿岚");
            // Longer than a quote's line, which ends in the chat.
            let long = "周末想约一把大的，人够的话从下午两点一直打到晚上，中间留一个小时吃饭";
            qing.say(long);
            chen.reply(long, "我可以");
            lan.say("今晚打不了");
            chen.reply("今晚打不了", "啊？");
            lan.recall("今晚打不了");
            qing.say("加群领皮肤");
            chen.recall("加群领皮肤");
            lan.say("来了，开吧");
            std::mem::forget((chen, qing, lan));
            configure(crate::support::config(dir, addr, key, invites.pop()));
            return run_app(AppSource::Rust(Root::of::<Reply>()), options);
        }
        if flow == "stickers" {
            // 老陈, an admin, filled the set. This user is an admin too.
            let (addr, key, admin, mut invites) = members_only_server_with(1);
            let peer = |name: &str, invite| {
                let dir = dirs.path().join(name);
                Peer::join_with_invite(&dir, addr, key, name, 0, false, invite)
            };
            let chen = peer("老陈", Some(admin));
            let qing = peer("阿青", invites.pop());
            let mut set: Vec<_> = (0..6).map(|n| chen.add_sticker(face(n, 320))).collect();
            set.push(chen.add_sticker(moving_face(6, 320, 20)));
            set.push(chen.add_sticker(face(7, 48)));
            chen.say("这把稳了");
            qing.say_sticker(set[0]);
            chen.reply_to_sticker(set[0], "哈哈");
            qing.say_sticker(set[6]);
            chen.say_sticker(set[7]);
            let admin = chen.admin_invite();
            std::mem::forget((chen, qing));
            configure(crate::support::config(dir, addr, key, Some(admin)));
            return run_app(AppSource::Rust(Root::of::<Stickers>()), options);
        }
        // Yesterday evening's chat, so the shots show a day line and one
        // name line over a person's messages close together.
        let now = howl_ui::core::now_ms();
        let then = now - 24 * 3_600_000;
        let (addr, key, stop, _db) = server_with_history(&[
            ("阿杰", then, "昨晚那局打得不错"),
            ("阿杰", then + 40_000, "明天同一时间？"),
            ("Mia", then + 180_000, "好，我明晚有空"),
        ]);
        *STOP.lock().unwrap() = Some(stop);
        let peer = |name: &str, channel, talking| {
            Peer::join(&dirs.path().join(name), addr, key, name, channel, talking)
        };
        let video = FakeVideo::default();
        let shares = |name: &str| {
            let dir = dirs.path().join(name);
            let window = howl_client::ShareSource::Window(7);
            Peer::sharing(&dir, addr, key, name, 0, video.clone(), window)
        };
        let peers = [
            peer("阿岚", 0, true),
            peer("Bob", 0, false),
            shares("小周"),
            peer("老许", 1, true),
            peer("Kai", 1, false),
            peer("苏苏", 2, false),
        ];
        peers[1].client.act(howl_client::Action::SetMuted(true));
        std::thread::sleep(Duration::from_millis(500));
        peers[0].say("今晚八点半开一局？");
        peers[1].say("可以，我九点前能到");
        peers[1].say("小周也来，房间 https://b23.tv/AbC9");
        let late = dirs.path().join("老陈");
        // The six peers took the server's own invites.
        let late_invite = peers[0].invite();
        *LATE.lock().unwrap() = Some(Box::new(move || {
            // In the room until the process ends.
            let late =
                Peer::join_with_invite(&late, addr, key, "老陈", 0, false, Some(late_invite));
            late.say_to("林舟", "@林舟 我到了");
            std::mem::forget(late);
        }));
        save_off_server(&dir);
        // 上海, joined before: the core connects it at start, and the call
        // goes to 杭州 alone.
        let (sh, sh_key) = named_server("上海");
        let mia = Peer::join(&dirs.path().join("Mia"), sh, sh_key, "Mia", 0, true);
        std::mem::forget(mia);
        save_joined_server(&dir, sh, sh_key);
        *SHANGHAI.lock().unwrap() = Some(sh_key);
        *VIDEO.lock().unwrap() = Some(video.clone());
        let media: Box<dyn Media> = if flow == "settings" {
            *DEVICES.lock().unwrap() = devices(true);
            Box::new(Listed)
        } else {
            Box::new(crate::support::drive::Silent::default())
        };
        configure(Config {
            host: HOST,
            dir,
            name: Some("林舟".into()),
            server: Some(Invite {
                addr: addr.to_string(),
                key,
                token: Some(peers[0].invite()),
                channel: None,
            }),
            media: Some(media),
            video: Some(std::sync::Arc::new(video)),
            at_login: Box::pin(std::future::ready(false)),
            check_updates: false,
        });
        if flow == "presence" {
            use howl_client::{Action, Availability, Game, harness::with_art};
            peers[1]
                .client
                .act(Action::SetAvailability(Availability::Away));
            peers[4]
                .client
                .act(Action::SetAvailability(Availability::Busy));
            peers[4].client.act(Action::SetNote(Some("开会".into())));
            for (who, app, name, name_zh) in [
                (0, 2358720, "Black Myth: Wukong", Some("黑神话：悟空")),
                (2, 1245620, "ELDEN RING", Some("艾尔登法环")),
                (3, 730, "Counter-Strike 2", None),
                (4, 2183900, "Warhammer 40,000: Space Marine 2", None),
            ] {
                let client = &peers[who].client;
                client.act(Action::SetShareGame(true));
                let game = Game::new(app, name, name_zh).map(|g| with_art(g, who as u8));
                client.act(Action::SetPlaying(game));
            }
        }
        let root = match flow {
            "settings" => Root::of::<Settings>(),
            "presence" => Root::of::<Presence>(),
            _ => Root::of::<Probe>(),
        };
        run_app(AppSource::Rust(root), options)
    }

    /// Saves `key` at `addr` as joined: it takes an invite as 林舟 and
    /// stays connected, so the next start connects it again.
    fn save_joined_server(
        dir: &std::path::Path,
        addr: std::net::SocketAddr,
        key: howl_client::ServerKey,
    ) {
        let (online, came) = std::sync::mpsc::channel();
        let client = howl_client::Client::start(dir, Box::new(()), Arc::new(()), move |blocks| {
            for b in blocks {
                if let howl_client::Update::Servers(all) = b
                    && all
                        .iter()
                        .any(|s| s.key == key && s.status == howl_client::Status::Online)
                {
                    let _ = online.send(());
                }
            }
        })
        .unwrap();
        client.act(howl_client::Action::SetName("林舟".into()));
        client.act(howl_client::Action::AddServer {
            key,
            addr: addr.to_string(),
            invite: Some(crate::support::invite(addr)),
            channel: None,
        });
        client.act(howl_client::Action::Connect(key));
        came.recv_timeout(Duration::from_secs(10))
            .expect("上海 online");
    }

    /// Saves a server that this user has not joined, so it stays off.
    fn save_off_server(dir: &std::path::Path) {
        let (addr, key, stop) = stoppable_server();
        drop(stop);
        let (saved, listed) = std::sync::mpsc::channel();
        let client = howl_client::Client::start(dir, Box::new(()), Arc::new(()), move |blocks| {
            for b in blocks {
                if let howl_client::Update::Servers(all) = b
                    && all.iter().any(|s| s.key == key)
                {
                    let _ = saved.send(());
                }
            }
        })
        .unwrap();
        client.act(howl_client::Action::AddServer {
            key,
            addr: addr.to_string(),
            invite: None,
            channel: None,
        });
        // A client that ends drops the actions it has not carried out.
        listed
            .recv_timeout(Duration::from_secs(10))
            .expect("the server saved");
    }
}
