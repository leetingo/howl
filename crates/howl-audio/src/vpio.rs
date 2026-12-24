//! The voice processing I/O unit (VPIO) that macOS and iOS run: 48 kHz
//! f32 on both buses, in mono from the microphone, and each speaker period
//! pulls the microphone samples of the same period, which keeps input and
//! output in lockstep.
//! And the unit that plays on a Mac's speaker alone, for a Mac with no
//! microphone that opens.

#![warn(clippy::undocumented_unsafe_blocks)]

use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::slice;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
use objc2_audio_toolbox::kAudioUnitSubType_HALOutput;
use objc2_audio_toolbox::{
    AURenderCallbackStruct, AUVoiceIOOtherAudioDuckingConfiguration,
    AUVoiceIOOtherAudioDuckingLevel, AudioComponentDescription, AudioComponentFindNext,
    AudioComponentInstanceDispose, AudioComponentInstanceNew, AudioOutputUnitStart,
    AudioOutputUnitStop, AudioUnit, AudioUnitElement, AudioUnitGetProperty, AudioUnitInitialize,
    AudioUnitPropertyID, AudioUnitRender, AudioUnitRenderActionFlags, AudioUnitScope,
    AudioUnitSetProperty, AudioUnitUninitialize, kAUVoiceIOProperty_BypassVoiceProcessing,
    kAUVoiceIOProperty_OtherAudioDuckingConfiguration, kAUVoiceIOProperty_VoiceProcessingEnableAGC,
    kAudioOutputUnitProperty_CurrentDevice, kAudioOutputUnitProperty_EnableIO,
    kAudioUnitManufacturer_Apple, kAudioUnitProperty_MaximumFramesPerSlice,
    kAudioUnitProperty_SetRenderCallback, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Global,
    kAudioUnitScope_Input, kAudioUnitScope_Output, kAudioUnitSubType_VoiceProcessingIO,
    kAudioUnitType_Output,
};
use objc2_core_audio_types::{
    AudioBuffer, AudioBufferList, AudioStreamBasicDescription, AudioTimeStamp,
    kAudioFormatFlagIsFloat, kAudioFormatFlagIsPacked, kAudioFormatLinearPCM,
};

use crate::callback::{Channels, Echo, Feed, Shared};
use crate::{DeviceError, SAMPLE_RATE};

/// VPIO's speaker side is bus 0 and its microphone side bus 1.
const SPEAKER: AudioUnitElement = 0;
const MIC: AudioUnitElement = 1;

pub(crate) fn check(step: &'static str, status: i32) -> Result<(), DeviceError> {
    match status {
        0 => Ok(()),
        status => Err(DeviceError::Os { step, status }),
    }
}

/// One VPIO instance, or on macOS one that plays on a speaker alone.
pub(crate) struct Unit {
    io: NonNull<Io>,
    /// Runs once the unit is disposed: macOS waits there for the unit's
    /// echo stream to go.
    gone: Option<Box<dyn FnOnce() + Send>>,
}

// SAFETY: the unit stops and disposes from any thread. The thread that
// drops the Unit frees `io`: its AudioUnit goes only to CoreAudio, which
// takes it from any thread, and the rest of Io is Send.
unsafe impl Send for Unit {}

impl Unit {
    /// Starts a unit whose microphone buffer holds at least `min_input`
    /// frames, so a period longer than VPIO reports at Initialize still
    /// reaches the callback. `devices` pins the microphone and the speaker
    /// by id; left alone, VPIO skips an aggregate default on macOS and
    /// takes some other device (the iPhone's microphone, tested). On iOS
    /// the session routes, so it is None. Without `cancel_echo` the unit
    /// bypasses its voice processing. `held` starts it as `hold` does.
    pub(crate) fn open(
        devices: Option<(u32, u32)>,
        min_input: usize,
        cancel_echo: bool,
        held: bool,
        shared: &Arc<Shared>,
    ) -> Result<Self, DeviceError> {
        Self::started(held, |channels| {
            let unit = instance(kAudioUnitSubType_VoiceProcessingIO)?;
            // SAFETY: `unit` is a new VPIO instance.
            let (frames, echo, channels) =
                unsafe { configure(unit, devices, cancel_echo, channels) }.inspect_err(|_| {
                    // SAFETY: `unit` has no callback, and nothing uses it after this.
                    unsafe { dispose(unit) };
                })?;
            let frames = (frames as usize).max(min_input);
            Self::over(unit, frames, Some(echo), channels, shared).rendering()
        })
    }

