#![warn(clippy::undocumented_unsafe_blocks)]

use std::ffi::CStr;
use std::mem;
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::NSObject;
use objc2::{AnyThread, define_class, msg_send, sel};
use objc2_avf_audio::{
    AVAudioSession, AVAudioSessionCategoryOptions, AVAudioSessionCategoryPlayAndRecord,
    AVAudioSessionInterruptionNotification, AVAudioSessionInterruptionType,
    AVAudioSessionInterruptionTypeKey, AVAudioSessionModeVoiceChat, AVAudioSessionPort,
    AVAudioSessionPortBluetoothA2DP, AVAudioSessionPortBluetoothHFP, AVAudioSessionPortBluetoothLE,
    AVAudioSessionPortBuiltInMic, AVAudioSessionPortBuiltInReceiver,
    AVAudioSessionPortBuiltInSpeaker, AVAudioSessionPortCarAudio, AVAudioSessionPortDescription,
    AVAudioSessionPortHeadphones, AVAudioSessionPortHeadsetMic, AVAudioSessionPortOverride,
    AVAudioSessionPortUSBAudio, AVAudioSessionRecordPermission, AVAudioSessionSetActiveOptions,
};
use objc2_foundation::{NSArray, NSError, NSNotification, NSNotificationCenter, NSNumber};

use crate::callback::{Channels, Shared};
use crate::control::{Backend, Control, Emit, ReportState, Wait};
use crate::ios_ports::{self, Kind, Port};
use crate::permission::Permission;
use crate::turn::Turn;
use crate::vpio::Unit;
use crate::{Choice, Device, DeviceError, DeviceName, Direction, SAMPLE_RATE};

/// The least microphone buffer, in frames (64 KB). Unverified: a locked screen raises the hardware period to 4096 frames,
/// which a 16 kHz Bluetooth route makes 12288 at 48 kHz.
const MIN_INPUT: usize = 16_384;

/// How often the follower looks at the route, the lists and the
/// interruption, and retries after a failure. AVAudioSession reports route
/// changes and resets only to an Objective-C observer, so the follower
/// polls.
const POLL: Duration = Duration::from_secs(1);
/// A unit with no period for this long is built again.
const STALL: Duration = Duration::from_secs(1);
/// The session rounds this down to a power of two frames. The simulator's
/// session reported 512 (10.7 ms) at 48 kHz, but its VPIO called back every
/// 256 frames whatever this was.
const IO_BUFFER: f64 = 0.02;

/// HFP lets a Bluetooth headset's microphone in; the headset then plays at
/// call quality too (Unverified: 16 kHz mono). A2DP lets headphones without
/// a microphone play while the built-in one records; for a headset that has
/// both, iOS picks HFP. MixWithOthers keeps a game's audio playing beside
/// the call. DefaultToSpeaker plays on the speaker, not the receiver, when
/// nothing is connected, unless the user chose the receiver.
const OPTIONS: AVAudioSessionCategoryOptions = AVAudioSessionCategoryOptions::MixWithOthers
    .union(AVAudioSessionCategoryOptions::AllowBluetoothHFP)
    .union(AVAudioSessionCategoryOptions::AllowBluetoothA2DP)
    .union(AVAudioSessionCategoryOptions::DefaultToSpeaker);

fn session_error(step: &'static str) -> impl FnOnce(Retained<NSError>) -> DeviceError {
    // AVAudioSession's error codes are OSStatus values.
    move |error| DeviceError::Os {
        step,
        status: error.code() as i32,
    }
}

/// Set between the session's notifications that an interruption, such as a
/// phone call or Siri, began and ended. Only they say that the system holds
/// the audio: a start can fail with the same error codes for other reasons,
/// such as recording in the background.
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and the class has
    // no Drop.
    #[unsafe(super(NSObject))]
    #[name = "HowlAudioInterruptions"]
    struct Interruptions;

    impl Interruptions {
        #[unsafe(method(interrupted:))]
        fn interrupted(&self, notification: &NSNotification) {
            INTERRUPTED.store(began(notification), SeqCst);
        }
    }
);

/// Whether `notification`, an interruption notification, says it began.
fn began(notification: &NSNotification) -> bool {
    // SAFETY: AVFAudio declares the key.
    let Some(key) = (unsafe { AVAudioSessionInterruptionTypeKey }) else {
        return false;
    };
    notification
        .userInfo()
        .and_then(|info| info.objectForKey(key))
        .and_then(|kind| kind.downcast::<NSNumber>().ok())
        .is_some_and(|kind| kind.unsignedIntegerValue() == AVAudioSessionInterruptionType::Began.0)
}

/// Keeps INTERRUPTED from now on, for the life of the process.
fn observe_interruptions() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: AVFAudio declares the name.
        let Some(name) = (unsafe { AVAudioSessionInterruptionNotification }) else {
            return;
        };
        // SAFETY: NSObject's init takes no arguments.
        let observer: Retained<Interruptions> = unsafe { msg_send![Interruptions::alloc(), init] };
        // SAFETY: the selector is the observer's method, which takes the
        // notification; the shared session is the sender. The center holds
        // no strong reference, so the observer is never released.
        unsafe {
            let session = AVAudioSession::sharedInstance();
            NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                &observer,
                sel!(interrupted:),
                Some(name),
                Some(&session),
            );
        }
        mem::forget(observer);
    });
}

