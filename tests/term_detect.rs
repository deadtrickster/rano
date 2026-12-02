//! The graphics query on a terminal no environment variable names: `rano` asks the terminal, and
//! the answer only counts if it was readable.
//!
//! The answer arrives on stdin with no newline in it, so a tty still in canonical mode never
//! reports it readable and the whole exchange is lost - silently, because this query is the last
//! rung of the detection ladder and `None` from it just means no pictures. So the assertion is
//! the tty's own mode WHILE the question is outstanding: raw before the ask, or the answer can
//! never be read. The leak afterwards is unwitnessable from outside - `decode_prefix` swallows an
//! APC reply whole, so a reply nobody read is neither typed into the buffer nor drawn.

use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Long enough that a failure to appear is the program's, short enough that a hang is not a wait.
const PATIENCE: Duration = Duration::from_secs(10);

/// The question, as `src/term/proto.rs` writes it: transfer only, under id 107.
const QUERY: &[u8] = b"\x1b_Gi=107,";

/// The answer a kitty terminal gives, as `kitty_answered` reads it.
const ANSWER: &[u8] = b"\x1b_Gi=107;OK\x1b\\";

/// The pty pair, libc's `openpty` as the editor's own terminal uses it.
fn openpty() -> Option<(RawFd, RawFd)> {
    let mut master = 0;
    let mut slave = 0;
    let mut ws = libc::winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // Linux's openpty takes `*const winsize` and macOS's `*mut`; the allow is the portable form.
    #[allow(clippy::unnecessary_mut_passed)]
    let ok = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut ws,
        )
    };
    (ok == 0).then_some((master, slave))
}

/// The child, killed and reaped on every way out.
struct Ran {
    child: Child,
}

impl Drop for Ran {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A folder this test owns and removes.
struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Wait until what was drawn since `from` holds `needle`.
fn wait_for(seen: &Arc<Mutex<String>>, from: usize, needle: &str) -> bool {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let held = seen
            .lock()
            .expect("the screen")
            .get(from..)
            .unwrap_or_default()
            .to_string();
        if held.contains(needle) || Instant::now() >= deadline {
            return held.contains(needle);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn the_tty_is_raw_before_the_graphics_query_is_asked() {
    let Some((master, slave)) = openpty() else {
        eprintln!("no pty here: the detection test is skipped");
        return;
    };
    let dir = Dir(std::env::temp_dir().join(format!("rano_detect_{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).expect("a temporary folder");
    let file = dir.0.join("note.txt");
    std::fs::write(&file, "base\n").expect("a file to read");

    // A terminal the ladder cannot name: no `TERM_PROGRAM`, no `KITTY_WINDOW_ID`, no multiplexer
    // and no override, so the only way to learn it speaks pictures is to ask it.
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rano"));
    cmd.arg(&file)
        .current_dir(&dir.0)
        .env("TERM", "xterm-256color")
        .env_remove("TERM_PROGRAM")
        .env_remove("KITTY_WINDOW_ID")
        .env_remove("TMUX")
        .env_remove("RANO_TERM_FEATURES")
        .env_remove("LETIBOT_TERM_FEATURES")
        .stdin(unsafe { Stdio::from_raw_fd(libc::dup(slave)) })
        .stdout(unsafe { Stdio::from_raw_fd(libc::dup(slave)) })
        .stderr(unsafe { Stdio::from_raw_fd(libc::dup(slave)) });
    let child = cmd.spawn().expect("the binary starts");
    let ran = Ran { child };
    // The parent keeps the slave this time: that half of the pair is how the tty's mode is read
    // while the child is inside the query, and the settings belong to the pair, not to one end.
    let probe = unsafe { File::from_raw_fd(slave) };
    let master = unsafe { File::from_raw_fd(master) };

    let seen = Arc::new(Mutex::new(String::new()));
    {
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
    }
    // Seeing the question proves the mode-setting call that must precede it has already run, so
    // what is read here is the mode the answer will arrive in. The child is inside the query's
    // own deadline, which is why the answer is written only after the reading.
    let asked = String::from_utf8_lossy(QUERY).to_string();
    assert!(
        wait_for(&seen, 0, &asked),
        "rano never asked whether the terminal speaks pictures: {:?}",
        seen.lock().expect("the screen")
    );
    let mut tio: libc::termios = unsafe { std::mem::zeroed() };
    assert_eq!(
        unsafe { libc::tcgetattr(probe.as_raw_fd(), &mut tio) },
        0,
        "the pty answers for its own mode"
    );
    assert_eq!(
        tio.c_lflag & (libc::ICANON | libc::ECHO | libc::ISIG),
        0,
        "the tty is still canonical while rano waits for the answer, and a canonical tty never \
         reports a reply with no newline in it readable"
    );
    assert_eq!(
        tio.c_cc[libc::VMIN],
        0,
        "and the read is the poll-then-read one, not a blocking byte count"
    );

    let mut answering = &master;
    answering.write_all(ANSWER).expect("the answer to the pty");
    answering.flush().expect("flushed");

    // The editor carries on: the file is on the glass and a keystroke lands in it. That is the
    // half the mode cannot prove - the reply was consumed, so nothing is waiting to be decoded.
    let mark = seen.lock().expect("the screen").len();
    assert!(
        wait_for(&seen, mark, "base"),
        "the first frame is drawn: {:?}",
        seen.lock().expect("the screen")
    );
    let typed = seen.lock().expect("the screen").len();
    answering.write_all(b"X").expect("a key to the pty");
    answering.flush().expect("flushed");
    assert!(
        wait_for(&seen, typed, "Xbase"),
        "the keystroke landed in the file: {:?}",
        seen.lock().expect("the screen")
    );
    assert_eq!(
        std::fs::read_to_string(&file).expect("the file is still there"),
        "base\n",
        "a query and its answer do not touch the file"
    );
    drop(ran);
}
