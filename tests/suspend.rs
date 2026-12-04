//! `^Z` on the real binary in a real pty: the terminal is handed back whole, the process really
//! stops, and `SIGCONT` puts the alternate screen and every row back.
//!
//! Nothing here is simulated: the stop is read out of the parent's own `waitpid`, the teardown
//! is the bytes the pty received, and the pty's own termios say whether raw mode was given back.

use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Long enough that a failure to appear is the program's, short enough that a hang is not a wait.
const PATIENCE: Duration = Duration::from_secs(10);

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

/// The child, continued and reaped on every way out: a process left stopped outlives the test,
/// and the gate cannot see one.
///
/// It also owns the waiting, because `waitpid` reaps what it reports as dead. Once that has
/// happened the pid is no longer ours to signal - anything may hold it by then - so `drop` must
/// not reach for it again. Hence `reaped`.
struct Ran {
    child: Child,
    reaped: bool,
}

impl Ran {
    /// The child's state, and the bookkeeping that goes with it: a `Gone` here is a reap.
    fn life(&mut self) -> Life {
        let life = wait_nowait(self.child.id() as i32);
        if matches!(life, Life::Gone(_)) {
            self.reaped = true;
        }
        life
    }
}

impl Drop for Ran {
    fn drop(&mut self) {
        if self.reaped {
            // Already waited for. Signalling the stored pid would be a guess about who owns it
            // now, so this is deliberately nothing.
            return;
        }
        unsafe { libc::kill(self.child.id() as i32, libc::SIGCONT) };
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

/// What the kernel reports to the parent about its own child: the stop, the continue and the
/// death, on every unix. `/proc/<pid>/stat` says the same on Linux and is not there at all
/// anywhere else - this box, where the gate runs, has none, and a `/proc`-only reader calls a
/// live process gone, which is the failure this test had. std's `Child::try_wait` is no help
/// either: measured here, it reports `Ok(None)` while `ps` says the child is `T`, so the stop is
/// only in the raw status.
///
/// The `Continued` case is what makes the resume check mean something: a child stopped earlier,
/// whose stop report has already been read, answers `Alive` as readily as one that is running.
enum Life {
    /// Stopped, by which signal.
    Stopped(i32),
    /// The report that it was continued: running again, on the kernel's own word.
    Continued,
    /// Alive, nothing new to report. A child stopped earlier and already reported sits here too,
    /// which is why the checks below wait for a report and not for this.
    Alive,
    /// Dead, and how. This call reaps it, so nothing else gets to wait for it.
    Gone(String),
}

/// One non-blocking `waitpid` for `pid`. Reaps, if there is anything to reap - which is why the
/// only caller is `Ran::life`, and why `Ran` remembers when it happened.
fn wait_nowait(pid: i32) -> Life {
    let flags = libc::WNOHANG | libc::WUNTRACED | libc::WCONTINUED;
    let mut status: i32 = 0;
    let r = unsafe { libc::waitpid(pid, &mut status, flags) };
    if r == 0 {
        return Life::Alive;
    }
    if r < 0 {
        return Life::Gone(format!("waitpid: {}", std::io::Error::last_os_error()));
    }
    // Decoded by hand: the `WIF*` family are C macros, not in `libc`, and the two encodings
    // differ. A low byte of `0x7f` is a stop or a continue, told apart by the signal in the next
    // byte - BSD puts `SIGCONT` there for a continue, where Linux has a status of its own
    // (`0xffff`).
    let low = status & 0xff;
    let sig = (status >> 8) & 0x7f;
    if status == 0xffff {
        Life::Continued
    } else if low == 0x7f {
        if sig == libc::SIGCONT {
            Life::Continued
        } else {
            Life::Stopped(sig)
        }
    } else if low != 0 {
        Life::Gone(format!("killed by signal {low}"))
    } else {
        Life::Gone(format!("exited with {}", status >> 8))
    }
}

/// Poll until the kernel reports the stop, and say which signal it was. Polled because a stop is
/// a transition and nobody is told about it. The report is read once, so this takes it and no
/// later check can ask for the same one.
fn wait_stopped(ran: &mut Ran) -> Option<i32> {
    let deadline = Instant::now() + PATIENCE;
    loop {
        match ran.life() {
            Life::Stopped(sig) => return Some(sig),
            Life::Gone(why) => panic!("rano is not stopped, it is dead: {why}"),
            Life::Alive | Life::Continued => {}
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Poll until the kernel reports the continue. A child that was never stopped has no continue
/// report to give, so this also says the stop was real.
fn wait_continued(ran: &mut Ran) -> bool {
    let deadline = Instant::now() + PATIENCE;
    loop {
        match ran.life() {
            Life::Continued => return true,
            Life::Gone(why) => panic!("rano died on the way back: {why}"),
            Life::Stopped(_) | Life::Alive => {}
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Wait until what was drawn since `from` holds `needle`, and hand back what was drawn either way.
fn wait_for(seen: &Arc<Mutex<String>>, from: usize, needle: &str) -> String {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let since = seen
            .lock()
            .expect("the screen")
            .get(from..)
            .unwrap_or_default()
            .to_string();
        if since.contains(needle) || Instant::now() >= deadline {
            return since;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn ctrl_z_hands_the_terminal_back_stops_and_comes_back() {
    let Some((master, slave)) = openpty() else {
        eprintln!("no pty here: the suspend test is skipped");
        return;
    };
    let dir = Dir(std::env::temp_dir().join(format!("rano_suspend_{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).expect("a temporary folder");
    let file = dir.0.join("note.txt");
    std::fs::write(&file, "base\n").expect("a file to read");

    // rano gets a process group of its own, as a shell gives a foreground job. This box's job
    // tree is an ORPHANED group (no member's parent sits in another group of the same session),
    // and the kernel discards SIGTSTP for an orphaned group rather than stopping it.
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rano"));
    cmd.arg(&file)
        .current_dir(&dir.0)
        .env("TERM", "xterm-256color")
        .env_remove("TMUX")
        .stdin(unsafe { Stdio::from_raw_fd(libc::dup(slave)) })
        .stdout(unsafe { Stdio::from_raw_fd(libc::dup(slave)) })
        .stderr(unsafe { Stdio::from_raw_fd(libc::dup(slave)) });
    unsafe {
        cmd.pre_exec(|| {
            libc::setpgid(0, 0);
            Ok(())
        });
    }
    let child = cmd.spawn().expect("the binary starts");
    let pid = child.id() as i32;
    let mut ran = Ran {
        child,
        reaped: false,
    };
    unsafe { libc::close(slave) };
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
    // The whole first frame before the key, with the file's text in it: typing on the enter
    // sequence races the line discipline, and an empty buffer draws no text.
    let first = wait_for(&seen, 0, "base");
    assert!(
        first.contains("base"),
        "the first frame is drawn: {first:?}"
    );
    let mark = seen.lock().expect("the screen").len();

    let mut typing = &master;
    typing.write_all(b"\x1a").expect("^Z to the pty");
    typing.flush().expect("flushed");

    // The teardown first, as the bytes the terminal received: no `?1049l` says the key never
    // reached the suspend, which is a different failure from one that never stops. Not `?1049l`
    // alone either - mouse and paste left on are what a shell underneath inherits from a
    // stopped editor.
    let handed_back = wait_for(&seen, mark, "\x1b[?1049l");
    assert!(
        handed_back.contains("\x1b[?1049l"),
        "^Z never handed the terminal back: {:?}",
        seen.lock().expect("the screen")
    );
    // Stopped - and by ^Z's own signal, not just any stop. The state is polled because the stop
    // is a transition, not an event we are told.
    let at_stop = wait_stopped(&mut ran);
    assert_eq!(
        at_stop,
        Some(libc::SIGTSTP),
        "the terminal went back but the process did not stop: {:?}",
        seen.lock().expect("the screen")
    );
    for needed in ["\x1b[?1006l", "\x1b[?1002l", "\x1b[?2004l", "\x1b[?25h"] {
        assert!(
            handed_back.contains(needed),
            "{needed:?} is not in what the suspend wrote: {handed_back:?}"
        );
    }
    // The other half of handing it back: cooked mode, so the shell's readline works at all.
    let mut tio: libc::termios = unsafe { std::mem::zeroed() };
    assert_eq!(
        unsafe { libc::tcgetattr(master.as_raw_fd(), &mut tio) },
        0,
        "the pty answers for its own mode"
    );
    assert_eq!(
        tio.c_lflag & (libc::ICANON | libc::ECHO),
        libc::ICANON | libc::ECHO,
        "the pty is cooked again while rano is stopped, so a shell's readline works"
    );

    // `fg`: the process runs again, on the alternate screen, with a frame laid out afresh.
    let resumed_at = seen.lock().expect("the screen").len();
    unsafe { libc::kill(pid, libc::SIGCONT) };
    assert!(
        wait_continued(&mut ran),
        "no continue report after SIGCONT: {:?}",
        seen.lock().expect("the screen")
    );
    let back = wait_for(&seen, resumed_at, "\x1b[2J");
    assert!(
        back.contains("\x1b[?1049h"),
        "the alternate screen is entered again: {back:?}"
    );
    assert!(
        back.contains("\x1b[2J"),
        "the first frame after a resume is a full repaint: {back:?}"
    );
    assert!(
        back.contains("base"),
        "and that frame holds the file's text: {back:?}"
    );

    // A suspend is not a save: the round trip left the file alone.
    assert_eq!(
        std::fs::read_to_string(&file).expect("the file is still there"),
        "base\n",
        "a suspend is not a save"
    );
    drop(ran);
}
