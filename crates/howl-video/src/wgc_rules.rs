//! The rules of the Windows video that need no Windows, so that tests run
//! them on any host: which windows a share may show, how a u32 names a
//! window or a monitor, where the frames go, what a failure means, and
//! which GPU the device goes on.

use std::sync::Mutex;
use std::time::Duration;

use crate::Error;
use crate::pace::Pacer;
use crate::sink::Sink;

const WS_EX_TOOLWINDOW: u32 = 0x80;

/// What Windows says about a top-level window.
pub(crate) struct Facts<'a> {
    pub visible: bool,
    /// DWMWA_CLOAKED: nonzero when the shell hides the window, as on
    /// another virtual desktop; such a window captures black.
    pub cloaked: u32,
    pub ex_style: u32,
    pub minimized: bool,
    pub title: &'a str,
    /// The window is its own root (GA_ROOT), not a child.
    pub root: bool,
    /// The desktop behind every window (GetShellWindow).
    pub shell: bool,
}

/// Whether a user would pick this window to share: one they can see and
/// that has frames to give.
pub(crate) fn shareable(w: &Facts) -> bool {
    w.visible
        && w.cloaked == 0
        && w.ex_style & WS_EX_TOOLWINDOW == 0
        && !w.minimized
        && !w.title.is_empty()
        && w.root
        && !w.shell
}

/// The u32 that names a window, or None for an HWND that needs more than
/// 32 bits. Windows keeps window handles 32 bits significant, sign
/// extended on 64-bit Windows, so that 32- and 64-bit processes can share
/// them; the check refuses a value that would name another window.
pub(crate) fn window_id(hwnd: isize) -> Option<u32> {
    let low = hwnd as i32;
    (low as isize == hwnd).then_some(low as u32)
}

pub(crate) fn hwnd_of(id: u32) -> isize {
    id as i32 as isize
}

/// What GDI says of a monitor attached now.
pub(crate) struct Attached {
    /// Its HMONITOR, which lasts only until the displays change.
    pub handle: isize,
    /// Its GDI device name, `\\.\DISPLAYn`, whose n may change after
    /// sleep, a dock, or a monitor that comes or goes.
    pub gdi: String,
    pub main: bool,
    /// Its top left corner on the desktop.
    pub place: (i32, i32),
}

/// What DisplayConfig says of the panel that a GDI display shows on.
pub(crate) struct Panel {
    pub gdi: String,
    /// The target's device path, the same while the panel stays on its
    /// port; empty for some virtual displays.
    pub path: String,
    /// The panel's own name, as `DELL U2720Q`; empty for many laptops'
    /// own panels.
    pub name: String,
}

/// A monitor a share may show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Monitor {
    /// What names it in a `Source`, the same for as long as it stays on
    /// its port, across sleep and other monitors coming or going.
    pub id: u32,
    pub handle: isize,
    pub name: String,
    pub main: bool,
}

/// The monitors attached now, left to right as the desktop places them,
/// each named by its panel's device path; a monitor with no panel's path
/// is named by its GDI name. Of a GDI display cloned onto several
/// panels, the first panel names it.
pub(crate) fn monitors(mut attached: Vec<Attached>, panels: &[Panel]) -> Vec<Monitor> {
    attached.sort_by_key(|a| a.place);
    (attached.into_iter())
        .map(|a| {
            let panel = panels.iter().find(|p| p.gdi.eq_ignore_ascii_case(&a.gdi));
            let key = panel.map_or("", |p| p.path.as_str());
            Monitor {
                id: stable_id(if key.is_empty() { &a.gdi } else { key }),
                handle: a.handle,
                name: panel.map_or_else(String::new, |p| p.name.trim().to_owned()),
                main: a.main,
            }
        })
        .collect()
}

/// FNV-1a of `key` with its case folded, as Windows compares device
/// paths without case.
fn stable_id(key: &str) -> u32 {
    (key.bytes().map(|b| b.to_ascii_lowercase())).fold(0x811c_9dc5_u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    })
}

/// The app's name: the file stem of the process's executable path.
pub(crate) fn app_of(image: &str) -> String {
    let file = image.rsplit(['\\', '/']).next().unwrap_or(image);
    match file.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem.to_owned(),
        _ => file.to_owned(),
    }
}

