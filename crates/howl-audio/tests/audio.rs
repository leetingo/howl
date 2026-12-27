mod common;
use common::{Rng, distortion, encode, level};

use std::cmp::Ordering;
use std::f32::consts::{E, PI};
use std::time::Duration;

use howl_audio::{
    Decoder, Encoder, FRAME, JitterBuffer, MAX_PACKET, Mixer, OpusError, Pace, Playout,
    SAMPLE_RATE, Track, mono,
};

const AMPLITUDE: f32 = 0.5;
/// Samples in one frame, as a clock step.
const F: f64 = FRAME as f64;
const MS: f64 = SAMPLE_RATE as f64 / 1000.0;

fn sine(frame: usize) -> [f32; FRAME] {
    std::array::from_fn(|n| {
        let t = (frame * FRAME + n) as f32 / SAMPLE_RATE as f32;
        AMPLITUDE * (2.0 * PI * 440.0 * t).sin()
    })
}

/// A talker: 300 ms of tone, then 200 ms near silence, as speech alternates
/// between words and gaps.
fn speech(frame: usize) -> [f32; FRAME] {
    let mut pcm = sine(frame);
    if frame % 25 >= 15 {
        for s in &mut pcm {
            *s *= 0.001;
        }
    }
    pcm
}

/// Encodes `n` frames of a 440 Hz sine, one packet per frame.
fn packets(n: usize) -> Vec<Vec<u8>> {
    encode(&pcm(n, sine))
}

/// The first `n` frames of `frame`, back to back.
fn pcm(n: usize, frame: impl Fn(usize) -> [f32; FRAME]) -> Vec<f32> {
    (0..n).flat_map(frame).collect()
}

fn assert_full_level(frame: &[f32; FRAME], what: &str) {
    let ratio = level(frame) / (AMPLITUDE / 2f32.sqrt());
    assert!((0.8..1.25).contains(&ratio), "{what}: level {ratio}");
}

/// What `track`, a voice's, plays on each side.
fn render_voice(track: &mut Track, out: &mut [f32; FRAME]) -> bool {
    let mut played = [[9.0; 2]; FRAME];
    let playing = track.render(&mut played);
    assert!(played.iter().all(|[left, right]| left == right));
    *out = played.map(|[left, _]| left);
    playing
}

fn str(packet: &[u8]) -> &str {
    std::str::from_utf8(packet).unwrap_or("opus")
}

/// The playback clock at render `k`, in samples.
fn clock(k: usize) -> u64 {
    (k * FRAME) as u64
}

#[test]
fn a_clean_stream_plays_without_a_break() {
    let mut track = Track::new().unwrap();
    let mut out = [0.0; FRAME];
    for (seq, packet) in packets(100).iter().enumerate() {
        track.push(clock(seq), seq as u32, packet);
        // A new stream holds one frame over its first packet, in silence.
        assert_eq!(render_voice(&mut track, &mut out), seq > 0, "tick {seq}");
        // The decoder starts silent for its look-ahead, inside frame 0.
        if seq > 1 {
            assert_full_level(&out, &format!("tick {seq}"));
        }
    }
}

/// Plays a clean link for `ticks` renders and lists what each render
/// gave: a frame number, `f` for FEC, `c` for concealment, `-` for none.
/// `arrive(k)` lists the frames that land just before render `k`.
fn play(ticks: usize, fec: bool, arrive: impl Fn(usize) -> Vec<u32>) -> Vec<String> {
    let mut jitter = JitterBuffer::default();
    (0..ticks)
        .map(|k| render(&mut jitter, k, fec, &arrive(k), false))
        .collect()
}

/// As `play`, but taking every skip offered, as a player does wherever the
/// talker is quiet. A render that skips gives the frame it skipped to.
fn play_skipping(ticks: usize, fec: bool, arrive: impl Fn(usize) -> Vec<u32>) -> Vec<String> {
    let mut jitter = JitterBuffer::default();
    (0..ticks)
        .map(|k| render(&mut jitter, k, fec, &arrive(k), true))
        .collect()
}

/// Pushes `seqs` at render `k`, then renders as `play` lists it.
fn render(jitter: &mut JitterBuffer, k: usize, fec: bool, seqs: &[u32], skip: bool) -> String {
    let frame = |p: &[u8]| u32::from_le_bytes(p.try_into().unwrap());
    for &seq in seqs {
        jitter.push(clock(k), seq, &seq.to_le_bytes(), fec);
    }
    let got = match jitter.pop() {
        Some(Playout::Packet(p)) => frame(p).to_string(),
        Some(Playout::Fec(_)) => "f".into(),
        Some(Playout::Conceal) => "c".into(),
        None => return "-".into(),
    };
    match skip.then(|| jitter.skip()).flatten() {
        Some(p) => frame(p).to_string(),
        None => got,
    }
}

fn frames(seqs: std::ops::Range<usize>) -> Vec<String> {
    seqs.map(|seq| seq.to_string()).collect()
}

/// The lag of each render in frames: its tick less the frame it gave, or
/// None for one that gave no frame number.
fn lags(got: &[String]) -> Vec<Option<i64>> {
    (got.iter().enumerate())
        .map(|(k, g)| g.parse::<i64>().ok().map(|seq| k as i64 - seq))
        .collect()
}

/// Copies of old frames, as a replaying or broken sender may send, change
/// neither what plays nor when: while the stream plays, while it pauses,
/// and before its first frame plays. One a window behind can never play,
/// and one whose slot a newer frame holds is a window behind as well.
#[test]
fn old_packets_change_nothing() {
    // Talks of 600 ms with pauses of 400 ms between them.
    let talk = |k: usize| match k % 50 {
        ..30 => vec![k as u32],
        _ => vec![],
    };
    let clean = play(200, true, talk);
    let replayed = play(200, true, |k| {
        let mut seqs = talk(k);
        // Copies of frames the talker sent, or sent before the receiver
        // heard it. A packet for a frame of a pause would be its first, and
        // a first packet under a window behind counts as an arrival.
        for back in [32, 33, 300] {
            if k < back || !talk(k - back).is_empty() {
                seqs.extend([(k as u32).wrapping_sub(back as u32); 10]);
            }
        }
        seqs
    });
    assert_eq!(replayed, clean);
}

/// The most delay a buffer holds over its route's floor: 200 ms.
const CAP: usize = 10;

/// After a stall the frames held back land together. Playout picks up at
/// the delay the stall taught the buffer, capped at 200 ms, and goes on
/// without a break: the break already there is where delay costs nothing.
#[test]
fn playout_resumes_as_soon_as_a_stall_ends() {
    for stall in [10, 20, 40] {
        let back = 100 + stall;
        let got = play(back + 40, true, |k| match k {
            ..100 => vec![k as u32],
            _ if k < back => vec![],
            _ if k == back => (100..=k as u32).collect(),
            _ => vec![k as u32],
        });
        // The 99th percentile of under 200 delays leaves out only the
        // longest one, the stall's first frame, and takes the next.
        let steady = (stall - 1).min(CAP);
        // `play` deletes no frame, so what is picked up at stays. Frame 100
        // is within the cap after 10 frames, so all of them play, though
        // some were concealed. After more, the first one due does.
        let first = match stall <= CAP {
            true => 100,
            false => back - steady,
        };
        assert_eq!(
            got[back..],
            frames(first..first + 40),
            "{stall}-frame stall"
        );
    }
}

/// A voice gate's talk starts with four frames that waited for the fifth.
/// However short the pause before it, all of them play, in turn: a word
/// starts in them. After a pause of a few frames, the first of them were
/// concealed by the time they come.
#[test]
fn a_talk_after_a_short_pause_is_heard_from_its_pre_roll() {
    // Talks of a second, a second apart, until tick 650.
    let pre_roll = |opens: usize, held: usize, k: usize| match k.cmp(&opens) {
        Ordering::Less => vec![],
        Ordering::Equal => (held as u32..=k as u32).collect(),
        Ordering::Greater => vec![k as u32],
    };
    for pause in 1..30 {
        let opens = 650 + pause;
        let held = opens - pause.min(4);
        let mut jitter = JitterBuffer::default();
        let got: Vec<String> = (0..opens + 50)
            .map(|k| {
                let seqs = match k {
                    ..650 if k % 100 < 50 => pre_roll(k / 100 * 100 + 4, k / 100 * 100, k),
                    ..650 => vec![],
                    _ => pre_roll(opens, held, k),
                };
                // The track is back at the link's delay before the talk, and
                // from then on nothing taken ahead hides a frame that is lost.
                render(&mut jitter, k, true, &seqs, k < opens)
            })
            .collect();
        let played = got[opens..].iter().filter(|g| *g != "f").cloned();
        let played: Vec<String> = played.collect();
        let wanted = frames(held..held + played.len());
        assert_eq!(played, wanted, "a pause of {pause} frames");
    }
}

