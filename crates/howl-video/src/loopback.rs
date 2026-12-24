//! A share's sound on Windows: process loopback capture, which needs
//! build 20348.
#![warn(clippy::undocumented_unsafe_blocks)]

use std::mem::ManuallyDrop;
use std::sync::Arc;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::thread::{self, JoinHandle};
use std::time::Instant;
use std::{process, slice};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_TIMEOUT, HANDLE, HWND, WAIT_FAILED, WAIT_OBJECT_0,
};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDIOCLIENT_ACTIVATION_PARAMS,
    AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, ActivateAudioInterfaceAsync,
    IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
    IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient, IAudioClient,
    PROCESS_LOOPBACK_MODE, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVEFORMATEX,
};
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Com::{BLOB, COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects};
use windows::Win32::System::Variant::VT_BLOB;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowThreadProcessId};
use windows::core::{HRESULT, Interface, Ref, w};
use windows_core::implement;

use crate::wgc_rules::hwnd_of;
use crate::{Error, SOUND_RATE, Source};

const CHANNELS: usize = 2;
const STEREO: WAVEFORMATEX = WAVEFORMATEX {
    wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
    nChannels: CHANNELS as u16,
    nSamplesPerSec: SOUND_RATE,
    nAvgBytesPerSec: SOUND_RATE * 8,
    nBlockAlign: 8,
    wBitsPerSample: 32,
    cbSize: 0,
};
/// In 100 ns units.
const BUFFER: i64 = 1_000_000;
const ACTIVATE_MS: u32 = 5000;
/// How often the capture checks for a silence to fill.
const TICK_MS: u32 = 20;
/// A lag behind the clock that packets never reach while sound plays.
const GAP_FRAMES: u64 = SOUND_RATE as u64 / 10;
const MAX_FILL_FRAMES: u64 = SOUND_RATE as u64;

fn failed(e: windows::core::Error) -> Error {
    Error::System(e.code().0)
}

