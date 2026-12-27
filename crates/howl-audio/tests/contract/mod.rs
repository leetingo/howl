//! What every device backend does, on the real device. Each backend's test
//! file instantiates it with `duplex_contract!` and `devices_contract!`,
//! and with `choice_contract!` when the backend picks devices by uid.
//!
//! A panicking callback must also leave the speaker silent. Only the crate
//! sees the output buffer, so a unit test in `callback.rs` checks that.
// A backend instantiates only the parts it has.
#![allow(dead_code, unused_macros)]

use std::collections::HashSet;
use std::fmt::Debug;
use std::panic;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::*};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use howl_audio::{
    Boundary, Choice, Device, DeviceEvent, Direction, Duplex, Period, SAMPLE_RATE, devices,
};

/// How the contract verifies the device stays active while open and after a
/// callback panic, and stops on drop.
#[derive(Clone, Copy)]
pub enum Recording {
    /// Queries the OS directly whether this process is recording, which is
    /// what lights its microphone indicator.
    System(fn() -> bool),
    /// The OS exposes no process-recording query. After a callback panic,
    /// sleeps this long past the backend's stall limit and asserts no
    /// `Switched` or `Failed` event follows.
    NoStall(Duration),
}

/// Platform-observable capabilities for `duplex_contract!`.
#[derive(Clone, Copy)]
pub struct DuplexExpect {
    pub recording: Recording,
    /// Whether the microphone must deliver at least one nonzero sample.
    pub nonzero_mic: bool,
}

/// What a backend's `devices(direction)` guarantees.
#[derive(Clone, Copy)]
pub enum DeviceListing {
    /// Both directions list unique non-empty devices with one default each.
    BothWithDefault,
    /// Both directions list at least one unique non-empty device; output
    /// has one default, and input has at most one default before the audio
    /// session first activates.
    InputDefaultWhenActive,
    /// Nothing lists devices where the test runs, so both directions
    /// return an empty list.
    Unsupported,
}

macro_rules! duplex_contract {
    ($expect:expr) => {
        #[test]
        #[ignore = "needs audio hardware and microphone access"]
        fn contract_runs_one_callback_until_dropped() {
            contract::within(std::time::Duration::from_secs(20), || {
                contract::runs_one_callback_until_dropped($expect)
            });
        }

        #[test]
        #[ignore = "needs audio hardware and microphone access"]
        fn contract_a_panicking_callback_is_never_called_again_and_the_device_runs_on() {
            contract::within(std::time::Duration::from_secs(20), || {
                contract::panics_once_and_runs_on($expect)
            });
        }

        #[test]
        #[ignore = "needs audio hardware and microphone access"]
        fn contract_a_second_duplex_starts_its_audio_once_the_first_has_dropped() {
            contract::within(std::time::Duration::from_secs(30), || {
                contract::takes_turns()
            });
        }
    };
}

macro_rules! choice_contract {
    () => {
        #[test]
        #[ignore = "needs audio hardware and microphone access"]
        fn contract_a_chosen_device_runs_and_a_missing_one_falls_back_to_the_default() {
            contract::within(std::time::Duration::from_secs(30), || {
                contract::a_chosen_device_runs_and_a_missing_one_falls_back()
            });
        }
    };
}

macro_rules! devices_contract {
    ($devices:expr, $listing:expr) => {
        #[test]
        #[ignore = "needs audio hardware"]
        fn contract_each_direction_lists_unique_devices_and_one_default() {
            contract::within(std::time::Duration::from_secs(10), || {
                contract::lists_unique_devices_and_one_default($devices, $listing)
            });
        }
    };
}

/// The tests share the microphone and this process's recording state, so
/// they take turns.
static DEVICE: Mutex<()> = Mutex::new(());

