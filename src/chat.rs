//! The conversation: what was said, what of it Claude needs to see again, and when to start afresh.
//!
//! Every question goes to a fresh Claude, so the conversation so far has to be sent along. To keep
//! that small, only the current subject goes (`start` marks where it begins), and once that gets
//! long, a summary takes the place of the older part. Everything stays in a file for you to read back.

use std::io::Write;
use std::path::PathBuf;

const LONG: usize = 4000; // letters of conversation (about 1,000 tokens) before it gets summed up
const KEEP: usize = 2; // the last questions and answers stay word for word then

/// One question and its answer.
#[derive(Clone, Debug, PartialEq)]
pub struct Turn {
    pub question: String,
    pub answer: String,
    pub fresh: bool, // starts a new conversation
}

/// The whole history, and which part of it is the current conversation.
#[derive(Default)]
pub struct Chat {
    file: Option<PathBuf>,
    pub turns: Vec<Turn>,
    summary: String,  // of the current conversation, up to `start`
    start: usize,     // the first turn that's sent along word for word
    fresh_next: bool, // "new voks" was said: the next question starts a new conversation
}

impl Chat {
    /// Read the history back. A missing file, or a broken line in it, is simply skipped.
    pub fn load(file: PathBuf) -> Chat {
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let mut chat = Chat::default(); // no file yet, so reading doesn't write everything again
        for line in text.lines().filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok()) {
            let field = |name: &str| line[name].as_str().unwrap_or_default();
            chat.add(field("question"), field("answer"), line["fresh"] == true, field("summary"));
        }
        chat.file = Some(file);
        chat
    }

    /// The part of the conversation Claude needs to see again; empty for a new one.
    pub fn context(&self) -> String {
        if self.fresh_next {
            return String::new();
        }
        let summary = if self.summary.is_empty() { String::new() } else { format!("Earlier, in short: {}\n", self.summary) };
        let turns = self.turns[self.start..].iter();
        summary + &turns.map(|turn| format!("Earlier Q: {}\nEarlier A: {}\n", turn.question, turn.answer)).collect::<String>()
    }

    /// Is it time to ask Claude for a summary along with the next answer?
    pub fn is_long(&self) -> bool {
        self.context().len() > LONG
    }

    /// Remember a question and its answer. `new_topic`: it had nothing to do with what came before.
    /// `summary` is Claude's summary of the conversation up to now, if it was asked for one.
    pub fn add(&mut self, question: &str, answer: &str, new_topic: bool, summary: &str) {
        let fresh = new_topic || self.fresh_next || self.turns.is_empty();
        self.fresh_next = false;
        self.turns.push(Turn { question: question.into(), answer: answer.into(), fresh });
        if fresh {
            self.summary.clear();
            self.start = self.turns.len() - 1;
        } else if !summary.is_empty() {
            self.summary = summary.into();
            self.start = self.start.max(self.turns.len().saturating_sub(KEEP));
        }
        if let Err(problem) = self.save_last(if fresh { "" } else { summary }) {
            eprintln!("voks: could not save the conversation: {problem}");
        }
    }

    /// Add the last turn to the file: one line of JSON.
    fn save_last(&self, summary: &str) -> std::io::Result<()> {
        let (Some(file), Some(turn)) = (&self.file, self.turns.last()) else { return Ok(()) };
        std::fs::create_dir_all(file.parent().unwrap_or(file))?;
        use std::os::unix::fs::OpenOptionsExt;
        let mut out = std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(file)?; // only you can read it
        let line = serde_json::json!({"question": turn.question, "answer": turn.answer, "fresh": turn.fresh, "summary": summary});
        writeln!(out, "{line}")
    }

    /// "New voks": the next question knows nothing of what came before.
    pub fn start_over(&mut self) {
        self.fresh_next = true;
    }
}

