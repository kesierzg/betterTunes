//! Operation files for syncing iPhones and iPod touches on iOS 5 and later
//! without a jailbreak, the way iTunes and Finder do.
//!
//! The phone's Music library can't be written directly. Instead the host
//! stages a binary plist of operations (`insert_track`, `insert_playlist`,
//! ...) over AFC, signs it (see [`crate::grappa`]), and tells the phone's
//! sync service (`com.apple.atc`, see the device crate) to import it. The
//! phone then asks for the files it needs.
//!
//! The formats here follow the rustunes project's write-up of the protocol
//! (MIT, © 2026 Feim Biba; see THIRD_PARTY_NOTICES.md), which recovered
//! them from Apple's own host and an iPhone on iOS 27. Persistent IDs are
//! written as signed 64-bit integers with the same bits as the library's
//! unsigned ones.
//!
//! ```text
//! revision:   <next Media anchor>
//! timestamp:  <date>
//! operations:
//!   - {operation: update_db_info, pid: <database>, db_info: {primary_container_pid}}
//!   - {operation: insert_track, pid, item: {...}, item_stats: {...},
//!      avformat_info: {...}, location: {kind}}
//!   - {operation: insert_playlist | update_playlist, pid, container: {...},
//!      container_ui: {...}, item_to_container: [<track pid>, ...]}
//!   - {operation: delete_track | delete_playlist, pid}
//! ```

use crate::sync::Encoding;
use crate::{MediaKind, Track, VideoKind};
use plist::{Date, Dictionary, Value};
use std::time::SystemTime;

/// Where operation files are staged, on the AFC root.
pub const STAGING_DIR: &str = "/iTunes_Control/Sync/Media";
/// At most this many operations go in one file.
pub const MAX_OPERATIONS: usize = 500;

/// The name of operation file number `index` (0, 1, ...). Before iOS 7 the
/// single file is named after the revision instead.
pub fn file_name(index: u32) -> String {
    format!("Sync_{index:08X}.plist")
}

fn pid(id: u64) -> Value {
    Value::Integer((id as i64).into())
}

fn dict(entries: Vec<(&str, Value)>) -> Value {
    Value::Dictionary(
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
    )
}

fn operation(name: &str, id: u64) -> Dictionary {
    let mut d = Dictionary::new();
    d.insert("operation".into(), name.into());
    d.insert("pid".into(), pid(id));
    d
}

/// Repeats the phone's own database identity; always the first operation.
pub fn update_db_info(db_pid: i64, primary_container_pid: i64) -> Value {
    let mut d = Dictionary::new();
    d.insert("operation".into(), "update_db_info".into());
    d.insert("pid".into(), Value::Integer(db_pid.into()));
    d.insert(
        "db_info".into(),
        dict(vec![(
            "primary_container_pid",
            Value::Integer(primary_container_pid.into()),
        )]),
    );
    Value::Dictionary(d)
}

pub fn delete_track(id: u64) -> Value {
    Value::Dictionary(operation("delete_track", id))
}

pub fn delete_playlist(id: u64) -> Value {
    Value::Dictionary(operation("delete_playlist", id))
}

/// What the file sent for a track is, as the phone needs it described.
#[derive(Debug, Clone, PartialEq)]
pub struct Audio {
    /// 301-303 MP3 (MPEG-1, -2, -2.5 Layer III), 502 AAC, 601 Apple
    /// Lossless, 701 WAV and AIFF.
    pub format: u32,
    /// "AAC audio file", "MPEG audio file", ...
    pub kind: &'static str,
    /// kbit/s.
    pub bit_rate: u32,
    pub sample_rate: u32,
    pub duration_ms: u32,
}

impl Audio {
    /// For the file at `extension` that will be sent: the track's own file,
    /// or its conversion.
    pub fn of(t: &Track, extension: &str, converted: Option<Encoding>) -> Option<Audio> {
        let rate = converted
            .and_then(|to| to.resampled(t.sample_rate))
            .or(t.sample_rate)
            .unwrap_or(44_100);
        let lossless = match converted {
            Some(to) => to == Encoding::Alac16,
            None => t.bit_rate.is_some_and(|r| r > 500),
        };
        let (format, kind) = match extension.to_ascii_lowercase().as_str() {
            "mp3" if rate >= 32_000 => (301, "MPEG audio file"),
            "mp3" if rate >= 16_000 => (302, "MPEG audio file"),
            "mp3" => (303, "MPEG audio file"),
            "m4a" | "m4b" | "aac" if lossless => (601, "Apple Lossless audio file"),
            "m4a" | "m4b" | "aac" => (502, "AAC audio file"),
            "wav" => (701, "WAV audio file"),
            "aif" | "aiff" | "aifc" => (701, "AIFF audio file"),
            _ => return None,
        };
        Some(Audio {
            format,
            kind,
            bit_rate: converted.and_then(Encoding::kbps).or(t.bit_rate).unwrap_or(0),
            sample_rate: rate,
            duration_ms: t.duration_ms.unwrap_or(0),
        })
    }
}

