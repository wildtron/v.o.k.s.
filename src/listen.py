# Turns speech into text for voks. src/voice.rs runs it in one of two ways:
#
#   name      all the time in the background, waiting for "Hey Voks"
#   dictate   from a tap of Space until the message is finished
#
# Sound comes in on stdin (raw 16-bit numbers, 16,000 a second, one channel). Out come these lines:
#
#   wake            someone called: open the box
#   typed <words>   everything said so far, a few times while they talk
#   ask <words>     the finished message: they said "that's all" (or voks sent "finish")
#   kept <words>    they went quiet for a minute without finishing
#   nothing         they said nothing
#   problem <text>  something is wrong
#
# voks can send three orders on file descriptor 3: "finish" (that was the whole message), "forget"
# (drop it) and "more" (it just answered: a follow-up may come, without the name). When voks is gone that pipe closes, and this stops too, so the microphone is never left on.
#
# Everything happens on this machine, in memory: no sound is saved or sent anywhere.
# A small speech detector runs all the time. While waiting for the name, Whisper only looks at the
# start of what is said, and ignores the rest unless it starts with the name.
#
#   python3 src/listen.py --check    try the rules (cargo test runs this)
import os
import queue
import re
import sys
import threading
from collections import deque

MODEL = "small.en"
HINT = "Voks"  # tells Whisper the name exists; without it, it writes "Vox"
PIECE = 4096  # sound is handled in pieces of about a quarter second
BEFORE = 2  # pieces kept from just before speech starts, so the first sound isn't cut off
OPENING = 7  # look at the start of what's said once this many pieces are in (1.8 seconds)
PAUSE = 3  # this many quiet pieces end a sentence (0.8 seconds); the message goes on
LONGEST = 100  # write down at most this much at once (25 seconds)
REFRESH = 2  # show new words after this many new pieces (half a second)
WAIT = 24  # after just "Hey Voks", wait this long for the question (6 seconds)
WAIT_MORE = 60  # after an answer, wait this long for a follow-up (15 seconds: they have to read it first)
GIVE_UP = 235  # after this much quiet (a minute), stop listening
TOO_LONG = 2350  # and never listen for longer than this (10 minutes)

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


# Ways to say "that was my message". It has to be a sentence of its own at the very end, so
# "tell me when it's done" is still part of the message.
SO = r"(?:(?:ok|okay|alright|all right|right|and|so|yeah|yes|yep|hey|well|um|uh|cool|great|voks|vox)\W+)*"
DONE = (
    r"(?:(?:that's|that is|that'll be|that will be|that would be) (?:all|it|everything)(?: for now| then| from me)?"
    r"|(?:i'm|i am|it's|it is|we're|we are|all) (?:done|finished)(?: now| talking)?|done|finished"
    r"|(?:(?:now )?you can|you may|please)(?: now)? (?:start|begin|go|go ahead|answer|reply|send|proceed)(?: it| that)?(?: now)?"
    r"|go ahead(?: and (?:start|answer|send it))?|(?:send|submit)(?: it| that| this| the message)?(?: now)?"
    r"|over to you|end of (?:message|question))"
)
THANKS = r"(?:\W+(?:thanks|thank you|please|now|voks|vox))*"
FINISH = re.compile(
    # Where it may start: at the beginning, after the end of a sentence or a pause (a new line)…
    rf"(?:^|(?<=[.?!\n]))\W*{SO}{DONE}(?:\W+{SO}{DONE})*{THANKS}\W*$"
    # …or right after other words, if it's clear enough: "…on my screen okay that's all".
    rf"|,?\s+(?:ok|okay|alright|all right)\W+{SO}{DONE}(?:\W+{SO}{DONE})*{THANKS}\W*$"
    rf"|,\s*(?:and\s+)?that's all{THANKS}\W*$",
    re.I,
)


def finished(message):
    """If the message ends with "that's all" or the like, gives the message without it; else None."""
    message = message.replace("\u2019", "'")
    end = FINISH.search(message)
    return message[: end.start()].strip() if end else None