    /// Starts a unit that plays on `speaker` alone, by id, in periods of
    /// up to `frames`. Its callback hears silence, and it opens no
    /// microphone, which VPIO needs.
    #[cfg(target_os = "macos")]
    pub(crate) fn speaker(
        speaker: u32,
        frames: usize,
        shared: &Arc<Shared>,
    ) -> Result<Self, DeviceError> {
        Self::started(false, |channels| {
            let unit = instance(kAudioUnitSubType_HALOutput)?;
            // SAFETY: `unit` is a new output unit.
            let channels = unsafe { configure_speaker(unit, speaker, frames as u32, channels) }
                .inspect_err(|_| {
                    // SAFETY: `unit` has no callback, and nothing uses it after this.
                    unsafe { dispose(unit) };
                })?;
            Self::over(unit, frames, None, channels, shared).rendering()
        })
    }

    /// Starts the unit that `make` sets up, in stereo, or in mono where
    /// the speaker takes no stereo, at whatever step it refuses it.
    fn started(
        held: bool,
        make: impl Fn(Channels) -> Result<Self, DeviceError>,
    ) -> Result<Self, DeviceError> {
        let start = |channels| {
            let unit = make(channels)?;
            unit.io().held.store(held, Relaxed);
            unit.start()?;
            Ok(unit)
        };
        start(Channels::Stereo).or_else(|_| start(Channels::Mono))
    }

    /// Has the unit call `render` once it starts.
    fn rendering(self) -> Result<Self, DeviceError> {
        let render_callback = AURenderCallbackStruct {
            inputProc: Some(render),
            inputProcRefCon: self.io.as_ptr().cast(),
        };
        // SAFETY: the value is the property's type, and Drop frees `io` only
        // once the unit no longer calls `render`.
        unsafe {
            set(
                self.io().unit,
                "SetRenderCallback",
                kAudioUnitProperty_SetRenderCallback,
                kAudioUnitScope_Input,
                SPEAKER,
                &render_callback,
            )?;
        }
        Ok(self)
    }

    fn start(&self) -> Result<(), DeviceError> {
        let io = self.io();
        // SAFETY: the unit is initialized.
        io.start(|| unsafe { AudioOutputUnitStart(io.unit) })
    }

    /// Keeps the unit silent and off the callback, or lets it run, so it
    /// can start while the unit it replaces still plays.
    #[cfg(target_os = "macos")]
    pub(crate) fn hold(&self, held: bool) {
        self.io().held.store(held, Relaxed);
    }

    /// A Unit over `unit`, whose speaker side has `channels`, with a
    /// microphone buffer of `frames`, before its callback is set. `mic`
    /// says who removes the echo from its microphone; None is a unit
    /// without one.
    fn over(
        unit: AudioUnit,
        frames: usize,
        mic: Option<Echo>,
        channels: Channels,
        shared: &Arc<Shared>,
    ) -> Self {
        let echo = mic.unwrap_or(Echo::Off { levels: false });
        let io = Io {
            unit,
            mic: mic.is_some(),
            held: AtomicBool::new(false),
            started: Instant::now(),
            heard: AtomicU64::new(0),
            frames,
            channels,
            feed: Feed::new(shared, frames, channels, echo),
        };
        Self {
            io: NonNull::from(Box::leak(Box::new(io))),
            gone: None,
        }
    }

    /// Sets what runs once the unit is disposed.
    #[cfg(target_os = "macos")]
    pub(crate) fn then(&mut self, gone: impl FnOnce() + Send + 'static) {
        self.gone = Some(Box::new(gone));
    }

    /// When the unit stalls if no period reaches the callback before
    /// `stall` passes: counted from the start, or from the last period
    /// that reached the callback.
    pub(crate) fn stalls_at(&self, stall: Duration) -> Instant {
        let io = self.io();
        io.started + Duration::from_nanos(io.heard.load(Relaxed)) + stall
    }

    fn io(&self) -> &Io {
        // SAFETY: `io` lives as long as the Unit.
        unsafe { self.io.as_ref() }
    }
}

