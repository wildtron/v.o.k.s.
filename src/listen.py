# Turns speech into text for voks. src/voice.rs runs it in one of two ways:
#
#   name      all the time in the background, waiting for "Hey Voks" or "Claude"
#   dictate   from a tap of Space until the message is finished
#
# Sound comes in on stdin (raw 16-bit numbers, 16,000 a second, one channel). Out come these lines:
#
#   wake <name>     someone called "voks" (ask voks), "new" (that, in a new
#                   conversation) or "claude" (type into Claude Code)
#   level <n n n n> how loud it is right now, 0 to 100, for the moving bars; only during a message
#   typed <words>   everything said so far, a few times while they talk
#   ask <words>     the finished message: they said "that's all", or went quiet (or voks sent "finish")
#   nothing         they said nothing
#   dismiss         they don't need us any more: "never mind", "close", "no thanks"
#   problem <text>  something is wrong
#
# voks can send four orders on file descriptor 3: "short" (one sentence is all: a yes, a no, a stop),
# "finish" (that was the whole message), "forget"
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

MODEL = "large-v3-turbo"  # on the graphics card: hears much better, and takes 0.2 seconds
SMALL_MODEL = "small.en"  # on the processor, when the graphics card can't: hears less well, takes 0.5 seconds
HINT = "Voks, Claude"  # tells Whisper the names exist; without it, it writes "Vox"
PIECE = 4096  # sound is handled in pieces of about a quarter second
BEFORE = 2  # pieces kept from just before speech starts, so the first sound isn't cut off
FIRST_LOOK = 5  # a quick look at the start of what's said, to open fast (1.3 seconds, some of it from before)…
OPENING = 8  # …and a last one, to decide if the rest can be ignored (2 seconds)
PAUSE = 3  # this many quiet pieces end a sentence (0.8 seconds); the message goes on
LONGEST = 100  # write down at most this much at once (25 seconds)
REFRESH = 2  # show new words after this many new pieces (half a second)
WAIT = 24  # after just "Hey Voks", wait this long for the question (6 seconds)
WAIT_MORE = 60  # after an answer, wait this long for a follow-up (15 seconds: they have to read it first)
SEND = 17  # this much more quiet after a sentence ends means they're done (5 seconds in all)…
SEND_SOON = 9  # …or this much, if the last words sounded like an end: "…, you get it?" (3 seconds in all)
GIVE_UP = 235  # with no words at all, stop listening after this much quiet (a minute)
TOO_LONG = 2350  # and never listen for longer than this (10 minutes)

NAME = r"(?:(?P<claude>claude|claud|clawd|clod)|voks|vox|vocs|vocks|vokes)\b"
CALL = re.compile(rf"^\W*(?P<hey>(?:hey|hi|hello|ok|okay)\W+)?(?P<new>new\W+)?{NAME}(?P<after>\W*)(?P<rest>.*)$", re.I | re.S)
# "Voks" with no "hey" and no pause after it counts only before words that start a question or an order…
ASKING = re.compile(
    r"(?:what|whats|what's|who|who's|when|where|where's|why|how|how's|which|open|show|find|tell|explain|help"
    r"|look|read|circle|point|draw|give|list|search|check|translate|summarize|write|please"
    r"|add|make|fix|change|run|commit|push|update|remove|delete|rename|create|build|test|try|use|let's|continue|stop"
    r"|say|tell|remind|let|get|set|put|go|start|restart|install|review|compare|move|copy|keep|leave|turn|play|close|undo|redo"
    r"|i|i'm|i'd|we|you|never ?mind|also|actually|no|yes|thanks|thank you)\b"
    # …or a question turned round: "Voks can you…", not "Voks can draw circles".
    r"|(?:can|could|will|would|should|do|does|did|is|are|was|am|have|has)\s+(?:you|i|we|it|this|that|these|those|there)\b",
    re.I,
)


def called(text):
    """Is this meant for Voks or Claude? Gives the question ("" if there's only the name), or None if it isn't."""
    call = CALL.match(text)
    if not call:
        return None  # the name has to come first: "I think Voks can do that" is about it, not to it
    rest = call["rest"].strip()
    if call["new"] and call["claude"]:
        return None  # "the new Claude…"
    # Whisper writes a comma where the speaker paused: "Voks, open…" is a call, "Voks is…" is not.
    if call["hey"] or not rest or "," in call["after"] or ASKING.match(rest):
        return after_name(call)
    return None


