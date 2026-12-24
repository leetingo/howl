//! A share's sound: on macOS a ScreenCaptureKit stream of its own on the
//! share's filter, so the picture's capture stays as it is; on iOS from
//! the one capture that `held` keeps.

use std::ptr::NonNull;
#[cfg(target_os = "macos")]
use std::sync::Mutex;

#[cfg(target_os = "macos")]
use objc2::rc::Retained;
use objc2::runtime::AnyClass;
#[cfg(target_os = "macos")]
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::sel;
#[cfg(target_os = "macos")]
use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
use objc2_core_audio_types::{kAudioFormatFlagIsFloat, kAudioFormatFlagIsNonInterleaved};
use objc2_core_media::{CMAudioFormatDescriptionGetStreamBasicDescription, CMSampleBuffer};
use objc2_screen_capture_kit::SCStreamConfiguration;
#[cfg(target_os = "macos")]
use objc2_screen_capture_kit::{SCStream, SCStreamOutput, SCStreamOutputType};

use crate::SOUND_RATE;
#[cfg(target_os = "macos")]
use crate::screen::{Stream, filter_of};
#[cfg(target_os = "macos")]
use crate::{Error, Source};

type Out = Box<dyn FnMut(&[f32]) + Send>;

/// Where the sound goes, and the samples of the last buffer, kept to
/// reuse.
pub(crate) struct Ear {
    out: Out,
    raw: Vec<f32>,
    pcm: Vec<f32>,
}

impl Ear {
    pub(crate) fn new(out: impl FnMut(&[f32]) + Send + 'static) -> Self {
        Self {
            out: Box::new(out),
            raw: Vec::new(),
            pcm: Vec::new(),
        }
    }
}

/// Hands `sample`'s sound on.
///
/// # Safety
///
/// `sample` is an audio sample buffer.
pub(crate) unsafe fn listen(ear: &mut Ear, sample: &CMSampleBuffer) {
    // SAFETY: as the caller says.
    if unsafe { stereo(sample, &mut ear.raw, &mut ear.pcm) }.is_some() {
        (ear.out)(&ear.pcm);
    }
}

/// Has a stream carry the sound `stereo` reads, without this app's own.
pub(crate) fn ask(config: &SCStreamConfiguration) {
    // SAFETY: plain settings, on a system that has them, as `hears` says.
    unsafe {
        config.setCapturesAudio(true);
        config.setExcludesCurrentProcessAudio(true);
        config.setSampleRate(SOUND_RATE as isize);
        config.setChannelCount(2);
    }
}

#[cfg(target_os = "macos")]
define_class!(
    // SAFETY: NSObject has no subclassing rules, and the ivars do not
    // implement Drop.
    #[unsafe(super(NSObject))]
    #[name = "HowlSoundTap"]
    #[ivars = Mutex<Ear>]
    struct SoundTap;

    unsafe impl NSObjectProtocol for SoundTap {}

    unsafe impl SCStreamOutput for SoundTap {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn output(&self, _stream: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            if kind != SCStreamOutputType::Audio {
                return;
            }
            // SAFETY: an audio sample, alive for the call.
            unsafe { listen(&mut self.ivars().lock().unwrap(), sample) };
        }
    }
);

/// `sample`'s sound as interleaved stereo in `pcm`, through `raw`; `None`
/// if it is not 32-bit float at `SOUND_RATE`, as the stream was asked.
///
/// # Safety
///
/// `sample` is an audio sample buffer.
unsafe fn stereo(sample: &CMSampleBuffer, raw: &mut Vec<f32>, pcm: &mut Vec<f32>) -> Option<()> {
    // SAFETY: plain reads of a live sample, and a copy of its bytes into
    // `raw`, which holds that many.
    unsafe {
        let format = sample.format_description()?;
        let basic = CMAudioFormatDescriptionGetStreamBasicDescription(&format).as_ref()?;
        let float = basic.mFormatFlags & kAudioFormatFlagIsFloat != 0;
        if !float || basic.mBitsPerChannel != 32 || basic.mSampleRate != f64::from(SOUND_RATE) {
            return None;
        }
        let channels = (basic.mChannelsPerFrame as usize).max(1);
        let frames = usize::try_from(sample.num_samples()).ok()?;
        let block = sample.data_buffer()?;
        raw.resize(frames * channels, 0.0);
        let bytes = size_of_val(&raw[..]);
        let to = NonNull::new(raw.as_mut_ptr())?.cast();
        if block.data_length() < bytes || block.copy_data_bytes(0, bytes, to) != 0 {
            return None;
        }
        let planar = basic.mFormatFlags & kAudioFormatFlagIsNonInterleaved != 0;
        pcm.clear();
        for frame in 0..frames {
            for side in 0..2 {
                // A mono sound plays on both sides.
                let channel = side.min(channels - 1);
                let at = if planar {
                    channel * frames + frame
                } else {
                    frame * channels + channel
                };
                pcm.push(raw[at]);
            }
        }
        Some(())
    }
}

