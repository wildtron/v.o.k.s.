# V.O.K.S.

**V**ery **O**pen **K**nowledge **S**creener. (It was called screen-ink until 2026-12-22.)

Two small Rust programs that let Claude help you on screen.

- **`voks`**: a floating chat with Claude that you talk to or type in. Press **Mod+/** or say **"Hey Voks"**.
  It sits in the corner with the conversation so far; click any other window to go on working next to it, and
  **Esc** closes it. Say **"new Voks"** (or click +) for a new conversation; it also notices a new subject by itself.
  Tell it to **do** something ("open Blender", "scroll down", "type Bob in the name field and click OK") and it does,
  in small steps, looking at the screen in between. It asks before risky steps: say, type or click yes or no.
  Say **"stop"** to halt it.
  Or say **"Hey Voks"** and just talk. The name decides who gets your words: "Hey Voks" is for voks, "**Claude**, …"
  (surest: "Hey Claude, …") is typed and sent to the Claude Code session you're in. From a session, "Hey Voks, **tell
  Claude** …" passes it on, and so does an order that's clearly for that session ("run the tests"): Claude decides, and in
  doubt it's for voks. "Hey Voks, **type** …" types into the window you're in (in a terminal, you press Enter).
  Saying "tell Claude …" works halfway through a chat too. **"Minimize yourself"** hides the chat (the conversation stays)
  and **"close the highlighting"** removes what's drawn on screen; voks does those itself, at once and for no tokens.
  Bars move with your voice while it's recording, and your words show up as you talk. It sends after 5 quiet seconds
  (3 after "you get it?" and the like), or at once when you say "that's all" or "go ahead".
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
| `src/hands.rs` | `enum Action`: everything voks can do. `needs_ok()`: what it always asks about first. `off_limits()`: where it never acts. |
| `src/pointer.rs` | Clicking and scrolling with a "virtual pointer": a small Wayland program of its own. |
| `src/chat.rs` | `Chat`: the conversation, and which part of it Claude needs to see again. All plain logic, so it's easy to test. |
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
- **Doing things:** Claude only suggests actions from a short list; voks's own code decides. Running a command, closing a
  window, Delete, and Enter in a terminal *always* wait for your yes, and so does anything Claude calls risky (sending,
  buying, deleting…). It never clicks or types on a screen that shows a work window. Each look at the screen while
  doing something costs about 2,500 tokens.
- **Conversations:** every question is a fresh `claude` run, so voks sends the current conversation along. Claude says in
  its answer if the question was about something new; then the older part isn't sent any more. Once a conversation
  is long (about 1,000 tokens), Claude sums it up along with an answer, and the summary goes instead. You can read
  everything back in the chat; it's kept in `~/.local/state/voks-chat.jsonl`, readable only by you.
- **Dictation:** `pw-record` records the default microphone and Whisper writes it down: `large-v3-turbo` on
  the NVIDIA card (about 0.9 GB of its memory), or `small.en` on 4 CPU cores if the card is missing or full. After falling
  back it stays on the small one until voks restarts. `uv` fetches everything by itself the first time (about 3 GB).
- **"Hey Voks":** a small speech detector runs all the time (about 0.2% of a CPU core in a quiet room); Whisper wakes
  up only when someone talks. The name has to come first: "I think Voks can…" and "Voks is…" are about it, not to it.
  No sound is saved or sent; Claude gets only the words of a question.
- **Tokens:** about 1,100 for a question, or 1,800 (0.8¢) with a screenshot, which goes along only if the question sounds
  like it's about the screen. If that guess is wrong, Claude asks for it and voks sends it. Dictation costs nothing.