/// The microphone is chosen apart from the output.
pub const OUTPUT_CARRIES_MIC: bool = false;
/// Choosing the receiver clears any chosen input: iOS only routes to it
/// with the phone's own microphone.
pub const OUTPUTS_WITHOUT_INPUT: &[&str] = &[crate::ios_ports::RECEIVER];

/// Every available input, and the outputs `ios_ports::outputs` offers. Sets
/// the app's audio session category to the Duplex's, since that decides
/// which inputs iOS offers. The default is the port the route uses, which
/// follows a running Duplex's Choice. Before the app's session first
/// activates, an iPhone's route has no input, so no input is marked
/// default; a Duplex's Devices event marks one.
pub fn devices(direction: Direction) -> Result<Vec<Device>, DeviceError> {
    autoreleasepool(|_| {
        // SAFETY: the shared session is thread-safe.
        let session = unsafe { AVAudioSession::sharedInstance() };
        set_category(&session)?;
        let [inputs, outputs] = lists(&Ports::now());
        Ok(match direction {
            Direction::Input => inputs,
            Direction::Output => outputs,
        })
    })
}

/// The session's available inputs and its route.
struct Ports {
    available: Vec<Port>,
    inputs: Vec<Port>,
    outputs: Vec<Port>,
}

impl Ports {
    fn now() -> Self {
        // SAFETY: the shared session is thread-safe.
        let session = unsafe { AVAudioSession::sharedInstance() };
        // SAFETY: as above.
        let (route, available) = unsafe { (session.currentRoute(), session.availableInputs()) };
        let ports = |ports: Retained<NSArray<AVAudioSessionPortDescription>>| {
            ports.iter().map(|p| port(&p)).collect()
        };
        // SAFETY: a route description is immutable.
        let (inputs, outputs) = unsafe { (route.inputs(), route.outputs()) };
        Self {
            available: available.map(ports).unwrap_or_default(),
            inputs: ports(inputs),
            outputs: ports(outputs),
        }
    }

    fn offered(&self) -> Vec<Device> {
        ios_ports::outputs(&self.available, &self.outputs, has_receiver())
    }
}

/// The inputs and the outputs a user can choose.
fn lists(ports: &Ports) -> [Vec<Device>; 2] {
    let inputs = ports.available.iter().map(|port| Device {
        uid: port.uid.clone(),
        name: port.label(),
        default: ports.inputs.iter().any(|used| used.uid == port.uid),
        playback: crate::Playback::Unknown,
    });
    [inputs.collect(), ports.offered()]
}

fn port(port: &AVAudioSessionPortDescription) -> Port {
    // SAFETY: a port description is immutable.
    let (kind, uid, name) = unsafe { (port.portType(), port.UID(), port.portName()) };
    Port {
        kind: kind_of(&kind),
        uid: uid.to_string(),
        name: name.to_string(),
    }
}

fn kind_of(kind: &AVAudioSessionPort) -> Kind {
    // SAFETY: AVFAudio declares each name.
    let names = unsafe {
        [
            (AVAudioSessionPortBuiltInSpeaker, Kind::Speaker),
            (AVAudioSessionPortBuiltInReceiver, Kind::Receiver),
            (AVAudioSessionPortBuiltInMic, Kind::Mic),
            (AVAudioSessionPortHeadphones, Kind::Wired),
            (AVAudioSessionPortHeadsetMic, Kind::Wired),
            (AVAudioSessionPortBluetoothHFP, Kind::Bluetooth),
            (AVAudioSessionPortBluetoothA2DP, Kind::Bluetooth),
            (AVAudioSessionPortBluetoothLE, Kind::Bluetooth),
            (AVAudioSessionPortUSBAudio, Kind::Usb),
            (AVAudioSessionPortCarAudio, Kind::Car),
        ]
    };
    let found = names
        .into_iter()
        .find(|(name, _)| name.is_some_and(|name| name == kind));
    found.map_or(Kind::Other, |(_, found)| found)
}

/// Whether this is an iPhone, the one device with a receiver. The
/// simulator reports the Mac's machine and names the model it runs apart.
fn has_receiver() -> bool {
    static IPHONE: OnceLock<bool> = OnceLock::new();
    *IPHONE.get_or_init(|| {
        let model = std::env::var("SIMULATOR_MODEL_IDENTIFIER")
            .ok()
            .or_else(|| {
                // SAFETY: utsname is plain data, which uname fills.
                let mut name: libc::utsname = unsafe { mem::zeroed() };
                // SAFETY: `name` outlives the call.
                if unsafe { libc::uname(&mut name) } != 0 {
                    return None;
                }
                // SAFETY: uname ends each field with a NUL.
                let machine = unsafe { CStr::from_ptr(name.machine.as_ptr()) };
                Some(machine.to_string_lossy().into_owned())
            });
        model.is_some_and(|model| model.starts_with("iPhone"))
    })
}

