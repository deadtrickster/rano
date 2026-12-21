//! A pixel surface over a box of cells, so a renderer writes RGB and never sees an escape. Each
//! present is one `a=T` under a fixed id: kitty drops an image's placements when its id is re-sent,
//! and `a=T` makes the new one in the same command, so the picture is replaced without a flicker.

use crate::render::{Line, Span};
use crate::term::graphics::{self, Format, Frame, Show};
use crate::term::proto::Proto;

/// The cell assumed until a terminal reports one. 1:2 is the usual shape, and a wrong guess costs
/// a thin letterbox bar because the frame always states both `c` and `r`.
pub const DEFAULT_CELL: (u32, u32) = (10, 20);

/// Where a picture goes inside a region: a box of whole cells, in cells and in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placed {
    pub cols: u32,
    pub rows: u32,
    /// The picture the renderer fills, in pixels.
    pub width: u32,
    pub height: u32,
    /// The box's offset inside the region, in cells: centred across, top-aligned.
    pub left: u32,
    pub top: u32,
}

/// The largest whole-cell box of `aspect` (width / height) that fits `cols` x `rows`.
pub fn place(aspect: f64, cols: u32, rows: u32, cell: (u32, u32)) -> Placed {
    let cols = cols.max(1);
    let rows = rows.max(1);
    let (cw, ch) = (cell.0.max(1) as f64, cell.1.max(1) as f64);
    let aspect = if aspect.is_finite() && aspect > 0.0 {
        aspect
    } else {
        1.0
    };
    let mut c = cols;
    let mut r = round(c as f64 * cw / (ch * aspect));
    if r > rows {
        r = rows;
        c = round(r as f64 * ch * aspect / cw);
    }
    let c = c.clamp(1, cols);
    let r = r.clamp(1, rows);
    Placed {
        cols: c,
        rows: r,
        width: c * cell.0.max(1),
        height: r * cell.1.max(1),
        left: (cols - c) / 2,
        top: 0,
    }
}

/// The aspect of the whole region: what a renderer that fills its space rather than fitting a
/// picture into it passes to [`place`].
pub fn area_aspect(cols: u32, rows: u32, cell: (u32, u32)) -> f64 {
    (cols.max(1) * cell.0.max(1)) as f64 / (rows.max(1) * cell.1.max(1)) as f64
}

fn round(v: f64) -> u32 {
    if v <= 0.0 {
        0
    } else if v >= u32::MAX as f64 {
        u32::MAX
    } else {
        v.round() as u32
    }
}

