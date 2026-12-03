# rano TODO

Open work only. Done items are removed; git history keeps them. Gates: `cargo test`,
`cargo clippy --all-targets -- -D warnings`, `cargo fmt --all -- --check`.

Conventions: editor tests use `test_ed`/`press`/`lines` (`src/ed_tests.rs:44`). In
`handle_prompt_key`, alt and ctrl arms come before the modifier-blind `Char`/`Left` arms,
otherwise `M-b`, `M-f` and the rest type letters.

## From the 0.10.0 review

Evidence and the reasoning are in [the review record](docs/review/2026-11-03-release-0.10.md).

- One overlay state for keys, dispatch, drawing and the cursor, instead of eight independent
  `Option`s whose priority is encoded in `src/keys.rs`, `src/commands.rs` and `src/ui.rs`.
- Split `write_file` into the bytes to write (formatted and hooked on a clone) and the state after
  success; replace `quit_after_save`/`close_after_save` with one enum.
- Scope plugin `read_dir` to the opened file's tree (`src/plugin.rs:471`).

## Editing correctness

- Replace uses the literal `Buffer::find_next` (`src/search_ctrl.rs:177`) and `find_all`
  (`src/search_ctrl.rs:243`, `:311`) and ignores the `M-C`/`M-R` toggles that search honours
  through `search::Matcher` (`src/search_ctrl.rs:79`). Decided earlier: replace stays literal, and
  the replace prompt now says `Find [literal]:` when `M-R` is on. Undecided: driving replace from
  `Matcher`.

## LSP

- `didChange` sends the whole document (`src/lsp.rs:839`). Send ranges when the server allows.

### Completion junk on the repo path

Typing `text.` in `src/prompt.rs` inside the rano checkout makes rust-analyzer return the
path-fallback list (`self::`, `crate::`, locals). A copy of the repo at another path returns
`str` members. Server-side and path-dependent. The retry and junk-parking (`src/editor.rs:1634`)
only work around it.

- Diff the initialize/didOpen streams of a failing and a working run (`RANO_LSP_RAW`): `rootUri`,
  `workspaceFolders`, capabilities.
- Capture RA's logs with `RUST_LOG=info` once stderr is kept (above).
- Copy the repo to a sibling and to an unrelated dir: does the junk follow the parent or the path?
- Suspects: flycheck contention on `target/`, inotify exhaustion, VFS root discovery above home.
- After the root cause, retune or drop the retry.

## UX

- Mouse support is not verified live (`tmux send-keys -M`).

## Features

- LSP go-to-symbol, rename, format file or region (gofmt-on-save is the only formatter).
- Undo history browser, undo count in the status line.
- Session restore (`~/.local/state/rano/session.json`, `--no-session`).
- Folding headings in `TODO.md`. Heading motion (`src/todo_ctrl.rs:285`) was chosen instead,
  because `wrap_prefix`, `visual_pos`, `adjust_scroll`, the gutter and mouse-to-row assume every
  row is visible. Middle option: collapse a section to its heading and direct children.

## Previews (`M-p`)

- No decoder in the binary for machines with no converter on PATH (`image::CONVERTERS`).
  `Source::Picture` and `sync_image` take one unchanged.
- No key for a larger picture. The box is capped by `image_box` (`src/term/graphics.rs:22`)
  and 30 rows in `image_cells`. Undecided.
- Animated pictures show their first frame (`{in}[0]`, `src/image.rs:100`).

## Log mode

- Log search has no caller in the editor (the `logsearch` module, `src/lib.rs:109`).
  `logsearch::scan` needs keys (`^W` from a tail searches backward) and a jump that decodes only
  the screenful it lands on.
- `LogTail`/`LogPane` have no caller in rano (the `logtail` module, `src/lib.rs:112`). The tail
  pane belongs to the host.

## Large files

Principle: size does not limit editability. No size threshold, no read-only or "too big" mode.
Piece table dropped: the chunked store gives O(1) lookup and flat edits.

- Stage B: swap `Buffer::lines` from `Rows` to the file-backed `RowStore`. `src/buffer.rs:39` is
  still eager `lines: Rows`. A 193 MB file sits at ~977 MiB resident against ~121 MiB lazy.
  Decided: the loader becomes a byte-range indexer. `LoadMsg::Rows(Vec<Vec<char>>)`
  (`src/loader.rs:197`, `:348`, `:505`) becomes `LoadMsg::Ranges(Vec<(u64, u64)>)`, fed to
  `RowStore::begin`/`ingest` (`src/rows.rs:132`, `:149`). Rejected: `RowStore::open` from
  `from_file` (O(bytes) scan, dead screen on 2 GB).
