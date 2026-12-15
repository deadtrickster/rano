//! A view drawn over the text: the save question's diff, M-P's patch, conflict,
//! markdown and picture views, or a host's review. Re-rendered on width or change.

use std::path::PathBuf;

use crate::conflict::{Compare, Take};
use crate::diff::DiffConfig;
use crate::render::{Line, Span, Style};
use crate::sidediff::{EditView, edit_view, render_edit_view};
use crate::style::{Palette, Role};

use crate::buffer::Pos;
use crate::editor::{ActionKind, Editor};
use crate::syntax::Lang;

pub enum Source {
    Save {
        path: PathBuf,
        disk: String,
        mine: String,
    },
    /// A diff or patch buffer's text.
    Patch { name: String, text: String },
    Markdown {
        name: String,
        text: String,
        /// Read when the view opened, not while a frame is drawn: a reference's
        /// target is not in the rendered rows.
        images: Vec<Img>,
    },
    /// A PNG drawn as placeholder cells the terminal fills from its own copy.
    Picture {
        name: String,
        /// Hashed from the file's name: placeholders and upload must name the same
        /// image.
        id: u32,
        /// Base64 bytes, never re-read — the same picture whatever box it is drawn in.
        png: String,
        intrinsic: (u32, u32),
        /// The cell box the placeholders draw, re-cut when the width moves.
        cells: (u32, u32),
    },
    Conflict {
        name: String,
        text: String,
        current: usize,
        compare: Compare,
        sections: Vec<usize>,
    },
    Review {
        name: String,
        change: crate::review::Change,
    },
    /// A CSV or JSON file read as a table. The records are read once, when the view opens, so
    /// a resize redraws the window instead of reading the document again.
    Table {
        name: String,
        table: crate::table::Table,
    },
}

/// What a text renders as — the one decision `M-p` and `C-r` share, extracted so the
/// reload cannot route a file differently than the preview that opened it did.
enum Rendered {
    Picture,
    Conflict,
    Patch,
    Markdown,
    Table(crate::table::Table),
    /// Nothing renders, and the reason when the NAME promised a shape the text did not keep:
    /// "not a diff or patch" is the wrong answer to someone who previewed a CSV.
    Nothing(Option<&'static str>),
}

fn rendered_kind(named: Option<&std::path::Path>, text: &str, first: Option<&str>) -> Rendered {
    // A picture file is asked about by name, not bytes: the buffer holds a lossy
    // decode the conflict and patch questions cannot use.
    if crate::image::kind(named).is_some() {
        return Rendered::Picture;
    }
    // Conflicts first: a patch with markers in it is mid-merge too.
    if crate::conflict::has_conflicts(text) {
        return Rendered::Conflict;
    }
    if crate::syntax::detect(named, first) == Some(Lang::Diff) || looks_like_a_patch(text) {
        return Rendered::Patch;
    }
    // A table only where the name says one: a text file with commas in it is a text file.
    let mut table_reason = None;
    match crate::table::parse(named, text) {
        crate::table::Parsed::Table(table) => return Rendered::Table(table),
        crate::table::Parsed::NotATable(why) => table_reason = Some(why),
        crate::table::Parsed::Nothing => {}
    }
    // The text is asked about too, not just the name: an answer named after a
    // non-markdown file opens with a heading `detect` passes over.
    if crate::syntax::detect(named, first) == Some(Lang::Markdown) || looks_like_markdown(text) {
        return Rendered::Markdown;
    }
    Rendered::Nothing(table_reason)
}

/// A picture named by a rendered document; `alt` and `target` find its row.
#[derive(Debug, Clone)]
pub struct Img {
    pub id: u32,
    pub alt: String,
    pub target: String,
    pub png: String,
    pub intrinsic: (u32, u32),
    pub cells: (u32, u32),
}

impl Source {
    /// Positive, so a source added later has to ask for the split deliberately.
    fn has_a_split(&self) -> bool {
        matches!(
            self,
            Source::Save { .. }
                | Source::Patch { .. }
                | Source::Conflict { .. }
                | Source::Review { .. }
        )
    }
}

pub struct DiffView {
    pub source: Source,
    pub split: bool,
    pub top: usize,
    width: usize,
    /// The editor's text grid, so switching to a preview moves no column.
    column: usize,
    margin: usize,
    pub lines: Vec<Line>,
    /// **A selection over the RENDERED lines**, not over the buffer: a preview's rows are what the
    /// renderer made of the text (wrapped, folded, bulleted), so its seventh row is not the file's
    /// seventh line. The position is a **line index into `lines`** and a **char index into that
    /// line's plain text**, which is what makes a drop of the mouse and a `put` at a screen column
    /// agree in one coordinate system.
    pub sel: Option<(ViewPos, ViewPos)>,
}

/// A position in a rendered view: which line, and which character of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ViewPos {
    pub line: usize,
    pub col: usize,
}

impl DiffView {
    fn new(source: Source, split: bool, width: usize, column: usize, margin: usize) -> Self {
        let mut v = DiffView {
            source,
            split,
            top: 0,
            width: 0,
            column,
            margin,
            lines: Vec::new(),
            sel: None,
        };
        v.render(width);
        v
    }