/// A new output unit of `kind`, not set up.
fn instance(kind: u32) -> Result<AudioUnit, DeviceError> {
    let output = AudioComponentDescription {
        componentType: kAudioUnitType_Output,
        componentSubType: kind,
        componentManufacturer: kAudioUnitManufacturer_Apple,
        componentFlags: 0,
        componentFlagsMask: 0,
    };
    // SAFETY: `output` outlives the call.
    let component = unsafe { AudioComponentFindNext(ptr::null_mut(), NonNull::from(&output)) };
    if component.is_null() {
        return Err(DeviceError::NoVoiceProcessing);
    }
    let mut unit = ptr::null_mut();
    // An instance counts from the start of New, which takes some 0.4 s for
    // a VPIO.
    #[cfg(test)]
    tests::created();
    // SAFETY: `component` came from FindNext, and `unit` outlives the call.
    let status = unsafe { AudioComponentInstanceNew(component, NonNull::from(&mut unit)) };
    #[cfg(test)]
    if status != 0 {
        tests::LIVE.fetch_sub(1, SeqCst);
    }
    check("AudioComponentInstanceNew", status)?;
    Ok(unit)
}

/// # Safety
///
/// `unit` is an output unit or null, and nothing uses it after this.
unsafe fn dispose(unit: AudioUnit) -> i32 {
    // SAFETY: the caller vouches for `unit`.
    let status = unsafe { AudioComponentInstanceDispose(unit) };
    #[cfg(test)]
    if status == 0 {
        tests::LIVE.fetch_sub(1, SeqCst);
    }
    status
}

impl Drop for Unit {
    fn drop(&mut self) {
        self.io().held.store(true, Relaxed);
        let unit = self.io().unit;
        // SAFETY: only this Unit tears down the unit. Dispose runs even if
        // a step before it fails.
        let disposed = unsafe {
            AudioOutputUnitStop(unit);
            AudioUnitUninitialize(unit);
            dispose(unit)
        };
        if disposed != 0 {
            return;
        }
        // SAFETY: the disposed unit calls `render` no more, so nothing else
        // holds `io`.
        drop(unsafe { Box::from_raw(self.io.as_ptr()) });
        if let Some(gone) = self.gone.take() {
            gone();
        }
    }
}

/// 48 kHz f32, interleaved, so a period is one buffer.
fn format(channels: Channels) -> AudioStreamBasicDescription {
    let count = channels.count() as u32;
    AudioStreamBasicDescription {
        mSampleRate: f64::from(SAMPLE_RATE),
        mFormatID: kAudioFormatLinearPCM,
        mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
        mBytesPerPacket: 4 * count,
        mFramesPerPacket: 1,
        mBytesPerFrame: 4 * count,
        mChannelsPerFrame: count,
        mBitsPerChannel: 32,
        mReserved: 0,
    }
}

/// Sets the format of `unit`'s speaker side, whose device is set, to
/// `wanted`, or to mono on a Mac's device with one channel: whether the
/// system mixes both sides for it, or drops one, is unverified. Returns
/// which it is. An iPhone's route changes under a unit, so there
/// `Shared::plays_on` does this.
///
/// # Safety
///
/// `unit` is a live output unit that is not initialized.
unsafe fn set_speaker_format(unit: AudioUnit, wanted: Channels) -> Result<Channels, DeviceError> {
    let id = kAudioUnitProperty_StreamFormat;
    let mut channels = wanted;
    if cfg!(target_os = "macos") {
        let mut device = format(wanted);
        let mut size = size_of_val(&device) as u32;
        // SAFETY: `unit` is live, the property is a stream description, and
        // `device` and `size` outlive the call.
        let status = unsafe {
            AudioUnitGetProperty(
                unit,
                id,
                kAudioUnitScope_Output,
                SPEAKER,
                NonNull::from(&mut device).cast(),
                NonNull::from(&mut size),
            )
        };
        if status == 0 && device.mChannelsPerFrame == 1 {
            channels = Channels::Mono;
        }
    }
    let format = format(channels);
    // SAFETY: `unit` is live, and the value is the property's type and
    // holds no pointer.
    unsafe {
        set(
            unit,
            "speaker StreamFormat",
            id,
            kAudioUnitScope_Input,
            SPEAKER,
            &format,
        )?;
    }
    Ok(channels)
}

