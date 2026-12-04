//! One open document's state ([`BufferState`]) and the wrap geometry it caches
//! ([`RowWrap`]).

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Instant;

use crate::buffer::{Buffer, Pos};
use crate::editor::{ActionKind, UndoStep};
use crate::exec;
use crate::lsp;
use crate::search_ctrl::SearchState;
use crate::syntax;
use crate::wrapidx::{WrapEdit, WrapPrefix};

/// Soft-wrap segment starts for a non-simple row: `(char index, display column)`
/// per segment, so callers need not recompute `seg * view_w`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RowWrap {
    /// `None` → a simple row: display col == char index, segments affine.
    pub(crate) segs: Option<Vec<(usize, usize)>>,
    pub(crate) w: usize,
}

/// Everything that belongs to one open document: text, view state, undo history
/// and its own LSP session.
pub struct BufferState {
    pub buf: Buffer,
    pub hl: syntax::Highlighter,
    pub lsp: Option<lsp::LspClient>,
    pub lsp_diags: Vec<lsp::Diagnostic>,
    /// Syntax errors from the tree-sitter parse, so a mistake is visible without a
    /// language server.
    pub syntax_diags: Vec<lsp::Diagnostic>,
    /// TODO.md markers the format cannot express, in the same shape as
    /// `syntax_diags` so the gutter and M-D work on them unchanged.
    pub todo_diags: Vec<lsp::Diagnostic>,
    /// A host's marks for this file's lines: citations, notes, suggested and applied
    /// hunks. They ride `all_diags`, so the gutter and M-D reach them unchanged.
    pub marks: Vec<crate::marks::Mark>,
    pub lsp_dirty: bool,
    pub lsp_last_send: Instant,
    /// What the next didChange owes the server: the rows that differ, or None for the whole
    /// document. Cleared by a send that went out, and by anything that rewrites rows no
    /// edit named - a load landing, a file re-read - since then nothing can describe them.
    pub lsp_span: Option<lsp::DocSpan>,
    /// Handshake in flight: the `buf.name` it was started for, so a mismatch on
    /// adoption means it went stale.
    pub lsp_starting: Option<(String, mpsc::Receiver<Result<lsp::LspClient, String>>)>,
    /// A `textDocument/definition` this buffer asked and has not been answered for. It
    /// rides the buffer rather than the editor because its own client answers it, and two
    /// clients both start their request ids at 1.
    pub(crate) def_ask: Option<crate::editor::PendingDefinition>,
    pub cursor: Pos,
    pub scroll: usize,
    pub mark: Option<Pos>,
    pub search: SearchState,
    /// Matches of the running search, row-major; None once an edit invalidates them.
    pub search_matches: Option<Vec<(Pos, usize)>>,
    /// The single async ^T job: spawn, poll, insert stdout.
    pub exec_job: Option<exec::ExecJob>,
    /// A view, not a document: every change and the save are refused; navigation
    /// and search still work.
    pub read_only: bool,
    /// The rows are a rendering, not a file's lines: no gutter, no language
    /// server, and the status line says a row rather than a line.
    pub synthetic: bool,
    /// This buffer is a folder listing (the dired) of this directory.
    pub dir: Option<PathBuf>,
    /// The file tail (`-f`) this buffer follows, with its size at open: the boundary
    /// between settled rows and rows still arriving. None is an ordinary file.
    pub(crate) tail: Option<crate::loader::Tail>,
    /// Complete rows the file has before this buffer's first row; None while the
    /// count runs, so `Ln 1` for a huge log is not guessed.
    pub(crate) lines_before: Option<u64>,
    pub(crate) line_count: Option<crate::linecount::LineCountJob>,
    /// Horizontal scroll of the text window, in display cols; always 0 with wrap on.
    pub scroll_x: usize,
    /// Soft-wrap visual-row table (M-\): `wrap_prefix.at(r)` is the visual row where
    /// buffer row `r` begins. Valid only while `wrap_key` matches (edit_gen, view_w).
    pub wrap_prefix: WrapPrefix,
    /// Per-row wrap geometry, built in the same pass and with the same freshness key
    /// as `wrap_prefix`.
    pub(crate) wrap_rows: Vec<RowWrap>,
    pub(crate) wrap_key: (u64, usize),
    /// Row count the table was built for. A change of count is carried by the edit that
    /// made it, or else forces a full rebuild.
    pub(crate) wrap_lines: usize,
    /// The rows the last edit rewrote, when the edit could name them; None rebuilds in
    /// full. A row-count change is carried by the rows after `at` moving, not by their
    /// being measured again.
    pub(crate) wrap_edit: Option<WrapEdit>,
    /// An append changed the buffer: the first `k` rows are untouched, so the table
    /// extends from `k` instead of rebuilding.
    pub(crate) wrap_extend_from: Option<usize>,
    pub(crate) edit_gen: u64,
    /// A file still arriving from disk; None once it has.
    pub(crate) load: Option<crate::loader::LoadJob>,
    /// The file is not whole here: a load in flight, pending, cancelled or failed. A
    /// save over the buffer's own path would write back only the part that arrived.
    pub(crate) partial: bool,
    /// Why the read stopped short, kept past the flash that first said it: a truncated
    /// document still reads as one after three seconds.
    pub(crate) load_error: Option<String>,
    /// A file named on the command line but not read yet: it loads when the buffer
    /// first becomes current.
    pub(crate) pending_load: Option<PathBuf>,
    /// Target row/col from `--line` or `file:line:col`, applied late: the size, wrap
    /// table and row must exist first.
    pub goto: Option<Pos>,
    /// The change a host opened this buffer to review, kept so M-P can show it again.
    pub review: Option<crate::review::Change>,
    pub(crate) undo: VecDeque<UndoStep>,
    pub(crate) redo: VecDeque<UndoStep>,
    /// What each stack holds, in bytes, so the undo budget is a memory cap and not only a step
    /// count. Moved with the stack it names: every push, pop and clear of one moves the other.
    pub(crate) undo_bytes: usize,
    pub(crate) redo_bytes: usize,
    pub(crate) pending: Option<UndoStep>,
    pub(crate) last_kind: Option<ActionKind>,
}