/// A sender that sends nothing between talks, numbering on through the
/// pause, keeps what the buffer learned of its link: each pause outlasts
/// the slots, yet the talk after it is the same stream.
#[test]
fn pauses_between_talks_keep_the_delay() {
    // Half a second of talk, then a second of nothing, twenty times over.
    // A pause is where the sender stopped, so no FEC covers it.
    let got = play(1500, false, |k| match k % 75 {
        ..25 => vec![k as u32],
        _ => vec![],
    });
    // A new stream plays a frame late until its 100th arrival; the link
    // itself has no jitter, so from the fifth talk on each one starts as
    // its first frame lands.
    for talk in 5..20 {
        let k = talk * 75;
        assert_eq!(
            got[k],
            k.to_string(),
            "talk {talk}: {:?}",
            &got[k - 2..k + 2]
        );
    }
}

/// A talk that resumes behind a longer delay, as when the route changes
/// during a pause, is heard from its first frame, not after the 10 s the
/// buffer measures over.
#[test]
fn a_talk_that_resumes_on_a_slower_route_is_heard_at_once() {
    // Frames 0..100 cross the network at once and play a frame late. The
    // sender then pauses for 18 frames, and from frame 118 on each frame
    // takes 12 frames to cross. A sender sends nothing in a pause, so frame
    // 118 carries no FEC for the frame before it.
    let got = play(250, false, |k| match k {
        ..100 => vec![k as u32],
        130.. => vec![k as u32 - 12],
        _ => vec![],
    });
    // Frame 118, the first after the pause, plays as it lands, and every
    // frame after it follows at the same lag.
    let wanted: Vec<String> = (118..238).map(|seq| seq.to_string()).collect();
    assert_eq!(got[130..], wanted);
}

/// A route 400 ms faster mid-talk overtakes the frames still on the old
/// one. Those that land after it, each with FEC for a frame lost before
/// it, say nothing of the new route, so the lag comes back to the new
/// route's within 2 s.
#[test]
fn frames_a_faster_route_overtook_hold_no_delay_with_their_fec() {
    let got = play_skipping(1050, true, |k| match k {
        20..520 => vec![k as u32 - 20],
        521..=531 if k % 2 == 1 => vec![k as u32, k as u32 - 20],
        520.. => vec![k as u32],
        _ => vec![],
    });
    let lags = lags(&got);
    assert!(
        lags[620..1040]
            .iter()
            .all(|&lag| matches!(lag, Some(0..=1))),
        "{:?}",
        &lags[520..]
    );
}

/// A talk that resumes on a faster route plays at the new delay, not at
/// the one the old route needed.
#[test]
fn a_talk_on_a_faster_route_plays_at_once() {
    let got = play(600, false, |k| match k {
        8..508 => vec![k as u32 - 8],
        570.. => vec![k as u32],
        _ => vec![],
    });
    let wanted: Vec<String> = (570..600).map(|seq| seq.to_string()).collect();
    assert_eq!(got[570..], wanted);
}

/// A talk whose first frames come in behind a later one, as when the
/// network reorders them, is heard from its first frame. Their delay
/// raises the target, so the frame due steps back to them.
#[test]
fn a_talk_whose_first_frames_come_late_is_heard_from_its_first() {
    // A new stream: under 100 arrivals, so the target is the most delay
    // any frame had. The talk after the pause starts at frame 70, and
    // frames 70 and 71 land after 72, 3 and 2 frames late.
    let got = play(90, false, |k| match k {
        ..40 => vec![k as u32],
        72 => vec![72],
        73 => vec![70, 71, 73],
        74.. => vec![k as u32],
        _ => vec![],
    });
    let wanted: Vec<String> = (70..87).map(|seq| seq.to_string()).collect();
    assert_eq!(got[73..], wanted, "{:?}", &got[70..]);
}

/// A talk on a route 8 or 12 frames slower than the delay measured, its
/// first two frames landing in one tick. The older one is heard, and the
/// lag it sets lets the frames after it come in time. At 12, past the
/// 200 ms cap, the older one starts a route.
#[test]
fn a_talk_on_a_slower_route_starts_at_its_oldest_frame() {
    for slower in [8, 12] {
        let got = play(560, false, |k| match k {
            ..500 => vec![k as u32],
            530 => vec![(530 - slower) as u32, (531 - slower) as u32],
            532.. => vec![(k - slower) as u32],
            _ => vec![],
        });
        let wanted: Vec<String> = (530 - slower..560 - slower)
            .map(|seq| seq.to_string())
            .collect();
        assert_eq!(got[530..], wanted, "{slower} frames slower");
    }
    // Past the cap the older one starts a route, which holds a frame of
    // margin while young, so a player taking every skip deletes none of it.
    for slower in [12, 32, 50] {
        let got = play_skipping(630, false, |k| match k {
            ..500 => vec![k as u32],
            570 => vec![(570 - slower) as u32, (571 - slower) as u32],
            572.. => vec![(k - slower) as u32],
            _ => vec![],
        });
        assert_eq!(
            got[570..],
            frames(570 - slower..630 - slower),
            "{slower} frames slower"
        );
    }
}

/// A talk that goes on a window or more behind the schedule is heard whole
/// from its first tick: after a pause on a route 640 ms or more slower, or
/// from a sender that stalled 640 ms and numbers on. Its first frame is
/// newer than any before and later than the cap, so it starts a route
/// that makes it due at once. A stalled sender's first 6 frames were
/// concealed before the stall showed, so they are gone, as after a shorter
/// stall.
#[test]
fn a_talk_a_window_behind_the_schedule_is_heard() {
    // (frames on time, tick the talk goes on, frames behind)
    let cases = [
        (500, 550, 32),
        (500, 550, 40),
        (500, 570, 32),
        (500, 570, 50),
        (100, 132, 32),
    ];
    for (sent, back, behind) in cases {
        let got = play(back + 100, false, |k| match k {
            _ if k < sent => vec![k as u32],
            _ if k >= back => vec![(k - behind) as u32],
            _ => vec![],
        });
        let wanted: Vec<String> = (back - behind..back + 100 - behind)
            .map(|seq| match seq < sent + 6 {
                true => "-".to_string(),
                false => seq.to_string(),
            })
            .collect();
        assert_eq!(got[back..], wanted, "{behind} frames behind");
    }
}

/// A packet a window behind the schedule that is no newer than the frames
/// received is a straggler or a copy, even one never received before: it
/// neither plays nor starts the stream over.
#[test]
fn a_straggler_a_window_late_is_dropped() {
    // Frames 100 to 105 are lost, and the talk pauses after frame 109.
    // Frame 105 lands at tick 137, and a copy of frame 109 at tick 141:
    // each exactly a window behind the frame due.
    let talk = |k: usize| match k {
        ..100 | 106..110 => vec![k as u32],
        _ => vec![],
    };
    let clean = play(180, false, talk);
    let late = play(180, false, |k| match k {
        137 => vec![105],
        141 => vec![109],
        _ => talk(k),
    });
    assert_eq!(late, clean);
    assert!(clean[117..].iter().all(|s| s == "-"));
}

/// A talk whose first packet is lost is heard from its first frame, through
/// the FEC in the packet after it.
#[test]
fn a_talk_whose_first_packet_is_lost_starts_with_its_fec() {
    let got = play(540, true, |k| match k {
        ..500 | 531.. => vec![k as u32],
        _ => vec![],
    });
    assert_eq!(got[530..534], ["-", "f", "531", "532"]);
}

/// A route 8 frames slower mid-talk lifts the floor once the last 100
/// frames came by it, and the delays counted over the old floor count from
/// the new one: the lag ends at 8 frames, not 16.
#[test]
fn a_route_that_slows_mid_talk_counts_its_slowing_once() {
    let got = play_skipping(1100, true, |k| match k {
        ..500 => vec![k as u32],
        508.. => vec![k as u32 - 8],
        _ => vec![],
    });
    let lags = lags(&got);
    assert!(
        lags[700..].iter().all(|&lag| lag == Some(8)),
        "{:?}",
        &lags[500..]
    );
}

