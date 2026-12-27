//! `cargo run --release --example media -- model.stl | clip.mp4 [--sound] [--start SECONDS]`,
//! full screen, in kitty, Ghostty or WezTerm (or tmux with `allow-passthrough on`). The loop is a
//! host's: lay out, draw, present, poll input and the decoder's wake descriptor.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use rano::media::StlViewer;
use rano::media::stlview::Action as StlAction;
use rano::media::video::{self, Action as VideoAction, FfmpegSource, Player};
use rano::term::canvas::{Anchor, Canvas, Options as CanvasOptions};
use rano::term::proto::{Env, Proto};
use rano::term::terminal::{Mouse, Options};
use rano::term::{Event, Terminal};

enum View {
    Stl(StlViewer),
    Video(Box<Player<FfmpegSource>>),
}

const STATUS_ROWS: u32 = 2;

fn main() {
    let mut args = std::env::args().skip(1);
    let mut path = None;
    let (mut sound, mut start) = (false, 0.0);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--sound" => sound = true,
            "--start" => start = args.next().and_then(|s| s.parse().ok()).unwrap_or(0.0),
            _ => path = Some(PathBuf::from(a)),
        }
    }
    let Some(path) = path else {
        eprintln!("usage: media <model.stl | video> [--sound] [--start SECONDS]");
        std::process::exit(2);
    };
    if let Err(e) = run(path, sound, start) {
        eprintln!("media: {e}");
        std::process::exit(1);
    }
}

fn run(path: PathBuf, sound: bool, start: f64) -> Result<(), String> {
    let mut env = Env::now();
    if env.tmux {
        env.ask_tmux();
    }
    let term = Terminal::enter_with(Options {
        mouse: Mouse::Buttons,
        block_cursor: false,
        ..Options::default()
    })
    .map_err(|e| e.to_string())?;
    let proto = Proto::detect(&env, true);
    if !matches!(proto, Proto::Kitty | Proto::KittyPassthrough) {
        drop(term);
        return Err("this terminal does not speak the kitty graphics protocol".into());
    }
    let mut canvas = Canvas::new(CanvasOptions {
        anchor: Anchor::AtCursor,
        ..CanvasOptions::default()
    });
    let (cols, rows) = term.size();
    canvas.layout(
        cols as u32,
        (rows as u32).saturating_sub(STATUS_ROWS),
        term.cell_px(),
    );
    let stl = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("stl"));
    let mut view = if stl {
        View::Stl(StlViewer::open(&path).map_err(|e| e.to_string())?)
    } else {
        View::Video(Box::new(video::open(&path, &mut canvas, start, sound)?))
    };
    let clock = Instant::now();
    let now = || clock.elapsed().as_secs_f64();
    let mut last = now();
    let mut size = (cols, rows);
    let mut present = true;
    loop {
        let (cols, rows) = term.size();
        if (cols, rows) != size {
            size = (cols, rows);
            canvas.layout(
                cols as u32,
                (rows as u32).saturating_sub(STATUS_ROWS),
                term.cell_px(),
            );
            match &mut view {
                View::Stl(v) => v.mark_dirty(),
                View::Video(p) => p.resize(&canvas, now()),
            }
            term.write_raw(&canvas.delete(proto));
            term.invalidate();
            present = true;
        }
        let t = now();
        let (status, timeout, wake) = match &mut view {
            View::Stl(v) => {
                v.step((t - last) as f32);
                present |= v.render(&mut canvas);
                (
                    v.status(cols),
                    v.wake_in().unwrap_or(Duration::from_millis(250)),
                    None,
                )
            }
            View::Video(p) => {
                present |= p.tick(t, &mut canvas);
                (p.status(cols), p.timeout(now()), p.wake_fd())
            }
        };
        last = t;
        let mut lines = vec![String::new(); rows.saturating_sub(STATUS_ROWS as usize)];
        lines.extend(status);
        term.draw(&lines);
        if present {
            term.write_raw(&canvas.present_at(proto, 0, 0));
            present = false;
        }
        if !wait(&term, wake, timeout) {
            continue;
        }
        for ev in term.events() {
            if handle(&mut view, &ev, &mut canvas, now()) {
                term.write_raw(&canvas.delete(proto));
                return Ok(());
            }
            present |= matches!(&view, View::Video(_));
        }
    }
}

/// Whether the event closes the view.
fn handle(view: &mut View, ev: &Event, canvas: &mut Canvas, now: f64) -> bool {
    match view {
        View::Stl(v) => v.handle(ev) == StlAction::Close,
        View::Video(p) => p.handle(ev, now, canvas) == VideoAction::Close,
    }
}

/// Wait for input or the decoder, at most `timeout`; true when there is input to read.
fn wait(term: &Terminal, wake: Option<i32>, timeout: Duration) -> bool {
    let mut fds = vec![libc_pollfd(term.raw_fd())];
    if let Some(fd) = wake {
        fds.push(libc_pollfd(fd));
    }
    let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
    // SAFETY: `fds` is a live slice of initialised pollfds and its length is passed with it.
    unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) };
    fds[0].revents & libc::POLLIN != 0
}

fn libc_pollfd(fd: i32) -> libc::pollfd {
    libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    }
}
