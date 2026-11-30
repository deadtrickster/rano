//! Execute (^T) and filter (M-|, F6): run external commands and splice their
//! output back as undoable edits, on top of exec::ExecJob.

use crate::buffer::Pos;
use crate::editor::{ActionKind, Editor, normalize, plural};
use crate::exec;
use crate::prompt::{Prompt, PromptKind};
use std::io::Write as _;
use std::process::{Command, Stdio};

impl Editor {
    // ---------- exec ----------

    pub(crate) fn start_exec(&mut self) {
        self.prompt = Some(Prompt {
            kind: PromptKind::Exec,
            text: String::new(),
            cursor: 0,
        });
    }

    pub(crate) fn do_exec(&mut self, cmd: &str) {
        if cmd.trim().is_empty() {
            return;
        }
        // A job already in the slot is not overwritten: that orphaned the first child, still
        // writing into a pipe nobody read. One that has already finished is collected first,
        // so what it printed lands as the edit it would have been.
        if self.bs().exec_job.is_some() {
            self.exec_poll();
        }
        let replaced = self.bs_mut().exec_job.take();
        match exec::spawn_job(cmd, self.bs().cursor.row + 1) {
            Ok(job) => {
                match replaced {
                    // Dropping it is what stops it: `ExecJob::drop` kills the group.
                    Some(old) => {
                        let stopped = old.cmd.clone();
                        drop(old);
                        self.flash(&format!("Running: {cmd} — stopped {stopped}"));
                    }
                    None => self.flash(&format!("Running: {}", cmd)),
                }
                self.bs_mut().exec_job = Some(job);
            }
            Err(e) => {
                // Nothing took its place, so the old job keeps running and keeps its slot.
                self.bs_mut().exec_job = replaced;
                self.flash(&format!("Error: {}", e));
            }
        }
    }

    /// Poll the active exec job. On completion, insert stdout below the spawn row as
    /// one undo step, or flash the failure (no step, no invalidation).
    pub(crate) fn exec_poll(&mut self) -> bool {
        let Some(job) = self.bs_mut().exec_job.as_mut() else {
            return false;
        };
        let Some((code, stdout, stderr)) = job.try_finish() else {
            return false;
        };
        let job = self.bs_mut().exec_job.take().expect("job held above");
        // A `Drop` type cannot give up its fields, so the command text is copied here.
        let cmd = job.cmd.clone();
        if code == Some(0) {
            if !stdout.trim().is_empty() {
                let mut lines: Vec<Vec<char>> =
                    stdout.split('\n').map(|l| l.chars().collect()).collect();
                if stdout.ends_with('\n') {
                    lines.pop();
                }
                let row = job.insert_row;
                // empty before-region: pure insertion after the spawn row
                self.begin_action(ActionKind::Exec, row, row);
                self.bs_mut().buf.insert_lines_at(row, lines);
                self.bs_mut().cursor = Pos { row, col: 0 };
                self.finish_step();
                self.edit_invalidate();
            }
            self.flash(&format!("Ran: {}", cmd));
        } else {
            let mut msg = format!("Exit code {}", code.unwrap_or(-1));
            if let Some(line) = stderr.trim().lines().next()
                && !line.is_empty()
            {
                msg.push_str(": ");
                msg.push_str(line);
            }
            self.flash(&msg);
        }
        true
    }

    /// Quitting with a command still running: dropping the job stops it — `ExecJob::drop`
    /// kills its process group and reaps it off the UI thread. Its output was never going
    /// to be inserted, the buffer is going away, so it is killed rather than waited for.
    pub fn abort_running_jobs(&mut self) {
        for bs in &mut self.buffers {
            bs.exec_job = None;
        }
    }

    // ---------- filter ----------

    pub(crate) fn start_filter(&mut self) {
        if self.sel_span().is_none() {
            self.flash("No selection");
            return;
        }
        self.prompt = Some(Prompt {
            kind: PromptKind::FilterCmd,
            text: String::new(),
            cursor: 0,
        });
    }