/// The floor follows a slower route within about 2 s, so jitter on it
/// counts from its own floor. Two to six seconds after the route slows by
/// 8 frames, one frame in ten lands 4 frames later still: most play.
#[test]
fn jitter_on_a_route_that_slowed_counts_from_its_floor() {
    let late = |seq: usize| (620..800).contains(&seq) && seq.is_multiple_of(10);
    let got = play_skipping(950, false, |k| {
        (0..=k.min(899))
            .filter(|&seq| {
                let delay = match (seq < 500, late(seq)) {
                    (true, _) => 0,
                    (false, false) => 8,
                    (false, true) => 12,
                };
                seq + delay == k
            })
            .map(|seq| seq as u32)
            .collect()
    });
    let heard = (620..800)
        .filter(|&seq| late(seq) && got.contains(&seq.to_string()))
        .count();
    assert!(heard >= 9, "{heard} of 18 late frames heard");
}

/// A talk that resumes on a slower route plays its first frame at once on
/// a link with jitter too: the new route keeps the jitter learned, and the
/// first frame counts as its latest, not its quickest.
#[test]
fn a_talk_on_a_slower_route_keeps_the_jitter_learned() {
    // One frame in twenty lands 5 frames late, so the target is 5 frames
    // over the floor.
    let got = play(600, false, |k| match k {
        ..500 => (k.saturating_sub(5)..=k)
            .filter(|&seq| match seq % 20 == 7 {
                true => seq + 5 == k,
                false => seq == k,
            })
            .map(|seq| seq as u32)
            .collect(),
        570.. => vec![k as u32 - 12],
        _ => vec![],
    });
    assert_eq!(got[570..590], frames(558..578));
}

/// A 20-frame stall teaches 200 ms of delay, and taking every skip keeps
/// it: the lag stays at the cap.
#[test]
fn a_stall_teaches_its_delay_to_a_player_that_skips() {
    let got = play_skipping(800, true, |k| match k {
        ..500 => vec![k as u32],
        500..520 => vec![],
        520 => (500..=520).collect(),
        _ => vec![k as u32],
    });
    let lags = lags(&got);
    assert!(
        lags[560..].iter().all(|&lag| lag == Some(CAP as i64)),
        "{:?}",
        &lags[520..]
    );
}

/// The cap holds for what plays, not only where a talk resumes. Frame 504
/// lands with 510 after a pause, 16 frames late, and starts a route; the
/// frames after it land on time and pull the floor back down to 0. With no
/// skip taken, the frames that would play more than 200 ms late are
/// dropped, and the ones after them play on.
#[test]
fn no_frame_plays_later_than_the_cap_after_the_floor_falls() {
    // Before the pause one frame in ten lands `late` frames late. On a clean
    // link the frames from 500 that land at tick 521 lift the target to the
    // cap. Jitter of 7 frames holds it 3 frames under, where the frames
    // from 511 leave it.
    for (late, back) in [(0, 500), (7, 511)] {
        let sent = |seq: usize| seq + late * usize::from(seq % 10 == 7);
        // Frame 0 lands `phase` samples into tick 0, so every pop after it
        // plays that much after its tick: a callback seldom starts on a
        // frame's send time.
        for phase in [0, 1, 480, 959] {
            let mut jitter = JitterBuffer::default();
            jitter.push(clock(0) + phase as u64, 0, &0u32.to_le_bytes(), false);
            let got: Vec<String> = (0..600)
                .map(|k| {
                    let seqs: Vec<u32> = match k {
                        520 => vec![504, 510],
                        521 => (back..=521).collect(),
                        522.. => vec![k as u32],
                        _ => (1..500).filter(|&seq| sent(seq as usize) == k).collect(),
                    };
                    render(&mut jitter, k, false, &seqs, false)
                })
                .collect();
            let delays: Vec<Option<i64>> = (lags(&got).iter())
                .map(|lag| lag.map(|lag| lag * FRAME as i64 + phase))
                .collect();
            assert!(
                (delays[521..].iter()).all(|d| d.is_some_and(|d| d <= (CAP * FRAME) as i64)),
                "{late} late, phase {phase}: {:?}",
                &delays[520..540]
            );
        }
    }
}

/// A young route's floor rises to what it measured at its 100th arrival.
/// Frame 558 lands 10 samples after the rest of a talk on a route 12
/// frames slower, and starts the route a frame of margin under itself. A
/// floor left there would count that route's frames 10 samples under a
/// frame over it, a frame of lag that would last on the faster route after.
#[test]
fn a_young_route_takes_its_measured_floor_at_its_100th_arrival() {
    let mut jitter = JitterBuffer::default();
    let got: Vec<String> = (0..850)
        .map(|k| {
            if k == 570 {
                jitter.push(clock(k) + 10, 558, &558u32.to_le_bytes(), false);
            }
            let seqs: Vec<u32> = match k {
                ..500 | 720.. => vec![k as u32],
                571..720 => vec![k as u32 - 12],
                _ => vec![],
            };
            render(&mut jitter, k, false, &seqs, true)
        })
        .collect();
    let lags = lags(&got);
    assert!(
        lags[740..840].iter().all(|&lag| lag == Some(0)),
        "{:?}",
        &lags[720..]
    );
}

/// A new stream's 100th arrival still counts each delay before it over the
/// floor it lowers. Frames 0 to 98 cross in 15 frames and frame 114 at
/// once, so the 15 frames count as jitter, which holds the lag at the cap.
#[test]
fn a_floor_that_falls_at_the_100th_arrival_counts_the_delays_before_it() {
    let got = play_skipping(300, false, |k| match k {
        15..114 => vec![k as u32 - 15],
        114.. => vec![k as u32],
        _ => vec![],
    });
    let lags = lags(&got);
    assert!(
        lags[140..250].iter().all(|&lag| lag == Some(CAP as i64)),
        "{:?}",
        &lags[114..]
    );
}

/// After a stall that loses all but a few frames, a silent track picks up
/// at the oldest one that plays within 200 ms of the route's floor. An
/// older one would hold the talk behind it over that cap.
#[test]
fn a_stall_resumes_no_later_than_the_cap() {
    // A clean link. Frame 509 starts a route, and 540 brings its floor
    // back down. The route is young, so the live frame plays a frame after
    // it lands, and 509 never plays.
    let got = play(560, false, |k| match k {
        ..500 | 541.. => vec![k as u32],
        540 => vec![509, 540],
        _ => vec![],
    });
    let wanted: Vec<String> = std::iter::once("-".to_string())
        .chain((540..559).map(|seq| seq.to_string()))
        .collect();
    assert_eq!(got[540..], wanted);
    // One frame in ten lands 2 frames late, so the target is 2 frames over
    // the floor. The cap still counts from the floor.
    let got = play(541, false, |k| {
        let mut seqs: Vec<u32> = match k {
            ..500 if k % 10 != 5 => vec![k as u32],
            540 => vec![509, 528, 529, 530, 540],
            _ => vec![],
        };
        if (7..502).contains(&k) && k % 10 == 7 {
            seqs.push(k as u32 - 2);
        }
        seqs
    });
    assert_eq!(got[540], (540 - CAP).to_string());
}

/// A talk whose first frame lands together with a later one is heard from
/// its first frame, though the frame between them is lost.
#[test]
fn a_talk_after_a_pause_keeps_a_frame_before_a_loss() {
    let got = play(135, false, |k| match k {
        ..100 => vec![k as u32],
        130 => vec![128, 130],
        _ => vec![],
    });
    assert_eq!(got[129..133], ["-", "128", "c", "130"]);
}

#[test]
fn one_packet_plays() {
    let mut track = Track::new().unwrap();
    let mut out = [0.0; FRAME];
    track.push(clock(0), 7, &packets(1)[0]);
    assert!(
        !render_voice(&mut track, &mut out),
        "a new stream waits a frame"
    );
    assert!(render_voice(&mut track, &mut out), "the only packet plays");
    assert!(level(&out) > 0.0);
}