/// Starts the follower on the app's audio session. Never fails.
pub(crate) fn start(
    control: &Arc<Control>,
    shared: &Arc<Shared>,
    emit: Emit,
) -> Result<impl Backend + use<>, DeviceError> {
    observe_interruptions();
    Ok(Follower::new(control, shared, emit))
}

/// Owns the running unit on the Duplex's thread, so session calls, which may
/// block, never hold up the audio thread or the owner.
struct Follower {
    control: Arc<Control>,
    shared: Arc<Shared>,
    unit: Option<Unit>,
    /// Held while the follower has a unit, and across its rebuilds.
    turn: Option<Turn>,
    /// The follower activated the session, and deactivates it before it
    /// gives up the Turn, so it never deactivates under another's unit.
    active: bool,
    report: ReportState<[Vec<Device>; 2]>,
    permission: Permission,
    /// A unit ran while the user had not allowed the microphone.
    unallowed: bool,
    /// The interruption the follower last saw.
    held: bool,
    /// Whether `unit` was built with echo cancellation. VPIO takes its
    /// bypass before it initializes, so a change builds a new unit.
    cancel_echo: bool,
    /// The output `unit` opened on in mono, as the output has one channel
    /// or VPIO refused two.
    mono_on: Option<String>,
}

impl Backend for Follower {
    fn follow(&mut self, choice: Choice, chosen: bool) -> Wait {
        let open = |shared: &Arc<Shared>| open(shared, choice.cancel_echo);
        autoreleasepool(|_| self.step(&choice, chosen, permission(), &INTERRUPTED, open));
        let poll = Instant::now() + POLL;
        let at = self
            .unit
            .as_ref()
            .map_or(poll, |unit| unit.stalls_at(STALL).min(poll));
        // The session reports nothing the follower waits on.
        Wait {
            at: Some(at),
            change: None,
        }
    }
}

impl Follower {
    fn new(control: &Arc<Control>, shared: &Arc<Shared>, emit: Emit) -> Self {
        Self {
            control: Arc::clone(control),
            shared: Arc::clone(shared),
            unit: None,
            turn: None,
            active: false,
            report: ReportState::new(emit),
            permission: Permission::default(),
            unallowed: false,
            held: false,
            cancel_echo: true,
            mono_on: None,
        }
    }

    /// Keeps a unit running on the route the Choice asks for (a new one if
    /// there is none, its periods stopped, or the Choice turned echo
    /// cancellation on or off), then reads and reports the
    /// lists if they changed, so audio starts before `Devices` is sent.
    /// `allowed` is the user's answer to the microphone prompt, if any;
    /// `interrupted` is set while an interruption holds the audio, and
    /// cleared once audio runs again, also when no end was announced.
    fn step(
        &mut self,
        choice: &Choice,
        chosen: bool,
        allowed: Option<bool>,
        interrupted: &AtomicBool,
        open: impl FnOnce(&Arc<Shared>) -> Result<Unit, DeviceError>,
    ) {
        let held = interrupted.load(SeqCst);
        // Unverified: iOS stops the unit for an interruption and voids it
        // in a media services reset; either way its periods stop.
        let stalled = |unit: &Unit| unit.stalls_at(STALL) <= Instant::now();
        if (held && !self.held) || self.unit.as_ref().is_some_and(stalled) {
            self.unit = None;
        }
        self.held = held;
        // Unverified: a unit that started before the user allowed the
        // microphone may hear silence until it is built again.
        if allowed == Some(true) && mem::take(&mut self.unallowed) {
            self.unit = None;
        }
        if self.cancel_echo != choice.cancel_echo {
            self.unit = None;
        }
        let now = || route(allowed).map_or(String::new(), |(_, output)| output.uid);
        if (self.mono_on.as_ref()).is_some_and(|on| outgrown(on, &now(), channels())) {
            self.unit = None;
        }
        let opened = self.unit.is_none();
        let result = if opened {
            if self.turn.is_none() {
                self.turn = Turn::take(|| self.control.stopped());
            }
            if self.turn.is_none() {
                return;
            }
            self.start(choice, open)
        } else {
            steer(choice)
        };
        let result = result.and_then(|()| route(allowed));
        if let Ok((_, output)) = &result {
            let one = channels() < 2;
            self.shared.plays_on(output.playback);
            self.shared.has_one_channel(one);
            if opened {
                let mono = (self.unit.as_ref()).is_some_and(|u| u.channels() == Channels::Mono);
                self.mono_on = mono.then(|| output.uid.clone());
            }
        }
        if result.is_err() {
            self.unit = None;
        }
        // Read while the session is active: an inactive one has no input.
        let lists = lists(&Ports::now());
        if self.unit.is_none() {
            self.give_up();
        }
        self.report
            .emit_devices(lists, |[inputs, outputs]| (inputs.clone(), outputs.clone()));
        match result {
            Ok(route) => {
                // Audio runs, so the system has let go. An interruption that
                // began during this look holds: the next look must say why
                // its unit stopped.
                if held {
                    interrupted.store(false, SeqCst);
                }
                self.held = false;
                self.report.clear_failed();
                self.report.emit_switched(route, opened || chosen);
                self.unallowed |= allowed != Some(true);
                if let Some(event) = self.permission.report(allowed, chosen) {
                    self.report.emit(event);
                }
            }
            Err(error) => {
                // The interruption, not the start it made fail, is why.
                let error = if held {
                    DeviceError::Interrupted
                } else {
                    error
                };
                self.report.clear_route();
                self.report.emit_failed(error, chosen);
            }
        }
    }

