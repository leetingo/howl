//! The Android entry: the device's video, whose decoders draw into the
//! surface of the newest native view of their screen: the watch's or the
//! preview's; the system's switch, which only draws; the navigation bar
//! hidden while the watch fills the screen; the screen kept on; the volume
//! keys in a call; the watch's progress line kept from the back swipe; and
//! the app's move to the background.

use std::rc::Rc;
use std::sync::Arc;

use howl_ui::core::Video;
use howl_ui::media::{DeviceVideo, Screen, Shows, screen_view};
use nsh::jni::JNIEnv;
use nsh::jni::objects::{GlobalRef, JObject, JValue};
use nsh::{ComponentContext, Components, NativeComponent};
use nsh_core::JsonValue;
use nsh_core::prelude::{native_components, run_on_main_thread};

use howl_ui::theme::PHONE;

use crate::{
    CALL_VOLUME_KEYS, EDGE_SWIPES_KEPT, NAV_BAR_HIDDEN, REWIND, SCREEN_KEPT_ON, SWITCH_VIEW,
};

/// The device's video, which shows on the newest view of each screen.
pub fn video() -> Option<Arc<dyn Video>> {
    let video = DeviceVideo::new(
        |shows, picture| Screen::show(shows, &picture),
        Screen::clear,
    );
    Some(Arc::new(video.rewinding(REWIND)))
}

/// Moves the app's task to the background. If that fails, the app stays in
/// front and the call goes on.
pub fn to_back() {
    drop(run_on_main_thread(|| {
        let _ = nsh::with_env(|env| {
            if let Some(activity) = nsh::presenting_activity(env)? {
                // `true`: also when the activity is not the task's root.
                let any = JValue::from(true);
                env.call_method(&activity, "moveTaskToBack", "(Z)Z", &[any])?;
            }
            Ok(())
        });
    }));
}

/// A new view of its screen on each mount. The newest view's surface
/// takes the pictures, so an older view that unmounts after it takes
/// nothing along.
#[native_components(android)]
fn components(components: &Components) {
    for shows in Shows::ALL {
        components.register(
            screen_view(shows),
            Rc::new(move |cx: ComponentContext| {
                let view = cx
                    .with_env(|env| Screen::view(env, cx.android_context().as_obj(), shows))
                    .expect("the app packs howl-video.jar");
                Box::new(Shown(view)) as Box<dyn NativeComponent>
            }),
        );
    }
    components.register(
        SWITCH_VIEW,
        Rc::new(|cx: ComponentContext| {
            let view = cx
                .with_env(|env| {
                    let context = cx.android_context().as_obj();
                    let (switch, width, height) = switch(env, context)?;
                    cx.set_size(width, height);
                    env.new_global_ref(switch)
                })
                .expect("Android has its switch");
            Box::new(Toggle {
                view,
                tint: Tint::default(),
            }) as Box<dyn NativeComponent>
        }),
    );
    // Without either the watch plays and the call goes on, so a failure
    // only leaves the bar shown or the keys as they were.
    for (name, set) in [
        (NAV_BAR_HIDDEN, hide_nav_bar as SetActivity),
        (CALL_VOLUME_KEYS, call_volume_keys),
    ] {
        components.register(
            name,
            Rc::new(move |cx: ComponentContext| {
                let context = cx.android_context().clone();
                let view = cx
                    .with_env(|env| {
                        let _ = set(env, context.as_obj(), true);
                        let view = empty_view(env, context.as_obj())?;
                        env.new_global_ref(view)
                    })
                    .expect("Android has its views");
                Box::new(ActivitySet { view, context, set }) as Box<dyn NativeComponent>
            }),
        );
    }
    components.register(
        SCREEN_KEPT_ON,
        Rc::new(|cx: ComponentContext| {
            let view = cx
                .with_env(|env| {
                    let view = empty_view(env, cx.android_context().as_obj())?;
                    // It counts while the view is in a window that shows.
                    let on = JValue::from(true);
                    env.call_method(&view, "setKeepScreenOn", "(Z)V", &[on])?;
                    env.new_global_ref(view)
                })
                .expect("Android has its views");
            Box::new(Shown(view)) as Box<dyn NativeComponent>
        }),
    );
    components.register(
        EDGE_SWIPES_KEPT,
        Rc::new(|cx: ComponentContext| {
            let view = cx
                .with_env(|env| {
                    let context = cx.android_context().as_obj();
                    let view = empty_view(env, context)?;
                    // Without it the line still works away from the edges.
                    let _ = keep_edge_swipes(env, context, &view);
                    env.new_global_ref(view)
                })
                .expect("Android has its views");
            Box::new(Shown(view)) as Box<dyn NativeComponent>
        }),
    );
}

