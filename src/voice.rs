//! Dictation: record the microphone, then turn the speech into text on this machine.
//!
//! Two programs do the work, both started when you start talking:
//!
//!   pw-record   records the default microphone; a thread here collects the sound as it comes
//!   dictate.py  loads the Whisper speech model meanwhile, then waits for the sound
//!
//! When you stop, the sound goes to dictate.py and the words come back, usually in under a second.
//! Your voice is never sent over the network.
//!
//! Separately, wake.py listens all the time for "Hey Voks" (see `wake_listener()`), unless muted.

use crate::signal;
use gtk4::gio;
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread::JoinHandle;

const SCRIPT: &str = include_str!("dictate.py"); // baked into the program, so there's no extra file to install
const WAKE_SCRIPT: &str = include_str!("wake.py");
/// Shell lines both scripts start with. `$1` is the package; they leave `$offline` and `$with` for `uv run`.
/// Try what's already on disk first (fast, and works without internet); fetch only if that fails.
const FIND_WHISPER: &str = r#"with="--no-project --python 3.12 --with $1"
    uv run --offline $with python -c "import faster_whisper" 2>/dev/null </dev/null && offline=--offline
"#;
const PACKAGE: &str = "faster-whisper==1.2.1";
const MAX_SECS: &str = "600"; // the microphone is never left on longer than this, whatever goes wrong

/// A recording in progress. End it with `stop()` or `cancel()`.
pub struct Recording {
    recorder: Child,
    sound: JoinHandle<Vec<u8>>, // the thread collecting the sound; joining it gives all of it
    writer: Child,              // dictate.py
}

impl Recording {
    /// Turn the microphone on.
    pub fn start() -> Result<Recording, String> {
        // `timeout` stops the recorder by itself in the end, even if this program is gone by then.
        let mut recorder = Command::new("timeout")
            .args([MAX_SECS, "pw-record", "--rate", "16000", "--channels", "1", "--format", "s16", "--raw", "-"])
            .env_remove("LD_PRELOAD") // the layer-shell library is only for our own windows
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|problem| format!("could not start pw-record: {problem}"))?;
        let mut stream = recorder.stdout.take().ok_or("pw-record: no output")?;
        let sound = std::thread::spawn(move || {
            let mut sound = Vec::new();
            let _ = stream.read_to_end(&mut sound); // returns when the recorder stops
            sound
        });
        match start_writer() {
            Ok(writer) => Ok(Recording { recorder, sound, writer }),
            Err(problem) => {
                stop_recorder(&mut recorder); // never leave the microphone on
                Err(problem)
            }
        }
    }

    /// Tells recordings apart.
    pub fn id(&self) -> u32 {
        self.recorder.id()
    }

    /// Turn the microphone off and get the words. Slow (about a second): run it on another thread.
    pub fn stop(mut self) -> Result<String, String> {
        stop_recorder(&mut self.recorder);
        let sound = self.sound.join().map_err(|_| "the recording thread crashed")?;
        let silent = is_silent(&sound);
        // Always hand over the sound, even silence: that is what lets dictate.py finish.
        let sent = self.writer.stdin.take().ok_or("dictate.py: no stdin")?.write_all(if silent { &[] } else { &sound });
        let out = self.writer.wait_with_output().map_err(|problem| problem.to_string())?;
        if silent {
            return Err("no sound from the microphone. Is the right one set as default?".into());
        }
        if !out.status.success() || sent.is_err() {
            // Python and uv both put the actual problem on the last line.
            let errors = String::from_utf8_lossy(&out.stderr).to_string();
            return Err(errors.trim().lines().last().unwrap_or("the speech program stopped").to_string());
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// Turn the microphone off and throw the sound away.
    pub fn cancel(mut self) {
        stop_recorder(&mut self.recorder);
        drop(self.writer.stdin.take()); // no sound is coming: dictate.py ends by itself
        std::thread::spawn(move || self.writer.wait()); // collect it then, so it doesn't stay a zombie
    }
}

/// Start dictate.py. `uv` gives it the packages it needs without installing anything by hand.
fn start_writer() -> Result<Child, String> {
    let shell = format!(r#"{FIND_WHISPER} exec uv run $offline $with python -c "$2""#);
    Command::new("sh")
        .args(["-c", &shell, "sh", PACKAGE, SCRIPT])
        .env_remove("LD_PRELOAD")
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|problem| format!("could not start the speech program: {problem}"))
}

/// Start listening for "Hey Voks" in the background. Its output is one event per line (see wake.py).
/// It stops by itself when this program ends or the off switch appears.
pub fn wake_listener() -> Result<gio::Subprocess, gtk4::glib::Error> {
    let shell = format!(
        r#"{FIND_WHISPER} pw-record --rate 16000 --channels 1 --format s16 --raw - |
           uv run $offline $with python -c "$2" "$3" "$4""#
    );
    let me = std::process::id().to_string();
    let launcher = gio::SubprocessLauncher::new(gio::SubprocessFlags::STDOUT_PIPE);
    launcher.unsetenv("LD_PRELOAD");
    launcher.set_cwd(std::env::temp_dir());
    // The Waybar icon looks for the name "voks-wake": this child alone doesn't mean voks is busy.
    let words = ["sh", "-c", &shell, "voks-wake", PACKAGE, WAKE_SCRIPT, &me].map(OsStr::new);
    let off_switch = off_switch();
    launcher.spawn(&[&words[..], &[off_switch.as_os_str()]].concat())
}

/// While this file exists, nothing listens for "Hey Voks". It's kept across restarts, so off stays off.
pub fn off_switch() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state/voks-mute")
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

/// Ask the recorder to end (SIGTERM, which `timeout` passes on to pw-record) and wait until it has.
fn stop_recorder(recorder: &mut Child) {
    signal(recorder.id() as i32, 15);
    let _ = recorder.wait();
}

/// True if there's no sound at all: a muted or missing microphone, not just a quiet room.
fn is_silent(sound: &[u8]) -> bool {
    // Two bytes make one number, from -32768 to 32767; how far from 0 is how loud.
    sound.chunks_exact(2).all(|pair| i16::from_le_bytes([pair[0], pair[1]]).unsigned_abs() < 8)
}

/// Long enough to send without asking? The same rule as Claude Code's /voice: three words or more,
/// so an accidental tap doesn't send a stray word.
pub fn enough_words(text: &str) -> bool {
    text.split_whitespace().count() >= 3
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_when_it_is_called() {
        // The rules live in wake.py, with their own checks; this makes `cargo test` run them.
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/src/wake.py");
        assert!(Command::new("python3").args([script, "--check"]).status().unwrap().success());
    }

    #[test]
    fn short_text_is_not_sent() {
        assert!(enough_words("what is this"));
        assert!(!enough_words("okay then"));
        assert!(!enough_words("  "));
    }

    #[test]
    fn tells_silence_from_sound() {
        let bytes = |numbers: &[i16]| numbers.iter().flat_map(|number| number.to_le_bytes()).collect::<Vec<u8>>();
        assert!(is_silent(&[]));
        assert!(is_silent(&bytes(&[0, 1, -1, 0]))); // a muted microphone isn't always exactly 0
        assert!(!is_silent(&bytes(&[0, 40, -35, 12]))); // a quiet room
        assert!(!is_silent(&bytes(&[0, i16::MIN]))); // as loud as it gets
    }
}
