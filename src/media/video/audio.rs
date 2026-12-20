//! Sound through `ffplay`, on the machine running the player: no terminal protocol carries audio.
//! No clock is shared with the sound card, so it free-runs and is restarted when it drifts from
//! the picture, and on a pause, seek or speed change.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

/// About where a lip-sync error starts to be noticed.
pub const DRIFT_LIMIT: f64 = 0.25;

#[derive(Debug)]
pub struct Audio {
    /// `None`: no process is started, and the state machine still runs, which is what lets it be
    /// tested without a binary or a speaker.
    ffplay: Option<PathBuf>,
    path: PathBuf,
    pub enabled: bool,
    child: Option<Child>,
    running: bool,
    started_position: f64,
    started_at: f64,
    speed: f64,
}

impl Audio {
    pub fn new(ffplay: Option<PathBuf>, path: PathBuf, enabled: bool) -> Audio {
        Audio {
            ffplay,
            path,
            enabled,
            child: None,
            running: false,
            started_position: 0.0,
            started_at: 0.0,
            speed: 1.0,
        }
    }

    pub fn has_player(&self) -> bool {
        self.ffplay.is_some()
    }

    pub fn is_playing(&self) -> bool {
        self.enabled && self.running
    }

    /// Where the sound should be by `now`, the only thing there is to compare with the picture.
    pub fn position(&self, now: f64) -> f64 {
        if !self.running {
            return self.started_position;
        }
        self.started_position + (now - self.started_at) * self.speed
    }

    pub fn start(&mut self, at: f64, speed: f64, now: f64) {
        if !self.enabled {
            return;
        }
        self.stop_child();
        self.running = true;
        self.started_position = at.max(0.0);
        self.started_at = now;
        self.speed = if speed > 0.0 { speed } else { 1.0 };
        // A missing or broken ffplay leaves a silent player, not a dead one.
        if self.spawn().is_err() {
            self.running = false;
        }
    }

    pub fn stop(&mut self) {
        self.running = false;
        self.stop_child();
    }

    /// Keep the sound with the picture; a comparison and nothing more while they agree.
    pub fn sync(&mut self, playing: bool, at: f64, speed: f64, now: f64) {
        if !self.enabled {
            return;
        }
        if !playing {
            if self.running {
                self.stop();
            }
            return;
        }
        // A new speed is a new atempo filter, so a new process.
        if !self.running || speed != self.speed || (self.position(now) - at).abs() > DRIFT_LIMIT {
            self.start(at, speed, now);
        }
    }

    fn spawn(&mut self) -> std::io::Result<()> {
        let Some(ffplay) = &self.ffplay else {
            return Ok(());
        };
        let mut cmd = Command::new(ffplay);
        // No `-nostdin`: ffplay's boolean options take a value and it would swallow the next
        // flag. A null stdin is what keeps it off the keyboard.
        cmd.args(["-nodisp", "-autoexit", "-vn", "-loglevel", "quiet", "-ss"])
            .arg(format!("{:.3}", self.started_position));
        if let Some(f) = atempo_filter(self.speed) {
            cmd.args(["-af", &f]);
        }
        self.child = Some(
            cmd.arg(&self.path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?,
        );
        Ok(())
    }

    fn stop_child(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        self.stop_child();
    }
}

/// The `-af` for a speed, `None` at 1x. `atempo` takes 0.5..2 an instance, so a speed outside
/// that is a chain: 0.25 is two halves, 4x two doubles.
pub fn atempo_filter(speed: f64) -> Option<String> {
    if speed <= 0.0 || (speed - 1.0).abs() < 1e-6 {
        return None;
    }
    let mut parts = Vec::new();
    let mut left = speed;
    while parts.len() < 8 {
        let step = left.clamp(0.5, 2.0);
        left /= step;
        parts.push(format!("atempo={step:.3}"));
        if (left - 1.0).abs() < 1e-6 {
            break;
        }
    }
    Some(parts.join(","))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn silent() -> Audio {
        Audio::new(None, PathBuf::from("x.mp4"), true)
    }

    #[test]
    fn atempo_is_a_chain_outside_half_to_double() {
        assert_eq!(atempo_filter(1.0), None);
        assert_eq!(atempo_filter(0.5).unwrap(), "atempo=0.500");
        assert_eq!(atempo_filter(2.0).unwrap(), "atempo=2.000");
        assert_eq!(atempo_filter(0.25).unwrap(), "atempo=0.500,atempo=0.500");
        assert_eq!(atempo_filter(4.0).unwrap(), "atempo=2.000,atempo=2.000");
    }

    #[test]
    fn the_estimate_tracks_the_clock_and_stops_with_the_sound() {
        let mut a = silent();
        assert!(!a.is_playing());
        a.start(10.0, 2.0, 1000.0);
        assert!(a.is_playing());
        assert!((a.position(1001.0) - 12.0).abs() < 1e-9);
        a.stop();
        assert_eq!(a.position(2000.0), 10.0, "a stopped sound does not count");
    }

    #[test]
    fn sync_starts_stops_leaves_alone_and_restarts_on_drift_or_speed() {
        let mut a = silent();
        a.sync(true, 100.0, 1.0, 0.0);
        assert!(a.is_playing());
        let started = a.started_at;
        a.sync(true, 100.1, 1.0, 0.1);
        assert_eq!(a.started_at, started, "on time: left alone");
        a.sync(true, 100.0, 1.0, 0.5);
        assert_eq!(a.started_at, 0.5, "half a second out: restarted");
        a.sync(true, 100.0, 2.0, 0.5);
        assert_eq!(a.speed, 2.0, "a new speed is a new process");
        a.sync(false, 100.0, 2.0, 0.6);
        assert!(!a.is_playing());
        let mut off = Audio::new(None, PathBuf::from("x"), false);
        off.sync(true, 1.0, 1.0, 0.0);
        assert!(!off.is_playing(), "muted stays silent");
    }
}
