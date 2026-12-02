//! Async command execution, backing ^T / F6 Execute and M-| Filter: `sh -c` with piped
//! stdin, stdout and stderr, a reader thread per pipe, so the loop only ever polls.

use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

/// How long the pipes get after the child exits before what arrived is taken as all of
/// it: a grandchild can hold a pipe open for minutes.
const READER_GRACE: Duration = Duration::from_millis(200);

/// One pipe being drained by a reader thread: the bytes so far and whether it has closed.
struct Pipe {
    rx: Receiver<Vec<u8>>,
    bytes: Vec<u8>,
    closed: bool,
}

impl Pipe {
    /// Take whatever has arrived, never dropping a chunk that lands mid-poll; `closed`
    /// once the reader thread has gone.
    fn poll(&mut self) {
        loop {
            match self.rx.try_recv() {
                Ok(chunk) => self.bytes.extend_from_slice(&chunk),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.closed = true;
                    break;
                }
            }
        }
    }

    fn take_text(&mut self) -> String {
        String::from_utf8_lossy(&std::mem::take(&mut self.bytes)).into_owned()
    }
}

/// Where a finished job's output goes. The job carries it because the poll that lands
/// it is a different call from the one that started the job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sink {
    /// `^T`: insert below this row of the buffer that spawned the job.
    Insert(usize),
    /// `M-|`: replace rows `start..end` of that buffer.
    Replace { start: usize, end: usize },
}

/// How a finished job's child ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The exit code; None when a signal killed it.
    Exited(Option<i32>),
    /// The wall-clock bound ran out and the process group was killed.
    TimedOut(Duration),
}

pub struct ExecJob {
    pub child: Child,
    /// stdout and stderr, drained as they arrive so a held pipe is not a hang.
    out: Pipe,
    err: Pipe,
    pub cmd: String,
    /// Where the output goes when the job finishes.
    pub sink: Sink,
    /// The spawning buffer's edit counter as it was at spawn. A filter's rows are only
    /// still the rows it was given while that number holds.
    pub spawn_gen: u64,
    /// When the child was first seen to have exited; the reader grace runs from here.
    exited: Option<Instant>,
    /// When the job started, and how long it is allowed to run. None waits as long as
    /// the child likes: `^T` is a command the operator chose to wait for.
    started: Instant,
    timeout: Option<Duration>,
}

/// Spawn `sh -c cmd`. `input` is written to stdin and the pipe closed; `None` gives the
/// child /dev/null. stdout and stderr each get a thread that drains its pipe and sends
/// the bytes on as it reads them.
fn spawn_sh(cmd: &str, input: Option<String>) -> std::io::Result<ExecJob> {
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Its own process group, so stopping it later reaches everything it started: a
        // plain kill stops `sh` and leaves its children running.
        .process_group(0)
        .spawn()?;
    // The input goes out on its own thread: writing it here before anything reads
    // stdout deadlocks once the 64K pipe buffer fills.
    if let (Some(text), Some(mut stdin)) = (input, child.stdin.take()) {
        std::thread::spawn(move || {
            let _ = stdin.write_all(text.as_bytes());
        });
    }
    let out = child.stdout.take();
    let err = child.stderr.take();
    let out = Pipe {
        rx: spawn_reader(out),
        bytes: Vec::new(),
        closed: false,
    };
    let err = Pipe {
        rx: spawn_reader(err),
        bytes: Vec::new(),
        closed: false,
    };
    Ok(ExecJob {
        child,
        out,
        err,
        cmd: cmd.to_string(),
        sink: Sink::Insert(0),
        spawn_gen: 0,
        exited: None,
        started: Instant::now(),
        timeout: None,
    })
}

/// `^T`: run a command, its output to be inserted below `insert_row`.
pub fn spawn_job(cmd: &str, insert_row: usize) -> std::io::Result<ExecJob> {
    let mut job = spawn_sh(cmd, None)?;
    job.sink = Sink::Insert(insert_row);
    Ok(job)
}

/// `M-|`: the region's text on stdin, rows to replace, and a wall-clock bound. The
/// filter is a keystroke-to-text path, so a command that never answers must not hold
/// the region, or the writer thread feeding its stdin, for good.
pub fn spawn_filter(
    cmd: &str,
    input: String,
    start: usize,
    end: usize,
    timeout: Duration,
) -> std::io::Result<ExecJob> {
    let mut job = spawn_sh(cmd, Some(input))?;
    job.sink = Sink::Replace { start, end };
    job.timeout = Some(timeout);
    Ok(job)
}

