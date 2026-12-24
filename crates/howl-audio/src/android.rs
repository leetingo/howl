#![warn(clippy::undocumented_unsafe_blocks)]

use std::ffi::{CStr, c_void};
use std::mem::{self, ManuallyDrop};
use std::panic;
use std::ptr::{self, NonNull};
use std::slice;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
use jni::sys::jint;
use jni::{JNIEnv, JavaVM, NativeMethod};
use ndk_sys as ffi;

use crate::android_focus::Focus;
use crate::android_routes::{self, Listing, Steer};
use crate::backlog::Backlog;
use crate::callback::{Channels, Echo, Feed, Shared};
use crate::control::{Backend, Control, Emit, ReportState, Wait};
use crate::permission::Permission;
use crate::turn::Turn;
use crate::{
    CallControl, CallNotice, Choice, Device, DeviceError, DeviceEvent, Direction, SAMPLE_RATE,
    lock, press_call_control,
};

/// How often a Duplex without streams tries again.
const RETRY: Duration = Duration::from_secs(1);
/// Streams without a speaker period for this long are opened again.
const STALL: Duration = Duration::from_secs(1);
/// How long a communication device set has to become the one calls use
/// before it is set again. A Bluetooth call link takes seconds.
const SETTLE: Duration = Duration::from_secs(5);
/// Microphone frames one read takes at most.
const CHUNK: usize = 1024;
/// The longest slice the callback gets; a longer speaker period comes in
/// several. On the emulator the speaker buffer held 4360 frames, and a
/// period asked for 2180 at most.
const MAX_PERIOD: usize = 8192;

fn check(step: &'static str, status: ffi::aaudio_result_t) -> Result<(), DeviceError> {
    match status {
        0 => Ok(()),
        status => Err(DeviceError::Os { step, status }),
    }
}

/// The output a user chooses carries the call's microphone too: the
/// communication device, so `devices` lists no inputs.
pub const OUTPUT_CARRIES_MIC: bool = true;
pub const OUTPUTS_WITHOUT_INPUT: &[&str] = &[];

/// The outputs that `android_routes` offers, listed by the app's Java
/// (`app.howl.audio.CallRoute`), so empty outside an app. No inputs: the
/// output a user chooses carries the call's microphone too, as a
/// communication device does, and a microphone chosen apart from it could
/// name Bluetooth's, which records only while its call link is up.
pub fn devices(direction: Direction) -> Result<Vec<Device>, DeviceError> {
    Ok(match direction {
        Direction::Input => Vec::new(),
        Direction::Output => android_routes::outputs(&CallRouter.listing()),
    })
}

/// Starts the follower, which runs the call session from its first look.
/// Never fails.
pub(crate) fn start(
    control: &Arc<Control>,
    shared: &Arc<Shared>,
    emit: Emit,
) -> Result<impl Backend + use<>, DeviceError> {
    let mut follower = Follower::new(control, shared, emit);
    follower.session = Some(CallSession::new(Arc::clone(control)));
    Ok(follower)
}

/// What the speaker's callback and the streams' error callback tell the
/// follower.
struct Health {
    epoch: Instant,
    /// When the last speaker period came, in nanoseconds since `epoch`, so
    /// the follower sees the streams stall.
    last: AtomicU64,
    /// Set when a stream fails or a microphone read fails, so the follower
    /// opens new streams.
    broken: AtomicBool,
    control: Arc<Control>,
}

impl Health {
    fn new(control: &Arc<Control>) -> Self {
        Self {
            epoch: Instant::now(),
            last: AtomicU64::new(0),
            broken: AtomicBool::new(false),
            control: Arc::clone(control),
        }
    }

    /// Marks the streams broken and wakes the follower. It locks, so the
    /// speaker's callback only marks them.
    fn report(&self) {
        self.broken.store(true, SeqCst);
        self.control.set(|state| state.changed = true);
    }

    fn beat(&self) {
        self.last
            .store(self.epoch.elapsed().as_nanos() as u64, Relaxed);
    }

    fn last(&self) -> Instant {
        self.epoch + Duration::from_nanos(self.last.load(Relaxed))
    }
}

/// A microphone and a speaker as the follower sees them.
trait Pair {
    /// The device ids the microphone and the speaker run on.
    fn ids(&self) -> (i32, i32);
    fn has_mic(&self) -> bool;
}

/// Lists the devices and routes calls; tests list and route fakes.
trait Router {
    fn listing(&mut self) -> Listing;
    /// Routes calls to the communication device `id`, or to Android's pick.
    fn steer(&mut self, id: Option<i32>);
}

/// Through the app's Java; outside an app it lists nothing.
struct CallRouter;

impl Router for CallRouter {
    fn listing(&mut self) -> Listing {
        let text = android_bridge().and_then(AndroidBridge::route_list);
        text.map_or_else(Listing::default, |text| android_routes::parse(&text))
    }

    fn steer(&mut self, id: Option<i32>) {
        if let Some(bridge) = android_bridge() {
            bridge.route(id.unwrap_or(-1));
        }
    }
}

/// Opens streams; tests open fakes.
trait Opener<S: Pair> {
    /// Opens the speaker on the device `speaker`, 0 for Android's pick. If
    /// the microphone fails, opens the speaker alone and returns the
    /// microphone's error alongside it.
    fn open(
        &mut self,
        speaker: i32,
        want_mic: bool,
        cancel_echo: bool,
        shared: &Arc<Shared>,
        health: &Arc<Health>,
    ) -> Result<(S, Option<DeviceError>), DeviceError>;

    /// Tries to add a microphone to a running speaker-only pair without
    /// dropping `current` if the microphone fails. Returns `Ok(Err(e))`
    /// when the microphone failed and a speaker plays on alone, `Ok(Ok(()))`
    /// when `current` was replaced with a full pair, or `Err(e)` if
    /// replacing the speaker itself failed (leaving `current` as `None`).
    fn add_mic(
        &mut self,
        current: &mut Option<S>,
        speaker: i32,
        cancel_echo: bool,
        shared: &Arc<Shared>,
        health: &Arc<Health>,
        reset_errors: impl FnOnce(),
    ) -> Result<Result<(), DeviceError>, DeviceError>;
}

struct AAudioOpener;

impl Opener<Streams> for AAudioOpener {
    fn open(
        &mut self,
        speaker: i32,
        want_mic: bool,
        cancel_echo: bool,
        shared: &Arc<Shared>,
        health: &Arc<Health>,
    ) -> Result<(Streams, Option<DeviceError>), DeviceError> {
        Streams::open(speaker, want_mic, cancel_echo, shared, health)
    }

    fn add_mic(
        &mut self,
        current: &mut Option<Streams>,
        speaker: i32,
        cancel_echo: bool,
        shared: &Arc<Shared>,
        health: &Arc<Health>,
        reset_errors: impl FnOnce(),
    ) -> Result<Result<(), DeviceError>, DeviceError> {
        Streams::add_mic(current, speaker, cancel_echo, shared, health, reset_errors)
    }
}

/// Owns the streams on the Duplex's thread, so opening them, which takes
/// some 50 ms, never holds up the audio thread or the owner.
struct Follower<S> {
    control: Arc<Control>,
    shared: Arc<Shared>,
    health: Arc<Health>,
    streams: Option<S>,
    /// Held while the follower has streams, and across its switches.
    turn: Option<Hold>,
    /// The device the speaker opened on, 0 for Android's pick.
    speaker: i32,
    /// The communication device the follower set, and when.
    steered: Option<(i32, Instant)>,
    report: ReportState<Vec<Device>>,
    /// The streams have a microphone: not while the user denies it or the
    /// microphone failed to open.
    hears: bool,
    /// Whether the streams opened with echo cancellation. A microphone
    /// takes its preset as it opens, so a change opens new streams.
    cancel_echo: bool,
    permission: Permission,
    /// Android foreground service and audio focus for a real call; None in
    /// unit tests without an Android runtime.
    session: Option<CallSession>,
}

impl Backend for Follower<Streams> {
    fn follow(&mut self, choice: Choice, chosen: bool) -> Wait {
        let focus_lost = self.session.as_ref().is_some_and(CallSession::ensure);
        let (opener, router) = (&mut AAudioOpener, &mut CallRouter);
        self.step(choice, chosen, mic_allowed(), focus_lost, opener, router);
        Wait {
            at: Some(self.due()),
            change: Some(Duration::ZERO),
        }
    }
}

impl<S: Pair> Follower<S> {
    fn new(control: &Arc<Control>, shared: &Arc<Shared>, emit: Emit) -> Self {
        Self {
            control: Arc::clone(control),
            shared: Arc::clone(shared),
            health: Arc::new(Health::new(control)),
            streams: None,
            turn: None,
            speaker: 0,
            steered: None,
            report: ReportState::new(emit),
            hears: false,
            cancel_echo: true,
            permission: Permission::default(),
            session: None,
        }
    }

