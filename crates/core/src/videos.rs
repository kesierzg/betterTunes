//! Videos synced straight from files and folders, without adding them to
//! the iTunes library first.
//!
//! They become tracks like the library's, with IDs in a range of their own
//! (top 16 bits `B7B7`), made from the file's path so a video keeps its ID,
//! and its copy on the device, from one sync to the next.
//!
//! What a video is (movie, TV episode, music video, home video) and its
//! titles come from, in order: the kind the user gave the file or folder,
//! the file's own tags (as iTunes writes them: `show`, `season_number`,
//! `episode_sort`, `media_type`, ...), and its name. Names like
//! `South.Park.S01E08.Starvin'.Marvin.1080p.BluRay.mp4` become episode 8 of
//! season 1 of "South Park", titled "Starvin' Marvin". What ffprobe reports
//! is cached by path, size and date.

use crate::{Track, VideoKind};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

const EXTRA_ID_TAG: u64 = 0xB7B7 << 48;

pub const EXTENSIONS: [&str; 14] = [
    "mp4", "m4v", "mov", "mkv", "avi", "webm", "wmv", "flv", "mpg", "mpeg", "ts", "m2ts", "3gp",
    "ogv",
];

/// Whether a track ID belongs to a video from outside the library.
pub fn is_extra(id: u64) -> bool {
    id >> 48 == EXTRA_ID_TAG >> 48
}

/// What ffprobe said about a file: its length and tags.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Probe {
    duration_ms: u32,
    #[serde(default)]
    tags: BTreeMap<String, String>,
}

/// Tracks for the video files at `paths`: files, or folders searched with
/// their subfolders. `kinds` says what the videos under a path are, where
/// the user said so. `cache` keeps what ffprobe found between runs (a
/// plist).
pub fn scan(
    paths: &[PathBuf],
    kinds: &BTreeMap<PathBuf, VideoKind>,
    cache: Option<&Path>,
) -> Vec<Track> {
    let mut files = Vec::new();
    for p in paths {
        collect(p, &mut files);
    }
    files.sort();
    files.dedup();
    let probes: Mutex<HashMap<String, Probe>> = Mutex::new(
        cache
            .and_then(|d| plist::from_file(d).ok())
            .unwrap_or_default(),
    );
    let tracks = crate::par_map(&files, |f| {
        // The most specific path the user gave a kind for.
        let kind = kinds
            .iter()
            .filter(|(p, _)| f.starts_with(p))
            .max_by_key(|(p, _)| p.components().count())
            .map(|(_, k)| *k);
        track(f, kind, &probes)
    });
    if let Some(d) = cache {
        if let Some(dir) = d.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = plist::to_file_binary(d, &*probes.lock().unwrap());
    }
    tracks.into_iter().flatten().collect()
}

fn collect(path: &Path, out: &mut Vec<PathBuf>) {
    if path.is_dir() {
        let Ok(entries) = std::fs::read_dir(path) else {
            return;
        };
        for e in entries.flatten() {
            let name = e.file_name();
            if !name.to_string_lossy().starts_with('.') {
                collect(&e.path(), out);
            }
        }
    } else if is_video(path) {
        out.push(path.to_path_buf());
    }
}

pub fn is_video(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

fn track(
    path: &Path,
    kind: Option<VideoKind>,
    cache: &Mutex<HashMap<String, Probe>>,
) -> Option<Track> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    let key = format!("{}|{}|{mtime}", path.display(), meta.len());
    let known = cache.lock().unwrap().get(&key).cloned();
    let probe = known.or_else(|| {
        let p = probe(path)?;
        cache.lock().unwrap().insert(key, p.clone());
        Some(p)
    });
    let mut t = Track {
        persistent_id: id_for(path),
        kind: Some("Video file".into()),
        size: Some(meta.len()),
        duration_ms: probe.as_ref().map(|p| p.duration_ms).filter(|&d| d > 0),
        location: Some(path.to_path_buf()),
        ..Track::default()
    };
    describe(
        &mut t,
        path,
        kind,
        probe.map(|p| p.tags).unwrap_or_default(),
    );
    Some(t)
}

