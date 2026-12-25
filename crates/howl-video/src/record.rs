//! What an Android share records, through howl-video.jar: the screen the
//! user let it record (`app.howl.video.Consent` asks, and
//! `app.howl.video.Projection` records in a foreground service), or a
//! camera (`app.howl.video.Lens`). Each draws through a relay
//! (`app.howl.video.Relay`) on the GPU into the encoder's input surface. The screen's recording lives from the share's start to its
//! end, across the encoders that come and go as watchers do, since one
//! answer of the user allows one recording. The sound the phone plays
//! comes from that recording too (`app.howl.video.Playback`).

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError, Weak};
use std::time::Duration;

use jni::objects::{GlobalRef, JClass, JFloatArray, JIntArray, JObject, JValue};
use jni::sys::{jboolean, jint, jlong};
use jni::{JNIEnv, JavaVM, NativeMethod};
use ndk_sys::ANativeWindow_toSurface;

use crate::mediacodec::Compressor;
use crate::pace::admit_nanos;
use crate::place::{blocks, place, quarter};
use crate::rate::ceiling;
use crate::sink::Sink;
use crate::size::fit;
use crate::{
    Codec, Encoded, Error, Frame, Layout, Lens, Pick, ShareNotice, Source, camera_size, lock,
};

/// How long an encoder waits for the screen's recording to start.
const START: Duration = Duration::from_secs(5);
/// The camera's preset gives this many pictures a second.
const CAMERA_FPS: u32 = 30;

/// Where a share's frames go.
type Out = Box<dyn FnMut(Result<Encoded, Error>) + Send>;
/// `Activity.RESULT_OK`.
const RESULT_OK: jint = -1;
/// What `Lens.check` and `Lens.failed` say.
const DENIED: jint = 1;
const MISSING: jint = 2;

/// The app's context and the jar's classes, with their native methods.
struct Bridge {
    vm: JavaVM,
    context: GlobalRef,
    consent: GlobalRef,
    projection: GlobalRef,
    relay: GlobalRef,
    lens: GlobalRef,
    playback: GlobalRef,
}

/// None outside an app, as in a test binary.
fn bridge() -> Option<&'static Bridge> {
    static BRIDGE: OnceLock<Option<Bridge>> = OnceLock::new();
    BRIDGE.get_or_init(Bridge::new).as_ref()
}

impl Bridge {
    fn new() -> Option<Self> {
        let ctx = catch_unwind(ndk_context::android_context).ok()?;
        if ctx.vm().is_null() || ctx.context().is_null() {
            return None;
        }
        // SAFETY: ndk_context holds the process's VM for its life.
        let vm = unsafe { JavaVM::from_raw(ctx.vm().cast()) }.ok()?;
        let mut env = vm.attach_current_thread().ok()?;
        let made = env.with_local_frame(16, |env| -> jni::errors::Result<_> {
            // SAFETY: ndk_context holds a global reference to the app's
            // context.
            let context = unsafe { JObject::from_raw(ctx.context().cast()) };
            // A thread the app made finds only the system's classes; the
            // app's class loader finds the jar's.
            let loader =
                (env.call_method(&context, "getClassLoader", "()Ljava/lang/ClassLoader;", &[]))?
                    .l()?;
            let mut load = |name: &str, natives: &[(&str, &str, *mut c_void)]| {
                let name = env.new_string(name)?;
                let class = (env.call_method(
                    &loader,
                    "loadClass",
                    "(Ljava/lang/String;)Ljava/lang/Class;",
                    &[JValue::Object(&name)],
                ))?
                .l()?;
                let methods: Vec<NativeMethod> = (natives.iter())
                    .map(|&(name, sig, fn_ptr)| NativeMethod {
                        name: name.into(),
                        sig: sig.into(),
                        fn_ptr,
                    })
                    .collect();
                if !methods.is_empty() {
                    env.register_native_methods(<&JClass<'_>>::from(&class), &methods)?;
                }
                env.new_global_ref(class)
            };
            let consent = load(
                "app.howl.video.Consent",
                &[(
                    "consented",
                    "(ILandroid/content/Intent;)V",
                    on_consented as *mut c_void,
                )],
            )?;
            let projection = load(
                "app.howl.video.Projection",
                &[
                    ("started", "(Z)V", on_started as *mut c_void),
                    ("stopped", "()V", on_stopped as *mut c_void),
                    ("fit", "(III)[I", on_fit as *mut c_void),
                    ("resized", "(II)V", on_resized as *mut c_void),
                ],
            )?;
            let relay = load(
                "app.howl.video.Relay",
                &[
                    ("pace", "(IJJ)J", on_pace as *mut c_void),
                    ("place", "([FIIIII[F)V", on_place as *mut c_void),
                ],
            )?;
            let lens = load(
                "app.howl.video.Lens",
                &[
                    ("failed", "(JI)V", on_failed as *mut c_void),
                    ("reshape", "(J)V", on_reshape as *mut c_void),
                    ("quarter", "(II)I", on_quarter as *mut c_void),
                ],
            )?;
            let playback = load(
                "app.howl.video.Playback",
                &[("heard", "(J[FI)V", on_heard as *mut c_void)],
            )?;
            Ok((
                env.new_global_ref(&context)?,
                consent,
                projection,
                relay,
                lens,
                playback,
            ))
        });
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
        }
        let (context, consent, projection, relay, lens, playback) = made.ok()?;
        drop(env);
        Some(Self {
            vm,
            context,
            consent,
            projection,
            relay,
            lens,
            playback,
        })
    }