    fn render(&mut self, width: usize) {
        let cfg = DiffConfig {
            width,
            palette: Palette::Colour,
            context: 3,
            line_numbers: true,
            intra_line: true,
            // The view scrolls, so nothing is dropped.
            max_rows: usize::MAX,
        };
        let view = edit_view(self.split);
        self.lines = match &mut self.source {
            Source::Save { path, disk, mine } => {
                let shown = path.display().to_string();
                render_edit_view(&shown, disk, mine, 1, 1, &cfg, view)
            }
            Source::Patch { text, .. } => {
                crate::patch::render(&crate::patch::parse(text), &cfg, view)
            }
            Source::Markdown { text, images, .. } => {
                let mut rows = crate::markdown::render_blocks(
                    &crate::markdown::lex(text),
                    self.column,
                    &crate::markdown::RenderOptions::default(),
                );
                splice_pictures(&mut rows, images, self.column);
                indent(&mut rows, self.margin);
                rows
            }
            Source::Picture {
                id,
                intrinsic,
                cells,
                ..
            } => {
                *cells = cells_for(*intrinsic, width);
                crate::term::graphics::image_lines(*id, cells.0, cells.1)
            }
            Source::Conflict {
                name,
                text,
                current,
                compare,
                sections,
            } => match crate::conflict::render_view(name, text, &cfg, view, *compare, *current) {
                Some(v) => {
                    *sections = v.sections;
                    v.lines
                }
                None => {
                    sections.clear();
                    Vec::new()
                }
            },
            Source::Review { name, change } => render_edit_view(
                name,
                &change.before,
                &change.after,
                change.before_start.max(1),
                change.after_start.max(1),
                &cfg,
                view,
            ),
            Source::Table { table, .. } => {
                let mut rows = crate::table::render(table, self.column);
                indent(&mut rows, self.margin);
                rows
            }
        };
        self.width = width;
        self.top = self.top.min(self.lines.len().saturating_sub(1));
    }

    pub fn view(&self) -> EditView {
        edit_view(self.split)
    }

    /// The title row's prefix; the file name follows it.
    pub fn mode_word(&self) -> &'static str {
        match &self.source {
            Source::Save { .. } => "Save conflict",
            Source::Patch { .. } => "Patch",
            Source::Markdown { .. } => "Markdown",
            Source::Picture { .. } => "Picture",
            Source::Conflict { .. } => "Conflicts",
            Source::Review { .. } => "Review",
            Source::Table { .. } => "Table",
        }
    }

    pub fn header(&self) -> String {
        let view = match self.view() {
            EditView::Split => "split",
            EditView::Unified => "unified",
        };
        match &self.source {
            Source::Save { path, .. } => format!(
                " Saving would change {} ({view})   s: split/unified  y: save anyway  n: don't  Esc: back",
                path.display()
            ),
            Source::Patch { name, .. } => {
                format!(" Patch {name} ({view})   s: split/unified  Esc: back to the text")
            }
            Source::Markdown { name, .. } => {
                format!(" Markdown {name}   Esc: back to the text")
            }
            Source::Picture { name, cells, .. } => format!(
                " Picture {name} ({}×{} cells)   Esc: back to the text",
                cells.0, cells.1
            ),
            Source::Review { name, .. } => format!(
                " Review {name} ({view})   s: split/unified  a/r: accept/reject  A/R: every hunk  M-s: send your place  Esc: to the text"
            ),
            Source::Table { name, table } => {
                let drawn = if table.more {
                    format!("first {} rows", table.rows.len())
                } else {
                    format!("{} rows", table.rows.len())
                };
                format!(
                    " Table {name} ({} columns, {drawn})   Esc: back to the text",
                    table.head.len()
                )
            }
            Source::Conflict {
                current,
                sections,
                compare,
                ..
            } => {
                let cmp = match compare {
                    Compare::OursTheirs => "ours/theirs",
                    Compare::BaseOurs => "base/ours",
                    Compare::BaseTheirs => "base/theirs",
                };
                format!(
                    " Conflict {}/{} ({view}, {cmp})   n/p: next/prev  o/t: take ours/theirs  b/B: both  c: compare  s: split  Esc: back",
                    current + 1,
                    sections.len()
                )
            }
        }
    }

    fn answers_save(&self) -> bool {
        matches!(self.source, Source::Save { .. })
    }
}

/// Rows a view gets: the whole text area, since the title names the mode. Public because the
/// host draws the split rule's thumb from the same number.
pub fn body_rows(text_h: usize) -> usize {
    text_h.max(1)
}

impl DiffView {
    /// **Whether a selection means anything here.** A picture's "lines" are placeholder cells
    /// naming an image, so there is no text under them to select; every other view is text the
    /// renderer made.
    pub fn selectable(&self) -> bool {
        !matches!(self.source, Source::Picture { .. })
    }

    /// The plain text of rendered line `line`, as the reader sees it (spans joined).
    pub fn line_text(&self, line: usize) -> String {
        match self.lines.get(line) {
            Some(l) => l.spans.iter().map(|s| s.content.as_ref() as &str).collect(),
            None => String::new(),
        }
    }

    /// **The char index at display column `x`** of rendered line `line` — where a click lands. A
    /// preview shows every character at its own width (a tab is expanded by the renderer, a wide
    /// char takes two cells), so the mapping goes through the same width code as the text view.
    pub fn char_at(&self, line: usize, x: usize) -> usize {
        let chars: Vec<char> = self.line_text(line).chars().collect();
        crate::ui::char_at_display(&chars, x, 8).min(chars.len())
    }

