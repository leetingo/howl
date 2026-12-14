//! The voice processing I/O unit (VPIO) that macOS and iOS run: 48 kHz
//! mono f32 on both buses, and each speaker period pulls the microphone
//! samples of the same period, which keeps input and output in lockstep.

#![warn(clippy::undocumented_unsafe_blocks)]

use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::slice;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
#[cfg(target_os = "ios")]
use std::time::Duration;
use std::time::Instant;

use objc2_audio_toolbox::{
    AURenderCallbackStruct, AUVoiceIOOtherAudioDuckingConfiguration,
    AUVoiceIOOtherAudioDuckingLevel, AudioComponentDescription, AudioComponentFindNext,
    AudioComponentInstanceDispose, AudioComponentInstanceNew, AudioOutputUnitStart,
    AudioOutputUnitStop, AudioUnit, AudioUnitElement, AudioUnitGetProperty, AudioUnitInitialize,
    AudioUnitPropertyID, AudioUnitRender, AudioUnitRenderActionFlags, AudioUnitScope,
    AudioUnitSetProperty, AudioUnitUninitialize, kAUVoiceIOProperty_BypassVoiceProcessing,
    kAUVoiceIOProperty_OtherAudioDuckingConfiguration, kAudioOutputUnitProperty_CurrentDevice,
    kAudioOutputUnitProperty_EnableIO, kAudioUnitManufacturer_Apple,
    kAudioUnitProperty_MaximumFramesPerSlice, kAudioUnitProperty_SetRenderCallback,
    kAudioUnitProperty_StreamFormat, kAudioUnitScope_Global, kAudioUnitScope_Input,
    kAudioUnitScope_Output, kAudioUnitSubType_VoiceProcessingIO, kAudioUnitType_Output,
};
use objc2_core_audio_types::{
    AudioBuffer, AudioBufferList, AudioStreamBasicDescription, AudioTimeStamp,
    kAudioFormatFlagIsFloat, kAudioFormatFlagIsNonInterleaved, kAudioFormatFlagIsPacked,
    kAudioFormatLinearPCM,
};

use crate::callback::{Echo, Feed, Shared};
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