# What Whisper makes of "Voks" when nobody told it that name exists: "Varks", "Vax", "Avox"…
SOUNDS_LIKE = re.compile(r"^\W*(?:(?:hey|hi|hello|ok|okay)\W+)?(?:new\W+)?(?:clawed\b|a?v[aeou]{1,2}r?(?:x|cks?|ks|gs|cs)\b|box\W+(?P<rest>.*))", re.I | re.S)


def sounds_called(text):
    """Could this have been the name? "Box" only counts before an order: "Box, open Blender"."""
    like = SOUNDS_LIKE.match(text)
    return bool(CALL.match(text) or like and (like["rest"] is None or ASKING.match(like["rest"])))


def after_name(call):
    """The words after the name. "New Voks" stays in, because it means something: start a new conversation."""
    return ("New Voks. " if call["new"] else "") + call["rest"].strip()


# Ways to say "that was my message". It has to be a sentence of its own at the very end, so
# "tell me when it's done" is still part of the message.
SO = r"(?:(?:ok|okay|alright|all right|right|and|so|yeah|yes|yep|hey|well|um|uh|cool|great|voks|vox|claude)\W+)*"
DONE = (
    r"(?:(?:that's|that is|that'll be|that will be|that would be) (?:all|it|everything)(?: for now| then| from me)?"
    r"|(?:i'm|i am|it's|it is|we're|we are|all) (?:done|finished)(?: now| talking)?|done|finished"
    r"|(?:(?:now )?you can|you may|please)(?: now)? (?:start|begin|go|go ahead|answer|reply|send|proceed)(?: it| that)?(?: now)?"
    r"|(?:you can |please |now )*(?:go ahead(?: and (?:start|answer|send it|do it))?|go for it|check it out|have a look"
    r"|take a look|do it|make it happen|proceed|execute|carry on|get (?:to it|started|going)|let's (?:go|do it|start))(?: now)?|(?:send|submit)(?: it| that| this| the message)?(?: now)?"
    r"|over to you|end of (?:message|question))"
)
THANKS = r"(?:\W+(?:thanks|thank you|please|now|voks|vox|claude))*"
NEVER = r"never[ -]?mind(?: that| it| this| about (?:that|it|this))?(?:\W+(?:i'm (?:good|fine|okay|ok)|i(?:'ve)? got it|it's (?:fine|okay|ok)))?"
CANCEL = r"(?:(?:oh|no|actually|sorry)\W+)*(?:cancel(?: that| it| this)?|forget (?:it|that)|scratch that)"
FINISH = re.compile(
    # Where it may start: at the beginning, after the end of a sentence or a pause (a new line)…
    rf"(?:^|(?<=[.?!\n]))\W*{SO}{DONE}(?:\W+{SO}{DONE})*{THANKS}\W*$"
    # …or right after other words, if it's clear enough: "…on my screen okay that's all".
    rf"|,?\s+(?:ok|okay|alright|all right)\W+{SO}{DONE}(?:\W+{SO}{DONE})*{THANKS}\W*$"
    rf"|,\s*(?:and\s+)?that's all{THANKS}\W*$",
    re.I,
)


# These are clear only as the whole message: "Save the file. Close it." is an order for someone.
GO_AWAY = (
    r"(?:(?:please |you can |now )*(?:close|close (?:it|this|that|yourself|the (?:box|window|chat))|dismiss|exit|quit|hide|go away|stop"
    r"|stop listening|leave)|no|nope|nah|nothing|nothing else|not now|no need|(?:good)?bye|good bye"
    r"|(?:i )?(?:don't|do not) need (?:it|you|this|that|anything)(?: any ?more| now| else)?|(?:that was a |my )?mistake)"
)
# Ends of a thought that may be the end of the message, or not. From how Sherwin talks.
SOUNDS_DONE = re.compile(
    r"(?:\b(?:(?:do |did )?(?:you )?(?:get|got) (?:it|me|that|the (?:idea|pattern|point))|right|okay|ok|you know(?: what i mean)?"
    r"|what do you think|is (?:that|it|this) (?:possible|right|correct|okay|ok|doable)|does (?:that|it) make sense|can you do that"
    r"|yeah|thanks|thank you|please|lol|that would be (?:great|good|nice)|if possible))\W*$",
    re.I,
)
DROP = re.compile(
    # "Never mind" is clear at the end of anything, except "they never mind"; "cancel it" only as its own sentence.
    rf"(?<!\bthey )(?<!\bi )(?<!\bwe )(?<!\byou )\b{NEVER}{THANKS}\W*$|(?:^|(?<=[.?!\n]))\W*{SO}{CANCEL}{THANKS}\W*$|^\W*{SO}{GO_AWAY}(?:\W+{SO}{GO_AWAY})*{THANKS}\W*$", re.I
)


