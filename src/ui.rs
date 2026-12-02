use crate::buffer::Pos;
use crate::editor::{Editor, Focus};
use crate::lsp;
use crate::prompt::{Prompt, prompt_label};
use crate::render::{Buffer, Line, Paragraph, Rect, Span, Style, Widget};
use crate::style::Role;
use crate::width;

/// Nano decorates its bars with plain reverse video (SGR 7); [`Role::Bar`] names
/// that.
fn rev() -> Style {
    Style::of(Role::Bar)
}

fn sel() -> Style {
    Style::of(Role::Selected)
}

fn put(buf: &mut Buffer, r: Rect, line: &Line) {
    line.render(r, buf);
}

/// `line` in `r` with `style` under it all, so a bar reverses to the pane edge.
fn band(buf: &mut Buffer, r: Rect, line: Line, style: Style) {
    Paragraph::new(line).style(style).render(r, buf);
}

/// The prompt row, nano-style: the label sits fixed at column 0 and only the
/// answer scrolls. `label` comes from [`prompt_label`], which reads the editor's search
/// toggles, so it is recomputed with every frame rather than when the prompt opened.
/// Returns the row text and the cursor's column.
fn prompt_text(p: &Prompt, width: usize, label: &str) -> (String, usize) {
    let label_len = label.chars().count();
    let avail = width.saturating_sub(label_len + 1);
    let chars: Vec<char> = p.text.chars().collect();
    let cur = p.cursor.min(chars.len());
    let mut start = 0usize;
    if cur > avail {
        start = cur - avail;
    }
    if cur < start {
        start = cur;
    }
    let shown: String = chars[start..].iter().take(avail).collect();
    (format!("{}{}", label, shown), label_len + (cur - start))
}

/// The title bar's left label — nano's corner banner, with the version from one
/// place.
fn title_left() -> String {
    format!("  rano {}", env!("CARGO_PKG_VERSION"))
}

pub(crate) fn kind_tag(kind: u64) -> &'static str {
    match kind {
        2..=4 => "fn",
        5 | 10 => "fld",
        6 => "var",
        7 | 13 | 22 | 25 => "typ",
        8 => "trt",
        9 => "mod",
        12 | 21 => "const",
        14 => "kw",
        20 => "enm",
        _ => "",
    }
}

/// Gutter columns for a buffer of `rows` lines: the number right-aligned, then a
/// space.
/// **The scrollbar: where the viewport sits in what there is.** One column, the rightmost,
/// drawn only when the content outruns the view - a file that fits has nothing to say about
/// position. Track and thumb are the same glyph — `│`, one column wide, never a fatter
/// block — the thumb as tall as the viewport's share of the whole (at least one row) at the
/// viewport's offset, told apart by the accent role rather than by weight.
///
/// The question it answers is the operator's: *"no idea at which place in the file i am, how far
/// below - i guess because no scroll bar"*. `pos` is the viewport's first row, `total` the rows
/// there are (visual rows under wrap, buffer rows otherwise), `h` the viewport's own height.
///
/// `pane` is where it is drawn: the column is that rect's right edge, and `y` counts from its
/// top, so a host's pane sits where its own area says rather than at the buffer's origin.
/// `focused` says whether the pane this bar belongs to has the keyboard: the thumb is the
/// accent only then, Strong otherwise — one accent on the glass says who types.
pub(crate) fn scrollbar(
    pane: Rect,
    buf: &mut Buffer,
    y: u16,
    h: usize,
    pos: usize,
    total: usize,
    focused: bool,
) {
    if let Some((at, thumb)) = thumb_span(h, pos, total) {
        bar(pane, buf, y, h, at, thumb, focused);
    }
}

/// Where the thumb sits in a track `h` rows tall for a view `pos` into `total`: `None` when
/// there is nothing to scroll. One sum, so the pane's own bar and the split rule that carries
/// it cannot disagree about where the thumb is.
pub fn thumb_span(h: usize, pos: usize, total: usize) -> Option<(usize, usize)> {
    if h < 2 || total <= h {
        return None;
    }
    let thumb = ((h * h) / total).clamp(1, h);
    // The travel the thumb can make, and this viewport's place in it.
    let travel = h - thumb;
    let max = total - h;
    let at = (pos.min(max) * travel) / max.max(1);
    Some((at, thumb))
}

/// A track and a thumb that are ALWAYS drawn: a pane with nothing to scroll yet says so with a
/// full-height thumb rather than with no scrollbar at all — the terminal's, where `↑N more` was
/// the only sign of a scrollback. `focused` is the thumb's accent: on only while the pane
/// this bar belongs to has the keyboard.
pub fn bar_always(
    pane: Rect,
    buf: &mut Buffer,
    y: u16,
    h: usize,
    pos: usize,
    total: usize,
    focused: bool,
) {
    if h < 2 {
        return;
    }
    if total <= h {
        bar(pane, buf, y, h, 0, h, focused);
        return;
    }
    let (at, thumb) = thumb_span(h, pos, total).expect("total > h says a thumb");
    bar(pane, buf, y, h, at, thumb, focused);
}

/// The cells of one bar: the thumb is the accent role on the same `│` the track is while the
/// pane has the keyboard, Strong otherwise — colour says which part of the view a cell names
/// and who types, never a fatter glyph.
fn bar(pane: Rect, buf: &mut Buffer, y: u16, h: usize, at: usize, thumb: usize, focused: bool) {
    for i in 0..h {
        let thumb_here = i >= at && i < at + thumb;
        let role = if thumb_here {
            if focused {
                Role::UserAccent
            } else {
                Role::Strong
            }
        } else {
            Role::Faint
        };
        let cell = at_rect(pane, pane.width - 1, y + i as u16);
        put(buf, cell, &Line::styled("\u{2502}", Style::of(role)));
    }
}

/// A one-cell rectangle at pane-relative `(x, y)`, clipped to the pane.
fn at_rect(pane: Rect, x: u16, y: u16) -> Rect {
    Rect::new(pane.x.saturating_add(x), pane.y.saturating_add(y), 1, 1).intersection(pane)
}

pub(crate) fn gutter_width(rows: usize) -> usize {
    std::cmp::max(2, rows.to_string().len()) + 1
}

/// Rendered width of `chars` with tabs expanded and wide characters counting two
/// columns; see [`crate::width`].
pub(crate) fn display_width(chars: &[char], tab_width: usize) -> usize {
    if width::is_simple(chars) {
        return chars.len();
    }
    width::width(chars, tab_width)
}

/// Inverse of `display_col`: the char index whose cell holds display column
/// `disp`. A cell inside a wide character lands on that character.
pub(crate) fn char_at_display(line: &[char], disp: usize, tab_width: usize) -> usize {
    if width::is_simple(line) {
        return disp.min(line.len());
    }
    for c in width::clusters(line, tab_width) {
        if c.w > 0 && disp < c.disp + c.w {
            return c.start;
        }
    }
    line.len()
}

/// Display col of char index `col` within `line`. Measured over clusters, so a col
/// inside a ZWJ sequence reports the column its glyph starts at.
pub(crate) fn display_col(line: &[char], col: usize, tab_width: usize) -> usize {
    let col = col.min(line.len());
    if width::is_simple(&line[..col]) {
        return col;
    }
    width::width(&line[..col], tab_width)
}

/// The window of a known-simple row: every character one column, so it is a plain
/// slice.
fn simple_window<'a>(
    line: &'a [char],
    lo: usize,
    hi: usize,
) -> impl Iterator<Item = (usize, char)> + 'a {
    let start = lo.min(line.len());
    let end = hi.min(line.len()).max(start);
    line[start..end]
        .iter()
        .copied()
        .enumerate()
        .map(move |(i, c)| (start + i, c))
}

/// Visible window of `line` as display cols `[d0, d1)`: tabs expanded, wide
/// characters whole. A wrapped row asks [`seg_window`].
fn text_window(line: &[char], d0: usize, d1: usize, tab_width: usize) -> Vec<(usize, char)> {
    let mut out = Vec::new();
    for c in width::Clusters::new(line, tab_width) {
        if c.disp >= d1 {
            break; // fully right of the window
        }
        if c.w == 0 {
            // Zero-width clusters only arise at a line's start; emit them so a
            // base is never separated from them.
            if c.disp >= d0 {
                out.extend((c.start..c.end).map(|i| (i, line[i])));
            }
            continue;
        }
        if c.disp + c.w <= d0 {
            continue; // fully left of the window
        }
        if line[c.start] == '\t' {
            for _ in c.disp.max(d0)..(c.disp + c.w).min(d1) {
                out.push((c.start, ' '));
            }
        } else {
            out.extend((c.start..c.end).map(|i| (i, line[i])));
        }
    }
    out
}

/// The characters of one wrap segment, painted from display column `d0` where the
/// segment starts: one pass, not a walk from the line's start.
fn seg_window(
    line: &[char],
    lo: usize,
    hi: usize,
    d0: usize,
    tab_width: usize,
) -> Vec<(usize, char)> {
    let tw = tab_width.max(1);
    let start = lo.min(line.len());
    let end = hi.min(line.len()).max(start);
    let mut out = Vec::with_capacity(end.saturating_sub(start));
    let mut disp = d0;
    for (i, &c) in line[start..end].iter().enumerate() {
        let i = start + i;
        if c == '\t' {
            let w = tw - (disp % tw);
            for _ in 0..w {
                out.push((i, ' '));
            }
            disp += w;
        } else {
            disp += width::char_width(c);
            out.push((i, c));
        }
    }
    out
}

