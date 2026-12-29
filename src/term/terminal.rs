//! Raw mode, the alternate screen, the window size, reading input, and the row-diffing
//! painter. Fifty lines of `termios` rather than a TUI framework, because a framework's
//! event loop would be the second one in the process. Every mode `enter` turns on is
//! turned off by `restore`: on `Drop`, in the panic hook before the message prints, and
//! while a `^Z` suspend waits for its `fg`.

use std::io::{Read, Write};
use std::os::fd::AsRawFd;

use super::clipboard::{ClipRead, PasteEvents, disarm, without_answers};
use super::decode::{decode_prefix, ends_on_respelt_osc, legacy_bytes, paste_open};
use super::event::Event;
use super::features::Features;
use crate::render::{Buffer, Palette};

/// Mouse tracking, as [`Terminal::enter_with`] turns it on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mouse {
    /// None: the terminal's own selection works without Shift.
    Off,
    /// Presses, releases, drags and the wheel (`?1002`); selecting text stays the terminal's.
    #[default]
    Buttons,
    /// Every motion too (`?1003`), for hover.
    Any,
}

/// The modes [`Terminal::enter_with`] turns on beyond what every full-screen program needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub mouse: Mouse,
    /// A steady block cursor (`CSI 2 SP q`), given back on exit: a composer's whole affordance
    /// is the caret, and a one-pixel bar is not one.
    pub block_cursor: bool,
    /// Take a paste as [`Event::Clipboard`] where the terminal can send it, and read the clipboard
    /// with [`Terminal::read_clipboard`]. Such a paste is a listing and no text, so only for a
    /// host that reads it. Inside tmux the host also sets its pane's `allow-passthrough all`, or
    /// tmux drops the mode's end from a pane that has just been hidden.
    pub paste_events: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            mouse: Mouse::Buttons,
            block_cursor: true,
            paste_events: false,
        }
    }
}

pub struct Terminal {
    original: libc::termios,
    fd: i32,
    entered: bool,
    /// The window title last written, so a frame that does not change it writes nothing.
    title: std::cell::RefCell<String>,
    /// The frame currently on the glass: [`Terminal::draw`] writes the difference against it.
    shown: std::cell::RefCell<Vec<String>>,
    /// The glass state being built, kept between frames so its rows keep their buffers. A
    /// second buffer rather than editing `shown`, which may only record what reached the glass.
    next: std::cell::RefCell<Vec<String>>,
    /// Where the cursor was left, so an unchanged frame does not even move it.
    cursor: std::cell::Cell<Option<(usize, usize)>>,
    /// Frames drawn, and frames that needed no bytes at all.
    frames: std::cell::Cell<u64>,
    silent: std::cell::Cell<u64>,
    /// The rest of the encoder: bytes, row rewrites, repeated payloads, screen erases.
    stats: std::cell::Cell<WriteStats>,
    /// The previous frame's payload, kept only while `stats_to` is set: a clone per frame is
    /// not something an uninstrumented head should pay for.
    prev_payload: std::cell::RefCell<String>,
    /// `RANO_WRITE_STATS`: a path to write the line to on restore, or `-` for stderr.
    stats_to: Option<String>,
    /// Bytes read but not yet decodable — a partial UTF-8 sequence, half an escape, an open
    /// bracketed paste — carried to the next read rather than dropped.
    pending: std::cell::RefCell<Vec<u8>>,
    /// The bytes the last [`Terminal::events`] call consumed, verbatim. See
    /// [`Terminal::raw_input`].
    last_raw: std::cell::RefCell<Vec<u8>>,
    /// The terminal size the last frame was painted at, and whether the next frame must erase
    /// everything first.
    last_size: std::cell::Cell<(usize, usize)>,
    full: std::cell::Cell<bool>,
    /// What this terminal speaks beyond cells — see [`super::features`]. Decided once at
    /// [`Terminal::enter`].
    features: Features,
    /// The modes `enter` turned on, so `restore` turns off exactly those.
    options: Options,
    /// The progress state last written (OSC 9;4), so an unchanged tick writes nothing.
    progress: std::cell::Cell<Progress>,
    /// Paste events, as they follow the focus. See [`super::clipboard`].
    paste: std::cell::RefCell<PasteEvents>,
}

/// The tab's progress bar (OSC 9;4), as the head means it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Progress {
    /// Nothing to show: the bar is removed.
    #[default]
    Idle,
    /// The model is working. No percentage exists, so the bar is the indeterminate one.
    Busy,
    /// Something waits on the person: drawn in the paused colour, so a tab that wants you looks
    /// different from one that is working.
    Waiting,
    /// The last turn ended in an error.
    Failed,
}

impl Progress {
    /// The OSC 9;4 state and value for this.
    fn osc(self) -> &'static str {
        match self {
            Progress::Idle => "\x1b]9;4;0\x07",
            Progress::Busy => "\x1b]9;4;3\x07",
            Progress::Waiting => "\x1b]9;4;4;100\x07",
            Progress::Failed => "\x1b]9;4;2;100\x07",
        }
    }
}

/// How much is read at once: large enough that a paste is one or two reads.
const READ_CHUNK: usize = 8192;

/// A hard ceiling on the carry, so a paste that never closes cannot grow it without bound.
const MAX_PENDING: usize = 4 * 1024 * 1024;

/// How long [`Terminal::events`] waits for the rest of a sequence whose ESC ended a read: long
/// enough for a backlog a frozen pty hands over in pieces, short enough that a person's Esc
/// costs nothing felt.
const ESC_WAIT: std::time::Duration = std::time::Duration::from_millis(15);

/// What one run wrote to the terminal. `rows` counts the `ESC[K` that begins each row rewrite
/// — the quantity that destroys a selection, which is over drawn cells.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct WriteStats {
    /// Calls to [`Terminal::draw_with_cursor`].
    pub frames: u64,
    /// Of those, the ones that wrote no bytes at all.
    pub silent: u64,
    /// Bytes written to stdout, the `?2026` wrappers included.
    pub bytes: u64,
    /// Row rewrites — the cells a selection would have been sitting on.
    pub rows: u64,
    /// Frames whose payload was byte-identical to the previous written one.
    pub repeats: u64,
    /// Whole-screen erases (`ESC[2J`): a resize, or Ctrl-L.
    pub clears: u64,
}

impl WriteStats {
    /// One line, so a replay can be diffed against another replay.
    pub fn line(&self) -> String {
        let per = if self.frames > self.silent {
            self.bytes as f64 / (self.frames - self.silent) as f64
        } else {
            0.0
        };
        format!(
            "frames={} silent={} written={} bytes={} bytes_per_written={:.1} \
             rows={} repeats={} clears={}",
            self.frames,
            self.silent,
            self.frames - self.silent,
            self.bytes,
            per,
            self.rows,
            self.repeats,
            self.clears,
        )
    }
}

/// One [`Terminal::events`] round over any source: read until a read comes back short, then
/// decode what `pending` holds and say how much of it was consumed. `wait` is asked at most
/// once, for [`ESC_WAIT`], when the round ended on an ESC a sequence may be arriving behind.
fn one_round(
    src: &mut impl Read,
    pending: &mut Vec<u8>,
    wait: &mut dyn FnMut(std::time::Duration) -> bool,
) -> (Vec<Event>, usize) {
    let mut buf = [0u8; READ_CHUNK];
    loop {
        match src.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                pending.extend_from_slice(&buf[..n]);
                let more = n == buf.len() || (paste_open(pending) && pending.len() < MAX_PENDING);
                if !more {
                    break;
                }
            }
        }
    }
    // A read boundary can fall right after the ESC of a sequence - a frozen pty hands its
    // backlog over in small reads - and `decode_prefix` reads that lone ESC as the Esc key,
    // typing the report behind it into the pane. One bounded wait decides which it was.
    if (pending.last() == Some(&0x1b) || ends_on_respelt_osc(pending))
        && wait(ESC_WAIT)
        && let Ok(n) = src.read(&mut buf)
    {
        pending.extend_from_slice(&buf[..n]);
    }
    if pending.is_empty() {
        return (Vec::new(), 0);
    }
    decode_prefix(pending, pending.len() >= MAX_PENDING)
}

