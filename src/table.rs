//! A CSV or JSON file read as a table, for the `M-p` preview (`Source::Table`).
//!
//! There is no CSV parser in the dependency tree and adding one is refused, so the CSV reader
//! is here by hand: `"` quoting, `""` inside a quoted field, and a comma or a newline inside a
//! quoted field, with CRLF endings. JSON goes through `serde_json`, which is already a
//! dependency for the config and the plugin wire.
//!
//! **One shape per format**, because a preview that guesses draws a frame around the wrong
//! thing. CSV: a header row over records that all have the same number of fields. JSON: an
//! array of objects, whose columns are the keys of every object in first-seen order. An array
//! of scalars, an object of arrays, a nested object, a bare scalar, a `.csv` with no comma in
//! it and ragged records are not tables: the file previews as the text it is today and the
//! flash says which of these it was.
//!
//! **The work is bounded by a window, not by the file.** At most [`MAX_ROWS`] records are read
//! and drawn and the last row says the rest of the file is not there; JSON past
//! [`MAX_JSON_BYTES`] is not parsed at all. A preview that materialised a 2M-row file as 2M
//! [`Line`]s would break the rule the editor is built on - that size does not limit what you
//! can do with a file.

use crate::render::{Line, Span};
use crate::style::Role;
use crate::width::text;

/// Records read and drawn, whatever the file holds. The view scrolls, so a reader sees a few
/// dozen at a time; this is what keeps a 2M-row CSV from becoming 2M lines of spans.
pub const MAX_ROWS: usize = 1000;

/// The largest JSON read as a table. `serde_json` builds the whole document before the first
/// row could be drawn, so past this the UI would wait on a tree the view will not show.
pub const MAX_JSON_BYTES: usize = 16 * 1024 * 1024;

/// Columns a table is drawn with. Past this a terminal has no room for the frame whatever the
/// cells hold, and a 5000-column row is text rather than something to line up.
pub const MAX_COLS: usize = 64;

/// A table read out of a file's text: the header and the records under it, as cell strings.
pub struct Table {
    /// The CSV's first row, or the keys of every JSON object in the array.
    pub head: Vec<String>,
    /// One entry per record, `head.len()` cells each. A cell holds a newline when a quoted
    /// CSV field or a JSON string did.
    pub rows: Vec<Vec<String>>,
    /// The file had records past [`MAX_ROWS`]: what is drawn is a window on it.
    pub more: bool,
}

/// What a name promised and the text delivered.
pub enum Parsed {
    Table(Table),
    /// Named like a table and not one. The reason is a whole sentence for the flash, because
    /// "nothing to render" is the wrong answer to a person who just pressed `M-p` on a CSV.
    NotATable(&'static str),
    /// A name that promises no table: nothing is read and nothing is said.
    Nothing,
}

/// The one decision `M-p` and the reload share: does this path name a table, and is this text
/// one.
pub fn parse(named: Option<&std::path::Path>, src: &str) -> Parsed {
    match named.and_then(|p| p.extension()).and_then(|e| e.to_str()) {
        Some("csv") => csv(src),
        Some("json") => json(src),
        _ => Parsed::Nothing,
    }
}

/// The rows, as the file has them: quoted fields joined, `""` unescaped, a newline inside a
/// quoted field kept in its cell. Reading stops at [`MAX_ROWS`] records, so the cost of a 200
/// MB file is the cost of a window on it.
fn csv(src: &str) -> Parsed {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut more = false;
    let mut chars = src.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            // A quote is only special where a field starts; inside one, `""` is a quote and a
            // lone one closes the field. Elsewhere `"` is data: `3"` is a size, not a bug.
            '"' if quoted => {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    quoted = false;
                }
            }
            '"' if field.is_empty() => quoted = true,
            '"' => field.push('"'),
            ',' if !quoted => row.push(std::mem::take(&mut field)),
            '\n' | '\r' if !quoted => {
                if c == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                row.push(std::mem::take(&mut field));
                // A blank line carries no record; the one at the end of a file is not one either.
                if !(row.len() == 1 && row[0].is_empty()) {
                    rows.push(std::mem::take(&mut row));
                    // The header is one of the rows read, and `MAX_ROWS` counts the records
                    // under it, which is what the view draws and the header reports.
                    if rows.len() > MAX_ROWS + 1 {
                        rows.truncate(MAX_ROWS + 1);
                        more = true;
                        break;
                    }
                }
            }
            // A newline inside a quoted field is data the record carries, not the end of it;
            // CRLF is one break there as it is outside.
            '\n' | '\r' => {
                if c == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                field.push('\n');
            }
            // A tab claims no column of its own in a cell's width, so it would smear the frame
            // it sits in; the record's other cells are not moved with it.
            '\t' => field.push(' '),
            c if char::is_control(c) => {
                return Parsed::NotATable("not a table: the file holds bytes that are not text");
            }
            c => field.push(c),
        }
    }
    if !more && (!field.is_empty() || !row.is_empty()) {
        row.push(field);
        if !(row.len() == 1 && row[0].is_empty()) {
            rows.push(row);
        }
    }
    if rows.is_empty() {
        return Parsed::NotATable("not a table: the file has no records in it");
    }
    let cols = rows[0].len();
    if cols < 2 {
        return Parsed::NotATable(
            "not a table: no comma in the first line, so nothing names a column",
        );
    }
    if cols > MAX_COLS {
        return Parsed::NotATable("not a table: too many columns to draw a frame around");
    }
    if rows[1..].iter().any(|r| r.len() != cols) {
        return Parsed::NotATable("not a table: the records have different numbers of fields");
    }
    let head = rows.remove(0);
    Parsed::Table(Table { head, rows, more })
}

