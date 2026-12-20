# STL viewer and video player in letibot's TUI

Kept under `docs/integration/` because every `docs/*.md` is compiled into the manual plugin.

What the head calls to show an STL attachment or tool result as an interactive card, and a video
file as a player in its picture viewer. Everything here is `rano::term::canvas` and
`rano::media`; neither writes to the terminal. The head writes the bytes they return, after the
frame's draw, the way it writes `take_image_uploads` today.

`examples/media.rs` is the whole loop in 160 lines and the thing to read first:

```sh
cargo run --release --example media -- model.stl
cargo run --release --example media -- clip.mp4 --sound --start 30
```

## The canvas

```rust
use rano::term::canvas::{Anchor, Canvas, Options};

let mut canvas = Canvas::new(Options {
    id: rano::term::graphics::image_id(&format!("canvas:{item_id}")),
    anchor: Anchor::Placeholders, // inline card; Anchor::AtCursor in the viewer popup
    ..Options::default()
});
let changed = canvas.layout(cols, rows - STATUS_ROWS, app.cell_px());
```

- `layout` takes the box in cells and the cell in pixels (`App::cell_px`, the `CSI 16 t` answer).
  It returns whether the picture changed; a change is the cue to redraw and re-present.
  `rano::term::graphics::cell_reply` reads `CSI 16 t` and the `CSI 14 t` + `CSI 18 t` pair, for
  a terminal that answers only the second.
- `Anchor::Placeholders`: the frame draws `canvas.lines()` (placeholder rows, centred) where the
  card is, and `canvas.present(proto)` is one `a=T,U=1` under the canvas's id. Re-sending replaces
  the picture in place, so the rows never change and the painter sends nothing for them. At most
  `IMAGE_MAX_ROWS` (30) rows, so this is for cards in the conversation.
- `Anchor::AtCursor`: the frame draws blank rows, and `canvas.present_at(proto, row, col)` places
  the picture with its region's top-left at that screen cell. The cursor is saved and restored
  around it (`ESC 7`/`ESC 8`), so `take_picture_caret` is not needed. Any height; this is for the
  picture viewer popup, where tall pictures already go through `sync_picture_fixed`.
- Both are wrapped per chunk for tmux (`Proto::wrap_stream`) and deflated (`o=z`): an STL render
  goes out at about 3% of its raw size, a video frame at 40%.
- `canvas.delete(proto)` when the card scrolls away or the popup closes. The canvas's id is not in
  `Pictures`, so `Pictures::sync` neither re-sends nor deletes it.

## STL: attachment or tool result as a card

```rust
use rano::media::StlViewer;
use rano::media::stlview::Action;

let mut viewer = StlViewer::from_bytes(name, &bytes)?; // or StlViewer::open(path)
// each frame:
viewer.step(dt);                     // advances the spin, if on
if viewer.render(&mut canvas) {      // false unless the view changed
    app.image_uploads.push(canvas.present(app.proto));
}
let [head, keys] = viewer.status(cols); // "name  N facets  X x Y x Z mm", then the keys
// input, while the card or popup has focus:
match viewer.handle(&event) {
    Action::Redraw => { /* render next frame */ }
    Action::Close => { /* close the popup */ }
    Action::Handled | Action::Ignored => {}
}
// the head's poll timeout: viewer.wake_in() (16 ms while spinning, None when idle)
```

Mouse coordinates only need to be consistent, so the head can pass its events through unchanged.
Drag orbits, right-, middle- or shift-drag pans (the model follows the pointer), the wheel zooms,
a sideways wheel (trackpad swipe) turns. Keys: arrows turn, shift+arrows pan, `+`/`-` zoom,
space spins, `r`/Home resets the fit, `c` culls back faces, `q`/Esc closes. After a `layout` that
changed, call `viewer.mark_dirty()`.

A card in the conversation would draw once at a three-quarter view
(`viewer.set_orbit(Orbit { yaw: 0.7, pitch: 0.3 })`) and only take input once opened; the
opened viewer is the same `StlViewer` on an `AtCursor` canvas the size of the popup.

Detection: a tool result's media or an attachment whose name ends `.stl` (any case), or whose
bytes `rano::media::stl::parse` accepts.

## Video: a file in the picture viewer

```rust
use rano::media::video;

let mut player = video::open(&path, &mut canvas, 0.0, sound)?; // probes, sets the canvas's native size
// the head's poll: watch player.wake_fd() beside the terminal, for player.timeout(now)
if player.tick(now, &mut canvas) {   // a new frame is in the canvas
    app.image_uploads.push(canvas.present_at(app.proto, row, col));
}
let [bar, status] = player.status(cols);
player.handle(&event, now, &mut canvas); // Action::Close closes the viewer
// after a layout that changed: player.resize(&canvas, now)
```

`now` is seconds on a monotonic clock (`Instant::elapsed`). The wake descriptor matters: the
decoder runs on its own thread and the descriptor turns readable when a frame lands, so the head
wakes for frames and not only for keys. Without it the head must poll at `timeout`, which drops to
1 ms while the look-ahead is short. Dropping the player kills ffmpeg (and ffplay) and joins the
reader thread.

Keys: space/`p` play-pause, left/right or `h`/`l` 5 s, shift-left/right and up/down 30 s,
Home/`0` start, End near the end, `.`/`f` one frame, `+`/`-` speed 0.25x..4x, `m` mute, `q`/Esc
close. The wheel seeks 5 s. A click on the bar: `player.seek_fraction(x / width, now)`.

Needs `ffmpeg` and `ffprobe` on `PATH`. Sound (`sound: true`) needs `ffplay` and plays on the
machine running the head: over ssh that is the remote box, which is why it should stay off by
default. Timing is the frame index over the probed rate, so a variable-rate file drifts until the
next seek.

## What letibot keeps

- The protocol decision (`Proto`), the cell size question, and where the box is.
- The cache of bytes and blob fetches: `StlViewer::from_bytes` takes the bytes the head holds; a
  video needs a path, so a fetched blob goes to a file in the head's cache directory first.
- Terminals without kitty graphics (`Proto::None`, iTerm2): `present` returns nothing. Draw the
  status line and a "needs a kitty-protocol terminal" row instead.