    /// Runs `f` on this thread's JNI env; a Java exception is an error.
    fn with_env<R>(
        &self,
        f: impl FnOnce(&mut JNIEnv<'_>) -> jni::errors::Result<R>,
    ) -> Result<R, Error> {
        let mut env = self
            .vm
            .attach_current_thread()
            .map_err(|_| Error::System(-1))?;
        let result = env.with_local_frame(16, f);
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
        }
        result.map_err(|_| Error::System(-1))
    }

    fn class(class: &GlobalRef) -> &JClass<'static> {
        <&JClass<'_>>::from(class.as_obj())
    }

    fn context(&self) -> JValue<'_, '_> {
        JValue::Object(self.context.as_obj())
    }

    fn call_void(&self, obj: &JObject<'_>, method: &str) -> Result<(), Error> {
        self.with_env(|env| env.call_method(obj, method, "()V", &[]).map(drop))
    }

    /// The projection draws into `surface` from now on (`attach`), or
    /// into nothing if it drew into it (`detach`).
    fn project(&self, method: &str, surface: &GlobalRef) {
        let _ = self.with_env(|env| {
            env.call_static_method(
                Self::class(&self.projection),
                method,
                "(Landroid/view/Surface;)V",
                &[JValue::Object(surface.as_obj())],
            )
            .map(drop)
        });
    }

    /// A Java Surface of the encoder's input surface.
    fn surface_of(&self, compressor: &Compressor) -> Result<GlobalRef, Error> {
        self.with_env(|env| {
            // SAFETY: the window is the compressor's, alive while it is;
            // the Surface takes its own reference.
            let surface = unsafe {
                JObject::from_raw(
                    ANativeWindow_toSurface(env.get_raw().cast(), compressor.window()).cast(),
                )
            };
            env.new_global_ref(surface)
        })
    }
}

/// The words of the notification that shows while the screen records:
/// its channel's name and its title.
static NOTICE: Mutex<(String, String)> = Mutex::new((String::new(), String::new()));

/// Sets what the notification says while the screen records: from the
/// next recording on, and at once on the one that runs.
pub fn set_share_notice(notice: ShareNotice<'_>) {
    *lock(&NOTICE) = (notice.channel.to_owned(), notice.title.to_owned());
    if let Some(bridge) = bridge() {
        let _ = bridge.with_env(|env| {
            let channel = env.new_string(notice.channel)?;
            let title = env.new_string(notice.title)?;
            env.call_static_method(
                Bridge::class(&bridge.projection),
                "setNotice",
                "(Ljava/lang/String;Ljava/lang/String;)V",
                &[JValue::Object(&channel), JValue::Object(&title)],
            )
            .map(drop)
        });
    }
}

/// Whether the system's question of what to record can show.
pub fn picks_screen() -> bool {
    bridge().is_some()
}

/// How many cameras a camera share switches among: two where the front
/// and the back lens open different cameras, one where either takes the
/// other's, none outside an app.
pub fn cameras() -> usize {
    let Some(bridge) = bridge() else {
        return 0;
    };
    let count = bridge.with_env(|env| {
        let lens = Bridge::class(&bridge.lens);
        let args = [bridge.context()];
        env.call_static_method(lens, "count", "(Landroid/content/Context;)I", &args)?
            .i()
    });
    count.map_or(0, |n| n.max(0) as usize)
}

