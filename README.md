# V.O.K.S.

**V**ery **O**pen **K**nowledge **S**creener. (It was called screen-ink until 2026-12-22.)

Two small Rust programs that let Claude help you on screen.

- **`voks`**: a Spotlight-style ask box. Press **Mod+/**, type any question, press Enter.
  The bar morphs into a "Thinking" pill with turning gears, then grows back with the answer.
  **Esc** closes it.
  Or say **"Hey Voks"** and just talk. The window you're in decides where your words go: a Claude Code session
  gets them typed in and sent, a terminal gets them typed (you press Enter), anywhere else it's a question for voks.
  "Hey Voks, **type** …" types into any other window; "Hey Voks, **question** …" asks voks even from a Claude session.
  "**Claude**, …" works too, in a Claude session.
  Bars move with your voice while it's recording, and your words show up as you talk. It sends when you say
  "that's all", "go ahead", "check it out" and the like, or go quiet for 15 seconds (3 after "you get it?").
  "Never mind" or "close" drops it. Tapping **Space** in the empty box also starts and ends dictation.
  `voks --mute` (or a middle-click on the Waybar icon) stops it listening for its name, and starts it again.
  **Mod+Shift+/** first lets you drag over part of a screen, like a screenshot tool. The rest stays
  dimmed while you ask, and Claude sees only that part (sharper, so it points more accurately).
- **`ink`**: draws circles, boxes, arrows and labels on top of a screen for a few seconds.
  Clicks go through to the apps underneath, except on its round coral × button next to the drawing.

```
ink --output DP-4 --secs 20 circle:2017,978,45:"Object tab" box:1995,110,2555,375:"Outliner"
```

## Build and install

```
cargo test
cargo install --path . --root ~/.local     # puts ink and voks in ~/.local/bin
```

niri starts `voks` at login and binds `Mod+/` to `voks --toggle` and `Mod+Shift+/` to
`voks --region` (needs `slurp`)
(see `~/.gitbashrc/niri/config.kdl`).

## Reading the code

Start with `src/lib.rs`, then `src/bin/ink.rs`, then `src/bin/voks.rs`.

| File | What to look at |
|---|---|
| `src/lib.rs` | `enum Shape` and `parse()`: turning text into a Rust enum, with `Result` for bad input. `struct Rect` with its `impl` block: a small type with methods. `set_color()`: what the "pen" is. The tests at the bottom (`cargo test`). `make_overlay()`: a "layer shell" window floats above all other windows. |
| `src/bin/ink.rs` | `main()`: reading arguments by hand. `draw()`: a `match` on each shape, drawing with cairo. `label_pos()`: keeping labels on screen (tested). `set_input_region`: making clicks pass through. |
| `src/bin/voks.rs` | `build()`: GTK widgets, and closures that capture clones of them (`let (window, panel) = (window.clone(), panel.clone())`). `Rc<RefCell<State>>`: shared state you can change from many closures. `spawn_blocking` + `.await`: the slow Claude call runs on another thread while the gears keep turning. `draw_gears()`: the gear math. The veil and `draw_veil()`: dimming all but the outlined region (an even-odd fill cuts the hole). |
| `src/voice.rs` | `Ears`: a running listen.py, and the few orders it understands. `#[derive(Clone, PartialEq)]` on a struct with a GTK object in it: cheap handles you can compare. |
| `src/session.rs` | Finds the Claude session or terminal in the window you're in and types there. It never types while Claude is asking a question, because that would answer it. |
| `src/listen.py` | Speech to text. `called()`: was that meant for voks? `finished()`: was that the end of the message? `Listener` follows the sound piece by piece. |

Names in the code say what things are: `pen` is cairo's drawing context (examples online call it `cr`),
`canvas` is a GTK drawing area, and a `Rect` has a `left`, `top`, `right` and `bottom`.
Every file starts with a few lines on how it works; read those first.

Things worth knowing:

- **Why `LD_PRELOAD`?** The layer-shell library has to load before Wayland's own library,
  or windows come up as normal windows. `preload_layer_shell()` restarts the program once with it loaded first.
- **Why an app id?** GTK keeps one copy of an app per login. Running `voks --toggle` again
  just sends "activate" to the running copy, which opens or closes the box.
- **The gears:** two gears mesh only if their teeth are the same size (`m`). The small gear turns
  the other way, faster by `n1 / n2`, and starts half a tooth off so its teeth fall into the big gear's gaps.
- **Regions:** `voks --region` runs `slurp`, saves the pick to `/run/user/<uid>/voks.region`,
  then pokes the running copy, which reads that file when it opens. Shapes come back in crop pixels;
  `to_screen()` scales them and shifts them by where the crop starts.
- **Conversations:** every question is a fresh `claude` run, so voks sends the conversation so far along (up to 20
  questions and answers) and a new screenshot. After 10 minutes without a question, a new conversation starts.
- **Dictation:** `pw-record` records the default microphone and Whisper (`small.en`, on the CPU) writes it down.
  `uv` fetches Whisper by itself the first time (about 460 MB with the model). It uses up to 4 cores
  while someone talks, at low priority.
- **"Hey Voks":** a small speech detector runs all the time (about 0.2% of a CPU core in a quiet room); Whisper wakes
  up only when someone talks. The name has to come first: "I think Voks can…" and "Voks is…" are about it, not to it.
  No sound is saved or sent; Claude gets only the words of a question. Takes about 550 MB of memory.
- **Tokens:** each question is one `claude --as personal -p` run with a short prompt, no tools,
  no thinking and a 960px screenshot. That's about 2,100 tokens, roughly 1¢.
