//! A video in a canvas: pacing, seeking and keys. The host polls its input and [`Player::wake_fd`]
//! for [`Player::timeout`], then [`Player::tick`]s. Waking only for keys starves a large frame: the
//! loop then reads one pipe buffer per tick.

use std::os::fd::RawFd;
use std::time::Duration;

use super::audio::Audio;
use super::probe::{VideoInfo, format_time};
use super::source::Frames;
use crate::term::canvas::{Canvas, clip};
use crate::term::event::{Event, KeyCode, MouseKind};

const SEEK_SMALL: f64 = 5.0;
const SEEK_LARGE: f64 = 30.0;
const SPEEDS: [f64; 6] = [0.25, 0.5, 1.0, 1.5, 2.0, 4.0];
/// Further behind the clock than this, stop catching up and resync.
const MAX_LAG: f64 = 0.25;
/// How long to wait when the decoder has not caught up.
const CATCHUP_PAUSE: f64 = 0.005;
const IDLE: Duration = Duration::from_millis(100);
/// While the look-ahead is short and nothing else will wake the loop.
const STARVING: Duration = Duration::from_millis(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Ignored,
    Handled,
    Close,
}

pub struct Player<S: Frames> {
    source: S,
    info: VideoInfo,
    audio: Option<Audio>,
    playing: bool,
    /// A seek while paused: the next frame that arrives is shown, one only.
    pending: bool,
    speed: f64,
    position: f64,
    next_due: f64,
    /// A new picture is in the canvas.
    dirty: bool,
    message: Option<String>,
}

impl<S: Frames> Player<S> {
    /// `audio` is `None` for a silent player; [`Audio`] needs `ffplay` and a file with a track.
    pub fn new(source: S, info: VideoInfo, audio: Option<Audio>, autoplay: bool) -> Player<S> {
        Player {
            source,
            info,
            audio,
            playing: autoplay,
            pending: false,
            speed: 1.0,
            position: 0.0,
            next_due: 0.0,
            dirty: false,
            message: None,
        }
    }

    pub fn info(&self) -> &VideoInfo {
        &self.info
    }

    pub fn source(&self) -> &S {
        &self.source
    }

    pub fn playing(&self) -> bool {
        self.playing
    }

    pub fn position(&self) -> f64 {
        self.position
    }

    pub fn speed(&self) -> f64 {
        self.speed
    }