class Listener:
    """Feed it sound a piece at a time; it calls `say` with the lines listed at the top."""

    def __init__(self, is_speech, write_down, say, dictating=False):
        self.is_speech, self.write_down, self.say = is_speech, write_down, say
        self.before = deque(maxlen=BEFORE)
        self.next_message(taking=dictating)

    def next_message(self, taking=False, wait=GIVE_UP):
        self.taking = taking  # taking down a message now, or only waiting for the name?
        self.named = False  # does the current sentence start with the name?
        self.wait = wait  # how much quiet to allow
        self.sentences = []  # what's been written down so far
        self.length = 0  # pieces since the message began
        self.next_sentence()

    def next_sentence(self):
        self.said = []  # the sound of the sentence being said
        self.quiet = 0  # quiet pieces in a row
        self.fresh = 0  # new pieces since the words were last shown
        self.ignore = False  # not for us: wait until it's over

    def feed(self, piece):
        speech = self.is_speech(piece)
        self.length += 1
        if not self.said:
            if speech:
                self.said = [*self.before, piece]
                self.before.clear()
            else:
                self.before.append(piece)
                self.quiet += 1
                if self.taking and (self.quiet >= self.wait or self.length >= TOO_LONG):
                    self.give_up()
            return
        if not self.ignore:
            self.said.append(piece)
        self.fresh += 1
        self.quiet = 0 if speech else self.quiet + 1
        if self.quiet >= PAUSE or len(self.said) >= LONGEST:
            if not self.ignore:
                self.sentence_done()
            self.next_sentence()
        elif len(self.said) == OPENING and not self.taking and not self.ignore:
            self.check_opening()

    def show(self):
        """Show the words so far, in the middle of a sentence. Called whenever there's time for it."""
        if self.taking and self.said and self.fresh >= REFRESH:
            self.fresh = 0
            self.say_words("typed", [*self.sentences, self.words()])

    def finish(self):
        """voks says the message is complete: write down the last bit and hand it over."""
        if self.taking:
            self.sentences.append(self.words() if self.said else "")
            self.hand_over("\n".join(self.sentences))

    def words(self):
        """The current sentence as text, without "Hey Voks" in front."""
        text = self.write_down(self.said, HINT if self.named else None)
        call = CALL.match(text)
        return call["rest"].strip() if call and (self.named or call["hey"]) else text.strip()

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
        if self.taking:
            text = self.words()
        else:
            text = called(self.write_down(self.said, HINT))
            if text is None or not self.sure():
                return
            self.wake()
        self.named = False
        if not text:
            return  # only the name so far: the question may still come
        self.sentences.append(text)
        self.wait = GIVE_UP
        message = finished("\n".join(self.sentences))  # a new line marks each pause
        if message is None:
            self.say_words("typed", self.sentences)
        else:
            self.hand_over(message)

    def hand_over(self, message):
        self.say_words("ask", [message]) if message.strip() else self.say("nothing")
        self.next_message()

    def give_up(self):
        self.say_words("kept", self.sentences) if self.sentences else self.say("nothing")
        self.next_message()

    def say_words(self, kind, sentences):
        words = " ".join(" ".join(sentences).split())  # one line, single spaces
        if words:
            self.say(f"{kind} {words}")

    def sure(self):
        """The hint can make Whisper hear the name in a cough. Listen again without it to be sure."""
        return CALL.match(self.write_down(self.said[: OPENING + 3], None)) is not None

    def wake(self):
        self.taking = self.named = True
        self.wait = WAIT
        self.length = 0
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