/// A cover registered with a track: the image goes to
/// `Airlock/Media/Artwork/<track pid>` when the phone asks for it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Artwork {
    /// Host-chosen ID, above every one the phone already has.
    pub cache_id: u32,
    /// Size of the JPEG.
    pub size: u32,
}

/// Adds a track. The audio file itself is sent later, when the phone asks
/// for asset `<pid>`.
pub fn insert_track(t: &Track, audio: &Audio, artwork: Option<Artwork>, now: SystemTime) -> Value {
    let mut item = Dictionary::new();
    let mut text = |key: &str, sort_key: Option<&str>, value: &Option<String>| {
        if let Some(v) = value.as_deref().filter(|v| !v.is_empty()) {
            item.insert(key.into(), v.into());
            if let Some(sort_key) = sort_key {
                item.insert(sort_key.into(), sort_name(v).into());
            }
        }
    };
    text("title", Some("sort_name"), &t.title);
    text("artist", Some("sort_artist"), &t.artist);
    text("album", Some("sort_album"), &t.album);
    text("album_artist", Some("sort_album_artist"), &t.album_artist);
    text("composer", Some("sort_composer"), &t.composer);
    text("genre", None, &t.genre);
    item.insert("album_pid".into(), pid(album_pid(t)));
    item.insert("artist_pid".into(), pid(artist_pid(t)));
    let mut number = |key: &str, value: Option<u32>| {
        if let Some(v) = value.filter(|v| *v > 0) {
            item.insert(key.into(), u64::from(v).into());
        }
    };
    number("track_number", t.track_number.map(u32::from));
    number("track_count", t.track_count.map(u32::from));
    number("disc_number", t.disc_number.map(u32::from));
    number("disc_count", t.disc_count.map(u32::from));
    number("year", t.year);
    item.insert("total_time_ms".into(), u64::from(audio.duration_ms).into());
    // Podcasts and audiobooks go to their own sections and resume where
    // they were left; the keys are iTunes 12.8's.
    match t.media {
        MediaKind::Podcast | MediaKind::Audiobook if t.video_kind.is_none() => {
            let flag = if t.media == MediaKind::Podcast {
                "is_podcast"
            } else {
                "is_audio_book"
            };
            item.insert("is_song".into(), false.into());
            item.insert(flag.into(), true.into());
            item.insert("media_kind".into(), u64::from(t.media.media_kind()).into());
            item.insert("remember_bookmark".into(), true.into());
            if let Some(d) = t.description.as_deref().filter(|d| !d.is_empty()) {
                item.insert("description".into(), d.into());
            }
        }
        _ => {
            item.insert("is_song".into(), true.into());
            item.insert("remember_bookmark".into(), false.into());
        }
    }
    item.insert("date_created".into(), Value::Date(Date::from(now)));
    item.insert("date_modified".into(), Value::Date(Date::from(now)));
    // Always present; 0 without a registered cover.
    item.insert(
        "artwork_checksum".into(),
        u64::from(artwork.map_or(0, |a| a.size + 17)).into(),
    );
    if let Some(a) = artwork {
        item.insert("artwork_cache_id".into(), u64::from(a.cache_id).into());
    }

    let mut stats = Dictionary::new();
    stats.insert("play_count_user".into(), u64::from(t.play_count).into());
    stats.insert("skip_count_user".into(), u64::from(t.skip_count).into());
    stats.insert("play_count_recent".into(), 0u64.into());
    stats.insert("skip_count_recent".into(), 0u64.into());
    stats.insert("has_been_played".into(), (t.play_count > 0).into());
    if let Some(rating) = t.rating.filter(|r| *r > 0) {
        stats.insert("user_rating".into(), u64::from(rating.min(100)).into());
    }

    let mut av = Dictionary::new();
    av.insert("audio_format".into(), u64::from(audio.format).into());
    av.insert(
        "sample_rate".into(),
        Value::Real(f64::from(audio.sample_rate)),
    );
    av.insert("bit_rate".into(), u64::from(audio.bit_rate).into());
    // In samples; a positive length is required.
    let samples = u64::from(audio.duration_ms) * u64::from(audio.sample_rate) / 1000;
    av.insert("duration".into(), samples.into());
    if (301..=303).contains(&audio.format) {
        av.insert("channels".into(), 2u64.into());
    }

    let mut op = operation("insert_track", t.persistent_id);
    op.insert("item".into(), Value::Dictionary(item));
    op.insert("item_stats".into(), Value::Dictionary(stats));
    op.insert("avformat_info".into(), Value::Dictionary(av));
    op.insert("location".into(), dict(vec![("kind", audio.kind.into())]));
    Value::Dictionary(op)
}