/// "New voks, what's this?" asks to start over: gives what comes after it (maybe nothing).
pub fn wants_new_chat(text: &str) -> Option<&str> {
    const WAYS: [&str; 20] = [
        "new voks", "new vox", "new chat", "new conversation", "new session", "new topic", "new subject", "new question",
        "start over", "start fresh", "start a new", "start new", "fresh start", "fresh chat", "fresh conversation",
        "clear the chat", "clear chat", "clear the conversation", "different topic", "another topic",
    ];
    let lower = text.to_ascii_lowercase(); // same length as `text`, so positions match
    let way = WAYS.iter().find(|way| lower.starts_with(**way))?;
    let mut rest = &text[way.len()..];
    if way.starts_with("start ") {
        // "start a new" chat, conversation, voks…: skip what it is
        for thing in ["chat", "conversation", "session", "voks", "vox", "topic"] {
            let trimmed = rest.trim_start();
            if trimmed.to_ascii_lowercase().starts_with(thing) {
                rest = &trimmed[thing.len()..];
                break;
            }
        }
    }
    // "new chatbots" isn't "new chat".
    (!rest.starts_with(char::is_alphanumeric)).then(|| rest.trim_start_matches([' ', ',', '.', '!', ':', '-']))
}

/// Things voks does by itself, at once, without asking Claude.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OwnOrder {
    Hide,         // "minimize yourself"
    EraseDrawing, // "close the highlighting"
}

/// Is the last sentence an order about voks itself? Every word has to fit, so "minimize Blender" isn't one.
pub fn own_order(text: &str) -> Option<OwnOrder> {
    const START: [&str; 24] = [
        "okay", "ok", "alright", "all", "right", "now", "so", "and", "please", "can", "could", "you", "just", "i", "said", "hey",
        "voks", "vox", "that's", "good", "thanks", "then", "well", "want",
    ];
    const VERBS: [&str; 11] = ["minimize", "hide", "close", "remove", "clear", "erase", "delete", "dismiss", "stop", "get", "take"];
    const SMALL: [&str; 19] = [
        "the", "that", "those", "these", "this", "it", "all", "of", "your", "my", "on", "screen", "please", "now", "rid", "away", "off", "for", "me",
    ];
    const ITSELF: [&str; 4] = ["yourself", "voks", "vox", "chat"];
    const DRAWING: [&str; 16] = [
        "highlight", "highlights", "highlighting", "highlighted", "drawing", "drawings", "circle", "circles", "boxes", "arrow", "arrows",
        "marks", "annotations", "orange", "shapes", "labels",
    ];
    let lower = text.to_lowercase().replace('\u{2019}', "'");
    let sentence = lower.split(['.', '!', '?', '\n']).rfind(|part| !part.trim().is_empty())?;
    let words: Vec<&str> = sentence.split(|letter: char| !letter.is_alphanumeric() && letter != '\'').filter(|word| !word.is_empty()).collect();
    let at = words.iter().position(|word| !START.contains(word))?;
    let (verb, rest) = (words[at], &words[at + 1..]);
    if !VERBS.contains(&verb) {
        return None;
    }
    let only = |names: &[&str]| rest.iter().all(|word| SMALL.contains(word) || names.contains(word));
    let some = |names: &[&str]| rest.iter().any(|word| names.contains(word));
    if verb != "minimize" && some(&DRAWING) && only(&[&DRAWING[..], &["box"]].concat()) {
        return Some(OwnOrder::EraseDrawing);
    }
    // niri can't minimize windows, so a plain "minimize" can only mean voks.
    let itself = only(&[&ITSELF[..], &["window", "box"]].concat()) && (verb == "minimize" || some(&ITSELF));
    (itself && ["minimize", "hide", "close", "dismiss"].contains(&verb)).then_some(OwnOrder::Hide)
}

/// Does a question sound like it's about the screen? Only a first guess, to save sending a
/// screenshot with every question: Claude can still ask for it.
pub fn about_screen(question: &str) -> bool {
    const HINTS: [&str; 38] = [
        "this", "these", "here", "screen", "see", "look", "looks", "looking", "show", "shows", "showing", "where", "window",
        "button", "click", "clicked", "press", "tab", "menu", "icon", "page", "picture", "image", "photo", "error", "circle",
        "point", "draw", "highlight", "read", "written", "open", "now", "color", "cursor", "app", "panel", "done",
    ];
    question
        .to_lowercase()
        .split(|letter: char| !letter.is_alphanumeric())
        .any(|word| HINTS.contains(&word))
}

