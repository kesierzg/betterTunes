//! Subtitles for synced videos: the text subtitles inside a video file and
//! the subtitle files beside it, turned into the MPEG-4 timed text tracks
//! (`mov_text`, "tx3g") the Videos app shows.
//!
//! Files beside a video count when they are named after it
//! (`Show.S01E01.srt`, `Show.S01E01.pl.srt`), or sit in a `Subs`,
//! `Subtitles` or `Napisy` folder next to it: in a subfolder named after
//! the video, or loose when the video is the only one in its folder
//! (`Subs/English.srt`, `Subs/SDH.eng.HI.srt`). `.txt` and `.sub` files
//! count only when they look like MicroDVD, MPL2 or SubRip.
//!
//! The language comes from the stream's tag, or from the file name: an ISO
//! 639 code (`pl`, `eng`) or an English or native name (`English`,
//! `Polski`). Files that aren't UTF-8 are read in the usual Windows code
//! page of their language (cp1250 for Polish and its neighbours).
//! Picture subtitles (Blu-ray PGS, DVD VobSub) can't become text and are
//! left out.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Subtitle file types read from beside a video.
const FILE_EXTENSIONS: [&str; 6] = ["srt", "ass", "ssa", "vtt", "txt", "sub"];

/// Folders next to a video that hold its subtitles.
const FOLDERS: [&str; 3] = ["subs", "subtitles", "napisy"];

/// Text subtitle codecs ffmpeg can turn into `mov_text`.
const TEXT_CODECS: [&str; 16] = [
    "subrip",
    "srt",
    "ass",
    "ssa",
    "webvtt",
    "mov_text",
    "text",
    "microdvd",
    "subviewer",
    "subviewer1",
    "sami",
    "realtext",
    "jacosub",
    "mpl2",
    "pjs",
    "vplayer",
];

/// One subtitle track to put in the device's copy of a video.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subtitle {
    pub source: Source,
    /// ISO 639-2 code, as MP4 files keep it.
    pub language: Option<String>,
    /// "SDH", "Forced" and such.
    pub title: Option<String>,
    /// The file's character set when it isn't UTF-8, for ffmpeg.
    pub charset: Option<&'static str>,
    /// ffmpeg's format for files whose extension doesn't say
    /// (`microdvd`, `mpl2`, `srt` for `.txt` and `.sub`). MicroDVD counts
    /// frames, so it needs the video's frame rate.
    pub format: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// The nth subtitle stream of the video itself.
    Embedded(usize),
    File(PathBuf),
}

/// Subtitle files that belong to `video`, sorted by path.
pub fn files_for(video: &Path) -> Vec<PathBuf> {
    let (Some(dir), Some(stem)) = (video.parent(), video.file_stem().and_then(|s| s.to_str()))
    else {
        return Vec::new();
    };
    let mut found = Vec::new();
    let entries = |d: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(d)
            .map(|r| r.flatten().map(|e| e.path()).collect())
            .unwrap_or_default()
    };
    let here = entries(dir);
    for p in &here {
        if is_subtitle_file(p) && named_after(p, stem) {
            found.push(p.clone());
        }
    }
    let only_video = here.iter().filter(|p| crate::videos::is_video(p)).count() == 1;
    for folder in here.iter().filter(|p| {
        p.is_dir()
            && p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| FOLDERS.contains(&n.to_lowercase().as_str()))
    }) {
        for p in entries(folder) {
            if p.is_dir() && p.file_name().and_then(|n| n.to_str()) == Some(stem) {
                found.extend(entries(&p).into_iter().filter(|f| is_subtitle_file(f)));
            } else if is_subtitle_file(&p) && (only_video || named_after(&p, stem)) {
                found.push(p);
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

fn named_after(file: &Path, stem: &str) -> bool {
    let Some(name) = file.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    name == stem
        || name
            .strip_prefix(stem)
            .is_some_and(|rest| rest.starts_with(['.', ' ', '_', '-']))
}

fn is_subtitle_file(p: &Path) -> bool {
    let Some(ext) = p
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_lowercase)
    else {
        return false;
    };
    if !p.is_file() || !FILE_EXTENSIONS.contains(&ext.as_str()) {
        return false;
    }
    if ext == "txt" || ext == "sub" {
        // Plain names that might be anything (or VobSub's binary .sub):
        // only text subtitle formats.
        let head = std::fs::read(p).unwrap_or_default();
        return text_format(&head[..head.len().min(4096)]).is_some();
    }
    true
}

/// MicroDVD (`{1}{25}Text`), MPL2 (`[1][25]Text`) or SubRip, by the first
/// line with something on it.
fn text_format(head: &[u8]) -> Option<&'static str> {
    let text = String::from_utf8_lossy(head);
    let line = text
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())?;
    let pair = |open: char, close: char| {
        let mut rest = line;
        for _ in 0..2 {
            let inner = rest.strip_prefix(open)?;
            let end = inner.find(close)?;
            let n = &inner[..end];
            if n.is_empty() || !n.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            rest = &inner[end + 1..];
        }
        Some(())
    };
    if pair('{', '}').is_some() {
        return Some("microdvd");
    }
    if pair('[', ']').is_some() {
        return Some("mpl2");
    }
    if line.chars().all(|c| c.is_ascii_digit()) && text.contains("-->") {
        return Some("subrip");
    }
    None
}

