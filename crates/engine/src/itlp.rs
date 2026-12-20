//! The SQLite music databases of iPhone OS 3.x (`iTunes Library.itlp`),
//! which the phone's music player reads next to the iTunesCDB.
//!
//! They're made the way iTunes and libgpod (itdb_sqlite.c) make them:
//! created fresh in the layout iTunes writes ([`SCHEMA`], libgpod's), filled
//! from the same tracks and playlists as the iTunesCDB, then put through the
//! SQL the phone hands out for this (`com.apple.mobile.iTunes.
//! SQLMusicLibraryPostProcessCommands`), which turns them into the layout
//! the phone reads. On first opening them the phone upgrades them further
//! itself (indexes in its own collations, ICU sort keys), which is why its
//! own copies can't be used as templates: they're past that point.
//! `Locations.itdb.cbk` is then signed with hash72.
//!
//! The post-process SQL calls `ML3Section`, a function of the phone's; a
//! stand-in is registered here, along with libgpod's iPhoneSortKey and
//! iPhoneSortSection.

use bettertunes_core::hash72::{self, HashInfo};
use bettertunes_core::itunesdb::{media, Database, DbTrack};
use rusqlite::functions::FunctionFlags;
use rusqlite::{params, Connection};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

/// The files, in the order the post-process SQL attaches them.
pub const FILES: [&str; 5] = [
    "Library.itdb",
    "Dynamic.itdb",
    "Extras.itdb",
    "Genius.itdb",
    "Locations.itdb",
];
pub const CBK: &str = "Locations.itdb.cbk";

/// Seconds since 2001, as the databases keep dates.
fn since_2001(unix: u64) -> i64 {
    unix as i64 - 978_307_200
}

/// A stable 64-bit ID for an album, artist or composer name.
fn name_pid(kind: &str, name: &str) -> i64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in kind.bytes().chain([0]).chain(name.to_lowercase().bytes()) {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    (h | 1) as i64
}

/// libgpod's iPhoneSortKey: a sort key in the phone's format, for ASCII
/// at least (anything else sorts like "-").
pub fn sort_key(s: Option<&str>) -> Vec<u8> {
    let Some(s) = s.filter(|s| !s.is_empty()) else {
        return vec![0x31, 0x01, 0x01, 0x00];
    };
    let upper = s.to_ascii_uppercase();
    let bytes = upper.as_bytes();
    let mut len = 0;
    let mut words = 0;
    for &c in bytes {
        if c.is_ascii_alphanumeric() {
            len += 1;
        } else if c == b' ' {
            words += 1;
            len += 1;
        } else {
            len += 2;
        }
    }
    words += 1;
    let word_offset = 1 + len + 3;
    let mut buf = vec![0u8; word_offset + words * 2 + 1];
    let mut at = 0;
    buf[at] = 0x30;
    at += 1;
    let (mut word, mut word_len) = (0, 0usize);
    for &c in bytes {
        word_len += 1;
        if c.is_ascii_alphanumeric() {
            buf[at] = c.wrapping_sub(0x55u8.wrapping_sub(c));
            at += 1;
            continue;
        }
        let pair: [u8; 2] = match c {
            b' ' => {
                buf[at] = 0x06;
                at += 1;
                word_len -= 1;
                buf[word_offset + word * 2] = 0x8f;
                buf[word_offset + word * 2 + 1] = 0x86u8.wrapping_sub(word_len as u8);
                word += 1;
                word_len = 0;
                continue;
            }
            b':' => [0x07, 0xd8],
            b',' => [0x07, 0xb2],
            b'.' => [0x08, 0x51],
            b'\'' => [0x07, 0x31],
            _ => [0x07, 0x90],
        };
        buf[at..at + 2].copy_from_slice(&pair);
        at += 2;
    }
    buf[word_offset + word * 2] = 0x8f;
    buf[word_offset + word * 2 + 1] = (3 + word_len) as u8;
    buf[word_offset - 3] = 0x01;
    buf[word_offset - 2] = (bytes.len() + 4) as u8;
    buf[word_offset - 1] = 0x01;
    buf
}