    /// M-|: pipe the selected whole rows through `sh -c cmd` and splice the output
    /// back. A failure (spawn or non-zero exit) touches nothing.
    pub(crate) fn do_filter(&mut self, cmd: &str) {
        let cmd = cmd.trim();
        if cmd.is_empty() {
            return;
        }
        let Some(mark) = self.bs().mark else {
            // A paste or an edit between M-| and Enter can clear the selection; the filter
            // then has no input, which is a message, not a panic.
            self.flash("No selection");
            return;
        };
        let (a, b) = normalize(mark, self.bs().cursor);
        let input: String = self
            .bs()
            .buf
            .rows_range(a.row, b.row + 1)
            .iter()
            .map(|l| l.iter().collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        // Writing inline before reading stdout deadlocks past the 64K pipe buffer,
        // so the stdin writer runs on its own thread.
        let child = Command::new("sh")
            .arg("-c")
            .arg(cmd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = match child {
            Ok(c) => c,
            Err(e) => {
                self.flash(&format!("Error: {}", e));
                return;
            }
        };
        let mut stdin = child.stdin.take().expect("piped stdin");
        std::thread::spawn(move || {
            let _ = stdin.write_all(input.as_bytes());
        });
        let out = match child.wait_with_output() {
            Ok(o) => o,
            Err(e) => {
                self.flash(&format!("Error: {}", e));
                return;
            }
        };
        let code = out.status.code().unwrap_or(-1);
        if code != 0 {
            let err = String::from_utf8_lossy(&out.stderr);
            let mut msg = format!("Exit code {}", code);
            if let Some(line) = err.trim().lines().next()
                && !line.is_empty()
            {
                msg.push_str(": ");
                msg.push_str(line);
            }
            self.flash(&msg);
            return;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut lines: Vec<Vec<char>> = text.split('\n').map(|l| l.chars().collect()).collect();
        if text.ends_with('\n') {
            lines.pop();
        }
        if lines.is_empty() {
            lines.push(Vec::new());
        }
        let n = lines.len();
        self.begin_action(ActionKind::Filter, a.row, b.row + 1);
        self.bs_mut().buf.splice_rows(a.row, b.row + 1, lines);
        self.bs_mut().cursor = Pos { row: a.row, col: 0 };
        self.bs_mut().mark = None;
        self.finish_step();
        self.edit_invalidate();
        self.flash(&format!("Filtered {} line{}", n, plural(n)));
    }
}

/// Run a program over text with a wall-clock bound, for the save path: a child that
/// never answers is an editor that never saves. Pipes are drained by their own
/// threads, since writing before reading deadlocks on a full pipe.
pub(crate) fn run_filter(
    program: &str,
    args: &[&str],
    input: &str,
    timeout: std::time::Duration,
) -> Result<String, String> {
    use std::io::Read as _;
    use std::sync::mpsc;

    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{program}: {e}"))?;
    let drain = |pipe: Option<Box<dyn std::io::Read + Send>>| {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = pipe {
                let _ = p.read_to_end(&mut buf);
            }
            let _ = tx.send(buf);
        });
        rx
    };
    let out_rx = drain(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
    );
    let err_rx = drain(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
    );
    let text = input.to_string();
    if let Some(mut stdin) = child.stdin.take() {
        std::thread::spawn(move || {
            let _ = stdin.write_all(text.as_bytes());
        });
    }
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {}
            Err(e) => break Err(format!("{program}: {e}")),
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break Err(format!("timed out after {timeout:?}"));
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    let out = String::from_utf8_lossy(&out_rx.recv().unwrap_or_default()).into_owned();
    let err = String::from_utf8_lossy(&err_rx.recv().unwrap_or_default()).into_owned();
    let status = status?;
    if !status.success() {
        let first = err.trim().lines().next().unwrap_or("").to_string();
        return Err(if first.is_empty() {
            format!("exit {}", status.code().unwrap_or(-1))
        } else {
            format!("exit {}: {first}", status.code().unwrap_or(-1))
        });
    }
    Ok(out)
}