/// Sets `unit` up for 48 kHz f32 on `speaker`, in `channels` if it takes
/// them, initializes it, and returns the channels it plays. A device plays
/// mono on both sides (its default channel map, probed on a 96 kHz stereo
/// device).
///
/// # Safety
///
/// `unit` is a live output unit that is not initialized.
#[cfg(target_os = "macos")]
unsafe fn configure_speaker(
    unit: AudioUnit,
    speaker: u32,
    frames: u32,
    channels: Channels,
) -> Result<Channels, DeviceError> {
    // Unset, a period is at most as long as the device's buffer was here,
    // which another app can lengthen.
    let slice = kAudioUnitProperty_MaximumFramesPerSlice;
    // SAFETY: `unit` is live, and each value is its property's type and
    // holds no pointer.
    unsafe {
        set(
            unit,
            "speaker device",
            kAudioOutputUnitProperty_CurrentDevice,
            kAudioUnitScope_Global,
            SPEAKER,
            &speaker,
        )?;
        let channels = set_speaker_format(unit, channels)?;
        set(
            unit,
            "MaximumFramesPerSlice",
            slice,
            kAudioUnitScope_Global,
            0,
            &frames,
        )?;
        check("AudioUnitInitialize", AudioUnitInitialize(unit))?;
        Ok(channels)
    }
}

/// Sets `unit` up for 48 kHz f32, in mono from the microphone and in
/// `channels` to the speaker if it takes them, on `devices` if given, with
/// its voice processing bypassed unless `cancel_echo`, initializes it, and
/// returns the most frames VPIO says a period will have, what the unit is
/// and the channels it plays. VPIO levels the voice it processes, and Howl
/// the voice it bypasses. It plays both sides apart either way, and a sound
/// on both as loud as in mono (measured on macOS).
///
/// # Safety
///
/// `unit` is a live VPIO instance that is not initialized.
unsafe fn configure(
    unit: AudioUnit,
    devices: Option<(u32, u32)>,
    cancel_echo: bool,
    channels: Channels,
) -> Result<(u32, Echo, Channels), DeviceError> {
    // Apple's headers: unless set, VPIO ducks other apps' audio, a game's
    // included, at its default level.
    let ducking = AUVoiceIOOtherAudioDuckingConfiguration {
        mEnableAdvancedDucking: 0,
        mDuckingLevel: AUVoiceIOOtherAudioDuckingLevel::Min,
    };
    // Apple documents an output unit's input as off by default.
    // VPIO converts rates itself (Unverified on iOS for a 16 kHz Bluetooth
    // route). The period stays at its default: the device buffer size is
    // shared with other apps, and a smaller MaximumFramesPerSlice made
    // periods lumpy on macOS.
    // SAFETY: `unit` is live, and each value is its property's type and
    // holds no pointer.
    let channels = unsafe {
        set(
            unit,
            "mic EnableIO",
            kAudioOutputUnitProperty_EnableIO,
            kAudioUnitScope_Input,
            MIC,
            &1u32,
        )?;
        if let Some((input, output)) = devices {
            for (step, element, device) in [
                ("mic device", MIC, input),
                ("speaker device", SPEAKER, output),
            ] {
                set(
                    unit,
                    step,
                    kAudioOutputUnitProperty_CurrentDevice,
                    kAudioUnitScope_Global,
                    element,
                    &device,
                )?;
            }
        }
        set(
            unit,
            "mic StreamFormat",
            kAudioUnitProperty_StreamFormat,
            kAudioUnitScope_Output,
            MIC,
            &format(Channels::Mono),
        )?;
        let channels = set_speaker_format(unit, channels)?;
        set(
            unit,
            "OtherAudioDuckingConfiguration",
            kAUVoiceIOProperty_OtherAudioDuckingConfiguration,
            kAudioUnitScope_Global,
            0,
            &ducking,
        )?;
        set(
            unit,
            "BypassVoiceProcessing",
            kAUVoiceIOProperty_BypassVoiceProcessing,
            kAudioUnitScope_Global,
            0,
            &u32::from(!cancel_echo),
        )?;
        check("AudioUnitInitialize", AudioUnitInitialize(unit))?;
        channels
    };
    // VPIO sets MaximumFramesPerSlice in Initialize: 512 before, 880 after
    // on a built-in Mac device.
    // SAFETY: `unit` is live, and the property is a UInt32.
    let frames = unsafe {
        get(
            unit,
            "MaximumFramesPerSlice",
            kAudioUnitProperty_MaximumFramesPerSlice,
        )
    }?;
    // Its gain control is on by default. Apple's header has Voice
    // Isolation and Wide Spectrum take priority over the bypass, so the
    // bypass alone does not tell that it is off.
    let (step, id) = (
        "VoiceProcessingEnableAGC",
        kAUVoiceIOProperty_VoiceProcessingEnableAGC,
    );
    let on = u32::from(cancel_echo);
    // SAFETY: `unit` is live, and the property is a UInt32.
    let agc = unsafe { set(unit, step, id, kAudioUnitScope_Global, 0, &on) }
        .and_then(|()| unsafe { get(unit, step, id) });
    let echo = echo(cancel_echo, agc.ok().map(|agc| agc != 0));
    Ok((frames, echo, channels))
}