#[test]
fn random_loss_is_repaired_with_fec() {
    const N: usize = 500;
    let packets = packets(N);
    let seq_of = |packet: &[u8]| packets.iter().position(|p| p == packet).unwrap();
    let mut rng = Rng(0x5eed);
    let lost: Vec<bool> = (0..N).map(|seq| seq > 0 && rng.percent(5)).collect();
    let mut track = Track::new().unwrap();
    let mut jitter = JitterBuffer::default();
    let mut decoder = Decoder::new().unwrap();
    let (mut out, mut expected) = ([0.0; FRAME], [0.0; FRAME]);
    let (mut fec, mut concealed, mut quiet, mut faded) = (0, 0, 0, 0);
    // Frames played from their own packet, in a row.
    let mut clean = 0;
    let mut played: Vec<usize> = Vec::new();
    for seq in 0..N {
        if !lost[seq] {
            track.push(clock(seq), seq as u32, &packets[seq]);
            jitter.push(clock(seq), seq as u32, &packets[seq], true);
        }
        render_voice(&mut track, &mut out);
        let frame = match jitter.pop() {
            Some(Playout::Packet(packet)) => {
                clean += 1;
                decoder.decode(packet, &mut expected).unwrap();
                Some(seq_of(packet))
            }
            Some(Playout::Fec(next)) => {
                clean = 0;
                fec += 1;
                decoder.decode_fec(next, &mut expected).unwrap();
                Some(seq_of(next) - 1)
            }
            Some(Playout::Conceal) => {
                clean = 0;
                concealed += 1;
                decoder.conceal_speech(&mut expected).unwrap();
                None
            }
            None if seq == 0 => None,
            None => panic!("tick {seq}: the stream stopped"),
        };
        assert_eq!(
            out, expected,
            "tick {seq}: the track plays what the buffer says"
        );
        let level = level(&out) / (AMPLITUDE / 2f32.sqrt());
        // Frame 0 plays at tick 1 and starts silent for the decoder's
        // look-ahead.
        quiet += usize::from(level <= 0.2 && seq > 1);
        faded += usize::from(level <= 0.8 && seq > 1);
        // The frames right after a loss still blend into it.
        if clean >= 3 {
            assert_full_level(&out, &format!("tick {seq}"));
        }
        played.extend(frame);
    }
    assert!(
        played.windows(2).all(|w| w[0] < w[1]),
        "out of order: {played:?}"
    );
    let repairable = (0..N - 1).filter(|&s| lost[s] && !lost[s + 1]).count();
    assert!(repairable > 10, "the seed loses too little: {repairable}");
    // The buffer learns from the first loss that one frame of delay buys it
    // the next packet's FEC, and repairs every later one.
    assert!(
        fec >= repairable - 1,
        "{fec} of {repairable} losses repaired"
    );
    // The first loss is concealed: the buffer has yet to measure that it
    // needs FEC headroom.
    assert!(concealed <= 3, "{concealed} frames concealed");
    assert!(quiet <= 3, "{quiet} renders came out near silent");
    assert!(faded <= 4, "{faded} renders came out below full level");
}

#[test]
fn reordered_duplicate_and_late_packets_keep_the_order() {
    const N: u32 = 200;
    let packet = |seq: u32| seq.to_le_bytes();
    let mut rng = Rng(42);
    // Each packet comes up to one frame late, and a frame's packets come in
    // any order.
    let mut arrivals = vec![Vec::new(); N as usize + 1];
    for seq in 0..N {
        let late = usize::from(seq > 0 && rng.percent(50));
        arrivals[seq as usize + late].push(seq);
    }
    let mut jitter = JitterBuffer::default();
    let mut played = Vec::new();
    for (tick, seqs) in arrivals.iter_mut().enumerate() {
        if rng.percent(50) {
            seqs.reverse();
        }
        for &seq in seqs.iter() {
            jitter.push(clock(tick), seq, &packet(seq), true);
            jitter.push(clock(tick), seq, b"duplicate", true);
        }
        // A packet already played must not be played again, even one in
        // fifty that comes 620 ms late, just inside the window the buffer
        // holds.
        if tick > 2 {
            jitter.push(clock(tick), (tick - 2) as u32, b"late", true);
        }
        if tick > 31 && tick % 50 == 0 {
            jitter.push(clock(tick), (tick - 31) as u32, b"very late", true);
        }
        if let Some(Playout::Packet(p)) = jitter.pop() {
            assert_eq!(p.len(), 4, "tick {tick}: played {:?}", str(p));
            played.push(u32::from_le_bytes(p.try_into().unwrap()));
        }
    }
    assert!(played.len() > 190, "only {} frames played", played.len());
    assert!(
        played.windows(2).all(|w| w[0] < w[1]),
        "out of order: {played:?}"
    );
}

#[test]
fn a_gap_keeps_the_frames_that_already_arrived() {
    let packet = |seq: u32| seq.to_le_bytes();
    let mut jitter = JitterBuffer::default();
    let mut played = Vec::new();
    for tick in 0..40u32 {
        match tick {
            // The speaker talks for 200 ms, pauses for 300 ms, then talks
            // again. Sequence numbers count frames, so the pause leaves a
            // gap of 15 in them, and the link hands over the first three
            // frames after it at once.
            0..=9 | 28.. => jitter.push(clock(tick as usize), tick, &packet(tick), true),
            26 => {
                for seq in 25..28 {
                    jitter.push(clock(26), seq, &packet(seq), true);
                }
            }
            _ => {}
        }
        if let Some(Playout::Packet(p)) = jitter.pop() {
            played.push(u32::from_le_bytes(p.try_into().unwrap()));
        }
    }
    let wanted: Vec<u32> = (0..10).chain(25..38).collect();
    assert_eq!(played, wanted, "the pause cost frames");
}

#[test]
fn a_silent_speaker_stops_the_track() {
    let packets = packets(10);
    let mut track = Track::new().unwrap();
    let mut out = [0.0; FRAME];
    for (seq, packet) in packets.iter().enumerate() {
        track.push(clock(seq), seq as u32, packet);
        assert_eq!(render_voice(&mut track, &mut out), seq > 0, "tick {seq}");
    }
    // Frame 9 plays at tick 10. Opus conceals the pause for six frames,
    // the last of its own sound, and then the track reports that it has
    // nothing to play.
    assert!(render_voice(&mut track, &mut out), "frame 9");
    let quiet = (11..40).position(|_| !render_voice(&mut track, &mut out));
    assert_eq!(quiet, Some(6), "the track played on for {quiet:?} frames");
    assert!(out.iter().all(|&s| s == 0.0));
    // The talk resumes at frame 40. Frame 39 is due at tick 40, under the
    // margin a stream holds for its first 100 arrivals. Its sender sent
    // nothing, and packet 40 carries no FEC for it, so tick 40 stays silent.
    for seq in 40..50 {
        track.push(clock(seq), seq as u32, &packets[seq % 10]);
        assert_eq!(render_voice(&mut track, &mut out), seq > 40, "tick {seq}");
    }
}

/// A frame taken ahead to give delay back is sound like any other, so a
/// loss right after it is concealed, not silenced.
#[test]
fn a_loss_right_after_a_frame_taken_ahead_is_concealed() {
    let stream = packets(100);
    // A first packet carries no FEC: the encoder had no frame before it.
    let lone = &packets(1)[0];
    let mut track = Track::new().unwrap();
    let mut out = [0.0; FRAME];
    for k in 0..105 {
        match stream.get(k) {
            Some(packet) => track.push(clock(k), k as u32, packet),
            None if k == 104 => track.push(clock(k), 104, lone),
            None => {}
        }
        render_voice(&mut track, &mut out);
    }
    // Frames 100 to 103 are lost. Tick 104 conceals the fourth of them, and
    // cuts from it into frame 104, taken ahead. The frames after
    // it are lost as well, and get the six concealment frames in full.
    assert!(level(&out) > AMPLITUDE / 4.0, "frame 104: {}", level(&out));
    assert!(render_voice(&mut track, &mut out), "tick 105 went silent");
    assert!(level(&out) > 0.0);
    for k in 106..111 {
        assert!(render_voice(&mut track, &mut out), "tick {k} went silent");
    }
    assert!(
        !render_voice(&mut track, &mut out),
        "tick 111 concealed a seventh frame"
    );
}

/// A share's 1 kHz tone as its track plays it, the left side: frame `k` has
/// the peak `amp(k)`, its picture's delay is `picture(k)` in ms, and frame
/// `late` comes a tick late.
fn play_share(
    frames: usize,
    amp: impl Fn(usize) -> f32,
    picture: impl Fn(usize) -> u64,
    late: Option<usize>,
) -> Vec<f32> {
    let mut encoder = Encoder::share().unwrap();
    let mut buf = [0; MAX_PACKET];
    let mut packet = |k: usize| {
        let pcm: Vec<f32> = (0..FRAME)
            .flat_map(|i| {
                let t = (k * FRAME + i) as f32 / SAMPLE_RATE as f32;
                [amp(k) * (2.0 * PI * 1000.0 * t).sin(); 2]
            })
            .collect();
        let len = encoder.encode(&pcm, &mut buf).unwrap();
        buf[..len].to_vec()
    };
    let packets: Vec<Vec<u8>> = (0..frames).map(&mut packet).collect();
    let mut track = Track::share().unwrap();
    let mut heard = Vec::new();
    for k in 0..frames {
        let picture = Duration::from_millis(picture(k));
        track.set_pace(Pace::Share { picture });
        let held = late.filter(|&late| late + 1 == k);
        let on_time = (late != Some(k)).then_some(k);
        for seq in held.into_iter().chain(on_time) {
            track.push(clock(k), seq as u32, &packets[seq]);
        }
        let mut out = [[0.0; 2]; FRAME];
        track.render(&mut out);
        heard.extend(out.map(|[left, _]| left));
    }
    heard
}

