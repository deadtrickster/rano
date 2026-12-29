# Changelog

Notable changes, newest first. This is the short version: what a person upgrading
would notice. Every commit is in `git log`, and the release reviews under
`docs/review/` carry the reasoning behind the bigger ones.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the
project uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

Changes since `v0.11.0`, all of them on `master`.

### Added

- The palette is followed while the program runs, not only asked at start-up: `enter` arms DEC mode
  2031 where the `background` feature is on, and the terminal's `CSI ?997;1n` / `;2n` report arrives
  as `Event::Background`. Ghostty, kitty, contour and tmux >= 3.6 speak it, and tmux now answers a
  pane's `OSC 11;?` with the outer terminal's own background, so `background` is on inside tmux.
  The pushed report counts as an answer to this program, so `raw_input` takes it out of the stream a
  pane is handed and a flip types nothing into a shell.
- `term::Options::paste_events`: a host takes a paste as a listing of types and reads the one it
  wants off the terminal's own clipboard (kitty's OSC 5522 and mode 5522), over ssh and through
  tmux. The mode is asked about first and is on only while focused. Ghostty 1.4 and kitty 0.44.1
  speak it; behind tmux it needs `allow-passthrough` and `focus-events` on. The editor itself does
  not use it.
- OpenSCAD: a `.scad` file parses with `tree-sitter-openscad-ng` 0.7.1, and a `scad` or
  `openscad` fence in a markdown preview paints with the same grammar. Keywords, the builtin
  modules, `$fn`-style special variables, numbers, strings and comments.
- `rano::media::StlViewer`: an STL model (binary or ASCII) drawn by a software rasteriser on a
  `term::Canvas`, orbited by drag, panned by right- or shift-drag, zoomed by the wheel, with its
  bounding box in millimetres on the status line. It draws only when the view changed.
- `rano::media::video`: a video in a canvas, decoded by ffmpeg on its own thread, paced by the
  frame clock, with letim's keys. A wake descriptor lets the host's poll wake for frames. Sound
  through ffplay when asked for.
- `term::Canvas`: a pixel surface over a box of cells. Each present is one `a=T` under a fixed
  id, so a new frame replaces the old in place, on placeholders or at a screen position.
- Raw pixels are sent deflated (`o=z`): a plugin's picture and every canvas frame. A rendered
  model costs about 3% of its raw bytes, a downscaled video frame about 40%.
- `graphics::transmit` sends RGB, RGBA or PNG with a chosen placement, and `graphics::cell_reply`
  reads the cell size from `CSI 16 t` or from the `CSI 14 t` and `CSI 18 t` pair.

- A markdown preview fetches the pictures its document names. A GitHub host or a file beside
  the document needs no word; any other host is asked about once and the answer is kept per
  host in `$XDG_STATE_HOME/rano/image-hosts` (`deny` is an answer like `allow`). Nothing is
  fetched inside a frame, so a picture arrives on the tick it lands, under its own reference.
- `M-x plugin-reload` reads the loaded plugin's `.wasm` again and swaps it in only when it
  compiles and survives the load probe. A reload that fails keeps the module that was
  working, and one line says which plugin and why.
- `^Z` suspends: the terminal is handed back whole (alternate screen, mouse, paste, cursor)
  and `fg` re-enters it with a full repaint. Undo keeps `M-u`, so `C-z` is no longer its alias.
- `-` as the file argument reads the document from stdin.
- `NO_COLOR` is honoured. It is a request from the reader, so it outranks `COLORTERM`.
- The search prompt's label carries `[case]` and `[re]`, and the replace prompt says
  `Find [literal]:` when `M-R` is on: replace matches literally, and `(foo)` there is
  five characters.
- A config line that cannot be parsed is said, with its line number, instead of being
  swallowed.
- Help lists the keys the prompt line answers.
- `C-l` selects the line under the cursor and `M-/` the whole buffer, as the mark's region,
  so `C-k`, `M-6`, `M-|` and `M-r` act on it unchanged. Not `C-w`: in emacs that is
  `kill-region` and in a readline shell delete-word.
- `M-|` runs as a polled job with a 60 s deadline and Esc to stop, so a filter no
  longer blocks the UI.