    /// Reports the outputs if they changed, routes calls as the Choice asks,
    /// and opens the streams again if there are none, they failed or
    /// stalled, the route or echo cancellation changed, or the user denied
    /// or allowed the microphone (`allowed`, `None` outside an app), and
    /// reports where
    /// they run. While `focus_lost` is true, closes streams and reports
    /// `Interrupted`. When the speaker runs alone and a microphone is wanted,
    /// retries the microphone without dropping the working speaker on failure.
    fn step(
        &mut self,
        choice: Choice,
        chosen: bool,
        allowed: Option<bool>,
        focus_lost: bool,
        opener: &mut impl Opener<S>,
        router: &mut impl Router,
    ) {
        let listing = router.listing();
        let outputs = android_routes::outputs(&listing);
        self.report
            .emit_devices(outputs, |outputs| (Vec::new(), outputs.clone()));
        if self.control.stopped() {
            return;
        }
        if focus_lost {
            self.streams = None;
            self.turn = None;
            self.report.clear_route();
            self.hears = false;
            self.report.emit_failed(DeviceError::Interrupted, chosen);
            return;
        }
        let now = Instant::now();
        let steered = self.steered.map(|(id, at)| (id, now >= at + SETTLE));
        let plan = android_routes::plan(choice.output.as_deref(), &listing, steered);
        let steer = match plan.steer {
            Steer::Keep => None,
            Steer::Set(id) | Steer::Retry(id) => Some(Some(id)),
            Steer::Clear => Some(None),
        };
        if let Some(id) = steer {
            router.steer(id);
            self.steered = id.map(|id| (id, now));
        }
        // New streams report where the call moved.
        let moved = matches!(plan.steer, Steer::Set(_) | Steer::Clear);
        let kept = !moved
            && plan.speaker == self.speaker
            && self.cancel_echo == choice.cancel_echo
            && !self.health.broken.load(SeqCst)
            && Instant::now() < self.health.last() + STALL;
        let want_mic = allowed != Some(false);
        let result: Result<((i32, i32), Option<DeviceError>), DeviceError> = match &self.streams {
            Some(streams) if kept && self.hears == want_mic => Ok((streams.ids(), None)),
            // Speaker runs alone and we want a microphone (after a grant,
            // or after it failed): try the microphone without disturbing
            // the working speaker if it fails.
            Some(_) if kept && !self.hears && want_mic => {
                let health = &self.health;
                let added = opener.add_mic(
                    &mut self.streams,
                    self.speaker,
                    self.cancel_echo,
                    &self.shared,
                    health,
                    || health.broken.store(false, SeqCst),
                );
                match added {
                    Ok(Ok(())) => {
                        self.health.beat();
                        self.report.clear_route();
                        self.hears = true;
                        Ok((self.streams.as_ref().unwrap().ids(), None))
                    }
                    Ok(Err(mic_error)) => {
                        Ok((self.streams.as_ref().unwrap().ids(), Some(mic_error)))
                    }
                    Err(speaker_error) => {
                        self.hears = false;
                        self.report.clear_route();
                        Err(speaker_error)
                    }
                }
            }
            _ => {
                self.streams = None;
                if self.turn.is_none() {
                    self.turn = Hold::take(&self.health);
                }
                if self.turn.is_none() || self.control.stopped() {
                    return;
                }
                // A failure the old streams reported on the way out is
                // theirs.
                self.health.broken.store(false, SeqCst);
                self.report.clear_route();
                self.speaker = plan.speaker;
                self.cancel_echo = choice.cancel_echo;
                let opened = opener.open(
                    self.speaker,
                    want_mic,
                    self.cancel_echo,
                    &self.shared,
                    &self.health,
                );
                self.health.beat();
                match opened {
                    Ok((streams, mic_error)) => {
                        self.hears = streams.has_mic();
                        let ids = self.streams.insert(streams).ids();
                        Ok((ids, mic_error))
                    }
                    Err(error) => {
                        self.hears = false;
                        Err(error)
                    }
                }
            }
        };
        if self.control.stopped() {
            self.streams = None;
        }
        if self.streams.is_none() {
            self.turn = None;
        }
        let route = |(input, output)| {
            (
                android_routes::running(&listing, false, input, None),
                android_routes::running(&listing, true, output, plan.wanted),
            )
        };
        match result {
            Ok((ids, None)) => {
                let route = route(ids);
                self.shared.plays_on(route.1.playback, false);
                let cleared_error = self.report.clear_failed();
                self.report.emit_switched(route, chosen || cleared_error);
                if let Some(event) = self.permission.report(allowed, chosen) {
                    self.report.emit(event);
                }
            }
            Ok((ids, Some(mic_error))) => {
                // Not denied, or no microphone would have been tried.
                self.report.clear_failed();
                let (_, output) = route(ids);
                self.shared.plays_on(output.playback, false);
                let error = mic_error;
                let alone = DeviceEvent::SpeakerOnly { output, error };
                self.report.emit_running(alone, chosen);
                if let Some(event) = self.permission.report(allowed, chosen) {
                    self.report.emit(event);
                }
            }
            Err(error) => self.report.emit_failed(error, chosen),
        }
    }

    /// When to look again without a wake: as soon as the streams stall, or
    /// to retry an open.
    fn due(&self) -> Instant {
        match self.streams {
            Some(_) => self.health.last() + STALL,
            None => Instant::now() + RETRY,
        }
    }
}

impl<S> Drop for Follower<S> {
    fn drop(&mut self) {
        self.streams = None;
        self.session = None;
        self.turn = None;
    }
}

/// The audio focus of the CallSession that runs, and its follower's Control,
/// so a focus change wakes it without waiting for the next look.
static FOCUS: Mutex<Option<(Arc<Control>, Focus)>> = Mutex::new(None);

/// JNI bridge to `app.howl.audio.CallService` and `app.howl.audio.CallAudio`
/// in `android/howl-audio.jar`, which the app packs, initialized once from
/// `ndk_context` when running inside the Android APK.
struct AndroidBridge {
    vm: JavaVM,
    context: GlobalRef,
    call_service: Option<GlobalRef>,
    call_audio: Option<GlobalRef>,
    call_route: Option<GlobalRef>,
}

/// JNI callback invoked by `app.howl.audio.CallAudio.nativeFocusChanged`.
extern "system" fn on_focus_change(_env: JNIEnv<'_>, _class: JClass<'_>, change: jint) {
    focus_changed(change);
}

/// JNI callback invoked by `app.howl.audio.CallService.nativeControl` with
/// the code `control_code` gave a button of the call notification.
extern "system" fn on_call_control(_env: JNIEnv<'_>, _class: JClass<'_>, code: jint) {
    let control = match code {
        0 => CallControl::SetMuted(false),
        1 => CallControl::SetMuted(true),
        2 => CallControl::Leave,
        _ => return,
    };
    press_call_control(control);
}

/// How a button of the call notification names its control to Java, which
/// hands it back to `on_call_control` as it is.
fn control_code(control: CallControl) -> jint {
    match control {
        CallControl::SetMuted(false) => 0,
        CallControl::SetMuted(true) => 1,
        CallControl::Leave => 2,
    }
}

fn focus_changed(change: i32) {
    if let Some((control, focus)) = &mut *lock(&FOCUS) {
        focus.change(change);
        control.set(|state| state.changed = true);
    }
}

fn android_bridge() -> Option<&'static AndroidBridge> {
    static BRIDGE: OnceLock<Option<AndroidBridge>> = OnceLock::new();
    BRIDGE.get_or_init(AndroidBridge::init).as_ref()
}

