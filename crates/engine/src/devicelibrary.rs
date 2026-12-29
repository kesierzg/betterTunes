//! A device's own music database (iOS 5 and later), read from a copy of
//! its media folder, as a library to sync from: how music goes back onto
//! another device.
//!
//! A database can't simply be copied onto another device: the device signs
//! each item it adds (the `integrity` column), with its own key, and plays
//! nothing whose signature isn't its own. Music then shows but every song
//! is skipped. Synced back song by song, each one is signed by the device
//! it goes onto.

use crate::phone::{self, has};
use bettertunes_core::{Library, MediaKind, Playlist, Track, VideoKind};
use rusqlite::Connection;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// The database inside a media folder.
pub const DATABASE: &str = "iTunes_Control/iTunes/MediaLibrary.sqlitedb";
/// The device's covers inside a media folder, one file per size.
const ARTWORK: &str = "iTunes_Control/iTunes/Artwork";

fn fail(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// The database, with its journal, copied to a folder of its own: opening
/// it can write to the journal, and the backup stays as it was.
struct Copy(PathBuf);

impl Copy {
    fn of(db: &Path) -> Result<Copy, String> {
        let dir = std::env::temp_dir().join(format!(
            "bettertunes-devicelib-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&dir).map_err(fail)?;
        let name = db.file_name().ok_or("no database name")?.to_string_lossy().into_owned();
        for suffix in ["", "-wal", "-shm"] {
            let from = PathBuf::from(format!("{}{suffix}", db.display()));
            if from.is_file() {
                std::fs::copy(&from, dir.join(format!("{name}{suffix}")))
                    .map_err(|e| format!("{}: {e}", from.display()))?;
            }
        }
        Ok(Copy(dir.join(name)))
    }
}

impl Drop for Copy {
    fn drop(&mut self) {
        if let Some(dir) = self.0.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// How the database names an item's sync ID (the persistent ID of the
/// library that put it there): a column of `item_store` (iOS 8 and later)
/// or `item`, else (iOS 6) the item's own pid.
fn sync_id_sql(conn: &Connection) -> &'static str {
    if has(conn, "item_store", Some("sync_id")) {
        "(SELECT s.sync_id FROM item_store s WHERE s.item_pid = i.item_pid)"
    } else if has(conn, "item", Some("sync_id")) {
        "i.sync_id"
    } else {
        "i.item_pid"
    }
}

/// The ID a track gets: its sync ID, else (one bought or made on the
/// device) its pid.
fn track_id(sync_id: Option<i64>, pid: i64) -> u64 {
    match sync_id {
        Some(id) if id != 0 => id as u64,
        _ => pid as u64,
    }
}

/// The music, videos, podcasts and audiobooks of the media folder at
/// `media`, with their play counts, ratings, covers and playlists.
pub fn load(media: &Path) -> Result<Library, String> {
    let db = media.join(DATABASE);
    if !db.is_file() {
        return Err(format!("{}: no music database", db.display()));
    }
    let copy = Copy::of(&db)?;
    let conn = Connection::open(&copy.0).map_err(|e| format!("{}: {e}", db.display()))?;
    // As the device had them: not worked out again from names (a song in
    // an .m4r file stays a song).
    read(&conn, media).map_err(|e| format!("{}: {e}", db.display()))
}

fn read(conn: &Connection, media: &Path) -> rusqlite::Result<Library> {
    let has = |t: &str, c: &str| has(conn, t, Some(c));
    let or_null = |there: bool, sql: &str| if there { sql.to_owned() } else { "NULL".to_owned() };
    // iOS 8 moved the playback details and the video ones into tables of
    // their own.
    let playback = if has("item_playback", "bit_rate") { "p" } else { "e" };
    let video = if has("item_video", "season_number") { "v" } else { "e" };
    let column = |table: &str, alias: &str, c: &str| {
        let real = match alias {
            "p" => "item_playback",
            "v" => "item_video",
            _ => table,
        };
        or_null(has(real, c), &format!("{alias}.{c}"))
    };
    let sql = format!(
        "SELECT i.item_pid, {sync}, i.media_type, {kind}, e.title, a.item_artist, al.album,
                aa.album_artist, g.genre, c.composer, i.track_number, {track_count},
                i.disc_number, {disc_count}, {year}, e.total_time_ms, {size}, {bit_rate},
                {sample_rate}, b.path, e.location, st.play_count_user, st.skip_count_user,
                st.user_rating, st.date_played, a.series_name, {season}, {episode_id},
                {description}, {cache_id}, {episode}
         FROM item i JOIN item_extra e ON e.item_pid = i.item_pid
         JOIN base_location b ON b.base_location_id = i.base_location_id
         LEFT JOIN item_stats st ON st.item_pid = i.item_pid
         LEFT JOIN item_artist a ON a.item_artist_pid = i.item_artist_pid
         LEFT JOIN album al ON al.album_pid = i.album_pid
         LEFT JOIN album_artist aa ON aa.album_artist_pid = i.album_artist_pid
         LEFT JOIN genre g ON g.genre_id = i.genre_id
         LEFT JOIN composer c ON c.composer_pid = i.composer_pid
         {playback_join} {video_join}
         WHERE e.location != ''",
        sync = sync_id_sql(conn),
        kind = or_null(has("item_extra", "media_kind"), "e.media_kind"),
        track_count = or_null(has("item_extra", "track_count"), "e.track_count"),
        disc_count = or_null(has("item_extra", "disc_count"), "e.disc_count"),
        year = or_null(has("item_extra", "year"), "e.year"),
        size = or_null(has("item_extra", "file_size"), "e.file_size"),
        bit_rate = column("item_extra", playback, "bit_rate"),
        sample_rate = column("item_extra", playback, "sample_rate"),
        season = column("item_extra", video, "season_number"),
        episode_id = column("item_extra", video, "episode_id"),
        description = or_null(has("item_extra", "description"), "e.description"),
        cache_id = or_null(has("item_extra", "artwork_cache_id"), "e.artwork_cache_id"),
        episode = or_null(has("item", "episode_sort_id"), "i.episode_sort_id"),
        playback_join = if playback == "p" {
            "LEFT JOIN item_playback p ON p.item_pid = i.item_pid"
        } else {
            ""
        },
        video_join = if video == "v" { "LEFT JOIN item_video v ON v.item_pid = i.item_pid" } else { "" },
    );
    let covers = Covers::read(conn, &media.join(ARTWORK));
    let mut q = conn.prepare(&sql)?;
    let mut pids = HashMap::new();
    let tracks = q
        .query_map([], |r| {
            let text = |i: usize| -> rusqlite::Result<Option<String>> {
                Ok(r.get::<_, Option<String>>(i)?.filter(|s| !s.is_empty()))
            };
            let number = |i: usize| -> rusqlite::Result<Option<i64>> {
                Ok(r.get::<_, Option<f64>>(i)?.map(|n| n as i64).filter(|n| *n > 0))
            };
            let pid: i64 = r.get(0)?;
            let id = track_id(r.get(1)?, pid);
            let kind = r.get::<_, Option<i64>>(3)?.unwrap_or(0) as u32;
            let base: String = r.get(19)?;
            let file: String = r.get(20)?;
            let media_kind = if kind & 0x04 != 0 {
                MediaKind::Podcast
            } else if kind & 0x08 != 0 {
                MediaKind::Audiobook
            } else if kind & 0x4000 != 0 {
                MediaKind::Ringtone
            } else if kind & 0x10_0000 != 0 {
                MediaKind::VoiceMemo
            } else {
                MediaKind::Music
            };
            let video_kind = VideoKind::ALL.into_iter().find(|v| kind & v.media_kind() != 0);
            let track = Track {
                persistent_id: id,
                title: text(4)?,
                artist: text(5)?,
                album: text(6)?,
                album_artist: text(7)?,
                genre: text(8)?,
                composer: text(9)?,
                kind: None,
                track_number: number(10)?.map(|n| n as u16),
                track_count: number(11)?.map(|n| n as u16),
                disc_number: number(12)?.map(|n| n as u16),
                disc_count: number(13)?.map(|n| n as u16),
                year: number(14)?.map(|n| n as u32),
                duration_ms: number(15)?.map(|n| n as u32),
                size: number(16)?.map(|n| n as u64),
                bit_rate: number(17)?.map(|n| n as u32),
                sample_rate: number(18)?.map(|n| n as u32),
                location: Some(media.join(base.trim_matches('/')).join(&file)),
                artwork: number(29)?.and_then(|c| covers.file(c)),
                play_count: number(21)?.unwrap_or(0) as u32,
                skip_count: number(22)?.unwrap_or(0) as u32,
                rating: number(23)?.map(|n| n.min(100) as u8),
                last_played: r.get::<_, Option<f64>>(24)?.and_then(phone::mac_local),
                video_kind,
                show: if video_kind == Some(VideoKind::TvShow) { text(25)? } else { None },
                season: number(26)?.map(|n| n as u32),
                episode: if video_kind == Some(VideoKind::TvShow) { number(30)?.map(|n| n as u32) } else { None },
                episode_id: text(27)?,
                description: text(28)?,
                remote_id: None,
                media: media_kind,
            };
            Ok((pid, track))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let tracks: Vec<Track> = tracks
        .into_iter()
        .map(|(pid, t)| {
            pids.insert(pid, t.persistent_id);
            t
        })
        .collect();
    let playlists = playlists(conn, &pids)?;
    Ok(Library { tracks, playlists })
}

/// The playlists, synced or made on the device; not the device's main list,
/// its built-in ones, or Genius ones. `pids` maps item pids to track IDs.
fn playlists(conn: &Connection, pids: &HashMap<i64, u64>) -> rusqlite::Result<Vec<Playlist>> {
    let has = |t: &str, c: &str| has(conn, t, Some(c));
    let primary: i64 = if has("db_info", "primary_container_pid") {
        conn.query_row("SELECT primary_container_pid FROM db_info", [], |r| r.get(0))
            .unwrap_or(0)
    } else {
        0
    };
    let id = if has("container", "sync_id") { "sync_id" } else { "container_pid" };
    let mut filters = vec!["name IS NOT NULL".to_owned(), "name != ''".to_owned()];
    for (c, cond) in [
        ("distinguished_kind", "distinguished_kind = 0"),
        ("smart_is_genius", "smart_is_genius = 0"),
        ("smart_is_folder", "smart_is_folder = 0"),
    ] {
        if has("container", c) {
            filters.push(cond.to_owned());
        }
    }
    let mut q = conn.prepare(&format!(
        "SELECT container_pid, {id}, name FROM container WHERE container_pid != ?1 AND {}",
        filters.join(" AND ")
    ))?;
    let rows: Vec<(i64, i64, String)> = q
        .query_map([primary], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let rowed = phone::has(conn, "container_item", None);
    let mut out = Vec::new();
    for (pid, sync, name) in rows {
        let members: Vec<i64> = if rowed {
            let mut q = conn.prepare(
                "SELECT item_pid FROM container_item WHERE container_pid = ?1 ORDER BY position",
            )?;
            let m = q.query_map([pid], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            m
        } else {
            let blob: Option<Vec<u8>> = conn
                .query_row("SELECT item_pid_data FROM container_items WHERE container_pid = ?1", [pid], |r| {
                    r.get(0)
                })
                .unwrap_or_default();
            blob.unwrap_or_default().as_chunks::<8>().0.iter().map(|c| i64::from_le_bytes(*c)).collect()
        };
        out.push(Playlist {
            persistent_id: Some(track_id(Some(sync), pid)),
            name,
            is_master: false,
            is_smart: false,
            distinguished_kind: 0,
            track_ids: members.iter().filter_map(|m| pids.get(m).copied()).collect(),
        });
    }
    Ok(out)
}

/// The device's covers (iOS 6 and later): files named after the picture,
/// not the cover's ID, one per size (`HASH_FORMAT.jpg`). The database gives
/// each cover's size in every format, which picks out its files: by the
/// sizes every cover has, then by any others it has. Only the pictures
/// count (the database's size for a `.blob` isn't the file's), and a cover
/// two pictures fit equally is left out.
struct Covers {
    /// Each picture's file sizes by format, and its largest file.
    pictures: Vec<(HashMap<u32, u64>, PathBuf)>,
    /// Pictures by their sizes in the `common` formats.
    index: HashMap<Vec<u64>, Vec<usize>>,
    common: Vec<u32>,
    /// Each cover's sizes by format, by its ID.
    sizes: HashMap<i64, HashMap<u32, u64>>,
}

impl Covers {
    fn read(conn: &Connection, dir: &Path) -> Covers {
        let mut covers =
            Covers { pictures: Vec::new(), index: HashMap::new(), common: Vec::new(), sizes: HashMap::new() };
        if !has(conn, "artwork_info", Some("format_id")) {
            return covers;
        }
        let mut groups: HashMap<String, (HashMap<u32, u64>, Option<(u64, PathBuf)>)> = HashMap::new();
        for sub in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            for file in std::fs::read_dir(sub.path()).into_iter().flatten().flatten() {
                let name = file.file_name().to_string_lossy().into_owned();
                let Some((stem, ext)) = name.rsplit_once('.') else { continue };
                let Some((hash, format)) = stem.rsplit_once('_') else { continue };
                let (Ok(format), Ok(meta)) = (format.parse::<u32>(), file.metadata()) else { continue };
                if !matches!(ext.to_ascii_lowercase().as_str(), "jpg" | "jpeg" | "png") {
                    continue;
                }
                let key = format!("{}/{hash}", sub.file_name().to_string_lossy());
                let group = groups.entry(key).or_default();
                group.0.insert(format, meta.len());
                if group.1.as_ref().is_none_or(|(size, _)| meta.len() > *size) {
                    group.1 = Some((meta.len(), file.path()));
                }
            }
        }
        covers.pictures = groups.into_values().filter_map(|(sizes, best)| Some((sizes, best?.1))).collect();
        let formats: HashSet<u32> = covers.pictures.iter().flat_map(|(s, _)| s.keys().copied()).collect();
        if let Ok(mut q) = conn.prepare(
            // The ID is text there (a number in item_extra).
            "SELECT CAST(cache_id AS INTEGER), format_id, length FROM artwork_info",
        ) {
            let rows = q.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)));
            for (id, format, length) in rows.into_iter().flatten().flatten() {
                if formats.contains(&(format as u32)) {
                    covers.sizes.entry(id).or_default().insert(format as u32, length as u64);
                }
            }
        }
        let mut common: Option<HashSet<u32>> = None;
        for sizes in covers.sizes.values() {
            let these: HashSet<u32> = sizes.keys().copied().collect();
            common = Some(match common {
                None => these,
                Some(c) => c.intersection(&these).copied().collect(),
            });
        }
        covers.common = common.unwrap_or_default().into_iter().collect();
        covers.common.sort_unstable();
        if covers.common.is_empty() {
            return covers;
        }
        for (i, (sizes, _)) in covers.pictures.iter().enumerate() {
            if let Some(key) = covers.common.iter().map(|f| sizes.get(f).copied()).collect::<Option<Vec<u64>>>() {
                covers.index.entry(key).or_default().push(i);
            }
        }
        covers
    }

    fn file(&self, id: i64) -> Option<PathBuf> {
        let sizes = self.sizes.get(&id)?;
        let key: Vec<u64> = self.common.iter().map(|f| sizes.get(f).copied()).collect::<Option<_>>()?;
        let fits: Vec<usize> = self
            .index
            .get(&key)?
            .iter()
            .copied()
            .filter(|&i| sizes.iter().all(|(f, n)| self.pictures[i].0.get(f).is_none_or(|m| m == n)))
            .collect();
        match fits[..] {
            [one] => Some(self.pictures[one].1.clone()),
            _ => None,
        }
    }
}

/// Items of the device's database at `device_db` that are a copy of those
/// in `copied_db` as they were, signature and all (a media folder copied
/// onto another device): by the ID a sync knows them by. The device skips
/// them as invalid until they're synced again.
pub fn copied_items(device_db: &Path, copied_db: &Path) -> Result<HashSet<u64>, String> {
    let signatures = |db: &Path| -> Result<HashMap<u64, Vec<u8>>, String> {
        let copy = Copy::of(db)?;
        let conn = Connection::open(&copy.0).map_err(fail)?;
        if !has(&conn, "item_extra", Some("integrity")) {
            return Ok(HashMap::new());
        }
        let sql = format!(
            "SELECT i.item_pid, {}, e.integrity FROM item i JOIN item_extra e ON e.item_pid = i.item_pid
             WHERE e.integrity IS NOT NULL AND length(e.integrity) > 0",
            sync_id_sql(&conn)
        );
        let mut q = conn.prepare(&sql).map_err(fail)?;
        let rows = q
            .query_map([], |r| Ok((track_id(r.get(1)?, r.get(0)?), r.get::<_, Vec<u8>>(2)?)))
            .map_err(fail)?
            .collect::<rusqlite::Result<HashMap<_, _>>>()
            .map_err(fail)?;
        Ok(rows)
    };
    let theirs = signatures(copied_db)?;
    Ok(signatures(device_db)?
        .into_iter()
        .filter(|(id, sig)| theirs.get(id) == Some(sig))
        .map(|(id, _)| id)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small iOS 6 style database: two songs (one without a cover file),
    /// a TV episode, a podcast, a playlist and the device's main list.
    fn make(dir: &Path, integrity: &[u8]) -> PathBuf {
        let db = dir.join(DATABASE);
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE item (item_pid INTEGER, media_type INTEGER, item_artist_pid INTEGER, album_pid INTEGER,
                album_artist_pid INTEGER, composer_pid INTEGER, genre_id INTEGER, disc_number INTEGER,
                track_number INTEGER, episode_sort_id INTEGER, base_location_id INTEGER);
             CREATE TABLE item_extra (item_pid INTEGER, title TEXT, track_count INTEGER, disc_count INTEGER,
                year INTEGER, total_time_ms REAL, file_size INTEGER, bit_rate INTEGER, sample_rate REAL,
                location TEXT, media_kind INTEGER, season_number INTEGER, episode_id TEXT, description TEXT,
                artwork_cache_id INTEGER, integrity BLOB);
             CREATE TABLE item_stats (item_pid INTEGER, play_count_user INTEGER, skip_count_user INTEGER,
                user_rating INTEGER, date_played REAL);
             CREATE TABLE item_artist (item_artist_pid INTEGER, item_artist TEXT, series_name TEXT);
             CREATE TABLE album (album_pid INTEGER, album TEXT);
             CREATE TABLE album_artist (album_artist_pid INTEGER, album_artist TEXT);
             CREATE TABLE genre (genre_id INTEGER, genre TEXT);
             CREATE TABLE composer (composer_pid INTEGER, composer TEXT);
             CREATE TABLE base_location (base_location_id INTEGER, path TEXT);
             CREATE TABLE container (container_pid INTEGER, distinguished_kind INTEGER, name TEXT,
                smart_is_genius INTEGER);
             CREATE TABLE container_items (container_pid INTEGER, item_pid_data BLOB);
             CREATE TABLE db_info (db_pid INTEGER, primary_container_pid INTEGER);
             CREATE TABLE artwork_info (cache_id TEXT, format_id INTEGER, length INTEGER);
             INSERT INTO base_location VALUES (1, 'iTunes_Control/Music/F00');
             INSERT INTO item_artist VALUES (7, 'Artist', NULL), (8, NULL, 'Show');
             INSERT INTO album VALUES (9, 'Album');
             INSERT INTO genre VALUES (5, 'Electronic');
             INSERT INTO item VALUES (11, 8, 7, 9, 0, 0, 5, 1, 2, 0, 1), (12, 8, 7, 9, 0, 0, 5, 1, 3, 0, 1),
                (13, 512, 8, 0, 0, 0, 0, 1, 1, 4, 1), (14, 8, 0, 0, 0, 0, 0, 0, 0, 0, 1),
                (15, 8, 0, 0, 0, 0, 0, 0, 0, 0, 1);
             INSERT INTO item_stats VALUES (11, 5, 1, 80, 819896956.0), (12, 0, 0, 0, 0);
             INSERT INTO container VALUES (100, 0, 'iPad', 0), (101, 0, 'Favourites', 0), (102, 0, 'Genius', 1),
                (103, 4, 'Podcasts', 0);
             INSERT INTO db_info VALUES (1, 100);
             INSERT INTO artwork_info VALUES ('3', 1, 30), ('3', 2, 300), ('3', 9, 5), ('4', 1, 40);",
        )
        .unwrap();
        for (pid, title, location, kind, cover) in [
            (11, "One", "AAAA.m4a", 1, 3),
            (12, "Two", "BBBB.m4a", 1, 4),
            (13, "Pilot", "CCCC.m4v", 64, 0),
            (14, "Episode", "DDDD.mp3", 4, 0),
            (15, "Gone", "", 1, 0),
        ] {
            conn.execute(
                "INSERT INTO item_extra VALUES (?1, ?2, 12, 1, 2020, 1000.0, 10, 256, 44100.0, ?3, ?4, 2, 'S02E04',
                    NULL, ?5, ?6)",
                rusqlite::params![pid, title, location, kind, cover, integrity],
            )
            .unwrap();
        }
        let members: Vec<u8> = [12i64, 11].iter().flat_map(|p| p.to_le_bytes()).collect();
        conn.execute("INSERT INTO container_items VALUES (101, ?1)", [members]).unwrap();
        // Cover 3's pictures (format 1 of 30 bytes, format 2 of 300);
        // cover 4 has none here.
        let art = dir.join(ARTWORK).join("0a");
        std::fs::create_dir_all(&art).unwrap();
        std::fs::write(art.join("abc_1.jpg"), [0u8; 30]).unwrap();
        std::fs::write(art.join("abc_2.jpg"), [0u8; 300]).unwrap();
        // Its blob's size isn't the one the database gives.
        std::fs::write(art.join("abc_9.blob"), [0u8; 8]).unwrap();
        db
    }

    #[test]
    fn reads_a_device_database_as_a_library() {
        let dir = std::env::temp_dir().join(format!("bt-devicelib-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        make(&dir, b"sig");
        let lib = load(&dir).unwrap();
        assert_eq!(lib.tracks.len(), 4, "the one without a file is left out");
        let one = lib.track(11).unwrap();
        assert_eq!(one.title.as_deref(), Some("One"));
        assert_eq!((one.artist.as_deref(), one.album.as_deref()), (Some("Artist"), Some("Album")));
        assert_eq!((one.track_number, one.track_count, one.year), (Some(2), Some(12), Some(2020)));
        assert_eq!((one.play_count, one.skip_count, one.rating), (5, 1, Some(80)));
        assert!(one.last_played.is_some());
        assert_eq!(one.location.as_deref(), Some(dir.join("iTunes_Control/Music/F00/AAAA.m4a").as_path()));
        assert_eq!(one.artwork.as_deref(), Some(dir.join(ARTWORK).join("0a/abc_2.jpg").as_path()));
        assert_eq!(lib.track(12).unwrap().artwork, None);
        let pilot = lib.track(13).unwrap();
        assert_eq!(pilot.video_kind, Some(VideoKind::TvShow));
        assert_eq!((pilot.show.as_deref(), pilot.season, pilot.episode), (Some("Show"), Some(2), Some(4)));
        assert_eq!(lib.track(14).unwrap().media, MediaKind::Podcast);
        let names: Vec<&str> = lib.playlists.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["Favourites"], "not the main list, Genius or built-in ones");
        assert_eq!(lib.playlists[0].track_ids, [12, 11]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn finds_items_copied_with_their_signature() {
        let base = std::env::temp_dir().join(format!("bt-devicelib-sig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let copied = make(&base.join("a"), b"theirs");
        let device = make(&base.join("b"), b"theirs");
        let mut found: Vec<u64> = copied_items(&device, &copied).unwrap().into_iter().collect();
        found.sort_unstable();
        assert_eq!(found, [11, 12, 13, 14, 15]);
        // Signed again on the device: nothing is a copy.
        let own = make(&base.join("c"), b"mine");
        assert!(copied_items(&own, &copied).unwrap().is_empty());
        std::fs::remove_dir_all(&base).unwrap();
    }
}
