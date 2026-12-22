//! Typing for you: finds out if you're in a Claude Code session or a terminal, and puts words there.
//!
//! Both run inside tmux here, and tmux can hand text straight to one pane. So the words can't end
//! up in another window, even if you switch away while talking.

use std::process::Command;
use std::time::Duration;

/// Somewhere words can be typed: a tmux pane, by its id, like "%12".
#[derive(Clone, Debug, PartialEq)]
pub enum Place {
    Claude(String),   // a Claude Code session
    Terminal(String), // a shell waiting for a command
}

/// Who a spoken message is for.
#[derive(Clone, Debug, PartialEq)]
pub enum Goal {
    Voks,         // a question or an order for voks itself
    Place(Place), // to be typed there
    Anywhere,     // to be typed into whatever has the keyboard
}

/// Who is this for? You decide with the name you call: "Hey Voks" talks to voks, "Claude" (`to_claude`)
/// to the session in front. "Hey Voks, type …" and "tell Claude …" pass words on. `near` is the session
/// or terminal in front. Gives the words without those first ones.
pub fn meant_for<'a>(words: &'a str, to_claude: bool, near: &Option<Place>) -> (Goal, &'a str) {
    if let Some(question) = after_word(words, "question") {
        return (Goal::Voks, question);
    }
    if let Some(place @ Place::Claude(_)) = near {
        if to_claude {
            return (Goal::Place(place.clone()), words);
        }
        // "Cloud" is how Claude often gets written down.
        for (verb, name) in [("tell", "claude"), ("ask", "claude"), ("tell", "cloud"), ("ask", "cloud")] {
            if let Some(rest) = after_word(words, &format!("{verb} {name}")) {
                return (Goal::Place(place.clone()), after_word(rest, "to").unwrap_or(rest));
            }
        }
    }
    match after_word(words, "type") {
        Some(rest) => (near.clone().map_or(Goal::Anywhere, Goal::Place), rest),
        None => (Goal::Voks, words),
    }
}

/// If `text` starts with `word`, gives what comes after it: "Question, why?" and "question" give "why?".
fn after_word<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    let rest = text.get(word.len()..).filter(|_| text[..word.len()].eq_ignore_ascii_case(word))?;
    let words = rest.trim_start_matches([' ', ',', ':', '.']);
    (words.len() < rest.len() && !words.is_empty()).then_some(words) // "typed it" doesn't start with "type"
}

/// Run a command and give what it printed, or None if it failed.
fn output_of(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).env_remove("LD_PRELOAD").output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).to_string())
}

/// Where typed words would go in the focused window. None if it's something else, like a browser.
pub fn focused_place() -> Option<Place> {
    let ask = |what: &str| serde_json::from_str::<serde_json::Value>(&output_of("niri", &["msg", "-j", what])?).ok();
    let mut window = ask("focused-window")?;
    if window.is_null() {
        // The chat itself has the keyboard: then it's the window you were in just before, still in front.
        let workspaces = ask("workspaces")?;
        let id = &workspaces.as_array()?.iter().find(|workspace| workspace["is_focused"] == true)?["active_window_id"];
        window = ask("windows")?.as_array()?.iter().find(|window| window["id"] == *id)?.clone();
    }
    if window["app_id"] == "tmux-work" {
        return None; // voks is a personal tool: it stays out of the work sessions
    }
    let window_pid = window["pid"].as_u64()?;
    // Each tmux client is a terminal showing one pane; ours is the one running inside that window.
    output_of("tmux", &["list-clients", "-F", "#{client_pid} #{pane_id} #{pane_current_command}"])?
        .lines()
        .filter_map(|line| {
            let mut words = line.split(' ');
            Some((words.next()?.parse::<u64>().ok()?, words.next()?.to_string(), words.next()?))
        })
        .find(|(client, ..)| runs_inside(*client, window_pid))
        .and_then(|(_, pane, command)| match command {
            "claude" => Some(Place::Claude(pane)),
            "bash" | "zsh" | "fish" | "sh" => Some(Place::Terminal(pane)),
            _ => None, // an editor or the like: there, letters can be commands
        })
}

/// Was process `pid` started by `ancestor`, directly or through others?
fn runs_inside(mut pid: u64, ancestor: u64) -> bool {
    while pid > 1 {
        if pid == ancestor {
            return true;
        }
        // /proc/<pid>/stat: "pid (name) STATE PARENT …"; the name may contain spaces, so cut after it.
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        let parent = stat.rsplit(") ").next().and_then(|rest| rest.split(' ').nth(1)?.parse().ok());
        pid = parent.unwrap_or(0);
    }
    false
}

/// Type `words` there. In a Claude session, press Enter too; in a terminal never, because
/// that would run them. Slow (half a second): run it on another thread.
pub fn type_into(place: &Place, words: &str) -> Result<(), String> {
    let pane = match place {
        Place::Claude(pane) => pane,
        Place::Terminal(pane) => {
            return output_of("tmux", &["send-keys", "-t", pane, "-l", "--", words]).map(drop).ok_or("that terminal is gone".into());
        }
    };
    let gone = "that Claude session is gone";
    let look = || output_of("tmux", &["capture-pane", "-p", "-t", pane]).ok_or(gone);
    // If Claude is asking something ("Do you want to proceed? 1. Yes"), typing would answer it.
    if prompt_text(&look()?).is_none() {
        return Err("Claude isn't at its prompt (is it asking you something?), so I didn't type this".into());
    }
    // A first "/" or "!" would be a command, not a message.
    let words = words.trim_start_matches(['/', '!', '#', '&', ' ']);
    output_of("tmux", &["send-keys", "-t", pane, "-l", "--", words]).ok_or(gone)?;
    std::thread::sleep(Duration::from_millis(500)); // give it time to show them
    // Enter only once the words are really there.
    if !prompt_text(&look()?).is_some_and(|prompt| shows(&prompt, words)) {
        return Err("I typed this for Claude but couldn't see it arrive, so I didn't press Enter".into());
    }
    output_of("tmux", &["send-keys", "-t", pane, "Enter"]).ok_or(gone)?;
    Ok(())
}

