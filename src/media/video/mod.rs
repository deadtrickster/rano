//! Video in the terminal: ffprobe for the facts, ffmpeg decoding on its own thread, pacing by the
//! frame clock, and sound through ffplay when asked for.

pub mod audio;
pub mod player;
pub mod probe;
pub mod source;

pub use audio::Audio;
pub use player::{Action, Player};
pub use probe::{VideoInfo, probe};
pub use source::{FfmpegSource, Frames};

use std::path::{Path, PathBuf};

/// `name` on `PATH`, for `ffmpeg`, `ffprobe` and `ffplay`.
pub fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

/// A player for `path` with the decoder on `PATH`, sized to `canvas` (whose native size it sets),
/// started at `at` seconds. `sound` asks for ffplay, which plays on this machine.
pub fn open(
    path: &Path,
    canvas: &mut crate::term::Canvas,
    at: f64,
    sound: bool,
) -> Result<Player<FfmpegSource>, String> {
    let ffprobe = which("ffprobe").ok_or("ffprobe is not on PATH")?;
    let ffmpeg = which("ffmpeg").ok_or("ffmpeg is not on PATH")?;
    let info = probe(&ffprobe, path)?;
    canvas.set_native(Some((info.width, info.height)));
    let mut source =
        FfmpegSource::new(ffmpeg, path.to_path_buf(), info.fps).map_err(|e| e.to_string())?;
    source.start(canvas.width(), canvas.height(), at)?;
    let audio =
        (sound && info.has_audio).then(|| Audio::new(which("ffplay"), path.to_path_buf(), true));
    let mut player = Player::new(source, info, audio, true);
    player.started_at(at);
    Ok(player)
}
