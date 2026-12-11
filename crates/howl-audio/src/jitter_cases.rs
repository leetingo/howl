//! The jitter buffer's case table, one row per case: `cargo test -p
//! howl-audio --lib cases -- --ignored --nocapture`. It asserts nothing;
//! `jitter-table.sh` runs it on the `jitter.rs` of each revision.
//!
//! Columns, once without `skip` and once taking every `skip` offered:
//! frames lost, silent ticks while wanted frames still came, lag at resume,
//! the most lag in the 2 s after it, the lag of the last frame played (about
//! 5 s on), restarts, and frames played out of order. Lag is in frames. With
//! `skip`, lost counts the frames it deleted as well.

use super::*;

/// A frame first heard at or after `event`, fewer than `SLOTS` behind the
/// newest heard before it, is one the talker meant to be heard. Numbers
/// compare as the buffer does, across a wrap: a copy of a frame from before
/// the first is behind it, not 4 billion ahead.
fn run(
    ticks: usize,
    event: usize,
    fec: bool,
    skip: bool,
    arrive: &dyn Fn(usize) -> Vec<u32>,
) -> String {
    let mut jitter = JitterBuffer::default();
    let mut wanted = Vec::new();
    let mut heard = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut newest = None::<u32>;
    let (mut restarts, mut bad, mut last_arrival) = (0, 0, event);
    // (tick, lag) of each frame heard from `event` on.
    let mut lags: Vec<(usize, i64)> = Vec::new();
    let mut last: Option<i64> = None;
    let mut silent_at = Vec::new();
    for k in 0..ticks {
        for seq in arrive(k) {
            let ahead = |n: u32| i64::from(seq.wrapping_sub(n) as i32);
            if seen.insert(seq) {
                if k >= event && newest.is_none_or(|n| ahead(n) > -SLOTS) {
                    wanted.push(i64::from(seq));
                    last_arrival = k;
                }
                if newest.is_none_or(|n| ahead(n) > 0) {
                    newest = Some(seq);
                }
            }
            let before = jitter.next;
            jitter.push((k * FRAME) as u64, seq, &seq.to_le_bytes(), fec);
            restarts += usize::from(before.is_some() && jitter.next != before);
        }
        let frame = |p: &[u8]| i64::from(u32::from_le_bytes(p.try_into().unwrap()));
        let mut got = match jitter.pop() {
            None => {
                silent_at.push(k);
                continue;
            }
            Some(Playout::Packet(p)) => Some(frame(p)),
            Some(Playout::Fec(p)) => Some(frame(p) - 1),
            Some(Playout::Conceal) => None,
        };
        if skip && let Some(p) = jitter.skip() {
            got = Some(frame(p));
        }
        let Some(seq) = got else { continue };
        if last.is_some_and(|l| seq <= l) {
            bad += 1;
        }
        last = Some(seq);
        heard.push(seq);
        if k >= event {
            lags.push((k, k as i64 - seq));
        }
    }
    let silent = silent_at
        .iter()
        .filter(|&&k| (event..=last_arrival).contains(&k))
        .count();
    let lost = wanted.iter().filter(|s| !heard.contains(s)).count();
    let resume = lags.first().copied();
    let max = resume.map(|(at, _)| {
        lags.iter()
            .filter(|(k, _)| *k < at + 100)
            .map(|l| l.1)
            .max()
            .unwrap()
    });
    let show = |v: Option<i64>| v.map_or("-".into(), |v| v.to_string());
    format!(
        "{lost:>4} {silent:>3} {:>4} {:>4} {:>4} {restarts:>3} {bad:>3}",
        show(resume.map(|r| r.1)),
        show(max),
        show(lags.last().map(|l| l.1)),
    )
}

/// Arrivals stop 50 ticks before the end, so every frame held can play.
fn row(name: &str, event: usize, fec: bool, arrive: impl Fn(usize) -> Vec<u32>) {
    let ticks = event + 300;
    let arrive = |k| match k < ticks - 50 {
        true => arrive(k),
        false => vec![],
    };
    println!(
        "| {name:<28} | {} | {} |",
        run(ticks, event, fec, false, &arrive),
        run(ticks, event, fec, true, &arrive)
    );
}

