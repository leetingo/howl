#!/usr/bin/env python3
"""Writes the voice study's traces with the reference rule's decisions, for
the ignored test `the_gate_matches_the_study_replay` in tests/denoise.rs.

Per trace, four lines: its name, RNNoise's ratings, Silero's scores, and
per frame the frame at which `decide` sends it, or -1. `decide` is
replay.py's "confirm" mode with the run length as `confirm`; it is called
with the gate's constants.
Usage: crates/howl-audio/gate-traces.py STUDY OUT, with STUDY the folder
that holds replay.py and traces/.
"""

import sys

sys.path.insert(0, sys.argv[1])
import replay  # noqa: E402


def decide(record, threshold, pre, tail, confirm):
    rn, sil = record["rn"], record["sil"]
    # zip stops at the shorter list, so a missing score would go unchecked.
    assert len(rn) == len(sil), record["name"]
    sent = [-1] * len(rn)
    evidence = 0
    remaining = -1
    for i, (r, s) in enumerate(zip(rn, sil)):
        voice = r >= 0.5
        verified = s >= threshold
        if remaining >= 0:
            if voice and verified:
                sent[i] = i
                remaining = tail
            elif remaining:
                sent[i] = i
                remaining -= 1
            else:
                remaining = -1
            evidence = 0
            continue
        evidence = evidence + 1 if voice else 0
        if evidence >= confirm and verified:
            for j in range(max(0, i - pre), i + 1):
                if sent[j] < 0:
                    sent[j] = i
            remaining = tail
            evidence = 0
    return sent


with open(sys.argv[2], "w") as out:
    for record in replay.load_traces():
        sent = decide(record, threshold=0.10, pre=4, tail=15, confirm=1)
        for row in [[record["name"]], record["rn"], record["sil"], sent]:
            out.write(" ".join(map(str, row)) + "\n")