/// A view that draws nothing.
fn empty_view<'a>(
    env: &mut JNIEnv<'a>,
    context: &JObject<'_>,
) -> nsh::jni::errors::Result<JObject<'a>> {
    env.new_object(
        "android/view/View",
        "(Landroid/content/Context;)V",
        &[JValue::Object(context)],
    )
}

/// Sets something of a context's activity, or sets it back.
type SetActivity = fn(&mut JNIEnv<'_>, &JObject<'_>, bool) -> nsh::jni::errors::Result<()>;

/// What `set` does to the activity, while it is mounted.
struct ActivitySet {
    view: GlobalRef,
    context: GlobalRef,
    set: SetActivity,
}

impl NativeComponent for ActivitySet {
    fn view(&self) -> &GlobalRef {
        &self.view
    }

    fn set_prop(&mut self, _: &mut JNIEnv<'_>, _: &str, _: Option<&JsonValue>) {}

    fn destroy(&mut self, env: &mut JNIEnv<'_>) {
        let _ = (self.set)(env, self.context.as_obj(), false);
    }
}

/// The activity a view's `context` is in, if it is in one.
fn activity<'a>(
    env: &mut JNIEnv<'a>,
    context: &JObject<'_>,
) -> nsh::jni::errors::Result<Option<JObject<'a>>> {
    let mut context = env.new_local_ref(context)?;
    while !env.is_instance_of(&context, "android/app/Activity")? {
        if context.is_null() || !env.is_instance_of(&context, "android/content/ContextWrapper")? {
            return Ok(None);
        }
        let base = "()Landroid/content/Context;";
        context = env
            .call_method(&context, "getBaseContext", base, &[])?
            .l()?;
    }
    Ok(Some(context))
}

/// Gives the volume keys the call's volume while its activity is in front,
/// or the system's own choice back.
fn call_volume_keys(
    env: &mut JNIEnv<'_>,
    context: &JObject<'_>,
    on: bool,
) -> nsh::jni::errors::Result<()> {
    // AudioManager.STREAM_VOICE_CALL and USE_DEFAULT_STREAM_TYPE.
    let stream = JValue::Int(if on { 0 } else { i32::MIN });
    if let Some(activity) = activity(env, context)? {
        env.call_method(&activity, "setVolumeControlStream", "(I)V", &[stream])?;
    }
    Ok(())
}

/// Hides or shows the navigation bar of `context`'s activity; hidden, a
/// swipe in from an edge shows it for a while. Android 11 and later: on
/// older ones the bar stays.
fn hide_nav_bar(
    env: &mut JNIEnv<'_>,
    context: &JObject<'_>,
    hidden: bool,
) -> nsh::jni::errors::Result<()> {
    // WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE.
    const BY_SWIPE: i32 = 2;
    let sdk = (env.get_static_field("android/os/Build$VERSION", "SDK_INT", "I")?).i()?;
    if sdk < 30 {
        return Ok(());
    }
    let Some(activity) = activity(env, context)? else {
        return Ok(());
    };
    let window = (env.call_method(&activity, "getWindow", "()Landroid/view/Window;", &[])?).l()?;
    let controller = "()Landroid/view/WindowInsetsController;";
    let controller = env
        .call_method(&window, "getInsetsController", controller, &[])?
        .l()?;
    if controller.is_null() {
        return Ok(());
    }
    let bars = env.call_static_method(
        "android/view/WindowInsets$Type",
        "navigationBars",
        "()I",
        &[],
    )?;
    let bars = JValue::Int(bars.i()?);
    if hidden {
        env.call_method(
            &controller,
            "setSystemBarsBehavior",
            "(I)V",
            &[JValue::Int(BY_SWIPE)],
        )?;
        env.call_method(&controller, "hide", "(I)V", &[bars])?;
    } else {
        env.call_method(&controller, "show", "(I)V", &[bars])?;
    }
    Ok(())
}