/// One rendered line from a chosen window of `(char col, char)` pairs. Styles
/// resolve at absolute positions, and `diags` is this row's slice of the frame's
/// merged list.
fn line_to_spans(
    abs_row: usize,
    window: impl Iterator<Item = (usize, char)>,
    ed: &Editor,
    diags: &[lsp::Diagnostic],
) -> Line {
    let mut spans: Vec<Span> = Vec::new();
    let mut run = String::new();
    let mut run_style: Option<Style> = None;
    for (col, ch) in window {
        // A control character is not drawn: an ESC in a span would start what the
        // render core reads as an escape sequence.
        if ch.is_control() {
            continue;
        }
        let style = ed.char_style_with(Pos { row: abs_row, col }, diags);
        match run_style.take() {
            Some(s) if s == style => {
                run.push(ch);
                run_style = Some(s);
            }
            Some(s) => {
                spans.push(Span::styled(std::mem::take(&mut run), s));
                run_style = Some(style);
                run.push(ch);
            }
            None => {
                run.push(ch);
                run_style = Some(style);
            }
        }
    }
    if let Some(s) = run_style {
        spans.push(Span::styled(run, s));
    }
    Line::new(spans)
}

/// Most rows the live path suggestions take above a file-name prompt.
const HINT_ROWS: usize = 4;
/// The file picker's pane is taller than a hint strip: it is a listing, and a listing in columns
/// wants the rows to be worth scanning.
const PICKER_ROWS: usize = 6;

/// Lay path suggestions out in rows of `width`, at most `max` rows; a row that
/// cannot hold the rest ends with how many were left out.
/// A title and the hints that fit after it, each kept WHOLE: a hint cut at the right edge reads
/// as a different one (`PgUp PgDn: scrol`), so the first that does not fit is the end of the bar.
pub(crate) fn titled_hints(title: &str, hints: &[&str], w: usize) -> String {
    let mut out = format!(" {title}");
    for h in hints {
        if out.chars().count() + 2 + h.chars().count() > w {
            break;
        }
        out.push_str("  ");
        out.push_str(h);
    }
    out
}

/// **The file picker's pane**: the entries in as many columns as the width holds, folders bold
/// with their `/`, files plain, the Tab-selected one reversed - on the pane's own background, so
/// the terminal's colour scheme shows through the way it does behind the text. Rows of plain
/// text, the last one naming how many did not fit.
pub(crate) fn picker_rows(
    entries: &[crate::prompt::PathHint],
    sel: usize,
    width: usize,
    max: usize,
) -> Vec<Line> {
    // **Column-major, the way a dired reads**: down the first column, then the next, so the eye
    // scans one alphabet and the columns are the width of the longest name. Row-major flow (the
    // hint strip's shape) wraps mid-alphabet and reads as "no columns".
    let cellw = entries
        .iter()
        .map(|e| e.name.chars().count())
        .max()
        .unwrap_or(0)
        + 2; // a space either side of every name, so bold folders keep their air
    let cols = (width / cellw.max(1)).max(1);
    let rows_n = entries.len().div_ceil(cols).min(max);
    let mut rows: Vec<Vec<crate::render::Span>> = vec![Vec::new(); rows_n];
    for (i, e) in entries.iter().enumerate() {
        let col = i / rows_n;
        let row = i % rows_n;
        if col >= cols || row >= rows_n {
            break; // the pane's rows ran out: what is left is said below
        }
        let pad = cellw.saturating_sub(e.name.chars().count() + 2);
        let cell = format!(" {}{}", e.name, " ".repeat(pad));
        let style = if i == sel {
            rev()
        } else if e.dir {
            Style::of(Role::Strong)
        } else {
            Style::new()
        };
        rows[row].push(crate::render::Span::styled(cell, style));
    }
    let mut out: Vec<Line> = rows.into_iter().map(Line::new).collect();
    let left = entries.len().saturating_sub(rows_n * cols);
    if left > 0 {
        out.push(Line::styled(
            format!(" … {left} more"),
            Style::of(Role::Faint),
        ));
    }
    out
}

pub(crate) fn hint_rows(names: &[String], width: usize, max: usize) -> Vec<String> {
    let mut rows: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut shown = 0;
    for n in names {
        let add = if cur.is_empty() {
            format!(" {n}")
        } else {
            format!("  {n}")
        };
        if cur.chars().count() + add.chars().count() <= width {
            cur.push_str(&add);
            shown += 1;
            continue;
        }
        if rows.len() + 1 == max || cur.is_empty() {
            break;
        }
        rows.push(std::mem::take(&mut cur));
        // A name that does not fit a row of its own is not started at all: a bar that shows
        // `M-` of a hint is a bar saying a different hint.
        if format!(" {n}").chars().count() > width {
            break;
        }
        cur = format!(" {n}");
        shown += 1;
    }
    if !cur.is_empty() {
        rows.push(cur);
    }
    let left = names.len() - shown;
    if left > 0
        && let Some(last) = rows.last_mut()
    {
        let tail = format!("  (+{left})");
        let keep = width.saturating_sub(tail.chars().count());
        if last.chars().count() > keep {
            *last = last.chars().take(keep).collect();
        }
        last.push_str(&tail);
    }
    for r in &mut rows {
        let pad = width.saturating_sub(r.chars().count());
        r.push_str(&" ".repeat(pad));
    }
    rows
}

impl From<Rect> for crate::editor::Area {
    fn from(r: Rect) -> Self {
        Self::new(r.x, r.y, r.width, r.height)
    }
}

/// Draw the editor over the whole buffer: the standalone binary's case.
pub fn draw(buf: &mut Buffer, ed: &Editor) -> Option<(u16, u16)> {
    let area = buf.area();
    draw_in(buf, area, ed)
}

/// Draw the editor inside `area` only, for a host that gives it a pane: rows are
/// laid out from `area`'s origin and clipped to it, and every cell is painted so
/// one buffer can be reused across frames. Returns the cursor cell as `(col, row)`.
pub fn draw_in(buf: &mut Buffer, area: Rect, ed: &Editor) -> Option<(u16, u16)> {
    draw_in_alone(buf, area, ed, false)
}

/// The frame's foot — the status row and the key bar — drawn full width by the host when the
/// frame is shared with another surface. The same rows `draw_in` paints inside a pane it owns
/// whole; here the pane is only the foot, and nothing else is drawn.
pub fn draw_foot(buf: &mut Buffer, area: Rect, ed: &Editor) -> Option<(u16, u16)> {
    draw_in_alone(buf, area, ed, true)
}

