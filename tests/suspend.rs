//! `^Z` on the real binary in a real pty: the terminal is handed back whole, the process really
//! stops, and `SIGCONT` puts the alternate screen and every row back.
//!
//! Nothing here is simulated: the stop is read out of `/proc`, the teardown is the bytes the pty
//! received, and the pty's own termios say whether raw mode was given back.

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
struct Ran {
    child: Child,
}

impl Drop for Ran {
    fn drop(&mut self) {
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

/// `/proc`'s state letter: `T` stopped, `R`/`S` running, `None` once the process is gone.
fn state(pid: i32) -> Option<char> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The comm field is parenthesised and may hold anything, so the state is what follows the
    // LAST `)`, whatever the program is called.
    let (_, rest) = stat.rsplit_once(')')?;
    rest.trim_start().chars().next()
}

/// Wait for any of `want`, or say what the state was at the deadline. Polled, never slept once.
fn wait_state(pid: i32, want: &[char]) -> Option<char> {
    let deadline = Instant::now() + PATIENCE;
    let mut last = state(pid);
    while Instant::now() < deadline {
        last = state(pid);
        if last.is_some_and(|c| want.contains(&c)) {
            return last;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    last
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
    let ran = Ran { child };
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
    // Stopped, and the state is polled because the stop is a transition, not an event we are told.
    let at_stop = wait_state(pid, &['T', 't']);
    assert_eq!(
        at_stop,
        Some('T'),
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
        "the pty is still raw while rano is stopped"
    );

    // `fg`: the process runs again, on the alternate screen, with a frame laid out afresh.
    let resumed_at = seen.lock().expect("the screen").len();
    unsafe { libc::kill(pid, libc::SIGCONT) };
    let after = wait_state(pid, &['R', 'S', 'D']);
    assert!(
        matches!(after, Some('R') | Some('S') | Some('D')),
        "rano is running again after SIGCONT, not {after:?}"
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