/// Tells Android that a drag which begins on `view` is not its back swipe.
/// Android 10 and later: older ones have no such swipe.
fn keep_edge_swipes(
    env: &mut JNIEnv<'_>,
    context: &JObject<'_>,
    view: &JObject<'_>,
) -> nsh::jni::errors::Result<()> {
    let sdk = (env.get_static_field("android/os/Build$VERSION", "SDK_INT", "I")?).i()?;
    if sdk < 29 {
        return Ok(());
    }
    // The view has no size yet. Android cuts the rect at the screen's
    // sides, but heeds only so much height on each, so the height is exact.
    const WIDER_THAN_ANY_SCREEN: i32 = 1 << 16;
    let height = (PHONE.hit * density(env, context)?).round() as i32;
    let rect = env.new_object(
        "android/graphics/Rect",
        "(IIII)V",
        &[
            JValue::Int(0),
            JValue::Int(0),
            JValue::Int(WIDER_THAN_ANY_SCREEN),
            JValue::Int(height),
        ],
    )?;
    let rects = env
        .call_static_method(
            "java/util/Collections",
            "singletonList",
            "(Ljava/lang/Object;)Ljava/util/List;",
            &[JValue::Object(&rect)],
        )?
        .l()?;
    env.call_method(
        view,
        "setSystemGestureExclusionRects",
        "(Ljava/util/List;)V",
        &[JValue::Object(&rects)],
    )?;
    Ok(())
}

/// The system's switch, which takes no touch, focus or screen reader of its
/// own: the view around it does. With its size in dp.
fn switch<'a>(
    env: &mut JNIEnv<'a>,
    context: &JObject<'_>,
) -> nsh::jni::errors::Result<(JObject<'a>, f32, f32)> {
    let switch = env.new_object(
        "android/widget/Switch",
        "(Landroid/content/Context;)V",
        &[JValue::Object(context)],
    )?;
    env.call_method(&switch, "setClickable", "(Z)V", &[JValue::from(false)])?;
    env.call_method(&switch, "setFocusable", "(Z)V", &[JValue::from(false)])?;
    // View.IMPORTANT_FOR_ACCESSIBILITY_NO.
    env.call_method(
        &switch,
        "setImportantForAccessibility",
        "(I)V",
        &[JValue::Int(2)],
    )?;
    // MeasureSpec.UNSPECIFIED on both sides: its own size.
    env.call_method(
        &switch,
        "measure",
        "(II)V",
        &[JValue::Int(0), JValue::Int(0)],
    )?;
    let width = env
        .call_method(&switch, "getMeasuredWidth", "()I", &[])?
        .i()?;
    let height = env
        .call_method(&switch, "getMeasuredHeight", "()I", &[])?
        .i()?;
    let density = density(env, context)?;
    Ok((switch, width as f32 / density, height as f32 / density))
}

/// Pixels in a dp.
fn density(env: &mut JNIEnv<'_>, context: &JObject<'_>) -> nsh::jni::errors::Result<f32> {
    let resources = env
        .call_method(
            context,
            "getResources",
            "()Landroid/content/res/Resources;",
            &[],
        )?
        .l()?;
    let metrics = env
        .call_method(
            &resources,
            "getDisplayMetrics",
            "()Landroid/util/DisplayMetrics;",
            &[],
        )?
        .l()?;
    let density = env.get_field(&metrics, "density", "F")?.f()?;
    Ok(if density > 0.0 { density } else { 1.0 })
}

