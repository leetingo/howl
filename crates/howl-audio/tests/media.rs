//! Media back to back with no device: within one callback, each sender's
//! packets reach the receiver's Port before the receiver's callback. Every
//! `process` call runs under a counting allocator and must not touch the heap.

mod common;
use common::{Counting, Rng, counting, counts, distortion, encode, level, sine, voice};

use std::sync::mpsc;
use std::time::{Duration, Instant};
use std::{iter, thread};

use howl_audio::{
    Boundary, CUE_LATE, Cue, Decoder, Denoiser, Encoder, FRAME, Gate, MAX_GAIN, MAX_PACKET, Media,
    Mic, MicLevel, Mixer, Port, PreRoll, SAMPLE_RATE, Stereo, Threshold, Vad, media,
};

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn without_heap(what: &str, f: impl FnOnce()) {
    assert_eq!(counting(f).1.heap(), 0, "{what} touched the heap");
}

/// Runs a callback as a Duplex does, with the capture boundary's epoch it
/// read for `input`, from a platform that levels the microphone, so what
/// goes out is what came in.
fn process(media: &mut Media, boundary: &Boundary, input: &[f32], output: &mut [f32]) {
    capture(media, boundary, input, output, true);
}

/// `process`, from a platform that levels the microphone or not.
fn capture(
    media: &mut Media,
    boundary: &Boundary,
    input: &[f32],
    output: &mut [f32],
    leveled: bool,
) {
    let mic = Mic {
        epoch: boundary.epoch(),
        leveled,
        ..Mic::default()
    };
    centred("process", output, |played| {
        media.process(input, mic, played, None)
    });
}

/// Runs `play` with no heap, and gives what it played in `output`: the
/// same on both sides, as all but a share's sound is.
fn centred(what: &str, output: &mut [f32], play: impl FnOnce(&mut [Stereo])) {
    let mut played = vec![[0.0; 2]; output.len()];
    without_heap(what, || play(&mut played));
    for (output, [left, right]) in output.iter_mut().zip(played) {
        assert_eq!(left, right, "{what}: the sides differ");
        *output = left;
    }
}

/// What a plain Opus decoder makes of `packets`.
fn play(packets: &[Vec<u8>]) -> Vec<f32> {
    let mut decoder = Decoder::new().unwrap();
    let mut out = [0.0; FRAME];
    let decode = |packet: &Vec<u8>| {
        decoder.decode(packet, &mut out).unwrap();
        out
    };
    packets.iter().flat_map(decode).collect()
}

/// What a plain Opus encoder and decoder make of `input`.
fn reference(input: &[f32]) -> Vec<f32> {
    play(&encode(input))
}

/// Callback sizes that repeat `pattern` and add up to `total`.
fn chunks(pattern: &[usize], total: usize) -> Vec<usize> {
    let mut left = total;
    let sizes = pattern.iter().cycle().map(|&n| {
        let n = n.min(left);
        left -= n;
        n
    });
    sizes.take_while(|&n| n > 0).collect()
}

/// A Media whose every frame goes out: the talk key is down.
fn keyed() -> (Media, Port) {
    let (media, port) = media().unwrap();
    port.talk().set(Some(true));
    (media, port)
}

/// Runs one Media per input into one receiving Media and returns what the
/// receiver plays, including `TAIL` samples after the senders stop. Sender
/// `i` is speaker `i`. `setup` gets the receiver's Port before any packet.
fn transmit(inputs: &[&[f32]], chunks: &[usize], setup: impl FnOnce(&mut Port)) -> Vec<f32> {
    let mut senders: Vec<_> = inputs.iter().map(|_| keyed()).collect();
    let (mut receiver, mut port) = media().unwrap();
    setup(&mut port);
    let silence = vec![0.0; inputs[0].len()];
    let mut scratch = silence.clone();
    let mut heard = silence.clone();
    let mut at = 0;
    for &n in chunks {
        let span = at..at + n;
        for (speaker, ((sender, link), input)) in senders.iter_mut().zip(inputs).enumerate() {
            process(
                sender,
                &link.boundary(),
                &input[span.clone()],
                &mut scratch[..n],
            );
            link.collect(|frame, packet| port.deliver(speaker as u32, frame, packet));
        }
        process(
            &mut receiver,
            &port.boundary(),
            &silence[span.clone()],
            &mut heard[span],
        );
        port.collect(|_, _| {});
        at += n;
    }
    let mut tail = [0.0; TAIL];
    process(&mut receiver, &port.boundary(), &[0.0; TAIL], &mut tail);
    heard.extend(tail);
    heard
}

/// `packet`, one Opus frame, as a code-3 packet padded to `len` bytes
/// (RFC 6716 3.2.5).
fn pad(packet: &[u8], len: usize) -> Vec<u8> {
    assert_eq!(packet[0] & 3, 0, "not one frame");
    // `rest` bytes hold the padding length and the padding. A length byte
    // of 255 adds 254 and asks for one more.
    let rest = len - 1 - packet.len();
    let mut padded = vec![packet[0] | 3, 0x41];
    padded.extend(iter::repeat_n(255, (rest - 1) / 255));
    padded.push(((rest - 1) % 255) as u8);
    padded.extend_from_slice(&packet[1..]);
    padded.resize(len, 0);
    padded
}

/// Long enough to play out every frame sent before the senders stop.
const TAIL: usize = 2 * FRAME;

/// `heard` is silent for `delay` samples, then plays `expected` exactly,
/// bar up to a frame cut where the stream gives back its start margin. It
/// goes in a few cuts, over at most `CUTTING` frames.
fn assert_plays(heard: &[f32], expected: &[f32], delay: usize, what: &str) {
    const CUTTING: usize = 6;
    let (before, after) = heard.split_at(delay);
    assert!(after.len() >= expected.len(), "{what}: ends early");
    assert!(
        before.iter().all(|&s| s == 0.0),
        "{what}: sound before {delay}"
    );
    let same = after.iter().zip(expected).take_while(|(a, b)| a == b);
    let same = same.count();
    if same == expected.len() {
        return;
    }
    // The first cut fades from the start of its frame.
    let first = same / FRAME;
    let rest = &after[(first + CUTTING) * FRAME..expected.len() - FRAME];
    let from = |cut: usize| &expected[(first + CUTTING) * FRAME + cut..][..rest.len()];
    assert!(
        (1..=FRAME).any(|cut| from(cut) == rest),
        "{what}: frame {first} after {delay} is wrong"
    );
}

#[test]
fn a_stream_plays_whole_in_any_callback_size() {
    let input = sine(440.0, 0.5, 3);
    let expected = reference(&input);
    // The decoder's look-ahead keeps the first frame partly silent.
    for frame in expected[FRAME..].chunks(FRAME) {
        let ratio = level(frame) / level(&input[..FRAME]);
        assert!((0.8..1.25).contains(&ratio), "level {ratio}");
    }
    let mut rng = Rng(0x5eed);
    // The prefix fixes the start; the rest is random.
    let random: Vec<usize> = [256; 8]
        .into_iter()
        .chain((0..500).map(|_| 1 + rng.next() as usize % 2048))
        .collect();
    // Frame 0 is complete in the callback that holds input sample 959, and
    // reaches the receiver at that callback's first sample. A new stream
    // plays a frame after that, at the next tick, and ticks come every 960
    // output samples. So frame 0 plays from sample 960 when that callback
    // starts at 0, and from 1920 otherwise.
    for (pattern, delay) in [
        (&[1, 479][..], 2 * FRAME),
        (&[1, 1, 1, 477], 2 * FRAME),
        (&[64], 2 * FRAME),
        (&[128], 2 * FRAME),
        (&[256], 2 * FRAME),
        (&[480], 2 * FRAME),
        (&[512], 2 * FRAME),
        (&[960], FRAME),
        (&[1024], FRAME),
        (&[1, 128, 441, 480, 512, 960, 1024], 2 * FRAME),
        (&random, 2 * FRAME),
    ] {
        let what = format!("{:?}", &pattern[..pattern.len().min(8)]);
        let heard = transmit(&[&input], &chunks(pattern, input.len()), |_| {});
        assert_plays(&heard, &expected, delay, &what);
    }
}

#[test]
fn two_speakers_are_mixed() {
    // Shorter than the 2 s a new stream keeps its start margin: each track
    // cuts its frame at its own quiet point, so the mix between those two
    // cuts matches neither.
    let (a, b) = (sine(440.0, 0.25, 1), sine(660.0, 0.25, 1));
    let mixed: Vec<f32> = (reference(&a).iter().zip(reference(&b)))
        .map(|(x, y)| x + y)
        .collect();
    let heard = transmit(&[&a, &b], &chunks(&[256], a.len()), |_| {});
    assert_plays(&heard, &mixed, 2 * FRAME, "a + b");
}

#[test]
fn a_sample_that_is_not_finite_is_silence_and_spoils_nothing_else() {
    let mut input = sine(440.0, 0.5, 3);
    input[5_000] = f32::NAN;
    input[20_000..20_010].fill(f32::INFINITY);
    input[30_000] = f32::NEG_INFINITY;
    input[40_000..40_000 + FRAME].fill(f32::NAN);
    let clean: Vec<f32> = (input.iter())
        .map(|&s| if s.is_finite() { s } else { 0.0 })
        .collect();
    let heard = transmit(&[&input], &chunks(&[256], input.len()), |_| {});
    assert_plays(&heard, &reference(&clean), 2 * FRAME, "after NaN and inf");
}

#[test]
fn forty_speakers_are_heard_at_once() {
    // Quiet enough that the mix stays within full scale.
    let inputs: Vec<Vec<f32>> = (0..40)
        .map(|i| sine(200.0 + 20.0 * i as f32, 0.02, 1))
        .collect();
    let mut mixed = vec![0.0; inputs[0].len()];
    for input in &inputs {
        for (sum, s) in mixed.iter_mut().zip(reference(input)) {
            *sum += s;
        }
    }
    let inputs: Vec<&[f32]> = inputs.iter().map(Vec::as_slice).collect();
    let heard = transmit(&inputs, &chunks(&[256], mixed.len()), |_| {});
    let (before, after) = heard.split_at(2 * FRAME);
    assert!(before.iter().all(|&s| s == 0.0));
    // The tracks sum in another order than here, so the last bits differ.
    let error = (after.iter().zip(&mixed)).fold(0.0f32, |m, (h, e)| m.max((h - e).abs()));
    assert!(error < 1e-5, "off by {error}");
}

#[test]
fn a_packet_of_one_to_max_packet_bytes_plays_and_others_cost_nothing() {
    let input = sine(440.0, 0.5, 1);
    let (mut receiver, mut port) = media().unwrap();
    let plain = encode(&input);
    let mut packets: Vec<Vec<u8>> = plain.iter().map(|p| pad(p, MAX_PACKET)).collect();
    // A one-frame table of contents alone: a frame the decoder conceals.
    // Dropped, the frame would play from the FEC in the next packet instead.
    packets[10] = vec![plain[10][0]];
    let mut heard = vec![0.0; input.len() + TAIL];
    for (frame, out) in heard.chunks_mut(FRAME).enumerate() {
        if let Some(packet) = packets.get(frame) {
            let frame = frame as u32;
            port.deliver(0, frame, packet);
            // Played, this would double the sound.
            let long = pad(&plain[frame as usize], MAX_PACKET + 1);
            without_heap("a long packet", || port.deliver(1, frame, &long));
            without_heap("an empty packet", || port.deliver(2, frame, &[]));
        }
        process(&mut receiver, &port.boundary(), &[0.0; FRAME], out);
        port.collect(|_, _| {});
    }
    assert_plays(&heard, &play(&packets), FRAME, "1 and MAX_PACKET bytes");
}

