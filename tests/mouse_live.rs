//! Mouse support, end to end: the real binary on a pty, the SGR reports a multiplexer writes into
//! it, and what the frame and the clipboard hold afterwards.
//!
//! `tmux send-keys -M` replays the last mouse event an attached client saw, so a detached server
//! answers "no mouse target". This types the report bytes themselves - the same
//! `ESC [ < b ; x ; y M` tmux forwards - which is the whole of what a click is on the wire.

use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::io::{FromRawFd, RawFd};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Long enough that a failure to appear is the program's, short enough that a hang is not a wait.
const PATIENCE: Duration = Duration::from_secs(10);

const COLS: u16 = 100;
const ROWS: u16 = 24;

/// Button codes on the wire: the left button, the motion bit with it held, the wheel both ways.
const LEFT: u8 = 0;
const DRAG: u8 = 32;
const WHEEL_UP: u8 = 64;
const WHEEL_DOWN: u8 = 65;

/// The text the fixture holds, and the file the editor opens on it.
const FIXTURE: &str = "fixture.txt";

/// One SGR mouse report. The cell is 1-based on the wire, as the terminal writes it; `M` is a
/// press and `m` a release, which is the encoding `?1006` chose over the bytes older modes used.
fn report(button: u8, x: u16, y: u16, pressed: bool) -> String {
    format!(
        "\x1b[<{};{};{}{}",
        button,
        x,
        y,
        if pressed { 'M' } else { 'm' }
    )
}

/// A click: press and release on the same cell, which is what a terminal sends for one tap.
fn click(x: u16, y: u16) -> String {
    format!("{}{}", report(LEFT, x, y, true), report(LEFT, x, y, false))
}

/// A drag from one cell to another, motion reports in between, then the release.
fn drag(from: (u16, u16), to: (u16, u16)) -> String {
    let mut out = report(LEFT, from.0, from.1, true);
    for k in 1..=3 {
        let x = from.0 + (to.0 - from.0) * k / 3;
        let y = from.1 + (to.1 - from.1) * k / 3;
        out.push_str(&report(DRAG, x, y, true));
    }
    out.push_str(&report(LEFT, to.0, to.1, false));
    out
}

/// A folder this test owns and removes.
struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Dir {
        let dir = std::env::temp_dir().join(format!("rano_mouse_{tag}_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a temporary folder");
        Dir(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A pty of `cols`×`rows`, as the terminal half and the program half.
fn openpty(cols: u16, rows: u16) -> (File, File) {
    let mut master: libc::c_int = -1;
    let mut slave: libc::c_int = -1;
    let ws = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let ok = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &ws as *const libc::winsize as *mut libc::winsize,
        )
    };
    assert_eq!(ok, 0, "a pty");
    let master: RawFd = master;
    let slave: RawFd = slave;
    // Owned from here: a leak per test would be a descriptor nobody closes.
    unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) }
}

/// The binary on a pty of its own, and everything it has written to it.
struct Ran {
    master: File,
    child: Child,
    seen: Arc<Mutex<String>>,
}