/// An array of objects, and nothing else: a record per element, a column per key. A scalar, an
/// array of scalars, an object of arrays or a nested object fall back to the text - the shape
/// has no rows to line up, and reading one as a table would draw a frame around a guess.
fn json(src: &str) -> Parsed {
    if src.len() > MAX_JSON_BYTES {
        return Parsed::NotATable("not a table: this JSON is too large to read as one");
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(src) else {
        return Parsed::NotATable("not a table: the JSON does not parse");
    };
    let serde_json::Value::Array(items) = value else {
        return Parsed::NotATable("not a table: a JSON table is an array of objects");
    };
    let mut objs: Vec<serde_json::Map<String, serde_json::Value>> = Vec::new();
    let mut more = false;
    for item in items {
        let serde_json::Value::Object(o) = item else {
            return Parsed::NotATable("not a table: an element of the array is not an object");
        };
        objs.push(o);
        if objs.len() > MAX_ROWS {
            objs.truncate(MAX_ROWS);
            more = true;
            break;
        }
    }
    if objs.is_empty() {
        return Parsed::NotATable("not a table: the array has no objects in it");
    }
    let mut head: Vec<String> = Vec::new();
    for o in &objs {
        for k in o.keys() {
            if !head.iter().any(|h| h == k) {
                head.push(k.clone());
            }
        }
        if head.len() > MAX_COLS {
            return Parsed::NotATable("not a table: too many columns to draw a frame around");
        }
    }
    let rows = objs
        .iter()
        .map(|o| {
            head.iter()
                .map(|k| o.get(k).map(cell).unwrap_or_default())
                .collect()
        })
        .collect();
    Parsed::Table(Table { head, rows, more })
}

/// A JSON value as a cell: a string is its own text, `null` is empty, and a nested value is
/// shown as the compact JSON it is rather than dropped.
fn cell(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::Null => String::new(),
        serde_json::Value::String(s) => s.replace('\t', " "),
        v => v.to_string(),
    }
}

/// The table at `width` columns: a frame whose edges and header rule are double, a grid
/// between the cells that is single - the same weights a markdown table draws with.
pub fn render(t: &Table, width: usize) -> Vec<Line> {
    let cols = t.head.len().max(1);
    let natural: Vec<usize> = (0..cols)
        .map(|i| {
            let head = cell_width(t.head.get(i).map(String::as_str).unwrap_or(""));
            t.rows.iter().fold(head, |m, r| {
                m.max(cell_width(r.get(i).map(String::as_str).unwrap_or("")))
            })
        })
        .collect();
    // The frame is `║ c1 │ c2 ║`: a bar and a space either side of every cell, which is
    // 3*cols + 1 columns of chrome before any content.
    let chrome = 3 * cols + 1;
    let available = width.saturating_sub(chrome).max(cols);
    let widths = crate::markdown::render::fit_columns(&natural, available);

    let mut out = Vec::with_capacity(t.rows.len() * 2 + 5);
    out.push(rule(&widths, '╔', '╤', '╗', true));
    draw_row(&t.head, &widths, Role::Strong, &mut out);
    out.push(rule(&widths, '╠', '╪', '╣', true));
    for (i, r) in t.rows.iter().enumerate() {
        draw_row(r, &widths, Role::Plain, &mut out);
        if i + 1 < t.rows.len() {
            out.push(rule(&widths, '╟', '┼', '╢', false));
        }
    }
    out.push(rule(&widths, '╚', '╧', '╝', true));
    if t.more {
        out.push(Line::new(vec![Span::role(
            format!(
                "… {} rows drawn; the rest of the file is not drawn",
                t.rows.len()
            ),
            Role::Faint,
        )]));
    }
    out
}

/// Columns the widest line of a cell wants: a cell holds a newline when a quoted field did.
fn cell_width(c: &str) -> usize {
    c.split('\n').map(text::width).max().unwrap_or(0).max(1)
}