/// The size to remake the frame pool at, when what it shows no longer
/// fits its textures. A pool of no pixels fails, so an empty picture,
/// as of a window being minimized, keeps the old pool.
pub(crate) fn regrow(pool: (i32, i32), content: (i32, i32)) -> Option<(i32, i32)> {
    (content != pool && content.0 > 0 && content.1 > 0).then_some(content)
}

/// What a failed Windows call means, by its HRESULT.
pub(crate) fn refused(hr: i32) -> Error {
    match hr as u32 {
        // E_ACCESSDENIED
        0x8007_0005 => Error::Permission,
        // REGDB_E_CLASSNOTREG and E_NOINTERFACE: a Windows older than
        // the API; DXGI_ERROR_UNSUPPORTED: no GPU for it.
        0x8004_0154 | 0x8000_4002 | 0x887A_0004 => Error::Unsupported,
        _ => Error::System(hr),
    }
}

/// What a capture shows.
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Window,
    Monitor,
}

/// What it means when the system closes a capture. A window or monitor
/// that went away ends the share. A monitor still there starts its
/// capture again, as a change of the displays may close it: its handle
/// is new, its id the same. A window still there was ended by something
/// else.
pub(crate) fn closed(kind: Kind, still_there: bool) -> Error {
    match (kind, still_there) {
        (_, false) => Error::NoWindow,
        (Kind::Monitor, true) => Error::Turned,
        (Kind::Window, true) => Error::Stopped,
    }
}

/// Where a capture's frames go: the caller's sink, at most a frame rate.
pub(crate) struct Outlet<T> {
    pub sink: Sink<T>,
    /// Held through each frame, so the frames reach the sink in order.
    pacer: Mutex<Pacer>,
}

impl<T> Outlet<T> {
    pub(crate) fn new(fps: u32, sink: impl FnMut(Result<T, Error>) + Send + 'static) -> Self {
        Self {
            sink: Sink::new(sink),
            pacer: Mutex::new(Pacer::new(fps)),
        }
    }

    /// Hands the frame from `time` to the sink, unless it came early or
    /// the capture ended; `make` runs only for a frame that goes. A frame that fails to
    /// make ends the capture with its error.
    pub(crate) fn offer(&self, time: Duration, make: impl FnOnce() -> Result<T, Error>) {
        let mut pacer = crate::lock(&self.pacer);
        if self.sink.is_open() && pacer.admit(time) {
            match make() {
                Ok(frame) => self.sink.send(frame),
                Err(e) => self.sink.fail(e),
            }
        }
    }
}

/// What the choice of the GPU knows of one.
#[derive(Clone, Copy)]
pub(crate) struct Adapter {
    /// It drives the main display, where a share most often is.
    pub main: bool,
    /// It drives some display.
    pub screens: bool,
}