/// Runs a hardware test on a thread of its own, one at a time, and fails it
/// after `limit`, so a device that never answers cannot hang the suite.
pub fn within(limit: Duration, test: impl FnOnce() + Send + 'static) {
    let _turn = DEVICE.lock().unwrap_or_else(PoisonError::into_inner);
    // A unit opened within about a second of the last one's drop stalls
    // for some 200 ms, sometimes more than a second in.
    thread::sleep(Duration::from_secs(1));
    let (done, finished) = mpsc::channel();
    let runner = thread::spawn(move || {
        test();
        let _ = done.send(());
    });
    match finished.recv_timeout(limit) {
        Ok(()) => runner.join().unwrap(),
        Err(RecvTimeoutError::Disconnected) => panic::resume_unwind(runner.join().unwrap_err()),
        Err(RecvTimeoutError::Timeout) => panic!("timed out after {limit:?}"),
    }
}

/// The events a Duplex sent, in order.
pub fn recorder() -> (
    impl FnMut(DeviceEvent) + Send + 'static,
    mpsc::Receiver<DeviceEvent>,
) {
    let (events, received) = mpsc::channel();
    let record = move |event| {
        let _ = events.send(event);
    };
    (record, received)
}

/// The devices of the next Switched event, past the lists.
pub fn switched(events: &mpsc::Receiver<DeviceEvent>) -> (Device, Device) {
    loop {
        match events.recv_timeout(Duration::from_secs(15)).unwrap() {
            DeviceEvent::Switched { input, output } => return (input, output),
            DeviceEvent::Devices { .. } => {}
            event => panic!("{event:?}"),
        }
    }
}