/// Fills in what the video is and its titles.
fn describe(t: &mut Track, path: &Path, kind: Option<VideoKind>, tags: BTreeMap<String, String>) {
    let tag = |k: &str| {
        tags.get(k)
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let number = |k: &str| tag(k).and_then(|v| v.split('/').next()?.trim().parse::<u32>().ok());
    let name = parse_name(path);

    t.title = tag("title").or(name.title.clone());
    t.artist = tag("artist");
    t.album = tag("album");
    t.genre = tag("genre");
    t.year = tag("date")
        .and_then(|d| d.get(..4)?.parse().ok())
        .or(name.year);
    t.description = tag("description").or_else(|| tag("synopsis"));
    t.show = tag("show").or(name.show.clone());
    t.season = number("season_number").or(name.season);
    t.episode = number("episode_sort").or(name.episode);
    t.episode_id = tag("episode_id").or_else(|| {
        let (s, e) = (t.season?, t.episode?);
        Some(format!("S{s:02}E{e:02}"))
    });
    // iTunes' "stik" atom: 6 music video, 9 movie, 10 TV show.
    let tagged = match number("media_type") {
        Some(6) => Some(VideoKind::MusicVideo),
        Some(9) => Some(VideoKind::Movie),
        Some(10) => Some(VideoKind::TvShow),
        _ => None,
    };
    let from_name = (t.show.is_some() && t.episode.is_some()).then_some(VideoKind::TvShow);
    t.video_kind = Some(kind.or(tagged).or(from_name).unwrap_or_else(|| {
        if t.artist.is_some() {
            VideoKind::MusicVideo
        } else {
            VideoKind::Movie
        }
    }));
    if t.video_kind == Some(VideoKind::TvShow) {
        // A show needs a name; the folder is the best guess.
        if t.show.is_none() {
            t.show = name.folder.clone();
        }
        if t.title.is_none() {
            t.title = t.episode.map(|e| format!("Episode {e}"));
        }
    } else {
        t.show = None;
        t.season = None;
        t.episode = None;
        t.episode_id = None;
    }
    if t.title.is_none() {
        t.title = path.file_stem().map(|s| s.to_string_lossy().into_owned());
    }
}

/// What a video's file name (and folder) say about it.
#[derive(Debug, Default, PartialEq)]
struct Name {
    show: Option<String>,
    season: Option<u32>,
    episode: Option<u32>,
    title: Option<String>,
    year: Option<u32>,
    /// The folder's name, or its parent's for a "Season 1" folder.
    folder: Option<String>,
}

/// Words that start the release details after a title.
fn is_release_detail(word: &str) -> bool {
    let w = word
        .trim_matches(|c: char| c == '(' || c == ')' || c == '[' || c == ']')
        .to_ascii_lowercase();
    let resolution = w.len() >= 4
        && (w.ends_with('p') || w.ends_with('i'))
        && w[..w.len() - 1].chars().all(|c| c.is_ascii_digit());
    resolution
        || word.starts_with('[')
        || [
            "bluray", "blu-ray", "bdrip", "brrip", "bdremux", "remux", "web", "web-dl", "webdl",
            "webrip", "hdtv", "hdrip", "dvdrip", "dvd", "x264", "x265", "h264", "h265", "h.264",
            "h.265", "hevc", "avc", "av1", "xvid", "divx", "aac", "ac3", "eac3", "dts", "opus",
            "flac", "10bit", "8bit", "hdr", "hdr10", "dv", "proper", "repack", "internal", "multi",
            "dual", "4k", "uhd", "amzn", "nf", "dsnp", "hmax", "atvp",
        ]
        .contains(&w.as_str())
}

/// Season and episode from "S01E08", "s1e8" or "1x08".
fn episode_marker(word: &str) -> Option<(u32, u32)> {
    let w = word.to_ascii_lowercase();
    let digits = |s: &str| -> Option<(u32, usize)> {
        let n = s.chars().take_while(char::is_ascii_digit).count();
        (n > 0).then(|| s[..n].parse().ok().map(|v| (v, n)))?
    };
    if let Some(rest) = w.strip_prefix('s') {
        let (season, n) = digits(rest)?;
        let rest = rest[n..].strip_prefix('e')?;
        let (episode, m) = digits(rest)?;
        // "S01E01E02" and "S01E01-E02" are fine; anything else isn't one.
        let tail = &rest[m..];
        if tail.is_empty() || tail.starts_with('e') || tail.starts_with('-') {
            return Some((season, episode));
        }
        return None;
    }
    let (season, n) = digits(&w)?;
    let (episode, m) = digits(w[n..].strip_prefix('x')?)?;
    (n <= 2 && m >= 2 && n + 1 + m == w.len()).then_some((season, episode))
}

fn tidy(words: &[&str]) -> Option<String> {
    let s = words.join(" ");
    let s = s.trim_matches(|c: char| c == '-' || c == '_' || c.is_whitespace());
    (!s.is_empty()).then(|| s.to_owned())
}

fn parse_name(path: &Path) -> Name {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    // Dots and underscores stand for spaces in release names.
    let spaced = if stem.contains(' ') {
        stem.replace('_', " ")
    } else {
        stem.replace(['.', '_'], " ")
    };
    // Abbreviations keep their dots ("Mr.Hankey" is "Mr. Hankey").
    let words: Vec<String> = spaced
        .split_whitespace()
        .map(|w| {
            let abbreviation = ["mr", "mrs", "ms", "dr", "st", "jr", "sr", "vs"]
                .contains(&w.to_ascii_lowercase().as_str());
            if abbreviation && !stem.contains(' ') {
                format!("{w}.")
            } else {
                w.to_owned()
            }
        })
        .collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let folder = folder_name(path);
    let mut name = Name {
        folder: folder.clone(),
        ..Name::default()
    };
    if let Some(at) = words.iter().position(|w| episode_marker(w).is_some()) {
        let (season, episode) = episode_marker(words[at]).unwrap();
        name.season = Some(season);
        name.episode = Some(episode);
        name.show = tidy(&words[..at]).or(folder);
        let rest = &words[at + 1..];
        let end = rest
            .iter()
            .position(|w| is_release_detail(w))
            .unwrap_or(rest.len());
        name.title = tidy(&rest[..end]);
        return name;
    }
    // A movie: the title runs up to the year or the release details.
    let year_at = words.iter().skip(1).position(|w| {
        let w = w.trim_matches(|c| c == '(' || c == ')');
        w.len() == 4 && w.parse::<u32>().is_ok_and(|y| (1900..=2100).contains(&y))
    });
    let detail_at = words.iter().position(|w| is_release_detail(w));
    let end = match (year_at.map(|i| i + 1), detail_at) {
        (Some(y), Some(d)) => y.min(d),
        (Some(y), None) => y,
        (None, Some(d)) => d,
        (None, None) => words.len(),
    };
    if let Some(y) = year_at {
        name.year = words[y + 1]
            .trim_matches(|c| c == '(' || c == ')')
            .parse()
            .ok();
    }
    name.title = tidy(&words[..end.max(1).min(words.len())]);
    name
}

/// The folder holding the file, skipping "Season 1" / "Sezon 2" / "S01".
fn folder_name(path: &Path) -> Option<String> {
    let mut dirs = path.ancestors().skip(1);
    let first = dirs.next()?.file_name()?.to_string_lossy().into_owned();
    let lower = first.to_lowercase();
    let is_season = [
        "season",
        "sezon",
        "staffel",
        "saison",
        "temporada",
        "series",
    ]
    .iter()
    .any(|w| lower.starts_with(w))
        || (lower.starts_with('s')
            && lower[1..].chars().all(|c| c.is_ascii_digit())
            && lower.len() > 1);
    if is_season {
        return Some(dirs.next()?.file_name()?.to_string_lossy().into_owned());
    }
    Some(first)
}

/// A stable ID from the path (FNV-1a), tagged as from outside the library.
fn id_for(path: &Path) -> u64 {
    let hash = path
        .to_string_lossy()
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        });
    EXTRA_ID_TAG | (hash & 0xFFFF_FFFF_FFFF)
}