/// The device on one of `adapters`, in the system's order: the GPU that
/// drives the main display, then any other that drives a display, then
/// the rest, the first of them whose encoder starts. One device decodes,
/// shows and encodes, and a GPU that drives no display copies each
/// picture across to the one that does. Where no encoder starts, the
/// first device made still decodes and shows. `make` makes a device on a
/// GPU and `encodes` tries its encoder.
pub(crate) fn device<D>(
    adapters: &[Adapter],
    mut make: impl FnMut(usize) -> Option<D>,
    mut encodes: impl FnMut(&D) -> bool,
) -> Option<D> {
    let mut order: Vec<usize> = (0..adapters.len()).collect();
    order.sort_by_key(|&i| (!adapters[i].main, !adapters[i].screens));
    let mut first = None;
    for i in order {
        let Some(device) = make(i) else { continue };
        if encodes(&device) {
            return Some(device);
        }
        first.get_or_insert(device);
    }
    first
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn window(title: &str) -> Facts<'_> {
        Facts {
            visible: true,
            cloaked: 0,
            ex_style: 0x100,
            minimized: false,
            title,
            root: true,
            shell: false,
        }
    }

    #[test]
    fn a_user_shares_only_windows_they_can_see_and_name() {
        assert!(shareable(&window("Notepad")));
        let hidden: [fn(&mut Facts); 7] = [
            |w| w.visible = false,
            |w| w.cloaked = 2,
            |w| w.ex_style |= WS_EX_TOOLWINDOW,
            |w| w.minimized = true,
            |w| w.title = "",
            |w| w.root = false,
            |w| w.shell = true,
        ];
        for hide in hidden {
            let mut w = window("Notepad");
            hide(&mut w);
            assert!(!shareable(&w));
        }
    }

    #[test]
    fn a_window_number_names_the_same_window_back() {
        for hwnd in [0x0001_0A2C_isize, 0x7FFF_FFFE, -0x0002_0000, -1] {
            let id = window_id(hwnd).unwrap();
            assert_eq!(hwnd_of(id), hwnd);
        }
        assert_eq!(window_id(0x1_0000_0000), None, "it would name another");
        assert_eq!(window_id(0x8000_0000), None, "it would name another");
    }

    fn attached(handle: isize, n: u32, main: bool, left: i32) -> Attached {
        Attached {
            handle,
            gdi: format!(r"\\.\DISPLAY{n}"),
            main,
            place: (left, 0),
        }
    }

    fn panel(n: u32, path: &str, name: &str) -> Panel {
        Panel {
            gdi: format!(r"\\.\DISPLAY{n}"),
            path: path.into(),
            name: name.into(),
        }
    }

    const DELL: &str =
        r"\\?\DISPLAY#DEL40F4#5&2a6f4c9b&0&UID4352#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}";
    const LG: &str =
        r"\\?\DISPLAY#GSM5B09#5&2a6f4c9b&0&UID4353#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}";

    /// After sleep or a dock the GDI numbers and handles may swap: each
    /// monitor keeps its id, so a share or a pick stays on it.
    #[test]
    fn a_monitor_keeps_its_id_when_windows_numbers_it_anew() {
        let before = monitors(
            vec![attached(10, 1, true, 0), attached(11, 2, false, 2560)],
            &[panel(1, DELL, "DELL U2720Q"), panel(2, LG, "LG HDR 4K")],
        );
        let after = monitors(
            vec![attached(21, 2, true, 0), attached(20, 1, false, 2560)],
            &[panel(2, DELL, "DELL U2720Q"), panel(1, LG, "LG HDR 4K")],
        );
        assert_eq!(before.len(), 2);
        for m in &before {
            let same = after.iter().find(|a| a.id == m.id).expect("still there");
            assert_eq!((&same.name, same.main), (&m.name, m.main));
        }
        assert_ne!(before[0].id, before[1].id);
        assert_eq!(after[0].handle, 21, "the handle of now");
        let unplugged = monitors(vec![attached(30, 2, true, 0)], &[panel(2, LG, "LG HDR 4K")]);
        assert!(
            unplugged.iter().all(|m| m.id != before[0].id),
            "the DELL is gone"
        );
    }

    #[test]
    fn monitors_go_left_to_right_and_name_what_they_can() {
        let all = monitors(
            vec![
                attached(1, 1, true, 0),
                attached(2, 2, false, -1920),
                attached(3, 3, false, 2560),
            ],
            &[
                panel(1, DELL, " DELL U2720Q "),
                panel(1, LG, "clone"),
                panel(3, "", ""),
            ],
        );
        let names: Vec<_> = all
            .iter()
            .map(|m| (m.handle, m.name.as_str(), m.main))
            .collect();
        assert_eq!(
            names,
            [(2, "", false), (1, "DELL U2720Q", true), (3, "", false)]
        );
        let gdi = monitors(vec![attached(3, 3, false, 0)], &[]);
        assert_eq!(all[2].id, gdi[0].id, "no path: named by its GDI name");
        let case = monitors(
            vec![attached(1, 1, true, 0)],
            &[panel(1, &DELL.to_lowercase(), "")],
        );
        assert_eq!(case[0].id, all[1].id, "paths compare without case");
    }

    #[test]
    fn an_app_is_named_by_its_executable() {
        assert_eq!(
            app_of(r"C:\Program Files\Mozilla Firefox\firefox.exe"),
            "firefox"
        );
        assert_eq!(app_of(r"C:\Games\my.game.exe"), "my.game");
        assert_eq!(app_of("Code"), "Code");
    }

    #[test]
    fn the_pool_follows_the_picture_but_never_to_nothing() {
        assert_eq!(regrow((800, 600), (1024, 768)), Some((1024, 768)));
        assert_eq!(regrow((800, 600), (800, 600)), None);
        assert_eq!(regrow((800, 600), (0, 0)), None);
    }

    #[test]
    fn failures_say_what_the_user_can_do() {
        assert!(matches!(refused(0x8007_0005_u32 as i32), Error::Permission));
        assert!(matches!(
            refused(0x8004_0154_u32 as i32),
            Error::Unsupported
        ));
        let removed = 0x887A_0005_u32 as i32;
        assert!(matches!(refused(removed), Error::System(hr) if hr == removed));
        assert!(matches!(closed(Kind::Window, false), Error::NoWindow));
        assert!(matches!(closed(Kind::Window, true), Error::Stopped));
        assert!(matches!(closed(Kind::Monitor, false), Error::NoWindow));
        assert!(
            matches!(closed(Kind::Monitor, true), Error::Turned),
            "a monitor still there captures again"
        );
    }

    #[test]
    fn an_early_frame_is_dropped_before_it_is_made() {
        let got = Arc::new(Mutex::new(Vec::new()));
        let sink = got.clone();
        let outlet = Outlet::new(30, move |f: Result<u64, Error>| {
            sink.lock().unwrap().push(f.unwrap())
        });
        let mut made = Vec::new();
        for t in (0..6).map(|i| i * 16_667) {
            outlet.offer(Duration::from_micros(t), || {
                made.push(t);
                Ok(t)
            });
        }
        assert_eq!(made, [0, 33_334, 66_668]);
        assert_eq!(*got.lock().unwrap(), made);
    }

    #[test]
    fn a_frame_that_fails_to_make_ends_the_capture() {
        let errors = Arc::new(Mutex::new(0));
        let count = errors.clone();
        let outlet = Outlet::new(60, move |f: Result<u32, Error>| {
            assert!(f.is_err(), "no frame was made");
            *count.lock().unwrap() += 1;
        });
        outlet.offer(Duration::ZERO, || Err(Error::System(-1)));
        outlet.offer(Duration::from_secs(1), || Ok(2));
        outlet.sink.fail(Error::NoWindow);
        assert_eq!(*errors.lock().unwrap(), 1);
    }

    #[test]
    fn a_capture_that_ended_makes_no_more_frames() {
        let ends: [fn(&Outlet<u32>); 3] = [
            |o| o.sink.close(),
            |o| o.sink.fail(Error::NoWindow),
            |o| o.offer(Duration::ZERO, || Err(Error::System(-1))),
        ];
        for end in ends {
            let outlet = Outlet::new(60, |_: Result<u32, Error>| {});
            end(&outlet);
            let mut made = false;
            outlet.offer(Duration::from_secs(1), || {
                made = true;
                Ok(2)
            });
            assert!(!made);
        }
    }

    /// A desktop PC whose screen hangs on its graphics card, and a CPU
    /// GPU, adapter 0, that drives none.
    #[test]
    fn the_device_goes_on_the_gpu_of_the_main_display_whose_encoder_starts() {
        let gpu = |main, screens| Adapter { main, screens };
        let pc = [gpu(false, false), gpu(true, true)];
        let all = |_: &usize| true;
        assert_eq!(device(&pc, Some, all), Some(1));
        assert_eq!(
            device(&pc, Some, |&i| i == 0),
            Some(0),
            "else one that encodes"
        );
        assert_eq!(device(&pc, Some, |_| false), Some(1), "else the main one");
        let made = |i| (i == 0).then_some(i);
        assert_eq!(
            device(&pc, made, all),
            Some(0),
            "else one that makes a device"
        );
        let three = [gpu(false, false), gpu(false, true), gpu(true, true)];
        assert_eq!(device(&three, Some, |&i| i != 2), Some(1), "a screen first");
        assert_eq!(device(&[], Some, all), None);
    }
}