    /// Why playback stopped, when it failed.
    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }

    /// The source was started at `at` seconds by whoever built it.
    pub fn started_at(&mut self, at: f64) {
        self.position = at.max(0.0);
    }

    /// Poll this beside the input: it turns readable when a frame is decoded.
    pub fn wake_fd(&self) -> Option<RawFd> {
        self.source.wake_fd()
    }

    /// The canvas was laid out again: the decoder's scale is on its command line, so a new size is
    /// a new decoder at the same position.
    pub fn resize(&mut self, canvas: &Canvas, now: f64) {
        if let Err(e) = self.source.resize(canvas.width(), canvas.height()) {
            self.fail(e);
        }
        self.next_due = now;
    }

    /// Advance by the clock; returns whether a new picture went into `canvas`.
    pub fn tick(&mut self, now: f64, canvas: &mut Canvas) -> bool {
        self.source.drain_wake();
        self.advance(now, canvas);
        if let Some(a) = self.audio.as_mut() {
            a.sync(self.playing, self.position, self.speed, now);
        }
        std::mem::take(&mut self.dirty)
    }

    /// The picture tracks wall time even when the terminal cannot take every frame: take a frame,
    /// and while that leaves the clock more than a frame behind, take and drop the next. Late
    /// picture, right clock - otherwise playback drifts slower than realtime and the sound with it.
    fn advance(&mut self, now: f64, canvas: &mut Canvas) {
        if !self.playing {
            // A seek while paused moved the bar: take one frame, when it arrives, to show where
            // the picture now is. Until then the flag stands.
            if self.pending {
                let at = self.source.position();
                if let Some(frame) = self.source.next() {
                    self.show(canvas, frame);
                    self.position = at;
                    self.pending = false;
                }
            }
            return;
        }
        if now < self.next_due {
            return;
        }
        let interval = 1.0 / (self.info.fps * self.speed);
        // After a real stall, the backlog is not replayed.
        if self.next_due < now - MAX_LAG {
            self.next_due = now;
        }
        let mut chosen: Option<(f64, Vec<u8>)> = None;
        loop {
            let at = self.source.position();
            let Some(frame) = self.source.next() else {
                if chosen.is_none() {
                    // The error first: a failure also reads as the end.
                    if let Some(e) = self.source.error() {
                        self.fail(e);
                    } else if self.source.at_end() {
                        self.playing = false;
                    } else {
                        self.next_due = now + CATCHUP_PAUSE;
                    }
                }
                break;
            };
            if let Some((_, old)) = chosen.replace((at, frame)) {
                self.source.recycle(old);
            }
            self.next_due += interval;
            if self.next_due >= now {
                break;
            }
        }
        if let Some((at, frame)) = chosen {
            self.show(canvas, frame);
            self.position = at;
        }
    }

    /// The decoder makes RGB24 at exactly the canvas's size, so a frame is one copy.
    fn show(&mut self, canvas: &mut Canvas, frame: Vec<u8>) {
        let dst = canvas.pixels_mut();
        if frame.len() == dst.len() {
            dst.copy_from_slice(&frame);
            self.dirty = true;
        }
        self.source.recycle(frame);
    }

    fn fail(&mut self, why: String) {
        self.message = Some(why);
        self.playing = false;
    }

    /// How long the host may wait for input or [`Player::wake_fd`] before the next tick.
    pub fn timeout(&self, now: f64) -> Duration {
        if !self.playing {
            return IDLE;
        }
        if !self.source.is_buffered() && self.source.wake_fd().is_none() {
            return STARVING;
        }
        let left = self.next_due - now;
        if left <= 0.0 {
            Duration::ZERO
        } else {
            Duration::from_secs_f64(left).min(IDLE)
        }
    }

    pub fn handle(&mut self, ev: &Event, now: f64, canvas: &mut Canvas) -> Action {
        match ev {
            Event::Key(k) => {
                let shift = k.mods.shift();
                match k.code {
                    KeyCode::Esc | KeyCode::Char('q' | 'Q') => return Action::Close,
                    KeyCode::Char('c') if k.mods.ctrl() => return Action::Close,
                    KeyCode::Char(' ' | 'p' | 'P') => self.toggle_play(now),
                    KeyCode::Left if shift => self.seek_by(-SEEK_LARGE, now),
                    KeyCode::Right if shift => self.seek_by(SEEK_LARGE, now),
                    KeyCode::Left | KeyCode::Char('h') => self.seek_by(-SEEK_SMALL, now),
                    KeyCode::Right | KeyCode::Char('l') => self.seek_by(SEEK_SMALL, now),
                    KeyCode::Up => self.seek_by(-SEEK_LARGE, now),
                    KeyCode::Down => self.seek_by(SEEK_LARGE, now),
                    KeyCode::Home | KeyCode::Char('0') => self.seek(0.0, now),
                    KeyCode::End => self.seek((self.info.duration - 0.5).max(0.0), now),
                    KeyCode::Char('+' | '=') => self.change_speed(1),
                    KeyCode::Char('-' | '_') => self.change_speed(-1),
                    KeyCode::Char('.' | 'f') => self.step(canvas),
                    KeyCode::Char('m' | 'M') => self.toggle_sound(),
                    _ => return Action::Ignored,
                }
                Action::Handled
            }
            Event::Mouse(m) => match m.kind {
                MouseKind::WheelUp => {
                    self.seek_by(-SEEK_SMALL, now);
                    Action::Handled
                }
                MouseKind::WheelDown => {
                    self.seek_by(SEEK_SMALL, now);
                    Action::Handled
                }
                _ => Action::Ignored,
            },
            _ => Action::Ignored,
        }
    }

    pub fn toggle_play(&mut self, now: f64) {
        self.playing = !self.playing;
        if self.playing {
            // Playing takes its own frames; a pending paused-seek must not draw an extra one.
            self.pending = false;
            self.next_due = now;
        }
    }

    /// Only means anything with a sound to play: a file with no track stays silent.
    pub fn toggle_sound(&mut self) {
        if !self.info.has_audio {
            return;
        }
        if let Some(a) = self.audio.as_mut().filter(|a| a.has_player()) {
            a.enabled = !a.enabled;
            if !a.enabled {
                a.stop();
            }
        }
    }

    fn change_speed(&mut self, direction: i32) {
        let at = SPEEDS.iter().position(|s| *s == self.speed).unwrap_or(2) as i32;
        self.speed = SPEEDS[(at + direction).clamp(0, SPEEDS.len() as i32 - 1) as usize];
    }

    pub fn seek_by(&mut self, delta: f64, now: f64) {
        let mut to = self.position + delta;
        if self.info.duration > 0.0 {
            to = to.min((self.info.duration - 0.1).max(0.0));
        }
        self.seek(to.max(0.0), now);
    }

    /// A click on the progress bar: `fraction` of the way through.
    pub fn seek_fraction(&mut self, fraction: f64, now: f64) {
        if self.info.duration > 0.0 {
            self.seek(fraction.clamp(0.0, 1.0) * self.info.duration, now);
        }
    }

    pub fn seek(&mut self, to: f64, now: f64) {
        if let Err(e) = self.source.seek(to) {
            self.fail(e);
            return;
        }
        self.message = None;
        self.position = to;
        self.next_due = now;
        if !self.playing {
            self.pending = true;
        }
    }

    /// One frame forward and paused. A no-op if the next frame has not arrived: press again.
    pub fn step(&mut self, canvas: &mut Canvas) {
        self.playing = false;
        self.pending = false;
        let at = self.source.position();
        if let Some(frame) = self.source.next() {
            self.show(canvas, frame);
            self.position = at;
        }
    }

    /// The progress bar and the status line, `cols` wide.
    pub fn status(&self, cols: usize) -> [String; 2] {
        let width = cols.saturating_sub(1);
        let fraction = if self.info.duration > 0.0 {
            (self.position / self.info.duration).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let filled = (fraction * width as f64) as usize;
        let bar = "\u{2501}".repeat(filled) + &"\u{2500}".repeat(width - filled);
        let name = self
            .info
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let state = match &self.message {
            Some(m) => m.as_str(),
            None if self.playing => "playing",
            None if self.info.duration > 0.0 && self.position >= self.info.duration - 0.1 => {
                "ended"
            }
            None => "paused",
        };
        let sound = match &self.audio {
            _ if !self.info.has_audio => "",
            Some(a) if a.enabled && a.has_player() => "  sound",
            _ => "  muted",
        };
        let speed = if self.speed == 1.0 {
            String::new()
        } else {
            format!("  {}x", self.speed)
        };
        let line = format!(
            " {name}  {}/{}  {state}{speed}{sound}  [space] [<-/->] [.] [m] [q]",
            format_time(self.position),
            format_time(self.info.duration),
        );
        [bar, clip(&line, width)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::canvas::{Anchor, Options};
    use crate::term::event::KeyEvent;
    use std::collections::VecDeque;
    use std::path::PathBuf;

    /// Frames on demand: `ready` of them decoded, each filled with its index.
    struct Fake {
        fps: f64,
        base: u64,
        delivered: u64,
        ready: VecDeque<u8>,
        total: u64,
        size: usize,
        seeks: Vec<f64>,
        recycled: usize,
        failure: Option<String>,
    }

    impl Fake {
        fn new(fps: f64, total: u64, size: usize) -> Fake {
            Fake {
                fps,
                base: 0,
                delivered: 0,
                ready: VecDeque::new(),
                total,
                size,
                seeks: Vec::new(),
                recycled: 0,
                failure: None,
            }
        }

        /// The decoder caught up to `n` frames past the position.
        fn decode(&mut self, n: usize) {
            while self.ready.len() < n {
                let index = self.base + self.delivered + self.ready.len() as u64;
                if index >= self.total {
                    break;
                }
                self.ready.push_back(index as u8);
            }
        }
    }

    impl Frames for Fake {
        fn next(&mut self) -> Option<Vec<u8>> {
            let v = self.ready.pop_front()?;
            self.delivered += 1;
            Some(vec![v; self.size])
        }
        fn recycle(&mut self, _buf: Vec<u8>) {
            self.recycled += 1;
        }
        fn position(&self) -> f64 {
            (self.base + self.delivered) as f64 / self.fps
        }
        fn at_end(&self) -> bool {
            self.ready.is_empty() && self.base + self.delivered >= self.total
        }
        fn error(&self) -> Option<String> {
            self.failure.clone()
        }
        fn is_buffered(&self) -> bool {
            self.ready.len() >= 3
        }
        fn seek(&mut self, to: f64) -> Result<(), String> {
            self.seeks.push(to);
            self.base = (to * self.fps) as u64;
            self.delivered = 0;
            self.ready.clear();
            Ok(())
        }
        fn resize(&mut self, w: u32, h: u32) -> Result<(), String> {
            self.size = (w * h * 3) as usize;
            let at = self.position();
            self.seek(at)
        }
    }

    fn info(fps: f64, duration: f64) -> VideoInfo {
        VideoInfo {
            path: PathBuf::from("/v/clip.mp4"),
            width: 4,
            height: 2,
            duration,
            fps,
            has_audio: false,
        }
    }

    fn setup(fps: f64, total: u64) -> (Player<Fake>, Canvas) {
        let mut canvas = Canvas::new(Options {
            anchor: Anchor::AtCursor,
            ..Options::default()
        });
        canvas.layout(2, 1, Some((2, 2)));
        let size = canvas.pixels().len();
        let player = Player::new(
            Fake::new(fps, total, size),
            info(fps, total as f64 / fps),
            None,
            true,
        );
        (player, canvas)
    }

    fn shown(c: &Canvas) -> u8 {
        c.pixels()[0]
    }

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::plain(code))
    }

    #[test]
    fn frames_are_shown_when_due_and_not_before() {
        let (mut p, mut c) = setup(10.0, 100);
        p.source.decode(3);
        assert!(p.tick(0.0, &mut c), "the first frame at once");
        assert_eq!(shown(&c), 0);
        assert!(!p.tick(0.05, &mut c), "half an interval: nothing due");
        assert_eq!(
            p.timeout(0.05),
            STARVING,
            "short look-ahead and no wake descriptor"
        );
        p.source.decode(3);
        assert_eq!(p.timeout(0.05), Duration::from_secs_f64(0.05));
        p.source.decode(3);
        assert!(p.tick(0.1, &mut c));
        assert_eq!(shown(&c), 1);
        assert!((p.position() - 0.1).abs() < 1e-9);
    }

    #[test]
    fn a_late_loop_drops_frames_to_keep_the_clock() {
        let (mut p, mut c) = setup(10.0, 100);
        p.source.decode(10);
        p.tick(0.0, &mut c);
        // 0.22 s later the loop wakes: frames 1 and 2 were due, so 1 is dropped and 2 shown.
        assert!(p.tick(0.22, &mut c));
        assert_eq!(shown(&c), 2);
        assert!((p.position() - 0.2).abs() < 1e-9);
        assert!(p.source.recycled >= 2, "the dropped frame went back too");
    }

    #[test]
    fn after_a_stall_the_backlog_is_not_replayed() {
        let (mut p, mut c) = setup(10.0, 100);
        p.source.decode(1);
        p.tick(0.0, &mut c);
        // A second with no frames, then the decoder catches up by one.
        assert!(!p.tick(0.1, &mut c), "starved: nothing to show");
        p.source.decode(1);
        assert!(p.tick(1.0, &mut c));
        assert_eq!(shown(&c), 1, "the next frame, not a burst");
        p.source.decode(3);
        assert!(!p.tick(1.05, &mut c), "the clock was reset to now, not 0.2");
        assert!(p.tick(1.1, &mut c));
    }

    #[test]
    fn speed_shortens_the_interval() {
        let (mut p, mut c) = setup(10.0, 100);
        p.handle(&Event::Key(KeyEvent::char('+')), 0.0, &mut c);
        assert_eq!(p.speed(), 1.5);
        p.handle(&Event::Key(KeyEvent::char('+')), 0.0, &mut c);
        assert_eq!(p.speed(), 2.0);
        p.source.decode(3);
        p.tick(0.0, &mut c);
        p.source.decode(3);
        assert!(p.tick(0.05, &mut c), "20 frames a second at 2x");
        for _ in 0..10 {
            p.handle(&Event::Key(KeyEvent::char('-')), 0.0, &mut c);
        }
        assert_eq!(p.speed(), 0.25, "clamped at the slowest");
    }

    #[test]
    fn pause_step_seek_and_the_end() {
        let (mut p, mut c) = setup(10.0, 20);
        p.source.decode(3);
        p.tick(0.0, &mut c);
        p.handle(&key(KeyCode::Char(' ')), 0.0, &mut c);
        assert!(!p.playing());
        assert_eq!(p.timeout(0.0), IDLE);
        p.source.decode(3);
        assert!(!p.tick(1.0, &mut c), "paused shows nothing");
        p.handle(&key(KeyCode::Char('.')), 1.0, &mut c);
        assert_eq!(shown(&c), 1, "a step shows the next frame");
        assert!(!p.playing());
        p.handle(&key(KeyCode::Right), 1.0, &mut c);
        assert_eq!(
            p.source.seeks,
            vec![1.9],
            "5 s on, held inside the 2 s clip"
        );
        p.handle(&key(KeyCode::Home), 1.0, &mut c);
        assert_eq!(p.source.seeks.last(), Some(&0.0));
        p.seek_fraction(0.5, 1.0);
        assert_eq!(p.source.seeks.last(), Some(&1.0));
        p.handle(&key(KeyCode::Char('p')), 2.0, &mut c);
        assert!(p.playing());
        let mut now = 2.0;
        while p.playing() && now < 10.0 {
            p.source.decode(3);
            p.tick(now, &mut c);
            now += 0.1;
        }
        assert!(!p.playing(), "stopped at the end");
        assert_eq!(shown(&c), 19, "the last frame");
        assert!(p.status(60)[1].contains("ended"), "{:?}", p.status(60));
        assert_eq!(
            p.handle(&key(KeyCode::Char('q')), now, &mut c),
            Action::Close
        );
    }

    /// A seek while paused moves the bar - and shows the frame it landed on when it arrives.
    #[test]
    fn a_seek_while_paused_shows_the_frame_it_lands_on() {
        let (mut p, mut c) = setup(10.0, 20);
        p.source.decode(3);
        p.tick(0.0, &mut c);
        p.handle(&key(KeyCode::Char(' ')), 0.0, &mut c);
        assert!(!p.playing());
        p.handle(&key(KeyCode::Right), 0.0, &mut c);
        assert_eq!(p.source.seeks.last(), Some(&1.9), "held inside the clip");
        p.source.decode(3);
        assert!(p.tick(0.0, &mut c), "the frame the seek landed on is drawn");
        assert_eq!(shown(&c), 19);
    }

    #[test]
    fn a_failure_is_reported_before_the_end() {
        let (mut p, mut c) = setup(10.0, 0);
        p.source.failure = Some("ffmpeg: no such file".into());
        assert!(!p.tick(0.0, &mut c));
        assert!(!p.playing());
        assert_eq!(p.message(), Some("ffmpeg: no such file"));
        assert!(p.status(80)[1].contains("no such file"));
    }

    #[test]
    fn the_bar_fills_with_the_position_and_keeps_its_width() {
        let (mut p, mut c) = setup(10.0, 100);
        p.source.decode(3);
        p.tick(0.0, &mut c);
        p.position = 5.0;
        let [bar, line] = p.status(21);
        assert_eq!(bar.chars().count(), 20);
        assert_eq!(bar.chars().filter(|c| *c == '\u{2501}').count(), 10);
        assert!(line.chars().count() <= 20, "{line}");
        let line = &p.status(80)[1];
        assert!(line.starts_with(" clip.mp4  0:05/0:10  playing"), "{line}");
    }

    #[test]
    fn a_resize_restarts_the_decoder_at_the_position_and_size() {
        let (mut p, mut c) = setup(10.0, 100);
        p.source.decode(5);
        p.tick(0.0, &mut c);
        p.tick(0.1, &mut c);
        c.layout(4, 2, Some((2, 2)));
        p.resize(&c, 0.15);
        assert_eq!(p.source.size, c.pixels().len());
        assert_eq!(p.source.seeks, vec![0.2]);
        p.source.decode(3);
        assert!(p.tick(0.15, &mut c), "due at once after a resize");
        assert_eq!(shown(&c), 2);
    }
}