#[test]
fn a_quiet_speakers_track_is_freed_after_a_second_and_made_anew_when_it_speaks() {
    const SPEAKERS: u32 = 40;
    let talk = encode(&sine(440.0, 0.01, 1));
    let (mut receiver, mut port) = media().unwrap();
    let (mut heard, mut held) = (Vec::with_capacity(300), Vec::with_capacity(300));
    let base = counts();
    // Each callback is one frame. The speakers talk at callbacks 0 to 49 and
    // 150 to 199, numbering frames from 0 each time, as senders that restart.
    for callback in 0..300 {
        let frame = callback % 150;
        if let Some(packet) = talk.get(frame) {
            for speaker in 0..SPEAKERS {
                port.deliver(speaker, frame as u32, packet);
            }
        }
        let mut out = [0.0; FRAME];
        process(&mut receiver, &port.boundary(), &[0.0; FRAME], &mut out);
        port.collect(|_, _| {});
        heard.push(out);
        held.push(counts().since(base).live);
    }
    assert!(level(&heard[10]) > 0.1, "{}", level(&heard[10]));
    let track = held[49] / SPEAKERS as isize;
    // The tracks go back to the Port a second after the last packets, at
    // callback 49, and the Port frees them in the next collect.
    let freed = held.iter().position(|&bytes| bytes < track);
    assert_eq!(freed, Some(99), "{held:?}");
    assert!(held[98] > track * (SPEAKERS as isize - 1), "{held:?}");
    // New tracks play the second talk as the first.
    assert!(heard[150..] == heard[..150]);
    assert!(held[299] < track, "{held:?}");
}

#[test]
fn a_full_queue_drops_instead_of_blocking() {
    // The network side stalls for 4 s while the audio thread runs on.
    // Outbox overflow is a capture boundary: stale queued packets are dropped
    // on collect rather than sent seconds late, and fresh frames go out next.
    let (mut sender, mut link) = media().unwrap();
    let talk = sine(440.0, 0.5, 4);
    let boundary = link.boundary();
    let mut sender = thread::spawn(move || {
        for input in talk.chunks(256) {
            process(&mut sender, &boundary, input, &mut [0.0; 256]);
        }
        sender
    })
    .join()
    .unwrap();
    let mut stale = Vec::new();
    link.collect(|frame, packet| stale.push((frame, packet.to_vec())));
    assert!(
        stale.is_empty(),
        "stale pre-stall packets leaked: {:?}",
        stale.iter().map(|(f, _)| f).collect::<Vec<_>>()
    );
    // After draining, fresh capture resumes cleanly without stale residue.
    let mut fresh = Vec::new();
    for chunk in sine(440.0, 0.5, 1).as_chunks::<FRAME>().0.iter().take(4) {
        process(&mut sender, &link.boundary(), chunk, &mut [0.0; FRAME]);
        link.collect(|frame, packet| fresh.push((frame, packet.to_vec())));
    }
    assert_eq!(fresh.len(), 4);
    assert!(
        fresh[0].0 >= 150,
        "fresh frames should start after stall: {:?}",
        fresh.iter().map(|(f, _)| f).collect::<Vec<_>>()
    );
    // The audio thread stalls while speaker 0's packets fill the inbox,
    // which holds 256 messages. A new speaker takes two: its track and its
    // packet.
    // Speaker 0 is silent, so all that is heard is speaker 1.
    let silent = encode(&[0.0; FRAME]).swap_remove(0);
    let packet = encode(&sine(440.0, 0.5, 1)).swap_remove(0);
    let (mut receiver, mut port) = media().unwrap();
    let track = counting(|| port.deliver(0, 0, &silent)).1.live;
    for frame in 1..254 {
        port.deliver(0, frame, &silent);
    }
    // With one slot left, a new speaker's track would arrive without its
    // first packet: it is dropped whole.
    let dropped = counting(|| port.deliver(1, 0, &packet)).1.live;
    assert!(dropped < track / 10, "{dropped} of {track} bytes");
    // The last slot. A packet that finds none is dropped, not held.
    port.deliver(0, 254, &silent);
    let (done, returned) = mpsc::channel();
    let port = thread::spawn(move || {
        port.deliver(0, 255, &silent);
        done.send(()).unwrap();
        port
    });
    let wait = returned.recv_timeout(Duration::from_secs(5));
    wait.expect("a packet waited for room");
    // Speaker 1 gets its track with its next packet.
    let mut port = port.join().unwrap();
    process(&mut receiver, &port.boundary(), &[], &mut []);
    port.collect(|_, _| {});
    port.deliver(1, 1, &packet);
    let mut heard = [0.0; 3 * FRAME];
    process(&mut receiver, &port.boundary(), &[], &mut heard);
    assert!(
        level(&heard[FRAME..2 * FRAME]) > 0.1,
        "speaker 1 is not heard"
    );
}

/// 64 speakers are decoded at once. Past them, a new speaker is heard once
/// a track is free.
#[test]
fn past_64_tracks_a_new_speaker_is_heard_once_a_track_is_free() {
    // Quiet enough that 64 of them stay within full scale.
    let packet = encode(&sine(440.0, 0.001, 1)).swap_remove(0);
    let (mut receiver, mut port) = media().unwrap();
    for speaker in 0..70 {
        port.deliver(speaker, 0, &packet);
    }
    let mut heard = [0.0; 3 * FRAME];
    process(&mut receiver, &port.boundary(), &[], &mut heard);
    port.collect(|_, _| {});
    let one = play(std::slice::from_ref(&packet));
    let tracks: Vec<f32> = one
        .iter()
        .map(|&s| (0..64).fold(0.0, |m, _| m + s))
        .collect();
    assert!(heard[FRAME..2 * FRAME] == tracks[..], "not 64 tracks heard");
    // A second on, the tracks are freed, and speaker 69 is heard when it
    // talks again.
    process(
        &mut receiver,
        &port.boundary(),
        &[],
        &mut vec![0.0; SAMPLE_RATE as usize],
    );
    port.collect(|_, _| {});
    process(&mut receiver, &port.boundary(), &[], &mut []);
    port.collect(|_, _| {});
    let loud = encode(&sine(440.0, 0.5, 1)).swap_remove(0);
    port.deliver(69, 1, &loud);
    process(&mut receiver, &port.boundary(), &[], &mut heard);
    assert!(
        level(&heard[FRAME..2 * FRAME]) > 0.1,
        "speaker 69 is not heard"
    );
}

/// More speakers go quiet than the inbox has room to release at once: the
/// rest wait for a later collect, so the audio thread keeps no track the
/// Port has let go, and every track is freed in the end.
#[test]
fn a_release_beyond_the_inbox_waits_for_a_later_collect() {
    let packet = encode(&[0.0; FRAME]).swap_remove(0);
    let (mut receiver, mut port) = media().unwrap();
    let base = counts();
    for speaker in 0..64 {
        port.deliver(speaker, 0, &packet);
    }
    process(&mut receiver, &port.boundary(), &[], &mut []);
    port.collect(|_, _| {});
    let tracks = counts().since(base).live;
    // A second on, 63 are quiet. Speaker 0 talks on while the audio
    // thread stalls, and leaves the inbox room for 10 releases.
    process(
        &mut receiver,
        &port.boundary(),
        &[],
        &mut vec![0.0; SAMPLE_RATE as usize],
    );
    for frame in 1..247 {
        port.deliver(0, frame, &packet);
    }
    port.collect(|_, _| {});
    process(&mut receiver, &port.boundary(), &[], &mut []);
    port.collect(|_, _| {});
    // Then speaker 0 goes quiet too.
    process(
        &mut receiver,
        &port.boundary(),
        &[],
        &mut vec![0.0; SAMPLE_RATE as usize],
    );
    for _ in 0..2 {
        port.collect(|_, _| {});
        process(&mut receiver, &port.boundary(), &[], &mut []);
    }
    port.collect(|_, _| {});
    let left = counts().since(base).live;
    assert!(left < tracks / 20, "{left} of {tracks} bytes left");
}

/// The audio thread hands each replaced list back to the Port to free, and
/// never finds `returns` full.
#[test]
fn the_audio_thread_frees_nothing_while_collect_is_late() {
    let packet = encode(&sine(440.0, 0.5, 1)).swap_remove(0);
    let (mut receiver, mut port) = media().unwrap();
    // With no collect, no slot comes back: 64 tracks take them all, and
    // their lists wait in `returns`.
    for speaker in 0..100 {
        port.deliver(speaker, 0, &packet);
        process(&mut receiver, &port.boundary(), &[], &mut []);
    }
}

/// A Port with speaker 0 heard, and a queue of 254 quiet packets that adds
/// speaker 1 first and speaker 2 halfway: the callback that takes each new
/// track hands back the list it replaces. Halfway, so what the Port does
/// before speaker 2's list is back is in sight long before the queue ends.
fn queued(packet: &[u8]) -> (Media, Port) {
    let (mut media, mut port) = media().unwrap();
    port.deliver(0, 0, packet);
    process(&mut media, &port.boundary(), &[], &mut []);
    port.collect(|_, _| {});
    for speaker in [1, 2] {
        for _ in 0..126 {
            port.deliver(speaker, 0, packet);
        }
    }
    (media, port)
}

/// Runs a callback on a `queued` Media while another thread calls `act`
/// on its Port once speaker 1's list is back and speaker 2's is not: half
/// the queue is still to go. Retries a run in which the callback is too
/// quick. Each collect hands its packets to `sent`.
fn amid_callback(
    queued: impl Fn() -> (Media, Port),
    input: &[f32],
    output: &mut [f32],
    act: impl Fn(&mut Port) + Sync,
    sent: impl Fn(u32) + Sync,
) -> Port {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(
            Instant::now() < deadline,
            "never caught a callback mid-queue"
        );
        let (mut media, mut port) = queued();
        let boundary = port.boundary();
        let (act, sent) = (&act, &sent);
        let (amid, port) = thread::scope(|s| {
            let (ready, go) = mpsc::channel();
            let port_side = s.spawn(move || {
                ready.send(()).unwrap();
                let wait = Instant::now() + Duration::from_secs(5);
                // Here collect touches the heap only to free a list.
                let base = counts();
                while counts().since(base).heap() == 0 {
                    assert!(Instant::now() < wait, "no list came back");
                    port.collect(|frame, _| sent(frame));
                }
                let first = counts().since(base).heap() == 1;
                act(&mut port);
                let ((), later) = counting(|| port.collect(|frame, _| sent(frame)));
                (first && later.heap() == 0, port)
            });
            go.recv().expect("the Port thread died before the callback");
            process(&mut media, &boundary, input, output);
            port_side.join().unwrap()
        });
        if amid {
            return port;
        }
    }
}

/// One callback takes only the messages queued when it begins: a packet
/// that lands while it runs waits for the next.
#[test]
fn a_callback_leaves_what_lands_while_it_runs() {
    let quiet = encode(&[0.0; FRAME]).swap_remove(0);
    let tone = encode(&sine(440.0, 0.5, 1)).swap_remove(0);
    let heard = |late: Option<&[u8]>| {
        let (mut media, mut port) = queued(&quiet);
        if let Some(late) = late {
            port.deliver(0, 1, late);
        }
        let mut heard = [0.0; 4 * FRAME];
        process(&mut media, &port.boundary(), &[], &mut heard);
        heard
    };
    let without = heard(None);
    assert!(heard(Some(&tone)) != without, "the tone is not heard");
    let mut amid = [0.0; 4 * FRAME];
    amid_callback(
        || queued(&quiet),
        &[],
        &mut amid,
        |port| port.deliver(0, 1, &tone),
        |_| {},
    );
    assert!(amid == without, "the callback took a packet that came late");
}

/// `collect` hands over what was queued when it began, so a slow `send`
/// cannot hold off the freeing and releasing that follow.
#[test]
fn collect_ends_while_the_audio_thread_keeps_encoding() {
    let tone = sine(440.0, 0.5, 1);
    let frames = tone.as_chunks::<FRAME>().0;
    let (mut sender, mut link) = keyed();
    let boundary = link.boundary();
    process(&mut sender, &boundary, &frames[0], &mut [0.0; FRAME]);
    let mut sent = Vec::with_capacity(frames.len());
    // Each send takes a frame's time, in which the audio thread encodes
    // another frame.
    link.collect(|frame, _| {
        sent.push(frame);
        if let Some(next) = frames.get(sent.len()) {
            process(&mut sender, &boundary, next, &mut [0.0; FRAME]);
        }
    });
    assert_eq!(sent, [0]);
    link.collect(|frame, _| sent.push(frame));
    assert_eq!(sent, [0, 1]);
}