/// Where the list of subtitle files that went into a cached video is kept.
pub fn marker(cached: &Path) -> PathBuf {
    cached.with_extension("subs")
}

/// The marker's contents: one subtitle file path per line.
pub fn marker_text(files: &[PathBuf]) -> String {
    files.iter().map(|f| format!("{}\n", f.display())).collect()
}

/// Whether a cached video has the subtitles `video` has now: a marker
/// listing the same files, none of them changed since.
pub fn cached_current(cached: &Path, video: &Path) -> bool {
    let Ok(listed) = std::fs::read_to_string(marker(cached)) else {
        return false;
    };
    let files = files_for(video);
    let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let made = mtime(cached);
    listed == marker_text(&files) && files.iter().all(|f| mtime(f) <= made)
}

/// A subtitle file as a track: its language and title from the name, and
/// its character set.
pub fn from_file(path: &Path, video: &Path) -> Subtitle {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let video_stem = video.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    // What the name adds to the video's: "Show.S01E01.pl" says "pl".
    let own = stem.strip_prefix(video_stem).unwrap_or(stem);
    let (language, title) = describe(own);
    let data = std::fs::read(path).unwrap_or_default();
    let format = path
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| matches!(e.to_lowercase().as_str(), "txt" | "sub"))
        .and_then(|_| text_format(&data[..data.len().min(4096)]))
        .map(|f| if f == "subrip" { "srt" } else { f });
    Subtitle {
        source: Source::File(path.to_owned()),
        charset: charset(&data, language.as_deref()),
        language,
        title,
        format,
    }
}

/// The text subtitle streams inside a video, from ffprobe.
pub fn embedded(video: &Path) -> Vec<Subtitle> {
    let Ok(out) = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "s"])
        .args([
            "-show_entries",
            "stream=codec_name:stream_tags=language,title",
        ])
        .args(["-of", "csv=p=0:nk=0"])
        .arg(video)
        .output()
    else {
        return Vec::new();
    };
    parse_streams(&String::from_utf8_lossy(&out.stdout))
}