    /// Sets the session up and starts a unit on it. The caller holds the
    /// Turn.
    fn start(
        &mut self,
        choice: &Choice,
        open: impl FnOnce(&Arc<Shared>) -> Result<Unit, DeviceError>,
    ) -> Result<(), DeviceError> {
        activate()?;
        self.active = true;
        steer(choice)?;
        // The session calls block, and a drop may come during them.
        if !self.control.stopped() {
            self.unit = Some(open(&self.shared)?);
            self.cancel_echo = choice.cancel_echo;
        }
        Ok(())
    }

    /// Called once the unit is gone.
    fn give_up(&mut self) {
        if mem::take(&mut self.active) {
            autoreleasepool(|_| deactivate());
        }
        self.turn = None;
    }
}

impl Drop for Follower {
    fn drop(&mut self) {
        self.unit = None;
        self.give_up();
    }
}

fn set_category(session: &AVAudioSession) -> Result<(), DeviceError> {
    // SAFETY: iOS has had both constants since iOS 6.
    let (category, mode) = unsafe {
        (
            AVAudioSessionCategoryPlayAndRecord.expect("iOS has PlayAndRecord"),
            AVAudioSessionModeVoiceChat.expect("iOS has VoiceChat"),
        )
    };
    let options = if RECEIVER.load(SeqCst) {
        OPTIONS.difference(AVAudioSessionCategoryOptions::DefaultToSpeaker)
    } else {
        OPTIONS
    };
    // Apple's headers: voice chat mode without VPIO loads no echo
    // cancellation, and VPIO is tuned for it.
    // SAFETY: the shared session is thread-safe.
    unsafe { session.setCategory_mode_options_error(category, mode, options) }
        .map_err(session_error("setCategory"))
}

/// The user's answer to the microphone prompt; `None` until they answer.
fn permission() -> Option<bool> {
    // SAFETY: the shared session is thread-safe.
    let session = unsafe { AVAudioSession::sharedInstance() };
    // AVAudioApplication answers the same from iOS 17, but this crate's
    // iOS features leave it out.
    #[allow(deprecated)]
    // SAFETY: as above.
    match unsafe { session.recordPermission() } {
        AVAudioSessionRecordPermission::Granted => Some(true),
        AVAudioSessionRecordPermission::Denied => Some(false),
        _ => None,
    }
}

/// Sets the session up for a call and activates it.
fn activate() -> Result<(), DeviceError> {
    // SAFETY: the shared session is thread-safe.
    let session = unsafe { AVAudioSession::sharedInstance() };
    set_category(&session)?;
    // Preferences only: the unit's 48 kHz format holds whatever the
    // hardware runs, so a refusal is ignored.
    // SAFETY: as above.
    unsafe {
        let _ = session.setPreferredSampleRate_error(f64::from(SAMPLE_RATE));
        let _ = session.setPreferredIOBufferDuration_error(IO_BUFFER);
    }
    // SAFETY: as above.
    unsafe { session.setActive_error(true) }.map_err(session_error("setActive"))
}

fn deactivate() {
    // SAFETY: the shared session is thread-safe.
    let session = unsafe { AVAudioSession::sharedInstance() };
    // The option lets other apps' audio resume.
    // SAFETY: as above.
    let _ = unsafe {
        session.setActive_withOptions_error(
            false,
            AVAudioSessionSetActiveOptions::NotifyOthersOnDeactivation,
        )
    };
}

/// The user chose the receiver, so the category leaves DefaultToSpeaker
/// out. The session is the process's, and so is this.
static RECEIVER: AtomicBool = AtomicBool::new(false);
/// The follower overrode the output to the speaker. iOS ends an override at
/// the next route change, so the follower sets it again while the user
/// wants the speaker.
static SPEAKER: AtomicBool = AtomicBool::new(false);

/// Steers the session's route to the Choice, as far as `ios_ports::steer`
/// says iOS lets an app.
fn steer(choice: &Choice) -> Result<(), DeviceError> {
    // SAFETY: the shared session is thread-safe.
    let session = unsafe { AVAudioSession::sharedInstance() };
    let ports = Ports::now();
    let steer = ios_ports::steer(choice, &ports.available, &ports.offered());
    if RECEIVER.swap(steer.receiver, SeqCst) != steer.receiver {
        if let Err(error) = set_category(&session) {
            RECEIVER.store(!steer.receiver, SeqCst);
            return Err(error);
        }
        // The new category changes the route, which ends an override.
        SPEAKER.store(false, SeqCst);
    }
    let on_speaker = ports
        .outputs
        .first()
        .is_some_and(|port| port.kind == Kind::Speaker);
    let port = if steer.speaker && !on_speaker {
        SPEAKER.store(true, SeqCst);
        Some(AVAudioSessionPortOverride::Speaker)
    } else if !steer.speaker && SPEAKER.swap(false, SeqCst) {
        Some(AVAudioSessionPortOverride::None)
    } else {
        None
    };
    if let Some(port) = port {
        // SAFETY: as above.
        unsafe { session.overrideOutputAudioPort_error(port) }
            .map_err(session_error("overrideOutputAudioPort"))?;
    }
    prefer(&session, steer.input.as_deref())
}

