#![warn(clippy::undocumented_unsafe_blocks)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use std::{iter, slice};

use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{
    CloseHandle, E_ACCESSDENIED, HANDLE, PROPERTYKEY, WAIT_FAILED, WAIT_OBJECT_0,
};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    AUDCLNT_STREAMOPTIONS, AUDCLNT_STREAMOPTIONS_NONE, AUDCLNT_STREAMOPTIONS_RAW,
    AUDIO_DUCKING_OPTIONS_DO_NOT_DUCK_OTHER_STREAMS, AudioCategory_Other, AudioClientProperties,
    DEVICE_STATE, DEVICE_STATE_ACTIVE, EDataFlow, ERole, EndpointFormFactor, Handset, Headphones,
    Headset, IAudioCaptureClient, IAudioClient2, IAudioClientDuckingControl, IAudioRenderClient,
    IMMDevice, IMMDeviceEnumerator, IMMNotificationClient, IMMNotificationClient_Impl,
    MMDeviceEnumerator, PKEY_AudioEndpoint_FormFactor, WAVEFORMATEX, eCapture, eCommunications,
    eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, STGM_READ,
};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW, INFINITE,
    SetEvent, WaitForMultipleObjects,
};
use windows::core::{BSTR, HSTRING, PCWSTR, w};
use windows_core::implement;

use crate::backlog::Backlog;
use crate::callback::{Channels, Echo, Feed, Shared};
use crate::control::{Backend, Control, Emit};
use crate::follow::{Follower, Plan, Platform, RETRY};
use crate::{Choice, Device, DeviceError, DeviceName, Direction, Playback, SAMPLE_RATE};

/// 48 kHz f32. Shared mode converts to and from the device's mix format.
const fn format(channels: Channels) -> WAVEFORMATEX {
    let block = 4 * channels as u16;
    WAVEFORMATEX {
        wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
        nChannels: channels as u16,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * block as u32,
        nBlockAlign: block,
        wBitsPerSample: 32,
        cbSize: 0,
    }
}

/// The microphone's format.
const MONO: WAVEFORMATEX = format(Channels::Mono);

/// In 100 ns units. The microphone is read on speaker events only, so its
/// buffer must outlast a late one.
const MIC_BUFFER: i64 = 1_000_000;

/// A speaker event later than this means the device stopped.
const STALL_MS: u32 = 1000;

fn at(step: &'static str) -> impl FnOnce(windows::core::Error) -> DeviceError {
    move |error| DeviceError::Os {
        step,
        status: error.code().0,
    }
}

/// The microphone is chosen apart from the output.
pub const OUTPUT_CARRIES_MIC: bool = false;
pub const OUTPUTS_WITHOUT_INPUT: &[&str] = &[];

/// The devices that can serve `direction`. The default is the default
/// communications device, which a Duplex follows.
pub fn devices(direction: Direction) -> Result<Vec<Device>, DeviceError> {
    // On a thread of its own, so the caller's COM apartment stays as it was.
    let listed = thread::scope(|scope| {
        let reading = scope.spawn(|| {
            let _com = Com::init()?;
            Ok(Look::read(&enumerator()?)?.list(direction))
        });
        reading.join()
    });
    listed.unwrap_or(Err(DeviceError::Os {
        step: "devices thread",
        status: -1,
    }))
}

/// Starts the follower on WASAPI. Fails only if Windows will not list
/// devices or report their changes.
pub(crate) fn start(
    control: &Arc<Control>,
    shared: &Arc<Shared>,
    emit: Emit,
) -> Result<impl Backend + use<>, DeviceError> {
    let com = Com::init()?;
    let wasapi = Wasapi {
        devices: Devices::new(control)?,
        control: Arc::clone(control),
        _com: com,
    };
    Ok(Follower::new(wasapi, control, shared, emit))
}

/// The follower's WASAPI side, on the Duplex's thread.
struct Wasapi {
    devices: Devices,
    control: Arc<Control>,
    /// Declared last, so it drops after every COM object of the thread.
    _com: Com,
}

impl Platform for Wasapi {
    type Look = Look;
    type Pick = Device;
    type Unit = Unit;
    const POLL: Option<Duration> = None;

    fn look(&self) -> Result<Look, DeviceError> {
        Look::read(&self.devices.enumerator)
    }

    fn list(look: &Look, direction: Direction) -> Vec<Device> {
        look.list(direction)
    }

    fn device(device: Device) -> Device {
        device
    }

    fn plan(
        look: &Look,
        choice: &Choice,
        unit: Option<&Unit>,
    ) -> Result<Plan<Device>, DeviceError> {
        let working = unit.filter(|unit| !unit.broken.load(Relaxed));
        look.plan(
            choice,
            working.map(|unit| (unit.input.as_deref(), &*unit.output)),
        )
    }

    fn open(
        &self,
        input: Option<Device>,
        output: Device,
        cancel_echo: bool,
        shared: &Arc<Shared>,
    ) -> Result<Unit, DeviceError> {
        let echo = match cancel_echo && input.is_some() {
            true => Echo::Software,
            false => Echo::Off { levels: false },
        };
        Unit::open(
            &self.devices.enumerator,
            input.map(|input| input.uid),
            output.uid,
            echo,
            shared,
            &self.control,
        )
    }

    /// Tries the microphone first, on a stream of its own.
    fn add_mic(
        &self,
        unit: &mut Option<Unit>,
        input: Device,
        output: Device,
        cancel_echo: bool,
        shared: &Arc<Shared>,
    ) -> Result<(), DeviceError> {
        drop(Mic::open(&self.devices.enumerator, &input.uid, 0, 0)?);
        *unit = None;
        *unit = Some(self.open(Some(input), output, cancel_echo, shared)?);
        Ok(())
    }

    /// Unverified: Windows refuses a microphone with E_ACCESSDENIED while
    /// its privacy settings keep it from the app.
    fn allowed(_: &Look, refused: Option<DeviceError>) -> Option<bool> {
        match refused {
            None => Some(true),
            Some(DeviceError::Os { status, .. }) if status == E_ACCESSDENIED.0 => Some(false),
            Some(_) => None,
        }
    }
}

/// An auto-reset Win32 event.
struct Event(HANDLE);

// SAFETY: an event handle may be used and closed from any thread.
unsafe impl Send for Event {}
// SAFETY: as for Send; SetEvent and waits on one handle may run at once.
unsafe impl Sync for Event {}

impl Event {
    fn new() -> Result<Self, DeviceError> {
        // SAFETY: no attributes and no name.
        let handle = unsafe { CreateEventW(None, false, false, None) };
        handle.map(Self).map_err(at("CreateEventW"))
    }