def finished(message):
    """If the message ends with "that's all" or the like, gives the message without it; else None."""
    message = message.replace("\u2019", "'")
    end = FINISH.search(message)
    return message[: end.start()].strip() if end else None


def dismissed(message):
    """Did they say they don't need us any more?"""
    return DROP.search(message.replace("\u2019", "'")) is not None


class Listener:
    """Feed it sound a piece at a time; it calls `say` with the lines listed at the top."""

    def __init__(self, is_speech, write_down, say, dictating=False, looks=(FIRST_LOOK, OPENING)):
        self.is_speech, self.write_down, self.say = is_speech, write_down, say
        self.looks = looks  # when to look at a sentence that's still being said, in pieces
        self.before = deque(maxlen=BEFORE)
        self.next_message(taking=dictating)

    def next_message(self, taking=False, wait=GIVE_UP, short=False):
        self.short = short  # is one sentence all we want?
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
        elif len(self.said) in self.looks and not self.taking and not self.ignore:
            self.check_opening()

    def show(self):
        """Show the words so far, in the middle of a sentence. Called whenever there's time for it."""
        if self.taking and not self.short and self.said and self.fresh >= REFRESH:
            self.fresh = 0
            self.say_words("typed", [*self.sentences, self.words(quick=True)])

    def finish(self):
        """voks says the message is complete: write down the last bit and hand it over."""
        if self.taking:
            self.sentences.append(self.words() if self.said else "")
            self.hand_over("\n".join(self.sentences))

    def words(self, quick=False):
        """The current sentence as text, without "Hey Voks" in front."""
        text = self.write_down(self.said, HINT if self.named else None, quick, before=" ".join(self.sentences))
        call = CALL.match(text)
        return after_name(call).strip() if call and (self.named or call["hey"]) else text.strip()

    def check_opening(self):
        """Partway in: open the box as soon as it's clear they mean us, drop what clearly isn't for anyone here."""
        text = self.write_down(self.said, HINT, quick=True)
        call = CALL.match(text)
        # Only "Claude" so far could still become "Claude is…"; "Claude, fix" is clear already.
        if call and (call["hey"] or called(text)) and self.sure():
            self.wake(call)
        elif len(self.said) >= OPENING and not call and not re.match(r"\W*(?:hey|hi|hello|ok|okay)\W*\w*\W*$", text, re.I):
            self.ignore = True
        # Otherwise it may be for us, but it takes the whole sentence to tell.

    def sentence_done(self):
        if self.taking:
            text = self.words()
        else:
            heard = self.write_down(self.said, HINT)
            text = called(heard)
            if text is None or not self.sure():
                return
            self.wake(CALL.match(heard))
        self.named = False
        if not text:
            return  # only the name so far: the question may still come
        if self.short:
            self.say_words("ask", [text])
            self.next_message()
            return
        self.sentences.append(text)
        self.wait = SEND_SOON if SOUNDS_DONE.search(text) else SEND
        everything = "\n".join(self.sentences)  # a new line marks each pause
        message = finished(everything)
        if dismissed(everything):
            self.hand_over(everything)
        elif message is None:
            self.say_words("typed", self.sentences)
        else:
            self.hand_over(message)

    def hand_over(self, message):
        if dismissed(message):
            self.say("dismiss")
        else:
            self.say_words("ask", [message]) if message.strip() else self.say("nothing")
        self.next_message()

    def give_up(self):
        self.hand_over("\n".join(self.sentences))  # quiet for long enough: that was the message, if any

    def say_words(self, kind, sentences):
        words = " ".join(" ".join(sentences).split())  # one line, single spaces
        if words:
            self.say(f"{kind} {words}")

    def sure(self):
        """The hint can make Whisper hear the name in a cough. Listen again without it to be sure."""
        return sounds_called(self.write_down(self.said[: OPENING + 2], None, quick=True))

    def wake(self, call):
        self.taking = self.named = True
        self.wait = WAIT
        self.length = 0
        self.say("wake " + ("claude" if call["claude"] else "new" if call["new"] else "voks"))


