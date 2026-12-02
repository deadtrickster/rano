//! The binary the way a reader runs it: `rano` in a folder of its own, with a pipe where its
//! output goes and an exit status to read. Nothing here calls into the library — the usage text,
//! the refusal of a flag it does not know, the words when a file cannot be read, and what a save
//! leaves in the directory are only visible from outside the process.

use std::fs::{self, File};
use std::io::Read;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Long enough that a failure to finish is the program's, short enough that a hang is a failed
/// test rather than a stuck CI job.
const PATIENCE: Duration = Duration::from_secs(10);

/// The pty run has a whole editor to start before a key means anything.
const PTY_PATIENCE: Duration = Duration::from_secs(30);

/// A folder the test owns and removes, holding the file under test and the XDG dirs beside it.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        // No `{:?}` of an `Instant` in the name: it puts SPACES in it, and the save test hands
        // this path to the editor's own "File Name" prompt.
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let dir =
            std::env::temp_dir().join(format!("rano-cli-{tag}-{}-{stamp}", std::process::id()));
        fs::create_dir_all(dir.join("xdg")).expect("a temporary folder");
        TempDir(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    /// What `XDG_CONFIG_HOME` and `XDG_CACHE_HOME` are set to: the defaults rather than the
    /// reader's config, and the machine's `~/.cache/rano/` out of reach, because a listening
    /// `rano --server` is handed the arguments when `main` finds one.
    fn xdg(&self) -> PathBuf {
        self.0.join("xdg")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // A mode-000 file needs no permission put back first: unlinking is the DIRECTORY's
        // privilege, and this one is still writable.
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// One pipe, for a child's two output streams: one stream in one order is what an assertion
/// reads, rather than two buffers whose interleaving is a scheduling accident.
fn pipe() -> (OwnedFd, OwnedFd) {
    let mut fds = [0 as libc::c_int; 2];
    // `libc::pipe`, because std's own pipe is not a public thing to call.
    assert_eq!(
        unsafe { libc::pipe(fds.as_mut_ptr()) },
        0,
        "a pipe for the child's output"
    );
    unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
}

/// What a run did: the exit status and everything printed, both streams together.
struct Ran {
    status: ExitStatus,
    out: String,
}

impl Ran {
    /// For the failure message: the status and the whole output, since a wrong assertion here
    /// means the program said something nobody read.
    fn shown(&self) -> String {
        format!(
            "exit status {:?}\n--- what it printed ---\n{}",
            self.status, self.out
        )
    }
}

/// The child's exit status, or a failure naming the deadline with everything printed so far.
fn finish(child: &mut Child, seen: &Mutex<String>, what: &str, wait: Duration) -> ExitStatus {
    let deadline = Instant::now() + wait;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status,
            Ok(None) => {}
            Err(e) => panic!("{what}: waiting for it failed: {e}"),
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let printed = seen.lock().expect("the output").clone();
            panic!(
                "{what} did not exit within {}s; it printed:\n{printed}",
                wait.as_secs()
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Run the binary in `dir` with `args`, under a deadline. Its stdin is empty and its output is a
/// pipe: this is a TUI, so it must never be handed the terminal the tests are running on.
fn run(dir: &TempDir, args: &[&str]) -> Ran {
    let (rd, wr) = pipe();
    let wr = File::from(wr);
    let mut child = Command::new(env!("CARGO_BIN_EXE_rano"))
        .args(args)
        .current_dir(dir.path())
        // No `TERM`: nothing in this file wants a terminal, and the paths under test — the usage,
        // the argument errors, `--export` — answer without one.
        .env_remove("TERM")
        .env("XDG_CONFIG_HOME", dir.xdg())
        .env("XDG_CACHE_HOME", dir.xdg())
        .stdin(Stdio::null())
        .stdout(Stdio::from(wr.try_clone().expect("a second write end")))
        .stderr(Stdio::from(wr))
        .spawn()
        .expect("the binary starts");
    let seen = Arc::new(Mutex::new(String::new()));
    let reader = {
        let into = Arc::clone(&seen);
        let mut rd = File::from(rd);
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = rd.read(&mut buf) {
                if n == 0 {
                    break;
                }
                into.lock()
                    .expect("the output")
                    .push_str(&String::from_utf8_lossy(&buf[..n]));
            }
        })
    };
    let what = format!("rano {}", args.join(" "));
    let status = finish(&mut child, &seen, &what, PATIENCE);
    // The pipe reaches EOF once the child is gone: the parent holds no write end of its own, so
    // the reader cannot outlive it and `join` cannot hang.
    reader.join().expect("the reader ends");
    Ran {
        status,
        out: seen.lock().expect("the output").clone(),
    }
}

#[test]
fn help_exits_clean_and_prints_the_usage() {
    let dir = TempDir::new("help");
    let ran = run(&dir, &["--help"]);
    assert!(ran.status.success(), "--help exits 0: {}", ran.shown());
    assert!(
        ran.out.contains("usage: rano [options] [file...]"),
        "--help prints the usage: {}",
        ran.shown()
    );
    // The usage IS the documentation of the flags, so a row that fell out of it is a wrong
    // manual rather than a cosmetic change.
    for flag in [
        "--line",
        "--column",
        "--follow",
        "--server",
        "--export",
        "--version",
    ] {
        assert!(
            ran.out.contains(flag),
            "the usage still lists {flag}: {}",
            ran.shown()
        );
    }
    let short = run(&dir, &["-h"]);
    assert!(short.status.success(), "-h exits 0: {}", short.shown());
    assert_eq!(short.out, ran.out, "-h and --help give the same answer");
}

#[test]
fn an_unknown_flag_names_itself_and_fails() {
    let dir = TempDir::new("unknown");
    let ran = run(&dir, &["--frobnicate"]);
    assert!(
        !ran.status.success(),
        "a flag rano does not know is not accepted: {}",
        ran.shown()
    );
    assert!(
        ran.out.contains("unknown option --frobnicate"),
        "the refusal says WHICH flag: {}",
        ran.shown()
    );
    // The usage comes with the refusal: whoever typed a flag that does not exist is exactly who
    // needs to see the ones that do.
    assert!(
        ran.out.contains("usage: rano"),
        "the refusal carries the usage: {}",
        ran.shown()
    );
}

#[test]
fn an_unreadable_file_is_said_and_fails() {
    // Root ignores the permission bits this test is built on, so nothing is unreadable here.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("running as root: mode 000 does not refuse root, so this test is skipped");
        return;
    }
    let dir = TempDir::new("unreadable");
    let file = dir.path().join("secret.txt");
    fs::write(&file, "hunter2\n").expect("a file to make unreadable");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).expect("mode 000");
    // `--export` is the path that reads a file without a terminal, so the refusal is a message on
    // stderr and an exit status rather than a flash row on a screen nobody is looking at. (The
    // interactive path cannot be asserted from a pipe: it opens an empty buffer and waits.)
    let ran = run(&dir, &["--export", "text", "secret.txt"]);
    assert!(
        !ran.status.success(),
        "an unreadable file is not a successful run: {}",
        ran.shown()
    );
    assert!(
        ran.out.contains("cannot read") && ran.out.contains("secret.txt"),
        "the message names the file it could not read: {}",
        ran.shown()
    );
}