    /// The selection, in order, when it covers more than a point.
    pub fn selection(&self) -> Option<(ViewPos, ViewPos)> {
        let (a, b) = self.sel?;
        let (a, b) = if a <= b { (a, b) } else { (b, a) };
        (a != b).then_some((a, b))
    }

    /// **The selected text**: the rendered lines' characters between the two ends, joined with
    /// newlines — exactly what is on the screen, which is the point of selecting in a preview.
    pub fn selection_text(&self) -> Option<String> {
        let (a, b) = self.selection()?;
        let mut out = String::new();
        for line in a.line..=b.line {
            let text = self.line_text(line);
            let chars: Vec<char> = text.chars().collect();
            let from = if line == a.line {
                a.col.min(chars.len())
            } else {
                0
            };
            let to = if line == b.line {
                b.col.min(chars.len())
            } else {
                chars.len()
            };
            if line > a.line {
                out.push('\n');
            }
            out.extend(&chars[from..to]);
        }
        Some(out)
    }

    /// **The char range of the selection on `line`**, when it covers any of it — what the painter
    /// needs, in the same coordinates the text of the line uses.
    pub fn selection_on(&self, line: usize) -> Option<(usize, usize)> {
        let (a, b) = self.selection()?;
        if line < a.line || line > b.line {
            return None;
        }
        let len = self.line_text(line).chars().count();
        let from = if line == a.line { a.col.min(len) } else { 0 };
        let to = if line == b.line { b.col.min(len) } else { len };
        (to > from).then_some((from, to))
    }
}

/// **`line` with `from..to` (char indices) painted in the selection style** — the overlay a view
/// needs, since its spans carry syntax styles and the selection must win over them without
/// destroying them for the rest of the line.
pub fn highlight_selection(line: &Line, from: usize, to: usize) -> Line {
    let style = Style::of(Role::Selection);
    let mut spans: Vec<Span> = Vec::new();
    let mut at = 0usize;
    for span in &line.spans {
        let chars: Vec<char> = span.content.chars().collect();
        let len = chars.len();
        let (lo, hi) = (at, at + len);
        at = hi;
        // Outside the selection: as it was.
        if hi <= from || lo >= to {
            spans.push(span.clone());
            continue;
        }
        // The part before, the selected part, the part after — any of which may be empty.
        let sel_lo = from.max(lo) - lo;
        let sel_hi = to.min(hi) - lo;
        if sel_lo > 0 {
            spans.push(Span::styled(
                chars[..sel_lo].iter().collect::<String>(),
                span.style.clone(),
            ));
        }
        let merged = span.style.clone().patch(&style);
        spans.push(Span::styled(
            chars[sel_lo..sel_hi].iter().collect::<String>(),
            merged,
        ));
        if sel_hi < len {
            spans.push(Span::styled(
                chars[sel_hi..].iter().collect::<String>(),
                span.style.clone(),
            ));
        }
    }
    Line::from(spans)
}

/// The cells a picture of `intrinsic` pixels fills at this width — the one call the
/// placeholders and the placement share.
fn cells_for(intrinsic: (u32, u32), width: usize) -> (u32, u32) {
    crate::term::graphics::image_cells(
        Some(intrinsic.0),
        Some(intrinsic.1),
        crate::term::graphics::image_box(width),
    )
}

/// Every row starts at the editor's text column. A block wider than the column is clipped on
/// the right, not moved left, so switching modes moves nothing.
fn indent(rows: &mut [Line], margin: usize) {
    if margin == 0 {
        return;
    }
    for row in rows.iter_mut().filter(|r| !r.spans.is_empty()) {
        row.spans.insert(0, Span::raw(" ".repeat(margin)));
    }
}

/// Splice each picture in under the first row that shows its reference, as
/// placeholder rows the row-diffing painter treats as text.
fn splice_pictures(rows: &mut Vec<Line>, images: &mut [Img], width: usize) {
    let mut from = 0;
    for img in images.iter_mut() {
        img.cells = cells_for(img.intrinsic, width);
        let at = {
            let plain: Vec<String> = rows.iter().map(Line::plain).collect();
            picture_anchor(&plain, from, &img.alt, &img.target).unwrap_or(rows.len())
        };
        let picture = crate::term::graphics::image_lines(img.id, img.cells.0, img.cells.1);
        from = at + picture.len();
        rows.splice(at..at, picture);
    }
}

/// Where a picture goes: after the first row at or past `from` that shows its
/// reference — markdown link, alt text, or bare target. Inside a code frame it hangs under it.
fn picture_anchor(rows: &[String], from: usize, alt: &str, target: &str) -> Option<usize> {
    let reference = format!("]({target}");
    let on = |needle: &str| {
        rows.iter()
            .enumerate()
            .skip(from)
            .find(|(_, l)| l.contains(needle))
    };
    on(&reference)
        .or_else(|| (!alt.is_empty()).then(|| on(alt)).flatten())
        .or_else(|| on(target))
        .map(|(i, _)| {
            let mut at = i + 1;
            while at < rows.len() && rows[at].trim_start().starts_with('│') {
                at += 1;
            }
            if at < rows.len() && rows[at].trim_start().starts_with('└') {
                at += 1;
            }
            at
        })
}