/// Muting sends nothing, so each unmute starts the talk again after a gap in
/// the sequence numbers. The first word must come out whole after a short
/// mute and a long one, also with callbacks longer than a frame.
#[test]
fn speech_after_unmute_starts_whole_in_any_callback_size() {
    let tone = sine(440.0, 0.5, 4);
    let full = level(&tone[..FRAME]);
    for pause in [300, 1000] {
        let from = SAMPLE_RATE as usize;
        let to = from + SAMPLE_RATE as usize * pause / 1000;
        for n in [256, 1024] {
            let (mut sender, mut link) = keyed();
            let (mut receiver, mut port) = media().unwrap();
            let (silence, mut scratch, mut out) = (vec![0.0; n], vec![0.0; n], vec![0.0; n]);
            let mut heard = Vec::with_capacity(tone.len());
            for at in (0..tone.len() - n).step_by(n) {
                link.mute().set((from..to).contains(&at));
                process(
                    &mut sender,
                    &link.boundary(),
                    &tone[at..at + n],
                    &mut scratch,
                );
                link.collect(|frame, packet| port.deliver(0, frame, packet));
                process(&mut receiver, &port.boundary(), &silence, &mut out);
                port.collect(|_, _| {});
                heard.extend_from_slice(&out);
            }
            let what = format!("{pause} ms pause, {n}-sample callbacks");
            let levels: Vec<f32> = heard
                .as_chunks::<FRAME>()
                .0
                .iter()
                .map(|f| level(f) / full)
                .collect();
            let back = (to / FRAME..levels.len())
                .find(|&i| levels[i] >= 0.01)
                .expect(&what);
            // The first frame after unmute is sent once it is captured, and
            // plays one frame later.
            assert!(back <= to / FRAME + 2, "{what}: first heard at {back}");
            // The encoder starts the word from the silence it was fed while
            // muted, so the first frame fades in.
            let word = &levels[back + 1..back + 51];
            assert!(
                word.iter().all(|r| (0.8..1.25).contains(r)),
                "{what}: levels {word:?}"
            );
        }
    }
}

/// Nothing captured while muted or before a capture boundary is ever sent:
/// a half frame before mute, denoiser overlap, and encoder FEC are all
/// discarded across the boundary.
#[test]
fn nothing_captured_while_muted_is_ever_sent() {
    let tone = sine(440.0, 0.5, 1);
    for denoise in [false, true] {
        let (mut sender, mut link) = keyed();
        link.set_denoise(denoise);
        // 10 ms (half frame) of loud tone before mute.
        process(
            &mut sender,
            &link.boundary(),
            &tone[..FRAME / 2],
            &mut [0.0; FRAME / 2],
        );
        // 5 ms muted, then unmute and feed pure silence.
        link.mute().set(true);
        process(
            &mut sender,
            &link.boundary(),
            &tone[..FRAME / 4],
            &mut [0.0; FRAME / 4],
        );
        link.mute().set(false);
        let mut sent = Vec::new();
        for _ in 0..6 {
            process(
                &mut sender,
                &link.boundary(),
                &[0.0; FRAME],
                &mut [0.0; FRAME],
            );
            link.collect(|frame, packet| sent.push((frame, packet.to_vec())));
        }
        assert_eq!(sent.len(), 6, "denoise={denoise}");
        let mut dec = Decoder::new().unwrap();
        let mut buf = [0.0; FRAME];
        for (frame, packet) in &sent {
            dec.decode(packet, &mut buf).unwrap();
            let peak = buf.iter().fold(0.0_f32, |m, s| m.max(s.abs()));
            assert!(
                peak < 1e-4,
                "denoise={denoise}: pre-mute half frame leaked into frame {frame}, peak={peak}"
            );
            let mut fec = [0.0; FRAME];
            dec.decode_fec(packet, &mut fec).unwrap();
            let fec_peak = fec.iter().fold(0.0_f32, |m, s| m.max(s.abs()));
            assert!(
                fec_peak < 1e-4,
                "denoise={denoise}: pre-mute audio leaked into FEC of frame {frame}, peak={fec_peak}"
            );
        }
    }
}

/// 试音 plays the muted microphone as a receiver would, through Opus,
/// with a lead of 480 samples in 10 ms periods, and sends nothing. Once it
/// is off, nothing more of the microphone plays.
#[test]
fn a_mic_test_plays_what_would_go_out_until_it_ends() {
    let tone = sine(440.0, 0.5, 1);
    let (mut media, mut port) = keyed();
    port.mute().set(true);
    port.set_loopback(true);
    let boundary = port.boundary();
    let run = |media: &mut Media| {
        let mut heard = Vec::new();
        for period in tone.chunks(FRAME / 2) {
            let mut out = [0.0; FRAME / 2];
            process(media, &boundary, period, &mut out);
            heard.extend(out);
        }
        heard
    };
    let heard = run(&mut media);
    // Frame 0 is whole in the second period, which plays the lead, so it
    // plays from the third.
    let delay = FRAME;
    let whole = (heard.len() - delay) / FRAME * FRAME;
    assert_plays(&heard, &reference(&tone)[..whole], delay, "test on");
    let mut sent = 0;
    port.collect(|_, _| sent += 1);
    assert_eq!(sent, 0, "muted, nothing goes out");

    port.set_loopback(false);
    assert!(run(&mut media).iter().all(|&s| s == 0.0), "test off");
}

/// Where a canceller listens, `own` gets the part of the output that is
/// 试音, and nothing else: the output less it is what plays without 试音,
/// a cue included.
#[test]
fn own_holds_the_mic_test_and_nothing_else() {
    let tone = sine(440.0, 0.3, 1);
    let run = |looping: bool| {
        let (mut media, port) = keyed();
        port.mute().set(true);
        port.set_loopback(looping);
        port.cue(Cue::ALL[0]);
        let boundary = port.boundary();
        let (mut rest, mut mine) = (Vec::new(), 0.0_f32);
        for period in tone.chunks(FRAME / 2) {
            let (mut out, mut own) = ([0.0; FRAME / 2], [0.0; FRAME / 2]);
            let mic = Mic {
                epoch: boundary.epoch(),
                leveled: true,
                ..Mic::default()
            };
            centred("process", &mut out, |out| {
                media.process(period, mic, out, Some(&mut own))
            });
            rest.extend(out.iter().zip(&own).map(|(out, own)| out - own));
            mine = own.iter().fold(mine, |m, s| m.max(s.abs()));
        }
        (rest, mine)
    };
    let ((with, mine), (without, none)) = (run(true), run(false));
    assert!(mine > 0.1 && none == 0.0, "{mine} {none}");
    assert!(without.iter().any(|&s| s != 0.0), "the cue played");
    let off = with.iter().zip(&without).map(|(a, b)| (a - b).abs());
    assert!(off.fold(0.0, f32::max) < 1e-6);
}

/// In the voice mode, 试音 plays each run of frames that goes out whole
/// and in order, the gate's pre-roll first, as a receiver plays them. The
/// talk key's 试音, which plays every frame, gives each frame's sound.
#[test]
fn a_mic_test_plays_the_pre_roll_that_goes_out() {
    let talk = quiet_speech();
    let run = |key: bool| {
        let (mut media, mut port) = media().unwrap();
        port.set_loopback(true);
        if key {
            port.talk().set(Some(true));
        }
        let (mut heard, mut sent) = (Vec::new(), Vec::new());
        for period in talk.chunks(FRAME / 2) {
            let mut out = [0.0; FRAME / 2];
            process(&mut media, &port.boundary(), period, &mut out);
            heard.extend(out);
            port.collect(|frame, _| sent.push(frame as usize));
        }
        (heard, sent)
    };
    let (every, _) = run(true);
    let (heard, sent) = run(false);
    // As in `a_mic_test_plays_what_would_go_out_until_it_ends`.
    let frame = |k: usize| &every[FRAME + k * FRAME..FRAME + (k + 1) * FRAME];
    let mut runs: Vec<Vec<usize>> = Vec::new();
    for &k in &sent {
        match runs.last_mut() {
            Some(run) if run.last() == Some(&(k - 1)) => run.push(k),
            _ => runs.push(vec![k]),
        }
    }
    assert!(runs.len() >= 2, "{} runs", runs.len());
    let mut from = 0;
    for run in runs
        .iter()
        .filter(|run| run[run.len() - 1] < talk.len() / FRAME - 10)
    {
        let want: Vec<f32> = run.iter().flat_map(|&k| frame(k).to_vec()).collect();
        let at = (from..heard.len() - want.len()).find(|&at| heard[at..at + want.len()] == want);
        assert!(
            at.is_some(),
            "frames {}..={} not played whole",
            run[0],
            run[run.len() - 1]
        );
        from = at.unwrap() + want.len();
    }
}

/// A crossing of the capture boundary drops queued packets, half-frames,
/// and encoder/denoiser history without touching the heap on the audio
/// thread.
#[test]
fn a_crossing_drops_queued_packets_and_resets_half_frame_and_history() {
    let tone = sine(440.0, 0.5, 1);
    for denoise in [false, true] {
        let (mut sender, mut link) = keyed();
        link.set_denoise(denoise);
        // Feed 2.5 frames of tone so outbox holds 2 packets and captured holds half a frame.
        process(
            &mut sender,
            &link.boundary(),
            &tone[..2 * FRAME + FRAME / 2],
            &mut vec![0.0; 2 * FRAME + FRAME / 2],
        );
        link.boundary().cross();
        // Nothing from before the boundary leaves collect.
        let mut leaked = 0;
        link.collect(|_, _| leaked += 1);
        assert_eq!(leaked, 0, "denoise={denoise}: pre-reset packets leaked");

        // Silence after reset decodes to silence (no half frame, no denoiser/encoder tail).
        let mut after = Vec::new();
        for _ in 0..4 {
            process(
                &mut sender,
                &link.boundary(),
                &[0.0; FRAME],
                &mut [0.0; FRAME],
            );
            link.collect(|frame, pkt| after.push((frame, pkt.to_vec())));
        }
        assert_eq!(after.len(), 4);
        let mut dec = Decoder::new().unwrap();
        let mut buf = [0.0; FRAME];
        for (frame, pkt) in &after {
            dec.decode(pkt, &mut buf).unwrap();
            let peak = buf.iter().fold(0.0_f32, |m, s| m.max(s.abs()));
            assert!(
                peak < 1e-4,
                "denoise={denoise}: pre-reset state leaked into frame {frame}, peak={peak}"
            );
        }
    }
}

/// `reset_playback` discards queued packets and resets tracks without touching
/// the heap on the audio thread, while preserving speaker gains.
#[test]
fn reset_playback_discards_stale_audio_and_preserves_gain() {
    let talk = encode(&sine(440.0, 0.5, 1));
    let (mut receiver, mut port) = media().unwrap();
    port.set_gain(0, 0.5);
    for (frame, pkt) in talk.iter().enumerate().take(10) {
        port.deliver(0, frame as u32, pkt);
    }
    // Start playing a couple frames so jitter buffer and decoder hold state.
    let mut out = [0.0; FRAME];
    for _ in 0..3 {
        process(&mut receiver, &port.boundary(), &[0.0; FRAME], &mut out);
    }
    // Queue more packets before a device stop, then reset playback.
    for (frame, pkt) in talk.iter().enumerate().skip(10).take(10) {
        port.deliver(0, frame as u32, pkt);
    }
    port.reset_playback();
    // Subsequent callbacks without new packets play exact silence (no stale peak).
    let mut peak = 0.0_f32;
    for _ in 0..10 {
        process(&mut receiver, &port.boundary(), &[0.0; FRAME], &mut out);
        peak = peak.max(out.iter().fold(0.0_f32, |m, s| m.max(s.abs())));
    }
    assert_eq!(peak, 0.0, "stale playback leaked after reset_playback");

    // New packets delivered after reset play at the preserved gain (0.5).
    let mut after = Vec::new();
    for (frame, pkt) in talk.iter().enumerate().take(20) {
        port.deliver(0, 100 + frame as u32, pkt);
        process(&mut receiver, &port.boundary(), &[0.0; FRAME], &mut out);
        after.extend_from_slice(&out);
    }
    let after_peak = after.iter().fold(0.0_f32, |m, s| m.max(s.abs()));
    assert!(
        (0.15..0.35).contains(&after_peak),
        "preserved 0.5 gain should yield ~0.25 peak, got {after_peak}"
    );
}

