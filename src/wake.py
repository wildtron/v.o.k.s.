# Listens for "Hey Voks". src/voice.rs runs this all the time in the background: sound comes in on
# stdin (raw 16-bit numbers, 16,000 a second, one channel), and these lines go out on stdout:
#
#   wake          someone called: open the box
#   ask <words>   what they asked
#   nothing       they called, but then said nothing
#
# Everything happens on this machine, in memory: no sound is saved or sent anywhere.
# A small speech detector runs all the time; Whisper only looks at the start of what is said, and
# ignores the rest of it unless it starts with the name.
#
#   python3 src/wake.py --check    try the "is this meant for me?" rules (cargo test runs this)
import os
import re
import sys
from collections import deque

MODEL = "small.en"
HINT = "Voks"  # tells Whisper the name exists; without it, it writes "Vox"
PIECE = 4096  # sound is handled in pieces of about a quarter second
BEFORE = 2  # pieces kept from just before speech starts, so the first sound isn't cut off
OPENING = 7  # look at the start of what's said once this many pieces are in (1.8 seconds)
PAUSE = 3  # this many quiet pieces end a sentence…
PAUSE_ASKING = 5  # …but someone asking a question gets longer to think (1.3 seconds)
LONGEST = 120  # stop collecting after 30 seconds
WAIT = 24  # after just "Hey Voks", wait this long for the question (6 seconds)

NAME = r"(?:voks|vox|vocs|vocks|vokes)\b"
CALL = re.compile(rf"^\W*(?P<hey>(?:hey|hi|hello|ok|okay)\W+)?{NAME}(?P<after>\W*)(?P<rest>.*)$", re.I | re.S)
# "Voks" with no "hey" and no pause after it counts only before words that start a question or an order…
ASKING = re.compile(
    r"(?:what|whats|what's|who|who's|when|where|where's|why|how|how's|which|open|show|find|tell|explain|help"
    r"|look|read|circle|point|draw|give|list|search|check|translate|summarize|write|please)\b"
    # …or a question turned round: "Voks can you…", not "Voks can draw circles".
    r"|(?:can|could|will|would|should|do|does|did|is|are|was|am|have|has)\s+(?:you|i|we|it|this|that|these|those|there)\b",
    re.I,
)


def called(text):
    """Is this meant for Voks? Gives the question ("" if there's only the name), or None if it isn't."""
    call = CALL.match(text)
    if not call:
        return None  # the name has to come first: "I think Voks can do that" is about it, not to it
    rest = call["rest"].strip()
    # Whisper writes a comma where the speaker paused: "Voks, open…" is a call, "Voks is…" is not.
    if call["hey"] or not rest or "," in call["after"] or ASKING.match(rest):
        return rest
    return None


class Listener:
    """Feed it sound a piece at a time; it calls `say` with the lines listed at the top."""

    def __init__(self, is_speech, write_down, say):
        self.is_speech, self.write_down, self.say = is_speech, write_down, say
        self.before = deque(maxlen=BEFORE)
        self.asking = False  # called, and now waiting for (the rest of) the question
        self.waited = 0
        self.start_over()

    def start_over(self):
        self.said = []  # the pieces of the sentence being said
        self.quiet = 0  # quiet pieces in a row
        self.ignore = False  # not for us: wait until it's over

    def feed(self, piece):
        speech = self.is_speech(piece)
        if not self.said:
            if speech:
                self.said = [*self.before, piece]
                self.before.clear()
            else:
                self.before.append(piece)
                self.wait_for_question()
            return
        if not self.ignore:
            self.said.append(piece)
        self.quiet = 0 if speech else self.quiet + 1
        over = self.quiet >= (PAUSE_ASKING if self.asking else PAUSE) or len(self.said) >= LONGEST
        if over:
            if not self.ignore:
                self.sentence_done()
            self.start_over()
        elif len(self.said) == OPENING and not self.asking and not self.ignore:
            self.check_opening()

    def wait_for_question(self):
        if self.asking:
            self.waited += 1
            if self.waited >= WAIT:
                self.asking = False
                self.say("nothing")

    def check_opening(self):
        """Partway in: open the box right away for "Hey Voks", drop what clearly isn't for us."""
        text = self.write_down(self.said, HINT)
        call = CALL.match(text)
        if call and call["hey"] and self.sure():
            self.wake()
        elif not call and not re.match(r"\W*(?:hey|hi|hello|ok|okay)\W*\w*\W*$", text, re.I):
            self.ignore = True
        # Otherwise it may be for us, but it takes the whole sentence to tell.

    def sentence_done(self):
        text = self.write_down(self.said, HINT)
        question = called(text)
        if self.asking:
            question = text.strip() if question is None else question
        elif question is None or not self.sure():
            return
        else:
            self.wake()
        if question:
            self.asking = False
            self.say("ask " + " ".join(question.split()))
        self.waited = 0  # only the name so far: the question may still come

    def sure(self):
        """The hint can make Whisper hear the name in a cough. Listen again without it to be sure."""
        return CALL.match(self.write_down(self.said[: OPENING + 3], None)) is not None

    def wake(self):
        self.asking = True
        self.waited = 0
        self.say("wake")


