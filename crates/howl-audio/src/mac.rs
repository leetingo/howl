#![warn(clippy::undocumented_unsafe_blocks)]

use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use objc2_core_audio::{
    AudioObjectAddPropertyListener, AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize,
    AudioObjectID, AudioObjectPropertyAddress, AudioObjectPropertyScope,
    AudioObjectPropertySelector, kAudioAggregateDevicePropertyActiveSubDeviceList,
    kAudioDevicePropertyDeviceUID, kAudioDevicePropertyStreams, kAudioDevicePropertyTransportType,
    kAudioDeviceTransportTypeAggregate, kAudioHardwarePropertyDefaultInputDevice,
    kAudioHardwarePropertyDefaultOutputDevice, kAudioHardwarePropertyDevices,
    kAudioObjectPropertyElementMain, kAudioObjectPropertyName, kAudioObjectPropertyScopeGlobal,
    kAudioObjectPropertyScopeInput, kAudioObjectPropertyScopeOutput, kAudioObjectSystemObject,
};
use objc2_core_foundation::{CFRetained, CFString};

use crate::callback::Shared;
use crate::control::{Backend, Control, Emit};
use crate::follow::{Follower, Plan, Platform};
use crate::vpio::{self, check};
use crate::{Choice, Device, DeviceError, DeviceName, Direction, lock};

/// The least microphone buffer, in frames (16 KB).
const MIN_INPUT: usize = 4096;

/// The most a unit's teardown or failed open waits for its echo stream to
/// go. It went some 0.2 s after a running unit, and within 1.5 s after one
/// never started.
const LINGER: Duration = Duration::from_secs(2);

const SYSTEM: AudioObjectID = kAudioObjectSystemObject as AudioObjectID;

/// The microphone is chosen apart from the output.
pub const OUTPUT_CARRIES_MIC: bool = false;
pub const OUTPUTS_WITHOUT_INPUT: &[&str] = &[];

/// The devices that can serve `direction`. VPIO rejects aggregate devices,
/// so they are left out; an aggregate default resolves to one of its
/// devices.
pub fn devices(direction: Direction) -> Result<Vec<Device>, DeviceError> {
    Ok(Look::read()?.list(direction))
}

/// Starts the follower on CoreAudio. Fails only if CoreAudio will not
/// report device changes.
pub(crate) fn start(
    control: &Arc<Control>,
    shared: &Arc<Shared>,
    emit: Emit,
) -> Result<impl Backend + use<>, DeviceError> {
    listen()?;
    lock(&FOLLOWERS).push(Arc::clone(control));
    Ok(Follower::new(
        Mac(Arc::clone(control)),
        control,
        shared,
        emit,
    ))
}

/// The follower's CoreAudio side. While it lives, the device listener wakes
/// its follower.
struct Mac(Arc<Control>);

impl Platform for Mac {
    type Look = Look;
    type Pick = Picked;
    type Unit = Unit;

    fn look(&self) -> Result<Look, DeviceError> {
        Look::read()
    }

    fn list(look: &Look, direction: Direction) -> Vec<Device> {
        look.list(direction)
    }

    fn plan(
        look: &Look,
        choice: &Choice,
        unit: Option<&Unit>,
    ) -> Result<Plan<Picked>, DeviceError> {
        look.plan(choice, unit.map(|unit| (unit.input_id, unit.output_id)))
    }

    fn open(
        &self,
        input: Picked,
        output: Picked,
        cancel_echo: bool,
        shared: &Arc<Shared>,
    ) -> Result<Unit, DeviceError> {
        Unit::open(input, output, cancel_echo, shared)
    }

    fn devices(unit: &mut Unit) -> (&mut Device, &mut Device) {
        (&mut unit.input, &mut unit.output)
    }
}

impl Drop for Mac {
    fn drop(&mut self) {
        lock(&FOLLOWERS).retain(|follower| !Arc::ptr_eq(follower, &self.0));
    }
}