/// Type `words` into whatever has the keyboard now, like a box on a web page. Never presses Enter.
pub fn type_anywhere(words: &str) -> Result<(), String> {
    output_of("wtype", &["--", words]).map(drop).ok_or("typing failed".into())
}

/// What's in Claude Code's prompt: the text after "❯", between the last two lines drawn across the
/// screen. None if it isn't showing its prompt.
fn prompt_text(screen: &str) -> Option<String> {
    let lines: Vec<&str> = screen.lines().collect();
    let mut rules = (0..lines.len()).rev().filter(|&at| lines[at].starts_with("──"));
    let (bottom, top) = (rules.next()?, rules.next()?);
    lines[top + 1..bottom].join("\n").strip_prefix('❯').map(str::to_string)
}

/// Does the prompt end with these words? Spaces don't count, because long text is wrapped.
fn shows(prompt: &str, words: &str) -> bool {
    let squeeze = |text: &str| text.chars().filter(|letter| !letter.is_whitespace()).collect::<String>();
    // Claude Code shows a long text as "[Pasted text #1]".
    squeeze(prompt).ends_with(&squeeze(words)) || prompt.contains("[Pasted text")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_who_you_are_talking_to() {
        let (claude, shell) = (Some(Place::Claude("%1".into())), Some(Place::Terminal("%2".into())));
        // Said to Voks: it's for Voks, whatever window you're in.
        for near in [&claude, &shell, &None] {
            for words in ["what is this error?", "open Blender", "run the tests", "typed it wrong, didn't I?", "tell me a joke"] {
                assert_eq!(meant_for(words, false, near), (Goal::Voks, words));
            }
            assert_eq!(meant_for("Question, why?", false, near), (Goal::Voks, "why?"));
        }
        // …unless you say to pass it on.
        assert_eq!(meant_for("type fix the test", false, &claude), (Goal::Place(claude.clone().unwrap()), "fix the test"));
        assert_eq!(meant_for("Tell Claude to fix the test", false, &claude), (Goal::Place(claude.clone().unwrap()), "fix the test"));
        assert_eq!(meant_for("tell cloud to fix the test", false, &claude), (Goal::Place(claude.clone().unwrap()), "fix the test")); // misheard
        let feature = "when I say minimize, the Vox window should minimize."; // said on 2026-12-22, and it didn't arrive
        assert_eq!(meant_for(&format!("tell Claude {feature}"), false, &claude), (Goal::Place(claude.clone().unwrap()), feature));
        assert_eq!(meant_for("Type ls", false, &shell), (Goal::Place(shell.clone().unwrap()), "ls"));
        assert_eq!(meant_for("type hello", false, &None), (Goal::Anywhere, "hello"));
        assert_eq!(meant_for("tell Claude to fix it", false, &shell), (Goal::Voks, "tell Claude to fix it")); // no session here
        // Said to Claude: it goes to the session, word for word.
        assert_eq!(meant_for("what is this error?", true, &claude), (Goal::Place(claude.clone().unwrap()), "what is this error?"));
        assert_eq!(meant_for("question, why?", true, &claude), (Goal::Voks, "why?"));
    }

    #[test]
    fn finds_what_comes_after_a_word() {
        assert_eq!(after_word("Question, why?", "question"), Some("why?"));
        assert_eq!(after_word("type hello there", "type"), Some("hello there"));
        assert_eq!(after_word("typed it", "type"), None);
        assert_eq!(after_word("type", "type"), None);
        assert_eq!(after_word("é", "type"), None); // shorter, and not plain letters: no panic
    }

    #[test]
    fn finds_the_prompt() {
        let ready = "● Done.\n\n──────────\n❯ fix the\n  test\n──────────\n  auto mode on";
        assert_eq!(prompt_text(ready).as_deref(), Some(" fix the\n  test"));
        // Claude is asking something: no prompt, so nothing may be typed
        let asking = "──────────\n Bash command\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. No\n\n Esc to cancel";
        assert_eq!(prompt_text(asking), None);
        let asking_below_a_rule = "──────────\n❯ hello\n──────────\n Edit file\n──────────\n ❯ 1. Yes\n   2. No";
        assert_eq!(prompt_text(asking_below_a_rule), None);
        assert_eq!(prompt_text("$ ls"), None);
    }

    #[test]
    fn sees_the_words_arrive() {
        assert!(shows(" fix the\n  test", "fix the test"));
        assert!(shows(" already here fix the test", "fix the test"));
        assert!(!shows(" ", "fix the test"));
        assert!(!shows(" fix the", "fix the test"));
    }

    #[test]
    fn knows_what_runs_inside_what() {
        let me = std::process::id() as u64;
        let parent = std::os::unix::process::parent_id() as u64;
        assert!(runs_inside(me, me) && runs_inside(me, parent));
        assert!(!runs_inside(parent, me));
    }
}