/// A global UInt32 property of `unit`.
///
/// # Safety
///
/// `unit` is live, and the property `id` is a UInt32.
unsafe fn get(
    unit: AudioUnit,
    step: &'static str,
    id: AudioUnitPropertyID,
) -> Result<u32, DeviceError> {
    let (mut value, mut size) = (0u32, size_of::<u32>() as u32);
    // SAFETY: the caller vouches for the type, and `value` and `size`
    // outlive the call.
    check(step, unsafe {
        AudioUnitGetProperty(
            unit,
            id,
            kAudioUnitScope_Global,
            0,
            NonNull::from(&mut value).cast(),
            NonNull::from(&mut size),
        )
    })?;
    Ok(value)
}

/// What a unit is, from `cancel_echo` and its gain control as read back
/// after `configure` set it, None where that failed. Howl's runs only
/// where VPIO's is known to be off, so the two never stack.
fn echo(cancel_echo: bool, agc: Option<bool>) -> Echo {
    let levels = agc != Some(false);
    match cancel_echo {
        true => Echo::Platform { levels },
        false => Echo::Off { levels },
    }
}

/// # Safety
///
/// `unit` is live, `T` is the type the property `id` takes, and anything
/// it points to outlives the unit.
unsafe fn set<T>(
    unit: AudioUnit,
    step: &'static str,
    id: AudioUnitPropertyID,
    scope: AudioUnitScope,
    element: AudioUnitElement,
    value: &T,
) -> Result<(), DeviceError> {
    // SAFETY: `value` is a valid T for the call; the caller vouches that
    // CoreAudio reads it as one.
    let status = unsafe {
        AudioUnitSetProperty(
            unit,
            id,
            scope,
            element,
            ptr::from_ref(value).cast(),
            size_of::<T>() as u32,
        )
    };
    check(step, status)
}

/// What one unit's `render` reads.
struct Io {
    unit: AudioUnit,
    /// Whether the unit has a microphone to read.
    mic: bool,
    /// While set, the unit's periods play silence and leave the callback
    /// alone: by `hold`, and from when its teardown begins, even if the
    /// unit fails to go.
    held: AtomicBool,
    started: Instant,
    /// When, after `started`, the unit started or the last period that fit
    /// the feed's buffer came, in nanoseconds, for `stalls_at`.
    heard: AtomicU64,
    /// The length of the feed's buffer.
    frames: usize,
    /// The speaker side's.
    channels: Channels,
    feed: Feed,
}

// SAFETY: `unit` only goes to CoreAudio, which takes it from any thread.
unsafe impl Sync for Io {}

impl Io {
    /// Starts the unit through `start`, and counts a stall from when it
    /// returns, not from `started`: a start may take longer than a stall.
    fn start(&self, start: impl FnOnce() -> i32) -> Result<(), DeviceError> {
        check("AudioOutputUnitStart", start())?;
        let now = self.started.elapsed().as_nanos() as u64;
        self.heard.fetch_max(now, Relaxed);
        Ok(())
    }
}

