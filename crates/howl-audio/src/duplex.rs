//! The Duplex every device backend runs: a thread of its own that owns the
//! platform's audio, looks again when the owner, the system or the audio
//! asks, and reports what it finds as events.

use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::callback::Shared;
use crate::control::{Backend, Control, Emit, Wait};
use crate::{Boundary, Choice, DeviceError, DeviceEvent, Mic, Stereo, backend};

/// How long a drop waits for the audio to stop. Built-in Mac devices stop
/// well within it; an iPhone's microphone took up to 10 s.
pub(crate) const DROP_WAIT: Duration = Duration::from_secs(2);

/// Microphone and speaker, with the speaker's echo removed from the
/// microphone: by the platform's voice processing where it has it, else by
/// a `Canceller` between the microphone and `callback`, which learns from
/// all that `callback` plays but the user's own voice in 试音. A Choice
/// without `cancel_echo` removes
/// nothing, for headphones. A thread of the Duplex follows the Choice and
/// reports what it finds as events. A microphone that is missing or fails to
/// open leaves the speaker playing: the Duplex reports `SpeakerOnly` and
/// looks for the microphone again every second. On iOS, whose session runs
/// both, it reports `Failed`.
///
/// # macOS
///
/// Apple's voice processing unit (VPIO), with its processing bypassed while
/// the Choice turns echo cancellation off. When a device comes or goes, or
/// the default changes, the Duplex builds a unit on the new devices and
/// keeps the callback. Without a microphone that opens, an output unit plays
/// on the speaker alone. While the user denies the microphone, VPIO gives
/// silence; the Duplex asks for the answer every second.
///
/// # Windows
///
/// WASAPI shared mode outside the communications category, where Windows
/// 10 and 11 add no echo canceller of their own (Unverified), with the
/// microphone in raw mode where the device offers it, and a `Canceller`
/// unless the Choice turns echo cancellation off. When a device comes or
/// goes, or a default communications device
/// changes, the Duplex opens streams on the new devices and keeps the
/// callback. Streams whose speaker or microphone stops working are replaced
/// too, at most once a second; until then a failed microphone gives
/// silence and the speaker plays on. A microphone that Windows refuses to
/// open for lack of access counts as denied.
///
/// # iOS
///
/// VPIO in an AVAudioSession for voice chat that lets other apps' audio
/// play on, bypassed as on macOS. iOS lets an app steer the output only through the session, so
/// the outputs are the receiver, the speaker and the connected headsets,
/// and a chosen output may not run; `Switched` reports what does.
///
/// The app must, before `open`:
/// 1. Declare NSMicrophoneUsageDescription in Info.plist. Unverified: iOS
///    ends an app without it at the first microphone access.
/// 2. Leave the prompt for the microphone to iOS, which shows it the first
///    time a Duplex starts, or ask earlier with AVAudioApplication's
///    requestRecordPermission. Without permission, the Duplex ran in the
///    simulator and the microphone gave silence; `Microphone` says so.
/// 3. Declare `audio` in UIBackgroundModes. Unverified: without it, iOS
///    suspends the call when another app comes in front or the screen
///    locks.
///
/// It needs iOS 17, for VPIO's ducking setting. While a Duplex has a unit,
/// it owns the app's audio session. When it drops, or fails to keep a
/// unit, it deactivates the session, which also stops any other audio the
/// app runs.
///
/// # Android
///
/// Two AAudio streams for voice communication, so Android applies the echo
/// canceller and noise suppressor it configures for calls, where it has
/// them. While the Choice turns echo cancellation off, no `Canceller` runs,
/// and from Android 9 (API 28) the microphone opens for voice recognition,
/// which gets none of them. Android 8 (API 26 and 27) has no input preset
/// setter, so there the microphone opens without one. The speaker's
/// callback paces both. When a stream disconnects, such as when a headset
/// comes or goes, the Duplex opens both again and keeps the callback.
///
/// Recording needs the RECORD_AUDIO permission, which only the app can ask
/// the user for. While the user denies it, the Duplex opens the speaker
/// alone and reports `Switched` and `Microphone`. A microphone that fails to
/// open again never closes a working speaker. `Choice::output` routes the
/// call: from Android 12 (API 31) as AudioManager's communication device,
/// which also picks the microphone, so no inputs are listed and
/// `Choice::input` has no effect; before, as the device the speaker stream
/// opens. No audio mode is set: a call's mode would take the call off A2DP
/// headphones, and without one Android counts no call as active.
///
/// The voice communication settings need Android 9 (API 28). On Android 8
/// the streams open without them, so without the platform's echo
/// canceller. There, and on a device whose AcousticEchoCanceler.isAvailable
/// reports none, a `Canceller` removes the echo. isAvailable tells what the
/// device can do, not whether a stream or route has the canceller on, so
/// the process asks once and keeps the answer across routes and calls.
pub struct Duplex {
    control: Arc<Control>,
    shared: Arc<Shared>,
    follower: Option<JoinHandle<()>>,
}