/// ffprobe's `codec_name=subrip,tag:language=pol,tag:title=SDH` lines, one
/// per subtitle stream.
fn parse_streams(csv: &str) -> Vec<Subtitle> {
    let mut subtitles = Vec::new();
    for (n, line) in csv.lines().filter(|l| !l.trim().is_empty()).enumerate() {
        let field = |key: &str| {
            line.split(',')
                .find_map(|kv| kv.strip_prefix(key)?.strip_prefix('='))
                .map(str::trim)
                .filter(|v| !v.is_empty())
        };
        let Some(codec) = field("codec_name") else {
            continue;
        };
        if !TEXT_CODECS.contains(&codec) {
            continue;
        }
        subtitles.push(Subtitle {
            source: Source::Embedded(n),
            language: field("tag:language")
                .filter(|l| *l != "und")
                .and_then(|l| language_code(l).or_else(|| Some(l.to_lowercase()))),
            title: field("tag:title").map(str::to_owned),
            charset: None,
            format: None,
        });
    }
    subtitles
}

/// Language (ISO 639-2) and a title ("SDH", "Forced") from the words of a
/// file name such as `SDH.eng.HI`, `English (SDH)` or `.pl`.
fn describe(name: &str) -> (Option<String>, Option<String>) {
    let words: Vec<&str> = name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let lower: Vec<String> = words.iter().map(|w| w.to_lowercase()).collect();
    let flag = |w: &str| matches!(w, "sdh" | "hi" | "cc" | "forced");
    // Names and three-letter codes first, from the end; then two-letter
    // codes, which are easier to mistake ("HI" means hearing impaired).
    let language = lower
        .iter()
        .rev()
        .filter(|w| !flag(w))
        .find_map(|w| {
            LANGUAGES
                .iter()
                .find(|l| l.names.contains(&w.as_str()) || l.codes[1..].contains(&w.as_str()))
        })
        .or_else(|| {
            lower
                .iter()
                .rev()
                .filter(|w| !flag(w) && w.len() == 2)
                .find_map(|w| LANGUAGES.iter().find(|l| l.codes[0] == w.as_str()))
        })
        .map(|l| l.codes[1].to_owned());
    let title = if lower.iter().any(|w| w == "forced") {
        Some("Forced".to_owned())
    } else if lower
        .iter()
        .any(|w| matches!(w.as_str(), "sdh" | "hi" | "cc"))
    {
        Some("SDH".to_owned())
    } else {
        None
    };
    (language, title)
}

/// ISO 639-2 for a two- or three-letter code or a name.
fn language_code(s: &str) -> Option<String> {
    let s = s.to_lowercase();
    LANGUAGES
        .iter()
        .find(|l| l.codes.contains(&s.as_str()) || l.names.contains(&s.as_str()))
        .map(|l| l.codes[1].to_owned())
}

/// `None` for UTF-8; otherwise the Windows code page the language is
/// usually written in.
fn charset(data: &[u8], language: Option<&str>) -> Option<&'static str> {
    if std::str::from_utf8(data).is_ok() {
        return None;
    }
    if data.starts_with(&[0xff, 0xfe]) {
        return Some("UTF-16LE");
    }
    if data.starts_with(&[0xfe, 0xff]) {
        return Some("UTF-16BE");
    }
    Some(match language {
        Some("pol" | "cze" | "slo" | "hun" | "hrv" | "slv" | "rum" | "bos") => "CP1250",
        Some("rus" | "ukr" | "bul" | "srp" | "bel" | "mac") => "CP1251",
        Some("gre") => "CP1253",
        Some("tur") => "CP1254",
        Some("heb") => "CP1255",
        Some("ara") => "CP1256",
        Some(_) => "CP1252",
        // No language: Polish letters in cp1250 (ą ś ź Ą Ś Ź ł ż) are rare
        // characters in cp1252.
        None if data
            .iter()
            .any(|b| matches!(b, 0xb9 | 0x9c | 0x9f | 0xa5 | 0x8c | 0x8f | 0xb3 | 0xbf)) =>
        {
            "CP1250"
        }
        None => "CP1252",
    })
}

struct Language {
    /// ISO 639-1, ISO 639-2/B, and 639-2/T where it differs.
    codes: &'static [&'static str],
    /// English and native names, lowercase.
    names: &'static [&'static str],
}