/// The Controls of the followers that run. CoreAudio may call a listener
/// after its removal, so the listener reads only statics and stays for the
/// life of the process.
static FOLLOWERS: Mutex<Vec<Arc<Control>>> = Mutex::new(Vec::new());

const SYSTEM_SELECTORS: [AudioObjectPropertySelector; 3] = [
    kAudioHardwarePropertyDevices,
    kAudioHardwarePropertyDefaultInputDevice,
    kAudioHardwarePropertyDefaultOutputDevice,
];

/// Registers each CoreAudio system property listener once, retrying any that
/// previously failed instead of caching a transient startup error forever.
fn register_listeners(
    registered: &mut [bool; 3],
    mut add: impl FnMut(AudioObjectPropertySelector) -> Result<(), DeviceError>,
) -> Result<(), DeviceError> {
    for (done, selector) in registered.iter_mut().zip(SYSTEM_SELECTORS) {
        if *done {
            continue;
        }
        add(selector)?;
        *done = true;
    }
    Ok(())
}

fn listen() -> Result<(), DeviceError> {
    static REGISTERED: Mutex<[bool; 3]> = Mutex::new([false; 3]);
    let mut registered = lock(&REGISTERED);
    register_listeners(&mut registered, |selector| {
        let address = address(selector, kAudioObjectPropertyScopeGlobal);
        // SAFETY: `address` outlives the call, and `changed` takes no
        // client data.
        check("AudioObjectAddPropertyListener", unsafe {
            AudioObjectAddPropertyListener(
                SYSTEM,
                NonNull::from(&address),
                Some(changed),
                ptr::null_mut(),
            )
        })
    })
}

/// Runs on a CoreAudio notification thread. It holds each lock only to set
/// a flag.
unsafe extern "C-unwind" fn changed(
    _: AudioObjectID,
    _: u32,
    _: NonNull<AudioObjectPropertyAddress>,
    _: *mut c_void,
) -> i32 {
    for follower in lock(&FOLLOWERS).iter() {
        follower.set(|state| state.changed = true);
    }
    0
}

/// A device as CoreAudio reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Info {
    id: AudioObjectID,
    uid: String,
    name: String,
    inputs: bool,
    outputs: bool,
    /// For an aggregate, its devices in CoreAudio's order; VPIO takes none
    /// of them whole.
    aggregate: Option<Vec<AudioObjectID>>,
}

impl Info {
    fn serves(&self, direction: Direction) -> bool {
        self.aggregate.is_none()
            && match direction {
                Direction::Input => self.inputs,
                Direction::Output => self.outputs,
            }
    }

    fn device(&self, default: Option<AudioObjectID>) -> Device {
        Device {
            uid: self.uid.clone(),
            name: DeviceName::Given(self.name.clone()),
            default: default == Some(self.id),
        }
    }
}

/// The device a Duplex uses for `direction`: the one with `uid` if it is
/// there and serves `direction`, else the default. An aggregate stands for
/// its first device that serves `direction`.
fn resolve<'a>(
    uid: Option<&str>,
    default: Option<AudioObjectID>,
    all: &'a [Info],
    direction: Direction,
) -> Option<&'a Info> {
    let concrete = |info: &'a Info| match &info.aggregate {
        Some(members) => members
            .iter()
            .find_map(|&id| all.iter().find(|i| i.id == id && i.serves(direction))),
        None => info.serves(direction).then_some(info),
    };
    let chosen = uid.and_then(|uid| all.iter().find(|info| info.uid == uid));
    chosen.and_then(concrete).or_else(|| {
        let default = default.and_then(|id| all.iter().find(|info| info.id == id));
        default.and_then(concrete)
    })
}

type Picked = (AudioObjectID, Device);

/// The devices and the system defaults at one moment.
struct Look {
    all: Vec<Info>,
    input: Option<AudioObjectID>,
    output: Option<AudioObjectID>,
}

