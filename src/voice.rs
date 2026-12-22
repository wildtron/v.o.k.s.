//! Voice: starts listen.py, which turns speech into text on this machine.
//!
//! Two programs run side by side: `pw-record` records the default microphone, and listen.py (with
//! the Whisper speech model) writes down what it hears. listen.py answers with one line per event,
//! like "typed what is this" (all of them are at the top of listen.py), and takes a few orders back.
//!
//! Your voice is never sent over the network.

use gtk4::gio;
use gtk4::gio::prelude::*;
use std::ffi::OsStr;
use std::path::PathBuf;

const SCRIPT: &str = include_str!("listen.py"); // baked into the program, so there's no extra file to install
// The speech program, and the math libraries it needs on an NVIDIA card (1.2 GB, downloaded once).
const PACKAGES: &str = "--with faster-whisper==1.2.1 --with nvidia-cublas-cu12==12.9.3.13 --with nvidia-cudnn-cu12==9.29.0.40";

/// What to listen for.
#[derive(Clone, Copy, PartialEq)]
pub enum Listen {
    ForName,     // wait for "Hey Voks", for as long as this program runs
    ToDictation, // take down one message, then stop
}

/// A running listen.py. Cloning gives another handle to the same one, and `==` tells them apart.
#[derive(Clone, PartialEq)]
pub struct Ears {
    process: gio::Subprocess,
}

impl Ears {
    /// Turn the microphone on. It goes off by itself when listen.py is done, or when this program ends.
    pub fn open(what: Listen) -> Result<Ears, String> {
        // `uv` gives listen.py the packages it needs without installing anything by hand. Try what's
        // already on disk first (fast, and works without internet); fetch only if that fails.
        // `3<&0` keeps our orders on number 3, because the sound takes the usual input, 0.
        let shell = r#"exec 3<&0
            pw-record --rate 16000 --channels 1 --format s16 --raw - </dev/null 3<&- | {
                with="--no-project --python 3.12 $1"
                uv run --offline $with python -c "import faster_whisper, nvidia" 2>/dev/null </dev/null 3<&- && offline=--offline
                exec nice -n 10 uv run $offline $with python -c "$2" "$3" "$4" # nice: your other programs go first
            }"#;
        // The Waybar icon looks for the name "voks-wake": waiting for the name doesn't count as busy.
        let (name, way) = match what {
            Listen::ForName => ("voks-wake", "name"),
            Listen::ToDictation => ("voks-dictate", "dictate"),
        };
        let launcher = gio::SubprocessLauncher::new(gio::SubprocessFlags::STDIN_PIPE | gio::SubprocessFlags::STDOUT_PIPE);
        launcher.unsetenv("LD_PRELOAD"); // the layer-shell library is only for our own windows
        launcher.set_cwd(std::env::temp_dir());
        let words = ["sh", "-c", shell, name, PACKAGES, SCRIPT, way].map(OsStr::new);
        let off_switch = off_switch();
        let process = launcher
            .spawn(&[&words[..], &[off_switch.as_os_str()]].concat())
            .map_err(|problem| format!("could not start listening: {problem}"))?;
        Ok(Ears { process })
    }

    /// The lines listen.py prints, to be read one at a time.
    pub fn lines(&self) -> Option<gio::DataInputStream> {
        self.process.stdout_pipe().map(|output| gio::DataInputStream::new(&output))
    }

    /// "That was the whole message": it comes back as an "ask" line.
    pub fn finish(&self) {
        self.order("finish\n");
    }

    /// Drop the message. Dictation turns the microphone off; otherwise it waits for the name again.
    pub fn forget(&self) {
        self.order("forget\n");
    }

    /// Take down a follow-up, without waiting for the name. (Only when listening for the name.)
    pub fn more(&self) {
        self.order("more\n");
    }

    /// Listen for a short answer, like "yes" or "stop": it comes back as "ask" right after it's said.
    pub fn short_answer(&self) {
        self.order("short\n");
    }

    fn order(&self, order: &str) {
        if let Some(input) = self.process.stdin_pipe() {
            // If this fails, listen.py is gone already, and there's nobody left to tell.
            let _ = input.write_all(order.as_bytes(), gio::Cancellable::NONE);
        }
    }
}

/// While this file exists, nothing listens for "Hey Voks". It's kept across restarts, so off stays off.
pub fn off_switch() -> PathBuf {
    crate::state_file("voks-mute")
}

/// Turn listening for "Hey Voks" off, or back on.
pub fn toggle_mute() -> std::io::Result<()> {
    let file = off_switch();
    if file.exists() {
        return std::fs::remove_file(file);
    }
    std::fs::create_dir_all(file.parent().unwrap_or(&file))?;
    std::fs::write(file, "")
}

/// Long enough to send on a tap of Space? The same rule as Claude Code's /voice: three words or
/// more, so an accidental tap doesn't send a stray word.
pub fn enough_words(text: &str) -> bool {
    text.split_whitespace().count() >= 3
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listening_rules() {
        // The rules live in listen.py, with their own checks; this makes `cargo test` run them.
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/src/listen.py");
        assert!(std::process::Command::new("python3").args([script, "--check"]).status().unwrap().success());
    }

    #[test]
    fn short_text_is_not_sent() {
        assert!(enough_words("what is this"));
        assert!(!enough_words("okay then"));
        assert!(!enough_words("  "));
    }
}