impl AndroidBridge {
    fn init() -> Option<Self> {
        // Standalone Android CLI tests have no Android Activity/Context.
        let ctx = panic::catch_unwind(ndk_context::android_context).ok()?;
        if ctx.vm().is_null() || ctx.context().is_null() {
            return None;
        }
        // SAFETY: `ndk_context` holds the process's JavaVM pointer for its life.
        let vm = unsafe { JavaVM::from_raw(ctx.vm().cast()) }.ok()?;
        let mut env = vm.attach_current_thread().ok()?;
        let loaded = env.with_local_frame(16, |env| -> jni::errors::Result<_> {
            // SAFETY: `ndk_context` holds a global ref to the application Context.
            let raw_ctx = unsafe { JObject::from_raw(ctx.context().cast()) };
            let context = env.new_global_ref(&raw_ctx)?;
            let loader = env
                .call_method(&raw_ctx, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?
                .l()?;
            let load = |env: &mut JNIEnv<'_>, name: &str| -> Option<GlobalRef> {
                let name = env.new_string(name).ok()?;
                let cls = env
                    .call_method(
                        &loader,
                        "loadClass",
                        "(Ljava/lang/String;)Ljava/lang/Class;",
                        &[JValue::Object(&name)],
                    )
                    .and_then(|v| v.l())
                    .ok();
                if env.exception_check().unwrap_or(false) {
                    let _ = env.exception_clear();
                }
                cls.and_then(|c| env.new_global_ref(c).ok())
            };
            let call_service = load(env, "app.howl.audio.CallService");
            if let Some(ref service_cls) = call_service {
                let methods = [NativeMethod {
                    name: "nativeControl".into(),
                    sig: "(I)V".into(),
                    fn_ptr: on_call_control as *mut c_void,
                }];
                let _ = env
                    .register_native_methods(<&JClass<'_>>::from(service_cls.as_obj()), &methods);
                if env.exception_check().unwrap_or(false) {
                    let _ = env.exception_clear();
                }
            }
            let call_audio = load(env, "app.howl.audio.CallAudio");
            if let Some(ref audio_cls) = call_audio {
                let methods = [NativeMethod {
                    name: "nativeFocusChanged".into(),
                    sig: "(I)V".into(),
                    fn_ptr: on_focus_change as *mut c_void,
                }];
                let _ =
                    env.register_native_methods(<&JClass<'_>>::from(audio_cls.as_obj()), &methods);
                if env.exception_check().unwrap_or(false) {
                    let _ = env.exception_clear();
                }
            }
            let call_route = load(env, "app.howl.audio.CallRoute");
            Ok((context, call_service, call_audio, call_route))
        });
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
        }
        drop(env);
        let (context, call_service, call_audio, call_route) = loaded.ok()?;
        Some(Self {
            vm,
            context,
            call_service,
            call_audio,
            call_route,
        })
    }

    fn with_env<R>(&self, f: impl FnOnce(&mut JNIEnv<'_>) -> jni::errors::Result<R>) -> Option<R> {
        let mut env = self.vm.attach_current_thread().ok()?;
        let res = env.with_local_frame(16, f);
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
        }
        res.ok()
    }

    fn call_static<R>(
        &self,
        cls: &Option<GlobalRef>,
        method: &str,
        sig: &str,
        extra: &[JValue<'_, '_>],
        map: impl FnOnce(jni::objects::JValueOwned<'_>) -> jni::errors::Result<R>,
    ) -> Option<R> {
        let cls = cls.as_ref()?;
        let mut args = Vec::with_capacity(1 + extra.len());
        args.push(JValue::Object(self.context.as_obj()));
        args.extend_from_slice(extra);
        self.with_env(|env| {
            env.call_static_method(<&JClass<'_>>::from(cls.as_obj()), method, sig, &args)
                .and_then(map)
        })
    }

    fn mic_allowed(&self) -> Option<bool> {
        self.with_env(|env| {
            let name = env.new_string("android.permission.RECORD_AUDIO")?;
            let answer = env
                .call_method(
                    self.context.as_obj(),
                    "checkSelfPermission",
                    "(Ljava/lang/String;)I",
                    &[JValue::Object(&name)],
                )?
                .i()?;
            // PackageManager.PERMISSION_GRANTED
            Ok(answer == 0)
        })
    }

    /// Whether the system has the audio effect `class`, such as
    /// "AcousticEchoCanceler", by its isAvailable.
    fn has_effect(&self, class: &str) -> Option<bool> {
        let class = format!("android/media/audiofx/{class}");
        self.with_env(|env| {
            env.call_static_method(class.as_str(), "isAvailable", "()Z", &[])?
                .z()
        })
    }

    /// Whether the audio effect `class`, such as "AutomaticGainControl",
    /// is on for the audio session `session`, by its create, getEnabled
    /// and release. None where the system has no such effect for it, or a
    /// call failed.
    fn effect_enabled(&self, class: &str, session: i32) -> Option<bool> {
        let class = format!("android/media/audiofx/{class}");
        let create = format!("(I)L{class};");
        self.with_env(|env| {
            let args = [JValue::Int(session)];
            let effect = env
                .call_static_method(class.as_str(), "create", &create, &args)?
                .l()?;
            if effect.is_null() {
                return Ok(None);
            }
            let enabled = env.call_method(&effect, "getEnabled", "()Z", &[]);
            // No JNI call may run while an exception is pending.
            if env.exception_check()? {
                env.exception_clear()?;
            }
            // Frees the native effect now rather than at garbage collection.
            env.call_method(&effect, "release", "()V", &[])?;
            Ok(enabled.and_then(|v| v.z()).ok())
        })
        .flatten()
    }

    fn start_service(&self) -> bool {
        self.call_static(
            &self.call_service,
            "start",
            "(Landroid/content/Context;)Z",
            &[],
            |v| v.z(),
        )
        .unwrap_or(false)
    }

    fn stop_service(&self) {
        self.call_static(
            &self.call_service,
            "stop",
            "(Landroid/content/Context;)V",
            &[],
            |_| Ok(()),
        );
    }

    fn set_notice(&self, notice: CallNotice<'_>) {
        let Some(ref cls) = self.call_service else {
            return;
        };
        let _ = self.with_env(|env| {
            let title = env.new_string(notice.title)?;
            let category = env.new_string(notice.category)?;
            let channel = env.new_string(notice.channel)?;
            // A null label shows no button.
            let mic_label = match notice.mic {
                Some(mic) => env.new_string(mic.label)?.into(),
                None => JObject::null(),
            };
            let leave_label = match notice.leave {
                Some(label) => env.new_string(label)?.into(),
                None => JObject::null(),
            };
            let mic = notice.mic.map(|m| (m.muted, control_code(m.press())));
            let (muted, mic_press) = mic.unwrap_or((false, -1));
            // Android shows no time for a `when` of 0.
            let since = notice.since.map_or(0, |ms| ms as i64);
            env.call_static_method(
                <&JClass<'_>>::from(cls.as_obj()),
                "setNotice",
                "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;\
                 Ljava/lang/String;JLjava/lang/String;ZILjava/lang/String;I)V",
                &[
                    JValue::Object(self.context.as_obj()),
                    JValue::Object(&title),
                    JValue::Object(&category),
                    JValue::Object(&channel),
                    JValue::Long(since),
                    JValue::Object(&mic_label),
                    JValue::Bool(muted.into()),
                    JValue::Int(mic_press),
                    JValue::Object(&leave_label),
                    JValue::Int(control_code(CallControl::Leave)),
                ],
            )?;
            Ok(())
        });
    }

    /// Returns AudioManager's AUDIOFOCUS_REQUEST_GRANTED (1),
    /// AUDIOFOCUS_REQUEST_DELAYED (2), or AUDIOFOCUS_REQUEST_FAILED (0).
    fn request_focus(&self) -> Option<i32> {
        self.call_static(
            &self.call_audio,
            "requestFocus",
            "(Landroid/content/Context;)I",
            &[],
            |v| v.i(),
        )
    }

    fn in_phone_call(&self) -> bool {
        self.call_static(
            &self.call_audio,
            "inPhoneCall",
            "(Landroid/content/Context;)Z",
            &[],
            |v| v.z(),
        )
        .unwrap_or(false)
    }

    /// CallRoute.list's text.
    fn route_list(&self) -> Option<String> {
        let cls = self.call_route.as_ref()?;
        self.with_env(|env| {
            let text = env
                .call_static_method(
                    <&JClass<'_>>::from(cls.as_obj()),
                    "list",
                    "(Landroid/content/Context;)Ljava/lang/String;",
                    &[JValue::Object(self.context.as_obj())],
                )?
                .l()?;
            Ok(env.get_string(&JString::from(text))?.into())
        })
    }

    /// Routes calls to the communication device `id`, or to Android's pick
    /// if it is negative.
    fn route(&self, id: i32) {
        self.call_static(
            &self.call_route,
            "route",
            "(Landroid/content/Context;I)V",
            &[JValue::Int(id)],
            |_| Ok(()),
        );
    }

    fn abandon_focus(&self) {
        self.call_static(
            &self.call_audio,
            "abandonFocus",
            "(Landroid/content/Context;)V",
            &[],
            |_| Ok(()),
        );
    }
}

/// Sets what the ongoing call notification says and which buttons it
/// offers. No-op outside the Android APK runtime.
pub fn set_call_notice(notice: CallNotice<'_>) {
    if let Some(bridge) = android_bridge() {
        bridge.set_notice(notice);
    }
}

/// Manages the Android foreground service and audio focus for the lifetime of
/// one running `Duplex`.
struct CallSession {
    control: Arc<Control>,
}

impl CallSession {
    fn new(control: Arc<Control>) -> Self {
        *lock(&FOCUS) = Some((Arc::clone(&control), Focus::default()));
        Self { control }
    }

    /// Ensures the foreground service and audio focus are active. Returns
    /// whether another app's use of audio pauses the call.
    fn ensure(&self) -> bool {
        let Some(bridge) = android_bridge() else {
            return false;
        };
        // CallService.start is a fast no-op once running, and moves the
        // service to the microphone's type once the user allows it.
        let _ = bridge.start_service();
        // Locked across the request, so a change that Android reports at
        // once comes after the answer.
        let mut slot = lock(&FOCUS);
        let Some((_, focus)) = slot
            .as_mut()
            .filter(|(control, _)| Arc::ptr_eq(control, &self.control))
        else {
            return false;
        };
        focus.look(|| bridge.request_focus(), || bridge.in_phone_call())
    }
}

impl Drop for CallSession {
    fn drop(&mut self) {
        let ended = lock(&FOCUS)
            .take_if(|(control, _)| Arc::ptr_eq(control, &self.control))
            .is_some();
        if let Some(bridge) = android_bridge() {
            // Calls of other apps go where Android picks again.
            bridge.route(-1);
            // A session that started meanwhile keeps its focus.
            if ended {
                bridge.abandon_focus();
            }
            bridge.stop_service();
        }
    }
}

/// The Health of the follower that holds the Turn.
static HOLDER: Mutex<Option<Arc<Health>>> = Mutex::new(None);

/// The Turn, with its holder's Health where the streams' error callback
/// finds it. One pair of streams at a time also lets the error callbacks
/// and the speaker's period live in statics, which a callback that comes
/// late still finds. AAudio's header permits no concurrent capture beside a
/// VOICE_COMMUNICATION microphone from API 30 on.
struct Hold {
    _turn: Turn,
}

impl Hold {
    /// None once the follower stops.
    fn take(health: &Arc<Health>) -> Option<Self> {
        let turn = Turn::take(|| health.control.stopped())?;
        *lock(&HOLDER) = Some(Arc::clone(health));
        Some(Self { _turn: turn })
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        // Before the Turn passes on, so the next holder's Health stays.
        *lock(&HOLDER) = None;
    }
}

/// The function `name` of the NDK's `library`, looked up, not linked:
/// Android loads no library that names a function the system lacks, and
/// the app installs on Android versions without some. `None` where it is
/// missing.
fn lookup(library: &CStr, name: &CStr) -> Option<NonNull<c_void>> {
    // SAFETY: the names are C strings, which dlopen and dlsym only read.
    // The library stays loaded for the process.
    unsafe {
        let handle = NonNull::new(libc::dlopen(library.as_ptr(), libc::RTLD_NOW))?;
        NonNull::new(libc::dlsym(handle.as_ptr(), name.as_ptr()))
    }
}

/// A setter of AAudio's stream builder that takes a 32-bit value.
type Setter = unsafe extern "C" fn(*mut ffi::AAudioStreamBuilder, i32);

/// AAudioStream_getSessionId.
type SessionId = unsafe extern "C" fn(*mut ffi::AAudioStream) -> ffi::aaudio_session_id_t;

/// AAudio's session id getter from Android 9 (API 28) on, as the setters.
fn session_id() -> Option<SessionId> {
    static GETTER: OnceLock<Option<SessionId>> = OnceLock::new();
    *GETTER.get_or_init(|| {
        let getter = lookup(c"libaaudio.so", c"AAudioStream_getSessionId")?;
        // SAFETY: the NDK's AAudio.h declares it so.
        Some(unsafe { mem::transmute::<*mut c_void, SessionId>(getter.as_ptr()) })
    })
}

/// AAudio's builder setters from Android 9 (API 28) on: the session id,
/// the input preset, the usage and the content type. Missing before.
fn voice_setters() -> [Option<Setter>; 4] {
    static SETTERS: OnceLock<[Option<Setter>; 4]> = OnceLock::new();
    *SETTERS.get_or_init(|| {
        let names = [
            c"AAudioStreamBuilder_setSessionId",
            c"AAudioStreamBuilder_setInputPreset",
            c"AAudioStreamBuilder_setUsage",
            c"AAudioStreamBuilder_setContentType",
        ];
        names.map(|name| {
            let setter = lookup(c"libaaudio.so", name)?;
            // SAFETY: the NDK's AAudio.h declares each of them so.
            Some(unsafe { mem::transmute::<*mut c_void, Setter>(setter.as_ptr()) })
        })
    })
}

/// Who removes the echo, if `cancel_echo`: Howl's `Canceller` before
/// Android 9 (API 28),
/// where the voice setters are missing and so no stream is for voice, or
/// where AcousticEchoCanceler.isAvailable reports that the device has no
/// echo canceller. Else Android's, which it applies to a VOICE_COMMUNICATION
/// microphone. Never both, which would damage the voice. This is what the
/// device can do, not what one stream or route does, so the process keeps
/// the first definite answer. A failed query, or no app as in CLI tests,
/// counts on Android for that open and asks again at the next.
///
/// `Platform`'s `levels` is false here: `with_agc` reads it from each
/// microphone's session.
fn echo(cancel_echo: bool) -> Echo {
    static ECHO: OnceLock<Echo> = OnceLock::new();
    if !cancel_echo {
        return Echo::Off { levels: false };
    }
    if let Some(&echo) = ECHO.get() {
        return echo;
    }
    let [_, preset, ..] = voice_setters();
    let known = match preset {
        None => Some(false),
        Some(_) => android_bridge().and_then(|b| b.has_effect("AcousticEchoCanceler")),
    };
    let platform = Echo::Platform { levels: false };
    match known {
        Some(true) => *ECHO.get_or_init(|| platform),
        Some(false) => *ECHO.get_or_init(|| Echo::Software),
        None => platform,
    }
}

/// `echo` once a microphone's session says whether Android levels its
/// voice, as `agc`: Android does where its AutomaticGainControl reads on
/// for the session, else Howl does. A query that failed counts as off, so
/// a voice may be leveled twice, but never not at all. The device's
/// isAvailable would not tell whether the session has the effect on.
fn with_agc(echo: Echo, agc: Option<bool>) -> Echo {
    match echo {
        Echo::Platform { .. } => Echo::Platform {
            levels: agc == Some(true),
        },
        echo => echo,
    }
}

/// Android attaches its echo canceller to a VOICE_COMMUNICATION microphone,
/// and none to a VOICE_RECOGNITION one.
fn mic_preset(echo: Echo) -> ffi::aaudio_input_preset_t {
    match echo {
        Echo::Platform { .. } => ffi::AAUDIO_INPUT_PRESET_VOICE_COMMUNICATION as _,
        Echo::Software | Echo::Off { .. } => ffi::AAUDIO_INPUT_PRESET_VOICE_RECOGNITION as _,
    }
}

/// Whether the user lets the app record, by its Context on every Android
/// version; `None` only outside an app, as in CLI tests.
fn mic_allowed() -> Option<bool> {
    android_bridge()?.mic_allowed()
}

/// An AAudio stream builder, deleted on drop.
struct Builder(NonNull<ffi::AAudioStreamBuilder>);

impl Builder {
    /// 48 kHz f32 in `channels`, shared, low latency, for voice
    /// communication, with its own audio session. A microphone has a
    /// `preset`, a speaker none. Errors reach `failed` with `generation`.
    fn new(
        preset: Option<ffi::aaudio_input_preset_t>,
        channels: Channels,
        device: i32,
        generation: usize,
    ) -> Result<Self, DeviceError> {
        let mut builder = ptr::null_mut();
        // SAFETY: `builder` outlives the call.
        let status = unsafe { ffi::AAudio_createStreamBuilder(&mut builder) };
        check("AAudio_createStreamBuilder", status)?;
        let builder = Self(NonNull::new(builder).ok_or(DeviceError::Os {
            step: "AAudio_createStreamBuilder",
            status: ffi::AAUDIO_ERROR_NULL,
        })?);
        let b = builder.0.as_ptr();
        let [session, set_preset, usage, content] = voice_setters();
        let set = |setter: Option<Setter>, value: i32| {
            if let Some(setter) = setter {
                // SAFETY: `b` is a live builder, and each value is valid
                // for its setter.
                unsafe { setter(b, value) };
            }
        };
        // A session id keeps the stream off the MMAP path, which bypasses
        // the platform's effects: AOSP's AudioStreamBuilder allows MMAP
        // only without one. Low latency still asks for a fast track there;
        // the emulator granted none, yet its microphone latency fell from
        // 38 to 16 ms. Exclusive sharing exists only on MMAP.
        set(session, ffi::AAUDIO_SESSION_ID_ALLOCATE as _);
        let input = preset.is_some();
        if let Some(preset) = preset {
            set(set_preset, preset as _);
        } else {
            set(usage, ffi::AAUDIO_USAGE_VOICE_COMMUNICATION as _);
            set(content, ffi::AAUDIO_CONTENT_TYPE_SPEECH as _);
        }
        // SAFETY: `b` is a live builder, and each value is valid for its
        // setter. `failed` takes the generation as a number and never
        // dereferences it.
        unsafe {
            ffi::AAudioStreamBuilder_setDeviceId(b, device);
            ffi::AAudioStreamBuilder_setFormat(b, ffi::AAUDIO_FORMAT_PCM_FLOAT as _);
            ffi::AAudioStreamBuilder_setChannelCount(b, channels as i32);
            ffi::AAudioStreamBuilder_setSampleRate(b, SAMPLE_RATE as i32);
            ffi::AAudioStreamBuilder_setSharingMode(b, ffi::AAUDIO_SHARING_MODE_SHARED as _);
            ffi::AAudioStreamBuilder_setPerformanceMode(
                b,
                ffi::AAUDIO_PERFORMANCE_MODE_LOW_LATENCY as _,
            );
            ffi::AAudioStreamBuilder_setErrorCallback(
                b,
                Some(failed),
                ptr::without_provenance_mut(generation),
            );
            let direction = if input {
                ffi::AAUDIO_DIRECTION_INPUT
            } else {
                ffi::AAUDIO_DIRECTION_OUTPUT
            };
            ffi::AAudioStreamBuilder_setDirection(b, direction as _);
        }
        Ok(builder)
    }

    fn open(&self, step: &'static str) -> Result<Stream, DeviceError> {
        let mut stream = ptr::null_mut();
        // SAFETY: the builder is live, and `stream` outlives the call.
        let status = unsafe { ffi::AAudioStreamBuilder_openStream(self.0.as_ptr(), &mut stream) };
        check(step, status)?;
        NonNull::new(stream).map(Stream).ok_or(DeviceError::Os {
            step,
            status: ffi::AAUDIO_ERROR_NULL,
        })
    }
}

impl Drop for Builder {
    fn drop(&mut self) {
        // SAFETY: the builder is ours, and nothing uses it after this.
        unsafe { ffi::AAudioStreamBuilder_delete(self.0.as_ptr()) };
    }
}

/// An open AAudio stream, closed on drop.
struct Stream(NonNull<ffi::AAudioStream>);

impl Stream {
    fn ptr(&self) -> *mut ffi::AAudioStream {
        self.0.as_ptr()
    }

    fn start(&self, step: &'static str) -> Result<(), DeviceError> {
        // SAFETY: the stream is live.
        check(step, unsafe { ffi::AAudioStream_requestStart(self.ptr()) })
    }

    /// Whether Android's automatic gain control is on for the stream's
    /// audio session. None where it cannot say: before Android 9 (API 28),
    /// or outside an app, as in CLI tests.
    fn agc(&self) -> Option<bool> {
        // SAFETY: the stream is live.
        let session = unsafe { session_id()?(self.ptr()) };
        // AAUDIO_SESSION_ID_NONE, -1, or none allocated.
        if session <= 0 {
            return None;
        }
        android_bridge()?.effect_enabled("AutomaticGainControl", session)
    }

    /// Its burst and its buffer capacity in frames. `render` and `drain`
    /// take its samples as f32 in `channels` at 48 kHz, so a stream that
    /// runs otherwise fails, though AAudio fails such an open itself. So does one
    /// without a burst or a buffer, whose microphone samples the backlog
    /// would drop.
    fn shape(&self, step: &'static str, wanted: Channels) -> Result<(usize, usize), DeviceError> {
        let s = self.ptr();
        // SAFETY: the stream is live.
        let (format, channels, rate, burst, capacity) = unsafe {
            (
                ffi::AAudioStream_getFormat(s),
                ffi::AAudioStream_getChannelCount(s),
                ffi::AAudioStream_getSampleRate(s),
                ffi::AAudioStream_getFramesPerBurst(s),
                ffi::AAudioStream_getBufferCapacityInFrames(s),
            )
        };
        let shape = (format, channels, rate, burst, capacity);
        sized(wanted, shape).ok_or(DeviceError::Os {
            step,
            status: ffi::AAUDIO_ERROR_INVALID_FORMAT,
        })
    }
}

/// The burst and the capacity of an f32 stream in the `wanted` channels at
/// 48 kHz that has both, from its format, channel count, rate, burst and
/// capacity.
fn sized(
    wanted: Channels,
    (format, channels, rate, burst, capacity): (ffi::aaudio_format_t, i32, i32, i32, i32),
) -> Option<(usize, usize)> {
    let right = format == ffi::AAUDIO_FORMAT_PCM_FLOAT as _
        && channels == wanted as i32
        && rate == SAMPLE_RATE as i32;
    match (usize::try_from(burst), usize::try_from(capacity)) {
        (Ok(burst @ 1..), Ok(capacity @ 1..)) if right => Some((burst, capacity)),
        _ => None,
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: the stream is ours, nothing uses it after this, and no
        // close runs on one of its callbacks.
        unsafe { ffi::AAudioStream_close(self.ptr()) };
    }
}

/// A speaker stream, and a microphone stream unless the user denies it.
/// The speaker's callback drains the microphone into a backlog and hands
/// the callback as many microphone samples as the speaker asks for.
struct Streams {
    /// Closed first, in drop, so its period ends before the microphone
    /// goes.
    speaker: ManuallyDrop<Stream>,
    mic: Option<Stream>,
    /// The speaker's generation in SLOT.
    generation: usize,
}

/// A started microphone stream ready to join a speaker, with its burst and
/// buffer capacity, and what Android does to it.
struct LiveMic {
    stream: Stream,
    burst: usize,
    capacity: usize,
    echo: Echo,
}

impl Streams {
    /// On Android's pick, which follows the communication device.
    fn open_mic(generation: usize, echo: Echo) -> Result<LiveMic, DeviceError> {
        let builder = Builder::new(Some(mic_preset(echo)), Channels::Mono, 0, generation)?;
        let stream = builder.open("open microphone")?;
        let (burst, capacity) = stream.shape("open microphone", Channels::Mono)?;
        stream.start("start microphone")?;
        // Unverified: Android has attached the preset's effects to the
        // session by the time the stream started.
        Ok(LiveMic {
            echo: with_agc(echo, stream.agc()),
            stream,
            burst,
            capacity,
        })
    }

    fn open_speaker(
        channels: Channels,
        speaker: i32,
        mic: Option<LiveMic>,
        generation: usize,
        echo: Echo,
        shared: &Arc<Shared>,
        health: &Arc<Health>,
    ) -> Result<Self, DeviceError> {
        let (mic_stream, mic_burst, mic_capacity, echo) = match mic {
            Some(mic) => (Some(mic.stream), mic.burst, mic.capacity, mic.echo),
            None => (None, 0, 0, echo),
        };
        let speaker = Builder::new(None, channels, speaker, generation)?;
        // SAFETY: the builder is live; `render` takes the generation as a
        // number and never dereferences it.
        unsafe {
            ffi::AAudioStreamBuilder_setDataCallback(
                speaker.0.as_ptr(),
                Some(render),
                ptr::without_provenance_mut(generation),
            );
        }
        let speaker = speaker.open("open speaker")?;
        let (speaker_burst, _) = speaker.shape("open speaker", channels)?;
        let bursts = mic_burst + speaker_burst;
        // Twice both bursts. On the emulator, with 2180-frame speaker
        // bursts, once both bursts gave a shortfall or a trim every 0.6 s;
        // twice gave one in 20 s.
        let period = Period {
            mic: mic_stream.as_ref().map(|mic| mic.0),
            feed: Feed::new(shared, MAX_PERIOD, channels, echo),
            channels,
            health: Arc::clone(health),
            chunk: vec![0.0; CHUNK].into(),
            reads: mic_capacity / CHUNK + 1,
            backlog: Backlog::new(mic_capacity + 2 * bursts, 2 * bursts),
        };
        // The speaker has not started, so its callback finds the period
        // only from the start on.
        SLOT.arm(generation, Box::new(period));
        let streams = Self {
            speaker: ManuallyDrop::new(speaker),
            mic: mic_stream,
            generation,
        };
        streams.speaker.start("start speaker")?;
        Ok(streams)
    }

    /// In stereo, or in mono where the speaker takes no stereo, at whatever
    /// step it refuses it: only the speaker makes an open fail. The second
    /// try has a generation of its own, so a period that the stereo speaker
    /// still calls never reaches it.
    fn open(
        speaker: i32,
        want_mic: bool,
        cancel_echo: bool,
        shared: &Arc<Shared>,
        health: &Arc<Health>,
    ) -> Result<(Self, Option<DeviceError>), DeviceError> {
        let open =
            |channels| Self::open_as(channels, speaker, want_mic, cancel_echo, shared, health);
        open(Channels::Stereo).or_else(|_| {
            // What the stereo speaker reported on its way out.
            health.broken.store(false, SeqCst);
            open(Channels::Mono)
        })
    }

    fn open_as(
        channels: Channels,
        speaker: i32,
        want_mic: bool,
        cancel_echo: bool,
        shared: &Arc<Shared>,
        health: &Arc<Health>,
    ) -> Result<(Self, Option<DeviceError>), DeviceError> {
        let generation = SLOT.generation();
        let echo = echo(cancel_echo);
        let (mic, mic_error) = if want_mic {
            match Self::open_mic(generation, echo) {
                Ok(mic) => (Some(mic), None),
                Err(error) => (None, Some(error)),
            }
        } else {
            (None, None)
        };
        let streams = Self::open_speaker(channels, speaker, mic, generation, echo, shared, health)?;
        Ok((streams, mic_error))
    }

    fn add_mic(
        current: &mut Option<Self>,
        speaker: i32,
        cancel_echo: bool,
        shared: &Arc<Shared>,
        health: &Arc<Health>,
        reset_errors: impl FnOnce(),
    ) -> Result<Result<(), DeviceError>, DeviceError> {
        let generation = SLOT.generation();
        let echo = echo(cancel_echo);
        let mic = match Self::open_mic(generation, echo) {
            Ok(mic) => mic,
            Err(error) => return Ok(Err(error)),
        };
        // Drop the speaker-only streams only after the microphone opened
        // and started, so a failing microphone never drops a working output.
        *current = None;
        reset_errors();
        let stereo = Channels::Stereo;
        let opened =
            Self::open_speaker(stereo, speaker, Some(mic), generation, echo, shared, health);
        let (streams, mic_error) = match opened {
            Ok(streams) => (streams, None),
            // As in `open`, with a microphone of its generation.
            Err(_) => {
                health.broken.store(false, SeqCst);
                Self::open_as(Channels::Mono, speaker, true, cancel_echo, shared, health)?
            }
        };
        *current = Some(streams);
        Ok(mic_error.map_or(Ok(()), Err))
    }
}

impl Pair for Streams {
    /// Without a microphone, its id is AAUDIO_UNSPECIFIED.
    fn ids(&self) -> (i32, i32) {
        // SAFETY: the streams are live.
        let id = |stream: &Stream| unsafe { ffi::AAudioStream_getDeviceId(stream.ptr()) };
        (self.mic.as_ref().map_or(0, id), id(&self.speaker))
    }

    fn has_mic(&self) -> bool {
        self.mic.is_some()
    }
}

impl Drop for Streams {
    fn drop(&mut self) {
        // SAFETY: the speaker drops only here.
        unsafe { ManuallyDrop::drop(&mut self.speaker) };
        // Before Android 11 an AudioTrack could call back after its close
        // returned, and a speaker that fails to close calls on. Its periods
        // find the slot retired, so none touches the period or the
        // microphone, which drops after this.
        drop(SLOT.retire(self.generation));
    }
}

/// Where the speaker's callback finds its period: what one pair of
/// streams, the Turn's, owns, with a gate keyed by its generation, so a
/// callback that comes late finds nothing.
struct Slot {
    /// The generation shifted left, plus 1 while a period runs; 0 when
    /// nothing is armed.
    state: AtomicUsize,
    period: AtomicPtr<Period>,
    generations: AtomicUsize,
}

static SLOT: Slot = Slot::new();

impl Slot {
    const fn new() -> Self {
        Self {
            state: AtomicUsize::new(0),
            period: AtomicPtr::new(ptr::null_mut()),
            generations: AtomicUsize::new(0),
        }
    }

    /// A generation never used before, and never 0.
    fn generation(&self) -> usize {
        self.generations.fetch_add(1, Relaxed) % (usize::MAX >> 1) + 1
    }

    /// Panics if another period is armed, which the Turn rules out.
    fn arm(&self, generation: usize, period: Box<Period>) {
        let old = self.period.swap(Box::into_raw(period), Relaxed);
        assert!(old.is_null(), "two periods armed at once");
        self.state.store(generation << 1, Release);
    }

    /// Whether the period of `generation` is armed and not yet retired.
    fn armed(&self, generation: usize) -> bool {
        let state = self.state.load(Relaxed);
        state != 0 && state >> 1 == generation
    }

    /// Runs `f` on the period of `generation`, unless it has retired.
    /// `generation` comes from AAudio, so any value must be safe.
    fn enter<T>(&self, generation: usize, f: impl FnOnce(&mut Period) -> T) -> Option<T> {
        let idle = generation << 1;
        // 0 is the state with nothing armed.
        if idle == 0 {
            return None;
        }
        self.state
            .compare_exchange(idle, idle | 1, Acquire, Relaxed)
            .ok()?;
        // SAFETY: a state other than 0 means a period is armed, here for
        // this generation, and the busy bit keeps every other call and
        // `retire` off it until the store below.
        let result = f(unsafe { &mut *self.period.load(Relaxed) });
        self.state.store(idle, Release);
        Some(result)
    }

    /// Waits for a running period to end, keeps later ones of `generation`
    /// out, and returns its period.
    fn retire(&self, generation: usize) -> Box<Period> {
        let idle = generation << 1;
        while self
            .state
            .compare_exchange(idle, 0, Acquire, Relaxed)
            .is_err()
        {
            thread::yield_now();
        }
        let period = self.period.swap(ptr::null_mut(), Relaxed);
        // SAFETY: `arm` made it from a Box, and no period of this generation
        // runs again.
        unsafe { Box::from_raw(period) }
    }
}

/// What the speaker's callback owns, all allocated before the streams
/// start.
struct Period {
    /// None while the user denies the microphone.
    mic: Option<NonNull<ffi::AAudioStream>>,
    feed: Feed,
    /// The speaker's.
    channels: Channels,
    health: Arc<Health>,
    chunk: Box<[f32]>,
    /// Reads one period makes at most: the microphone's buffer and one more.
    reads: usize,
    backlog: Backlog,
}

impl Period {
    /// `output` arrives silent.
    fn run(&mut self, output: &mut [f32]) {
        self.health.beat();
        let heard = self.drain();
        self.hand(heard, output);
    }

    /// Runs the callback with the backlog, or with silence if the
    /// microphone failed.
    fn hand(&mut self, heard: bool, output: &mut [f32]) {
        for output in output.chunks_mut(MAX_PERIOD * self.channels.count()) {
            let backlog = &mut self.backlog;
            self.feed.run(output, |input, epoch| {
                if heard {
                    backlog.pull(input, epoch);
                }
                heard
            });
        }
    }

    /// Moves every microphone frame AAudio holds into the backlog, without
    /// waiting. Google's full-duplex samples read the input this way from
    /// the output callback. False if a read fails or there is no
    /// microphone.
    fn drain(&mut self) -> bool {
        let Some(mic) = self.mic else {
            return false;
        };
        for _ in 0..self.reads {
            // SAFETY: the microphone outlives the speaker's periods, only
            // this callback reads it, and `chunk` holds CHUNK mono frames.
            let read = unsafe {
                ffi::AAudioStream_read(
                    mic.as_ptr(),
                    self.chunk.as_mut_ptr().cast(),
                    CHUNK as i32,
                    0,
                )
            };
            // A disconnect also calls `failed`, which wakes the follower; a
            // wake here would lock.
            let Ok(frames) = usize::try_from(read) else {
                self.health.broken.store(true, SeqCst);
                return false;
            };
            let samples = &self.chunk[..frames.min(CHUNK)];
            self.backlog.push(samples.iter().copied());
            if frames < CHUNK {
                break;
            }
        }
        true
    }
}

/// AAudio calls this for each speaker period, with the speaker's generation
/// in SLOT as `generation`.
unsafe extern "C" fn render(
    _: *mut ffi::AAudioStream,
    generation: *mut c_void,
    data: *mut c_void,
    frames: i32,
) -> ffi::aaudio_data_callback_result_t {
    let samples = data.cast::<f32>();
    let ran = SLOT.enter(generation.addr(), |period| {
        if let Ok(frames) = usize::try_from(frames)
            && frames > 0
            && !samples.is_null()
            && samples.is_aligned()
        {
            let len = frames * period.channels.count();
            // SAFETY: AAudio passes `frames` f32 samples of each channel the
            // stream opened with for us to write during the call; zeroing
            // them first makes the slice valid even if they were never
            // written.
            let output = unsafe {
                ptr::write_bytes(samples, 0, len);
                slice::from_raw_parts_mut(samples, len)
            };
            period.run(output);
        }
    });
    match ran {
        Some(()) => ffi::AAUDIO_CALLBACK_RESULT_CONTINUE as _,
        None => ffi::AAUDIO_CALLBACK_RESULT_STOP as _,
    }
}

/// AAudio calls this when a stream fails or disconnects, on a thread of its
/// own or on the speaker's callback thread, with the streams' generation in
/// SLOT as `generation`. It may come after the streams closed, so only the
/// streams armed in SLOT, which are the Turn's, wake its holder. The lock is
/// held only to set flags, and AAudio's header asks this callback to signal
/// another thread.
unsafe extern "C" fn failed(_: *mut ffi::AAudioStream, generation: *mut c_void, _: i32) {
    if !SLOT.armed(generation.addr()) {
        return;
    }
    if let Some(health) = &*lock(&HOLDER) {
        health.report();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicI32;
    use std::sync::mpsc;

    use super::*;
    use crate::Boundary;
    use crate::turn::TESTS;

    const FRAMES: usize = 4;

    fn health() -> Arc<Health> {
        Arc::new(Health::new(&Arc::new(Control::new(Choice::default()))))
    }

    /// A Period that reads no microphone.
    fn idle_period(shared: &Arc<Shared>) -> Box<Period> {
        Box::new(Period {
            mic: None,
            feed: Feed::new(
                shared,
                MAX_PERIOD,
                Channels::Mono,
                Echo::Platform { levels: true },
            ),
            channels: Channels::Mono,
            health: health(),
            chunk: Box::new([]),
            reads: 0,
            backlog: Backlog::new(0, 0),
        })
    }

    /// Howl levels a microphone unless its session reads Android's gain
    /// control on: a query that failed counts as off. The rest of the
    /// path stays as it was.
    #[test]
    fn howl_levels_unless_the_session_reads_android_gain_control_on() {
        for (agc, levels) in [(Some(true), true), (Some(false), false), (None, false)] {
            let platform = Echo::Platform { levels: false };
            assert_eq!(
                with_agc(platform, agc),
                Echo::Platform { levels },
                "{agc:?}"
            );
            for echo in [Echo::Software, Echo::Off { levels: false }] {
                assert_eq!(with_agc(echo, agc), echo, "{agc:?}");
            }
        }
    }

    /// Howl's canceller never shares a microphone with Android's.
    #[test]
    fn only_android_echo_cancelling_opens_a_voice_communication_microphone() {
        let communication = ffi::AAUDIO_INPUT_PRESET_VOICE_COMMUNICATION as _;
        assert_eq!(mic_preset(Echo::Platform { levels: false }), communication);
        assert_ne!(mic_preset(Echo::Software), communication);
        assert_ne!(mic_preset(Echo::Off { levels: false }), communication);
    }

    #[test]
    fn a_crossing_clears_the_backlog_before_it_hands_input() {
        let heard = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&heard);
        let boundary = Boundary::default();
        let shared = Arc::new(Shared::new(boundary.clone(), move |input, _, _, _| {
            lock(&sink).extend_from_slice(input);
        }));
        let mut period = idle_period(&shared);
        period.backlog = Backlog::new(4096, 1920);
        period.backlog.push(std::iter::repeat_n(0.5_f32, 1920));
        boundary.cross();
        period.hand(true, &mut [0.0; 960]);
        let got = lock(&heard);
        assert_eq!(got.len(), 960);
        assert!(
            got.iter().all(|&s| s == 0.0),
            "the backlog from before the crossing leaked"
        );
    }

    #[test]
    fn retire_waits_for_a_running_period_and_keeps_late_ones_out() {
        let slot = Slot::new();
        let shared = Arc::new(Shared::new(Boundary::default(), |_, _, _, _| {}));
        let generation = slot.generation();
        slot.arm(generation, idle_period(&shared));
        let (inside, leave) = (AtomicBool::new(false), AtomicBool::new(false));
        thread::scope(|scope| {
            let running = scope.spawn(|| {
                slot.enter(generation, |_| {
                    inside.store(true, SeqCst);
                    while !leave.load(SeqCst) {
                        thread::yield_now();
                    }
                })
            });
            while !inside.load(SeqCst) {
                thread::yield_now();
            }
            let retiring = scope.spawn(|| drop(slot.retire(generation)));
            thread::sleep(Duration::from_millis(50));
            let early = retiring.is_finished();
            leave.store(true, SeqCst);
            assert!(!early, "retired during a period");
            assert_eq!(running.join().unwrap(), Some(()));
            retiring.join().unwrap();
        });
        assert_eq!(slot.enter(generation, |_| ()), None, "a late period ran");
        let next = slot.generation();
        slot.arm(next, idle_period(&shared));
        assert_eq!(slot.enter(generation, |_| ()), None, "an old period ran");
        assert_eq!(slot.enter(next, |_| ()), Some(()));
        drop(slot.retire(next));
        assert_eq!(Arc::strong_count(&shared), 1, "a period was kept");
    }

    #[test]
    fn a_long_speaker_period_reaches_the_callback_in_slices() {
        let lengths = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&lengths);
        let shared = Arc::new(Shared::new(
            Boundary::default(),
            move |input, _, output, _| {
                assert_eq!(input.len(), output.len());
                output.fill([1.0; 2]);
                lock(&seen).push(output.len());
            },
        ));
        let mut period = idle_period(&shared);
        for channels in [Channels::Mono, Channels::Stereo] {
            period.channels = channels;
            let echo = Echo::Platform { levels: true };
            period.feed = Feed::new(&shared, MAX_PERIOD, channels, echo);
            let mut output = vec![0.0; (MAX_PERIOD + 100) * channels.count()];
            period.run(&mut output);
            let lengths = mem::take(&mut *lock(&lengths));
            assert_eq!(lengths, [MAX_PERIOD, 100], "{channels:?}");
            assert!(output.iter().all(|&s| s == 1.0), "{channels:?}");
        }
    }

    /// Streams that touch no device but arm SLOT as Streams do. They count
    /// their drops, and report a failure as they close if `fail` is set.
    struct Fake {
        ids: (i32, i32),
        has_mic: bool,
        open: Arc<AtomicI32>,
        fail: bool,
        generation: usize,
    }

    impl Fake {
        fn new(shared: &Arc<Shared>, open: Arc<AtomicI32>, has_mic: bool) -> Self {
            open.fetch_add(1, SeqCst);
            let generation = SLOT.generation();
            SLOT.arm(generation, idle_period(shared));
            Self {
                ids: (if has_mic { 3 } else { 0 }, 4),
                has_mic,
                open,
                fail: false,
                generation,
            }
        }
    }

    /// Calls `failed` as AAudio does for streams of `generation`.
    fn fail(generation: usize) {
        // SAFETY: `failed` dereferences none of its arguments.
        unsafe { failed(ptr::null_mut(), ptr::without_provenance_mut(generation), 0) };
    }

    impl Pair for Fake {
        fn ids(&self) -> (i32, i32) {
            self.ids
        }

        fn has_mic(&self) -> bool {
            self.has_mic
        }
    }

    /// Fake opener driven by closures for unit tests.
    struct FakeOpener<F> {
        open_fn: F,
        /// Whether each open asked for echo cancellation.
        cancel_echo: Arc<Mutex<Vec<bool>>>,
        open: Arc<AtomicI32>,
        opens: Arc<AtomicI32>,
        mic_tries: Arc<AtomicI32>,
        mic_error: Option<DeviceError>,
    }

    impl<F> Opener<Fake> for FakeOpener<F>
    where
        F: FnMut(
            i32,
            bool,
            &Arc<Shared>,
            &Arc<Health>,
        ) -> Result<(Fake, Option<DeviceError>), DeviceError>,
    {
        fn open(
            &mut self,
            speaker: i32,
            want_mic: bool,
            cancel_echo: bool,
            shared: &Arc<Shared>,
            health: &Arc<Health>,
        ) -> Result<(Fake, Option<DeviceError>), DeviceError> {
            lock(&self.cancel_echo).push(cancel_echo);
            (self.open_fn)(speaker, want_mic, shared, health)
        }

        fn add_mic(
            &mut self,
            current: &mut Option<Fake>,
            _: i32,
            _: bool,
            shared: &Arc<Shared>,
            _: &Arc<Health>,
            reset_errors: impl FnOnce(),
        ) -> Result<Result<(), DeviceError>, DeviceError> {
            self.mic_tries.fetch_add(1, SeqCst);
            if let Some(err) = self.mic_error {
                return Ok(Err(err));
            }
            *current = None;
            reset_errors();
            self.opens.fetch_add(1, SeqCst);
            *current = Some(Fake::new(shared, Arc::clone(&self.open), true));
            Ok(Ok(()))
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            self.open.fetch_sub(1, SeqCst);
            // As a speaker that fails while it closes.
            if self.fail {
                fail(self.generation);
            }
            drop(SLOT.retire(self.generation));
        }
    }

    /// Lists `listing` and keeps each steer.
    #[derive(Default)]
    struct FakeRouter {
        listing: Listing,
        steers: Vec<Option<i32>>,
    }

    impl Router for FakeRouter {
        fn listing(&mut self) -> Listing {
            self.listing.clone()
        }

        fn steer(&mut self, id: Option<i32>) {
            self.steers.push(id);
        }
    }

    type Events = Arc<Mutex<Vec<DeviceEvent>>>;

    struct Rig {
        follower: Follower<Fake>,
        events: Events,
        /// Fakes not yet dropped.
        open: Arc<AtomicI32>,
        /// Opens so far.
        opens: Arc<AtomicI32>,
        /// Mic reopen attempts on a running speaker-only pair.
        mic_tries: Arc<AtomicI32>,
        /// Whether each open asked for a microphone.
        hears: Arc<Mutex<Vec<bool>>>,
        /// Whether each open asked for echo cancellation.
        cancel_echo: Arc<Mutex<Vec<bool>>>,
        /// When set, microphone open fails with this error while the speaker opens.
        mic_error: Option<DeviceError>,
        /// Whether Android audio focus is currently lost.
        focus_lost: bool,
        router: FakeRouter,
    }

    /// A follower whose events land in a list, and which stops as a dropped
    /// Duplex does when an event matches `stop_on`.
    fn setup(stop_on: fn(&DeviceEvent) -> bool) -> Rig {
        let control = Arc::new(Control::new(Choice::default()));
        let events = Events::default();
        let (seen, stopper) = (Arc::clone(&events), Arc::clone(&control));
        let emit = control.reporter(move |event| {
            if stop_on(&event) {
                stopper.stop();
            }
            lock(&seen).push(event);
        });
        let shared = Arc::new(Shared::new(Boundary::default(), |_, _, _, _| {}));
        Rig {
            follower: Follower::new(&control, &shared, emit),
            events,
            open: Arc::default(),
            opens: Arc::default(),
            mic_tries: Arc::default(),
            hears: Arc::default(),
            cancel_echo: Arc::default(),
            mic_error: None,
            focus_lost: false,
            router: FakeRouter::default(),
        }
    }

    impl Rig {
        /// A look, after a stream error if `failed`.
        fn follow(&mut self, chosen: bool, failed: bool) {
            self.follow_as(chosen, failed, Some(true));
        }

        /// `follow`, with the user's answer for the microphone.
        fn follow_as(&mut self, chosen: bool, failed: bool, allowed: Option<bool>) {
            if failed {
                self.follower.health.broken.store(true, SeqCst);
            }
            let (open, opens) = (Arc::clone(&self.open), Arc::clone(&self.opens));
            let hears = Arc::clone(&self.hears);
            let mic_error = self.mic_error;
            self.follow_with(chosen, allowed, move |_, mic, shared, _| {
                opens.fetch_add(1, SeqCst);
                lock(&hears).push(mic);
                if mic && let Some(err) = mic_error {
                    Ok((Fake::new(shared, Arc::clone(&open), false), Some(err)))
                } else {
                    Ok((Fake::new(shared, Arc::clone(&open), mic), None))
                }
            });
        }

        fn follow_with(
            &mut self,
            chosen: bool,
            allowed: Option<bool>,
            open_fn: impl FnMut(
                i32,
                bool,
                &Arc<Shared>,
                &Arc<Health>,
            ) -> Result<(Fake, Option<DeviceError>), DeviceError>,
        ) {
            let choice = self.follower.control.state().choice.clone();
            let mut opener = FakeOpener {
                open_fn,
                cancel_echo: Arc::clone(&self.cancel_echo),
                open: Arc::clone(&self.open),
                opens: Arc::clone(&self.opens),
                mic_tries: Arc::clone(&self.mic_tries),
                mic_error: self.mic_error,
            };
            let focus_lost = self.focus_lost;
            let router = &mut self.router;
            self.follower
                .step(choice, chosen, allowed, focus_lost, &mut opener, router);
        }

        fn taken(&self) -> Vec<DeviceEvent> {
            mem::take(&mut *lock(&self.events))
        }
    }

    /// What a follower that lists nothing reports for streams on these ids.
    fn switched(input: i32, output: i32, chosen: bool) -> DeviceEvent {
        switched_in(&Listing::default(), input, output, chosen.then_some(output))
    }

    /// `switched`, for a speaker whose microphone fails with `error`.
    fn alone(output: i32, error: DeviceError) -> DeviceEvent {
        DeviceEvent::SpeakerOnly {
            output: android_routes::running(&Listing::default(), true, output, None),
            error,
        }
    }

    fn switched_in(listing: &Listing, input: i32, output: i32, wanted: Option<i32>) -> DeviceEvent {
        DeviceEvent::Switched {
            input: android_routes::running(listing, false, input, None),
            output: android_routes::running(listing, true, output, wanted),
        }
    }

    /// Android 11 or older, where a choice opens the speaker on its id.
    fn by_id() -> Listing {
        android_routes::parse("e\no\t4\t2\t0\t\t\no\t6\t1\t0\t\t")
    }

    /// A follower on `by_id` whose Choice asks for the earpiece, which
    /// opens new streams.
    fn choose_earpiece(rig: &mut Rig) {
        rig.router.listing = by_id();
        rig.follower
            .control
            .set(|state| state.choice.output = Some("1:".into()));
    }

    fn listed() -> DeviceEvent {
        DeviceEvent::Devices {
            inputs: Vec::new(),
            outputs: Vec::new(),
        }
    }

    #[test]
    fn healthy_streams_stay_and_a_failure_a_stall_or_a_read_error_opens_new_ones() {
        let _turns = lock(&TESTS);
        let mut rig = setup(|_| false);
        rig.follow(true, false);
        assert_eq!(rig.taken(), [listed(), switched(3, 4, false)]);
        rig.follow(false, false);
        rig.follow(true, false);
        assert_eq!(rig.opens.load(SeqCst), 1, "healthy streams opened again");
        assert_eq!(
            rig.taken(),
            [switched(3, 4, false)],
            "a choose without a report"
        );
        rig.follow(false, true);
        assert_eq!(rig.opens.load(SeqCst), 2, "an error callback");
        rig.follower.health.broken.store(true, SeqCst);
        rig.follow(false, false);
        assert_eq!(rig.opens.load(SeqCst), 3, "a failed read");
        let health = &rig.follower.health;
        health.last.store(0, Relaxed);
        thread::sleep(STALL.saturating_sub(health.epoch.elapsed()));
        rig.follow(false, false);
        assert_eq!(rig.opens.load(SeqCst), 4, "a stall");
        assert_eq!(rig.open.load(SeqCst), 1, "old streams left open");
        let reopened = vec![switched(3, 4, false); 3];
        assert_eq!(rig.taken(), reopened, "each new pair is reported");
    }

    #[test]
    fn a_choice_that_turns_echo_cancellation_off_opens_new_streams_without_it() {
        let _turns = lock(&TESTS);
        let mut rig = setup(|_| false);
        rig.follow(true, false);
        rig.follower.control.choose(Choice {
            cancel_echo: false,
            ..Choice::default()
        });
        rig.follow(true, false);
        rig.follow(true, false);
        assert_eq!(*lock(&rig.cancel_echo), [true, false]);
        assert_eq!(rig.open.load(SeqCst), 1, "old streams left open");
        let on = switched(3, 4, false);
        assert_eq!(rig.taken(), [listed(), on.clone(), on.clone(), on]);
    }

    #[test]
    fn a_denied_microphone_leaves_the_speaker_alone_until_the_user_allows_it() {
        let _turns = lock(&TESTS);
        let mut rig = setup(|_| false);
        let mic = |allowed| DeviceEvent::Microphone { allowed };
        rig.follow_as(true, false, Some(false));
        assert_eq!(rig.taken(), [listed(), switched(0, 4, false), mic(false)]);
        rig.follow_as(false, false, Some(false));
        assert_eq!(rig.taken(), [], "no change");
        rig.follow_as(false, false, Some(true));
        assert_eq!(rig.taken(), [switched(3, 4, false), mic(true)]);
        rig.follow_as(false, false, None);
        assert_eq!(*lock(&rig.hears), [false]);
        assert_eq!(rig.mic_tries.load(SeqCst), 1);
        assert_eq!(rig.open.load(SeqCst), 1, "old streams left open");
        assert_eq!(rig.taken(), []);
    }

    /// With no answer on the permission, a microphone that fails is a
    /// failure, never a denial, and each poll tries it again.
    #[test]
    fn an_unknown_permission_never_reads_a_failing_mic_as_denied() {
        let _turns = lock(&TESTS);
        let mut rig = setup(|_| false);
        let err = DeviceError::Os {
            step: "open microphone",
            status: ffi::AAUDIO_ERROR_INTERNAL,
        };
        rig.mic_error = Some(err);
        rig.follow_as(true, false, None);
        assert_eq!(rig.taken(), [listed(), alone(4, err)]);
        assert_eq!(rig.open.load(SeqCst), 1, "speaker should be open");
        let speaker_gen = rig.follower.streams.as_ref().unwrap().generation;

        // Next poll still fails: speaker stays untouched and no duplicate event.
        rig.follow_as(false, false, None);
        assert_eq!(rig.taken(), []);
        assert_eq!(rig.mic_tries.load(SeqCst), 1);
        assert_eq!(
            rig.follower.streams.as_ref().unwrap().generation,
            speaker_gen,
            "working speaker was replaced during failed mic retry"
        );

        // The microphone works on a later poll and clears the error.
        rig.mic_error = None;
        rig.follow_as(false, false, None);
        assert_eq!(rig.taken(), [switched(3, 4, false)]);
        assert_eq!(rig.open.load(SeqCst), 1);
        assert!(rig.follower.streams.as_ref().unwrap().has_mic);
    }

    #[test]
    fn a_failed_mic_reopen_after_grant_keeps_the_working_output_and_reports_the_error() {
        let _turns = lock(&TESTS);
        let mut rig = setup(|_| false);
        let mic = |allowed| DeviceEvent::Microphone { allowed };
        let err = DeviceError::Os {
            step: "open microphone",
            status: ffi::AAUDIO_ERROR_UNAVAILABLE,
        };
        // Denied: speaker runs alone.
        rig.follow_as(true, false, Some(false));
        assert_eq!(rig.taken(), [listed(), switched(0, 4, false), mic(false)]);
        let speaker_gen = rig.follower.streams.as_ref().unwrap().generation;

        // Granted, but mic open fails: keep the working speaker untouched and
        // report the real error.
        rig.mic_error = Some(err);
        rig.follow_as(false, false, Some(true));
        assert_eq!(
            rig.follower.streams.as_ref().unwrap().generation,
            speaker_gen,
            "working output was dropped on failed mic reopen"
        );
        assert_eq!(rig.open.load(SeqCst), 1);
        assert_eq!(rig.taken(), [alone(4, err), mic(true)]);

        // Same failure on next poll stays quiet and keeps speaker untouched.
        rig.follow_as(false, false, Some(true));
        assert_eq!(rig.taken(), []);
        assert_eq!(
            rig.follower.streams.as_ref().unwrap().generation,
            speaker_gen
        );

        // Once mic succeeds, full duplex opens and Switched clears the error.
        rig.mic_error = None;
        rig.follow_as(false, false, Some(true));
        assert_eq!(rig.taken(), [switched(3, 4, false)]);
        assert!(rig.follower.streams.as_ref().unwrap().has_mic);
        assert_eq!(rig.open.load(SeqCst), 1);
    }

    #[test]
    fn an_initial_mic_failure_with_permission_opens_the_speaker_alone_and_reports_the_error() {
        let _turns = lock(&TESTS);
        let mut rig = setup(|_| false);
        let err = DeviceError::Os {
            step: "open microphone",
            status: ffi::AAUDIO_ERROR_UNAVAILABLE,
        };
        rig.mic_error = Some(err);
        rig.follow_as(true, false, Some(true));
        assert_eq!(rig.open.load(SeqCst), 1, "speaker should open alone");
        assert!(!rig.follower.streams.as_ref().unwrap().has_mic);
        assert_eq!(rig.taken(), [listed(), alone(4, err)]);
    }

    #[test]
    fn a_speaker_alone_calls_back_with_silence_for_the_microphone() {
        let _turns = lock(&TESTS);
        let inputs = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&inputs);
        let shared = Arc::new(Shared::new(Boundary::default(), move |input, _, _, _| {
            lock(&seen).push(input.iter().all(|&s| s == 0.0));
        }));
        let (streams, mic_err) = Streams::open(0, false, true, &shared, &health()).unwrap();
        assert!(mic_err.is_none());
        assert!(streams.mic.is_none());
        assert_eq!(streams.ids().0, 0, "a microphone without a stream");
        let end = Instant::now() + Duration::from_secs(2);
        while lock(&inputs).len() < 10 && Instant::now() < end {
            thread::sleep(Duration::from_millis(10));
        }
        drop(streams);
        let inputs = lock(&inputs);
        assert!(inputs.len() >= 10, "{} periods", inputs.len());
        assert!(
            inputs.iter().all(|&silent| silent),
            "a sample without a microphone"
        );
    }

    /// The device's API level.
    fn api() -> u32 {
        let sdk = std::process::Command::new("getprop")
            .arg("ro.build.version.sdk")
            .output()
            .unwrap();
        String::from_utf8(sdk.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    #[test]
    fn the_voice_settings_are_found_from_android_9() {
        let api = api();
        let found = voice_setters().map(|setter| setter.is_some());
        assert_eq!(found, [api >= 28; 4], "API {api}");
    }

    #[test]
    fn a_new_choice_closes_the_old_streams_before_it_opens_new_ones() {
        let _turns = lock(&TESTS);
        let mut rig = setup(|_| false);
        rig.follow(true, false);
        rig.taken();
        choose_earpiece(&mut rig);
        let open = Arc::clone(&rig.open);
        let speakers = Arc::new(Mutex::new(Vec::new()));
        let opened = Arc::clone(&speakers);
        rig.follow_with(true, Some(true), move |speaker, _, shared, _| {
            assert_eq!(open.load(SeqCst), 0, "the old streams ran on");
            lock(&opened).push(speaker);
            Ok((Fake::new(shared, Arc::clone(&open), true), None))
        });
        assert_eq!(*lock(&speakers), [6], "the earpiece's id");
        assert_eq!(
            rig.router.steers,
            [],
            "Android 11 has no communication device"
        );
        let events = rig.taken();
        let listed = android_routes::outputs(&by_id());
        assert_eq!(
            events[0],
            DeviceEvent::Devices {
                inputs: Vec::new(),
                outputs: listed
            }
        );
        // The fake runs on 4, not the 6 it was asked for.
        assert_eq!(events.last(), Some(&switched_in(&by_id(), 3, 4, Some(6))));
    }

    #[test]
    fn from_android_12_a_choice_moves_the_call_once_and_no_choice_gives_it_back() {
        let _turns = lock(&TESTS);
        let mut rig = setup(|_| false);
        let phone = "c\no\t4\t2\t1\t\t\no\t9\t7\t0\tAA:BB\tWH-1000XM5";
        rig.router.listing = android_routes::parse(phone);
        rig.follow(true, false);
        let choose = |rig: &mut Rig, output: Option<&str>| {
            let output = output.map(Into::into);
            rig.follower
                .control
                .set(|state| state.choice.output = output);
        };
        choose(&mut rig, Some("7:AA:BB"));
        rig.follow(true, false);
        assert_eq!(rig.router.steers, [Some(9)]);
        assert_eq!(rig.opens.load(SeqCst), 2, "no new streams on the new route");
        rig.follow(false, false);
        rig.follow(true, false);
        assert_eq!(rig.router.steers, [Some(9)], "set again");
        assert_eq!(rig.opens.load(SeqCst), 2);
        choose(&mut rig, None);
        rig.follow(true, false);
        assert_eq!(rig.router.steers, [Some(9), None]);
        assert_eq!(rig.opens.load(SeqCst), 3);
        assert_eq!(rig.open.load(SeqCst), 1, "old streams left open");
    }

    #[test]
    fn a_headset_android_does_not_take_is_set_again_after_a_wait() {
        let _turns = lock(&TESTS);
        let mut rig = setup(|_| false);
        rig.router.listing = android_routes::parse("c\no\t4\t2\t1\t\t\no\t9\t7\t0\tAA:BB\t");
        rig.follower
            .control
            .set(|state| state.choice.output = Some("7:AA:BB".into()));
        rig.follow(true, false);
        rig.follow(false, false);
        assert_eq!(rig.router.steers, [Some(9)], "the link gets time");
        let (id, at) = rig.follower.steered.unwrap();
        rig.follower.steered = Some((id, at - SETTLE));
        rig.follow(false, false);
        assert_eq!(rig.router.steers, [Some(9), Some(9)], "the speaker stayed");
        assert_eq!(rig.opens.load(SeqCst), 1, "the call went on");
        rig.router.listing = android_routes::parse("c\no\t4\t2\t0\t\t\no\t9\t7\t1\tAA:BB\t");
        let (id, at) = rig.follower.steered.unwrap();
        rig.follower.steered = Some((id, at - SETTLE));
        rig.follow(false, false);
        assert_eq!(rig.router.steers, [Some(9), Some(9)], "calls use it");
    }

    #[test]
    fn a_failure_the_old_streams_report_as_they_close_leaves_the_new_ones() {
        let _turns = lock(&TESTS);
        let mut rig = setup(|_| false);
        rig.follow(true, false);
        rig.follower.streams.as_mut().unwrap().fail = true;
        choose_earpiece(&mut rig);
        rig.follow(true, false);
        assert_eq!(rig.opens.load(SeqCst), 2);
        assert!(!rig.follower.health.broken.load(SeqCst));
    }

    #[test]
    fn a_failure_gives_up_the_turn_and_is_reported_once() {
        let _turns = lock(&TESTS);
        let mut rig = setup(|_| false);
        let error = DeviceError::Os {
            step: "open microphone",
            status: ffi::AAUDIO_ERROR_INTERNAL,
        };
        for chosen in [true, false, false, true] {
            rig.follow_with(chosen, Some(true), |_, _, _, _| Err(error));
            assert!(rig.follower.turn.is_none(), "no streams, but the turn kept");
        }
        let failed = DeviceEvent::Failed(error);
        assert_eq!(rig.taken(), [listed(), failed.clone(), failed]);
    }

    #[test]
    fn no_event_starts_and_no_streams_stay_once_the_duplex_drops() {
        let _turns = lock(&TESTS);
        let mut rig = setup(|event| matches!(event, DeviceEvent::Devices { .. }));
        rig.follow(true, false);
        assert_eq!(rig.taken(), [listed()], "dropped in on_event");
        assert_eq!(rig.opens.load(SeqCst), 0, "streams opened after the drop");

        let mut rig = setup(|_| false);
        let control = Arc::clone(&rig.follower.control);
        let open = Arc::clone(&rig.open);
        rig.follow_with(true, Some(true), move |_, _, shared, _| {
            control.stop();
            Ok((Fake::new(shared, Arc::clone(&open), true), None))
        });
        assert_eq!(rig.taken(), [listed()], "dropped during the open");
        assert_eq!(rig.open.load(SeqCst), 0, "streams kept after the drop");
        assert!(rig.follower.turn.is_none());
    }

    #[test]
    fn a_duplex_opens_its_streams_once_another_has_none() {
        let _turns = lock(&TESTS);
        let mut first = setup(|_| false);
        first.follow(true, false);
        let mut second = setup(|_| false);
        let waiter = thread::spawn(move || {
            second.follow(true, false);
            second
        });
        thread::sleep(Duration::from_millis(200));
        assert!(!waiter.is_finished(), "two pairs of streams at once");
        drop(first);
        let second = waiter.join().unwrap();
        assert_eq!(second.open.load(SeqCst), 1);
    }

    #[test]
    fn a_drop_wakes_a_duplex_that_waits_for_its_turn() {
        let _turns = lock(&TESTS);
        let mut first = setup(|_| false);
        first.follow(true, false);
        let mut second = setup(|_| false);
        let control = Arc::clone(&second.follower.control);
        let (sent, ended) = mpsc::channel();
        thread::spawn(move || {
            second.follow(true, false);
            let _ = sent.send((second.opens.load(SeqCst), second.follower.turn.is_some()));
        });
        thread::sleep(Duration::from_millis(50));
        control.stop();
        let ended = ended.recv_timeout(Duration::from_secs(1));
        drop(first);
        assert_eq!(ended, Ok((0, false)), "(opens, turn held)");
    }

    #[test]
    fn only_an_error_of_the_open_streams_wakes_the_follower() {
        let _turns = lock(&TESTS);
        let mut rig = setup(|_| false);
        let woken = |rig: &Rig| {
            let changed = mem::take(&mut rig.follower.control.state().changed);
            rig.follower.health.broken.swap(false, SeqCst) && changed
        };
        let streams = |rig: &Rig| rig.follower.streams.as_ref().unwrap().generation;
        fail(0);
        assert!(!woken(&rig), "no streams yet");
        rig.follow(true, false);
        let old = streams(&rig);
        fail(old);
        assert!(woken(&rig));
        choose_earpiece(&mut rig);
        rig.follow(true, false);
        fail(old);
        assert!(!woken(&rig), "an error of closed streams");
        fail(streams(&rig));
        assert!(woken(&rig));
    }

    #[test]
    fn a_speaker_period_plays_silence_where_the_callback_writes_nothing_and_none_runs_after_retire()
    {
        let _turns = lock(&TESTS);
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let shared = Arc::new(Shared::new(Boundary::default(), move |_, _, _, _| {
            counted.fetch_add(1, SeqCst);
        }));
        let generation = SLOT.generation();
        SLOT.arm(generation, idle_period(&shared));
        let period = |output: &mut [f32]| {
            // SAFETY: `output` holds as many samples as AAudio is told.
            unsafe {
                render(
                    ptr::null_mut(),
                    ptr::without_provenance_mut(generation),
                    output.as_mut_ptr().cast(),
                    output.len() as i32,
                )
            }
        };
        let (go, stop) = (
            ffi::AAUDIO_CALLBACK_RESULT_CONTINUE as ffi::aaudio_data_callback_result_t,
            ffi::AAUDIO_CALLBACK_RESULT_STOP as ffi::aaudio_data_callback_result_t,
        );
        let mut output = [7.0; FRAMES];
        assert_eq!(period(&mut output), go);
        assert_eq!(output, [0.0; FRAMES], "samples AAudio left there played");
        assert_eq!(period(&mut []), go);
        assert_eq!(
            calls.load(SeqCst),
            1,
            "an empty period reached the callback"
        );
        drop(SLOT.retire(generation));
        assert_eq!(period(&mut output), stop);
        assert_eq!(calls.load(SeqCst), 1, "a period ran after retire");
    }

    #[test]
    fn no_generation_enters_a_slot_with_nothing_armed() {
        let slot = Slot::new();
        for generation in [0, 1 << (usize::BITS - 1)] {
            assert_eq!(slot.enter(generation, |_| ()), None, "{generation}");
        }
    }

    #[test]
    fn after_a_failed_microphone_read_the_callback_hears_silence() {
        let heard = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&heard);
        let shared = Arc::new(Shared::new(Boundary::default(), move |input, _, _, _| {
            lock(&seen).extend_from_slice(input);
        }));
        let mut period = idle_period(&shared);
        period.backlog = Backlog::new(FRAMES, FRAMES);
        period.backlog.push([1.0; FRAMES].into_iter());
        period.hand(false, &mut [0.0; FRAMES]);
        assert_eq!(mem::take(&mut *lock(&heard)), [0.0; FRAMES]);
        period.hand(true, &mut [0.0; FRAMES]);
        assert_eq!(*lock(&heard), [1.0; FRAMES], "the backlog was lost");
    }

    #[test]
    fn only_a_float_stream_at_48_khz_in_its_channels_with_a_burst_and_a_buffer_opens() {
        let float = ffi::AAUDIO_FORMAT_PCM_FLOAT as ffi::aaudio_format_t;
        let rate = SAMPLE_RATE as i32;
        for (wanted, count) in [(Channels::Mono, 1), (Channels::Stereo, 2)] {
            let shape = |channels| sized(wanted, (float, channels, rate, 96, 960));
            assert_eq!(shape(count), Some((96, 960)));
            assert_eq!(shape(3 - count), None);
        }
        let wrong = [
            (ffi::AAUDIO_FORMAT_PCM_I16 as _, 1, rate, 96, 960),
            (float, 1, 44_100, 96, 960),
            (float, 1, rate, -1, 960),
            (float, 1, rate, 96, -1),
            (float, 1, rate, 0, 960),
            (float, 1, rate, 96, 0),
        ];
        for shape in wrong {
            assert_eq!(sized(Channels::Mono, shape), None, "{shape:?}");
        }
    }

    #[test]
    fn a_stall_counts_from_the_last_speaker_period_and_not_from_before_the_open() {
        let _turns = lock(&TESTS);
        let mut rig = setup(|_| false);
        let opened = Arc::new(Mutex::new(None));
        let (open, stamp) = (Arc::clone(&rig.open), Arc::clone(&opened));
        rig.follow_with(true, Some(true), move |_, _, shared, _| {
            let streams = Fake::new(shared, Arc::clone(&open), true);
            *lock(&stamp) = Some(Instant::now());
            Ok((streams, None))
        });
        let opened = lock(&opened).expect("opened");
        let health = Arc::clone(&rig.follower.health);
        assert!(health.last() >= opened, "a slow open counted as a stall");
        health.last.store(0, Relaxed);
        assert_eq!(rig.follower.due(), health.epoch + STALL);
    }

    #[test]
    fn audio_focus_loss_closes_streams_reports_interrupted_and_gain_reopens() {
        let _turns = lock(&TESTS);
        let mut rig = setup(|_| false);
        rig.follow(true, false);
        assert_eq!(rig.taken(), [listed(), switched(3, 4, false)]);
        assert_eq!(rig.open.load(SeqCst), 1);

        // Losing focus drops streams and reports Interrupted once.
        rig.focus_lost = true;
        rig.follow(false, false);
        assert_eq!(rig.open.load(SeqCst), 0, "streams stayed open during loss");
        assert!(rig.follower.turn.is_none(), "turn kept during loss");
        assert_eq!(rig.taken(), [DeviceEvent::Failed(DeviceError::Interrupted)]);
        rig.follow(false, false);
        assert_eq!(rig.taken(), [], "duplicate Interrupted");

        // Regaining focus reopens streams and clears Interrupted via Switched.
        rig.focus_lost = false;
        rig.follow(false, false);
        assert_eq!(rig.open.load(SeqCst), 1, "streams did not reopen on gain");
        assert_eq!(rig.taken(), [switched(3, 4, false)]);
    }

    #[test]
    fn a_focus_change_wakes_the_follower() {
        let _turns = lock(&TESTS);
        let control = Arc::new(Control::new(Choice::default()));
        *lock(&FOCUS) = Some((Arc::clone(&control), Focus::default()));
        focus_changed(-2);
        assert!(control.state().changed);
        *lock(&FOCUS) = None;
    }
}
