//! Mode 2033 through tmux, as bytes: a private tmux server with a recorded client, and a pane
//! that writes a probe to its tty and dumps whatever it is handed back.
//!
//! The recording is the CLIENT stream — everything tmux puts on the terminal — and the pane's own
//! bytes are NOT in it: tmux parses what a pane writes and redraws the screen, so a control
//! sequence a pane sends appears here only if tmux itself puts it there. That is what makes these
//! three cases a measurement and not an echo, and it is why every pane also writes some printable
//! bytes: a marker that does arrive is the proof that a sequence which does not was stopped, not
//! never sent.
//!
//! tmux knows nothing of 2033 (measured on 3.6, and grep its source for the number: no hit), so
//! this file is the evidence for what does cross it. Skipped when tmux or `script` is missing.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Printable bytes the pane writes before its probe. They reach the terminal in every case, so
/// their presence in the recording is the control that says the pane ran and its output crossed.
const MARKER: &[u8] = b"PANNERAN";

fn have(prog: &str, arg: &str) -> bool {
    Command::new(prog)
        .arg(arg)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// tmux confined to this test's own server: a private socket, `TMUX_TMPDIR` at the test's
/// directory and the inherited `TMUX` stripped, so no call here can reach a server that is not
/// the test's.
fn tmux_in(dir: &Path, sock: &str, args: &[&str]) -> std::process::Output {
    Command::new("tmux")
        .args(["-L", sock])
        .args(args)
        .env_remove("TMUX")
        .env("TMUX_TMPDIR", dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("tmux")
}

/// Poll until `ok()` or the deadline; true when it answered.
fn until(deadline: Duration, mut ok: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    loop {
        if ok() {
            return true;
        }
        if start.elapsed() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::File::open(path)
        .and_then(|mut f| {
            let mut b = Vec::new();
            f.read_to_end(&mut b)?;
            Ok(b)
        })
        .unwrap_or_default()
}

/// `hay`'s non-overlapping occurrences of `needle`.
fn count(hay: &[u8], needle: &[u8]) -> usize {
    if needle.is_empty() || hay.len() < needle.len() {
        return 0;
    }
    hay.windows(needle.len()).filter(|w| *w == needle).count()
}

/// Whether `needle` is anywhere in `hay` — `Vec<u8>::contains` asks for one byte, so the
/// substring question needs its own word.
fn has(hay: &[u8], needle: &[u8]) -> bool {
    count(hay, needle) > 0
}

/// One run: a private server with `conf`, one pane that writes [`MARKER`] and then `probe` to its
/// tty and dumps everything it receives into `recv`, and the client's stream recorded to `raw`.
///
/// Returns the recorded client stream and what the pane received.
fn run(dir: &Path, sock: &str, conf: &str, probe: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let conf_path = dir.join(format!("{sock}.conf"));
    std::fs::write(&conf_path, conf).expect("a conf");
    let probe_path = dir.join(format!("{sock}.probe"));
    let recv = dir.join(format!("{sock}.recv"));
    let raw = dir.join(format!("{sock}.raw"));
    let _ = std::fs::remove_file(&recv);
    let _ = std::fs::remove_file(&raw);
    // The pane sends the library's own bytes, so the wrapper this test checks is the one
    // `Terminal::enter` writes.
    std::fs::write(&probe_path, probe).expect("a probe");
    // `min 0 time 20`: a read returns as soon as anything arrives, or after two seconds with
    // nothing, so the pane is listening long after this test has written its report.
    let pane = format!(
        "stty raw -echo min 0 time 20; printf {} > /dev/tty; cat {} > /dev/tty; i=0; \
         while [ $i -lt 60 ]; do dd if=/dev/tty bs=64 count=1 2>/dev/null >> {}; i=$((i+1)); done",
        std::str::from_utf8(MARKER).expect("ascii"),
        probe_path.display(),
        recv.display()
    );
    // The terminfo recipe from `tests/tmux_images.rs`: tmux checks `TERM` against terminfo when
    // it starts, and the gate reded for hours once on "missing or unsuitable terminal". The test
    // carries its own entry under the name the recipe uses.
    let terminfo = dir.join(format!("{sock}.terminfo"));
    let src = dir.join(format!("{sock}.termcap"));
    let _ = std::fs::write(
        &src,
        String::from_utf8_lossy(
            &Command::new("sh")
                .arg("-c")
                .arg("infocmp -x tmux-direct 2>/dev/null || infocmp -x xterm-direct 2>/dev/null || infocmp -x xterm-256color")
                .output()
                .expect("infocmp")
                .stdout,
        )
        .into_owned(),
    );
    let src_text = std::fs::read_to_string(&src).unwrap_or_default();
    let _ = std::fs::write(
        &src,
        src_text
            .replace("tmux-direct", "xterm-ghostty")
            .replace("xterm-direct", "xterm-ghostty")
            .replace("xterm-256color", "xterm-ghostty"),
    );
    let _ = Command::new("tic")
        .args(["-x", "-o"])
        .arg(&terminfo)
        .arg(&src)
        .status();
    let inner = format!(
        "stty rows 30 cols 100; tmux -L {sock} -f {} new-session -s x '{pane}'",
        conf_path.display()
    );
    let mut child = Command::new("script")
        .args(["-qfc", &inner, raw.to_str().expect("a path")])
        .env_remove("TMUX")
        .env("TMUX_TMPDIR", dir)
        .env("TERMINFO", terminfo.display().to_string())
        .env("TERM", "xterm-ghostty")
        // The recording is what the terminal SEES; stdin is what the terminal ANSWERS with.
        // Both are this test's, and nothing else's.
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("script");
    let up = until(Duration::from_secs(60), || {
        tmux_in(dir, sock, &["list-sessions"]).status.success()
    });
    if !up {
        let why = String::from_utf8_lossy(&tmux_in(dir, sock, &["list-sessions"]).stderr)
            .trim()
            .to_string();
        let _ = child.kill();
        let _ = child.wait();
        panic!("the private tmux server never came up: {why}");
    }
    // Give the pane a beat to write its probe, then answer as a terminal that speaks the mode:
    // `potentially visible`. tmux has no idea what it is carrying.
    std::thread::sleep(Duration::from_millis(700));
    if let Some(mut to) = child.stdin.take() {
        let _ = to.write_all(b"\x1b[?999;1n");
        let _ = to.flush();
    }
    // Wait for the report to land, or for the window to pass. Whether it arrived is the caller's
    // question: the off case has no delivery to expect and still wants the recording.
    let _reached_the_pane = until(Duration::from_secs(30), || {
        has(&read(&recv), b"\x1b[?999;1n")
    });
    let _ = tmux_in(dir, sock, &["kill-server"]);
    let ended = until(Duration::from_secs(5), || {
        child.try_wait().map(|s| s.is_some()).unwrap_or(true)
    });
    if !ended {
        let _ = child.kill();
    }
    let _ = child.wait();
    (read(&raw), read(&recv))
}

fn dir_for(sock: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rano-vis2033-{sock}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a temp dir");
    dir
}

/// Whether the pane ran and tmux drew what it wrote. Every case asserts this before it asserts
/// that a sequence is missing, so a missing sequence means STOPPED and never "never sent".
fn assert_the_pane_was_drawn(recorded: &[u8]) {
    assert!(
        has(recorded, MARKER),
        "the pane's printable bytes never reached the terminal, so the recording proves nothing \
         about the sequences: {} bytes",
        recorded.len()
    );
}

/// The enable reaches the terminal — and it arrives UNWRAPPED: tmux takes the DCS off rather
/// than passing it on, so the terminal is handed a sequence it parses instead of a tmux wrapper
/// it has never heard of. The terminal's report then reaches the pane and decodes as one event.
#[test]
fn tmux_carries_the_visibility_enable_and_the_report_back() {
    if !have("tmux", "-V") || !have("script", "--version") {
        eprintln!("skipped: tmux or script is not installed");
        return;
    }
    let sock = "rano-v-on".to_string();
    let dir = dir_for(&sock);
    let (recorded, got) = run(
        &dir,
        &sock,
        "set -g allow-passthrough on\n",
        &rano::term::visibility::enable(true),
    );
    assert_the_pane_was_drawn(&recorded);
    assert_eq!(
        count(&recorded, b"\x1bPtmux;"),
        0,
        "the wrapper is tmux's, not the terminal's: {} copies of it survived to the terminal \
         wire, and a terminal that speaks no tmux DCS would have to parse them",
        count(&recorded, b"\x1bPtmux;")
    );
    assert_eq!(
        count(&recorded, b"\x1b[?2033h"),
        1,
        "tmux forwarded the enable exactly once — the pane's own write is not echoed to its \
         client, so anything but one is tmux putting it there twice or not at all ({} in {} \
         recorded bytes)",
        count(&recorded, b"\x1b[?2033h"),
        recorded.len()
    );
    assert!(
        has(&got, b"\x1b[?999;1n"),
        "the report never reached the pane; the pane read: {got:?}"
    );
    // And it is the event, not typed digits.
    let events: Vec<_> = rano::term::decode(&got)
        .into_iter()
        .filter(|e| matches!(e, rano::term::Event::Visibility { .. }))
        .collect();
    assert_eq!(
        events,
        vec![rano::term::Event::Visibility { visible: true }],
        "the pane's read, decoded: {:?}",
        rano::term::decode(&got)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same wrapped bytes with `allow-passthrough off` — the default — and the enable stops at
/// tmux: the marker still arrives, the sequence does not. This is the control for the case above,
/// and it says the copy that got through there was tmux forwarding and not an artefact of the
/// recording. It is also why `Features::visibility` requires the passthrough: behind an off one
/// there is nothing to switch on, and the host keeps the rule it had.
#[test]
fn tmux_eats_the_visibility_enable_when_it_forwards_nothing() {
    if !have("tmux", "-V") || !have("script", "--version") {
        eprintln!("skipped: tmux or script is not installed");
        return;
    }
    let sock = "rano-v-off".to_string();
    let dir = dir_for(&sock);
    let (recorded, _got) = run(
        &dir,
        &sock,
        "set -g allow-passthrough off\n",
        &rano::term::visibility::enable(true),
    );
    assert_the_pane_was_drawn(&recorded);
    assert_eq!(
        count(&recorded, b"\x1b[?2033h"),
        0,
        "with the passthrough off nothing reaches the terminal, and {} copy(ies) of the enable \
         did anyway",
        count(&recorded, b"\x1b[?2033h")
    );
    assert_eq!(
        count(&recorded, b"\x1bPtmux;"),
        0,
        "and neither does the wrapper: tmux swallows the whole DCS, it does not relay it"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The plain enable, with the passthrough ON: nothing crosses. So the DCS wrapper is what does the
/// work — `enable(in_tmux)` is not decoration over a sequence tmux would forward anyway, and a
/// host that wrote `CSI ? 2033 h` into a pane would sit there never answered, on a terminal that
/// speaks the mode perfectly well.
#[test]
fn a_plain_enable_never_crosses_a_tmux() {
    if !have("tmux", "-V") || !have("script", "--version") {
        eprintln!("skipped: tmux or script is not installed");
        return;
    }
    let sock = "rano-v-plain".to_string();
    let dir = dir_for(&sock);
    let (recorded, _got) = run(
        &dir,
        &sock,
        "set -g allow-passthrough on\n",
        &rano::term::visibility::enable(false),
    );
    assert_the_pane_was_drawn(&recorded);
    assert_eq!(
        count(&recorded, b"\x1b[?2033h"),
        0,
        "tmux knows no mode 2033 and forwards a plain one not at all — that is the whole reason \
         `enable` wraps itself behind tmux ({} copy(ies) got through)",
        count(&recorded, b"\x1b[?2033h")
    );
    let _ = std::fs::remove_dir_all(&dir);
}
