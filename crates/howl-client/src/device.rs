//! CLI voice helpers over `howl_client`'s shared `Voice` entry: device
//! listing and fuzzy query matching, `--tone`, `--meter`, and packet counts.

use std::f32::consts::TAU;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use howl_audio::{HAS_DEVICES, devices as audio_devices};
use howl_client::{
    Action, AudioDevice, AudioDirection, DeviceName, SAMPLE_RATE, Voice, VoiceControl,
};

use crate::Args;

const NONE: &str = "howl-audio has no audio device on this platform yet";

/// The device `query` names: a UID, the one device with that name, or the
/// one name that contains it, in any case.
fn find<'a>(
    all: &'a [AudioDevice],
    direction: AudioDirection,
    query: &str,
) -> Result<&'a AudioDevice, String> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Err(format!("an empty name matches every {direction:?} device"));
    }
    let matching = |matches: &dyn Fn(&AudioDevice) -> bool| -> Vec<&'a AudioDevice> {
        all.iter().filter(|device| matches(device)).collect()
    };
    let by_uid = matching(&|d| d.uid.to_lowercase() == query);
    let name = |d: &AudioDevice| d.name.given().map(str::to_lowercase);
    let by_name = matching(&|d| name(d).is_some_and(|n| n == query));
    let by_part = matching(&|d| name(d).is_some_and(|n| n.contains(&query)));
    match (by_uid.as_slice(), by_name.as_slice(), by_part.as_slice()) {
        ([device], _, _) | ([], [device], _) | ([], [], [device]) => Ok(device),
        ([], [], []) => Err(format!(
            "no {direction:?} device matches {query:?}; --list-devices lists them"
        )),
        _ => Err(format!(
            "more than one {direction:?} device matches {query:?}; give its UID from --list-devices"
        )),
    }
}

fn choose(direction: AudioDirection, query: Option<&str>) -> Result<Option<String>, String> {
    let Some(query) = query else {
        return Ok(None);
    };
    let all = audio_devices(direction).map_err(|error| error.to_string())?;
    find(&all, direction, query).map(|device| Some(device.uid.clone()))
}

/// A device's name in the CLI's lines: the system's, or its kind.
pub fn shown(name: &DeviceName) -> String {
    match name {
        DeviceName::Given(name) => name.clone(),
        DeviceName::Kind(kind) => format!("{kind:?}"),
    }
}

/// The side and the name in `/input [NAME]` or `/output [NAME]`.
fn parse(line: &str) -> Option<(AudioDirection, Option<&str>)> {
    let (key, query) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let query = Some(query.trim()).filter(|query| !query.is_empty());
    match key {
        "/input" => Some((AudioDirection::Input, query)),
        "/output" => Some((AudioDirection::Output, query)),
        _ => None,
    }
}

pub fn list() -> Result<(), Box<dyn std::error::Error>> {
    if !HAS_DEVICES {
        return Err(NONE.into());
    }
    for (title, direction) in [
        ("input", AudioDirection::Input),
        ("output", AudioDirection::Output),
    ] {
        println!("{title} devices:");
        for device in audio_devices(direction).map_err(|e| e.to_string())? {
            let mark = if device.default { '*' } else { ' ' };
            println!("  {mark} {} ({})", shown(&device.name), device.uid);
        }
    }
    Ok(())
}

/// The last callback's peaks, as f32 bits.
#[derive(Default)]
struct Peaks {
    mic: AtomicU32,
    speaker: AtomicU32,
}

/// CLI state beside the client: packet counts and per-run override control.
pub struct Call {
    control: VoiceControl,
}

/// Builds the shared `Voice` media with optional `--tone` / `--meter` tap and
/// per-run `--input` / `--output` overrides (never persisted to `howl.db`).
pub fn open(args: &Args) -> Result<(Voice, Call), Box<dyn std::error::Error>> {
    if !HAS_DEVICES {
        if args.tone || args.meter || args.input.is_some() || args.output.is_some() {
            return Err(NONE.into());
        }
        eprintln!("{NONE}: no sound, chat and presence only");
    }
    let input_override = choose(AudioDirection::Input, args.input.as_deref())?;
    let output_override = choose(AudioDirection::Output, args.output.as_deref())?;
    let tap = if args.tone || args.meter {
        let peaks = Arc::new(Peaks::default());
        let mut tap = Tap {
            tone: args.tone.then_some(0),
            scratch: vec![0.0; 4096].into(),
            peaks: peaks.clone(),
        };
        if args.meter {
            thread::spawn(move || meter(&peaks));
        }
        Some(Box::new(
            move |input: &[f32],
                  output: &mut [f32],
                  process: &mut dyn FnMut(&[f32], &mut [f32])| {
                tap.run(input, output, process)
            },
        )
            as Box<
                dyn FnMut(&[f32], &mut [f32], &mut dyn FnMut(&[f32], &mut [f32])) + Send,
            >)
    } else {
        None
    };
    let (voice, control) = Voice::with_cli(tap, input_override, output_override)?;
    Ok((voice, Call { control }))
}