/// An unmute that lands while a callback runs takes effect from the next
/// one: this one's input was captured while muted.
#[test]
fn an_unmute_during_a_callback_sends_nothing_of_it() {
    let quiet = encode(&[0.0; FRAME]).swap_remove(0);
    let muted = || {
        let (media, port) = queued(&quiet);
        port.mute().set(true);
        (media, port)
    };
    let leak = |frame| panic!("sent frame {frame}, captured while muted");
    let talk = sine(440.0, 0.5, 1);
    let unmute = |port: &mut Port| port.mute().set(false);
    let mut port = amid_callback(muted, &talk[..FRAME], &mut [0.0; FRAME], unmute, leak);
    port.collect(|frame, _| leak(frame));
}

/// The core sets gains from -30 to +10 dB as 10^(dB / 20).
fn db(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// Each gain here is set before the speaker's first packet.
#[test]
fn a_gain_scales_its_speaker_by_exactly_that_much_and_no_other() {
    let (a, b) = (sine(440.0, 0.2, 1), sine(660.0, 0.2, 1));
    let sizes = chunks(&[256], a.len());
    let a_alone = transmit(&[&a], &sizes, |_| {});
    let b_alone = transmit(&[&b], &sizes, |_| {});
    assert!(level(&a_alone) > 0.1 && level(&b_alone) > 0.1);
    // Speaker 1 is turned, speaker 0 is not.
    let top = [(db(-30.0), db(-30.0)), (0.5, 0.5), (db(10.0), db(10.0))];
    for (gain, applied) in top.into_iter().chain([(5.0, db(10.0))]) {
        let heard = transmit(&[&b, &a], &sizes, |port| port.set_gain(1, gain));
        let expected: Vec<f32> = (b_alone.iter().zip(&a_alone))
            .map(|(b, a)| b + a * applied)
            .collect();
        assert!(heard == expected, "gain {gain}");
    }
    for gain in [0.0, -0.0, -1.0, f32::NAN] {
        let heard = transmit(&[&a, &b], &sizes, |port| port.set_gain(0, gain));
        assert!(heard == b_alone, "gain {gain}");
    }
}

/// A loud speaker turned up 10 dB goes past full scale. The mix is turned
/// down to fit, not clipped, so it keeps its shape.
#[test]
fn a_loud_speaker_turned_up_is_limited_not_clipped() {
    let a = sine(200.0, 0.5, 1);
    let sizes = chunks(&[256], a.len());
    let alone = transmit(&[&a], &sizes, |_| {});
    let heard = transmit(&[&a], &sizes, |port| port.set_gain(0, db(10.0)));
    assert!(heard.iter().all(|s| s.abs() <= 1.0));
    let steady = SAMPLE_RATE as usize / 2..SAMPLE_RATE as usize;
    let shape = distortion(&alone[steady.clone()], &heard[steady]);
    assert!(shape < 0.02, "THD+N {shape}");
}

/// A malformed packet can decode far past full scale. 200 ms on, the others
/// play as they would without it.
#[test]
fn a_malformed_packet_turns_no_one_else_down_for_long() {
    let bad = [0x98, 0x6f, 0xd7, 0xa3, 0x34];
    let mut out = [0.0; FRAME];
    Decoder::new().unwrap().decode(&bad, &mut out).unwrap();
    let peak = out.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    assert!(peak > 100.0, "peak {peak}");
    let talk = encode(&sine(440.0, 0.3, 1));
    let run = |bad_at: Option<usize>| {
        let (mut receiver, mut port) = media().unwrap();
        let mut heard = Vec::new();
        for (frame, packet) in talk.iter().enumerate() {
            port.deliver(1, frame as u32, packet);
            if bad_at == Some(frame) {
                port.deliver(2, 0, &bad);
            }
            let mut out = [0.0; FRAME];
            process(&mut receiver, &port.boundary(), &[0.0; FRAME], &mut out);
            port.collect(|_, _| {});
            heard.push(out);
        }
        heard
    };
    let (plain, heard) = (run(None), run(Some(10)));
    assert!(level(&plain[30]) > 0.1);
    assert!(heard[20..] == plain[20..]);
}

/// One frame per callback. A speaker talks in callbacks 0 to 49 and 150 to
/// 199, its track freed in between, and `act` runs before each callback.
fn talks_twice(mut act: impl FnMut(usize, &mut Port)) -> Vec<[f32; FRAME]> {
    let talk = encode(&sine(440.0, 0.2, 1));
    let (mut receiver, mut port) = media().unwrap();
    let mut heard = Vec::with_capacity(250);
    for callback in 0..250 {
        let frame = callback % 150;
        if let Some(packet) = talk.get(frame) {
            port.deliver(0, frame as u32, packet);
        }
        act(callback, &mut port);
        let mut out = [0.0; FRAME];
        process(&mut receiver, &port.boundary(), &[0.0; FRAME], &mut out);
        port.collect(|_, _| {});
        heard.push(out);
    }
    heard
}

#[test]
fn a_gain_holds_from_the_next_tick_and_for_the_speakers_next_track() {
    let plain = talks_twice(|_, _| {});
    let heard = talks_twice(|callback, port| {
        if callback == 20 {
            port.set_gain(0, 0.5);
        }
    });
    assert!(level(&plain[160]) > 0.1, "the second talk is not heard");
    for (callback, (heard, plain)) in heard.iter().zip(&plain).enumerate() {
        let gain = if callback < 20 { 1.0 } else { 0.5 };
        let scaled = plain.map(|s| s * gain);
        assert!(*heard == scaled, "callback {callback}");
    }
}

#[test]
fn deafened_plays_silence_and_sound_comes_back_with_the_talk_as_it_is_then() {
    let plain = talks_twice(|_, _| {});
    let heard = talks_twice(|callback, port| match callback {
        30 | 170 => port.set_deafened(true),
        40 | 190 => port.set_deafened(false),
        _ => {}
    });
    let deafened = |c| (30..40).contains(&c) || (170..190).contains(&c);
    assert!(level(&plain[35]) > 0.1 && level(&plain[45]) > 0.1);
    for (callback, (heard, plain)) in heard.iter().zip(&plain).enumerate() {
        let expected = if deafened(callback) {
            [0.0; FRAME]
        } else {
            *plain
        };
        assert!(*heard == expected, "callback {callback}");
    }
}

/// Sound off silences from the next callback on, also one that starts
/// inside a frame.
#[test]
fn deafened_plays_silence_from_the_next_callback_also_inside_a_frame() {
    const N: usize = 256;
    // 40 callbacks are 10,240 samples: 10 frames and 640 samples.
    const AT: usize = 40 * N;
    let talk = sine(440.0, 0.5, 1);
    let run = |deafen: bool| {
        let (mut sender, mut link) = keyed();
        let (mut receiver, mut port) = media().unwrap();
        let mut heard = vec![0.0; 150 * N];
        for at in (0..heard.len()).step_by(N) {
            process(
                &mut sender,
                &link.boundary(),
                &talk[at..at + N],
                &mut [0.0; N],
            );
            link.collect(|frame, packet| port.deliver(0, frame, packet));
            port.set_deafened(deafen && at >= AT);
            process(
                &mut receiver,
                &port.boundary(),
                &[0.0; N],
                &mut heard[at..at + N],
            );
            port.collect(|_, _| {});
        }
        heard
    };
    let (plain, heard) = (run(false), run(true));
    assert!(level(&plain[AT..AT + N]) > 0.1);
    assert!(heard[..AT] == plain[..AT]);
    assert!(heard[AT..].iter().all(|&s| s == 0.0));
}

/// Sound off that lands while a callback runs takes effect from the next.
#[test]
fn a_deafen_during_a_callback_leaves_that_callback_whole() {
    let tone = encode(&sine(440.0, 0.5, 1)).swap_remove(0);
    let (mut media, port) = queued(&tone);
    let mut plain = [0.0; 4 * FRAME];
    process(&mut media, &port.boundary(), &[], &mut plain);
    assert!(level(&plain) > 0.1);
    let mut amid = [0.0; 4 * FRAME];
    let deafen = |port: &mut Port| port.set_deafened(true);
    amid_callback(|| queued(&tone), &[], &mut amid, deafen, |_| {});
    assert!(amid == plain);
}

/// Stereo packets of `left` and `right`, as a share sends its sound.
fn share_packets(left: &[f32], right: &[f32]) -> Vec<Vec<u8>> {
    let mut encoder = Encoder::share().unwrap();
    let mut buf = [0; MAX_PACKET];
    let pcm: Vec<f32> = left.iter().zip(right).flat_map(|(&l, &r)| [l, r]).collect();
    let packet = |frame: &[f32; 2 * FRAME]| {
        let len = encoder.encode(frame, &mut buf).unwrap();
        buf[..len].to_vec()
    };
    pcm.as_chunks().0.iter().map(packet).collect()
}

/// The level of the tone at `hz` in `heard`.
fn tone_at(heard: &[f32], hz: f32) -> f32 {
    let (mut re, mut im) = (0.0, 0.0);
    for (n, s) in heard.iter().enumerate() {
        let phase = 2.0 * std::f32::consts::PI * hz * n as f32 / SAMPLE_RATE as f32;
        (re, im) = (re + s * phase.cos(), im + s * phase.sin());
    }
    2.0 * (re * re + im * im).sqrt() / heard.len() as f32
}

/// A voice on speaker 1 and on speaker 2 a share with sound at `game` on
/// its left alone, one second, and what the listener plays of the last
/// 0.4 s, side by side. `mix` is the speaker's, and `act` runs on the Port
/// before each frame.
fn voice_and_share(game: f32, mix: bool, mut act: impl FnMut(&mut Port)) -> [Vec<f32>; 2] {
    let voice = encode(&sine(440.0, 0.2, 1));
    let game = sine(1000.0, game, 1);
    let share = share_packets(&game, &vec![0.0; game.len()]);
    let (mut media, mut port) = media().unwrap();
    let mut heard = Vec::new();
    for (n, (voice, share)) in voice.iter().zip(&share).enumerate() {
        act(&mut port);
        port.deliver(1, n as u32, voice);
        port.deliver_share(2, n as u32, share, Duration::ZERO);
        let mic = Mic {
            epoch: port.boundary().epoch(),
            mix,
            ..Mic::default()
        };
        let mut out = [[0.0; 2]; FRAME];
        without_heap("process", || media.process(&[], mic, &mut out, None));
        port.collect(|_, _| {});
        heard.extend(out);
    }
    let heard = heard.split_off(30 * FRAME);
    [0, 1].map(|side| heard.iter().map(|sample| sample[side]).collect())
}

/// The share's sound plays on its side with the voices on both, at the
/// gain its speaker has, and sound off silences it with them.
#[test]
fn a_shares_sound_is_mixed_with_the_voices_at_its_own_gain() {
    let [left, right] = voice_and_share(0.2, false, |_| {});
    let (voice, game) = (tone_at(&left, 440.0), tone_at(&left, 1000.0));
    assert!(voice > 0.15 && game > 0.15, "voice {voice}, game {game}");
    let (other, leak) = (tone_at(&right, 440.0), tone_at(&right, 1000.0));
    assert!((other / voice - 1.0).abs() < 0.01, "voice {voice}, {other}");
    assert!(leak < 0.001, "the share on the right at {leak}");
    let [halved, _] = voice_and_share(0.2, false, |port| port.set_gain(2, 0.5));
    let ratio = tone_at(&halved, 1000.0) / game;
    assert!((0.45..0.55).contains(&ratio), "the share at {ratio}");
    let voice_ratio = tone_at(&halved, 440.0) / voice;
    assert!(
        (0.95..1.05).contains(&voice_ratio),
        "the voice at {voice_ratio}"
    );
    let off = voice_and_share(0.2, false, |port| port.set_deafened(true));
    assert!(off.iter().flatten().all(|&s| s == 0.0), "sound off");
}

/// Where both sides play their mix, a share too loud for one side turns
/// the voices down only if the mix is too loud.
#[test]
fn a_share_loud_on_one_side_leaves_the_voices_alone_in_a_mix() {
    let loud = |port: &mut Port| port.set_gain(2, MAX_GAIN);
    let [alone, _] = voice_and_share(0.0, true, |_| {});
    let [left, right] = voice_and_share(0.4, true, loud);
    assert!(left == right, "the sides differ");
    let game = tone_at(&left, 1000.0);
    assert!((0.55..0.7).contains(&game), "the share at {game}");
    let ratio = tone_at(&left, 440.0) / tone_at(&alone, 440.0);
    assert!((0.98..1.02).contains(&ratio), "the voice at {ratio}");
}

/// Recorded speech from `speakers` at once, each losing the same six
/// frames in the middle of a word, and what the listener plays of the
/// fifth, which no FEC rebuilds, in callbacks of `period` samples. `act` runs on the Port first.
fn fifth_lost_frame(speakers: u32, period: usize, act: impl Fn(&mut Port)) -> Vec<Stereo> {
    let talk: Vec<f32> = quiet_speech().iter().map(|s| 10.0 * s).collect();
    let packets = encode(&talk[..60 * FRAME]);
    // The loudest frame that has speech before it and after the loss.
    let loud = |n: &usize| (level(&talk[n * FRAME..][..FRAME]) * 1e6) as u32;
    let last = (20..50).max_by_key(loud).unwrap();
    let (mut media, mut port) = media().unwrap();
    act(&mut port);
    let mut heard = Vec::new();
    for (n, packet) in packets.iter().enumerate() {
        if !(last + 1..=last + 6).contains(&n) {
            (0..speakers).for_each(|who| port.deliver(who, n as u32, packet));
        }
        let mic = Mic {
            epoch: port.boundary().epoch(),
            ..Mic::default()
        };
        for _ in 0..FRAME / period {
            let mut out = vec![[0.0; 2]; period];
            media.process(&[], mic, &mut out, None);
            heard.extend(out);
        }
        port.collect(|_, _| {});
    }
    // A frame plays one tick after it arrives.
    heard[(last + 6) * FRAME..][..FRAME].to_vec()
}

/// Speakers the listener muted take no place on the networks from the one
/// they hear, whose track `Media` renders after theirs, as it came first.
#[test]
fn a_loss_sounds_the_same_with_muted_speakers() {
    let muted = fifth_lost_frame(6, FRAME, |port| {
        (1..6).for_each(|who| port.set_gain(who, 0.0))
    });
    let alone = fifth_lost_frame(1, FRAME, |_| {});
    assert!(level(&muted.iter().map(|s| s[0]).collect::<Vec<_>>()) > 1e-3);
    assert!(muted == alone);
}

/// A callback too short to pay for the networks conceals without them, so
/// the voice fades as it did before there were any.
#[test]
fn a_loss_in_short_callbacks_runs_no_network() {
    let sides =
        |out: Vec<Stereo>| level(&out.into_iter().map(|[left, _]| left).collect::<Vec<_>>());
    let long = sides(fifth_lost_frame(1, FRAME, |_| {}));
    let short = sides(fifth_lost_frame(1, 64, |_| {}));
    assert!(
        long > 3.0 * short,
        "{long} in long callbacks, {short} in short"
    );
}

/// Sound off is for this listener alone: the microphone still sends.
#[test]
fn deafened_still_sends() {
    let talk = sine(440.0, 0.5, 1);
    let (mut sender, mut link) = media().unwrap();
    link.set_deafened(true);
    let mut sent = Vec::new();
    for frame in talk.as_chunks::<FRAME>().0.iter().take(10) {
        process(&mut sender, &link.boundary(), frame, &mut [0.0; FRAME]);
        link.collect(|frame, packet| sent.push((frame, packet.to_vec())));
    }
    let frames = talk[..10 * FRAME].to_vec();
    assert!(sent.into_iter().map(|(_, p)| p).eq(encode(&frames)));
}

/// What one Denoiser makes of `input`, frame by frame: the frames and
/// their ratings.
fn denoised(input: &[f32]) -> (Vec<f32>, Vec<f32>) {
    let mut denoiser = Denoiser::new();
    let (mut clean, mut voice) = (Vec::new(), Vec::new());
    for frame in input.as_chunks::<FRAME>().0 {
        let mut frame = *frame;
        voice.push(denoiser.process(&mut frame));
        denoiser.restore(&mut frame);
        clean.extend_from_slice(&frame);
    }
    (clean, voice)
}

/// The voice gate rates what the microphone captured, also with the noise
/// left in, and the frames go out denoised only while noise suppression is
/// on.
#[test]
fn the_gate_rates_the_capture_and_frames_go_denoised_only_when_asked() {
    let talk = [vec![0.0; 10 * FRAME], voice(1.0, &[(0.0, 1.0)])].concat();
    let (clean, rated) = denoised(&talk);
    let (mut gate, mut held) = (Gate::new(), PreRoll::new());
    let mut gated = Vec::new();
    let mut vad = Vad::new();
    for ((frame, &voice), pcm) in (0..).zip(&rated).zip(talk.as_chunks().0) {
        let step = gate.step(Threshold::Auto.hears(voice, vad.process(pcm), f32::NAN));
        held.take(frame, step, |frame| gated.push(frame));
    }
    assert!(gated.len() >= 40 && gated[0] >= 6, "{gated:?}");
    for denoise in [false, true] {
        let (mut sender, mut link) = media().unwrap();
        link.set_denoise(denoise);
        let mut sent = Vec::new();
        for frame in talk.chunks(256) {
            process(&mut sender, &link.boundary(), frame, &mut [0.0; 256]);
            link.collect(|frame, packet| sent.push((frame, packet.to_vec())));
        }
        let encoded = encode(if denoise { &clean } else { &talk });
        let expected = gated.iter().map(|&k| (k, encoded[k as usize].clone()));
        assert!(sent.into_iter().eq(expected), "denoise {denoise}");
    }
}

/// 2 s of recorded speech with a pause, 8 times, at about -40 dBFS:
/// `silero/export.py fixture` turned down 20 dB.
fn quiet_speech() -> Vec<f32> {
    let pcm = include_bytes!("../silero/fixture.pcm").as_chunks().0.iter();
    let once: Vec<f32> = pcm
        .map(|b| 0.1 * f32::from(i16::from_le_bytes(*b)) / 32768.0)
        .collect();
    once.repeat(8)
}

/// A microphone that its platform does not level goes out leveled. The
/// gate and the meter rate each frame before the level changes, so they
/// send the same frames and read the same levels either way.
#[test]
fn a_microphone_no_platform_levels_goes_out_leveled_and_gated_as_before() {
    let talk = quiet_speech();
    let run = |leveled: bool| {
        let (mut media, mut port) = media().unwrap();
        let mut decoder = Decoder::new().unwrap();
        let (mut sent, mut heard, mut levels) = (Vec::new(), Vec::new(), Vec::new());
        for chunk in talk.chunks(480) {
            let boundary = port.boundary();
            capture(&mut media, &boundary, chunk, &mut [0.0; 480], leveled);
            port.collect(|frame, packet| {
                let mut pcm = [0.0; FRAME];
                decoder.decode(packet, &mut pcm).unwrap();
                sent.push(frame);
                // The second half, by when the gain has adapted.
                if frame as usize >= talk.len() / FRAME / 2 {
                    heard.extend_from_slice(&pcm);
                }
            });
            levels.push(port.level());
        }
        (sent, 20.0 * level(&heard).log10(), levels)
    };
    let (sent, as_is, levels) = run(true);
    let (sent_leveled, leveled, levels_leveled) = run(false);
    println!(
        "speech sent at {as_is:.1} dBFS as captured, {leveled:.1} dBFS leveled, {} frames",
        sent.len()
    );
    assert!(sent.len() > 200);
    assert_eq!(sent, sent_leveled);
    assert_eq!(levels, levels_leveled);
    assert!(leveled > as_is + 10.0, "{as_is} -> {leveled}");
}

/// The gain AGC learned in 12 s of quiet speech, with the talk key down or
/// up, holds over a mute and a press of the key, which cross the capture
/// boundary, and a new unit, a new microphone, starts again at 0 dB.
/// Returns the gain in dB over the speech of the second after the change,
/// and the frames it counts.
fn gain_after(new_unit: bool, down: bool) -> (f32, usize) {
    let talk = quiet_speech();
    let (mut media, mut port) = keyed();
    port.talk().set(Some(down));
    let (mut decoder, mut sent) = (Decoder::new().unwrap(), Vec::new());
    let change = 12 * SAMPLE_RATE as usize / FRAME;
    for (k, frame) in talk.chunks(FRAME).enumerate().take(change + 50) {
        if k == change {
            port.mute().set(true);
            port.mute().set(false);
            port.talk().set(Some(false));
            port.talk().set(Some(true));
        }
        let mic = Mic {
            epoch: port.boundary().epoch(),
            leveled: false,
            unit: if new_unit && k >= change { 2 } else { 1 },
            ..Mic::default()
        };
        let mut out = [[0.0; 2]; FRAME];
        without_heap("process", || media.process(frame, mic, &mut out, None));
        port.collect(|frame, packet| {
            let mut pcm = [0.0; FRAME];
            decoder.decode(packet, &mut pcm).unwrap();
            sent.push((frame as usize, pcm));
        });
    }
    let after = sent.iter().filter(|(k, _)| *k >= change);
    let said = |k: usize| &talk[k * FRAME..(k + 1) * FRAME];
    let top = (change..change + 50)
        .map(|k| level(said(k)))
        .fold(0.0, f32::max);
    let speech: Vec<_> = after
        .filter(|(k, _)| level(said(*k)) > top / 30.0)
        .collect();
    let heard: Vec<f32> = speech.iter().flat_map(|(_, pcm)| *pcm).collect();
    let said: Vec<f32> = speech.iter().flat_map(|(k, _)| said(*k).to_vec()).collect();
    (20.0 * (level(&heard) / level(&said)).log10(), speech.len())
}

#[test]
fn agc_keeps_its_gain_on_one_microphone_and_starts_anew_on_the_next() {
    let ((kept, n), (fresh, m)) = (gain_after(false, true), gain_after(true, true));
    println!("after a mute and a press: {kept:.1} dB; a new unit: {fresh:.1} dB");
    assert!(n > 10 && m > 10, "{n} {m} speech frames");
    assert!(kept > 10.0, "the gain went: {kept:.1} dB");
    let (up, n) = gain_after(false, false);
    assert!(
        n > 10 && up > 10.0,
        "the first talk: {up:.1} dB, {n} frames"
    );
    assert!(fresh.abs() < 4.0, "the gain stayed: {fresh:.1} dB");
}

/// What `port` sends and the levels it reads, per 20 ms, for `input`
/// after 200 ms of silence.
fn metered(media: &mut Media, port: &mut Port, input: &[f32]) -> (usize, Vec<MicLevel>) {
    let input = [vec![0.0; 10 * FRAME], input.to_vec()].concat();
    let (mut sent, mut levels) = (0, Vec::new());
    for frame in input.chunks(FRAME) {
        process(media, &port.boundary(), frame, &mut [0.0; FRAME]);
        port.collect(|_, _| sent += 1);
        levels.push(port.level());
    }
    (sent, levels)
}

/// The loudest frame of `levels` in dBFS, and whether the gate opened.
fn loudest(levels: &[MicLevel]) -> (i8, bool) {
    let db = levels.iter().map(|l| l.db).max().unwrap();
    (db, levels.iter().any(|l| l.open))
}

/// The 1 s voice, 50 frames, peaks at about -17 dBFS a frame. On Auto the
/// gate sends it all and is open at its end. At -20 dBFS it sends only the
/// louder part and has shut by the end. Over the peak nothing goes. The
/// meter shows the level and whether the gate is open.
#[test]
fn the_gate_opens_over_the_threshold_and_the_meter_shows_level_and_gate() {
    let talk = voice(1.0, &[(0.0, 1.0)]);
    // Measured: Auto 53 frames, -20 dBFS 34.
    for (threshold, sends, open_at_end) in [
        (Threshold::Auto, 45..=60, true),
        (Threshold::Level(-20), 25..=42, false),
        (Threshold::Level(-3), 0..=0, false),
    ] {
        let (mut media, mut port) = media().unwrap();
        port.set_threshold(threshold);
        let (sent, levels) = metered(&mut media, &mut port, &talk);
        let (db, open) = loudest(&levels);
        assert!((-20..=-14).contains(&db), "{threshold:?}: {db}");
        assert!(sends.contains(&sent), "{threshold:?}: sent {sent}");
        assert_eq!(open, sent > 0, "{threshold:?}");
        let end = levels.last().unwrap().open;
        assert_eq!(end, open_at_end, "{threshold:?}");
        assert_eq!(levels[5], MicLevel::default(), "silence reads the floor");
    }
}

/// Muted, the microphone is rated only while a meter reads it, and
/// nothing it hears then is ever sent.
#[test]
fn a_muted_mic_reads_only_while_metering_and_sends_nothing() {
    let talk = voice(1.0, &[(0.0, 1.0)]);
    let (mut media, mut port) = media().unwrap();
    port.mute().set(true);
    let (sent, levels) = metered(&mut media, &mut port, &talk);
    assert_eq!((sent, *levels.last().unwrap()), (0, MicLevel::default()));
    port.set_metering(true);
    let (sent, levels) = metered(&mut media, &mut port, &talk);
    assert_eq!(sent, 0);
    let (db, open) = loudest(&levels);
    assert!(open && (-20..=-14).contains(&db), "{levels:?}");
    port.mute().set(false);
    let (sent, _) = metered(&mut media, &mut port, &[0.0; 20 * FRAME]);
    assert_eq!(sent, 0, "what the meter heard muted stays unsent");
}

/// The meter falls slowly enough to read: 30 dB a second.
#[test]
fn the_meter_rises_at_once_and_falls_30_db_a_second() {
    let tone = sine(440.0, 0.5, 1);
    let (mut media, mut port) = media().unwrap();
    let input = [&tone[..20 * FRAME], &[0.0; 25 * FRAME]].concat();
    let (_, levels) = metered(&mut media, &mut port, &input);
    // RNNoise's frame of delay, and the meter's every other frame.
    assert!(levels[12].db >= -12, "{levels:?}");
    let loud = levels.iter().map(|l| l.db).max().unwrap();
    let falls = levels.iter().rposition(|l| l.db == loud).unwrap();
    // 0.4 s later: 12 dB down, give or take a frame.
    let later = levels[falls + 20].db;
    assert!((loud - 13..=loud - 11).contains(&later), "{levels:?}");
}

/// A `send` that takes long enough for a quiet speaker's second to pass
/// releases their track in that same collect.
#[test]
fn collect_releases_by_the_clock_after_its_sends() {
    let (talk, packet) = (sine(440.0, 0.2, 1), encode(&[0.0; FRAME]).swap_remove(0));
    let (mut media, mut port) = keyed();
    let boundary = port.boundary();
    let base = counts();
    port.deliver(0, 0, &packet);
    process(&mut media, &boundary, &talk[..FRAME], &mut [0.0; FRAME]);
    port.collect(|_, _| {});
    let track = counts().since(base).live;
    process(
        &mut media,
        &boundary,
        &talk[FRAME..2 * FRAME],
        &mut [0.0; FRAME],
    );
    port.collect(|_, _| {
        process(
            &mut media,
            &boundary,
            &[],
            &mut vec![0.0; SAMPLE_RATE as usize],
        )
    });
    // The audio thread hands the track back, and the next collect frees it.
    process(&mut media, &boundary, &[], &mut []);
    port.collect(|_, _| {});
    let left = counts().since(base).live;
    assert!(left < track / 10, "{left} of {track} bytes left");
}

/// The Port reads the playback clock as what has played: while a callback
/// runs, its samples do not count yet. So what the Port does by the clock,
/// such as a release, never reaches the talk that callback still plays.
#[test]
fn the_clock_counts_a_callback_once_it_has_played() {
    // The jitter buffer plays some of a burst this long.
    let talk = encode(&sine(440.0, 0.5, 4));
    let run = |watch: bool| {
        let (mut media, mut port) = media().unwrap();
        let boundary = port.boundary();
        for (frame, packet) in talk.iter().enumerate() {
            port.deliver(0, frame as u32, packet);
        }
        let mut heard = vec![0.0; 10 * SAMPLE_RATE as usize];
        thread::scope(|s| {
            if watch {
                let (ready, go) = mpsc::channel();
                s.spawn(move || {
                    ready.send(()).unwrap();
                    while port.played() == 0 {
                        std::hint::spin_loop();
                    }
                    port.set_gain(0, 0.0);
                });
                go.recv().unwrap();
            }
            process(&mut media, &boundary, &[], &mut heard);
        });
        heard
    };
    let plain = run(false);
    let loud = plain.chunks(FRAME).filter(|f| level(f) > 0.1).count();
    assert!(loud >= 10, "{loud} frames heard");
    assert!(run(true) == plain, "a gain set mid-callback reached it");
}

/// The Port keeps a speaker only while it holds something for them other
/// than the defaults, so its table shrinks back after many gains.
#[test]
fn gains_set_back_to_1_or_forgotten_leave_nothing_behind() {
    let (_media, mut port) = media().unwrap();
    let base = counts();
    for speaker in 0..10_000 {
        port.set_gain(speaker, 0.5);
    }
    let most = counts().since(base).live;
    for speaker in 0..5_000 {
        port.set_gain(speaker, 1.0);
    }
    for speaker in 5_000..10_000 {
        port.forget(speaker);
    }
    port.collect(|_, _| {});
    let left = counts().since(base).live;
    assert!(left < most / 50, "{left} of {most} bytes left");
}

/// A session that leaves is forgotten, so the next one given its number
/// starts at gain 1. One muted stays silent while their track plays out what
/// it holds, here after their last packet in callback 49.
#[test]
fn a_forgotten_speakers_number_starts_again_at_gain_1() {
    let plain = talks_twice(|_, _| {});
    assert!(level(&plain[50]) > 0.1 && level(&plain[160]) > 0.1);
    for forgotten in [50, 100] {
        let heard = talks_twice(|callback, port| {
            if callback == 0 {
                port.set_gain(0, 0.0);
            }
            if callback == forgotten {
                port.forget(0);
            }
        });
        let silent = heard[..150].iter().all(|f| f.iter().all(|&s| s == 0.0));
        assert!(silent, "callback {forgotten}");
        assert!(heard[150..] == plain[150..], "callback {forgotten}");
    }
}

fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0.0, |m, s| m.max(s.abs()))
}