/// Captures a share's sound until dropped.
pub struct Hearing {
    stop: Arc<Event>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Hearing {
    fn drop(&mut self) {
        self.stop.set();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// As `none::hear` says.
pub fn hear(source: &Source, out: impl FnMut(&[f32]) + Send + 'static) -> Result<Hearing, Error> {
    supported()?;
    let target = Target::of(source)?;
    let stop = Arc::new(Event::new()?);
    let (ready, started) = sync_channel(1);
    let thread = thread::spawn({
        let stop = stop.clone();
        move || run(target, &stop, &ready, out)
    });
    let hearing = Hearing {
        stop,
        thread: Some(thread),
    };
    // A closed channel means the thread panicked.
    started.recv().unwrap_or(Err(Error::Unsupported))?;
    Ok(hearing)
}

/// As `none::hears` says: from build 20348 on. Before it Windows has only
/// the loopback of a whole device, which would send the call's voices
/// back to it.
pub fn hears() -> bool {
    supported().is_ok()
}

fn supported() -> Result<(), Error> {
    match crate::mf::windows_build() >= 20348 {
        true => Ok(()),
        false => Err(Error::Unsupported),
    }
}

/// The process that plays the sound of `window`; `None` once the window is
/// gone. The window of a UWP app is a frame of ApplicationFrameHost.exe's,
/// and holds one of the app's own process.
fn player(window: HWND) -> Option<u32> {
    let owner = |window| {
        let mut pid = 0;
        // SAFETY: `pid` lives for the call; a stale handle gives 0.
        unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
        (pid != 0).then_some(pid)
    };
    let frame = owner(window)?;
    // SAFETY: a plain call; a stale handle gives an error.
    let app = unsafe { FindWindowExW(Some(window), None, w!("Windows.UI.Core.CoreWindow"), None) };
    Some(app.ok().and_then(owner).unwrap_or(frame))
}

/// The process tree to hear, and whether it is all that is heard or all
/// that is not.
struct Target {
    pid: u32,
    mode: PROCESS_LOOPBACK_MODE,
}

impl Target {
    fn of(source: &Source) -> Result<Self, Error> {
        match *source {
            Source::Window(id) => {
                let pid = player(HWND(hwnd_of(id) as _)).ok_or(Error::NoWindow)?;
                // A tree with this app in it would send the call's voices
                // back to it.
                if lineage()?.contains(&pid) {
                    return Err(Error::Unsupported);
                }
                Ok(Self {
                    pid,
                    mode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                })
            }
            Source::Screen(_) => Ok(Self {
                pid: process::id(),
                mode: PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
            }),
            Source::Camera(_) => Err(Error::Unsupported),
            #[cfg(feature = "measure")]
            Source::Synthetic { .. } => Err(Error::Unsupported),
        }
    }
}

/// This process and its ancestors, nearest first: the trees it is in.
fn lineage() -> Result<Vec<u32>, Error> {
    // SAFETY: no pointers; the handle closes as `Event` drops it.
    let snapshot =
        Event(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.map_err(failed)?);
    let mut parents = Vec::new();
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: the snapshot is live, and `entry` lives for each call with
    // its size filled in.
    let mut next = unsafe { Process32FirstW(snapshot.0, &mut entry) };
    while next.is_ok() {
        parents.push((entry.th32ProcessID, entry.th32ParentProcessID));
        // SAFETY: as for Process32FirstW.
        next = unsafe { Process32NextW(snapshot.0, &mut entry) };
    }
    let mut lineage = vec![process::id()];
    // A parent's id may be reused by a later process, so the walk is
    // bounded rather than trusted to end.
    while lineage.len() < 64 {
        let child = lineage[lineage.len() - 1];
        match parents.iter().find(|&&(pid, _)| pid == child) {
            Some(&(_, parent)) if parent != 0 && !lineage.contains(&parent) => lineage.push(parent),
            _ => break,
        }
    }
    Ok(lineage)
}

/// The capture thread: COM, the stream, and its packets until `stop`.
fn run(
    target: Target,
    stop: &Event,
    ready: &SyncSender<Result<(), Error>>,
    mut out: impl FnMut(&[f32]),
) {
    // Com is declared first, so it drops last.
    let started = Com::init().and_then(|com| Ok((com, Stream::open(&target)?)));
    let (_com, stream) = match started {
        Ok(started) => started,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let _ = ready.send(Ok(()));
    // Nobody hears of a failure here: the share goes on without sound.
    let _ = stream.pump(stop, &mut out);
}

/// A started process loopback stream.
struct Stream {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    /// Declared last: the client signals it until the client drops.
    packet: Event,
}

impl Stream {
    fn open(target: &Target) -> Result<Self, Error> {
        let client = activate(target)?;
        let packet = Event::new()?;
        let flags = AUDCLNT_STREAMFLAGS_LOOPBACK
            | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        // SAFETY: COM is initialized on this thread, and the format and
        // the event outlive their calls. Process loopback has no mix
        // format, so the stream takes ours.
        unsafe {
            client
                .Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER, 0, &STEREO, None)
                .map_err(failed)?;
            client.SetEventHandle(packet.0).map_err(failed)?;
            let capture: IAudioCaptureClient = client.GetService().map_err(failed)?;
            client.Start().map_err(failed)?;
            Ok(Self {
                client,
                capture,
                packet,
            })
        }
    }

    /// Gives each packet to `out`, and silence where none comes for a
    /// while: one app's loopback sends nothing while the app plays
    /// nothing, and a receiver's timeline must go on.
    fn pump(&self, stop: &Event, out: &mut impl FnMut(&[f32])) -> windows::core::Result<()> {
        let start = Instant::now();
        let mut given = 0u64;
        let mut zeros = Vec::new();
        loop {
            match wait(&[stop.0, self.packet.0], TICK_MS)? {
                Some(0) => return Ok(()),
                Some(_) => given += self.drain(out, &mut zeros)?,
                None => {}
            }
            let due = (start.elapsed().as_secs_f64() * f64::from(SOUND_RATE)) as u64;
            let behind = due.saturating_sub(given);
            if behind > GAP_FRAMES {
                // A wake from sleep owes far more than any silence to send.
                zeros.resize(behind.min(MAX_FILL_FRAMES) as usize * CHANNELS, 0.0);
                out(&zeros);
                given = due;
            }
        }
    }

    /// Gives `out` every packet the stream holds; the frames it gave.
    fn drain(
        &self,
        out: &mut impl FnMut(&[f32]),
        zeros: &mut Vec<f32>,
    ) -> windows::core::Result<u64> {
        let mut given = 0;
        // SAFETY: each GetBuffer's data is read only before its
        // ReleaseBuffer, within the frames WASAPI gave, in the STEREO
        // format the stream was initialized with.
        unsafe {
            while self.capture.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                self.capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let len = frames as usize * CHANNELS;
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                out(samples(data.cast(), len, silent, zeros));
                self.capture.ReleaseBuffer(frames)?;
                given += u64::from(frames);
            }
        }
        Ok(given)
    }
}

/// The `len` samples of one packet at `data`: silence where WASAPI says
/// so, or where it gives no samples to read.
///
/// # Safety
///
/// A non-null, aligned `data` holds `len` samples, alive while `zeros`
/// is borrowed.
unsafe fn samples(data: *const f32, len: usize, silent: bool, zeros: &mut Vec<f32>) -> &[f32] {
    if silent || data.is_null() || !data.is_aligned() {
        zeros.resize(len, 0.0);
        return zeros;
    }
    // SAFETY: as the caller says.
    unsafe { slice::from_raw_parts(data, len) }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: the client is live; Stop on a stopped stream is harmless.
        let _ = unsafe { self.client.Stop() };
    }
}

/// The process loopback client for `target`. Activation completes on a
/// thread of the system's, which `Activated` wakes this one from.
fn activate(target: &Target) -> Result<IAudioClient, Error> {
    let params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: target.pid,
                ProcessLoopbackMode: target.mode,
            },
        },
    };
    // Never dropped: PROPVARIANT's Drop frees `pBlobData`, which points
    // at `params` on this stack.
    let blob = ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: size_of_val(&params) as u32,
                        pBlobData: (&raw const params).cast_mut().cast(),
                    },
                },
                ..Default::default()
            }),
        },
    });
    let done = Arc::new(Event::new()?);
    let handler: IActivateAudioInterfaceCompletionHandler = Activated(done.clone()).into();
    // SAFETY: COM is initialized on this thread, and `blob` and the
    // `params` it points to outlive the call, which copies them.
    let operation = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*blob),
            &handler,
        )
    }
    .map_err(failed)?;
    if wait(&[done.0], ACTIVATE_MS).map_err(failed)?.is_none() {
        return Err(Error::System(ERROR_TIMEOUT.to_hresult().0));
    }
    let (mut result, mut client) = (HRESULT(0), None);
    // SAFETY: the activation completed, and both out values outlive the
    // call.
    unsafe { operation.GetActivateResult(&mut result, &mut client) }.map_err(failed)?;
    result.ok().map_err(failed)?;
    client
        .ok_or(Error::Unsupported)?
        .cast::<IAudioClient>()
        .map_err(failed)
}

