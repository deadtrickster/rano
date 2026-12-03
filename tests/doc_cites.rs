//! Every `src/file.rs:N` cite in the repo's markdown, checked against the line it names.
//!
//! A cite is checked twice: the file must exist and the line must be inside it, and the
//! identifier the prose writes beside the cite must appear on that line - or anywhere inside a
//! cited range, since a range often opens on a comment or a blank. Fenced diagram rows are
//! parsed like any other line of the file: a re-point pass that skipped them is how eighteen
//! cites went stale in `ARCHITECTURE.md` while the file read as verified.
//!
//! The identifier is sought over the cite's whole Markdown block, because these docs hard-wrap:
//! "`Buffer` uses `Rows`" ends one line and the cite for it opens the next. The scan stops at
//! the block's edge - a blank line, a heading, a table row, a fence, or a new list item - and
//! never borrows across one. In Markdown a new `-` bullet is a new statement, so a number
//! written in item B checked against a name written in item A is a false pass, which is worse
//! than a hole: a hole is countable, a false pass is counted as a success.
//!
//! A cite whose symbol the scan does not reach is never bucketed by count alone. Every one is
//! listed, by name, with the text it sits in and the reason it was not checked. A bare "N for
//! file and line only" is how two rounds printed `0 stale` over documents that were 45% stale:
//! the number described the scanner's reach and read as a claim about the documents. Run with
//! `-- --nocapture` to see the report; a green run still prints it.
//!
//! A walk that finds no `.rs` file, no markdown, or no cite must fail rather than pass quietly: a
//! green over zero files is indistinguishable from a green over correct documents. `RANO_CITE_ROOT`
//! names the tree and every run prints it, so a wrong root is a line of output, not a silence.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Why a cite was not checked against an identifier. Every one of these is a rule that turns a
/// check off, so each is counted and every cite it turned off is printed by name.
const NO_NAME: &str = "nothing backticked sits before it in its block";
const FOREIGN_CITE: &str = "another cite is nearer than any name, and that name is spent on it";
const SENTENCE: &str = "a sentence ends between it and the nearest name";
const CLAUSE: &str = "a dash clause sits between it and the nearest name";
/// The 40 here is `MAX_GAP`, kept in step by hand so the reason reads as prose.
const TOO_FAR: &str = "more than 40 characters of prose sit between it and the nearest name";
const NOT_A_NAME: &str = "every span before it is a path or an expression, not a symbol";
const NAMED_AFTER: &str = "its parenthetical names a symbol after the number, so which name the \
    number belongs to is not written";
const ROW_NONE: &str = "a drawn row names no symbol";
const ROW_SIGNAL: &str = "a drawn row opens on a signal or a constant, not a call";
const GROUP_SHORT: &str = "its group cites more lines than the prose names symbols, so which \
    number is which is not written";

/// The words a diagram row can open with that name no symbol: the row's meaning starts one
/// word along, so a token followed by neither `:` nor `(` is not the row's symbol either.
const STOP: &[&str] = &[
    "the", "a", "an", "if", "no", "every", "each", "and", "or", "then", "of", "in", "on", "to",
    "it", "is", "as", "by", "for", "with", "from", "when", "into", "out", "this", "not",
];

/// How much prose may sit between the identifier a doc names and the cite it names it for.
/// Wider than a space, for `CHUNK` of 1024 rows (`src/rows.rs:20`); narrow enough that an
/// unrelated earlier symbol is not pulled in.
const MAX_GAP: usize = 40;

/// Backticked value words. They are what a line returns, not what it is, and a cite checked
/// against one would pass almost anywhere in the file.
const VALUES: &[&str] = &["None", "Some", "Ok", "Err", "true", "false", "self", "Self"];

/// What the prose in reach of a cite names, and why it does not when it does not.
#[derive(Clone)]
struct Reach {
    /// The names, nearest first. A group of cites takes them in document order, so the last of
    /// these belongs to the first cite.
    idents: Vec<String>,
    /// Why nothing was found, when nothing was: reported verbatim beside the cite, because a
    /// rule that turns a check off has to say so.
    why: &'static str,
}

impl Reach {
    fn none(why: &'static str) -> Reach {
        Reach {
            idents: Vec::new(),
            why,
        }
    }
}

/// Whether a line opens a block of its own: a list item, numbered or bulleted. Markdown starts
/// a new block there even with no blank line above it, so a cite written in one item may not
/// borrow the name another item named. That would pass, and a pass that means nothing is the
/// failure this file exists to prevent.
fn starts_item(line: &str) -> bool {
    let t = line.trim_start();
    let rest = match t.strip_prefix(['-', '*', '+']) {
        Some(r) => r,
        None => {
            let digits = t.len() - t.trim_start_matches(|c: char| c.is_ascii_digit()).len();
            if digits == 0 {
                return false;
            }
            &t[digits..]
        }
    };
    rest.starts_with(' ') || rest.starts_with('\t') || rest.is_empty()
}

/// Whether the line above closes the block: a blank, a heading, a table row, a fence, a rule. A
/// heading is only its own text and a table states one thing per row, so neither carries a name
/// down to the line below it.
fn ends_block(prev: &str) -> bool {
    let p = prev.trim_start();
    p.is_empty()
        || p.starts_with('#')
        || p.starts_with('|')
        || p.starts_with("```")
        || p.starts_with("---")
        || p.starts_with("***")
        || p.starts_with("___")
}

