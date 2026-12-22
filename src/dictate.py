# Turns speech into text. src/voice.rs runs this: sound comes in on stdin, words go out on stdout.
# The sound is raw 16-bit numbers, 16,000 a second, one channel: what Whisper expects.
import sys

import numpy
from faster_whisper import WhisperModel

MODEL = "small.en"  # English only. "small" knows other languages too, a little less accurately.


def load(only_local):
    return WhisperModel(MODEL, device="cpu", compute_type="int8", cpu_threads=8, local_files_only=only_local)


# Load first, listen after: this starts when you start talking, so the model is ready when you stop.
try:
    model = load(only_local=True)
except Exception:
    model = load(only_local=False)  # first time on this machine: download it (about 460 MB)

sound = numpy.frombuffer(sys.stdin.buffer.read(), numpy.int16).astype(numpy.float32) / 32768
# vad_filter skips the quiet parts; without it Whisper makes up words for silence.
pieces, _ = model.transcribe(sound, vad_filter=True)
print(" ".join(piece.text.strip() for piece in pieces))
