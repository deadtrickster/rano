# rano's architecture

Where things live, how one pass of the loop runs, and what each module may touch. Line numbers are
`src/file.rs:LINE` against the tree this file was checked against; when one moves, the symbol
beside it is the truth and the number is a pointer.

Two doors, one model. `src/lib.rs` is the library: `editor::Editor` plus the self-contained pieces
it is built from. `src/main.rs` is one host of it - it parses arguments, owns the terminal and runs
the loop. A host such as letibot embeds the same `Editor` as a pane, so nothing the binary needs
may be missing from the library.

The layering, bottom first:

```
width · style/theme · rows/buffer/encoding   measuring, meaning, text
render (buffer → emit)                       cells and rows; a frame names no colour
term (decode · terminal · proto · links)     bytes in, bytes out
editor + its controllers                     state and actions
panel · agent · bottomterm · letibot         the surfaces around the text
main.rs                                      the host: layout, loop, socket
```

A caller asks for `Role::Failure`, not for red; the `Palette` decides the look only when a buffer is
emitted (`src/style.rs:1`). `render` has no reference to `crate::editor`, and `term` knows rows of
text and bytes and nothing about editing (`src/term/mod.rs:1`).

## Module map

The controllers are the private `impl Editor` blocks split by concern (`src/lib.rs:78`):
`ask_ctrl`, `exec_ctrl`, `lsp_ctrl`, `load_ctrl`, `search_ctrl`, `todo_ctrl`, `update_ctrl`,
`send_ctrl`. They are methods, not objects, which is why they may read `self.bs()` and nothing
below them can.

### Editor core

| Module | Owns | Must not reach into |
|---|---|---|
| `src/editor.rs` | `Editor`, the editing actions, undo, save, scroll, the highlight window, mouse | the terminal, the wire, a pty |
| `src/bufstate.rs` | `BufferState`: one document's text, view state, undo history, own LSP session | another buffer; only `Editor` holds the list |
| `src/commands.rs` | the command table, every keymap, dispatch, the foot bar | behaviour past a name and a `fn(&mut Editor)` |
| `src/keys.rs` | the order a key is answered: plugin, panel, popup, host map, prompt, maps | command implementations |
| `src/keymap.rs` | `Key`, `Keymap`, sequence lookup - data: command names, not functions | the editor |
| `src/prompt.rs` | the prompt line, history, tilde expansion, path completion | the buffer |
| `src/help.rs` | the `M-x` palette, help pages, `describe-key`, key notation | the keymaps' contents (it reads them) |
| `src/picker.rs` | the modal list overlay: buffer list, find-usages | file I/O |
| `src/ui.rs` | drawing the editor into a `render::Buffer`: `draw` `src/ui.rs:444`, `draw_in` `src/ui.rs:452`, `draw_foot` `src/ui.rs:459` | state, I/O |
| `src/config.rs` | the `key = value` file, its `[keys]` bindings, the problems it refused | the keymaps; `commands.rs` applies them |

### The document

| Module | Owns | Must not reach into |
|---|---|---|
| `src/buffer.rs` | `Buffer`: rows, name, `modified`, CRLF, encoding, the `DiskStamp` a save compares against | the editor (no reference to `crate::editor`) |
| `src/rows.rs` | the chunked row store, `CHUNK` of 1024 rows (`src/rows.rs:20`) | anything above it |
| `src/encoding.rs` | BOM / UTF-8 / windows-1252 detection and the re-encode on save | the buffer |
| `src/atomic_write.rs` | the one door for every byte rano writes: temp, fsync, rename, mode kept | a caller's error handling |
| `src/loader.rs` | the read-on-another-thread job: 64 KiB reads, 512-row batches, `ADOPT_BUDGET` (`src/loader.rs:21`), `tail_offset` | the buffer; it hands rows over |
| `src/load_ctrl.rs` | adoption, `start_named`, `start_tail`, log mode by file name | drawing |
| `src/linecount.rs` | a file's newline count without holding a row | the loader's job |
| `src/dirview.rs` | a directory listed as text (the dired half of `open-dir`) | the loader |

`RowStore` (`src/rows.rs:52`) is the file-backed, decode-on-read store the module doc describes, and
`src/rows.rs:15` says nothing constructs it yet - still true at this commit. `Buffer` uses `Rows`
(`src/rows.rs:1093`), chunked but with every row resident: what makes a huge file affordable today
is budgeted adoption and the tail, not per-row laziness.