fn draw_in_alone(buf: &mut Buffer, area: Rect, ed: &Editor, foot_only: bool) -> Option<(u16, u16)> {
    // Pane-relative rectangles: the layout below was written for a frame at
    // (0, 0), and the intersection keeps "outside the area is untouched" true.
    let at = |x: u16, y: u16, w: u16, h: u16| {
        Rect::new(area.x.saturating_add(x), area.y.saturating_add(y), w, h).intersection(area)
    };
    let mut cursor: Option<(u16, u16)> = None;
    let mut cursor_at = |x: u16, y: u16| {
        cursor = Some((area.x.saturating_add(x), area.y.saturating_add(y)));
    };
    let width = area.width;
    let whole = area.intersection(buf.area());
    buf.fill(whole, &Style::new());
    let chrome = ed.chrome;
    // The editor's own count, not `chrome.rows()`: a `WhenBusy` row that has nothing to say is
    // the text's, and the click mapping measures against the same number.
    let chrome_rows = ed.chrome_rows();
    if !foot_only && (area.height as usize) < chrome_rows + 1 {
        Paragraph::new("Terminal too small").render(whole, buf);
        return None;
    }
    // A foot-sized pane has no text rows; the overlays below clamp it anyway. When the host
    // draws the foot bar, the editor's text runs to the bottom of its area — the status and key
    // rows are not its to reserve.
    let reserved = if ed.foot_drawn_by_host {
        usize::from(chrome.top())
    } else {
        chrome_rows
    };
    let text_h = (area.height as usize).saturating_sub(reserved);
    let t0 = chrome.top();
    let head = || {
        if chrome.bare() {
            Style::of(Role::Strong)
        } else {
            rev()
        }
    };
    let bs = ed.bs();

    // The gutter shrinks the text viewport; both widths come from the editor, so
    // the draw, the click mapping and the wrap width cannot disagree.
    let g = ed.gutter_w();
    // The text column, not the pane: on a wide pane the margins stay empty.
    let view_w = (ed.text_w).saturating_sub(g);
    let tx = ed.text_x;

    // Merged diagnostics, computed once per frame: a per-cell run made scrolling
    // cost scale with the count.
    let diags = ed.all_diags();

    let vis: Vec<(usize, usize)> = if ed.wrap {
        let mut out = Vec::with_capacity(text_h);
        let (mut r, mut seg) = ed.buf_row_of_visual(bs.scroll);
        let mut first = true;
        while out.len() < text_h && r < bs.buf.row_count() {
            let count = ed.seg_count(r);
            let emit = if first {
                count.saturating_sub(seg)
            } else {
                count
            };
            for _ in 0..emit {
                if out.len() == text_h {
                    break;
                }
                out.push((r, seg));
                seg += 1;
            }
            first = false;
            r += 1;
            seg = 0;
        }
        while out.len() < text_h {
            out.push((usize::MAX, 0));
        }
        out
    } else {
        (bs.scroll..bs.scroll + text_h).map(|r| (r, 0)).collect()
    };

    // Per visible row: its slice of `diags` and its most severe severity.
    let mut diag_range: Vec<(usize, usize)> = Vec::with_capacity(text_h);
    let mut diag_sev: Vec<Option<u64>> = Vec::with_capacity(text_h);
    {
        let mut it = 0usize;
        for (r, _) in &vis {
            while it < diags.len() && diags[it].line < *r {
                it += 1;
            }
            let start = it;
            let mut sev: Option<u64> = None;
            while it < diags.len() && diags[it].line == *r {
                sev = Some(sev.unwrap_or(diags[it].severity).min(diags[it].severity));
                it += 1;
            }
            diag_range.push((start, it));
            diag_sev.push(sev);
        }
    }

    if !foot_only {
        // ---- title bar (row 0, reversed) ----
        let name = ed.title_text();
        let flags = match (bs.read_only, bs.mark.is_some()) {
            (true, true) => "VIEW M",
            (true, false) => "VIEW",
            (false, true) => "M",
            (false, false) => "",
        };
        if chrome.title {
            put(
                buf,
                at(0, 0, width, 1),
                &Line::styled(title_line(width, &name, bs.buf.modified, flags), rev()),
            );
        }

        // ---- gutter (rows 1..text_h, dim, right-aligned numbers) ----
        if g > 0 {
            let mut nums: Vec<Line> = Vec::with_capacity(text_h);
            for (i, (r, seg)) in vis.iter().enumerate() {
                let s = if *r < bs.buf.row_count() && *seg == 0 {
                    match bs.line_number(*r) {
                        Some(n) => format!("{:>w$} ", n, w = g - 1),
                        None => " ".repeat(g),
                    }
                } else {
                    " ".repeat(g)
                };
                let role = match diag_sev[i] {
                    Some(sev) => crate::editor::diag_role(sev),
                    None => Role::Faint,
                };
                nums.push(Line::styled(s, role));
            }
            for (i, l) in nums.iter().enumerate() {
                put(buf, at(tx, t0 + i as u16, g as u16, 1), l);
            }
        }

        // ---- text area (rows 1..text_h) ----
        // A wrap segment is the display range the wrap table records; scrolling is
        // the same window at `scroll_x`.
        let mut lines: Vec<Line> = Vec::with_capacity(text_h);
        for (i, (r, seg)) in vis.iter().enumerate() {
            let (a, b) = diag_range[i];
            match bs.buf.row_opt(*r) {
                Some(chars) => {
                    let line = match ed.row_is_simple(*r) {
                        Some(true) => {
                            let (lo, hi) = if ed.wrap {
                                ed.seg_chars(*r, *seg)
                            } else {
                                (bs.scroll_x, bs.scroll_x.saturating_add(view_w))
                            };
                            line_to_spans(*r, simple_window(chars, lo, hi), ed, &diags[a..b])
                        }
                        _ if ed.wrap => {
                            let (lo, hi) = ed.seg_chars(*r, *seg);
                            let (d0, _) = ed.seg_disp(*r, *seg);
                            line_to_spans(
                                *r,
                                seg_window(chars, lo, hi, d0, ed.tab_width).into_iter(),
                                ed,
                                &diags[a..b],
                            )
                        }
                        _ => {
                            let d1 = bs.scroll_x.saturating_add(view_w);
                            line_to_spans(
                                *r,
                                text_window(chars, bs.scroll_x, d1, ed.tab_width).into_iter(),
                                ed,
                                &diags[a..b],
                            )
                        }
                    };
                    lines.push(line);
                }
                None => lines.push(Line::default()),
            }
        }
        for (i, l) in lines.iter().enumerate() {
            put(buf, at(tx + g as u16, t0 + i as u16, view_w as u16, 1), l);
        }
        // With a split rule beside the text, the rule carries the scrollbar: a bar of its own
        // in the last text column would read as a second rule.
        if !ed.scrollbar_in_border {
            // Beside the text, one column, the same cell the click maps to.
            let bar = Rect::new(area.x + ed.scrollbar_x() as u16, area.y, 1, area.height);
            scrollbar(
                bar,
                buf,
                t0,
                text_h,
                ed.scroll_pos(),
                ed.scroll_total(text_h),
                ed.focus == Focus::Text,
            );
        }

        // ---- completion popup (LSP) ----
        // A small block below the word being completed, or above it near the bottom.
        if let Some(p) = &ed.completion
            && !p.items.is_empty()
        {
            let vis = p.items.len().min(8);
            let label_w = p
                .items
                .iter()
                .map(|it| it.label.chars().count())
                .max()
                .unwrap_or(0)
                .min(40);
            // Clamped inside the pane: a minimum above the pane's own width panics.
            let max = (width as usize).min(60);
            let w = (label_w + 6).clamp(10.min(max), max);
            let drow = if ed.wrap {
                ed.visual_pos(Pos {
                    row: p.row,
                    col: p.col,
                }) as i64
                    - bs.scroll as i64
            } else {
                p.row as i64 - bs.scroll as i64
            };
            let vis_i = vis as i64;
            // The word sits on pane row drow+1; just below it, or above when that
            // would clip.
            let word_pane = drow + i64::from(t0);
            let y0 = if word_pane + vis_i < i64::from(t0) + text_h as i64 {
                word_pane + 1
            } else {
                word_pane - vis_i
            };
            if y0 >= i64::from(t0) && y0 + vis_i - 1 < i64::from(t0) + text_h as i64 {
                let line = bs.buf.row_opt(p.row).map(Vec::as_slice).unwrap_or(&[]);
                let disp = display_col(line, p.col, ed.tab_width);
                let x = if ed.wrap {
                    // Offset within the word's own visual row, not modulo the viewport.
                    (g + ed.disp_in_seg(p.row, p.col)) as u16
                } else {
                    (g + disp.saturating_sub(bs.scroll_x)) as u16
                };
                let x = x.min(width.saturating_sub(w as u16));
                let start = if p.items.len() > vis {
                    (p.sel + 1).saturating_sub(vis).min(p.items.len() - vis)
                } else {
                    0
                };
                for i in 0..vis {
                    let it = &p.items[start + i];
                    let label: String = it.label.chars().take(label_w).collect();
                    let pad = w
                        .saturating_sub(2)
                        .saturating_sub(label.chars().count())
                        .saturating_sub(kind_tag(it.kind).len());
                    let style = if i + start == p.sel {
                        sel()
                    } else {
                        Style::new()
                    };
                    let text = format!(" {label}{}{}", " ".repeat(pad), kind_tag(it.kind));
                    put(
                        buf,
                        at(x, y0 as u16 + i as u16, w as u16, 1),
                        &Line::styled(text, style),
                    );
                }
            }
        }

        // ---- list overlay (M-L buffers, M-? usages) ----
        // A reversed header naming the list, then one row per item, scrolled to stay
        // in view.
        if let Some(p) = &ed.picker {
            let area_text = at(0, t0, width, text_h as u16);
            buf.fill(area_text, &Style::new());
            let header = format!(" {}   Enter: go  Esc: close", p.title);
            band(buf, at(0, t0, width, 1), Line::from(header), head());
            let rows = crate::picker::list_rows(text_h);
            let start = (p.sel + 1).saturating_sub(rows);
            for (k, it) in p.items.iter().skip(start).take(rows).enumerate() {
                let style = if start + k == p.sel {
                    sel()
                } else {
                    Style::new()
                };
                band(
                    buf,
                    at(0, t0 + 1 + k as u16, width, 1),
                    Line::from(format!(" {}", it.label)),
                    style,
                );
            }
        }

        // ---- external-change diff (over the text, like the list) ----
        if let Some(v) = &ed.diff_view {
            let area_text = at(0, t0, width, text_h as u16);
            buf.fill(area_text, &Style::new());
            // No header row: the title carries the mode word.
            let rows = crate::diffview::body_rows(text_h);
            for (k, l) in v.lines.iter().skip(v.top).take(rows).enumerate() {
                // **The selection is drawn where it was made**: over the rendered line, in the theme's
                // selection look, on top of the syntax styles the renderer gave it.
                let line = v.top + k;
                match v.selection_on(line) {
                    Some((from, to)) => put(
                        buf,
                        at(0, t0 + k as u16, width, 1),
                        &crate::diffview::highlight_selection(l, from, to),
                    ),
                    None => put(buf, at(0, t0 + k as u16, width, 1), l),
                }
            }
            // With the panel open the split rule is the bar — the preview's place in its
            // lines carried there, not drawn beside the rule as a second bar.
            if !ed.scrollbar_in_border {
                scrollbar(
                    area,
                    buf,
                    t0 + 1,
                    rows,
                    v.top,
                    v.lines.len(),
                    ed.focus == Focus::Text,
                );
            }
        }
    } // !foot_only: the pane's own rows

    // ---- status line (row height-3) ----
    // nano's statusline: the prompt bar is a full reverse strip with the label and
    // answer at column 0; a message sits centered, only its bracketed text reversed.
    let status_row = area.height - 1 - if chrome.keys { 2 } else { 0 };
    // The host's own foot bar is full width and drawn after the surfaces: these rows are not
    // this pane's to paint when it does. (The foot's own call is foot_only, which is the host
    // drawing them.)
    if ed.foot_drawn_by_host && !foot_only {
        return cursor;
    }
    // `WhenBusy` with nothing to say draws no row here at all: the text has those rows, and the
    // host's own status line has the place.
    if ed.status_shown() {
        // Bare, the status row is not a reversed strip either: the host draws its own
        // look.
        let strip = if chrome.bare() { Style::new() } else { rev() };
        if let Some(p) = &ed.prompt {
            let flash = ed
                .status
                .as_ref()
                .filter(|fl| fl.until > std::time::Instant::now())
                .map(|fl| vec![format!(" {}", fl.text)]);
            // **The file picker's pane** for the path prompts: the scheme's own background,
            // folders bold, the selected entry reversed - not the reversed strip the other
            // prompts' hints use.
            let picker = ed
                .path_hints
                .as_ref()
                .filter(|(k, t, e, _)| *k == p.kind && *t == p.text && !e.is_empty())
                .map(|(_, _, e, sel)| {
                    picker_rows(e, *sel, width as usize, text_h.min(PICKER_ROWS))
                });
            if let Some(rows) = picker {
                let top = status_row - rows.len() as u16;
                for (k, r) in rows.iter().enumerate() {
                    put(buf, at(0, top + k as u16, width, 1), r);
                }
            } else {
                let hints = ed
                    .prompt_hints
                    .as_ref()
                    .filter(|(k, t, n)| *k == p.kind && *t == p.text && !n.is_empty())
                    .map(|(_, _, n)| hint_rows(n, width as usize, text_h.min(HINT_ROWS)));
                if let Some(rows) = flash.or(hints) {
                    let top = status_row - rows.len() as u16;
                    for (k, r) in rows.iter().enumerate() {
                        band(
                            buf,
                            at(0, top + k as u16, width, 1),
                            Line::from(r.as_str()),
                            strip.clone(),
                        );
                    }
                }
            }
            let (text, _) = prompt_text(
                p,
                width as usize,
                &prompt_label(p.kind, ed.search_case_sensitive, ed.search_regex),
            );
            let mut s: Vec<char> = text.chars().collect();
            s.resize(width as usize, ' ');
            put(
                buf,
                at(0, status_row, width, 1),
                &Line::styled(s.into_iter().collect::<String>(), strip.clone()),
            );
        } else {
            // One definition of the place, shared with `Editor::position`.
            let p = ed.position();
            // `Row` and not `Ln`: a tail's row is not the file's line until the count has
            // said which line it is.
            let pos_txt = if ed.bs().synthetic {
                format!("Row {}", ed.bs().cursor.row + 1)
            } else {
                match p.line {
                    Some(n) => format!("Ln {n}, Col {}", p.column),
                    None => format!("Ln ?, Col {}", p.column),
                }
            };
            let pos_w = pos_txt.chars().count();
            if let Some(msg) = ed.status_text() {
                let avail = (width as usize).saturating_sub(pos_w + 1);
                let len = msg.chars().count();
                let start = avail.saturating_sub(len) / 2;
                let (text, pos) = if start > 1 {
                    (format!("[ {msg} ]"), start - 2)
                } else {
                    (msg.clone(), start)
                };
                put(
                    buf,
                    at(0, status_row, (avail as u16).max(1), 1),
                    &Line::new(vec![
                        Span::raw(" ".repeat(pos)),
                        Span::styled(text, strip.clone()),
                    ]),
                );
            }
            let x = (width as usize).saturating_sub(pos_w);
            put(
                buf,
                at(x as u16, status_row, pos_w as u16, 1),
                &Line::raw(pos_txt),
            );
        }
    }

    // ---- function bar (last two rows, reversed) ----
    // nano's two rows, but an entry is shown whole or not at all: a key cut at the right
    // edge (`Next Diagnost`) reads as a different command. A cell is the widest shown entry
    // plus one column, so a gap always stands between neighbours, and entries past what the
    // width holds are dropped rather than squeezed.
    let items = if chrome.keys {
        ed.bar_items()
    } else {
        Vec::new()
    };
    // Key, one gap inside the cell, tag: what the widest entry costs.
    let widest = items
        .iter()
        .map(|(k, t)| k.chars().count() + 1 + t.chars().count())
        .max()
        .unwrap_or(0);
    let per_row = if items.is_empty() {
        0
    } else {
        (width as usize) / (widest + 1)
    };
    let total = items.len().min(per_row.saturating_mul(2));
    if total > 0 {
        for r in 0..2u16 {
            let mut spans: Vec<Span> = Vec::with_capacity(per_row * 3);
            for c in 0..per_row {
                let i = 2 * c + r as usize;
                if i < total {
                    let (k, t) = &items[i];
                    let used = k.chars().count() + 1 + t.chars().count();
                    spans.push(Span::styled(k.clone(), rev()));
                    spans.push(Span::raw(format!(" {}", t)));
                    spans.push(Span::raw(" ".repeat(widest + 1 - used)));
                } else {
                    spans.push(Span::raw(" ".repeat(widest + 1)));
                }
            }
            put(buf, at(0, area.height - 2 + r, width, 1), &Line::new(spans));
        }
    }

    if !foot_only {
        // ---- cursor ----
        if let Some(p) = &ed.palette {
            let col = 4 + p.query.chars().count();
            cursor_at((col as u16).min(width.saturating_sub(1)), status_row);
        } else if ed.info.is_none() && ed.picker.is_none() && ed.diff_view.is_none() {
            if let Some(p) = &ed.prompt {
                let (_, col) = prompt_text(
                    p,
                    width as usize,
                    &prompt_label(p.kind, ed.search_case_sensitive, ed.search_regex),
                );
                cursor_at((col as u16).min(width.saturating_sub(1)), status_row);
            } else {
                let cy = if ed.wrap {
                    ed.visual_pos(bs.cursor) as i64 - bs.scroll as i64
                } else {
                    bs.cursor.row as i64 - bs.scroll as i64
                };
                if cy >= 0 && (cy as u16) < text_h as u16 {
                    // char col → display col → minus scroll_x → plus gutter
                    let line = bs
                        .buf
                        .row_opt(bs.cursor.row)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    let disp = match ed.row_is_simple(bs.cursor.row) {
                        Some(true) => bs.cursor.col.min(line.len()),
                        _ => display_col(line, bs.cursor.col, ed.tab_width),
                    };
                    let cx = if ed.wrap {
                        (g + ed.disp_in_seg(bs.cursor.row, bs.cursor.col)) as u16
                    } else {
                        (g + disp.saturating_sub(bs.scroll_x)) as u16
                    };
                    cursor_at((tx + cx).min(width.saturating_sub(1)), cy as u16 + t0);
                }
            }
        }

        // ---- help pages (over the text, like the list) ----
        if let Some(v) = &ed.info {
            let area_text = at(0, t0, width, text_h as u16);
            buf.fill(area_text, &Style::new());
            let header = titled_hints(
                &v.title,
                &["q: close", "\u{2191}\u{2193} PgUp PgDn: scroll"],
                width as usize,
            );
            band(buf, at(0, t0, width, 1), Line::from(header), head());
            let rows = crate::diffview::body_rows(text_h);
            for (k, l) in v.lines.iter().skip(v.top).take(rows).enumerate() {
                put(buf, at(0, t0 + 1 + k as u16, width, 1), l);
            }
        }

        // ---- M-x: the query on the status row, candidates above it ----
        if let Some(p) = &ed.palette {
            put(
                buf,
                at(0, status_row, width, 1),
                &Line::styled(
                    format!(
                        "M-x {:<w$}",
                        p.query,
                        w = (width as usize).saturating_sub(4)
                    ),
                    rev(),
                ),
            );
            let rows = text_h.min(14).min(p.items.len().max(1));
            let top = status_row.saturating_sub(rows as u16);
            buf.fill(at(0, top, width, rows as u16), &Style::new());
            if p.items.is_empty() {
                put(
                    buf,
                    at(0, top, width, 1),
                    &Line::styled("  no command matches", Role::Faint),
                );
            }
            let start = (p.sel + 1).saturating_sub(rows);
            let tw = p
                .items
                .iter()
                .filter_map(|n| crate::commands::command(n))
                .map(|c| c.title.chars().count())
                .max()
                .unwrap_or(0);
            for (k, name) in p.items.iter().skip(start).take(rows).enumerate() {
                let Some(c) = crate::commands::command(name) else {
                    continue;
                };
                let keys = ed.keys_for(name);
                let line = Line::new(vec![
                    Span::raw(format!(" {:<tw$}  ", c.title)),
                    Span::role(format!("{keys:<14} "), Role::Key),
                    Span::role(c.doc.to_string(), Role::Faint),
                ]);
                let style = if start + k == p.sel {
                    sel()
                } else {
                    Style::new()
                };
                band(buf, at(0, top + k as u16, width, 1), line, style);
            }
        }

        // ---- which-key: a pending prefix's card, above the status row ----
        if let Some((m, keys)) = ed.pending_card() {
            let nano = ed.config.notation;
            let entries = crate::commands::entries_of(m, ed);
            let rows = crate::help::card_rows(&entries, width as usize, &Style::of(Role::Key));
            let n = rows.len().min(text_h.saturating_sub(1));
            let top = status_row.saturating_sub(n as u16 + 1);
            buf.fill(at(0, top, width, n as u16 + 1), &Style::new());
            let title = format!(
                " {} {}-   ESC: cancel",
                m.name,
                crate::help::notation(nano, &keys)
            );
            band(buf, at(0, top, width, 1), Line::from(title), head());
            for (k, l) in rows.into_iter().take(n).enumerate() {
                put(buf, at(0, top + 1 + k as u16, width, 1), &l);
            }
        }
    } // !foot_only: the overlays and the cursor
    cursor
}

