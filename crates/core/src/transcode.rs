//! Converting tracks to AAC with the system's encoder: `afconvert` (Apple's
//! AAC encoder, part of macOS) or `ffmpeg`, preferring its best AAC encoder.
//! Converted files are cached per bit rate under their persistent ID, so
//! each track is encoded once.

use crate::sync::{Action, Plan, Remap};
use crate::{Error, Result, Track};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Formats `afconvert` can't read.
const FFMPEG_ONLY: [&str; 6] = ["ogg", "oga", "opus", "wma", "ape", "wv"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Encoder {
    AfConvert,
    /// ffmpeg and the AAC encoder to use with it.
    Ffmpeg(String),
}

impl Encoder {
    /// The encoders installed here, best first.
    pub fn available() -> Vec<Encoder> {
        let mut found = Vec::new();
        if cfg!(target_os = "macos") && Path::new("/usr/bin/afconvert").exists() {
            found.push(Encoder::AfConvert);
        }
        if let Ok(out) = Command::new("ffmpeg")
            .args(["-hide_banner", "-encoders"])
            .output()
        {
            let list = String::from_utf8_lossy(&out.stdout);
            let has = |name: &str| list.split_whitespace().any(|w| w == name);
            if let Some(enc) = ["libfdk_aac", "aac_at", "aac"].into_iter().find(|e| has(e)) {
                found.push(Encoder::Ffmpeg(enc.into()));
            }
        }
        found
    }

    pub fn describe(&self) -> String {
        match self {
            Encoder::AfConvert => "afconvert (Apple AAC)".into(),
            Encoder::Ffmpeg(enc) => format!("ffmpeg ({enc})"),
        }
    }

    /// The best of `encoders` that can read `source`.
    pub fn pick<'a>(encoders: &'a [Encoder], source: &Path) -> Option<&'a Encoder> {
        let ext = source
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let ffmpeg_only = FFMPEG_ONLY.contains(&ext.as_str());
        encoders
            .iter()
            .find(|e| !(ffmpeg_only && **e == Encoder::AfConvert))
    }

    /// Encodes `source` to AAC at `kbps` into `dest` (an .m4a file). Writes to
    /// a temporary file first, so `dest` is never left half-written.
    pub fn convert(
        &self,
        source: &Path,
        dest: &Path,
        kbps: u32,
        sample_rate: Option<u32>,
    ) -> Result<()> {
        if let Some(dir) = dest.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = dest.with_extension("part.m4a");
        // AAC goes up to 48 kHz; resample higher rates to their base rate.
        let resample =
            sample_rate
                .filter(|&r| r > 48_000)
                .map(|r| if r % 44_100 == 0 { 44_100 } else { 48_000 });
        let mut cmd;
        match self {
            Encoder::AfConvert => {
                let format = match resample {
                    Some(r) => format!("aac@{r}"),
                    None => "aac".into(),
                };
                cmd = Command::new("/usr/bin/afconvert");
                // -s 2: constrained VBR, as iTunes' own converter.
                cmd.args(["-f", "m4af", "-d", &format, "-s", "2", "-q", "127", "-b"])
                    .arg((kbps * 1000).to_string())
                    .arg(source)
                    .arg(&tmp);
            }
            Encoder::Ffmpeg(enc) => {
                cmd = Command::new("ffmpeg");
                cmd.args(["-nostdin", "-hide_banner", "-v", "error", "-y", "-i"])
                    .arg(source)
                    .args(["-map", "0:a:0", "-c:a", enc, "-b:a", &format!("{kbps}k")]);
                if let Some(r) = resample {
                    cmd.args(["-ar", &r.to_string()]);
                }
                cmd.args(["-f", "ipod"]).arg(&tmp);
            }
        }
        let out = cmd.output()?;
        if !out.status.success() {
            let _ = std::fs::remove_file(&tmp);
            let msg = String::from_utf8_lossy(&out.stderr);
            let msg = msg.trim();
            return Err(Error::format(format!(
                "{} failed on {}: {}",
                self.describe(),
                source.display(),
                if msg.is_empty() { "no message" } else { msg }
            )));
        }
        std::fs::rename(&tmp, dest)?;
        Ok(())
    }
}