/// One running VPIO instance.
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
    /// bypasses its voice processing.
    pub(crate) fn open(
        devices: Option<(u32, u32)>,
        min_input: usize,
        cancel_echo: bool,
        shared: &Arc<Shared>,
    ) -> Result<Self, DeviceError> {
        let vpio = AudioComponentDescription {
            componentType: kAudioUnitType_Output,
            componentSubType: kAudioUnitSubType_VoiceProcessingIO,
            componentManufacturer: kAudioUnitManufacturer_Apple,
            componentFlags: 0,
            componentFlagsMask: 0,
        };
        // SAFETY: `vpio` outlives the call.
        let component = unsafe { AudioComponentFindNext(ptr::null_mut(), NonNull::from(&vpio)) };
        if component.is_null() {
            return Err(DeviceError::NoVoiceProcessing);
        }
        let mut unit = ptr::null_mut();
        // An instance counts from the start of New, which takes some 0.4 s.
        #[cfg(test)]
        tests::created();
        // SAFETY: `component` came from FindNext, and `unit` outlives the call.
        let status = unsafe { AudioComponentInstanceNew(component, NonNull::from(&mut unit)) };
        #[cfg(test)]
        if status != 0 {
            tests::LIVE.fetch_sub(1, SeqCst);
        }
        check("AudioComponentInstanceNew", status)?;
        // SAFETY: `unit` is a new VPIO instance.
        let frames = unsafe { configure(unit, devices, cancel_echo) }.inspect_err(|_| {
            // SAFETY: `unit` has no callback, and nothing uses it after this.
            unsafe { dispose(unit) };
        })?;
        let this = Self::over(unit, (frames as usize).max(min_input), shared);
        let render_callback = AURenderCallbackStruct {
            inputProc: Some(render),
            inputProcRefCon: this.io.as_ptr().cast(),
        };
        // SAFETY: the value is the property's type, and Drop frees `io` only
        // once the unit no longer calls `render`.
        unsafe {
            set(
                unit,
                "SetRenderCallback",
                kAudioUnitProperty_SetRenderCallback,
                kAudioUnitScope_Input,
                SPEAKER,
                &render_callback,
            )?;
        }
        // SAFETY: `unit` is initialized.
        this.io().start(|| unsafe { AudioOutputUnitStart(unit) })?;
        Ok(this)
    }

    /// A Unit over `unit` with a microphone buffer of `frames`, before its
    /// callback is set.
    fn over(unit: AudioUnit, frames: usize, shared: &Arc<Shared>) -> Self {
        let io = Io {
            unit,
            retired: AtomicBool::new(false),
            started: Instant::now(),
            heard: AtomicU64::new(0),
            frames,
            feed: Feed::new(shared, frames, Echo::Platform),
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
    #[cfg(target_os = "ios")]
    pub(crate) fn stalls_at(&self, stall: Duration) -> Instant {
        let io = self.io();
        io.started + Duration::from_nanos(io.heard.load(Relaxed)) + stall
    }

    fn io(&self) -> &Io {
        // SAFETY: `io` lives as long as the Unit.
        unsafe { self.io.as_ref() }
    }
}

/// # Safety
///
/// `unit` is a VPIO instance or null, and nothing uses it after this.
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
        self.io().retired.store(true, Relaxed);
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

/// Sets `unit` up for 48 kHz mono f32 on both sides, on `devices` if
/// given, with its voice processing bypassed unless `cancel_echo`,
/// initializes it, and returns the most frames VPIO says a period will
/// have.
///
/// # Safety
///
/// `unit` is a live VPIO instance that is not initialized.
unsafe fn configure(
    unit: AudioUnit,
    devices: Option<(u32, u32)>,
    cancel_echo: bool,
) -> Result<u32, DeviceError> {
    let mono = AudioStreamBasicDescription {
        mSampleRate: f64::from(SAMPLE_RATE),
        mFormatID: kAudioFormatLinearPCM,
        mFormatFlags: kAudioFormatFlagIsFloat
            | kAudioFormatFlagIsPacked
            | kAudioFormatFlagIsNonInterleaved,
        mBytesPerPacket: 4,
        mFramesPerPacket: 1,
        mBytesPerFrame: 4,
        mChannelsPerFrame: 1,
        mBitsPerChannel: 32,
        mReserved: 0,
    };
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
    unsafe {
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
        for (step, scope, element) in [
            ("mic StreamFormat", kAudioUnitScope_Output, MIC),
            ("speaker StreamFormat", kAudioUnitScope_Input, SPEAKER),
        ] {
            set(
                unit,
                step,
                kAudioUnitProperty_StreamFormat,
                scope,
                element,
                &mono,
            )?;
        }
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
    }
    // VPIO sets MaximumFramesPerSlice in Initialize: 512 before, 880 after
    // on a built-in Mac device.
    let (mut frames, mut size) = (0u32, size_of::<u32>() as u32);
    // SAFETY: the property is a UInt32, and `frames` and `size` outlive the
    // call.
    check("MaximumFramesPerSlice", unsafe {
        AudioUnitGetProperty(
            unit,
            kAudioUnitProperty_MaximumFramesPerSlice,
            kAudioUnitScope_Global,
            0,
            NonNull::from(&mut frames).cast(),
            NonNull::from(&mut size),
        )
    })?;
    Ok(frames)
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
    /// Set when the teardown begins: the unit's periods play silence and
    /// leave the callback alone, even if the unit fails to go.
    retired: AtomicBool,
    started: Instant,
    /// When, after `started`, the unit started or the last period that fit
    /// the feed's buffer came, in nanoseconds, so iOS sees the unit stall.
    heard: AtomicU64,
    /// The length of the feed's buffer.
    frames: usize,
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
    // SAFETY: CoreAudio passes the period's output list for us to write
    // during the call.
    let Some(output) = (unsafe { speaker(data, frames) }) else {
        return 0;
    };
    // SAFETY: `io` is the Unit's, freed only once the unit is gone.
    let io = unsafe { io.cast::<Io>().as_ref() };
    if io.retired.load(Relaxed) {
        return 0;
    }
    // A period that the feed's buffer cannot hold never reaches the
    // callback. It does not count, so iOS builds a new unit, which sizes
    // the buffer from VPIO again.
    if output.len() > io.frames {
        return 0;
    }
    let heard = io.started.elapsed().as_nanos();
    io.heard.store(heard as u64, Relaxed);
    io.feed.run(output, |input, _| {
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

/// The first buffer in `data` as `frames` silent samples. If CoreAudio
/// passed less than that, zeroes whatever room there is and returns None.
///
/// # Safety
///
/// `data` is null or a buffer list whose buffers are ours to write for `'a`.
unsafe fn speaker<'a>(data: *mut AudioBufferList, frames: u32) -> Option<&'a mut [f32]> {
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
    let (room, frames) = (buffer.mDataByteSize as usize / 4, frames as usize);
    // SAFETY: the buffer holds `room` samples that are ours to write.
    unsafe { samples.write_bytes(0, room.min(frames)) };
    // SAFETY: the buffer holds `frames` samples, all just initialized.
    (frames > 0 && frames <= room).then(|| unsafe { slice::from_raw_parts_mut(samples, frames) })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::mem;
    use std::sync::atomic::AtomicUsize;
    use std::thread;
    use std::time::Duration;

    use super::*;
    use crate::Boundary;

    /// VPIO instances that exist, and the most that ever did at once.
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
        Unit::over(ptr::null_mut(), FRAMES, shared)
    }

    /// A Unit over `unit` that never started.
    #[cfg(target_os = "ios")]
    pub(crate) fn idle(unit: AudioUnit, shared: &Arc<Shared>) -> Unit {
        Unit::over(unit, FRAMES, shared)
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
        frames: u32,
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
        let output = unsafe { speaker(&mut list, frames) }.map(|output| output.len());
        (output, samples)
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
        let shared = Arc::new(Shared::new(Boundary::default(), |_, output| {
            output.fill(1.0)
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
    fn a_slow_start_counts_a_stall_from_when_the_start_returns() {
        let shared = Arc::new(Shared::new(Boundary::default(), |_, _| {}));
        let mut unit = fake(&shared);
        // SAFETY: no period runs, so nothing else touches `io`.
        unsafe { unit.io.as_mut() }.started = Instant::now() - Duration::from_secs(2);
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
        let shared = Arc::new(Shared::new(Boundary::default(), move |_, _| {
            seen.fetch_add(1, SeqCst);
        }));
        let unit = fake(&shared);
        let io = unit.io;
        drop(unit);
        assert_eq!(Arc::strong_count(&shared), 2, "io was freed");
        // SAFETY: the Unit leaked `io`, as just checked.
        let io = unsafe { io.as_ref() };
        assert!(io.retired.load(Relaxed));
        period(io, FRAMES as u32);
        assert_eq!(calls.load(SeqCst), 0, "a retired unit reached the callback");
    }
}
