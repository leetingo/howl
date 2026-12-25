//! Runs on a device or emulator: `android-test.sh` pushes and runs it.
#![cfg(target_os = "android")]

#[macro_use]
mod contract;

use std::sync::atomic::{AtomicU64, Ordering::*};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use contract::{recorder, switched, within};
use howl_audio::{Boundary, Choice, DeviceEvent, Duplex, Period, devices};

duplex_contract!(contract::DuplexExpect {
    // AAudio exposes no process-recording query, so the panic test waits
    // past Android's 1 s stall limit and checks that no reopen followed.
    recording: contract::Recording::NoStall(Duration::from_millis(2500)),
    nonzero_mic: true,
});
// The app's Java lists the devices, and a test binary runs without it.
devices_contract!(devices, contract::DeviceListing::Unsupported);

#[test]
#[ignore = "needs audio hardware and microphone access"]
fn a_choice_of_a_device_nothing_lists_keeps_the_streams_and_the_callback() {
    within(Duration::from_secs(20), || {
        let frames = Arc::new(AtomicU64::new(0));
        let seen = Arc::clone(&frames);
        let (record, events) = recorder();
        let opening = Instant::now();
        let duplex = Duplex::open(
            Choice::default(),
            Boundary::default(),
            record,
            move |Period { output, .. }| {
                seen.fetch_add(output.len() as u64, Relaxed);
            },
        )
        .unwrap();
        let opened = opening.elapsed();
        assert!(
            opened < Duration::from_millis(50),
            "open waited for audio: {opened:?}"
        );
        let first = events.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(
            first,
            DeviceEvent::Devices {
                inputs: Vec::new(),
                outputs: Vec::new(),
            }
        );
        let (input, output) = switched(&events);
        assert!(input.default && output.default, "{input:?} {output:?}");

        // Unlisted devices leave the pick to Android and report the same
        // streams again.
        thread::sleep(Duration::from_millis(500));
        let before = frames.load(Relaxed);
        duplex.choose(Choice {
            input: Some(input.uid.clone()),
            output: Some(output.uid.clone()),
            ..Choice::default()
        });
        assert_eq!(switched(&events), (input, output));
        thread::sleep(Duration::from_secs(1));
        let after = frames.load(Relaxed);
        let rest: Vec<_> = events.try_iter().collect();
        assert!(rest.is_empty(), "{rest:?}");
        let frames = after - before;
        assert!(frames > 40_000, "{frames} frames in a second");
        drop(duplex);
    });
}

#[test]
#[ignore = "needs audio hardware and microphone access"]
fn a_duplex_dropped_in_on_event_never_calls_back_again() {
    within(Duration::from_secs(20), || {
        let calls = Arc::new(AtomicU64::new(0));
        let seen = Arc::clone(&calls);
        let slot = Arc::new(Mutex::new(None::<Duplex>));
        let (dropped, done) = mpsc::channel();
        let owner = Arc::clone(&slot);
        // The slot stays locked until it holds the Duplex, so `on_event`
        // finds it.
        let mut held = slot.lock().unwrap();
        *held = Some(
            Duplex::open(
                Choice::default(),
                Boundary::default(),
                move |event| {
                    if matches!(event, DeviceEvent::Switched { .. }) {
                        // Waits for the callback to run before it drops.
                        thread::sleep(Duration::from_millis(300));
                        let duplex = owner.lock().unwrap().take();
                        drop(duplex);
                        let _ = dropped.send(());
                        // The streams still run until this returns.
                        thread::sleep(Duration::from_millis(500));
                    }
                },
                move |_| {
                    seen.fetch_add(1, Relaxed);
                },
            )
            .unwrap(),
        );
        drop(held);
        done.recv_timeout(Duration::from_secs(5)).unwrap();
        let after = calls.load(Relaxed);
        thread::sleep(Duration::from_millis(300));
        assert!(after > 0, "no callback");
        assert_eq!(calls.load(Relaxed), after, "a call after drop");
    });
}