impl Duplex {
    /// Returns at once. Audio starts on a thread of the Duplex, and events
    /// report the devices or the failure: about half a second later on a
    /// Mac's built-in devices, 15 to 105 ms later on the Android emulator.
    /// On iOS the thread looks at the route once a second, so an event comes
    /// up to a second after a change.
    ///
    /// `callback` then runs on a real-time audio thread until the Duplex
    /// drops: it gets mono microphone samples and fills as many stereo
    /// speaker samples, at 48 kHz. A speaker that takes only one channel
    /// plays the mix of both sides. It also gets the samples' `Mic`, which
    /// `Media::process` takes: the capture boundary's epoch for them, the
    /// unit that captured them, and whether the platform levels them. Only
    /// VPIO and Android's voice processing do, where their automatic gain control
    /// reads on, or on VPIO where it would not say. Where a `Canceller`
    /// runs, it gets the buffer that `Media::process` takes as `own`, else
    /// None. The length can change between calls. Where a `Canceller`
    /// runs, the microphone samples come 9 ms late, and less than 10 ms
    /// more for periods that are not whole 10 ms chunks.
    /// Samples it leaves unwritten play as silence. A switch silences it
    /// until the old audio has gone and the new one runs: on macOS about
    /// 1 s between built-in devices, 1.1 to 1.6 s to or from an iPhone's
    /// microphone, which once took up to 10 s to stop. When periods stop
    /// for 5 s there, the Duplex opens the unit again. On iOS, when periods
    /// stop for a second, as after an interruption such as a phone call
    /// (Unverified), the Duplex builds the session and the unit again, once
    /// a second until audio runs. From the session's notification that an
    /// interruption began until audio runs again, it reports `Interrupted`.
    ///
    /// `callback` must not block, allocate or panic. Real-time safety holds
    /// only while it does not panic: a panic allocates, and the default
    /// panic hook writes to stderr.
    ///
    /// If the microphone fails, `callback` gets silence. If `callback`
    /// panics, the speaker plays silence and it is never called again. Once
    /// `drop` returns, it never runs again and is dropped, also when the
    /// system keeps a unit or a stream it failed to close.
    ///
    /// `on_event` runs on the Duplex's thread; while it runs, no switch
    /// happens. It may drop the Duplex. Once `drop` returns, no `on_event`
    /// call starts. Dropping takes at most one callback period plus 2 s,
    /// excluding destructors of anything the app passed in (`callback`,
    /// `on_event`, their captures, and thread-locals they create on the
    /// Duplex's thread).
    ///
    /// Fails only if the system will not list devices or report their
    /// changes: CoreAudio on macOS, the device enumerator on Windows. On iOS
    /// and Android it never fails.
    ///
    /// One Duplex in the process has audio at a time. A Duplex opened while
    /// another has it starts audio once that one drops or loses it.
    ///
    /// `boundary` is the call's capture boundary: new audio crosses it
    /// before it starts, and a crossing drops the microphone samples the
    /// Duplex buffered, so nothing captured before it goes out after it.
    pub fn open(
        choice: Choice,
        boundary: Boundary,
        on_event: impl FnMut(DeviceEvent) + Send + 'static,
        callback: impl FnMut(&[f32], Mic, &mut [Stereo], Option<&mut [f32]>) + Send + 'static,
    ) -> Result<Self, DeviceError> {
        Self::start(choice, boundary, on_event, callback, backend::start)
    }