impl Ran {
    fn new(dir: &Path) -> Ran {
        let (master, slave) = openpty(COLS, ROWS);
        let child = Command::new(env!("CARGO_BIN_EXE_rano"))
            .arg(FIXTURE)
            .current_dir(dir)
            .env("TERM", "xterm-256color")
            // OSC 52 is off by default on a terminal rano does not know; naming the one switch
            // is what lets the drag's copy be observed rather than guessed at.
            .env("RANO_TERM_FEATURES", "clipboard")
            .env("XDG_CONFIG_HOME", dir.join("config"))
            // The strip's shell, chosen rather than inherited.
            .env("SHELL", "/bin/sh")
            .env_remove("TMUX")
            .env_remove("LETIBOT_SOCKET")
            .stdin(Stdio::from(slave.try_clone().expect("a standard input")))
            .stdout(Stdio::from(slave.try_clone().expect("a standard output")))
            .stderr(Stdio::from(slave))
            .spawn()
            .expect("the binary starts");
        let seen = Arc::new(Mutex::new(String::new()));
        let mut reading = master.try_clone().expect("a reader");
        let into = Arc::clone(&seen);
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = reading.read(&mut buf) {
                if n == 0 {
                    break;
                }
                into.lock()
                    .expect("the screen")
                    .push_str(&String::from_utf8_lossy(&buf[..n]));
            }
        });
        Ran {
            master,
            child,
            seen,
        }
    }

    /// Everything written so far.
    fn whole(&self) -> String {
        self.seen.lock().expect("the screen").clone()
    }

    /// Where the screen's text is now: what a later assertion reads only the new part of.
    fn mark(&self) -> usize {
        self.seen.lock().expect("the screen").len()
    }

    /// The bytes written since `from`.
    fn since(&self, from: usize) -> String {
        let seen = self.seen.lock().expect("the screen");
        seen.get(from..).unwrap_or_default().to_string()
    }

    /// Wait until what was drawn since `from` holds `needle`.
    fn wait_for(&self, from: usize, needle: &str) -> bool {
        let deadline = Instant::now() + PATIENCE;
        while Instant::now() < deadline {
            if self.since(from).contains(needle) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    /// One report, or a whole gesture's worth, into the terminal.
    fn send(&mut self, bytes: &str) {
        self.master
            .write_all(bytes.as_bytes())
            .expect("the report reaches the pty");
        self.master.flush().expect("flushed");
    }
}

impl Drop for Ran {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// What a terminal puts on the clipboard for a piece of text, decoded back: the test encodes
/// nothing, so a wrong encoder in the program cannot satisfy its own assertion.
fn clipboard_texts(seen: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = seen;
    while let Some(at) = rest.find("\x1b]52;c;") {
        let after = &rest[at + "\x1b]52;c;".len()..];
        let Some(end) = after.find('\x07') else {
            break;
        };
        let decoded = unbase64(&after[..end]);
        out.push(String::from_utf8_lossy(&decoded).into_owned());
        rest = &after[end..];
    }
    out
}

/// The standard padded alphabet, which is what a clipboard payload is.
fn unbase64(s: &str) -> Vec<u8> {
    fn value(c: u8) -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => u32::from(c - b'A'),
            b'a'..=b'z' => u32::from(c - b'a') + 26,
            b'0'..=b'9' => u32::from(c - b'0') + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        })
    }
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0;
    for c in s.bytes() {
        let Some(v) = value(c) else { continue };
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
        }
    }
    out
}

/// The fixture: sixty rows, so the wheel has somewhere to go and the first screen does not already
/// hold the rows a scroll brings in.
fn write_fixture(dir: &Path) {
    let text: String = (0..60)
        .map(|i| format!("line{i:02} alpha beta gamma delta\n"))
        .collect();
    std::fs::write(dir.join(FIXTURE), text).expect("a file to read");
}

/// The first frame, with the file on the glass: a key sent before it is eaten by the line
/// discipline, and the mouse modes are in it.
fn started(ran: &Ran) {
    assert!(
        ran.wait_for(0, "line00"),
        "the editor drew its file: {:?}",
        ran.whole()
    );
}