/// One track to convert.
#[derive(Debug, Clone)]
pub struct Job<'a> {
    pub track: &'a Track,
    pub source: PathBuf,
    pub dest: PathBuf,
    pub kbps: u32,
}

/// The conversions a plan still needs, and how many are already cached.
pub fn jobs<'a>(plan: &Plan<'a>, cache: &Path, remap: &Remap) -> (Vec<Job<'a>>, usize) {
    let mut todo = Vec::new();
    let mut cached = 0;
    for item in plan.converted() {
        let (Action::Convert { kbps }, Some(location)) = (item.action, &item.track.location) else {
            continue;
        };
        let source = remap.apply(location);
        let dest = cached_path(cache, item.track, kbps);
        if is_fresh(&dest, &source) {
            cached += 1;
        } else {
            todo.push(Job {
                track: item.track,
                source,
                dest,
                kbps,
            });
        }
    }
    (todo, cached)
}

/// Runs `jobs` on `threads` threads, calling `done` after each with the
/// number finished so far. When `done` returns false, no new jobs start.
pub fn run(
    jobs: &[Job],
    encoders: &[Encoder],
    threads: usize,
    done: impl Fn(usize, &Job, std::result::Result<(), String>) -> bool + Sync,
) {
    let next = AtomicUsize::new(0);
    let finished = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    std::thread::scope(|s| {
        for _ in 0..threads.clamp(1, jobs.len().max(1)) {
            s.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    let Some(job) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) else {
                        break;
                    };
                    let result = match Encoder::pick(encoders, &job.source) {
                        Some(enc) => enc
                            .convert(&job.source, &job.dest, job.kbps, job.track.sample_rate)
                            .map_err(|e| e.to_string()),
                        None => Err(format!(
                            "no encoder here reads {} (install ffmpeg)",
                            job.source.display()
                        )),
                    };
                    if !done(finished.fetch_add(1, Ordering::Relaxed) + 1, job, result) {
                        stop.store(true, Ordering::Relaxed);
                    }
                }
            });
        }
    });
}

/// Threads to convert with by default: one per core.
pub fn default_threads() -> usize {
    std::thread::available_parallelism().map_or(2, |n| n.get())
}

/// What a device plays: the largest picture, and the H.264 profiles and
/// level it accepts. Videos that already fit are only rewrapped; the rest
/// are re-encoded to `encode_profile` at `encode_level`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoTarget {
    /// The cache folder for videos made for this target.
    pub name: &'static str,
    pub max: (u32, u32),
    /// H.264 profiles played, as ffprobe names them.
    pub profiles: &'static [&'static str],
    /// Highest level, times ten (30 is level 3.0).
    pub level: u32,
    pub encode_profile: &'static str,
    pub encode_level: &'static str,
    /// Peak video bit rate when re-encoding, kbit/s.
    pub max_kbps: u32,
}

impl VideoTarget {
    /// The first iPod touch and iPhone, the iPhone 3G and 3GS, the iPod
    /// video: 640x480 Baseline 3.0 (their screens are 480x320 or smaller).
    pub const SD: VideoTarget = VideoTarget {
        name: "video",
        max: (640, 480),
        profiles: &["Baseline", "Constrained Baseline"],
        level: 30,
        encode_profile: "baseline",
        encode_level: "3.0",
        max_kbps: 1500,
    };
    /// iPhone 4, iPod touch 4, first iPad: 720p Main 3.1.
    pub const HD720: VideoTarget = VideoTarget {
        name: "video-720p",
        max: (1280, 720),
        profiles: &["Baseline", "Constrained Baseline", "Main"],
        level: 31,
        encode_profile: "main",
        encode_level: "3.1",
        max_kbps: 4000,
    };
    /// iPhone 4S, iPad 2 and later: 1080p High 4.1.
    pub const HD1080: VideoTarget = VideoTarget {
        name: "video-1080p",
        max: (1920, 1080),
        profiles: &["Baseline", "Constrained Baseline", "Main", "High"],
        level: 41,
        encode_profile: "high",
        encode_level: "4.1",
        max_kbps: 8000,
    };