impl Terminal {
    /// Put the terminal in raw mode on the alternate screen. `Err` when stdin is not a tty —
    /// the `--replay` and CI case — so the caller renders once to stdout.
    pub fn enter() -> std::io::Result<Terminal> {
        Terminal::enter_with(Options::default())
    }

    /// [`Terminal::enter`], choosing the mouse mode and the cursor shape.
    pub fn enter_with(options: Options) -> std::io::Result<Terminal> {
        let fd = std::io::stdin().as_raw_fd();
        if unsafe { libc::isatty(fd) } != 1 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "stdin is not a terminal",
            ));
        }
        let mut original: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(fd, &mut original) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        // **Raw mode before the terminal is asked what it speaks.** The kitty-graphics answer
        // arrives on stdin with no newline, so in canonical mode `poll` never reports it and
        // `Proto::detect` answers `None`: `src/term/proto.rs` says the exchange only works in raw
        // mode, and it is the last rung of the detection ladder for exactly that reason.
        set_raw(fd, &original)?;
        // The terminal's extras, each only where it is spoken (see `super::features`).
        let features = Features::detect();
        let mut out = std::io::stdout();
        write_enter(&mut out, features, options);
        if features.background {
            let _ = out.write_all(b"\x1b]11;?\x1b\\");
            let _ = out.flush();
        }
        let mut paste = PasteEvents::new(
            paste_wanted(features, options),
            features.tmux,
            !features.pane_hidden,
        );
        let _ = out.write_all(&paste.arm());
        let _ = out.flush();

        // Restore before anything is printed, or the panic message is a staircase.
        let saved = original;
        let prev = std::panic::take_hook();
        let (paste_on, route) = (paste.on_flag(), paste.route());
        std::panic::set_hook(Box::new(move |info| {
            restore(fd, &saved, features, options, &disarm(&paste_on, route));
            prev(info);
        }));

        Ok(Terminal {
            original,
            fd,
            entered: true,
            title: std::cell::RefCell::new(String::new()),
            shown: std::cell::RefCell::new(Vec::new()),
            next: std::cell::RefCell::new(Vec::new()),
            cursor: std::cell::Cell::new(None),
            frames: std::cell::Cell::new(0),
            silent: std::cell::Cell::new(0),
            stats: std::cell::Cell::new(WriteStats::default()),
            prev_payload: std::cell::RefCell::new(String::new()),
            stats_to: std::env::var("RANO_WRITE_STATS")
                .ok()
                .or_else(|| std::env::var("LETIBOT_TUI_WRITE_STATS").ok())
                .filter(|s| !s.is_empty()),
            pending: std::cell::RefCell::new(Vec::new()),
            last_raw: std::cell::RefCell::new(Vec::new()),
            last_size: std::cell::Cell::new((0, 0)),
            full: std::cell::Cell::new(true),
            features,
            options,
            progress: std::cell::Cell::new(Progress::Idle),
            paste: std::cell::RefCell::new(paste),
        })
    }

    /// What this terminal was found to speak. See [`super::features`].
    pub fn features(&self) -> Features {
        self.features
    }

    /// The tab's progress bar, written only when it changed and only where it is spoken: a
    /// terminal that does not know OSC 9;4 may read OSC 9 as a notification.
    pub fn set_progress(&self, p: Progress) {
        if !self.features.progress || self.progress.get() == p {
            return;
        }
        let mut out = std::io::stdout();
        let _ = out.write_all(p.osc().as_bytes());
        let _ = out.flush();
        self.progress.set(p);
    }

    /// A desktop notification (OSC 9), where spoken. Control characters are stripped: it
    /// carries a session's words, and an escape in it would be executed.
    ///
    /// The one-line spelling. A notice with a title, buttons, or a click to be answered is
    /// [`Terminal::notify_about`], which picks the richest spelling this terminal acts on.
    pub fn notify(&self, text: &str) {
        if !self.features.notify {
            return;
        }
        let clean: String = window_title_text(text).replace(';', ",");
        if clean.is_empty() {
            return;
        }
        self.write_sequences(vec![format!("\x1b]9;{clean}\x07").into_bytes()]);
    }

    /// A desktop notice, spelled the way this terminal is known to act on it — OSC 99 where the
    /// terminal answers a click, OSC 777 for urxvt and Konsole, OSC 9 everywhere else — and
    /// wrapped for the multiplexer when there is one. True when anything was written.
    pub fn notify_about(&self, n: &crate::term::notify::Notice) -> bool {
        self.write_sequences(n.frames(self.features.notify_via()))
    }

    /// Take a notice the terminal still shows off the screen: the ask was settled here, so the
    /// toast has nothing left to ask. Only OSC 99 can do this — the one-line spellings carry no
    /// id, and a program cannot point at a notification it never named.
    pub fn dismiss_notice(&self, id: &str) -> bool {
        self.write_sequences(crate::term::notify::Notice::close_frames(
            id,
            self.features.notify_via(),
        ))
    }

    /// Write whole escape sequences, each in its own wrapper when a tmux has to carry them.
    fn write_sequences(&self, frames: Vec<Vec<u8>>) -> bool {
        if frames.is_empty() {
            return false;
        }
        let wrap = self.features.tmux && !self.features.tmux_passthrough_off;
        let mut out = std::io::stdout();
        for f in &frames {
            if wrap {
                let _ = out.write_all(&crate::term::proto::wrap_tmux(f));
            } else {
                let _ = out.write_all(f);
            }
        }
        let _ = out.flush();
        true
    }

    /// Put text on the system clipboard (OSC 52), where spoken.
    pub fn copy(&self, text: &str) -> bool {
        if !self.features.clipboard {
            return false;
        }
        let mut out = std::io::stdout();
        let _ = write!(out, "\x1b]52;c;{}\x07", base64(text.as_bytes()));
        let _ = out.flush();
        true
    }

    /// Ask the terminal for one type off its clipboard. The answer is [`Event::Clipboard`] packets
    /// under the read's id: `Ok`, `Data` chunks, `Done`, or a refusal in place of the first.
    pub fn read_clipboard(&self, read: &ClipRead) {
        let bytes = self.paste.borrow().wrap(&read.sequence());
        self.write_raw(&bytes);
    }

    /// The events that are this terminal's own business, taken out: the answers about paste
    /// events, and the focus the mode follows - which stays an event, since the host has a use for
    /// it. Returns what to write.
    fn follow(&self, events: &mut Vec<Event>) -> Vec<u8> {
        let mut paste = self.paste.borrow_mut();
        let mut out = Vec::new();
        events.retain(|e| {
            match e {
                Event::ModeReport { mode, setting } => {
                    out.extend(paste.mode_report(*mode, *setting));
                    return false;
                }
                Event::StatusOk => {
                    paste.fence();
                    return false;
                }
                Event::FocusGained => out.extend(paste.focus(true)),
                Event::FocusLost => out.extend(paste.focus(false)),
                _ => {}
            }
            true
        });
        out
    }

    /// Write bytes that are not part of the frame — an inline image's upload.
    pub fn write_raw(&self, bytes: &[u8]) {
        let mut out = std::io::stdout();
        let _ = out.write_all(bytes);
        let _ = out.flush();
    }

    /// Columns and rows, or a sane default when `TIOCGWINSZ` says nothing.
    pub fn size(&self) -> (usize, usize) {
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        if unsafe { libc::ioctl(self.fd, libc::TIOCGWINSZ, &mut ws) } == 0
            && ws.ws_col > 0
            && ws.ws_row > 0
        {
            (ws.ws_col as usize, ws.ws_row as usize)
        } else {
            (100, 30)
        }
    }

    /// The cell's size in pixels, when the terminal reports one: `TIOCGWINSZ`'s pixel fields
    /// over its column and row counts. `None` where those fields are zero - plenty of terminals
    /// leave them so - and the caller keeps its 1:2 assumption.
    pub fn cell_px(&self) -> Option<(u32, u32)> {
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        if unsafe { libc::ioctl(self.fd, libc::TIOCGWINSZ, &mut ws) } == 0
            && ws.ws_col > 0
            && ws.ws_row > 0
            && ws.ws_xpixel > 0
            && ws.ws_ypixel > 0
        {
            let cw = (ws.ws_xpixel as u32 / ws.ws_col as u32).max(1);
            let ch = (ws.ws_ypixel as u32 / ws.ws_row as u32).max(1);
            return Some((cw, ch));
        }
        None
    }

    /// Wait up to `timeout` for input, and say whether any is there to read: a host with a
    /// deadline shorter than [`Terminal::events`]'s ~100 ms polls here instead.
    /// The descriptor the poll watches: the host's own terminal input.
    pub fn raw_fd(&self) -> std::os::unix::io::RawFd {
        self.fd
    }

    pub fn poll(&self, timeout: std::time::Duration) -> bool {
        let mut fds = libc::pollfd {
            fd: self.fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
        let n = unsafe { libc::poll(&mut fds, 1, ms) };
        n > 0 && fds.revents & libc::POLLIN != 0
    }

    /// Read whatever input is available, as events. Returns after at most ~100 ms of quiet.
    ///
    /// The loop continues while the last read filled the buffer or a paste is open; whatever
    /// is left undecodable is carried, not dropped. A read that ends on the ESC of an escape
    /// sequence waits [`ESC_WAIT`] once for the rest of it before anything is decoded.
    pub fn events(&self) -> Vec<Event> {
        let mut pending = self.pending.borrow_mut();
        // Cleared first: a stale carry would be re-forwarded to the pane on the next read.
        self.last_raw.borrow_mut().clear();
        let (mut keys, used) =
            one_round(&mut std::io::stdin(), &mut pending, &mut |d| self.poll(d));
        let answer = self.follow(&mut keys);
        if !answer.is_empty() {
            self.write_raw(&answer);
        }
        // What the decoding consumed, before it is dropped. See [`Terminal::raw_input`].
        self.last_raw
            .borrow_mut()
            .extend_from_slice(&pending[..used]);
        pending.drain(..used);
        keys
    }

    /// The bytes the last [`Terminal::events`] call consumed, verbatim: an [`Event`] is a lossy
    /// reading, so `ESC [ A` and `ESC O A` would arrive as one key. What the terminal said about
    /// itself is left out whenever this program switched on something that answers unprompted,
    /// because a pane fed these bytes is reading what the person typed.
    pub fn raw_input(&self) -> Vec<u8> {
        let mut raw = self.last_raw.borrow().clone();
        if strips_answers(self.features, self.options) {
            raw = without_answers(&raw);
        }
        // Under the kitty keyboard the raw stream is in a spelling the pane never asked for,
        // so it is put back into legacy bytes.
        if self.features.keys {
            legacy_bytes(&raw)
        } else {
            raw
        }
    }

    /// The window title — the session's name, so a tab says which conversation it is.
    ///
    /// Control characters are dropped: anyone with the socket can set a session title.
    pub fn set_title(&self, title: &str) {
        let clean: String = window_title_text(title);
        if *self.title.borrow() == clean {
            return;
        }
        let mut out = std::io::stdout();
        let _ = write!(out, "\x1b]2;{clean}\x07");
        let _ = out.flush();
        *self.title.borrow_mut() = clean;
    }

    /// Paint the difference between this frame and the one on the glass.
    ///
    /// Only changed rows are written, and an unchanged frame writes zero bytes; a full repaint
    /// ten times a second flicks, destroys a selection and pins a core.
    pub fn draw(&self, lines: &[String]) {
        self.draw_with_cursor(lines, None)
    }

    /// A cell buffer, painted: its rows emitted under `palette` and handed to
    /// [`Terminal::draw_with_cursor`].
    pub fn draw_buffer(&self, buf: &Buffer, palette: Palette, cursor: Option<(usize, usize)>) {
        let rows = buf.emit(palette);
        self.draw_with_cursor(&rows, cursor)
    }

    /// As [`Terminal::draw`], with the terminal's own cursor parked at `(row, col)`, zero-based,
    /// and made visible there: a text field with no caret reads as "not listening".
    pub fn draw_with_cursor(&self, lines: &[String], cursor: Option<(usize, usize)>) {
        // Counted per attempt: whether the bytes reached the glass is `paint_to`'s question.
        self.frames.set(self.frames.get() + 1);
        let mut out = std::io::stdout();
        let _ = self.paint_to(&mut out, lines, cursor);
    }

    /// One pass: build the bytes, write them, and adopt the glass state they leave — or adopt
    /// nothing at all. A failed write clears the memory and forces a full repaint, because any
    /// prefix may have landed. Returns whether the glass was invalidated.
    fn paint_to(
        &self,
        out: &mut dyn std::io::Write,
        lines: &[String],
        cursor: Option<(usize, usize)>,
    ) -> bool {
        let mut st = self.stats.get();
        st.frames += 1;
        // A resize really does move every row, so the screen is erased once. A frame that only
        // changed height — the composer wrapping — is not that, and is a flash per wrap.
        let size = self.size();
        if size != self.last_size.get() {
            self.last_size.set(size);
            self.full.set(true);
        }
        // The two buffers are EXCHANGED, not copied, so both keep their allocations.
        let s = {
            let mut next = self.next.borrow_mut();
            paint_full(
                &self.shown.borrow(),
                lines,
                &mut next,
                cursor,
                self.cursor.get(),
                self.full.replace(false),
            )
        };
        if s.is_empty() {
            self.silent.set(self.silent.get() + 1);
            st.silent += 1;
            self.stats.set(st);
            // Adopted, and nothing was written: the memory it describes is already true.
            self.adopt_next();
            return false;
        }
        // The encoder. The `?2026` wrappers are bytes the terminal is really sent, so counted.
        let wrote = out
            .write_all(b"\x1b[?2026h")
            .and_then(|()| out.write_all(s.as_bytes()))
            .and_then(|()| out.write_all(b"\x1b[?2026l"))
            .and_then(|()| out.flush());
        if wrote.is_err() {
            // No record of a frame that may not be on the glass: the next frame repaints all.
            self.shown.borrow_mut().clear();
            self.full.set(true);
            self.stats.set(st);
            return true;
        }
        // The bytes are out, so now the memory is true: a diff against the glass, not against
        // an intention.
        st.bytes += s.len() as u64 + 16;
        st.rows += s.matches("\x1b[K").count() as u64;
        st.clears += s.matches("\x1b[2J").count() as u64;
        if self.stats_to.is_some() {
            let mut prev = self.prev_payload.borrow_mut();
            if *prev == s {
                st.repeats += 1;
            }
            prev.clear();
            prev.push_str(&s);
        }
        self.stats.set(st);
        self.adopt_next();
        self.cursor.set(cursor);
        false
    }

    /// The built state becomes the memory of the glass, in one exchange: the buffer `shown`
    /// gives up is the scratch the next frame rebuilds into.
    fn adopt_next(&self) {
        self.shown.swap(&self.next);
    }

    /// Forget what is on the glass, so the next draw repaints everything. Ctrl-L, and the
    /// only honest answer to "something else wrote to my terminal".
    pub fn invalidate(&self) {
        self.shown.borrow_mut().clear();
        self.full.set(true);
    }

    /// Hand the terminal back and stop: the whole teardown, then `SIGTSTP`. The line after the
    /// raise is the resume, so no handler runs and nothing here has to be async-signal-safe.
    /// `raise` is this process only: a `^T` job in its own group and the language server keep
    /// running, and their pipes are never closed.
    pub fn suspend(&self) {
        if !self.entered {
            return;
        }
        // Typeahead after the `^Z` is the shell's, and it is in this process's queue until the
        // terminal is given back: flushed here or the shell never sees it.
        unsafe { libc::tcflush(self.fd, libc::TCIFLUSH) };
        self.give_back();
        unsafe { libc::raise(libc::SIGTSTP) };
        self.resume();
    }

    /// Every mode this terminal was put in, taken back.
    fn give_back(&self) {
        let paste = self.paste.borrow();
        let paste_off = disarm(&paste.on_flag(), paste.route());
        restore(
            self.fd,
            &self.original,
            self.features,
            self.options,
            &paste_off,
        );
    }

    /// Back on the alternate screen at whatever size the terminal is now, remembering nothing
    /// about the glass: the next frame repaints every row, and `paint_to` sees a resize itself.
    fn resume(&self) {
        // Bytes typed at the shell are not events, and half an escape in the carry would poison
        // the decoder, so both queues go.
        unsafe { libc::tcflush(self.fd, libc::TCIFLUSH) };
        self.pending.borrow_mut().clear();
        self.last_raw.borrow_mut().clear();
        self.resume_into(&mut std::io::stdout());
    }

    /// [`Terminal::resume`] writing where it is told, so a test can see the two things a resume
    /// must do: enter again, and leave the glass unknown. A resume that cannot put raw mode back
    /// still enters: the frame, not the keyboard, is what a `fg` visibly needs.
    fn resume_into(&self, out: &mut dyn std::io::Write) {
        let _ = set_raw(self.fd, &self.original);
        write_enter(out, self.features, self.options);
        let _ = out.write_all(&self.paste.borrow_mut().resumed());
        let _ = out.flush();
        // The teardown popped the title and took the tab's progress bar away, so neither cache may
        // still claim its old value: their setters write only on a change, and the change happened.
        self.title.borrow_mut().clear();
        self.progress.set(Progress::Idle);
        self.invalidate();
    }

    /// Frames drawn, and how many of those wrote nothing.
    pub fn frame_counts(&self) -> (u64, u64) {
        (self.frames.get(), self.silent.get())
    }

    /// Everything this run wrote. See [`WriteStats`].
    pub fn write_stats(&self) -> WriteStats {
        self.stats.get()
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        if self.entered {
            self.give_back();
        }
        // After the restore, so the line lands on a terminal out of raw mode.
        if let Some(to) = self.stats_to.clone() {
            let line = format!("write stats: {}\n", self.stats.get().line());
            if to == "-" || to == "1" {
                let _ = std::io::stderr().write_all(line.as_bytes());
            } else {
                use std::io::Write as _;
                if let Ok(mut f) = std::fs::File::create(&to) {
                    let _ = f.write_all(line.as_bytes());
                }
            }
        }
    }
}