def main(way, off_switch):
    # Collect sound and orders from the first moment, while the model is still loading.
    inbox = queue.Queue()

    def hear():
        while len(sound := sys.stdin.buffer.read(PIECE * 2)) == PIECE * 2:  # two bytes a number
            inbox.put(sound)
        inbox.put("stopped")

    def take_orders():
        for order in open(3):
            if order == "forget\n" and way == "dictate":
                os._exit(0)  # at once: the microphone goes off with us
            inbox.put(order.strip())
        os._exit(0)  # voks is gone

    for job in (hear, take_orders):
        threading.Thread(target=job, daemon=True).start()

    import numpy

    ended = loud = False

    def say(line):
        nonlocal ended
        ended = not line.startswith(("wake", "typed"))
        if line == "nothing" and way == "dictate" and not loud:
            line = "problem no sound from the microphone. Is the right one set as default?"
        print(line, flush=True)

    is_speech, write_down = load()
    listener = Listener(is_speech, write_down, say, dictating=way == "dictate")
    while way == "dictate" or not os.path.exists(off_switch):
        item = inbox.get()
        if item == "finish":
            listener.finish()
        elif item == "forget":
            listener.next_message()
        elif item == "more":
            listener.next_message(taking=True, wait=WAIT_MORE)
        elif item == "stopped":
            say("problem the microphone stopped")
            break
        else:
            sound = numpy.frombuffer(item, numpy.int16).astype(numpy.float32) / 32768
            loud = loud or abs(sound).max() > 8 / 32768  # a muted microphone gives (almost) only zeros
            listener.feed(sound)
            if inbox.empty():
                listener.show()  # only when caught up, so showing words never makes us fall behind
        if ended and way == "dictate":
            break
    os._exit(0)  # don't wait for the threads: they're blocked reading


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

    for text, message in {
        "What is on my screen? Okay, that's all.": "What is on my screen?",
        "What is on my screen? That's it, thanks.": "What is on my screen?",
        "What is on my screen okay that's all": "What is on my screen",
        "Explain this error, that's all.": "Explain this error",
        "Explain this error.\nI'm done.": "Explain this error.",
        "Explain this error\nOkay.\nThat's all.": "Explain this error",
        "Explain this error. Hey, it's done, you can start.": "Explain this error.",
        "Explain this error. Okay, you can start now.": "Explain this error.",
        "Explain this error. Alright, go ahead.": "Explain this error.",
        "Explain this error. Send it.": "Explain this error.",
        "Explain this error. That\u2019s all, Voks.": "Explain this error.",
        "Okay, that's all.": "",
    }.items():
        assert finished(text) == message, (text, finished(text))
    for text in [
        "Tell me when it's done.",
        "How do I know that's it?",
        "Is that all?",
        "That's all I know about it.",
        "Okay, so what is this?",
        "Which button do I press to send it?",
        "He told me you can start.",
        "It's done but it still shows an error.",
        "Okay.",
    ]:
        assert finished(text) is None, text

    # The flow, with words standing in for sound ("" is quiet).
    def run(*pieces, **options):
        lines = []
        listener = Listener(bool, lambda said, hint: " ".join(word for word in said if word), lines.append, **options)
        for piece in pieces:
            if piece == "FINISH":
                listener.finish()
            elif piece == "MORE":
                listener.next_message(taking=True, wait=WAIT_MORE)
            else:
                listener.feed(piece)
        return lines

    quiet, minute = [""] * 6, [""] * (GIVE_UP + 5)
    # a pause doesn't send it; "that's all" does
    assert run("Hey", "Voks,", "what's", "this?", *quiet) == ["wake", "typed what's this?"]
    assert run("Hey", "Voks,", "what's", "this?", *quiet, "And", "that?", *quiet, "That's", "all.", *quiet) == [
        "wake", "typed what's this?", "typed what's this? And that?", "ask what's this? And that?"]
    assert run("Hey", "Voks", *[""] * 40) == ["wake", "nothing"]
    assert run("Hey", "Voks", *quiet, "help", *minute) == ["wake", "typed help", "kept help"]
    assert run("so", "I", "said", "to", "them", "that", "is", "hey", "Voks", "what", *quiet) == []
    # a long question opens the box before it's finished
    assert run("Hey", "Voks", "what", "is", "on", "my", "big") == ["wake"]
    # dictation needs no name, and Space ends it, even in the middle of a sentence
    assert run("open", "it", *quiet, "now", "FINISH", dictating=True) == ["typed open it", "ask open it now"]
    assert run(*quiet, "FINISH", dictating=True) == ["nothing"]
    # after a message it waits for the name again
    assert run("Hi", "FINISH", "what", "now", *quiet, dictating=True) == ["ask Hi"]
    # …unless it just answered: then a follow-up needs no name, but it doesn't wait forever
    assert run("MORE", *quiet, "and", "why?", *quiet, "I'm", "done.", *quiet) == ["typed and why?", "ask and why?"]
    assert run("MORE", *[""] * (WAIT_MORE + 5), "unrelated", "talk", *quiet) == ["nothing"]
    print("listen.py: all good")


if __name__ == "__main__":
    check() if sys.argv[1:] == ["--check"] else main(sys.argv[1], sys.argv[2])