const LANGUAGES: &[Language] = &[
    Language {
        codes: &["en", "eng"],
        names: &["english", "angielski"],
    },
    Language {
        codes: &["pl", "pol"],
        names: &["polish", "polski", "polskie"],
    },
    Language {
        codes: &["de", "ger", "deu"],
        names: &["german", "deutsch"],
    },
    Language {
        codes: &["fr", "fre", "fra"],
        names: &["french", "francais", "français"],
    },
    Language {
        codes: &["es", "spa"],
        names: &["spanish", "espanol", "español", "castellano"],
    },
    Language {
        codes: &["pt", "por"],
        names: &["portuguese", "portugues", "português", "brazilian"],
    },
    Language {
        codes: &["it", "ita"],
        names: &["italian", "italiano"],
    },
    Language {
        codes: &["nl", "dut", "nld"],
        names: &["dutch", "nederlands"],
    },
    Language {
        codes: &["sv", "swe"],
        names: &["swedish", "svenska"],
    },
    Language {
        codes: &["no", "nor", "nob"],
        names: &["norwegian", "norsk"],
    },
    Language {
        codes: &["da", "dan"],
        names: &["danish", "dansk"],
    },
    Language {
        codes: &["fi", "fin"],
        names: &["finnish", "suomi"],
    },
    Language {
        codes: &["ru", "rus"],
        names: &["russian", "русский"],
    },
    Language {
        codes: &["uk", "ukr"],
        names: &["ukrainian", "українська"],
    },
    Language {
        codes: &["cs", "cze", "ces"],
        names: &["czech", "cesky", "čeština"],
    },
    Language {
        codes: &["sk", "slo", "slk"],
        names: &["slovak", "slovencina"],
    },
    Language {
        codes: &["hu", "hun"],
        names: &["hungarian", "magyar"],
    },
    Language {
        codes: &["ro", "rum", "ron"],
        names: &["romanian", "romana"],
    },
    Language {
        codes: &["hr", "hrv"],
        names: &["croatian", "hrvatski"],
    },
    Language {
        codes: &["sr", "srp"],
        names: &["serbian", "srpski"],
    },
    Language {
        codes: &["sl", "slv"],
        names: &["slovenian", "slovene"],
    },
    Language {
        codes: &["bs", "bos"],
        names: &["bosnian"],
    },
    Language {
        codes: &["bg", "bul"],
        names: &["bulgarian"],
    },
    Language {
        codes: &["el", "gre", "ell"],
        names: &["greek"],
    },
    Language {
        codes: &["tr", "tur"],
        names: &["turkish", "turkce"],
    },
    Language {
        codes: &["he", "heb"],
        names: &["hebrew"],
    },
    Language {
        codes: &["ar", "ara"],
        names: &["arabic"],
    },
    Language {
        codes: &["ja", "jpn"],
        names: &["japanese"],
    },
    Language {
        codes: &["zh", "chi", "zho"],
        names: &["chinese"],
    },
    Language {
        codes: &["ko", "kor"],
        names: &["korean"],
    },
    Language {
        codes: &["vi", "vie"],
        names: &["vietnamese"],
    },
    Language {
        codes: &["th", "tha"],
        names: &["thai"],
    },
    Language {
        codes: &["id", "ind"],
        names: &["indonesian"],
    },
    Language {
        codes: &["hi", "hin"],
        names: &["hindi"],
    },
    Language {
        codes: &["lt", "lit"],
        names: &["lithuanian"],
    },
    Language {
        codes: &["lv", "lav"],
        names: &["latvian"],
    },
    Language {
        codes: &["et", "est"],
        names: &["estonian"],
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_languages_and_titles_from_names() {
        let d = |s| describe(s);
        assert_eq!(d("SDH.eng.HI"), (Some("eng".into()), Some("SDH".into())));
        assert_eq!(
            d("English (SDH).eng"),
            (Some("eng".into()), Some("SDH".into()))
        );
        assert_eq!(d("Finnish.fin"), (Some("fin".into()), None));
        assert_eq!(d("French (Canada).fre"), (Some("fre".into()), None));
        assert_eq!(d("English"), (Some("eng".into()), None));
        assert_eq!(d(".pl"), (Some("pol".into()), None));
        assert_eq!(d("2_Polski"), (Some("pol".into()), None));
        assert_eq!(
            d(".eng.forced"),
            (Some("eng".into()), Some("Forced".into()))
        );
        assert_eq!(d(""), (None, None));
        // "HI" alone is a flag, not Hindi.
        assert_eq!(d("HI"), (None, Some("SDH".into())));
    }

    #[test]
    fn guesses_character_sets() {
        assert_eq!(charset("Zażółć gęślą jaźń".as_bytes(), Some("pol")), None);
        // "zażółć" in cp1250.
        let cp1250 = [b'z', b'a', 0xbf, 0xf3, 0xb3, 0xe6];
        assert_eq!(charset(&cp1250, Some("pol")), Some("CP1250"));
        assert_eq!(charset(&cp1250, None), Some("CP1250"));
        assert_eq!(
            charset(&[b'c', b'a', b'f', 0xe9], Some("fre")),
            Some("CP1252")
        );
        assert_eq!(charset(&[b'c', b'a', b'f', 0xe9], None), Some("CP1252"));
    }

    #[test]
    fn recognises_text_subtitle_formats() {
        assert_eq!(text_format(b"{1}{25}Hello|there"), Some("microdvd"));
        assert_eq!(text_format(b"\n[10][40]Hello"), Some("mpl2"));
        assert_eq!(
            text_format(b"1\r\n00:00:01,000 --> 00:00:02,000\r\nHi"),
            Some("subrip")
        );
        assert_eq!(text_format(b"Just some notes"), None);
        assert_eq!(text_format(b"\x00\x00\x01\xba"), None);
    }

    #[test]
    fn keeps_text_streams_only() {
        let csv = "codec_name=subrip,tag:language=pol\n\
                   codec_name=hdmv_pgs_subtitle,tag:language=eng\n\
                   codec_name=ass,tag:language=eng,tag:title=SDH\n";
        let subs = parse_streams(csv);
        assert_eq!(subs.len(), 2);
        assert_eq!(subs[0].source, Source::Embedded(0));
        assert_eq!(subs[0].language.as_deref(), Some("pol"));
        assert_eq!(subs[1].source, Source::Embedded(2));
        assert_eq!(subs[1].title.as_deref(), Some("SDH"));
    }

    #[test]
    fn finds_files_beside_a_video() {
        let dir = std::env::temp_dir().join(format!("bt-subs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Subs")).unwrap();
        let video = dir.join("Movie.2004.mp4");
        std::fs::write(&video, b"").unwrap();
        std::fs::write(
            dir.join("Movie.2004.srt"),
            "1\n00:00:01,000 --> 00:00:02,000\nA\n",
        )
        .unwrap();
        std::fs::write(dir.join("Movie.2004.pl.txt"), "{1}{25}Tekst\n").unwrap();
        std::fs::write(dir.join("Movie.2004.nfo.txt"), "release notes\n").unwrap();
        std::fs::write(dir.join("Other.srt"), "").unwrap();
        std::fs::write(dir.join("Subs/English.srt"), "").unwrap();
        let found: Vec<String> = files_for(&video)
            .iter()
            .map(|p| p.strip_prefix(&dir).unwrap().display().to_string())
            .collect();
        assert_eq!(
            found,
            ["Movie.2004.pl.txt", "Movie.2004.srt", "Subs/English.srt"]
        );
        // With a second video in the folder, loose files in Subs are
        // nobody's.
        std::fs::write(dir.join("Movie.2005.mp4"), b"").unwrap();
        assert_eq!(files_for(&video).len(), 2);
        let sub = from_file(&dir.join("Movie.2004.pl.txt"), &video);
        assert_eq!(sub.language.as_deref(), Some("pol"));
        assert_eq!(sub.format, Some("microdvd"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