impl Look {
    fn read() -> Result<Self, DeviceError> {
        Ok(Self {
            all: snapshot()?,
            input: default_id(Direction::Input),
            output: default_id(Direction::Output),
        })
    }

    /// The device the system default resolves to.
    fn default(&self, direction: Direction) -> Option<AudioObjectID> {
        let id = match direction {
            Direction::Input => self.input,
            Direction::Output => self.output,
        };
        resolve(None, id, &self.all, direction).map(|info| info.id)
    }

    fn list(&self, direction: Direction) -> Vec<Device> {
        let default = self.default(direction);
        let serving = self.all.iter().filter(|info| info.serves(direction));
        serving.map(|info| info.device(default)).collect()
    }

    fn plan(
        &self,
        choice: &Choice,
        running: Option<(AudioObjectID, AudioObjectID)>,
    ) -> Result<Plan<Picked>, DeviceError> {
        let side = |uid: &Option<String>, direction| {
            let default = self.default(direction);
            let info = resolve(uid.as_deref(), default, &self.all, direction)
                .ok_or(DeviceError::NoDevice(direction))?;
            Ok((info.id, info.device(default)))
        };
        let input = side(&choice.input, Direction::Input)?;
        let output = side(&choice.output, Direction::Output)?;
        Ok(if running == Some((input.0, output.0)) {
            Plan::Keep(input.1, output.1)
        } else {
            Plan::Open(input, output)
        })
    }
}

/// Input streams by device.
type Streams = Vec<(AudioObjectID, Vec<AudioObjectID>)>;
/// A speaker and an echo stream on it.
type Echo = (AudioObjectID, AudioObjectID);

/// A VPIO instance adds an input stream, its echo reference, to the speaker
/// it uses, visible only in this process. The stream appears during New
/// and lingers after Dispose, so lists hide every stream that a speaker
/// gained while a unit opened until it goes. One that outlasts `LINGER`
/// stays hidden.
struct Echoes {
    /// Each speaker's input streams from before the unit now opening.
    before: Option<Streams>,
    known: Vec<Echo>,
}

static ECHOES: Mutex<Echoes> = Mutex::new(Echoes {
    before: None,
    known: Vec::new(),
});

impl Echoes {
    /// Whether `stream` is one that `device` has of its own.
    fn real(&self, device: AudioObjectID, stream: AudioObjectID) -> bool {
        let before = self.before.iter().flatten().find(|(id, _)| *id == device);
        !self.known.contains(&(device, stream))
            && before.is_none_or(|(_, streams)| streams.contains(&stream))
    }

    /// Ends an open, given the speakers' streams after it, and returns the
    /// open's echo streams.
    fn learn(&mut self, after: Streams) -> Vec<Echo> {
        let before = self.before.take().unwrap_or_default();
        let mut gained = Vec::new();
        for (device, streams) in after {
            let Some((_, old)) = before.iter().find(|(id, _)| *id == device) else {
                continue;
            };
            gained.extend(
                streams
                    .into_iter()
                    .filter(|stream| !old.contains(stream))
                    .map(|stream| (device, stream)),
            );
        }
        for &echo in &gained {
            if !self.known.contains(&echo) {
                self.known.push(echo);
            }
        }
        gained
    }

    fn forget(&mut self, gone: &[Echo]) {
        self.known.retain(|echo| !gone.contains(echo));
    }
}

/// Waits up to `LINGER` for `echoes` to go, then stops hiding those that
/// went. Dispose returns before CoreAudio has taken the unit down. A unit
/// opened meanwhile on an iPhone's microphone took 11 to 21 s to start and
/// then gave no periods (probed), so a unit is gone when its echo stream
/// is.
fn outlive(echoes: &[Echo]) {
    let there = |&(speaker, stream): &Echo| {
        let streams = list(
            speaker,
            kAudioDevicePropertyStreams,
            kAudioObjectPropertyScopeInput,
        );
        streams.is_ok_and(|now| now.contains(&stream))
    };
    let end = Instant::now() + LINGER;
    while echoes.iter().any(there) && Instant::now() < end {
        thread::sleep(Duration::from_millis(5));
    }
    let gone: Vec<_> = echoes.iter().copied().filter(|echo| !there(echo)).collect();
    lock(&ECHOES).forget(&gone);
}