/// The bytes that turn `shown` into `lines`, and the memory of the glass they would leave.
/// Two values, so a caller that dies before writing holds the old memory.
pub fn paint(
    shown: &[String],
    lines: &[String],
    cursor: Option<(usize, usize)>,
    prev_cursor: Option<(usize, usize)>,
) -> (String, Vec<String>) {
    let mut next = Vec::new();
    let s = paint_full(
        shown,
        lines,
        &mut next,
        cursor,
        prev_cursor,
        shown.is_empty(),
    );
    (s, next)
}

/// As [`paint`], with `full` forcing a whole-screen erase first. A frame that grew a row is not
/// a resize: the composer grows every time a prompt wraps.
pub fn paint_full(
    shown: &[String],
    lines: &[String],
    next: &mut Vec<String>,
    cursor: Option<(usize, usize)>,
    prev_cursor: Option<(usize, usize)>,
    full: bool,
) -> String {
    let mut s = String::new();
    if full {
        s.push_str("\x1b[2J");
    }
    // Rows the frame no longer has: erase them, over `shown` — `next` is a scratch.
    for i in lines.len()..shown.len() {
        s.push_str(&format!("\x1b[{};1H\x1b[0m\x1b[K", i + 1));
    }
    // `next` becomes this frame, and a row it already holds costs nothing — the comparison is
    // against the buffer, which decides whether a copy is needed; `shown` decides the wire.
    next.resize(lines.len(), String::new());
    for (i, l) in lines.iter().enumerate() {
        let on_the_glass = !full && shown.get(i) == Some(l);
        if !on_the_glass {
            s.push_str(&format!("\x1b[{};1H\x1b[0m\x1b[K", i + 1));
            s.push_str(l);
        }
        if next[i] != *l {
            next[i].clear();
            next[i].push_str(l);
        }
    }
    if s.is_empty() && cursor == prev_cursor {
        return String::new();
    }
    // The cursor is hidden for the write and shown at its destination: without the hide it
    // stays live between frames and a terminal painting as bytes arrive shows it mid-frame.
    match cursor {
        Some((r, c)) => {
            s.insert_str(0, "\x1b[?25l");
            s.push_str(&format!("\x1b[{};{}H\x1b[?25h", r + 1, c + 1));
        }
        None => s.push_str("\x1b[?25l"),
    }
    s
}