/// A share gives delay back from its quiet sound alone: the beeps in a hum
/// last as long where its picture's delay falls among them as where it
/// holds.
#[test]
fn a_share_that_gives_delay_back_keeps_its_beeps() {
    for phase in 0..10 {
        let amp = |k: usize| match (180..380).contains(&k) && k % 10 == phase {
            true => 0.5,
            false => 0.01 + 0.002 * (k * 7 % 5) as f32,
        };
        let energy = |picture: &dyn Fn(usize) -> u64| {
            let heard = play_share(400, amp, picture, None);
            heard.iter().map(|s| f64::from(s * s)).sum::<f64>()
        };
        let held = energy(&|_| 80);
        let fell = energy(&|k| if k < 200 { 80 } else { 0 });
        let kept = fell / held;
        assert!((0.99..1.01).contains(&kept), "phase {phase}: {kept:.3}");
    }
}

/// Music whose quiet lasts one frame at a time gives the delay back too: a
/// share whose picture's delay fell plays in step with one that never lagged.
#[test]
fn a_share_with_short_quiets_catches_up_with_its_picture() {
    let amp = |k: usize| if k % 10 == 5 { 0.01 } else { 0.5 };
    let end = |picture: &dyn Fn(usize) -> u64| {
        let heard = play_share(500, amp, picture, None);
        let levels = heard[400 * FRAME..].chunks(FRAME / 4).map(level);
        levels.map(|l| l < 0.1).collect::<Vec<_>>()
    };
    let fell = end(&|k| if k < 200 { 80 } else { 0 });
    assert!(fell.contains(&true), "no quiet to go by");
    assert_eq!(fell, end(&|_| 0));
}

/// Loud music gives nothing back, so the frame of margin it started with is
/// still there for a frame that comes late: nobody hears that it did.
#[test]
fn a_loud_share_keeps_its_margin_for_a_late_frame() {
    let louder = |k: usize| 0.3 + 0.001 * k as f32;
    let play = |late| play_share(150, louder, |_| 0, late);
    assert!(play(Some(130)) == play(None));
}

#[test]
fn sequence_numbers_wrap_without_a_break() {
    let packet = |seq: u32| seq.to_le_bytes();
    let first = u32::MAX - 20;
    let mut jitter = JitterBuffer::default();
    let mut played = 0u32;
    // One more tick than packets: the stream lags a frame.
    for k in 0..101 {
        let seq = first.wrapping_add(k);
        if k < 100 {
            jitter.push(clock(k as usize), seq, &packet(seq), true);
        }
        if let Some(Playout::Packet(p)) = jitter.pop() {
            let got = u32::from_le_bytes(p.try_into().unwrap());
            assert_eq!(got, first.wrapping_add(played), "frame {k}");
            played += 1;
        }
    }
    assert_eq!(played, 100, "the wrap lost frames");
}

/// A stream measures its delay from its own first frame. A track whose
/// clock ran a while before its first packet keeps the frame of margin a
/// new stream holds, and its second frame, a tick late, still plays.
#[test]
fn a_stream_that_starts_late_on_the_clock_keeps_its_margin() {
    let got = play(40, false, |k| match k {
        20 => vec![0],
        22 => vec![1, 2],
        23.. => vec![k as u32 - 20],
        _ => vec![],
    });
    assert_eq!(
        got[20..],
        ["-".to_string()]
            .into_iter()
            .chain(frames(0..19))
            .collect::<Vec<_>>()
    );
}

/// A sender whose numbers wrapped and then jumped ahead starts a new
/// stream. A frame of the old one that comes after the jump is a window
/// behind it and never plays again.
#[test]
fn a_jump_after_a_wrap_replays_nothing() {
    let first = u32::MAX - 10;
    let got = play(45, false, |k| match k {
        ..30 => vec![first.wrapping_add(k as u32)],
        30 => vec![60],
        // Frame 15 played at tick 27.
        35 => vec![15],
        _ => vec![],
    });
    assert_eq!(got.iter().filter(|g| *g == "15").count(), 1, "{got:?}");
}

/// Any mix of pauses, losses, copies, stragglers and jumps ahead, across a
/// wrap, plays each frame at most once and in order.
#[test]
fn frames_play_once_and_in_order_whatever_comes() {
    let frame = |p: &[u8]| u32::from_le_bytes(p.try_into().unwrap());
    let mut rng = Rng(0xF00D);
    for run in 0..500 {
        let mut jitter = JitterBuffer::default();
        let mut seq = u32::MAX - rng.next() % 100;
        let (mut sent, mut pause, mut last) = (Vec::new(), 0, None::<u32>);
        for k in 0..200 {
            let mut seqs = Vec::new();
            if pause > 0 {
                pause -= 1;
            } else {
                match rng.next() % 100 {
                    ..65 => seqs.push(seq),
                    65..75 => pause = rng.next() % 10,
                    75..90 => {
                        seqs.push(seq);
                        if !sent.is_empty() {
                            seqs.push(sent[rng.next() as usize % sent.len()]);
                        }
                    }
                    90..95 => {
                        seq = seq.wrapping_add(32 + rng.next() % 200);
                        seqs.push(seq);
                    }
                    _ => seqs.extend([seq, seq]),
                }
            }
            seq = seq.wrapping_add(1);
            for s in seqs {
                jitter.push(clock(k), s, &s.to_le_bytes(), rng.percent(50));
                sent.push(s);
            }
            if sent.len() > 64 {
                sent.drain(..sent.len() - 64);
            }
            let got = match jitter.pop() {
                Some(Playout::Packet(p)) => frame(p),
                Some(Playout::Fec(p)) => frame(p).wrapping_sub(1),
                _ => continue,
            };
            let back = last.is_some_and(|l| got.wrapping_sub(l) as i32 <= 0);
            assert!(!back, "run {run}, tick {k}: {got} after {last:?}");
            last = Some(got);
        }
    }
}

/// One sender, one network, one buffer, on the receiver's playback clock.
struct Link {
    /// Receiver samples per sender frame: the clocks differ.
    period: f64,
    base_ms: f64,
    /// Jitter over the link's floor: nine packets in ten land inside `knee`
    /// ms of it, the rest spread to `tail`.
    knee: f64,
    tail: f64,
    /// Chance per frame of losing a run of up to six frames.
    loss: f64,
    /// (from, until) in seconds for each stretch where the link spikes
    /// every 1 to 5 s.
    rough: &'static [(f64, f64)],
    /// (second, length in ms) for a stall of the link's own.
    stalls: &'static [(f64, f64)],
    /// (second, ms) for each route change: the delay it adds from then on.
    shifts: &'static [(f64, f64)],
    frames: usize,
}

impl Link {
    /// What the routes changed add to frame `seq`'s delay, in ms.
    fn shift(&self, seq: usize) -> f64 {
        let at = seq as f64 * 0.02;
        self.shifts.iter().filter(|s| at >= s.0).map(|s| s.1).sum()
    }
}

/// Spike sizes in ms, the deciles of every stretch over 20 ms in the six
/// traces: 752 frames in 282 stretches out of 360 000 packets.
const SPIKE: [f64; 11] = [
    20.1, 23.3, 27.8, 34.6, 41.2, 48.7, 57.8, 66.3, 79.2, 92.0, 130.2,
];
/// How many frames in a row a spike holds back, in the measured shares:
/// a third are single, a tenth run to five, and one stretch in fifty, here
/// one in 21, is long enough to outlast concealment.
const SPIKE_RUN: [usize; 21] = [
    1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 3, 3, 3, 3, 3, 4, 4, 4, 5, 5, 9,
];

