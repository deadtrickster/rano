//! Every `src/file.rs:N` cite in the repo's markdown, checked against the line it names.
//!
//! A cite is checked twice: the file must exist and the line must be inside it, and the
//! identifier the prose writes beside the cite must appear on that line - or anywhere inside a
//! cited range, since a range often opens on a comment or a blank. Fenced diagram rows are
//! parsed like any other line of the file: a re-point pass that skipped them is how eighteen
//! cites went stale in `ARCHITECTURE.md` while the file read as verified.
//!
//! Run with `-- --nocapture` for the counts: how many cites there are, how many carry an
//! identifier, and how many are checked for file and line only because no symbol sits beside
//! them.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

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

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// The markdown a reader takes as a claim about this tree. `docs/review/` is deliberately not
/// here: a review is a dated record of what was in the tree when it ran, so a stale cite in one
/// is evidence rather than a promise.
fn md_files() -> Vec<PathBuf> {
    let mut out = vec![root().join("ARCHITECTURE.md"), root().join("TODO.md")];
    let docs = root().join("docs");
    let mut found: Vec<PathBuf> = std::fs::read_dir(&docs)
        .expect("docs/ is the manual's source")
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
    // the name the prose means is the one written before it.
    if s.is_empty() || is_a_path(s) || !s.starts_with(|c: char| c.is_alphanumeric() || c == '_') {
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
    let pick = if s.contains(": ") || s.contains('<') {
        words.first()
    } else {
        words.last()
    };
    let picked = (*pick?).to_string();
    (picked.len() >= 2).then_some(picked)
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

/// Every cite on one line, in the order it is written.
fn scan(line: &str) -> Vec<Raw> {
    let b = line.as_bytes();
    let mut out: Vec<Raw> = Vec::new();
    let mut i = 0;
    let mut last_path = String::new();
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
                last_path = line[s..i + 3].to_string();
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

/// The code spans before `prefix`'s end, nearest first, each reachable from the next across
/// prose only.
fn spans_before(prefix: &str) -> Vec<String> {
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
        let earlier_cite = gap.contains(".rs:") || gap.contains("`:");
        if gap.len() > MAX_GAP || ends_a_sentence || gap.contains(" - ") || earlier_cite {
            break;
        }
        if !is_a_cite_span(&text)
            && let Some(id) = ident_of(&text)
        {
            out.push(id);
        }
        cursor = open;
    }
    out
}

/// The symbol a drawn row names: its first token that is followed by `:` or `(`, so
/// `terminal.size(); resize` is `size` and `the --server requests` names nothing this row can
/// be checked against.
fn row_symbol(row: &str) -> Option<String> {
    let b = row.as_bytes();
    let mut i = 0;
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
            if name.len() >= 2 && !STOP.contains(&name) {
                return Some(name.to_string());
            }
        }
    }
    None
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
fn source_files() -> HashMap<String, ()> {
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
    walk(root(), root(), &mut out);
    out
}

/// The file a cite names: a path as written, or a bare `main.rs` resolved against `src/` and
/// then the whole tree, which must be unique.
fn resolve(path: &str, all: &HashMap<String, ()>) -> Result<String, String> {
    if path.contains('/') {
        if root().join(path).is_file() {
            return Ok(path.to_string());
        }
        return Err(format!("there is no `{path}` in the tree"));
    }
    let in_src = format!("src/{path}");
    if root().join(&in_src).is_file() {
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

fn lines_of(path: &str) -> Vec<String> {
    let text = std::fs::read_to_string(root().join(path))
        .unwrap_or_else(|e| panic!("{path} is cited but unreadable: {e}"));
    text.lines().map(|l| l.to_string()).collect()
}

struct Checked {
    total: usize,
    with_ident: usize,
    failures: Vec<String>,
}

fn check() -> Checked {
    let all = source_files();
    assert!(
        all.len() > 20,
        "the source walk found only {} .rs files, so this check would be vacuous",
        all.len()
    );
    let mut files: HashMap<String, Vec<String>> = HashMap::new();
    let mut checked = Checked {
        total: 0,
        with_ident: 0,
        failures: Vec::new(),
    };
    for md in md_files() {
        let name = md
            .strip_prefix(root())
            .unwrap_or(&md)
            .to_string_lossy()
            .to_string();
        let text = std::fs::read_to_string(&md).unwrap_or_else(|e| panic!("{name}: {e}"));
        let mut fenced = false;
        let mut row: Option<String> = None;
        for (n, line) in text.lines().enumerate() {
            if line.trim_start().starts_with("```") {
                fenced = !fenced;
                row = None;
                continue;
            }
            let raws = scan(line);
            if fenced {
                // The row a continuation line belongs to: a row that opens with a step number
                // names its own symbol, and one that does not keeps the step above it.
                let body = &line[..raws.first().map_or(line.len(), |r| r.from)];
                if row_symbol(body).is_some() || start_of_row(body) {
                    row = row_symbol(body);
                }
            }
            if raws.is_empty() {
                continue;
            }
            let at = format!("{name}:{}", n + 1);
            let groups = groups(line, &raws);
            for g in &groups {
                let lead = raws[g[0]].from;
                let idents = if fenced {
                    row.iter().cloned().collect::<Vec<_>>()
                } else {
                    spans_before(&line[..lead])
                };
                for (k, &r) in g.iter().enumerate() {
                    // A group names its identifiers in the order it cites them, and the spans come
                    // back nearest-first, so the first cite takes the last of them named.
                    let want = if fenced {
                        row.clone()
                    } else {
                        let back = g.len().saturating_sub(1 + k);
                        idents
                            .get(back.min(idents.len().saturating_sub(1)))
                            .cloned()
                    };
                    checked.total += 1;
                    if want.is_some() {
                        checked.with_ident += 1;
                    }
                    if let Some(msg) =
                        check_one(&at, line, &raws[r], want.as_deref(), &all, &mut files)
                    {
                        checked.failures.push(msg);
                    }
                }
            }
        }
    }
    checked
}

fn check_one(
    at: &str,
    line: &str,
    raw: &Raw,
    want: Option<&str>,
    all: &HashMap<String, ()>,
    files: &mut HashMap<String, Vec<String>>,
) -> Option<String> {
    let written = &line[raw.from..raw.to];
    let shown = format!("`{at}` names {written}");
    let file = match resolve(&raw.path, all) {
        Ok(f) => f,
        Err(e) => return Some(format!("{shown}: {e}")),
    };
    if raw.last < raw.first {
        return Some(format!("{shown}: the range ends before it starts"));
    }
    if !files.contains_key(&file) {
        files.insert(file.clone(), lines_of(&file));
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
    let body: String = src[raw.first - 1..raw.last].join("\n");
    let want = want?;
    if body.contains(want) {
        return None;
    }
    let mut elsewhere: Vec<usize> = src
        .iter()
        .enumerate()
        .filter(|(_, l)| l.contains(want))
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

#[test]
fn every_cite_points_at_the_identifier_written_beside_it() {
    let c = check();
    println!(
        "{} cites: {} checked against an identifier, {} for file and line only",
        c.total,
        c.with_ident,
        c.total - c.with_ident
    );
    // A scan that found nothing is the one result that must never read as a pass.
    assert!(
        c.total >= 120,
        "only {} cites were found in the markdown, which is too few to be the whole set",
        c.total
    );
    let mut report = String::new();
    for f in &c.failures {
        let _ = writeln!(report, "  {f}");
    }
    assert!(
        c.failures.is_empty(),
        "{} of {} cites point at the wrong line:\n{report}",
        c.failures.len(),
        c.total
    );
}