impl Call {
    /// Parses `/input [NAME]` and `/output [NAME]` into a client action,
    /// which replaces any per-run CLI override for that side.
    pub fn command(&self, line: &str) -> Option<Result<Action, String>> {
        let (direction, query) = parse(line)?;
        if !HAS_DEVICES {
            return Some(Err(NONE.to_owned()));
        }
        Some(choose(direction, query).map(|uid| {
            self.control.choose(direction, uid.clone());
            match direction {
                AudioDirection::Input => Action::SetInputDevice(uid),
                AudioDirection::Output => Action::SetOutputDevice(uid),
            }
        }))
    }

    pub fn end(self) {
        if HAS_DEVICES {
            println!(
                "packets sent {}, received {}",
                self.control.sent(),
                self.control.received()
            );
        }
    }
}

/// Runs on the audio thread, so all it uses is allocated before the device
/// starts.
struct Tap {
    /// The tone's next sample, when a tone replaces the microphone.
    tone: Option<u64>,
    scratch: Box<[f32]>,
    peaks: Arc<Peaks>,
}

impl Tap {
    fn run(
        &mut self,
        input: &[f32],
        output: &mut [f32],
        process: &mut dyn FnMut(&[f32], &mut [f32]),
    ) {
        let Some(t) = &mut self.tone else {
            process(input, output);
            store_peaks(&self.peaks, input, output);
            return;
        };
        let rate = u64::from(SAMPLE_RATE);
        // The device's input slice is read-only, so the tone goes through
        // a buffer of its own, a piece at a time.
        for out in output.chunks_mut(self.scratch.len()) {
            let tone = &mut self.scratch[..out.len()];
            for s in tone.iter_mut() {
                let at = *t % rate;
                let phase = at as f32 * 440.0 / rate as f32;
                // Quiet enough for a shared room; the meter's threshold is
                // 0.05.
                *s = if at < rate / 5 {
                    0.2 * (TAU * phase).sin()
                } else {
                    0.0
                };
                *t += 1;
            }
            process(tone, out);
            store_peaks(&self.peaks, tone, out);
        }
    }
}

fn store_peaks(peaks: &Peaks, mic: &[f32], speaker: &[f32]) {
    let peak = |s: &[f32]| s.iter().fold(0.0f32, |m, x| m.max(x.abs())).to_bits();
    peaks.mic.store(peak(mic), Relaxed);
    peaks.speaker.store(peak(speaker), Relaxed);
}

fn unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

/// Polls the peaks every millisecond, so a printed time is up to one device
/// period plus 1 ms after the sound reached the callback.
fn meter(peaks: &Peaks) {
    const LOUD: f32 = 0.05;
    let (mut mic, mut speaker) = (false, false);
    loop {
        for (name, peak, loud) in [
            ("mic", &peaks.mic, &mut mic),
            ("speaker", &peaks.speaker, &mut speaker),
        ] {
            let now = f32::from_bits(peak.load(Relaxed)) > LOUD;
            if now && !*loud {
                println!("loud {name} {}", unix_ms());
            }
            *loud = now;
        }
        thread::sleep(Duration::from_millis(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(uid: &str, name: &str) -> AudioDevice {
        AudioDevice {
            uid: uid.into(),
            name: DeviceName::Given(name.into()),
            default: false,
        }
    }

    fn found(all: &[AudioDevice], query: &str) -> Result<String, String> {
        find(all, AudioDirection::Input, query).map(|device| device.uid.clone())
    }

    #[test]
    fn a_uid_wins_then_a_whole_name_then_the_one_name_that_contains_the_query() {
        let all = [
            device("usb-1", "USB Mic"),
            device("usb-2", "USB Mic Pro"),
            device("USB Mic", "Studio"),
        ];
        assert_eq!(found(&all, "usb mic"), Ok("USB Mic".into()));
        assert_eq!(found(&all, "Usb-2"), Ok("usb-2".into()));
        assert_eq!(found(&all, "stud"), Ok("USB Mic".into()));
        assert_eq!(found(&all, " pro\t"), Ok("usb-2".into()));
        let all = [device("usb-1", "USB Mic"), device("usb-2", "USB Mic Pro")];
        assert_eq!(found(&all, "usb mic"), Ok("usb-1".into()));
    }

    #[test]
    fn a_device_line_splits_at_any_whitespace() {
        let input = AudioDirection::Input;
        assert_eq!(parse("/input\tUSB  Mic"), Some((input, Some("USB  Mic"))));
        assert_eq!(
            parse("/output Speakers "),
            Some((AudioDirection::Output, Some("Speakers")))
        );
        assert_eq!(parse("/input"), Some((input, None)));
        assert_eq!(parse("/input  "), Some((input, None)));
        assert_eq!(parse("/inputs"), None);
        assert_eq!(parse("/mute"), None);
    }

    #[test]
    fn a_query_that_names_no_single_device_is_refused() {
        let twins = [device("a", "USB Mic"), device("b", "USB Mic")];
        assert!(found(&twins, "USB Mic").is_err());
        assert!(found(&twins, "mic").is_err());
        assert!(found(&twins, "none").is_err());
        let one = [device("a", "USB Mic")];
        assert!(found(&one, "").is_err());
        assert!(found(&one, "  ").is_err());
    }
}