/// Does it sound like something to do rather than to answer? Only a first guess, to save a call:
/// Claude says so if it's wrong.
pub fn sounds_like_order(text: &str) -> bool {
    const ORDERS: [&str; 34] = [
        "open", "close", "launch", "start", "run", "click", "press", "type", "scroll", "move", "switch", "go", "bring", "play",
        "pause", "stop", "mute", "unmute", "minimize", "maximize", "search", "find", "put", "drag", "select", "copy", "paste",
        "save", "send", "delete", "turn", "set", "focus", "quit",
    ];
    // Skip the polite part: "can you please open…", "okay, now click…"
    const POLITE: [&str; 21] = [
        "can", "could", "would", "will", "you", "please", "okay", "ok", "now", "then", "and", "so", "just", "voks", "vox", "hey",
        "i", "want", "need", "to", "go",
    ];
    let lower = text.to_lowercase();
    let mut words = lower.split(|letter: char| !letter.is_alphanumeric()).filter(|word| !word.is_empty()).peekable();
    while let Some(word) = words.next() {
        if ORDERS.contains(&word) && !(word == "go" && words.peek().is_some_and(|next| ORDERS.contains(next))) {
            return true;
        }
        if !POLITE.contains(&word) {
            return false;
        }
    }
    false
}

/// A yes or a no, in any of the usual ways; None if it's neither. Unclear counts as neither, never as yes.
pub fn yes_or_no(text: &str) -> Option<bool> {
    const YES: [&str; 17] = [
        "yes", "yeah", "yep", "yup", "sure", "okay", "ok", "go ahead", "do it", "go for it", "of course", "please do", "you may",
        "you can", "correct", "right", "proceed",
    ];
    const NO: [&str; 14] = [
        "no", "nope", "nah", "don't", "do not", "stop", "cancel", "never mind", "nevermind", "wait", "not", "halt", "forget it", "close",
    ];
    let words: String = text
        .to_lowercase()
        .replace('\u{2019}', "'")
        .split(|letter: char| !letter.is_alphanumeric() && letter != '\'')
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let says = |ways: &[&str]| ways.iter().any(|way| format!(" {words} ").contains(&format!(" {way} ")));
    // A no anywhere wins: "yes, no wait, don't".
    if says(&NO) {
        Some(false)
    } else if says(&YES) && words.split(' ').count() <= 6 {
        Some(true) // short, so it's an answer and not a story with a "yes" in it
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_orders_from_questions() {
        for order in ["Open Blender", "Can you please click the save button?", "Okay, now go to YouTube", "I want you to close that window"] {
            assert!(sounds_like_order(order), "{order}");
        }
        for question in ["What is open?", "How do I close this?", "Can you explain this?", "Why did it stop?", ""] {
            assert!(!sounds_like_order(question), "{question}");
        }
    }

    #[test]
    fn knows_its_own_orders() {
        for text in ["All right, that's good. Minimize yourself.", "minimize", "Okay, minimize the Vox window.", "Please hide yourself", "Hide the chat.",
            "Voks, can you minimize?", "Minimize it."] {
            assert_eq!(own_order(text), Some(OwnOrder::Hide), "{text}");
        }
        for text in ["Now I said close the highlighting", "Remove the orange boxes.", "clear the drawings", "Hide all of those circles on my screen please",
            "Okay, thanks. Get rid of the highlights."] {
            assert_eq!(own_order(text), Some(OwnOrder::EraseDrawing), "{text}");
        }
        for text in ["When I say minimize, the Voks window should minimize.", "tell Claude when I say minimize, the Vox window should minimize.",
            "How do I minimize?", "minimize Blender", "close the window", "Close the file.", "hide", "Remove the boxes from the scene in Blender",
            "What is highlighting?", "Close the dialog box", "", "Here's the highlighting box."] {
            assert_eq!(own_order(text), None, "{text}");
        }
    }

    #[test]
    fn hears_yes_and_no() {
        for yes in ["Yes.", "yeah, go ahead", "Okay do it", "Sure!"] {
            assert_eq!(yes_or_no(yes), Some(true), "{yes}");
        }
        for no in ["No.", "Stop!", "yes, no wait", "Don\u{2019}t do it", "never mind", "okay, stop"] {
            assert_eq!(yes_or_no(no), Some(false), "{no}");
        }
        for neither in ["", "the weather is nice", "I told him yes because he asked me about the dinner", "yesterday"] {
            assert_eq!(yes_or_no(neither), None, "{neither}");
        }
    }

    #[test]
    fn sends_only_the_current_conversation() {
        let mut chat = Chat::default();
        assert_eq!(chat.context(), "");
        chat.add("capital of France?", "Paris.", false, "");
        chat.add("how many people?", "2 million.", false, "");
        assert_eq!(chat.context(), "Earlier Q: capital of France?\nEarlier A: Paris.\nEarlier Q: how many people?\nEarlier A: 2 million.\n");
        // Claude said this was about something else: only that goes along from now on
        chat.add("how do I boil an egg?", "7 minutes.", true, "");
        assert_eq!(chat.context(), "Earlier Q: how do I boil an egg?\nEarlier A: 7 minutes.\n");
        // "new voks"
        chat.start_over();
        assert_eq!(chat.context(), "");
        chat.add("hi", "Hello.", false, "");
        assert_eq!(chat.context(), "Earlier Q: hi\nEarlier A: Hello.\n");
        assert_eq!(chat.turns.iter().map(|turn| turn.fresh).collect::<Vec<_>>(), [true, false, true, true]);
    }

    #[test]
    fn a_summary_replaces_the_older_part() {
        let mut chat = Chat::default();
        for _ in 0..10 {
            chat.add("why?", &"because ".repeat(60), false, "");
        }
        assert!(chat.is_long());
        chat.add("and?", "so.", false, "They asked why, ten times.");
        assert!(!chat.is_long());
        assert!(chat.context().starts_with("Earlier, in short: They asked why, ten times.\nEarlier Q: why?"));
        assert!(chat.context().ends_with("Earlier Q: and?\nEarlier A: so.\n"));
    }

    #[test]
    fn comes_back_after_a_restart() {
        let file = std::env::temp_dir().join(format!("voks-test-{}.jsonl", std::process::id()));
        let mut chat = Chat::load(file.clone());
        chat.add("one", "1", false, "");
        chat.add("two \"quoted\"\nlines", "2", true, "");
        chat.add("three", "3", false, "a summary");
        std::fs::OpenOptions::new().append(true).open(&file).unwrap().write_all(b"broken line\n").unwrap();
        let again = Chat::load(file.clone());
        let lines = std::fs::read_to_string(&file).unwrap().lines().count();
        std::fs::remove_file(&file).unwrap();
        assert_eq!((again.context(), &again.turns), (chat.context(), &chat.turns));
        assert_eq!(lines, 4); // reading it back didn't write anything
    }

    #[test]
    fn knows_when_to_start_over() {
        assert_eq!(wants_new_chat("New Voks."), Some(""));
        assert_eq!(wants_new_chat("new vox, what is this?"), Some("what is this?"));
        assert_eq!(wants_new_chat("Start a new conversation. How are you?"), Some("How are you?"));
        assert_eq!(wants_new_chat("start over"), Some(""));
        for text in ["new chatbots are great", "what's new?", "I want new shoes", "é"] {
            assert_eq!(wants_new_chat(text), None, "{text}");
        }
    }

    #[test]
    fn guesses_what_is_about_the_screen() {
        assert!(about_screen("What does this button do?"));
        assert!(about_screen("I clicked it, now what?"));
        assert!(!about_screen("What is the capital of France?"));
        assert!(!about_screen("How many people live in Paris?"));
    }
}