/// Wakes the thread that activates. Agile, as the system requires: it
/// calls from a thread of its own.
#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Activated(Arc<Event>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Activated_Impl {
    fn ActivateCompleted(
        &self,
        _: Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        self.0.set();
        Ok(())
    }
}

/// An auto-reset Win32 event, or another handle this closes on drop.
struct Event(HANDLE);

// SAFETY: an event handle may be used and closed from any thread.
unsafe impl Send for Event {}
// SAFETY: as for Send; SetEvent and waits on one handle may run at once.
unsafe impl Sync for Event {}

impl Event {
    fn new() -> Result<Self, Error> {
        // SAFETY: no attributes and no name.
        let handle = unsafe { CreateEventW(None, false, false, None) };
        handle.map(Self).map_err(failed)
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

/// Undoes this thread's CoInitializeEx on drop.
struct Com;

impl Com {
    fn init() -> Result<Self, Error> {
        // SAFETY: the capture thread is ours, and Com drops on it.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .map_err(failed)?;
        Ok(Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: pairs the CoInitializeEx in `init`; every COM object of
        // the thread was declared after Com, so it has dropped.
        unsafe { CoUninitialize() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_packet_with_no_samples_to_read_is_silence() {
        let (pcm, mut zeros) = ([0.5_f32; 4], Vec::new());
        // SAFETY: `pcm` holds 4 samples; a null or silent packet is not
        // read.
        unsafe {
            assert_eq!(samples(pcm.as_ptr(), 4, false, &mut zeros), pcm);
            assert_eq!(samples(std::ptr::null(), 4, false, &mut zeros), [0.0; 4]);
            assert_eq!(samples(pcm.as_ptr(), 4, true, &mut zeros), [0.0; 4]);
        }
    }
}