/// When each frame reaches the receiver, on its playback clock.
fn arrivals(link: &Link, rng: &mut Rng) -> Vec<(f64, u32)> {
    // What each spike adds to the frames it holds back. A queue drains in
    // order, so the first frame of a stretch waits longest.
    let mut extra = vec![0.0f64; link.frames];
    let mut spikes: Vec<f64> = Vec::new();
    for &(from, until) in link.rough {
        let mut at = from;
        while at < until {
            at += 1.0 + rng.unit() * 4.0;
            spikes.push(at);
        }
    }
    // Even the quiet minutes hold a spike or two: three to eight in ten.
    let mut at = 0.0;
    while at < link.frames as f64 * 0.02 {
        at += 60.0 + rng.unit() * 60.0;
        spikes.push(at);
    }
    for at in spikes {
        let first = (at * 1000.0 / 20.0) as usize;
        let run = SPIKE_RUN[(rng.unit() * SPIKE_RUN.len() as f64) as usize];
        let step = rng.unit() * 10.0;
        let size =
            SPIKE[step as usize] + step.fract() * (SPIKE[step as usize + 1] - SPIKE[step as usize]);
        for i in 0..run {
            let Some(e) = extra.get_mut(first + i) else {
                break;
            };
            let share = i as f64 / run.max(2) as f64;
            *e = (*e).max(size - (size - 20.0) * share);
        }
    }
    for &(at, ms) in link.stalls {
        let first = (at * 1000.0 / 20.0) as usize;
        for i in 0..(ms / 20.0) as usize {
            let Some(e) = extra.get_mut(first + i) else {
                break;
            };
            *e = (*e).max(ms - 20.0 * i as f64);
        }
    }

    let mut out = Vec::new();
    let mut lost = 0;
    for (seq, &extra) in extra.iter().enumerate() {
        if lost > 0 {
            lost -= 1;
            continue;
        }
        if rng.unit() < link.loss {
            // Losses come in runs of up to six, most of them short.
            lost = (rng.unit() * rng.unit() * 6.0) as usize;
            continue;
        }
        let draw = rng.unit();
        let jitter = match draw < 0.9 {
            true => draw / 0.9 * link.knee,
            false => link.knee + (draw - 0.9) / 0.1 * (link.tail - link.knee),
        };
        let at = seq as f64 * link.period + (link.base_ms + link.shift(seq) + jitter + extra) * MS;
        out.push((at, seq as u32));
        // A duplicate now and then: the traces had none, but the wire
        // offers no guarantee.
        if rng.percent(1) {
            out.push((at + rng.unit() * F, seq as u32));
        }
    }
    out.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    out
}

#[derive(Debug, Default)]
struct Report {
    /// Playout delay of each played frame, in ms.
    delays: Vec<f64>,
    /// Delays of the last minute of playout.
    calm: Vec<f64>,
    arrived: usize,
    /// Arrived, but their frame never played.
    missed: usize,
    played: usize,
    concealed: usize,
    /// Renders with nothing to play after the stream started.
    silent: usize,
    deleted: usize,
    /// The least delay any packet had: the link's floor.
    floor: f64,
    /// (second, delay less what route changes added, what they added) of
    /// each frame played, and the second of each frame missed and of each
    /// silent render.
    heard_at: Vec<(f64, f64, f64)>,
    missed_at: Vec<f64>,
    silent_at: Vec<f64>,
}

fn run(link: &Link, seed: u32) -> Report {
    let mut rng = Rng(seed);
    let arrivals = arrivals(link, &mut rng);

    let mut report = Report {
        floor: f64::MAX,
        ..Default::default()
    };
    let mut jitter = JitterBuffer::default();
    let mut seen = vec![false; link.frames];
    let mut heard = vec![false; link.frames];
    let mut passed = 0i64;
    let mut next_arrival = 0;
    let mut playing = false;
    let mut concealed = 0;
    let renders = (link.frames as f64 * link.period / F) as usize + 50;
    let calm_from = renders.saturating_sub(3000);
    for k in 0..renders {
        let now = k as f64 * F;
        while next_arrival < arrivals.len() && arrivals[next_arrival].0 < now {
            let (at, seq) = arrivals[next_arrival];
            next_arrival += 1;
            if !seen[seq as usize] {
                seen[seq as usize] = true;
                report.arrived += 1;
                let delay = (at - seq as f64 * link.period) / MS - link.shift(seq as usize);
                report.floor = report.floor.min(delay);
            }
            jitter.push(at as u64, seq, &seq.to_le_bytes(), true);
        }
        match jitter.pop() {
            None => {
                // A break in playout: the buffer owes the listener every
                // frame of concealment that still carries sound first.
                assert!(
                    concealed >= 6 || !playing,
                    "render {k}: silence after {concealed} concealed frames"
                );
                // The renders after the last packet are not a break.
                if playing && next_arrival < arrivals.len() {
                    report.silent += 1;
                    report.silent_at.push(now / SAMPLE_RATE as f64);
                }
            }
            Some(playout) => {
                playing = true;
                report.played += 1;
                concealed = match playout {
                    Playout::Conceal => concealed + 1,
                    _ => 0,
                };
                let frame = |p: &[u8]| i64::from(u32::from_le_bytes(p.try_into().unwrap()));
                let seq = match playout {
                    Playout::Packet(p) => frame(p),
                    Playout::Fec(p) => frame(p) - 1,
                    Playout::Conceal => {
                        report.concealed += 1;
                        continue;
                    }
                };
                assert!(seq >= passed, "render {k}: frame {seq} after {passed}");
                // Any frame may go here: the audio of a real talker
                // decides in `Track`, not the schedule. `Track` then
                // plays the frame after it instead.
                let seq = match jitter.skip() {
                    Some(next) => {
                        report.deleted += 1;
                        frame(next)
                    }
                    None => seq,
                };
                passed = seq + 1;
                heard[seq as usize] = true;
                let delay = (now - seq as f64 * link.period) / MS - link.shift(seq as usize);
                report.delays.push(delay);
                let second = now / SAMPLE_RATE as f64;
                report
                    .heard_at
                    .push((second, delay, link.shift(seq as usize)));
                if k >= calm_from {
                    report.calm.push(delay);
                }
            }
        }
    }
    for (seq, _) in seen
        .iter()
        .zip(&heard)
        .enumerate()
        .filter(|(_, (s, h))| **s && !**h)
    {
        report.missed_at.push(seq as f64 * 0.02);
    }
    report.missed = report.missed_at.len();
    report
}

impl Report {
    /// One line for `jitter-table.sh`, delays in ms over the link's floor.
    fn print(&self, what: &str) {
        let over = |p| pct(&self.delays, p) - self.floor;
        println!(
            "SIM {what}: missed {} silent {} concealed {} deleted {} | delay p50 {:.1} p99 {:.1} max {:.1} calm p99 {:.1}",
            self.missed,
            self.silent,
            self.concealed,
            self.deleted,
            over(0.5),
            over(0.99),
            over(1.0),
            pct(&self.calm, 0.99) - self.floor,
        );
    }
}

fn pct(v: &[f64], p: f64) -> f64 {
    let mut v = v.to_vec();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[((v.len() - 1) as f64 * p) as usize]
}

/// Ten minutes of a measured link, with the drift of raw crystals, which
/// covers the smaller drift of NTP-disciplined clocks. Six 10-minute traces of a Mac on Wi-Fi to a
/// server 15 ms away, 50 packets a second, gave the numbers: jitter over
/// the floor with a p50 of 1.3-1.8 ms and a p99 of 8-16 ms, three rough
/// minutes in ten where a stall every 1-5 s holds packets back 36-126 ms,
/// loss of 0.04-0.07 % in runs of up to seven frames, and 3 ppm between
/// the clocks of two NTP-disciplined machines or 33 ppm between raw ones.
#[test]
fn the_delay_follows_a_measured_link() {
    for ppm in [33.0, -33.0] {
        let link = Link {
            period: F / (1.0 + ppm * 1e-6),
            base_ms: 15.0,
            knee: 3.0,
            tail: 6.0,
            loss: 0.0002,
            rough: &[(60.0, 120.0), (330.0, 450.0)],
            stalls: &[],
            shifts: &[],
            frames: 30_000,
        };
        let r = run(&link, 0xB0A7);
        let what = format!("{ppm} ppm");
        r.print(&format!("measured {what}"));
        assert!(r.played > 29_000, "{what}: only {} frames played", r.played);
        // Late arrivals are the price of a short delay: the target is the
        // 99th percentile of the delay, so about 1 % of packets may miss.
        let missed = r.missed as f64 / r.arrived as f64;
        assert!(missed < 0.01, "{what}: {:.3} of packets missed", missed);
        // The rough minutes lift the delay, and the quiet ones hold it at
        // the link's own jitter plus the frame that playing whole frames
        // adds.
        let calm = pct(&r.calm, 0.99);
        assert!(
            calm < r.floor + link.knee + 2.0 * F / MS,
            "{what}: the delay stayed at {calm:.1} ms"
        );
        let max = pct(&r.delays, 1.0);
        assert!(max > r.floor + 60.0, "{what}: delay only {max:.1} ms");
        assert!(max < r.floor + 160.0, "{what}: delay reached {max:.1} ms");
        // Only a run of losses or spikes past what concealment covers can
        // break playout: on the traces that was 19 frames in 10 minutes.
        assert!(r.silent < 20, "{what}: {} silent frames", r.silent);
        // Playback deletes here at every chance it gets, and the buffer
        // offers one only to give back delay a spike or the drift added.
        assert!(r.deleted < 100, "{what}: {} frames deleted", r.deleted);
        assert!(
            r.concealed < r.played / 50,
            "{what}: {} concealed frames",
            r.concealed
        );
    }
}