- The LSP client keeps the server's stderr, in memory and in `RANO_LSP_LOG`, so a
  server that died says why instead of answering nothing. It declares completion,
  definition and hover at `initialize`, sends `didClose`, answers a server request by
  method, and matches a completion answer to the request that asked.
- A language server that stops is noticed and said, with its last stderr line, instead of
  every request after it spending its whole deadline on a silence. Nothing is asked of a
  server known to be gone, and a server rano closes itself is not reported as dead.
- Tests: the binary, spawned - the usage, a bad flag, an unreadable file, a save; and
  random edit sequences, whose first finding was a crash.
- Tests: the mouse, end to end on a pty with the SGR reports a terminal writes - a click's
  cell, a drag's region as the OSC 52 payload, three rows a wheel notch, a click in the
  bottom strip taking the keyboard, and `?1002`/`?1006` given back on exit. Verified against
  the running binary under tmux first, with `send-keys -H` writing the reports: plain `-M`
  replays the attached client's last event and answers `no mouse target` on a detached server.
- CI: `cargo deny` (RustSec advisories, the licence allow-list in `deny.toml`, duplicate
  versions, sources) and `cargo doc --no-deps` with `-D warnings`.

### Fixed

- A DCS reply from the terminal (`XTVERSION`, `DECRQSS`, `XTGETTCAP`) is swallowed like an APC
  reply instead of arriving as Alt+Shift+P and the reply's text typed.
- An escape sequence whose read ended right after its `ESC` was decoded as the Esc key, with
  the rest of it typed into the composer: a pty that hands a frozen backlog over in small reads
  is where it showed, and in a host it stopped the model's running command. A read that ends on
  that `ESC` now waits 15 ms for the rest of the sequence, and a real Esc still arrives as Esc.
- A line in a docker log that is not a json record became U+FFFD and nothing said so, so a
  corrupt byte read as the container's own output. The row now keeps the line's bytes, and the
  status line says the file's offset of the line that is not a record.
- A file whose first bad UTF-8 byte was past the first 64 KiB opened truncated: the rows decoded
  just before it were dropped with the last batch that never went out, the message named the bad
  byte's offset inside its row rather than in the file, and once the three-second flash had gone
  the document read as a whole file. Every decoded row is kept, the offset is the file's, and the
  status line goes on saying the rest is not shown.
- A replace pass that never ended. The walk now stops at the match it started at, and
  on any match it has already asked about, which also bounds the case where replacing
  `ab` with `aab` invents matches faster than it consumes them.
- Typing over a region that is a whole row's content left the cursor on a row that was
  gone, and the next `C-k` or Backspace panicked. The mark is a position, so both ends
  of a region are clamped before they are ordered.
- `sort-lines` sorted rows the selection only touched. It now sorts the rows the
  selection covers whole, and says `Nothing to sort` when that is fewer than two.
- `justify` wrapped by character count. It wraps by display columns and keeps the
  paragraph's indent.
- `^R` inserted a file with the buffer's own EOL style and encoding rather than its
  own.
- `goto` kept every digit it was typed, so `12ab` was a line number. It parses `N` and
  `N,C`, refuses a leading `+` and a zero column, and counts the column from 1 like the
  row and the status row do.
- A completion snippet's newlines are split into rows instead of one row with a `\n`
  in it.
- `LspClient::shutdown` waited up to 2 s for the server on the thread that draws. The
  request still goes out inline; the answer, the `exit` after it and the reap happen
  on a thread.
- A server claiming an absurd `Content-Length` aborted the editor with an
  out-of-memory error. The claim is refused above 64 MiB and recorded in the server's
  own log.
- A second `^T` orphaned the first command, and quitting let one outlive rano. A
  command now stops when its job goes away, in its own process group so what it
  started stops with it, and closing the terminal stops the command running under it.
- A replaced job whose command had already finished reported its output as discarded;
  it lands.
- Inserting nothing recorded an undo step.
- Panel: a refused queued prompt gives back the whole act, not the words alone; a place
  that cannot be sent is not a chip; a quick ask says why it refused.