    /// `open`, on the backend that `start` makes on the Duplex's thread.
    pub(crate) fn start<B: Backend>(
        choice: Choice,
        boundary: Boundary,
        on_event: impl FnMut(DeviceEvent) + Send + 'static,
        callback: impl FnMut(&[f32], Mic, &mut [Stereo], Option<&mut [f32]>) + Send + 'static,
        start: impl FnOnce(&Arc<Control>, &Arc<Shared>, Emit) -> Result<B, DeviceError> + Send + 'static,
    ) -> Result<Self, DeviceError> {
        let shared = Arc::new(Shared::new(boundary, callback));
        let control = Arc::new(Control::new(choice));
        let (started, result) = mpsc::sync_channel(1);
        let (mine, ours) = (Arc::clone(&control), Arc::clone(&shared));
        let follower = thread::Builder::new()
            .name("howl-audio-devices".into())
            .spawn(move || {
                let emit = mine.reporter(on_event);
                let backend = match start(&mine, &ours, emit) {
                    Ok(backend) => backend,
                    Err(error) => {
                        let _ = started.send(Err(error));
                        return;
                    }
                };
                let _ = started.send(Ok(()));
                let mut follower = Follower {
                    control: mine,
                    shared: ours,
                    backend: Some(backend),
                };
                follower.run();
            })
            .expect("the OS starts a thread");
        // A closed channel means `start` panicked.
        let start = DeviceError::Os {
            step: "device thread",
            status: -1,
        };
        result.recv().unwrap_or(Err(start))?;
        Ok(Self {
            control,
            shared,
            follower: Some(follower),
        })
    }

    /// Switches to `choice` and returns at once. An event reports the
    /// result, also when the devices stay the same. A change of
    /// `cancel_echo` alone opens new audio on the same devices, silent as a
    /// switch is. Choices made before the Duplex looks again count as the
    /// last of them.
    pub fn choose(&self, choice: Choice) {
        self.control.choose(choice);
    }

    #[cfg(test)]
    pub(crate) fn changed(&self) {
        self.control.set(|state| state.changed = true);
    }
}

impl Drop for Duplex {
    fn drop(&mut self) {
        self.control.stop();
        // The gate, not the platform's teardown, guarantees that `callback`
        // never runs after this.
        self.shared.close();
        let Some(follower) = self.follower.take() else {
            return;
        };
        // `on_event` dropped the Duplex; the follower ends when it returns.
        if follower.thread().id() == thread::current().id() {
            return;
        }
        // Past the wait, the follower stops the audio alone, and no audio
        // in the process starts until it has.
        if self.control.wait_done(DROP_WAIT) {
            let _ = follower.join();
        }
    }
}

/// Owns the backend on the Duplex's thread, so device changes never wait on
/// the audio thread or on the owner.
struct Follower<B> {
    control: Arc<Control>,
    shared: Arc<Shared>,
    /// Taken in drop, before `done`.
    backend: Option<B>,
}

impl<B: Backend> Follower<B> {
    fn run(&mut self) {
        let Some(backend) = &mut self.backend else {
            return;
        };
        // The first look is a chosen one, so it comes at once.
        let mut wait = Wait {
            at: None,
            change: None,
        };
        while let Some((choice, chosen)) = self.control.next(wait) {
            wait = backend.follow(choice, chosen);
        }
    }
}

impl<B> Drop for Follower<B> {
    fn drop(&mut self) {
        // Also when `on_event` panicked.
        self.shared.close();
        // Its teardown counts toward the drop's wait, so it ends before
        // `done`.
        self.backend = None;
        self.control.set(|state| state.done = true);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    /// Reports each look, and when it drops.
    struct Probe(mpsc::Sender<Option<(Choice, bool)>>);

    impl Backend for Probe {
        fn follow(&mut self, choice: Choice, chosen: bool) -> Wait {
            let _ = self.0.send(Some((choice, chosen)));
            Wait {
                at: None,
                change: Some(Duration::ZERO),
            }
        }
    }

    impl Drop for Probe {
        fn drop(&mut self) {
            let _ = self.0.send(None);
        }
    }

    #[test]
    fn a_backend_looks_on_open_on_a_change_and_on_a_choice_and_drops_with_the_duplex() {
        let (looks, looked) = mpsc::channel();
        let duplex = Duplex::start(
            Choice::default(),
            Boundary::default(),
            |_| {},
            |_, _, _, _| {},
            move |_, _, _| Ok(Probe(looks)),
        )
        .unwrap();
        let next = || looked.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(next(), Some((Choice::default(), true)), "the first look");
        duplex.changed();
        assert_eq!(next(), Some((Choice::default(), false)), "a change");
        let choice = Choice {
            input: Some("headset".into()),
            output: None,
            ..Choice::default()
        };
        duplex.choose(choice.clone());
        assert_eq!(next(), Some((choice, true)), "a choice");
        let start = Instant::now();
        drop(duplex);
        assert!(start.elapsed() < DROP_WAIT / 2, "{:?}", start.elapsed());
        assert_eq!(looked.try_recv(), Ok(None), "the backend outlived the drop");
    }
}
