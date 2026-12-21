//! Frames from ffmpeg, raw RGB24 at the canvas's size, drained by a reader thread so decoding
//! overlaps presenting: run in turn, a frame costs the sum of both and playback falls behind.
//! Raw video has no timestamps, so a frame's time is its index over the probed rate.

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// Decoded frames kept ready: look-ahead, not a buffer.
pub const DEFAULT_PREFETCH: usize = 3;

/// ffmpeg's stderr kept for the error message, so a chatty failure cannot grow forever.
const STDERR_KEEP: usize = 4096;

/// Where frames come from: ffmpeg, or a test's script.
pub trait Frames {
    /// The next decoded frame, if one is ready. Never blocks.
    fn next(&mut self) -> Option<Vec<u8>>;
    /// Hand a frame's buffer back for reuse.
    fn recycle(&mut self, _buf: Vec<u8>) {}
    /// The time, in seconds, of the frame [`Frames::next`] would return.
    fn position(&self) -> f64;
    /// The stream ended and every frame was taken.
    fn at_end(&self) -> bool;
    /// Why the stream ended, when it failed. Asked before [`Frames::at_end`]: a failure is also
    /// an end.
    fn error(&self) -> Option<String>;
    /// The look-ahead is full.
    fn is_buffered(&self) -> bool;
    /// Decode from `to` seconds, dropping what is buffered.
    fn seek(&mut self, to: f64) -> Result<(), String>;
    /// Decode at another size from the current position.
    fn resize(&mut self, width: u32, height: u32) -> Result<(), String>;
    /// A descriptor that turns readable when a frame arrives, for the host's poll.
    fn wake_fd(&self) -> Option<RawFd> {
        None
    }
    /// Empty the wake descriptor after a poll said it was readable.
    fn drain_wake(&mut self) {}
}

enum Msg {
    Frame(Vec<u8>),
    End(Option<String>),
}

struct Run {
    child: Child,
    reader: Option<JoinHandle<()>>,
    frames: Receiver<Msg>,
    free: Option<Sender<Vec<u8>>>,
    ready: Arc<AtomicUsize>,
}

pub struct FfmpegSource {
    ffmpeg: PathBuf,
    path: PathBuf,
    width: u32,
    height: u32,
    fps: f64,
    prefetch: usize,
    run: Option<Run>,
    base_index: u64,
    delivered: u64,
    ended: bool,
    failure: Option<String>,
    wake_r: std::io::PipeReader,
    wake_w: std::io::PipeWriter,
}

impl FfmpegSource {
    pub fn new(ffmpeg: PathBuf, path: PathBuf, fps: f64) -> std::io::Result<FfmpegSource> {
        let (wake_r, wake_w) = std::io::pipe()?;
        set_nonblocking(wake_r.as_raw_fd())?;
        set_nonblocking(wake_w.as_raw_fd())?;
        Ok(FfmpegSource {
            ffmpeg,
            path,
            width: 2,
            height: 2,
            fps: if fps > 0.0 { fps } else { 25.0 },
            prefetch: DEFAULT_PREFETCH,
            run: None,
            base_index: 0,
            delivered: 0,
            ended: false,
            failure: None,
            wake_r,
            wake_w,
        })
    }

    /// Set the decode size and start at `at` seconds.
    pub fn start(&mut self, width: u32, height: u32, at: f64) -> Result<(), String> {
        self.width = width.max(2);
        self.height = height.max(2);
        self.spawn(at)
    }

    fn frame_bytes(&self) -> usize {
        self.width as usize * self.height as usize * 3
    }