/// A playback reset, as on a leave or a device failure, keeps the release
/// clock: the tracks of speakers who never come back are freed, so a new
/// speaker is still heard after many resets.
#[test]
fn a_playback_reset_still_frees_the_tracks_of_speakers_gone_quiet() {
    let quiet = encode(&[0.0; FRAME]).swap_remove(0);
    let loud = encode(&sine(440.0, 0.5, 1)).swap_remove(0);
    let (mut receiver, mut port) = media().unwrap();
    for speaker in 0..64 {
        port.deliver(speaker, 0, &quiet);
    }
    process(&mut receiver, &port.boundary(), &[], &mut [0.0; FRAME]);
    port.reset_playback();
    // A second on, the 64 who left are quiet.
    process(
        &mut receiver,
        &port.boundary(),
        &[],
        &mut vec![0.0; SAMPLE_RATE as usize],
    );
    port.collect(|_, _| {});
    process(&mut receiver, &port.boundary(), &[], &mut []);
    port.collect(|_, _| {});
    port.deliver(100, 0, &loud);
    let mut heard = [0.0; 3 * FRAME];
    process(&mut receiver, &port.boundary(), &[], &mut heard);
    assert!(
        level(&heard[FRAME..2 * FRAME]) > 0.1,
        "a new speaker is not heard"
    );
}