/// The input streams of each device that has an output.
fn speakers() -> Streams {
    let all = list(
        SYSTEM,
        kAudioHardwarePropertyDevices,
        kAudioObjectPropertyScopeGlobal,
    );
    let streams = |id, scope| list(id, kAudioDevicePropertyStreams, scope).ok();
    let speakers = all.unwrap_or_default().into_iter().filter(|&id| {
        streams(id, kAudioObjectPropertyScopeOutput).is_some_and(|out| !out.is_empty())
    });
    speakers
        .filter_map(|id| Some((id, streams(id, kAudioObjectPropertyScopeInput)?)))
        .collect()
}

fn snapshot() -> Result<Vec<Info>, DeviceError> {
    let global = kAudioObjectPropertyScopeGlobal;
    // Held throughout, so no open begins or ends while the streams are read.
    let echoes = lock(&ECHOES);
    let ids = list(SYSTEM, kAudioHardwarePropertyDevices, global)?;
    // A device that goes while this runs fails a read and is left out.
    Ok(ids
        .into_iter()
        .filter_map(|id| {
            let streams = |scope| list(id, kAudioDevicePropertyStreams, scope).ok();
            // SAFETY: the transport type is a UInt32.
            let transport = unsafe { read(id, kAudioDevicePropertyTransportType, global, 0u32) };
            let aggregate = (transport? == kAudioDeviceTransportTypeAggregate)
                .then(|| list(id, kAudioAggregateDevicePropertyActiveSubDeviceList, global).ok())
                .map(Option::unwrap_or_default);
            Some(Info {
                id,
                uid: text(id, kAudioDevicePropertyDeviceUID)?,
                name: text(id, kAudioObjectPropertyName)?,
                inputs: streams(kAudioObjectPropertyScopeInput)?
                    .into_iter()
                    .any(|stream| echoes.real(id, stream)),
                outputs: !streams(kAudioObjectPropertyScopeOutput)?.is_empty(),
                aggregate,
            })
        })
        .collect())
}
fn default_id(direction: Direction) -> Option<AudioObjectID> {
    let selector = match direction {
        Direction::Input => kAudioHardwarePropertyDefaultInputDevice,
        Direction::Output => kAudioHardwarePropertyDefaultOutputDevice,
    };
    // SAFETY: the default device is an AudioObjectID.
    let id = unsafe { read(SYSTEM, selector, kAudioObjectPropertyScopeGlobal, 0) };
    id.filter(|&id| id != 0)
}

fn address(
    selector: AudioObjectPropertySelector,
    scope: AudioObjectPropertyScope,
) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: scope,
        mElement: kAudioObjectPropertyElementMain,
    }
}

/// # Safety
///
/// `T` is the type of the property, and any bit pattern CoreAudio writes
/// is a valid `T`.
unsafe fn read<T>(
    object: AudioObjectID,
    selector: AudioObjectPropertySelector,
    scope: AudioObjectPropertyScope,
    mut value: T,
) -> Option<T> {
    let address = address(selector, scope);
    let mut size = size_of::<T>() as u32;
    // SAFETY: `value` has room for `size` bytes, and everything outlives the
    // call.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&address),
            0,
            ptr::null(),
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast(),
        )
    };
    (status == 0 && size as usize == size_of::<T>()).then_some(value)
}