    fn set(&self) {
        // SAFETY: the handle lives until drop. SetEvent fails only for a
        // bad handle.
        let _ = unsafe { SetEvent(self.0) };
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: the handle is ours, and nothing uses it after this.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Undoes this thread's CoInitializeEx on drop.
struct Com;

impl Com {
    fn init() -> Result<Self, DeviceError> {
        // SAFETY: the caller's thread is one of ours, and Com drops on it.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .map_err(at("CoInitializeEx"))?;
        Ok(Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: pairs the CoInitializeEx in `init`; the caller declared
        // every COM object of the thread after Com, so it has dropped.
        unsafe { CoUninitialize() };
    }
}

/// The thread's Pro Audio priority, until drop. Without it the thread runs
/// at normal priority, which still works.
struct Mmcss(Option<HANDLE>);

impl Mmcss {
    fn join() -> Self {
        let mut task = 0;
        // SAFETY: the name is a static string, and `task` outlives the call.
        let handle = unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task) };
        Self(handle.ok())
    }
}

impl Drop for Mmcss {
    fn drop(&mut self) {
        if let Some(handle) = self.0 {
            // SAFETY: the handle came from AvSetMmThreadCharacteristicsW on
            // this thread.
            let _ = unsafe { AvRevertMmThreadCharacteristics(handle) };
        }
    }
}

/// Waits for one of `handles` and returns its index, or None after `ms`.
fn wait(handles: &[HANDLE], ms: u32) -> windows::core::Result<Option<usize>> {
    // SAFETY: the caller's handles live through the call.
    let woke = unsafe { WaitForMultipleObjects(handles, false, ms) };
    if woke == WAIT_FAILED {
        return Err(windows::core::Error::from_thread());
    }
    let index = woke.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
    Ok((index < handles.len()).then_some(index))
}

fn enumerator() -> Result<IMMDeviceEnumerator, DeviceError> {
    // SAFETY: the caller initialized COM on this thread.
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
        .map_err(at("MMDeviceEnumerator"))
}

/// Wakes the follower when a device comes or goes or the default
/// communications device changes.
#[implement(IMMNotificationClient)]
struct Listener(Arc<Control>);

impl Listener {
    fn changed(&self) -> windows::core::Result<()> {
        self.0.set(|state| state.changed = true);
        Ok(())
    }
}

impl IMMNotificationClient_Impl for Listener_Impl {
    fn OnDefaultDeviceChanged(
        &self,
        _: EDataFlow,
        role: ERole,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        if role == eCommunications {
            self.changed()?;
        }
        Ok(())
    }

    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> windows::core::Result<()> {
        self.changed()
    }

    fn OnDeviceAdded(&self, _: &PCWSTR) -> windows::core::Result<()> {
        self.changed()
    }

    fn OnDeviceRemoved(&self, _: &PCWSTR) -> windows::core::Result<()> {
        self.changed()
    }

    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> windows::core::Result<()> {
        Ok(())
    }
}

/// The device enumerator with a Listener registered on it until drop.
struct Devices {
    enumerator: IMMDeviceEnumerator,
    listener: IMMNotificationClient,
}

impl Devices {
    fn new(control: &Arc<Control>) -> Result<Self, DeviceError> {
        let enumerator = enumerator()?;
        let listener: IMMNotificationClient = Listener(Arc::clone(control)).into();
        // SAFETY: both are live. The enumerator takes no reference to the
        // listener, so Devices holds one until it unregisters it.
        unsafe { enumerator.RegisterEndpointNotificationCallback(&listener) }
            .map_err(at("RegisterEndpointNotificationCallback"))?;
        Ok(Self {
            enumerator,
            listener,
        })
    }
}

impl Drop for Devices {
    fn drop(&mut self) {
        // SAFETY: the listener was registered on this enumerator.
        let _ = unsafe {
            self.enumerator
                .UnregisterEndpointNotificationCallback(&self.listener)
        };
    }
}

/// An active endpoint: a microphone or a speaker.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Endpoint {
    id: String,
    name: String,
    playback: Playback,
}

/// The active endpoints and the default communications devices at one
/// moment. Windows has an endpoint per direction, and its ID is the UID.
#[derive(Debug, Default)]
struct Look {
    inputs: Vec<Endpoint>,
    outputs: Vec<Endpoint>,
    input: Option<String>,
    output: Option<String>,
}

impl Look {
    fn read(enumerator: &IMMDeviceEnumerator) -> Result<Self, DeviceError> {
        let (inputs, input) = Self::side(enumerator, eCapture)?;
        let (outputs, output) = Self::side(enumerator, eRender)?;
        Ok(Self {
            inputs,
            outputs,
            input,
            output,
        })
    }

    fn side(
        enumerator: &IMMDeviceEnumerator,
        flow: EDataFlow,
    ) -> Result<(Vec<Endpoint>, Option<String>), DeviceError> {
        // SAFETY: COM is initialized on this thread, and the flow, state
        // and role are valid.
        unsafe {
            let all = enumerator
                .EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)
                .map_err(at("EnumAudioEndpoints"))?;
            let count = all.GetCount().map_err(at("endpoint count"))?;
            // An endpoint that goes while this runs fails a read and is
            // left out.
            let endpoints = (0..count)
                .filter_map(|i| {
                    let device = all.Item(i).ok()?;
                    Some(Endpoint {
                        id: id(&device)?,
                        name: name(&device)?,
                        playback: match flow == eRender {
                            true => playback(form_factor(&device)),
                            false => Playback::Unknown,
                        },
                    })
                })
                .collect();
            // Windows answers E_NOTFOUND when there is no default.
            let default = enumerator.GetDefaultAudioEndpoint(flow, eCommunications);
            Ok((endpoints, default.ok().and_then(|device| id(&device))))
        }
    }

    fn list(&self, direction: Direction) -> Vec<Device> {
        let (all, default) = match direction {
            Direction::Input => (&self.inputs, &self.input),
            Direction::Output => (&self.outputs, &self.output),
        };
        let device = |endpoint: &Endpoint| Device {
            uid: endpoint.id.clone(),
            name: DeviceName::Given(endpoint.name.clone()),
            default: default.as_ref() == Some(&endpoint.id),
            playback: endpoint.playback,
        };
        all.iter().map(device).collect()
    }

    /// `running` is the input UID, if any, and the output UID of working
    /// streams.
    fn plan(
        &self,
        choice: &Choice,
        running: Option<(Option<&str>, &str)>,
    ) -> Result<Plan<Device>, DeviceError> {
        let side = |uid: &Option<String>, direction| {
            let mut all = self.list(direction);
            let chosen = uid
                .as_ref()
                .and_then(|uid| all.iter().position(|device| device.uid == *uid));
            let at = chosen.or_else(|| all.iter().position(|device| device.default));
            at.map(|at| all.swap_remove(at))
        };
        let input = side(&choice.input, Direction::Input);
        let output = side(&choice.output, Direction::Output)
            .ok_or(DeviceError::NoDevice(Direction::Output))?;
        let mic = running.filter(|&(_, speaker)| speaker == output.uid);
        Ok(match (mic, input) {
            (Some((mic, _)), input) if mic == input.as_ref().map(|input| &*input.uid) => {
                Plan::Keep(input, output)
            }
            (Some((None, _)), Some(input)) => Plan::AddMic(input, output),
            (_, input) => Plan::Open(input, output),
        })
    }
}