/// The app asks for `CAMERA` itself, before it shares a camera; a camera
/// it may not use fails as the share starts.
pub fn allow_camera(done: impl FnOnce(Result<(), Error>) + Send + 'static) {
    done(Ok(()));
}

type Picking = Box<dyn FnOnce(Result<Option<Pick>, Error>) + Send>;

/// The pick the user has yet to answer.
static PICKING: Mutex<Option<Picking>> = Mutex::new(None);
/// Counts the picks, so a share names the answer it records with.
static PICKS: AtomicU32 = AtomicU32::new(0);

/// The user's leave to record the screen, by its pick's number, until a
/// share starts recording with it or the next pick replaces it.
struct Grant {
    pick: u32,
    code: jint,
    data: GlobalRef,
}

static GRANT: Mutex<Option<Grant>> = Mutex::new(None);

/// Asks the user to let Howl record the screen. `done` gets
/// `Source::Screen` with the pick's number once they do, `None` once they
/// do not; a newer pick ends this one with `None`.
pub fn pick(done: impl FnOnce(Result<Option<Pick>, Error>) + Send + 'static) {
    let Some(bridge) = bridge() else {
        return done(Err(Error::Unsupported));
    };
    let older = lock(&PICKING).replace(Box::new(done));
    if let Some(older) = older {
        older(Ok(None));
    }
    let asked = bridge.with_env(|env| {
        env.call_static_method(
            Bridge::class(&bridge.consent),
            "ask",
            "(Landroid/content/Context;)V",
            &[bridge.context()],
        )
        .map(drop)
    });
    if let Err(e) = asked
        && let Some(done) = lock(&PICKING).take()
    {
        done(Err(e));
    }
}

extern "system" fn on_consented(env: JNIEnv<'_>, _: JClass<'_>, code: jint, data: JObject<'_>) {
    let Some(done) = lock(&PICKING).take() else {
        return;
    };
    if code != RESULT_OK || data.is_null() {
        return done(Ok(None));
    }
    let Ok(data) = env.new_global_ref(&data) else {
        return done(Err(Error::System(-1)));
    };
    let pick = PICKS.fetch_add(1, Ordering::Relaxed) + 1;
    *lock(&GRANT) = Some(Grant { pick, code, data });
    let size = bridge().ok_or(Error::Unsupported).and_then(screen);
    let picked = size.map(|[w, h, _]| {
        Some(Pick {
            source: Source::Screen(pick),
            size: (w, h),
        })
    });
    // The answer runs the app's code, which must not unwind into Java.
    let _ = catch_unwind(AssertUnwindSafe(|| done(picked)));
}

type Stopped = Box<dyn FnOnce(Error) + Send>;

enum Phase {
    Starting,
    Running,
    /// And why.
    Ended(Error),
}

/// The screen's recording.
struct Shot {
    pick: u32,
    phase: Phase,
    size: (u32, u32),
    /// Told once if the system ends the recording.
    stopped: Option<Stopped>,
    /// The running encoder's, which the end of the recording ends too.
    sink: Weak<Sink<Frame>>,
}

impl Shot {
    /// The size of a recording that runs.
    fn size(&self) -> Result<(u32, u32), Error> {
        match self.phase {
            Phase::Running => Ok(self.size),
            Phase::Ended(why) => Err(why),
            Phase::Starting => Err(Error::Stopped),
        }
    }
}

static SCREEN: Mutex<Option<Shot>> = Mutex::new(None);
/// Each change of the recording's phase, for an encoder that waits for it
/// to start.
static CHANGED: Condvar = Condvar::new();