/// The block line `n` sits in: where it starts, and its lines joined with a space, since
/// hard-wrapped prose is one sentence. The line's own text sits at the end of the join, so an
/// offset on the line maps onto the block by `block.len() - line.len() + offset`.
fn block_of(lines: &[&str], n: usize) -> (usize, String) {
    let mut s = n;
    while s > 0 && !ends_block(lines[s - 1]) && !starts_item(lines[s]) {
        s -= 1;
    }
    (s, lines[s..=n].join(" "))
}

/// Names the tree the guard reads: `CARGO_MANIFEST_DIR` is baked in at compile time, so a binary
/// left in a shared target dir can outlive the worktree it names. Unset means that dir, as before.
const ROOT_ENV: &str = "RANO_CITE_ROOT";

/// The env var if it is set, else the build's manifest dir - cached by `root()` for the whole
/// process, so a test cannot set the var without deciding it for a sibling on another thread.
fn root_from(env: Option<std::ffi::OsString>) -> PathBuf {
    match env {
        Some(at) => PathBuf::from(at),
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR")),
    }
}

fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| root_from(std::env::var_os(ROOT_ENV)))
}

/// The markdown a reader takes as a claim about this tree. `docs/review/` is deliberately not
/// here: a review is a dated record of what was in the tree when it ran, so a stale cite in one
/// is evidence rather than a promise.
///
/// Both named documents must be there. A root with a `docs/` and no `ARCHITECTURE.md` is the
/// wrong root, and checking the documents that happen to be under it would say `0 stale` about
/// the ones that are not.
fn md_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for name in ["ARCHITECTURE.md", "TODO.md"] {
        let p = root.join(name);
        assert!(
            p.is_file(),
            "{} is not there, so {} is not the tree this guard reads",
            p.display(),
            root.display()
        );
        out.push(p);
    }
    let docs = root.join("docs");
    let mut found: Vec<PathBuf> = std::fs::read_dir(&docs)
        .unwrap_or_else(|e| panic!("{}: {e}", docs.display()))
        .map(|e| e.expect("a readable directory entry").path())
        .filter(|p| p.extension().is_some_and(|e| e == "md"))
        .collect();
    found.sort();
    out.extend(found);
    out
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_path_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'/' | b'-')
}

/// A span that is only a path names a module, not a symbol: `(`src/letibot.rs:1`)` says where
/// the module starts and nothing in the file can be checked against it.
fn is_a_path(s: &str) -> bool {
    let Some((stem, ext)) = s.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && !ext.is_empty()
        && matches!(ext, "rs" | "md" | "toml" | "sh" | "py" | "json")
        && stem
            .bytes()
            .all(|b| is_ident_byte(b) || matches!(b, b'/' | b'-'))
}

/// The symbol a backticked span names: `Buffer::insert_char` is `insert_char`, `impl Editor` is
/// `Editor`, `begin_action(Insert, ...)` is `begin_action`, and a type expression such as
/// `UndoStep.before/after: Vec<Vec<char>>` is its own leading name.
fn ident_of(span: &str) -> Option<String> {
    let s = span.trim();
    // A span that opens on punctuation is an expression - `&[Vec<char>]`, `[from, size)` - and
    // the name the prose means is the one written before it. A span carrying a `/` is a path or
    // a glob (`docs/*.md` is not a symbol called `md`), and no Rust name holds one either.
    if s.is_empty()
        || s.contains('/')
        || is_a_path(s)
        || !s.starts_with(|c: char| c.is_alphanumeric() || c == '_')
    {
        return None;
    }
    let s = match s.find('(') {
        Some(i) if s.ends_with(')') => s[..i].trim_end(),
        _ => s,
    };
    // A span of several words names prose - a command line, a sentence - not a symbol.
    if s.contains(' ') && !s.contains("::") && !s.contains(": ") && !s.starts_with("impl ") {
        return None;
    }
    let words: Vec<&str> = s
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
        .collect();
    let pick = if s.contains("::") {
        // Keep the qualifier: `Buffer::text` cut down to `text` is a word any prose holds.
        Some(s)
    } else if s.contains(": ") || s.contains('<') {
        words.first().copied()
    } else {
        words.last().copied()
    };
    let picked = pick?.to_string();
    // A value word is not a name worth checking: `None` sits on nearly every line of Rust, so a
    // cite "verified" against it verifies nothing and the prose's real subject, written one span
    // further back, goes unread. The scan goes on past it.
    if VALUES.contains(&picked.as_str()) {
        return None;
    }
    (picked.len() >= 2).then_some(picked)
}

/// Whether `line` names `want`, as a whole token.
///
/// A qualified name is a precise claim and has to be met by code: `Buffer::text` counts where
/// the line writes `Buffer::text` or its own member `text`, and a comment saying "the typed
/// text" is neither. A bare symbol may be met by the comment on the line, because a cite that
/// points at the note explaining the thing - `ADOPT_BUDGET` at the adoption it bounds - is a
/// true cite, and the note is where a reader would be sent.
fn names(line: &str, want: &str) -> bool {
    let code = match line.find("//") {
        Some(i) => &line[..i],
        None => line,
    };
    match want.rsplit_once("::") {
        Some((_, member)) => has_token(code, want) || has_token(code, member),
        None => has_token(line, want),
    }
}