/// Captures a share's sound until dropped, which waits for the system to
/// stop it.
#[cfg(target_os = "macos")]
pub struct Hearing {
    /// Held for its drop.
    _stream: Stream<SoundTap>,
}

/// As `none::hears` says: where ScreenCaptureKit leaves this app's own
/// sound out, from macOS 13 and iOS 27 on.
pub fn hears() -> bool {
    AnyClass::get(c"SCStreamConfiguration").is_some_and(|config| {
        config.responds_to(sel!(setCapturesAudio:))
            && config.responds_to(sel!(setExcludesCurrentProcessAudio:))
    })
}

/// As `none::hear` says. A window's sound is all its app plays.
#[cfg(target_os = "macos")]
pub fn hear(source: &Source, out: impl FnMut(&[f32]) + Send + 'static) -> Result<Hearing, Error> {
    if !hears() {
        return Err(Error::Unsupported);
    }
    let filter = filter_of(source)?;
    let ear = Ear::new(out);
    // SAFETY: each object is alive and used as ScreenCaptureKit says, on
    // a system that has what it calls.
    unsafe {
        let config = SCStreamConfiguration::new();
        ask(&config);
        // The stream makes pictures whatever it is asked: the fewest and
        // smallest it may.
        config.setWidth(2);
        config.setHeight(2);
        config.setMinimumFrameInterval(objc2_core_media::CMTime::new(1, 1));
        let tap = SoundTap::alloc().set_ivars(Mutex::new(ear));
        let tap: Retained<SoundTap> = msg_send![super(tap), init];
        let stream = SCStream::initWithFilter_configuration_delegate(
            SCStream::alloc(),
            &filter.0,
            &config,
            None,
        );
        // The pictures go to the tap too, which drops them, as the stream
        // logs each one that has nowhere to go.
        for kind in [SCStreamOutputType::Audio, SCStreamOutputType::Screen] {
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(
                    ProtocolObject::from_ref(&*tap),
                    kind,
                    None,
                )
                .map_err(|e| Error::System(e.code() as i32))?;
        }
        Stream::start(stream, tap).map(|stream| Hearing { _stream: stream })
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;
    use crate::sources;

    /// What a share shows sounds as stereo at the sound rate, silent or
    /// not, until the hearing drops.
    #[test]
    fn a_shares_sound_comes_as_stereo_until_the_hearing_drops() {
        let sources = sources().expect("this process may record the screen");
        let shown = sources.into_iter().next().expect("a display or window");
        let got = Arc::new(Mutex::new(Vec::<usize>::new()));
        let into = got.clone();
        let hearing = hear(&shown.source, move |pcm| {
            into.lock().unwrap().push(pcm.len())
        })
        .unwrap();
        std::thread::sleep(Duration::from_millis(500));
        drop(hearing);
        let chunks = std::mem::take(&mut *got.lock().unwrap());
        let samples: usize = chunks.iter().sum();
        assert!(chunks.iter().all(|n| n % 2 == 0), "{chunks:?}");
        // Half a second is 48,000 samples; the stream takes a moment to
        // start.
        assert!(samples > 9_600, "{samples} samples");
        std::thread::sleep(Duration::from_millis(100));
        assert!(got.lock().unwrap().is_empty(), "nothing after the drop");
    }
}
