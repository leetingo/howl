//! The app in a real AppKit window, read and driven through
//! `NSAccessibility`, the interface VoiceOver and the AX API read. It opens
//! a window, so it runs only with `HOWL_APPKIT=1`. With `HOWL_SHOTS=<dir>`
//! it also saves the window in each state it reaches as
//! `<dir>/<appearance>-<state>.png`, as the window server composites it,
//! glass included: the screen must be unlocked, and the terminal allowed
//! to record it. `HOWL_APPEARANCE=light|dark|warm` picks the appearance.
//! AppKit runs one app per process, so each flow runs in a process of its
//! own: the first launch, a call, then the settings window's pages.
//! The states saved: first, first-muted, inbox-empty (no note yet), room (the chat
//! closed), chat, watch, on-top (the share's own window, 总在最前
//! pressed), live (我的直播 open), notice, audio, inbox, away
//! (another server joined in view, the call still 杭州's), back (the voice
//! line pressed), tooltip (the pointer resting on the voice line), off (a
//! server never joined in view), retry, lobby and settings-<page>.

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
    for flow in ["first", "call", "settings"] {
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

    use howl_desktop::{Config, Invite, app, configure};
    use nsh_core::prelude::*;
    use nsh_platform_macos::objc2::rc::Retained;
    use nsh_platform_macos::objc2::runtime::AnyObject;
    use nsh_platform_macos::objc2::{MainThreadMarker, Message};
    use nsh_platform_macos::objc2_app_kit::NSObjectNSAccessibility;
    use nsh_platform_macos::objc2_app_kit::{
        NSAccessibility, NSAccessibilityElement, NSApplication, NSCell, NSEvent,
        NSEventModifierFlags, NSEventType, NSScreen, NSView, NSWindow,
    };
    use nsh_platform_macos::objc2_foundation::{NSNumber, NSPoint, NSRect, NSString};
    use nsh_platform_macos::{AppOptions, AppSource, Root, run_app};

    use crate::support::video::FakeVideo;
    use crate::support::{Peer, named_server, server_with_history, stoppable_server};

    /// Stops the server, once the room has been checked.
    static STOP: Mutex<Option<tokio::sync::oneshot::Sender<()>>> = Mutex::new(None);
    /// The window's video device, whose picker the check answers.
    static VIDEO: Mutex<Option<FakeVideo>> = Mutex::new(None);
    /// Brings 老陈 into this user's channel, once the room has been shown.
    static LATE: Mutex<Option<Box<dyn FnOnce() + Send>>> = Mutex::new(None);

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

    fn titled(mtm: MainThreadMarker, title: &str) -> Option<Retained<NSWindow>> {
        NSApplication::sharedApplication(mtm)
            .windows()
            .iter()
            .find(|w| w.isVisible() && w.title().to_string() == title)
    }

    /// Every element under the window, in the order AppKit lists them;
    /// objects that are no element are walked through, as VoiceOver does.
    fn tree() -> Vec<Element> {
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
        let mtm = MainThreadMarker::new().expect("main thread");
        let mut out = Vec::new();
        // The app mounts before AppKit shows the window: until then the
        // tree is empty, and `until` waits.
        if let Some(w) = window(mtm) {
            visit(&*w.contentView().expect("content"), 0, &mut out);
        }
        out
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

    /// Presses the element with this identifier or label through
    /// `AXPress`.
    fn press(id: &'static str) -> bool {
        let mtm = MainThreadMarker::new().expect("main thread");
        let root = window(mtm).unwrap().contentView().expect("content");
        find(&root, id).is_some_and(|v| v.accessibilityPerformPress())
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
        let f = view.convertRect_toView(view.bounds(), None);
        let at = NSPoint::new(
            f.origin.x + f.size.width / 2.0,
            f.origin.y + f.size.height / 2.0,
        );
        for kind in [NSEventType::LeftMouseDown, NSEventType::LeftMouseUp] {
            let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
                kind,
                at,
                NSEventModifierFlags::empty(),
                0.0,
                w.windowNumber(),
                None,
                0,
                1,
                1.0,
            )
            .expect("a mouse event");
            w.sendEvent(&event);
        }
        true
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
    fn hover(at: NSRect) {
        let mtm = MainThreadMarker::new().expect("main thread");
        let high = NSScreen::screens(mtm)
            .firstObject()
            .expect("a screen")
            .frame()
            .size
            .height;
        // AppKit counts up from the main screen's bottom; Quartz down
        // from its top.
        let (x, y) = (
            at.origin.x + at.size.width / 2.0,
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

    /// Reads the tree until `done` holds, for up to ten seconds.
    async fn until(what: &str, done: impl Fn(&[Element]) -> bool) -> Vec<Element> {
        for _ in 0..100 {
            let t = on_main(tree).await;
            if done(&t) {
                return t;
            }
            timer(Duration::from_millis(100)).await;
        }
        let t = on_main(tree).await;
        panic!("{what} never happened; the tree:\n{}", dump(&t));
    }

    fn has(t: &[Element], role: &str, label: &str) -> bool {
        t.iter().any(|e| e.role == role && e.label == label)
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
                .find(|e| {
                    e.role == "AXButton"
                        && e.label.starts_with("林舟，")
                        && e.label.ends_with("设置")
                })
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
        shot("chat").await;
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
        // In the share's own window, a click on 总在最前 floats the window
        // over other apps' at once and reads as pressed; a second click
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
        assert!(
            on_main(|| click_share("on-top")).await,
            "a click on 总在最前"
        );
        until_on_top("no longer on top", NORMAL, "0").await;
        assert!(
            on_main(|| click_share("pop-in-window")).await,
            "a click on 收回"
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

        // This user shares a window from 直播's 共享; 直播 then opens
        // 我的直播.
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
        until("the notes", |t| t.iter().any(|e| e.id == "inbox")).await;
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
        // bar; the call and the dock's voice line stay 杭州's.
        assert!(on_main(|| press("上海")).await, "AXPress on 上海");
        until("上海's room beside 杭州's call", |t| {
            has(t, "AXButton", "加入")
                && !t.iter().any(|e| e.id == "call")
                && t.iter().any(|e| e.label.starts_with("Mia"))
                && t.iter()
                    .any(|e| e.id == "voice-line" && e.label == "已连接，大厅 / 杭州")
        })
        .await;
        shot("away").await;
        // The voice line goes back to the call.
        assert!(
            on_main(|| press("voice-line")).await,
            "AXPress on the voice line"
        );
        until("杭州's call again", |t| {
            has(t, "AXButton", "离开") && t.iter().any(|e| e.label.starts_with("阿岚"))
        })
        .await;
        shot("back").await;
        // The pointer rests on the voice line: its tooltip's bubble. Only
        // while saving shots, as this moves the real pointer.
        if std::env::var("HOWL_SHOTS").is_ok() {
            let at = on_main(|| screen_frame("voice-line"))
                .await
                .expect("the voice line");
            // A test binary is not the active app, and without this no
            // bubble showed under the pointer.
            on_main(|| {
                let mtm = MainThreadMarker::new().expect("main thread");
                NSApplication::sharedApplication(mtm).activate();
            })
            .await;
            on_main(move || hover(at)).await;
            timer(Duration::from_millis(1200)).await;
            shot("tooltip").await;
        }

        // The window shows the server never joined, off, which goes by its
        // host; the call stays in 杭州.
        assert!(
            on_main(|| press("127.0.0.1")).await,
            "AXPress on the off server"
        );
        until("the off server's card beside 杭州's call", |t| {
            has(t, "AXButton", "加入") && t.iter().any(|e| e.label.contains("已连接，大厅 / 杭州"))
        })
        .await;
        shot("off").await;
        assert!(on_main(|| press("杭州")).await, "AXPress on 杭州");
        until("杭州's room", |t| has(t, "AXButton", "大厅")).await;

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

    /// A way to find one of the app's windows.
    type Finds = fn(MainThreadMarker) -> Option<Retained<NSWindow>>;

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

    /// The settings window, each page in turn, opened from this user's
    /// row.
    #[component]
    fn Settings() -> impl IntoElement {
        spawn(async {
            until("the room", |t| has(t, "AXButton", "离开")).await;
            assert!(on_main(|| press("settings")).await, "AXPress on 设置");
            let shown = |label: &'static str| {
                let mtm = MainThreadMarker::new().unwrap();
                let w = titled(mtm, howl_ui::strings::SETTINGS.get());
                (w.and_then(|w| w.contentView())).is_some_and(|v| find(&v, label).is_some())
            };
            for (page, state) in [
                ("语音", "settings-voice"),
                ("通知", "settings-notify"),
                ("外观", "settings-look"),
                ("身份", "settings-identity"),
            ] {
                while !on_main(move || shown(page)).await {
                    timer(Duration::from_millis(100)).await;
                }
                let pressed = on_main(move || {
                    let mtm = MainThreadMarker::new().unwrap();
                    let w = titled(mtm, howl_ui::strings::SETTINGS.get()).unwrap();
                    find(&w.contentView().unwrap(), page)
                        .is_some_and(|v| v.accessibilityPerformPress())
                })
                .await;
                assert!(pressed, "AXPress on {page}");
                shot_of(|mtm| titled(mtm, howl_ui::strings::SETTINGS.get()), state).await;
            }
            println!("ok");
            std::process::exit(0);
        });
        app()
    }

    #[component]
    fn Probe() -> impl IntoElement {
        spawn(check());
        app()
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
            until("the empty notes", |t| t.iter().any(|e| e.id == "inbox")).await;
            assert!(
                on_main(|| top_of("read-all")).await.is_none(),
                "no 全部已读"
            );
            shot("inbox-empty").await;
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
        // The app applies its pick as it starts, as the real app does. An
        // appearance here would make that pick a no-op in NSH 0.8.1, and
        // the app's window, which copies the root view's, would keep the
        // system's: native glass and controls drawn light under a dark
        // theme.
        let options = AppOptions {
            title: "Howl".to_owned(),
            size: (1280, 800),
            ..AppOptions::default()
        };
        crate::mac::use_sf_symbols();
        if flow == "first" {
            configure(Config {
                dir,
                name: None,
                server: None,
                media: Some(Box::new(crate::support::drive::Silent::default())),
                video: None,
                at_login: || false,
                check_updates: false,
            });
            return run_app(AppSource::Rust(Root::of::<First>()), options);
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
        peers[1].say("小周也来");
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
        *VIDEO.lock().unwrap() = Some(video.clone());
        configure(Config {
            dir,
            name: Some("林舟".into()),
            server: Some(Invite {
                addr: addr.to_string(),
                key,
                token: Some(peers[0].invite()),
                channel: None,
            }),
            media: Some(Box::new(crate::support::drive::Silent::default())),
            video: Some(std::sync::Arc::new(video)),
            at_login: || false,
            check_updates: false,
        });
        let root = if flow == "settings" {
            Root::of::<Settings>()
        } else {
            Root::of::<Probe>()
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