    /// For a device by its product type ("iPad4,1", "iPod1,1").
    pub fn for_product(product: &str) -> VideoTarget {
        let (family, major) = product
            .split_once(|c: char| c.is_ascii_digit())
            .map(|(f, _)| {
                let digits: String = product[f.len()..]
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .collect();
                (f, digits.parse::<u32>().unwrap_or(0))
            })
            .unwrap_or((product, 0));
        match (family, major) {
            ("iPhone", 0..=2) | ("iPod", 0..=3) => VideoTarget::SD,
            ("iPhone", 3) | ("iPod", 4) | ("iPad", 1) => VideoTarget::HD720,
            ("iPhone" | "iPod" | "iPad", _) => VideoTarget::HD1080,
            // Classic iPods and anything unknown.
            _ => VideoTarget::SD,
        }
    }
}

/// Where the device-ready copy of a video lives.
pub fn video_path(cache: &Path, track: &Track, target: VideoTarget) -> PathBuf {
    cache
        .join(target.name)
        .join(format!("{:016X}.m4v", track.persistent_id))
}

/// Videos a plan still needs prepared, and how many are already cached.
pub fn video_jobs<'a>(
    plan: &Plan<'a>,
    cache: &Path,
    remap: &Remap,
    target: VideoTarget,
) -> (Vec<Job<'a>>, usize) {
    let mut todo = Vec::new();
    let mut cached = 0;
    for item in plan.videos() {
        let Some(location) = &item.track.location else {
            continue;
        };
        let source = remap.apply(location);
        let dest = video_path(cache, item.track, target);
        if is_fresh(&dest, &source) {
            cached += 1;
        } else {
            todo.push(Job {
                track: item.track,
                source,
                dest,
                kbps: 0,
            });
        }
    }
    (todo, cached)
}

/// What a video file holds, from ffprobe.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Streams {
    /// Codec, profile, level and size of the first video stream.
    video: Option<(String, String, u32, u32, u32)>,
    /// Codec and profile of the first audio stream.
    audio: Option<(String, String)>,
    /// Audio channels and sample rate.
    pub channels: u32,
    pub sample_rate: u32,
    /// Picture size.
    pub width: u32,
    pub height: u32,
}

impl Streams {
    fn video_fits(&self, target: VideoTarget) -> bool {
        self.video
            .as_ref()
            .is_some_and(|(codec, profile, level, w, h)| {
                codec == "h264"
                    && target.profiles.contains(&profile.as_str())
                    && *level <= target.level
                    && *w <= target.max.0
                    && *h <= target.max.1
            })
    }

    fn audio_fits(&self) -> bool {
        self.audio
            .as_ref()
            .is_none_or(|(codec, profile)| codec == "aac" && profile == "LC")
    }
}

pub fn probe(source: &Path) -> Result<Streams> {
    let run = |select: &str, entries: &str| -> Result<String> {
        let out = Command::new("ffprobe")
            .args(["-v", "error", "-select_streams", select, "-show_entries"])
            .arg(format!("stream={entries}"))
            .args(["-of", "csv=p=0"])
            .arg(source)
            .output()?;
        if !out.status.success() {
            return Err(Error::format(format!(
                "ffprobe couldn't read {}",
                source.display()
            )));
        }
        Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .next()
            .unwrap_or("")
            .to_owned())
    };
    let video = run("v:0", "codec_name,profile,level,width,height")?;
    let audio = run("a:0", "codec_name,profile,sample_rate,channels")?;
    Ok(parse_probe(&video, &audio))
}