/// `want` standing alone: not `text` inside `typing_text`, and `::` or `:` on either side is a
/// boundary, so `search::Matcher` is found in `search::Matcher::regex`.
fn has_token(hay: &str, want: &str) -> bool {
    let b = hay.as_bytes();
    let mut from = 0;
    while let Some(off) = hay[from..].find(want) {
        let at = from + off;
        let end = at + want.len();
        let before = at == 0 || !is_ident_byte(b[at - 1]);
        let after = end >= b.len() || !is_ident_byte(b[end]);
        if before && after {
            return true;
        }
        from = at + 1;
    }
    false
}

/// A span that is itself a cite - `src/exec.rs:12`, `:201` - names no identifier: the next
/// span back is the one the prose paired with the cite in front of it.
fn is_a_cite_span(s: &str) -> bool {
    if s.contains(".rs:") {
        return true;
    }
    let rest = s.trim_start_matches(':');
    rest.len() < s.len() && rest.starts_with(|c: char| c.is_ascii_digit())
}

/// One cite as written: where it sits on the line, the file it names, and the line or the
/// range of lines in it. The three forms the docs use are a path with a line, a backticked
/// `:201` continuing the file the last cite named, and a `(758)` on a drawn row.
struct Raw {
    /// The byte range the cite occupies, its own backticks included where it has them.
    from: usize,
    to: usize,
    /// The same range without those backticks: what a reader sees as the cite itself.
    body: (usize, usize),
    path: String,
    first: usize,
    last: usize,
}

/// `123` or `123-456` at `at`, and the index just past it.
fn numbers(b: &[u8], at: usize) -> Option<(usize, usize, usize)> {
    let mut i = at;
    let mut first = 0usize;
    let mut digits = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        first = first * 10 + (b[i] - b'0') as usize;
        digits += 1;
        i += 1;
    }
    if digits == 0 {
        return None;
    }
    let mut last = first;
    if i + 1 < b.len() && b[i] == b'-' && b[i + 1].is_ascii_digit() {
        i += 1;
        last = 0;
        while i < b.len() && b[i].is_ascii_digit() {
            last = last * 10 + (b[i] - b'0') as usize;
            i += 1;
        }
    }
    Some((first, last, i))
}