/// Build the title bar: program name left, file name centered in what is left
/// (minus a flag area), ` *` when modified, flags near the right edge.
fn title_line(width: u16, name: &str, modified: bool, flags: &str) -> String {
    let left = title_left();
    let mut s = vec![' '; width as usize];
    for (i, c) in left.chars().enumerate() {
        if i < s.len() {
            s[i] = c;
        }
    }
    if !name.is_empty() {
        let nl = name.chars().count();
        let region_end = s.len().saturating_sub(8);
        let mut pos = (left.len() + region_end).saturating_sub(nl) / 2;
        if pos < left.len() {
            pos = left.len();
        }
        let take = nl.min(region_end.saturating_sub(pos));
        for (i, c) in name.chars().take(take).enumerate() {
            s[pos + i] = c;
        }
        if modified {
            let ast = pos + take + 1;
            if ast < s.len() {
                s[ast] = '*';
            }
        }
    }
    let flen = flags.chars().count();
    let fstart = s.len().saturating_sub(5).saturating_sub(flen);
    for (i, c) in flags.chars().enumerate() {
        s[fstart + i] = c;
    }
    s.into_iter().collect()
}

/// The title bar for a test, without a terminal: what `draw` would put on row 0.
#[cfg(test)]
pub(crate) fn title_for_test(ed: &mut crate::editor::Editor, width: u16) -> String {
    let bs = ed.bs();
    let flags = match (bs.read_only, bs.mark.is_some()) {
        (true, true) => "VIEW M",
        (true, false) => "VIEW",
        (false, true) => "M",
        (false, false) => "",
    };
    title_line(width, &ed.title_text(), bs.buf.modified, flags)
}

/// A frame drawn for a test: the cells and where the cursor went.
#[cfg(test)]
pub(crate) struct Screen {
    pub buf: Buffer,
    pub cursor: Option<(u16, u16)>,
}

#[cfg(test)]
impl Screen {
    pub(crate) fn of(ed: &Editor, w: u16, h: u16) -> Screen {
        let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
        let cursor = draw(&mut buf, ed);
        Screen { buf, cursor }
    }

    pub(crate) fn cell(&self, (x, y): (u16, u16)) -> Option<&crate::render::Cell> {
        self.buf.cell(x, y)
    }

