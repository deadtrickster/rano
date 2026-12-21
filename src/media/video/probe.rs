//! What ffprobe says about a video: its size, rate, length, and whether it has sound.

use std::path::{Path, PathBuf};

/// A frame dimension a video may claim; the canvas allocation is `width * height * 3`.
const MAX_DIM: u32 = 16384;
/// A frame rate a video may claim: `1.0 / fps` goes to `Duration::from_secs_f64`, which panics
/// on a value that overflows, and anything outside this is not a clock.
const MIN_FPS: f64 = 0.1;
const MAX_FPS: f64 = 1000.0;

#[derive(Debug, Clone, PartialEq)]
pub struct VideoInfo {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    /// Seconds; 0 when the container does not say.
    pub duration: f64,
    pub fps: f64,
    pub has_audio: bool,
}

pub fn probe(ffprobe: &Path, path: &Path) -> Result<VideoInfo, String> {
    let out = std::process::Command::new(ffprobe)
        .args(["-v", "error", "-show_entries"])
        // No stream filter: the audio streams have to come back too.
        .arg("stream=codec_type,width,height,r_frame_rate,avg_frame_rate,nb_frames,duration")
        .args(["-show_entries", "format=duration", "-of", "json"])
        .arg(path)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("{}: {e}", ffprobe.display()))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if why.is_empty() {
            "ffprobe failed".to_string()
        } else {
            why
        });
    }
    parse(&String::from_utf8_lossy(&out.stdout), path)
}

/// ffprobe's JSON, read. The first VIDEO stream, not the first stream: a file whose audio track
/// comes first is not a file without a picture.
pub fn parse(json: &str, path: &Path) -> Result<VideoInfo, String> {
    let root: serde_json::Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let streams = root["streams"].as_array().ok_or("no streams")?;
    let kind = |s: &serde_json::Value| s["codec_type"].as_str().unwrap_or("").to_string();
    let video = streams
        .iter()
        .find(|s| kind(s) == "video")
        .ok_or("no video stream")?;
    let has_audio = streams.iter().any(|s| kind(s) == "audio");
    // ffprobe's JSON is the file's own claim about itself: a dimension reaches the canvas
    // allocation (`width * height * 3`) and a rate reaches `Duration::from_secs_f64(1.0 / fps)`,
    // which panics on a value that overflows. Clamp both to what a video can be.
    let width = (number(&video["width"]).ok_or("no width")? as u32).clamp(1, MAX_DIM);
    let height = (number(&video["height"]).ok_or("no height")? as u32).clamp(1, MAX_DIM);
    // The average rate is a better clock than the nominal one, often a guess on variable rates.
    let fps = rate(&video["avg_frame_rate"])
        .or_else(|| rate(&video["r_frame_rate"]))
        .filter(|f| *f > 0.0)
        .map(|f| f.clamp(MIN_FPS, MAX_FPS))
        .unwrap_or(25.0);
    let duration = number(&video["duration"])
        .filter(|d| *d > 0.0)
        .or_else(|| number(&root["format"]["duration"]).filter(|d| *d > 0.0))
        .or_else(|| number(&video["nb_frames"]).map(|n| n / fps))
        .unwrap_or(0.0);
    Ok(VideoInfo {
        path: path.to_path_buf(),
        width,
        height,
        duration,
        fps,
        has_audio,
    })
}

/// A number either way ffprobe spells it: `width` is a JSON number, `duration` a string.
fn number(v: &serde_json::Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

/// `"30000/1001"`, `"25"`; `None` for `0/0`, `N/A` and a zero denominator.
pub fn rate(v: &serde_json::Value) -> Option<f64> {
    let s = v.as_str()?;
    let r = match s.split_once('/') {
        Some((n, d)) => {
            let d: f64 = d.parse().ok()?;
            if d == 0.0 {
                return None;
            }
            n.parse::<f64>().ok()? / d
        }
        None => s.parse().ok()?,
    };
    (r.is_finite() && r > 0.0).then_some(r)
}

/// `1:02:03`, or `2:03` under an hour.
pub fn format_time(seconds: f64) -> String {
    let s = if seconds.is_finite() && seconds > 0.0 {
        seconds as u64
    } else {
        0
    };
    let (h, m, s) = (s / 3600, (s % 3600) / 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_rate_is_read_in_either_form_and_unknowns_are_none() {
        assert!((rate(&json!("30000/1001")).unwrap() - 29.97).abs() < 0.001);
        assert_eq!(rate(&json!("25/1")), Some(25.0));
        assert_eq!(rate(&json!("25")), Some(25.0));
        for unknown in [
            json!("0/0"),
            json!("N/A"),
            json!(""),
            json!("25/0"),
            json!(null),
        ] {
            assert_eq!(rate(&unknown), None, "{unknown}");
        }
    }

    #[test]
    fn the_first_video_stream_is_chosen_and_sound_is_noticed() {
        let j = r#"{"streams":[
            {"codec_type":"audio"},
            {"codec_type":"video","width":1920,"height":1080,"avg_frame_rate":"0/0",
             "r_frame_rate":"30/1","nb_frames":"300"}],
            "format":{"duration":"N/A"}}"#;
        let i = parse(j, Path::new("a.mkv")).unwrap();
        assert_eq!((i.width, i.height), (1920, 1080));
        assert_eq!(i.fps, 30.0, "the nominal rate when the average is unknown");
        assert_eq!(
            i.duration, 10.0,
            "frames over rate when nothing states a length"
        );
        assert!(i.has_audio);
        let j = r#"{"streams":[{"codec_type":"video","width":64,"height":48,"duration":"2.5"}]}"#;
        let i = parse(j, Path::new("b.mp4")).unwrap();
        assert_eq!((i.fps, i.duration, i.has_audio), (25.0, 2.5, false));
        assert!(parse(r#"{"streams":[{"codec_type":"audio"}]}"#, Path::new("c")).is_err());
        assert!(parse("not json", Path::new("c")).is_err());
    }

    #[test]
    fn times_format_with_hours_only_when_needed() {
        assert_eq!(format_time(0.0), "0:00");
        assert_eq!(format_time(123.0), "2:03");
        assert_eq!(format_time(3661.0), "1:01:01");
        assert_eq!(format_time(-5.0), "0:00");
        assert_eq!(format_time(f64::NAN), "0:00");
    }
}
