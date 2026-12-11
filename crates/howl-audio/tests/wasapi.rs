#![cfg(windows)]
#![warn(clippy::undocumented_unsafe_blocks)]

#[macro_use]
mod contract;

use howl_audio::devices;
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator,
    MMDeviceEnumerator, eCapture, eCommunications,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::core::Interface;

/// Whether this process has an active capture session on the default
/// communications microphone, which is what Windows shows as an app using
/// the microphone.
#[allow(unsafe_code)]
fn recording() -> bool {
    // SAFETY: COM calls on a thread that joined the MTA; every out value
    // outlives its call.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let devices: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).unwrap();
        let mic = devices
            .GetDefaultAudioEndpoint(eCapture, eCommunications)
            .unwrap();
        let manager: IAudioSessionManager2 = mic.Activate(CLSCTX_ALL, None).unwrap();
        let sessions = manager.GetSessionEnumerator().unwrap();
        (0..sessions.GetCount().unwrap()).any(|i| {
            let session = sessions.GetSession(i).unwrap();
            let session: IAudioSessionControl2 = session.cast().unwrap();
            session.GetProcessId().ok() == Some(std::process::id())
                && session.GetState().ok() == Some(AudioSessionStateActive)
        })
    }
}

duplex_contract!(contract::DuplexExpect {
    recording: contract::Recording::System(recording),
    nonzero_mic: true,
});
devices_contract!(devices, contract::DeviceListing::BothWithDefault);
choice_contract!();