/// Records the screen while `goal` names the pick that let it, and stops
/// the recording once it names another source or none. See the crate's
/// `hold`.
pub fn hold(goal: Option<&Source>, stopped: impl FnOnce(Error) + Send + 'static) {
    let want = match goal {
        Some(&Source::Screen(pick)) => Some(pick),
        _ => None,
    };
    let mut screen = lock(&SCREEN);
    if let Some(shot) = screen.as_mut().filter(|s| Some(s.pick) == want) {
        if let Phase::Ended(why) = shot.phase {
            drop(screen);
            stopped(why);
        } else {
            shot.stopped = Some(Box::new(stopped));
        }
        return;
    }
    let old = screen.take();
    CHANGED.notify_all();
    let Some(bridge) = bridge() else {
        return;
    };
    if old.is_some() {
        let _ = bridge.with_env(|env| {
            env.call_static_method(
                Bridge::class(&bridge.projection),
                "stop",
                "(Landroid/content/Context;)V",
                &[bridge.context()],
            )
            .map(drop)
        });
    }
    let Some(pick) = want else {
        return;
    };
    let Some(grant) = lock(&GRANT).take_if(|g| g.pick == pick) else {
        // An answer used up, such as by a share that ended.
        drop(screen);
        return stopped(Error::Stopped);
    };
    match record(bridge, &grant) {
        Ok(size) => {
            *screen = Some(Shot {
                pick,
                phase: Phase::Starting,
                size,
                stopped: Some(Box::new(stopped)),
                sink: Weak::new(),
            });
        }
        Err(e) => {
            drop(screen);
            stopped(e);
        }
    }
}

/// The screen's real width, height and density.
fn screen(bridge: &Bridge) -> Result<[u32; 3], Error> {
    bridge.with_env(|env| {
        let screen = (env.call_static_method(
            Bridge::class(&bridge.projection),
            "screen",
            "(Landroid/content/Context;)[I",
            &[bridge.context()],
        ))?
        .l()?;
        let mut real = [0; 3];
        env.get_int_array_region(JIntArray::from(screen), 0, &mut real)?;
        Ok(real.map(|n| n.max(1) as u32))
    })
}

/// The width, height and density that a screen of `width` by `height`
/// pixels is recorded at: H.264 takes the least of every codec, so any
/// share scales down from this.
fn recorded([width, height, dpi]: [u32; 3]) -> [u32; 3] {
    let (w, h) = fit(f64::from(width), f64::from(height), None, Codec::H264);
    let dpi = u64::from(dpi) * u64::from(w) / u64::from(width);
    [w, h, dpi.max(1) as u32]
}

/// Starts recording the screen with `grant`, at the size a share has.
fn record(bridge: &Bridge, grant: &Grant) -> Result<(u32, u32), Error> {
    let [w, h, dpi] = recorded(screen(bridge)?);
    bridge.with_env(|env| {
        let (channel, title) = {
            let notice = lock(&NOTICE);
            (env.new_string(&notice.0)?, env.new_string(&notice.1)?)
        };
        env.call_static_method(
            Bridge::class(&bridge.projection),
            "start",
            "(Landroid/content/Context;ILandroid/content/Intent;IIILjava/lang/String;Ljava/lang/String;)V",
            &[
                bridge.context(),
                JValue::Int(grant.code),
                JValue::Object(grant.data.as_obj()),
                JValue::Int(w as i32),
                JValue::Int(h as i32),
                JValue::Int(dpi as i32),
                JValue::Object(&channel),
                JValue::Object(&title),
            ],
        )?;
        Ok((w, h))
    })
}

extern "system" fn on_started(_: JNIEnv<'_>, _: JClass<'_>, ok: jboolean) {
    let mut screen = lock(&SCREEN);
    let Some(shot) = screen
        .as_mut()
        .filter(|s| matches!(s.phase, Phase::Starting))
    else {
        return;
    };
    CHANGED.notify_all();
    if ok != 0 {
        shot.phase = Phase::Running;
        return;
    }
    let why = Error::System(-1);
    shot.phase = Phase::Ended(why);
    let stopped = shot.stopped.take();
    drop(screen);
    if let Some(stopped) = stopped {
        let _ = catch_unwind(AssertUnwindSafe(|| stopped(why)));
    }
}

/// `recorded`, for a screen or an app that turned.
extern "system" fn on_fit<'a>(
    env: JNIEnv<'a>,
    _: JClass<'a>,
    width: jint,
    height: jint,
    dpi: jint,
) -> JIntArray<'a> {
    let fits = recorded([width, height, dpi].map(|n| n.max(1) as u32)).map(|n| n as jint);
    let made = env.new_int_array(3).and_then(|array| {
        env.set_int_array_region(&array, 0, &fits)?;
        Ok(array)
    });
    // A failed call left its exception, which Java then throws.
    made.unwrap_or_else(|_| JObject::null().into())
}

