#![cfg(target_os = "macos")]
#![warn(clippy::undocumented_unsafe_blocks)]

#[macro_use]
mod contract;

use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering::*};
use std::thread;
use std::time::Duration;

use contract::{open, within};
use howl_audio::{Choice, Direction, Period, devices};
use objc2_core_audio::{
    AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize, AudioObjectPropertyAddress,
    kAudioDevicePropertyStreams, kAudioHardwarePropertyDefaultOutputDevice,
    kAudioHardwarePropertyTranslatePIDToProcessObject, kAudioObjectPropertyElementMain,
    kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyScopeInput, kAudioObjectSystemObject,
    kAudioProcessPropertyIsRunningInput,
};

/// Whether CoreAudio counts this process as recording, which is what lights
/// the microphone indicator in the menu bar.
#[allow(unsafe_code)]
fn recording() -> bool {
    let get = |object: u32, selector, qualifier: Option<&i32>| {
        let address = AudioObjectPropertyAddress {
            mSelector: selector,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMain,
        };
        let (mut value, mut size) = (0u32, size_of::<u32>() as u32);
        let (qualifier_size, qualifier) = qualifier.map_or((0, ptr::null()), |pid| {
            (size_of_val(pid) as u32, ptr::from_ref(pid).cast())
        });
        // SAFETY: both properties are UInt32-sized, the qualifier is a pid_t
        // or absent, and everything outlives the call.
        let status = unsafe {
            AudioObjectGetPropertyData(
                object,
                NonNull::from(&address),
                qualifier_size,
                qualifier,
                NonNull::from(&mut size),
                NonNull::from(&mut value).cast(),
            )
        };
        assert_eq!(status, 0, "property {selector:#x}");
        value
    };
    let pid = std::process::id() as i32;
    let process = get(
        kAudioObjectSystemObject as u32,
        kAudioHardwarePropertyTranslatePIDToProcessObject,
        Some(&pid),
    );
    get(process, kAudioProcessPropertyIsRunningInput, None) != 0
}

/// How many input streams the default speaker shows in this process. A
/// unit adds its echo stream there.
#[allow(unsafe_code)]
fn speaker_inputs() -> u32 {
    let address = |selector, scope| AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: scope,
        mElement: kAudioObjectPropertyElementMain,
    };
    let default = address(
        kAudioHardwarePropertyDefaultOutputDevice,
        kAudioObjectPropertyScopeGlobal,
    );
    let (mut speaker, mut size) = (0u32, size_of::<u32>() as u32);
    // SAFETY: the default device is a UInt32, and everything outlives the
    // call.
    let status = unsafe {
        AudioObjectGetPropertyData(
            kAudioObjectSystemObject as u32,
            NonNull::from(&default),
            0,
            ptr::null(),
            NonNull::from(&mut size),
            NonNull::from(&mut speaker).cast(),
        )
    };
    assert_eq!(status, 0, "default output");
    let streams = address(kAudioDevicePropertyStreams, kAudioObjectPropertyScopeInput);
    let mut size = 0;
    // SAFETY: the address and `size` outlive the call.
    let status = unsafe {
        AudioObjectGetPropertyDataSize(
            speaker,
            NonNull::from(&streams),
            0,
            ptr::null(),
            NonNull::from(&mut size),
        )
    };
    assert_eq!(status, 0, "speaker streams");
    size / size_of::<u32>() as u32
}

duplex_contract!(contract::DuplexExpect {
    recording: contract::Recording::System(recording),
    nonzero_mic: true,
});
devices_contract!(devices, contract::DeviceListing::BothWithDefault);
choice_contract!();

#[test]
#[ignore = "needs audio hardware and microphone access"]
fn lists_never_offer_the_speaker_as_a_microphone() {
    within(Duration::from_secs(20), || {
        let inputs = devices(Direction::Input).unwrap();
        let speakers: Vec<_> = devices(Direction::Output)
            .unwrap()
            .into_iter()
            .filter(|output| inputs.iter().all(|input| input.uid != output.uid))
            .collect();
        let done = Arc::new(AtomicU8::new(0));
        let polling = Arc::clone(&done);
        let poller = thread::spawn(move || {
            let (mut polls, mut wrong) = (0, Vec::new());
            while polling.load(SeqCst) == 0 {
                let listed = devices(Direction::Input).unwrap();
                polls += 1;
                for speaker in &speakers {
                    if listed.iter().any(|input| input.uid == speaker.uid) {
                        wrong.push(speaker.uid.clone());
                    }
                }
                thread::sleep(Duration::from_millis(2));
            }
            (polls, wrong)
        });
        let before = speaker_inputs();
        let (duplex, _events, _) = open(Choice::default(), |Period { output, .. }| {
            output.fill([0.0; 2])
        });
        thread::sleep(Duration::from_millis(300));
        assert_eq!(speaker_inputs(), before + 1, "no echo stream to hide");
        drop(duplex);
        // A unit opened while the last one's echo stream lingered stalled.
        assert_eq!(
            speaker_inputs(),
            before,
            "drop returned before the unit went"
        );
        thread::sleep(Duration::from_millis(1500));
        done.store(1, SeqCst);
        let (polls, wrong) = poller.join().unwrap();
        println!("{polls} lists");
        assert_eq!(wrong, Vec::<String>::new(), "speakers listed as inputs");
    });
}