fn k32(k: usize) -> u32 {
    k as u32
}

#[test]
#[ignore = "a tuning table that asserts nothing"]
fn cases() {
    let head = "lost sil  res  max  end rst bad";
    println!(
        "| {:<28} | {head} | {head} |",
        "case (no skip | every skip)"
    );

    // A pause from frame 500; the talk lands from tick 570 on a route `d`
    // frames slower.
    for d in [8, 12, 32, 50] {
        row(&format!("pause +{d}"), 570, false, move |k| match k {
            ..500 => vec![k32(k)],
            570.. => vec![k32(k - d)],
            _ => vec![],
        });
        // Its first frame lands with the second, which came a frame early.
        row(
            &format!("pause +{d} bunched"),
            570,
            false,
            move |k| match k {
                ..500 => vec![k32(k)],
                570 => vec![k32(570 - d), k32(571 - d)],
                572.. => vec![k32(k - d)],
                _ => vec![],
            },
        );
    }
    row("pause +12 bunched fec", 570, true, |k| match k {
        ..500 => vec![k32(k)],
        570 => vec![558, 559],
        572.. => vec![k32(k - 12)],
        _ => vec![],
    });
    // Reviewers' N3-2.1: a short window, 100 frames before the pause.
    for fec in [false, true] {
        row(
            &format!("short +12 bunched fec={fec}"),
            130,
            fec,
            |k| match k {
                ..100 => vec![k32(k)],
                130 => vec![118, 119],
                132.. => vec![k32(k - 12)],
                _ => vec![],
            },
        );
    }
    row("short +12 (test)", 130, true, |k| match k {
        ..100 => vec![k32(k)],
        130.. => vec![k32(k - 12)],
        _ => vec![],
    });

    // The route slows by `d` frames mid-talk. +32 is also a sender that
    // stalls 640 ms and numbers on from where it stopped.
    for d in [3, 8, 12, 16, 32] {
        row(&format!("mid-talk +{d}"), 500 + d, true, move |k| match k {
            ..500 => vec![k32(k)],
            _ if k >= 500 + d => vec![k32(k - d)],
            _ => vec![],
        });
    }

    // The route was 8 frames slow and turns fast.
    row("faster -8 after pause", 570, false, |k| match k {
        8..508 => vec![k32(k - 8)],
        570.. => vec![k32(k)],
        _ => vec![],
    });
    row("faster -8 mid-talk", 508, true, |k| match k {
        ..8 => vec![],
        8..500 => vec![k32(k - 8)],
        500..508 => vec![k32(k - 8), k32(k)],
        _ => vec![k32(k)],
    });

    // A lone new frame lands late after a pause; the talk after it is on
    // time.
    for late in [20, 45] {
        row(
            &format!("lone frame {late} late"),
            560,
            false,
            move |k| match k {
                ..500 => vec![k32(k)],
                560 => vec![k32(560 - late)],
                561.. => vec![k32(k)],
                _ => vec![],
            },
        );
    }
    row("lone frame 35 late, no talk", 140, false, |k| match k {
        ..100 => vec![k32(k)],
        140 => vec![105],
        _ => vec![],
    });

    // The link holds `s` frames and lands them in one tick, or over two.
    for s in [10, 20, 40] {
        let back = 500 + s;
        row(&format!("stall {s}"), back, true, move |k| match k {
            ..500 => vec![k32(k)],
            _ if k < back => vec![],
            _ if k == back => (500..=k32(k)).collect(),
            _ => vec![k32(k)],
        });
        row(
            &format!("stall {s} over 2 ticks"),
            back,
            true,
            move |k| match k {
                ..500 => vec![k32(k)],
                _ if k < back => vec![],
                _ if k == back => (500..=k32(500 + s / 4)).collect(),
                _ if k == back + 1 => (k32(501 + s / 4)..=k32(k)).collect(),
                _ => vec![k32(k)],
            },
        );
        let back = 100 + s;
        row(
            &format!("stall {s} short (test)"),
            back,
            true,
            move |k| match k {
                ..100 => vec![k32(k)],
                _ if k < back => vec![],
                _ if k == back => (100..=k32(k)).collect(),
                _ => vec![k32(k)],
            },
        );
    }

    // Copies and stragglers: talks of 600 ms with pauses of 400 ms.
    let talk = |k: usize| match k % 50 {
        ..30 => vec![k32(k)],
        _ => vec![],
    };
    row("talks, clean", 100, true, talk);
    row("talks, copies 32/33/300", 100, true, move |k| {
        let mut seqs = talk(k);
        for back in [32, 33, 300] {
            if k < back || !talk(k - back).is_empty() {
                seqs.extend([k32(k).wrapping_sub(back as u32); 10]);
            }
        }
        seqs
    });
    row("straggler never heard (r2)", 102, false, |k| match k {
        20 => vec![],
        ..=95 => vec![k32(k)],
        102 => vec![20],
        _ => vec![],
    });
    row("copy of a played frame (r2)", 102, false, |k| match k {
        ..=95 => vec![k32(k)],
        102 => vec![60],
        _ => vec![],
    });

    // Reviewers' cases, rounds 2 and 3.
    row("A3-2 517+548, 549..551", 550, false, |k| match k {
        ..500 => vec![k32(k)],
        550 => vec![517, 548],
        551 => vec![549, 550, 551],
        552.. => vec![k32(k)],
        _ => vec![],
    });
    row("A3-3 504,510 then the rest", 520, false, |k| match k {
        ..500 => vec![k32(k)],
        520 => vec![504, 510],
        521 => (500..=521).collect(),
        522.. => vec![k32(k)],
        _ => vec![],
    });
    row("N3-1 stall 40: 509+540", 540, true, |k| match k {
        ..500 => vec![k32(k)],
        540 => vec![509, 540],
        541.. => vec![k32(k)],
        _ => vec![],
    });
    row("N3-1b 509+540, 541+542", 540, true, |k| match k {
        ..500 => vec![k32(k)],
        540 => vec![509, 540],
        541 => vec![541, 542],
        543.. => vec![k32(k)],
        _ => vec![],
    });
    row("N3-2.2 stall, then +12", 230, false, |k| match k {
        ..100 => vec![k32(k)],
        120 => (100..=120).collect(),
        121..200 => vec![k32(k)],
        230 => vec![218, 219],
        232.. => vec![k32(k - 12)],
        _ => vec![],
    });
    row("N3-2.3 stall, +12, 220 lost", 230, false, |k| match k {
        ..100 => vec![k32(k)],
        120 => (100..=120).collect(),
        121..200 => vec![k32(k)],
        230 => vec![218, 219, 221],
        234.. => vec![k32(k - 12)],
        _ => vec![],
    });
    row("N3-2.4 118,120 then +10", 130, false, |k| match k {
        ..100 => vec![k32(k)],
        130 => vec![118, 120],
        131.. => vec![k32(k - 10)],
        _ => vec![],
    });
    row("A2 128,130 no fec", 130, false, |k| match k {
        ..100 => vec![k32(k)],
        130 => vec![128, 130],
        131.. => vec![k32(k)],
        _ => vec![],
    });
    row("A3 resume on FEC of 530", 531, true, |k| match k {
        ..500 => vec![k32(k)],
        531.. => vec![k32(k)],
        _ => vec![],
    });
    row("N2 +5: 525, 526+527", 530, false, |k| match k {
        ..500 => vec![k32(k)],
        530 => vec![525],
        531 => vec![526, 527],
        533.. => vec![k32(k - 5)],
        _ => vec![],
    });
    row("A3 note: 100..=120 at 140", 140, true, |k| match k {
        ..100 => vec![k32(k)],
        140 => (100..=120).collect(),
        _ => vec![],
    });
}