fn spawn_reader<R: Read + Send + 'static>(pipe: Option<R>) -> Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        if let Some(mut p) = pipe {
            while let Ok(n) = p.read(&mut buf) {
                if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        }
    });
    rx
}

impl ExecJob {
    /// Poll the job: None while the child runs, else how it ended and what it printed.
    /// Never blocks: a pipe still held open after the child exits gets `READER_GRACE`.
    pub fn try_finish(&mut self) -> Option<(Outcome, String, String)> {
        let outcome = match self.child.try_wait().ok().flatten() {
            Some(status) => Outcome::Exited(status.code()),
            None => {
                let timeout = self.timeout?;
                if self.started.elapsed() < timeout {
                    return None;
                }
                // The bound ran out. Kill the group, which holds the child's children
                // too, and let the caller dropping the job reap it, the way `Drop` does.
                kill_group(&mut self.child);
                self.out.poll();
                self.err.poll();
                return Some((
                    Outcome::TimedOut(timeout),
                    self.out.take_text(),
                    self.err.take_text(),
                ));
            }
        };
        let exited = *self.exited.get_or_insert_with(Instant::now);
        self.out.poll();
        self.err.poll();
        if !(self.out.closed && self.err.closed) && exited.elapsed() < READER_GRACE {
            return None;
        }
        let out = self.out.take_text();
        let err = self.err.take_text();
        Some((outcome, out, err))
    }