#[test]
fn a_click_places_the_cursor_a_drag_copies_the_region_and_the_wheel_scrolls() {
    let dir = Dir::new("click");
    write_fixture(dir.path());
    let mut ran = Ran::new(dir.path());
    started(&ran);

    // The terminal is asked for button reports in the SGR encoding at start-up, not the older
    // byte encoding: without `?1006` a cell past 223 has no spelling, and without `?1002` a drag
    // is indistinguishable from a hover.
    let enter = ran.whole();
    for needed in ["\x1b[?1002h", "\x1b[?1006h"] {
        assert!(
            enter.contains(needed),
            "{needed:?} is not in the enter sequence"
        );
    }

    // ---- a click places the cursor at the clicked cell ----
    // The title takes row 0 and the gutter three columns, so the wire's (8, 6) is buffer row 4
    // (the fifth line) and column 4 - the status row says so.
    let from = ran.mark();
    ran.send(&click(8, 6));
    assert!(
        ran.wait_for(from, "Ln 5, Col 5"),
        "the click placed the cursor: {:?}",
        ran.since(from)
    );
    // A second click somewhere else, or a routing that ignored the column would pass on the first.
    // The wire's row 11 is the tenth line: the title is row 0 and the text starts at row 1.
    let from = ran.mark();
    ran.send(&click(15, 11));
    assert!(
        ran.wait_for(from, "Ln 10, Col 12"),
        "the second click placed it again: {:?}",
        ran.since(from)
    );

    // ---- a drag selects a region, and the release puts it on the clipboard ----
    // From the wire's (4, 2) - buffer (0, 0) - to (15, 4) - buffer (2, 11), which the region
    // takes as its exclusive end.
    let from = ran.mark();
    ran.send(&drag((4, 2), (15, 4)));
    let mut on_clipboard = Vec::new();
    let deadline = Instant::now() + PATIENCE;
    while Instant::now() < deadline {
        on_clipboard = clipboard_texts(&ran.since(from));
        if !on_clipboard.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        on_clipboard.last().map(String::as_str),
        Some("line00 alpha beta gamma delta\nline01 alpha beta gamma delta\nline02 alph\n"),
        "the drag put the marked region on the clipboard: {:?}",
        ran.since(from)
    );

    // ---- the wheel scrolls three rows a notch, and the view alone moves on the way back ----
    let from = ran.mark();
    ran.send(&click(4, 2));
    assert!(
        ran.wait_for(from, "Ln 1, Col 1"),
        "the top row is the first line: {:?}",
        ran.since(from)
    );
    let from = ran.mark();
    ran.send(&report(WHEEL_DOWN, 10, 10, true));
    assert!(
        ran.wait_for(from, "Ln 4, Col 1"),
        "one notch is three rows: {:?}",
        ran.since(from)
    );
    let from = ran.mark();
    ran.send(&report(WHEEL_DOWN, 10, 10, true));
    assert!(
        ran.wait_for(from, "Ln 7, Col 1"),
        "the second notch is three more: {:?}",
        ran.since(from)
    );
    // Back three rows from the sixth line is the third, and the cursor stays where it was: the
    // view moves under it, it does not follow the view.
    let from = ran.mark();
    ran.send(&report(WHEEL_UP, 10, 10, true));
    assert!(
        ran.wait_for(from, "line03"),
        "the way back is three rows too: {:?}",
        ran.since(from)
    );
    assert!(
        !ran.since(from).contains("Ln 4, Col 1"),
        "and it is the view that moved, not the cursor: {:?}",
        ran.since(from)
    );
}

#[test]
fn the_strip_takes_a_click_and_the_terminal_is_handed_back_whole() {
    let dir = Dir::new("strip");
    write_fixture(dir.path());
    let mut ran = Ran::new(dir.path());
    started(&ran);

    // ---- `M-0` opens the strip, a click in it takes the keyboard, and the text is left alone ----
    let from = ran.mark();
    ran.send("\x1b0");
    assert!(
        ran.wait_for(from, "Close Tab"),
        "the strip opened: {:?}",
        ran.since(from)
    );
    // The strip sits above the status row and the two key rows and is clamped to leave the text
    // some rows, so on a twenty-four row pty the twentieth row is inside it and clear of its tab
    // rule, which is the row that resizes it.
    let from = ran.mark();
    ran.send(&click(10, 20));
    ran.send("zz");
    assert!(
        ran.wait_for(from, "zz"),
        "the strip's shell echoed the keys: {:?}",
        ran.since(from)
    );
    assert!(
        !ran.since(from).contains("Ln "),
        "and the editor's cursor never moved: {:?}",
        ran.since(from)
    );

    // ---- a click in the text gives the keyboard back, and `C-x` quits from there ----
    // With the strip focused `^X` is the shell's byte, not the editor's key: the keyboard has to
    // go back first, which is the same click rule the panel obeys.
    let from = ran.mark();
    ran.send(&click(10, 5));
    assert!(
        ran.wait_for(from, "Ln 4, Col 7"),
        "the click took the keyboard back: {:?}",
        ran.since(from)
    );
    let from = ran.mark();
    ran.send("\x18");
    assert!(
        ran.wait_for(from, "\x1b[?1002l"),
        "the button report was given back: {:?}",
        ran.since(from)
    );
    assert!(
        ran.wait_for(from, "\x1b[?1006l"),
        "and so was the SGR encoding: {:?}",
        ran.since(from)
    );
    // The process's own end, not just the sequence: a `?1002l` written by a program still running
    // would leave the shell under it with the mode off and a live editor reading the keys.
    let deadline = Instant::now() + PATIENCE;
    while Instant::now() < deadline && ran.child.try_wait().expect("the child answers").is_none() {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        ran.child.try_wait().expect("the child answers").is_some(),
        "rano exited on ^X: {:?}",
        ran.since(from)
    );
}