/// A playback reset halfway through a mixed frame drops the rest of it, and
/// the mix turned down for two loud speakers comes back at once: the next
/// speaker plays as on a fresh receiver.
#[test]
fn a_playback_reset_drops_the_mixed_frame_and_the_turned_down_gain() {
    let talk = encode(&sine(440.0, 0.9, 1));
    let (mut receiver, mut port) = media().unwrap();
    for (frame, packet) in talk.iter().enumerate().take(20) {
        port.deliver(0, frame as u32, packet);
        port.deliver(1, frame as u32, packet);
    }
    let mut out = [0.0; FRAME];
    for _ in 0..5 {
        process(&mut receiver, &port.boundary(), &[], &mut out);
    }
    let mut half = [0.0; FRAME / 2];
    process(&mut receiver, &port.boundary(), &[], &mut half);
    assert!(peak(&half) > 0.5, "the two speakers are not heard");
    port.reset_playback();
    process(&mut receiver, &port.boundary(), &[], &mut half);
    assert_eq!(peak(&half), 0.0, "the rest of the mixed frame played");
    // Back to a frame's start, as on the fresh receiver.
    process(&mut receiver, &port.boundary(), &[], &mut half);

    let quiet = encode(&sine(440.0, 0.5, 1));
    let mut after = |receiver: &mut Media, port: &mut Port| {
        let mut heard = Vec::new();
        for (frame, packet) in quiet.iter().enumerate().take(10) {
            port.deliver(2, frame as u32, packet);
            process(receiver, &port.boundary(), &[], &mut out);
            heard.extend_from_slice(&out);
        }
        heard
    };
    let (mut fresh, mut fresh_port) = media().unwrap();
    let expected = after(&mut fresh, &mut fresh_port);
    assert!(level(&expected) > 0.1);
    assert!(
        after(&mut receiver, &mut port) == expected,
        "the mix stayed turned down after the reset"
    );
}

/// A crossing while `collect` hands over a batch, as a microphone switch
/// confirmed on another thread, stops the rest of the batch: those frames
/// came from before it.
#[test]
fn a_crossing_during_collect_stops_the_rest_of_the_batch() {
    let tone = sine(440.0, 0.5, 1);
    let (mut sender, mut link) = keyed();
    process(
        &mut sender,
        &link.boundary(),
        &tone[..4 * FRAME],
        &mut vec![0.0; 4 * FRAME],
    );
    let boundary = link.boundary();
    let mut sent = Vec::new();
    link.collect(|frame, _| {
        sent.push(frame);
        boundary.cross();
    });
    assert_eq!(sent, [0]);
}

/// Frame numbers count the microphone's time, rounded up: after a mute cuts
/// a frame short, the next frame takes the number after the time that
/// passed, so a receiver never sees it as late.
#[test]
fn after_a_cut_frame_the_next_number_follows_the_time_that_passed() {
    let tone = sine(440.0, 0.5, 1);
    let (mut sender, mut link) = keyed();
    // Frame 0 goes out; frame 1 is cut at half.
    process(
        &mut sender,
        &link.boundary(),
        &tone[..FRAME + FRAME / 2],
        &mut [0.0; FRAME + FRAME / 2],
    );
    link.mute().set(true);
    process(
        &mut sender,
        &link.boundary(),
        &tone[..FRAME],
        &mut [0.0; FRAME],
    );
    link.mute().set(false);
    // 2.5 frames have passed, so this frame is number 3.
    process(
        &mut sender,
        &link.boundary(),
        &tone[..FRAME],
        &mut [0.0; FRAME],
    );
    let mut sent = Vec::new();
    link.collect(|frame, _| sent.push(frame));
    assert_eq!(sent, [3]);
}