- `docs/keys.md` still listed `C-z` as undo after it became suspend. Undo now reads `M-u`
  alone, and `C-z` is on the host's page with what it does.

### Changed

- Enter, Backspace and Delete no longer measure every row's wrap in a huge file. Only the
  rows the edit rewrote are measured, and the rows below them move: 98.7 ms down to 5.2 ms
  for a newline at 2.6M rows.
- A full rebuild of the wrap table measures a row of one-column characters without walking its
  text, and counts an accented or Cyrillic row as one column each where it used to walk the row as
  clusters. Measuring 2.6M rows: ASCII 58 to 27 ms, accented Latin 5.4 s to 138 ms, and a row with
  a wide character in it is unchanged.
- `wasmtime` 49.0.3 to 49.0.7 and `rustix` 1.1.5 to 1.1.6: thirteen RustSec
  vulnerabilities against wasmtime and one unsound advisory against rustix.
- `Role::FuncName` and `Role::Link` wear the bright blue (slot 12) rather than the dark one: the
  dark blue measured 1.2:1 on an added line's green tint and 2.2:1 on a black terminal, so a
  function name disappeared in a diff. No other role's look moved.

## [0.11.0] - 2026-11-22

### Added

- A shell strip under the text: real tabs, the vt100 crate as its parser, a scrollbar,
  page keys handed to the program on the alternate screen, and focus that comes back to
  the editor. `rano <path>` inside the strip opens the file in the rano that owns it.
- `--server` is opt-in, and rano is its own client: emacsclient's shape, `path:line:col`
  on the wire.
- `[keys]` in `config.toml`: rebind a chord, with a refusal that names the line.
- The conversation panel: a tool call is a row, a run of them folds to one line, the
  turn's state is one line above the composer, attaching replays the conversation, and a
  prompt can take the queue lane.
- The `agent` cargo feature. `cargo build --no-default-features` is the editor alone: no
  panel, no daemon, no agent panes.
- A file picker: fuzzy and glob, Tab to select, a painted pane.
- SIGHUP and SIGTERM leave a recovery file and restore the terminal.
- Pictures inside tmux over ssh, decided by asking tmux rather than guessing.

### Changed

- The frame: the panel is a full-height column, the strip runs under the text, the
  status row and both bar rows span the frame, one rule style everywhere, and the
  focused surface is marked while the others dim.
- The text sits in a centred 100-column column, and the markdown preview renders at the
  pane rather than at the capped text column.
- Bars show a whole entry or none, at every width, rather than cutting a hint mid-word.
- Every command has a chord a laptop keyboard can type.

### Fixed

- One named door for writing over a file, with its permissions contract written down.
- The text re-grids when the gutter grows, instead of landing a column off its view.

## [0.10.1] - 2026-11-03

### Fixed

- The markdown preview wraps prose to 100 columns and centres it in a wider pane, and a
  code block wider than the column gives up margin to stay on screen.

## [0.10.0] - 2026-11-03

### Added

- `rano file.pdf` is the whole command: the PDF reader ships in the binary, a page opens
  at the size of the pane, two pages side by side, and the text page is markdown rather
  than a dump.
- The plugin picture ABI: a `provider_picture` hook, an eight-byte header, and a
  provider's view that owns its keys. An STL viewer in Zig is the example.
- The manual ships in the binary and opens rendered, built from `docs/*.md` to wasm.
- Docker's `json-file` driver reads as the container's text.
- The super bit survives decoding, so `⌘C` is a chord and not a typed `c`.

### Fixed

- A save writes the file whole or not at all, refuses to write a partially read buffer
  over its file, and writes in place when the directory takes no temp file.
- `^T` polls its readers instead of blocking on them, and keeps a chunk that arrives
  while the pipe is polled.
- A markdown fence after prose or a word's punctuation is a fence.

### Changed

- The licence is Apache-2.0.
- Every comment in the tree came back to saying why. `scripts/same-code.py` proves a
  comment-only change against a base commit, which is what made that safe to do in
  passes.

## Earlier

Tags before `v0.10.0` carry no notes here. `git log --oneline v0.9.1..v0.10.0` and the
tags themselves are the record.
