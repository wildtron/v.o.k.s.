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

/// Run a command and give what it printed, or None if it failed.
fn output_of(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).env_remove("LD_PRELOAD").output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).to_string())
}

/// Where typed words would go in the focused window. None if it's something else, like a browser.
pub fn focused_place() -> Option<Place> {
    let window: serde_json::Value = serde_json::from_str(&output_of("niri", &["msg", "-j", "focused-window"])?).ok()?;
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
