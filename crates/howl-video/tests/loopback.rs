//! A share's sound on Windows: what process loopback hears and leaves out.
//! The tones play at -50 dBFS, too quiet to hear in a room. They need the
//! logged-in desktop session, so run this binary through a scheduled task
//! with `/it`, not over ssh.
#![cfg(windows)]

use std::f64::consts::PI;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use std::{env, fs, process, thread};

use howl_video::{Error, Hearing, SOUND_RATE, Source, hear};

/// One at a time, so that each capture holds only its own test's tones.
static TONES: Mutex<()> = Mutex::new(());

const OURS: f64 = 997.0;
const OUTSIDE: f64 = 1499.0;
/// Where no tone plays: what the capture hears without them.
const FLOOR: f64 = 1249.0;
const WINDOW_VAR: &str = "HOWL_LOOPBACK_WINDOW";

/// A scratch folder with the tones and scripts, gone on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(test: &str) -> Self {
        let dir = env::temp_dir().join(format!("howl-loopback-{}-{test}", process::id()));
        fs::create_dir_all(&dir).unwrap();
        let scratch = Self(dir);
        scratch.wav("ours.wav", OURS);
        scratch.wav("outside.wav", OUTSIDE);
        scratch.write(
            "window.ps1",
            "param($wav)\n\
             Add-Type -AssemblyName System.Windows.Forms\n\
             $form = New-Object System.Windows.Forms.Form\n\
             [Console]::Out.WriteLine($form.Handle.ToInt64())\n\
             [Console]::Out.Flush()\n\
             [Console]::In.ReadLine() | Out-Null\n\
             (New-Object Media.SoundPlayer $wav).PlaySync()\n",
        );
        scratch.write(
            "play.ps1",
            "param($wav, $done)\n\
             (New-Object Media.SoundPlayer $wav).PlaySync()\n\
             if ($done) { New-Item -ItemType File $done | Out-Null }\n",
        );
        // Started by WMI, the player's parent is WMI's host, not this test.
        scratch.write(
            "outside.ps1",
            "param($command)\n\
             $hidden = New-CimInstance -ClassName Win32_ProcessStartup -ClientOnly \
             -Property @{ShowWindow = [uint16]0}\n\
             $r = Invoke-CimMethod -ClassName Win32_Process -MethodName Create \
             -Arguments @{CommandLine = $command; ProcessStartupInformation = $hidden}\n\
             exit $r.ReturnValue\n",
        );
        scratch.write(
            "parent.ps1",
            "param($exe, $test)\n\
             Add-Type -AssemblyName System.Windows.Forms\n\
             $form = New-Object System.Windows.Forms.Form\n\
             $env:HOWL_LOOPBACK_WINDOW = $form.Handle.ToInt64()\n\
             & $exe $test --exact --nocapture\n\
             exit $LASTEXITCODE\n",
        );
        scratch
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn write(&self, name: &str, text: &str) {
        fs::write(self.path(name), text).unwrap();
    }

    /// 3 s of a sine at -50 dBFS: 16-bit mono PCM.
    fn wav(&self, name: &str, hz: f64) {
        let frames = SOUND_RATE as usize * 3;
        let peak = 10f64.powf(-50.0 / 20.0) * f64::from(i16::MAX);
        let mut data = Vec::with_capacity(frames * 2);
        for n in 0..frames {
            let t = n as f64 / f64::from(SOUND_RATE);
            data.extend_from_slice(
                &((peak * (2.0 * PI * hz * t).sin()).round() as i16).to_le_bytes(),
            );
        }
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&SOUND_RATE.to_le_bytes());
        wav.extend_from_slice(&(SOUND_RATE * 2).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
        wav.extend_from_slice(&data);
        fs::write(self.path(name), wav).unwrap();
    }

    fn powershell(&self, script: &str) -> Command {
        let mut command = Command::new("powershell");
        command
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(self.path(script));
        command
    }

    /// Plays `outside.wav` from a process outside this test's tree, and
    /// returns the file that appears when it is done.
    fn play_outside(&self) -> PathBuf {
        let done = self.path("outside.done");
        let command = format!(
            "powershell -NoProfile -ExecutionPolicy Bypass -File \"{}\" \"{}\" \"{}\"",
            self.path("play.ps1").display(),
            self.path("outside.wav").display(),
            done.display(),
        );
        let status = self
            .powershell("outside.ps1")
            .arg(command)
            .status()
            .unwrap();
        assert!(status.success(), "Win32_Process.Create: {status}");
        done
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn until_exists(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !path.exists() {
        assert!(Instant::now() < deadline, "{} never came", path.display());
        thread::sleep(Duration::from_millis(100));
    }
}

/// What a capture got, and over how long.
struct Heard {
    samples: Vec<f32>,
    seconds: f64,
}

impl Heard {
    /// The level of a sine at `hz` in dBFS, from the left and right
    /// channels' mean through a Hann window.
    fn level(&self, hz: f64) -> f64 {
        let mono: Vec<f64> = (self.samples.as_chunks::<2>().0.iter())
            .map(|[l, r]| f64::from(l + r) / 2.0)
            .collect();
        let n = mono.len() as f64;
        let (mut re, mut im, mut gain) = (0.0, 0.0, 0.0);
        for (i, x) in mono.iter().enumerate() {
            let w = 0.5 - 0.5 * (2.0 * PI * i as f64 / n).cos();
            let phase = 2.0 * PI * hz * i as f64 / f64::from(SOUND_RATE);
            re += x * w * phase.cos();
            im -= x * w * phase.sin();
            gain += w;
        }
        20.0 * (2.0 * re.hypot(im) / gain).max(1e-12).log10()
    }

    /// The share's sound as a receiver gets it, in seconds.
    fn timeline(&self) -> f64 {
        self.samples.len() as f64 / 2.0 / f64::from(SOUND_RATE)
    }
}

/// Runs `play` while `source` is heard.
fn capture(source: &Source, play: impl FnOnce()) -> Heard {
    let samples = Arc::new(Mutex::new(Vec::new()));
    let start = Instant::now();
    let hearing = hear(source, {
        let samples = samples.clone();
        move |chunk: &[f32]| {
            assert_eq!(chunk.len() % 2, 0, "whole stereo frames");
            (samples.lock().unwrap()).extend_from_slice(chunk);
        }
    })
    .expect("process loopback starts");
    play();
    // The client drops it on a thread of its own.
    thread::spawn(move || drop::<Hearing>(hearing))
        .join()
        .unwrap();
    let seconds = start.elapsed().as_secs_f64();
    let samples = Arc::into_inner(samples)
        .expect("nothing is heard after the drop")
        .into_inner()
        .unwrap();
    Heard { samples, seconds }
}

fn report(name: &str, heard: &Heard) -> (f64, f64, f64) {
    let (ours, outside, floor) = (heard.level(OURS), heard.level(OUTSIDE), heard.level(FLOOR));
    println!(
        "{name}: ours {ours:.1} dBFS, outside {outside:.1} dBFS, floor {floor:.1} dBFS, \
         {:.2} s of sound over {:.2} s",
        heard.timeline(),
        heard.seconds,
    );
    // A receiver's timeline goes on through the silences.
    assert!(
        heard.timeline() > heard.seconds - 0.5,
        "{:.2} s of sound over {:.2} s",
        heard.timeline(),
        heard.seconds,
    );
    (ours, outside, floor)
}

#[test]
fn a_window_share_hears_its_app_and_nothing_else() {
    let _one = TONES.lock().unwrap_or_else(PoisonError::into_inner);
    let scratch = Scratch::new("window");
    let mut app: Child = (scratch.powershell("window.ps1"))
        .arg(scratch.path("ours.wav"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(app.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let hwnd: i64 = line.trim().parse().unwrap();
    let heard = capture(&Source::Window(hwnd as u32), || {
        let done = scratch.play_outside();
        writeln!(app.stdin.take().unwrap(), "go").unwrap();
        assert!(app.wait().unwrap().success());
        until_exists(&done);
    });
    let (ours, outside, floor) = report("window", &heard);
    assert!(ours > floor + 20.0, "the app's tone is heard");
    assert!(ours > outside + 20.0, "another app's tone is not");
}

#[test]
fn a_screen_share_hears_every_app_but_howl() {
    let _one = TONES.lock().unwrap_or_else(PoisonError::into_inner);
    let scratch = Scratch::new("screen");
    let heard = capture(&Source::Screen(0), || {
        let done = scratch.play_outside();
        let status = (scratch.powershell("play.ps1"))
            .arg(scratch.path("ours.wav"))
            .status()
            .unwrap();
        assert!(status.success());
        until_exists(&done);
    });
    let (ours, outside, floor) = report("screen", &heard);
    assert!(outside > floor + 20.0, "another app's tone is heard");
    assert!(
        outside > ours + 20.0,
        "a tone of Howl's process tree is not"
    );
}

/// Sharing a window of an app that Howl runs under, as a terminal or the
/// shell, would hear Howl too, and send the call's voices back to it.
#[test]
fn a_window_share_does_not_hear_an_app_howl_runs_under() {
    const NAME: &str = "a_window_share_does_not_hear_an_app_howl_runs_under";
    if let Ok(hwnd) = env::var(WINDOW_VAR) {
        let hwnd: i64 = hwnd.parse().unwrap();
        let heard = hear(&Source::Window(hwnd as u32), |_| {});
        assert!(
            matches!(heard, Err(Error::Unsupported)),
            "{:?}",
            heard.err()
        );
        return;
    }
    let scratch = Scratch::new("parent");
    let output = (scratch.powershell("parent.ps1"))
        .arg(env::current_exe().unwrap())
        .arg(NAME)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("1 passed"), "{text}");
}