/// VPIO calls this for each speaker period.
unsafe extern "C-unwind" fn render(
    io: NonNull<c_void>,
    _: NonNull<AudioUnitRenderActionFlags>,
    time: NonNull<AudioTimeStamp>,
    _: u32,
    frames: u32,
    data: *mut AudioBufferList,
) -> i32 {
    // SAFETY: `io` is the Unit's, freed only once the unit is gone.
    let io = unsafe { io.cast::<Io>().as_ref() };
    // SAFETY: CoreAudio passes the period's output list for us to write
    // during the call.
    let Some(output) = (unsafe { speaker(data, frames as usize * io.channels.count()) }) else {
        return 0;
    };
    if io.held.load(Relaxed) {
        return 0;
    }
    // A period that the feed's buffer cannot hold never reaches the
    // callback. It does not count, so the unit stalls and a new one takes
    // its place, which sizes the buffer from VPIO again.
    if frames as usize > io.frames {
        return 0;
    }
    let heard = io.started.elapsed().as_nanos();
    io.heard.store(heard as u64, Relaxed);
    io.feed.run(output, |input, _| {
        if !io.mic {
            return false;
        }
        let mut list = AudioBufferList {
            mNumberBuffers: 1,
            mBuffers: [AudioBuffer {
                mNumberChannels: 1,
                mDataByteSize: size_of_val(input) as u32,
                mData: input.as_mut_ptr().cast(),
            }],
        };
        // SAFETY: `list` describes `input` in the mic format, and `time` is
        // this period's timestamp.
        let status = unsafe {
            AudioUnitRender(
                io.unit,
                ptr::null_mut(),
                time,
                MIC,
                frames,
                NonNull::from(&mut list),
            )
        };
        status == 0
    });
    0
}