### Rendering, measuring, syntax

`src/render/mod.rs` is the pipeline (`Line`s of `Span`s → `Buffer` → `Buffer::emit` →
`Terminal::draw`); `src/render/buffer.rs` the cell grid, `Rect`, `Cell`; `src/render/style.rs` the
roles a cell means, its attributes and hyperlink; `src/render/text.rs` `Span`, `Line`, `Text`,
`wrap`, `truncate`, `fit`; `src/render/widget.rs` the `Widget` trait, `Paragraph`, `Bordered`;
`src/render/emit.rs` a buffer as terminal rows with one transition per change (`emit`
`src/render/emit.rs:168`). `src/style.rs` is the one place a role gets a look, and its no-colour
palette is the pipe and CI case; `src/theme.rs` overrides roles from a file of `role = "look"`
lines. `src/width.rs` is every text measurement (`char_width`, clusters, soft wrap, hit-testing)
and `src/width/text.rs` walks the same tables over a `&str` that may carry escapes.
`src/highlight.rs` maps tree-sitter capture names onto the six syntax roles, one table for the
whole program. `src/syntax.rs` is the parser: `Highlighter`, `refresh_window`
(`src/syntax.rs:1613`) for a viewport, `Stream` for a document that only grows
(`src/syntax.rs:2114`), `Lang`; `src/syntax/columns.rs` colours the columnar system databases
(`fstab`, `passwd`, `hosts`) that have no grammar, and `src/syntax/linguist.rs` is the generated
name table (`scripts/linguist-table.py`, not hand-edited).

### The terminal

`src/term/terminal.rs` is raw mode, the alternate screen, the size, the row-diffing painter
(`draw_buffer` `src/term/terminal.rs:520`) and the ~100 ms input read (`Terminal::events` `src/term/terminal.rs:460`).
`src/term/decode.rs` reads bytes as events and stops at an incomplete tail; `src/term/event.rs` is
what was pressed, not what it is bound to; `src/term/features.rs` decides the eleven optional
switches once, with `RANO_TERM_FEATURES` overriding either way; `src/term/proto.rs` decides which
picture protocol the terminal speaks and what the multiplexer in front of it needs;
`src/term/graphics.rs` is the kitty placeholders and virtual placement; `src/term/picture.rs` is a
picture on the glass whichever protocol, the frame first and the bytes after; `src/term/links.rs`
is OSC 8, zero columns wide; `src/term/notify.rs` is a desktop notice — its id, its buttons, and
the answer a click comes back as. Nothing here may know the editor exists: `crate::render` builds the
rows, this writes them.

### Search, exec, LSP, plugins

| Module | Owns |
|---|---|
| `src/search.rs` | literal and regex matching over char rows: `(Pos, len)` |
| `src/search_ctrl.rs` | `SearchState`, `ReplaceState`, match navigation, the replace machine |
| `src/exec.rs` | `ExecJob`: `sh -c` in its own process group, a reader thread per pipe, `try_finish` with a 200 ms `READER_GRACE` (`src/exec.rs:171`, `src/exec.rs:12`) |
| `src/exec_ctrl.rs` | `^T` insert and `M-|` filter as undoable edits, the 60 s `FILTER_DEADLINE` (`src/exec_ctrl.rs:16`), and the blocking `run_filter` (`src/exec_ctrl.rs:319`) |
| `src/lsp.rs` | JSON-RPC 2.0 over the server's stdio, the reader thread, the server log, only the subset rano needs |
| `src/lsp_ctrl.rs` | start the server, adopt the handshake, debounce `didChange`, surface diagnostics |
| `src/plugin.rs` | the wasm ABI: hooks found by export name, fuel and memory per call, granted imports only |
| `src/builtin.rs` | the `.wasm` scripts inside the binary, unpacked into `scripts/built-in/` |

A `didChange` carries the rows an edit named, not the document. `BufferState::lsp_span`
(`src/bufstate.rs:47`) is the union of every edit since the last send that went out - widened,
never overwritten, because the send is debounced and several edits share one - and an edit that
cannot name its rows drops it, which is the whole-document send. The server's copy is never
stored: the span says which rows agree on both sides, so no second document-sized copy is kept.
`textDocumentSync` is read once at initialize, and a server that does not ask for ranges gets
the document, as it always did. A client that cannot write is asked before any text is built,
so a server that has stopped costs no rebuild.

