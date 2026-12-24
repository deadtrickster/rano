//! A minimal LSP client: JSON-RPC 2.0 over the server process's stdio. A reader thread
//! parses the byte stream and routes responses to per-request channels and notifications
//! to a channel the editor drains each tick. Only the subset rano needs is implemented.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{Value, json};

use crate::syntax::Lang;

/// A single diagnostic reported by the server (0-based positions).
#[derive(Clone, Debug, PartialEq)]
pub struct Diagnostic {
    pub line: usize,
    pub col: usize,
    /// End of the range (exclusive), in UTF-16 units on `line`.
    pub end_col: usize,
    pub message: String,
    /// 1 = error, 2 = warning, 3 = info, 4 = hint.
    pub severity: u64,
}

/// One completion choice from `textDocument/completion`. `insert` is the text to place
/// in the buffer, snippet placeholders stripped; `kind` is the CompletionItemKind (0 =
/// unknown), used for the popup's type tag.
#[derive(Clone, Debug)]
pub struct CompletionItem {
    pub label: String,
    pub kind: u64,
    pub insert: String,
    /// Server-defined ranking key (sortText): the popup sorts by it, the
    /// server's JSON order is not its ranked order.
    pub sort: String,
    /// Text the server matched against (filterText): usually the label, but
    /// can differ (e.g. `self::` items).
    pub filter: String,
}

/// What the client sent and will not wait for. A response with no pending waiter is one
/// of these or a late answer to a timed-out synchronous request, and the three are told
/// apart only by what was recorded here when the request went out.
#[derive(Clone, Copy, PartialEq)]
enum AsyncReply {
    Completion,
    Definition,
}

/// Events the reader thread delivers to the editor.
pub enum LspEvent {
    Diagnostics {
        uri: String,
        diags: Vec<Diagnostic>,
    },
    /// The result of a `textDocument/completion` request, with the id that request was
    /// sent under: two can be in flight and the second may answer first.
    Completion {
        id: u64,
        items: Vec<CompletionItem>,
    },
    /// A `window/showMessage`: the server's word for the operator, flashed in the editor.
    /// Its `window/logMessage` sibling goes to `ServerLog` instead of to an event.
    ShowMessage(String),
    /// A request the server sent us (a method, an id and its params): the client must
    /// answer it. The answer is by method - see [`server_response`].
    ServerRequest {
        id: u64,
        method: String,
        params: Value,
    },
    /// The reader's stream ended: the server stopped. Sent once, and never for a server
    /// this client is itself taking down. The text is the message for the operator.
    ServerGone(String),
}

pub struct LspClient {
    /// `None` once `shutdown` has handed the process to the thread that reaps it, which
    /// is also what makes a second shutdown call do nothing.
    child: Option<Child>,
    stdin: Box<dyn Write + Send>,
    next_id: u64,
    pending: Arc<Mutex<HashMap<u64, mpsc::Sender<Value>>>>,
    /// Which fire-and-forget request each in-flight id belongs to, so the reader can tell
    /// a completion answer from a definition answer from a late reply to a request the
    /// editor has already dropped: all three arrive with no waiter on them.
    async_ids: Arc<Mutex<HashMap<u64, AsyncReply>>>,
    /// Definition answers, on a channel of their own. The editor drains every buffer's
    /// queue on every tick, because a jump is judged the moment it arrives rather than the
    /// moment that buffer is looked at again; sharing `rx` would drain a background
    /// buffer's diagnostics and completion answers with it.
    def_rx: mpsc::Receiver<(u64, Option<DefLocation>)>,
    rx: mpsc::Receiver<LspEvent>,
    /// The server's own words and whether it is still there, shared with the reader.
    state: Arc<ServerState>,
    root_uri: String,
    pub doc_uri: Option<String>,
    pub doc_path: Option<PathBuf>,
    doc_version: i32,
    /// Where the server's copy of the document ends: the end of the last
    /// text sent (didOpen, then each didChange). See `did_change_params`.
    sent_end: (u64, u64),
    /// What the server said it takes in a didChange, read once at initialize: the whole
    /// document until it says otherwise. See [`sync_kind`].
    sync: SyncKind,
    initialized: bool,
    pub lang: Lang,
}

/// What a server takes in a didChange: `textDocumentSync.change` narrowed to the two
/// things rano can send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncKind {
    /// The whole document in one range edit, whatever was edited.
    Full,
    /// One range covering just the rows that changed.
    Incremental,
}

/// What a `didChange` attempt came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// Written: the server's copy is the document as of this change.
    Sent,
    /// Nothing went out, because there is no server to take it or the one there is has
    /// gone. What was owed is still owed, and the caller keeps its flag and its span.
    NotSent,
    /// The rows do not fit the copy the server holds. The caller sends the whole document,
    /// which fits anything.
    NoRoom,
}

impl Change {
    /// Whether the server has the document now.
    pub fn went(self) -> bool {
        self == Change::Sent
    }
}

/// The rows of the document that differ from the copy a server holds: rows `[0, lo)` and
/// the last `tail` rows say the same thing on both sides, so only the rows between them
/// have to be sent.
///
/// A didChange is throttled, so several edits share one send: this is the union of them,
/// widened edit by edit. It is not "the last edit" - one field holding that would send one
/// edit and leave the server missing the others, which is the wrap table's old bug.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DocSpan {
    lo: usize,
    tail: usize,
}

impl DocSpan {
    /// Nothing differs: a document just sent, or the text a didOpen carried.
    pub fn synced(rows: usize) -> Self {
        Self {
            lo: rows,
            tail: rows,
        }
    }

    /// First row that differs.
    pub fn lo(&self) -> usize {
        self.lo
    }

    /// Rows at the end that do not differ.
    pub fn tail(&self) -> usize {
        self.tail
    }

    /// No row differs, in a document of `rows` rows.
    pub fn is_synced(&self, rows: usize) -> bool {
        self.lo >= rows && self.tail >= rows
    }

    /// The rows to send, in a document of `rows`: everything the two copies disagree on.
    ///
    /// `last_row_empty` is the document's last row being the blank one a trailing newline
    /// leaves: then its text stops one line BEFORE its row count says, because that row has
    /// no newline after it. A range that starts at the row count there would stand past the
    /// end of the document, so it starts one row up instead - a row that agrees, sent again,
    /// which is what deletes the copy's extra tail.
    pub fn mid(&self, rows: usize, last_row_empty: bool) -> (usize, usize) {
        let lo = self.lo.min(rows);
        let hi = rows.saturating_sub(self.tail).max(lo);
        if lo == hi && lo == rows && last_row_empty && lo > 0 {
            return (lo - 1, hi);
        }
        (lo, hi)
    }

    /// Widen over an edit that rewrote `old` rows at `at` into `new` rows, the document
    /// holding `rows` now. This is a `WrapEdit`'s claim, which the wrap table takes as given
    /// while it can: one naming a row the document does not have is refused here, and the
    /// caller sends the whole document rather than a range built on it.
    ///
    /// The rows come out empty when an edit consumed every row from `at` on - a last row
    /// dropped does exactly that: `lo` lands on the row count, and the send is rows of the
    /// server's copy deleted rather than rows of the document sent.
    pub fn edit(&mut self, at: usize, old: usize, new: usize, rows: usize) -> bool {
        if at > rows {
            return false;
        }
        let before = (rows + old).saturating_sub(new);
        // Rows above the edit stay where they were; rows below it move but say what they
        // said, and only those that were already past the edit can stay at the end.
        self.lo = self.lo.min(at);
        self.tail = self.tail.min(before.saturating_sub(at.saturating_add(old)));
        // A caller that named rows the document does not have is the only way past this,
        // and the send it would produce lands past the end of the server's copy.
        debug_assert!(
            self.lo <= rows && self.tail <= rows,
            "{self:?} of {rows} rows"
        );
        true
    }
}

/// Resolve an LSP server binary: `PATH`, then the tool-manager directories a process does
/// not inherit (`~/.local/bin`, `~/.cargo/bin`, mise's shims, `~/go/bin`), else the bare
/// name — which is how a caller tells "found" from "not found" without an `Option`.
pub(crate) fn find_bin(name: &str) -> String {
    for dir in search_dirs(std::env::var_os("PATH"), std::env::var_os("HOME")) {
        let cand = dir.join(name);
        if cand.is_file() {
            return cand.to_string_lossy().into_owned();
        }
    }
    name.to_string()
}

/// Where a server is looked for, in order: `PATH` first, then the tool managers'
/// directories. `HOME` is a parameter so the list can be tested without the environment.
fn search_dirs(path: Option<std::ffi::OsString>, home: Option<std::ffi::OsString>) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = path
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    if let Some(home) = home {
        let home = PathBuf::from(home);
        for sub in [
            ".local/bin",
            ".cargo/bin",
            // mise shims: `mise activate` puts them on an interactive shell's
            // PATH only — a process that does not inherit that shell sees none
            // of the tools installed through it.
            ".local/share/mise/shims",
            // `go install golang.org/x/tools/gopls@latest` and its kind.
            "go/bin",
        ] {
            let cand = home.join(sub);
            if cand.is_dir() && !dirs.contains(&cand) {
                dirs.push(cand);
            }
        }
    }
    dirs
}

/// The server command for `lang`, or `None` when rano knows of none: those buffers run
/// highlighting-only, with no spawn attempt and no error flash.
pub(crate) fn command_for(lang: Lang) -> Option<(String, Vec<String>)> {
    let (name, args): (&str, &[&str]) = match lang {
        // The rustup `rust-analyzer` speaks LSP over stdio by default (no
        // --stdio flag; that's the standalone binary).
        Lang::Rust => ("rust-analyzer", &[]),
        Lang::Go => ("gopls", &[]),
        // v5.x CLI: `bash-language-server start` listens on stdin/stdout.
        Lang::Bash => ("bash-language-server", &["start"]),
        Lang::Python => ("pylsp", &[]),
        Lang::C => ("clangd", &[]),
        Lang::Cpp => ("clangd", &[]),
        Lang::Json => ("vscode-json-language-server", &["--stdio"]),
        // cl-lsp is the closest thing to a standard Common Lisp server; when
        // absent the spawn fails and the buffer runs without LSP.
        Lang::CommonLisp => ("cl-lsp", &[]),
        Lang::JavaScript | Lang::TypeScript | Lang::Tsx => {
            ("typescript-language-server", &["--stdio"])
        }
        Lang::Markdown => ("marksman", &[]),
        Lang::Toml => ("taplo", &[]),
        Lang::Yaml => ("yaml-language-server", &["--stdio"]),
        Lang::Html => ("vscode-html-language-server", &["--stdio"]),
        Lang::Css => ("vscode-css-language-server", &["--stdio"]),
        Lang::Lua => ("lua-language-server", &[]),
        Lang::Ruby => ("ruby-lsp", &[]),
        Lang::Php => ("intelephense", &["--stdio"]),
        Lang::Java => ("jdtls", &[]),
        Lang::Sql => ("sqls", &[]),
        Lang::Clojure => ("clojure-lsp", &[]),
        // No standard server worth spawning: make, dockerfiles, ini configs,
        // diffs and the lisps all run without LSP.
        Lang::Make
        | Lang::Dockerfile
        | Lang::Ini
        | Lang::Columns(_)
        | Lang::Diff
        | Lang::Elisp
        | Lang::Scheme
        | Lang::MarkdownInline
        | Lang::Aql
        | Lang::CSharp
        | Lang::Swift
        | Lang::Scala
        | Lang::PowerShell
        | Lang::Elixir
        | Lang::Kotlin
        | Lang::Haskell
        | Lang::Hcl
        | Lang::Nix
        | Lang::Solidity
        | Lang::Zig
        | Lang::R
        | Lang::Dart
        | Lang::Ocaml
        | Lang::Objc
        | Lang::Protobuf
        | Lang::Xml
        | Lang::Cmake
        | Lang::Regex
        | Lang::Julia
        | Lang::Erlang
        | Lang::Graphql
        | Lang::OpenScad => {
            return None;
        }
    };
    Some((find_bin(name), args.iter().map(|s| s.to_string()).collect()))
}