/// The reload's route: the shared decision minus the picture (taken by name) and
/// Nothing (refused before anything is replaced).
enum Routed {
    Conflict,
    Patch,
    Markdown,
    Table(crate::table::Table),
}

impl Editor {
    pub(crate) fn open_diff_view(&mut self, path: &std::path::Path, disk: String, mine: String) {
        self.open_view(Source::Save {
            path: path.to_path_buf(),
            disk,
            mine,
        });
    }

    pub(crate) fn open_view(&mut self, source: Source) {
        self.completion_close();
        let (column, margin) = self.text_grid();
        self.diff_view = Some(DiffView::new(
            source,
            self.diff_split,
            self.pane_w(),
            column,
            margin,
        ));
        self.sync_image();
    }

    /// A view belongs to the buffer it was opened on: making another current closes it.
    pub(crate) fn close_view(&mut self) {
        self.mark_view = None;
        if self.diff_view.take().is_some() {
            self.sync_image();
        }
    }

    /// A picture file opens with its view up: a PNG's text is a lossy decode,
    /// and there is no byte view. A terminal that takes no pictures is not flashed — M-P says why.
    pub(crate) fn preview_if_picture(&mut self) -> bool {
        if !self.images || self.bs().buf.name.is_none() {
            return false;
        }
        if crate::image::kind(self.bs().buf.name.as_deref()).is_none() {
            return false;
        }
        let name = self.buffer_name(self.cur);
        self.open_picture(name);
        self.diff_view.is_some()
    }

    /// Failures are said rather than drawn: a picture's failure is one the reader cannot see.
    fn open_picture(&mut self, name: String) {
        if !self.images {
            self.flash(if self.tmux_passthrough_off {
                "tmux: set -g allow-passthrough on"
            } else {
                "This terminal does not take inline pictures: RANO_TERM_FEATURES=images forces them"
            });
            return;
        }
        let Some(path) = self.bs().buf.name.clone() else {
            self.flash("This buffer has no file to read a picture from");
            return;
        };
        let column = self.text_grid().0;
        let max_px = crate::image::box_px(column);
        match crate::image::read(&path.to_string_lossy(), None, max_px) {
            Ok(pic) => self.open_view(Source::Picture {
                // The id carries the bytes: a reread picture at the same path and cell box is
                // still a new image to the terminal, not the stale bitmap the old path-only id
                // kept on the glass.
                id: crate::term::graphics::content_id(&name, &pic.png),
                cells: cells_for((pic.width, pic.height), column),
                intrinsic: (pic.width, pic.height),
                png: crate::term::terminal::base64(&pic.png),
                name,
            }),
            Err(e) => self.flash(&e),
        }
    }

    /// The document's `![alt](path)` and the `<img>` of a `<picture>` in raw HTML, in document
    /// order and resolved against its directory; an unreadable one is skipped, not flashed.
    /// Which `<source>` candidate a `<picture>` gives is the background the terminal reported
    /// (OSC 11) deciding, and its `<img>` is what is tried when the machine cannot decode it.
    fn document_images(&self, text: &str) -> Vec<Img> {
        if !self.images {
            return Vec::new();
        }
        let dir = self
            .bs()
            .buf
            .name
            .as_deref()
            .and_then(std::path::Path::parent);
        let column = self.text_grid().0;
        let max_px = crate::image::box_px(column);
        // One conversion budget for the whole document, not one per picture; a reference past it draws nothing.
        let started = std::time::Instant::now();
        let read = |target: &str| -> Option<crate::image::Pic> {
            if !crate::image::is_png(Some(std::path::Path::new(target)))
                && started.elapsed() > crate::image::CONVERT_TIMEOUT
            {
                return None;
            }
            crate::image::read(target, dir, max_px).ok()
        };
        let mut out = Vec::new();
        // In the order the document names them: `splice_pictures` anchors each picture at the
        // first row at or past the one before it, so a list out of order hangs a banner under
        // an unrelated paragraph instead of under its own markup.
        for r in crate::markdown::image_refs(text, self.background_light) {
            let crate::markdown::ImageRef {
                alt,
                target,
                fallback,
            } = r;
            // A `<source>` can name a format this machine cannot decode, an `.avif` with no
            // converter being the common one: the browser then draws the `<img>`, and so do we.
            let Some((target, pic)) = read(&target).map(|pic| (target, pic)).or_else(|| {
                let alt_target = fallback?;
                let pic = read(&alt_target)?;
                Some((alt_target, pic))
            }) else {
                continue;
            };
            let path = crate::image::resolve(&target, dir);
            out.push(Img {
                // The bytes ride the id: a document whose picture changed at the same path
                // re-renders as a new image rather than the old bitmap.
                id: crate::term::graphics::content_id(&path.to_string_lossy(), &pic.png),
                cells: (0, 0),
                alt,
                target,
                png: crate::term::terminal::base64(&pic.png),
                intrinsic: (pic.width, pic.height),
            });
        }
        out
    }