fn parse_probe(video: &str, audio: &str) -> Streams {
    let video: Vec<&str> = video.split(',').collect();
    let audio: Vec<&str> = audio.split(',').collect();
    let num = |s: Option<&&str>| s.and_then(|s| s.trim().parse().ok()).unwrap_or(0);
    let video = (video.len() >= 5).then(|| {
        // ffprobe prints fields in its own order: codec, profile,
        // width, height, level.
        (
            video[0].to_owned(),
            video[1].to_owned(),
            num(video.get(4)),
            num(video.get(2)),
            num(video.get(3)),
        )
    });
    // Audio: codec, profile, sample rate, channels.
    Streams {
        width: video.as_ref().map_or(0, |v| v.3),
        height: video.as_ref().map_or(0, |v| v.4),
        video,
        audio: (audio.len() >= 2 && !audio[0].is_empty())
            .then(|| (audio[0].to_owned(), audio[1].to_owned())),
        sample_rate: num(audio.get(2)),
        channels: num(audio.get(3)),
    }
}

/// Makes `source` playable on the device as an .m4v at `dest`: H.264 the
/// `target` plays, AAC-LC audio. Streams that already fit are copied as
/// they are; the rest are re-encoded (x264, or Apple's encoder through
/// ffmpeg when x264 is missing). Needs ffmpeg.
pub fn prepare_video(source: &Path, dest: &Path, target: VideoTarget) -> Result<()> {
    let streams = probe(source)?;
    if streams.video.is_none() {
        return Err(Error::format(format!("{} has no video", source.display())));
    }
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = dest.with_extension("part.m4v");
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-nostdin", "-hide_banner", "-v", "error", "-y", "-i"])
        .arg(source)
        .args(["-map", "0:v:0", "-map", "0:a:0?"]);
    if streams.video_fits(target) {
        cmd.args(["-c:v", "copy"]);
    } else {
        let (w, h) = target.max;
        // Fit within the target, keep the aspect ratio, even dimensions.
        cmd.arg("-vf").arg(format!(
            "scale='min({w},iw)':'min({h},ih)':force_original_aspect_ratio=decrease,scale=trunc(iw/2)*2:trunc(ih/2)*2"
        ));
        let max = target.max_kbps;
        if video_encoders().contains(&"libx264") {
            cmd.args(["-c:v", "libx264", "-preset", "medium", "-crf", "23"])
                .arg("-maxrate")
                .arg(format!("{max}k"))
                .arg("-bufsize")
                .arg(format!("{}k", max * 2));
        } else {
            cmd.args(["-c:v", "h264_videotoolbox", "-b:v"])
                .arg(format!("{}k", max * 4 / 5));
        }
        cmd.args([
            "-profile:v",
            target.encode_profile,
            "-level",
            target.encode_level,
            "-pix_fmt",
            "yuv420p",
        ]);
    }
    if streams.audio_fits() {
        cmd.args(["-c:a", "copy"]);
    } else {
        cmd.args(["-c:a", "aac", "-b:a", "160k", "-ac", "2", "-ar", "48000"]);
    }
    cmd.args(["-movflags", "+faststart", "-f", "ipod"])
        .arg(&tmp);
    let out = cmd
        .output()
        .map_err(|e| Error::format(format!("ffmpeg: {e} (is it installed?)")))?;
    if !out.status.success() {
        let _ = std::fs::remove_file(&tmp);
        return Err(Error::format(format!(
            "ffmpeg failed on {}: {}",
            source.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    std::fs::rename(&tmp, dest)?;
    Ok(())
}

/// A frame from a minute in (or a tenth of the way, for short videos) as
/// a JPEG, for a video without cover art.
pub fn video_frame(source: &Path, duration_ms: u32) -> Option<Vec<u8>> {
    let at = (f64::from(duration_ms) / 1000.0 / 10.0).min(60.0);
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-v", "error", "-ss"])
        .arg(format!("{at:.2}"))
        .arg("-i")
        .arg(source)
        .args([
            "-frames:v",
            "1",
            "-vf",
            "scale='min(640,iw)':-2",
            "-f",
            "image2",
            "-c:v",
            "mjpeg",
            "-q:v",
            "3",
            "pipe:1",
        ])
        .output()
        .ok()?;
    (out.status.success() && out.stdout.starts_with(&[0xFF, 0xD8])).then_some(out.stdout)
}

fn video_encoders() -> Vec<&'static str> {
    let Ok(out) = Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
    else {
        return Vec::new();
    };
    let list = String::from_utf8_lossy(&out.stdout);
    ["libx264", "h264_videotoolbox"]
        .into_iter()
        .filter(|e| list.split_whitespace().any(|w| w == *e))
        .collect()
}

/// Where the converted copy of `track` at `kbps` lives.
pub fn cached_path(cache: &Path, track: &Track, kbps: u32) -> PathBuf {
    cache
        .join(format!("aac-{kbps}"))
        .join(format!("{:016X}.m4a", track.persistent_id))
}

/// Whether a cached copy exists and is no older than its source.
pub fn is_fresh(cached: &Path, source: &Path) -> bool {
    let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    match (mtime(cached), mtime(source)) {
        (Some(c), Some(s)) => c >= s,
        (Some(_), None) => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_which_videos_fit() {
        let sd = VideoTarget::SD;
        let s = parse_probe("h264,Constrained Baseline,640,360,30", "aac,LC,48000,2");
        assert!(s.video_fits(sd) && s.audio_fits());
        assert_eq!((s.sample_rate, s.channels, s.width), (48_000, 2, 640));
        let hd = parse_probe("h264,High,1920,1080,40", "aac,LC");
        assert!(!hd.video_fits(sd));
        // The iPad takes 1080p High 4.0 as it is.
        assert!(hd.video_fits(VideoTarget::HD1080));
        assert!(!hd.video_fits(VideoTarget::HD720));
        let ac3 = parse_probe("h264,Baseline,480,320,30", "ac3,");
        assert!(ac3.video_fits(sd) && !ac3.audio_fits());
        let silent = parse_probe("mpeg4,Simple Profile,320,240,1", "");
        assert!(!silent.video_fits(sd) && silent.audio_fits());
        assert_eq!(VideoTarget::for_product("iPod1,1"), VideoTarget::SD);
        assert_eq!(VideoTarget::for_product("iPhone2,1"), VideoTarget::SD);
        assert_eq!(VideoTarget::for_product("iPhone3,1"), VideoTarget::HD720);
        assert_eq!(VideoTarget::for_product("iPad4,1"), VideoTarget::HD1080);
        assert_eq!(VideoTarget::for_product("iPhone7,2"), VideoTarget::HD1080);
        assert_eq!(VideoTarget::for_product("iPod video"), VideoTarget::SD);
    }

    /// Encodes a short test clip; needs ffmpeg.
    #[test]
    #[ignore = "needs ffmpeg"]
    fn prepares_a_video() {
        let dir = std::env::temp_dir().join(format!("bt-video-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("hd.mkv");
        let ok = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=1280x720:rate=30:duration=1",
            ])
            .args([
                "-f",
                "lavfi",
                "-i",
                "sine=duration=1",
                "-c:v",
                "libx264",
                "-profile:v",
                "high",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "libopus",
            ])
            .arg(&src)
            .status()
            .unwrap();
        assert!(ok.success());
        let dest = dir.join("out.m4v");
        prepare_video(&src, &dest, VideoTarget::SD).unwrap();
        let s = probe(&dest).unwrap();
        assert!(s.video_fits(VideoTarget::SD) && s.audio_fits(), "{s:?}");
        assert!(video_frame(&dest, 1000).is_some());
        assert_eq!(s.video.as_ref().map(|v| (v.3, v.4)), Some((640, 360)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn picks_an_encoder_that_reads_the_source() {
        let both = [Encoder::AfConvert, Encoder::Ffmpeg("aac".into())];
        assert_eq!(Encoder::pick(&both, Path::new("a.flac")), Some(&both[0]));
        assert_eq!(Encoder::pick(&both, Path::new("a.OGG")), Some(&both[1]));
        assert_eq!(Encoder::pick(&both[..1], Path::new("a.opus")), None);
        let t = Track {
            persistent_id: 0xAB,
            ..Track::default()
        };
        assert_eq!(
            cached_path(Path::new("/c"), &t, 256),
            Path::new("/c/aac-256/00000000000000AB.m4a")
        );
    }
}
