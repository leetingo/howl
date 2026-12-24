#![warn(clippy::undocumented_unsafe_blocks)]

use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use objc2::rc::autoreleasepool;
use objc2_avf_audio::{AVAudioApplication, AVAudioApplicationRecordPermission};
use objc2_core_audio::{
    AudioObjectAddPropertyListener, AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize,
    AudioObjectID, AudioObjectPropertyAddress, AudioObjectPropertyScope,
    AudioObjectPropertySelector, kAudioAggregateDevicePropertyActiveSubDeviceList,
    kAudioDevicePropertyDataSource, kAudioDevicePropertyDeviceUID, kAudioDevicePropertyStreams,
    kAudioDevicePropertyTransportType, kAudioDeviceTransportTypeAggregate,
    kAudioDeviceTransportTypeAirPlay, kAudioDeviceTransportTypeBuiltIn,
    kAudioHardwarePropertyDefaultInputDevice, kAudioHardwarePropertyDefaultOutputDevice,
    kAudioHardwarePropertyDevices, kAudioObjectPropertyElementMain, kAudioObjectPropertyName,
    kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyScopeInput,
    kAudioObjectPropertyScopeOutput, kAudioObjectSystemObject,
};
use objc2_core_foundation::{CFRetained, CFString};

use crate::callback::Shared;
use crate::control::{Backend, Control, Emit};
use crate::follow::{Follower, Plan, Platform};
use crate::vpio::{self, check};
use crate::{Choice, Device, DeviceError, DeviceName, Direction, Playback, lock};

/// The least microphone buffer, in frames (16 KB), and the longest period of
/// a unit on a speaker alone.
const MIN_INPUT: usize = 4096;

/// The most a unit's teardown or failed open waits for its echo stream to
/// go. It went some 0.2 s after a running unit, and within 1.5 s after one
/// never started.
const LINGER: Duration = Duration::from_secs(2);

/// A unit with no period for this long is opened again. Longer than any
/// start should take to its first period: a shorter limit than that would
/// open units without end. A switch to an iPhone's microphone took up to
/// 1.6 s in all.
const STALL: Duration = Duration::from_secs(5);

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
    /// macOS announces neither a change of the user's answer on the
    /// microphone nor a unit whose periods stop.
    const POLL: Option<Duration> = Some(Duration::from_secs(1));

    fn look(&self) -> Result<Look, DeviceError> {
        let mut look = Look::read()?;
        look.allowed = permission();
        Ok(look)
    }

    fn list(look: &Look, direction: Direction) -> Vec<Device> {
        look.list(direction)
    }

    fn device((_, device): Picked) -> Device {
        device
    }

    fn plan(
        look: &Look,
        choice: &Choice,
        unit: Option<&Unit>,
    ) -> Result<Plan<Picked>, DeviceError> {
        let working = unit.filter(|unit| Instant::now() < unit.audio.stalls_at(STALL));
        look.plan(choice, working.map(|unit| (unit.input, unit.output)))
    }

    fn open(
        &self,
        input: Option<Picked>,
        (output, _): Picked,
        cancel_echo: bool,
        shared: &Arc<Shared>,
    ) -> Result<Unit, DeviceError> {
        let Some((input, _)) = input else {
            return Unit::speaker(output, shared);
        };
        let unit = Unit::held(input, output, cancel_echo, shared)?;
        unit.audio.hold(false);
        Ok(unit)
    }

    /// Only an open tells whether VPIO takes the microphone, so the new
    /// unit starts silent while the old one plays.
    fn add_mic(
        &self,
        unit: &mut Option<Unit>,
        (input, _): Picked,
        (output, _): Picked,
        cancel_echo: bool,
        shared: &Arc<Shared>,
    ) -> Result<(), DeviceError> {
        let added = Unit::held(input, output, cancel_echo, shared)?;
        *unit = None;
        added.audio.hold(false);
        *unit = Some(added);
        Ok(())
    }

    fn allowed(look: &Look, _: Option<DeviceError>) -> Option<bool> {
        look.allowed
    }
}