### Previews, diffs, logs, export

| Module | Owns |
|---|---|
| `src/diffview.rs` | the view drawn over the text: `Source` (`src/diffview.rs:16`), `DiffKind` (`src/diffview.rs:1150`), the one routing decision in `rendered_kind` (`src/diffview.rs:75`) |
| `src/diff.rs` | Myers with a cap, and `Diff::degraded` for when the cap was hit |
| `src/sidediff.rs` | the two-panel diff, before left and after right |
| `src/patch.rs` | a unified diff read back in: files and hunks |
| `src/conflict.rs` | a conflicted file rebuilt ours-way and theirs-way, then diffed |
| `src/review.rs` | a change a host hands the editor to review |
| `src/marks.rs` | a host's line-addressed marks riding the diagnostic list, and the accept/reject only the editor can carry out |
| `src/image.rs` | a picture off the disk: the bytes kitty carries, the cell box, the converter's time and memory caps |
| `src/image/fetch.rs` | a picture a document names over HTTPS: the host policy, one question per host kept in the state dir, the cache outside the tree, and a poll that never holds a frame |
| `src/pdf.rs` | a PDF page, rasterized by a tool on the machine, every cap an error rather than a truncation |
| `src/export.rs` | a buffer as HTML, ANSI, a markdown fence or text; the only path that highlights without drawing |
| `src/logtail.rs` | a tailed file's bookkeeping: a sparse index and no rows; reads on the calling thread (`poll` `src/logtail.rs:79`) |
| `src/logblocks.rs` | the one block rule: a row starting with whitespace continues the block above |
| `src/logsearch.rs` | a scan of the file's bytes, `O(block)`, interruptible through an `Arc<AtomicBool>` (`scan` `src/logsearch.rs:68`) |
| `src/dockerlog.rs` | Docker's `json-file` records unwrapped into the container's own text |
| `src/markdown/mod.rs` | streaming markdown, with `parse` (`IncrementalMarkdown`: frozen blocks, the growing tail only), `render` (blocks to role-tagged rows, and `tests` for them), `view` (the frozen prefix rendered once), `wrap` (by display columns) and `line` (span helpers, the two ways back to bytes) |

`logtail` and `logsearch` have no caller inside the editor at this commit: `agent::logpane` is a
view model a host fills from `LogTail::last_rows`, and a rano tail goes through `loader.rs`'s follow
job plus `linecount`.

### The agent surface

| Module | Owns |
|---|---|
| `src/panel.rs` | one conversation, its state, the `Act`s it hands out (`take_acts` `src/panel.rs:300`), the rows it lays out |
| `src/panel_stub.rs` | the same vocabulary with `agent` off, and a refusal said by name |
| `src/conversation.rs` | the types both builds share: `Row`, `Chip`, `Markset`, `folder_for` |
| `src/letibot.rs` | rano's own tolerant client: the socket, the NDJSON frames, the reader thread; deliberately not letibot's crate (`src/letibot.rs:1`) |
| `src/ask.rs`, `src/ask_ctrl.rs` | the `M-k` presets, the target rule, the one callback an ask leaves by |
| `src/send.rs`, `src/send_ctrl.rs` | what the editor tells a host, and being told where to go (`open_at`) |
| `src/todo.rs`, `src/todo_ctrl.rs` | the TODO.md schema over byte ranges, and its mapping onto rows and columns |

`src/agent/*` is drawing and nothing else: every widget takes a view model a host fills from its own
state each frame, so none of them knows a session, a transcript item or a daemon, holds state across
a frame, or names a colour (`src/agent/mod.rs:1`).