/// What a video file sent to the phone holds.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoFile {
    /// Its audio, kbit/s and Hz.
    pub audio_kbps: u32,
    pub sample_rate: u32,
    pub duration_ms: u32,
    /// Overall bit rate, kbit/s.
    pub bit_rate: u32,
    pub width: u32,
    pub height: u32,
}

/// Adds a video: a movie, TV episode, music video or home video, filed in
/// the phone's Videos (or TV) app by its kind, TV episodes under their show
/// and season. The keys follow iTunes 12.8's: the kind as an `is_*` flag
/// like `is_song`, the show in `series_name`, `season_number`,
/// `episode_sort_id` and `episode_id`, and the picture in `video_info`.
pub fn insert_video(
    t: &Track,
    video: &VideoFile,
    artwork: Option<Artwork>,
    now: SystemTime,
) -> Value {
    let kind = t.video_kind_or_guess();
    let mut op = insert_track(
        t,
        &Audio {
            format: 502,
            kind: "MPEG-4 video file",
            bit_rate: video.bit_rate,
            sample_rate: video.sample_rate,
            duration_ms: video.duration_ms,
        },
        artwork,
        now,
    );
    let Value::Dictionary(d) = &mut op else {
        unreachable!("insert_track builds a dictionary")
    };
    if let Some(Value::Dictionary(item)) = d.get_mut("item") {
        item.insert("is_song".into(), false.into());
        let flag = match kind {
            VideoKind::Movie => "is_movie",
            VideoKind::TvShow => "is_tv_show",
            VideoKind::MusicVideo => "is_music_video",
            VideoKind::HomeVideo => "is_home_video",
        };
        item.insert(flag.into(), true.into());
        item.insert("media_kind".into(), u64::from(kind.media_kind()).into());
        // Videos resume where they were left, as iTunes sets them.
        item.insert(
            "remember_bookmark".into(),
            (kind != VideoKind::MusicVideo).into(),
        );
        if let Some(d) = t.description.as_deref().filter(|d| !d.is_empty()) {
            item.insert("description".into(), d.into());
        }
        if kind == VideoKind::TvShow {
            if let Some(show) = t.show.as_deref().filter(|s| !s.is_empty()) {
                item.insert("series_name".into(), show.into());
                item.insert("sort_series_name".into(), sort_name(show).into());
                // iTunes lists an episode's show as its album and artist
                // when they're empty, which is how the phone groups it.
                if t.album.is_none() {
                    let album = match t.season {
                        Some(s) => format!("{show}, Season {s}"),
                        None => show.to_owned(),
                    };
                    item.insert("sort_album".into(), sort_name(&album).to_owned().into());
                    item.insert("album".into(), album.into());
                }
                if t.artist.is_none() {
                    item.insert("artist".into(), show.into());
                    item.insert("sort_artist".into(), sort_name(show).into());
                }
                let mut grouped = t.clone();
                grouped.album = item
                    .get("album")
                    .and_then(Value::as_string)
                    .map(str::to_owned);
                grouped.artist = item
                    .get("artist")
                    .and_then(Value::as_string)
                    .map(str::to_owned);
                item.insert("album_pid".into(), pid(album_pid(&grouped)));
                item.insert("artist_pid".into(), pid(artist_pid(&grouped)));
            }
            if let Some(s) = t.season {
                item.insert("season_number".into(), u64::from(s).into());
            }
            if let Some(e) = t.episode {
                item.insert("episode_sort_id".into(), u64::from(e).into());
                item.insert("track_number".into(), u64::from(e).into());
            }
            if let Some(id) = t.episode_id.as_deref() {
                item.insert("episode_id".into(), id.into());
            }
        }
    }
    if let Some(Value::Dictionary(av)) = d.get_mut("avformat_info") {
        av.insert("has_video".into(), true.into());
        av.insert("bit_rate".into(), u64::from(video.audio_kbps).into());
        av.insert("channels".into(), 2u64.into());
    }
    // The phone keeps the show's details with the picture's (its
    // `item_video` table), so they go in `video_info` too; the importer
    // ignored them in `item` on iOS 10.
    let mut tv: Vec<(&str, Value)> = Vec::new();
    if kind == VideoKind::TvShow {
        if let Some(show) = t.show.as_deref().filter(|s| !s.is_empty()) {
            tv.push(("series_name", show.into()));
            tv.push(("sort_series_name", sort_name(show).into()));
        }
        if let Some(s) = t.season {
            tv.push(("season_number", u64::from(s).into()));
        }
        if let Some(e) = t.episode {
            tv.push(("episode_sort_id", u64::from(e).into()));
        }
        if let Some(id) = t.episode_id.as_deref() {
            tv.push(("episode_id", id.into()));
        }
    }
    d.insert(
        "video_info".into(),
        dict(
            tv.into_iter()
                .chain(vec![
                    ("is_hd", (video.height >= 720 || video.width >= 1280).into()),
                    ("is_anamorphic", false.into()),
                    ("has_alternate_audio", false.into()),
                    ("has_subtitles", false.into()),
                    ("characteristics_valid", true.into()),
                    ("width", u64::from(video.width).into()),
                    ("height", u64::from(video.height).into()),
                    ("bit_rate", u64::from(video.bit_rate).into()),
                ])
                .collect(),
        ),
    );
    op
}