- The swap lands in one commit with the loader rewrite: ~53 `self.lines` uses in `buffer.rs`,
  ~58 `row()`/`row_opt()` reads needing `ensure`, 8 `buf.rows()` iterations, 3 `row_mut()`.
  Decided: prepare-then-read (`ensure(a, b)` then borrow), not `RefCell`. O(document) callers
  (`rows_range`, `rows_vec`, `sort_rows_keyed`, export, search, undo capture) call
  `materialize_all()` first.
- Invalid UTF-8 past the sniffed 64 KiB: the loader stops at that row and says so
  (`LoadMsg::Failed`, `decode_row` naming the byte's offset in the file), the rows before it are
  kept, and the status line goes on saying the rest is not shown. `RowStore::read_row`
  (`src/rows.rs`) is the same case for stage B and has no caller yet: when the swap lands, its
  error must reach that same report rather than a blank row.
- `indent_unit`, called by `detect_indent` (`src/config.rs:112`), walked every row on
  Enter/Tab/Backspace, ~13 ms at 2.6M rows, and blocked the swap. Done in stage A: every chunk of
  `Rows` (`src/rows.rs`) carries an `IndentSummary`, so the answer is a fold over the chunks and an
  edit re-summarises only the chunk it landed in. The swap has to carry that summary into
  `RowStore`, or the cost comes back with it.
- Wrap measuring for narrow rows. The row arrives as `&[char]`, so its character count was always
  `len()` and the arithmetic `ceil(len / view_w)` was already what an ASCII row got; what cost the
  table a cluster walk was any non-ASCII character in it. Done: `width::is_simple_prefix`
  (`src/width.rs:115`) scans for "any byte at or above 0x80, any tab" four operations a character
  and asks `is_one_column` only about the non-ASCII ones, so an accented or Cyrillic row stores no
  segments either, and a wide row still walks its clusters. The row's "narrow/wide from lead
  bytes" is not a thing UTF-8 can settle: a 2-byte lead byte is a combining mark as readily as a
  letter (`0xCC` against `0xC3`), and `is_wide_cp` takes a codepoint.
- Undo stores whole rows: `UndoStep.before/after: Vec<Vec<char>>` (`src/editor.rs:71-77`), filled by
  `begin_action` (`:1338`) and `current_after` (`:1418`). About 31 ms of a 33.5 ms keystroke on a
  20.9 MB single row. Store `(row, char_range, text)` deltas. `coalesce_kind` tests "both steps
  touched one row". Add a property test first: N random edits, undo all, byte-identical.
- The wrap prefix (`src/bufstate.rs:78`) was re-summed from the edited row down on every edit in
  `ensure_wrap_prefix` (`src/editor.rs:727`), on every keystroke. Done: `WrapPrefix`
  (`src/wrapidx.rs`) is a Fenwick tree over the per-row segment counts, so one edited row is a point
  update, and the total, the sum at a row and the row a visual row falls in are O(log rows). The
  full rebuild is still O(rows), and turning wrap off drops the table, because nothing keeps it
  current while wrap is off. Reconciled the row's "1.7 ms at 2.6M rows" with `bench::wrap_table_cost`:
  15.1 ms from the middle of the file, where the loop actually ran from.
- Windowed highlight edges are approximate: a construct opening above the window is coloured as
  if it opened inside it (`src/syntax.rs:1438`). Margins 200 rows / 4,000 cols
  (`src/editor.rs:989`). Undecided: accept with a status note, widen backwards until the first row
  parses without `ERROR`, or seed from a real parse once every mutation goes through `Buffer`.
- LSP didChange rebuilds text from chars via `Buffer::text` (`src/buffer.rs:270`), ~24 ms at
  30 MB: `src/lsp_ctrl.rs:24`, and the same send before a request at `src/editor.rs:1499`,
  `:1706` and `src/picker.rs:121`. Open: what the server holds is not what the file holds, so a
  correct minimal diff needs the last-sent text kept as a second document-sized copy - which
  cuts against the principle above. `Buffer::pristine_bytes` answers the parse, not this.
- `Buffer::pristine_bytes` (`src/buffer.rs:313`) refuses an edit, CRLF, a non-UTF-8 encoding and a
  docker log the loader unwrapped, but `modified` is the only in-buffer edit signal and two sites
  leave it false while the rows differ from the file: a plugin's `on_open` transform
  (`src/editor.rs:4233`, `set_rows` with `disk` still set, and
  `opening_a_file_runs_the_open_hook` (`ed_tests.rs:1717`) rewrites text through a wat hook) and
  the quit prompt's `n` (`src/editor.rs:4365`, `answer_save` clears the flag without reverting the
  rows). Both want one `Buffer` bool - the rows are a reading of the file, not its bytes.
  `DiskStamp` is `(mtime, len)` (`src/buffer.rs:11`), so a same-length rewrite inside the mtime
  granularity is undetectable, as it is in `changed_on_disk`
  (`src/editor.rs:3351`).

