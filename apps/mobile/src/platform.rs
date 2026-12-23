//! What differs by mobile platform: asking Android for the microphone,
//! and for the camera before a camera share, leaving Android's app with
//! the call going on, handing a file to another app, and the device's
//! video.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use howl_ui::core::Video;
use howl_ui::live::Kept;
use nsh_core::prelude::*;
use nsh_extra::share::{self, ShareAction, ShareRequest};

use crate::look::ios;

/// What the system answered when the app asked for the microphone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MicAnswer {
    Granted,
    /// Refused or dismissed: the audio reports the microphone denied, and
    /// the voice settings show the way to the system's settings.
    Denied,
    /// No answer: no activity in front could show the prompt.
    Unasked,
}

/// The answer comes when the future does, as the system's prompt answers.
type MicHook = Box<dyn Fn() -> Pin<Box<dyn Future<Output = MicAnswer>>> + Send + Sync>;
type CameraHook = Box<dyn Fn() -> bool + Send + Sync>;
type ToBackHook = Box<dyn Fn() + Send + Sync>;

static MIC_HOOK: Mutex<Option<MicHook>> = Mutex::new(None);
static CAMERA_HOOK: Mutex<Option<CameraHook>> = Mutex::new(None);
static TO_BACK_HOOK: Mutex<Option<ToBackHook>> = Mutex::new(None);

/// Test hook replacing the platform microphone permission request.
#[doc(hidden)]
pub fn set_mic_hook(hook: Option<MicHook>) {
    *MIC_HOOK.lock().unwrap_or_else(|e| e.into_inner()) = hook;
}

/// Asks Android for `RECORD_AUDIO`; one granted already answers without
/// a prompt. iOS prompts on its own at the first recording.
pub fn ask_mic() -> impl Future<Output = MicAnswer> {
    let hooked = MIC_HOOK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|hook| hook());
    #[cfg(target_os = "android")]
    let request = hooked
        .is_none()
        .then(|| nsh::permissions::request(&["android.permission.RECORD_AUDIO"]));
    async move {
        if let Some(answer) = hooked {
            return answer.await;
        }
        #[cfg(target_os = "android")]
        if let Some(request) = request {
            return match request.await {
                Ok(states) if states.first() == Some(&nsh::permissions::Permission::Granted) => {
                    MicAnswer::Granted
                }
                Ok(_) => MicAnswer::Denied,
                Err(_) => MicAnswer::Unasked,
            };
        }
        MicAnswer::Granted
    }
}

/// Test hook replacing the platform camera permission request: it
/// answers whether the user allowed the camera.
#[doc(hidden)]
pub fn set_camera_hook(hook: Option<CameraHook>) {
    *CAMERA_HOOK.lock().unwrap_or_else(|e| e.into_inner()) = hook;
}

/// Whether the user lets the app use the camera: Android asks for
/// `CAMERA` here. iOS asks nothing here, as its video asks the system in
/// `Video::camera`.
pub async fn camera_allowed() -> bool {
    let hooked = (CAMERA_HOOK.lock().unwrap_or_else(|e| e.into_inner()))
        .as_ref()
        .map(|hook| hook());
    if let Some(allowed) = hooked {
        return allowed;
    }
    #[cfg(target_os = "android")]
    {
        use nsh::permissions::{Permission, request};
        let answer = request(&["android.permission.CAMERA"]).await;
        answer.is_ok_and(|a| a.first() == Some(&Permission::Granted))
    }
    #[cfg(not(target_os = "android"))]
    true
}

/// Test hook replacing the move of Android's app to the background.
#[doc(hidden)]
pub fn set_to_back_hook(hook: Option<ToBackHook>) {
    *TO_BACK_HOOK.lock().unwrap_or_else(|e| e.into_inner()) = hook;
}

/// Moves Android's app to the background. Its activity stays, and the
/// call with it.
pub fn to_back() {
    let hook = TO_BACK_HOOK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(hook) = &*hook {
        hook();
    }
    #[cfg(target_os = "android")]
    if hook.is_none() {
        crate::android::to_back();
    }
}

/// Hands a chat file to another app: Android opens it in its default
/// app. iOS opens no local paths, so its share sheet offers the apps that
/// take it and saving it to Files; closing the sheet is no failure.
pub fn hand_off(path: PathBuf) -> impl Future<Output = bool> + 'static {
    let opening = (!ios()).then(|| open_path(path.clone()));
    async move {
        match opening {
            Some(opening) => opening.await.is_ok(),
            None => share::show(ShareRequest::new().file(path)).await.is_ok(),
        }
    }
}

/// Lets the user keep `path` with the share sheet: to Files, or to
/// another app or device. iOS answers once the app finished with the
/// file; Android as soon as the user chose the app, which reads it after.
pub async fn keep_file(path: PathBuf) -> Kept {
    match share::show(ShareRequest::new().file(path)).await {
        Ok(outcome) if outcome.action == ShareAction::Shared && ios() => Kept::Kept,
        Ok(outcome) if outcome.action == ShareAction::Shared => Kept::Shared,
        Ok(_) => Kept::Cancelled,
        Err(_) => Kept::Failed,
    }
}

/// The device's video where the phone watches shares, else none.
pub fn video() -> Option<Arc<dyn Video>> {
    #[cfg(target_os = "android")]
    return crate::android::video();
    #[cfg(target_os = "ios")]
    return crate::ios::video();
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    None
}

/// Registers the phone platform's update target and installer hook.
pub fn register_updater() {
    #[cfg(target_os = "android")]
    howl_ui::update::set_platform_updater(howl_ui::update::PlatformUpdater {
        target: Some(howl_ui::update::UpdateTarget::AndroidArm64),
        can_install: true,
        proxy: || None,
        install: Arc::new(|path| Ok(howl_ui::update::InstallOutcome::OpenPath(path))),
    });
    #[cfg(target_os = "ios")]
    howl_ui::update::set_platform_updater(howl_ui::update::PlatformUpdater {
        target: Some(howl_ui::update::UpdateTarget::IosArm64),
        can_install: false,
        proxy: || None,
        install: Arc::new(|_| Ok(howl_ui::update::InstallOutcome::HandedOff)),
    });
}