| Widget | What it draws |
|---|---|
| `keys` | the one table of keys rano and letibot both promise; the only agent module built without the feature (`src/agent/mod.rs:47`), because the global map binds from it (`src/commands.rs:1121`) |
| `panel`, `pane`, `tree_list`, `picker` | the conversation column; a list in place of it; the one tree list four panes share; sessions and a setting's values |
| `composer`, `hint_bar`, `header`, `fit` | the box the person types in; the keys that work now; the session, model, context row; who gives way on a short screen |
| `card`, `tool_row`, `decision`, `outcome`, `diffbody`, `blocks` | a call's card and its settled row; how a call was gated and how it ended; output that reads as a diff; the conversation's own rows |
| `asks`, `notes`, `screens`, `status`, `help`, `loading` | typed asks; the disclosures; the frame's one-line sentences and empty screens; the counters; the help screen; the waits that have a size |
| `todos`, `subagents`, `jobs`, `monitors`, `queue`, `quit`, `turn_status`, `logpane`, `text` | the session's plan; its children; its background jobs; what it watches; the merge queue; the quit card; the turn's row; a log's tail; the shared text rules |

### Host and platform

| Module | Owns | Must not reach into |
|---|---|---|
| `src/main.rs` | arguments, the terminal, the loop, `layout` (`src/main.rs:1029`), `draw_frame` (`src/main.rs:1109`), the panel's socket (`pump` `src/main.rs:791`), the host key map (`host_map` `src/main.rs:1277`) | the conversation and the buffer: they are the editor's |
| `src/host.rs` | `tick`, `next_wakeup`, and `key`, the routing the binary and an embedder agree on (`src/host.rs:150`) | policy; it is the door, not the decision |
| `src/bottomterm.rs` | a tab as a pty plus a `vt100::Parser`, drained on a 256 KiB `FEED_BUDGET` per tick (`src/bottomterm.rs:16`), and the FIFO a shell's `rano` writes | the plugin ABI; this is native code by design |
| `src/server.rs` | the opt-in `--server` socket and its client; the wire is `path:line:col` | the editor; a `Request` comes back on a channel |
| `src/update.rs`, `src/update_ctrl.rs` | the version check and the install behind a prompt; the controller is the poller pair | the network from anywhere else |
| `src/ed_tests.rs`, `src/bench.rs`, `src/timing.rs` | keys in and screen out, the reproducible numbers, the timing rules | all three are `#[cfg(test)]` |

## The event loop, drawn

One pass of `run`'s loop (`loop` at `src/main.rs:490`), in order:

```
 ┌─────────────────────────────────────────────────────────────────────────┐
 │ 1  terminal.size(); resize the frame, dirty                 main.rs:489-498
 │ 2  pump: outbox, marks, frames in, acts out                main.rs:503  (791)
 │ 3  layout(w, h, ed, panel_width) → editor/border/panel/bottom/foot
 │                                                            main.rs:504  (1029)
 │ 4  sync_bottom_size: every pty gets the drawn rectangle    main.rs:505  (1096)
 │ 5  ed.set_area(…); ed.text_h = rows - chrome - strip       main.rs:506-513
 │ 6  ed.tick(now): the pollers, the refreshes, the scroll     host.rs:20
 │ 7  the --server requests, as any other event               main.rs:520
 │ 8  the clipboard out (OSC 52) if one was queued            main.rs:573
 │ 9  if dirty: picture, draw_frame, draw_buffer, title, ack   main.rs:576-604
 │ 10 SIGHUP/SIGTERM: recovery writes, stop jobs, restore     main.rs:605-621
 │ 11 ed.wants_quit() → break                                 main.rs:622
 │ 12 poll_inputs: the tty fd + every pty master, ms = next_wakeup
 │            the one blocking call in the pass               main.rs:630  (710)
 │ 13 events → host::key · paste_text · mouse · Background    main.rs:638-674
 └─────────────────────────── back to 1 ───────────────────────────────────┘
```

Input comes from `Terminal::events()` (`src/term/terminal.rs:460`), which reads what is available
for at most about 100 ms, and waits `ESC_WAIT` (`src/term/terminal.rs:129-132`) once when a read
ends on the ESC of an escape sequence - a pty handing a frozen backlog over in small reads
otherwise delivers that ESC as the Esc key and the report behind it as typed text. A pty that
woke the poll dirties the frame without a key and the pass restarts at the top rather than paying
that read (`src/main.rs:632-637`): polling only the tty left a shell's echo waiting for the idle
timeout.