    /// Bring the terminal's pictures in line with the open view: upload one it lacks,
    /// re-place one whose box moved, drop one no longer drawn.
    fn sync_image(&mut self) {
        // The preview's own pictures are wrapped here, per sequence, exactly as `Picture::bytes`
        // wraps the ones a `Pictures` holder owns: inside tmux every chunk needs its own DCS,
        // and a bare APC is text the multiplexer shows on its status line.
        let proto = self.picture_proto();
        let want = match &self.diff_view {
            Some(v) => v.images(),
            None => Vec::new(),
        };
        // A picture no longer drawn goes first, with its bytes.
        let mut stale: Vec<u32> = self
            .images_held
            .keys()
            .copied()
            .filter(|id| !want.iter().any(|(w, _, _)| w == id))
            .collect();
        stale.sort_unstable();
        for id in stale {
            self.images_held.remove(&id);
            self.graphics_out
                .push(proto.wrap_stream(&crate::term::graphics::image_delete(id)));
        }
        for (id, cells, png) in want {
            if self.images_held.get(&id) == Some(&cells) {
                continue;
            }
            self.images_held.insert(id, cells);
            self.graphics_out
                .push(proto.wrap_stream(&crate::term::graphics::image_upload(id, png)));
            self.graphics_out
                .push(proto.wrap_stream(&crate::term::graphics::image_place(id, cells.0, cells.1)));
        }
    }

