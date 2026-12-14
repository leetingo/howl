#!/usr/bin/env python3
"""Regenerates the Silero VAD v6.3 files in this folder.

With no command: weights.bin, the 16 kHz branch of silero_vad.onnx as
little-endian f32, tensor after tensor in the order of TENSORS, which
src/vad.rs reads in that order; and LICENSE.

`fixture`: fixture.pcm, 2 s of Silero's own tests/data/test.wav (under the
same LICENSE) at 48 kHz as s16le, and fixture.scores, ONNX Runtime's
scores for it as `score` writes them.

`score IN OUT`: for a 48 kHz mono f32le recording, per 20 ms frame, the
latest complete score of ONNX Runtime, as Vad::process returns it, as
f32le.

Needs: pip install onnx==1.17.0 numpy==1.26.4, and for `fixture` and
`score` also onnxruntime==1.19.2 scipy==1.13.1 soundfile==0.13.1.
Usage: crates/howl-audio/silero/export.py [fixture | score IN OUT]
"""

import hashlib
import sys
import tempfile
import urllib.request
from pathlib import Path

import numpy as np

TAG = "v6.3"
BASE = "https://raw.githubusercontent.com/snakers4/silero-vad/" + TAG
MODEL = (BASE + "/src/silero_vad/data/silero_vad.onnx",
         "f6f4407b41e05e277e7f5cfd9b9ae957b1dfe763c6076a934734c0b448e09b31")
LICENSE = (BASE + "/LICENSE",
           "2e63e9a38b6e8fc0c7bc37ce174caca1862870856c6daf5697cfb785e925520b")
SPEECH = (BASE + "/tests/data/test.wav",
          "89f17d9c94c4b31eb320f424628bcbc920abaddbee6e2760fd868bfb1d9a2e47")
# Speech, a pause to a score of 0 and the next word's start.
CUT = (3.6, 2.0)
TENSORS = [
    ("stft.forward_basis_buffer", (258, 1, 256)),
    ("encoder.0.reparam_conv.weight", (128, 129, 3)),
    ("encoder.0.reparam_conv.bias", (128,)),
    ("encoder.1.reparam_conv.weight", (64, 128, 3)),
    ("encoder.1.reparam_conv.bias", (64,)),
    ("encoder.2.reparam_conv.weight", (64, 64, 3)),
    ("encoder.2.reparam_conv.bias", (64,)),
    ("encoder.3.reparam_conv.weight", (128, 64, 3)),
    ("encoder.3.reparam_conv.bias", (128,)),
    ("decoder.rnn.weight_ih", (512, 128)),
    ("decoder.rnn.weight_hh", (512, 128)),
    ("decoder.rnn.bias_ih", (512,)),
    ("decoder.rnn.bias_hh", (512,)),
    ("decoder.decoder.2.weight", (1, 128, 1)),
    ("decoder.decoder.2.bias", (1,)),
]
HERE = Path(__file__).resolve().parent


def fetch(source, path):
    url, sha = source
    with urllib.request.urlopen(url) as response:
        data = response.read()
    if hashlib.sha256(data).hexdigest() != sha:
        sys.exit("export.py: %s does not match its SHA-256" % url)
    path.write_bytes(data)


def export(model):
    import onnx
    from onnx import numpy_helper

    graph = onnx.load(model).graph
    (branch,) = [n for n in graph.node if n.op_type == "If"]
    (then,) = [a.g for a in branch.attribute if a.name == "then_branch"]
    found = {t.name: numpy_helper.to_array(t) for t in then.initializer}
    blob = bytearray()
    for name, shape in TENSORS:
        tensor = found.pop("16k/" + name)
        assert tensor.shape == shape and tensor.dtype == np.float32, name
        blob += tensor.astype("<f4").tobytes()
    assert not found, sorted(found)
    return bytes(blob)


def score(model, pcm):
    """The pipeline of the study that set the gate's thresholds: a causal
    61-tap Kaiser low-pass, every third sample, and 512-sample windows
    after 64 samples of context."""
    import onnxruntime as ort
    import scipy.signal as sig

    options = ort.SessionOptions()
    options.intra_op_num_threads = 1
    session = ort.InferenceSession(model, providers=["CPUExecutionProvider"],
                                   sess_options=options)
    taps = sig.firwin(61, 1 / 3, window=("kaiser", 5.0)).astype(np.float32)
    # As vad.rs does: a sample that is not finite is silence, and the rest
    # stay within full scale.
    pcm = np.clip(np.nan_to_num(pcm, nan=0.0, posinf=0.0, neginf=0.0), -1, 1)
    z = sig.lfilter(taps, [1.0], pcm)[::3].astype(np.float32)
    context = np.zeros((1, 576), np.float32)
    state = np.zeros((2, 1, 128), np.float32)
    scores = [0.0]
    for window in z[:len(z) // 512 * 512].reshape(-1, 512):
        context[0, 64:] = window
        out, state = session.run(None, {"input": context, "state": state,
                                        "sr": np.array(16000, np.int64)})
        context[0, :64] = window[-64:]
        scores.append(float(out[0, 0]))
    frames = np.arange(1, len(pcm) // 960 + 1) * 20 // 32
    return np.asarray(scores, np.float32)[frames]


def fixture(model, work):
    import scipy.signal as sig
    import soundfile as sf

    wav = Path(work) / "test.wav"
    fetch(SPEECH, wav)
    speech, rate = sf.read(wav, dtype="float32")
    start, length = (int(t * rate) for t in CUT)
    pcm = sig.resample_poly(speech[start:start + length], 48000 // rate, 1)
    pcm = np.clip(np.round(pcm * 32768), -32768, 32767).astype("<i2")
    pcm.tofile(HERE / "fixture.pcm")
    scores = score(model, pcm.astype(np.float32) / 32768)
    scores.astype("<f4").tofile(HERE / "fixture.scores")


def main():
    with tempfile.TemporaryDirectory() as work:
        model = Path(work) / "silero_vad.onnx"
        fetch(MODEL, model)
        if sys.argv[1:2] == ["score"]:
            pcm = np.fromfile(sys.argv[2], "<f4")
            score(str(model), pcm).astype("<f4").tofile(sys.argv[3])
            return
        if sys.argv[1:2] == ["fixture"]:
            fixture(str(model), work)
            return
        weights = export(model)
        fetch(LICENSE, Path(work) / "LICENSE")
        (HERE / "weights.bin").write_bytes(weights)
        (Path(work) / "LICENSE").replace(HERE / "LICENSE")


if __name__ == "__main__":
    main()