fn language_id(lang: Lang) -> &'static str {
    match lang {
        Lang::Rust => "rust",
        Lang::Go => "go",
        Lang::Bash => "shellscript",
        Lang::Python => "python",
        Lang::C => "c",
        Lang::Cpp => "cpp",
        Lang::Json => "json",
        Lang::CommonLisp => "lisp",
        Lang::JavaScript => "javascript",
        Lang::TypeScript => "typescript",
        Lang::Tsx => "typescriptreact",
        Lang::Markdown => "markdown",
        Lang::MarkdownInline => "markdown",
        Lang::Toml => "toml",
        Lang::Yaml => "yaml",
        Lang::Html => "html",
        Lang::Css => "css",
        Lang::Lua => "lua",
        Lang::Ruby => "ruby",
        Lang::Php => "php",
        Lang::Java => "java",
        Lang::Make => "make",
        Lang::Dockerfile => "dockerfile",
        Lang::Ini => "ini",
        // Never spawned: `command_for` returns `None` for these, so the id is only
        // here to keep the match total.
        Lang::Columns(f) => f.name(),
        Lang::Diff => "diff",
        Lang::Elisp => "elisp",
        Lang::Scheme => "scheme",
        Lang::Sql => "sql",
        Lang::Clojure => "clojure",
        // Never spawned: no AQL, Kotlin, Haskell, HCL, Nix or Solidity server is
        // spawned; the ids keep the match total.
        Lang::Aql => "aql",
        // Never spawned: no server for these languages; the ids keep the match total.
        Lang::CSharp => "csharp",
        Lang::Swift => "swift",
        Lang::Scala => "scala",
        Lang::PowerShell => "powershell",
        Lang::Elixir => "elixir",
        Lang::Kotlin => "kotlin",
        Lang::Haskell => "haskell",
        Lang::Hcl => "hcl",
        Lang::Nix => "nix",
        Lang::Solidity => "solidity",
        // Never spawned: no server in the table for these; the ids keep the match total.
        Lang::Zig => "zig",
        Lang::R => "r",
        Lang::Dart => "dart",
        Lang::Ocaml => "ocaml",
        Lang::Objc => "objective-c",
        Lang::Protobuf => "protobuf",
        Lang::Xml => "xml",
        Lang::Cmake => "cmake",
        Lang::Regex => "regex",
        Lang::Julia => "julia",
        Lang::Erlang => "erlang",
        Lang::Graphql => "graphql",
        // Never spawned: there is no OpenSCAD language server; the id keeps the match total.
        Lang::OpenScad => "openscad",
    }
}

/// Walk up from `start` looking for a directory containing `marker`; fall
/// back to `start` itself when none is found.
pub fn find_project_root(start: &Path, marker: &str) -> PathBuf {
    let mut dir = start.to_path_buf();
    loop {
        if dir.join(marker).exists() {
            return dir;
        }
        if !dir.pop() {
            return start.to_path_buf();
        }
    }
}

/// A `file://` URI names an absolute path, so a relative one is made absolute first —
/// without that the server is told about no file and answers every request with nothing.
pub(crate) fn path_to_uri(path: &Path) -> String {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let s = abs.to_string_lossy();
    if cfg!(windows) {
        format!("file:///{}", s.replace('\\', "/"))
    } else {
        format!("file://{}", s)
    }
}

/// The raw message log, when `RANO_LSP_RAW` names a file: every LSP message appended
/// there as one JSON object per line, prefixed with direction. The handle is opened on
/// the first message and kept for the process.
struct RawLog {
    path: PathBuf,
    file: Option<std::fs::File>,
}

static RAW_LOG: OnceLock<Mutex<Option<RawLog>>> = OnceLock::new();

fn raw_log(dir: &str, value: &Value) {
    let slot = RAW_LOG.get_or_init(|| match std::env::var("RANO_LSP_RAW") {
        Ok(p) => Mutex::new(Some(RawLog {
            path: PathBuf::from(p),
            file: None,
        })),
        Err(_) => Mutex::new(None),
    });
    if let Ok(mut g) = slot.lock()
        && let Some(log) = g.as_mut()
    {
        raw_log_line(log, dir, value);
    }
}

/// Append one line, opening the file on the first call. Each line is flushed, so a crash
/// loses nothing the log had already been told; a failed open is retried with the next
/// message rather than closing the log for the session.
fn raw_log_line(log: &mut RawLog, dir: &str, value: &Value) {
    if log.file.is_none() {
        log.file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log.path)
            .ok();
    }
    let Some(f) = log.file.as_mut() else {
        return;
    };
    let _ = writeln!(f, "[{dir}] {value}");
    let _ = f.flush();
}

/// How many lines of a server's stderr are kept in memory.
const STDERR_TAIL_LINES: usize = 200;
/// How long one kept line may be: one panic backtrace is megabytes on a single line, and
/// it must not be the whole buffer.
const STDERR_LINE_CHARS: usize = 500;

/// The last few lines of a server's stderr, oldest dropped first. Pure - no env, no file -
/// because the message shown when a server dies reads it, and so does its test.
struct StderrTail {
    lines: VecDeque<String>,
    cap: usize,
}

impl StderrTail {
    fn new(cap: usize) -> Self {
        StderrTail {
            lines: VecDeque::with_capacity(cap),
            cap,
        }
    }

    /// One line in, the oldest out when the tail is already full.
    fn push(&mut self, line: &str) {
        if self.cap == 0 {
            return;
        }
        if self.lines.len() == self.cap {
            self.lines.pop_front();
        }
        self.lines
            .push_back(line.chars().take(STDERR_LINE_CHARS).collect());
    }

    fn last(&self) -> Option<&str> {
        self.lines.back().map(String::as_str)
    }

    /// The whole tail, oldest first. Only a test reads past the last line.
    #[cfg(test)]
    fn lines(&self) -> &VecDeque<String> {
        &self.lines
    }
}

/// Where a server's own words go: the bounded tail, for the message shown when it dies,
/// and the file `RANO_LSP_LOG` names when that is set. One per client, opened once at
/// spawn, and shared by whatever reads the server.
struct ServerLog {
    tail: StderrTail,
    file: Option<std::fs::File>,
}

impl ServerLog {
    fn new() -> Self {
        ServerLog {
            tail: StderrTail::new(STDERR_TAIL_LINES),
            file: std::env::var_os("RANO_LSP_LOG").and_then(|p| {
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(p)
                    .ok()
            }),
        }
    }

    /// One line from the server - its stderr, or a `window/logMessage` - to the tail and
    /// to the file.
    fn record(&mut self, line: &str) {
        self.tail.push(line);
        if let Some(f) = self.file.as_mut() {
            let _ = writeln!(f, "{line}");
            let _ = f.flush();
        }
    }
}

/// Pump the server's stderr into the log. It has to be read whatever becomes of it: a
/// server that fills a pipe nobody drains blocks on its next write, which is a worse
/// silence than the one this replaces.
fn spawn_stderr(stderr: ChildStderr, state: Arc<ServerState>) {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            if let Ok(mut l) = state.log.lock() {
                l.record(line.trim_end());
            }
        }
        // The reader waits on this before describing a death: the pipe closes with the
        // same process, and the message is for the last line, not the one before it.
        state.stderr_done.store(true, Ordering::Release);
    });
}

/// What the client and its reader thread share about the server's condition: its own words
/// and what to call it, whether it is gone, and whether we are the ones taking it down.
struct ServerState {
    log: Arc<Mutex<ServerLog>>,
    /// What to call the server in a message about it: the binary's own name.
    name: String,
    /// The message for a server that stopped, recorded once by the reader. Read before a
    /// request, so one to a dead server fails at once instead of spending the deadline.
    dead: Mutex<Option<String>>,
    /// Set before the process is taken down: the EOF the reader then sees is our doing,
    /// and reporting it as a crash would blame the server for the operator's own quit.
    closing: AtomicBool,
    /// The stderr pump is over, so the last line the server said has been recorded.
    stderr_done: AtomicBool,
}

impl ServerState {
    fn new(name: String) -> Self {
        ServerState {
            log: Arc::new(Mutex::new(ServerLog::new())),
            name,
            dead: Mutex::new(None),
            closing: AtomicBool::new(false),
            stderr_done: AtomicBool::new(false),
        }
    }

    /// The recorded death message, if the server is known to have stopped.
    fn gone(&self) -> Option<String> {
        self.dead.lock().ok().and_then(|d| d.clone())
    }

    /// The last line the server said, trimmed: its stderr or its own log message.
    fn last_word(&self) -> Option<String> {
        self.log
            .lock()
            .ok()
            .and_then(|l| l.tail.last().map(|s| s.trim().to_string()))
            .filter(|s| !s.is_empty())
    }
}

/// What to call a server in a message about it: the binary's own name, not the path it was
/// found at.
fn server_name(bin: &str) -> String {
    Path::new(bin)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| bin.to_string())
}

/// What the operator is told when the server stops: what it was, and the last thing it
/// said. "Stopped" rather than "exited" because the reader cannot tell an exit from a
/// stream it gave up on, and both leave every request unanswerable.
fn death_message(state: &ServerState) -> String {
    match state.last_word() {
        Some(line) => format!("LSP: {} stopped (last stderr: {line})", state.name),
        None => format!("LSP: {} stopped with nothing on stderr", state.name),
    }
}

fn write_message(w: &mut dyn Write, value: &Value) -> std::io::Result<()> {
    raw_log("->", value);
    let bytes = serde_json::to_vec(value)?;
    write!(w, "Content-Length: {}\r\n\r\n", bytes.len())?;
    w.write_all(&bytes)?;
    w.flush()
}

/// The largest message a server may claim. `Content-Length` is the server's word for how
/// much to allocate, and one absurd number is an out-of-memory abort rather than a refused
/// message. The biggest answer a real server sends - a completion list, a diagnostics sweep
/// of a whole crate - is a few megabytes.
const MAX_MESSAGE_BYTES: usize = 64 * 1024 * 1024;

/// One framed message. `None` means the stream is over or cannot be trusted, and the
/// reader's loop treats both the same way: the server is done. `log` carries the reason
/// when the reason is the server's own framing, which is the one case where silence and a
/// broken server look identical from here.
fn read_message(r: &mut dyn BufRead, log: &Arc<Mutex<ServerLog>>) -> Option<Value> {
    let mut content_length: Option<usize> = None;
    loop {
        let mut line = String::new();
        r.read_line(&mut line).ok()?;
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some(v) = line.strip_prefix("Content-Length:") {
            content_length = v.trim().parse().ok();
        }
    }
    let len = content_length?;
    if len > MAX_MESSAGE_BYTES {
        if let Ok(mut l) = log.lock() {
            l.record(&format!(
                "server claimed a {len}-byte message, over the {} MiB rano will read: giving up on it",
                MAX_MESSAGE_BYTES / (1024 * 1024)
            ));
        }
        return None;
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).ok()?;
    let v = serde_json::from_slice(&buf).ok()?;
    raw_log("<-", &v);
    Some(v)
}

fn parse_diagnostics(v: &Value) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    if let Some(arr) = v.as_array() {
        for d in arr {
            let range = &d["range"];
            let line = range["start"]["line"].as_u64().unwrap_or(0) as usize;
            let col = range["start"]["character"].as_u64().unwrap_or(0) as usize;
            let end_col = range["end"]["character"].as_u64().unwrap_or(0) as usize;
            let message = d["message"].as_str().unwrap_or("").to_string();
            let severity = d["severity"].as_u64().unwrap_or(1);
            out.push(Diagnostic {
                line,
                col,
                end_col,
                message,
                severity,
            });
        }
    }
    out
}

pub fn utf16_col(line: &[char], col_chars: usize) -> usize {
    line.iter().take(col_chars).map(|c| c.len_utf16()).sum()
}

/// Inverse of `utf16_col`: a UTF-16 code-unit column back to a char column,
/// clamped to the line length.
pub fn utf16_to_char(line: &[char], col_utf16: usize) -> usize {
    let mut u = 0usize;
    for (i, c) in line.iter().enumerate() {
        if u >= col_utf16 {
            return i;
        }
        u += c.len_utf16();
    }
    line.len()
}

/// One `textDocument/definition` target: a document URI plus the 0-based
/// line and UTF-16 column of the definition's start.
#[derive(Debug, Clone, PartialEq)]
pub struct DefLocation {
    pub uri: String,
    pub line: u64,
    pub character: u64,
}

/// Parse a definition response: a Location, a Location array, a
/// LocationLink array, or null. Returns the first target.
fn parse_definition(v: &Value) -> Option<DefLocation> {
    parse_locations(v).into_iter().next()
}

/// Every target in a Location / Location[] / LocationLink[] / null result, in the
/// server's order; definition takes the first, references all of them.
fn parse_locations(v: &Value) -> Vec<DefLocation> {
    let candidates: Vec<&Value> = match v {
        Value::Null => return Vec::new(),
        Value::Array(a) => a.iter().collect(),
        one => vec![one],
    };
    let mut out = Vec::with_capacity(candidates.len());
    for loc in candidates {
        if let Some(uri) = loc.get("uri").and_then(Value::as_str) {
            let s = &loc["range"]["start"];
            out.push(DefLocation {
                uri: uri.to_string(),
                line: s["line"].as_u64().unwrap_or(0),
                character: s["character"].as_u64().unwrap_or(0),
            });
        } else if let Some(uri) = loc.get("targetUri").and_then(Value::as_str) {
            let mut s = &loc["targetSelectionRange"]["start"];
            if s.is_null() {
                s = &loc["targetRange"]["start"];
            }
            out.push(DefLocation {
                uri: uri.to_string(),
                line: s["line"].as_u64().unwrap_or(0),
                character: s["character"].as_u64().unwrap_or(0),
            });
        }
    }
    out
}