    /// Drain the graphics commands queued for the terminal, in write order.
    pub fn take_graphics(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.graphics_out)
    }

    pub(crate) fn toggle_rendered_view(&mut self) {
        let name = self.buffer_name(self.cur);
        let text = self.bs().buf.text();
        let named = self.bs().buf.name.as_deref();
        let first = self
            .bs()
            .buf
            .row_opt(0)
            .map(|l| l.iter().collect::<String>());
        match rendered_kind(named, &text, first.as_deref()) {
            Rendered::Picture => self.open_picture(name),
            Rendered::Conflict => self.open_view(Source::Conflict {
                name,
                text,
                current: 0,
                compare: Compare::OursTheirs,
                sections: Vec::new(),
            }),
            Rendered::Patch => self.open_view(Source::Patch { name, text }),
            Rendered::Markdown => self.open_markdown_view(name, text),
            Rendered::Table(table) => self.open_view(Source::Table { name, table }),
            Rendered::Nothing(reason) => {
                if !self.show_review() {
                    self.flash(reason.unwrap_or(
                        "Nothing to render: not a diff or patch, not markdown or a picture, and no merge conflicts",
                    ));
                }
            }
        }
    }

    /// M-P's answer and a provider's answer, one place so the two cannot render differently.
    pub(crate) fn open_markdown_view(&mut self, name: String, text: String) {
        let images = self.document_images(&text);
        self.open_view(Source::Markdown { name, text, images });
    }

    /// C-r in a rendered view: read the file it shows again and draw it fresh. A preview is
    /// a view over its buffer, so the SOURCE is the buffer's own file — and the disk is read
    /// rather than the buffer redrawn, because the usual reason to reread is that the file
    /// changed out from under the preview. A view with no file behind it says so rather than
    /// redrawing stale text.
    pub(crate) fn reload_view(&mut self) {
        let Some(view) = self.diff_view.as_ref() else {
            self.flash("not a preview: C-r rereads a file into a view");
            return;
        };
        if matches!(view.source, Source::Review { .. }) {
            // A review is the host's answer about THIS text; rereading the file under it
            // would throw the review away for a key that looks like a refresh.
            self.flash("a review is not a file preview");
            return;
        }
        let Some(path) = self.bs().buf.name.clone() else {
            self.flash("this view has no file to reread");
            return;
        };
        // Unsaved edits are never silently replaced — that is the operator's call.
        if self.bs().buf.modified {
            self.flash("the buffer has unsaved edits: save or undo before rereading");
            return;
        }
        let name = path.display().to_string();
        // A picture is routed by NAME before any read: a PNG is not text, and the picture
        // path re-reads the file itself — a UTF-8 read here would only ever error.
        if crate::image::kind(Some(&path)).is_some() {
            self.open_picture(name);
            return;
        }
        // The editor's own reader — encoding detection, the BOM strip, the binary flag —
        // not a UTF-8-only read: a latin-1 or UTF-16 file opens, so it reloads.
        let buf = match crate::buffer::Buffer::from_file(&path) {
            Ok(b) => b,
            Err(e) => {
                self.flash(&format!("Cannot read {}: {e}", path.display()));
                return;
            }
        };
        let text = buf.text();
        // Route FIRST: unless the reread file renders as one of the preview kinds,
        // nothing is replaced and the flash says why.
        let first = text.lines().next().map(str::to_string);
        let routed = match rendered_kind(Some(path.as_path()), &text, first.as_deref()) {
            Rendered::Conflict => Routed::Conflict,
            Rendered::Patch => Routed::Patch,
            Rendered::Markdown => Routed::Markdown,
            Rendered::Table(table) => Routed::Table(table),
            // The shared decision never answers Picture here — the name check above took
            // it — and Nothing means exactly what it says.
            Rendered::Picture | Rendered::Nothing(None) => {
                self.flash("nothing to render in the reread file");
                return;
            }
            Rendered::Nothing(Some(why)) => {
                self.flash(why);
                return;
            }
        };
        // The buffer follows the file the way the editor's own reads do: cursor and
        // scroll reset, the loader's bookkeeping cleared, the generation bumped, the
        // highlighter, the diagnostics and the language server all told — closing the
        // view must not return to stale text or a stale gutter count.
        let bs = self.bs_mut();
        bs.buf = buf;
        bs.cursor = crate::buffer::Pos { row: 0, col: 0 };
        bs.scroll = 0;
        bs.load = None;
        bs.partial = false;
        bs.tail = None;
        bs.read_only = false;
        bs.lines_before = Some(0);
        bs.line_count = None;
        bs.edit_gen = bs.edit_gen.wrapping_add(1);
        bs.wrap_extend_from = None;
        self.highlight_dirty = true;
        self.diag_dirty = true;
        self.lsp_sync();
        match routed {
            Routed::Conflict => self.open_view(Source::Conflict {
                name,
                text,
                current: 0,
                compare: Compare::OursTheirs,
                sections: Vec::new(),
            }),
            Routed::Patch => self.open_view(Source::Patch { name, text }),
            Routed::Markdown => self.open_markdown_view(name, text),
            Routed::Table(table) => self.open_view(Source::Table { name, table }),
        }
    }

    pub(crate) fn refresh_diff_view(&mut self) -> bool {
        let w = self.pane_w();
        let (column, margin) = self.text_grid();
        match self.diff_view.as_mut() {
            // The grid moves without the pane when the gutter or `text_width` changes.
            Some(v) if v.width != w || v.column != column || v.margin != margin => {
                v.column = column;
                v.margin = margin;
                v.render(w);
                self.sync_image();
                true
            }
            _ => false,
        }
    }

    pub(crate) fn diff_act(&mut self, act: DiffAct) {
        let Some(mut v) = self.diff_view.take() else {
            return;
        };
        let page = body_rows(self.text_h);
        let last = v.lines.len().saturating_sub(page);
        match act {
            DiffAct::Conflict(a) => return self.conflict_act(v, a),
            DiffAct::Answer(c) => {
                if v.answers_save() {
                    self.answer_external(c);
                } else {
                    self.diff_view = Some(v);
                }
                return;
            }
            DiffAct::Close => {
                if v.answers_save() {
                    self.sync_image();
                    self.reask_external();
                    return;
                }
                if matches!(v.source, Source::Picture { .. }) {
                    // Esc leaves the file, not the view; the view goes back up so the
                    // last buffer keeps the picture, not PNG bytes.
                    self.diff_view = Some(v);
                    self.close_buffer();
                    return;
                }
                self.sync_image();
                return;
            }
            // Split ↔ unified, remembered for the next diff; one column has none to toggle.
            DiffAct::ToggleSplit => {
                if !v.source.has_a_split() {
                    self.flash("This view is one column: there is no split");
                    self.diff_view = Some(v);
                    return;
                }
                v.split = !v.split;
                self.diff_split = v.split;
                v.top = 0;
                v.render(self.pane_w());
            }
            DiffAct::Scroll(d) => v.top = (v.top as isize + d).max(0) as usize,
            DiffAct::Page(d) => v.top = (v.top as isize + d * page as isize).max(0) as usize,
            DiffAct::Top => v.top = 0,
            DiffAct::Bottom => v.top = last,
        }
        // Never so far down that the last page is short.
        v.top = v.top.min(last);
        self.diff_view = Some(v);
    }

    /// Which kind of diff is open, for choosing its keymap.
    pub(crate) fn diff_kind(&self) -> Option<DiffKind> {
        self.diff_view.as_ref().map(|v| match v.source {
            Source::Save { .. } => DiffKind::Save,
            Source::Patch { .. } => DiffKind::Patch,
            Source::Markdown { .. } => DiffKind::Markdown,
            Source::Picture { .. } => DiffKind::Picture,
            Source::Conflict { .. } => DiffKind::Conflict,
            Source::Review { .. } => DiffKind::Review,
            Source::Table { .. } => DiffKind::Table,
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum DiffAct {
    ToggleSplit,
    Scroll(isize),
    Page(isize),
    Top,
    Bottom,
    Close,
    /// `y` / `n` to the save question the view was opened from.
    Answer(char),
    Conflict(ConflictAct),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DiffKind {
    Save,
    Patch,
    Markdown,
    Picture,
    Conflict,
    Review,
    Table,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum ConflictAct {
    Move(isize),
    /// The next comparison (ours/theirs → base/ours → base/theirs).
    Compare,
    Take(Take),
}

impl Editor {
    fn conflict_act(&mut self, mut v: DiffView, act: ConflictAct) {
        let width = self.pane_w();
        match act {
            ConflictAct::Move(d) => {
                if let Source::Conflict {
                    current, sections, ..
                } = &mut v.source
                {
                    let last = sections.len().saturating_sub(1) as isize;
                    *current = (*current as isize + d).clamp(0, last) as usize;
                }
                v.render(width);
                v.jump_to_current();
            }
            ConflictAct::Compare => {
                if let Source::Conflict { compare, .. } = &mut v.source {
                    *compare = compare.next();
                }
                v.render(width);
                v.jump_to_current();
            }
            ConflictAct::Take(take) => return self.resolve_conflict(v, take),
        }
        self.clamp_top(&mut v);
        self.diff_view = Some(v);
    }

    fn clamp_top(&self, v: &mut DiffView) {
        let last = v.lines.len().saturating_sub(body_rows(self.text_h));
        v.top = v.top.min(last);
    }

    /// Replace the current conflict's marker block with the side taken, as one undo
    /// step, then show what is left — or close when nothing is.
    fn resolve_conflict(&mut self, mut v: DiffView, take: Take) {
        let Source::Conflict { current, .. } = &v.source else {
            return;
        };
        let k = *current;
        // The buffer itself, not the view's snapshot: the view is modal, so the two
        // agree, and the edit must be computed against what it edits.
        let text = self.bs().buf.text();
        let Some((start, end, lines)) = crate::conflict::resolution(&text, k, take) else {
            self.flash("No base recorded for this conflict");
            self.diff_view = Some(v);
            return;
        };
        let mut rows: Vec<Vec<char>> = lines.iter().map(|l| l.chars().collect()).collect();
        // A buffer is never zero rows.
        if rows.is_empty() && self.bs().buf.row_count() == end - start {
            rows.push(Vec::new());
        }
        self.begin_action(ActionKind::Resolve, start, end);
        self.bs_mut().buf.splice_rows(start, end, rows);
        let last_row = self.bs().buf.row_count().saturating_sub(1);
        self.bs_mut().cursor = Pos {
            row: start.min(last_row),
            col: 0,
        };
        self.bs_mut().mark = None;
        self.finish_step();
        self.edit_invalidate();
        let taken = match take {
            Take::Ours => "ours",
            Take::Theirs => "theirs",
            Take::OursThenTheirs => "both, ours first",
            Take::TheirsThenOurs => "both, theirs first",
            Take::Base => "the base",
        };
        let text = self.bs().buf.text();
        let left = crate::conflict::parse(&text)
            .iter()
            .filter(|s| matches!(s, crate::conflict::Segment::Conflict(_)))
            .count();
        if left == 0 {
            self.adjust_scroll(self.text_h);
            self.adjust_scroll_x();
            self.flash(&format!(
                "Took {taken}. All conflicts resolved: review, then save"
            ));
            return;
        }
        if let Source::Conflict {
            text: snap,
            current,
            ..
        } = &mut v.source
        {
            *snap = text;
            // The same index is now the conflict that followed.
            *current = k.min(left - 1);
        }
        v.render(self.pane_w());
        v.jump_to_current();
        self.clamp_top(&mut v);
        let plural = if left == 1 { "" } else { "s" };
        self.flash(&format!(
            "Took {taken}; {left} conflict{plural} left. M-U undoes"
        ));
        self.diff_view = Some(v);
    }
}

impl DiffView {
    /// The `(id, cells, png)` of the pictures these rows are placeholders for.
    fn images(&self) -> Vec<(u32, (u32, u32), &str)> {
        match &self.source {
            Source::Picture { id, cells, png, .. } => vec![(*id, *cells, png.as_str())],
            Source::Markdown { images, .. } => images
                .iter()
                .map(|i| (i.id, i.cells, i.png.as_str()))
                .collect(),
            _ => Vec::new(),
        }
    }

    fn jump_to_current(&mut self) {
        if let Source::Conflict {
            current, sections, ..
        } = &self.source
            && let Some(&row) = sections.get(*current)
        {
            self.top = row;
        }
    }
}

/// No diff name can still be a patch (`git diff > out`): a file header and a hunk
/// make it one.
fn looks_like_a_patch(text: &str) -> bool {
    !crate::patch::parse(text).files.is_empty() && text.lines().any(|l| l.starts_with("@@ -"))
}

/// No name to go by (`rano:manual`): markdown only when a heading opens it and
/// another block marker follows — a heading alone would make a listing prose.
pub(crate) fn looks_like_markdown(text: &str) -> bool {
    let mut heading = false;
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        let atx = is_atx_heading(t);
        if !heading {
            if !atx {
                return false;
            }
            heading = true;
            continue;
        }
        if atx
            || t.starts_with("- ")
            || t.starts_with("* ")
            || t.starts_with("```")
            || t.starts_with('|')
            || t.contains("](")
        {
            return true;
        }
    }
    false
}

/// `# Title`: one to six `#`, then a space.
fn is_atx_heading(t: &str) -> bool {
    let hashes = t.chars().take_while(|c| *c == '#').count();
    (1..=6).contains(&hashes) && t[hashes..].starts_with(' ')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::Buffer;
    use crate::config::Config;
    use crate::encoding::Encoding;
    use std::path::Path;

    /// A temp dir of our own, gone when the test ends. Tagged, because the suite runs these
    /// in one process and two tests must not write over one another's pictures.
    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp_dir(tag: &str) -> TempDir {
        let d = std::env::temp_dir().join(format!("rano-docimg-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&d).expect("a temp dir to write pictures into");
        TempDir(d)
    }

    /// The signature plus a real IHDR carrying `w` and `h`: [`crate::image::read`] takes a
    /// PNG as it is and nothing here decodes one, so no converter is ever asked to run.
    fn png_bytes(w: u32, h: u32) -> Vec<u8> {
        let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
        v.extend_from_slice(&13u32.to_be_bytes());
        v.extend_from_slice(b"IHDR");
        v.extend_from_slice(&w.to_be_bytes());
        v.extend_from_slice(&h.to_be_bytes());
        v.extend_from_slice(&[8, 2, 0, 0, 0, 0, 0, 0, 0]);
        v
    }

    fn write_png(dir: &Path, name: &str, w: u32, h: u32) {
        std::fs::write(dir.join(name), png_bytes(w, h)).expect("a picture on disk");
    }

    /// An editor over a document sitting in `dir`, with pictures on: the buffer's own path
    /// is what a relative reference resolves against, so it has to be set.
    fn editor_in(dir: &Path, name: &str, doc: &str) -> Editor {
        let buf = Buffer::from_text(doc, Some(dir.join(name)), Encoding::Utf8);
        let mut ed = Editor::new(buf, Config::default());
        ed.images = true;
        ed
    }

    fn targets(imgs: &[Img]) -> Vec<String> {
        imgs.iter().map(|i| i.target.clone()).collect()
    }

    #[test]
    fn a_picture_draws_the_one_candidate_the_terminals_background_picked() {
        let d = temp_dir("picture");
        write_png(&d.0, "banner-dark.png", 30, 20);
        write_png(&d.0, "banner-light.png", 12, 8);
        const DOC: &str = "# Title\n\n<picture>\n  <source media=\"(prefers-color-scheme: dark)\" srcset=\"banner-dark.png\">\n  <img src=\"banner-light.png\">\n</picture>\n";
        // The size is the proof the right file came back: the IHDR is the one we wrote
        // into that candidate, and the two candidates differ.
        let mut ed = editor_in(&d.0, "notes.md", DOC);
        let imgs = ed.document_images(DOC);
        assert_eq!(targets(&imgs), vec!["banner-dark.png".to_string()]);
        assert_eq!(imgs.len(), 1, "a <picture> is one picture, not two");
        assert_eq!(imgs[0].intrinsic, (30, 20));
        ed.background_light = true;
        let imgs = ed.document_images(DOC);
        assert_eq!(targets(&imgs), vec!["banner-light.png".to_string()]);
        assert_eq!(imgs.len(), 1);
        assert_eq!(imgs[0].intrinsic, (12, 8));
    }

    #[test]
    fn pictures_come_back_in_document_order_because_splice_pictures_only_moves_forward() {
        // `splice_pictures` anchors each picture at the first row at or past the one before
        // it, so a list out of document order hangs a picture under someone else's markup.
        let d = temp_dir("order");
        write_png(&d.0, "first.png", 4, 4);
        write_png(&d.0, "second.png", 6, 6);
        write_png(&d.0, "third.png", 8, 8);
        const DOC: &str = "![first](first.png)\n\n<img src=\"second.png\" alt=\"second\">\n\n![third](third.png)\n";
        let ed = editor_in(&d.0, "notes.md", DOC);
        assert_eq!(
            targets(&ed.document_images(DOC)),
            vec![
                "first.png".to_string(),
                "second.png".to_string(),
                "third.png".to_string()
            ]
        );
    }

    #[test]
    fn a_winning_source_that_cannot_be_read_draws_the_imgs_own_src() {
        let d = temp_dir("fallback");
        write_png(&d.0, "banner.png", 16, 9);
        const MISSING: &str =
            "<picture><source srcset=\"banner.nope\"><img src=\"banner.png\"></picture>\n";
        const NOT_A_FILE: &str =
            "<picture><source srcset=\"notapicture\"><img src=\"banner.png\"></picture>\n";
        std::fs::create_dir(d.0.join("notapicture")).expect("a directory that is no picture");
        let ed = editor_in(&d.0, "notes.md", MISSING);
        // A name this machine has nothing for is the `.avif` with no converter: the browser
        // draws the `<img>` in that case, and so do we.
        let imgs = ed.document_images(MISSING);
        assert_eq!(targets(&imgs), vec!["banner.png".to_string()]);
        assert_eq!(imgs[0].intrinsic, (16, 9), "the fallback's own bytes");
        // A target that is there but is not a file fails the same way.
        let imgs = ed.document_images(NOT_A_FILE);
        assert_eq!(targets(&imgs), vec!["banner.png".to_string()]);
    }

    #[test]
    fn an_unreadable_target_with_no_fallback_draws_nothing_and_says_nothing() {
        let d = temp_dir("missing");
        const DOC: &str = "# Title\n\n![gone](gone.png)\n\n<img src=\"also-gone.svg\">\n";
        let mut ed = editor_in(&d.0, "notes.md", DOC);
        assert!(ed.document_images(DOC).is_empty());
        // The caller's door too: the preview opens on the prose, and a picture that was
        // skipped leaves neither a placeholder row nor a word in the status line.
        ed.open_markdown_view("notes.md".to_string(), DOC.to_string());
        let view = ed.diff_view.as_ref().expect("the preview opened");
        let rows: Vec<String> = view.lines.iter().map(|l| l.plain()).collect();
        assert!(
            rows.iter().all(|r| !r.contains('\u{10EEEE}')),
            "no picture rows: {rows:?}"
        );
        assert!(
            ed.status_text().is_none(),
            "a skipped picture is not flashed"
        );
    }

    #[test]
    fn a_terminal_that_takes_no_pictures_reads_none_of_them() {
        let d = temp_dir("off");
        write_png(&d.0, "banner.png", 16, 9);
        write_png(&d.0, "logo.png", 5, 5);
        const DOC: &str = "![banner](banner.png)\n\n<img src=\"logo.png\">\n";
        let mut ed = editor_in(&d.0, "notes.md", DOC);
        assert_eq!(
            targets(&ed.document_images(DOC)),
            vec!["banner.png".to_string(), "logo.png".to_string()],
            "both kinds of reference are read while the flag is on"
        );
        ed.images = false;
        assert!(
            ed.document_images(DOC).is_empty(),
            "the flag stops it before any file is read"
        );
    }
}
