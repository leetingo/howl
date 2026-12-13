#!/usr/bin/env python3
"""Writes the voice study's traces with replay.py's decisions, for the
ignored test `the_gate_matches_the_study_replay` in tests/denoise.rs.

Per trace, four lines: its name, RNNoise's ratings, Silero's scores, and
per frame the frame at which replay.py sends it, or -1. The rule is
`replay.py --threshold 0.10 --pre-ms 80`, the gate's constants.
Usage: crates/howl-audio/gate-traces.py STUDY OUT, with STUDY the folder
that holds replay.py and traces/.
"""

import sys

sys.path.insert(0, sys.argv[1])
import replay  # noqa: E402

with open(sys.argv[2], "w") as out:
    for record in replay.load_traces():
        sent = replay.decide(record, mode="confirm", threshold=0.10, pre=4, tail=15)
        for row in [[record["name"]], record["rn"], record["sil"], sent]:
            out.write(" ".join(map(str, row)) + "\n")