/// How the host draws the picture's cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Anchor {
    /// Unicode placeholders in the frame's rows ([`Canvas::lines`]): scrolls and diffs with the
    /// text, at most [`graphics::IMAGE_MAX_ROWS`] tall.
    #[default]
    Placeholders,
    /// Placed at a screen position ([`Canvas::present_at`]): any height, for a viewer that owns
    /// its box.
    AtCursor,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Options {
    /// Letterbox to this aspect (width / height). `None`: the canvas takes the whole region.
    pub content_aspect: Option<f64>,
    /// Never ask for more pixels than this, a video's own size: the placement still covers the box
    /// and the terminal scales up for free, while every extra pixel is deflated and sent.
    pub native: Option<(u32, u32)>,
    /// The image id this canvas owns in the terminal.
    pub id: u32,
    /// Deflate each frame and send it as `o=z`.
    pub compress: bool,
    pub anchor: Anchor,
    /// A guard against a bogus cell size asking for a gigabyte.
    pub max_width: u32,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            content_aspect: None,
            native: None,
            id: 0x6b76,
            compress: true,
            anchor: Anchor::Placeholders,
            max_width: 8192,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Canvas {
    opts: Options,
    cell: (u32, u32),
    region: (u32, u32),
    placed: Placed,
    pixels: Vec<u8>,
}

impl Canvas {
    pub fn new(opts: Options) -> Canvas {
        let mut c = Canvas {
            opts,
            cell: DEFAULT_CELL,
            region: (1, 1),
            placed: place(1.0, 1, 1, DEFAULT_CELL),
            pixels: Vec::new(),
        };
        c.relayout();
        c
    }

    pub fn options(&self) -> &Options {
        &self.opts
    }

    /// Give the canvas a region of `cols` x `rows` cells and the terminal's cell size, `None` for
    /// the 1:2 guess. Returns whether the picture's size or box changed, the cue to redraw.
    pub fn layout(&mut self, cols: u32, rows: u32, cell: Option<(u32, u32)>) -> bool {
        let cell = cell
            .filter(|(w, h)| *w > 0 && *h > 0)
            .unwrap_or(DEFAULT_CELL);
        if (cols, rows) == self.region && cell == self.cell {
            return false;
        }
        self.region = (cols.max(1), rows.max(1));
        self.cell = cell;
        self.relayout()
    }

    /// The content's own size and shape, once known (a probed video). Returns whether the
    /// picture changed.
    pub fn set_native(&mut self, native: Option<(u32, u32)>) -> bool {
        self.opts.native = native;
        self.opts.content_aspect = native
            .filter(|(w, h)| *w > 0 && *h > 0)
            .map(|(w, h)| w as f64 / h as f64);
        self.relayout()
    }

    fn relayout(&mut self) -> bool {
        let (cols, mut rows) = self.region;
        if self.opts.anchor == Anchor::Placeholders {
            rows = rows.min(graphics::IMAGE_MAX_ROWS);
        }
        let wanted = self
            .opts
            .content_aspect
            .unwrap_or_else(|| area_aspect(cols, rows, self.cell));
        let mut placed = place(wanted, cols, rows, self.cell);
        // Clamped before allocating: a wrong cell size costs a small picture, not the memory.
        if placed.width > self.opts.max_width {
            let scale = self.opts.max_width as f64 / placed.width as f64;
            placed.width = self.opts.max_width;
            placed.height = ((placed.height as f64 * scale) as u32).max(1);
        }
        // Sized to the source's own aspect rather than the box's, which is only whole cells.
        if let Some((nw, nh)) = self.opts.native.filter(|(w, h)| *w > 0 && *h > 0)
            && (placed.width > nw || placed.height > nh)
        {
            let aspect = self.opts.content_aspect.unwrap_or(wanted);
            let mut w = nw;
            let mut h = ((w as f64 / aspect) as u32).max(2);
            if h > nh {
                h = nh;
                w = ((h as f64 * aspect) as u32).max(2);
            }
            // Even, because scalers are happier with it.
            placed.width = (w & !1).max(2);
            placed.height = (h & !1).max(2);
        }
        let changed = placed != self.placed;
        self.placed = placed;
        let want = placed.width as usize * placed.height as usize * 3;
        if self.pixels.len() != want {
            self.pixels = vec![0; want];
        }
        changed
    }

    pub fn placed(&self) -> Placed {
        self.placed
    }

    /// The cell size the layout used.
    pub fn cell(&self) -> (u32, u32) {
        self.cell
    }

    pub fn width(&self) -> u32 {
        self.placed.width
    }

    pub fn height(&self) -> u32 {
        self.placed.height
    }

    pub fn aspect(&self) -> f64 {
        self.placed.width as f64 / self.placed.height.max(1) as f64
    }

    /// RGB24, `width x height x 3` bytes, row-major.
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    pub fn pixels_mut(&mut self) -> &mut [u8] {
        &mut self.pixels
    }

    pub fn clear(&mut self, rgb: [u8; 3]) {
        for px in self.pixels.as_chunks_mut::<3>().0 {
            px.copy_from_slice(&rgb);
        }
    }

    /// One pixel; anything outside the picture is ignored.
    pub fn plot(&mut self, x: i64, y: i64, rgb: [u8; 3]) {
        if x < 0 || y < 0 || x >= self.placed.width as i64 || y >= self.placed.height as i64 {
            return;
        }
        let off = (y as usize * self.placed.width as usize + x as usize) * 3;
        self.pixels[off..off + 3].copy_from_slice(&rgb);
    }

    /// The frame's escapes for an [`Anchor::Placeholders`] canvas, wrapped for the multiplexer.
    /// Empty where the terminal takes no raw pixels.
    pub fn present(&self, proto: Proto) -> Vec<u8> {
        let Placed { cols, rows, .. } = self.placed;
        let show = match self.opts.anchor {
            Anchor::Placeholders => Show::Placeholders { cols, rows },
            Anchor::AtCursor => Show::AtCursor { cols, rows },
        };
        self.frame(proto, show)
    }

    /// The frame drawn with the region's top-left at screen cell (`row`, `col`), 0-based: the
    /// cursor is saved, moved, and restored, so the host's painter keeps its own.
    ///
    /// Under tmux the move has to travel inside the passthrough: tmux takes a bare `CSI r;cH`
    /// into its own screen and forwards only the DCS payload, so the picture would otherwise be
    /// placed at whatever cursor tmux last left the outer terminal at. The whole sequence is
    /// wrapped once, which is what carries the move to the terminal that executes the image.
    pub fn present_at(&self, proto: Proto, row: u32, col: u32) -> Vec<u8> {
        let Placed {
            cols,
            rows,
            left,
            top,
            ..
        } = self.placed;
        let raw = self.raw_frame(Show::AtCursor { cols, rows });
        if raw.is_empty() || !matches!(proto, Proto::Kitty | Proto::KittyPassthrough) {
            return Vec::new();
        }
        let mut out = format!("\x1b7\x1b[{};{}H", row + top + 1, col + left + 1).into_bytes();
        out.extend_from_slice(&raw);
        out.extend_from_slice(b"\x1b8");
        proto.wrap_stream(&out)
    }

    /// The drawable picture, unwrapped: the caller wraps it for its terminal.
    fn raw_frame(&self, show: Show) -> Vec<u8> {
        if self.pixels.is_empty() {
            return Vec::new();
        }
        let frame = Frame {
            id: self.opts.id,
            format: Format::Rgb,
            width: self.placed.width,
            height: self.placed.height,
            data: &self.pixels,
            compress: self.opts.compress,
            show,
        };
        graphics::transmit(&frame).unwrap_or_default()
    }

    fn frame(&self, proto: Proto, show: Show) -> Vec<u8> {
        if !matches!(proto, Proto::Kitty | Proto::KittyPassthrough) {
            return Vec::new();
        }
        proto.wrap_stream(&self.raw_frame(show))
    }

    /// The rows a frame draws for the picture: placeholders centred in the region under
    /// [`Anchor::Placeholders`], blank rows under [`Anchor::AtCursor`].
    pub fn lines(&self) -> Vec<Line> {
        let Placed {
            cols, rows, left, ..
        } = self.placed;
        match self.opts.anchor {
            Anchor::Placeholders => graphics::image_lines(self.opts.id, cols, rows)
                .into_iter()
                .map(|l| {
                    let mut spans = vec![Span::raw(" ".repeat(left as usize))];
                    spans.extend(l.spans);
                    Line::new(spans)
                })
                .collect(),
            Anchor::AtCursor => (0..rows).map(|_| Line::default()).collect(),
        }
    }

    /// Frees the picture and its data in the terminal.
    pub fn delete(&self, proto: Proto) -> Vec<u8> {
        match proto {
            Proto::Kitty | Proto::KittyPassthrough => {
                proto.wrap(&graphics::image_delete(self.opts.id))
            }
            Proto::None | Proto::Iterm => Vec::new(),
        }
    }
}

/// `text` cut to `cols` columns, never splitting a character: a status line of three-byte box
/// glyphs cut by bytes came out a third as wide, with half a glyph at the end.
pub fn clip(text: &str, cols: usize) -> String {
    crate::width::text::truncate(text, cols)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canvas(opts: Options, cols: u32, rows: u32, cell: (u32, u32)) -> Canvas {
        let mut c = Canvas::new(opts);
        c.layout(cols, rows, Some(cell));
        c
    }

    #[test]
    fn a_canvas_maps_its_picture_to_whole_cells_and_allocates_to_match() {
        let c = canvas(
            Options {
                content_aspect: Some(16.0 / 9.0),
                anchor: Anchor::AtCursor,
                ..Options::default()
            },
            80,
            22,
            (10, 20),
        );
        assert_eq!((c.placed().cols, c.placed().rows), (78, 22));
        assert_eq!((c.width(), c.height()), (780, 440));
        assert_eq!(c.pixels().len(), 780 * 440 * 3);
        assert_eq!(c.placed().left, 1, "centred");
    }

    #[test]
    fn plot_clips_instead_of_writing_out_of_bounds() {
        let mut c = canvas(Options::default(), 4, 2, (8, 16));
        c.clear([0, 0, 0]);
        c.plot(1, 1, [255, 0, 0]);
        for (x, y) in [(-5, 3), (3, -5), (100_000, 100_000)] {
            c.plot(x, y, [255, 0, 0]);
        }
        let off = (c.width() as usize + 1) * 3;
        assert_eq!(c.pixels()[off], 255);
        assert_eq!(c.pixels().iter().filter(|b| **b == 255).count(), 1);
    }

    #[test]
    fn a_source_smaller_than_the_box_is_never_asked_for_more_pixels() {
        let mut c = canvas(
            Options {
                anchor: Anchor::AtCursor,
                ..Options::default()
            },
            200,
            58,
            (10, 20),
        );
        c.set_native(Some((320, 180)));
        assert_eq!((c.width(), c.height()), (320, 180));
        assert!(c.placed().cols > 100, "the placement still covers the box");
    }

    #[test]
    fn the_area_aspect_fills_the_space_a_wide_picture_letterboxes() {
        let full = canvas(Options::default(), 80, 22, (10, 20));
        assert_eq!(full.placed().cols, 80);
        let wide = canvas(
            Options {
                content_aspect: Some(32.0 / 9.0),
                ..Options::default()
            },
            80,
            22,
            (10, 20),
        );
        assert!(wide.placed().rows < full.placed().rows);
    }

    #[test]
    fn placeholders_cap_the_height_and_a_cursor_anchor_does_not() {
        let tall = canvas(Options::default(), 80, 60, (10, 20));
        assert_eq!(tall.placed().rows, graphics::IMAGE_MAX_ROWS);
        assert_eq!(tall.lines().len(), graphics::IMAGE_MAX_ROWS as usize);
        let free = canvas(
            Options {
                anchor: Anchor::AtCursor,
                ..Options::default()
            },
            80,
            60,
            (10, 20),
        );
        assert_eq!(free.placed().rows, 60);
    }

    #[test]
    fn a_present_is_one_transmit_and_display_under_the_fixed_id() {
        let mut c = canvas(
            Options {
                compress: false,
                ..Options::default()
            },
            4,
            2,
            (2, 4),
        );
        c.clear([1, 2, 3]);
        let out = String::from_utf8(c.present(Proto::Kitty)).unwrap();
        assert!(
            out.starts_with("\x1b_Ga=T,U=1,p=1,c=4,r=2,f=24,i=27510,s=8,v=8,q=2,m=0;"),
            "{out:?}"
        );
        assert!(c.present(Proto::None).is_empty());
        assert!(c.present(Proto::Iterm).is_empty(), "iTerm2 takes files");
        let at = String::from_utf8(c.present_at(Proto::KittyPassthrough, 3, 5)).unwrap();
        assert!(
            at.starts_with("\x1bPtmux;\x1b\x1b7\x1b\x1b[4;6H"),
            "the cursor move must travel inside the passthrough: {at:?}"
        );
        assert!(
            at.ends_with("\x1b\x1b8\x1b\\"),
            "the restore is wrapped too: {at:?}"
        );
        assert!(at.contains("C=1"));
        assert_eq!(c.delete(Proto::Kitty), graphics::image_delete(27510));
    }

    #[test]
    fn a_status_line_is_clipped_by_characters() {
        let bar = "\u{2501}".repeat(20);
        let cut = clip(&bar, 9);
        assert_eq!(cut.chars().count(), 9);
        assert_eq!(cut.len(), 27);
    }

    #[test]
    fn layout_says_when_the_picture_changed() {
        let mut c = Canvas::new(Options::default());
        assert!(c.layout(40, 10, None));
        assert!(!c.layout(40, 10, None), "same region, nothing to redraw");
        assert!(c.layout(40, 10, Some((8, 16))), "a reported cell");
        assert_eq!(c.cell(), (8, 16));
    }
}