/// A property that is an array of AudioObjectIDs.
fn list(
    object: AudioObjectID,
    selector: AudioObjectPropertySelector,
    scope: AudioObjectPropertyScope,
) -> Result<Vec<AudioObjectID>, DeviceError> {
    let address = address(selector, scope);
    let mut size = 0u32;
    // SAFETY: `address` and `size` outlive the call.
    let status = unsafe {
        AudioObjectGetPropertyDataSize(
            object,
            NonNull::from(&address),
            0,
            ptr::null(),
            NonNull::from(&mut size),
        )
    };
    check("AudioObjectGetPropertyDataSize", status)?;
    let mut ids: Vec<AudioObjectID> = vec![0; size as usize / size_of::<AudioObjectID>()];
    let mut size = size_of_val(ids.as_slice()) as u32;
    // SAFETY: `ids` has room for `size` bytes, and everything outlives the
    // call.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&address),
            0,
            ptr::null(),
            NonNull::from(&mut size),
            NonNull::from(ids.as_mut_slice()).cast(),
        )
    };
    check("AudioObjectGetPropertyData", status)?;
    // The list can shrink between the two calls.
    ids.truncate(size as usize / size_of::<AudioObjectID>());
    Ok(ids)
}

/// A property that is a CFString, which the caller owns.
fn text(object: AudioObjectID, selector: AudioObjectPropertySelector) -> Option<String> {
    // SAFETY: the property is a CFStringRef, which may be null.
    let string = unsafe {
        read::<Option<NonNull<CFString>>>(object, selector, kAudioObjectPropertyScopeGlobal, None)
    };
    // SAFETY: CoreAudio hands the caller a +1 reference.
    let string = unsafe { CFRetained::from_raw(string??) };
    Some(string.to_string())
}

/// One running VPIO instance on two devices.
struct Unit {
    _vpio: vpio::Unit,
    input_id: AudioObjectID,
    output_id: AudioObjectID,
    input: Device,
    output: Device,
}