What is polled is `Editor::tick` (`src/host.rs:20`), in this order: `load_poll`, the gutter's column
count, `line_count_poll`, `diag_flush`, `tick_status`, `panel.tick_turn`, `lsp_poll`, `lsp_flush`,
`completion_retry_poll`, `exec_poll`, `update_poll`, `image_fetch_poll`, `bottom.feed`, the open FIFO,
`start_pending_load`, the path and prompt hints, the diff and info views, `panel_watch_folder`, the
text height, the prefix card, then `apply_startup_pos`, `adjust_scroll`, `adjust_scroll_x` and
`ensure_highlight`. Every one is a `try_recv` or a non-blocking read.

The wakeup deadline is `Editor::next_wakeup` (`src/host.rs:127`) and nothing else shortens it: zero
while the loader is saturated, 8 ms while a file arrives or is counted (`src/host.rs:15`), 200 ms
idle (`src/host.rs:11`), clamped to a pending prefix card's due moment plus one millisecond
(`src/host.rs:138-143`). `poll_inputs` applies it with `libc::poll` over the tty's raw fd plus
`ed.bottom.master_fds()` (`src/main.rs:716-722`).

Drawing happens once per pass and only when something dirtied it. The picture bytes go out first,
because a placeholder row is only filled from a terminal that already holds the image
(`src/main.rs:579`), then `draw_frame` (`src/main.rs:584`) fills the `render::Buffer`, then
`Terminal::draw_buffer` emits it under the palette and writes only the changed rows
(`src/main.rs:585`). The panel's read mark is acked after the rows are on the glass, never on
receipt (`src/main.rs:598-603`).

The same block names the tab: `Editor::tab_title` (`src/editor.rs:3359`) is the buffer on screen -
the file's basename, the folder's own name for a folder, `untitled` for a scratch buffer - and
`set_title` writes it only when that text changed, because an OSC 2 per frame is an escape sequence
per frame and some terminals redraw the tab bar for one.

The panel's socket is serviced at step 2, before the layout, because a frame may have changed the
session and an act may have opened or closed a socket. `pump` (`src/main.rs:791`) drains the outbox
the `on_ask` and `on_send` callbacks write, lands the mark outcomes and mark sets on the buffers
that hold those files, reads frames with `Client::try_frame()` into `Panel::apply`
(`src/main.rs:827-832`), and turns `Panel::take_acts()` into wire calls: connect, start a daemon,
attach, new session, prompt, prompt in the queue lane, interrupt (`src/main.rs:835-890`).

## One keystroke, down and back

1. `Terminal::events()` yields `Event::Key` (`src/main.rs:640`) and the host calls `rano::host::key`
   (`src/host.rs:150`), which gives the focused bottom terminal first refusal (`bottom_key`
   `src/keys.rs:201`) and otherwise calls `Editor::handle_key` (`src/keys.rs:104`).
2. `handle_key` refreshes the soft-wrap table, asks a plugin `on_key` when the buffer is one a
   provider drew (`src/keys.rs:110`), then the panel's map, the completion popup, a host's chord
   even over a prompt, the prompt's own line, and finally `dispatch_key` (`src/keys.rs:115-190`).
3. `dispatch_key` (`src/commands.rs:1532`) appends the chord to `Editor::pending.keys` and looks the
   sequence up in `active_keymaps()` (`src/commands.rs:1473`): a host's maps over the mode's map
   over the global one. A `Command` runs (`run_command` `src/commands.rs:1754`, which calls
   `(c.run)(self)`), a `Prefix` waits for its next key, and an unbound printable character is
   typed - only when the innermost editor map is `global` (`src/commands.rs:1576-1586`).
4. Typing: `insert_char` (`src/editor.rs:2512`) refuses a read-only view, takes the marked span,
   `begin_action(Insert, ...)` (`src/editor.rs:1278`) snapshots the pre-edit rows into
   `BufferState::pending`, the selection goes, `Buffer::insert_char` (`src/buffer.rs:374`) writes
   through `Rows`, the cursor moves, and `finish_step` (`src/editor.rs:1307`) records the post-edit
   rows, coalesces a run of typing into one step, and pushes onto `BufferState::undo`.
5. `edit_invalidate_row` (`src/editor.rs:1165`) bumps `edit_gen`, marks the wrap table, the
   highlight and the diagnostics dirty, flags the LSP document, and cancels a load still arriving so
   it cannot land underneath.