    pub(crate) fn row(&self, y: u16) -> String {
        self.buf
            .to_plain_lines()
            .get((y - self.buf.area().y) as usize)
            .cloned()
            .unwrap_or_default()
    }
}

#[cfg(test)]
impl std::ops::Index<(u16, u16)> for Screen {
    type Output = crate::render::Cell;
    fn index(&self, at: (u16, u16)) -> &crate::render::Cell {
        self.cell(at).expect("a cell inside the screen")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ed(text: &str) -> Editor {
        let mut buf = crate::buffer::Buffer::new();
        if !text.is_empty() {
            buf.set_rows(text.lines().map(|l| l.chars().collect()).collect());
        }
        let mut ed = Editor::new(buf, crate::config::Config::default());
        ed.ensure_wrap_prefix();
        ed
    }

    fn chars(s: &str) -> Vec<char> {
        s.chars().collect()
    }

    /// An editor over a named buffer, so the highlighter runs.
    fn ed_named(name: &str, text: &str) -> Editor {
        let mut buf = crate::buffer::Buffer::new();
        buf.set_rows(text.lines().map(|l| l.chars().collect()).collect());
        buf.name = Some(std::path::PathBuf::from(name));
        let mut ed = Editor::new(buf, crate::config::Config::default());
        ed.ensure_wrap_prefix();
        ed.ensure_highlight();
        ed
    }

    /// A window for a one-column test row: display col == char index.
    fn win(chars: &[char], lo: usize, hi: usize) -> Vec<(usize, char)> {
        simple_window(chars, lo, hi).collect()
    }

    /// The function bar shows whole entries or none: a cell is the widest shown entry plus one
    /// column, every shown entry sits whole in its cell with a blank after it, and the rest are
    /// dropped — a bar that said `Next Diagnost` said a different command.
    #[test]
    fn the_function_bar_shows_whole_entries_or_none() {
        let e = ed("x");
        let items = e.bar_items();
        assert!(!items.is_empty(), "the standard map has entries");
        let widest = items
            .iter()
            .map(|(k, t)| k.chars().count() + 1 + t.chars().count())
            .max()
            .unwrap();
        let cell = widest + 1;
        for w in [239u16, 80, 40, 24] {
            let screen = Screen::of(&e, w, 24);
            let per_row = (w as usize) / cell;
            assert!(per_row > 0, "at {w} the bar has a column");
            for (r, y) in [(0usize, 22u16), (1, 23)] {
                let text = screen.row(y);
                for c in 0..per_row {
                    let i = 2 * c + r;
                    let shown: String = text.chars().skip(c * cell).take(cell).collect();
                    if i < items.len() {
                        let (k, t) = &items[i];
                        let whole = format!("{k} {t}");
                        assert_eq!(
                            shown.trim(),
                            whole,
                            "at {w} col {c} row {y}: whole entries only"
                        );
                        // A gap always: the column after the entry is blank.
                        assert_eq!(
                            shown.chars().nth(whole.chars().count()),
                            Some(' '),
                            "at {w} col {c} row {y}: a gap after the entry"
                        );
                    } else {
                        assert!(
                            shown.trim().is_empty(),
                            "at {w} col {c} row {y}: no entry, no text"
                        );
                    }
                }
                // The bar never runs past the width.
                assert!(per_row * cell <= w as usize);
            }
        }
    }

    /// A view's status reads `Row N`, not `Ln N`: a rendering's row is not a file
    /// line.
    #[test]
    fn a_view_says_row_not_line() {
        let mut e = ed("x");
        e.bs_mut().synthetic = true;
        let screen = Screen::of(&e, 40, 24);
        let row: String = (0..40)
            .map(|x| {
                screen
                    .cell((x, 21))
                    .map(|c| c.symbol.clone())
                    .unwrap_or_default()
            })
            .collect();
        assert!(row.trim_end().ends_with("Row 1"), "{row:?}");
        assert!(!row.contains("Ln"), "{row:?}");
    }

    #[test]
    fn gutter_width_min_two_digits_plus_separator() {
        assert_eq!(gutter_width(0), 3);
        assert_eq!(gutter_width(1), 3);
        assert_eq!(gutter_width(9), 3);
        assert_eq!(gutter_width(10), 3);
        assert_eq!(gutter_width(99), 3);
        assert_eq!(gutter_width(100), 4);
    }

    #[test]
    fn display_width_tabs() {
        assert_eq!(display_width(&chars("ab\t"), 8), 8);
        assert_eq!(display_width(&chars("a\t"), 4), 4);
        assert_eq!(display_width(&chars("\t\t"), 8), 16);
        assert_eq!(display_width(&chars(""), 8), 0);
        assert_eq!(display_width(&chars("a\tb"), 8), 9);
    }

    #[test]
    fn display_col_mapping() {
        let line = chars("ab\tcd");
        assert_eq!(display_col(&line, 0, 8), 0);
        assert_eq!(display_col(&line, 2, 8), 2);
        assert_eq!(display_col(&line, 3, 8), 8);
        assert_eq!(display_col(&line, 4, 8), 9);
        assert_eq!(display_col(&line, 6, 8), 10); // col clamped to len 5
        assert_eq!(display_col(&line, 100, 8), 10); // clamped to line len
    }

    #[test]
    fn line_to_spans_coalesces_unstyled() {
        let e = ed("abc");
        let line = line_to_spans(0, win(&chars("abc"), 0, 80).into_iter(), &e, &[]);
        assert_eq!(line.spans.len(), 1);
        assert_eq!(line.spans[0].content, "abc");
    }

    #[test]
    fn line_to_spans_selection_three_spans() {
        let mut e = ed("abc");
        e.bs_mut().mark = Some(Pos { row: 0, col: 1 });
        e.bs_mut().cursor = Pos { row: 0, col: 2 };
        let line = line_to_spans(0, win(&chars("abc"), 0, 80).into_iter(), &e, &[]);
        assert_eq!(line.spans.len(), 3);
        assert_eq!(line.spans[0].content, "a");
        assert_eq!(line.spans[1].content, "b");
        assert_eq!(line.spans[1].style, Style::of(Role::Selection));
        assert_eq!(line.spans[2].content, "c");
    }

    #[test]
    fn line_to_spans_empty_line() {
        let e = ed("");
        let line = line_to_spans(0, win(&chars(""), 0, 80).into_iter(), &e, &[]);
        assert_eq!(line.spans.len(), 0);
    }

    #[test]
    fn line_to_spans_clips_to_max_w() {
        let e = ed("abc");
        let line = line_to_spans(0, win(&chars("abc"), 0, 2).into_iter(), &e, &[]);
        assert_eq!(line.spans.len(), 1);
        assert_eq!(line.spans[0].content, "ab");
    }

    // The draw path hands line_to_spans the row's slice of the merged diagnostics.
    #[test]
    fn line_to_spans_underlines_row_diagnostic() {
        let e = ed("abc");
        let diags = [
            lsp::Diagnostic {
                line: 0,
                col: 1,
                end_col: 3,
                message: "m".into(),
                severity: 1,
            },
            lsp::Diagnostic {
                line: 5,
                col: 0,
                end_col: 2,
                message: "m".into(),
                severity: 1,
            },
        ];
        let line = line_to_spans(0, win(&chars("abc"), 0, 80).into_iter(), &e, &diags[..1]);
        assert_eq!(line.spans.len(), 2);
        assert_eq!(line.spans[0].content, "a");
        assert_eq!(line.spans[0].style, Style::default());
        assert_eq!(line.spans[1].content, "bc");
        assert_eq!(line.spans[1].style, Style::of(Role::DiagError).underline());
    }

    #[test]
    fn text_window_no_tabs_passthrough() {
        let line = chars("abcdefgh");
        let want: Vec<(usize, char)> = line.iter().enumerate().map(|(i, &c)| (i, c)).collect();
        assert_eq!(text_window(&line, 0, 80, 8), want);
        assert_eq!(
            text_window(&line, 5, 8, 8),
            vec![(5, 'f'), (6, 'g'), (7, 'h')]
        );
    }

    #[test]
    fn text_window_tab_straddling_scroll_x() {
        // a: disp 0, tab: disp 1..8, b: disp 8 — window [2, 6) is all tab
        let line = chars("a\tb");
        assert_eq!(
            text_window(&line, 2, 6, 8),
            vec![(1, ' '), (1, ' '), (1, ' '), (1, ' ')]
        );
    }

    #[test]
    fn text_window_exact_fill() {
        let line = chars("a\tb");
        let want = vec![
            (0, 'a'),
            (1, ' '),
            (1, ' '),
            (1, ' '),
            (1, ' '),
            (1, ' '),
            (1, ' '),
            (1, ' '),
            (2, 'b'),
        ];
        assert_eq!(text_window(&line, 0, 9, 8), want);
        assert_eq!(text_window(&line, 0, 100, 8), want);
    }

    #[test]
    fn line_to_spans_window_styles_absolute_cols() {
        let mut e = ed("abcdefgh");
        e.bs_mut().mark = Some(Pos { row: 0, col: 6 });
        e.bs_mut().cursor = Pos { row: 0, col: 7 };
        let line = line_to_spans(0, win(&chars("abcdefgh"), 5, 8).into_iter(), &e, &[]);
        assert_eq!(line.spans.len(), 3);
        assert_eq!(line.spans[0].content, "f");
        assert_eq!(line.spans[1].content, "g");
        assert_eq!(line.spans[1].style, Style::of(Role::Selection));
        assert_eq!(line.spans[2].content, "h");
    }

    #[test]
    fn title_line_survives_a_name_longer_than_the_bar() {
        let long = format!("/tmp/{}/f.txt", "d".repeat(120));
        let t = title_line(60, &long, false, "");
        assert_eq!(t.chars().count(), 60, "{t:?}");
    }

    #[test]
    fn title_line_left_center_right() {
        let banner = format!("  rano {}", env!("CARGO_PKG_VERSION"));
        let t = title_line(80, "foo.rs", true, "auto");
        assert!(t.starts_with(&banner), "{t:?}");
        assert!(t.contains("foo.rs"));
        assert!(t.contains('*'));
        assert!(t.trim_end().ends_with("auto"));
        let t = title_line(80, "", false, "");
        assert!(t.starts_with(&banner), "{t:?}");
        assert!(!t.contains('*'));
        let t = title_line(3, "x", false, "");
        assert_eq!(t.chars().count(), 3);
    }

    #[test]
    fn completion_popup_draws_with_selection() {
        let mut e = ed("pri\n");
        e.completion = Some(crate::editor::CompletionPopup {
            items: vec![
                crate::lsp::CompletionItem {
                    label: "print!".into(),
                    kind: 3,
                    insert: "print!".into(),
                    sort: "print!".into(),
                    filter: "print!".into(),
                },
                crate::lsp::CompletionItem {
                    label: "println!".into(),
                    kind: 3,
                    insert: "println!".into(),
                    sort: "println!".into(),
                    filter: "println!".into(),
                },
            ],
            sel: 1,
            row: 0,
            col: 0,
        });
        let terminal = Screen::of(&e, 40, 24);
        let buf = &terminal;
        let row = |y: u16| -> String {
            (0..40)
                .map(|x| buf.cell((x, y)).unwrap().symbol.as_str())
                .collect()
        };
        assert!(row(2).contains("print!"));
        assert!(row(3).contains("println!"));
        let cell = buf.cell((3, 3)).unwrap();
        assert_eq!(cell.style.top(), Role::Selected);
        assert!(row(2).contains("fn"));
    }

    #[test]
    fn a_completion_popup_in_a_narrow_pane_does_not_panic() {
        let label = "x".repeat(40);
        for width in [5, 8, 20] {
            let mut e = ed("pri\n");
            e.completion = Some(crate::editor::CompletionPopup {
                items: vec![crate::lsp::CompletionItem {
                    label: label.clone(),
                    kind: 3,
                    insert: label.clone(),
                    sort: label.clone(),
                    filter: label.clone(),
                }],
                sel: 0,
                row: 0,
                col: 0,
            });
            let terminal = Screen::of(&e, width, 24);
            assert_eq!(terminal.buf.area().width, width);
        }
    }

    #[test]
    fn idle_status_row_shows_cursor_position() {
        let mut e = ed("hello\nworld\n");
        e.bs_mut().cursor = Pos { row: 1, col: 3 };
        let terminal = Screen::of(&e, 40, 24);
        let buf = &terminal;
        let row = |y: u16| -> String {
            (0..40)
                .map(|x| buf.cell((x, y)).unwrap().symbol.as_str())
                .collect()
        };
        // Status row = height-3 = 21: "Ln 2, Col 4" right-aligned.
        assert!(row(21).ends_with("Ln 2, Col 4"), "row21={:?}", row(21));
        e.flash("saved");
        let terminal = Screen::of(&e, terminal.buf.area().width, terminal.buf.area().height);
        let buf = &terminal;
        let row = |y: u16| -> String {
            (0..40)
                .map(|x| buf.cell((x, y)).unwrap().symbol.as_str())
                .collect()
        };
        assert!(row(21).contains("saved"));
        assert!(row(21).ends_with("Ln 2, Col 4"), "row21={:?}", row(21));
    }

    #[test]
    fn function_bar_layout_at_width_80() {
        let e = ed("x");
        let terminal = Screen::of(&e, 80, 24);
        let buf = &terminal;
        let row = |y: u16| -> String {
            (0..80)
                .map(|x| buf.cell((x, y)).unwrap().symbol.as_str())
                .collect()
        };
        let top = row(22);
        let bottom = row(23);
        assert!(top.starts_with("C-g Help…"), "{top}");
        assert!(top.contains("C-o Write Out"), "{top}");
        assert!(bottom.starts_with("C-x Exit"), "{bottom}");
        assert!(bottom.contains("C-r Read File"), "{bottom}");
        // key_notation = nano: nano's own bar.
        let mut e = ed("x");
        e.config.notation = crate::keymap::Notation::Nano;
        let terminal = Screen::of(&e, terminal.buf.area().width, terminal.buf.area().height);
        let buf = &terminal;
        let row = |y: u16| -> String {
            (0..80)
                .map(|x| buf.cell((x, y)).unwrap().symbol.as_str())
                .collect()
        };
        assert!(row(22).starts_with("^G Help…"), "{}", row(22));
        assert!(row(23).starts_with("^X Exit"), "{}", row(23));
    }

    #[test]
    fn draw_gutter_colors_diagnostic_rows() {
        let mut e = ed("aa\nbb\ncc");
        e.show_line_numbers = true;
        e.bs_mut().lsp_diags = vec![
            crate::lsp::Diagnostic {
                line: 0,
                col: 0,
                end_col: 1,
                message: "e".into(),
                severity: 1,
            },
            crate::lsp::Diagnostic {
                line: 1,
                col: 0,
                end_col: 1,
                message: "w".into(),
                severity: 2,
            },
        ];
        let terminal = Screen::of(&e, 40, 24);
        let buf = &terminal;
        let role = |y| buf.cell((1, y)).unwrap().style.top();
        assert_eq!(role(1), Role::DiagError);
        assert_eq!(role(2), Role::DiagWarning);
        assert_eq!(role(3), Role::Faint);
    }

    #[test]
    fn line_to_spans_tab_expands_with_tab_style() {
        let mut e = ed("a\tb");
        e.bs_mut().mark = Some(Pos { row: 0, col: 1 });
        e.bs_mut().cursor = Pos { row: 0, col: 2 };
        let line = line_to_spans(
            0,
            text_window(&chars("a\tb"), 0, 80, 8).into_iter(),
            &e,
            &[],
        );
        assert_eq!(line.spans.len(), 3);
        assert_eq!(line.spans[0].content, "a");
        assert_eq!(line.spans[1].content, "       ");
        assert_eq!(line.spans[1].style, Style::of(Role::Selection));
        assert_eq!(line.spans[2].content, "b");
    }

    #[test]
    fn draw_gutter_layout_and_cursor() {
        let mut e = ed("aa\nbb\ncc\ndd\nee\nff\ngg\nhh\nii\njj\nkk\nll");
        e.show_line_numbers = true;
        e.bs_mut().cursor = Pos { row: 2, col: 1 };
        let terminal = Screen::of(&e, 40, 24);
        let g = gutter_width(12); // 3
        assert_eq!(g, 3);
        let buf = &terminal;
        assert_eq!(buf.cell((1, 1)).unwrap().symbol.as_str(), "1"); // " 1 "
        assert_eq!(buf.cell((2, 1)).unwrap().symbol.as_str(), " ");
        assert_eq!(buf.cell((3, 1)).unwrap().symbol.as_str(), "a"); // text at x = g
        assert_eq!(terminal.cursor, Some((4, 3))); // g + disp(1) - 0
    }

    #[test]
    fn draw_wraps_long_lines() {
        let mut e = ed(&format!("{}\nshort", "a".repeat(50)));
        e.show_line_numbers = true;
        e.text_w = 40; // match the backend; the run loop keeps these in sync
        e.ensure_wrap_prefix();
        e.bs_mut().cursor = Pos { row: 0, col: 40 };
        let terminal = Screen::of(&e, 40, 24);
        let buf = &terminal;
        // view_w = 40 - 3 = 37: pane row 1 renders 37 a's, row 2 the other 13.
        assert_eq!(buf.cell((3, 1)).unwrap().symbol.as_str(), "a");
        assert_eq!(buf.cell((39, 1)).unwrap().symbol.as_str(), "a");
        assert_eq!(buf.cell((3, 2)).unwrap().symbol.as_str(), "a");
        assert_eq!(buf.cell((15, 2)).unwrap().symbol.as_str(), "a");
        assert_eq!(buf.cell((16, 2)).unwrap().symbol.as_str(), " ");
        assert_eq!(buf.cell((1, 1)).unwrap().symbol.as_str(), "1");
        assert_eq!(buf.cell((1, 2)).unwrap().symbol.as_str(), " ");
        assert_eq!(buf.cell((1, 3)).unwrap().symbol.as_str(), "2");
        assert_eq!(buf.cell((3, 5)).unwrap().symbol.as_str(), " ");
        assert_eq!(buf.cell((1, 5)).unwrap().symbol.as_str(), " ");
        // Cursor at (0, 40): visual row 1, display col 40 → x = 3 + 40 % 37.
        assert_eq!(terminal.cursor, Some((6, 2)));
    }

    #[test]
    fn draw_no_gap_when_top_line_partially_scrolled() {
        // Line 0 is 847 chars = 11 segments at view_w 77; at scroll 3 the next line
        // must sit directly below the last segment.
        let mut e = ed(&format!("{}\nshort", "a".repeat(847)));
        e.show_line_numbers = true;
        e.text_w = 80;
        e.ensure_wrap_prefix();
        e.bs_mut().scroll = 3;
        let terminal = Screen::of(&e, 80, 40);
        let buf = &terminal;
        // view_w = 80 - 3 = 77: at scroll 3 the viewport shows 3..10, then "short".
        assert_eq!(buf.cell((3, 1)).unwrap().symbol.as_str(), "a");
        assert_eq!(
            buf.cell((79, 8)).unwrap().symbol.as_str(),
            "a",
            "last segment row full"
        );
        assert_eq!(
            buf.cell((3, 9)).unwrap().symbol.as_str(),
            "s",
            "next line directly below"
        );
        assert_eq!(buf.cell((4, 9)).unwrap().symbol.as_str(), "h");
    }

    #[test]
    fn draw_wraps_tabbed_line() {
        let mut e = ed(&format!("\t{}", "a".repeat(40)));
        e.tab_width = 8;
        e.show_line_numbers = true;
        e.text_w = 40;
        e.ensure_wrap_prefix();
        let terminal = Screen::of(&e, 40, 24);
        let buf = &terminal;
        // view_w = 37: tab = cols 0..8, then 40 a's → segment 0 = 8 spaces + 29 a's.
        assert_eq!(buf.cell((3, 1)).unwrap().symbol.as_str(), " ");
        assert_eq!(buf.cell((10, 1)).unwrap().symbol.as_str(), " ");
        assert_eq!(buf.cell((11, 1)).unwrap().symbol.as_str(), "a");
        assert_eq!(buf.cell((39, 1)).unwrap().symbol.as_str(), "a");
        assert_eq!(buf.cell((3, 2)).unwrap().symbol.as_str(), "a");
        assert_eq!(buf.cell((13, 2)).unwrap().symbol.as_str(), "a");
        assert_eq!(buf.cell((14, 2)).unwrap().symbol.as_str(), " ");
        assert_eq!(buf.cell((1, 1)).unwrap().symbol.as_str(), "1");
        assert_eq!(buf.cell((1, 2)).unwrap().symbol.as_str(), " ");
    }

    #[test]
    fn draw_colours_markdown_constructs_on_screen() {
        let src = "# H\n\n**bold** `code` *it*\n\n```rust\nlet x = 1;\n```\n";
        let mut e = ed_named("x.md", src);
        e.show_line_numbers = false;
        let terminal = Screen::of(&e, 30, 24);
        let buf = &terminal;
        let cell = |x: u16, y: u16| buf.cell((x, y)).unwrap().style.clone();
        let want = |s: Style| s;
        use Style as S;
        // Row 3: each construct's inner text and its delimiter, all distinct.
        assert_eq!(cell(2, 3), want(S::of(Role::Strong)), "strong text");
        assert_eq!(cell(10, 3), want(S::of(Role::Code)), "code span");
        assert_eq!(cell(17, 3), want(S::new().italic()), "emphasis");
        assert_eq!(cell(0, 3), want(S::of(Role::Punctuation)), "the delimiter");
        assert_eq!(cell(2, 1), want(S::of(Role::TypeName)), "heading text");
        assert_eq!(cell(0, 6), want(S::of(Role::Code)), "fence body");
    }

    #[test]
    fn display_width_counts_wide_characters_as_two() {
        assert_eq!(display_width(&chars("中文"), 8), 4);
        assert_eq!(display_width(&chars("こんにちは"), 8), 10);
        assert_eq!(display_width(&chars("😀"), 8), 2);
        assert_eq!(display_width(&chars("e\u{301}"), 8), 1);
        assert_eq!(display_width(&chars("\u{1f468}\u{200d}\u{1f469}"), 8), 2);
        assert_eq!(display_width(&chars("中\t"), 8), 8);
    }

    #[test]
    fn display_col_and_char_at_display_agree_for_wide_rows() {
        let line = chars("中文字");
        assert_eq!(display_col(&line, 0, 8), 0);
        assert_eq!(display_col(&line, 1, 8), 2);
        assert_eq!(display_col(&line, 3, 8), 6);
        assert_eq!(char_at_display(&line, 0, 8), 0);
        assert_eq!(char_at_display(&line, 1, 8), 0, "the right half of 中");
        assert_eq!(char_at_display(&line, 2, 8), 1);
        assert_eq!(char_at_display(&line, 3, 8), 1);
        assert_eq!(char_at_display(&line, 99, 8), 3, "past EOL → line end");
    }

    #[test]
    fn char_at_display_never_lands_inside_a_cluster() {
        // "e◌́" is one column holding two code points: no display column maps
        // inside the cluster, so a click never splits base from accent.
        let line = chars("e\u{301}x");
        assert_eq!(char_at_display(&line, 0, 8), 0);
        assert_eq!(
            char_at_display(&line, 1, 8),
            2,
            "the cell is `x`, not the accent"
        );
        assert_eq!(
            display_col(&line, 1, 8),
            1,
            "the cursor sits past the glyph"
        );
        assert_eq!(display_col(&line, 2, 8), 1, "…in the same cell as `x`");
    }

    #[test]
    fn draw_wraps_wide_characters_whole() {
        // 5 CJK characters = 10 columns in a 4-column view: rows of 2, 2 and 1.
        let mut e = ed("中文字语言\nx");
        e.show_line_numbers = false;
        e.text_w = 4;
        e.ensure_wrap_prefix();
        let terminal = Screen::of(&e, 4, 12);
        let buf = &terminal;
        let sym = |x: u16, y: u16| buf.cell((x, y)).unwrap().symbol.as_str().to_string();
        assert_eq!(sym(0, 1), "中");
        assert_eq!(sym(2, 1), "文");
        assert_eq!(sym(0, 2), "字");
        assert_eq!(sym(2, 2), "语");
        assert_eq!(sym(0, 3), "言");
        assert_eq!(sym(0, 4), "x");
    }

    #[test]
    fn draw_never_splits_a_combining_mark_from_its_base() {
        // Four one-column clusters in a one-column view: one whole cluster per row.
        let mut e = ed(&format!("{}x", "e\u{301}".repeat(3)));
        e.show_line_numbers = false;
        e.text_w = 1;
        e.ensure_wrap_prefix();
        let terminal = Screen::of(&e, 1, 12);
        let buf = &terminal;
        for y in 1..=3 {
            assert_eq!(
                buf.cell((0, y)).unwrap().symbol.as_str(),
                "e\u{301}",
                "row {y} split the cluster"
            );
        }
        assert_eq!(buf.cell((0, 4)).unwrap().symbol.as_str(), "x");
    }

    #[test]
    fn draw_no_gutter_text_at_x0() {
        let mut e = ed("aa\nbb");
        e.show_line_numbers = false;
        let terminal = Screen::of(&e, 40, 24);
        let buf = &terminal;
        assert_eq!(buf.cell((0, 1)).unwrap().symbol.as_str(), "a");
        assert_eq!(terminal.cursor, Some((0, 1)));
    }

    /// The pane the tests below draw into: away from every edge, so an origin ignored
    /// shows.
    const PANE: Rect = Rect {
        x: 10,
        y: 5,
        width: 40,
        height: 20,
    };

    /// Paint the whole frame with `#`, then the editor into `PANE`, as a host would.
    fn draw_pane(e: &Editor) -> Screen {
        let mut buf = Buffer::empty(Rect::new(0, 0, 60, 30));
        for y in 0..30 {
            buf.set_str(0, y, &"#".repeat(60), &Style::new(), 60);
        }
        let cursor = draw_in(&mut buf, PANE, e);
        Screen { buf, cursor }
    }

    fn outside_is_untouched(t: &Screen) {
        let buf = t;
        for y in 0..30u16 {
            for x in 0..60u16 {
                if !PANE.contains(x, y) {
                    assert_eq!(
                        buf[(x, y)].symbol.as_str(),
                        "#",
                        "cell ({x}, {y}) outside the pane"
                    );
                }
            }
        }
    }

    #[test]
    fn a_bare_pane_is_text_and_nothing_reversed() {
        let mut e = ed("aa\nbb\ncc\ndd");
        e.show_line_numbers = true;
        e.set_chrome(crate::editor::Chrome::BARE);
        e.set_area(PANE.into());
        // `BARE` is `WhenBusy`: idle, the status row is the text's too.
        assert_eq!(e.text_h, PANE.height as usize, "the whole pane is text");
        e.bs_mut().cursor = Pos { row: 2, col: 1 };
        let t = draw_pane(&e);
        outside_is_untouched(&t);
        let g = gutter_width(4) as u16;
        let buf = &t;
        assert_eq!(
            buf[(PANE.x + g, PANE.y)].symbol.as_str(),
            "a",
            "text on the first row"
        );
        assert_eq!(buf[(PANE.x + g, PANE.y + 2)].symbol.as_str(), "c");
        let bottom: String = (PANE.x..PANE.right())
            .map(|x| {
                buf[(x, PANE.y + PANE.height - 1)]
                    .symbol
                    .as_str()
                    .to_string()
            })
            .collect();
        assert!(bottom.trim().is_empty(), "no status row: {bottom:?}");
        assert_eq!(t.cursor, Some((PANE.x + g + 1, PANE.y + 2)));
        for y in PANE.y..PANE.bottom() {
            for x in PANE.x..PANE.right() {
                let st = &buf[(x, y)].style;
                assert!(
                    !st.roles().any(|r| matches!(r, Role::Bar | Role::Selected))
                        && !st.attrs.contains(crate::style::Attrs::REVERSE),
                    "a reversed cell at ({x}, {y}) in a bare pane"
                );
            }
        }
        e.handle_mouse(crate::term::MouseEvent {
            kind: crate::term::MouseKind::Press(crate::term::MouseButton::Left),
            x: PANE.x + g,
            y: PANE.y,
            mods: Default::default(),
        });
        assert_eq!(e.bs().cursor.row, 0, "a click on the first row");
        let title = e.frame_title();
        assert!(!title.modified && !title.read_only);
        assert!(!e.key_hints().is_empty(), "the bar's keys");
    }

    /// `WhenBusy`: the row is the text's while it has nothing to say, and comes back for the
    /// prompt — which is the only reason it is rano's at all.
    #[test]
    fn a_when_busy_status_row_is_absent_idle_and_present_under_a_prompt() {
        let mut e = ed(&"x\n".repeat(30));
        e.show_line_numbers = false;
        e.set_chrome(crate::editor::Chrome::BARE);
        e.set_area(PANE.into());
        assert_eq!(e.text_h, PANE.height as usize, "the whole pane is text");
        let t = draw_pane(&e);
        outside_is_untouched(&t);
        let bottom = |t: &Screen| -> String {
            (PANE.x..PANE.right())
                .map(|x| t[(x, PANE.y + PANE.height - 1)].symbol.as_str().to_string())
                .collect()
        };
        // The last line of the text is on the row the status line would have taken, and no
        // `Ln` readout is anywhere in the pane.
        assert!(bottom(&t).trim_end().starts_with('x'), "{:?}", bottom(&t));
        let all: String = (PANE.y..PANE.bottom())
            .flat_map(|y| (PANE.x..PANE.right()).map(move |x| (x, y)))
            .map(|(x, y)| t[(x, y)].symbol.as_str().to_string())
            .collect();
        assert!(!all.contains("Ln "), "{all:?}");

        e.prompt = Some(Prompt {
            kind: crate::prompt::PromptKind::Search,
            text: "ab".into(),
            cursor: 2,
        });
        // A host ticks between the key that opened the prompt and the frame that draws it.
        e.tick(std::time::Instant::now());
        assert_eq!(
            e.text_h,
            PANE.height as usize - 1,
            "the row is the prompt's now"
        );
        let t = draw_pane(&e);
        outside_is_untouched(&t);
        assert!(bottom(&t).starts_with("Search: ab"), "{:?}", bottom(&t));
        assert_eq!(
            t.cursor,
            Some((PANE.x + 10, PANE.y + PANE.height - 1)),
            "the caret is in the prompt"
        );

        // Closed again, the row goes back to the text.
        e.prompt = None;
        e.tick(std::time::Instant::now());
        assert_eq!(e.text_h, PANE.height as usize);
        let t = draw_pane(&e);
        assert!(bottom(&t).trim_end().starts_with('x'), "{:?}", bottom(&t));
    }

    /// Two editors in one process, each drawn and emitted under its own rano theme: two looks,
    /// and the process's theme back in force after both.
    #[test]
    fn two_editors_in_one_process_emit_under_their_own_themes() {
        let pane = |text: &str| {
            let mut e = ed(text);
            e.show_line_numbers = true;
            e.set_area(PANE.into());
            e
        };
        let (first, second) = (pane("aa\nbb\ncc\ndd"), pane("ww\nxx\nyy\nzz"));
        let theme = |name: &str, spec: &str| crate::theme::Theme::parse(name, spec).0;
        let (grey_theme, amber_theme) = (
            theme("grey", "faint = \"fg:#808080\"\n"),
            theme("amber", "faint = \"fg:#ffb000\"\n"),
        );
        crate::theme::set_active(Some(theme("process", "faint = \"fg:#0000ff\"\n")));
        // The rows as the terminal takes them, built where the theme is in force: the gutter's
        // numbers are the one role a plain pane draws.
        let emit = |e: &Editor, t: Option<crate::theme::Theme>| {
            crate::theme::scoped(t, || draw_pane(e).buf.emit(crate::style::Palette::Colour))
                .join("")
        };
        let (grey, amber) = (
            emit(&first, Some(grey_theme)),
            emit(&second, Some(amber_theme)),
        );
        assert!(
            grey.contains("\x1b[38;2;128;128;128m"),
            "the first pane's gutter in grey"
        );
        assert!(
            amber.contains("\x1b[38;2;255;176;0m"),
            "the second pane's gutter in amber"
        );
        assert!(
            !grey.contains("\x1b[38;2;255;176;0m") && !amber.contains("\x1b[38;2;128;128;128m"),
            "neither pane took the other's theme"
        );
        // And the next draw, scoped to nothing, is the process's own again.
        let after = emit(&first, None);
        assert!(after.contains("\x1b[38;2;0;0;255m"), "blue, the process's");
        crate::theme::set_active(None);
        assert_eq!(crate::theme::active_name(), None);
    }

    /// A bar keeps whole hints: a narrow frame drops the ones that do not fit, it never cuts
    /// one into a different hint.
    #[test]
    fn a_bar_drops_whole_hints_instead_of_cutting_them() {
        let hints = ["q: close", "\u{2191}\u{2193} PgUp PgDn: scroll"];
        let wide = titled_hints("file.txt", &hints, 60);
        assert!(wide.ends_with("PgUp PgDn: scroll"), "{wide}");
        let narrow = titled_hints("file.txt", &hints, 20);
        assert!(narrow.ends_with("q: close"), "the one that fits: {narrow}");
        assert!(
            !narrow.contains("PgUp"),
            "the one that does not is gone: {narrow}"
        );
        // The global bar's rows are whole entries too.
        let names = vec!["C-g Help…".to_string(), "C-x Exit".to_string()];
        let rows = hint_rows(&names, 10, 1);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(rows[0].contains("C-g"), "{rows:?}");
        assert!(!rows[0].contains("C-x"), "no half of the next: {rows:?}");
        assert!(
            rows[0].contains("(+1)"),
            "and it says what it left out: {rows:?}"
        );
        // A name that does not fit a row of its own is not started at all.
        let long = vec!["C-a A".to_string(), "a-very-long-hint-name".to_string()];
        let rows = hint_rows(&long, 10, 2);
        for r in &rows {
            assert!(r.chars().count() <= 10, "{r:?} is past the width");
            assert!(!r.contains("a-very"), "not started at all: {r:?}");
        }
        // With a second row allowed the next name goes there whole, never cut.
        let rows = hint_rows(&names, 10, 2);
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[1].trim(), "C-x Exit");
    }