/// # Safety
///
/// COM is initialized on this thread.
unsafe fn id(device: &IMMDevice) -> Option<String> {
    // SAFETY: the caller vouches for COM; the id is freed after the copy.
    unsafe {
        let id = device.GetId().ok()?;
        let text = id.to_string().ok();
        CoTaskMemFree(Some(id.0.cast()));
        text
    }
}

/// # Safety
///
/// COM is initialized on this thread.
unsafe fn name(device: &IMMDevice) -> Option<String> {
    // SAFETY: the caller vouches for COM, and the key outlives the call.
    unsafe {
        let store = device.OpenPropertyStore(STGM_READ).ok()?;
        let value = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
        BSTR::try_from(&value)
            .ok()
            .map(|name| name.display().to_string())
    }
}

/// The endpoint's form factor, if it has one.
///
/// # Safety
///
/// COM is initialized on this thread.
unsafe fn form_factor(device: &IMMDevice) -> Option<EndpointFormFactor> {
    // SAFETY: the caller vouches for COM, and the key outlives the call.
    unsafe {
        let form = device
            .OpenPropertyStore(STGM_READ)
            .and_then(|store| store.GetValue(&PKEY_AudioEndpoint_FormFactor));
        let form = u32::try_from(&form.ok()?).ok()?;
        Some(EndpointFormFactor(form as i32))
    }
}

/// Where an output of `form` plays. `Speakers` does not say: a laptop's
/// own speakers have that form, and so does the 3.5 mm jack that many
/// drivers serve with the same endpoint, headphones or speakers in it.
fn playback(form: Option<EndpointFormFactor>) -> Playback {
    match form {
        Some(form) if [Headphones, Headset, Handset].contains(&form) => Playback::Ear,
        _ => Playback::Unknown,
    }
}

/// Lets a test break a stream and count opens, which it cannot make
/// Windows do.
#[cfg(test)]
mod fault {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU32};

    use crate::DeviceError;

    pub(super) static SPEAKER: AtomicBool = AtomicBool::new(false);
    pub(super) static MIC: AtomicBool = AtomicBool::new(false);
    /// The speaker takes no stereo.
    pub(super) static MONO_ONLY: AtomicBool = AtomicBool::new(false);
    /// Why no microphone opens.
    pub(super) static MIC_OPEN: Mutex<Option<DeviceError>> = Mutex::new(None);
    pub(super) static OPENS: AtomicU32 = AtomicU32::new(0);
    /// Microphone reads that worked.
    pub(super) static READS: AtomicU32 = AtomicU32::new(0);

    pub(super) fn error() -> windows::core::Error {
        windows::Win32::Media::Audio::AUDCLNT_E_DEVICE_INVALIDATED.into()
    }
}

/// A speaker's stream, a microphone's if it has one, and the audio thread
/// that runs their periods, until drop. It holds the UID of each.
struct Unit {
    input: Option<String>,
    output: String,
    /// Set once the streams have stopped working and the follower should
    /// replace them.
    broken: Arc<AtomicBool>,
    stop: Arc<Event>,
    /// Returns `Streams` on exit so `Mic` and `Streams` teardown (`Stop` and
    /// COM release) runs on the follower/device thread, never inside a render
    /// period.
    thread: Option<JoinHandle<Streams>>,
}