6. The loop marks the frame dirty; the next pass runs `tick` (scroll, then the viewport's highlight
   only - `ensure_highlight` `src/editor.rs:1111` over `Highlighter::refresh_window`), then
   `draw_frame` → `ui::draw_in` (`src/ui.rs:452`) lays the viewport out as `Line`s into the cell
   buffer, and `Terminal::draw_buffer` writes the rows that changed. The keystroke itself never
   writes to the terminal.

| Type | Owns |
|---|---|
| `Editor` (`src/editor.rs:194`) | the buffers and which is current, the keymaps, the prompt, palette, picker and diff view, focus, the plugins, the bottom terminal, the panel, the config, the chrome, the viewport |
| `BufferState` (`src/bufstate.rs:28`) | one document: `Buffer`, its `Highlighter`, its LSP client and diagnostics, cursor, scroll, mark, wrap tables, its load and count jobs, its `exec_job`, its undo and redo |
| `Buffer` (`src/buffer.rs:34`) | the rows (`Rows`), the file name, `modified`, CRLF, encoding, binary, the disk stamp |
| `UndoStep` (`src/editor.rs:71`) | one action: pre-edit rows, post-edit rows, both cursors, the row count when it began |

## The threads

The main loop is the only thread that touches an `Editor`, a `BufferState` or a `Buffer`. Workers
hold their own file, socket or pipe and hand values back over `std::sync::mpsc`; the shared mutable
state is the `Arc<Mutex<…>>` a worker and the client that spawned it share.

| Thread | Spawned by | Touches | Hands back |
|---|---|---|---|
| main | the process | everything, including every draw | - |
| loader reader | `LoadJob::open` (`src/loader.rs:122`) | its own `File` | rows, encoding, `Done`; `Arc<AtomicBool>` cancel; adopted at `ADOPT_BUDGET` per poll (`src/load_ctrl.rs:193`) |
| line counter | `LineCountJob::spawn` (`src/linecount.rs:51`) | its own `File` | a count, polled by `line_count_poll` |
| exec stdin writer | `spawn_sh` (`src/exec.rs:83`) | the child's stdin | nothing |
| exec pipe readers, two per job | `spawn_reader` (`src/exec.rs:153`) | stdout, stderr | byte chunks, drained by `try_finish`, which waits out `READER_GRACE` |
| exec reaper | `impl Drop for ExecJob` (`src/exec.rs:240`) | `kill_group`, `waitpid` | nothing |
| LSP reader | `spawn_reader` (`src/lsp.rs:907`) | the server's stdout | notifications on a channel drained by `lsp_poll`; synchronous answers through `Arc<Mutex<HashMap<u64, Sender<Value>>>>` (`src/lsp.rs:88`) |
| LSP stderr pump | `spawn_stderr` (`src/lsp.rs:551`) | the server's stderr | `Arc<Mutex<ServerLog>>` |
| LSP handshake | `LspClient::spawn_async` (`src/lsp.rs:1141`) | the new client | `Result<LspClient, String>`, adopted by `lsp_ctrl` |
| LSP shutdown reaper | `LspClient::shutdown` (`src/lsp.rs:1515`) | `exit`, `kill`, `wait` | nothing |
| letibot reader | `Client::on` (`src/letibot.rs:710`), named `rano-letibot` | the daemon socket | `Frame`s drained by `try_frame` (`src/letibot.rs:926`) in `pump` |
| server accept loop | `Server::start` (`src/server.rs:83`) | the unix socket | `Request`s applied at `src/main.rs:522` |
| update check | `UpdateCheck::start` (`src/update_ctrl.rs:22`) | one HTTPS request | one value, polled by `update_poll` |
| send_command writer | `command_sender` (`src/send_ctrl.rs:133`) | a child's stdin, then `wait` | nothing |
| pty reaper | `impl Drop for Tab` (`src/bottomterm.rs:332`) | `waitpid`, after SIGHUP then SIGKILL | nothing |

Three things look like threads and are not. The bottom terminal has no reader thread: the masters
are non-blocking, the host puts their fds in the poll set, and `BottomTerm::feed`
(`src/bottomterm.rs:591`) drains them in `tick` so `yes` cannot freeze the frame. `LogTail::poll`
(`src/logtail.rs:79`) and `logsearch::scan` (`src/logsearch.rs:68`) read on the calling thread. And
`exec_ctrl::run_filter` (`src/exec_ctrl.rs:319`) blocks on purpose: it is gofmt-before-save with a
5 s bound (`FORMAT_TIMEOUT` `src/editor.rs:5013`), not a keystroke path.