def load():
    """The two real "ears" (is there speech in this piece, and what was said), and when to look early."""
    import numpy
    from faster_whisper.vad import get_vad_model

    detector = get_vad_model()
    model, looks = best_model()
    last = numpy.zeros(PIECE, numpy.float32)

    def is_speech(piece):
        nonlocal last
        both = numpy.concatenate([last, piece])  # the detector does better with a little run-up
        last = piece
        return detector(both).ravel()[-8:].max() > 0.5

    def write_down(pieces, hint, quick=False, before=""):
        # quick: take the first guess instead of weighing five; for words that get another look later.
        # before: what they said just before, so it knows what this is about.
        nonlocal model
        options = dict(language="en", hotwords=hint, initial_prompt=before or None, condition_on_previous_text=False)
        while True:
            try:
                parts, _ = model.transcribe(numpy.concatenate(pieces), beam_size=1 if quick else 5, **options)
                return " ".join(part.text.strip() for part in parts if part.no_speech_prob < 0.6)
            except RuntimeError as problem:
                if model.model.device == "cpu":
                    raise
                # Something else, like Blender, filled up the graphics card: go on without it.
                print(f"voks: {problem}; using the processor from now on", file=sys.stderr)
                model = small_model()

    return is_speech, write_down, looks


def best_model():
    """The good model on the graphics card, or else the small one. The card is fast enough to look at every piece."""
    try:
        import ctypes
        import glob

        import nvidia  # the card's math libraries; Whisper finds them once they're loaded

        for name in ("cublas", "cudnn"):
            for library in sorted(glob.glob(f"{list(nvidia.__path__)[0]}/{name}/lib/*.so*")):
                ctypes.CDLL(library, mode=ctypes.RTLD_GLOBAL)
        return open_model(MODEL, device="cuda", compute_type="int8_float16"), range(FIRST_LOOK, OPENING + 1)
    except Exception as problem:
        print(f"voks: can't use the graphics card ({problem}); using the processor", file=sys.stderr)
        return small_model(), (FIRST_LOOK, OPENING)


def small_model():
    return open_model(SMALL_MODEL, device="cpu", compute_type="int8", cpu_threads=4)  # 4 cores, only while someone talks


def open_model(name, **options):
    from faster_whisper import WhisperModel

    try:
        return WhisperModel(name, local_files_only=True, **options)
    except Exception:
        return WhisperModel(name, **options)  # first time on this machine: download it


def loudness(sound):
    """0 (quiet) to 100 (loud). Ears work in steps of "twice as loud", so this uses a logarithm."""
    import numpy

    decibels = 20 * numpy.log10(numpy.sqrt((sound**2).mean()) + 1e-6)  # about -60 in a quiet room, -15 for a loud voice
    return int(numpy.clip((decibels + 55) / 40, 0, 1) * 100)