After the swap:

- Eviction is built (`RowStore::set_budget`, `src/rows.rs:458`). Derive the budget from
  `text_h` plus margin and measure worst-case frame time with a tiny cache.
- Windowed search: `Matcher::find_all` takes `&[Vec<char>]` (`src/search.rs:33`). Rewrite as a
  chunked byte scan that finds matches across chunk boundaries. Differential-test against the
  current one.
- Incremental index: first chunk on open, extend on scroll, `[N% indexed]` in the status line.
- A file changed under a lazy buffer: compare size and mtime, reindex on mismatch.
- Tests: `search_finds_a_match_spanning_a_chunk_boundary`,
  `scrolling_back_and_forth_does_not_regrow_the_cache`, `the_index_extends_without_rereading`,
  `an_edit_is_the_same_cost_at_any_size`.
- Open question: `RowStore` holds 40 B/row of index plus 40 B/row of wrap geometry, ~7 GB for a
  2 GiB file of 22-byte lines. Paying only for what is visible needs a sparse block index (one
  entry per 256 KiB), visible-row wrap geometry and an edit overlay. Not designed.
- The unexplained ~54 B/row is measured, and it is more than that: `rano FILE` holds 104 B/row over
  the file's own characters at 22-char lines. The wrap table is 40 of them (a `usize` prefix plus
  one 32-byte `RowWrap`, no per-row side allocation), 32 is the row's `Vec<char>` slot plus its
  malloc header, and 32 is padding - `Chars::size_hint` counts BYTES, so `from_text`
  (`src/buffer.rs:94`) collects a 22-character ASCII line into capacity 28. `fs::read`, the editor
  and the windowed highlight cost about nothing per row. Method: `bench::resident_bytes_per_row`
  (`src/bench.rs`), one child per cell, slope of VmRSS against row count at constant characters.
  Undecided: rows sized by `chars().count()` (gives 32 B/row back, costs a pass over each line,
  and 124 `chars().collect()` sites) and shrinking the table above.

## Streaming parse engine (`syntax::Stream`)

- `Stream::push` (`src/syntax.rs:1725`) is O(document) per push on markdown, so a stream is
  O(N²): tree-sitter does not reuse a token while markdown's external scanner is active. Parse
  only the growing tail via `set_included_ranges` and splice, or settle closed blocks out of the
  input. `per_push_cost_stays_flat` (`src/syntax.rs:3491`, ignored) fails until then.
- `Stream::spans` (`src/syntax.rs:1826`) walks the whole text per call. Use
  `QueryCursor::set_byte_range` over changed rows, widened to overlapping nodes, when an editor or
  a long fence needs it.
- `` ` ```console ` `` in a paragraph gets a few cells in the literal colour (the inline grammar is
  looser than CommonMark). Decided: leave it.
- `Lang::from_token("console")` returns `None` on purpose (`src/syntax.rs:3578`). It changes only
  if letibot rules `console` is shell.

## Plugins

Engine is wasmtime (decided). No file watching or mtime polling (decided).

- `M-x plugin-reload` (`src/commands.rs` has no plugin command): read, compile, probe, then swap.
  On failure keep the old module and say so once.
- Bus service, config `bus = true`: name `dev.rano.Editor`, object `/dev/rano/Editor`, interface
  `dev.rano.Plugin1`, methods `Reload()`, `Status()`, `Open(path)`, shipped as a builtin script.
  Measure `zbus` against a Unix socket with the same three messages first.

## Agent UI (`src/agent/tree_list.rs`)

- `monitors.rs`, `queue.rs` and `config.rs` keep their own renderers because the list has no
  sections or blank lines. If wanted, add a section field and a "detail only while picked" field.

## Todo sync (host side, not rano)

- Wire status mapping: `Declined` has no wire state, `InProgress` has no file state, and a
  markdown line records no author. Decide drop, widen the enum, or refuse. Where the shared
  file's hash at copy time lives is undecided.
- `content -> item` addressing: `Item::text` keeps a leading space and the `~3d #tag @name` tail,
  and duplicate titles are ambiguous. Pinned by `tests/todo_writeback.rs`.