/// The first buffer in `data` as `len` silent samples, over all channels.
/// If CoreAudio passed less than that, zeroes whatever room there is and
/// returns None.
///
/// # Safety
///
/// `data` is null or a buffer list whose buffers are ours to write for `'a`.
unsafe fn speaker<'a>(data: *mut AudioBufferList, len: usize) -> Option<&'a mut [f32]> {
    if data.is_null() {
        return None;
    }
    // SAFETY: the caller vouches for `data`. A list with no buffers may end
    // before `mBuffers`, so the count is read alone, through the pointer,
    // and the first buffer only if the count says it is there.
    let buffer = unsafe {
        if (*data).mNumberBuffers == 0 {
            return None;
        }
        (*data).mBuffers[0]
    };
    let samples = buffer.mData.cast::<f32>();
    if samples.is_null() || !samples.is_aligned() {
        return None;
    }
    let room = buffer.mDataByteSize as usize / 4;
    // SAFETY: the buffer holds `room` samples that are ours to write.
    unsafe { samples.write_bytes(0, room.min(len)) };
    // SAFETY: the buffer holds `len` samples, all just initialized.
    (len > 0 && len <= room).then(|| unsafe { slice::from_raw_parts_mut(samples, len) })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::mem;
    use std::sync::atomic::AtomicUsize;
    use std::thread;

    use super::*;
    use crate::Boundary;

    /// Units that exist, and the most that ever did at once.
    pub(crate) static LIVE: AtomicUsize = AtomicUsize::new(0);
    pub(crate) static PEAK: AtomicUsize = AtomicUsize::new(0);

    pub(super) fn created() {
        let live = LIVE.fetch_add(1, SeqCst) + 1;
        PEAK.fetch_max(live, SeqCst);
    }

    const FRAMES: usize = 4;

    /// A Unit over a null AudioUnit, which CoreAudio refuses at every step,
    /// so dropping it leaks its Io and touches no device.
    pub(crate) fn fake(shared: &Arc<Shared>) -> Unit {
        let mic = Some(Echo::Off { levels: false });
        Unit::over(ptr::null_mut(), FRAMES, mic, Channels::Mono, shared)
    }

    /// `fake`, made `ago`, with no period since.
    pub(crate) fn silent_for(shared: &Arc<Shared>, ago: Duration) -> Unit {
        let mut unit = fake(shared);
        // SAFETY: no period runs, so nothing else touches `io`.
        unsafe { unit.io.as_mut() }.started = Instant::now() - ago;
        unit
    }

    /// A Unit over `unit` that never started.
    #[cfg(target_os = "ios")]
    pub(crate) fn idle(unit: AudioUnit, shared: &Arc<Shared>) -> Unit {
        let echo = Some(Echo::Off { levels: false });
        Unit::over(unit, FRAMES, echo, Channels::Mono, shared)
    }

    /// Stops the unit as iOS does in an interruption.
    #[cfg(target_os = "ios")]
    pub(crate) fn halt(unit: &Unit) -> i32 {
        // SAFETY: the unit is live, and its Drop tolerates a stopped unit.
        unsafe { AudioOutputUnitStop(unit.io().unit) }
    }

    /// What `speaker` returns for a list of `buffers` over four samples of
    /// 9.0, starting `offset` bytes in (or null), and the samples after.
    fn speaker_of(
        buffers: u32,
        offset: Option<usize>,
        bytes: u32,
        len: usize,
    ) -> (Option<usize>, [f32; FRAMES]) {
        let mut samples = [9.0f32; FRAMES];
        let start = samples.as_mut_ptr().cast::<u8>();
        let data = offset.map_or(ptr::null_mut(), |offset| start.wrapping_add(offset).cast());
        let mut list = AudioBufferList {
            mNumberBuffers: buffers,
            mBuffers: [AudioBuffer {
                mNumberChannels: 1,
                mDataByteSize: bytes,
                mData: data,
            }],
        };
        // SAFETY: the list's buffer lies in `samples`, which outlives the
        // returned slice.
        let output = unsafe { speaker(&mut list, len) }.map(|output| output.len());
        (output, samples)
    }

    /// Howl levels the microphone only where VPIO's gain control reads
    /// back off: one that is on, or that would not say, levels it.
    #[test]
    fn howl_levels_only_where_vpio_reads_its_gain_control_off() {
        for (cancel_echo, agc, echo) in [
            (true, Some(true), Echo::Platform { levels: true }),
            (true, Some(false), Echo::Platform { levels: false }),
            (true, None, Echo::Platform { levels: true }),
            (false, Some(false), Echo::Off { levels: false }),
            (false, Some(true), Echo::Off { levels: true }),
            (false, None, Echo::Off { levels: true }),
        ] {
            assert_eq!(super::echo(cancel_echo, agc), echo, "{cancel_echo} {agc:?}");
        }
    }

    /// A configured unit's gain control is on where it processes the
    /// voice and off where it bypasses it, and what it says it is holds
    /// that. Plays nothing.
    #[test]
    #[ignore = "needs audio hardware and microphone access"]
    fn a_unit_levels_the_voice_it_processes_and_no_other() {
        for cancel_echo in [true, false, true] {
            let unit = instance(kAudioUnitSubType_VoiceProcessingIO).unwrap();
            // SAFETY: `unit` is a new VPIO instance.
            let (_, said, _) =
                unsafe { configure(unit, None, cancel_echo, Channels::Stereo) }.unwrap();
            let id = kAUVoiceIOProperty_VoiceProcessingEnableAGC;
            // SAFETY: `unit` is live, and the property is a UInt32.
            let agc = unsafe { get(unit, "agc", id) };
            // SAFETY: the unit never started, and nothing uses it after this.
            unsafe {
                AudioUnitUninitialize(unit);
                assert_eq!(dispose(unit), 0);
            }
            assert_eq!(agc, Ok(u32::from(cancel_echo)), "cancel_echo {cancel_echo}");
            let want = super::echo(cancel_echo, Some(cancel_echo));
            assert_eq!(said, want, "cancel_echo {cancel_echo}");
        }
    }

    #[test]
    fn the_speaker_buffer_is_silent_and_checked_before_the_callback() {
        assert_eq!(speaker_of(1, Some(0), 16, 4), (Some(4), [0.0; 4]));
        let short = speaker_of(1, Some(0), 12, 4);
        assert_eq!(short, (None, [0.0, 0.0, 0.0, 9.0]));
        assert_eq!(speaker_of(0, Some(0), 16, 4), (None, [9.0; 4]));
        assert_eq!(speaker_of(1, None, 16, 4), (None, [9.0; 4]));
        assert_eq!(speaker_of(1, Some(1), 12, 2), (None, [9.0; 4]));
        assert_eq!(speaker_of(1, Some(0), 16, 0), (None, [9.0; 4]));
        // SAFETY: a null list is one CoreAudio could pass.
        assert!(unsafe { speaker(ptr::null_mut(), 4) }.is_none());
    }

    /// Runs `render` for one period of `frames` into eight samples of 9.0.
    fn period(io: &Io, frames: u32) -> [f32; 8] {
        let mut samples = [9.0f32; 8];
        let mut list = AudioBufferList {
            mNumberBuffers: 1,
            mBuffers: [AudioBuffer {
                mNumberChannels: 1,
                mDataByteSize: size_of_val(&samples) as u32,
                mData: samples.as_mut_ptr().cast(),
            }],
        };
        // SAFETY: an all-zero timestamp is a valid value.
        let mut time: AudioTimeStamp = unsafe { mem::zeroed() };
        let mut flags = AudioUnitRenderActionFlags::empty();
        // SAFETY: `io` and `list` outlive the call, and the microphone
        // read fails on Io's unit, so it touches no other memory.
        unsafe {
            render(
                NonNull::from(io).cast(),
                NonNull::from(&mut flags),
                NonNull::from(&mut time),
                SPEAKER,
                frames,
                &mut list,
            )
        };
        samples
    }

    #[test]
    fn a_period_that_the_input_cannot_hold_plays_silence_and_does_not_count() {
        let shared = Arc::new(Shared::new(Boundary::default(), |_, _, output, _| {
            output.fill([1.0; 2])
        }));
        // CoreAudio refuses a null unit, so the microphone reads as silence.
        let unit = fake(&shared);
        thread::sleep(Duration::from_millis(1));
        assert_eq!(
            period(unit.io(), FRAMES as u32 + 1),
            [0.0, 0.0, 0.0, 0.0, 0.0, 9.0, 9.0, 9.0]
        );
        assert_eq!(
            unit.io().heard.load(Relaxed),
            0,
            "a period that never reached the callback"
        );
        assert_eq!(
            period(unit.io(), FRAMES as u32),
            [1.0, 1.0, 1.0, 1.0, 9.0, 9.0, 9.0, 9.0]
        );
        assert!(unit.io().heard.load(Relaxed) > 0);
    }

    #[test]
    fn a_unit_in_stereo_gets_both_sides_of_each_frame() {
        let shared = Arc::new(Shared::new(Boundary::default(), |_, _, output, _| {
            output.fill([1.0, 0.0])
        }));
        let echo = Some(Echo::Off { levels: false });
        let unit = Unit::over(ptr::null_mut(), FRAMES, echo, Channels::Stereo, &shared);
        let apart = [1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0];
        assert_eq!(period(unit.io(), FRAMES as u32), apart);
    }

    /// A speaker that refuses stereo at any step gets a unit in mono, and
    /// the error is that of the mono one.
    #[test]
    fn a_unit_that_does_not_start_in_stereo_is_made_again_in_mono() {
        let tried = std::cell::RefCell::new(Vec::new());
        let failed = Unit::started(false, |channels| {
            tried.borrow_mut().push(channels.count());
            let status = -(channels.count() as i32);
            Err(DeviceError::Os { step: "", status })
        });
        let error = failed.err().unwrap();
        let mono = DeviceError::Os {
            step: "",
            status: -1,
        };
        assert_eq!((error, &*tried.borrow()), (mono, &vec![2, 1]));
    }

    #[test]
    fn a_slow_start_counts_a_stall_from_when_the_start_returns() {
        let shared = Arc::new(Shared::new(Boundary::default(), |_, _, _, _| {}));
        let unit = silent_for(&shared, Duration::from_secs(2));
        unit.io().start(|| 0).unwrap();
        let heard = Duration::from_nanos(unit.io().heard.load(Relaxed));
        assert!(heard >= Duration::from_secs(2), "{heard:?}");
        let failed = DeviceError::Os {
            step: "AudioOutputUnitStart",
            status: -50,
        };
        assert_eq!(unit.io().start(|| -50), Err(failed));
    }

    #[test]
    fn a_unit_that_will_not_go_keeps_its_io_and_leaves_the_callback() {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&calls);
        let shared = Arc::new(Shared::new(Boundary::default(), move |_, _, _, _| {
            seen.fetch_add(1, SeqCst);
        }));
        let unit = fake(&shared);
        let io = unit.io;
        drop(unit);
        assert_eq!(Arc::strong_count(&shared), 2, "io was freed");
        // SAFETY: the Unit leaked `io`, as just checked.
        let io = unsafe { io.as_ref() };
        assert!(io.held.load(Relaxed));
        period(io, FRAMES as u32);
        assert_eq!(
            calls.load(SeqCst),
            0,
            "a unit that is going reached the callback"
        );
    }
}