/// Points the session's preferred input at the port with `uid`, or at none.
fn prefer(session: &AVAudioSession, uid: Option<&str>) -> Result<(), DeviceError> {
    // SAFETY: the shared session is thread-safe.
    let available = unsafe { session.availableInputs() };
    let available = available.as_deref().map(NSArray::to_vec);
    let uid_of = |port: &AVAudioSessionPortDescription| {
        // SAFETY: a port description is immutable.
        unsafe { port.UID() }.to_string()
    };
    let wanted = uid.and_then(|wanted| {
        let ports = available.as_deref().unwrap_or_default();
        ports.iter().find(|port| uid_of(port) == wanted).cloned()
    });
    // SAFETY: as above.
    let current = unsafe { session.preferredInput() };
    if wanted.as_deref().map(uid_of) == current.as_deref().map(uid_of) {
        return Ok(());
    }
    // SAFETY: as above, and the port came from this session.
    unsafe { session.setPreferredInput_error(wanted.as_deref()) }
        .map_err(session_error("setPreferredInput"))
}

/// The input and the output the session's route uses now, as the lists
/// name them. `allowed` is the user's answer to the microphone prompt, if
/// any.
fn route(allowed: Option<bool>) -> Result<(Device, Device), DeviceError> {
    let ports = Ports::now();
    let input = ports.inputs.first().map(|port| Device {
        uid: port.uid.clone(),
        name: port.label(),
        default: true,
        playback: crate::Playback::Unknown,
    });
    let output = ports.outputs.first();
    let output = output.map(|port| ios_ports::routed_output(port, &ports.available));
    routed(input, output, allowed)
}

/// The route's ports, or the side that has none. A user who denies the
/// microphone may get a route without input (Unverified), and the speaker
/// plays on there.
fn routed(
    input: Option<Device>,
    output: Option<Device>,
    allowed: Option<bool>,
) -> Result<(Device, Device), DeviceError> {
    let input = match input {
        Some(input) => input,
        None if allowed == Some(false) => Device {
            uid: String::new(),
            name: DeviceName::Given(String::new()),
            default: true,
            playback: crate::Playback::Unknown,
        },
        None => return Err(DeviceError::NoDevice(Direction::Input)),
    };
    let output = output.ok_or(DeviceError::NoDevice(Direction::Output))?;
    Ok((input, output))
}

/// The channels the route plays: one where a Bluetooth headset is in a call.
fn channels() -> isize {
    // SAFETY: the shared session is thread-safe.
    autoreleasepool(|_| unsafe { AVAudioSession::sharedInstance().outputNumberOfChannels() })
}

/// Whether a unit that opened in mono on the output `on` needs a new one,
/// which can play stereo `now`. Only another output counts: one whose count
/// changes as a unit starts would have it built over and over.
fn outgrown(on: &str, now: &str, channels: isize) -> bool {
    channels >= 2 && !now.is_empty() && now != on
}

/// A unit on the session's route.
fn open(shared: &Arc<Shared>, cancel_echo: bool) -> Result<Unit, DeviceError> {
    let wanted = match channels() {
        2.. => Channels::Stereo,
        _ => Channels::Mono,
    };
    Unit::open(None, MIN_INPUT, cancel_echo, false, wanted, shared)
}