impl Unit {
    fn open(
        enumerator: &IMMDeviceEnumerator,
        input: Option<String>,
        output: String,
        echo: Echo,
        shared: &Arc<Shared>,
        control: &Arc<Control>,
    ) -> Result<Self, DeviceError> {
        let streams = Streams::open(enumerator, input.as_deref(), &output, echo, shared)?;
        let stop = Arc::new(Event::new()?);
        let health = Health {
            opened: Instant::now(),
            broken: Arc::new(AtomicBool::new(false)),
            control: Arc::clone(control),
        };
        let broken = Arc::clone(&health.broken);
        let signal = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name("howl-audio".into())
            .spawn(move || streams.run(&signal, &health))
            .map_err(|error| DeviceError::Os {
                step: "audio thread",
                status: error.raw_os_error().unwrap_or(-1),
            })?;
        Ok(Self {
            input,
            output,
            broken,
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Unit {
    /// Takes at most one period. Drops `Streams` (and `Mic`) here on the
    /// follower/device thread where COM is initialized.
    fn drop(&mut self) {
        self.stop.set();
        if let Some(thread) = self.thread.take() {
            drop(thread.join());
        }
    }
}

/// How streams that stopped working tell the follower.
struct Health {
    opened: Instant,
    broken: Arc<AtomicBool>,
    control: Arc<Control>,
}

impl Health {
    /// Streams that fail at once would fail again, so a report waits until
    /// `RETRY` after the open: a device that fails at once is opened once a
    /// second.
    fn due(&self) -> Instant {
        self.opened + RETRY
    }

    fn report(&self) {
        self.broken.store(true, Relaxed);
        self.control.set(|state| state.changed = true);
    }
}

/// One speaker stream, whose events pace the Duplex, and its microphone, if
/// it has one.
struct Streams {
    speaker: IAudioClient2,
    render: IAudioRenderClient,
    /// The speaker signals it, so it is declared after the speaker's
    /// interfaces and closes once they are released.
    event: Event,
    /// The speaker buffer's length in frames.
    frames: u32,
    channels: Channels,
    /// Kept alive until `Unit::drop` tears it down on the device thread;
    /// never dropped inside `period()`.
    mic: Option<Mic>,
    mic_failed: bool,
    /// Its buffer holds one speaker buffer of microphone samples.
    feed: Feed,
}

// SAFETY: WASAPI's clients are free-threaded. The follower's thread opens
// the streams and hands them over; the audio thread alone touches them
// until it hands them back for the device thread to stop and release.
unsafe impl Send for Streams {}

impl Streams {
    /// In stereo, or in mono where the speaker takes no stereo, at whatever
    /// step it refuses it.
    fn open(
        enumerator: &IMMDeviceEnumerator,
        input: Option<&str>,
        output: &str,
        echo: Echo,
        shared: &Arc<Shared>,
    ) -> Result<Self, DeviceError> {
        #[cfg(test)]
        fault::OPENS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let open = |channels| Self::open_as(channels, enumerator, input, output, echo, shared);
        open(Channels::Stereo).or_else(|_| open(Channels::Mono))
    }

    fn open_as(
        channels: Channels,
        enumerator: &IMMDeviceEnumerator,
        input: Option<&str>,
        output: &str,
        echo: Echo,
        shared: &Arc<Shared>,
    ) -> Result<Self, DeviceError> {
        #[cfg(test)]
        if fault::MONO_ONLY.load(std::sync::atomic::Ordering::Relaxed)
            && channels == Channels::Stereo
        {
            return Err(at("Initialize")(fault::error()));
        }
        // SAFETY: COM is initialized on this thread, and the id outlives
        // the call.
        let speaker_device =
            unsafe { enumerator.GetDevice(&HSTRING::from(output)) }.map_err(at("speaker"))?;
        let event = Event::new()?;
        let speaker = client(
            &speaker_device,
            &format(channels),
            0,
            Some(&event),
            AUDCLNT_STREAMOPTIONS_NONE,
        )?;
        // SAFETY: the client is initialized, and its buffer is written whole
        // and released before start, as silence.
        unsafe {
            // Windows counts a stream on a communications device as a
            // communications stream, whatever its category, and by default
            // lowers other apps' sound while one plays; a game's sound
            // should stay as loud as it was. Before build 20348 there is no
            // way to opt out.
            if let Ok(ducking) = speaker.GetService::<IAudioClientDuckingControl>() {
                let _ = ducking.SetDuckingOptionsForCurrentStream(
                    AUDIO_DUCKING_OPTIONS_DO_NOT_DUCK_OTHER_STREAMS,
                );
            }
            let render: IAudioRenderClient = speaker.GetService().map_err(at("render client"))?;
            let frames = speaker.GetBufferSize().map_err(at("speaker buffer"))?;
            let mut period = 0;
            speaker
                .GetDevicePeriod(Some(&mut period), None)
                .map_err(at("GetDevicePeriod"))?;
            render.GetBuffer(frames).map_err(at("prefill"))?;
            render
                .ReleaseBuffer(frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)
                .map_err(at("prefill"))?;
            let period = (period as usize * SAMPLE_RATE as usize).div_ceil(10_000_000);
            let streams = Self {
                mic: input
                    .map(|input| Mic::open(enumerator, input, frames, period))
                    .transpose()?,
                mic_failed: false,
                feed: Feed::new(shared, frames as usize, channels, echo),
                frames,
                channels,
                speaker,
                render,
                event,
            };
            streams.speaker.Start().map_err(at("speaker Start"))?;
            Ok(streams)
        }
    }

    /// The audio thread: runs periods until `stop`, then returns `self` so
    /// the device thread stops and releases the streams. Once the speaker or
    /// the microphone fails, it reports at the time `health` gives; a failed
    /// microphone gives silence and the speaker plays on meanwhile.
    fn run(self, stop: &Event, health: &Health) -> Self {
        let _com = Com::init().ok();
        let mut streams = self;
        let _mmcss = Mmcss::join();
        let mut reported = false;
        let handles = [stop.0, streams.event.0];
        loop {
            match wait(&handles, STALL_MS) {
                Ok(Some(0)) => return streams,
                Ok(Some(_)) if streams.period().is_ok() => {
                    if streams.mic_failed && !reported && Instant::now() >= health.due() {
                        health.report();
                        reported = true;
                    }
                }
                // The speaker failed or stalled, or the wait failed.
                _ => break,
            }
        }
        if !reported {
            let left = health.due().saturating_duration_since(Instant::now());
            if let Ok(Some(0)) = wait(&[stop.0], left.as_millis() as u32) {
                return streams;
            }
            health.report();
        }
        let _ = wait(&[stop.0], INFINITE);
        streams
    }

    fn period(&mut self) -> windows::core::Result<()> {
        #[cfg(test)]
        if fault::SPEAKER.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(fault::error());
        }
        // SAFETY: GetBuffer's data is written only before its
        // ReleaseBuffer, within the length WASAPI gave, in the format of
        // `channels`, which the stream was initialized with.
        unsafe {
            let free = self.frames - self.speaker.GetCurrentPadding()?;
            if free == 0 {
                return Ok(());
            }
            let samples = self.render.GetBuffer(free)?.cast::<f32>();
            if !samples.is_aligned() {
                return self
                    .render
                    .ReleaseBuffer(free, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32);
            }
            let len = free as usize * self.channels.count();
            samples.write_bytes(0, len);
            let output = slice::from_raw_parts_mut(samples, len);
            let mic = &mut self.mic;
            let mic_failed = &mut self.mic_failed;
            // A failed microphone gives silence until the device thread
            // replaces the streams.
            self.feed.run(output, |input, epoch| {
                let Some(mic) = mic else {
                    return false;
                };
                if !*mic_failed && mic.read(input, epoch).is_err() {
                    *mic_failed = true;
                }
                !*mic_failed
            });
            self.render.ReleaseBuffer(free, 0)
        }
    }
}

impl Drop for Streams {
    fn drop(&mut self) {
        // SAFETY: the client is live; Stop on a stopped stream is harmless.
        let _ = unsafe { self.speaker.Stop() };
    }
}

/// A microphone stream and the samples it captured that the speaker has not
/// taken yet.
struct Mic {
    client: IAudioClient2,
    capture: IAudioCaptureClient,
    backlog: Backlog,
}

impl Mic {
    /// Starts the microphone `uid` for a speaker with a buffer of `frames`
    /// and periods of `period`.
    fn open(
        enumerator: &IMMDeviceEnumerator,
        uid: &str,
        frames: u32,
        period: usize,
    ) -> Result<Self, DeviceError> {
        #[cfg(test)]
        if let Some(error) = *crate::lock(&fault::MIC_OPEN) {
            return Err(error);
        }
        // SAFETY: COM is initialized on this thread, and the id outlives
        // the call.
        let device =
            unsafe { enumerator.GetDevice(&HSTRING::from(uid)) }.map_err(at("microphone"))?;
        let client = client(&device, &MONO, MIC_BUFFER, None, AUDCLNT_STREAMOPTIONS_RAW)?;
        // SAFETY: the client is initialized.
        unsafe {
            let capture: IAudioCaptureClient = client.GetService().map_err(at("capture client"))?;
            let mic_frames = client.GetBufferSize().map_err(at("mic buffer"))?;
            client.Start().map_err(at("mic Start"))?;
            Ok(Self {
                backlog: Backlog::new((mic_frames + frames) as usize, 2 * period),
                client,
                capture,
            })
        }
    }

    /// Moves what the microphone captured into the backlog, then fills
    /// `samples` from it: none from before the capture boundary's `epoch`.
    fn read(&mut self, samples: &mut [f32], epoch: u64) -> windows::core::Result<()> {
        #[cfg(test)]
        if fault::MIC.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(fault::error());
        }
        // SAFETY: each GetBuffer's data is read only before its
        // ReleaseBuffer, within the length WASAPI gave, in the MONO format
        // the stream was initialized with.
        unsafe {
            while self.capture.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                self.capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let data = data.cast::<f32>();
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || !data.is_aligned() {
                    self.backlog.push(iter::repeat_n(0.0, frames as usize));
                } else {
                    let data = slice::from_raw_parts(data, frames as usize);
                    self.backlog.push(data.iter().copied());
                }
                self.capture.ReleaseBuffer(frames)?;
            }
        }
        self.backlog.pull(samples, epoch);
        #[cfg(test)]
        fault::READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
}

impl Drop for Mic {
    fn drop(&mut self) {
        // SAFETY: the client is live; Stop on a stopped stream is harmless.
        let _ = unsafe { self.client.Stop() };
    }
}

/// An initialized shared-mode client outside the communications category:
/// Windows runs a `Canceller` unless the owner turns it off, and two
/// cancellers in a row damage the voice. Unverified: outside that category, and in raw mode, Windows and
/// the driver add no echo canceller or other effects. `options` holds on
/// devices that take them and start with them; the rest get a new client in
/// the default mode, since a client initializes once. A `buffer` of 0 lets
/// Windows size it, as event-driven streams require.
fn client(
    device: &IMMDevice,
    format: &WAVEFORMATEX,
    buffer: i64,
    event: Option<&Event>,
    options: AUDCLNT_STREAMOPTIONS,
) -> Result<IAudioClient2, DeviceError> {
    let properties = |options| AudioClientProperties {
        cbSize: size_of::<AudioClientProperties>() as u32,
        bIsOffload: false.into(),
        eCategory: AudioCategory_Other,
        Options: options,
    };
    let mut flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    if event.is_some() {
        flags |= AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
    }
    let open = |options| -> Result<IAudioClient2, DeviceError> {
        // SAFETY: COM is initialized on this thread, and every pointer passed
        // outlives its call. The client signals `event` until it is released,
        // so the caller keeps the event open longer than the client.
        unsafe {
            let client: IAudioClient2 =
                device.Activate(CLSCTX_ALL, None).map_err(at("Activate"))?;
            client
                .SetClientProperties(&properties(options))
                .map_err(at("SetClientProperties"))?;
            client
                .Initialize(AUDCLNT_SHAREMODE_SHARED, flags, buffer, 0, format, None)
                .map_err(at("Initialize"))?;
            if let Some(event) = event {
                client
                    .SetEventHandle(event.0)
                    .map_err(at("SetEventHandle"))?;
            }
            Ok(client)
        }
    };
    match open(options) {
        Err(_) if options != AUDCLNT_STREAMOPTIONS_NONE => open(AUDCLNT_STREAMOPTIONS_NONE),
        opened => opened,
    }
}

#[cfg(test)]
mod tests {
    use std::mem;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError};

    use windows::Win32::Media::Audio::{DEVICE_STATE_UNPLUGGED, eConsole};

    use super::*;
    use crate::turn::TESTS;
    use crate::{Boundary, Canceller, DeviceEvent, Duplex, lock};

    /// A `Speakers` endpoint may be the jack with headphones in it, so it
    /// plays no surer into the room than an endpoint with no form.
    #[test]
    fn only_headphone_forms_play_at_the_ear() {
        use windows::Win32::Media::Audio::{DigitalAudioDisplayDevice, LineLevel, Speakers};
        for form in [Headphones, Headset, Handset] {
            assert_eq!(playback(Some(form)), Playback::Ear, "{form:?}");
        }
        for form in [
            Some(Speakers),
            Some(LineLevel),
            Some(DigitalAudioDisplayDevice),
            None,
        ] {
            assert_eq!(playback(form), Playback::Unknown, "{form:?}");
        }
    }

    fn endpoint(id: &str) -> Endpoint {
        Endpoint {
            id: id.into(),
            name: id.into(),
            playback: Playback::Unknown,
        }
    }

    /// A PC with a built-in mic and speaker and a USB headset.
    fn look() -> Look {
        Look {
            inputs: vec![endpoint("mic"), endpoint("headset-mic")],
            outputs: vec![endpoint("speaker"), endpoint("headset")],
            input: Some("mic".into()),
            output: Some("speaker".into()),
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

    fn choice(input: Option<&str>, output: Option<&str>) -> Choice {
        Choice {
            input: input.map(Into::into),
            output: output.map(Into::into),
            ..Choice::default()
        }
    }

    #[test]
    fn lists_mark_the_default_communications_device() {
        let inputs = [device("mic", true), device("headset-mic", false)];
        assert_eq!(look().list(Direction::Input), inputs);
        let outputs = [device("speaker", true), device("headset", false)];
        assert_eq!(look().list(Direction::Output), outputs);
    }

    #[test]
    fn a_chosen_device_wins_and_a_missing_one_falls_back_to_the_default() {
        let plan = look().plan(&choice(Some("headset-mic"), Some("gone")), None);
        let mic = Some(device("headset-mic", false));
        let expected = Plan::Open(mic, device("speaker", true));
        assert_eq!(plan, Ok(expected));
    }

    #[test]
    fn only_a_speaker_with_neither_choice_nor_default_fails() {
        let mut look = look();
        look.input = None;
        let speaker = || device("speaker", true);
        let plan = look.plan(&Choice::default(), None);
        assert_eq!(plan, Ok(Plan::Open(None, speaker())));
        let plan = look.plan(&Choice::default(), Some((None, "speaker")));
        assert_eq!(plan, Ok(Plan::Keep(None, speaker())));
        let plan = look.plan(&choice(Some("mic"), None), Some((None, "speaker")));
        let expected = Plan::AddMic(device("mic", false), speaker());
        assert_eq!(plan, Ok(expected));
        look.output = None;
        let plan = look.plan(&Choice::default(), None);
        assert_eq!(plan, Err(DeviceError::NoDevice(Direction::Output)));
    }

    #[test]
    fn only_a_refused_microphone_counts_as_denied() {
        let failed = |status| DeviceError::Os {
            step: "Activate",
            status,
        };
        let allowed = |error| Wasapi::allowed(&look(), error);
        assert_eq!(allowed(Some(failed(E_ACCESSDENIED.0))), Some(false));
        assert_eq!(allowed(Some(failed(-1))), None);
        let gone = DeviceError::NoDevice(Direction::Input);
        assert_eq!(allowed(Some(gone)), None);
        assert_eq!(allowed(None), Some(true));
    }

    /// Streams on `input` and `output` with no audio thread.
    fn unit(input: &Device, output: &Device, broken: bool) -> Unit {
        Unit {
            input: Some(input.uid.clone()),
            output: output.uid.clone(),
            broken: Arc::new(AtomicBool::new(broken)),
            stop: Arc::new(Event::new().unwrap()),
            thread: None,
        }
    }

    #[test]
    fn working_streams_on_the_devices_are_kept_and_broken_ones_replaced() {
        let (mic, speaker) = (device("mic", true), device("speaker", true));
        for (broken, expected) in [
            (false, Plan::Keep(Some(mic.clone()), speaker.clone())),
            (true, Plan::Open(Some(mic.clone()), speaker.clone())),
        ] {
            let running = unit(&mic, &speaker, broken);
            let plan = Wasapi::plan(&look(), &Choice::default(), Some(&running));
            assert_eq!(plan, Ok(expected), "broken: {broken}");
        }
        let headset = unit(&device("headset-mic", false), &speaker, false);
        let plan = Wasapi::plan(&look(), &Choice::default(), Some(&headset));
        assert_eq!(plan, Ok(Plan::Open(Some(mic), speaker)), "other devices");
    }

    #[test]
    fn a_device_change_or_a_communications_default_change_wakes_the_follower() {
        let control = Arc::new(Control::new(Choice::default()));
        let listener: IMMNotificationClient = Listener(Arc::clone(&control)).into();
        let changed = || mem::take(&mut control.state().changed);
        // SAFETY: the ids are static strings, and the key outlives the call.
        unsafe {
            listener
                .OnDefaultDeviceChanged(eRender, eConsole, w!("speaker"))
                .unwrap();
            assert!(!changed(), "a console default");
            listener
                .OnPropertyValueChanged(w!("speaker"), PKEY_Device_FriendlyName)
                .unwrap();
            assert!(!changed(), "a property");
            listener
                .OnDefaultDeviceChanged(eRender, eCommunications, w!("speaker"))
                .unwrap();
            assert!(changed(), "the communications speaker");
            listener
                .OnDefaultDeviceChanged(eCapture, eCommunications, w!("mic"))
                .unwrap();
            assert!(changed(), "the communications microphone");
            listener.OnDeviceAdded(w!("headset")).unwrap();
            assert!(changed(), "a device came");
            listener.OnDeviceRemoved(w!("headset")).unwrap();
            assert!(changed(), "a device went");
            listener
                .OnDeviceStateChanged(w!("headset"), DEVICE_STATE_UNPLUGGED)
                .unwrap();
            assert!(changed(), "a device's state");
        }
    }

    /// Aborts the run if the test holding it runs past `limit`, since a
    /// hung device call would otherwise hang the run.
    fn watchdog(limit: Duration) -> mpsc::Sender<()> {
        let (done, wait) = mpsc::channel::<()>();
        thread::spawn(move || {
            if wait.recv_timeout(limit) == Err(RecvTimeoutError::Timeout) {
                eprintln!("a test ran past {limit:?}");
                std::process::abort();
            }
        });
        done
    }

    #[derive(Default)]
    struct Heard {
        calls: AtomicU64,
        /// Microphone samples that are not zero.
        sound: AtomicU64,
        /// The longest time between two calls, in microseconds.
        gap: AtomicU64,
    }

    /// A Duplex on the defaults whose callback counts what it hears and
    /// plays silence, once its streams run.
    fn listen() -> (Duplex, Receiver<DeviceEvent>, Arc<Heard>) {
        let heard = Arc::new(Heard::default());
        let seen = Arc::clone(&heard);
        let (events, received) = mpsc::channel();
        let mut last: Option<Instant> = None;
        let duplex = Duplex::open(
            Choice::default(),
            Boundary::default(),
            move |event| {
                let _ = events.send(event);
            },
            move |input, _, _, _| {
                let now = Instant::now();
                if let Some(last) = last {
                    seen.gap.fetch_max((now - last).as_micros() as u64, SeqCst);
                }
                last = Some(now);
                seen.calls.fetch_add(1, SeqCst);
                let sound = input.iter().filter(|&&s| s != 0.0).count();
                seen.sound.fetch_add(sound as u64, SeqCst);
            },
        )
        .unwrap();
        switched(&received);
        (duplex, received, heard)
    }

    fn switched(events: &Receiver<DeviceEvent>) -> (Device, Device) {
        loop {
            match events.recv_timeout(Duration::from_secs(5)).unwrap() {
                DeviceEvent::Switched { input, output } => return (input, output),
                DeviceEvent::Devices { .. } | DeviceEvent::Microphone { .. } => {}
                DeviceEvent::SpeakerOnly { error, .. } | DeviceEvent::Failed(error) => {
                    panic!("{error}")
                }
            }
        }
    }

    fn opens() -> u32 {
        fault::OPENS.load(SeqCst)
    }

    /// Plays a voice through a real speaker for 18 s and prints how loud
    /// the microphone in the same room was, as it came, and as a
    /// `Canceller` run as a Feed runs it left it. `HOWL_LOOPBACK` names
    /// part of the speaker's and the microphone's names; without it, the
    /// defaults play. Run it in the desktop session.
    #[test]
    #[ignore = "plays sound through a speaker"]
    fn loopback() {
        let _turn = lock(&TESTS);
        let _limit = watchdog(Duration::from_secs(60));
        let name = std::env::var("HOWL_LOOPBACK").unwrap_or_default();
        let pick = |direction| {
            let named = |d: &Device| d.name.given().is_some_and(|n| n.contains(&name));
            let found = devices(direction).unwrap().into_iter().find(named);
            found.filter(|_| !name.is_empty()).map(|d| d.uid)
        };
        let choice = Choice {
            input: pick(Direction::Input),
            output: pick(Direction::Output),
            cancel_echo: false,
        };
        let (raw, clean) = play(choice);
        let db = |x: &[f32]| 10.0 * (x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32).log10();
        let at = |seconds: f32| (seconds * SAMPLE_RATE as f32) as usize;
        let windows = [(0.5, 2.0), (2.0, 6.0), (6.0, 10.0), (10.0, 18.0)];
        for (what, heard) in [
            ("played", voice()),
            ("as it came", raw),
            ("cancelled", clean),
        ] {
            let levels = windows.map(|(from, to)| format!("{:.1}", db(&heard[at(from)..at(to)])));
            println!(
                "{what}: dBFS in 0.5-2, 2-6, 6-10, 10-18 s: {}",
                levels.join(", ")
            );
        }
    }

    /// Prints, for each microphone, whether Windows takes raw mode for it,
    /// and whether a stream in raw mode then opens.
    #[test]
    #[ignore = "needs audio hardware"]
    fn raw_mode_on_each_microphone() {
        let _com = Com::init().unwrap();
        let enumerator = enumerator().unwrap();
        for mic in devices(Direction::Input).unwrap() {
            // SAFETY: COM is initialized on this thread, and every pointer
            // passed outlives its call.
            let (set, opened) = unsafe {
                let device = enumerator.GetDevice(&HSTRING::from(&*mic.uid)).unwrap();
                let client: IAudioClient2 = device.Activate(CLSCTX_ALL, None).unwrap();
                let properties = AudioClientProperties {
                    cbSize: size_of::<AudioClientProperties>() as u32,
                    bIsOffload: false.into(),
                    eCategory: AudioCategory_Other,
                    Options: AUDCLNT_STREAMOPTIONS_RAW,
                };
                let set = client.SetClientProperties(&properties);
                let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM;
                let opened = set.is_ok().then(|| {
                    client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, MIC_BUFFER, 0, &MONO, None)
                });
                (set, opened)
            };
            println!("{:?}: raw {set:?}, open {opened:?}", mic.name);
        }
    }

    /// Windows takes raw and match-format mode together for some
    /// microphones on which a mono stream then cannot start, such as a
    /// DualSense controller's: such a microphone still opens, in the
    /// default mode.
    #[test]
    #[ignore = "needs audio hardware"]
    fn a_microphone_opens_in_the_default_mode_when_its_mode_fails_to_start() {
        use windows::Win32::Media::Audio::AUDCLNT_STREAMOPTIONS_MATCH_FORMAT;
        let _com = Com::init().unwrap();
        let enumerator = enumerator().unwrap();
        let mode = AUDCLNT_STREAMOPTIONS_RAW | AUDCLNT_STREAMOPTIONS_MATCH_FORMAT;
        for mic in devices(Direction::Input).unwrap() {
            // SAFETY: COM is initialized on this thread, and every pointer
            // passed outlives its call.
            let device = unsafe { enumerator.GetDevice(&HSTRING::from(&*mic.uid)) }.unwrap();
            // SAFETY: as above.
            let (set, opened) = unsafe {
                let client: IAudioClient2 = device.Activate(CLSCTX_ALL, None).unwrap();
                let properties = AudioClientProperties {
                    cbSize: size_of::<AudioClientProperties>() as u32,
                    bIsOffload: false.into(),
                    eCategory: AudioCategory_Other,
                    Options: mode,
                };
                let set = client.SetClientProperties(&properties);
                let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM;
                let opened = set.is_ok().then(|| {
                    client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, MIC_BUFFER, 0, &MONO, None)
                });
                (set, opened)
            };
            let fell_back = client(&device, &MONO, MIC_BUFFER, None, mode);
            println!(
                "{:?}: match format {set:?}, open {opened:?}; client {:?}",
                mic.name,
                fell_back.as_ref().map(|_| ())
            );
            assert!(fell_back.is_ok());
        }
    }

    /// 2 s of silence, then 16 s of a voice: a buzz around 120 Hz through
    /// two formants, in syllables of 250 ms and pauses of 500 ms.
    fn voice() -> Vec<f32> {
        let rate = SAMPLE_RATE as f32;
        let mut phase = 0.0_f32;
        let mut formants = [[0.0_f32; 2]; 2];
        let r = (-std::f32::consts::PI * 100.0 / rate).exp();
        let mut voice: Vec<f32> = (0..18 * SAMPLE_RATE as usize)
            .map(|i| {
                let t = i as f32 / rate;
                let syllable = (t - 2.0) % 0.75;
                if t < 2.0 || syllable >= 0.25 {
                    return 0.0;
                }
                let f0 = 120.0 + 25.0 * (t * 3.0).sin();
                phase = (phase + f0 / rate).fract();
                let buzz: f32 = (1..30)
                    .map(|k| (std::f32::consts::TAU * k as f32 * phase).sin() / k as f32)
                    .sum();
                let mut y = 0.0;
                let vowel =
                    [[700.0, 1200.0], [300.0, 2300.0], [500.0, 900.0]][(t / 0.75) as usize % 3];
                for (f, mem) in vowel.iter().zip(&mut formants) {
                    let v = buzz + 2.0 * r * (std::f32::consts::TAU * f / rate).cos() * mem[0]
                        - r * r * mem[1];
                    *mem = [v, mem[0]];
                    y += v * (1.0 - r);
                }
                y * (std::f32::consts::PI * syllable / 0.25).sin()
            })
            .collect();
        // -10 dBFS while it speaks, a third of the time.
        let rms = (voice.iter().map(|s| s * s).sum::<f32>() / voice.len() as f32 * 3.0).sqrt();
        voice
            .iter_mut()
            .for_each(|s| *s *= 10_f32.powf(-10.0 / 20.0) / rms);
        voice
    }

    /// What the callback got from the microphone while it played `voice`,
    /// and what a `Canceller` made of it.
    fn play(choice: Choice) -> (Vec<f32>, Vec<f32>) {
        let voice = voice();
        let len = voice.len();
        let heard = Arc::new(Mutex::new((
            Vec::with_capacity(len),
            Vec::with_capacity(len),
            0,
        )));
        let mine = Arc::clone(&heard);
        let mut canceller = Canceller::new();
        let mut clean = [0.0; 8192];
        let (events, received) = mpsc::channel();
        let mut at = 0;
        let duplex = Duplex::open(
            choice,
            Boundary::default(),
            move |event| {
                let _ = events.send(event);
            },
            move |input, _, output, _| {
                let clean = &mut clean[..input.len()];
                clean.copy_from_slice(input);
                canceller.capture(clean);
                for sample in output.iter_mut() {
                    *sample = [voice.get(at).copied().unwrap_or(0.0); 2];
                    at += 1;
                }
                canceller.render(output);
                let mut heard = mine.lock().unwrap();
                heard.2 = canceller.delay();
                let room = len - heard.0.len().min(len);
                heard.0.extend_from_slice(&input[..input.len().min(room)]);
                heard.1.extend_from_slice(&clean[..input.len().min(room)]);
            },
        )
        .unwrap();
        let (input, output) = switched(&received);
        println!("{:?} into {:?}", output.name, input.name);
        while heard.lock().unwrap().0.len() < len {
            thread::sleep(Duration::from_millis(100));
        }
        drop(duplex);
        let (raw, mut clean, delay) = mem::take(&mut *heard.lock().unwrap());
        clean.drain(..delay);
        clean.resize(len, 0.0);
        (raw, clean)
    }

    /// Windows sends a notification per device and role when a headset
    /// plugs in; one that leaves the defaults where they were costs no
    /// reopen and no event.
    #[test]
    #[ignore = "needs audio hardware"]
    fn a_change_that_keeps_the_devices_keeps_the_streams() {
        let _turn = lock(&TESTS);
        let _limit = watchdog(Duration::from_secs(10));
        let (duplex, events, heard) = listen();
        thread::sleep(Duration::from_millis(500));
        let (before, steady) = (opens(), heard.gap.swap(0, SeqCst));
        for _ in 0..3 {
            duplex.changed();
            thread::sleep(Duration::from_millis(300));
        }
        let (reopened, gap) = (opens() - before, heard.gap.load(SeqCst));
        drop(duplex);
        let late: Vec<_> = events.try_iter().collect();
        println!("longest gap {steady} us before the changes, {gap} us across them");
        assert_eq!(reopened, 0, "opens");
        assert_eq!(late, [], "events");
        assert!(gap < 3 * steady.max(10_000), "a pause of {gap} us");
    }

    #[test]
    #[ignore = "needs audio hardware"]
    fn a_broken_microphone_gives_silence_while_the_speaker_plays_on() {
        let _turn = lock(&TESTS);
        let _limit = watchdog(Duration::from_secs(15));
        let (duplex, events, heard) = listen();
        thread::sleep(Duration::from_millis(1500));
        let load = || {
            let reads = fault::READS.load(SeqCst);
            let calls = heard.calls.load(SeqCst);
            [
                calls,
                heard.sound.load(SeqCst),
                reads.into(),
                opens().into(),
            ]
        };
        fault::MIC.store(true, SeqCst);
        let before = load();
        thread::sleep(Duration::from_secs(2));
        let after = load();
        fault::MIC.store(false, SeqCst);
        thread::sleep(Duration::from_millis(1500));
        let back = load();
        drop(duplex);
        let [calls, sound, reads, opened] = [0, 1, 2, 3].map(|i| after[i] - before[i]);
        let [_, _, reads_back, opened_back] = [0, 1, 2, 3].map(|i| back[i] - after[i]);
        let switches = events
            .try_iter()
            .filter(|event| matches!(event, DeviceEvent::Switched { .. }))
            .count();
        println!(
            "in 2 s with a broken microphone: {calls} calls, {opened} opens, \
             {switches} Switched events; back: {reads_back} reads, {opened_back} opens"
        );
        assert!(calls > 150, "the speaker stopped: {calls} calls");
        assert_eq!((sound, reads), (0, 0), "sound from a broken microphone");
        // Streams opened 1.5 s before the fault report it at once; each new
        // one reports a second after its open.
        assert!((2..=3).contains(&opened), "{opened} opens");
        assert!(switches as u64 >= opened, "{switches} Switched events");
        assert!(reads_back > 50, "the microphone never came back");
        assert!(opened_back <= 1, "{opened_back} opens once it works");
    }

    /// As when Windows' privacy settings keep the microphone from the app.
    #[test]
    #[ignore = "needs audio hardware"]
    fn a_microphone_that_will_not_open_leaves_the_speaker_playing_until_it_does() {
        let _turn = lock(&TESTS);
        let _limit = watchdog(Duration::from_secs(20));
        let (duplex, events, heard) = listen();
        let refused = DeviceError::Os {
            step: "Activate",
            status: E_ACCESSDENIED.0,
        };
        *lock(&fault::MIC_OPEN) = Some(refused);
        fault::MIC.store(true, SeqCst);
        let next = || loop {
            match events.recv_timeout(Duration::from_secs(5)).unwrap() {
                DeviceEvent::Devices { .. } => {}
                event => return event,
            }
        };
        let alone = next();
        fault::MIC.store(false, SeqCst);
        let denied = next();
        let (calls, opened) = (heard.calls.load(SeqCst), opens());
        thread::sleep(Duration::from_secs(3));
        let (played, reopened) = (heard.calls.load(SeqCst) - calls, opens() - opened);
        *lock(&fault::MIC_OPEN) = None;
        let back = [next(), next()];
        drop(duplex);
        assert!(
            matches!(alone, DeviceEvent::SpeakerOnly { error, .. } if error == refused),
            "{alone:?}"
        );
        assert_eq!(denied, DeviceEvent::Microphone { allowed: false });
        assert!(played > 250, "the speaker stopped: {played} calls");
        assert_eq!(reopened, 0, "the speaker was opened again");
        assert!(matches!(back[0], DeviceEvent::Switched { .. }), "{back:?}");
        assert_eq!(back[1], DeviceEvent::Microphone { allowed: true });
    }

    #[test]
    #[ignore = "needs audio hardware"]
    fn a_speaker_that_takes_no_stereo_plays_in_mono() {
        let _turn = lock(&TESTS);
        let _limit = watchdog(Duration::from_secs(15));
        fault::MONO_ONLY.store(true, SeqCst);
        let (duplex, _events, heard) = listen();
        thread::sleep(Duration::from_millis(500));
        drop(duplex);
        fault::MONO_ONLY.store(false, SeqCst);
        let calls = heard.calls.load(SeqCst);
        assert!(calls > 20, "{calls} calls in 0.5 s");
    }

    #[test]
    #[ignore = "needs audio hardware"]
    fn a_speaker_that_fails_at_once_is_opened_once_a_second() {
        let _turn = lock(&TESTS);
        let _limit = watchdog(Duration::from_secs(15));
        let (duplex, _events, heard) = listen();
        thread::sleep(Duration::from_millis(1500));
        let before = opens();
        fault::SPEAKER.store(true, SeqCst);
        thread::sleep(Duration::from_secs(3));
        fault::SPEAKER.store(false, SeqCst);
        let opened = opens() - before;
        let calls = heard.calls.load(SeqCst);
        thread::sleep(Duration::from_millis(1500));
        let back = heard.calls.load(SeqCst) - calls;
        drop(duplex);
        println!("{opened} opens in 3 s with a failing speaker");
        assert!((3..=4).contains(&opened), "{opened} opens");
        assert!(back > 0, "no callback once the speaker works");
    }
}