impl Unit {
    /// The caller holds the Turn, so the streams that appear during the
    /// open are this unit's echo reference.
    fn open(
        (input_id, input): Picked,
        (output_id, output): Picked,
        cancel_echo: bool,
        shared: &Arc<Shared>,
    ) -> Result<Self, DeviceError> {
        lock(&ECHOES).before = Some(speakers());
        let devices = Some((input_id, output_id));
        let vpio = vpio::Unit::open(devices, MIN_INPUT, cancel_echo, shared);
        let echoes = lock(&ECHOES).learn(speakers());
        match vpio {
            Ok(mut vpio) => {
                vpio.then(move || outlive(&echoes));
                Ok(Self {
                    _vpio: vpio,
                    input_id,
                    output_id,
                    input,
                    output,
                })
            }
            Err(error) => {
                outlive(&echoes);
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering::SeqCst;
    use std::sync::mpsc;

    use super::*;
    use crate::turn::{TESTS, Turn};
    use crate::vpio::tests::{LIVE, PEAK};
    use crate::{Boundary, DeviceEvent, Duplex};

    fn info(id: AudioObjectID, uid: &str, inputs: bool, outputs: bool) -> Info {
        Info {
            id,
            uid: uid.into(),
            name: uid.into(),
            inputs,
            outputs,
            aggregate: None,
        }
    }

    /// A Mac with a built-in mic and speaker, a USB headset, an aux mic,
    /// and an aggregate over the mic, the aux mic and the speaker.
    fn mac() -> Vec<Info> {
        let mut multi = info(9, "multi", false, true);
        multi.aggregate = Some(vec![1, 4, 2]);
        vec![
            info(1, "mic", true, false),
            info(2, "speaker", false, true),
            info(3, "headset", true, true),
            multi,
            info(4, "aux-mic", true, false),
        ]
    }

    fn resolved(uid: Option<&str>, default: Option<u32>, direction: Direction) -> Option<u32> {
        resolve(uid, default, &mac(), direction).map(|info| info.id)
    }

    #[test]
    fn a_chosen_device_wins_while_it_is_there() {
        assert_eq!(
            resolved(Some("headset"), Some(1), Direction::Input),
            Some(3)
        );
        assert_eq!(
            resolved(Some("headset"), Some(2), Direction::Output),
            Some(3)
        );
    }

    #[test]
    fn a_missing_chosen_device_falls_back_to_the_default() {
        assert_eq!(resolved(Some("gone"), Some(1), Direction::Input), Some(1));
        assert_eq!(resolved(None, Some(3), Direction::Output), Some(3));
    }

    #[test]
    fn a_chosen_device_that_lacks_the_direction_falls_back_to_the_default() {
        assert_eq!(
            resolved(Some("speaker"), Some(1), Direction::Input),
            Some(1)
        );
        assert_eq!(resolved(Some("mic"), Some(2), Direction::Output), Some(2));
    }

    #[test]
    fn an_aggregate_stands_for_its_first_device_that_serves_the_direction() {
        assert_eq!(resolved(None, Some(9), Direction::Output), Some(2));
        assert_eq!(resolved(Some("multi"), Some(3), Direction::Output), Some(2));
        assert_eq!(resolved(None, Some(9), Direction::Input), Some(1));
    }

    #[test]
    fn no_device_resolves_when_neither_choice_nor_default_serves() {
        assert_eq!(resolved(None, None, Direction::Input), None);
        assert_eq!(resolved(Some("gone"), Some(77), Direction::Output), None);
        assert_eq!(resolved(None, Some(2), Direction::Input), None);
    }

    /// A listener registration error is never cached permanently: a later open
    /// retries only the listeners that have not yet registered.
    #[test]
    fn listener_registration_retries_after_transient_failure() {
        let mut registered = [false; 3];
        let mut calls = Vec::new();
        let err = DeviceError::Os {
            step: "AudioObjectAddPropertyListener",
            status: -1,
        };
        let first = register_listeners(&mut registered, |sel| {
            calls.push(sel);
            if sel == SYSTEM_SELECTORS[1] {
                Err(err)
            } else {
                Ok(())
            }
        });
        assert_eq!(first, Err(err));
        assert_eq!(registered, [true, false, false]);

        calls.clear();
        let second = register_listeners(&mut registered, |sel| {
            calls.push(sel);
            Ok(())
        });
        assert_eq!(second, Ok(()));
        assert_eq!(registered, [true, true, true]);
        assert_eq!(calls, &SYSTEM_SELECTORS[1..]);

        calls.clear();
        assert_eq!(
            register_listeners(&mut registered, |sel| {
                calls.push(sel);
                Ok(())
            }),
            Ok(())
        );
        assert!(calls.is_empty());
    }

    #[test]
    fn lists_leave_out_aggregates_and_devices_without_the_direction() {
        let all = mac();
        let serving = |direction| {
            let ids = all.iter().filter(|info| info.serves(direction));
            ids.map(|info| info.id).collect::<Vec<_>>()
        };
        assert_eq!(serving(Direction::Input), [1, 3, 4]);
        assert_eq!(serving(Direction::Output), [2, 3]);
    }

    fn look() -> Look {
        Look {
            all: mac(),
            input: Some(1),
            output: Some(2),
        }
    }

    fn device(uid: &str, default: bool) -> Device {
        Device {
            uid: uid.into(),
            name: DeviceName::Given(uid.into()),
            default,
        }
    }

    #[test]
    fn a_choice_that_resolves_to_the_running_devices_keeps_the_unit() {
        let plan = look().plan(&Choice::default(), Some((1, 2)));
        let expected = Plan::Keep(device("mic", true), device("speaker", true));
        assert_eq!(plan, Ok(expected));
    }

    #[test]
    fn a_choice_that_resolves_elsewhere_opens_a_unit_there() {
        let choice = Choice {
            input: Some("headset".into()),
            output: None,
            ..Choice::default()
        };
        let plan = look().plan(&choice, Some((1, 2)));
        let expected = Plan::Open((3, device("headset", false)), (2, device("speaker", true)));
        assert_eq!(plan, Ok(expected));
    }

    #[test]
    fn after_a_failure_the_same_devices_get_a_new_unit() {
        let plan = look().plan(&Choice::default(), None);
        let expected = Plan::Open((1, device("mic", true)), (2, device("speaker", true)));
        assert_eq!(plan, Ok(expected));
    }

    #[test]
    fn a_side_that_resolves_to_nothing_fails() {
        let mut look = look();
        look.all.retain(|info| !info.inputs);
        let plan = look.plan(&Choice::default(), Some((1, 2)));
        assert_eq!(plan, Err(DeviceError::NoDevice(Direction::Input)));
    }

    #[test]
    fn streams_a_speaker_gains_while_a_unit_opens_stay_hidden_until_they_go() {
        let mut echoes = Echoes {
            before: None,
            known: Vec::new(),
        };
        echoes.before = Some(vec![(2, vec![]), (3, vec![30])]);
        assert!(!echoes.real(2, 117), "while the unit opens");
        assert!(echoes.real(3, 30));
        assert!(echoes.real(8, 80), "a device that came during the open");
        let gained = echoes.learn(vec![(2, vec![117]), (3, vec![30]), (8, vec![80])]);
        assert_eq!(gained, [(2, 117)]);
        assert_eq!(echoes.before, None);
        assert!(!echoes.real(2, 117), "after the open and after Dispose");
        assert!(echoes.real(3, 30));
        assert!(echoes.real(8, 80));
        // The next unit reuses the ID while the last one's stream lingers.
        echoes.before = Some(vec![(2, vec![117])]);
        assert_eq!(echoes.learn(vec![(2, vec![117])]), []);
        assert!(!echoes.real(2, 117));
        echoes.forget(&[(2, 117)]);
        assert!(
            echoes.real(2, 117),
            "a stream that went is real if it comes back"
        );
        assert_eq!(echoes.known, []);
    }

    /// A Unit over a null AudioUnit, which CoreAudio refuses at every step
    /// (-50, probed), so dropping it leaks its Io and touches no device.
    #[test]
    #[ignore = "needs audio hardware"]
    fn a_unit_that_fails_to_open_returns_once_its_echo_stream_has_gone() {
        let _turn = lock(&TESTS);
        thread::sleep(Duration::from_secs(1));
        let _held = Turn::take(|| false);
        let speaker = Look::read().unwrap().default(Direction::Output).unwrap();
        let streams = || {
            list(
                speaker,
                kAudioDevicePropertyStreams,
                kAudioObjectPropertyScopeInput,
            )
            .unwrap()
        };
        let (before, known) = (streams(), lock(&ECHOES).known.clone());
        let shared = Arc::new(Shared::new(Boundary::default(), |_, _| {}));
        // No device has this ID, so the open fails after New.
        let mic = (999_999, device("none", false));
        let mac = Mac(Arc::new(Control::new(Choice::default())));
        let opened = mac.open(mic, (speaker, device("speaker", true)), true, &shared);
        let error = opened.err();
        assert!(matches!(error, Some(DeviceError::Os { .. })), "{error:?}");
        assert_eq!(
            streams(),
            before,
            "the open returned before its echo stream went"
        );
        assert_eq!(
            lock(&ECHOES).known,
            known,
            "a stream that went stays hidden"
        );
    }

    /// Events in order, and the time of each callback.
    fn duplex(
        choice: Choice,
    ) -> (
        Duplex,
        mpsc::Receiver<DeviceEvent>,
        Arc<Mutex<Vec<Instant>>>,
    ) {
        let (events, received) = mpsc::channel();
        let calls = Arc::new(Mutex::new(Vec::with_capacity(100_000)));
        let seen = Arc::clone(&calls);
        let duplex = Duplex::open(
            choice,
            Boundary::default(),
            move |event| {
                let _ = events.send(event);
            },
            move |_, output| {
                output.fill(0.0);
                lock(&seen).push(Instant::now());
            },
        )
        .unwrap();
        (duplex, received, calls)
    }

    fn switched(events: &mpsc::Receiver<DeviceEvent>) -> (Device, Device) {
        loop {
            match events.recv_timeout(Duration::from_secs(15)).unwrap() {
                DeviceEvent::Switched { input, output } => return (input, output),
                DeviceEvent::Devices { .. } => {}
                DeviceEvent::Failed(error) => panic!("{error}"),
                DeviceEvent::Microphone { .. } => unreachable!("the desktops never send it"),
            }
        }
    }

    /// The longest pause between callbacks from `start` to `end`, which
    /// count as callbacks.
    fn longest_pause(calls: &Mutex<Vec<Instant>>, start: Instant, end: Instant) -> Duration {
        let calls = lock(calls);
        let inside = calls.iter().copied().filter(|&at| at > start && at < end);
        let times: Vec<_> = [start].into_iter().chain(inside).chain([end]).collect();
        times
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .max()
            .unwrap_or_default()
    }

    #[test]
    #[ignore = "needs two microphones and microphone access"]
    fn a_switch_stops_the_old_unit_before_the_new_one_starts() {
        let _turn = lock(&TESTS);
        let inputs = devices(Direction::Input).unwrap();
        let Some(other) = inputs.iter().find(|device| !device.default) else {
            println!("skipped: one microphone");
            return;
        };
        let default = inputs.iter().find(|device| device.default).unwrap();
        PEAK.store(LIVE.load(SeqCst), SeqCst);
        let (duplex, events, calls) = duplex(Choice::default());
        assert_eq!(switched(&events).0, *default);
        for to in [other, default] {
            thread::sleep(Duration::from_secs(1));
            let start = Instant::now();
            let choice = Choice {
                input: Some(to.uid.clone()),
                output: None,
                ..Choice::default()
            };
            duplex.choose(choice);
            assert_eq!(switched(&events).0.uid, to.uid);
            let event = start.elapsed();
            thread::sleep(Duration::from_secs(2));
            let pause = longest_pause(&calls, start, Instant::now());
            println!(
                "to {:?}: Switched after {event:?}, callback pause {pause:?}",
                to.name
            );
        }
        drop(duplex);
        assert_eq!(PEAK.load(SeqCst), 1, "two VPIO units at once");
        assert_eq!(LIVE.load(SeqCst), 0, "a unit outlived its Duplex");
    }

    #[test]
    #[ignore = "needs audio hardware and microphone access"]
    fn a_duplex_dropped_in_on_event_lets_the_next_unit_start_after_it_stops() {
        let _turn = lock(&TESTS);
        thread::sleep(Duration::from_secs(1));
        PEAK.store(LIVE.load(SeqCst), SeqCst);
        let slot = Arc::new(Mutex::new(None::<Duplex>));
        let (dropped, done) = mpsc::channel();
        let owner = Arc::clone(&slot);
        let mut guard = lock(&slot);
        *guard = Some(
            Duplex::open(
                Choice::default(),
                Boundary::default(),
                move |event| {
                    if matches!(event, DeviceEvent::Switched { .. }) {
                        let start = Instant::now();
                        drop(lock(&owner).take());
                        let _ = dropped.send(start.elapsed());
                    }
                },
                |_, output| output.fill(0.0),
            )
            .unwrap(),
        );
        drop(guard);
        let took = done.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            took < Duration::from_millis(100),
            "drop in on_event took {took:?}"
        );
        let start = Instant::now();
        let (next, events, _) = duplex(Choice::default());
        switched(&events);
        println!("the next unit ran {:?} after the drop", start.elapsed());
        drop(next);
        assert_eq!(PEAK.load(SeqCst), 1, "two VPIO units at once");
        assert_eq!(LIVE.load(SeqCst), 0, "a unit outlived its Duplex");
    }
}