/// The editor on a pty of its own and everything it has drawn, which is the shape
/// `tests/panel.rs` uses. A save has to be ASKED FOR, and asking needs a terminal: `C-o` and
/// `RET` are the only way the binary reaches `atomic_write::write_atomic`.
struct OnPty {
    master: File,
    child: Child,
    seen: Arc<Mutex<String>>,
}

impl OnPty {
    /// `rano <file>` in `dir`, at 100x30, on a pty. `None` when this machine gives no pty.
    fn new(dir: &TempDir, file: &str) -> Option<OnPty> {
        let mut master: libc::c_int = -1;
        let mut slave: libc::c_int = -1;
        let ws = libc::winsize {
            ws_row: 30,
            ws_col: 100,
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
        if ok != 0 {
            return None;
        }
        let master = File::from(unsafe { OwnedFd::from_raw_fd(master) });
        let slave = File::from(unsafe { OwnedFd::from_raw_fd(slave) });
        let child = Command::new(env!("CARGO_BIN_EXE_rano"))
            .arg(file)
            .current_dir(dir.path())
            // A real terminal type, because the terminal layer is what is being driven. The
            // child still gets no terminal of the reader's: all three of its stdio fds are this
            // pty, which the test holds the other end of.
            .env("TERM", "xterm-256color")
            .env_remove("TMUX")
            .env("XDG_CONFIG_HOME", dir.xdg())
            .env("XDG_CACHE_HOME", dir.xdg())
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
        Some(OnPty {
            master,
            child,
            seen,
        })
    }

    /// Keys into the terminal, one write per chord, as the terminal delivers them.
    fn send(&mut self, keys: &[u8]) {
        std::io::Write::write_all(&mut self.master, keys).expect("keys to the terminal");
    }

    /// Everything drawn so far, escape sequences and all: for the failure message.
    fn screen(&self) -> String {
        self.seen.lock().expect("the screen").clone()
    }

    /// Wait until `needle` has been drawn.
    fn wait_for(&self, needle: &str) -> bool {
        let deadline = Instant::now() + PTY_PATIENCE;
        while Instant::now() < deadline {
            if self.screen().contains(needle) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.screen().contains(needle)
    }

    /// `C-x`, and the exit status — with the same deadline, so a quit that never happens is a
    /// failed test and not an orphan.
    fn quit(mut self) -> ExitStatus {
        self.send(b"\x18");
        finish(&mut self.child, &self.seen, "rano C-x", PTY_PATIENCE)
    }
}

impl Drop for OnPty {
    fn drop(&mut self) {
        // A panic in the middle of the keys must not leave an editor holding a pty. If the
        // child is already reaped, both calls just fail.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn a_save_replaces_the_file_and_leaves_no_litter() {
    let dir = TempDir::new("save");
    let file = dir.path().join("note.txt");
    fs::write(&file, "base\n").expect("a file to save over");
    let Some(mut ran) = OnPty::new(&dir, "note.txt") else {
        eprintln!("no pty on this machine: the save test is skipped");
        return;
    };
    // The file's OWN TEXT on the glass before any key: the loader is async, and typing on the
    // status row alone lands while the buffer is still empty (the flake `tests/sighup_save.rs`
    // was written around).
    assert!(
        ran.wait_for("base"),
        "the editor drew its file: {}",
        ran.screen()
    );
    ran.send(b"\x05"); // C-e, end of line
    ran.send(b" SAVED");
    assert!(
        ran.wait_for("SAVED"),
        "the typing is on the glass: {}",
        ran.screen()
    );
    // `C-o` is write-out, and its prompt arrives with the buffer's own name already in it, so
    // RET is the save: prompt -> `do_write` -> `save_to` -> `write_file` -> `write_atomic`.
    ran.send(b"\x0f");
    assert!(
        ran.wait_for("File Name"),
        "C-o asked for the file name: {}",
        ran.screen()
    );
    ran.send(b"\r");
    assert!(
        ran.wait_for("Wrote"),
        "the save said what it wrote: {}",
        ran.screen()
    );
    // The buffer is no longer modified, so the quit has nothing to ask about.
    let status = ran.quit();
    assert!(
        status.success(),
        "an unmodified buffer quits without asking: {status:?}"
    );
    assert_eq!(
        fs::read_to_string(&file).expect("the file is still there"),
        "base SAVED\n",
        "the file holds the text that was typed"
    );
    // The point of the atomic write: the temp file is RENAMED over the target, so nothing is
    // left beside it — no `.<name>.<pid>.rano-tmp`, no `note.txt~`, no `note.txt.save`.
    let mut left: Vec<String> = fs::read_dir(dir.path())
        .expect("the folder is still readable")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n != "xdg")
        .collect();
    left.sort();
    assert_eq!(
        left,
        vec!["note.txt".to_string()],
        "nothing but the file itself is left in the folder"
    );
}