/// Opens a Duplex and returns once its first audio runs, with the events
/// after that.
pub fn open(
    choice: Choice,
    callback: impl FnMut(Period<'_>) + Send + 'static,
) -> (Duplex, mpsc::Receiver<DeviceEvent>, (Device, Device)) {
    let (record, received) = recorder();
    let duplex = Duplex::open(choice, Boundary::default(), record, callback).unwrap();
    let devices = switched(&received);
    (duplex, received, devices)
}

/// Steps of the one call the test holds inside the callback while it drops.
const HOLD: u8 = 1;
const INSIDE: u8 = 2;
const LEFT: u8 = 3;

#[derive(Default)]
struct Counts {
    calls: AtomicU64,
    frames: AtomicU64,
    unequal: AtomicU64,
    nonzero: AtomicU64,
    hold: AtomicU8,
}

/// One open sees the rate, the buffers, the microphone, the indicator, and
/// a drop from another thread that waits for the call in progress.
pub fn runs_one_callback_until_dropped(expect: DuplexExpect) {
    let counts = Arc::new(Counts::default());
    let seen = Arc::clone(&counts);
    let (duplex, events, _) = open(
        Choice::default(),
        move |Period { input, output, .. }| {
            output.fill([0.0; 2]);
            seen.calls.fetch_add(1, Relaxed);
            seen.frames.fetch_add(output.len() as u64, Relaxed);
            seen.unequal.fetch_add(
                u64::from(input.len() != output.len() || output.is_empty()),
                Relaxed,
            );
            let nonzero = input.iter().filter(|&&s| s != 0.0).count();
            seen.nonzero.fetch_add(nonzero as u64, Relaxed);
            if seen
                .hold
                .compare_exchange(HOLD, INSIDE, SeqCst, SeqCst)
                .is_ok()
            {
                thread::sleep(Duration::from_millis(50));
                seen.hold.store(LEFT, SeqCst);
            }
        },
    );
    // After a reopen within a second, callbacks start late and stall once
    // for about 200 ms, so the rate is measured from a second in.
    thread::sleep(Duration::from_secs(1));
    let point = || (Instant::now(), counts.frames.load(Relaxed));
    let (start, first) = point();
    thread::sleep(Duration::from_secs(2));
    let (end, last) = point();
    if let Recording::System(recording) = expect.recording {
        assert!(recording(), "the microphone is off while open");
    }

    counts.hold.store(HOLD, SeqCst);
    while counts.hold.load(SeqCst) != INSIDE {
        thread::yield_now();
    }
    // Another thread drops it, as an async owner may.
    let held = Arc::clone(&counts);
    let (before, after) = thread::spawn(move || {
        let before = held.hold.load(SeqCst);
        drop(duplex);
        (before, held.hold.load(SeqCst))
    })
    .join()
    .unwrap();
    assert_eq!(before, INSIDE, "the callback left before drop began");
    assert_eq!(after, LEFT, "drop returned while the callback ran");
    if let Recording::System(recording) = expect.recording {
        assert!(!recording(), "the microphone is still on after drop");
    }
    let calls = counts.calls.load(Relaxed);
    thread::sleep(Duration::from_millis(200));

    let (frames, ran) = (last - first, end - start);
    let rate = frames as f64 / ran.as_secs_f64();
    let nonzero = counts.nonzero.load(Relaxed);
    let unequal = counts.unequal.load(Relaxed);
    println!(
        "{calls} calls, {frames} frames in {ran:?} ({rate:.0} Hz), \
         {unequal} unequal, {nonzero} nonzero mic samples"
    );
    assert!(calls > 0, "no callback");
    assert_eq!(unequal, 0, "input and output lengths differ, or are empty");
    if expect.nonzero_mic {
        assert!(nonzero > 0, "the microphone gave only zeros");
    }
    let expected = f64::from(SAMPLE_RATE);
    assert!((rate / expected - 1.0).abs() < 0.05, "rate {rate:.0} Hz");
    assert_eq!(counts.calls.load(Relaxed), calls, "a call after drop");
    if let Recording::NoStall(_) = expect.recording {
        let extra: Vec<_> = events.try_iter().collect();
        assert!(extra.is_empty(), "unexpected events while open: {extra:?}");
    }
}

/// One open sees the panic, then the device still running, then no call up
/// to and after the drop.
pub fn panics_once_and_runs_on(expect: DuplexExpect) {
    let calls = Arc::new(AtomicU64::new(0));
    let seen = Arc::clone(&calls);
    let (duplex, events, _) = open(Choice::default(), move |Period { output, .. }| {
        output.fill([0.0; 2]);
        seen.fetch_add(1, Relaxed);
        panic!("a bug in the callback");
    });
    match expect.recording {
        Recording::System(recording) => {
            thread::sleep(Duration::from_millis(500));
            assert_eq!(calls.load(Relaxed), 1, "calls");
            assert!(recording(), "the device stopped after the panic");
            drop(duplex);
            assert!(!recording(), "the microphone is still on after drop");
        }
        Recording::NoStall(wait) => {
            thread::sleep(wait);
            assert_eq!(calls.load(Relaxed), 1, "calls");
            drop(duplex);
            let extra: Vec<_> = events.try_iter().collect();
            assert!(
                extra.is_empty(),
                "device stalled or failed after panic: {extra:?}"
            );
        }
    }
    thread::sleep(Duration::from_millis(200));
    assert_eq!(calls.load(Relaxed), 1, "calls after drop");
}

/// One Duplex in the process has audio at a time: a second one waits until
/// the first drops.
pub fn takes_turns() {
    let (first, _, _) = open(Choice::default(), |Period { output, .. }| {
        output.fill([0.0; 2])
    });
    let frames = Arc::new(AtomicU64::new(0));
    let seen = Arc::clone(&frames);
    let (record, events) = recorder();
    let second = Duplex::open(
        Choice::default(),
        Boundary::default(),
        record,
        move |Period { output, .. }| {
            output.fill([0.0; 2]);
            seen.fetch_add(output.len() as u64, Relaxed);
        },
    )
    .unwrap();
    thread::sleep(Duration::from_secs(1));
    assert_eq!(frames.load(Relaxed), 0, "the second ran beside the first");
    let start = Instant::now();
    drop(first);
    switched(&events);
    println!("the second ran {:?} after the drop", start.elapsed());
    // In the iOS simulator, periods may pause just after a unit starts.
    thread::sleep(Duration::from_secs(1));
    let before = frames.load(Relaxed);
    thread::sleep(Duration::from_secs(2));
    let ran = frames.load(Relaxed) - before;
    assert!(ran > 80_000, "{ran} frames in 2 s");
    assert_eq!(events.try_recv(), Err(mpsc::TryRecvError::Empty));
    drop(second);
}

/// The one default of `direction`.
pub fn the_default(direction: Direction) -> Device {
    let all = devices(direction).unwrap();
    let defaults: Vec<_> = all.iter().filter(|device| device.default).collect();
    assert_eq!(defaults.len(), 1, "{direction:?} defaults in {all:?}");
    defaults[0].clone()
}

/// The lists come first; a chosen microphone runs, a missing speaker falls
/// back to the default, and choosing the devices that run keeps the audio
/// and reports them again.
pub fn a_chosen_device_runs_and_a_missing_one_falls_back() {
    let inputs = devices(Direction::Input).unwrap();
    let outputs = devices(Direction::Output).unwrap();
    // A device other than the default proves that the choice counts.
    let input = inputs.iter().find(|device| !device.default);
    let input = input
        .cloned()
        .unwrap_or_else(|| the_default(Direction::Input));
    let frames = Arc::new(AtomicU64::new(0));
    let seen = Arc::clone(&frames);
    let choice = Choice {
        input: Some(input.uid.clone()),
        output: Some("no such device".into()),
        ..Choice::default()
    };
    let (record, received) = recorder();
    let duplex = Duplex::open(
        choice.clone(),
        Boundary::default(),
        record,
        move |Period { output, .. }| {
            seen.fetch_add(output.len() as u64, Relaxed);
        },
    )
    .unwrap();
    let first = received.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(
        first,
        DeviceEvent::Devices {
            inputs: inputs.clone(),
            outputs
        }
    );
    let output = the_default(Direction::Output);
    assert_eq!(switched(&received), (input, output.clone()));

    thread::sleep(Duration::from_secs(1));
    duplex.choose(choice);
    let before = frames.load(Relaxed);
    let (_, again) = switched(&received);
    assert_eq!(again, output);
    thread::sleep(Duration::from_secs(1));
    let frames = frames.load(Relaxed) - before;
    assert!(frames > 40_000, "{frames} frames in a second");
    assert_eq!(received.try_recv(), Err(mpsc::TryRecvError::Empty));
    drop(duplex);
}

pub fn lists_unique_devices_and_one_default<E: Debug>(
    devices: impl Fn(Direction) -> Result<Vec<Device>, E>,
    listing: DeviceListing,
) {
    for direction in [Direction::Input, Direction::Output] {
        let list = devices(direction).unwrap();
        let uids: HashSet<_> = list.iter().map(|d| &d.uid).collect();
        assert_eq!(
            uids.len(),
            list.len(),
            "{direction:?}: a uid twice in {list:?}"
        );
        assert!(
            list.iter()
                .all(|d| !d.uid.is_empty() && d.name.given() != Some("")),
            "{direction:?}: an empty uid or name in {list:?}"
        );
        let defaults: Vec<_> = list.iter().filter(|d| d.default).collect();
        match listing {
            DeviceListing::BothWithDefault => {
                assert_eq!(defaults.len(), 1, "{direction:?} defaults in {list:?}");
                println!(
                    "{direction:?} default: {:?} ({})",
                    defaults[0].name, defaults[0].uid
                );
            }
            DeviceListing::InputDefaultWhenActive => {
                assert!(!list.is_empty(), "no {direction:?} device");
                match direction {
                    Direction::Input => {
                        assert!(defaults.len() <= 1, "{direction:?} defaults in {list:?}");
                    }
                    Direction::Output => {
                        assert_eq!(defaults.len(), 1, "{direction:?} defaults in {list:?}");
                    }
                }
                println!("{direction:?}: {list:?}");
            }
            DeviceListing::Unsupported => {
                assert!(
                    list.is_empty(),
                    "{direction:?}: expected empty list, got {list:?}"
                );
            }
        }
    }
}
