//! Runs in an app with microphone access: `ios-sim-test.sh` builds one.
#![cfg(target_os = "ios")]

#[macro_use]
mod contract;

use std::slice;
use std::sync::atomic::{AtomicU64, Ordering::*};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use contract::{recorder, switched, within};
use howl_audio::{Boundary, Choice, Device, DeviceEvent, Direction, Duplex, Period, devices};

duplex_contract!(contract::DuplexExpect {
    // AVAudioSession exposes no process-recording query, so the panic test
    // waits past iOS's 1 s stall limit and checks that no rebuild followed.
    recording: contract::Recording::NoStall(Duration::from_millis(2500)),
    // In the simulator, VPIO's microphone gave only zeros in 9 runs of 11,
    // even while the Mac spoke into it; RemoteIO in the same session never
    // did.
    nonzero_mic: !cfg!(target_abi = "sim"),
});
// Before the app's session first activates, an iPhone's route has no input, so
// no input is marked default until a Duplex activates the session.
devices_contract!(devices, contract::DeviceListing::InputDefaultWhenActive);

/// The devices `direction` lists. On an iPhone, the route has no input
/// before the app's session first activates, so no input is marked default.
fn listed(direction: Direction) -> Vec<Device> {
    let all = devices(direction).unwrap();
    let defaults = all.iter().filter(|device| device.default).count();
    match direction {
        Direction::Input => assert!(defaults <= 1, "{direction:?} defaults in {all:?}"),
        Direction::Output => assert_eq!(defaults, 1, "{direction:?} defaults in {all:?}"),
    }
    assert!(!all.is_empty(), "no {direction:?} device");
    all
}

fn defaults(devices: &[Device]) -> Vec<Device> {
    devices
        .iter()
        .filter(|device| device.default)
        .cloned()
        .collect()
}

#[test]
#[ignore = "needs audio hardware and microphone access"]
fn a_chosen_input_runs_and_a_missing_one_falls_back_to_the_default() {
    within(Duration::from_secs(20), || {
        let chosen = listed(Direction::Input).pop().unwrap();
        let frames = Arc::new(AtomicU64::new(0));
        let seen = Arc::clone(&frames);
        let (record, events) = recorder();
        let choice = Choice {
            input: Some(chosen.uid.clone()),
            output: Some("no such device".into()),
            ..Choice::default()
        };
        let duplex = Duplex::open(
            choice,
            Boundary::default(),
            record,
            move |Period { output, .. }| {
                seen.fetch_add(output.len() as u64, Relaxed);
            },
        )
        .unwrap();
        let next = || events.recv_timeout(Duration::from_secs(2)).unwrap();
        let DeviceEvent::Devices { inputs, outputs } = next() else {
            panic!("no lists first");
        };
        // The session is active by now, so its route marks the defaults.
        let input = Device {
            default: true,
            ..chosen
        };
        assert_eq!(defaults(&inputs), slice::from_ref(&input), "{inputs:?}");
        let [output] = &defaults(&outputs)[..] else {
            panic!("{outputs:?}");
        };
        let output = output.clone();
        assert_eq!(next(), DeviceEvent::Switched { input, output });

        duplex.choose(Choice {
            input: Some("no such device".into()),
            output: None,
            ..Choice::default()
        });
        let (fallback, _) = switched(&events);
        assert!(
            inputs.iter().any(|input| input.uid == fallback.uid),
            "{fallback:?} is not in {inputs:?}"
        );
        thread::sleep(Duration::from_millis(500));
        let before = frames.load(Relaxed);
        thread::sleep(Duration::from_secs(1));
        let after = frames.load(Relaxed);
        assert_eq!(events.try_recv(), Err(mpsc::TryRecvError::Empty));
        let frames = after - before;
        assert!(frames > 40_000, "{frames} frames in a second");
        drop(duplex);
    });
}

#[test]
#[ignore = "needs audio hardware and microphone access"]
fn a_duplex_dropped_in_on_event_returns_at_once_and_its_callback_stops() {
    within(Duration::from_secs(20), || {
        let calls = Arc::new(AtomicU64::new(0));
        let seen = Arc::clone(&calls);
        let slot = Arc::new(Mutex::new(None::<Duplex>));
        let owner = Arc::clone(&slot);
        let counted = Arc::clone(&calls);
        let (report, reported) = mpsc::channel();
        let mut guard = slot.lock().unwrap();
        let on_event = move |event| {
            if !matches!(event, DeviceEvent::Switched { .. }) {
                return;
            }
            let start = Instant::now();
            while counted.load(SeqCst) == 0 && start.elapsed() < Duration::from_secs(2) {
                thread::sleep(Duration::from_millis(5));
            }
            let start = Instant::now();
            drop(owner.lock().unwrap().take());
            let took = start.elapsed();
            let after = counted.load(SeqCst);
            // The unit still runs until the follower ends, after this.
            thread::sleep(Duration::from_millis(200));
            let _ = report.send((took, after, counted.load(SeqCst)));
        };
        let duplex = Duplex::open(
            Choice::default(),
            Boundary::default(),
            on_event,
            move |Period { output, .. }| {
                output.fill([0.0; 2]);
                seen.fetch_add(1, SeqCst);
            },
        );
        *guard = Some(duplex.unwrap());
        drop(guard);
        let (took, after, later) = reported.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(after > 0, "no callback");
        assert!(
            took < Duration::from_millis(100),
            "drop in on_event took {took:?}"
        );
        assert_eq!(later, after, "a call after drop");
        // The dropped Duplex's thread may still be stopping its unit and
        // its session.
        let opening = Instant::now();
        let (record, events) = recorder();
        let next = Duplex::open(
            Choice::default(),
            Boundary::default(),
            record,
            |Period { output, .. }| output.fill([0.0; 2]),
        )
        .unwrap();
        let opened = opening.elapsed();
        assert!(opened < Duration::from_millis(100), "open took {opened:?}");
        switched(&events);
        drop(next);
    });
}

#[test]
#[ignore = "needs audio hardware and microphone access"]
fn a_drop_while_on_event_runs_returns_after_its_wait_and_no_event_follows() {
    within(Duration::from_secs(20), || {
        let (events, received) = mpsc::channel();
        let on_event = move |event| {
            let lists = matches!(event, DeviceEvent::Devices { .. });
            let _ = events.send(event);
            if lists {
                thread::sleep(Duration::from_secs(4));
            }
        };
        let duplex = Duplex::open(
            Choice::default(),
            Boundary::default(),
            on_event,
            |Period { output, .. }| output.fill([0.0; 2]),
        )
        .unwrap();
        let first = received.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(first, DeviceEvent::Devices { .. }), "{first:?}");
        let start = Instant::now();
        drop(duplex);
        let took = start.elapsed();
        assert!(
            took > Duration::from_millis(1900) && took < Duration::from_millis(2500),
            "drop took {took:?}"
        );
        // The thread ends once on_event returns, and drops the sender.
        let after = received.recv_timeout(Duration::from_secs(5));
        assert_eq!(after, Err(RecvTimeoutError::Disconnected));
    });
}