    fn spawn(&mut self, at: f64) -> Result<(), String> {
        self.stop();
        let at = at.max(0.0);
        self.base_index = (at * self.fps) as u64;
        self.delivered = 0;
        self.ended = false;
        self.failure = None;
        let filter = format!(
            "scale={}:{}:flags=bilinear,format=rgb24",
            self.width, self.height
        );
        // `-ss` before `-i` seeks to a keyframe and decodes forward: interactive seeking.
        let mut child = Command::new(&self.ffmpeg)
            .args(["-nostdin", "-loglevel", "error", "-ss", &format!("{at:.3}")])
            .arg("-i")
            .arg(&self.path)
            .args([
                "-an",
                "-sn",
                "-dn",
                "-vf",
                &filter,
                "-fps_mode",
                "passthrough",
            ])
            .args(["-f", "rawvideo", "-pix_fmt", "rgb24", "-"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("{}: {e}", self.ffmpeg.display()))?;
        let (Some(out), Some(err)) = (child.stdout.take(), child.stderr.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("ffmpeg has no pipes".to_string());
        };
        let (free_tx, free_rx) = channel();
        for _ in 0..=self.prefetch {
            let _ = free_tx.send(vec![0u8; self.frame_bytes()]);
        }
        let (frames_tx, frames_rx) = channel();
        let ready = Arc::new(AtomicUsize::new(0));
        let wake = match self.wake_w.try_clone() {
            Ok(w) => w,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e.to_string());
            }
        };
        let reader = {
            let ready = ready.clone();
            match std::thread::Builder::new()
                .name("ffmpeg-frames".into())
                .spawn(move || read_frames(out, err, free_rx, frames_tx, ready, wake))
            {
                Ok(r) => r,
                Err(e) => {
                    // The child is live and `self.run` stays `None`, so nothing else would
                    // ever reap it: kill and wait here, as the pipe check above does.
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(e.to_string());
                }
            }
        };
        self.run = Some(Run {
            child,
            reader: Some(reader),
            frames: frames_rx,
            free: Some(free_tx),
            ready,
        });
        Ok(())
    }

    /// Kill the decoder, then join the reader: the dead child's pipe ends the reader's read, and
    /// dropping the free list ends its wait for a buffer.
    fn stop(&mut self) {
        let Some(mut run) = self.run.take() else {
            return;
        };
        let _ = run.child.kill();
        run.free.take();
        // Frames in flight hold no lock; dropping the receiver ends any send.
        drop(run.frames);
        if let Some(r) = run.reader.take() {
            let _ = r.join();
        }
        let _ = run.child.wait();
        self.drain_wake();
    }
}