/// A terminal that writes where it is told, for the tests about the encoder rather than the
/// pty.
#[cfg(test)]
impl Terminal {
    fn headless() -> Terminal {
        Terminal {
            original: unsafe { std::mem::zeroed() },
            fd: -1,
            entered: false,
            title: std::cell::RefCell::new(String::new()),
            shown: std::cell::RefCell::new(Vec::new()),
            next: std::cell::RefCell::new(Vec::new()),
            cursor: std::cell::Cell::new(None),
            frames: std::cell::Cell::new(0),
            silent: std::cell::Cell::new(0),
            stats: std::cell::Cell::new(WriteStats::default()),
            prev_payload: std::cell::RefCell::new(String::new()),
            stats_to: None,
            pending: std::cell::RefCell::new(Vec::new()),
            last_raw: std::cell::RefCell::new(Vec::new()),
            last_size: std::cell::Cell::new((80, 24)),
            full: std::cell::Cell::new(true),
            features: Features::default(),
            options: Options::default(),
            progress: std::cell::Cell::new(Progress::Idle),
            paste: std::cell::RefCell::new(PasteEvents::new(false, false, true)),
        }
    }
}

/// A title's text with every control character removed and its length capped.
pub fn window_title_text(title: &str) -> String {
    title
        .chars()
        .filter(|c| !c.is_control())
        .take(120)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Every mode `enter` turns on, written. Shared by the first entry and the resume after a suspend,
/// so a resume cannot come back missing a mode the first entry set. `let _ =` on the write: a lost
/// mode sequence is never worth aborting an editor over.
fn write_enter(out: &mut dyn std::io::Write, features: Features, options: Options) {
    let _ = out.write_all(enter_sequence(features, options).as_bytes());
    let _ = out.flush();
}

/// `original` made raw, with the 100 ms read timeout that lets the render loop service the network.
fn set_raw(fd: i32, original: &libc::termios) -> std::io::Result<()> {
    let mut raw = *original;
    unsafe { libc::cfmakeraw(&mut raw) };
    raw.c_cc[libc::VMIN] = 0;
    raw.c_cc[libc::VTIME] = 1;
    if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Are paste events to be used: the host reads them and the terminal may speak them.
fn paste_wanted(features: Features, options: Options) -> bool {
    features.paste && options.paste_events
}

/// Does the raw stream carry bytes the terminal sent because this program switched a mode on,
/// rather than bytes the person typed? Paste events strip them, and so do the things that answer
/// unprompted: 2033's report arrives on a focus or a tab switch, 2031's on a dark/light flip, and
/// a notice's answer arrives when the person clicks the toast.
fn strips_answers(features: Features, options: Options) -> bool {
    paste_wanted(features, options)
        || features.visibility
        || features.background
        // The same unasked arrival, and `notify99` is the switch that sent the notice asking for
        // it — the one-line spellings answer nothing, so they give the pane nothing to strip.
        || features.notify99
}

/// Does anything here follow the focus: a notification, or the paste mode.
fn focus_wanted(features: Features, options: Options) -> bool {
    features.notify || paste_wanted(features, options)
}

/// Every mode `enter` turns on, in the order it turns them on: alternate screen, cursor hidden
/// until a frame says where, bracketed paste, title stack (`CSI 22;0 t`), then the extras.
fn enter_sequence(features: Features, options: Options) -> String {
    let mut s = String::from("\x1b[22;0t\x1b[?1049h\x1b[?25l\x1b[?2004h");
    match options.mouse {
        Mouse::Off => {}
        Mouse::Buttons => s.push_str("\x1b[?1002h\x1b[?1006h"),
        Mouse::Any => s.push_str("\x1b[?1003h\x1b[?1006h"),
    }
    if options.block_cursor {
        s.push_str("\x1b[2 q");
    }
    if features.keys {
        s.push_str("\x1b[>1u");
    }
    if focus_wanted(features, options) {
        s.push_str("\x1b[?1004h");
    }
    // The palette-change notification (DEC mode 2031): the OSC 11 query in `enter` is a one-shot,
    // this is what makes the palette follow a dark/light flip made while the program runs.
    if features.background {
        s.push_str("\x1b[?2031h");
    }
    // Last, because its answer is the probe: a terminal that speaks the mode reports the state it
    // is in the moment it is switched on, and that report is what tells the host whether the
    // terminal says anything about visibility at all.
    if features.visibility {
        s.push_str(&visibility_seq(features, true));
    }
    s
}

/// The visibility mode as this terminal must receive it: plainly to one that speaks `?2033`,
/// inside the DCS passthrough to a tmux that forwards one. ASCII end to end — escapes, digits,
/// letters — so it rides the String the enter and leave lists are built in.
fn visibility_seq(features: Features, on: bool) -> String {
    let bytes = if on {
        super::visibility::enable(features.tmux)
    } else {
        super::visibility::disable(features.tmux)
    };
    String::from_utf8(bytes).expect("a mode sequence is ascii")
}

/// Every mode `enter` turned on, off again in reverse. One list, so the suspend path and the exit
/// path cannot drift: `every_mode_enter_turns_on_is_turned_off` pairs the two.
fn leave_sequence(features: Features, options: Options) -> String {
    let mut s = String::new();
    // The extras first, each only where `enter` turned it on, in the reverse of that order.
    if features.visibility {
        s.push_str(&visibility_seq(features, false));
    }
    if features.background {
        s.push_str("\x1b[?2031l");
    }
    if features.keys {
        s.push_str("\x1b[<u");
    }
    if focus_wanted(features, options) {
        s.push_str("\x1b[?1004l");
    }
    if features.progress {
        s.push_str(Progress::Idle.osc());
    }
    // Then synchronised update, mouse, paste, cursor shape, the cursor shown, the alternate
    // screen left, and the title popped.
    s.push_str("\x1b[?2026l");
    match options.mouse {
        Mouse::Off => {}
        Mouse::Buttons => s.push_str("\x1b[?1006l\x1b[?1002l"),
        Mouse::Any => s.push_str("\x1b[?1006l\x1b[?1003l"),
    }
    s.push_str("\x1b[?2004l");
    if options.block_cursor {
        s.push_str("\x1b[0 q");
    }
    s.push_str("\x1b[?25h\x1b[?1049l\x1b[23;0t");
    s
}

/// The terminal as it was found. `paste_off` is the paste mode's end, which is not in
/// [`leave_sequence`] because it is on only while focused.
fn restore(
    fd: i32,
    original: &libc::termios,
    features: Features,
    options: Options,
    paste_off: &[u8],
) {
    unsafe { libc::tcsetattr(fd, libc::TCSANOW, original) };
    let mut out = std::io::stdout();
    let _ = out.write_all(paste_off);
    let _ = out.write_all(leave_sequence(features, options).as_bytes());
    let _ = out.flush();
}

/// Standard base64, padded, for OSC 52. A copy rather than a dependency: rano depends on no
/// letibot crate, and the alphabet is RFC 4648's.
pub fn base64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(A[(n >> 18) as usize & 63] as char);
        out.push(A[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            A[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            A[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::event::{KeyCode, KeyEvent, Mods, MouseEvent, MouseKind};
    use super::*;

    #[test]
    fn an_unchanged_frame_writes_nothing_at_all() {
        // The flicker, as an assertion: repainting an idle screen is what flicker is.
        let frame: Vec<String> = ["one", "two", "three"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let mut shown = Vec::new();
        let cur = Some((2, 4));
        let (first, next) = paint(&shown, &frame, cur, None);
        assert!(!first.is_empty(), "first draw");
        shown = next;
        for _ in 0..100 {
            let (bytes, next) = paint(&shown, &frame, cur, cur);
            assert_eq!(bytes, "");
            // And the memory is still adopted: a frame needing no bytes is one already true.
            shown = next;
        }
        assert_eq!(shown, frame);
    }

    /// [`WriteStats::rows`] counts row rewrites by counting `ESC[K`, which holds only while
    /// [`paint_full`] emits exactly one per repainted row — asserted, since that can rot.
    #[test]
    fn the_write_counter_counts_rows_and_not_frames() {
        let a: Vec<String> = ["one", "two", "three", "four", "five"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let mut shown = Vec::new();
        let first;
        let next;
        {
            let mut scratch = Vec::new();
            first = paint_full(&shown, &a, &mut scratch, None, None, true);
            next = scratch;
        }
        assert_eq!(first.matches("\x1b[K").count(), 5, "every row, once");
        shown = next;

        let mut b = a.clone();
        b[1] = "TWO".into();
        b[3] = "FOUR".into();
        let mut scratch = Vec::new();
        let second = paint_full(&shown, &b, &mut scratch, None, None, false);
        assert_eq!(
            second.matches("\x1b[K").count(),
            2,
            "only the rows that changed: {second:?}"
        );
        assert_eq!(second.matches("\x1b[2J").count(), 0, "and no erase");
    }

    /// A frame that parks the cursor hides it before writing the rows: asserted as an order,
    /// because a `?25l` in the wrong place is a cursor hidden after the flash.
    #[test]
    fn a_frame_that_parks_the_cursor_hides_it_first() {
        let a: Vec<String> = ["one", "two"].iter().map(|s| s.to_string()).collect();
        let shown: Vec<String> = Vec::new();
        let mut next = Vec::new();
        let bytes = paint_full(&shown, &a, &mut next, Some((1, 3)), None, true);
        assert!(
            bytes.starts_with("\x1b[?25l"),
            "the cursor is hidden before anything is written, or it is visible while the \
             rows arrive: {bytes:?}"
        );
        let hide = bytes.find("\x1b[?25l").expect("hidden");
        let row = bytes.find("two").expect("a row");
        let park = bytes.find("\x1b[2;4H").expect("the destination");
        let show = bytes.find("\x1b[?25h").expect("shown");
        assert!(
            hide < row && row < park && park < show,
            "hide, then the rows, then park and show: {bytes:?}"
        );
    }

    #[test]
    fn a_frame_that_changed_height_does_not_erase_the_screen() {
        // The composer grows a row every time a prompt wraps; erasing for that is a flash.
        let a: Vec<String> = ["one", "two", "three"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let mut shown = Vec::new();
        let mut next = Vec::new();
        paint_full(&shown, &a, &mut next, None, None, true);
        shown = next;
        let mut b = a.clone();
        b.push("four".into());
        let mut next = Vec::new();
        let bytes = paint_full(&shown, &b, &mut next, None, None, false);
        shown = next;
        assert!(!bytes.contains("\x1b[2J"), "{bytes:?}");
        assert!(bytes.contains("four"), "{bytes:?}");
        assert!(!bytes.contains("one"), "unchanged rows stay put: {bytes:?}");
        // And shrinking erases exactly the row that went, not the screen.
        let mut next = Vec::new();
        let bytes = paint_full(&shown, &a, &mut next, None, None, false);
        shown = next;
        assert!(!bytes.contains("\x1b[2J"), "{bytes:?}");
        assert!(bytes.contains("\x1b[4;1H"), "row four is erased: {bytes:?}");
        // …and the glass is still an honest model of itself.
        let mut scratch = Vec::new();
        assert_eq!(paint_full(&shown, &a, &mut scratch, None, None, false), "");
    }

    /// A paint that dies part way writes no record of the frame it did not finish: the writer
    /// fails on its second call, so the first really does reach the glass.
    #[test]
    fn a_paint_that_dies_part_way_leaves_no_record() {
        /// Writes `left` times, then fails for ever.
        struct Dies {
            left: usize,
            wrote: Vec<u8>,
        }
        impl std::io::Write for Dies {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                if self.left == 0 {
                    return Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe));
                }
                self.left -= 1;
                self.wrote.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let t = Terminal::headless();
        let frame: Vec<String> = ["one", "two", "three"]
            .iter()
            .map(|s| s.to_string())
            .collect();

        // The frame draws onto the glass, and the glass is remembered.
        let mut ok = Dies {
            left: usize::MAX,
            wrote: Vec::new(),
        };
        assert!(
            !t.paint_to(&mut ok, &frame, None),
            "a good write invalidates nothing"
        );
        assert_eq!(*t.shown.borrow(), frame, "the frame is on the glass");
        assert!(!ok.wrote.is_empty(), "the premise: bytes really went out");

        // A frame whose write dies after one call: the glass got the opener, no row.
        let mut dead = Dies {
            left: 1,
            wrote: Vec::new(),
        };
        let mut changed = frame.clone();
        changed[1] = "TWO".into();
        assert!(
            t.paint_to(&mut dead, &changed, None),
            "a failed write must report that the glass is unknown"
        );
        // Nothing is claimed: the head cannot know which rows landed.
        assert!(
            t.shown.borrow().is_empty(),
            "a frame that died part-way was recorded: {:?}",
            t.shown.borrow()
        );
        // And the next frame is a full repaint, so the hole cannot outlive the failure.
        let mut ok = Dies {
            left: usize::MAX,
            wrote: Vec::new(),
        };
        t.paint_to(&mut ok, &changed, None);
        let sent = String::from_utf8_lossy(&ok.wrote).to_string();
        assert!(
            sent.contains("\x1b[2J"),
            "the recovery must be a full repaint, not a diff against a guess: {sent:?}"
        );
        for row in ["one", "TWO", "three"] {
            assert!(
                sent.contains(row),
                "the repaint must carry every row: {sent:?}"
            );
        }

        // The counters do not claim bytes that never reached the glass, but the attempt counts.
        let t = Terminal::headless();
        let mut dead = Dies {
            left: 1,
            wrote: Vec::new(),
        };
        t.paint_to(&mut dead, &frame, None);
        assert_eq!(
            t.write_stats().bytes,
            0,
            "a failed frame counted its bytes as written"
        );
        assert_eq!(t.write_stats().frames, 1, "but the frame was attempted");
    }

    #[test]
    fn only_the_rows_that_changed_are_written() {
        let a: Vec<String> = ["one", "two", "three"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let mut b = a.clone();
        b[1] = "TWO".into();
        let mut shown = Vec::new();
        let (_, next) = paint(&shown, &a, None, None);
        shown = next;
        let (bytes, _) = paint(&shown, &b, None, None);
        assert!(bytes.contains("TWO"));
        assert!(
            !bytes.contains("one") && !bytes.contains("three"),
            "{bytes:?}"
        );
        // Addressed absolutely: row 2, column 1.
        assert!(bytes.contains("\x1b[2;1H"), "{bytes:?}");
    }

    /// The render core's rows go through the painter like any rows.
    #[test]
    fn a_buffer_frame_rewrites_only_the_row_a_cell_changed_in() {
        use crate::render::{Buffer, Line, Palette, Rect, Role};
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 4));
        for (i, s) in ["alpha", "beta", "gamma", "delta"].iter().enumerate() {
            buf.set_line(0, i as u16, &Line::styled(*s, Role::Keyword), 20);
        }
        let t = Terminal::headless();
        let mut sink = Vec::new();
        t.paint_to(&mut sink, &buf.emit(Palette::Colour), None);
        let before = t.write_stats();
        assert_eq!(before.rows, 4, "the first frame paints every row");

        let mut sink = Vec::new();
        t.paint_to(&mut sink, &buf.emit(Palette::Colour), None);
        assert!(sink.is_empty(), "an unchanged buffer writes zero bytes");
        assert_eq!(t.write_stats().silent, before.silent + 1);

        buf.set_str(2, 2, "M", &crate::render::Style::of(Role::Failure), 1);
        let mut sink = Vec::new();
        t.paint_to(&mut sink, &buf.emit(Palette::Colour), None);
        let sent = String::from_utf8(sink).unwrap();
        assert_eq!(t.write_stats().rows, before.rows + 1, "{sent:?}");
        assert!(
            sent.contains("\x1b[3;1H"),
            "row three, addressed absolutely: {sent:?}"
        );
        assert!(sent.starts_with("\x1b[?2026h") && sent.ends_with("\x1b[?2026l"));
    }

    #[test]
    fn a_window_title_carries_no_control_character() {
        assert_eq!(window_title_text("a\x1b]0;pwned\x07b"), "a]0;pwnedb");
        assert_eq!(window_title_text("  x  "), "x");
        assert_eq!(window_title_text(&"y".repeat(300)).len(), 120);
    }

    #[test]
    fn base64_is_the_standard_padded_alphabet() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64("ключ".as_bytes()), "0LrQu9GO0Yc=");
    }

    /// The `?N` modes a sequence turns on (`h`) or off (`l`), in the order written.
    fn modes(s: &str) -> Vec<(String, char)> {
        let mut out = Vec::new();
        for piece in s.split("\x1b[?").skip(1) {
            let Some(end) = piece.find(['h', 'l']) else {
                continue;
            };
            let (param, on) = piece.split_at(end);
            out.push((
                param.to_string(),
                on.chars().next().expect("the h or the l"),
            ));
        }
        out
    }

    /// **Every mode `enter` turns on is turned off again**, which is what a suspend hands back to
    /// the shell: mouse still on means the shell under us eats the operator's clicks, and paste
    /// still on means a paste there inserts garbage. The suspend path writes `leave_sequence` and
    /// nothing of its own, so this pairing is the whole of "the teardown is complete".
    #[test]
    fn every_mode_enter_turns_on_is_turned_off() {
        for options in [
            Options {
                mouse: Mouse::Off,
                block_cursor: false,
                paste_events: false,
            },
            Options {
                mouse: Mouse::Buttons,
                block_cursor: true,
                paste_events: true,
            },
            Options {
                mouse: Mouse::Any,
                block_cursor: false,
                paste_events: false,
            },
        ] {
            for features in [Features::default(), Features::ALL] {
                let on = enter_sequence(features, options);
                let off = leave_sequence(features, options);
                assert!(
                    on.contains("\x1b[?1049h") && off.contains("\x1b[?1049l"),
                    "the alternate screen is left again: {off:?}"
                );
                assert!(
                    off.contains("\x1b[?25h"),
                    "the cursor is shown again, whatever the glass: {off:?}"
                );
                for (param, dir) in modes(&on) {
                    let want = if dir == 'h' { 'l' } else { 'h' };
                    assert!(
                        modes(&off).iter().any(|(p, d)| *p == param && *d == want),
                        "?{param}{dir} is turned on and never off: {on:?} then {off:?}"
                    );
                }
                // The two modes that are not `?N`: the kitty keyboard and the cursor shape.
                assert_eq!(on.contains("\x1b[>1u"), features.keys);
                assert_eq!(off.contains("\x1b[<u"), features.keys);
                // The theme notification goes on and off with the background query's switch.
                assert_eq!(on.contains("\x1b[?2031h"), features.background);
                assert_eq!(off.contains("\x1b[?2031l"), features.background);
                assert_eq!(on.contains("\x1b[2 q"), options.block_cursor);
                assert_eq!(off.contains("\x1b[0 q"), options.block_cursor);
                // And the title stack: pushed on the way in, popped on the way out.
                assert!(on.contains("\x1b[22;0t") && off.contains("\x1b[23;0t"));
            }
        }
        // Mouse off in the reverse of the order it went on: the `?1006` encoding last on, first off.
        let buttons = Options {
            mouse: Mouse::Buttons,
            block_cursor: false,
            paste_events: false,
        };
        assert!(leave_sequence(Features::ALL, buttons).contains("\x1b[?1006l\x1b[?1002l"));
        let any = Options {
            mouse: Mouse::Any,
            block_cursor: false,
            paste_events: false,
        };
        assert!(leave_sequence(Features::ALL, any).contains("\x1b[?1006l\x1b[?1003l"));
    }

    /// A dark/light flip pushes `CSI ?997;2n` into the read while the person is typing. The pane
    /// gets the keys: `background` is on wherever the terminal follows the theme, so this is the
    /// common case rather than a corner.
    #[test]
    fn a_theme_report_between_two_keys_leaves_only_the_keys() {
        let mut t = Terminal::headless();
        t.features.background = true;
        *t.last_raw.borrow_mut() = b"ls\x1b[?997;2n\r".to_vec();
        assert_eq!(t.raw_input(), b"ls\r");
        // Nothing asked for, nothing pushed, nothing stripped.
        let plain = Terminal::headless();
        *plain.last_raw.borrow_mut() = b"ls\x1b[?997;2n\r".to_vec();
        assert_eq!(plain.raw_input(), b"ls\x1b[?997;2n\r");
    }

    /// A click on a notice this program sent answers `OSC 99;i=<id>;…` in the middle of the
    /// person's typing, unasked, exactly like a pushed theme report. `visibility` is the switch
    /// that usually carries the strip and it is off wherever tmux has not been heard forwarding a
    /// DCS — which is where a wrapped notice is sent — so the notice's own switch has to count.
    #[test]
    fn a_notice_reply_between_two_keys_leaves_only_the_keys() {
        let mut t = Terminal::headless();
        t.features.notify = true;
        t.features.notify99 = true;
        *t.last_raw.borrow_mut() = b"ls\x1b]99;i=lb-7;1\x1b\\\r".to_vec();
        assert_eq!(t.raw_input(), b"ls\r");
        // No 99 spoken, no reason to strip one: a byte the program never asked about is the
        // pane's.
        let mut plain = Terminal::headless();
        plain.features.notify = true;
        *plain.last_raw.borrow_mut() = b"ls\x1b]99;i=lb-7;1\x1b\\\r".to_vec();
        assert_eq!(plain.raw_input(), b"ls\x1b]99;i=lb-7;1\x1b\\\r");
    }

    /// A resume enters the alternate screen again and claims nothing about the glass, so the next
    /// frame paints every row: a half-drawn frame after `fg` is a resume that kept a stale diff.
    #[test]
    fn a_resumed_terminal_enters_again_and_repaints_every_row() {
        let t = Terminal::headless();
        let frame: Vec<String> = ["one", "two", "three"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let mut sink = Vec::new();
        t.paint_to(&mut sink, &frame, None);
        assert_eq!(
            *t.shown.borrow(),
            frame,
            "the premise: a frame is on the glass"
        );

        let mut entered = Vec::new();
        t.resume_into(&mut entered);
        let entered = String::from_utf8(entered).expect("escape bytes are ascii");
        assert!(
            entered.contains("\x1b[?1049h"),
            "back on the alt screen: {entered:?}"
        );
        assert!(
            entered.contains("\x1b[?2004h"),
            "bracketed paste back on: {entered:?}"
        );

        let mut sink = Vec::new();
        t.paint_to(&mut sink, &frame, None);
        let sent = String::from_utf8(sink).expect("ascii");
        assert!(sent.contains("\x1b[2J"), "a whole erase first: {sent:?}");
        for row in &frame {
            assert!(sent.contains(row.as_str()), "{row} is repainted: {sent:?}");
        }
    }

    /// The teardown takes the tab's progress bar and the title away, so neither cache may still
    /// claim one: `set_progress` and `set_title` write only on a change, and a stale value would
    /// make them write nothing, leaving the bar gone and the title the shell's for the rest of
    /// the run.
    #[test]
    fn a_resume_forgets_what_the_teardown_undid() {
        let t = Terminal::headless();
        t.progress.set(Progress::Busy);
        t.title.borrow_mut().push_str("rano: notes.txt");
        t.resume_into(&mut Vec::new());
        assert_eq!(t.progress.get(), Progress::Idle);
        assert!(t.title.borrow().is_empty());
    }

    /// The reads a pty hands over in pieces, scripted: one chunk per `read`, then EOF. A pty
    /// cannot be made to split on cue, and the split is the whole subject here.
    struct Reads {
        chunks: std::collections::VecDeque<Vec<u8>>,
    }

    impl Reads {
        fn new(chunks: &[&str]) -> Reads {
            Reads {
                chunks: chunks.iter().map(|c| c.as_bytes().to_vec()).collect(),
            }
        }
    }

    impl Read for Reads {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let Some(chunk) = self.chunks.pop_front() else {
                return Ok(0);
            };
            assert!(
                chunk.len() <= buf.len(),
                "a chunk longer than a read is not a split"
            );
            buf[..chunk.len()].copy_from_slice(&chunk);
            Ok(chunk.len())
        }
    }

    /// The operator's report: a frozen pty hands the backlog over in small reads, one of them
    /// ending on the ESC of a mouse report, and the tail of the report landed in the composer.
    #[test]
    fn a_mouse_report_split_after_its_esc_is_one_mouse_event_and_no_esc() {
        let mut src = Reads::new(&["\x1b", "[<65;40;12M"]);
        let mut pending = Vec::new();
        let mut waits = 0;
        let mut seen = Vec::new();
        // Two rounds, as `events` gets them: the split is a boundary between them, and what the
        // first round did not decode the second must not type.
        for _ in 0..2 {
            let (keys, used) = one_round(&mut src, &mut pending, &mut |d| {
                waits += 1;
                d == ESC_WAIT
            });
            seen.extend(keys);
            pending.drain(..used);
        }
        assert_eq!(
            seen,
            vec![Event::Mouse(MouseEvent {
                kind: MouseKind::WheelDown,
                x: 39,
                y: 11,
                mods: Mods::NONE,
            })],
            "one scroll, no Esc and nothing typed: {seen:?}"
        );
        assert_eq!(
            waits, 1,
            "one wait, and only for the ESC that ended the read"
        );
    }

    /// The other half: a person's own Esc must still arrive as Esc, and it must not cost a
    /// second round of reading to say so.
    #[test]
    fn a_lone_esc_with_nothing_behind_it_is_still_the_esc_key() {
        let mut src = Reads::new(&["\x1b"]);
        let mut pending = Vec::new();
        let mut asked = None;
        let (keys, used) = one_round(&mut src, &mut pending, &mut |d| {
            asked = Some(d);
            false
        });
        assert_eq!(asked, Some(ESC_WAIT), "a bounded wait, not an open one");
        assert_eq!(keys, vec![Event::Key(KeyEvent::plain(KeyCode::Esc))]);
        assert_eq!(used, 1);
    }

    /// One wait, not a loop: a report that needs a third read is carried, so the wait cannot
    /// hold the frame past its bound.
    #[test]
    fn a_report_that_needs_a_third_read_is_carried_into_the_next_round() {
        let mut src = Reads::new(&["\x1b", "[<65;40"]);
        let mut pending = Vec::new();
        let mut waits = 0;
        let (keys, used) = one_round(&mut src, &mut pending, &mut |_| {
            waits += 1;
            true
        });
        assert_eq!(waits, 1);
        assert!(keys.is_empty(), "half a report is not typed: {keys:?}");
        assert_eq!(used, 0);
        assert_eq!(pending.as_slice(), b"\x1b[<65;40");
    }

    /// Ordinary input is not waited for at all: the poll is for the ESC a sequence can hide
    /// behind, and a keystroke that is not one pays nothing.
    #[test]
    fn ordinary_input_asks_no_wait_at_all() {
        let mut src = Reads::new(&["x"]);
        let mut pending = Vec::new();
        let mut asked = 0;
        let (keys, _) = one_round(&mut src, &mut pending, &mut |_| {
            asked += 1;
            true
        });
        assert_eq!(asked, 0);
        assert_eq!(keys, vec![Event::Key(KeyEvent::char('x'))]);
    }

    /// The terminal keeps the answers to its own question, follows the focus with the mode, and
    /// hands the host the focus and the clipboard.
    #[test]
    fn the_terminal_follows_the_focus_with_the_paste_mode() {
        let t = Terminal::headless();
        *t.paste.borrow_mut() = PasteEvents::new(true, true, true);
        assert!(!t.paste.borrow_mut().arm().is_empty(), "it asks");
        let step = |b: &[u8]| {
            let mut events = super::super::decode(b);
            let out = t.follow(&mut events);
            (events, String::from_utf8(out).expect("ascii"))
        };
        assert_eq!(
            step(b"\x1b[?5522;2$y\x1b[0n"),
            (vec![], "\x1bPtmux;\x1b\x1b[?5522h\x1b\\".into())
        );
        assert_eq!(
            step(b"\x1b[O"),
            (
                vec![Event::FocusLost],
                "\x1bPtmux;\x1b\x1b[?5522l\x1b\\".into()
            )
        );
        let (events, out) = step(b"\x1b[I\x1b]5522;type=read:status=OK\x1b\\");
        assert_eq!(out, "\x1bPtmux;\x1b\x1b[?5522h\x1b\\");
        assert!(
            matches!(events[..], [Event::FocusGained, Event::Clipboard(_)]),
            "{events:?}"
        );
        // A resume writes it again: the teardown took it back.
        let paste = t.paste.borrow().on_flag();
        assert!(!disarm(&paste, t.paste.borrow().route()).is_empty());
        let mut entered = Vec::new();
        t.resume_into(&mut entered);
        assert!(
            String::from_utf8(entered)
                .expect("ascii")
                .contains("[?5522h")
        );
    }

    /// The focus reports are asked for whenever something follows the focus, a terminal without
    /// notifications included.
    #[test]
    fn paste_events_ask_for_the_focus_reports_they_follow() {
        let features = Features {
            paste: true,
            ..Features::default()
        };
        let options = Options {
            paste_events: true,
            ..Options::default()
        };
        assert!(enter_sequence(features, options).contains("\x1b[?1004h"));
        assert!(leave_sequence(features, options).contains("\x1b[?1004l"));
        assert!(!enter_sequence(features, Options::default()).contains("?1004"));
    }

    /// Alt+] as tmux re-encodes it may be the head of a clipboard packet: a read that ends there
    /// waits, and the packet's body is not typed.
    #[test]
    fn a_packet_split_after_its_re_encoded_introducer_types_nothing() {
        let mut src = Reads::new(&["\x1b[93;3u", "5522;type=read:status=DONE\x1b\\"]);
        let mut pending = Vec::new();
        let (events, _) = one_round(&mut src, &mut pending, &mut |_| true);
        assert!(matches!(events[..], [Event::Clipboard(_)]), "{events:?}");
    }

    /// The terminal is asked whether its pixels are on screen when it may say so, and told to stop
    /// saying so on the way out — a mode left on speaks to whatever runs next. Behind tmux the
    /// same pair travels inside the passthrough, because bare it is eaten.
    #[test]
    fn the_terminal_is_asked_whether_it_is_on_screen() {
        let features = Features {
            visibility: true,
            ..Features::default()
        };
        let on = enter_sequence(features, Options::default());
        let off = leave_sequence(features, Options::default());
        assert!(on.contains("\x1b[?2033h"), "{on:?}");
        assert!(off.contains("\x1b[?2033l"), "{off:?}");
        assert!(
            !enter_sequence(Features::default(), Options::default()).contains("2033"),
            "a terminal nobody asked is not asked"
        );
        let tmux = enter_sequence(
            Features {
                visibility: true,
                tmux: true,
                ..Features::default()
            },
            Options::default(),
        );
        assert!(
            tmux.contains("\x1bPtmux;\x1b\x1b[?2033h\x1b\\"),
            "wrapped for the multiplexer: {tmux:?}"
        );
    }

    /// A pane fed [`Terminal::raw_input`] gets the keystrokes and not the glass's report of
    /// itself. Mode 2033 is on by default for Ghostty and kitty with no paste mode, and its report
    /// lands on a focus or a tab switch: left in, it types `ESC [ ? 999 ; 2 n` into whatever reads
    /// the pane.
    #[test]
    fn a_visibility_report_between_two_keys_leaves_only_the_keys_for_a_pane() {
        let typed = b"a\x1b[?999;2nb";
        let mut t = Terminal::headless();
        t.features.visibility = true;
        t.last_raw.borrow_mut().extend_from_slice(typed);
        assert_eq!(
            t.raw_input(),
            b"ab",
            "the report is the terminal talking about itself, not the person typing"
        );
        // A terminal that was never asked leaves the stream byte for byte as it came.
        let plain = Terminal::headless();
        plain.last_raw.borrow_mut().extend_from_slice(typed);
        assert_eq!(plain.raw_input(), typed.to_vec());
    }
}