#[cfg(test)]
mod tests {
    use std::ptr::{self, NonNull};
    use std::slice;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Mutex, mpsc};
    use std::thread;

    use objc2_audio_toolbox::{
        AudioComponentDescription, AudioComponentFindNext, AudioComponentInstanceNew,
        kAudioUnitManufacturer_Apple, kAudioUnitSubType_VoiceProcessingIO, kAudioUnitType_Output,
    };

    use objc2::runtime::ProtocolObject;
    use objc2_foundation::NSDictionary;

    use super::*;
    use crate::turn::TESTS;
    use crate::{Boundary, DeviceEvent, lock, vpio};

    /// Posts the session's interruption notification of `kind`, as iOS
    /// does.
    fn post(kind: AVAudioSessionInterruptionType) {
        // SAFETY: AVFAudio declares both; iOS posts the type as an
        // NSNumber under the key.
        unsafe {
            let name = AVAudioSessionInterruptionNotification.unwrap();
            let key = AVAudioSessionInterruptionTypeKey.unwrap();
            let kind = NSNumber::numberWithUnsignedInteger(kind.0);
            let info: Retained<NSDictionary> =
                NSDictionary::dictionaryWithObject_forKey(&kind, ProtocolObject::from_ref(key));
            let session = AVAudioSession::sharedInstance();
            NSNotificationCenter::defaultCenter().postNotificationName_object_userInfo(
                name,
                Some(&session),
                Some(&info),
            );
        }
    }

    #[test]
    fn the_audio_is_held_from_the_interruption_that_began_to_the_one_that_ended() {
        let _turn = lock(&TESTS);
        observe_interruptions();
        INTERRUPTED.store(false, SeqCst);
        post(AVAudioSessionInterruptionType::Began);
        assert!(INTERRUPTED.load(SeqCst), "began");
        post(AVAudioSessionInterruptionType::Ended);
        assert!(!INTERRUPTED.load(SeqCst), "ended");
    }

    #[test]
    fn a_route_without_input_keeps_a_user_who_denied_the_microphone_hearing() {
        let port = |uid: &str| Device {
            uid: uid.into(),
            name: DeviceName::Given(uid.into()),
            default: true,
            playback: crate::Playback::Unknown,
        };
        let none = port("");
        let input = DeviceError::NoDevice(Direction::Input);
        let output = DeviceError::NoDevice(Direction::Output);
        let both = Ok((port("mic"), port("speaker")));
        for allowed in [Some(true), Some(false), None] {
            let routed = |i, o| routed(i, o, allowed);
            assert_eq!(routed(Some(port("mic")), Some(port("speaker"))), both);
            assert_eq!(routed(Some(port("mic")), None), Err(output));
        }
        assert_eq!(
            routed(None, Some(port("speaker")), Some(false)),
            Ok((none, port("speaker")))
        );
        for allowed in [Some(true), None] {
            assert_eq!(routed(None, Some(port("speaker")), allowed), Err(input));
        }
    }

    #[test]
    #[ignore = "needs audio hardware"]
    fn a_disposed_unit_frees_its_io() {
        let _turn = lock(&TESTS);
        // A VPIO made outside an active session made the next one's New
        // abort on a timeout in the simulator.
        activate().unwrap();
        let vpio = AudioComponentDescription {
            componentType: kAudioUnitType_Output,
            componentSubType: kAudioUnitSubType_VoiceProcessingIO,
            componentManufacturer: kAudioUnitManufacturer_Apple,
            componentFlags: 0,
            componentFlagsMask: 0,
        };
        // SAFETY: `vpio` outlives the call.
        let component = unsafe { AudioComponentFindNext(ptr::null_mut(), NonNull::from(&vpio)) };
        let mut unit = ptr::null_mut();
        // SAFETY: `component` came from FindNext, and `unit` outlives the call.
        let status = unsafe { AudioComponentInstanceNew(component, NonNull::from(&mut unit)) };
        assert_eq!(status, 0);
        let shared = Arc::new(Shared::new(Boundary::default(), |_| {}));
        drop(vpio::tests::idle(unit, &shared));
        // The session stays active: deactivated right after this dispose,
        // it made a later test's New abort on an RPC timeout in the
        // simulator, in 3 full runs of 3.
        assert_eq!(Arc::strong_count(&shared), 1, "io leaked");
    }

    /// A unit on the session's route, with echo cancellation.
    fn open(shared: &Arc<Shared>) -> Result<Unit, DeviceError> {
        super::open(shared, true)
    }

    fn fake(shared: &Arc<Shared>) -> Result<Unit, DeviceError> {
        Ok(vpio::tests::fake(shared))
    }

    fn fails(_: &Arc<Shared>) -> Result<Unit, DeviceError> {
        Err(DeviceError::NoVoiceProcessing)
    }

    type Events = Arc<Mutex<Vec<DeviceEvent>>>;

    /// No interruption.
    static FREE: AtomicBool = AtomicBool::new(false);

    /// A follower to drive by hand, whose events land in the list, which
    /// stops as a dropped Duplex does when an event matches `stop_on`, and
    /// its callback's calls.
    fn follower(stop_on: fn(&DeviceEvent) -> bool) -> (Follower, Events, Arc<AtomicUsize>) {
        let control = Arc::new(Control::new(Choice::default()));
        let events = Events::default();
        let (seen, stopper) = (Arc::clone(&events), Arc::clone(&control));
        let calls = Arc::new(AtomicUsize::new(0));
        let called = Arc::clone(&calls);
        let shared = Arc::new(Shared::new(Boundary::default(), move |_| {
            called.fetch_add(1, SeqCst);
        }));
        let emit = control.reporter(move |event| {
            if stop_on(&event) {
                stopper.stop();
            }
            lock(&seen).push(event);
        });
        (Follower::new(&control, &shared, emit), events, calls)
    }

    fn taken(events: &Events) -> Vec<DeviceEvent> {
        mem::take(&mut *lock(events))
    }

    /// The events other than the lists, which follow the simulator's route.
    fn reported(events: &Events) -> Vec<DeviceEvent> {
        let mut events = taken(events);
        events.retain(|event| !matches!(event, DeviceEvent::Devices { .. }));
        events
    }

    fn switches(events: &Events) -> usize {
        let events = reported(events);
        assert!(
            !events.iter().any(|e| matches!(e, DeviceEvent::Failed(_))),
            "{events:?}"
        );
        events.len()
    }

    /// Waits up to a second for the callback to run.
    fn runs(calls: &AtomicUsize) -> bool {
        let (before, end) = (calls.load(SeqCst), Instant::now() + Duration::from_secs(1));
        while calls.load(SeqCst) == before && Instant::now() < end {
            thread::sleep(Duration::from_millis(5));
        }
        calls.load(SeqCst) > before
    }

    #[test]
    #[ignore = "needs audio hardware and microphone access"]
    fn a_unit_whose_periods_stop_is_built_again() {
        let _turn = lock(&TESTS);
        let (mut follower, events, calls) = follower(|_| false);
        follower.step(&Choice::default(), true, Some(true), &FREE, open);
        assert_eq!(switches(&events), 1);
        assert!(runs(&calls), "no callback");
        let unit = follower.unit.as_ref().unwrap();
        assert_eq!(vpio::tests::halt(unit), 0);
        let stalls = unit.stalls_at(STALL);
        assert!(
            stalls <= Instant::now() + STALL,
            "{:?}",
            stalls - Instant::now()
        );
        thread::sleep(stalls.saturating_duration_since(Instant::now()));
        assert!(!runs(&calls), "the stopped unit ran");
        follower.step(&Choice::default(), false, Some(true), &FREE, open);
        assert_eq!(switches(&events), 1, "no new unit");
        assert!(runs(&calls), "no callback after the new unit");
    }

    #[test]
    fn a_mono_unit_is_built_again_on_another_output_with_two_channels_alone() {
        for (now, channels, new) in [
            ("headset", 2, false),
            ("speaker", 1, false),
            ("", 2, false),
            ("speaker", 2, true),
        ] {
            assert_eq!(outgrown("headset", now, channels), new, "{now} {channels}");
        }
    }

    #[test]
    fn a_follower_whose_duplex_dropped_leaves_the_turn_and_the_session() {
        let _turn = lock(&TESTS);
        // Held here, so a follower that went on to the session would wait.
        let _held = Turn::take(|| false);
        let (mut follower, events, _) = follower(|_| false);
        follower.control.stop();
        let (done, ended) = mpsc::channel();
        thread::spawn(move || {
            follower.step(
                &Choice::default(),
                true,
                Some(true),
                &FREE,
                |_| unreachable!(),
            );
            let _ = done.send(follower.active);
        });
        let ended = ended.recv_timeout(Duration::from_secs(1));
        assert_eq!(ended, Ok(false), "the follower waited for the Turn");
        assert_eq!(taken(&events), []);
    }

    #[test]
    #[ignore = "needs audio hardware"]
    fn a_failure_drops_the_unit_gives_up_the_turn_and_session_and_is_reported_once() {
        let _turn = lock(&TESTS);
        let (mut follower, events, _) = follower(|_| false);
        let choice = Choice::default();
        let failed = DeviceEvent::Failed(DeviceError::NoVoiceProcessing);
        follower.step(&choice, true, Some(true), &FREE, fails);
        assert_eq!(reported(&events), slice::from_ref(&failed));
        assert!(follower.unit.is_none());
        assert!(follower.turn.is_none(), "no unit, but the turn kept");
        assert!(!follower.active, "no unit, but the session kept");
        follower.step(&choice, false, Some(true), &FREE, fails);
        assert_eq!(reported(&events), [], "the same failure again");
        follower.step(&choice, true, Some(true), &FREE, fails);
        assert_eq!(reported(&events), [failed], "a choice that fails");
        follower.step(&choice, false, Some(true), &FREE, fake);
        assert_eq!(switches(&events), 1);
        assert!(follower.turn.is_some() && follower.active);
    }

    #[test]
    #[ignore = "needs audio hardware"]
    fn an_interruption_drops_the_unit_and_says_why_until_audio_runs_again() {
        let _turn = lock(&TESTS);
        let (mut follower, events, _) = follower(|_| false);
        let choice = Choice::default();
        let held = AtomicBool::new(false);
        let opens = AtomicUsize::new(0);
        let open = |shared: &Arc<Shared>| {
            opens.fetch_add(1, SeqCst);
            fake(shared)
        };
        follower.step(&choice, true, Some(true), &held, open);
        assert_eq!(switches(&events), 1);
        held.store(true, SeqCst);
        follower.step(&choice, false, Some(true), &held, fails);
        let interrupted = DeviceEvent::Failed(DeviceError::Interrupted);
        assert_eq!(reported(&events), slice::from_ref(&interrupted));
        assert!(follower.unit.is_none(), "the stopped unit kept");
        follower.step(&choice, false, Some(true), &held, fails);
        assert_eq!(reported(&events), [], "the same reason again");
        held.store(false, SeqCst);
        follower.step(&choice, false, Some(true), &held, fails);
        let failed = DeviceEvent::Failed(DeviceError::NoVoiceProcessing);
        assert_eq!(reported(&events), [failed], "after the end, its own reason");
        held.store(true, SeqCst);
        follower.step(&choice, false, Some(true), &held, open);
        assert_eq!(switches(&events), 1, "audio runs again");
        assert!(!held.load(SeqCst), "running audio ends the interruption");
        assert_eq!(opens.load(SeqCst), 2);
        follower.unit = None;
        follower.step(&choice, false, Some(true), &held, |shared| {
            held.store(true, SeqCst);
            fake(shared)
        });
        assert!(held.load(SeqCst), "one that began during the look is lost");
    }

    #[test]
    #[ignore = "needs audio hardware"]
    fn a_user_who_allows_the_microphone_later_gets_a_new_unit() {
        let _turn = lock(&TESTS);
        let (mut follower, events, _) = follower(|_| false);
        let choice = Choice::default();
        let opens = AtomicUsize::new(0);
        let open = |shared: &Arc<Shared>| {
            opens.fetch_add(1, SeqCst);
            fake(shared)
        };
        follower.step(&choice, true, Some(false), &FREE, open);
        let mic = |allowed| DeviceEvent::Microphone { allowed };
        assert_eq!(reported(&events).last(), Some(&mic(false)));
        follower.step(&choice, false, Some(false), &FREE, open);
        assert_eq!(opens.load(SeqCst), 1, "a unit built again while denied");
        follower.step(&choice, false, Some(true), &FREE, open);
        assert_eq!(opens.load(SeqCst), 2, "no new unit once allowed");
        assert_eq!(reported(&events).last(), Some(&mic(true)));
    }

    #[test]
    #[ignore = "needs audio hardware"]
    fn a_choice_that_turns_echo_cancellation_off_gets_a_new_unit() {
        let _turn = lock(&TESTS);
        let (mut follower, events, _) = follower(|_| false);
        let opens = AtomicUsize::new(0);
        let open = |shared: &Arc<Shared>| {
            opens.fetch_add(1, SeqCst);
            fake(shared)
        };
        follower.step(&Choice::default(), true, Some(true), &FREE, open);
        let off = Choice {
            cancel_echo: false,
            ..Choice::default()
        };
        follower.step(&off, true, Some(true), &FREE, open);
        assert_eq!(
            opens.load(SeqCst),
            2,
            "echo cancellation off opens a new unit"
        );
        follower.step(&off, false, Some(true), &FREE, open);
        assert_eq!(opens.load(SeqCst), 2, "the same choice keeps the unit");
        assert_eq!(switches(&events), 2);
    }

    #[test]
    #[ignore = "needs audio hardware"]
    fn no_event_starts_once_the_duplex_drops() {
        let _turn = lock(&TESTS);
        let in_devices = |event: &DeviceEvent| matches!(event, DeviceEvent::Devices { .. });
        let (mut dropped_in_lists, events, _) = follower(in_devices);
        dropped_in_lists.step(&Choice::default(), true, Some(true), &FREE, fake);
        let seen = taken(&events);
        assert!(
            matches!(seen[..], [DeviceEvent::Devices { .. }]),
            "dropped in on_event: {seen:?}"
        );
        drop(dropped_in_lists);
        type Open = fn(&Arc<Shared>) -> Result<Unit, DeviceError>;
        for open in [fake as Open, fails] {
            let (mut dropped_in_open, events, _) = follower(|_| false);
            let control = Arc::clone(&dropped_in_open.control);
            dropped_in_open.step(&Choice::default(), true, Some(true), &FREE, |shared| {
                control.stop();
                open(shared)
            });
            assert_eq!(taken(&events), [], "dropped during the open");
        }
    }

    #[test]
    #[ignore = "needs audio hardware"]
    fn a_duplex_opens_its_unit_once_another_has_none() {
        let _turn = lock(&TESTS);
        let (mut first, _, _) = follower(|_| false);
        first.step(&Choice::default(), true, Some(true), &FREE, fake);
        let (mut second, _, _) = follower(|_| false);
        let (opened, open) = mpsc::channel();
        let waiter = thread::spawn(move || {
            second.step(&Choice::default(), true, Some(true), &FREE, |shared| {
                let _ = opened.send(());
                fake(shared)
            });
            second
        });
        let early = open.recv_timeout(Duration::from_millis(200));
        assert_eq!(
            early,
            Err(mpsc::RecvTimeoutError::Timeout),
            "two units at once"
        );
        drop(first);
        assert_eq!(open.recv_timeout(Duration::from_secs(1)), Ok(()));
        drop(waiter.join().unwrap());
    }

    #[test]
    #[ignore = "needs audio hardware"]
    fn a_drop_wakes_a_duplex_that_waits_for_its_turn() {
        let _turn = lock(&TESTS);
        let (mut first, _, _) = follower(|_| false);
        first.step(&Choice::default(), true, Some(true), &FREE, fake);
        let (mut second, _, _) = follower(|_| false);
        let control = Arc::clone(&second.control);
        let (done, ended) = mpsc::channel();
        thread::spawn(move || {
            second.step(
                &Choice::default(),
                true,
                Some(true),
                &FREE,
                |_| unreachable!(),
            );
            let _ = done.send(second.turn.is_none() && !second.active);
        });
        thread::sleep(Duration::from_millis(50));
        control.stop();
        assert_eq!(ended.recv_timeout(Duration::from_secs(1)), Ok(true));
    }
}