/// A link far worse than any measured: 30 ms of jitter, 5 % loss, and two
/// stalls, one of them longer than the delay the buffer will hold. A fixed
/// delay could not survive this either: 100 ppm moves the two clocks 60 ms
/// apart over the run.
#[test]
fn the_delay_stays_bounded_on_a_bad_link() {
    for ppm in [100.0, -100.0] {
        let link = Link {
            period: F / (1.0 + ppm * 1e-6),
            base_ms: 25.0,
            knee: 27.0,
            tail: 30.0,
            loss: 0.05,
            rough: &[],
            // One stall inside the delay the buffer may hold, one past it.
            stalls: &[(120.0, 120.0), (300.0, 400.0)],
            shifts: &[],
            frames: 30_000,
        };
        let r = run(&link, 0xB0A7);
        let what = format!("{ppm} ppm");
        r.print(&format!("bad {what}"));
        // The 400 ms stall asks for more delay than the buffer will hold:
        // it stops at 200 ms over the delay the link usually has, plus the
        // frame that playing whole frames adds.
        let max = pct(&r.delays, 1.0);
        let bound = r.floor + 200.0 + F / MS;
        assert!(max < bound, "{what}: delay reached {max:.1} ms");
        // Its frames come out of order and with gaps, as a talk after a pause
        // does, so the first of them teach less than they waited.
        assert!(max > r.floor + 90.0, "{what}: the stall cost {max:.1} ms");
        // Once the link calms the delay comes back to its own jitter plus a
        // frame of FEC headroom and framing.
        let calm = pct(&r.calm, 0.99);
        assert!(
            calm < r.floor + link.tail + 2.0 * F / MS,
            "{what}: the delay stayed at {calm:.1} ms"
        );
        // The 400 ms stall is 20 frames of nothing; concealment covers the
        // first six of a break, and silence the rest.
        assert!(r.silent < 150, "{what}: {} silent frames", r.silent);
    }
}

/// The measured link, its route changing every minute: slower by 100 ms,
/// then by 300 ms, back to the start, and the same in rough minutes. Each
/// change costs a few frames, and once the route turns faster the delay
/// comes back to what the link's jitter needs.
#[test]
fn the_delay_follows_a_route_that_changes() {
    for ppm in [33.0, -33.0] {
        let link = Link {
            period: F / (1.0 + ppm * 1e-6),
            base_ms: 15.0,
            knee: 3.0,
            tail: 6.0,
            loss: 0.0002,
            rough: &[(300.0, 600.0)],
            stalls: &[],
            shifts: &[
                (60.0, 100.0),
                (120.0, 300.0),
                (180.0, -400.0),
                (360.0, 100.0),
                (420.0, 300.0),
                (480.0, -400.0),
            ],
            frames: 30_000,
        };
        let r = run(&link, 0xB0A7);
        r.print(&format!("routes {ppm} ppm"));
        // Each change: delay over the floor in its first 2 s and the 10 s
        // after, then what it cost in those 12 s.
        for &(at, ms) in link.shifts {
            let over = |from: f64, to: f64| {
                let d: Vec<f64> = (r.heard_at.iter())
                    .filter(|h| (at + from..at + to).contains(&h.0))
                    .map(|h| h.1 - r.floor)
                    .collect();
                (d.iter().sum::<f64>() / d.len() as f64, pct(&d, 1.0))
            };
            let count = |v: &[f64]| v.iter().filter(|&&t| (at..at + 12.0).contains(&t)).count();
            let ((a, b), (c, d)) = (over(0.0, 2.0), over(2.0, 12.0));
            let (missed, silent) = (count(&r.missed_at), count(&r.silent_at));
            let what = format!("{ppm} ppm {ms:+} ms at {at} s");
            // The frames heard came by the changed route.
            let lag = |from: f64, to: f64| {
                let d: Vec<f64> = (r.heard_at.iter())
                    .filter(|h| (at + from..at + to).contains(&h.0))
                    .map(|h| h.1 + h.2)
                    .collect();
                d.iter().sum::<f64>() / d.len() as f64
            };
            let moved = lag(2.0, 12.0) - lag(-10.0, 0.0);
            assert!(
                (moved - ms).abs() < ms.abs() / 2.0,
                "{what}: the lag moved {moved:.0} ms"
            );
            println!(
                "SIM routes {what}: first 2 s mean {a:.0} max {b:.0}, next 10 s mean {c:.0} max {d:.0} | missed {missed} silent {silent}"
            );
            assert!(missed < 40, "{what}: {missed} frames missed");
            assert!(silent < 20, "{what}: {silent} silent frames");
            // The rough minutes alone hold the delay near 60 ms.
            assert!(
                ms > 0.0 || c < 60.0,
                "{what}: the delay stayed at {c:.0} ms"
            );
        }
    }
}

/// A new stream starts a frame late, since its first packet tells nothing of
/// the link's jitter, and gives the frame back once 100 arrivals measured it.
#[test]
fn a_new_stream_gives_back_its_start_margin_once_the_link_is_measured() {
    let packet = |seq: u32| seq.to_le_bytes();
    let mut jitter = JitterBuffer::default();
    let (mut lags, mut skips) = (Vec::new(), 0);
    for k in 0..200u32 {
        jitter.push(clock(k as usize), k, &packet(k), true);
        match jitter.pop() {
            Some(Playout::Packet(p)) => {
                lags.push(k - u32::from_le_bytes(p.try_into().unwrap()));
            }
            Some(other) => panic!("tick {k}: {other:?}"),
            None => assert_eq!(k, 0, "the stream stopped"),
        }
        skips += usize::from(jitter.skip().is_some());
    }
    assert_eq!(skips, 1, "{lags:?}");
    assert!(lags[..95].iter().all(|&lag| lag == 1), "{lags:?}");
    assert!(lags[105..].iter().all(|&lag| lag == 0), "{lags:?}");
}

/// A burst of jitter lifts the delay, and the track gives it back by playing
/// a little faster. The talker says a 300 ms
/// word every 500 ms, so the lag of each word tells the delay.
#[test]
fn the_delay_comes_back_down_after_a_burst() {
    // Longer than the 10 s the buffer measures over, or the burst would
    // still count towards the delay it aims for.
    const N: usize = 900;
    const BURST: usize = 100;
    let packets = encode(&pcm(N, speech));
    let mut track = Track::new().unwrap();
    let mut out = [0.0; FRAME];
    // Frame `seq` arrives at render `seq + delay(seq)`: a clean link, bar
    // 20 frames that come 100 ms late.
    let delay = |seq: usize| {
        if (BURST..BURST + 20).contains(&seq) {
            6
        } else {
            1
        }
    };
    let mut pushed = 0;
    let mut quiet = true;
    // Each word's lag, in frames, against the clean link's own lag.
    let mut lags = Vec::new();
    // How many frames of each word came out; a word never heard keeps 0.
    let mut words = [0usize; N / 25];
    let mut word = 0;
    for k in 0..N {
        while pushed < N && pushed + delay(pushed) <= k {
            track.push(clock(k), pushed as u32, &packets[pushed]);
            pushed += 1;
        }
        render_voice(&mut track, &mut out);
        let loud = level(&out) > AMPLITUDE / 4.0;
        if loud && quiet {
            // Words start at frames 0, 25, 50 and so on.
            word = (k + 12) / 25;
            lags.push((word, k as i64 - 25 * word as i64));
        }
        words[word] += usize::from(loud);
        quiet = !loud;
    }
    // A word interrupted by concealment can show two edges; the later one
    // is where the talker is heard again.
    let lag_of = |word: usize| lags.iter().rfind(|w| w.0 == word).map(|w| w.1);
    // The link lags one frame. A new stream holds one more for its first
    // 100 arrivals.
    let clean = 1;
    assert_eq!(lag_of(2), Some(clean + 1), "a new stream: {lags:?}");
    assert!(
        lag_of(10).is_some_and(|lag| lag > clean + 3),
        "the burst did not hold the delay back: {lags:?}"
    );
    // The burst leaves the 10 s window about 500 frames on, and three
    // words later the track has given the delay back.
    let back = lags
        .iter()
        .find(|&&(word, lag)| word > 24 && lag <= clean)
        .map(|&(word, _)| word);
    assert!(
        back.is_some_and(|word| word <= 28),
        "the delay came back at word {back:?}: {lags:?}"
    );
    // Every word is heard: only the one the burst itself cut and the one
    // that gave the delay back come out short, the last by some 15 ms a
    // frame at most.
    let short = words.iter().filter(|&&len| len < 15).count();
    assert!(short <= 2, "{short} words came out short: {words:?}");
    // The burst's word counts as the next one, as its concealment joins them.
    let burst = BURST / 25;
    let after = &words[burst + 1..];
    assert!(after.iter().all(|&len| len >= 10), "{words:?}");
}