/// One record, as many display rows as its tallest cell needs, every cell in its own column.
fn draw_row(cells: &[String], widths: &[usize], role: Role, out: &mut Vec<Line>) {
    let wrapped: Vec<Vec<String>> = widths
        .iter()
        .enumerate()
        .map(|(i, w)| cell_lines(cells.get(i).map(String::as_str).unwrap_or(""), *w))
        .collect();
    let height = wrapped.iter().map(Vec::len).max().unwrap_or(1);
    for n in 0..height {
        let mut spans = vec![Span::role("║", Role::Strong)];
        for (i, w) in widths.iter().enumerate() {
            let shown = wrapped[i].get(n).map(String::as_str).unwrap_or("");
            spans.push(Span::role(" ", Role::Faint));
            spans.push(Span::role(text::fit(shown, *w), role));
            let edge = i + 1 == widths.len();
            spans.push(Span::role(
                if edge { " ║" } else { " │" },
                if edge { Role::Strong } else { Role::Plain },
            ));
        }
        out.push(Line::new(spans));
    }
}

/// A cell's display lines: a newline in the data starts one, and a cell wider than its column
/// wraps at a space instead of being cut.
fn cell_lines(c: &str, w: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in c.split('\n') {
        if w < 4 {
            // `wrap` refuses to break narrower than four columns; a column that narrow shows
            // the columns that fit it and no more, rather than one word per row.
            out.push(text::fit(part, w));
        } else {
            out.extend(text::wrap(part, w));
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

/// A rule as wide as the rows it frames: one segment per cell, its padding included, joined on
/// the bar beside it. Heavy is the frame's own double line, light the grid inside it.
fn rule(widths: &[usize], left: char, join: char, right: char, heavy: bool) -> Line {
    let seg = if heavy { '═' } else { '─' };
    let role = if heavy { Role::Strong } else { Role::Plain };
    let mut s = String::new();
    s.push(left);
    for (i, w) in widths.iter().enumerate() {
        if i > 0 {
            s.push(join);
        }
        for _ in 0..w + 2 {
            s.push(seg);
        }
    }
    s.push(right);
    Line::new(vec![Span::role(s, role)])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn csv_text(records: usize) -> String {
        let mut s = String::from("id,name,qty\n");
        for i in 0..records {
            s.push_str(&format!("{i},name{i},{i}\n"));
        }
        s
    }

    /// What a window costs: a 2M-record file reads for the same as a 1000-record one, because
    /// the reader stops at the window. A ratio, not an absolute: a loaded gate stretches both
    /// samples together, and a bound in nanoseconds would go red for the machine.
    #[test]
    fn a_huge_csv_reads_for_a_window_not_the_document() {
        let window = csv_text(MAX_ROWS);
        let big = csv_text(2_000_000);
        let Parsed::Table(t) = parse(Some(std::path::Path::new("x.csv")), &big) else {
            panic!("2M records of `a,b,c` are a table");
        };
        assert_eq!(t.rows.len(), MAX_ROWS, "the window is the whole draw");
        assert!(t.more, "and the file says so");
        let path = std::path::Path::new("x.csv");
        let (big_ns, window_ns) = crate::timing::best_ratio(3, || {
            let t0 = std::time::Instant::now();
            let b = parse(Some(path), &big);
            let big_ns = t0.elapsed().as_nanos();
            let t1 = std::time::Instant::now();
            let w = parse(Some(path), &window);
            let window_ns = t1.elapsed().as_nanos();
            // The results are read, so neither parse can be optimised out of the measurement.
            (
                if matches!(b, Parsed::Table(_)) {
                    big_ns
                } else {
                    0
                },
                if matches!(w, Parsed::Table(_)) {
                    window_ns
                } else {
                    0
                },
            )
        });
        println!(
            "csv read: {big_ns} ns of {} bytes, {window_ns} ns of {} bytes",
            big.len(),
            window.len()
        );
        assert!(
            big_ns < window_ns.max(1) * 3,
            "the read cost {big_ns} ns of {} bytes and {window_ns} ns of {} bytes: that is \
             proportional to the file",
            big.len(),
            window.len()
        );
    }

    /// JSON is read whole before a row could be drawn, so past the cap it is not read at all:
    /// the refusal names the size, which is the difference between a limit and a bug.
    #[test]
    fn json_past_the_parse_cap_is_refused_by_name_of_the_cap() {
        let src = format!("[{}]", "\"twenty-nine bytes\",".repeat(900_000));
        assert!(src.len() > MAX_JSON_BYTES, "the sample is past the cap");
        let Parsed::NotATable(why) = parse(Some(std::path::Path::new("x.json")), &src) else {
            panic!("18 MB of JSON is not a table");
        };
        assert!(why.contains("too large"), "{why}");
    }
}