/// The user's answer on the microphone; `None` until they give one. Reading
/// it shows no prompt: the first unit with a microphone does.
fn permission() -> Option<bool> {
    // SAFETY: the shared instance is thread-safe.
    let answer =
        autoreleasepool(|_| unsafe { AVAudioApplication::sharedInstance().recordPermission() });
    match answer {
        AVAudioApplicationRecordPermission::Granted => Some(true),
        AVAudioApplicationRecordPermission::Denied => Some(false),
        _ => None,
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
    /// Where it plays, for an output (`playback`).
    playback: Playback,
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
            playback: self.playback,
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
    /// The user's answer on the microphone, where the follower looks.
    allowed: Option<bool>,
}

impl Look {
    fn read() -> Result<Self, DeviceError> {
        Ok(Self {
            all: snapshot()?,
            input: default_id(Direction::Input),
            output: default_id(Direction::Output),
            allowed: None,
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

    /// `running` is the microphone, if any, and the speaker of a working
    /// unit.
    fn plan(
        &self,
        choice: &Choice,
        running: Option<(Option<AudioObjectID>, AudioObjectID)>,
    ) -> Result<Plan<Picked>, DeviceError> {
        let side = |uid: &Option<String>, direction| {
            let default = self.default(direction);
            let info = resolve(uid.as_deref(), default, &self.all, direction)?;
            Some((info.id, info.device(default)))
        };
        let input = side(&choice.input, Direction::Input);
        let output = side(&choice.output, Direction::Output)
            .ok_or(DeviceError::NoDevice(Direction::Output))?;
        let mic = running.filter(|&(_, speaker)| speaker == output.0);
        Ok(match (mic, input) {
            (Some((mic, _)), input) if mic == input.as_ref().map(|input| input.0) => {
                Plan::Keep(input.map(|input| input.1), output.1)
            }
            (Some((None, _)), Some(input)) => Plan::AddMic(input, output),
            (_, input) => Plan::Open(input, output),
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
            let transport = transport?;
            let aggregate = (transport == kAudioDeviceTransportTypeAggregate)
                .then(|| list(id, kAudioAggregateDevicePropertyActiveSubDeviceList, global).ok())
                .map(Option::unwrap_or_default);
            let outputs = !streams(kAudioObjectPropertyScopeOutput)?.is_empty();
            let source = (outputs && transport == kAudioDeviceTransportTypeBuiltIn)
                .then(|| data_source(id))
                .flatten();
            let playback = match outputs {
                true => playback(transport, source),
                false => Playback::Unknown,
            };
            Some(Info {
                id,
                uid: text(id, kAudioDevicePropertyDeviceUID)?,
                name: text(id, kAudioObjectPropertyName)?,
                inputs: streams(kAudioObjectPropertyScopeInput)?
                    .into_iter()
                    .any(|stream| echoes.real(id, stream)),
                outputs,
                playback,
                aggregate,
            })
        })
        .collect())
}
/// The data sources CoreAudio gives a built-in output: the internal
/// speaker and the headphone jack. Intel Macs switch one device between
/// the two, so a change of it wakes the followers too.
const INTERNAL_SPEAKER: u32 = u32::from_be_bytes(*b"ispk");
const HEADPHONES: u32 = u32::from_be_bytes(*b"hdpn");

/// Where an output of `transport`, with the data source `source`, plays.
/// Only a built-in output's data source and AirPlay say; Bluetooth, USB,
/// HDMI and DisplayPort may be headphones or speakers.
fn playback(transport: u32, source: Option<u32>) -> Playback {
    let built_in = transport == kAudioDeviceTransportTypeBuiltIn;
    match source {
        Some(INTERNAL_SPEAKER) if built_in => Playback::Loudspeaker,
        Some(HEADPHONES) if built_in => Playback::Ear,
        _ if transport == kAudioDeviceTransportTypeAirPlay => Playback::Loudspeaker,
        _ => Playback::Unknown,
    }
}

/// A built-in output's data source, watched from the first read on.
fn data_source(id: AudioObjectID) -> Option<u32> {
    static WATCHED: Mutex<Vec<AudioObjectID>> = Mutex::new(Vec::new());
    let scope = kAudioObjectPropertyScopeOutput;
    let mut watched = lock(&WATCHED);
    if !watched.contains(&id) {
        let address = address(kAudioDevicePropertyDataSource, scope);
        // SAFETY: `address` outlives the call, and `changed` takes no
        // client data.
        let status = unsafe {
            AudioObjectAddPropertyListener(
                id,
                NonNull::from(&address),
                Some(changed),
                ptr::null_mut(),
            )
        };
        if status == 0 {
            watched.push(id);
        }
    }
    // SAFETY: a data source is a UInt32.
    unsafe { read(id, kAudioDevicePropertyDataSource, scope, 0u32) }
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

/// One running VPIO instance on two devices, or a unit on a speaker alone.
struct Unit {
    audio: vpio::Unit,
    input: Option<AudioObjectID>,
    output: AudioObjectID,
}

impl Unit {
    fn speaker(output: AudioObjectID, shared: &Arc<Shared>) -> Result<Self, DeviceError> {
        let audio = vpio::Unit::speaker(output, MIN_INPUT, shared)?;
        audio.start()?;
        Ok(Self {
            audio,
            input: None,
            output,
        })
    }

    /// Starts a VPIO instance that is silent until its `hold` ends. The
    /// caller holds the Turn, so the streams that appear during the open
    /// are this unit's echo reference.
    fn held(
        input: AudioObjectID,
        output: AudioObjectID,
        cancel_echo: bool,
        shared: &Arc<Shared>,
    ) -> Result<Self, DeviceError> {
        lock(&ECHOES).before = Some(speakers());
        let vpio = vpio::Unit::new(Some((input, output)), MIN_INPUT, cancel_echo, shared);
        let vpio = vpio.and_then(|vpio| {
            vpio.hold(true);
            vpio.start().map(|()| vpio)
        });
        let echoes = lock(&ECHOES).learn(speakers());
        match vpio {
            Ok(mut vpio) => {
                vpio.then(move || outlive(&echoes));
                Ok(Self {
                    audio: vpio,
                    input: Some(input),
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
    use crate::Stereo;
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
            playback: Playback::Unknown,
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

    /// The internal speaker and AirPlay play into the room, the jack at
    /// the ear; Bluetooth, USB and displays do not say.
    #[test]
    fn where_an_output_plays_follows_its_transport_and_data_source() {
        use objc2_core_audio::{
            kAudioDeviceTransportTypeBluetooth, kAudioDeviceTransportTypeDisplayPort,
            kAudioDeviceTransportTypeUSB,
        };
        let built_in = kAudioDeviceTransportTypeBuiltIn;
        let cases = [
            (built_in, Some(INTERNAL_SPEAKER), Playback::Loudspeaker),
            (built_in, Some(HEADPHONES), Playback::Ear),
            (built_in, None, Playback::Unknown),
            (
                kAudioDeviceTransportTypeAirPlay,
                None,
                Playback::Loudspeaker,
            ),
            (kAudioDeviceTransportTypeBluetooth, None, Playback::Unknown),
            (kAudioDeviceTransportTypeUSB, None, Playback::Unknown),
            (
                kAudioDeviceTransportTypeDisplayPort,
                None,
                Playback::Unknown,
            ),
            (
                kAudioDeviceTransportTypeUSB,
                Some(INTERNAL_SPEAKER),
                Playback::Unknown,
            ),
        ];
        for (transport, source, want) in cases {
            assert_eq!(
                playback(transport, source),
                want,
                "{transport:#x} {source:?}"
            );
        }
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
            allowed: None,
        }
    }

    fn device(uid: &str, default: bool) -> Device {
        Device {
            uid: uid.into(),
            name: DeviceName::Given(uid.into()),
            default,
            playback: Playback::Unknown,
        }
    }

    #[test]
    fn a_choice_that_resolves_to_the_running_devices_keeps_the_unit() {
        let plan = look().plan(&Choice::default(), Some((Some(1), 2)));
        let expected = Plan::Keep(Some(device("mic", true)), device("speaker", true));
        assert_eq!(plan, Ok(expected));
    }

    #[test]
    fn a_choice_that_resolves_elsewhere_opens_a_unit_there() {
        let choice = Choice {
            input: Some("headset".into()),
            output: None,
            ..Choice::default()
        };
        let plan = look().plan(&choice, Some((Some(1), 2)));
        let speaker = (2, device("speaker", true));
        let expected = Plan::Open(Some((3, device("headset", false))), speaker);
        assert_eq!(plan, Ok(expected));
    }

    #[test]
    fn after_a_failure_the_same_devices_get_a_new_unit() {
        let plan = look().plan(&Choice::default(), None);
        let expected = Plan::Open(Some((1, device("mic", true))), (2, device("speaker", true)));
        assert_eq!(plan, Ok(expected));
    }

    #[test]
    fn a_unit_whose_periods_stopped_gives_way_to_a_new_one() {
        let shared = Arc::new(Shared::new(Boundary::default(), |_, _, _, _| {}));
        let plan = |input, silent| {
            let unit = Unit {
                audio: vpio::tests::silent_for(&shared, silent),
                input,
                output: 2,
            };
            Mac::plan(&look(), &Choice::default(), Some(&unit))
        };
        assert!(matches!(plan(Some(1), STALL / 2), Ok(Plan::Keep(..))));
        assert!(matches!(plan(None, STALL / 2), Ok(Plan::AddMic(..))));
        for input in [Some(1), None] {
            let plan = plan(input, STALL);
            assert!(matches!(plan, Ok(Plan::Open(Some(_), _))), "{plan:?}");
        }
    }

    #[test]
    fn only_a_missing_speaker_fails_and_the_microphone_joins_when_it_comes() {
        let mut no_mic = look();
        no_mic.all.retain(|info| !info.inputs);
        let speaker = || (2, device("speaker", true));
        let choice = Choice::default();
        let plan = no_mic.plan(&choice, Some((Some(1), 2)));
        assert_eq!(plan, Ok(Plan::Open(None, speaker())), "the microphone went");
        let plan = no_mic.plan(&choice, Some((None, 2)));
        assert_eq!(plan, Ok(Plan::Keep(None, speaker().1)), "still none");
        let plan = look().plan(&choice, Some((None, 2)));
        let mic = (1, device("mic", true));
        assert_eq!(plan, Ok(Plan::AddMic(mic, speaker())), "it came");
        let plan = look().plan(&choice, Some((None, 3)));
        assert!(
            matches!(plan, Ok(Plan::Open(Some(_), _))),
            "another speaker"
        );

        let mut no_speaker = look();
        no_speaker.all.retain(|info| !info.outputs);
        let plan = no_speaker.plan(&choice, Some((Some(1), 2)));
        assert_eq!(plan, Err(DeviceError::NoDevice(Direction::Output)));
    }

    /// Opens no microphone and plays silence.
    #[test]
    #[ignore = "needs audio hardware"]
    fn a_speaker_alone_runs_the_callback_with_silence_for_the_microphone() {
        let _turn = lock(&TESTS);
        let _held = Turn::take(|| false);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&calls);
        let shared = Arc::new(Shared::new(
            Boundary::default(),
            move |input: &[f32], _, output: &mut [Stereo], _| {
                assert_eq!(input.len(), output.len());
                lock(&seen).push((input.len(), input.iter().all(|&s| s == 0.0)));
                output.fill([0.0; 2]);
            },
        ));
        let speaker = Look::read().unwrap().default(Direction::Output).unwrap();
        let mac = Mac(Arc::new(Control::new(Choice::default())));
        let output = (speaker, device("speaker", true));
        let unit = mac.open(None, output, true, &shared).unwrap();
        thread::sleep(Duration::from_secs(1));
        drop(unit);
        let calls = std::mem::take(&mut *lock(&calls));
        let frames: usize = calls.iter().map(|call| call.0).sum();
        println!("{} periods, {frames} frames in 1 s", calls.len());
        assert!((40_000..56_000).contains(&frames), "{frames} frames");
        assert!(calls.iter().all(|call| call.1), "sound from no microphone");
        assert_eq!(LIVE.load(SeqCst), 0, "the unit stayed");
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
        let shared = Arc::new(Shared::new(Boundary::default(), |_, _, _, _| {}));
        // No device has this ID, so the open fails after New.
        let mic = (999_999, device("none", false));
        let mac = Mac(Arc::new(Control::new(Choice::default())));
        let opened = mac.open(Some(mic), (speaker, device("speaker", true)), true, &shared);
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
            move |_, _, output, _| {
                output.fill([0.0; 2]);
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
                DeviceEvent::Devices { .. } | DeviceEvent::Microphone { .. } => {}
                DeviceEvent::SpeakerOnly { error, .. } | DeviceEvent::Failed(error) => {
                    panic!("{error}")
                }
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
                |_, _, output, _| output.fill([0.0; 2]),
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