    #[test]
    fn draw_in_keeps_to_its_area_and_puts_the_cursor_inside() {
        let mut e = ed("aa\nbb\ncc\ndd");
        e.show_line_numbers = true;
        e.set_area(PANE.into());
        e.bs_mut().cursor = Pos { row: 2, col: 1 };
        let t = draw_pane(&e);
        outside_is_untouched(&t);
        let g = gutter_width(4) as u16;
        let buf = &t;
        assert_eq!(buf[(PANE.x + g, PANE.y + 1)].symbol.as_str(), "a");
        assert_eq!(buf[(PANE.x + g, PANE.y + 3)].symbol.as_str(), "c");
        let status: String = (PANE.x..PANE.right())
            .map(|x| {
                buf[(x, PANE.y + PANE.height - 3)]
                    .symbol
                    .as_str()
                    .to_string()
            })
            .collect();
        assert!(status.trim_end().ends_with("Ln 3, Col 2"), "{status:?}");
        assert_eq!(t.cursor, Some((PANE.x + g + 1, PANE.y + 1 + 2)));
    }

    #[test]
    fn draw_in_puts_a_prompt_and_its_cursor_on_the_panes_status_row() {
        let mut e = ed("text");
        e.set_area(PANE.into());
        e.prompt = Some(Prompt {
            kind: crate::prompt::PromptKind::Search,
            text: "ab".into(),
            cursor: 2,
        });
        let t = draw_pane(&e);
        outside_is_untouched(&t);
        let row = PANE.y + PANE.height - 3;
        let buf = &t;
        let line: String = (PANE.x..PANE.right())
            .map(|x| buf[(x, row)].symbol.as_str().to_string())
            .collect();
        assert!(line.starts_with("Search: ab"), "{line:?}");
        assert_eq!(t.cursor, Some((PANE.x + 10, row)));
    }