/// A voice-activated talk starts with four frames that waited for the fifth.
/// The track plays them all, and is back at the link's own lag within
/// 400 ms, not a pre-roll behind for the rest of the talk.
#[test]
fn a_pre_roll_is_caught_up_with() {
    const PRE_ROLL: usize = 4;
    const TALK: usize = 50;
    // A 150 Hz voice that swells and fades five times a second, so that a
    // frame's level tells which one it is.
    let voice = |frame: usize| -> [f32; FRAME] {
        std::array::from_fn(|i| {
            let t = (frame * FRAME + i) as f32 / SAMPLE_RATE as f32;
            let swell = 0.55 - 0.45 * (2.0 * PI * 5.0 * t).cos();
            let buzz: f32 = (1..6)
                .map(|h| (2.0 * PI * 150.0 * h as f32 * t).sin())
                .sum();
            0.1 * swell * buzz
        })
    };
    let input = pcm(4 * 2 * TALK, voice);
    let packets = encode(&input);
    let mut track = Track::new().unwrap();
    let mut heard = Vec::new();
    for k in 0..packets.len() {
        let at = k % (2 * TALK);
        let from = match at {
            ..PRE_ROLL | TALK.. => k + 1,
            PRE_ROLL => k - PRE_ROLL,
            _ => k,
        };
        for (seq, packet) in packets.iter().enumerate().take(k + 1).skip(from) {
            track.push(clock(k), seq as u32, packet);
        }
        let mut out = [[0.0; 2]; FRAME];
        track.render(&mut out);
        heard.extend(out.map(mono));
    }
    // The lag at which 200 ms of what played is most like the input.
    let lag = |from: usize| {
        let part = &heard[from * FRAME..(from + 10) * FRAME];
        let like = |lag: usize| {
            let start = from * FRAME - lag;
            let said = &input[start..start + part.len()];
            part.iter()
                .zip(said)
                .map(|(a, b)| (a.abs() - b.abs()).abs())
                .sum::<f32>()
        };
        (0..PRE_ROLL * FRAME)
            .step_by(48)
            .min_by(|&a, &b| like(a).total_cmp(&like(b)))
            .unwrap()
    };
    for talk in 1..4 {
        let start = talk * 2 * TALK;
        let first = &heard[(start + PRE_ROLL) * FRAME..(start + PRE_ROLL + 2) * FRAME];
        assert!(level(first) > 0.001, "talk {talk}: its start is missing");
        let lag = lag(start + PRE_ROLL + 20) * 1000 / SAMPLE_RATE as usize;
        // Up to 20 ms of a young stream's margin, Opus's 6.5 ms and a pitch
        // period under 7 ms, against 106 ms with the pre-roll on top.
        assert!(lag <= 34, "talk {talk}: {lag} ms behind after 400 ms");
    }
}

#[test]
fn the_mixer_sums_and_drops_bad_samples() {
    let mut a = [[0.0; 2]; FRAME];
    let mut b = [[0.0; 2]; FRAME];
    (a[0], b[0]) = ([0.25, 0.0], [0.5, -0.5]);
    (a[1], b[1]) = ([-0.75, 0.75], [-0.25, 0.25]);
    (a[2], b[2]) = ([f32::NAN, 0.25], [0.5, 0.5]);
    (a[3], b[3]) = ([0.25, f32::INFINITY], [0.5, -0.25]);
    let mut out = [[9.0; 2]; FRAME];
    Mixer::sum([&a, &b], &mut out);
    assert_eq!(
        out[..4],
        [[0.75, -0.5], [-1.0, 1.0], [0.5, 0.75], [0.75, -0.25]]
    );
    assert!(out[4..].iter().all(|&s| s == [0.0; 2]));
}

/// A side past full scale turns both down by one gain: a sound keeps its
/// place between them, and a quiet side does not come up.
#[test]
fn the_louder_side_sets_the_mixers_gain_for_both() {
    for (loud, quiet) in [(0, 1), (1, 0)] {
        let mut mixer = Mixer::default();
        let mut sum = [0.0; 2];
        (sum[loud], sum[quiet]) = (2.0, 0.5);
        let heard = mixer.limit(sum);
        assert_eq!((heard[loud], heard[quiet]), (1.0, 0.25));
        assert_eq!(mixer.gain(), 0.5);
    }
}

/// What `mixer` plays of `frame`.
fn limited(mixer: &mut Mixer, frame: [f32; FRAME]) -> [f32; FRAME] {
    frame.map(|s| mixer.limit([s; 2])[0])
}

/// After a peak e^2 times full scale, the mixer's gain is 1/e^2 and comes back
/// by a factor of e every 150 ms (7,200 samples).
#[test]
fn the_mixers_gain_comes_back_by_a_factor_of_e_every_150_ms() {
    let mut peak = [0.5; FRAME];
    peak[FRAME - 1] = E * E;
    let mut mixer = Mixer::default();
    limited(&mut mixer, peak);
    let mut heard = Vec::new();
    for _ in 0..12 {
        heard.extend(limited(&mut mixer, [0.5; FRAME]));
    }
    for after in [1, 3_600, 7_200, 10_800] {
        let gain = heard[after - 1] / 0.5;
        let expected = (after as f32 / 7_200.0 - 2.0).exp();
        assert!((gain / expected - 1.0).abs() < 0.01, "{after}: {gain}");
    }
}

/// Past full scale, the mixer turns the whole mix down so that its peak is
/// at full scale, keeps the shape of what it turns down, and turns back up
/// over some 150 ms.
#[test]
fn the_mixer_limits_a_loud_sum_and_then_passes_it_unchanged() {
    // A 200 Hz tone, 4 dB over full scale for 0.5 s and then at half of it.
    let tone = |n: usize| -> [f32; FRAME] {
        let amplitude = if n < 25 { 1.58 } else { 0.5 };
        std::array::from_fn(|i| {
            let t = (n * FRAME + i) as f32 / SAMPLE_RATE as f32;
            amplitude * (2.0 * PI * 200.0 * t).sin()
        })
    };
    let mut mixer = Mixer::default();
    let (mut input, mut heard) = (Vec::new(), Vec::new());
    for n in 0..75 {
        input.extend(tone(n));
        heard.extend(limited(&mut mixer, tone(n)));
    }
    let peak = heard.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    assert!((0.999..=1.0).contains(&peak), "peak {peak}");
    let loud = 10 * FRAME..25 * FRAME;
    let shape = distortion(&input[loud.clone()], &heard[loud]);
    assert!(shape < 0.01, "THD+N {shape}");
    let quiet = 25 * FRAME;
    assert!(level(&heard[quiet..quiet + FRAME]) < 0.9 * level(&input[quiet..quiet + FRAME]));
    let back = quiet + SAMPLE_RATE as usize / 4;
    assert!(heard[back..] == input[back..]);
}

#[test]
fn the_encoder_never_writes_more_than_max_packet() {
    let mut enc = Encoder::new(510_000).unwrap();
    let mut rng = Rng(1);
    let mut out = [0u8; 4 * MAX_PACKET];
    for _ in 0..50 {
        let noise: [f32; FRAME] =
            std::array::from_fn(|_| rng.next() as f32 / u32::MAX as f32 * 2.0 - 1.0);
        assert!(enc.encode(&noise, &mut out).unwrap() <= MAX_PACKET);
    }
}

#[test]
fn the_decoder_refuses_packets_that_are_not_one_frame() {
    let mut decoder = Decoder::new().unwrap();
    let mut out = [0.0; FRAME];
    // TOC bytes: one 10 ms SILK frame, and two 20 ms SILK frames.
    for packet in [&[0x00, 0][..], &[0x09, 0, 0]] {
        assert_eq!(
            decoder.decode(packet, &mut out),
            Err(OpusError::NotOneFrame)
        );
        assert_eq!(
            decoder.decode_fec(packet, &mut out),
            Err(OpusError::NotOneFrame)
        );
    }
    assert_eq!(decoder.decode(&packets(1)[0], &mut out), Ok(()));
}