def main(way, off_switch):
    # Collect sound and orders from the first moment, while the model is still loading.
    import numpy

    inbox = queue.Queue()
    printing = threading.Lock()  # two threads print: one line at a time

    def out(line):
        with printing:
            print(line, flush=True)

    listener = None  # until the model is loaded
    ended = loud = False

    def hear():
        nonlocal loud
        while len(sound := sys.stdin.buffer.read(PIECE * 2)) == PIECE * 2:  # two bytes a number
            sound = numpy.frombuffer(sound, numpy.int16).astype(numpy.float32) / 32768
            loud = loud or abs(sound).max() > 8 / 32768  # a muted microphone gives (almost) only zeros
            if listener.taking if listener else way == "dictate":
                # Straight from here, so the bars move with the voice even while Whisper is busy.
                out("level " + " ".join(str(loudness(part)) for part in numpy.split(sound, 4)))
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

    def say(line):
        nonlocal ended
        ended = not line.startswith("typed")
        if line == "nothing" and way == "dictate" and not loud:
            line = "problem no sound from the microphone. Is the right one set as default?"
        out(line)

    is_speech, write_down, looks = load()
    listener = Listener(is_speech, write_down, say, dictating=way == "dictate", looks=looks)
    while way == "dictate" or not os.path.exists(off_switch):
        item = inbox.get()
        if not isinstance(item, str):
            listener.feed(item)
            if inbox.empty():
                listener.show()  # only when caught up, so showing words never makes us fall behind
        elif item == "finish":
            listener.finish()
        elif item == "forget":
            listener.next_message()
        elif item == "more":
            listener.next_message(taking=True, wait=WAIT_MORE)
        elif item == "short":
            listener.next_message(taking=True, short=True)
        elif item == "stopped":
            say("problem the microphone stopped")
            break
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
        "New Voks.": "New Voks. ",
        "Hey, new Vox, what is this?": "New Voks. what is this?",
        "Claude": "",
        "Claude, rename the folder.": "rename the folder.",
        "Claude fix the failing test": "fix the failing test",
        "Claude say the word pineapple": "say the word pineapple",
        "Claude I want you to look at this": "I want you to look at this",
        "Voks close": "close",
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
        "Claude is an assistant made by Anthropic.",
        "Claude Code can do that too.",
        "New Claude, who dis?",
        "New Vox album is out.",
        "I asked Claude to fix it.",
        "Cloud storage is getting expensive.",
    ]:
        assert called(text) is None, text

    for text in ["Voks", "Hey Vox.", "Hey, Varks, what is...", "VARX open.", "AVOX, what is on my", "Box Open Blender.", "Vax!", "Claude fix it", "Clawed, fix it."]:
        assert sounds_called(text), text
    for text in ["", "Hey folks, welcome", "The box is", "Box it up", "Works for me.", "Hey Max, open the door", "Thank you.", "Hey.",
                 "Volkswagen is", "Vocals are too", "Various things", "Hey, box the shoes", "Fox News said"]:
        assert not sounds_called(text), text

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
        "Explain this error. Check it out.": "Explain this error.",
        "Explain this error. Okay, you can go ahead.": "Explain this error.",
        "Explain this error. Go for it.": "Explain this error.",
        "Explain this error. That\u2019s all, Voks.": "Explain this error.",
        "Okay, that's all.": "",
    }.items():
        assert finished(text) == message, (text, finished(text))
    for text in [
        "Tell me when it's done.",
        "Clone the repo and check it out.",
        "How do I know that's it?",
        "Is that all?",
        "That's all I know about it.",
        "Okay, so what is this?",
        "Which button do I press to send it?",
        "He told me you can start.",
        "It's done but it still shows an error.",
        "Okay.",
        "Add a button to cancel it.",
        "They never mind.",
    ]:
        assert finished(text) is None, text

    for text in ["Never mind.", "Rename the folder. Never mind.", "Rename the folder. Actually, no.\nOkay, cancel that.",
                 "Close.", "Okay, close it.", "No, thanks.", "No thank you, Voks.", "Go away.", "You can close now.",
                 "Stop listening, please.", "Nevermind", "Actually, nevermind.", "Oh, never-mind.", "Never mind that.",
                 "You know what, never mind.", "What's on my screen nevermind", "What's on my screen, never mind.",
                 "Never mind, I'm good.", "Never mind about it.", "I said never mind.", "Oh no, cancel that.", "I don\u2019t need it anymore.", "Nope, nothing else.", "Nothing."]:
        assert dismissed(text), text
    for text in ["Save the file. Close it.", "How do I close this window?", "Close the file and commit.", "Stop the server.",
                 "They never mind.", "I never mind.", "Never mind the colors, fix the text.", "Add a button to cancel it.", "No, the other one.", "Nothing works here."]:
        assert not dismissed(text), text

    # The flow, with words standing in for sound ("" is quiet).
    def run(*pieces, **options):
        lines = []
        listener = Listener(bool, lambda said, hint, quick=False, before="": " ".join(word for word in said if word), lines.append, **options)
        for piece in pieces:
            if piece == "FINISH":
                listener.finish()
            elif piece == "SHORT":
                listener.next_message(taking=True, short=True)
            elif piece == "MORE":
                listener.next_message(taking=True, wait=WAIT_MORE)
            else:
                listener.feed(piece)
        return lines

    quiet, long_quiet = [""] * 6, [""] * (SEND + 5)
    assert run("Claude,", "fix", "it", *quiet, "That's", "all.", *quiet) == ["wake claude", "typed fix it", "ask fix it"]
    assert run("Claude,", "fix", "it", *quiet, "Never", "mind.", *quiet) == ["wake claude", "typed fix it", "dismiss"]
    assert run("MORE", "No,", "thanks.", *quiet) == ["dismiss"]
    assert run("Hey", "Voks,", "close.", *quiet) == ["wake voks", "dismiss"]
    assert run("Never", "mind.", "FINISH", dictating=True) == ["dismiss"]
    # a pause doesn't send it; "that's all" does
    assert run("Hey", "Voks,", "what's", "this?", *quiet) == ["wake voks", "typed what's this?"]
    assert run("Hey", "Voks,", "what's", "this?", *quiet, "And", "that?", *quiet, "That's", "all.", *quiet) == [
        "wake voks", "typed what's this?", "typed what's this? And that?", "ask what's this? And that?"]
    assert run("Hey", "Voks", *[""] * 40) == ["wake voks", "nothing"]
    assert run("Hey", "Voks", *quiet, "help", *[""] * (SEND - 5)) == ["wake voks", "typed help"]  # still thinking
    assert run("Hey", "Voks", *quiet, "help", *long_quiet) == ["wake voks", "typed help", "ask help"]
    # "you get it?" sends after a short pause, unless they go on
    assert run("Hey", "Voks,", "fix", "it,", "you", "get", "it?", *[""] * 20)[-1] == "ask fix it, you get it?"
    assert run("Hey", "Voks,", "fix", "it,", "right?", *quiet, "Like", "before", *[""] * 10)[-1] == "typed fix it, right? Like before"
    # how long a quiet moment is, in seconds: 5 sends it, 3 does after "right?", and 4 or 2 don't yet
    def pause(seconds):
        return [""] * round(seconds * 16000 / PIECE)
    assert run("Hey", "Voks,", "fix", "it", *pause(4.4))[-1] == "typed fix it"
    assert run("Hey", "Voks,", "fix", "it", *pause(5.2))[-1] == "ask fix it"
    assert run("Hey", "Voks,", "fix", "it,", "right?", *pause(2.5))[-1] == "typed fix it, right?"
    assert run("Hey", "Voks,", "fix", "it,", "right?", *pause(3.2))[-1] == "ask fix it, right?"
    assert run("so", "I", "said", "to", "them", "that", "is", "hey", "Voks", "what", *quiet) == []
    # a long question opens the box before it's finished
    assert run("Hey", "Voks", "what", "is", "on", "my", "big") == ["wake voks"]
    assert run("Claude", "fix", "the", "big", "bad", "bug") == ["wake claude"]
    assert run("Claude", "is", "a", "big", "bad", "bug", "and", "so", "on", *quiet) == []
    # dictation needs no name, and Space ends it, even in the middle of a sentence
    assert run("open", "it", *quiet, "now", "FINISH", dictating=True) == ["typed open it", "ask open it now"]
    assert run(*quiet, "FINISH", dictating=True) == ["nothing"]
    # a yes or a stop comes back at once, whatever it is
    assert run("SHORT", "Go", "ahead.", *quiet) == ["ask Go ahead."]
    assert run("SHORT", "Stop!", *quiet, "SHORT", "Never", "mind.", *quiet) == ["ask Stop!", "ask Never mind."]
    # after a message it waits for the name again
    assert run("Hi", "FINISH", "what", "now", *quiet, dictating=True) == ["ask Hi"]
    # …unless it just answered: then a follow-up needs no name, but it doesn't wait forever
    assert run("MORE", *quiet, "and", "why?", *quiet, "I'm", "done.", *quiet) == ["typed and why?", "ask and why?"]
    assert run("MORE", *[""] * (WAIT_MORE + 5), "unrelated", "talk", *quiet) == ["nothing"]
    print("listen.py: all good")


if __name__ == "__main__":
    check() if sys.argv[1:] == ["--check"] else main(sys.argv[1], sys.argv[2])