/// Every cite on one line, in the order it is written. `last_path` is the file's, not the
/// line's: a TODO row that names `src/editor.rs:71-77` and then writes `:1338`, `:1418` is two
/// more lines of that same file, and reading them only where the path sits on the same line is
/// the shape keyed on one shape that missed eighteen cites in the first place.
fn scan(line: &str, last_path: &mut String) -> Vec<Raw> {
    let b = line.as_bytes();
    let mut out: Vec<Raw> = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i..].starts_with(b".rs:") {
            let mut s = i;
            while s > 0 && is_path_byte(b[s - 1]) {
                s -= 1;
            }
            if let Some((first, last, end)) = numbers(b, i + 4) {
                let (mut from, mut to) = (s, end);
                if s > 0 && b[s - 1] == b'`' && b.get(end) == Some(&b'`') {
                    from -= 1;
                    to += 1;
                }
                *last_path = line[s..i + 3].to_string();
                out.push(Raw {
                    from,
                    to,
                    body: (s, end),
                    path: last_path.clone(),
                    first,
                    last,
                });
                i = end;
                continue;
            }
        }
        // `:201` - the same file, another line, as a parenthetical list of cites writes it.
        if b[i] == b'`'
            && b.get(i + 1) == Some(&b':')
            && !last_path.is_empty()
            && let Some((first, last, end)) = numbers(b, i + 2)
            && b.get(end) == Some(&b'`')
        {
            out.push(Raw {
                from: i,
                to: end + 1,
                body: (i + 1, end),
                path: last_path.clone(),
                first,
                last,
            });
            i = end + 1;
            continue;
        }
        // `(758)` - the second line of the row's own file, nothing but spaces between them.
        if b[i] == b'(' && !out.is_empty() {
            let prev_end = out[out.len() - 1].to;
            if b[prev_end..i].iter().all(|c| *c == b' ')
                && let Some((first, last, end)) = numbers(b, i + 1)
                && b.get(end) == Some(&b')')
            {
                out.push(Raw {
                    from: i,
                    to: end + 1,
                    body: (i, end + 1),
                    path: last_path.clone(),
                    first,
                    last,
                });
                i = end + 1;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// The cite groups of one line: cites printed side by side, with nothing between them but
/// backticks and separators, are one group. A group names its symbols in the order it cites
/// them - `begin`/`ingest` (`src/rows.rs:132`, `:149`) - and `check` pairs them that way.
fn groups(line: &str, raws: &[Raw]) -> Vec<Vec<usize>> {
    let mut out: Vec<Vec<usize>> = Vec::new();
    for (n, r) in raws.iter().enumerate() {
        let joined = match out.last() {
            Some(g) => {
                let prev = &raws[*g.last().unwrap()];
                let between = &line[prev.body.1..r.body.0];
                between.bytes().all(|c| !c.is_ascii_alphanumeric())
            }
            None => false,
        };
        if joined {
            out.last_mut().unwrap().push(n);
        } else {
            out.push(vec![n]);
        }
    }
    out
}

/// The names in reach before `prefix`'s end, nearest first, each reachable from the next across
/// prose only - and, when nothing is, the reason. The scan stops at another cite rather than
/// reach past it: a name written before one cite is spent on that cite, and attributing it to a
/// later one is a pass that verifies nothing.
fn spans_before(prefix: &str) -> Reach {
    let marks: Vec<usize> = prefix.match_indices('`').map(|(i, _)| i).collect();
    let mut spans = Vec::new();
    let mut k = 0;
    while k + 1 < marks.len() {
        let (open, close) = (marks[k], marks[k + 1]);
        spans.push((open, close, prefix[open + 1..close].to_string()));
        k += 2;
    }
    spans.reverse();
    let mut out = Vec::new();
    let mut why = NO_NAME;
    let mut saw_a_span = false;
    let mut cursor = prefix.len();
    for (open, close, text) in spans {
        if out.len() >= 4 {
            break;
        }
        let gap = &prefix[close + 1..cursor];
        let ends_a_sentence = gap
            .as_bytes()
            .windows(2)
            .any(|w| matches!(w[0], b'.' | b';' | b'!' | b'?') && w[1] == b' ');
        if gap.contains(".rs:") || gap.contains("`:") || is_a_cite_span(&text) {
            why = FOREIGN_CITE;
            break;
        }
        if gap.len() > MAX_GAP {
            why = TOO_FAR;
            break;
        }
        if ends_a_sentence {
            why = SENTENCE;
            break;
        }
        if gap.contains(" - ") {
            why = CLAUSE;
            break;
        }
        saw_a_span |= !text.trim().is_empty();
        if let Some(id) = ident_of(&text) {
            out.push(id);
        }
        cursor = open;
    }
    if out.is_empty() && saw_a_span && why == NO_NAME {
        why = NOT_A_NAME;
    }
    Reach { idents: out, why }
}

/// The symbol a drawn row names: its first token that is followed by `:` or `(`, so
/// `terminal.size(); resize` is `size` and `the --server requests` names nothing this row can
/// be checked against. A row that opens on an all-caps token reports why, rather than reading
/// as a row whose cite was checked.
fn row_reach(row: &str) -> Reach {
    let b = row.as_bytes();
    let mut i = 0;
    let mut signal = false;
    while i < b.len() {
        if !is_ident_start(b[i]) {
            i += 1;
            continue;
        }
        let s = i;
        while i < b.len() && (is_ident_byte(b[i]) || b[i] == b'.') {
            i += 1;
        }
        let token = &row[s..i];
        let delimiter = match b.get(i) {
            Some(b'(') => true,
            Some(b':') => b.get(i + 1) != Some(&b':'),
            _ => false,
        };
        if delimiter {
            let name = token.rsplit('.').next().unwrap_or(token);
            // A word with no lowercase in it is a signal, an env var or a constant the row is
            // about - `SIGHUP/SIGTERM` - and the file holds it as a string, not as a call.
            let code = name.chars().any(|c| c.is_lowercase());
            if name.len() >= 2 && code && !STOP.contains(&name) {
                return Reach {
                    idents: vec![name.to_string()],
                    why: ROW_NONE,
                };
            }
            signal |= name.len() >= 2 && !code;
        }
    }
    Reach::none(if signal { ROW_SIGNAL } else { ROW_NONE })
}

/// A cite whose parenthetical goes on to name a symbol - (`src/config.rs:112`, `detect_indent`) -
/// does not say which of the two the number belongs to, so it is checked for file and line only
/// rather than be attributed to whichever name happens to sit nearest. This is a rule that turns
/// a check off, so every cite it turns off is printed under `NAMED_AFTER`.
fn named_after(line: &str, raw: &Raw) -> bool {
    let rest = line[raw.to..].trim_start();
    let Some(tail) = rest.strip_prefix(',') else {
        return false;
    };
    let Some((span, after)) = tail
        .trim_start()
        .strip_prefix('`')
        .and_then(|t| t.split_once('`'))
    else {
        return false;
    };
    !is_a_cite_span(span) && after.trim_start().starts_with(')')
}

/// Whether a drawn row opens a step of its own: a step number after the box drawing. A row that
/// does names its own symbol or none, rather than keeping the step above it.
fn start_of_row(body: &str) -> bool {
    let b = body.as_bytes();
    let mut i = 0;
    while i < b.len() && !b[i].is_ascii_digit() {
        i += 1;
    }
    let mut j = i;
    while j < b.len() && b[j].is_ascii_digit() {
        j += 1;
    }
    i < b.len() && b.get(j) == Some(&b' ')
}

/// Every `.rs` file in the tree, relative to the root, for resolving a bare `main.rs`.
fn source_files(root: &Path) -> HashMap<String, ()> {
    fn walk(dir: &Path, base: &Path, out: &mut HashMap<String, ()>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let p = e.path();
            let name = e.file_name();
            let name = name.to_string_lossy();
            if p.is_dir() {
                if !matches!(name.as_ref(), ".git" | "target" | "vendor" | "node_modules") {
                    walk(&p, base, out);
                }
            } else if p.extension().is_some_and(|x| x == "rs") {
                let rel = p.strip_prefix(base).unwrap_or(&p);
                out.insert(rel.to_string_lossy().to_string(), ());
            }
        }
    }
    let mut out = HashMap::new();
    walk(root, root, &mut out);
    out
}

/// The file a cite names: a path as written, or a bare `main.rs` resolved against `src/` and
/// then the whole tree, which must be unique.
fn resolve(path: &str, all: &HashMap<String, ()>, root: &Path) -> Result<String, String> {
    if path.contains('/') {
        if root.join(path).is_file() {
            return Ok(path.to_string());
        }
        return Err(format!("there is no `{path}` in the tree"));
    }
    let in_src = format!("src/{path}");
    if root.join(&in_src).is_file() {
        return Ok(in_src);
    }
    let mut cands: Vec<&String> = all
        .keys()
        .filter(|k| k.ends_with(&format!("/{path}")))
        .collect();
    cands.sort();
    match cands.len() {
        1 => Ok(cands[0].clone()),
        0 => Err(format!(
            "there is no file named `{path}` anywhere in the tree"
        )),
        _ => Err(format!(
            "`{path}` is ambiguous: {}",
            cands
                .iter()
                .map(|c| c.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

fn lines_of(root: &Path, path: &str) -> Vec<String> {
    let text = std::fs::read_to_string(root.join(path))
        .unwrap_or_else(|e| panic!("{path} is cited but unreadable: {e}"));
    text.lines().map(|l| l.to_string()).collect()
}

/// One cite the guard could not check against an identifier, with the text it sits in. Every
/// one of these is printed, by name: a bucket that is only counted is how two rounds of stale
/// cites were reported to a reader as `0 stale`.
#[derive(Debug)]
struct Unresolved {
    /// `ARCHITECTURE.md:64`, where the cite is written.
    at: String,
    /// The cite as written, backticks included.
    cite: String,
    /// Which rule turned the check off.
    why: &'static str,
    /// Where the block starts, and what it says up to and including the cite's line, so the
    /// reason can be read against the prose rather than taken on trust.
    block_start: usize,
    block: Vec<String>,
}

struct Checked {
    total: usize,
    unresolved: Vec<Unresolved>,
    failures: Vec<String>,
}

impl Checked {
    /// Derived, never counted separately: the two numbers cannot then disagree.
    fn with_ident(&self) -> usize {
        self.total - self.unresolved.len()
    }
}

/// `root` is the tree to check: the checkout this test was built in, unless `RANO_CITE_ROOT`
/// names another. A probe passes a scratch tree, so a planted cite never lands in these docs.
fn check(root: &Path) -> Checked {
    let all = source_files(root);
    // Three walks can each come back empty, and every one of them would read as a pass.
    assert!(
        !all.is_empty(),
        "the source walk under {} found no .rs files, so this check would be vacuous",
        root.display()
    );
    let mds = md_files(root);
    assert!(
        !mds.is_empty(),
        "there is no markdown under {} to check, so this check would be vacuous",
        root.display()
    );
    let mut files: HashMap<String, Vec<String>> = HashMap::new();
    let mut checked = Checked {
        total: 0,
        unresolved: Vec::new(),
        failures: Vec::new(),
    };
    for md in &mds {
        let name = md
            .strip_prefix(root)
            .unwrap_or(md)
            .to_string_lossy()
            .to_string();
        let text = std::fs::read_to_string(md).unwrap_or_else(|e| panic!("{name}: {e}"));
        let lines: Vec<&str> = text.lines().collect();
        let mut fenced = false;
        let mut row = Reach::none(ROW_NONE);
        let mut last_path = String::new();
        for (n, line) in lines.iter().enumerate() {
            if line.trim_start().starts_with("```") {
                fenced = !fenced;
                row = Reach::none(ROW_NONE);
                continue;
            }
            let raws = scan(line, &mut last_path);
            if fenced {
                // The row a continuation line belongs to: a row that opens with a step number
                // names its own symbol, and one that does not keeps the step above it.
                let body = &line[..raws.first().map_or(line.len(), |r| r.from)];
                let rr = row_reach(body);
                if !rr.idents.is_empty() || start_of_row(body) {
                    row = rr;
                }
            }
            if raws.is_empty() {
                continue;
            }
            let at = format!("{name}:{}", n + 1);
            let groups = groups(line, &raws);
            // A cite may borrow a name only from its own Markdown block. Inside a fence the row
            // is the block, and it names its symbol or names none.
            let (block_start, block) = if fenced {
                (n, String::new())
            } else {
                block_of(&lines, n)
            };
            for g in &groups {
                let lead = raws[g[0]].from;
                let reach = if fenced {
                    row.clone()
                } else {
                    spans_before(&block[..block.len() - line.len() + lead])
                };
                for (k, &r) in g.iter().enumerate() {
                    let (want, why) = if reach.idents.is_empty() {
                        (None, reach.why)
                    } else if named_after(line, &raws[r]) {
                        (None, NAMED_AFTER)
                    } else if reach.idents.len() == 1 {
                        // One name for one line or several: the prose says this thing is here,
                        // and here, and here, and every one of those is checkable.
                        (Some(reach.idents[0].clone()), reach.why)
                    } else if reach.idents.len() >= g.len() {
                        // A group names its symbols in the order it cites them, and the spans
                        // come back nearest-first, so the first cite takes the farthest of the
                        // ones the group reaches. One cite takes the nearest name, whatever
                        // else is written behind it.
                        (Some(reach.idents[g.len() - 1 - k].clone()), reach.why)
                    } else {
                        // Two names, three lines: which number is which is not written down, so
                        // none of them is guessed at.
                        (None, GROUP_SHORT)
                    };
                    checked.total += 1;
                    if want.is_none() {
                        checked.unresolved.push(Unresolved {
                            at: at.clone(),
                            cite: line[raws[r].from..raws[r].to].to_string(),
                            why,
                            block_start,
                            block: lines[block_start..=n]
                                .iter()
                                .map(|l| l.to_string())
                                .collect(),
                        });
                    }
                    if let Some(msg) =
                        check_one(root, &at, line, &raws[r], want.as_deref(), &all, &mut files)
                    {
                        checked.failures.push(msg);
                    }
                }
            }
        }
    }
    // A run over markdown that cites nothing is a pass over nothing, and would print `0 stale`.
    assert!(
        checked.total > 0,
        "the {} markdown files under {} hold no cite, so this check would be vacuous",
        mds.len(),
        root.display()
    );
    checked
}

fn check_one(
    root: &Path,
    at: &str,
    line: &str,
    raw: &Raw,
    want: Option<&str>,
    all: &HashMap<String, ()>,
    files: &mut HashMap<String, Vec<String>>,
) -> Option<String> {
    let written = &line[raw.from..raw.to];
    let shown = format!("`{at}` names {written}");
    let file = match resolve(&raw.path, all, root) {
        Ok(f) => f,
        Err(e) => return Some(format!("{shown}: {e}")),
    };
    if raw.last < raw.first {
        return Some(format!("{shown}: the range ends before it starts"));
    }
    if !files.contains_key(&file) {
        files.insert(file.clone(), lines_of(root, &file));
    }
    let src = &files[&file];
    if raw.first < 1 || raw.last > src.len() {
        return Some(format!(
            "{shown}: {file} has {} lines, so {}-{} is not in it",
            src.len(),
            raw.first,
            raw.last
        ));
    }
    let want = want?;
    if src[raw.first - 1..raw.last].iter().any(|l| names(l, want)) {
        return None;
    }
    let mut elsewhere: Vec<usize> = src
        .iter()
        .enumerate()
        .filter(|(_, l)| names(l, want))
        .map(|(i, _)| i + 1)
        .collect();
    // A definition first: that is the line a cite usually means, and the one to point at.
    elsewhere.sort_by_key(|l| {
        let def = [
            "fn ", "struct ", "enum ", "const ", "static ", "trait ", "type ", "impl ", "mod ",
        ]
        .iter()
        .any(|k| src[l - 1].contains(&format!("{k}{want}")));
        (!def, *l)
    });
    let elsewhere: Vec<String> = elsewhere.iter().take(4).map(usize::to_string).collect();
    let hint = if elsewhere.is_empty() {
        format!("`{want}` is nowhere in {file}, so the doc names something the file no longer has")
    } else {
        format!("`{want}` is at {file}:{}", elsewhere.join(", "))
    };
    let actual = src[raw.first - 1].trim_end();
    Some(format!(
        "{shown}, which should be `{want}`, but {file}:{} is:\n           {actual}\n           {hint}",
        raw.first
    ))
}

/// The hole, printed. Every cite that was not checked against an identifier, grouped by the rule
/// that turned the check off, each with the prose it sits in. A green run with entries here is
/// not a green run over verified documents: those cites were checked only that the file exists
/// and the number is inside it, which a stale cite passes by standing on any line of the file.
fn report(c: &Checked) -> String {
    let mut out = String::new();
    if c.unresolved.is_empty() {
        let _ = writeln!(
            out,
            "every one of the {} cites was checked against an identifier the doc wrote.",
            c.total
        );
        return out;
    }
    let _ = writeln!(
        out,
        "\n{} of the {} cites were NOT checked against an identifier. Each was checked only that \
         its file exists and the line it names is inside that file - and a stale cite passes \
         that by standing on any line of the right file. Listed here, by the rule that turned \
         the check off:",
        c.unresolved.len(),
        c.total
    );
    let mut list: Vec<&Unresolved> = c.unresolved.iter().collect();
    list.sort_by(|a, b| a.why.cmp(b.why).then_with(|| a.at.cmp(&b.at)));
    let mut last = "";
    for u in &list {
        if u.why != last {
            last = u.why;
            let n = list.iter().filter(|x| x.why == u.why).count();
            let _ = writeln!(out, "\n  {n} cite(s) - {why}", why = u.why);
        }
        let _ = writeln!(out, "    {at}  {cite}", at = u.at, cite = u.cite);
        let first = u.block.len().saturating_sub(4);
        for (i, l) in u.block.iter().enumerate().skip(first) {
            let mark = if i + 1 == u.block.len() { ">" } else { " " };
            let _ = writeln!(out, "      {mark} {:>4} | {l}", u.block_start + i + 1);
        }
    }
    let _ = writeln!(
        out,
        "\n  So a failure count of 0 is a claim about the {} cites that were checked against a \
         name, not about these {}.",
        c.with_ident(),
        c.unresolved.len()
    );
    out
}

#[test]
fn every_cite_points_at_the_identifier_written_beside_it() {
    let tree = root();
    let c = check(tree);
    // The tree on the same line as the counts: a run against the wrong root has to say so.
    println!(
        "{} cites in the markdown under {}: {} checked against an identifier the doc wrote, {} \
         not.",
        c.total,
        tree.display(),
        c.with_ident(),
        c.unresolved.len()
    );
    // A scan that found nothing is the one result that must never read as a pass.
    assert!(
        c.total >= 120,
        "only {} cites were found in the markdown, which is too few to be the whole set",
        c.total
    );
    // Printed before the assertion, and shown by cargo whatever the outcome: the pass below is
    // half the result, this is the other half.
    println!("{}", report(&c));
    let mut failures = String::new();
    for f in &c.failures {
        let _ = writeln!(failures, "  {f}");
    }
    assert!(
        c.failures.is_empty(),
        "{} of {} cites point at the wrong line:\n{failures}",
        c.failures.len(),
        c.total
    );
}

// The probes below check the guard itself. Each plants a cite in a scratch tree rather than in
// this repo's markdown: a false cite in `TODO.md` would be a defect shipped to fix a test, and
// would be planted again by every run.

/// The scratch source file the probes cite. Line 1 defines `Rows`, line 2 holds the same word in
/// a comment - so a cite for `Rows` at :2 passes if a name is borrowed from somewhere it should
/// not be - and line 4 does not name it, so a stale cite has a line to land on.
const THING_RS: &str = "\
pub struct Rows {
    count: usize, // Rows keeps one count per row
}
pub fn other() -> usize {
    0
}
";

/// A scratch tree the guard can be pointed at: the two named documents, empty, one probe doc
/// under `docs/`, and one `.rs` file for the cites to resolve against. Removed on drop.
struct Scratch {
    dir: PathBuf,
}

impl Scratch {
    fn new(tag: &str, doc: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("rano_cites_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for sub in ["docs", "src"] {
            std::fs::create_dir_all(dir.join(sub)).expect("a scratch directory");
        }
        for named in ["ARCHITECTURE.md", "TODO.md"] {
            std::fs::write(dir.join(named), "").expect("a scratch named doc");
        }
        std::fs::write(dir.join("docs/probe.md"), doc).expect("a scratch probe doc");
        std::fs::write(dir.join("src/thing.rs"), THING_RS).expect("a scratch source file");
        Scratch { dir }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The reasons the guard gave for the cites it could not check, in document order.
fn reasons(c: &Checked) -> Vec<&'static str> {
    c.unresolved.iter().map(|u| u.why).collect()
}

/// A fenced block is parsed, not skipped: rows inside one are checked like any other cite. The
/// prose line above the fence is here so a scanner that skipped fences would find one cite
/// instead of none, and be caught by a count rather than by an empty run.
const FENCE_DOC: &str = r#"# a probe

The store is `Rows` (`src/thing.rs:1`).

```text

 Rows: the row store         (`src/thing.rs:1`)
 Rows: the counter it keeps  (`src/thing.rs:4`)

```
"#;

#[test]
fn a_stale_cite_inside_a_fence_is_checked() {
    let s = Scratch::new("fence", FENCE_DOC);
    let c = check(&s.dir);
    assert_eq!(c.total, 3, "three cites are written: {:?}", c.unresolved);
    assert_eq!(
        c.failures.len(),
        1,
        "the stale fenced row should be the only failure: {:?}",
        c.failures
    );
    let f = &c.failures[0];
    assert!(f.contains("probe.md:8"), "the stale row is line 8: {f}");
    assert!(f.contains("should be `Rows`"), "and it names `Rows`: {f}");
}

/// A backticked `:NNN` continues the file the last cite named, across lines as well as within
/// one: the path is the file's, not the line's. Its symbol is written nearer than the cite that
/// set the path, so the cite is resolved and checked rather than reported as unreadable prose.
const SHORTHAND_DOC: &str = r#"# a probe

The store is `Rows` (`src/thing.rs:1`), and `Rows` again
at the counter it keeps (`:4`).
"#;

#[test]
fn a_shorthand_cite_on_a_continuation_line_is_resolved_and_checked() {
    let s = Scratch::new("shorthand", SHORTHAND_DOC);
    let c = check(&s.dir);
    assert_eq!(c.total, 2, "the shorthand is a cite of its own");
    assert!(c.unresolved.is_empty(), "{:?}", reasons(&c));
    assert_eq!(c.failures.len(), 1, "{:?}", c.failures);
    let f = &c.failures[0];
    assert!(f.contains("names `:4`"), "the shorthand as written: {f}");
    assert!(
        f.contains("src/thing.rs:4 is:"),
        "the path carried from the line above, or it could not be resolved at all: {f}"
    );
}

/// The shape that hid nineteen cites in `ARCHITECTURE.md`: the prose names the symbol on one
/// line and the cite opens the next. Both directions, so the check is not simply "always fail".
const PREV_LINE_DOC: &str = r#"# a probe

The row store `Rows` holds one count per row,
and `src/thing.rs:1` is where it starts.

The row store `Rows` keeps one count per row,
and `src/thing.rs:4` is not where it starts.
"#;

#[test]
fn a_cite_whose_symbol_is_on_the_line_above_is_checked() {
    let s = Scratch::new("prevline", PREV_LINE_DOC);
    let c = check(&s.dir);
    assert_eq!(c.total, 2, "{:?}", c.unresolved);
    assert!(c.unresolved.is_empty(), "{:?}", reasons(&c));
    assert_eq!(c.failures.len(), 1, "{:?}", c.failures);
    let f = &c.failures[0];
    assert!(f.contains("probe.md:7"), "the second block's cite: {f}");
    assert!(f.contains("should be `Rows`"), "{f}");
}

/// Two statements, one cite each. Item B names nothing, and the line it cites holds the word
/// item A named - so a borrow across the boundary would pass while verifying nothing. The dash
/// and the star are both list markers, and only the block edge keeps them apart.
const BORROW_DOC: &str = r#"# a probe

- `Rows` keeps one count
- counter is at `src/thing.rs:2`
"#;

const BORROW_STAR_DOC: &str = r#"# a probe

* `Rows` keeps one count
* counter is at `src/thing.rs:2`
"#;

/// Item A cites a correct line here, so its own cite is checked and not reported - the boundary
/// is not "nothing in a list is ever read".
const BORROW_CITED_DOC: &str = r#"# a probe

- `Rows` is `src/thing.rs:1`
- counter is at `src/thing.rs:2`
"#;

#[test]
fn a_cite_in_one_list_item_does_not_borrow_the_name_in_the_item_above() {
    // A borrow would not fail: :2 holds the word, which is what makes it a false pass.
    let line_two = THING_RS.lines().nth(1).expect("a second line");
    assert!(names(line_two, "Rows"), "{line_two}");

    let dash = Scratch::new("borrow", BORROW_DOC);
    let c = check(&dash.dir);
    assert_eq!(c.total, 1, "{:?}", c.unresolved);
    assert!(c.failures.is_empty(), "{:?}", c.failures);
    assert_eq!(
        reasons(&c),
        vec![NO_NAME],
        "item B must be reported unresolved, not checked against item A's name"
    );

    // An item that does cite spends its name on that cite, and that cite is checked rather than
    // reported - so the boundary is not "nothing in a list is ever read". A later item is
    // unresolved all the same: the doc does not say, and a guess would be a false pass.
    let cited = Scratch::new("borrowcited", BORROW_CITED_DOC);
    let c = check(&cited.dir);
    assert_eq!(c.total, 2, "{:?}", c.unresolved);
    assert!(c.failures.is_empty(), "{:?}", c.failures);
    assert_eq!(reasons(&c), vec![NO_NAME], "{:?}", c.unresolved);
}

/// The same two statements under a marker that is not a dash: a `-` bullet writes " - " between
/// item A's name and item B's cite and `CLAUSE` stops there, so only this shape shows which rule
/// keeps them apart. Nothing but the block edge stands between this doc and a false pass.
#[test]
fn only_the_block_edge_stops_the_borrow_when_the_marker_is_not_a_dash() {
    let star = Scratch::new("borrowstar", BORROW_STAR_DOC);
    let c = check(&star.dir);
    assert_eq!(c.total, 1, "{:?}", c.unresolved);
    assert!(c.failures.is_empty(), "{:?}", c.failures);
    assert_eq!(reasons(&c), vec![NO_NAME], "the block edge, not the marker");
}

/// The other direction of the same rule: a cite on an item's second line does read the name on
/// its first, and is checked. Without this, "ends at the item" could be narrowed until every
/// cite in a list was reported unresolved and both probes still looked correct.
const IN_ITEM_DOC: &str = r#"# a probe

- the row store `Rows` holds one count per row,
  and `src/thing.rs:1` is where it starts.

- the row store `Rows` keeps one count per row,
  and `src/thing.rs:4` is not where it starts.
"#;

#[test]
fn a_cite_on_an_item_s_second_line_reads_its_own_item() {
    let s = Scratch::new("initem", IN_ITEM_DOC);
    let c = check(&s.dir);
    assert_eq!(c.total, 2, "{:?}", c.unresolved);
    assert!(
        c.unresolved.is_empty(),
        "both cites name a symbol in their own item: {:?}",
        reasons(&c)
    );
    assert_eq!(c.failures.len(), 1, "{:?}", c.failures);
    assert!(c.failures[0].contains("probe.md:7"), "{}", c.failures[0]);
}

/// `CARGO_MANIFEST_DIR` is baked in at compile time, so a binary in a shared target dir can point
/// at a worktree that is gone and walk nothing. The env var is what moves the root; the vacuity
/// assert is what makes the wrong one loud, and both are checked here in a copy of this binary.
#[test]
fn a_root_that_is_not_a_tree_fails_rather_than_passing_over_nothing() {
    let gone = std::env::temp_dir().join(format!("rano_cites_gone_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&gone);
    let out = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args([
            "every_cite_points_at_the_identifier_written_beside_it",
            "--exact",
            "--test-threads=1",
        ])
        .env(ROOT_ENV, &gone)
        .output()
        .expect("the guard runs in a copy of itself");
    // libtest prints a failed test's panic on the child's STDOUT, under its own heading.
    let out = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !out.contains("test result: ok"),
        "a root with no tree under it passed:\n{out}"
    );
    assert!(
        out.contains("found no .rs files"),
        "the vacuity assert did not fire:\n{out}"
    );
    assert!(
        out.contains(&gone.display().to_string()),
        "the message does not name the root it read, so a wrong root is still a coincidence:\n{out}"
    );
}