/// Inverse of `path_to_uri`, which does not percent-encode: a `file://` URI
/// is just the path with the scheme stripped.
pub fn uri_to_path(uri: &str) -> PathBuf {
    let rest = uri.strip_prefix("file://").unwrap_or(uri);
    let rest = if cfg!(windows) {
        rest.strip_prefix('/').unwrap_or(rest)
    } else {
        rest
    };
    PathBuf::from(rest)
}

/// Flatten an LSP snippet to plain text: `${n:body}` keeps the body, bare
/// `$n` placeholders vanish, and `\}` / `\$` unescape.
fn strip_snippet(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        match c {
            '\\' => match it.next() {
                Some(e @ ('}' | '$')) => out.push(e),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            },
            '$' => {
                let rest: String = it.clone().collect();
                if let Some(rest) = rest.strip_prefix('{') {
                    if let Some(end) = rest.find('}') {
                        if let Some((_, inner)) = rest[..end].split_once(':') {
                            out.push_str(inner);
                        }
                        // consume '{' + body + '}'
                        for _ in 0..end + 2 {
                            it.next();
                        }
                    } else {
                        out.push('$');
                    }
                } else if rest.starts_with(|ch: char| ch.is_ascii_digit()) {
                    while it.clone().next().is_some_and(|ch| ch.is_ascii_digit()) {
                        it.next();
                    }
                } else {
                    out.push('$');
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// Parse the `result` of a completion request: null, an item array, or a
/// CompletionList with `items`. `insert` prefers textEdit.newText, then insertText,
/// then the label; snippets are flattened.
fn parse_completion(v: &Value) -> Vec<CompletionItem> {
    let arr = match v {
        Value::Null => return Vec::new(),
        Value::Array(a) => a.clone(),
        _ => v["items"].as_array().cloned().unwrap_or_default(),
    };
    let mut out = Vec::with_capacity(arr.len());
    for it in arr {
        let label = it["label"].as_str().unwrap_or("").to_string();
        if label.is_empty() {
            continue;
        }
        let insert = it["textEdit"]["newText"]
            .as_str()
            .or_else(|| it["insertText"].as_str())
            .unwrap_or(&label)
            .to_string();
        let insert = if it["insertTextFormat"].as_u64() == Some(2) {
            strip_snippet(&insert)
        } else {
            insert
        };
        out.push(CompletionItem {
            filter: it["filterText"].as_str().unwrap_or(&label).to_string(),
            sort: it["sortText"].as_str().unwrap_or(&label).to_string(),
            label,
            kind: it["kind"].as_u64().unwrap_or(0),
            insert,
        });
    }
    out
}

/// The answer to a request the server sent us, by method. A bare `null` is not enough for
/// the ones rust-analyzer, gopls and bash-language-server ask while setting up: a null
/// `workspace/configuration` reads as "no settings" and a null `registerCapability` as a
/// registration that failed, so each gets the shape the spec defines and everything else
/// keeps the `null` that already worked.
fn server_response(method: &str, params: &Value, folders: &Value) -> Value {
    match method {
        "client/registerCapability" | "client/unregisterCapability" => json!([]),
        // One result per requested item, in order: a single `null` answers none of them.
        "workspace/configuration" => {
            let n = params["items"].as_array().map_or(0, |a| a.len());
            Value::Array((0..n).map(|_| Value::Null).collect())
        }
        "workspace/workspaceFolders" => folders.clone(),
        _ => Value::Null,
    }
}

/// What a notification from the server means to us. Everything else - progress reports,
/// and the methods of a server speaking some dialect we do not - needs nothing.
#[derive(Debug)]
enum ServerNote {
    Diagnostics {
        uri: String,
        diags: Vec<Diagnostic>,
    },
    /// `window/showMessage`: for the operator.
    Show(String),
    /// `window/logMessage`: for the log, next to the server's stderr.
    Log(String),
}

fn server_notification(method: &str, params: &Value) -> Option<ServerNote> {
    let message = || params["message"].as_str().unwrap_or("").to_string();
    match method {
        "textDocument/publishDiagnostics" => Some(ServerNote::Diagnostics {
            uri: params["uri"].as_str().unwrap_or("").to_string(),
            diags: parse_diagnostics(&params["diagnostics"]),
        }),
        "window/showMessage" => Some(ServerNote::Show(message())),
        "window/logMessage" => Some(ServerNote::Log(message())),
        _ => None,
    }
}

/// How long the reader gives the stderr pump to see the EOF it just saw: the two pipes
/// close with the same process, and a message that misses the last line misses the why.
const STDERR_GRACE: Duration = Duration::from_millis(250);
const STDERR_GRACE_STEP: Duration = Duration::from_millis(5);

fn spawn_reader(
    stdout: ChildStdout,
    pending: Arc<Mutex<HashMap<u64, mpsc::Sender<Value>>>>,
    async_ids: Arc<Mutex<HashMap<u64, AsyncReply>>>,
    state: Arc<ServerState>,
    tx: mpsc::Sender<LspEvent>,
    def_tx: mpsc::Sender<(u64, Option<DefLocation>)>,
) {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        while let Some(v) = read_message(&mut reader, &state.log) {
            let method = v.get("method").and_then(|m| m.as_str());
            let id = v.get("id").and_then(|i| i.as_u64());
            match (method, id) {
                // A request from the server (has both a method and an id).
                (Some(m), Some(i)) => {
                    let _ = tx.send(LspEvent::ServerRequest {
                        id: i,
                        method: m.to_string(),
                        params: v.get("params").cloned().unwrap_or(Value::Null),
                    });
                }
                // A notification from the server (method, no id).
                (Some(m), None) => match server_notification(m, &v["params"]) {
                    Some(ServerNote::Diagnostics { uri, diags }) => {
                        let _ = tx.send(LspEvent::Diagnostics { uri, diags });
                    }
                    Some(ServerNote::Show(text)) => {
                        let _ = tx.send(LspEvent::ShowMessage(text));
                    }
                    // The server's own words, in the same place as its stderr.
                    Some(ServerNote::Log(text)) => {
                        if let Ok(mut l) = state.log.lock() {
                            l.record(&text);
                        }
                    }
                    None => {}
                },
                // A response to one of our requests: with a pending waiter it is
                // synchronous (handshake, shutdown); everything else was sent
                // fire-and-forget and is filed by what was recorded when it went out.
                (None, Some(i)) => {
                    let waiter = pending.lock().ok().and_then(|m| m.get(&i).cloned());
                    if let Some(tx) = waiter {
                        let _ = tx.send(v.get("result").cloned().unwrap_or(Value::Null));
                        continue;
                    }
                    // The answer carries the id its request went out under, and the editor
                    // matches it to that request, not to whichever answer arrives next:
                    // two can be in flight and the second may answer first.
                    match async_ids.lock().ok().and_then(|mut m| m.remove(&i)) {
                        Some(AsyncReply::Completion) => {
                            let items = v.get("result").map(parse_completion).unwrap_or_default();
                            let _ = tx.send(LspEvent::Completion { id: i, items });
                        }
                        Some(AsyncReply::Definition) => {
                            // `None` here is the server's own "no definition", which is an
                            // answer; a request with no answer is the editor's deadline.
                            let loc = v.get("result").and_then(parse_definition);
                            let _ = def_tx.send((i, loc));
                        }
                        // Anything else is a late answer to a request the editor replaced
                        // or gave up on. Nobody is waiting, and a jump nobody asked for is
                        // worse than silence.
                        None => {}
                    }
                }
                (None, None) => {}
            }
        }
        // The stream is over: the server stopped, and nothing will answer now. Said once,
        // and not at all when the shutdown path is what closed the pipe - a user who quit
        // did not lose a server.
        if state.closing.load(Ordering::Acquire) {
            return;
        }
        let deadline = std::time::Instant::now() + STDERR_GRACE;
        while !state.stderr_done.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
            std::thread::sleep(STDERR_GRACE_STEP);
        }
        let msg = death_message(&state);
        if let Ok(mut d) = state.dead.lock() {
            d.get_or_insert_with(|| msg.clone());
        }
        let _ = tx.send(LspEvent::ServerGone(msg));
    });
}

/// Where `text` ends as an LSP position: the last line's index and its
/// length in UTF-16 code units (a trailing `\n` yields an empty final line).
fn text_end(text: &str) -> (u64, u64) {
    let lines = text.split('\n').collect::<Vec<_>>();
    let last = lines.len().saturating_sub(1);
    let last_len = lines[last]
        .chars()
        .map(|c| c.len_utf16() as u64)
        .sum::<u64>();
    (last as u64, last_len)
}

/// The `didChange` params: one range of the server's copy replaced by `text`. The range
/// must describe the OLD document - the rows last sent, not the size of the new text - or
/// the server is left holding a document nobody has.
fn did_change_params(
    uri: &str,
    version: i32,
    start: (u64, u64),
    end: (u64, u64),
    text: &str,
) -> Value {
    json!({
        "textDocument": { "uri": uri, "version": version },
        "contentChanges": [{
            "range": {
                "start": { "line": start.0, "character": start.1 },
                "end": { "line": end.0, "character": end.1 }
            },
            "text": text
        }]
    })
}

/// The `textDocumentSync` a server announced, as one of the two things rano can send. Both
/// spellings are legal - a bare number and an object whose `change` is one - and anything
/// missing or unreadable is full sync, which is what rano sent before it read this at all.
fn sync_kind(initialize_result: &Value) -> SyncKind {
    let sync = &initialize_result["capabilities"]["textDocumentSync"];
    match sync.get("change").unwrap_or(sync).as_u64() {
        Some(2) => SyncKind::Incremental,
        _ => SyncKind::Full,
    }
}

/// The `initialize` params. What we declare is what a server offers: a capability left
/// out is a feature the server never sends, so the three rano has keys for are spelled out
/// instead of left to a server's guess about what a client this small can show.
fn initialize_params(process_id: u32, root_uri: &str, folders: &Value) -> Value {
    json!({
        "processId": process_id,
        "rootUri": root_uri,
        "workspaceFolders": folders,
        "capabilities": {
            "textDocument": {
                "publishDiagnostics": { "relatedInformation": true },
                "synchronization": {},
                // Snippets are accepted because `strip_snippet` flattens them, and
                // `contextSupport` because the trigger character is what a `.` asks with.
                "completion": {
                    "dynamicRegistration": true,
                    "contextSupport": true,
                    "completionItem": {
                        "snippetSupport": true,
                        "commitCharactersSupport": true,
                        "documentationFormat": [ "markdown", "plaintext" ],
                        "deprecatedSupport": true,
                        "preselectSupport": true
                    }
                },
                "definition": { "dynamicRegistration": true, "linkSupport": true },
                "hover": {
                    "dynamicRegistration": true,
                    "contentFormat": [ "markdown", "plaintext" ]
                }
            },
            // The server asks for a progress token, sends `$/progress`, and gets silence:
            // declaring it is what stops it reporting through `showMessage` instead.
            "window": { "workDoneProgress": true },
            "workspace": { "workspaceFolders": true, "configuration": true }
        }
    })
}

impl LspClient {
    /// Spawn the server for `lang` rooted at `root`, open `doc` with `text`,
    /// and complete the initialize handshake.
    pub fn spawn(lang: Lang, root: &Path, doc: &Path, text: &str) -> Result<Self, String> {
        let Some((bin, args)) = command_for(lang) else {
            return Err(format!("LSP: no language server for {lang:?}"));
        };
        let mut child = Command::new(&bin)
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // A server's stderr is the only thing that says why it died, and it used to
            // be thrown away.
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("LSP: cannot start {bin}: {e}"))?;

        let stdin: ChildStdin = child.stdin.take().unwrap();
        let stdout: ChildStdout = child.stdout.take().unwrap();
        let state = Arc::new(ServerState::new(server_name(&bin)));
        if let Some(stderr) = child.stderr.take() {
            spawn_stderr(stderr, state.clone());
        }
        let pending: Arc<Mutex<HashMap<u64, mpsc::Sender<Value>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let async_ids: Arc<Mutex<HashMap<u64, AsyncReply>>> = Arc::new(Mutex::new(HashMap::new()));
        let (tx, rx) = mpsc::channel();
        let (def_tx, def_rx) = mpsc::channel();
        spawn_reader(
            stdout,
            pending.clone(),
            async_ids.clone(),
            state.clone(),
            tx,
            def_tx,
        );

        let mut client = Self {
            child: Some(child),
            stdin: Box::new(BufWriter::new(stdin)),
            next_id: 1,
            pending,
            async_ids,
            def_rx,
            rx,
            state,
            root_uri: path_to_uri(root),
            doc_uri: Some(path_to_uri(doc)),
            doc_path: Some(doc.to_path_buf()),
            doc_version: 1,
            sent_end: (0, 0),
            // Until the initialize result says otherwise.
            sync: SyncKind::Full,
            initialized: false,
            lang,
        };
        client.handshake(text)?;
        Ok(client)
    }

    /// Spawn on a background thread so the initialize handshake (up to 15 s) never blocks
    /// the UI. The receiver yields exactly one result; dropping it first drops the client.
    pub fn spawn_async(
        lang: Lang,
        root: &Path,
        doc: &Path,
        text: &str,
    ) -> mpsc::Receiver<Result<LspClient, String>> {
        let (tx, rx) = mpsc::channel();
        let (root, doc) = (root.to_path_buf(), doc.to_path_buf());
        let text = text.to_string();
        std::thread::spawn(move || {
            let _ = tx.send(LspClient::spawn(lang, &root, &doc, &text));
        });
        rx
    }

    fn request(&mut self, method: &str, params: Value) -> (u64, mpsc::Receiver<Value>) {
        let id = self.next_id;
        self.next_id += 1;
        let (tx, rx) = mpsc::channel();
        if let Ok(mut m) = self.pending.lock() {
            m.insert(id, tx);
        }
        let msg = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let _ = write_message(self.stdin.as_mut(), &msg);
        (id, rx)
    }

    fn notify(&mut self, method: &str, params: Value) {
        let msg = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        let _ = write_message(self.stdin.as_mut(), &msg);
    }

    fn wait(
        &mut self,
        id: u64,
        rx: mpsc::Receiver<Value>,
        timeout: Duration,
    ) -> Result<Value, String> {
        // An answer already in hand is the answer: the reader sends it before it records
        // the death, so a server that stopped right after replying must not turn a reply
        // that arrived into "stopped". The death explains a silence, not an answer.
        let r = match rx.try_recv() {
            Ok(v) => Ok(v),
            Err(_) => match self.server_gone() {
                Some(why) => Err(why),
                None => match rx.recv_timeout(timeout) {
                    Ok(v) => Ok(v),
                    Err(_) => Err(self.no_answer()),
                },
            },
        };
        if let Ok(mut m) = self.pending.lock() {
            m.remove(&id);
        }
        r
    }

    /// The message for a server that never answered, carrying its last word. A server
    /// that died answers nothing, and its stderr is the only thing that says why: without
    /// it every crash reads as a slow server.
    pub(crate) fn no_answer(&self) -> String {
        // A server known to be gone has stopped rather than fallen silent, and which of
        // the two it is is the difference between a crash and a wait.
        if let Some(why) = self.server_gone() {
            return why;
        }
        match self.state.last_word() {
            Some(line) => format!("LSP: server did not respond in time (last stderr: {line})"),
            None => "LSP: server did not respond in time".into(),
        }
    }

    /// The message for a server that stopped, once the reader has recorded one: what makes
    /// a request fail at once instead of spending its deadline.
    pub(crate) fn server_gone(&self) -> Option<String> {
        self.state.gone()
    }

    fn handshake(&mut self, text: &str) -> Result<(), String> {
        let folders = self.workspace_folders();
        let params = initialize_params(std::process::id(), &self.root_uri, &folders);
        let (id, rx) = self.request("initialize", params);
        let result = self.wait(id, rx, Duration::from_secs(15))?;
        if result.get("capabilities").is_none() {
            return Err("LSP: malformed initialize response".into());
        }
        // Before the didOpen, so the first change already knows what this server takes.
        self.sync = sync_kind(&result);
        self.notify("initialized", json!({}));

        let uri = self.doc_uri.clone().unwrap();
        self.notify(
            "textDocument/didOpen",
            json!({
                "textDocument": {
                    "uri": uri,
                    "languageId": language_id(self.lang),
                    "version": self.doc_version,
                    "text": text
                }
            }),
        );
        self.sent_end = text_end(text);
        self.initialized = true;
        Ok(())
    }

    /// Send the whole document, as one range over the whole of the server's copy. Valid for
    /// any server, and the only send for one that takes no ranges.
    pub fn change(&mut self, text: &str) -> Change {
        let end = text_end(text);
        if self.change_range((0, 0), self.sent_end, end, text) {
            Change::Sent
        } else {
            Change::NotSent
        }
    }

    /// The range a span covers in the copy the server holds, or `None` when the span cannot
    /// be laid on it.
    ///
    /// `rows` is the document's row count, and `last_row_empty` whether its last row is the
    /// empty one a trailing newline leaves. The copy's LINE count is `sent_end`'s line plus
    /// one, and it is not the document's row count: a document ending in a blank row is one
    /// row longer than the same text without one, so a span measured in rows cannot be
    /// subtracted from it without saying which row it ends on.
    fn range_end(
        &self,
        span: DocSpan,
        rows: usize,
        last_row_empty: bool,
    ) -> Option<((u64, u64), (u64, u64))> {
        let lines = self.sent_end.0 as usize + 1;
        let (lo, _) = span.mid(rows, last_row_empty);
        let stop = if span.tail() == 0 {
            // Nothing at the end survives, so the range ends where the copy does.
            self.sent_end
        } else {
            // The rows both copies agree on begin this many lines before the end: the last
            // `tail` rows, plus the empty line a trailing newline leaves.
            let back = span.tail() + usize::from(!last_row_empty);
            (lines.checked_sub(back)? as u64, 0)
        };
        // A range whose start is past its end would move the copy instead of replacing a
        // part of it, and only a caller that lost track of the rows can produce one. The
        // whole document is the answer for it, in every build.
        ((stop.0, stop.1) >= (lo as u64, 0)).then_some(((lo as u64, 0), stop))
    }

    /// Send the span as one range replacing rows of the server's copy with `text`, and
    /// record that the document now ends at `end`. Every position in it is a line start, so
    /// no position encoding enters.
    pub fn change_span(
        &mut self,
        span: DocSpan,
        rows: usize,
        last_row_empty: bool,
        end: (u64, u64),
        text: &str,
    ) -> Change {
        let Some((start, stop)) = self.range_end(span, rows, last_row_empty) else {
            return Change::NoRoom;
        };
        if self.change_range(start, stop, end, text) {
            Change::Sent
        } else {
            Change::NotSent
        }
    }

    /// The one place a didChange is written: the version moves only for a message the
    /// server got, and so does `sent_end`.
    fn change_range(
        &mut self,
        start: (u64, u64),
        end: (u64, u64),
        doc_end: (u64, u64),
        text: &str,
    ) -> bool {
        if !self.can_send() {
            return false;
        }
        let Some(uri) = self.doc_uri.clone() else {
            return false;
        };
        let version = self.doc_version + 1;
        let params = did_change_params(&uri, version, start, end, text);
        let msg = json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didChange",
            "params": params
        });
        // A write that fails is a server that did not get the change: the version and the
        // copy both stay where they were, so what is left to send stays pending.
        if write_message(self.stdin.as_mut(), &msg).is_err() {
            return false;
        }
        self.doc_version = version;
        self.sent_end = doc_end;
        true
    }

    /// Whether the server takes one range rather than the whole document.
    pub fn wants_ranges(&self) -> bool {
        self.sync == SyncKind::Incremental
    }

    /// Tell the server the document is gone. A shutdown alone leaves it holding a document
    /// no editor has, and a reopened file arrives as a second one with the same URI.
    pub fn did_close(&mut self) {
        if !self.can_send() {
            return;
        }
        let Some(uri) = self.doc_uri.clone() else {
            return;
        };
        self.notify(
            "textDocument/didClose",
            json!({ "textDocument": { "uri": uri } }),
        );
    }

    /// Drain the notifications the reader thread delivered, and answer any request the
    /// server sent so it is never left waiting on us. See [`server_response`].
    pub fn poll(&mut self) -> Vec<LspEvent> {
        self.reap_if_gone();
        let mut out = Vec::new();
        while let Ok(e) = self.rx.try_recv() {
            match e {
                LspEvent::ServerRequest { id, method, params } => {
                    let answer = server_response(&method, &params, &self.workspace_folders());
                    self.respond(id, answer);
                }
                other => out.push(other),
            }
        }
        out
    }

    /// A server that stopped is a process to collect, not one to keep: without this it
    /// stays a zombie until the buffer is closed. Non-blocking, because `wait` on a live
    /// one would hold the screen.
    fn reap_if_gone(&mut self) {
        if self.server_gone().is_none() {
            return;
        }
        if let Some(child) = self.child.as_mut() {
            let _ = child.try_wait();
        }
    }

    /// The workspace folders as we declared them at initialize, restated for a
    /// `workspace/workspaceFolders` request.
    fn workspace_folders(&self) -> Value {
        let root_name = Path::new(&self.root_uri)
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        json!([{ "uri": self.root_uri, "name": root_name }])
    }

    /// Fire-and-forget `textDocument/completion`; the response arrives as
    /// `LspEvent::Completion` carrying this id. `None` when nothing was sent, so the
    /// caller keeps no pending entry for a request the server never got.
    pub fn request_completion(&mut self, uri: &str, line: u64, character: u64) -> Option<u64> {
        // Nothing is sent to a server that is gone: the id would be one no answer can
        // ever carry, and the popup it keeps open is a promise nobody will keep.
        if !self.can_send() {
            return None;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.register_async(id, AsyncReply::Completion);
        let msg = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "textDocument/completion",
            "params": {
                "textDocument": { "uri": uri },
                "position": { "line": line, "character": character }
            }
        });
        let _ = write_message(self.stdin.as_mut(), &msg);
        Some(id)
    }

    /// Whether a message to this server is worth writing: not before the handshake, and
    /// not after the reader has seen the process stop.
    pub(crate) fn can_send(&self) -> bool {
        self.initialized && self.server_gone().is_none()
    }

    /// Remember an id the client will not wait for, so its answer comes back as the right
    /// event. A request the server never answers would leave its id here for the life of
    /// the session, so one this far behind the newest is dropped: it is too late to be
    /// worth delivering, the editor has let go of its half by now.
    fn register_async(&mut self, id: u64, kind: AsyncReply) {
        if let Ok(mut m) = self.async_ids.lock() {
            m.insert(id, kind);
            m.retain(|old, _| id - old < 64);
        }
    }

    /// Drain the definition answers that have arrived. Kept apart from `poll`: these are
    /// read for every buffer, including the ones nobody is looking at.
    pub fn take_definitions(&mut self) -> Vec<(u64, Option<DefLocation>)> {
        let mut out = Vec::new();
        while let Ok(e) = self.def_rx.try_recv() {
            out.push(e);
        }
        out
    }

    /// Fire-and-forget `textDocument/definition`; the answer arrives as
    /// `LspEvent::Definition` carrying this id. `None` when nothing was sent, so the
    /// caller keeps no pending entry for a request the server never got.
    pub fn request_definition(&mut self, uri: &str, line: u64, character: u64) -> Option<u64> {
        if !self.can_send() {
            return None;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.register_async(id, AsyncReply::Definition);
        let msg = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "textDocument/definition",
            "params": {
                "textDocument": { "uri": uri },
                "position": { "line": line, "character": character }
            }
        });
        let _ = write_message(self.stdin.as_mut(), &msg);
        Some(id)
    }

    /// Synchronous `textDocument/references` (M-?): every usage of the symbol
    /// at the position, declaration included.
    pub fn references(
        &mut self,
        uri: &str,
        line: u64,
        character: u64,
        timeout: Duration,
    ) -> Result<Vec<DefLocation>, String> {
        if !self.initialized {
            return Ok(Vec::new());
        }
        let params = json!({
            "textDocument": { "uri": uri },
            "position": { "line": line, "character": character },
            "context": { "includeDeclaration": true }
        });
        let (id, rx) = self.request("textDocument/references", params);
        let result = self.wait(id, rx, timeout)?;
        Ok(parse_locations(&result))
    }

    fn respond(&mut self, id: u64, result: Value) {
        let msg = json!({ "jsonrpc": "2.0", "id": id, "result": result });
        let _ = write_message(self.stdin.as_mut(), &msg);
    }

    /// How long the polite goodbye waits for the `shutdown` answer before the server is
    /// killed: the same 2 s the synchronous client waited, now spent off the screen.
    const SHUTDOWN_WAIT: Duration = Duration::from_secs(2);

    /// Ask the server to stop, and do not wait for it here. The goodbye is a `shutdown`
    /// request whose answer can take the full 2 s, and this runs on the thread that owns
    /// the screen twice over: when a buffer changes language (`lsp_ctrl::lsp_sync`) and
    /// when a handshake that went stale is dropped (`lsp_poll`). A wedged server cost the
    /// reader two frozen seconds at every close. The request still goes out here, so the
    /// goodbye is not delayed by a thread being scheduled; its answer, the `exit` that
    /// follows the answer and the reap go to a thread.
    pub fn shutdown(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        // Before the process goes: the EOF the reader sees from here on is this shutdown,
        // and reporting it as a death would blame the server for the operator's own quit.
        self.state.closing.store(true, Ordering::Release);
        let initialized = self.initialized;
        self.initialized = false;
        let id = self.next_id;
        self.next_id += 1;
        // Writes after this go to a sink: the client is on its way out, and dropping a
        // message beats writing into a pipe nobody reads.
        let mut stdin = std::mem::replace(&mut self.stdin, Box::new(std::io::sink()));
        if !initialized || self.server_gone().is_some() {
            // Nothing to say: the handshake never finished, so `exit` would be a message to
            // a server that does not know us, and a server already gone has no goodbye to
            // hear. Kill and reap, both immediate.
            let _ = child.kill();
            let _ = child.wait();
            return;
        }
        let pending = self.pending.clone();
        // Registering the id is what lets the reader thread deliver the answer, as
        // `request` did; the spec's order is kept because `exit` waits for it.
        let (tx, rx) = mpsc::channel();
        if let Ok(mut m) = pending.lock() {
            m.insert(id, tx);
        }
        let msg =
            json!({ "jsonrpc": "2.0", "id": id, "method": "shutdown", "params": Value::Null });
        let _ = write_message(stdin.as_mut(), &msg);
        std::thread::spawn(move || {
            let _ = rx.recv_timeout(Self::SHUTDOWN_WAIT);
            if let Ok(mut m) = pending.lock() {
                m.remove(&id);
            }
            let msg = json!({ "jsonrpc": "2.0", "method": "exit", "params": Value::Null });
            let _ = write_message(stdin.as_mut(), &msg);
            let _ = child.kill();
            let _ = child.wait();
        });
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The four parts of a hand-answered server, named rather than written inline: the tuple
/// is wide enough that clippy objects, and a name says more than an `allow` would.
#[cfg(test)]
type TestServer = (
    LspClient,
    Arc<Mutex<Vec<u8>>>,
    mpsc::Sender<(u64, Option<DefLocation>)>,
    mpsc::Sender<LspEvent>,
);

/// A client with no server behind it, for the editor's tests. `initialized` is set, so a
/// request really goes out; the bytes land in the returned buffer, the answers come back on
/// the returned sender, and the last of them is how a test speaks for the server that isn't
/// there. Both are handed over at the moment the test chooses rather than on a clock. There
/// is no child, so `Drop` reaps nothing.
#[cfg(test)]
pub(crate) fn test_client(uri: &str) -> TestServer {
    let written = Arc::new(Mutex::new(Vec::new()));
    let (def_tx, def_rx) = mpsc::channel();
    let (tx, rx) = mpsc::channel();
    let client = LspClient {
        child: None,
        stdin: Box::new(TestSink(written.clone())),
        next_id: 1,
        pending: Arc::new(Mutex::new(HashMap::new())),
        async_ids: Arc::new(Mutex::new(HashMap::new())),
        def_rx,
        rx,
        state: Arc::new(ServerState::new("test-server".into())),
        root_uri: "file:///".into(),
        doc_uri: Some(uri.to_string()),
        doc_path: None,
        doc_version: 1,
        sent_end: (0, 0),
        sync: SyncKind::Full,
        initialized: true,
        lang: Lang::Rust,
    };
    (client, written, def_tx, tx)
}

#[cfg(test)]
struct TestSink(Arc<Mutex<Vec<u8>>>);

#[cfg(test)]
impl LspClient {
    /// A line as if the server had written it to its own stderr, for the test that reads
    /// back what a silent server is blamed on.
    pub(crate) fn record_stderr(&self, line: &str) {
        if let Ok(mut l) = self.state.log.lock() {
            l.record(line);
        }
    }

    /// The copy this client's server holds, as `handshake` leaves it, without a server to
    /// speak to: a test that sends changes needs a document for them to be changes of.
    pub(crate) fn opened_with(&mut self, text: &str) {
        self.sent_end = text_end(text);
        self.sync = SyncKind::Incremental;
        self.initialized = true;
    }

    /// The same client, from a server that asked for the whole document each time.
    pub(crate) fn full_sync_for_test(&mut self) {
        self.sync = SyncKind::Full;
    }

    /// The death the reader thread would have recorded, for the editor's tests: a server
    /// that is gone without a process behind it to prove it.
    pub(crate) fn died_for_test(&self, msg: &str) {
        if let Ok(mut d) = self.state.dead.lock() {
            d.get_or_insert_with(|| msg.to_string());
        }
    }
}

#[cfg(test)]
impl Write for TestSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_roundtrip() {
        let v = json!({ "jsonrpc": "2.0", "id": 7, "method": "x", "n": 3 });
        let bytes = serde_json::to_vec(&v).unwrap();
        let mut wire = format!("Content-Length: {}\r\n\r\n", bytes.len()).into_bytes();
        wire.extend_from_slice(&bytes);

        let mut reader = std::io::BufReader::new(&wire[..]);
        let parsed = read_message(&mut reader, &Arc::new(Mutex::new(ServerLog::new()))).unwrap();
        assert_eq!(parsed["id"], 7);
        assert_eq!(parsed["method"], "x");
        assert_eq!(parsed["n"], 3);
    }

    /// A `Content-Length` is the server's word for how much to allocate. One absurd number
    /// used to be believed: the reader allocated it, which on a box that will not grant the
    /// mapping is an abort, and on one that will is a silent nothing.
    #[test]
    fn an_absurd_content_length_is_refused_and_said() {
        let log = Arc::new(Mutex::new(ServerLog::new()));
        let wire = b"Content-Length: 1099511627776\r\n\r\n";
        let mut reader = std::io::BufReader::new(&wire[..]);
        assert!(read_message(&mut reader, &log).is_none());
        let said = log
            .lock()
            .unwrap()
            .tail
            .last()
            .unwrap_or_default()
            .to_string();
        assert!(
            said.contains("1099511627776"),
            "the reader says what it refused: {said}"
        );
    }

    /// The raw log keeps one handle: the second line goes through the file the first
    /// line opened, not through a fresh open.
    #[test]
    fn raw_log_opens_the_file_once_and_flushes_every_line() {
        let base = std::env::temp_dir().join(format!("rano_lsp_raw_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let path = base.join("raw.log");
        let mut log = RawLog {
            path: path.clone(),
            file: None,
        };

        raw_log_line(&mut log, "->", &json!({ "id": 1 }));
        assert!(log.file.is_some(), "the handle is kept");
        // Flushed, not buffered: the line is readable while the handle is still open.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[->] {\"id\":1}\n");

        raw_log_line(&mut log, "<-", &json!({ "id": 2 }));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[->] {\"id\":1}\n[<-] {\"id\":2}\n"
        );

        // The writer holds the file it opened: with the path gone, the next line still
        // lands on the open handle and nothing re-creates the file. Per-message opening
        // would create it again here.
        std::fs::remove_file(&path).unwrap();
        raw_log_line(&mut log, "->", &json!({ "id": 3 }));
        assert!(!path.exists(), "the file was not opened a second time");
        std::fs::remove_dir_all(&base).ok();
    }

    /// The stderr tail is bounded and drops the oldest first: what a dead server's message
    /// carries is its last word, not its first.
    #[test]
    fn the_stderr_tail_keeps_the_last_lines() {
        let mut t = StderrTail::new(3);
        assert_eq!(t.last(), None, "nothing logged, nothing to say");
        for i in 0..5 {
            t.push(&format!("line {i}"));
        }
        assert_eq!(
            t.lines().iter().map(String::as_str).collect::<Vec<_>>(),
            vec!["line 2", "line 3", "line 4"],
            "oldest dropped first"
        );
        assert_eq!(t.last(), Some("line 4"));
        // One panic backtrace is megabytes on a single line; it cannot be the buffer.
        let mut t = StderrTail::new(2);
        t.push(&"x".repeat(STDERR_LINE_CHARS * 3));
        assert_eq!(t.lines()[0].chars().count(), STDERR_LINE_CHARS);
        // A cap of zero keeps nothing instead of growing anyway.
        let mut t = StderrTail::new(0);
        t.push("dropped");
        assert_eq!(t.last(), None);
        assert_eq!(t.lines().len(), 0);
    }

    /// The message the user sees when the server never answers carries the last line of
    /// its stderr, which is the only thing that says why it stopped answering.
    #[test]
    fn a_dead_servers_last_stderr_line_reaches_the_message() {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let (_, rx) = mpsc::channel();
        let mut client = test_client(rx, buf);
        // No sender: `recv_timeout` fails at once, which is what a dead server does.
        let (tx, answer) = mpsc::channel::<Value>();
        drop(tx);
        assert_eq!(
            client
                .wait(1, answer, Duration::from_millis(10))
                .unwrap_err(),
            "LSP: server did not respond in time",
            "nothing on stderr yet"
        );

        client
            .state
            .log
            .lock()
            .unwrap()
            .tail
            .push("thread 'main' panicked at missing config");
        let (_, answer) = mpsc::channel::<Value>();
        assert_eq!(
            client
                .wait(2, answer, Duration::from_millis(10))
                .unwrap_err(),
            "LSP: server did not respond in time (last stderr: thread 'main' panicked at missing config)"
        );
    }

    #[test]
    fn finds_project_root() {
        let base = std::env::temp_dir().join(format!("rano_lsp_{}", std::process::id()));
        let deep = base.join("a").join("b");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(base.join("Cargo.toml"), "").unwrap();
        let root = find_project_root(&deep, "Cargo.toml");
        assert_eq!(root, base);
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn parses_completion_variants() {
        // Plain item array: snippet insertText, bare label, textEdit.
        let v = json!([
            { "label": "println!", "kind": 3, "insertTextFormat": 2, "insertText": "println!($0)" },
            { "label": "x", "kind": 6 },
            { "label": "y", "textEdit": { "range": {}, "newText": "y()" } }
        ]);
        let items = parse_completion(&v);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].insert, "println!()");
        assert_eq!(items[0].kind, 3);
        assert_eq!(items[1].insert, "x");
        assert_eq!(items[2].insert, "y()");

        // CompletionList object.
        let v = json!({ "isIncomplete": true, "items": [ { "label": "z" } ] });
        let items = parse_completion(&v);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].label, "z");

        assert!(parse_completion(&Value::Null).is_empty());
    }

    #[test]
    fn strips_snippets() {
        assert_eq!(strip_snippet("foo($0)"), "foo()");
        assert_eq!(strip_snippet("foo(${1:x}, ${2:y})"), "foo(x, y)");
        assert_eq!(strip_snippet("f($1)"), "f()");
        assert_eq!(strip_snippet("a\\}b\\$c"), "a}b$c");
        assert_eq!(
            strip_snippet("$HOME"),
            "$HOME",
            "non-placeholder $ survives"
        );
    }

    #[test]
    fn utf16_cols() {
        assert_eq!(utf16_col(&['a', 'b'], 2), 2);
        assert_eq!(utf16_col(&['a', '𝕏', 'b'], 3), 4, "𝕏 is 2 UTF-16 units");
        assert_eq!(utf16_col(&['a'], 5), 1);
    }

    #[test]
    fn utf16_to_char_roundtrip() {
        let line: Vec<char> = "a𝕏b".chars().collect();
        assert_eq!(utf16_to_char(&line, 0), 0);
        assert_eq!(utf16_to_char(&line, 1), 1);
        assert_eq!(
            utf16_to_char(&line, 2),
            2,
            "utf16 offsets never land mid-char; clamp forward"
        );
        assert_eq!(utf16_to_char(&line, 3), 2);
        assert_eq!(utf16_to_char(&line, 4), 3);
        assert_eq!(utf16_to_char(&line, 99), 3, "past EOL clamps");
        assert_eq!(utf16_to_char(&line, utf16_col(&line, 2)), 2);
    }

    #[test]
    fn parses_definition_shapes() {
        // A single Location.
        let loc = json!({
            "uri": "file:///x/y.rs",
            "range": { "start": { "line": 3, "character": 7 }, "end": {} }
        });
        assert_eq!(
            parse_definition(&loc),
            Some(DefLocation {
                uri: "file:///x/y.rs".into(),
                line: 3,
                character: 7
            })
        );
        // An array picks the first.
        let arr = json!([loc, {
            "uri": "file:///other.rs",
            "range": { "start": { "line": 9, "character": 0 } }
        }]);
        assert_eq!(parse_definition(&arr).unwrap().line, 3);
        // LocationLink uses targetUri + targetSelectionRange.
        let link = json!([{
            "targetUri": "file:///z.rs",
            "targetSelectionRange": { "start": { "line": 1, "character": 4 } }
        }]);
        assert_eq!(
            parse_definition(&link),
            Some(DefLocation {
                uri: "file:///z.rs".into(),
                line: 1,
                character: 4
            })
        );
        // null and junk.
        assert_eq!(parse_definition(&json!(null)), None);
        assert_eq!(parse_definition(&json!("nope")), None);
    }

    #[test]
    fn parse_locations_keeps_every_reference() {
        let refs = json!([
            {"uri": "file:///a.rs", "range": {"start": {"line": 3, "character": 1}}},
            {"uri": "file:///b.rs", "range": {"start": {"line": 0, "character": 7}}},
            {"targetUri": "file:///c.rs",
             "targetRange": {"start": {"line": 9, "character": 0}}}
        ]);
        let locs = parse_locations(&refs);
        assert_eq!(locs.len(), 3);
        assert_eq!(locs[1].uri, "file:///b.rs");
        assert_eq!((locs[1].line, locs[1].character), (0, 7));
        assert_eq!(locs[2].line, 9, "a LocationLink falls back to targetRange");
        assert!(parse_locations(&json!(null)).is_empty());
        assert!(parse_locations(&json!([])).is_empty());
    }

    #[test]
    fn a_relative_path_becomes_an_absolute_uri() {
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(
            path_to_uri(Path::new("src/main.rs")),
            path_to_uri(&cwd.join("src/main.rs"))
        );
        assert!(path_to_uri(Path::new("src/main.rs")).starts_with("file:///"));
    }

    #[test]
    fn uri_path_roundtrip() {
        let p = std::path::Path::new("/home/u/my file.rs");
        assert_eq!(uri_to_path(&path_to_uri(p)), p);
    }

    #[test]
    fn parses_diagnostics() {
        let v = json!([{
            "range": { "start": { "line": 2, "character": 4 }, "end": { "line": 2, "character": 9 } },
            "message": "boom",
            "severity": 1
        }, {
            "range": { "start": { "line": 0, "character": 0 } },
            "message": "no end",
            "severity": 2
        }]);
        let d = parse_diagnostics(&v);
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].line, 2);
        assert_eq!(d[0].col, 4);
        assert_eq!(d[0].end_col, 9);
        assert_eq!(d[0].message, "boom");
        assert_eq!(d[0].severity, 1);
        assert_eq!(d[1].line, 0);
        assert_eq!(d[1].col, 0);
        assert_eq!(d[1].end_col, 0);
    }

    #[test]
    fn did_change_params_replaces_the_old_document() {
        let v = did_change_params("file:///t", 3, (0, 0), (0, 0), "abc\ndef\n");
        assert_eq!(v["textDocument"]["uri"], "file:///t");
        assert_eq!(v["textDocument"]["version"], 3);
        // The range is what the server HAS (here: an empty document opened
        // before the file arrived), not the size of the new text.
        assert_eq!(
            v["contentChanges"][0]["range"]["end"],
            json!({ "line": 0, "character": 0 })
        );
        assert_eq!(v["contentChanges"][0]["text"], "abc\ndef\n");
    }

    // ---- what a didChange carries, and how much of the document it is ----

    #[test]
    fn an_empty_span_sends_no_text_and_deletes_the_rows_it_covers() {
        // Rows `[lo, lo)` are the replacement for a last row the document dropped: the
        // range runs from that row to the end of the server's copy and puts NOTHING there.
        // A newline in this replacement is a blank line the server keeps for ever.
        let (mut client, written, _def, _tx) = super::test_client("file:///t.rs");
        client.opened_with("ab\ncd\n");
        // Two rows, and the last went: `removed(1, 1)` names one row past the document.
        let mut span = DocSpan::synced(2);
        assert!(span.edit(1, 2, 1, 1));
        assert_eq!(client.change_span(span, 1, false, (1, 0), ""), Change::Sent);
        let v = sent_json(&written);
        let change = &v[0]["params"]["contentChanges"][0];
        assert_eq!(
            change["range"]["start"],
            json!({ "line": 1, "character": 0 })
        );
        assert_eq!(change["range"]["end"], json!({ "line": 2, "character": 0 }));
        assert_eq!(change["text"], "", "an empty span sent text");
    }

    #[test]
    fn a_send_of_a_span_stops_where_the_tail_begins() {
        let (mut client, written, _def, _tx) = super::test_client("file:///t.rs");
        client.opened_with("aa\nbb\ncc\ndd\n");
        // Rows 1 and 2 differ, row 3 agrees: the range stops at the start of row 3.
        let mut span = DocSpan::synced(4);
        assert!(span.edit(1, 1, 1, 4));
        assert!(span.edit(2, 1, 1, 4));
        assert_eq!((span.lo(), span.tail()), (1, 1));
        assert_eq!(
            client.change_span(span, 4, false, (4, 0), "BB\nCC\n"),
            Change::Sent
        );
        let v = sent_json(&written);
        let range = &v[0]["params"]["contentChanges"][0]["range"];
        assert_eq!(range["start"], json!({ "line": 1, "character": 0 }));
        assert_eq!(range["end"], json!({ "line": 3, "character": 0 }));
        assert_eq!(v[0]["params"]["textDocument"]["version"], 2);
    }

    #[test]
    fn a_span_with_no_tail_ends_where_the_copy_does() {
        let (mut client, written, _def, _tx) = super::test_client("file:///t.rs");
        // The server's copy ends mid-line, so the range must too.
        client.opened_with("aa\nbb");
        let mut span = DocSpan::synced(2);
        assert!(span.edit(1, 1, 1, 2));
        assert_eq!(span.tail(), 0, "the edit touched the last row");
        assert_eq!(
            client.change_span(span, 2, false, (1, 1), "BB"),
            Change::Sent
        );
        let v = sent_json(&written);
        let range = &v[0]["params"]["contentChanges"][0]["range"];
        assert_eq!(range["start"], json!({ "line": 1, "character": 0 }));
        assert_eq!(range["end"], json!({ "line": 1, "character": 2 }));
    }

    /// A copy whose last row is EMPTY has the same text as one without it and one line
    /// fewer than its rows: the range has to stop a line earlier than a row count says.
    #[test]
    fn a_copy_ending_in_a_blank_row_stops_a_line_earlier() {
        let (mut client, written, _def, _tx) = super::test_client("file:///t.rs");
        // "a\n" - lines ["a", ""] - serving a document of rows ["a", ""] that differs in
        // row 0 and agrees on the blank last one.
        client.opened_with("a\n");
        let mut span = DocSpan::synced(2);
        assert!(span.edit(0, 1, 1, 2));
        assert_eq!((span.lo(), span.tail()), (0, 1));
        assert_eq!(
            client.change_span(span, 2, true, (1, 0), "xa\n"),
            Change::Sent
        );
        let v = sent_json(&written);
        let range = &v[0]["params"]["contentChanges"][0]["range"];
        // Line 1, not line 0: the blank row both copies agree on is line 1 of the copy.
        assert_eq!(range["start"], json!({ "line": 0, "character": 0 }));
        assert_eq!(range["end"], json!({ "line": 1, "character": 0 }));
    }

    #[test]
    fn a_span_that_does_not_fit_the_copy_is_refused_rather_than_sent() {
        // An empty copy holds one line, so nothing of a two-row document can be kept; a
        // range from row 1 to its end would run backwards, and a release build must not
        // send that.
        let (mut client, written, _def, _tx) = super::test_client("file:///t.rs");
        client.opened_with("");
        let mut span = DocSpan::synced(2);
        assert!(span.edit(1, 1, 1, 2));
        assert_eq!(
            client.change_span(span, 2, false, (2, 0), "b\n"),
            Change::NoRoom
        );
        assert!(
            written.lock().unwrap().is_empty(),
            "a refused span was sent"
        );
    }

    #[test]
    fn a_span_whose_tail_outruns_the_copy_is_refused_rather_than_sent() {
        // The other arm from the test above: there the range started past its own end, here
        // the tail claims a row the one-line copy does not have. `checked_sub` answers None;
        // `saturating_sub` would make a (0,0) stop that compares equal to a (0,0) start and
        // go out as an empty range the server applies to text nobody looked at.
        let (mut client, written, _def, _tx) = super::test_client("file:///t.rs");
        client.opened_with("");
        let mut span = DocSpan::synced(1);
        assert!(span.edit(0, 0, 0, 1), "the fixture's edit");
        assert_eq!((span.lo(), span.tail()), (0, 1), "the fixture's span");
        assert_eq!(
            client.change_span(span, 1, false, (1, 0), "x\n"),
            Change::NoRoom
        );
        assert!(
            written.lock().unwrap().is_empty(),
            "a refused span was sent"
        );
    }

    #[test]
    fn a_change_the_server_never_got_leaves_the_version_alone() {
        let (mut client, written, _def, _tx) = super::test_client("file:///t.rs");
        client.opened_with("a\n");
        // Not initialized: no message can go out.
        client.initialized = false;
        let mut span = DocSpan::synced(1);
        assert!(span.edit(0, 1, 1, 1));
        assert_eq!(
            client.change_span(span, 1, false, (1, 0), "b\n"),
            Change::NotSent
        );
        assert_eq!(client.change("b\n"), Change::NotSent);
        assert!(written.lock().unwrap().is_empty(), "nothing was sent");
        client.initialized = true;
        assert_eq!(client.change("b\n"), Change::Sent);
        let v = sent_json(&written);
        // The first version a server sees after its didOpen is 2, not 4.
        assert_eq!(v.len(), 1);
        assert_eq!(v[0]["params"]["textDocument"]["version"], 2);
    }

    #[test]
    fn a_span_is_the_union_of_the_edits_it_widened_over() {
        // Three rows, then row 1 changes: rows 0 and 2 still agree.
        let mut s = DocSpan::synced(3);
        assert!(s.edit(1, 1, 1, 3));
        assert_eq!((s.lo(), s.tail(), s.mid(3, false)), (1, 1, (1, 2)));
        // Then row 2: the second edit does not replace the first, and the union is both.
        assert!(s.edit(2, 1, 1, 3));
        assert_eq!((s.lo(), s.tail(), s.mid(3, false)), (1, 0, (1, 3)));
    }

    #[test]
    fn a_span_widens_for_an_edit_above_and_below_it() {
        let mut s = DocSpan::synced(10);
        assert!(s.edit(5, 1, 1, 10));
        assert_eq!(s.mid(10, false), (5, 6));
        // Above the span: the start moves up, the end does not.
        assert!(s.edit(2, 1, 1, 10));
        assert_eq!(s.mid(10, false), (2, 6));
        // Below it: the end moves down, the start does not.
        assert!(s.edit(8, 1, 1, 10));
        assert_eq!(s.mid(10, false), (2, 9));
    }

    #[test]
    fn a_split_row_grows_the_span_and_keeps_the_rows_below_it() {
        let mut s = DocSpan::synced(4);
        // Row 1 became two rows: 4 rows are 5, and rows 2 and 3 are still the last two.
        assert!(s.edit(1, 1, 2, 5));
        assert_eq!(s.mid(5, false), (1, 3));
    }

    #[test]
    fn a_join_takes_the_row_it_swallowed_into_the_span() {
        let mut s = DocSpan::synced(4);
        // Rows 1 and 2 became one: 4 rows are 3, and only row 3 is left unchanged.
        assert!(s.edit(1, 2, 1, 3));
        assert_eq!(s.mid(3, false), (1, 2));
    }

    #[test]
    fn a_row_dropped_at_the_end_leaves_an_empty_span() {
        // Two rows, and the last goes: `WrapEdit::removed(1, 1)` names one row past the
        // document it left, because the row it wanted to measure again is the one that
        // went. The span is still honest - row 0 agrees, and rows 1.. of the server's
        // copy are what has to go - so `lo` lands on the row count and the mid is empty.
        let mut s = DocSpan::synced(2);
        assert!(s.edit(1, 2, 1, 1));
        assert_eq!((s.lo(), s.tail(), s.mid(1, false)), (1, 0, (1, 1)));
    }

    #[test]
    fn an_edit_naming_a_row_the_document_lost_is_refused() {
        // The one claim the span cannot place: a row past the last one. The wrap table
        // rebuilds for shapes like it, and the caller sends the whole document instead.
        let mut s = DocSpan::synced(2);
        assert!(!s.edit(7, 1, 1, 2));
        assert_eq!((s.lo(), s.tail()), (2, 2), "a refused edit moved the span");
    }

    #[test]
    fn an_edit_at_the_last_row_leaves_no_tail() {
        let mut s = DocSpan::synced(4);
        assert!(s.edit(3, 1, 1, 4));
        assert_eq!((s.lo(), s.tail(), s.mid(4, false)), (3, 0, (3, 4)));
    }

    #[test]
    fn the_sync_a_server_announces_is_what_rano_sends() {
        let kind = |caps: Value| sync_kind(&json!({ "capabilities": caps }));
        // Both spellings, and the yes case for each.
        assert_eq!(
            kind(json!({ "textDocumentSync": 2 })),
            SyncKind::Incremental
        );
        assert_eq!(
            kind(json!({ "textDocumentSync": { "change": 2, "openClose": true } })),
            SyncKind::Incremental
        );
        // Full sync, none, nothing said, and a shape nobody defined: the whole document,
        // which is what rano sent before it read this at all.
        assert_eq!(kind(json!({ "textDocumentSync": 1 })), SyncKind::Full);
        assert_eq!(
            kind(json!({ "textDocumentSync": { "change": 1 } })),
            SyncKind::Full
        );
        assert_eq!(kind(json!({ "textDocumentSync": 0 })), SyncKind::Full);
        assert_eq!(kind(json!({})), SyncKind::Full);
        assert_eq!(
            kind(json!({ "textDocumentSync": "incremental" })),
            SyncKind::Full
        );
        // An encoding is not read: rano offers none, so UTF-16 is the default it gets, and
        // every position a didChange carries is a line start where code units do not enter.
        assert_eq!(
            kind(json!({ "textDocumentSync": 2, "positionEncoding": "utf-16" })),
            SyncKind::Incremental
        );
    }

    /// The framed JSON of every message a test client wrote, in order.
    fn sent_json(written: &Arc<Mutex<Vec<u8>>>) -> Vec<Value> {
        let bytes = written.lock().unwrap().clone();
        let mut out = Vec::new();
        let mut rest = &bytes[..];
        while let Some(at) = rest.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&rest[..at]).to_string();
            let len: usize = head
                .lines()
                .find_map(|l| l.strip_prefix("Content-Length: "))
                .and_then(|n| n.trim().parse().ok())
                .unwrap_or(0);
            let body = &rest[at + 4..];
            if body.len() < len {
                break;
            }
            out.push(serde_json::from_slice(&body[..len]).expect("a framed message"));
            rest = &body[len..];
        }
        out
    }

    /// The four capabilities rano has keys for must be in what it declares: a server
    /// offers what the client said it can show.
    #[test]
    fn initialize_declares_the_features_rano_uses() {
        let folders = json!([{ "uri": "file:///proj", "name": "proj" }]);
        let p = initialize_params(42, "file:///proj", &folders);
        assert_eq!(p["processId"], 42);
        assert_eq!(p["rootUri"], "file:///proj");
        assert_eq!(p["workspaceFolders"], folders);
        let td = &p["capabilities"]["textDocument"];
        for key in [
            "completion",
            "definition",
            "hover",
            "publishDiagnostics",
            "synchronization",
        ] {
            assert!(td[key].is_object(), "{key} declared: {p}");
        }
        assert_eq!(
            td["completion"]["completionItem"]["snippetSupport"], true,
            "snippets are flattened by `strip_snippet`, so accepting them is honest"
        );
        assert_eq!(
            td["hover"]["contentFormat"],
            json!(["markdown", "plaintext"])
        );
        assert_eq!(p["capabilities"]["window"]["workDoneProgress"], true);
        // The two server requests answered by method are the two declared for here.
        assert_eq!(p["capabilities"]["workspace"]["workspaceFolders"], true);
        assert_eq!(p["capabilities"]["workspace"]["configuration"], true);
    }

    /// Which notifications reach the editor, which reach the log, and which are dropped.
    #[test]
    fn a_notification_is_routed_by_method() {
        let note = server_notification(
            "window/showMessage",
            &json!({ "type": 3, "message": "indexing" }),
        );
        assert!(
            matches!(&note, Some(ServerNote::Show(t)) if t == "indexing"),
            "showMessage is for the operator: {note:?}"
        );
        let note = server_notification(
            "window/logMessage",
            &json!({ "type": 1, "message": "crates not found" }),
        );
        assert!(
            matches!(&note, Some(ServerNote::Log(t)) if t == "crates not found"),
            "logMessage is for the log: {note:?}"
        );
        match server_notification(
            "textDocument/publishDiagnostics",
            &json!({ "uri": "file:///a.rs", "diagnostics": [ { "message": "boom" } ] }),
        ) {
            Some(ServerNote::Diagnostics { uri, diags }) => {
                assert_eq!(uri, "file:///a.rs");
                assert_eq!(diags.len(), 1);
            }
            other => panic!("diagnostics expected, got {other:?}"),
        }
        // A message with no text is still a message; an unknown method is nothing.
        assert!(
            matches!(server_notification("window/showMessage", &Value::Null),
                Some(ServerNote::Show(t)) if t.is_empty())
        );
        assert!(server_notification("$/progress", &json!({})).is_none());
        assert!(server_notification("textDocument/didSave", &json!({})).is_none());
    }

    /// Closing a document is said to the server, not just implied by the client going
    /// away: a reopened file must not become a second document with the same URI.
    #[test]
    fn did_close_says_the_document_is_gone() {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let (_, rx) = mpsc::channel();
        let mut client = test_client(rx, buf.clone());
        client.initialized = true;
        client.doc_uri = Some("file:///tmp/x.rs".into());
        client.did_close();
        let written = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        assert!(
            written.contains("\"method\":\"textDocument/didClose\""),
            "got: {written}"
        );
        assert!(written.contains("file:///tmp/x.rs"), "got: {written}");
        // The goodbye is off the caller's thread now, but it still writes into `buf`.
        client.initialized = false;

        // Before the handshake the server has no document to close.
        let buf2 = Arc::new(Mutex::new(Vec::new()));
        let (_, rx2) = mpsc::channel();
        let mut before = test_client(rx2, buf2.clone());
        before.doc_uri = Some("file:///tmp/x.rs".into());
        before.did_close();
        assert!(
            buf2.lock().unwrap().is_empty(),
            "no didClose before initialize"
        );
    }

    /// The goodbye waits up to 2 s for an answer `cat` never sends. It used to wait on the
    /// caller, and the caller is the thread that draws the screen: a wedged server cost two
    /// frozen seconds every time a buffer changed language or a stale handshake landed.
    #[test]
    fn shutdown_does_not_wait_for_the_server_on_the_caller_s_thread() {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let (_, rx) = mpsc::channel();
        let mut client = test_client(rx, buf.clone());
        client.initialized = true;
        let t = std::time::Instant::now();
        client.shutdown();
        assert!(
            t.elapsed() < Duration::from_millis(500),
            "shutdown held the caller for {:?}",
            t.elapsed()
        );
        // The request itself still goes out before the call returns, and a second call
        // says nothing: the child is already handed over.
        let written = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        assert!(
            written.contains("\"method\":\"shutdown\""),
            "got: {written}"
        );
        client.shutdown();
        assert_eq!(buf.lock().unwrap().len(), written.len());
    }

    #[test]
    fn text_end_single_line() {
        assert_eq!(text_end("abc"), (0, 3));
        assert_eq!(text_end(""), (0, 0));
    }

    #[test]
    fn text_end_trailing_newline() {
        // "a𝕏" is 3 chars / 4 UTF-16 units; the trailing \n makes an empty
        // final line, so the text ends at {line:2, character:0}.
        assert_eq!(text_end("a𝕏\nb\n"), (2, 0));
    }

    #[test]
    fn text_end_astral_last_line() {
        // 𝕏 is one char but 2 UTF-16 code units.
        assert_eq!(text_end("a𝕏"), (0, 3));
    }

    // A test client whose writes land in `buf` instead of a server's stdin: `cat` never
    // reads its pipe, and `initialized: false` keeps Drop from sending a shutdown request.
    struct SharedBuf(Arc<Mutex<Vec<u8>>>);

    impl Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn test_client(rx: mpsc::Receiver<LspEvent>, buf: Arc<Mutex<Vec<u8>>>) -> LspClient {
        let child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let (_def_tx, def_rx) = mpsc::channel();
        LspClient {
            child: Some(child),
            stdin: Box::new(SharedBuf(buf)),
            next_id: 1,
            pending: Arc::new(Mutex::new(HashMap::new())),
            async_ids: Arc::new(Mutex::new(HashMap::new())),
            def_rx,
            rx,
            state: Arc::new(ServerState::new("test-server".into())),
            root_uri: "file:///tmp".into(),
            doc_uri: None,
            doc_path: None,
            doc_version: 1,
            sent_end: (0, 0),
            sync: SyncKind::Full,
            initialized: false,
            lang: Lang::Rust,
        }
    }

    #[test]
    fn poll_responds_to_server_request() {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let (tx, rx) = mpsc::channel();
        tx.send(LspEvent::ServerRequest {
            id: 5,
            method: "x".into(),
            params: Value::Null,
        })
        .unwrap();
        let mut client = test_client(rx, buf.clone());

        let out = client.poll();
        assert!(out.is_empty(), "server requests are answered, not surfaced");
        let written = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        assert!(written.contains("\"id\":5"), "got: {written}");
        assert!(written.contains("\"result\":null"), "got: {written}");

        // Empty rx afterwards: poll drains nothing and writes nothing.
        let len = buf.lock().unwrap().len();
        assert!(client.poll().is_empty());
        assert_eq!(buf.lock().unwrap().len(), len);

        // A configuration request is answered by method, on the way through poll.
        tx.send(LspEvent::ServerRequest {
            id: 6,
            method: "workspace/configuration".into(),
            params: json!({ "items": [ { "section": "a" }, { "section": "b" } ] }),
        })
        .unwrap();
        assert!(client.poll().is_empty());
        let written = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        assert!(
            written.contains("\"result\":[null,null]"),
            "one answer per item: {written}"
        );
    }

    /// The answer each server-request method gets. `null` for everything is what the
    /// first client did, and it is the wrong shape for three of them.
    #[test]
    fn a_server_request_is_answered_by_method() {
        let folders = json!([{ "uri": "file:///proj", "name": "proj" }]);
        // A registration answers with an empty result, not a null the server reads
        // as a failure.
        assert_eq!(
            server_response("client/registerCapability", &json!({}), &folders),
            json!([])
        );
        assert_eq!(
            server_response("client/unregisterCapability", &json!({}), &folders),
            json!([])
        );
        // Configuration: one result per requested item, in order.
        assert_eq!(
            server_response(
                "workspace/configuration",
                &json!({ "items": [ { "section": "a" }, { "section": "b" }, { "section": "c" } ] }),
                &folders
            ),
            json!([null, null, null])
        );
        assert_eq!(
            server_response("workspace/configuration", &json!({}), &folders),
            json!([])
        );
        // Workspace folders: the ones we declared, not a null that says none exist.
        assert_eq!(
            server_response("workspace/workspaceFolders", &Value::Null, &folders),
            folders
        );
        // Anything else keeps the null that already satisfied it.
        assert_eq!(
            server_response("$/cancelRequest", &json!({ "id": 3 }), &folders),
            Value::Null
        );
        assert_eq!(
            server_response("window/workDoneProgress/create", &json!({}), &folders),
            Value::Null
        );
    }

    #[test]
    fn path_uri() {
        assert_eq!(path_to_uri(Path::new("/tmp/x.rs")), "file:///tmp/x.rs");
    }

    /// Where a server is looked for: `PATH` first and in order, then the directories a tool
    /// manager installs into, which is what makes `gopls` reachable from a process with no
    /// shell.
    #[test]
    fn a_server_is_found_on_the_path_and_then_in_the_tool_managers_directories() {
        // The real HOME, because what is asserted about the fallbacks is where this
        // machine installs: a fabricated one has nothing under it, and the rule (only
        // directories that exist are searched) would then hold vacuously.
        let home = std::env::var_os("HOME");
        let dirs = search_dirs(
            Some(std::ffi::OsString::from("/first:/second")),
            home.clone(),
        );
        // PATH in order, and first.
        assert_eq!(dirs[0], Path::new("/first"));
        assert_eq!(dirs[1], Path::new("/second"));
        // Then the fallbacks, under HOME, exactly where they exist.
        let home = PathBuf::from(home.expect("HOME"));
        for sub in [
            ".local/bin",
            ".cargo/bin",
            ".local/share/mise/shims",
            "go/bin",
        ] {
            let want = home.join(sub);
            assert_eq!(
                dirs.contains(&want),
                want.is_dir(),
                "{sub} is searched exactly where it is installed: {dirs:?}"
            );
        }
        // A `PATH` that already names one is not searched twice.
        let local = home.join(".local/bin");
        if local.is_dir() {
            let again = search_dirs(
                Some(std::ffi::OsString::from(
                    local.to_string_lossy().into_owned(),
                )),
                Some(home.clone().into_os_string()),
            );
            assert_eq!(
                again.iter().filter(|d| **d == local).count(),
                1,
                "{again:?}"
            );
        }
        // No HOME at all: PATH and nothing else.
        assert_eq!(
            search_dirs(Some(std::ffi::OsString::from("/only")), None),
            vec![Path::new("/only").to_path_buf()]
        );
        assert!(search_dirs(None, None).is_empty());
    }

    /// A Go file gets diagnostics from gopls, the same end-to-end shape as the
    /// rust-analyzer test: a module with a type error, the server spawned the way an open
    /// buffer spawns it. `cargo test -- --ignored go_diagnostics_flow`.
    #[test]
    #[ignore = "spawns gopls: slow + env-dependent (run with -- --ignored)"]
    fn go_diagnostics_flow() {
        let bin = find_bin("gopls");
        if bin == "gopls" {
            eprintln!("skip: gopls not found");
            return;
        }
        let base = std::env::temp_dir().join(format!("rano_goplslflow_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("go.mod"), "module d\n\ngo 1.21\n").unwrap();
        let doc = base.join("main.go");
        let broken = "package main\n\nfunc main() {\n\tvar x string = 1\n\t_ = x\n}\n";
        std::fs::write(&doc, broken).unwrap();

        let mut client = LspClient::spawn(Lang::Go, &base, &doc, broken).expect("spawn gopls");

        let mut saw_error = false;
        for _ in 0..300 {
            for e in client.poll() {
                if let LspEvent::Diagnostics { diags, .. } = e
                    && diags.iter().any(|d| d.severity == 1)
                {
                    saw_error = true;
                }
            }
            if saw_error {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(saw_error, "expected a type-error diagnostic from gopls");

        client.shutdown();
        std::fs::remove_dir_all(&base).ok();
    }

    // End-to-end: spawn rust-analyzer and confirm the initial analysis yields a
    // type-error diagnostic. It pushes once at open, not after `didChange`, so this
    // asserts the report at open. Skips when the server is absent.
    #[test]
    #[ignore] // spawns rust-analyzer: slow + env-dependent (run with -- --ignored)
    fn rust_diagnostics_flow() {
        let bin = find_bin("rust-analyzer");
        if bin == "rust-analyzer" {
            eprintln!("skip: rust-analyzer not found");
            return;
        }
        let base = std::env::temp_dir().join(format!("rano_lspflow_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let src = base.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            base.join("Cargo.toml"),
            "[package]\nname=\"d\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
        )
        .unwrap();
        let doc = src.join("main.rs");
        let broken = "fn main() {\n    let x: String = 1;\n}\n";
        std::fs::write(&doc, broken).unwrap();

        let mut client =
            LspClient::spawn(Lang::Rust, &base, &doc, broken).expect("spawn rust-analyzer");

        // The initial diagnostics should include a type error.
        let mut saw_error = false;
        for _ in 0..200 {
            for e in client.poll() {
                if let LspEvent::Diagnostics { diags, .. } = e
                    && diags.iter().any(|d| d.severity == 1)
                {
                    saw_error = true;
                }
            }
            if saw_error {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(
            saw_error,
            "expected a type-error diagnostic from rust-analyzer"
        );

        client.shutdown();
        std::fs::remove_dir_all(&base).ok();
    }

    // ---------- a server that stops ----------

    /// What the client said to the editor, as text. Total over the events, so one added
    /// later cannot be forgotten here.
    fn describe(events: Vec<LspEvent>) -> Vec<String> {
        events
            .into_iter()
            .map(|e| match e {
                LspEvent::ShowMessage(t) => t,
                LspEvent::ServerGone(t) => t,
                LspEvent::Diagnostics { .. } => "diagnostics".into(),
                LspEvent::Completion { .. } => "completion".into(),
                LspEvent::ServerRequest { .. } => "request".into(),
            })
            .collect()
    }

    /// Drain the client for `window` as text: the reader has a thread of its own, and a
    /// loaded box is slow rather than wrong.
    fn said_over(client: &mut LspClient, window: Duration) -> Vec<String> {
        let deadline = std::time::Instant::now() + window;
        let mut said = Vec::new();
        loop {
            said.extend(describe(client.poll()));
            if std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        said
    }

    /// A client on `child`, wired the way `spawn` wires a real server: the real stderr pump
    /// and the real reader thread, so an EOF here is the process's own.
    fn client_on(mut child: Child, name: &str) -> LspClient {
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let state = Arc::new(ServerState::new(name.into()));
        if let Some(stderr) = child.stderr.take() {
            spawn_stderr(stderr, state.clone());
        }
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let async_ids = Arc::new(Mutex::new(HashMap::new()));
        let (tx, rx) = mpsc::channel();
        let (def_tx, def_rx) = mpsc::channel();
        spawn_reader(
            stdout,
            pending.clone(),
            async_ids.clone(),
            state.clone(),
            tx,
            def_tx,
        );
        LspClient {
            child: Some(child),
            stdin: Box::new(BufWriter::new(stdin)),
            next_id: 1,
            pending,
            async_ids,
            def_rx,
            rx,
            state,
            root_uri: "file:///tmp".into(),
            doc_uri: Some("file:///tmp/x.rs".into()),
            doc_path: Some(PathBuf::from("/tmp/x.rs")),
            doc_version: 1,
            sent_end: (0, 0),
            sync: SyncKind::Full,
            initialized: false,
            lang: Lang::Rust,
        }
    }

    /// A real child that speaks just enough LSP to be believed: it waits for the initialize
    /// request, answers it, says `stderr_line` when one is given, and then runs `then`.
    fn spawn_fixture(stderr_line: Option<&str>, then: &str) -> LspClient {
        let body = r#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}"#;
        // The `read` holds the answer back until the request is on the wire, so it cannot
        // arrive before the id it answers is registered.
        let mut script = format!(
            "read -r _; printf 'Content-Length: {}\\r\\n\\r\\n{}';",
            body.len(),
            body
        );
        if let Some(line) = stderr_line {
            script.push_str(&format!(" printf '%s\\n' '{line}' >&2;"));
        }
        script.push(' ');
        script.push_str(then);
        let child = Command::new("sh")
            .arg("-c")
            .arg(script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn the fixture server");
        client_on(child, "fixture-lsp")
    }

    /// A handshaked client on a fixture that has already stopped.
    fn client_on_a_dying_child(stderr_line: Option<&str>) -> LspClient {
        let mut client = spawn_fixture(stderr_line, "exit 3");
        client
            .handshake("fn main() {}\n")
            .expect("the fixture answers initialize");
        client
    }

    /// The row: `read_message` returns `None` at EOF, the reader's loop ends, and nothing
    /// is told. A dead server is then the same silence as a slow one, and the operator
    /// waits out every deadline without ever hearing why.
    #[test]
    fn a_dying_server_is_noticed_and_said() {
        let mut client = client_on_a_dying_child(Some("fixture: out of memory"));
        assert!(
            client.initialized,
            "the fixture's initialize answer was taken"
        );
        assert_eq!(
            said_over(&mut client, Duration::from_secs(1)),
            vec!["LSP: fixture-lsp stopped (last stderr: fixture: out of memory)".to_string()],
            "one notice, naming the server and its last word"
        );
    }

    /// Nothing is asked of a server that is gone: the death is the answer at once, not a
    /// silence held for the deadline.
    #[test]
    fn a_request_to_a_dead_server_fails_at_once_with_the_death() {
        let mut client = client_on_a_dying_child(Some("fixture: out of memory"));
        let said = said_over(&mut client, Duration::from_secs(1));
        let death = said.first().cloned().expect("the death was said");
        // The two fire-and-forget requests send nothing, so nothing waits for an answer.
        assert_eq!(
            client.request_completion("file:///tmp/x.rs", 0, 0),
            None,
            "a completion request to a dead server is not sent"
        );
        assert_eq!(
            client.request_definition("file:///tmp/x.rs", 0, 0),
            None,
            "a definition request to a dead server is not sent"
        );
        let started = std::time::Instant::now();
        let err = client
            .references("file:///tmp/x.rs", 0, 0, Duration::from_secs(20))
            .unwrap_err();
        let took = started.elapsed();
        assert_eq!(err, death, "the death is the answer, not a timeout");
        assert!(
            took < Duration::from_secs(1),
            "nor was the 20 s deadline spent: {took:?}"
        );
    }

    /// An answer already in the channel is the answer even when the death is recorded: the
    /// reader sends the reply before it records the stop, so a server that stopped right
    /// after answering must not turn a reply that arrived into "stopped".
    #[test]
    fn an_answer_in_hand_beats_a_recorded_death() {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let (_tx, rx) = mpsc::channel();
        let mut client = test_client(rx, buf);
        *client.state.dead.lock().unwrap() = Some("LSP: test-server stopped".to_string());
        let (tx, rx) = mpsc::channel();
        tx.send(json!({"capabilities": {}})).unwrap();
        let got = client.wait(1, rx, Duration::from_secs(1));
        assert!(
            got.is_ok(),
            "the answer that had already arrived lost to the death: {got:?}"
        );
        assert!(got.unwrap().get("capabilities").is_some());
    }

    /// A server that said nothing on its way out is still a server that stopped, and the
    /// message says so rather than trailing off.
    #[test]
    fn a_dead_server_with_nothing_on_stderr_says_so() {
        let state = ServerState::new("clangd".into());
        assert_eq!(
            death_message(&state),
            "LSP: clangd stopped with nothing on stderr"
        );
        // A blank line is a line the tail keeps and a message cannot use.
        state.log.lock().unwrap().record("   ");
        assert_eq!(
            death_message(&state),
            "LSP: clangd stopped with nothing on stderr"
        );
        state
            .log
            .lock()
            .unwrap()
            .record("clangd: no compile_commands.json");
        assert_eq!(
            death_message(&state),
            "LSP: clangd stopped (last stderr: clangd: no compile_commands.json)"
        );

        // End to end, on a real child that stops without a word.
        let mut client = client_on_a_dying_child(None);
        assert_eq!(
            said_over(&mut client, Duration::from_secs(1)),
            vec!["LSP: fixture-lsp stopped with nothing on stderr".to_string()]
        );
    }

    /// The last line a server says can land after its stdout is gone: the stderr pipe is
    /// closed by the same exit but read by another thread, so a message built the moment the
    /// stream ends carries the line before the last.
    #[test]
    fn a_death_message_waits_for_the_last_stderr_line() {
        // The stderr write comes from a child left behind, after the shell itself has
        // exited: stdout is at EOF at once, stderr is open for another 100 ms.
        let mut client = spawn_fixture(
            None,
            "( sleep 0.1; printf 'late: out of memory\\n' >&2 ) >/dev/null & exit 3",
        );
        client
            .handshake("fn main() {}\n")
            .expect("the fixture answers initialize");
        assert_eq!(
            said_over(&mut client, Duration::from_secs(1)),
            vec!["LSP: fixture-lsp stopped (last stderr: late: out of memory)".to_string()],
            "the message is for the server's last word, not the one before it"
        );
    }

    /// The false positive that would annoy the operator most: closing a file is a goodbye,
    /// not a crash, and the reader sees the same EOF either way.
    #[test]
    fn a_shutdown_is_not_a_death() {
        // The polite goodbye: its kill lands 2 s later off the caller's thread, and both
        // pipes close with that kill, which is the EOF to keep quiet about. `exec` so the
        // process we kill is the one holding them: a `sh` that forks `sleep` leaves the
        // pipes open in the orphan and there is no EOF at all.
        let mut client = spawn_fixture(None, "exec sleep 30");
        client
            .handshake("fn main() {}\n")
            .expect("the fixture answers initialize");
        client.shutdown();
        assert!(client.child.is_none(), "the process was handed over");
        assert_eq!(
            said_over(&mut client, Duration::from_secs(3)),
            Vec::<String>::new(),
            "a server we took down did not die on us"
        );

        // A client whose handshake never finished is killed at once, and that EOF is ours
        // too: the flag is set before the process is taken down, not after.
        let child = Command::new("sh")
            .arg("-c")
            .arg("exec sleep 30")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn a silent child");
        let mut unfinished = client_on(child, "fixture-lsp");
        unfinished.shutdown();
        assert_eq!(
            said_over(&mut unfinished, Duration::from_millis(300)),
            Vec::<String>::new(),
            "a kill before the handshake was ours too"
        );
    }
}
