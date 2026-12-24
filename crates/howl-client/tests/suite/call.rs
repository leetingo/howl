//! A call through real clients, a real server and howl-audio's media, with
//! the test as the device: it runs each phone's callback in real time.

use std::f32::consts::TAU;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::common::TestServer;
use howl_audio::{Boundary, FRAME, Media, Mic, SAMPLE_RATE, media};
use howl_client::{
    Action, Captured, Client, Codec, Codecs, Decoding, Encoding, Failed, Heard, LayerFrame, Layout,
    Made, Server, ShareProblem, ShareSource, Update, UserId, Video, VideoFrame, Voice, Volume,
};
use tempfile::TempDir;

/// 10 ms, a common device period.
const PERIOD: usize = SAMPLE_RATE as usize / 100;

struct Phone {
    media: Media,
    /// The call's capture boundary, which a Duplex would read.
    boundary: Boundary,
    client: Client,
    /// The servers as the client last showed them.
    shown: Arc<Mutex<Vec<Server>>>,
    _dir: TempDir,
}

fn call(server: &TestServer, n: usize) -> Vec<Phone> {
    (0..n)
        .map(|i| {
            let dir = tempfile::tempdir().unwrap();
            let (media, port) = media().unwrap();
            let boundary = port.boundary();
            let shown = Arc::new(Mutex::new(Vec::new()));
            let into = shown.clone();
            let sink = move |updates: Vec<Update>| {
                for update in updates {
                    if let Update::Servers(servers) = update {
                        *into.lock().unwrap() = servers;
                    }
                }
            };
            let client = Client::start(
                dir.path(),
                Box::new(Voice::from_port(port)),
                Arc::new(ToneVideo),
                sink,
            )
            .unwrap();
            client.act(Action::SetName(format!("user {i}")));
            client.act(server.add());
            client.act(Action::SetActive(server.key()));
            client.act(Action::Connect(server.key()));
            Phone {
                media,
                boundary,
                client,
                shown,
                _dir: dir,
            }
        })
        .collect()
}

/// Shares a small picture and a 440 Hz tone at half scale in both
/// channels, each until dropped; shows nothing it watches.
struct ToneVideo;

/// Ends a fake capture's thread as it drops.
struct Stop(Arc<AtomicBool>);

impl Drop for Stop {
    fn drop(&mut self) {
        self.0.store(true, Relaxed);
    }
}

impl Encoding for Stop {
    fn keyframe(&self, _: u8) {}
}

impl Decoding for ToneVideo {
    fn decode(&mut self, _: VideoFrame) {}

    fn skim(&mut self, _: VideoFrame) -> bool {
        true
    }
}

/// Runs `step` every `every` on a thread of its own until the stop drops.
fn every(every: Duration, mut step: impl FnMut() + Send + 'static) -> Stop {
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    std::thread::spawn(move || {
        while !stopped.load(Relaxed) {
            step();
            std::thread::sleep(every);
        }
    });
    Stop(stop)
}

impl Video for ToneVideo {
    fn encodes(&self) -> Codecs {
        [Codec::H264].into_iter().collect()
    }

    fn decodes(&self) -> Codecs {
        [Codec::H264].into_iter().collect()
    }

    fn share(
        &self,
        _: &ShareSource,
        _: &Layout,
        codec: Codec,
        mut out: Captured,
    ) -> Result<Box<dyn Encoding>, ShareProblem> {
        Ok(Box::new(every(Duration::from_millis(33), move || {
            let data = vec![0; 100];
            out(Ok(Made::Frame(LayerFrame {
                layer: 0,
                size: (2, 2),
                frame: VideoFrame {
                    codec,
                    keyframe: true,
                    data,
                },
            })));
        })))
    }

    fn watch(&self, _: UserId, _: Failed) -> Box<dyn Decoding> {
        Box::new(ToneVideo)
    }

    fn hear(&self, _: &ShareSource, mut out: Heard) -> Option<Box<dyn Send>> {
        let mut clock = 0;
        Some(Box::new(every(Duration::from_millis(20), move || {
            let tone = (clock..clock + FRAME).flat_map(|t| {
                let s = 0.5 * (TAU * 440.0 * t as f32 / SAMPLE_RATE as f32).sin();
                [s, s]
            });
            out(&tone.collect::<Vec<_>>());
            clock += FRAME;
        })))
    }
}

/// Sample `t` of speech the voice gate opens on and stays open for: frames
/// 1 to 48 of howl-audio's Silero fixture, which Silero scores 0.87 or more,
/// looped at twice their level. A tone opens the gate only briefly.
fn speech(t: usize) -> f32 {
    let pcm = include_bytes!("../../../howl-audio/silero/fixture.pcm");
    let at = 2 * (FRAME + t % (48 * FRAME));
    2.0 * f32::from(i16::from_le_bytes([pcm[at], pcm[at + 1]])) / 32768.0
}

