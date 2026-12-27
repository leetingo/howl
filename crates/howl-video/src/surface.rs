//! The Android screens: howl-video.jar's view (`app.howl.video.Screen`, a
//! TextureView) and its surface, which the decoders draw into with no
//! copy. Each of `Shows` has a screen of its own, so a watch and the
//! preview show at once. One view shows a screen at a time: its newest
//! surface replaces the last.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};

use jni::objects::{GlobalRef, JObject, JValue};
use jni::sys::{jint, jlong};
use jni::{JNIEnv, JavaVM, NativeMethod};
use ndk_sys::{ANativeWindow, ANativeWindow_fromSurface, ANativeWindow_release};

use crate::{Error, Shows};

/// A surface to draw into. The last reference lets it go, so a codec
/// that holds one never draws into a released SurfaceTexture.
#[derive(Clone)]
pub(crate) struct Window(Arc<Held>);

struct Held {
    window: NonNull<ANativeWindow>,
    /// The view's Surface and SurfaceTexture, which the view leaves to be
    /// released here; a test's window has none.
    java: Option<[GlobalRef; 2]>,
}

// SAFETY: a native window's calls, and a global reference's, may come
// from any thread.
unsafe impl Send for Held {}
unsafe impl Sync for Held {}

impl Window {
    /// Takes over `window`'s reference, for a test's surface.
    #[cfg(test)]
    pub(crate) fn from_raw(window: NonNull<ANativeWindow>) -> Self {
        Self(Arc::new(Held { window, java: None }))
    }

    pub(crate) fn as_ptr(&self) -> *mut ANativeWindow {
        self.0.window.as_ptr()
    }

    /// How many hold the surface.
    #[cfg(test)]
    pub(crate) fn holders(&self) -> usize {
        Arc::strong_count(&self.0)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        // SAFETY: gives back this reference's count.
        unsafe { ANativeWindow_release(self.window.as_ptr()) };
        let java = self.java.iter().flatten();
        let Some(mut env) = VM.get().and_then(|vm| vm.attach_current_thread().ok()) else {
            return;
        };
        for object in java {
            if env.call_method(object, "release", "()V", &[]).is_err() {
                let _ = env.exception_clear();
            }
        }
    }
}

/// The surface the decoders draw into, and the view that shows it.
struct Slot {
    /// Counts the surfaces, so a decoder sees a new one.
    number: u64,
    shown: Option<Shown>,
    /// The decoders' outlets, told of each new surface.
    decoders: Vec<Weak<Out>>,
}

struct Shown {
    window: Window,
    /// The view that shows the surface; a test's surface has none.
    view: Option<GlobalRef>,
    /// What the view was last told to show, so it hears only of changes.
    size: Option<(i32, i32)>,
}

/// Each screen's slot, by `Shows`.
static SLOTS: [Mutex<Slot>; Shows::ALL.len()] = [const {
    Mutex::new(Slot {
        number: 0,
        shown: None,
        decoders: Vec::new(),
    })
}; Shows::ALL.len()];
/// Where the views live, for the calls from the decoders' threads.
static VM: OnceLock<JavaVM> = OnceLock::new();

fn slot(shows: Shows) -> MutexGuard<'static, Slot> {
    crate::lock(&SLOTS[shows as usize])
}

/// The screen of `Shows` with the view's number for it.
fn screen(number: jint) -> Option<Shows> {
    Shows::ALL.into_iter().find(|s| *s as jint == number)
}

/// The newest surface's number of the screen of `shows`, and the surface
/// while its view shows.
pub(crate) fn current(shows: Shows) -> (u64, Option<Window>) {
    let slot = slot(shows);
    (slot.number, slot.shown.as_ref().map(|s| s.window.clone()))
}

/// Gives a decoder's `out` an error as each new surface of the screen of
/// `shows` comes, while the decoder lives: one that comes after the last
/// went shows nothing until a keyframe, as the decoder let its codec go.
pub(crate) fn listen(shows: Shows, out: &Arc<Out>) {
    let mut slot = slot(shows);
    slot.decoders.retain(|d| d.strong_count() > 0);
    slot.decoders.push(Arc::downgrade(out));
}

/// Makes `window` the surface the decoders of the screen of `shows` draw
/// into, shown by `view`.
pub(crate) fn attach(shows: Shows, window: Window, view: Option<GlobalRef>) {
    let mut slot = slot(shows);
    slot.number += 1;
    let last = slot.shown.replace(Shown {
        window,
        view,
        size: None,
    });
    let decoders: Vec<_> = slot.decoders.iter().filter_map(Weak::upgrade).collect();
    // The last reference to a surface calls into Java, and an outlet runs
    // the watcher's code, which may take the slot.
    drop(slot);
    drop(last);
    for out in decoders {
        out(Err(Error::BadFrame));
    }
}

/// Where a decoder gives each picture, or the error of a frame that fails.
pub(crate) type Out = dyn Fn(Result<Picture, Error>) + Send + Sync;