/// libgpod's iPhoneSortSection: 0–25 for A–Z, 26 for anything else.
pub fn sort_section(key: &[u8]) -> i64 {
    match key {
        [0x30, c, ..] if (0x2d..=0x5f).contains(c) => i64::from((c - 0x2d) / 2),
        _ => 26,
    }
}

fn register_functions(conn: &Connection) -> rusqlite::Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    let text = |ctx: &rusqlite::functions::Context| -> Option<String> {
        ctx.get::<Option<String>>(0).ok().flatten()
    };
    conn.create_scalar_function("iPhoneSortKey", 1, flags, move |ctx| {
        Ok(sort_key(text(ctx).as_deref()))
    })?;
    conn.create_scalar_function("iPhoneSortSection", 1, flags, |ctx| {
        let key = match ctx.get_raw(0) {
            rusqlite::types::ValueRef::Blob(b) | rusqlite::types::ValueRef::Text(b) => b.to_vec(),
            _ => Vec::new(),
        };
        Ok(sort_section(&key))
    })?;
    // Stand-ins for the phone's own functions, which its triggers call.
    conn.create_scalar_function("ML3Section", 1, flags, move |ctx| {
        Ok(sort_section(&sort_key(text(ctx).as_deref())))
    })?;
    conn.create_scalar_function("icu_data_for_string", 1, flags, move |ctx| {
        Ok(sort_key(text(ctx).as_deref()))
    })?;
    conn.create_scalar_function("icu_section_data_for_string", 1, flags, move |ctx| {
        Ok(sort_key(text(ctx).as_deref()))
    })?;
    Ok(())
}

/// How a name sorts: case-folded, without a leading article, as iTunes
/// sorts.
fn sort_name(s: &str) -> String {
    let lower = s.to_lowercase();
    for article in ["the ", "a ", "an "] {
        if let Some(rest) = lower.strip_prefix(article).filter(|r| !r.is_empty()) {
            return rest.to_owned();
        }
    }
    lower
}

/// Ranks (100, 200, ...) of the distinct values, in sort order; a missing
/// value ranks 100, as libgpod has it.
struct Orders(HashMap<String, i64>);

impl Orders {
    fn new<'a>(values: impl Iterator<Item = Option<&'a str>>) -> Orders {
        let set: BTreeSet<(String, &str)> = values
            .flatten()
            .filter(|v| !v.is_empty())
            .map(|v| (sort_name(v), v))
            .collect();
        let mut map = HashMap::new();
        for (i, (_, v)) in set.into_iter().enumerate() {
            map.entry(v.to_owned()).or_insert((i as i64 + 1) * 100);
        }
        Orders(map)
    }

    fn of(&self, v: Option<&str>) -> i64 {
        v.and_then(|v| self.0.get(v)).copied().unwrap_or(100)
    }
}

fn non_empty(s: &Option<String>) -> Option<&str> {
    s.as_deref().filter(|s| !s.is_empty())
}

fn artist(t: &DbTrack) -> Option<&str> {
    non_empty(&t.artist)
}

/// The album artist, or the artist when there's none.
fn album_artist(t: &DbTrack) -> Option<&str> {
    non_empty(&t.album_artist).or(artist(t))
}

/// The path under `iTunes_Control/Music` of a device location
/// (":iTunes_Control:Music:F00:ABCD.m4a" → "F00/ABCD.m4a").
fn music_path(location: &str) -> String {
    location
        .trim_start_matches(':')
        .splitn(3, ':')
        .nth(2)
        .unwrap_or_default()
        .replace(':', "/")
}

/// The file extension as the four-character code the device wants.
fn extension(location: &str) -> i64 {
    let ext = location.rsplit('.').next().unwrap_or_default();
    let mut code = 0u32;
    for i in 0..4 {
        let c = ext.as_bytes().get(i).map_or(b' ', u8::to_ascii_uppercase);
        code = (code << 8) | u32::from(c);
    }
    i64::from(code)
}

fn audio_format(location: &str) -> i64 {
    if location.to_ascii_lowercase().ends_with(".mp3") {
        301
    } else {
        502
    }
}