/// Runs the phones' callbacks in real time for `periods`, the first one
/// saying `speech` and the others silence, and returns the loudest sample
/// each one played.
fn talk(phones: &mut [Phone], periods: usize, clock: &mut usize) -> Vec<f32> {
    let mut loudest = vec![0.0f32; phones.len()];
    let silence = [0.0; PERIOD];
    for _ in 0..periods {
        let said: Vec<f32> = (*clock..*clock + PERIOD).map(speech).collect();
        *clock += PERIOD;
        for (i, phone) in phones.iter_mut().enumerate() {
            let mut out = [[0.0; 2]; PERIOD];
            let input = if i == 0 { &said[..] } else { &silence };
            let mic = Mic {
                epoch: phone.boundary.epoch(),
                ..Mic::default()
            };
            phone.media.process(input, mic, &mut out, None);
            let peak = out
                .as_flattened()
                .iter()
                .fold(0.0f32, |m, s| m.max(s.abs()));
            loudest[i] = loudest[i].max(peak);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    loudest
}

/// Talks until the listener hears it, for at most 10 s.
fn until_heard(phones: &mut [Phone], clock: &mut usize) -> bool {
    (0..100).any(|_| talk(phones, 10, clock)[1] > 0.25)
}

#[test]
fn a_caller_hears_the_other_and_nothing_once_the_other_mutes() {
    let server = TestServer::start(&["Lobby"]);
    let mut phones = call(&server, 2);
    let mut clock = 0;
    assert!(
        until_heard(&mut phones, &mut clock),
        "the listener heard nothing"
    );
    let loudest = talk(&mut phones, 100, &mut clock);
    assert!(loudest[1] > 0.25, "the listener heard {}", loudest[1]);
    assert!(loudest[0] < 0.01, "the talker heard {}", loudest[0]);
    // Both show the talker speaking: the talker by what its mic sends, the
    // listener by the packets that arrive. The listener's mic is open too,
    // yet hears only silence, so no one shows it speaking.
    for phone in &phones {
        let shown = phone.shown.lock().unwrap();
        let members: Vec<_> = (shown.iter())
            .flat_map(|s| &s.room.as_ref().unwrap().members)
            .map(|m| (m.name.as_str(), m.speaking))
            .collect();
        assert!(members.contains(&("user 0", true)), "{members:?}");
        assert!(members.contains(&("user 1", false)), "{members:?}");
    }

    phones[0].client.act(Action::SetMuted(true));
    // Lets the voice already sent play out: jitter delay and concealment.
    talk(&mut phones, 50, &mut clock);
    let loudest = talk(&mut phones, 100, &mut clock);
    assert_eq!(loudest[1], 0.0, "voice went out while muted");

    phones[0].client.act(Action::SetMuted(false));
    assert!(
        until_heard(&mut phones, &mut clock),
        "after unmute the listener heard nothing"
    );

    // Per-person mute (gain = 0) silences the talker for this listener alone.
    let talker_id = phones[0]
        .shown
        .lock()
        .unwrap()
        .iter()
        .flat_map(|s| &s.room.as_ref().unwrap().members)
        .find(|m| m.name == "user 0")
        .unwrap()
        .id;
    phones[1].client.act(Action::SetVolume {
        user: talker_id,
        volume: Volume { db: 0, muted: true },
    });
    talk(&mut phones, 30, &mut clock);
    let loudest = talk(&mut phones, 60, &mut clock);
    assert_eq!(loudest[1], 0.0, "muted speaker still heard");
}

/// Talks until the listener shows what `find` looks for, for at most 10 s.
fn until_shown<T>(
    phones: &mut [Phone],
    clock: &mut usize,
    find: impl Fn(&[Server]) -> Option<T>,
) -> T {
    for _ in 0..100 {
        if let Some(found) = find(&phones[1].shown.lock().unwrap()) {
            return found;
        }
        talk(phones, 10, clock);
    }
    panic!("the listener never showed it");
}

/// The talker, muted, shares; the listener hears the share's sound through
/// its mixer, but not while deafened, at a share volume of mute, or once
/// the talker turns the share's sound off.
#[test]
fn a_watcher_hears_the_shares_sound_with_the_call() {
    let server = TestServer::start(&["Lobby"]);
    let key = server.key();
    let mut phones = call(&server, 2);
    let mut clock = 0;
    phones[0].client.act(Action::SetMuted(true));
    let members = |shown: &[Server]| {
        let room = shown.first()?.room.as_ref()?;
        Some(room.members.iter().find(|m| m.name == "user 0")?.clone())
    };
    let ann = until_shown(&mut phones, &mut clock, members);
    phones[0].client.act(Action::Share {
        server: key,
        channel: ann.channel,
        source: ShareSource::Window(1),
    });
    let sharing = |shown: &[Server]| members(shown)?.sharing.map(|s| s.id);
    let share = until_shown(&mut phones, &mut clock, sharing);
    phones[1].client.act(Action::Watch {
        server: key,
        share: Some(share),
    });
    assert!(until_heard(&mut phones, &mut clock), "no share sound");
    let loudest = talk(&mut phones, 50, &mut clock);
    assert!(loudest[1] > 0.25, "the watcher heard {}", loudest[1]);
    assert!(loudest[0] < 0.01, "the sharer heard {}", loudest[0]);

    let silent = |phones: &mut [Phone], clock: &mut usize| {
        // Lets what the mixer holds play out first.
        talk(phones, 30, clock);
        talk(phones, 60, clock)[1]
    };
    let muted = Volume { db: 0, muted: true };
    phones[1].client.act(Action::SetShareVolume(muted));
    assert_eq!(silent(&mut phones, &mut clock), 0.0, "at a muted volume");
    phones[1]
        .client
        .act(Action::SetShareVolume(Volume::default()));
    assert!(until_heard(&mut phones, &mut clock), "unmuted");

    phones[1].client.act(Action::SetSoundOff(true));
    assert_eq!(silent(&mut phones, &mut clock), 0.0, "deafened");
    phones[1].client.act(Action::SetSoundOff(false));
    assert!(until_heard(&mut phones, &mut clock), "the sound back on");

    phones[0].client.act(Action::SetShareSound(false));
    assert_eq!(silent(&mut phones, &mut clock), 0.0, "the sound left out");
    phones[0].client.act(Action::SetShareSound(true));
    assert!(until_heard(&mut phones, &mut clock), "the sound put back");
}