/// A view with nothing to set, as NSH lays it out.
struct Shown(GlobalRef);

impl NativeComponent for Shown {
    fn view(&self) -> &GlobalRef {
        &self.0
    }

    fn set_prop(&mut self, _: &mut JNIEnv<'_>, _: &str, _: Option<&JsonValue>) {}
}

/// The system's switch; `setChecked` slides it once it is laid out. Its
/// thumb and track take the app's colors, not the system theme's.
struct Toggle {
    view: GlobalRef,
    tint: Tint,
}

/// The switch's colors as Android ints (ARGB), each set once a prop
/// brings it.
#[derive(Default)]
struct Tint {
    on: Option<i32>,
    knob: Option<i32>,
    track: Option<i32>,
}

impl NativeComponent for Toggle {
    fn view(&self) -> &GlobalRef {
        &self.view
    }

    fn set_prop(&mut self, env: &mut JNIEnv<'_>, name: &str, value: Option<&JsonValue>) {
        let slot = match name {
            "on" => {
                let on = value.and_then(JsonValue::as_bool).unwrap_or(false);
                let _ = env.call_method(&self.view, "setChecked", "(Z)V", &[JValue::from(on)]);
                return;
            }
            "tint" => &mut self.tint.on,
            "knob" => &mut self.tint.knob,
            "track" => &mut self.tint.track,
            _ => return,
        };
        *slot = value.and_then(argb);
        let Tint {
            on: Some(on),
            knob: Some(knob),
            track: Some(track),
        } = self.tint
        else {
            return;
        };
        // A failed call leaves the theme's colors, which still work.
        let _ = tint(env, &self.view, on, knob, track);
    }
}

/// `[r, g, b, a]` in 0…1 as an Android color int.
fn argb(value: &JsonValue) -> Option<i32> {
    let JsonValue::Array(rgba) = value else {
        return None;
    };
    let part = |i: usize| {
        let v = rgba.get(i).and_then(JsonValue::as_f64).unwrap_or(1.0);
        (v.clamp(0.0, 1.0) * 255.0).round() as u32
    };
    Some((part(3) << 24 | part(0) << 16 | part(1) << 8 | part(2)) as i32)
}

/// Gives the switch's thumb `on` while checked and `knob` while not, and
/// its track `on` and `track`. The track's own drawable keeps the
/// system's translucency, as the theme's colors had it.
fn tint(
    env: &mut JNIEnv<'_>,
    switch: &GlobalRef,
    on: i32,
    knob: i32,
    track: i32,
) -> nsh::jni::errors::Result<()> {
    let thumb = checked_list(env, on, knob)?;
    env.call_method(
        switch,
        "setThumbTintList",
        "(Landroid/content/res/ColorStateList;)V",
        &[JValue::Object(&thumb)],
    )?;
    let track = checked_list(env, on, track)?;
    env.call_method(
        switch,
        "setTrackTintList",
        "(Landroid/content/res/ColorStateList;)V",
        &[JValue::Object(&track)],
    )?;
    Ok(())
}

/// A `ColorStateList` of `checked` in the checked state, else `other`.
fn checked_list<'a>(
    env: &mut JNIEnv<'a>,
    checked: i32,
    other: i32,
) -> nsh::jni::errors::Result<JObject<'a>> {
    // android.R.attr.state_checked.
    const STATE_CHECKED: i32 = 0x0101_00a0;
    let on = env.new_int_array(1)?;
    env.set_int_array_region(&on, 0, &[STATE_CHECKED])?;
    let rest = env.new_int_array(0)?;
    let states = env.new_object_array(2, "[I", JObject::null())?;
    env.set_object_array_element(&states, 0, on)?;
    env.set_object_array_element(&states, 1, rest)?;
    let colors = env.new_int_array(2)?;
    env.set_int_array_region(&colors, 0, &[checked, other])?;
    env.new_object(
        "android/content/res/ColorStateList",
        "([[I[I)V",
        &[JValue::Object(&states), JValue::Object(&colors)],
    )
}