/// Length and tags, from ffprobe.
fn probe(path: &Path) -> Option<Probe> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration:format_tags",
            "-of",
            "default=noprint_wrappers=1",
        ])
        .arg(path)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(parse_probe(&String::from_utf8_lossy(&out.stdout)))
}

fn parse_probe(text: &str) -> Probe {
    let mut p = Probe::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key == "duration" {
            p.duration_ms = value
                .trim()
                .parse::<f64>()
                .map_or(0, |s| (s * 1000.0) as u32);
        } else if let Some(tag) = key.strip_prefix("TAG:") {
            p.tags.insert(tag.to_ascii_lowercase(), value.to_owned());
        }
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_videos_in_folders() {
        let dir = std::env::temp_dir().join(format!("bt-videos-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("season 1/.hidden")).unwrap();
        for f in [
            "season 1/ep 1.mkv",
            "season 1/notes.txt",
            "clip.MP4",
            "season 1/.hidden/x.mp4",
        ] {
            std::fs::write(dir.join(f), b"not really a video").unwrap();
        }
        // The folder and a file in it: each video once.
        let kinds = BTreeMap::from([(dir.join("season 1"), VideoKind::HomeVideo)]);
        let tracks = scan(&[dir.clone(), dir.join("clip.MP4")], &kinds, None);
        let titles: Vec<_> = tracks.iter().filter_map(|t| t.title.as_deref()).collect();
        assert_eq!(titles, ["clip", "ep 1"]);
        assert!(tracks.iter().all(|t| is_extra(t.persistent_id)));
        assert_eq!(tracks[0].persistent_id, id_for(&dir.join("clip.MP4")));
        assert_eq!(tracks[0].size, Some(18));
        assert_eq!(tracks[0].video_kind, Some(VideoKind::Movie));
        assert_eq!(tracks[1].video_kind, Some(VideoKind::HomeVideo));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!is_extra(0x74A5_092B_59EA_8148));
    }

    fn described(path: &str, tags: &[(&str, &str)]) -> Track {
        let mut t = Track::default();
        let tags = tags
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        describe(&mut t, Path::new(path), None, tags);
        t
    }

    #[test]
    fn reads_episodes_from_release_names() {
        let t = described(
            "/m/Seriale/South Park/South.Park.S01E08.Starvin'.Marvin.1080p.Bluray.AV1.Opus.AV1D.mp4",
            &[],
        );
        assert_eq!(t.video_kind, Some(VideoKind::TvShow));
        assert_eq!(t.show.as_deref(), Some("South Park"));
        assert_eq!((t.season, t.episode), (Some(1), Some(8)));
        assert_eq!(t.title.as_deref(), Some("Starvin' Marvin"));
        assert_eq!(t.episode_id.as_deref(), Some("S01E08"));
        let t = described(
            "/m/South.Park.S01E09.Mr.Hankey.the.Christmas.Poo.1080p.m4v",
            &[],
        );
        assert_eq!(t.title.as_deref(), Some("Mr. Hankey the Christmas Poo"));

        // No show in the name: the folder above "Season 2".
        let t = described("/tv/The Wire/Season 2/1x03 - Hot Shots.mkv", &[]);
        assert_eq!(t.show.as_deref(), Some("The Wire"));
        assert_eq!((t.season, t.episode), (Some(1), Some(3)));
        assert_eq!(t.title.as_deref(), Some("Hot Shots"));

        // Only the marker: titled by number.
        let t = described("/tv/Show/S02E05.mp4", &[]);
        assert_eq!(t.show.as_deref(), Some("Show"));
        assert_eq!(t.title.as_deref(), Some("Episode 5"));
    }

    #[test]
    fn tags_win_over_names_and_movies_stay_movies() {
        let t = described(
            "/m/whatever.S09E09.mp4",
            &[
                ("title", "Real Title"),
                ("show", "Real Show"),
                ("season_number", "3"),
                ("episode_sort", "4"),
            ],
        );
        assert_eq!(t.show.as_deref(), Some("Real Show"));
        assert_eq!((t.season, t.episode), (Some(3), Some(4)));
        assert_eq!(t.title.as_deref(), Some("Real Title"));

        let t = described("/m/Some.Film.2019.1080p.WEB-DL.x264.mkv", &[]);
        assert_eq!(t.video_kind, Some(VideoKind::Movie));
        assert_eq!(t.title.as_deref(), Some("Some Film"));
        assert_eq!(t.year, Some(2019));
        assert_eq!(t.show, None);

        let t = described("/m/clip.mp4", &[("artist", "Band"), ("media_type", "6")]);
        assert_eq!(t.video_kind, Some(VideoKind::MusicVideo));
        // "2012" alone is a title, not a year.
        assert_eq!(described("/m/2012.mp4", &[]).title.as_deref(), Some("2012"));
    }

    #[test]
    fn reads_ffprobe_output() {
        let p = parse_probe("duration=1327.242567\nTAG:major_brand=mp42\nTAG:show=South Park\n");
        assert_eq!(p.duration_ms, 1_327_242);
        assert_eq!(p.tags["show"], "South Park");
        assert_eq!(episode_marker("S01E08"), Some((1, 8)));
        assert_eq!(episode_marker("s1e10e11"), Some((1, 10)));
        assert_eq!(episode_marker("1x08"), Some((1, 8)));
        assert_eq!(episode_marker("1080p"), None);
        assert_eq!(episode_marker("Starvin'"), None);
    }
}