/// How iTunes lays the databases out before the post-process SQL (from
/// libgpod's itdb_sqlite_queries.h, Nikias Bassen, LGPL 2.1).
pub const SCHEMA: [(&str, &str); 5] = [
    ("Library.itdb", include_str!("itlp_library.sql")),
    ("Dynamic.itdb", "CREATE TABLE item_stats (item_pid INTEGER NOT NULL, has_been_played INTEGER DEFAULT 0, date_played INTEGER DEFAULT 0, play_count_user INTEGER DEFAULT 0, play_count_recent INTEGER DEFAULT 0, date_skipped INTEGER DEFAULT 0, skip_count_user INTEGER DEFAULT 0, skip_count_recent INTEGER DEFAULT 0, bookmark_time_ms REAL, bookmark_time_ms_common REAL, user_rating INTEGER DEFAULT 0, user_rating_common INTEGER DEFAULT 0, rental_expired INTEGER DEFAULT 0, hidden INTEGER DEFAULT 0, deleted INTEGER DEFAULT 0, has_changes INTEGER DEFAULT 0, PRIMARY KEY (item_pid));
CREATE TABLE container_ui (container_pid INTEGER NOT NULL, play_order INTEGER DEFAULT 0, is_reversed INTEGER DEFAULT 0, album_field_order INTEGER DEFAULT 0, repeat_mode INTEGER DEFAULT 0, shuffle_items INTEGER DEFAULT 0, has_been_shuffled INTEGER DEFAULT 0, PRIMARY KEY (container_pid));
CREATE TABLE rental_info (item_pid INTEGER NOT NULL, rental_date_started INTEGER DEFAULT 0, rental_duration INTEGER DEFAULT 0, rental_playback_date_started INTEGER DEFAULT 0, rental_playback_duration INTEGER DEFAULT 0, is_demo INTEGER DEFAULT 0, PRIMARY KEY (item_pid));"),
    ("Extras.itdb", "CREATE TABLE chapter (item_pid INTEGER NOT NULL, data BLOB, PRIMARY KEY (item_pid));
CREATE TABLE lyrics (item_pid INTEGER NOT NULL, checksum INTEGER, lyrics TEXT, PRIMARY KEY (item_pid));
ANALYZE sqlite_master;
CREATE TABLE db_schema_upgrade_info (user_version INTEGER, device_version INTEGER);
INSERT INTO db_schema_upgrade_info VALUES(8,19);"),
    ("Genius.itdb", "CREATE TABLE genius_metadata (genius_id INTEGER NOT NULL, version INTEGER, data BLOB, PRIMARY KEY (genius_id));
CREATE TABLE genius_similarities (genius_id INTEGER NOT NULL, version INTEGER, data BLOB, PRIMARY KEY (genius_id));
CREATE TABLE genius_config (id INTEGER NOT NULL, version INTEGER, default_num_results INTEGER DEFAULT 0, min_num_results INTEGER DEFAULT 0, data BLOB, PRIMARY KEY (id), UNIQUE (version));"),
    ("Locations.itdb", "CREATE TABLE location (item_pid INTEGER NOT NULL, sub_id INTEGER NOT NULL DEFAULT 0, base_location_id INTEGER DEFAULT 0, location_type INTEGER, location TEXT, extension INTEGER, kind_id INTEGER DEFAULT 0, date_created INTEGER DEFAULT 0, file_size INTEGER DEFAULT 0, file_creator INTEGER, file_type INTEGER, num_dir_levels_file INTEGER, num_dir_levels_lib INTEGER, PRIMARY KEY (item_pid,sub_id));
CREATE TABLE base_location (id INTEGER NOT NULL, path TEXT, PRIMARY KEY (id));
ANALYZE sqlite_master;
INSERT INTO sqlite_stat1 VALUES('location','sqlite_autoindex_location_1','1 1 1');"),
];

/// What carries over from the phone's previous databases, if it has them.
#[derive(Debug, Default)]
struct Previous {
    /// version_info: major, minor, platform.
    version: Option<(i64, i64, i64)>,
    /// db_info: library pid, audio and subtitle language.
    info: Option<(i64, i64, i64)>,
    base_locations: Vec<(i64, String)>,
    /// item_stats rows by item pid, as they were.
    stats: HashMap<i64, Vec<rusqlite::types::Value>>,
}

fn previous(dir: &Path) -> Previous {
    let mut prev = Previous::default();
    if let Ok(conn) = Connection::open_with_flags(
        dir.join("Library.itdb"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ) {
        prev.version = conn
            .query_row(
                "SELECT major, minor, platform FROM version_info LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .ok();
        prev.info = conn
            .query_row(
                "SELECT pid, audio_language, subtitle_language FROM db_info LIMIT 1",
                [],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get::<_, Option<i64>>(1)?.unwrap_or(-1),
                        r.get::<_, Option<i64>>(2)?.unwrap_or(-1),
                    ))
                },
            )
            .ok();
    }
    if let Ok(conn) = Connection::open_with_flags(
        dir.join("Locations.itdb"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ) {
        if let Ok(mut q) = conn.prepare("SELECT id, path FROM base_location") {
            prev.base_locations = q
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .map(|rows| rows.flatten().collect())
                .unwrap_or_default();
        }
    }
    if let Ok(conn) = Connection::open_with_flags(
        dir.join("Dynamic.itdb"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ) {
        if let Ok(mut q) = conn.prepare(STATS_SELECT) {
            prev.stats = q
                .query_map([], |r| {
                    let row: Vec<rusqlite::types::Value> = (0..STATS_COLUMNS.len())
                        .map(|i| r.get(i))
                        .collect::<rusqlite::Result<_>>()?;
                    Ok((r.get::<_, i64>(0)?, row))
                })
                .map(|rows| rows.flatten().collect())
                .unwrap_or_default();
        }
    }
    prev
}

/// The play statistics kept from one sync to the next.
const STATS_COLUMNS: [&str; 12] = [
    "item_pid",
    "has_been_played",
    "date_played",
    "play_count_user",
    "play_count_recent",
    "date_skipped",
    "skip_count_user",
    "skip_count_recent",
    "bookmark_time_ms",
    "bookmark_time_ms_common",
    "user_rating",
    "user_rating_common",
];
const STATS_SELECT: &str = "SELECT item_pid, has_been_played, date_played, play_count_user, play_count_recent, date_skipped, skip_count_user, skip_count_recent, bookmark_time_ms, bookmark_time_ms_common, user_rating, user_rating_common FROM item_stats";

/// Makes the databases in `out` for `db`, carrying over what's in `old`
/// (the phone's previous files, if any), runs the phone's post-process SQL,
/// and writes `Locations.itdb.cbk`. `master` is the device's own main list:
/// its pid (the iTunesCDB's master playlist) and name.
pub fn write(
    old: Option<&Path>,
    out: &Path,
    db: &Database,
    master: (i64, &str),
    info: &HashInfo,
    post_process: Option<&plist::Value>,
) -> Result<(), String> {
    let prev = old.map(previous).unwrap_or_default();
    std::fs::create_dir_all(out).map_err(|e| e.to_string())?;
    for (file, schema) in SCHEMA {
        let path = out.join(file);
        let _ = std::fs::remove_file(&path);
        let conn = Connection::open(&path).map_err(|e| e.to_string())?;
        conn.execute_batch(schema)
            .map_err(|e| format!("creating {file}: {e}"))?;
    }
    fill(out, db, master, &prev).map_err(|e| format!("writing the music databases: {e}"))?;
    if let Some(cmds) = post_process {
        post(out, cmds).map_err(|e| format!("running the device's database commands: {e}"))?;
    }
    let locations = std::fs::read(out.join("Locations.itdb")).map_err(|e| e.to_string())?;
    std::fs::write(out.join(CBK), hash72::cbk(&locations, info)).map_err(|e| e.to_string())
}

fn fill(
    dir: &Path,
    db: &Database,
    (master_pid, master_name): (i64, &str),
    prev: &Previous,
) -> rusqlite::Result<()> {
    let conn = Connection::open(dir.join("Library.itdb"))?;
    for (name, file) in [("dyn", "Dynamic.itdb"), ("loc", "Locations.itdb")] {
        conn.execute(
            "ATTACH DATABASE ?1 AS ?2",
            params![dir.join(file).to_string_lossy(), name],
        )?;
    }
    let tx = conn.unchecked_transaction()?;
    let (major, minor, platform) = prev
        .version
        .unwrap_or((1, i64::from(itunesdb_version(db)), 1));
    tx.execute(
        "INSERT INTO version_info VALUES (1, ?1, ?2, 0, 0, 0, ?3)",
        params![major, minor, platform],
    )?;
    let (lib_pid, audio, subtitle) = prev.info.unwrap_or((db.id as i64, -1, -1));
    tx.execute(
        "INSERT INTO db_info VALUES (?1, ?2, NULL, ?3, ?4, NULL, NULL, NULL)",
        params![lib_pid, master_pid, audio, subtitle],
    )?;
    let bases = if prev.base_locations.is_empty() {
        vec![
            (1, "iTunes_Control/Music".to_owned()),
            (4, "Podcasts".into()),
            (6, "iTunes_Control/Ringtones".into()),
        ]
    } else {
        prev.base_locations.clone()
    };
    for (id, path) in &bases {
        tx.execute(
            "INSERT INTO loc.base_location (id, path) VALUES (?1, ?2)",
            params![id, path],
        )?;
    }

    let tracks = &db.tracks;
    let orders = [
        Orders::new(tracks.iter().map(|t| non_empty(&t.title))),
        Orders::new(tracks.iter().map(artist)),
        Orders::new(tracks.iter().map(|t| non_empty(&t.album))),
        Orders::new(tracks.iter().map(|t| non_empty(&t.genre))),
        Orders::new(tracks.iter().map(|t| non_empty(&t.composer))),
        Orders::new(tracks.iter().map(album_artist)),
        Orders::new(tracks.iter().map(|t| non_empty(&t.show))),
    ];
    let [o_title, o_artist, o_album, o_genre, o_composer, o_album_artist, o_series] = &orders;

    let mut genres: HashMap<&str, i64> = HashMap::new();
    for t in tracks {
        if let Some(g) = non_empty(&t.genre) {
            if !genres.contains_key(g) {
                let id = genres.len() as i64 + 1;
                tx.execute(
                    "INSERT INTO genre_map (id, genre, genre_order) VALUES (?1, ?2, ?3)",
                    params![id, g, o_genre.of(Some(g))],
                )?;
                genres.insert(g, id);
            }
        }
    }
    let album_pid = |t: &DbTrack| {
        non_empty(&t.album)
            .map(|al| {
                name_pid(
                    "album",
                    &format!("{}\u{0}{al}", album_artist(t).unwrap_or_default()),
                )
            })
            .unwrap_or(0)
    };
    for t in tracks {
        let pid = t.dbid as i64;
        let kind = if t.media_type == 0 {
            media::AUDIO
        } else {
            t.media_type
        };
        if let Some(a) = artist(t) {
            tx.execute(
                "INSERT OR IGNORE INTO artist VALUES (?1, 2, 0, 0, ?2, ?3, ?2)",
                params![name_pid("artist", a), a, o_artist.of(Some(a))],
            )?;
        }
        if let Some(c) = non_empty(&t.composer) {
            tx.execute(
                "INSERT OR IGNORE INTO composer (pid, name, name_order, sort_name) VALUES (?1, ?2, ?3, ?2)",
                params![name_pid("composer", c), c, o_composer.of(Some(c))],
            )?;
        }
        if let Some(al) = non_empty(&t.album) {
            tx.execute(
                "INSERT OR IGNORE INTO album VALUES (?1, 2, 0, 0, ?2, 0, ?3, ?4, 0, NULL, ?5)",
                params![
                    album_pid(t),
                    artist(t).map(|a| name_pid("artist", a)).unwrap_or(0),
                    al,
                    o_album_artist.of(album_artist(t)),
                    t.season,
                ],
            )?;
        }
        tx.execute(
            "INSERT INTO item (pid, media_kind, date_modified, year, is_compilation, remember_bookmark,
               exclude_from_shuffle, artwork_status, artwork_cache_id, start_time_ms, stop_time_ms,
               total_time_ms, total_burn_time_ms, track_number, track_count, disc_number, disc_count,
               bpm, relative_volume, eq_preset, radio_stream_status, genre_id, album_pid, artist_pid,
               composer_pid, title, artist, album, album_artist, composer, sort_title, sort_artist,
               sort_album, sort_album_artist, sort_composer, title_order, artist_order, album_order,
               genre_order, composer_order, album_artist_order, album_by_artist_order,
               series_name_order, comment, grouping, description, description_long)
             VALUES (?1, ?2, ?3, ?4, 0, ?5, 0, ?6, ?7, 0, 0, ?8, NULL, ?9, ?10, ?11, ?12, 0, 0, NULL, NULL,
               ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?17, ?18, ?19, ?20, ?21,
               ?22, ?23, ?24, ?25, ?26, ?27, ?27, ?28, NULL, NULL, ?29, NULL)",
            params![
                pid,
                kind,
                since_2001(t.added),
                t.year,
                (media::is_video(kind) || media::is_spoken(kind)) as i64,
                if t.artwork.is_some() { 1 } else { 2 },
                t.artwork.map_or(0, |(id, _)| id),
                f64::from(t.length_ms),
                t.track_number,
                t.track_count,
                t.disc_number,
                t.disc_count,
                non_empty(&t.genre).and_then(|g| genres.get(g)).copied().unwrap_or(0),
                album_pid(t),
                artist(t).map(|a| name_pid("artist", a)).unwrap_or(0),
                non_empty(&t.composer).map(|c| name_pid("composer", c)).unwrap_or(0),
                non_empty(&t.title),
                artist(t),
                non_empty(&t.album),
                album_artist(t),
                non_empty(&t.composer),
                o_title.of(non_empty(&t.title)),
                o_artist.of(artist(t)),
                o_album.of(non_empty(&t.album)),
                o_genre.of(non_empty(&t.genre)),
                o_composer.of(non_empty(&t.composer)),
                o_album_artist.of(album_artist(t)),
                o_series.of(non_empty(&t.show)),
                non_empty(&t.description),
            ],
        )?;
        tx.execute(
            "INSERT INTO avformat_info VALUES (?1, 0, ?2, ?3, ?4, 0, 0, 0, 0, 0, 0, 0, 0)",
            params![
                pid,
                audio_format(&t.location),
                t.bit_rate,
                f64::from(t.sample_rate)
            ],
        )?;
        if media::is_video(kind) {
            tx.execute(
                "INSERT INTO video_info VALUES (?1, 0, 0, 0, 0, 0, 0, 0, ?2, 0, 0, 0, 0, 0, 0, ?3, ?3, ?4, ?5, NULL, NULL, NULL)",
                params![pid, t.season, non_empty(&t.show), non_empty(&t.episode_id), (t.season << 16) | t.episode],
            )?;
        }
        if let Some(k) = non_empty(&t.kind) {
            tx.execute(
                "INSERT OR IGNORE INTO location_kind_map VALUES (?1, ?2)",
                params![kind, k],
            )?;
        }
        tx.execute(
            "INSERT INTO loc.location (item_pid, sub_id, base_location_id, location_type, location, extension,
               kind_id, date_created, file_size)
             VALUES (?1, 0, 1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                pid,
                0x4649_4c45_i64, // "FILE"
                music_path(&t.location),
                extension(&t.location),
                kind,
                since_2001(t.added),
                t.size,
            ],
        )?;
        // Play counts the device kept stay with songs that stay.
        match prev.stats.get(&pid) {
            Some(row) => {
                // The "since last sync" counters start afresh: they were
                // read for `bt pull` before the databases were made.
                let mut row = row.clone();
                for i in [4, 7] {
                    row[i] = rusqlite::types::Value::Integer(0);
                }
                tx.execute(
                    &format!(
                        "INSERT INTO dyn.item_stats ({}) VALUES ({})",
                        STATS_COLUMNS.join(", "),
                        (1..=STATS_COLUMNS.len())
                            .map(|i| format!("?{i}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                    rusqlite::params_from_iter(&row),
                )?;
            }
            None => {
                tx.execute(
                    "INSERT INTO dyn.item_stats (item_pid, user_rating, user_rating_common) VALUES (?1, ?2, 0)",
                    params![pid, t.rating],
                )?;
            }
        }
    }

    // The device's main list holds every track; it's hidden, as iTunes
    // writes it. Then the playlists, ordered by name.
    let by_id: HashMap<u32, &DbTrack> = tracks.iter().map(|t| (t.id, t)).collect();
    let now = since_2001(crate::push::unix_now());
    let mut lists: Vec<(i64, &str, Vec<&DbTrack>, bool)> =
        vec![(master_pid, master_name, tracks.iter().collect(), true)];
    for p in &db.playlists {
        if p.id as i64 == master_pid {
            continue;
        }
        lists.push((
            p.id as i64,
            &p.name,
            p.tracks
                .iter()
                .filter_map(|id| by_id.get(id).copied())
                .collect(),
            false,
        ));
    }
    for (pos, (pid, name, members, hidden)) in lists.iter().enumerate() {
        let mut kinds = 0u32;
        for (i, t) in members.iter().enumerate() {
            tx.execute(
                "INSERT INTO item_to_container VALUES (?1, ?2, ?3, NULL)",
                params![t.dbid as i64, pid, i as i64],
            )?;
            kinds |= if t.media_type == 0 {
                media::AUDIO
            } else {
                t.media_type
            };
        }
        tx.execute(
            "INSERT INTO container (pid, distinguished_kind, date_created, date_modified, name, name_order,
               parent_pid, media_kinds, workout_template_id, is_hidden, smart_is_folder)
             VALUES (?1, 0, ?2, ?2, ?3, ?4, 0, ?5, 0, ?6, 0)",
            params![pid, now, name, pos as i64, kinds, *hidden as i64],
        )?;
        tx.execute(
            "INSERT INTO dyn.container_ui VALUES (?1, 7, 0, 1, 0, 0, 0)",
            [pid],
        )?;
    }
    tx.execute(
        "UPDATE album SET artwork_item_pid = (SELECT item.pid FROM item WHERE item.artwork_cache_id != 0 AND item.album_pid = album.pid LIMIT 1)",
        [],
    )?;
    tx.commit()
}

/// The database version the tracks came with (minor version in
/// version_info when there's nothing to carry over).
fn itunesdb_version(_db: &Database) -> u32 {
    0x75
}

/// Runs the device's post-process SQL: the newest command set's commands,
/// in order, over Library.itdb with the others attached by file name.
fn post(dir: &Path, cmds: &plist::Value) -> rusqlite::Result<()> {
    let Some(dict) = cmds.as_dictionary() else {
        return Ok(());
    };
    let (Some(sql), Some(sets)) = (
        dict.get("SQLCommands")
            .and_then(plist::Value::as_dictionary),
        dict.get("UserVersionCommandSets")
            .and_then(plist::Value::as_dictionary),
    ) else {
        return Ok(());
    };
    let Some(set) = sets
        .iter()
        .filter_map(|(k, v)| Some((k.parse::<u64>().ok()?, v)))
        .max_by_key(|(k, _)| *k)
        .map(|(_, v)| v)
    else {
        return Ok(());
    };
    let names: Vec<&str> = set
        .as_dictionary()
        .and_then(|d| d.get("Commands"))
        .and_then(plist::Value::as_array)
        .map(|a| a.iter().filter_map(plist::Value::as_string).collect())
        .unwrap_or_default();
    let conn = Connection::open(dir.join(FILES[0]))?;
    register_functions(&conn)?;
    for f in &FILES[1..] {
        conn.execute(
            "ATTACH DATABASE ?1 AS ?2",
            params![dir.join(f).to_string_lossy(), f],
        )?;
    }
    let tx = conn.unchecked_transaction()?;
    for name in names {
        if let Some(cmd) = sql.get(name).and_then(plist::Value::as_string) {
            if let Err(e) = tx.execute_batch(cmd) {
                crate::note!("bt: the device's database command {name:?} failed: {e}");
            }
        }
    }
    tx.commit()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sort_keys_match_libgpod() {
        assert_eq!(sort_key(None), [0x31, 0x01, 0x01, 0x00]);
        // "AB": 'A' → 0x41 - (0x55 - 0x41) = 0x2d, 'B' → 0x2f.
        assert_eq!(
            sort_key(Some("ab")),
            [0x30, 0x2d, 0x2f, 0x01, 0x06, 0x01, 0x8f, 0x05, 0x00]
        );
        assert_eq!(sort_section(&sort_key(Some("Apple"))), 0);
        assert_eq!(sort_section(&sort_key(Some("zebra"))), 25);
        assert_eq!(sort_section(&sort_key(Some("2 Steps"))), 26);
    }

    #[test]
    fn paths_and_extensions() {
        assert_eq!(
            music_path(":iTunes_Control:Music:F07:ABCD.m4a"),
            "F07/ABCD.m4a"
        );
        assert_eq!(extension("F07/ABCD.m4a"), 0x4d34_4120);
        assert_eq!(audio_format("x.MP3"), 301);
    }

    /// Makes the databases with a phone's previous ones to carry over from,
    /// and its post-process SQL if saved next to them:
    /// `BT_HASH72_DIR=.../iTunes_Control/iTunes [BT_POST_PROCESS=...plist] cargo test -p bettertunes-cli itlp_real -- --ignored`.
    #[test]
    #[ignore = "needs BT_HASH72_DIR"]
    fn itlp_real_makes_a_phones_databases() {
        use bettertunes_core::itunesdb::DbPlaylist;
        let src = std::path::PathBuf::from(std::env::var("BT_HASH72_DIR").unwrap());
        let info = hash72::extract_from_db(&std::fs::read(src.join("iTunesCDB")).unwrap()).unwrap();
        let post_process = std::env::var("BT_POST_PROCESS")
            .ok()
            .map(|p| plist::Value::from_file(p).unwrap());
        let out = std::env::temp_dir().join(format!("bt-itlp-{}", std::process::id()));
        let song = |id: u32, dbid: u64, title: &str, album: &str| DbTrack {
            id,
            dbid,
            title: Some(title.into()),
            artist: Some("The Band".into()),
            album: Some(album.into()),
            genre: Some("Rock".into()),
            kind: Some("AAC audio file".into()),
            location: format!(":iTunes_Control:Music:F00:{title}.m4a"),
            size: 1000,
            length_ms: 200_000,
            media_type: media::AUDIO,
            added: 1_700_000_000,
            ..Default::default()
        };
        let db = Database {
            id: 1,
            name: "Device".into(),
            tracks: vec![song(100, 11, "Zed", "One"), song(101, 12, "Apple", "Two")],
            playlists: vec![
                DbPlaylist {
                    id: 5,
                    name: "Device".into(),
                    tracks: vec![100, 101],
                },
                DbPlaylist {
                    id: 77,
                    name: "Mix".into(),
                    tracks: vec![101, 100],
                },
            ],
        };
        let old = src.join("iTunes Library.itlp");
        write(
            Some(&old),
            &out,
            &db,
            (5, "Device"),
            &info,
            post_process.as_ref(),
        )
        .unwrap();

        let conn = Connection::open(out.join("Library.itdb")).unwrap();
        let n = |sql: &str| conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(n("SELECT COUNT(*) FROM item WHERE is_song = 1"), 2);
        assert_eq!(n("SELECT title_order FROM item WHERE title = 'Apple'"), 100);
        assert_eq!(n("SELECT title_order FROM item WHERE title = 'Zed'"), 200);
        assert_eq!(n("SELECT COUNT(*) FROM album"), 2);
        assert_eq!(n("SELECT COUNT(*) FROM container"), 2);
        assert_eq!(
            n("SELECT COUNT(*) FROM item_to_container WHERE container_pid = 5"),
            2
        );
        assert_eq!(
            n("SELECT item_pid FROM item_to_container WHERE container_pid = 77 AND physical_order = 0"),
            12
        );
        // The library's identity carries over from the phone's database.
        let old_pid: i64 = Connection::open(old.join("Library.itdb"))
            .unwrap()
            .query_row("SELECT pid FROM db_info", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n("SELECT pid FROM db_info"), old_pid);
        if post_process.is_some() {
            // The post-process turned it into the phone's layout.
            assert_eq!(
                n("SELECT COUNT(*) FROM item WHERE in_songs_collection = 1"),
                2
            );
            assert_eq!(n("SELECT COUNT(*) FROM item_artist"), 1);
            assert_eq!(n("SELECT COUNT(*) FROM album_artist"), 1);
        }
        let loc = Connection::open(out.join("Locations.itdb")).unwrap();
        let path: String = loc
            .query_row(
                "SELECT location FROM location WHERE item_pid = 11",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(path, "F00/Zed.m4a");
        let cbk = std::fs::read(out.join(CBK)).unwrap();
        assert!(hash72::extract_from_cbk(&cbk).is_some());
        std::fs::remove_dir_all(&out).unwrap();
    }
}