/// The recording took a new size, as the phone turned: the encoder that
/// runs ends, and the next one starts at that size.
extern "system" fn on_resized(_: JNIEnv<'_>, _: JClass<'_>, width: jint, height: jint) {
    let mut screen = lock(&SCREEN);
    let Some(shot) = screen.as_mut() else {
        return;
    };
    shot.size = (width.max(1) as u32, height.max(1) as u32);
    let sink = shot.sink.upgrade();
    drop(screen);
    if let Some(sink) = sink {
        sink.fail(Error::Turned);
    }
}

/// The system ended the recording: the screen locked, or the user stopped
/// it in the system's controls.
extern "system" fn on_stopped(_: JNIEnv<'_>, _: JClass<'_>) {
    let mut screen = lock(&SCREEN);
    let Some(shot) = screen.as_mut() else {
        return;
    };
    shot.phase = Phase::Ended(Error::Stopped);
    let (stopped, sink) = (shot.stopped.take(), shot.sink.upgrade());
    CHANGED.notify_all();
    drop(screen);
    if let Some(sink) = sink {
        sink.fail(Error::Stopped);
    }
    if let Some(stopped) = stopped {
        let _ = catch_unwind(AssertUnwindSafe(|| stopped(Error::Stopped)));
    }
}

/// What draws into an encoder's surface.
enum Feed {
    None,
    /// The relay the screen's recording draws into, and its input.
    Screen {
        relay: GlobalRef,
        input: GlobalRef,
    },
    /// The camera, and the lens's hold on the sink, which it passes to
    /// `failed` and `reshape`.
    Lens {
        lens: GlobalRef,
        handle: *mut Weak<Sink<Frame>>,
    },
}

impl Feed {
    /// What draws the last picture again.
    fn drawer(&self) -> Option<&GlobalRef> {
        match self {
            Feed::None => None,
            Feed::Screen { relay, .. } => Some(relay),
            Feed::Lens { lens, .. } => Some(lens),
        }
    }
}

/// The screen records into one encoder's surface, so a share has one
/// layer.
pub const LAYERS: usize = 1;
/// The most pictures a second a share here captures and encodes.
pub const MOST_FPS: u32 = 60;

/// Records a source and encodes it until dropped. Dropping it waits for
/// the camera to close, some tens of milliseconds.
pub struct Encoder {
    sink: Arc<Sink<Frame>>,
    feed: Feed,
    surface: GlobalRef,
    // Stops after the feed stopped drawing into its surface.
    compressor: Compressor,
}

// SAFETY: the lens's handle is only freed, once, as the encoder drops,
// after the lens closed; the rest may be used from any thread.
unsafe impl Send for Encoder {}

impl Encoder {
    /// Starts recording `source` and encoding it with `codec` in the top
    /// layer of `layout`: the screen's recording draws into one encoder's
    /// surface. Each frame goes to `out` on a thread of the encoder's, in
    /// order. An error goes there when the recording stops by itself, and
    /// nothing follows it. Once the encoder is dropped, `out` gets
    /// nothing.
    pub fn start(
        source: &Source,
        codec: Codec,
        layout: &Layout,
        out: impl FnMut(Result<Encoded, Error>) + Send + 'static,
    ) -> Result<Self, Error> {
        let bridge = bridge().ok_or(Error::Unsupported)?;
        let largest = layout.boxes.first().copied().flatten();
        let out = Box::new(out);
        match *source {
            Source::Screen(pick) => Self::screen(bridge, pick, codec, largest, layout, out),
            Source::Camera(lens) => Self::camera(bridge, lens, codec, layout, out),
            Source::Window(_) => Err(Error::Unsupported),
            #[cfg(feature = "measure")]
            Source::Synthetic { .. } => Err(Error::Unsupported),
        }
    }

    /// It runs one layer.
    pub fn layers(&self) -> usize {
        1
    }

    /// Makes a keyframe at once, of the last picture again: a still
    /// screen gives no next one.
    pub fn keyframe(&self, _layer: u8) {
        self.compressor.keyframe();
        if let (Some(bridge), Some(drawer)) = (bridge(), self.feed.drawer()) {
            let _ = bridge.call_void(drawer, "redraw");
        }
    }

    /// Encodes the next frames at `bps`, at most the rate the picture's
    /// size is given.
    pub fn bitrate(&self, _layer: u8, bps: u32) {
        self.compressor.bitrate(bps);
    }

    /// Its one layer always encodes.
    pub fn pause(&self, _layer: u8, _paused: bool) {}