/// Callbacks that stop for a while, as when the system sleeps, leave what
/// the tracks and the inbox hold stale: the first callback after the stall
/// plays none of it, and packets that come after it play.
#[test]
fn the_first_callback_after_a_stall_plays_nothing_from_before_it() {
    let talk = encode(&sine(440.0, 0.5, 1));
    let (mut receiver, mut port) = media().unwrap();
    let mut out = [0.0; FRAME];
    for (frame, packet) in talk.iter().enumerate().take(20) {
        port.deliver(0, frame as u32, packet);
        if frame < 6 {
            process(&mut receiver, &port.boundary(), &[], &mut out);
        }
    }
    assert!(level(&out) > 0.1, "the speaker is not heard");
    thread::sleep(Duration::from_millis(300));
    let mut heard = vec![0.0; 10 * FRAME];
    process(&mut receiver, &port.boundary(), &[], &mut heard);
    assert_eq!(peak(&heard), 0.0, "the talk from before the stall played");
    let mut fresh = Vec::new();
    for (frame, packet) in talk.iter().enumerate().skip(20).take(10) {
        port.deliver(0, frame as u32, packet);
        process(&mut receiver, &port.boundary(), &[], &mut out);
        fresh.extend_from_slice(&out);
    }
    assert!(level(&fresh) > 0.1, "the talk after the stall is not heard");
}

/// What the microphone captured before a stall goes out after it in none
/// of three orders: the audio thread alone stalls while the network side
/// collects on, or both stall and either one resumes first.
#[test]
fn nothing_captured_before_a_stall_goes_out_after_it() {
    let tone = sine(440.0, 0.5, 1);
    for order in ["audio stalls", "collect first", "callback first"] {
        let (mut sender, mut link) = keyed();
        let mut sent = Vec::new();
        link.collect(|_, packet| sent.push(packet.to_vec()));
        // A frame of tone, then in the first order a half frame; in the
        // others 3.5 frames more: tone packets wait, and a half frame.
        let (first, rest) = tone[..4 * FRAME + FRAME / 2].split_at(FRAME);
        process(&mut sender, &link.boundary(), first, &mut [0.0; FRAME]);
        if order == "audio stalls" {
            link.collect(|_, _| {});
            process(
                &mut sender,
                &link.boundary(),
                &rest[..FRAME / 2],
                &mut [0.0; FRAME / 2],
            );
            for _ in 0..30 {
                thread::sleep(Duration::from_millis(10));
                link.collect(|_, packet| sent.push(packet.to_vec()));
            }
        } else {
            process(
                &mut sender,
                &link.boundary(),
                rest,
                &mut vec![0.0; rest.len()],
            );
            thread::sleep(Duration::from_millis(300));
            if order == "collect first" {
                link.collect(|_, packet| sent.push(packet.to_vec()));
            }
        }
        for _ in 0..4 {
            process(
                &mut sender,
                &link.boundary(),
                &[0.0; FRAME],
                &mut [0.0; FRAME],
            );
            link.collect(|_, packet| sent.push(packet.to_vec()));
        }
        assert!(sent.len() >= 3, "{order}: {} packets", sent.len());
        let mut decoder = Decoder::new().unwrap();
        let mut heard = [0.0; FRAME];
        for packet in &sent {
            decoder.decode(packet, &mut heard).unwrap();
            assert!(peak(&heard) < 1e-4, "{order}: a stale frame went out");
        }
    }
}

/// Whether each frame went out, one frame of tone per callback, with
/// `before` run ahead of each.
fn sends(link: &mut Port, sender: &mut Media, before: &[&dyn Fn(&Port)]) -> Vec<bool> {
    let tone = sine(440.0, 0.5, 1);
    let mut sent = Vec::new();
    for step in before {
        step(link);
        process(sender, &link.boundary(), &tone[..FRAME], &mut [0.0; FRAME]);
        let mut went = false;
        link.collect(|_, _| went = true);
        sent.push(went);
    }
    sent
}

/// In push to talk a frame goes out from the press on, and 10 frames,
/// 200 ms, go after the release. A press during them goes on talking,
/// and its release starts the tail anew.
#[test]
fn the_talk_key_sends_from_the_press_to_a_tail_after_the_release() {
    let (mut sender, mut link) = media().unwrap();
    let up = |p: &Port| p.talk().set(Some(false));
    let down = |p: &Port| p.talk().set(Some(true));
    let keys = |pattern: &str| -> Vec<&dyn Fn(&Port)> {
        let key = |c| -> &dyn Fn(&Port) { if c == 'v' { &down } else { &up } };
        pattern.chars().map(key).collect()
    };
    // Frames 0 to 15, then 16 to 31.
    let mut steps = keys("^^vv^^^^^^^^^^^^");
    steps.extend(keys("v^^^v^^^^^^^^^^^"));
    let got = sends(&mut link, &mut sender, &steps);
    let (held, idle) = (true, false);
    let mut want = vec![idle, idle, held, held];
    want.extend([held; 10]);
    want.extend([idle, idle, held, held, held, held, held]);
    want.extend([held; 10]);
    want.push(idle);
    assert_eq!(got, want);
}

/// With the key up no packet waits for the network side, so one that does
/// not collect for a second overflows nothing: no capture boundary is
/// crossed, and the frames still count.
#[test]
fn the_key_up_leaves_nothing_to_send() {
    let (mut sender, mut link) = media().unwrap();
    link.talk().set(Some(false));
    let boundary = link.boundary();
    let before = boundary.epoch();
    let tone = sine(440.0, 0.5, 1);
    process(&mut sender, &boundary, &tone, &mut vec![0.0; tone.len()]);
    assert_eq!(boundary.epoch(), before, "the outbox overflowed");
    link.talk().set(Some(true));
    process(&mut sender, &boundary, &tone[..FRAME], &mut [0.0; FRAME]);
    let mut sent = Vec::new();
    link.collect(|frame, _| sent.push(frame));
    assert_eq!(sent, [(tone.len() / FRAME) as u32]);
}

/// Only a real release has a tail: switching from the voice gate to the
/// key, a mute, or a new capture boundary while the key is up sends
/// nothing.
#[test]
fn switching_to_the_key_and_crossing_a_boundary_send_no_tail() {
    let (mut sender, mut link) = media().unwrap();
    let by_voice = |p: &Port| p.talk().set(None);
    let up = |p: &Port| p.talk().set(Some(false));
    let down = |p: &Port| p.talk().set(Some(true));
    let mute_up = |p: &Port| {
        p.talk().set(Some(false));
        p.mute().set(true);
        p.mute().set(false);
    };
    let cross_up = |p: &Port| {
        p.talk().set(Some(false));
        p.boundary().cross();
    };
    let steps: [&dyn Fn(&Port); 7] = [&by_voice, &up, &down, &mute_up, &down, &cross_up, &up];
    let got = sends(&mut link, &mut sender, &steps);
    let (held, idle) = (true, false);
    // The voice gate holds its first voiced frame.
    assert_eq!(got, [idle, idle, held, idle, held, idle, idle]);
}

/// A tail never outlives a boundary or the voice gate: a mute while it
/// runs ends it, and a key held into the voice gate starts none when the
/// key comes back.
#[test]
fn a_boundary_or_the_voice_gate_ends_the_key_and_its_tail() {
    let (mut sender, mut link) = media().unwrap();
    let by_voice = |p: &Port| p.talk().set(None);
    let up = |p: &Port| p.talk().set(Some(false));
    let down = |p: &Port| p.talk().set(Some(true));
    let mute = |p: &Port| {
        p.mute().set(true);
        p.mute().set(false);
    };
    let steps: [&dyn Fn(&Port); 9] = [&down, &up, &up, &mute, &up, &down, &by_voice, &up, &up];
    let got = sends(&mut link, &mut sender, &steps);
    let (held, idle) = (true, false);
    // The voice gate holds its first voiced frame, the seventh.
    let want = [held, held, held, idle, idle, held, idle, idle, idle];
    assert_eq!(got, want);
}

/// The first frame a press sends holds nothing captured before it: not
/// the half frame the press fell in, not the encoder's or the denoiser's
/// history. Tone goes in while the key is up, silence after the press,
/// and the first packet decodes to silence.
#[test]
fn the_first_frame_after_a_press_holds_nothing_from_before_it() {
    let tone = sine(440.0, 0.5, 1);
    for denoise in [false, true] {
        for half in [false, true] {
            let (mut sender, mut link) = media().unwrap();
            link.set_denoise(denoise);
            link.talk().set(Some(false));
            let before = if half {
                8 * FRAME + FRAME / 2
            } else {
                8 * FRAME
            };
            process(
                &mut sender,
                &link.boundary(),
                &tone[..before],
                &mut vec![0.0; before],
            );
            link.collect(|frame, _| panic!("frame {frame} went with the key up"));
            link.talk().set(Some(true));
            process(
                &mut sender,
                &link.boundary(),
                &[0.0; FRAME],
                &mut [0.0; FRAME],
            );
            let mut sent = Vec::new();
            link.collect(|_, packet| sent.push(packet.to_vec()));
            assert_eq!(sent.len(), 1, "denoise={denoise} half={half}");
            let mut heard = [0.0; FRAME];
            Decoder::new()
                .unwrap()
                .decode(&sent[0], &mut heard)
                .unwrap();
            let peak = heard.iter().fold(0.0_f32, |m, s| m.max(s.abs()));
            assert!(peak < 1e-4, "denoise={denoise} half={half}: peak {peak}");
        }
    }
}

/// Switching from the voice gate to the key drops the frames the gate
/// would still rate, at once: no key press comes, and none goes out.
#[test]
fn switching_to_the_key_drops_the_voice_frames_queued_before_it() {
    let tone = sine(440.0, 0.5, 1);
    let (mut sender, mut link) = media().unwrap();
    process(
        &mut sender,
        &link.boundary(),
        &tone[..2 * FRAME],
        &mut [0.0; 2 * FRAME],
    );
    link.talk().set(Some(false));
    // Had they come, the gate would have sent them on the second.
    let mut sent = 0;
    link.collect(|_, _| sent += 1);
    process(
        &mut sender,
        &link.boundary(),
        &tone[..FRAME],
        &mut [0.0; FRAME],
    );
    link.collect(|_, _| sent += 1);
    assert_eq!(sent, 0);
}

/// What `cue` plays alone.
fn cue_samples(cue: Cue) -> Vec<f32> {
    (0..cue.samples()).map(|n| cue.sample(n)).collect()
}

/// Every cue is short and quiet, starts and ends without a click, and
/// sounds unlike every other.
#[test]
fn each_cue_is_short_quiet_and_unlike_the_others() {
    let all: Vec<_> = Cue::ALL.map(|c| (c, cue_samples(c))).into();
    assert_eq!(all.len(), 7);
    for (cue, s) in &all {
        assert!(
            s.len() <= SAMPLE_RATE as usize * 3 / 10,
            "{cue:?}: {} samples",
            s.len()
        );
        // Keep peak levels between -30 and -18 dBFS.
        let top = peak(s);
        assert!((0.0316..=0.126).contains(&top), "{cue:?} peaks at {top}");
        let step = s
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0, f32::max);
        assert!(step < 0.03, "{cue:?} jumps by {step}");
        assert!(s[0].abs() < 1e-3 && s[s.len() - 1].abs() < 1e-3, "{cue:?}");
        assert_eq!(cue.sample(s.len()), 0.0, "{cue:?} goes on past its end");
    }
    for (i, (a, x)) in all.iter().enumerate() {
        for (b, y) in &all[i + 1..] {
            let n = x.len().min(y.len());
            let apart = distortion(&x[..n], &y[..n]);
            assert!(apart > 0.5, "{a:?} and {b:?} sound alike: {apart}");
        }
    }
}

#[test]
fn cues_rise_on_join_or_enable_and_fall_on_exit_or_disable() {
    // Compare the attack with the final pitch before the tail fades to silence.
    let crossings = |frame: &[f32]| {
        frame
            .windows(2)
            .filter(|w| w[0].is_sign_negative() != w[1].is_sign_negative())
            .count()
    };
    for cue in Cue::ALL {
        let sound = cue_samples(cue);
        let late = sound.len() * 2 / 3;
        let first = crossings(&sound[..FRAME]);
        let last = crossings(&sound[late..late + FRAME]);
        let correct = match cue {
            Cue::Join | Cue::Unmute | Cue::Undeafen => first < last,
            Cue::Leave | Cue::Drop | Cue::Mute | Cue::Deafen => first > last,
        };
        assert!(correct, "{cue:?}: {first} to {last} zero crossings");
    }
}