impl Drop for FfmpegSource {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The reader thread: fill a free buffer, send it, wake the host; at the end say why.
fn read_frames(
    mut out: std::process::ChildStdout,
    err: std::process::ChildStderr,
    free: Receiver<Vec<u8>>,
    frames: Sender<Msg>,
    ready: Arc<AtomicUsize>,
    mut wake: std::io::PipeWriter,
) {
    let tail = Arc::new(Mutex::new(Vec::new()));
    // Drained so ffmpeg never blocks on a full stderr pipe and wedges the decoder.
    let stderr = {
        let tail = tail.clone();
        std::thread::spawn(move || keep_tail(err, &tail))
    };
    let mut produced = 0u64;
    let end = loop {
        let Ok(mut buf) = free.recv() else {
            break None;
        };
        let mut filled = 0;
        while filled < buf.len() {
            match out.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        if filled < buf.len() {
            let _ = stderr.join();
            break if produced == 0 {
                let said =
                    String::from_utf8_lossy(&tail.lock().map(|t| t.clone()).unwrap_or_default())
                        .trim()
                        .to_string();
                Some(if said.is_empty() {
                    "ffmpeg produced no frames".to_string()
                } else {
                    said
                })
            } else {
                None
            };
        }
        produced += 1;
        ready.fetch_add(1, Ordering::Release);
        if frames.send(Msg::Frame(buf)).is_err() {
            return;
        }
        let _ = wake.write(&[1]);
    };
    let _ = frames.send(Msg::End(end));
    let _ = wake.write(&[1]);
}

fn keep_tail(mut err: std::process::ChildStderr, tail: &Mutex<Vec<u8>>) {
    let mut buf = [0u8; 4096];
    while let Ok(n) = err.read(&mut buf) {
        if n == 0 {
            break;
        }
        if let Ok(mut t) = tail.lock() {
            t.extend_from_slice(&buf[..n]);
            if t.len() > 2 * STDERR_KEEP {
                let drop = t.len() - STDERR_KEEP;
                t.drain(..drop);
            }
        }
    }
}

fn set_nonblocking(fd: RawFd) -> std::io::Result<()> {
    // SAFETY: fcntl on a descriptor this process owns, with integer arguments only.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    // SAFETY: as above.
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

impl Frames for FfmpegSource {
    fn next(&mut self) -> Option<Vec<u8>> {
        let run = self.run.as_mut()?;
        match run.frames.try_recv() {
            Ok(Msg::Frame(buf)) => {
                run.ready.fetch_sub(1, Ordering::Acquire);
                self.delivered += 1;
                Some(buf)
            }
            Ok(Msg::End(why)) => {
                self.ended = true;
                self.failure = why;
                None
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.ended = true;
                None
            }
        }
    }

    fn recycle(&mut self, buf: Vec<u8>) {
        if buf.len() != self.frame_bytes() {
            return;
        }
        if let Some(free) = self.run.as_ref().and_then(|r| r.free.as_ref()) {
            let _ = free.send(buf);
        }
    }

    fn position(&self) -> f64 {
        (self.base_index + self.delivered) as f64 / self.fps
    }

    fn at_end(&self) -> bool {
        self.ended
    }

    fn error(&self) -> Option<String> {
        self.failure.clone()
    }

    fn is_buffered(&self) -> bool {
        self.run
            .as_ref()
            .is_some_and(|r| r.ready.load(Ordering::Acquire) >= self.prefetch)
    }

    fn seek(&mut self, to: f64) -> Result<(), String> {
        self.spawn(to)
    }

    fn resize(&mut self, width: u32, height: u32) -> Result<(), String> {
        if (width.max(2), height.max(2)) == (self.width, self.height) && self.run.is_some() {
            return Ok(());
        }
        let at = self.position();
        self.start(width, height, at)
    }

    fn wake_fd(&self) -> Option<RawFd> {
        Some(self.wake_r.as_raw_fd())
    }

    fn drain_wake(&mut self) {
        let mut buf = [0u8; 64];
        while matches!(self.wake_r.read(&mut buf), Ok(n) if n > 0) {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ffmpeg() -> Option<PathBuf> {
        std::env::var_os("PATH")?
            .to_str()?
            .split(':')
            .map(|d| PathBuf::from(d).join("ffmpeg"))
            .find(|p| p.is_file())
    }

    /// The lengths of up to `want` frames, each handed back so the reader can go on.
    fn wait_for(src: &mut FfmpegSource, want: usize) -> Vec<usize> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut got = Vec::new();
        while got.len() < want && !src.at_end() && std::time::Instant::now() < deadline {
            let mut fd = libc::pollfd {
                fd: src.wake_fd().unwrap(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one pollfd on this source's own descriptor.
            unsafe { libc::poll(&mut fd, 1, 200) };
            src.drain_wake();
            while let Some(f) = src.next() {
                got.push(f.len());
                src.recycle(f);
            }
        }
        got
    }

    /// Decodes a generated clip through a real ffmpeg; skipped where there is none.
    #[test]
    fn ffmpeg_frames_arrive_at_the_asked_size_and_wake_the_poll() {
        let Some(ff) = ffmpeg() else {
            eprintln!("no ffmpeg on PATH: skipped");
            return;
        };
        let dir = std::env::temp_dir().join(format!("rano-video-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let clip = dir.join("clip.mp4");
        let ok = Command::new(&ff)
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg("testsrc=size=64x48:rate=10:duration=1")
            .args(["-pix_fmt", "yuv420p"])
            .arg(&clip)
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            eprintln!("ffmpeg cannot make a clip here: skipped");
            return;
        }
        let mut src = FfmpegSource::new(ff.clone(), clip.clone(), 10.0).unwrap();
        src.start(32, 24, 0.0).unwrap();
        let frames = wait_for(&mut src, 10);
        assert_eq!(frames.len(), 10, "one second at 10 fps");
        assert!(frames.iter().all(|n| *n == 32 * 24 * 3));
        let _ = wait_for(&mut src, 1);
        assert!(src.at_end() && src.error().is_none(), "{:?}", src.error());
        assert!((src.position() - 1.0).abs() < 1e-9);
        src.seek(0.5).unwrap();
        assert!((src.position() - 0.5).abs() < 1e-9);
        assert_eq!(wait_for(&mut src, 5).len(), 5, "from the middle");
        let mut bad = FfmpegSource::new(ff, dir.join("missing.mp4"), 10.0).unwrap();
        bad.start(8, 8, 0.0).unwrap();
        assert!(wait_for(&mut bad, 1).is_empty());
        assert!(
            bad.error().is_some_and(|e| e.contains("missing")),
            "{:?}",
            bad.error()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