    /// The sink of one layer of `size`, into `out`.
    fn sink(size: (u32, u32), mut out: Out) -> Arc<Sink<Frame>> {
        Arc::new(Sink::new(move |made: Result<Frame, Error>| {
            out(made.map(|frame| Encoded {
                frame,
                layer: 0,
                size,
            }));
        }))
    }

    fn new(bridge: &Bridge, compressor: Compressor, sink: Arc<Sink<Frame>>) -> Result<Self, Error> {
        Ok(Self {
            surface: bridge.surface_of(&compressor)?,
            sink,
            feed: Feed::None,
            compressor,
        })
    }

    fn screen(
        bridge: &Bridge,
        pick: u32,
        codec: Codec,
        largest: Option<(u32, u32)>,
        layout: &Layout,
        out: Out,
    ) -> Result<Self, Error> {
        let recorded = running(pick)?;
        let size = blocks(fit(
            f64::from(recorded.0),
            f64::from(recorded.1),
            largest,
            codec,
        ));
        let sink = Self::sink(size, out);
        let most = ceiling(size, size, layout.fps, layout.bitrate);
        let compressor = Compressor::new(codec, size, layout.fps, most, sink.clone())?;
        let mut encoder = Self::new(bridge, compressor, sink)?;
        let started = bridge.with_env(|env| {
            let relay = (env.call_static_method(
                Bridge::class(&bridge.relay),
                "start",
                "(Landroid/view/Surface;IIIII)Lapp/howl/video/Relay;",
                &[
                    JValue::Object(encoder.surface.as_obj()),
                    JValue::Int(size.0 as i32),
                    JValue::Int(size.1 as i32),
                    JValue::Int(recorded.0 as i32),
                    JValue::Int(recorded.1 as i32),
                    JValue::Int(layout.fps as i32),
                ],
            ))?
            .l()?;
            if relay.is_null() {
                return Ok(None);
            }
            let input = (env.call_method(&relay, "input", "()Landroid/view/Surface;", &[]))?.l()?;
            Ok(Some((
                env.new_global_ref(relay)?,
                env.new_global_ref(input)?,
            )))
        })?;
        let (relay, input) = started.ok_or(Error::Unsupported)?;
        let attach = input.clone();
        encoder.feed = Feed::Screen { relay, input };
        let turned = {
            let mut screen = lock(&SCREEN);
            let shot = screen.as_mut().filter(|s| s.pick == pick);
            let shot = shot.ok_or(Error::Stopped)?;
            shot.sink = Arc::downgrade(&encoder.sink);
            shot.size()? != recorded
        };
        if turned {
            // The phone turned while it was made.
            encoder.sink.fail(Error::Turned);
        }
        bridge.project("attach", &attach);
        Ok(encoder)
    }

    fn camera(
        bridge: &Bridge,
        lens: Lens,
        codec: Codec,
        layout: &Layout,
        out: Out,
    ) -> Result<Self, Error> {
        let front = lens == Lens::Front;
        let lens = Bridge::class(&bridge.lens);
        let (ready, portrait) = bridge.with_env(|env| {
            let args = [bridge.context(), JValue::Bool(front.into())];
            let ready =
                env.call_static_method(lens, "check", "(Landroid/content/Context;Z)I", &args)?;
            let portrait =
                env.call_static_method(lens, "portrait", "(Landroid/content/Context;Z)Z", &args)?;
            Ok((ready.i()?, portrait.z()?))
        })?;
        match ready {
            DENIED => return Err(Error::Permission),
            MISSING => return Err(Error::Unsupported),
            _ => {}
        }
        let (width, height) = camera_size(portrait);
        let sink = Self::sink((width, height), out);
        let fps = layout.fps.min(CAMERA_FPS);
        let most = ceiling((width, height), (width, height), fps, layout.bitrate);
        let compressor = Compressor::new(codec, (width, height), fps, most, sink.clone())?;
        let mut encoder = Self::new(bridge, compressor, sink)?;
        let handle = Box::into_raw(Box::new(Arc::downgrade(&encoder.sink)));
        // A lens that runs holds the handle until it closes.
        let mut held = false;
        let opened = bridge.with_env(|env| {
            let lens = env.call_static_method(
                lens,
                "open",
                "(Landroid/content/Context;ZLandroid/view/Surface;IIIJ)Lapp/howl/video/Lens;",
                &[
                    bridge.context(),
                    JValue::Bool(front.into()),
                    JValue::Object(encoder.surface.as_obj()),
                    JValue::Int(width as i32),
                    JValue::Int(height as i32),
                    JValue::Int(fps as i32),
                    JValue::Long(handle as jlong),
                ],
            )?;
            let lens = lens.l()?;
            if lens.is_null() {
                return Ok(None);
            }
            held = true;
            let kept = env.new_global_ref(&lens);
            if kept.is_err() {
                held = !end(env, &lens, "close");
            }
            kept.map(Some)
        });
        match opened {
            Ok(Some(lens)) => {
                encoder.feed = Feed::Lens { lens, handle };
                Ok(encoder)
            }
            other => {
                // A lens that may still run keeps its handle.
                if !held {
                    // SAFETY: no lens holds the handle.
                    drop(unsafe { Box::from_raw(handle) });
                }
                Err(other.err().unwrap_or(Error::Unsupported))
            }
        }
    }
}