#[test]
fn mic_cues_stay_short_and_light() {
    // Frequent mic switches should use less energy even with similar peak levels.
    let energy = |cue| cue_samples(cue).iter().map(|x| x * x).sum::<f32>();
    let quietest = [Cue::Join, Cue::Leave, Cue::Drop]
        .map(energy)
        .into_iter()
        .fold(f32::INFINITY, f32::min);
    for mic in [Cue::Mute, Cue::Unmute] {
        assert!(mic.duration() <= Duration::from_millis(100), "{mic:?}");
        assert!(energy(mic) * 2.0 < quietest, "{mic:?} has too much energy");
    }
}

/// A cue plays added to the voice, and alone while deafened, from the
/// next callback on.
#[test]
fn a_cue_plays_over_the_voice_and_while_deafened() {
    let talk = encode(&sine(440.0, 0.3, 1));
    let (mut plain, mut plain_port) = media().unwrap();
    let (mut cued, mut cued_port) = media().unwrap();
    let cue = cue_samples(Cue::Join);
    let mut out = [0.0; FRAME];
    let (mut voice, mut both) = (Vec::new(), Vec::new());
    for (frame, packet) in talk.iter().enumerate().take(30) {
        plain_port.deliver(0, frame as u32, packet);
        cued_port.deliver(0, frame as u32, packet);
        if frame == 10 {
            cued_port.cue(Cue::Join);
        }
        process(&mut plain, &plain_port.boundary(), &[], &mut out);
        voice.extend_from_slice(&out);
        process(&mut cued, &cued_port.boundary(), &[], &mut out);
        both.extend_from_slice(&out);
    }
    assert!(
        level(&voice[10 * FRAME..]) > 0.1,
        "the speaker is not heard"
    );
    let added: Vec<f32> = (both.iter().zip(&voice)).map(|(b, v)| b - v).collect();
    assert_eq!(peak(&added[..10 * FRAME]), 0.0, "a cue before it was asked");
    assert!(cue.len() > FRAME, "Join lasts {} samples", cue.len());
    let heard = &added[10 * FRAME..10 * FRAME + cue.len()];
    assert!(heard.iter().zip(&cue).all(|(h, c)| (h - c).abs() < 1e-6));
    assert_eq!(
        peak(&added[10 * FRAME + cue.len()..]),
        0.0,
        "the cue went on"
    );

    let (mut media, port) = media().unwrap();
    port.set_deafened(true);
    port.cue(Cue::Deafen);
    let mut heard = vec![0.0; Cue::Deafen.samples() + FRAME];
    process(&mut media, &port.boundary(), &[], &mut heard);
    let (sound, after) = heard.split_at(Cue::Deafen.samples());
    assert!(peak(sound) > 0.03);
    assert_eq!(sound, cue_samples(Cue::Deafen));
    assert_eq!(peak(after), 0.0);
}

/// A cue over a voice turned up to +10 dB goes into the mix's limit with
/// it: what plays is the limit of voice and cue together, never a sum
/// cut off at full scale.
#[test]
fn a_cue_over_a_loud_voice_turns_the_sum_down_and_never_clips() {
    let talk = encode(&sine(200.0, 0.5, 1));
    let (mut plain, mut plain_port) = media().unwrap();
    let (mut cued, mut cued_port) = media().unwrap();
    cued_port.set_gain(0, MAX_GAIN);
    let mut out = [0.0; FRAME];
    let (mut voice, mut heard) = (Vec::new(), Vec::new());
    for (frame, packet) in talk.iter().enumerate().take(30) {
        plain_port.deliver(0, frame as u32, packet);
        cued_port.deliver(0, frame as u32, packet);
        if frame == 10 {
            cued_port.cue(Cue::Join);
        }
        process(&mut plain, &plain_port.boundary(), &[], &mut out);
        voice.extend_from_slice(&out);
        process(&mut cued, &cued_port.boundary(), &[], &mut out);
        heard.extend_from_slice(&out);
    }
    assert!(peak(&voice) < 1.0, "the voice at 0 dB was turned down");
    let mut cue = vec![0.0; 10 * FRAME];
    cue.extend(cue_samples(Cue::Join));
    cue.resize(voice.len(), 0.0);
    let sum: Vec<f32> = (voice.iter().zip(&cue))
        .map(|(v, c)| v * MAX_GAIN + c)
        .collect();
    assert!(peak(&sum[10 * FRAME..]) > 1.5);
    let mut limit = Mixer::default();
    let limited: Vec<f32> = sum.iter().map(|&s| limit.limit([s; 2])[0]).collect();
    let off = (heard.iter().zip(&limited))
        .map(|(h, l)| (h - l).abs())
        .fold(0.0, f32::max);
    assert!(off < 1e-5, "what plays is {off} off the limited sum");
}

/// The newest cue takes the place of the one playing, the one before
/// fading out over 5 ms with no click, but one asked again while it
/// plays goes on, as two servers that report one join do.
#[test]
fn a_cue_asked_again_goes_on_and_another_takes_its_place() {
    let (mut media, port) = media().unwrap();
    let mut heard = vec![0.0; 2000];
    port.cue(Cue::Join);
    process(&mut media, &port.boundary(), &[], &mut heard[..1000]);
    port.cue(Cue::Join);
    process(&mut media, &port.boundary(), &[], &mut heard[1000..]);
    assert_eq!(heard, cue_samples(Cue::Join)[..2000]);

    // A cut at the peak would cause the largest jump.
    let (join, leave) = (cue_samples(Cue::Join), cue_samples(Cue::Leave));
    let at = (0..join.len())
        .max_by(|&a, &b| join[a].abs().total_cmp(&join[b].abs()))
        .unwrap();
    assert!(join[at].abs() > 0.05, "Join peaks at {}", join[at]);
    let (mut fresh, port) = howl_audio::media().unwrap();
    let mut heard = vec![0.0; at + 2000];
    port.cue(Cue::Join);
    process(&mut fresh, &port.boundary(), &[], &mut heard[..at]);
    port.cue(Cue::Leave);
    process(&mut fresh, &port.boundary(), &[], &mut heard[at..]);
    let fade = SAMPLE_RATE as usize / 200;
    assert_eq!(heard[..at], join[..at]);
    assert_eq!(heard[at + fade..], leave[fade..2000]);
    let step = (heard.windows(2).map(|w| (w[1] - w[0]).abs())).fold(0.0, f32::max);
    assert!(step < 0.03, "the change jumps by {step}");
}

/// A cue that ended as a callback ended plays again when asked before the
/// next callback.
#[test]
fn a_cue_asked_again_after_it_ended_plays_again() {
    let (mut media, port) = media().unwrap();
    let cue = cue_samples(Cue::Join);
    let mut heard = vec![0.0; cue.len()];
    port.cue(Cue::Join);
    process(&mut media, &port.boundary(), &[], &mut heard);
    assert_eq!(heard, cue);
    port.cue(Cue::Join);
    process(&mut media, &port.boundary(), &[], &mut heard);
    assert_eq!(heard, cue);
}

/// Callbacks that stop for longer than `CUE_LATE` in the middle of a cue,
/// as a device that fails or stops, drop the rest of it.
#[test]
fn a_cue_cut_off_by_a_long_stop_does_not_finish_late() {
    let (mut media, port) = media().unwrap();
    let mut heard = vec![0.0; 480];
    port.cue(Cue::Leave);
    process(&mut media, &port.boundary(), &[], &mut heard);
    assert!(peak(&heard) > 0.01, "Leave did not start");
    thread::sleep(CUE_LATE);
    let mut later = vec![0.0; Cue::Leave.samples()];
    process(&mut media, &port.boundary(), &[], &mut later);
    assert_eq!(peak(&later), 0.0);
}

/// A device that starts long after a cue was asked, as one that failed to
/// open, plays none of it.
#[test]
fn a_cue_asked_long_before_the_device_runs_never_plays() {
    let (mut media, port) = media().unwrap();
    port.cue(Cue::Mute);
    thread::sleep(CUE_LATE);
    let mut heard = vec![0.0; Cue::Mute.samples()];
    process(&mut media, &port.boundary(), &[], &mut heard);
    assert_eq!(peak(&heard), 0.0);
}

/// A cue plays whole while the talk key is up, deafened too, and a press
/// or a release in the middle of it neither cuts it off nor starts it
/// again: the key crosses the capture boundary, which playback never reads.
#[test]
fn the_talk_key_neither_stops_nor_restarts_a_cue() {
    let tone = sine(440.0, 0.5, 1);
    let cue = cue_samples(Cue::Join);
    let third = cue.len() / 3;
    for deafened in [false, true] {
        let (mut media, mut port) = media().unwrap();
        port.set_deafened(deafened);
        port.talk().set(Some(false));
        port.cue(Cue::Join);
        let mut heard = vec![0.0; cue.len()];
        let mut sent = 0;
        for (part, key) in [(0, None), (1, Some(true)), (2, Some(false))] {
            if let Some(down) = key {
                port.talk().set(Some(down));
            }
            let end = if part == 2 {
                cue.len()
            } else {
                (part + 1) * third
            };
            let span = part * third..end;
            process(
                &mut media,
                &port.boundary(),
                &tone[span.clone()],
                &mut heard[span],
            );
            port.collect(|_, _| sent += 1);
        }
        assert_eq!(heard, cue, "deafened={deafened}");
        assert!(sent > 0, "the press sent nothing");
    }
}

/// A new bitrate, as in a channel of another quality, applies from the
/// next frame on: the frames go on in order with no break, and those at
/// 64 kb/s are larger than those at 32 kb/s.
#[test]
fn a_new_bitrate_applies_from_the_next_frame_without_a_break() {
    let (mut sender, mut link) = keyed();
    let mut rng = Rng(7);
    let mut sent = Vec::new();
    let mut means = Vec::new();
    for bitrate in [32_000, 64_000, 32_000] {
        link.set_bitrate(bitrate);
        let mut bytes = Vec::new();
        for _ in 0..50 {
            let noise: Vec<f32> = (0..FRAME).map(|_| rng.unit() as f32 - 0.5).collect();
            process(&mut sender, &link.boundary(), &noise, &mut [0.0; FRAME]);
            link.collect(|frame, packet| {
                sent.push(frame);
                bytes.push(packet.len());
            });
        }
        // After the encoder settles at the new rate.
        means.push(bytes[25..].iter().sum::<usize>() / 25);
    }
    let first = sent[0];
    assert_eq!(sent, (first..first + 150).collect::<Vec<_>>());
    assert!(
        means[1] > means[0] * 3 / 2 && means[1] > means[2] * 3 / 2,
        "{means:?}"
    );
}

/// `cargo test --release -p howl-audio --test media cost -- --ignored
/// --nocapture`: the time of a 20 ms callback with every track playing: 63
/// voices and one share's sound, and with 64 voices.
#[test]
#[ignore = "a measurement; run it in release"]
fn cost() {
    const SECONDS: usize = 20;
    let talk = voice(SECONDS as f32, &[(0.0, SECONDS as f32)]);
    let packets = encode(&talk);
    let (mut left, right) = (sine(440.0, 0.1, SECONDS), sine(1000.0, 0.1, SECONDS));
    left.iter_mut().zip(&talk).for_each(|(l, s)| *l += 0.3 * s);
    let game = share_packets(&left, &right);
    for shares in [0, 1] {
        let (mut media, mut port) = media().unwrap();
        port.mute().set(true);
        let mut took = Vec::new();
        for (n, (packet, game)) in packets.iter().zip(&game).enumerate() {
            for speaker in 0..64 {
                match speaker < shares {
                    true => port.deliver_share(speaker, n as u32, game, Duration::ZERO),
                    false => port.deliver(speaker, n as u32, packet),
                }
            }
            let mic = Mic {
                epoch: port.boundary().epoch(),
                ..Mic::default()
            };
            let mut out = [[0.0; 2]; FRAME];
            let start = Instant::now();
            media.process(&[0.0; FRAME], mic, &mut out, None);
            took.push(start.elapsed());
            port.collect(|_, _| {});
        }
        let mut took = took.split_off(100);
        took.sort();
        let at = |q: f64| took[((took.len() - 1) as f64 * q) as usize];
        println!(
            "{shares} share, {} voices, {} callbacks: P50 {:?}, P99 {:?}",
            64 - shares,
            took.len(),
            at(0.5),
            at(0.99)
        );
    }
}