/// Creates a playlist (`update` false) or replaces an existing one's name
/// and members.
pub fn playlist(id: u64, name: &str, members: &[u64], update: bool, now: SystemTime) -> Value {
    let mut op = operation(
        if update {
            "update_playlist"
        } else {
            "insert_playlist"
        },
        id,
    );
    op.insert(
        "container".into(),
        dict(vec![
            ("name", name.into()),
            ("date_created", Value::Date(Date::from(now))),
            ("date_modified", Value::Date(Date::from(now))),
        ]),
    );
    op.insert(
        "container_ui".into(),
        dict(vec![
            ("play_order", 1u64.into()),
            ("album_field_order", 0u64.into()),
            ("repeat_mode", 0u64.into()),
            ("is_reversed", false.into()),
            ("shuffle_items", false.into()),
            ("has_been_shuffled", false.into()),
        ]),
    );
    op.insert(
        "item_to_container".into(),
        Value::Array(members.iter().map(|&m| pid(m)).collect()),
    );
    Value::Dictionary(op)
}

/// The staged file: a binary plist, signed and written exactly as returned.
pub fn operation_file(revision: u64, operations: Vec<Value>, now: SystemTime) -> Vec<u8> {
    let root = dict(vec![
        ("revision", revision.into()),
        ("timestamp", Value::Date(Date::from(now))),
        ("operations", Value::Array(operations)),
    ]);
    let mut out = Vec::new();
    plist::to_writer_binary(&mut out, &root).expect("writing a plist to memory");
    out
}

/// The name without a leading article, as iTunes sorts it.
fn sort_name(s: &str) -> &str {
    for article in ["The ", "A ", "An "] {
        // `get`: the first bytes may end inside a letter ("Aâ…").
        if s.len() > article.len() && s.get(..article.len()).is_some_and(|p| p.eq_ignore_ascii_case(article)) {
            return &s[article.len()..];
        }
    }
    s
}

/// The phone groups albums and artists by name; these IDs only have to be
/// stable, so they are made from the names (FNV-1a).
pub fn album_pid(t: &Track) -> u64 {
    let artist = t
        .album_artist
        .as_deref()
        .or(t.artist.as_deref())
        .unwrap_or_default();
    name_id(&["album", artist, t.album.as_deref().unwrap_or_default()])
}

pub fn artist_pid(t: &Track) -> u64 {
    let artist = t
        .album_artist
        .as_deref()
        .or(t.artist.as_deref())
        .unwrap_or_default();
    name_id(&["artist", artist])
}