/// The size of the screen's recording that `pick` started, once it runs.
fn running(pick: u32) -> Result<(u32, u32), Error> {
    let screen = lock(&SCREEN);
    let (screen, _) = CHANGED
        .wait_timeout_while(screen, START, |s| {
            s.as_ref()
                .is_some_and(|s| s.pick == pick && matches!(s.phase, Phase::Starting))
        })
        .unwrap_or_else(PoisonError::into_inner);
    let shot = screen.as_ref().filter(|s| s.pick == pick);
    shot.ok_or(Error::Stopped)?.size()
}

impl Drop for Encoder {
    fn drop(&mut self) {
        self.sink.close();
        let Some(bridge) = bridge() else {
            return;
        };
        match std::mem::replace(&mut self.feed, Feed::None) {
            Feed::None => {}
            Feed::Screen { relay, input } => {
                bridge.project("detach", &input);
                let _ = bridge.call_void(&relay, "close");
            }
            Feed::Lens { lens, handle } => {
                // A lens that may still run keeps its handle.
                if bridge.call_void(&lens, "close").is_ok() {
                    // SAFETY: the lens closed, so it gives the handle back
                    // no more.
                    drop(unsafe { Box::from_raw(handle) });
                }
            }
        }
        let _ = bridge.call_void(&self.surface, "release");
    }
}

/// Ends what a Java object runs with its `method`, `close` or `stop`,
/// which returns once it no longer calls back. A pending exception, such
/// as the one of a failed call before, is cleared first, as JNI calls
/// nothing while one is pending. Whether it ended.
fn end(env: &mut JNIEnv<'_>, object: &JObject<'_>, method: &str) -> bool {
    let _ = env.exception_clear();
    env.call_method(object, method, "()V", &[]).is_ok()
}

/// The relay's pacer: `admit_nanos` for the state the relay keeps, with a
/// wait as a negative number.
extern "system" fn on_pace(
    _: JNIEnv<'_>,
    _: JClass<'_>,
    fps: jint,
    due: jlong,
    time: jlong,
) -> jlong {
    admit_nanos(fps.max(1) as u32, due, time).unwrap_or_else(|wait| -wait)
}

/// The relay's placement of a picture: `place`, into `mvp`.
#[allow(clippy::too_many_arguments, reason = "a JNI method's arguments")]
extern "system" fn on_place(
    env: JNIEnv<'_>,
    _: JClass<'_>,
    st: JFloatArray<'_>,
    in_width: jint,
    in_height: jint,
    width: jint,
    height: jint,
    degrees: jint,
    mvp: JFloatArray<'_>,
) {
    let mut transform = [0.0; 16];
    if env.get_float_array_region(&st, 0, &mut transform).is_err() {
        return;
    }
    let size = |w: jint, h: jint| (w.max(1) as u32, h.max(1) as u32);
    let placed = place(
        &transform,
        size(in_width, in_height),
        size(width, height),
        degrees.rem_euclid(360) as u32,
    );
    let _ = env.set_float_array_region(&mvp, 0, &placed);
}

/// The lens's rule of how the phone is held: `quarter`.
extern "system" fn on_quarter(_: JNIEnv<'_>, _: JClass<'_>, degrees: jint, turned: jint) -> jint {
    let [degrees, turned] = [degrees, turned].map(|d| d.rem_euclid(360) as u32);
    quarter(degrees, turned) as jint
}