## Cargo features

`default = ["agent"]` (`Cargo.toml:95`): the letibot surface - the agent widgets, the daemon client,
the conversation panel. With `cargo build --no-default-features` the editor alone remains.

- `panel` is `src/panel_stub.rs` instead of `src/panel.rs` (`src/lib.rs:44`). The vocabulary stays -
  `Act`, `Chip`, `Row`, `PanelState` come from `conversation` either way - and every method is
  inert: `open` stays false, `take_acts` is empty, no socket is opened.
- Every `src/agent` widget is cfg'd out except `agent::keys` (`src/agent/mod.rs:47`), the key table
  both programs bind from.
- `main.rs` lays out and draws no panel column (`src/main.rs:1046`, `src/main.rs:1157`).
- `M-i` and the panel's own commands flash "this build has no letibot panel" rather than opening an
  empty column (`src/panel_stub.rs:121`), and `C-]` still trades the keyboard between the text and
  the terminal, which is not the panel's to take away (`src/panel_stub.rs:131`).
- `letibot.rs`, `conversation.rs`, `marks.rs`, `ask.rs` and `send.rs` still compile: the wire and
  the types are not the pane. The parts that are - `Row::Tool`, the streaming markdown in `Reply` -
  are cfg'd (`src/conversation.rs:8`).
- The proof is `cargo test --no-default-features --test agentless` (`tests/agentless.rs:1`).

## Where do I start

Add a command. (1) `src/commands.rs`: a `cmd(name, title, group, doc, run)` row in `commands()`
(`src/commands.rs:98`), pointing at a method on the controller that owns the concern. (2) Bind it in
`Keymaps::standard()` (`src/commands.rs:1106`): a group that is not `Group::global()`
(`src/commands.rs:60`) must be bound in some map or `every_mode_command_has_a_key_in_its_mode`
(`src/commands.rs:2043`) fails, and no group means "reachable by `M-x` only". (3) Optional: the name
in `BAR` (`src/commands.rs:1411`) for the foot bar, and a line in `docs/keys.md`.

Add a key binding: the same map in `Keymaps::standard()`, or the mode's own map (`Keymaps`
`src/commands.rs:1044`; `by_name_mut` `src/commands.rs:1083` names the map an operator's `[keys]`
line lands in, applied by `apply_key_config` `src/commands.rs:1684`). A chord that must mean the
same thing in letibot belongs in `src/agent/keys.rs`.

Add a preview type: `Source` (`src/diffview.rs:16`) and `DiffKind` (`src/diffview.rs:1150`), the
routing in `rendered_kind` (`src/diffview.rs:75`), the rows in `render` (`src/diffview.rs:167`), a
mode map wired into `editor_keymaps` (`src/commands.rs:1481`), and `refresh_diff_view`
(`src/diffview.rs:1052`) if it must re-render on a width or a change.

Add a plugin hook: a name the host recognises by prefix - `on_*` is text in and text out,
`provider_*` also gets the viewport - a wrapper in `src/plugin.rs` beside `on_open`
(`src/plugin.rs:323-324`) or `provider_open` (`src/plugin.rs:418`), the call where the editor asks
(`src/load_ctrl.rs:18` on open, `src/keys.rs:75` on a key), an entry in the capability list
(`src/plugin.rs:43`) only if it needs an import, and a section in `docs/plugins.md`.

One trap before you touch docs. `docs/*.md` is the in-editor manual, not just files:
`the_manual_is_the_docs` (`src/ed_tests.rs:2278`) compares the concatenation of every `docs/*.md`,
built by `docs_manual` (`src/ed_tests.rs:2359`, non-recursive, sorted), with
`examples/plugin-manual/plugin.wasm` and asserts it starts with `# Configuration`. A new
`docs/*.md` means adding it to `examples/plugin-manual/src/lib.rs`'s `DOCS` list and rebuilding
that wasm, or the test goes red.
`docs/review/` is a subdirectory and is not matched - which is why this file sits at the root.