impl BufferState {
    /// Row `row`'s number in the file, 1-based, or None before the count.
    pub fn line_number(&self, row: usize) -> Option<u64> {
        self.lines_before.map(|before| before + row as u64 + 1)
    }

    /// Widest line number for the gutter: the true last line when the count is known,
    /// else the row count. Erring narrow is deliberate.
    pub fn line_span(&self) -> usize {
        let rows = self.buf.row_count();
        match self.lines_before {
            Some(before) => rows.saturating_add(usize::try_from(before).unwrap_or(usize::MAX)),
            None => rows,
        }
    }

    /// Last buffer row that may be styled: past it the file was still writing.
    /// usize::MAX when the boundary is unknown.
    pub fn settled_last_row(&self) -> usize {
        match self.tail.and_then(|t| t.rows_at_open) {
            Some(rows) => rows.saturating_sub(1),
            None => usize::MAX,
        }
    }

    /// Whether the styling boundary is known: a settled tail does not re-highlight
    /// when the file grows.
    pub fn tail_settled(&self) -> bool {
        self.tail.and_then(|t| t.rows_at_open).is_some()
    }

    pub(crate) fn new(buf: Buffer) -> Self {
        let mut buf = buf;
        if buf.rows_is_empty() {
            buf.push_row(Vec::new());
        }
        let binary = buf.binary;
        let bs = Self {
            buf,
            hl: syntax::Highlighter::new(),
            lsp: None,
            lsp_diags: Vec::new(),
            syntax_diags: Vec::new(),
            todo_diags: Vec::new(),
            marks: Vec::new(),
            lsp_dirty: false,
            lsp_last_send: Instant::now(),
            lsp_span: None,
            lsp_starting: None,
            def_ask: None,
            cursor: Pos { row: 0, col: 0 },
            scroll: 0,
            mark: None,
            search: SearchState {
                query: String::new(),
                current: 0,
                backwards: false,
            },
            search_matches: None,
            exec_job: None,
            // A binary is a view like a tailed file: refusing at the keystroke beats
            // refusing at the save.
            read_only: binary,
            synthetic: false,
            dir: None,
            tail: None,
            lines_before: Some(0),
            line_count: None,
            scroll_x: 0,
            wrap_prefix: WrapPrefix::default(),
            wrap_rows: Vec::new(),
            wrap_key: (0, 0),
            wrap_lines: 0,
            wrap_edit: None,
            wrap_extend_from: None,
            edit_gen: 0,
            load: None,
            partial: false,
            load_error: None,
            pending_load: None,
            goto: None,
            review: None,
            undo: VecDeque::new(),
            redo: VecDeque::new(),
            undo_bytes: 0,
            redo_bytes: 0,
            pending: None,
            last_kind: None,
        };
        // No highlight here: a large file would parse whole before the first frame;
        // the run loop highlights the viewport instead.
        bs
    }
}