/// The phone turned between portrait and landscape: the share's shape no
/// longer fits.
extern "system" fn on_reshape(_: JNIEnv<'_>, _: JObject<'_>, handle: jlong) {
    // SAFETY: as in `on_failed`.
    let sink = unsafe { &*(handle as *const Weak<Sink<Frame>>) };
    if let Some(sink) = sink.upgrade() {
        sink.fail(Error::Turned);
    }
}

/// The camera cannot go on: it may not open, or there is none.
extern "system" fn on_failed(_: JNIEnv<'_>, _: JObject<'_>, handle: jlong, why: jint) {
    // SAFETY: the handle is the one its lens was opened with, alive until
    // the lens closes.
    let sink = unsafe { &*(handle as *const Weak<Sink<Frame>>) };
    if let Some(sink) = sink.upgrade() {
        sink.fail(if why == DENIED {
            Error::Permission
        } else {
            Error::Unsupported
        });
    }
}

type Heard = Box<dyn FnMut(&[f32]) + Send>;

/// Where a share's sound goes, and the samples of the last chunk, kept to
/// reuse.
struct Ear {
    out: Heard,
    pcm: Vec<f32>,
}

/// Captures a share's sound until dropped, which waits for its thread to
/// end.
pub struct Hearing {
    playback: GlobalRef,
    ear: *mut Mutex<Ear>,
}

// SAFETY: the ear is only freed, once, as the hearing drops, after its
// thread ended; the rest may be used from any thread.
unsafe impl Send for Hearing {}

/// As `none::hears` says: from Android 10 on.
pub fn hears() -> bool {
    let Some(bridge) = bridge() else {
        return false;
    };
    let playback = Bridge::class(&bridge.playback);
    let supported = bridge.with_env(|env| {
        env.call_static_method(playback, "supported", "()Z", &[])?
            .z()
    });
    supported.unwrap_or(false)
}

/// As `none::hear` says: what the phone plays while its screen records.
/// An app may keep its sound out of it, and a call's voices never come.
pub fn hear(source: &Source, out: impl FnMut(&[f32]) + Send + 'static) -> Result<Hearing, Error> {
    let bridge = bridge().ok_or(Error::Unsupported)?;
    if !matches!(source, Source::Screen(_)) {
        return Err(Error::Unsupported);
    }
    let ear = Box::into_raw(Box::new(Mutex::new(Ear {
        out: Box::new(out),
        pcm: Vec::new(),
    })));
    // A capture that runs holds the ear until it stops.
    let mut held = false;
    let started = bridge.with_env(|env| {
        let playback = env.call_static_method(
            Bridge::class(&bridge.playback),
            "start",
            "(J)Lapp/howl/video/Playback;",
            &[JValue::Long(ear as jlong)],
        )?;
        let playback = playback.l()?;
        if playback.is_null() {
            return Ok(None);
        }
        held = true;
        let kept = env.new_global_ref(&playback);
        if kept.is_err() {
            held = !end(env, &playback, "stop");
        }
        kept.map(Some)
    });
    match started {
        Ok(Some(playback)) => Ok(Hearing { playback, ear }),
        other => {
            // A capture that may still run keeps its ear.
            if !held {
                // SAFETY: no capture holds the ear.
                drop(unsafe { Box::from_raw(ear) });
            }
            Err(other.err().unwrap_or(Error::Unsupported))
        }
    }
}

impl Drop for Hearing {
    fn drop(&mut self) {
        let stopped =
            bridge().is_some_and(|bridge| bridge.call_void(&self.playback, "stop").is_ok());
        // A capture that may still run keeps its ear.
        if stopped {
            // SAFETY: `stop` returned once the capture's thread ended, so
            // nothing gives this ear sound again.
            drop(unsafe { Box::from_raw(self.ear) });
        }
    }
}

/// `count` samples the phone played, for the capture's ear.
extern "system" fn on_heard(
    env: JNIEnv<'_>,
    _: JClass<'_>,
    ear: jlong,
    pcm: JFloatArray<'_>,
    count: jint,
) {
    // SAFETY: the ear is the one its capture started with, alive until the
    // capture stops.
    let ear = unsafe { &*(ear as *const Mutex<Ear>) };
    let ear = &mut *lock(ear);
    let Ear { out, pcm: samples } = ear;
    samples.resize(count.max(0) as usize & !1, 0.0);
    if env.get_float_array_region(&pcm, 0, samples).is_err() {
        return;
    }
    // The ear runs the app's code, which must not unwind into Java.
    let _ = catch_unwind(AssertUnwindSafe(|| out(samples)));
}
