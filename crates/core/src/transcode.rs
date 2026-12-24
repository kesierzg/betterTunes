//! Converting tracks to AAC (or MP3) with the system's encoder: `afconvert` (Apple's
//! AAC encoder, part of macOS) or `ffmpeg`, preferring its best AAC encoder.
//! Converted files are cached per format and bit rate under their persistent ID, so
//! each track is encoded once.

use crate::sync::{Action, Encoding, Plan, Remap};
use crate::{Error, Result, Track};
use std::collections::HashMap;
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

    /// The best of `encoders` that can read `source` and make `to`.
    pub fn pick<'a>(encoders: &'a [Encoder], source: &Path, to: Encoding) -> Option<&'a Encoder> {
        let ext = source
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let ffmpeg_only =
            FFMPEG_ONLY.contains(&ext.as_str()) || matches!(to, Encoding::Mp3(_));
        encoders
            .iter()
            .find(|e| !(ffmpeg_only && **e == Encoder::AfConvert))
    }

    /// Encodes `source` into `dest` (named by [`cached_path`]). Writes to a
    /// temporary file first, so `dest` is never left half-written.
    pub fn convert(
        &self,
        source: &Path,
        dest: &Path,
        to: Encoding,
        sample_rate: Option<u32>,
    ) -> Result<()> {
        if let Some(dir) = dest.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = dest.with_extension(format!("part.{}", to.extension()));
        let resample = to.resampled(sample_rate);
        let mut cmd;
        match (self, to) {
            (Encoder::AfConvert, Encoding::Mp3(_)) => {
                return Err(Error::format("afconvert can't make MP3; install ffmpeg"));
            }
            (Encoder::AfConvert, Encoding::Alac16) => {
                // Flag 1: from 16-bit samples.
                let format = match resample {
                    Some(rate) => format!("alac@{rate}/1"),
                    None => "alac/1".into(),
                };
                cmd = Command::new("/usr/bin/afconvert");
                cmd.args(["-f", "m4af", "-d", &format])
                    .arg(source)
                    .arg(&tmp);
            }
            (Encoder::Ffmpeg(_), Encoding::Alac16) => {
                cmd = Command::new("ffmpeg");
                cmd.args(["-nostdin", "-hide_banner", "-v", "error", "-y", "-i"])
                    .arg(source)
                    .args(["-map", "0:a:0", "-c:a", "alac", "-sample_fmt", "s16p"]);
                if let Some(r) = resample {
                    cmd.args(["-ar", &r.to_string()]);
                }
                cmd.args(["-f", "ipod"]).arg(&tmp);
            }
            (Encoder::AfConvert, Encoding::Aac(kbps)) => {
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
            (Encoder::Ffmpeg(enc), Encoding::Aac(kbps) | Encoding::Mp3(kbps)) => {
                let (enc, container) = match to {
                    Encoding::Mp3(_) => ("libmp3lame", "mp3"),
                    _ => (enc.as_str(), "ipod"),
                };
                cmd = Command::new("ffmpeg");
                cmd.args(["-nostdin", "-hide_banner", "-v", "error", "-y", "-i"])
                    .arg(source)
                    .args(["-map", "0:a:0", "-c:a", enc, "-b:a", &format!("{kbps}k")]);
                if let Some(r) = resample {
                    cmd.args(["-ar", &r.to_string()]);
                }
                cmd.args(["-f", container]).arg(&tmp);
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
    /// Not used for videos.
    pub to: Encoding,
}

/// The conversions a plan still needs, and how many are already cached.
pub fn jobs<'a>(plan: &Plan<'a>, cache: &Path, remap: &Remap) -> (Vec<Job<'a>>, usize) {
    let mut todo = Vec::new();
    let mut cached = 0;
    for item in plan.converted() {
        let (Action::Convert { to }, Some(location)) = (item.action, &item.track.location) else {
            continue;
        };
        let source = remap.apply(location);
        let dest = cached_path(cache, item.track, to);
        // A server's song may have come converted, with no original.
        if is_fresh(&dest, &source) || (item.track.remote_id.is_some() && dest.is_file()) {
            cached += 1;
        } else {
            todo.push(Job {
                track: item.track,
                source,
                dest,
                to,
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
                    let result = match Encoder::pick(encoders, &job.source, job.to) {
                        Some(enc) => enc
                            .convert(&job.source, &job.dest, job.to, job.track.sample_rate)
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

    /// For a device by its product type ("iPad4,1", "iPod1,1") or the
    /// marketing name profiles keep ("iPhone 5", "iPod touch (4th
    /// generation)").
    pub fn for_product(product: &str) -> VideoTarget {
        if !product.contains(',') {
            if let Some(target) = VideoTarget::for_name(product) {
                return target;
            }
        }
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

/// Bits per sample and sample rate of a lossless file, from its header:
/// the ALAC cookie of an .m4a, the `fmt ` chunk of a WAV, the `COMM` chunk
/// of an AIFF.
pub fn pcm_format(path: &Path) -> Option<(u16, u32)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let mut head = [0u8; 12];
    f.read_exact(&mut head).ok()?;
    let be32 = |b: &[u8]| u32::from_be_bytes(b[..4].try_into().unwrap());
    let le32 = |b: &[u8]| u32::from_le_bytes(b[..4].try_into().unwrap());
    if &head[..4] == b"RIFF" && &head[8..12] == b"WAVE" {
        loop {
            let mut chunk = [0u8; 8];
            f.read_exact(&mut chunk).ok()?;
            let size = le32(&chunk[4..]);
            if &chunk[..4] == b"fmt " {
                let mut fmt = [0u8; 16];
                f.read_exact(&mut fmt).ok()?;
                return Some((u16::from_le_bytes([fmt[14], fmt[15]]), le32(&fmt[4..])));
            }
            f.seek(SeekFrom::Current(i64::from(size + size % 2))).ok()?;
        }
    }
    if &head[..4] == b"FORM" && matches!(&head[8..12], b"AIFF" | b"AIFC") {
        loop {
            let mut chunk = [0u8; 8];
            f.read_exact(&mut chunk).ok()?;
            let size = be32(&chunk[4..]);
            if &chunk[..4] == b"COMM" {
                let mut comm = [0u8; 18];
                f.read_exact(&mut comm).ok()?;
                let bits = u16::from_be_bytes([comm[6], comm[7]]);
                // 80-bit extended float.
                let exp = i32::from(u16::from_be_bytes([comm[8], comm[9]]) & 0x7fff);
                let mantissa = u64::from_be_bytes(comm[10..18].try_into().unwrap());
                let shift = 16383 + 63 - exp;
                let rate = if (0..64).contains(&shift) {
                    mantissa >> shift
                } else {
                    0
                };
                return Some((bits, rate as u32));
            }
            f.seek(SeekFrom::Current(i64::from(size + size % 2))).ok()?;
        }
    }
    // MP4: walk moov/trak/mdia/minf/stbl/stsd to the ALAC entry.
    f.seek(SeekFrom::Start(0)).ok()?;
    let len = f.metadata().ok()?.len();
    let mut end = len;
    let mut at = 0u64;
    for want in [&b"moov"[..], b"trak", b"mdia", b"minf", b"stbl", b"stsd"] {
        loop {
            if at + 8 > end {
                return None;
            }
            f.seek(SeekFrom::Start(at)).ok()?;
            let mut h = [0u8; 16];
            f.read_exact(&mut h[..8]).ok()?;
            let (mut size, mut header) = (u64::from(be32(&h)), 8);
            if size == 1 {
                f.read_exact(&mut h[8..]).ok()?;
                size = u64::from_be_bytes(h[8..16].try_into().unwrap());
                header = 16;
            } else if size == 0 {
                size = end - at;
            }
            if size < header {
                return None;
            }
            if &h[4..8] == want {
                end = at + size;
                at += header;
                break;
            }
            at += size;
        }
    }
    // stsd: version and flags, entry count, then the first entry.
    let mut stsd = vec![0u8; usize::try_from((end - at).min(4096)).ok()?];
    f.seek(SeekFrom::Start(at)).ok()?;
    f.read_exact(&mut stsd).ok()?;
    let entry = stsd.get(8..)?;
    if entry.get(4..8)? != b"alac" {
        return None;
    }
    // The entry's own header and audio fields take 36 bytes; the ALAC
    // cookie atom follows: size, "alac", version, frame length,
    // compatible version, bit depth, ..., sample rate at 32.
    let cookie = entry.get(36..)?;
    if cookie.get(4..8)? != b"alac" {
        return None;
    }
    let bits = u16::from(*cookie.get(17)?);
    let rate = be32(cookie.get(32..36)?);
    Some((bits, rate))
}

impl VideoTarget {
    fn for_name(name: &str) -> Option<VideoTarget> {
        if let Some(generation) = name
            .strip_prefix("iPod touch (")
            .and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|n| n.parse::<u32>().ok())
        {
            return Some(match generation {
                0..=3 => VideoTarget::SD,
                4 => VideoTarget::HD720,
                _ => VideoTarget::HD1080,
            });
        }
        if let Some(rest) = name.strip_prefix("iPhone") {
            return Some(match rest.trim() {
                "" | "3G" | "3GS" => VideoTarget::SD,
                "4" => VideoTarget::HD720,
                _ => VideoTarget::HD1080,
            });
        }
        if let Some(rest) = name.strip_prefix("iPad") {
            return Some(match rest.trim() {
                "" => VideoTarget::HD720,
                _ => VideoTarget::HD1080,
            });
        }
        None
    }
}

/// Where the device-ready copy of a video lives.
pub fn video_path(cache: &Path, track: &Track, target: VideoTarget) -> PathBuf {
    cache
        .join(target.name)
        .join(format!("{:016X}.m4v", track.persistent_id))
}

/// Sizes the plan's videos by their device copies where those are made
/// already, instead of the estimate from the original file.
pub fn use_prepared_sizes(plan: &mut Plan, cache: &Path, target: VideoTarget) {
    for item in &mut plan.items {
        if item.action == Action::Video {
            if let Ok(meta) = std::fs::metadata(video_path(cache, item.track, target)) {
                item.size = meta.len();
            }
        }
    }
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
        if is_fresh(&dest, &source) && crate::subtitles::cached_current(&dest, &source) {
            cached += 1;
        } else {
            todo.push(Job {
                track: item.track,
                source,
                dest,
                to: Encoding::Aac(0),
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
            // key=value lines: the CSV form's field order changed in
            // ffprobe 9.
            .args(["-of", "default=noprint_wrappers=1"])
            .arg(source)
            .output()
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => Error::format(
                    "converting videos needs ffmpeg (with ffprobe), which isn't installed: `brew install ffmpeg`",
                ),
                _ => Error::format(format!("ffprobe: {e}")),
            })?;
        if !out.status.success() {
            return Err(Error::format(format!(
                "ffprobe couldn't read {}",
                source.display()
            )));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let video = run("v:0", "codec_name,profile,level,width,height")?;
    let audio = run("a:0", "codec_name,profile,sample_rate,channels")?;
    Ok(parse_probe(&video, &audio))
}

/// Reads ffprobe's `key=value` lines for the first video and audio
/// streams.
fn parse_probe(video: &str, audio: &str) -> Streams {
    let fields = |text: &str| -> HashMap<String, String> {
        text.lines()
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
            .collect()
    };
    let (video, audio) = (fields(video), fields(audio));
    let text = |m: &HashMap<String, String>, k: &str| m.get(k).cloned().unwrap_or_default();
    let num =
        |m: &HashMap<String, String>, k: &str| m.get(k).and_then(|s| s.parse().ok()).unwrap_or(0);
    // Codec, profile, level, width, height.
    let video = video.contains_key("codec_name").then(|| {
        (
            text(&video, "codec_name"),
            text(&video, "profile"),
            num(&video, "level"),
            num(&video, "width"),
            num(&video, "height"),
        )
    });
    Streams {
        width: video.as_ref().map_or(0, |v| v.3),
        height: video.as_ref().map_or(0, |v| v.4),
        video,
        audio: audio
            .get("codec_name")
            .filter(|c| !c.is_empty())
            .map(|c| (c.clone(), text(&audio, "profile"))),
        sample_rate: num(&audio, "sample_rate"),
        channels: num(&audio, "channels"),
    }
}

/// Makes `source` playable on the device as an .m4v at `dest`: H.264 the
/// `target` plays, AAC-LC audio. Streams that already fit are copied as
/// they are; the rest are re-encoded (x264, or Apple's encoder through
/// ffmpeg when x264 is missing). Needs ffmpeg.
///
/// Text subtitles inside the video and in files beside it go in as timed
/// text tracks (see `subtitles`). A copy already made from the same video
/// only has its subtitles replaced, without encoding it again.
pub fn prepare_video(source: &Path, dest: &Path, target: VideoTarget) -> Result<()> {
    use crate::subtitles;
    let files = subtitles::files_for(source);
    let mut subs = subtitles::embedded(source);
    subs.extend(files.iter().map(|f| subtitles::from_file(f, source)));
    if is_fresh(dest, source) {
        // Made before, by a version without subtitles or with other files.
        let has_old = probe_subtitle_count(dest) > 0;
        if !subs.is_empty() || has_old {
            remux_subtitles(source, dest, &subs)?;
        }
    } else {
        encode_video(source, dest, target, &subs)?;
    }
    std::fs::write(subtitles::marker(dest), subtitles::marker_text(&files))?;
    Ok(())
}

/// How many subtitle streams a file has.
fn probe_subtitle_count(path: &Path) -> usize {
    Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "s",
            "-show_entries",
            "stream=index",
        ])
        .args(["-of", "csv=p=0"])
        .arg(path)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).lines().count())
        .unwrap_or(0)
}

/// The video's frame rate, for MicroDVD subtitles that count frames.
fn frame_rate(path: &Path) -> Option<String> {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries"])
        .args(["stream=avg_frame_rate", "-of", "csv=p=0"])
        .arg(path)
        .output()
        .ok()?;
    let rate = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let (n, d) = rate.split_once('/')?;
    let (n, d): (f64, f64) = (n.parse().ok()?, d.parse().ok()?);
    (n > 0.0 && d > 0.0).then(|| format!("{:.3}", n / d))
}

/// Adds the subtitle files as inputs of an ffmpeg command, after its
/// first inputs (`embedded_input` is the one holding the embedded
/// streams), and returns the `-map`s that pick them, to come after the
/// video's and audio's.
fn subtitle_inputs(
    cmd: &mut Command,
    subs: &[crate::subtitles::Subtitle],
    source: &Path,
    embedded_input: usize,
) -> Vec<String> {
    use crate::subtitles::Source;
    let fps = subs
        .iter()
        .any(|s| s.format == Some("microdvd"))
        .then(|| frame_rate(source))
        .flatten();
    let mut next_input = embedded_input + 1;
    let mut maps = Vec::new();
    for sub in subs {
        match &sub.source {
            Source::Embedded(n) => maps.push(format!("{embedded_input}:s:{n}")),
            Source::File(path) => {
                if let Some(charset) = sub.charset {
                    cmd.args(["-sub_charenc", charset]);
                }
                if let Some(format) = sub.format {
                    cmd.args(["-f", format]);
                    if format == "microdvd" {
                        if let Some(fps) = &fps {
                            cmd.args(["-subfps", fps]);
                        }
                    }
                }
                cmd.arg("-i").arg(path);
                maps.push(format!("{next_input}:0"));
                next_input += 1;
            }
        }
    }
    maps
}

fn add_maps(cmd: &mut Command, maps: &[String]) {
    for m in maps {
        cmd.args(["-map", m]);
    }
}

/// Output options for the subtitle tracks: timed text, with languages and
/// titles, none shown unless chosen.
fn subtitle_outputs(cmd: &mut Command, subs: &[crate::subtitles::Subtitle]) {
    if subs.is_empty() {
        return;
    }
    cmd.args(["-c:s", "mov_text", "-disposition:s", "0"]);
    for (i, sub) in subs.iter().enumerate() {
        if let Some(lang) = &sub.language {
            cmd.arg(format!("-metadata:s:s:{i}"))
                .arg(format!("language={lang}"));
        }
        if let Some(title) = &sub.title {
            // MP4 keeps a track's name as its handler name.
            cmd.arg(format!("-metadata:s:s:{i}"))
                .arg(format!("handler_name={title}"));
        }
    }
}

/// Replaces the subtitles of a copy made before: its video and audio are
/// copied as they are.
fn remux_subtitles(source: &Path, dest: &Path, subs: &[crate::subtitles::Subtitle]) -> Result<()> {
    use crate::subtitles::Source;
    let tmp = dest.with_extension("part.m4v");
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-nostdin", "-hide_banner", "-v", "error", "-y", "-i"])
        .arg(dest);
    let embedded = subs.iter().any(|s| matches!(s.source, Source::Embedded(_)));
    let mut inputs_before_files = 0;
    if embedded {
        cmd.arg("-i").arg(source);
        inputs_before_files = 1;
    }
    let maps = subtitle_inputs(&mut cmd, subs, source, inputs_before_files);
    cmd.args(["-map", "0:v", "-map", "0:a?"]);
    add_maps(&mut cmd, &maps);
    cmd.args(["-c:v", "copy", "-c:a", "copy"]);
    subtitle_outputs(&mut cmd, subs);
    cmd.args(["-movflags", "+faststart", "-f", "ipod"])
        .arg(&tmp);
    run_ffmpeg(cmd, source, &tmp)?;
    std::fs::rename(&tmp, dest)?;
    Ok(())
}

fn run_ffmpeg(mut cmd: Command, source: &Path, tmp: &Path) -> Result<()> {
    let out = cmd
        .output()
        .map_err(|e| Error::format(format!("ffmpeg: {e} (is it installed?)")))?;
    if !out.status.success() {
        let _ = std::fs::remove_file(tmp);
        return Err(Error::format(format!(
            "ffmpeg failed on {}: {}",
            source.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(())
}

fn encode_video(
    source: &Path,
    dest: &Path,
    target: VideoTarget,
    subs: &[crate::subtitles::Subtitle],
) -> Result<()> {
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
        .arg(source);
    let maps = subtitle_inputs(&mut cmd, subs, source, 0);
    cmd.args(["-map", "0:v:0", "-map", "0:a:0?"]);
    add_maps(&mut cmd, &maps);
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
    subtitle_outputs(&mut cmd, subs);
    cmd.args(["-movflags", "+faststart", "-f", "ipod"])
        .arg(&tmp);
    run_ffmpeg(cmd, source, &tmp)?;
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

/// Where the converted copy of `track` lives.
pub fn cached_path(cache: &Path, track: &Track, to: Encoding) -> PathBuf {
    let folder = match to {
        // "alac-16" held copies kept at 48 kHz.
        Encoding::Alac16 => "alac-16-44".to_owned(),
        Encoding::Aac(kbps) => format!("aac-{kbps}"),
        Encoding::Mp3(kbps) => format!("mp3-{kbps}"),
    };
    cache
        .join(folder)
        .join(format!("{:016X}.{}", track.persistent_id, to.extension()))
}

/// What an MP3 or raw (ADTS) AAC file holds, by walking its frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frames {
    pub mp3: bool,
    pub sample_rate: u32,
    pub duration_ms: u64,
}

impl Frames {
    /// `None` when it's neither. Counts whole frames only, so a file cut
    /// short shows by its length.
    pub fn read(mut bytes: &[u8]) -> Option<Frames> {
        if let [b'I', b'D', b'3', _, _, _, a, b, c, d, ..] = *bytes {
            let size = [a, b, c, d].iter().fold(0, |n, &b| n << 7 | usize::from(b & 0x7F));
            bytes = bytes.get(10 + size..)?;
        }
        let first = Self::frame(bytes)?;
        let mut samples = 0u64;
        while let Some((mp3, rate, length, count)) = Self::frame(bytes) {
            if (mp3, rate) != (first.0, first.1) || length > bytes.len() {
                break;
            }
            samples += count;
            bytes = &bytes[length..];
        }
        (samples > 0).then(|| Frames {
            mp3: first.0,
            sample_rate: first.1,
            duration_ms: samples * 1000 / u64::from(first.1),
        })
    }

    /// The frame `b` starts with: whether it's MP3, its sample rate, its
    /// length in bytes and its samples.
    fn frame(b: &[u8]) -> Option<(bool, u32, usize, u64)> {
        let &[0xFF, b1, b2, b3, b4, b5, b6, ..] = b else {
            return None;
        };
        if b1 & 0xF6 == 0xF0 {
            const RATES: [u32; 13] = [
                96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000,
                11_025, 8_000, 7_350,
            ];
            let rate = *RATES.get(usize::from(b2 >> 2 & 15))?;
            let length =
                usize::from(b3 & 3) << 11 | usize::from(b4) << 3 | usize::from(b5 >> 5);
            return (length > 7).then_some((false, rate, length, 1024 * u64::from((b6 & 3) + 1)));
        }
        // Layer III of MPEG-1, -2 or -2.5.
        if b1 & 0xE6 != 0xE2 {
            return None;
        }
        const V1: [usize; 15] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
        const V2: [usize; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
        let (rates, divide, samples) = match b1 >> 3 & 3 {
            3 => (V1, 1, 1152),
            2 => (V2, 2, 576),
            0 => (V2, 4, 576),
            _ => return None,
        };
        let kbps = *rates.get(usize::from(b2 >> 4)).filter(|&&k| k > 0)?;
        let rate = [44_100, 48_000, 32_000].get(usize::from(b2 >> 2 & 3))? / divide;
        let padding = usize::from(b2 >> 1 & 1);
        let length = samples / 8 * kbps * 1000 / rate as usize + padding;
        Some((true, rate, length, samples as u64))
    }
}

/// Puts raw (ADTS) AAC into an .m4a, without encoding it again.
pub fn wrap_aac(source: &Path, dest: &Path) -> Result<()> {
    let tmp = dest.with_extension("part.m4a");
    let mut cmd;
    if cfg!(target_os = "macos") && Path::new("/usr/bin/afconvert").exists() {
        cmd = Command::new("/usr/bin/afconvert");
        cmd.args(["-f", "m4af", "-d", "0"]).arg(source).arg(&tmp);
    } else {
        cmd = Command::new("ffmpeg");
        cmd.args(["-nostdin", "-v", "error", "-y", "-i"]).arg(source);
        cmd.args(["-c", "copy", "-f", "ipod"]).arg(&tmp);
    }
    let out = cmd.output()?;
    if !out.status.success() {
        let _ = std::fs::remove_file(&tmp);
        let why = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(Error::format(format!("couldn't make an .m4a: {why}")));
    }
    std::fs::rename(&tmp, dest)?;
    Ok(())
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
        let v = |codec: &str, profile: &str, w: u32, h: u32, level: u32| {
            format!("codec_name={codec}\nprofile={profile}\nlevel={level}\nwidth={w}\nheight={h}\n")
        };
        let s = parse_probe(
            &v("h264", "Constrained Baseline", 640, 360, 30),
            "codec_name=aac\nprofile=LC\nsample_rate=48000\nchannels=2\n",
        );
        assert!(s.video_fits(sd) && s.audio_fits());
        assert_eq!((s.sample_rate, s.channels, s.width), (48_000, 2, 640));
        let hd = parse_probe(
            &v("h264", "High", 1920, 1080, 40),
            "codec_name=aac\nprofile=LC",
        );
        assert!(!hd.video_fits(sd));
        // The iPad takes 1080p High 4.0 as it is.
        assert!(hd.video_fits(VideoTarget::HD1080));
        assert!(!hd.video_fits(VideoTarget::HD720));
        let ac3 = parse_probe(
            &v("h264", "Baseline", 480, 320, 30),
            "codec_name=ac3\nprofile=unknown",
        );
        assert!(ac3.video_fits(sd) && !ac3.audio_fits());
        let silent = parse_probe(&v("mpeg4", "Simple Profile", 320, 240, 1), "");
        assert!(!silent.video_fits(sd) && silent.audio_fits());
        assert_eq!(VideoTarget::for_product("iPod1,1"), VideoTarget::SD);
        assert_eq!(VideoTarget::for_product("iPhone2,1"), VideoTarget::SD);
        assert_eq!(VideoTarget::for_product("iPhone3,1"), VideoTarget::HD720);
        assert_eq!(VideoTarget::for_product("iPad4,1"), VideoTarget::HD1080);
        assert_eq!(VideoTarget::for_product("iPhone7,2"), VideoTarget::HD1080);
        assert_eq!(VideoTarget::for_product("iPod video"), VideoTarget::SD);
    }

    #[test]
    #[ignore = "needs ffmpeg"]
    fn reads_bit_depth_and_rate_and_makes_16_bit_alac() {
        let dir = std::env::temp_dir().join(format!("bt-pcm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let make = |name: &str, args: &[&str]| {
            let path = dir.join(name);
            let ok = Command::new("ffmpeg")
                .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
                .arg("sine=f=440:sample_rate=96000")
                .args(["-t", "1", "-ac", "2"])
                .args(args)
                .arg(&path)
                .status()
                .unwrap()
                .success();
            assert!(ok);
            path
        };
        let wav = make("a.wav", &["-c:a", "pcm_s24le"]);
        let aiff = make("a.aiff", &["-c:a", "pcm_s16be", "-ar", "44100"]);
        let alac = make("a.m4a", &["-c:a", "alac", "-sample_fmt", "s32p"]);
        assert_eq!(pcm_format(&wav), Some((24, 96_000)));
        assert_eq!(pcm_format(&aiff), Some((16, 44_100)));
        assert_eq!(pcm_format(&alac), Some((24, 96_000)));
        let out = dir.join("out.m4a");
        Encoder::Ffmpeg("aac".into())
            .convert(&alac, &out, Encoding::Alac16, Some(96_000))
            .unwrap();
        assert_eq!(pcm_format(&out), Some((16, 44_100)));
        if cfg!(target_os = "macos") {
            Encoder::AfConvert
                .convert(&wav, &out, Encoding::Alac16, Some(96_000))
                .unwrap();
            assert_eq!(pcm_format(&out), Some((16, 44_100)));
            // 48 kHz 16-bit comes down to 44.1 too.
            let w48 = make("b.wav", &["-c:a", "pcm_s16le", "-ar", "48000"]);
            Encoder::AfConvert
                .convert(&w48, &out, Encoding::Alac16, Some(48_000))
                .unwrap();
            assert_eq!(pcm_format(&out), Some((16, 44_100)));
        }
        std::fs::remove_dir_all(&dir).unwrap();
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
    fn picks_video_targets_by_product_or_name() {
        let t = VideoTarget::for_product;
        assert_eq!(t("iPhone5,2"), VideoTarget::HD1080);
        assert_eq!(t("iPhone 5"), VideoTarget::HD1080);
        assert_eq!(t("iPhone 4S"), VideoTarget::HD1080);
        assert_eq!(t("iPhone 4"), VideoTarget::HD720);
        assert_eq!(t("iPhone 3G"), VideoTarget::SD);
        assert_eq!(t("iPhone"), VideoTarget::SD);
        assert_eq!(t("iPod touch (1st generation)"), VideoTarget::SD);
        assert_eq!(t("iPod touch (4th generation)"), VideoTarget::HD720);
        assert_eq!(t("iPod touch (5th generation)"), VideoTarget::HD1080);
        assert_eq!(t("iPad4,1"), VideoTarget::HD1080);
        assert_eq!(t("iPod (P9460)"), VideoTarget::SD);
    }

    #[test]
    fn walks_mp3_and_aac_frames() {
        // MPEG-1 Layer III, 192 kbps, 44.1 kHz: 626 bytes, 1152 samples.
        let mut mp3 = vec![0u8; 626];
        mp3[..4].copy_from_slice(&[0xFF, 0xFB, 0xB0, 0]);
        let mut file = b"ID3\x04\0\0\0\0\0\x03abc".to_vec();
        file.extend(mp3.repeat(100));
        let whole = Frames { mp3: true, sample_rate: 44_100, duration_ms: 2612 };
        assert_eq!(Frames::read(&file), Some(whole));
        // Cut in the last frame.
        let cut = Frames::read(&file[..file.len() - 9]).unwrap();
        assert!(cut.duration_ms < whole.duration_ms);
        // ADTS, 44.1 kHz, 100 bytes a frame.
        let mut aac = [0u8; 100];
        aac[..7].copy_from_slice(&[0xFF, 0xF1, 0x50, 0x80, 0x0C, 0x9F, 0xFC]);
        let whole = Frames { mp3: false, sample_rate: 44_100, duration_ms: 232 };
        assert_eq!(Frames::read(&aac.repeat(10)), Some(whole));
        assert_eq!(Frames::read(b"\0\0\0\x20ftypM4A "), None);
        assert_eq!(Frames::read(b""), None);
    }

    #[test]
    fn picks_an_encoder_that_reads_the_source() {
        let both = [Encoder::AfConvert, Encoder::Ffmpeg("aac".into())];
        assert_eq!(Encoder::pick(&both, Path::new("a.flac"), Encoding::Aac(256)), Some(&both[0]));
        assert_eq!(Encoder::pick(&both, Path::new("a.OGG"), Encoding::Aac(256)), Some(&both[1]));
        assert_eq!(Encoder::pick(&both[..1], Path::new("a.opus"), Encoding::Alac16), None);
        assert_eq!(Encoder::pick(&both, Path::new("a.flac"), Encoding::Mp3(192)), Some(&both[1]));
        let t = Track {
            persistent_id: 0xAB,
            ..Track::default()
        };
        assert_eq!(
            cached_path(Path::new("/c"), &t, Encoding::Aac(256)),
            Path::new("/c/aac-256/00000000000000AB.m4a")
        );
    }
}