    /// For a job that is going away before its next poll and whose child has exited: wait
    /// out the readers, on the same `READER_GRACE` the poll allows them, and hand back what
    /// it printed. Dropping the job here loses the only thing the command produced; a
    /// grandchild holding a pipe open costs the wait and nothing more. None while the child
    /// still runs, which is the caller's cue that this is a stop, not a collection.
    pub fn finish_drained(&mut self) -> Option<(Outcome, String, String)> {
        let status = self.child.try_wait().ok().flatten()?;
        let deadline = Instant::now() + READER_GRACE;
        while Instant::now() < deadline {
            self.out.poll();
            self.err.poll();
            if self.out.closed && self.err.closed {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        self.out.poll();
        self.err.poll();
        Some((
            Outcome::Exited(status.code()),
            self.out.take_text(),
            self.err.take_text(),
        ))
    }
}

/// SIGKILL the child's whole process group, which is what `spawn_sh` put it in; a plain
/// kill stops `sh` and leaves everything it started running.
fn kill_group(child: &mut Child) {
    let pid = child.id() as libc::pid_t;
    if unsafe { libc::kill(-pid, libc::SIGKILL) } != 0 {
        let _ = child.kill();
    }
}

/// A job that goes away stops: dropping the `Child` alone would leave it running, or a
/// zombie nobody waits for. This is the only way a job is stopped, so a job cannot be
/// replaced or dropped past it.
impl Drop for ExecJob {
    fn drop(&mut self) {
        // Already waited for: nothing here to stop or reap. Deliberate, not just tidy. A
        // job that has exited had its output collected, so what is left in its group is
        // what it detached with `&`, and that was meant to outlive it. Only a job still
        // running when the slot lets go kills the group.
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return;
        }
        let pid = self.child.id() as libc::pid_t;
        kill_group(&mut self.child);
        // Reap it off-thread: a child stopped while blocked in IO can hold `wait` open,
        // and the UI must not pay for that. The reader threads end on their own once the
        // pipes close.
        std::thread::spawn(move || {
            let mut status = 0;
            unsafe { libc::waitpid(pid, &mut status, 0) };
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn wait_finish(job: &mut ExecJob) -> (Outcome, String, String) {
        let deadline = Instant::now() + crate::timing::wait_budget(Duration::from_secs(5));
        loop {
            if let Some(r) = job.try_finish() {
                return r;
            }
            assert!(Instant::now() < deadline, "job did not finish in time");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn spawn_captures_stdout() {
        let mut job = spawn_job("printf hi", 0).expect("spawn printf");
        let (outcome, out, _err) = wait_finish(&mut job);
        assert_eq!(outcome, Outcome::Exited(Some(0)));
        assert_eq!(out, "hi");
        assert_eq!(job.cmd, "printf hi");
        assert_eq!(job.sink, Sink::Insert(0));
    }

    #[test]
    fn spawn_captures_stderr() {
        let mut job = spawn_job("echo boom 1>&2", 0).expect("spawn echo");
        let (outcome, _out, err) = wait_finish(&mut job);
        assert_eq!(outcome, Outcome::Exited(Some(0)));
        assert!(err.contains("boom"), "stderr was: {:?}", err);
    }

    #[test]
    fn try_finish_none_while_running() {
        let mut job = spawn_job("sleep 0.2", 0).expect("spawn sleep");
        assert!(job.try_finish().is_none());
        let (outcome, _out, _err) = wait_finish(&mut job);
        assert_eq!(outcome, Outcome::Exited(Some(0)));
    }

    #[test]
    fn failing_command_reports_code() {
        let mut job = spawn_job("false", 0).expect("spawn false");
        let (outcome, out, _err) = wait_finish(&mut job);
        assert_eq!(outcome, Outcome::Exited(Some(1)));
        assert!(out.is_empty());
    }

    #[test]
    fn many_chunks_all_arrive() {
        // The reader sends a message per read: a poll that drops one loses output.
        let mut job = spawn_job("seq 1 200000", 0).expect("spawn seq");
        let (outcome, out, _err) = wait_finish(&mut job);
        assert_eq!(outcome, Outcome::Exited(Some(0)));
        assert_eq!(out.lines().count(), 200_000, "every line arrived");
        assert!(out.ends_with("200000\n"), "the last line is there");
    }

    #[test]
    fn a_grandchild_holding_the_pipe_does_not_hold_the_finish() {
        // `sleep 3` keeps the pipes open after `sh` exits; the grace ends the job.
        let mut job = spawn_job("sleep 3 & echo hi", 0).expect("spawn");
        let started = Instant::now();
        let (outcome, out, _err) = wait_finish(&mut job);
        assert_eq!(outcome, Outcome::Exited(Some(0)));
        assert_eq!(out.trim(), "hi");
        // The claim is that the finish does not wait for the pipe holder, and the pipe holder sleeps
        // three seconds — so two is a bound on the wrong shape and not on a loaded machine's spawn
        // and read. At one second this went red for a busier host, not for a job that waited.
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "took {:?}",
            started.elapsed()
        );
    }

    /// Dead means dead: `kill(pid, 0)` answers 0 for a zombie, and the reaper runs on its
    /// own thread, so a vanished pid and state `Z` are both gone and nothing else is.
    fn gone(pid: u32) -> bool {
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Err(_) => true,
            Ok(stat) => stat
                .rsplit(')')
                .next()
                .unwrap_or_default()
                .starts_with(" Z"),
        }
    }

    #[test]
    fn a_filter_gets_its_input_on_stdin() {
        let mut job = spawn_filter("tr a-z A-Z", "b\na\n".into(), 0, 2, Duration::from_secs(30))
            .expect("spawn tr");
        let (outcome, out, _err) = wait_finish(&mut job);
        assert_eq!(outcome, Outcome::Exited(Some(0)));
        assert_eq!(out, "B\nA\n");
        assert_eq!(job.sink, Sink::Replace { start: 0, end: 2 });
    }

    #[test]
    fn a_filter_input_past_the_pipe_arrives() {
        // The writer is a thread because writing here, before anything reads stdout,
        // deadlocks once the pipe fills. 300K is well past its 64K.
        let input = "x".repeat(300_000);
        let mut job =
            spawn_filter("wc -c", input.clone(), 0, 1, Duration::from_secs(30)).expect("spawn wc");
        let (outcome, out, _err) = wait_finish(&mut job);
        assert_eq!(outcome, Outcome::Exited(Some(0)));
        assert_eq!(out.trim(), input.len().to_string(), "every byte arrived");
    }

    #[test]
    fn a_filter_past_its_bound_is_killed_and_says_so() {
        let mut job = spawn_filter("sleep 30", "x\n".into(), 0, 1, Duration::from_millis(50))
            .expect("spawn sleep");
        let pid = job.child.id();
        let started = Instant::now();
        let (outcome, _out, _err) = wait_finish(&mut job);
        assert_eq!(outcome, Outcome::TimedOut(Duration::from_millis(50)));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the bound ended it, not the child: {:?}",
            started.elapsed()
        );
        // The bound SIGKILLs the group; dropping the job is what reaps it.
        drop(job);
        let deadline = Instant::now() + crate::timing::wait_budget(Duration::from_secs(5));
        while !gone(pid) {
            assert!(Instant::now() < deadline, "pid {pid} is still alive");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