    /// The search label is built when the row is drawn, not when the prompt opened: `M-C` with
    /// the prompt already open changes it, and the caret moves with the longer label.
    #[test]
    fn the_search_label_shows_a_toggle_pressed_while_the_prompt_is_open() {
        let mut e = ed("text");
        e.set_area(PANE.into());
        e.prompt = Some(Prompt {
            kind: crate::prompt::PromptKind::Search,
            text: "ab".into(),
            cursor: 2,
        });
        let row = |e: &Editor| {
            let t = draw_pane(e);
            let y = PANE.y + PANE.height - 3;
            let text: String = (PANE.x..PANE.right())
                .map(|x| t[(x, y)].symbol.as_str().to_string())
                .collect();
            (text, t.cursor)
        };
        assert!(row(&e).0.starts_with("Search: ab"), "{:?}", row(&e).0);
        e.handle_key(crate::term::KeyEvent::alt(crate::term::KeyCode::Char('c')));
        let (line, cur) = row(&e);
        assert!(line.starts_with("Search [case]: ab"), "{line:?}");
        assert_eq!(
            cur,
            Some((PANE.x + 17, PANE.y + PANE.height - 3)),
            "the caret followed the longer label"
        );
        e.handle_key(crate::term::KeyEvent::alt(crate::term::KeyCode::Char('r')));
        let (line, _) = row(&e);
        assert!(line.starts_with("Search [case] [re]: ab"), "{line:?}");
        // And off again, both of them: nothing sticks to a label that no longer means it.
        e.handle_key(crate::term::KeyEvent::alt(crate::term::KeyCode::Char('c')));
        e.handle_key(crate::term::KeyEvent::alt(crate::term::KeyCode::Char('r')));
        let (line, _) = row(&e);
        assert!(line.starts_with("Search: ab"), "{line:?}");
    }