/// A decoded picture, waiting in its decoder. The decoder draws it if the
/// screen shows it while the decoder hands it out, and else drops it.
pub struct Picture {
    pub(crate) width: i32,
    pub(crate) height: i32,
    pub(crate) shown: Arc<AtomicBool>,
}

impl Picture {
    pub fn width(&self) -> usize {
        self.width as usize
    }

    pub fn height(&self) -> usize {
        self.height as usize
    }
}

/// The screens a watched share and the preview show on. The app mounts
/// each one's view where it shows; the decoders draw into the view's
/// surface.
pub struct Screen;

const CLASS: &str = "app/howl/video/Screen";

impl Screen {
    /// A new view of the screen of `shows` in `context`, from the UI
    /// thread. It shows the pictures once the system gives it a surface.
    pub fn view(
        env: &mut JNIEnv<'_>,
        context: &JObject<'_>,
        shows: Shows,
    ) -> jni::errors::Result<GlobalRef> {
        let _ = VM.set(env.get_java_vm()?);
        let class = env.find_class(CLASS)?;
        let methods = [
            NativeMethod {
                name: "attach".into(),
                sig: "(ILandroid/view/Surface;Landroid/graphics/SurfaceTexture;)J".into(),
                fn_ptr: on_attach as *mut c_void,
            },
            NativeMethod {
                name: "detach".into(),
                sig: "(J)V".into(),
                fn_ptr: on_detach as *mut c_void,
            },
        ];
        env.register_native_methods(&class, &methods)?;
        let view = env.new_object(
            &class,
            "(Landroid/content/Context;I)V",
            &[JValue::Object(context), JValue::Int(shows as jint)],
        )?;
        env.new_global_ref(view)
    }

    /// Draws `picture` on the screen of `shows`, which its decoder was
    /// made for, from the thread its decoder gave it on, before that call
    /// returns.
    pub fn show(shows: Shows, picture: &Picture) {
        picture.shown.store(true, Ordering::Relaxed);
        tell(shows, (picture.width, picture.height));
    }

    /// The screen of `shows` shows nothing until the next picture.
    pub fn clear(shows: Shows) {
        tell(shows, (0, 0));
    }
}

/// Tells the view of the screen of `shows` the size of what it shows, 0
/// for nothing.
fn tell(shows: Shows, size: (i32, i32)) {
    let mut slot = slot(shows);
    let Some(shown) = slot.shown.as_mut().filter(|s| s.size != Some(size)) else {
        return;
    };
    let Some(view) = &shown.view else {
        return;
    };
    let Some(mut env) = VM.get().and_then(|vm| vm.attach_current_thread().ok()) else {
        return;
    };
    let told = env.call_method(
        view,
        "show",
        "(II)V",
        &[JValue::Int(size.0), JValue::Int(size.1)],
    );
    if told.is_ok() {
        shown.size = Some(size);
    } else if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
}

/// Takes the new surface of the view of screen `number`, and its
/// SurfaceTexture to release once no decoder draws into it. Gives the
/// view its hold on the surface, or 0 when it takes none.
extern "system" fn on_attach(
    env: JNIEnv<'_>,
    view: JObject<'_>,
    number: jint,
    surface: JObject<'_>,
    texture: JObject<'_>,
) -> jlong {
    let Some(shows) = screen(number) else {
        return 0;
    };
    let refs = (
        env.new_global_ref(view),
        env.new_global_ref(&surface),
        env.new_global_ref(texture),
    );
    let (Ok(view), Ok(surface), Ok(texture)) = refs else {
        return 0;
    };
    // SAFETY: `surface` is the live Surface the view just made.
    let window = unsafe {
        ANativeWindow_fromSurface(env.get_raw().cast(), surface.as_obj().as_raw().cast())
    };
    let Some(window) = NonNull::new(window) else {
        return 0;
    };
    let window = Window(Arc::new(Held {
        window,
        java: Some([surface, texture]),
    }));
    attach(shows, window.clone(), Some(view));
    Box::into_raw(Box::new((shows, window))) as jlong
}

/// Gives back the view's hold on its surface, which is going. A decoder
/// may still draw into it, until it sees no surface.
extern "system" fn on_detach(_: JNIEnv<'_>, _: JObject<'_>, held: jlong) {
    // SAFETY: `held` is what `on_attach` gave the view, which gives it
    // back once.
    let (shows, window) = *unsafe { Box::from_raw(held as *mut (Shows, Window)) };
    let mut slot = slot(shows);
    let shown = (slot.shown.as_ref()).is_some_and(|s| Arc::ptr_eq(&s.window.0, &window.0));
    let gone = if shown {
        slot.number += 1;
        slot.shown.take()
    } else {
        None
    };
    // The last reference to a surface calls into Java.
    drop(slot);
    drop((gone, window));
}

/// Takes the surface of the screen of `shows` away, as a view that goes
/// does.
#[cfg(test)]
pub(crate) fn detach(shows: Shows) {
    let mut slot = slot(shows);
    slot.number += 1;
    slot.shown = None;
}