def load():
    """The two real "ears": is there speech in this piece, and what was said."""
    import numpy
    from faster_whisper import WhisperModel
    from faster_whisper.vad import get_vad_model

    detector = get_vad_model()
    options = dict(device="cpu", compute_type="int8", cpu_threads=8)
    try:
        model = WhisperModel(MODEL, local_files_only=True, **options)
    except Exception:
        model = WhisperModel(MODEL, **options)  # first time on this machine: download it

    last = numpy.zeros(PIECE, numpy.float32)

    def is_speech(piece):
        nonlocal last
        both = numpy.concatenate([last, piece])  # the detector does better with a little run-up
        last = piece
        return detector(both).ravel()[-8:].max() > 0.5

    def write_down(pieces, hint):
        parts, _ = model.transcribe(numpy.concatenate(pieces), hotwords=hint, condition_on_previous_text=False)
        return " ".join(part.text.strip() for part in parts if part.no_speech_prob < 0.6)

    return is_speech, write_down


def main(owner, off_switch):
    import numpy

    listener = Listener(*load(), lambda line: print(line, flush=True))
    # Stop when voks is gone or the off switch appears: the microphone is never left on by accident.
    while os.path.exists(f"/proc/{owner}") and not os.path.exists(off_switch):
        sound = sys.stdin.buffer.read(PIECE * 2)  # two bytes a number
        if len(sound) < PIECE * 2:
            break  # the recorder stopped
        listener.feed(numpy.frombuffer(sound, numpy.int16).astype(numpy.float32) / 32768)


def check():
    for text, question in {
        "Hey Voks": "",
        "Hey, Vox!": "",
        "Voks.": "",
        "Hey Voks, what is on my screen?": "what is on my screen?",
        "Hey Voks is this right?": "is this right?",
        "Voks, what time is it in Tokyo?": "what time is it in Tokyo?",
        "Vox open the settings menu for me.": "open the settings menu for me.",
        "Voks can you explain this error?": "can you explain this error?",
    }.items():
        assert called(text) == question, (text, called(text))
    for text in [
        "",
        "Voks is my equivalent of skydive.",
        "Voks can draw circles on the screen.",
        "Vox opened the settings menu for me.",
        "I think Voks can do that.",
        "I told her to say, hey Voks to the computer.",
        "Hey folks, welcome back to the channel.",
        "Hey, what's up with the fox?",
        "The box is on the table.",
        "Voxel art is fun.",
    ]:
        assert called(text) is None, text

    # The flow, with words standing in for sound ("" is quiet).
    def run(*pieces):
        lines = []
        listener = Listener(bool, lambda said, hint: " ".join(word for word in said if word), lines.append)
        for piece in pieces:
            listener.feed(piece)
        return lines

    quiet = [""] * 6
    assert run(*quiet, "Hey", "Voks,", "what's", "this?", *quiet) == ["wake", "ask what's this?"]
    assert run("Hey", "Voks", *quiet, "what's", "this?", *quiet) == ["wake", "ask what's this?"]
    assert run("Hey", "Voks", *[""] * 40) == ["wake", "nothing"]
    assert run("so", "I", "said", "to", "them", "that", "is", "hey", "Voks", "what", *quiet) == []
    # a long question opens the box before it's finished
    assert run("Hey", "Voks", "what", "is", "on", "my", "big") == ["wake"]
    print("wake.py: all good")


if __name__ == "__main__":
    check() if sys.argv[1:] == ["--check"] else main(sys.argv[1], sys.argv[2])