    #[test]
    fn draw_in_keeps_overlays_inside_too() {
        // The which-key card and the M-x list are rows a full-frame layout put at x = 0.
        let mut e = ed("text");
        e.set_area(PANE.into());
        e.handle_key(crate::term::KeyEvent::alt(crate::term::KeyCode::Char('x')));
        assert!(e.palette.is_some(), "M-x opens the palette");
        let t = draw_pane(&e);
        outside_is_untouched(&t);
    }

    #[test]
    fn a_click_is_mapped_through_the_panes_origin() {
        use crate::term::{Mods, MouseButton, MouseEvent, MouseKind};
        let mut e = ed("aa\nbb\ncc\ndd");
        e.show_line_numbers = false;
        e.set_area(PANE.into());
        let click = |x: u16, y: u16| MouseEvent {
            kind: MouseKind::Press(MouseButton::Left),
            x,
            y,
            mods: Mods::NONE,
        };
        assert!(e.handle_mouse(click(PANE.x + 1, PANE.y + 3)));
        assert_eq!(e.bs().cursor, Pos { row: 2, col: 1 });
        assert!(!e.handle_mouse(click(PANE.x - 1, PANE.y + 1)));
        assert!(!e.handle_mouse(click(PANE.x + 1, PANE.bottom())));
        assert_eq!(e.bs().cursor, Pos { row: 2, col: 1 });
    }

    #[test]
    fn set_area_sizes_the_text_viewport() {
        let mut e = ed("x");
        assert!(e.set_area(PANE.into()));
        // A 40-column pane: `text_w` is grid plus gutter, which is the whole pane.
        assert_eq!((e.text_w, e.text_h), (40, 16));
        assert!(!e.set_area(PANE.into()), "the same area is not a change");
    }
}