fn name_id(parts: &[&str]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for part in parts {
        for b in part.to_lowercase().bytes().chain([0]) {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    // Host allocators avoid small values.
    h | (1 << 62)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sort_names_leave_letters_whole() {
        assert_eq!(sort_name("The Who"), "Who");
        assert_eq!(sort_name("an Album"), "Album");
        assert_eq!(sort_name("Aâ ha"), "Aâ ha");
        assert_eq!(sort_name("Zażółć"), "Zażółć");
        assert_eq!(sort_name("The"), "The");
    }


    fn track() -> Track {
        Track {
            persistent_id: 0xD000_0000_0000_0001,
            title: Some("The Song".into()),
            artist: Some("Band".into()),
            album: Some("An Album".into()),
            track_number: Some(3),
            year: Some(2013),
            duration_ms: Some(3000),
            bit_rate: Some(256),
            sample_rate: Some(44_100),
            play_count: 2,
            ..Track::default()
        }
    }

    fn get<'a>(v: &'a Value, path: &[&str]) -> &'a Value {
        path.iter().fold(v, |v, k| &v.as_dictionary().unwrap()[*k])
    }

    #[test]
    fn podcasts_and_audiobooks_are_marked() {
        let audio = Audio {
            format: 502,
            kind: "AAC audio file",
            bit_rate: 64,
            sample_rate: 44_100,
            duration_ms: 1000,
        };
        let t = Track {
            persistent_id: 1,
            title: Some("Episode".into()),
            media: MediaKind::Podcast,
            ..Track::default()
        };
        let op = insert_track(&t, &audio, None, SystemTime::UNIX_EPOCH);
        let item = op.as_dictionary().unwrap()["item"].as_dictionary().unwrap();
        assert_eq!(item["is_song"].as_boolean(), Some(false));
        assert_eq!(item["is_podcast"].as_boolean(), Some(true));
        assert_eq!(item["remember_bookmark"].as_boolean(), Some(true));
        assert_eq!(item["media_kind"].as_unsigned_integer(), Some(4));
        let book = Track {
            media: MediaKind::Audiobook,
            ..t
        };
        let op = insert_track(&book, &audio, None, SystemTime::UNIX_EPOCH);
        let item = op.as_dictionary().unwrap()["item"].as_dictionary().unwrap();
        assert_eq!(item["is_audio_book"].as_boolean(), Some(true));
        assert_eq!(item["media_kind"].as_unsigned_integer(), Some(8));
    }

    #[test]
    fn describes_audio_files() {
        let t = track();
        let aac = Audio::of(&t, "m4a", None).unwrap();
        assert_eq!((aac.format, aac.kind), (502, "AAC audio file"));
        let lossless = Track {
            bit_rate: Some(1000),
            sample_rate: Some(96_000),
            ..track()
        };
        assert_eq!(Audio::of(&lossless, "m4a", None).unwrap().format, 601);
        // Converted: AAC at the target rate, resampled.
        let converted = Audio::of(&lossless, "m4a", Some(Encoding::Aac(256))).unwrap();
        assert_eq!(
            (converted.format, converted.bit_rate, converted.sample_rate),
            (502, 256, 48_000)
        );
        let flac = Audio::of(&lossless, "m4a", Some(Encoding::Alac16)).unwrap();
        assert_eq!((flac.format, flac.sample_rate), (601, 44_100));
        assert_eq!(Audio::of(&t, "MP3", None).unwrap().format, 301);
        assert_eq!(Audio::of(&t, "flac", None), None);
    }

    #[test]
    fn builds_an_insert_like_apples() {
        let t = track();
        let audio = Audio::of(&t, "m4a", None).unwrap();
        let art = Artwork {
            cache_id: 3100,
            size: 1000,
        };
        let op = insert_track(&t, &audio, Some(art), SystemTime::UNIX_EPOCH);
        assert_eq!(get(&op, &["operation"]).as_string(), Some("insert_track"));
        // The top bit is set, so the wire PID is negative.
        assert_eq!(
            get(&op, &["pid"]).as_signed_integer(),
            Some(0xD000_0000_0000_0001u64 as i64)
        );
        assert_eq!(get(&op, &["item", "sort_name"]).as_string(), Some("Song"));
        assert_eq!(get(&op, &["item", "sort_album"]).as_string(), Some("Album"));
        assert_eq!(
            get(&op, &["item", "total_time_ms"]).as_unsigned_integer(),
            Some(3000)
        );
        assert_eq!(
            get(&op, &["item", "artwork_checksum"]).as_unsigned_integer(),
            Some(1017)
        );
        assert_eq!(
            get(&op, &["avformat_info", "duration"]).as_unsigned_integer(),
            Some(132_300)
        );
        assert_eq!(
            get(&op, &["avformat_info", "sample_rate"]).as_real(),
            Some(44_100.0)
        );
        assert_eq!(
            get(&op, &["location", "kind"]).as_string(),
            Some("AAC audio file")
        );
        assert_eq!(
            get(&op, &["item_stats", "has_been_played"]).as_boolean(),
            Some(true)
        );
        let stats = get(&op, &["item_stats"]).as_dictionary().unwrap();
        assert!(!stats.contains_key("user_rating"), "no rating, none sent");
        let rated = Track { rating: Some(80), ..t.clone() };
        let op = insert_track(&rated, &audio, None, SystemTime::UNIX_EPOCH);
        assert_eq!(get(&op, &["item_stats", "user_rating"]).as_unsigned_integer(), Some(80));
        let item = get(&op, &["item"]).as_dictionary().unwrap();
        assert!(!item.contains_key("album_artist") && !item.contains_key("disc_number"));
        // Tracks of one album share its ID; another artist's album differs.
        let other = Track {
            artist: Some("Someone Else".into()),
            ..track()
        };
        assert_eq!(album_pid(&t), album_pid(&track()));
        assert_ne!(album_pid(&t), album_pid(&other));
    }

    #[test]
    fn describes_a_tv_episode() {
        let t = Track {
            persistent_id: 0xB7B7_0000_0000_0008,
            title: Some("The Episode".into()),
            duration_ms: Some(1_327_242),
            video_kind: Some(VideoKind::TvShow),
            show: Some("Some Show".into()),
            season: Some(1),
            episode: Some(8),
            episode_id: Some("S01E08".into()),
            ..Track::default()
        };
        let v = VideoFile {
            audio_kbps: 160,
            sample_rate: 48_000,
            duration_ms: 1_327_242,
            bit_rate: 1200,
            width: 1920,
            height: 1080,
        };
        let op = insert_video(&t, &v, None, SystemTime::UNIX_EPOCH);
        assert_eq!(get(&op, &["item", "is_song"]).as_boolean(), Some(false));
        assert_eq!(get(&op, &["item", "is_tv_show"]).as_boolean(), Some(true));
        assert_eq!(
            get(&op, &["item", "media_kind"]).as_unsigned_integer(),
            Some(64)
        );
        assert_eq!(
            get(&op, &["item", "series_name"]).as_string(),
            Some("Some Show")
        );
        assert_eq!(
            get(&op, &["item", "album"]).as_string(),
            Some("Some Show, Season 1")
        );
        assert_eq!(
            get(&op, &["item", "season_number"]).as_unsigned_integer(),
            Some(1)
        );
        assert_eq!(
            get(&op, &["item", "episode_sort_id"]).as_unsigned_integer(),
            Some(8)
        );
        assert_eq!(
            get(&op, &["item", "episode_id"]).as_string(),
            Some("S01E08")
        );
        assert_eq!(
            get(&op, &["avformat_info", "has_video"]).as_boolean(),
            Some(true)
        );
        assert_eq!(get(&op, &["video_info", "is_hd"]).as_boolean(), Some(true));
        assert_eq!(
            get(&op, &["video_info", "season_number"]).as_unsigned_integer(),
            Some(1)
        );
        assert_eq!(
            get(&op, &["video_info", "series_name"]).as_string(),
            Some("Some Show")
        );
        assert_eq!(
            get(&op, &["location", "kind"]).as_string(),
            Some("MPEG-4 video file")
        );
    }

    #[test]
    fn writes_a_binary_operation_file() {
        let now = SystemTime::UNIX_EPOCH;
        let ops = vec![
            update_db_info(-5, 7),
            playlist(0xAB, "road trip", &[1, u64::MAX], false, now),
            delete_track(9),
        ];
        let bytes = operation_file(11, ops, now);
        assert!(bytes.starts_with(b"bplist00"));
        let back: Value = plist::from_bytes(&bytes).unwrap();
        assert_eq!(get(&back, &["revision"]).as_unsigned_integer(), Some(11));
        let ops = get(&back, &["operations"]).as_array().unwrap();
        assert_eq!(
            get(&ops[0], &["db_info", "primary_container_pid"]).as_signed_integer(),
            Some(7)
        );
        let members = get(&ops[1], &["item_to_container"]).as_array().unwrap();
        assert_eq!(members[1].as_signed_integer(), Some(-1));
        assert_eq!(
            get(&ops[2], &["operation"]).as_string(),
            Some("delete_track")
        );
        assert_eq!(file_name(0), "Sync_00000000.plist");
    }
}
