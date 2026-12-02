//! `-` as the file argument is the pipe, not a file named `-`.

use std::io::Write;
use std::process::{Command, Stdio};

/// `rano --export html -` reads the pipe and writes it out. The export is the `-` path that can
/// be run at all from a test: it needs no terminal, while the editor's own opens a raw tty and
/// waits there. Before `-` meant stdin this failed on a file called `-` that does not exist.
#[test]
fn dash_reads_stdin() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_rano"))
        .args(["--export", "html", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("rano");
    {
        let mut pipe = child.stdin.take().expect("a stdin to write to");
        pipe.write_all(b"one\ntwo\nthree\n")
            .expect("write the pipe");
    }
    let out = child.wait_with_output().expect("rano finished");
    assert!(
        out.status.success(),
        "status {:?}, stderr {:?}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let html = String::from_utf8_lossy(&out.stdout).to_string();
    for want in ["one", "two", "three"] {
        assert!(html.contains(want), "{want:?} is missing from {html}");
    }
    // The export names what it read, and the name is the pipe rather than a file called `-`.
    assert!(html.contains("stdin"), "where it read from: {html}");
}
