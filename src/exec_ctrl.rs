//! Execute (^T) and filter (M-|, F6): run external commands and splice their
//! output back as undoable edits, on top of exec::ExecJob. Neither one waits: the
//! loop polls, and the screen stays live while a command runs.

use crate::buffer::Pos;
use crate::editor::{ActionKind, Editor, normalize, plural};
use crate::exec;
use crate::prompt::{Prompt, PromptKind};
use std::io::Write as _;
use std::process::{Command, Stdio};
use std::time::Duration;

/// How long `M-|` gives a filter before it is killed. The filter is a keystroke-to-text
/// path, so a command that never answers must not hold the region, or the thread
/// feeding its stdin, for good. `^T` is bounded by nothing: that one is waited for.
const FILTER_DEADLINE: Duration = Duration::from_secs(60);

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
        // so what it printed lands as the edit it would have been — including one whose
        // readers have not reached EOF yet, which the poll alone leaves here to be dropped.
        // This buffer's job only: landing another buffer's command from here would move the
        // caret and spend the flash on a command the operator is not looking at.
        if self.bs().exec_job.is_some() && !self.exec_poll_current() {
            self.exec_drain();
        }
        let replaced = self.bs_mut().exec_job.take();
        match exec::spawn_job(cmd, self.bs().cursor.row + 1) {
            Ok(job) => {
                match replaced {
                    // Dropping it is what stops it: `ExecJob::drop` kills the group. Only a
                    // running child gets here — one that had exited was collected above.
                    Some(old) => {
                        let old_cmd = old.cmd.clone();
                        drop(old);
                        self.flash(&format!("Running: {cmd} — stopped {old_cmd}"));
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

    /// Poll every buffer's job. A command asked for in a buffer that was since switched
    /// away from still has to land, and its output belongs to that buffer, so the current
    /// buffer is moved to it for the landing and put back after. Everything the landing
    /// touches - undo capture, `edit_gen`, the wrap prefix - is read through `bs_mut()`,
    /// so switching is what makes it land in the right place rather than on screen.
    pub(crate) fn exec_poll(&mut self) -> bool {
        let home = self.cur;
        let mut dirty = false;
        for i in 0..self.buffers.len() {
            if self.buffers[i].exec_job.is_none() {
                continue;
            }
            self.cur = i;
            dirty |= self.exec_poll_current();
            self.cur = home;
        }
        dirty
    }

    /// Poll the current buffer's job. On completion its output lands as one undo step,
    /// inserted below the spawn row for `^T` or spliced over the region for `M-|`, or the
    /// failure is flashed (no step, no invalidation).
    pub(crate) fn exec_poll_current(&mut self) -> bool {
        let Some(job) = self.bs_mut().exec_job.as_mut() else {
            return false;
        };
        let Some((outcome, stdout, stderr)) = job.try_finish() else {
            return false;
        };
        self.exec_collect(outcome, stdout, stderr);
        true
    }

    /// The same collection for a job whose child has exited while its readers are still
    /// open: it waits on them for at most `READER_GRACE`, so only `do_exec` calls it, and
    /// only after the poll said no. Without it a second `^T` dropped a finished command's
    /// output whenever it landed inside that grace.
    fn exec_drain(&mut self) -> bool {
        let Some(job) = self.bs_mut().exec_job.as_mut() else {
            return false;
        };
        let Some((outcome, stdout, stderr)) = job.finish_drained() else {
            return false;
        };
        self.exec_collect(outcome, stdout, stderr);
        true
    }

    /// Take the finished job out of the slot and land its output where its sink says.
    fn exec_collect(&mut self, outcome: exec::Outcome, stdout: String, stderr: String) {
        let job = self.bs_mut().exec_job.take().expect("job held above");
        // A `Drop` type cannot give up its fields, so what the landing needs is read out.
        let cmd = job.cmd.clone();
        match job.sink {
            exec::Sink::Insert(row) => self.exec_landed(&cmd, outcome, stdout, stderr, row),
            exec::Sink::Replace { start, end } => {
                self.filter_landed(&cmd, outcome, stdout, stderr, start, end, job.spawn_gen)
            }
        }
    }

    /// `^T` finished: insert stdout below the spawn row, or flash the failure.
    fn exec_landed(
        &mut self,
        cmd: &str,
        outcome: exec::Outcome,
        stdout: String,
        stderr: String,
        row: usize,
    ) {
        let code = match outcome {
            exec::Outcome::Exited(code) => code,
            // Only the filter carries a bound, so `^T` cannot reach this.
            exec::Outcome::TimedOut(t) => {
                self.flash(&format!("Timed out after {t:?}: {cmd}"));
                return;
            }
        };
        if code == Some(0) {
            if !stdout.trim().is_empty() {
                let mut lines: Vec<Vec<char>> =
                    stdout.split('\n').map(|l| l.chars().collect()).collect();
                if stdout.ends_with('\n') {
                    lines.pop();
                }
                // empty before-region: pure insertion after the spawn row
                self.begin_action(ActionKind::Exec, row, row);
                self.bs_mut().buf.insert_lines_at(row, lines);
                self.bs_mut().cursor = Pos { row, col: 0 };
                self.finish_step();
                self.edit_invalidate();
            }
            self.flash(&format!("Ran: {}", cmd));
        } else {
            self.flash(&exit_msg(code, &stderr));
        }
    }

    /// Esc with a command in flight: stop it. Dropping the job kills its process group,
    /// and the output is thrown away, so the buffer is exactly what it was.
    pub(crate) fn stop_running_command(&mut self) -> bool {
        let Some(mut job) = self.bs_mut().exec_job.take() else {
            return false;
        };
        let cmd = job.cmd.clone();
        // The child can have exited since the last tick. Then nothing was running to
        // stop, and the key threw output away, which is the other word.
        let word = if matches!(job.child.try_wait(), Ok(Some(_))) {
            "Discarded"
        } else {
            "Stopped"
        };
        drop(job);
        self.flash(&format!("{word}: {cmd}"));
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

    /// M-|: pipe the selected whole rows through `sh -c cmd` and start a job to splice
    /// the output back over them. Nothing is waited for here: the poll lands it, or says
    /// why it will not.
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
        if let Some(job) = self.bs().exec_job.as_ref() {
            // One job per slot. Refusing beats stopping a command nobody asked to stop:
            // that is what Esc is for.
            self.flash(&format!("Already running: {} — Esc stops it", job.cmd));
            return;
        }
        // Clamp before ordering - a mark whose row an edit removed would give the range a
        // start past its end - and keep the no-width case: with the mark on the caret `M-|`
        // filters the caret's own row, which is what it did before.
        let (a, b) = {
            let bs = self.bs();
            normalize(bs.buf.clamp(mark), bs.buf.clamp(bs.cursor))
        };
        let input: String = self
            .bs()
            .buf
            .rows_range(a.row, b.row + 1)
            .iter()
            .map(|l| l.iter().collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        match exec::spawn_filter(cmd, input, a.row, b.row + 1, FILTER_DEADLINE) {
            Ok(mut job) => {
                // What the rows were, so the poll can tell whether they still are.
                job.spawn_gen = self.bs().edit_gen;
                self.bs_mut().exec_job = Some(job);
                self.flash(&format!("Filtering: {cmd}"));
            }
            Err(e) => self.flash(&format!("Error: {}", e)),
        }
    }

    /// A finished filter. Everything that did not succeed touches nothing: a non-zero
    /// exit, the bound running out, or an edit that moved the rows underneath.
    #[expect(
        clippy::too_many_arguments,
        reason = "the landing needs all of the job"
    )]
    fn filter_landed(
        &mut self,
        cmd: &str,
        outcome: exec::Outcome,
        stdout: String,
        stderr: String,
        start: usize,
        end: usize,
        spawn_gen: u64,
    ) {
        match outcome {
            exec::Outcome::TimedOut(t) => {
                self.flash(&format!("Filter timed out after {t:?}: {cmd}"));
                return;
            }
            exec::Outcome::Exited(code) if code != Some(0) => {
                self.flash(&exit_msg(code, &stderr));
                return;
            }
            exec::Outcome::Exited(_) => {}
        }
        // The UI stayed live while the command ran, so the region may have been typed
        // into, undone or deleted since. Writing the output over that is data loss.
        if self.bs().edit_gen != spawn_gen || end > self.bs().buf.row_count() {
            self.flash("Buffer changed while filtering; output dropped");
            return;
        }
        let mut lines: Vec<Vec<char>> = stdout.split('\n').map(|l| l.chars().collect()).collect();
        if stdout.ends_with('\n') {
            lines.pop();
        }
        if lines.is_empty() {
            lines.push(Vec::new());
        }
        let n = lines.len();
        self.begin_action(ActionKind::Filter, start, end);
        self.bs_mut().buf.splice_rows(start, end, lines);
        self.bs_mut().cursor = Pos { row: start, col: 0 };
        self.bs_mut().mark = None;
        self.finish_step();
        self.edit_invalidate();
        self.flash(&format!("Filtered {} line{}", n, plural(n)));
    }
}

/// The flash for a command that did not succeed: its code, then the first line of what
/// it complained about.
fn exit_msg(code: Option<i32>, stderr: &str) -> String {
    let mut msg = format!("Exit code {}", code.unwrap_or(-1));
    if let Some(line) = stderr.trim().lines().next()
        && !line.is_empty()
    {
        msg.push_str(": ");
        msg.push_str(line);
    }
    msg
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
