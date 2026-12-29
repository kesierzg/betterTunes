//! Syncing iPhones and iPod touches on iOS 5 and later, without a
//! jailbreak: through the phone's own sync service, as iTunes and Finder do.
//!
//! The phone's library is read from a copy of its database, the changes are
//! staged as a signed operation file, and the phone then asks for the song
//! files (see `bettertunes_core::atc` and `bettertunes_device::atc`).
//!
//! What a sync does:
//! - songs chosen for the device and not on it yet are added, with covers;
//! - chosen playlists are created, or updated when their songs differ;
//! - with the profile's `remove-others` on, synced songs and playlists that
//!   aren't chosen are removed (the phone deletes the files itself). Off,
//!   nothing is removed. Songs bought or made on the phone are never touched.
//!
//! Before the session starts, the play counts, skips and ratings the phone
//! recorded go into the pending list for `bt pull` (the session resets the
//! phone's counters).
//!
//! It keeps the identity of the library that last synced the phone (from
//! `iTunesPrefs`), so the phone sees a continuation of that library's
//! syncs; a phone no iTunes has synced gets betterTunes' own. iTunes itself
//! will notice that the phone moved on (its anchor no longer matches) and
//! will want to re-send its library's catalogue: once betterTunes syncs a
//! phone, turn off syncing for it in iTunes.
//!
//! Nothing on the phone changes before `FinishedSyncingMetadata` is sent;
//! every check that can fail runs before that.

use crate::push::{Event, Report};
use crate::sync::track_name;
use bettertunes_core::atc::{self, Artwork, Audio, VideoFile};
use bettertunes_core::profile::{self, Profile};
use bettertunes_core::pull::{Pending, PhoneStats};
use bettertunes_core::sync::{self, Action, Remap, Skip};
use bettertunes_core::transcode::{self, Encoder};
use bettertunes_core::{artwork, grappa, Library, Track};
use bettertunes_device::afc::{self, Afc};
use bettertunes_device::atc::{Asset, Atc, Event as AtcEvent, HostInfo, ERROR_UNAVAILABLE};
use bettertunes_device::Device;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

const PREFS: &str = "/iTunes_Control/iTunes/iTunesPrefs";
const AIRLOCK: &str = "/Airlock/Media";

/// What the phone's database says is on it.
#[derive(Debug, Default, PartialEq)]
pub struct PhoneLibrary {
    pub db_pid: i64,
    pub primary_container_pid: i64,
    /// The Media sync anchor, a decimal number.
    pub anchor: u64,
    /// Library persistent IDs of the synced tracks.
    pub tracks: HashSet<u64>,
    /// Synced playlists by library persistent ID: name and members.
    pub playlists: HashMap<u64, (String, Vec<u64>)>,
    /// Song files in use, relative to the media root.
    pub paths: HashSet<String>,
    /// The highest cover ID a host has assigned.
    pub max_artwork_id: u32,
    /// Play statistics of the synced tracks.
    pub stats: HashMap<u64, PhoneStats>,
    /// Synced tracks whose file never arrived (an interrupted sync): sent
    /// again.
    pub incomplete: HashSet<u64>,
    /// What each synced track is, for recognising songs another library put
    /// there: title, artist, album, length.
    pub songs: HashMap<u64, SongKey>,
    /// Size of each synced track's file, as sent.
    pub sizes: HashMap<u64, u64>,
}

/// What a song is, to tell copies of it apart from other songs: its name,
/// artist and album as compared (case and spacing don't count), and its
/// length.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SongKey {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub length_ms: Option<u32>,
}

impl SongKey {
    pub fn new(
        title: Option<&str>,
        artist: Option<&str>,
        album: Option<&str>,
        length_ms: Option<u32>,
    ) -> SongKey {
        let norm = |s: Option<&str>| {
            s.unwrap_or_default()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase()
        };
        SongKey {
            title: norm(title),
            artist: norm(artist),
            album: norm(album),
            length_ms,
        }
    }

    pub fn of(t: &Track) -> SongKey {
        SongKey::new(
            t.title.as_deref(),
            t.artist.as_deref(),
            t.album.as_deref(),
            t.duration_ms,
        )
    }

    /// The same song: same names, and lengths within two seconds when both
    /// are known. A song without a title matches nothing.
    pub fn matches(&self, other: &SongKey) -> bool {
        !self.title.is_empty()
            && (
                self.title.as_str(),
                self.artist.as_str(),
                self.album.as_str(),
            ) == (
                other.title.as_str(),
                other.artist.as_str(),
                other.album.as_str(),
            )
            && match (self.length_ms, other.length_ms) {
                (Some(a), Some(b)) => a.abs_diff(b) <= 2000,
                _ => true,
            }
    }
}

/// The changes a sync will make.
#[derive(Debug, Default)]
pub struct Changes<'a> {
    pub inserts: Vec<&'a Track>,
    /// Chosen songs the phone already has as a copy another library (iTunes)
    /// put there: library persistent ID → the phone's sync ID. That copy is
    /// used instead of sending the song again.
    pub matched: HashMap<u64, u64>,
    /// Playlist ID, name, members, and whether it exists already.
    pub playlists: Vec<(u64, String, Vec<u64>, bool)>,
    /// Synced songs on the phone that aren't in the selection: removed with
    /// `remove`, otherwise left alone.
    pub extra_on_phone: usize,
    /// Songs and playlists to remove.
    pub removals: Vec<u64>,
    pub playlist_removals: Vec<(u64, String)>,
}

impl Changes<'_> {
    pub fn is_empty(&self) -> bool {
        self.inserts.is_empty()
            && self.playlists.is_empty()
            && self.removals.is_empty()
            && self.playlist_removals.is_empty()
    }
}

/// Compares the plan with the phone. Songs and playlists of `lib` that
/// aren't chosen are to be removed (unticked); with `remove_all`, also
/// those another library put there.
pub fn changes<'a>(
    plan: &sync::Plan<'a>,
    phone: &PhoneLibrary,
    lib: &Library,
    remove_all: bool,
) -> Changes<'a> {
    let missing = |t: &Track| {
        !phone.tracks.contains(&t.persistent_id) || phone.incomplete.contains(&t.persistent_id)
    };
    // Songs another library put on the phone stand in for chosen songs
    // they're copies of; each copy stands in for one song at most, and never
    // for one that's chosen itself.
    let chosen_ids: HashSet<u64> = plan.items.iter().map(|i| i.track.persistent_id).collect();
    let mut by_key: HashMap<(String, String, String), Vec<u64>> = HashMap::new();
    for (&id, key) in &phone.songs {
        if !chosen_ids.contains(&id) && !phone.incomplete.contains(&id) {
            by_key
                .entry((key.title.clone(), key.artist.clone(), key.album.clone()))
                .or_default()
                .push(id);
        }
    }
    for ids in by_key.values_mut() {
        ids.sort_unstable();
    }
    let mut matched: HashMap<u64, u64> = HashMap::new();
    for t in plan.items.iter().map(|i| i.track).filter(|t| missing(t)) {
        let key = SongKey::of(t);
        let Some(ids) = by_key.get_mut(&(key.title.clone(), key.artist.clone(), key.album.clone()))
        else {
            continue;
        };
        if let Some(pos) = ids.iter().position(|id| phone.songs[id].matches(&key)) {
            matched.insert(t.persistent_id, ids.remove(pos));
        }
    }
    let inserts: Vec<&Track> = plan
        .items
        .iter()
        .map(|i| i.track)
        .filter(|t| missing(t) && !matched.contains_key(&t.persistent_id))
        .collect();
    // What's chosen, by the ID it has on the phone.
    let on_phone = |id: u64| matched.get(&id).copied().unwrap_or(id);
    let planned: HashSet<u64> = plan
        .items
        .iter()
        .map(|i| on_phone(i.track.persistent_id))
        .collect();
    let mut removals: Vec<u64> = phone
        .tracks
        .iter()
        .copied()
        .filter(|&t| !planned.contains(&t) && (remove_all || lib.track(t).is_some()))
        .collect();
    removals.sort_unstable();
    let present: HashSet<u64> = phone
        .tracks
        .iter()
        .copied()
        .filter(|t| !removals.contains(t))
        .chain(inserts.iter().map(|t| t.persistent_id))
        .collect();
    let mut playlists = Vec::new();
    let mut chosen: HashSet<u64> = HashSet::new();
    for (p, ids) in &plan.playlists {
        let Some(mut id) = p.persistent_id else {
            continue;
        };
        // Another library's playlist of the same name stands in for it, as
        // its songs do.
        if !phone.playlists.contains_key(&id) {
            let mut same: Vec<u64> = phone
                .playlists
                .iter()
                .filter(|(other, (name, _))| *name == p.name && !chosen.contains(*other))
                .map(|(other, _)| *other)
                .collect();
            same.sort_unstable();
            if let Some(&other) = same.first() {
                id = other;
            }
        }
        chosen.insert(id);
        let members: Vec<u64> = ids
            .iter()
            .map(|&t| on_phone(t))
            .filter(|t| present.contains(t))
            .collect();
        match phone.playlists.get(&id) {
            // The phone keeps its own order; only a change of songs or name
            // counts (updating a playlist is the least tested operation).
            // Tracks sent again are deleted first, which takes them out of
            // their playlists; those playlists are always sent again.
            Some((name, on_phone))
                if *name == p.name
                    && !on_phone.iter().any(|t| phone.incomplete.contains(t))
                    && on_phone.iter().collect::<HashSet<_>>()
                        == members.iter().collect::<HashSet<_>>() => {}
            existing => playlists.push((id, p.name.clone(), members, existing.is_some())),
        }
    }
    let of_library: HashSet<u64> = lib
        .playlists
        .iter()
        .filter_map(|p| p.persistent_id)
        .collect();
    let mut playlist_removals: Vec<(u64, String)> = phone
        .playlists
        .iter()
        .filter(|(id, _)| !chosen.contains(id) && (remove_all || of_library.contains(id)))
        .map(|(id, (name, _))| (*id, name.clone()))
        .collect();
    playlist_removals.sort();
    Changes {
        inserts,
        matched,
        playlists,
        extra_on_phone: phone
            .tracks
            .iter()
            .filter(|t| !planned.contains(t) && !removals.contains(t))
            .count(),
        removals,
        playlist_removals,
    }
}

/// The phone's play statistics by library persistent ID: songs it has as
/// another library's copy are filed under the library's song.
fn library_stats(phone: &PhoneLibrary, matched: &HashMap<u64, u64>) -> HashMap<u64, PhoneStats> {
    let mut stats = phone.stats.clone();
    for (&library, &copy) in matched {
        if let Some(s) = stats.remove(&copy) {
            stats.insert(library, s);
        }
    }
    stats
}

/// The identity of the library that last synced the phone, from its
/// `iTunesPrefs`: the library's persistent ID XOR the host's user ID.
pub fn library_id(prefs: &[u8]) -> Option<String> {
    if !prefs.starts_with(b"frpd") {
        return None;
    }
    let u64_at = |at: usize| Some(u64::from_le_bytes(prefs.get(at..at + 8)?.try_into().ok()?));
    let (library, user) = (u64_at(0x0c)?, u64_at(0x14)?);
    (library != 0).then(|| format!("{:016X}", library ^ user))
}

/// Whether `table` has `column` (or, with `None`, exists).
pub fn has(conn: &rusqlite::Connection, table: &str, column: Option<&str>) -> bool {
    let Ok(mut q) = conn.prepare(&format!("PRAGMA table_info({table})")) else {
        return false;
    };
    let Ok(names) = q
        .query_map([], |r| r.get::<_, String>(1))
        .and_then(Iterator::collect::<rusqlite::Result<Vec<String>>>)
    else {
        return false;
    };
    match column {
        Some(c) => names.iter().any(|n| n == c),
        None => !names.is_empty(),
    }
}

/// Seconds since 1904 in local time, from seconds since 2001 (UTC).
pub fn mac_local(since_2001: f64) -> Option<u32> {
    if since_2001 <= 0.0 {
        return None;
    }
    let unix = since_2001 as i64 + 978_307_200;
    let offset = utc_offset(unix);
    u32::try_from(unix + offset + 2_082_844_800).ok()
}

/// This computer's offset from UTC at `unix`, in seconds.
pub fn utc_offset(unix: i64) -> i64 {
    let t = unix as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are valid for the call.
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return 0;
    }
    tm.tm_gmtoff as i64
}

/// Reads the phone's library from a copy of `MediaLibrary.sqlitedb`. Older
/// iOS versions lay it out a little differently: the sync ID sits in `item`
/// before `item_store` existed, and some tables are missing. On iOS 5 and 6
/// there is no sync ID at all: items and playlists carry the library's
/// persistent IDs as their own. Up to iOS 7, playlists have no sync ID and a
/// playlist's members are a packed list of item pids in `container_items`.
pub fn read_library(db: &Path) -> rusqlite::Result<PhoneLibrary> {
    let conn = rusqlite::Connection::open(db)?;
    let (db_pid, primary_container_pid) = conn.query_row(
        "SELECT db_pid, primary_container_pid FROM db_info LIMIT 1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    // A phone no computer has synced has no anchor yet.
    let anchor: String = conn
        .query_row(
            "SELECT value FROM _MLDatabaseProperties WHERE key = 'MLSyncClientSyncAnchor'",
            [],
            |r| r.get(0),
        )
        .unwrap_or_default();
    // Where each item's sync ID is kept.
    let (sync_table, sync_join, sync_id) = if has(&conn, "item_store", Some("sync_id")) {
        ("item_store", "item_pid", "sync_id")
    } else if has(&conn, "item", Some("sync_id")) {
        ("item", "item_pid", "sync_id")
    } else {
        ("item", "item_pid", "item_pid")
    };
    let pids_as_sync_ids = sync_id == "item_pid";
    let ids = |sql: &str, param: Option<i64>| -> rusqlite::Result<Vec<u64>> {
        let mut q = conn.prepare(sql)?;
        let rows = match param {
            Some(p) => q
                .query_map([p], |r| r.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>(),
            None => q.query_map([], |r| r.get::<_, i64>(0))?.collect(),
        }?;
        Ok(rows.into_iter().map(|id| id as u64).collect())
    };
    let tracks = ids(
        &format!("SELECT {sync_id} FROM {sync_table} WHERE {sync_id} != 0"),
        None,
    )?
    .into_iter()
    .collect();
    let mut playlists = HashMap::new();
    // The device's own main list (named after the device) and built-in
    // playlists such as Voice Memos carry sync IDs too, but they are the
    // phone's: never compared, updated or removed.
    let builtin = if has(&conn, "container", Some("distinguished_kind")) {
        " AND distinguished_kind = 0"
    } else {
        ""
    };
    // Playlists without sync IDs (iOS 5 to 7) carry the library's
    // persistent IDs as their pids; the ones a computer put there are marked
    // `is_src_remote` (Genius and on-phone ones aren't).
    let container_sync = if has(&conn, "container", Some("sync_id")) {
        "sync_id"
    } else {
        "container_pid"
    };
    let remote =
        if container_sync == "container_pid" && has(&conn, "container", Some("is_src_remote")) {
            " AND is_src_remote = 1"
        } else {
            ""
        };
    let mut q = conn.prepare(&format!(
        "SELECT container_pid, {container_sync}, name FROM container
         WHERE {container_sync} != 0 AND container_pid != ?1{builtin}{remote}"
    ))?;
    let rows: Vec<(i64, i64, String)> = q
        .query_map([primary_container_pid], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    // Members are rows of `container_item`, or (iOS 5 to 7) item pids packed
    // little-endian in `container_items`, turned into sync IDs here.
    let packed = !has(&conn, "container_item", None) && has(&conn, "container_items", None);
    let pid_to_sync: HashMap<i64, i64> = if packed && !pids_as_sync_ids {
        let mut q = conn.prepare(&format!(
            "SELECT {sync_join}, {sync_id} FROM {sync_table} WHERE {sync_id} != 0"
        ))?;
        let map = q
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        map
    } else {
        HashMap::new()
    };
    for (pid, playlist_id, name) in rows {
        let members = if packed {
            let blob: Option<Vec<u8>> = conn
                .query_row(
                    "SELECT item_pid_data FROM container_items WHERE container_pid = ?1",
                    [pid],
                    |r| r.get(0),
                )
                .unwrap_or_default();
            blob.unwrap_or_default()
                .as_chunks::<8>()
                .0
                .iter()
                .map(|c| i64::from_le_bytes(*c))
                .filter_map(|item| {
                    if pids_as_sync_ids {
                        Some(item)
                    } else {
                        pid_to_sync.get(&item).copied()
                    }
                })
                .map(|id| id as u64)
                .collect()
        } else {
            ids(
                &format!(
                    "SELECT s.{sync_id} FROM container_item ci JOIN {sync_table} s ON s.{sync_join} = ci.item_pid
                     WHERE ci.container_pid = ?1 AND s.{sync_id} != 0 ORDER BY ci.position"
                ),
                Some(pid),
            )?
        };
        playlists.insert(playlist_id as u64, (name, members));
    }
    // Files in use, to pick new names that don't clash; without these
    // tables, every name is checked on the phone instead.
    let paths = if has(&conn, "item_extra", Some("location")) && has(&conn, "base_location", None) {
        let mut q = conn.prepare(
            "SELECT b.path, e.location FROM item i JOIN item_extra e ON e.item_pid = i.item_pid
             JOIN base_location b ON b.base_location_id = i.base_location_id WHERE e.location != ''",
        )?;
        let paths = q
            .query_map([], |r| {
                Ok(format!(
                    "{}/{}",
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        paths
    } else {
        HashSet::new()
    };
    let mut stats = HashMap::new();
    if has(&conn, "item_stats", Some("play_count_recent")) {
        let mut q = conn.prepare(&format!(
            "SELECT s.{sync_id}, st.play_count_recent, st.skip_count_recent, st.user_rating, st.date_played
             FROM item_stats st JOIN {sync_table} s ON s.{sync_join} = st.item_pid WHERE s.{sync_id} != 0"
        ))?;
        let rows = q.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)? as u64,
                // Any of these can be NULL (iOS 7, for songs never rated).
                PhoneStats {
                    plays_recent: r
                        .get::<_, Option<i64>>(1)?
                        .unwrap_or(0)
                        .clamp(0, i64::from(u32::MAX)) as u32,
                    skips_recent: r
                        .get::<_, Option<i64>>(2)?
                        .unwrap_or(0)
                        .clamp(0, i64::from(u32::MAX)) as u32,
                    rating: r.get::<_, Option<i64>>(3)?.unwrap_or(0).clamp(0, 100) as u8,
                    last_played: mac_local(r.get::<_, Option<f64>>(4)?.unwrap_or(0.0)),
                },
            ))
        })?;
        for row in rows {
            let (id, s) = row?;
            stats.insert(id, s);
        }
    }
    // Cover IDs in use: those hosts assigned (iOS 7 on keeps them as
    // tokens of source type 300), and on iOS 5 and 6 the caches the device
    // keeps and the songs point to. A new cover given one of these would
    // be taken for the one already there.
    let max_artwork_id = [
        "SELECT MAX(CAST(artwork_token AS INTEGER)) FROM artwork_token WHERE artwork_source_type = 300",
        "SELECT MAX(CAST(cache_id AS INTEGER)) FROM artwork_info",
        "SELECT MAX(artwork_cache_id) FROM item_extra",
    ]
    .iter()
    .filter_map(|sql| {
        conn.query_row(sql, [], |r| r.get::<_, Option<i64>>(0))
            .ok()
            .flatten()
    })
    .max()
    .unwrap_or(0);
    let incomplete = if has(&conn, "item_extra", Some("location")) {
        ids(
            &format!(
                "SELECT s.{sync_id} FROM {sync_table} s JOIN item i ON i.item_pid = s.{sync_join}
                 JOIN item_extra e ON e.item_pid = i.item_pid
                 WHERE s.{sync_id} != 0 AND e.location = ''"
            ),
            None,
        )?
        .into_iter()
        .collect()
    } else {
        HashSet::new()
    };
    // Each synced song's title, artist, album and length (iOS 5 to 10 keep
    // them in the same tables); without them nothing is matched.
    let songs = if has(&conn, "item_extra", Some("total_time_ms"))
        && has(&conn, "item_artist", Some("item_artist"))
        && has(&conn, "album", Some("album"))
    {
        let sql = format!(
            "SELECT s.{sync_id}, e.title, ia.item_artist, al.album, e.total_time_ms
             FROM {sync_table} s JOIN item i ON i.item_pid = s.{sync_join}
             JOIN item_extra e ON e.item_pid = i.item_pid
             LEFT JOIN item_artist ia ON ia.item_artist_pid = i.item_artist_pid
             LEFT JOIN album al ON al.album_pid = i.album_pid
             WHERE s.{sync_id} != 0"
        );
        let read = || -> rusqlite::Result<HashMap<u64, SongKey>> {
            let mut q = conn.prepare(&sql)?;
            let rows = q.query_map([], |r| {
                let ms: Option<f64> = r.get(4)?;
                Ok((
                    r.get::<_, i64>(0)? as u64,
                    SongKey::new(
                        r.get::<_, Option<String>>(1)?.as_deref(),
                        r.get::<_, Option<String>>(2)?.as_deref(),
                        r.get::<_, Option<String>>(3)?.as_deref(),
                        ms.filter(|ms| *ms > 0.0).map(|ms| ms as u32),
                    ),
                ))
            })?;
            rows.collect()
        };
        read().unwrap_or_default()
    } else {
        HashMap::new()
    };
    let sizes = if has(&conn, "item_extra", Some("file_size")) {
        let mut q = conn.prepare(&format!(
            "SELECT s.{sync_id}, e.file_size FROM {sync_table} s
             JOIN item_extra e ON e.item_pid = s.{sync_join} WHERE s.{sync_id} != 0"
        ))?;
        let rows = q.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)? as u64,
                r.get::<_, i64>(1)?.max(0) as u64,
            ))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    } else {
        HashMap::new()
    };
    Ok(PhoneLibrary {
        incomplete,
        songs,
        sizes,
        db_pid,
        primary_container_pid,
        anchor: anchor.trim().parse().unwrap_or(0),
        tracks,
        playlists,
        paths,
        max_artwork_id: max_artwork_id.clamp(0, i64::from(u32::MAX)) as u32,
        stats,
    })
}

/// Copies the phone's music database here and reads it.
fn phone_library(afc: &mut Afc) -> Result<PhoneLibrary, String> {
    with_database(afc, |db| {
        read_library(db).map_err(|e| format!("reading the device's music database: {e}"))
    })
}

/// Saves the database files next to `db` under betterTunes' backups
/// (`<udid>/<time> music database`); the last ten are kept. Failing to only
/// costs the copy.
fn keep_database(db: &Path, udid: &str) {
    let Ok(base) = profile::data_dir() else {
        return;
    };
    let backups = base.join("backups").join(udid);
    let secs = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let dest = backups.join(format!("{secs} music database"));
    if std::fs::create_dir_all(&dest).is_err() {
        return;
    }
    if let Some(dir) = db.parent() {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let _ = std::fs::copy(entry.path(), dest.join(entry.file_name()));
        }
    }
    let mut kept: Vec<_> = std::fs::read_dir(&backups)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.to_string_lossy().ends_with(" music database"))
        .collect();
    kept.sort();
    while kept.len() > 10 {
        let _ = std::fs::remove_dir_all(kept.remove(0));
    }
}

/// Copies the phone's music database (with its journal) to a temporary
/// folder and hands `read` its path.
pub fn with_database<T>(
    afc: &mut Afc,
    read: impl FnOnce(&Path) -> Result<T, String>,
) -> Result<T, String> {
    let dir = std::env::temp_dir().join(format!("bettertunes-phone-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let result = (|| {
        for name in [
            "MediaLibrary.sqlitedb",
            "MediaLibrary.sqlitedb-wal",
            "MediaLibrary.sqlitedb-shm",
        ] {
            let path = format!("/iTunes_Control/iTunes/{name}");
            if afc.file_info(&path).map_err(|e| e.to_string())?.is_some() {
                let data = afc.read_file(&path).map_err(|e| e.to_string())?;
                std::fs::write(dir.join(name), data).map_err(|e| e.to_string())?;
            }
        }
        // For looking into a device's database: BT_KEEP_PHONE_DB=folder.
        if let Some(keep) = std::env::var_os("BT_KEEP_PHONE_DB") {
            let keep = Path::new(&keep);
            std::fs::create_dir_all(keep).map_err(|e| e.to_string())?;
            for entry in std::fs::read_dir(&dir)
                .map_err(|e| e.to_string())?
                .flatten()
            {
                std::fs::copy(entry.path(), keep.join(entry.file_name()))
                    .map_err(|e| e.to_string())?;
            }
        }
        read(&dir.join("MediaLibrary.sqlitedb"))
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// What a sync would change, in words, without changing anything.
pub fn describe(c: &Changes) -> Vec<String> {
    let mut lines = Vec::new();
    if c.is_empty() {
        lines.push("Nothing to do: the device already has everything chosen.".into());
    }
    let (videos, songs): (Vec<&Track>, Vec<&Track>) = c.inserts.iter().partition(|t| is_video(t));
    if !songs.is_empty() {
        lines.push(format!("Add {} songs:", songs.len()));
        for t in songs.iter().take(20) {
            lines.push(format!("    + {}", track_name(t)));
        }
        if songs.len() > 20 {
            lines.push(format!("    ... and {} more", songs.len() - 20));
        }
    }
    if !videos.is_empty() {
        lines.push(format!("Add {} videos:", videos.len()));
        for t in &videos {
            lines.push(format!("    + {}", crate::sync::video_name(t)));
        }
    }
    if !c.matched.is_empty() {
        lines.push(format!(
            "{} chosen songs are on the device already, put there by another library; \
             those copies are used",
            c.matched.len()
        ));
    }
    for (_, name, members, exists) in &c.playlists {
        let verb = if *exists { "Update" } else { "Create" };
        lines.push(format!(
            "{verb} playlist \"{name}\" ({} songs)",
            members.len()
        ));
    }
    if !c.removals.is_empty() {
        lines.push(format!(
            "Remove {} songs that aren't chosen",
            c.removals.len()
        ));
    }
    if c.extra_on_phone > 0 {
        lines.push(format!(
            "{} songs another library put on the device stay \
             (turn on `bt sync remove-others on` to remove them).",
            c.extra_on_phone
        ));
    }
    for (_, name) in &c.playlist_removals {
        lines.push(format!("Remove playlist \"{name}\""));
    }
    lines
}

fn is_video(t: &Track) -> bool {
    sync::Format::of(t) == Some(sync::Format::Video)
}

/// Reads the device and reports what a sync would do.
pub fn preview(
    device: &Device,
    lib: &Library,
    profile: &Profile,
    remap: &Remap,
) -> Result<Vec<String>, String> {
    let fail = |e: bettertunes_device::Error| e.to_string();
    let mut afc = Afc::new(device.start_service(afc::SERVICE).map_err(fail)?);
    let phone = phone_library(&mut afc)?;
    let plan = sync::plan(lib, &profile.selection, profile.conversion, remap, false);
    let c = changes(&plan, &phone, lib, profile.remove_others);
    let mut lines = describe(&c);
    // Name the songs a sync would remove, and why a song still in the
    // library isn't chosen (its file is missing, say).
    if let Some(at) = lines.iter().position(|l| l.starts_with("Remove ") && l.ends_with("aren't chosen")) {
        let mut names: Vec<String> = Vec::new();
        for &id in c.removals.iter().take(20) {
            let name = match lib.track(id) {
                Some(t) => match plan.skipped.iter().find(|(s, _)| s.persistent_id == id) {
                    Some((_, skip)) => format!("    - {}  ({})", track_name(t), skip.describe()),
                    None => format!("    - {}", track_name(t)),
                },
                None => format!("    - {id:016X}"),
            };
            names.push(name);
        }
        if c.removals.len() > 20 {
            names.push(format!("    ... and {} more", c.removals.len() - 20));
        }
        lines.splice(at + 1..at + 1, names);
    }
    // Only plays beyond the counters last read: iOS 5 and 6 don't reset
    // them at a sync, so the rest were counted already.
    let pending = Pending::load(&profile.id).unwrap_or_default();
    let played = phone
        .stats
        .iter()
        .filter(|(id, s)| {
            let seen = pending.seen.get(&format!("{id:016X}")).map_or(0, |b| b.plays);
            s.plays_recent > seen || (s.plays_recent > 0 && s.plays_recent < seen)
        })
        .count();
    if played > 0 {
        lines.push(format!(
            "{played} songs were played since their play counts were last read; a sync saves them for `bt pull`."
        ));
    }
    Ok(lines)
}

/// The library identity to sync the phone as: the one in its `iTunesPrefs`,
/// or for a phone no iTunes adopted, betterTunes' own (made once).
fn identity(prefs: &[u8]) -> Result<String, String> {
    if let Some(id) = library_id(prefs) {
        return Ok(id);
    }
    let mut settings = profile::Settings::load().map_err(|e| e.to_string())?;
    if let Some(id) = &settings.library_id {
        return Ok(id.clone());
    }
    let mut bytes = [0u8; 8];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut bytes))
        .map_err(|e| e.to_string())?;
    let id = format!("{:016X}", u64::from_le_bytes(bytes));
    settings.library_id = Some(id.clone());
    settings.save().map_err(|e| e.to_string())?;
    Ok(id)
}

/// One song or video to send.
struct Upload<'a> {
    track: &'a Track,
    source: PathBuf,
    extension: String,
    media: Media,
    /// JPEG cover and its registration, when the song has one.
    cover: Option<(Vec<u8>, Artwork)>,
}

enum Media {
    Audio(Audio),
    Video(VideoFile),
}

pub fn run(
    device: &Device,
    version: &str,
    lib: &Library,
    profile: &Profile,
    remap: &Remap,
    progress: &(dyn Fn(Event) + Sync),
) -> Result<Report, String> {
    run_replacing(device, version, lib, profile, remap, None, progress)
}

/// A sync that also sends again the items the device has as a copy of
/// those in the database `copied` (a media folder copied onto another
/// device: their signatures aren't the device's, so it won't play them).
pub fn run_replacing(
    device: &Device,
    version: &str,
    lib: &Library,
    profile: &Profile,
    remap: &Remap,
    copied: Option<&Path>,
    progress: &(dyn Fn(Event) + Sync),
) -> Result<Report, String> {
    let fail = |e: bettertunes_device::Error| e.to_string();
    let major: u32 = version
        .split('.')
        .next()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut report = Report::default();

    progress(Event::Step("Reading the device's music library"));
    let mut afc = Afc::new(device.start_service(afc::SERVICE).map_err(fail)?);
    let prefs = match afc.file_info(PREFS).map_err(fail)? {
        Some(_) => afc.read_file(PREFS).map_err(fail)?,
        None => Vec::new(),
    };
    let library_id = identity(&prefs)?;
    // A copy of the phone's database as it was, kept before anything
    // changes: what was on it can be seen afterwards whatever happens.
    let phone = with_database(&mut afc, |db| {
        keep_database(db, &device.udid);
        let mut phone =
            read_library(db).map_err(|e| format!("reading the device's music database: {e}"))?;
        if let Some(copied) = copied {
            let again = crate::devicelibrary::copied_items(db, copied)?;
            phone.incomplete.extend(again.into_iter().filter(|id| phone.tracks.contains(id)));
        }
        Ok(phone)
    })?;

    progress(Event::Step("Checking song files"));
    let plan = sync::plan(lib, &profile.selection, profile.conversion, remap, true);
    for (t, skip) in &plan.skipped {
        if *skip == Skip::Missing {
            report
                .failed
                .push(format!("{}: file not found", track_name(t)));
        }
    }
    // Videos on the phone whose device copy has changed since (subtitles
    // added or changed, or the copy made again for another device) are
    // sent again, as an interrupted song would be.
    let cache = profile::cache_dir().map_err(|e| e.to_string())?;
    let mut phone = phone;
    phone.incomplete.extend(changed_videos(
        &plan,
        &phone,
        &cache,
        remap,
        profile.video_target(),
    ));
    let changes = changes(&plan, &phone, lib, profile.remove_others);
    // Keep what the phone counted before the session resets it; plays of a
    // copy another library put there count for the library's song.
    let mut pending = Pending::load(&profile.id).map_err(|e| e.to_string())?;
    pending.record_phone(lib, &library_stats(&phone, &changes.matched));
    pending.save(&profile.id).map_err(|e| e.to_string())?;
    report.kept = plan.items.len() - changes.inserts.len();
    if changes.extra_on_phone > 0 && !profile.remove_others {
        report.warnings.push(format!(
            "{} songs another library put on the device were left alone \
             (`bt sync remove-others on` removes them)",
            changes.extra_on_phone
        ));
    }
    // Every chosen playlist, not only those sent this time.
    report.playlists = plan
        .playlists
        .iter()
        .filter(|(p, _)| p.persistent_id.is_some())
        .count();
    if changes.is_empty() {
        report.songs = report.kept;
        return Ok(report);
    }

    // Convert what's new, then describe each song to send.
    let new: HashSet<u64> = changes.inserts.iter().map(|t| t.persistent_id).collect();
    let (mut todo, _) = transcode::jobs(&plan, &cache, remap);
    todo.retain(|j| new.contains(&j.track.persistent_id));
    let mut unsendable: HashMap<u64, String> = HashMap::new();
    if !todo.is_empty() {
        let encoders = Encoder::available();
        if encoders.is_empty() {
            return Err("no AAC encoder found; install ffmpeg".into());
        }
        let failures = Mutex::new(Vec::new());
        transcode::run(
            &todo,
            &encoders,
            transcode::default_threads(),
            |done, job, result| {
                if let Err(e) = result {
                    failures.lock().unwrap().push((job.track.persistent_id, e));
                }
                progress(Event::Converting {
                    done,
                    total: todo.len(),
                });
                true
            },
        );
        unsendable.extend(failures.into_inner().unwrap());
    }
    // Videos the device doesn't have yet, made into what it plays.
    let target = profile.video_target();
    let mut new_videos = plan.clone();
    new_videos
        .items
        .retain(|i| i.action == Action::Video && new.contains(&i.track.persistent_id));
    unsendable.extend(crate::push::prepare_videos(
        &new_videos,
        &cache,
        remap,
        target,
        |done, total| progress(Event::PreparingVideo { done, total }),
    ));
    let actions: HashMap<u64, Action> = plan
        .items
        .iter()
        .map(|i| (i.track.persistent_id, i.action))
        .collect();
    let itunes_art = crate::push::itunes_artwork_dir();
    let mut next_art = phone.max_artwork_id.max(99) + 1;
    let mut uploads: Vec<Upload> = Vec::new();
    for &t in &changes.inserts {
        if unsendable.contains_key(&t.persistent_id) {
            continue;
        }
        let original = remap.apply(t.location.as_ref().unwrap());
        if actions[&t.persistent_id] == Action::Video {
            let source = transcode::video_path(&cache, t, target);
            match video_upload(t, source) {
                Ok(u) => {
                    let cover = u.1.map(|jpeg| {
                        let art = Artwork {
                            cache_id: next_art,
                            size: jpeg.len() as u32,
                        };
                        next_art += 1;
                        (jpeg, art)
                    });
                    uploads.push(Upload { cover, ..u.0 });
                }
                Err(e) => {
                    unsendable.insert(t.persistent_id, format!("{}: {e}", track_name(t)));
                }
            }
            continue;
        }
        let (source, converted) = match actions[&t.persistent_id] {
            Action::Convert { to } => (transcode::cached_path(&cache, t, to), Some(to)),
            _ => (original.clone(), None),
        };
        let extension = source
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let Some(audio) = Audio::of(t, &extension, converted) else {
            unsendable.insert(
                t.persistent_id,
                format!("{}: .{extension} files can't be sent", track_name(t)),
            );
            continue;
        };
        if !source.is_file() {
            unsendable.insert(
                t.persistent_id,
                format!("{}: file not found", track_name(t)),
            );
            continue;
        }
        let cover = artwork::extract(&original)
            .or_else(|| t.artwork.as_ref().and_then(|p| std::fs::read(p).ok()))
            .or_else(|| {
                itunes_art
                    .as_deref()
                    .and_then(|d| artwork::from_itunes_cache(d, t.persistent_id))
            })
            .or_else(|| {
                std::fs::read(artwork::server_cover(&original))
                    .ok()
                    .filter(|b| !b.is_empty())
            })
            .and_then(jpeg)
            .map(|jpeg| {
                let art = Artwork {
                    cache_id: next_art,
                    size: jpeg.len() as u32,
                };
                next_art += 1;
                (jpeg, art)
            });
        uploads.push(Upload {
            track: t,
            source,
            extension,
            media: Media::Audio(audio),
            cover,
        });
    }
    report.failed.extend(unsendable.into_values());

    // Nothing goes over unless it fits in the free space, keeping some
    // free as iTunes does. Songs to be removed free theirs only later, so
    // they don't count.
    let sending: u64 = uploads
        .iter()
        .map(|u| {
            std::fs::metadata(&u.source).map_or(0, |m| m.len())
                + u.cover.as_ref().map_or(0, |(jpeg, _)| jpeg.len() as u64)
        })
        .sum();
    if sending > 0 {
        let info = afc.device_info().map_err(fail)?;
        let number = |k: &str| info.get(k).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        let (total, free) = (number("FSTotalBytes"), number("FSFreeBytes"));
        let reserve = (total / 100).max(200 << 20);
        let room = free.saturating_sub(reserve);
        if sending > room {
            return Err(format!(
                "{} to send, but the device has {} free (keeping {} spare): nothing was changed. Choose less, or convert to a lower bit rate",
                crate::sync::size(sending),
                crate::sync::size(free),
                crate::sync::size(reserve)
            ));
        }
    }

    // Copy the files over before the session starts: the device gives up
    // on a session that goes quiet, and big files (videos) take minutes.
    // When it asks for one, it's only renamed.
    ensure_dir(&mut afc, "/Airlock").map_err(fail)?;
    ensure_dir(&mut afc, AIRLOCK).map_err(fail)?;
    let mut staged: HashSet<u64> = HashSet::new();
    let total = uploads.len();
    for (i, u) in uploads.iter().enumerate() {
        progress(Event::Copying {
            done: i,
            total,
            track: u.track,
        });
        match stage(&mut afc, u) {
            Ok(()) => {
                staged.insert(u.track.persistent_id);
            }
            Err(e) => report.failed.push(format!("{}: {e}", track_name(u.track))),
        }
    }
    uploads.retain(|u| staged.contains(&u.track.persistent_id));
    if uploads.is_empty()
        && changes.removals.is_empty()
        && changes.playlists.is_empty()
        && changes.playlist_removals.is_empty()
    {
        return Ok(report);
    }

    progress(Event::Step("Starting the sync on the device"));
    let mut session = Atc::connect(device).map_err(fail)?;
    let disabled = session.handshake().map_err(fail)?;
    if session.auto_sync {
        // Seen on an iPad on iOS 9: Finder on the computer it's plugged
        // into synced it by itself minutes after a sync from here, from an
        // empty library, and every song and video was gone.
        report.warnings.push(
            "the device says a computer syncs it automatically when it's connected: when that \
             computer's Finder or iTunes does, it replaces everything betterTunes put on it with \
             its own library. Turn off \"Automatically sync when this device is connected\" for it \
             there"
                .into(),
        );
    }
    let host_name = profile::host_name();
    let host = HostInfo {
        library_id: &library_id,
        host_name: &host_name,
        grappa: &grappa::HOST_REQUEST,
    };
    let ready = session
        .request_sync(&host, &phone.anchor.to_string())
        .map_err(fail)?;
    let anchor: u64 = ready.anchor.parse().map_err(|_| {
        format!(
            "the device sent an anchor that isn't a number: {:?}",
            ready.anchor
        )
    })?;
    if anchor != phone.anchor {
        return Err(format!(
            "the device's library changed while preparing (anchor {anchor}, expected {}); run the sync again",
            phone.anchor
        ));
    }
    let signer = grappa::Signer::from_reply(&ready.grappa).map_err(|e| e.to_string())?;

    // Kinds of video the device takes from no computer (without a Videos
    // app) are left out.
    let refused = |u: &Upload| match &u.media {
        Media::Audio(_) => false,
        Media::Video(_) => disabled.iter().any(|d| d == asset_type(u.track)),
    };
    let left_out = uploads.iter().filter(|u| refused(u)).count();
    if left_out > 0 {
        report.warnings.push(format!(
            "{left_out} videos were left out: the device takes no {} from computers (is its Videos app removed?)",
            disabled.join("/")
        ));
        uploads.retain(|u| !refused(u));
    }
    // The operation list: the database's identity, new songs, playlists.
    let now = SystemTime::now();
    let sent: HashSet<u64> = uploads.iter().map(|u| u.track.persistent_id).collect();
    let mut operations = vec![atc::update_db_info(
        phone.db_pid,
        phone.primary_container_pid,
    )];
    // Removals first, as iTunes orders them.
    operations.extend(changes.removals.iter().map(|&id| atc::delete_track(id)));
    // Tracks left without their file by an interrupted sync are replaced.
    operations.extend(
        uploads
            .iter()
            .filter(|u| phone.incomplete.contains(&u.track.persistent_id))
            .map(|u| atc::delete_track(u.track.persistent_id)),
    );
    for u in &uploads {
        let cover = u.cover.as_ref().map(|c| c.1);
        operations.push(match &u.media {
            Media::Audio(audio) => atc::insert_track(u.track, audio, cover, now),
            Media::Video(video) => atc::insert_video(u.track, video, cover, now),
        });
    }
    for (id, name, members, exists) in &changes.playlists {
        // Songs that couldn't be sent can't be members.
        let members: Vec<u64> = members
            .iter()
            .copied()
            .filter(|m| phone.tracks.contains(m) || sent.contains(m))
            .collect();
        operations.push(atc::playlist(*id, name, &members, *exists, now));
    }
    operations.extend(
        changes
            .playlist_removals
            .iter()
            .map(|(id, _)| atc::delete_playlist(*id)),
    );
    if operations.len() == 1 {
        return Err("none of the new songs could be prepared".into());
    }

    // Stage the operation files. Nothing has changed on the device so far.
    ensure_dir(&mut afc, "/iTunes_Control/Sync").map_err(fail)?;
    ensure_dir(&mut afc, atc::STAGING_DIR).map_err(fail)?;
    let mut leftovers = afc.read_dir(atc::STAGING_DIR).map_err(fail)?;
    // Signatures whose operation file is gone (the device imported it):
    // nothing will apply them, and the new files take their names.
    let orphans: Vec<String> = leftovers
        .iter()
        .filter(|f| {
            f.strip_suffix(".cig")
                .is_some_and(|plist| !leftovers.iter().any(|o| o == plist))
        })
        .cloned()
        .collect();
    for f in &orphans {
        afc.remove(&format!("{}/{f}", atc::STAGING_DIR))
            .map_err(fail)?;
    }
    leftovers.retain(|f| !orphans.contains(f));
    if !leftovers.is_empty() {
        return Err(format!(
            "another sync left files in the device's staging folder ({}); sync it with iTunes once, or remove them",
            leftovers.join(", ")
        ));
    }
    let revision = anchor + 1;
    // Before iOS 7, one file named after the revision; later, numbered
    // files of at most 500 operations.
    let files: Vec<(String, Vec<plist::Value>)> = if major < 7 {
        vec![(atc::file_name(revision as u32), operations)]
    } else {
        operations
            .chunks(atc::MAX_OPERATIONS)
            .enumerate()
            .map(|(i, ops)| (atc::file_name(i as u32), ops.to_vec()))
            .collect()
    };
    for (name, ops) in files {
        let bytes = atc::operation_file(revision, ops, now);
        let path = format!("{}/{name}", atc::STAGING_DIR);
        afc.write_file(&path, &bytes[..]).map_err(fail)?;
        afc.write_file(&format!("{path}.cig"), &signer.sign(&bytes)[..])
            .map_err(fail)?;
    }
    session
        .finished_metadata(&revision.to_string())
        .map_err(fail)?;

    // The device imports the operations, then asks for files.
    let by_asset: HashMap<String, &Upload> = uploads
        .iter()
        .map(|u| ((u.track.persistent_id as i64).to_string(), u))
        .collect();
    let mut used = phone.paths.clone();
    let mut seed = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(1, |d| d.as_nanos() as u64)
        | 1;
    let outcome = loop {
        match session.next_event().map_err(fail)? {
            AtcEvent::Progress(_) => {}
            AtcEvent::Finished => break Ok(()),
            AtcEvent::Failed(code) => {
                break Err(format!("the device stopped the sync (error {code})"))
            }
            AtcEvent::Manifest(assets) => {
                let (ours, others): (Vec<Asset>, Vec<Asset>) = assets
                    .into_iter()
                    .partition(|a| by_asset.contains_key(&a.id));
                for asset in &ours {
                    let u = by_asset[&asset.id];
                    match send(&mut afc, asset, u, &mut used, &mut seed) {
                        Ok(path) => {
                            session.file_complete(&asset.id, &path).map_err(fail)?;
                            if asset.parts & 1 != 0 {
                                report.copied += 1;
                                if matches!(u.media, Media::Video(_)) {
                                    report.videos += 1;
                                }
                                report.bytes += std::fs::metadata(&u.source).map_or(0, |m| m.len());
                            }
                        }
                        Err(e) => {
                            report.failed.push(format!("{}: {e}", track_name(u.track)));
                            session.file_error(&asset.id, 3).map_err(fail)?;
                        }
                    }
                }
                // Extras the device asks for on other tracks (covers,
                // Genius data) that this host doesn't have.
                for asset in others {
                    session
                        .file_error(&asset.id, ERROR_UNAVAILABLE)
                        .map_err(fail)?;
                }
            }
        }
    };
    // Files staged for tracks the device didn't ask for.
    for u in &uploads {
        let path = staged_path(u);
        if afc.file_info(&path).ok().flatten().is_some() {
            let _ = afc.remove(&path);
        }
    }
    // Whatever the outcome, the phone has imported the operations. From
    // iOS 7 on (seen on 10.3.3) that zeroes its recent counters; iOS 5 and 6
    // keep counting from where they were (seen on 6.1.3), so what was read
    // before the session stays the base for the next read.
    if major >= 7 {
        pending.phone_counters_reset();
    }
    if let Err(e) = pending.save(&profile.id) {
        report
            .warnings
            .push(format!("couldn't save the play counts: {e}"));
    }
    outcome?;
    report.removed = changes.removals.len();
    report.songs = report.kept + report.copied;
    Ok(report)
}

/// Videos on the phone to send again: their device copy has subtitles that
/// are out of date, or isn't the size of the file the phone has.
fn changed_videos(
    plan: &sync::Plan,
    phone: &PhoneLibrary,
    cache: &std::path::Path,
    remap: &Remap,
    target: transcode::VideoTarget,
) -> Vec<u64> {
    plan.items
        .iter()
        .filter(|i| i.action == Action::Video && phone.tracks.contains(&i.track.persistent_id))
        .filter(|i| {
            let id = i.track.persistent_id;
            let copy = transcode::video_path(cache, i.track, target);
            let Some(source) = i.track.location.as_ref().map(|l| remap.apply(l)) else {
                return false;
            };
            // Without a copy here, nothing says it changed.
            let Ok(meta) = std::fs::metadata(&copy) else {
                return false;
            };
            subtitles_changed(&copy, &source)
                || phone.sizes.get(&id).is_some_and(|&size| size != meta.len())
        })
        .map(|i| i.track.persistent_id)
        .collect()
}

/// Whether a device copy of a video lacks the subtitles the video has now.
/// A copy made before betterTunes did subtitles has no list of them: when
/// the video has none, the empty list is written, so it isn't sent again.
fn subtitles_changed(copy: &std::path::Path, source: &std::path::Path) -> bool {
    use bettertunes_core::subtitles;
    if subtitles::cached_current(copy, source) {
        return false;
    }
    let marker = subtitles::marker(copy);
    if !marker.exists()
        && subtitles::files_for(source).is_empty()
        && subtitles::embedded(source).is_empty()
    {
        let _ = std::fs::write(&marker, subtitles::marker_text(&[]));
        return false;
    }
    true
}

/// Uploads what the device asked for of one song and returns the path to
/// report: where the device should keep the audio, or "" for a cover alone.
fn send(
    afc: &mut Afc,
    asset: &Asset,
    u: &Upload,
    used: &mut HashSet<String>,
    seed: &mut u64,
) -> Result<String, String> {
    let fail = |e: bettertunes_device::Error| e.to_string();
    if asset.parts & 2 != 0 {
        if let Some((jpeg, _)) = &u.cover {
            ensure_dir(afc, "/Airlock").map_err(fail)?;
            ensure_dir(afc, AIRLOCK).map_err(fail)?;
            ensure_dir(afc, &format!("{AIRLOCK}/Artwork")).map_err(fail)?;
            afc.write_file(&format!("{AIRLOCK}/Artwork/{}", asset.id), &jpeg[..])
                .map_err(fail)?;
        }
    }
    if asset.parts & 1 == 0 {
        return Ok(String::new());
    }
    // Staged before the session; give it the name the device expects.
    let staged = format!("{AIRLOCK}/{}", asset.id);
    let temporary = staged_path(u);
    if afc.file_info(&temporary).map_err(fail)?.is_none() {
        stage(afc, u)?;
    }
    afc.rename(&temporary, &staged).map_err(fail)?;
    // A free permanent name: Fnn/XXXX.ext, as iTunes picks them.
    loop {
        let mut next = || {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 7;
            *seed ^= *seed << 17;
            *seed
        };
        let folder = next() % 50;
        let name: String = (0..4)
            .map(|_| (b'A' + (next() % 26) as u8) as char)
            .collect();
        let path = format!("iTunes_Control/Music/F{folder:02}/{name}.{}", u.extension);
        if !used.contains(&path) && afc.file_info(&format!("/{path}")).map_err(fail)?.is_none() {
            used.insert(path.clone());
            return Ok(path);
        }
    }
}

/// The asset type the device files a video under.
fn asset_type(t: &Track) -> &'static str {
    match t.video_kind_or_guess() {
        bettertunes_core::VideoKind::Movie => "Movie",
        bettertunes_core::VideoKind::TvShow => "TVEpisode",
        bettertunes_core::VideoKind::MusicVideo => "MusicVideo",
        bettertunes_core::VideoKind::HomeVideo => "HomeVideo",
    }
}

/// A prepared video, described for the device, with a frame from it as
/// its cover.
fn video_upload(t: &Track, source: PathBuf) -> Result<(Upload<'_>, Option<Vec<u8>>), String> {
    if !source.is_file() {
        return Err("the video wasn't prepared".into());
    }
    let streams = transcode::probe(&source).map_err(|e| e.to_string())?;
    let size = std::fs::metadata(&source).map_err(|e| e.to_string())?.len();
    let duration_ms = t.duration_ms.unwrap_or(0).max(1);
    let video = VideoFile {
        audio_kbps: 160,
        sample_rate: if streams.sample_rate > 0 {
            streams.sample_rate
        } else {
            48_000
        },
        duration_ms,
        bit_rate: (size * 8 / u64::from(duration_ms)) as u32,
        width: streams.width,
        height: streams.height,
    };
    let frame = transcode::video_frame(&source, duration_ms);
    Ok((
        Upload {
            track: t,
            source,
            extension: "m4v".into(),
            media: Media::Video(video),
            cover: None,
        },
        frame,
    ))
}

/// Where a track's file waits on the device before it's asked for.
fn staged_path(u: &Upload) -> String {
    format!(
        "{AIRLOCK}/bt-{}.{}",
        u.track.persistent_id as i64, u.extension
    )
}

/// Copies a track's file to the device's staging folder.
fn stage(afc: &mut Afc, u: &Upload) -> Result<(), String> {
    let fail = |e: bettertunes_device::Error| e.to_string();
    let path = staged_path(u);
    let file = std::fs::File::open(&u.source).map_err(|e| e.to_string())?;
    let size = file.metadata().map_err(|e| e.to_string())?.len();
    let present = afc.file_info(&path).map_err(fail)?;
    if present.and_then(|i| i.get("st_size")?.parse::<u64>().ok()) == Some(size) {
        return Ok(());
    }
    let written = afc
        .write_file(&path, std::io::BufReader::new(file))
        .map_err(fail)?;
    if written != size {
        let _ = afc.remove(&path);
        return Err(format!("copied {written} of {size} bytes"));
    }
    Ok(())
}

fn ensure_dir(afc: &mut Afc, path: &str) -> bettertunes_device::Result<()> {
    if afc.file_info(path)?.is_none() {
        afc.make_dir(path)?;
    }
    Ok(())
}

/// The cover as a JPEG, the only kind the device keeps.
fn jpeg(image: Vec<u8>) -> Option<Vec<u8>> {
    if image.starts_with(&[0xFF, 0xD8]) {
        return Some(image);
    }
    let decoded = image::load_from_memory(&image).ok()?.to_rgb8();
    let mut out = Vec::new();
    image::DynamicImage::ImageRgb8(decoded)
        .write_to(
            &mut std::io::Cursor::new(&mut out),
            image::ImageFormat::Jpeg,
        )
        .ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bettertunes_core::sync::{Conversion, PlaylistRef, Selection};
    use bettertunes_core::Playlist;

    #[test]
    fn reads_the_library_identity() {
        let mut prefs = b"frpd\x01\x00\x15\x00\x01\x01\x01\x02".to_vec();
        prefs.extend(0x1111_2222_3333_4444u64.to_le_bytes());
        prefs.extend(0x0000_0000_FFFF_0000u64.to_le_bytes());
        assert_eq!(library_id(&prefs).as_deref(), Some("11112222CCCC4444"));
        // No library has adopted the phone.
        let mut unowned = prefs.clone();
        unowned[0x0c..0x14].fill(0);
        assert_eq!(library_id(&unowned), None);
        assert_eq!(library_id(b"nope"), None);
    }

    fn phone_db(dir: &Path) -> PathBuf {
        let path = dir.join("MediaLibrary.sqlitedb");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE db_info (db_pid INTEGER, primary_container_pid INTEGER);
             INSERT INTO db_info VALUES (-77, 88);
             CREATE TABLE _MLDatabaseProperties (key TEXT, value TEXT);
             INSERT INTO _MLDatabaseProperties VALUES ('MLSyncClientSyncAnchor', '10');
             CREATE TABLE item (item_pid INTEGER, base_location_id INTEGER);
             CREATE TABLE item_extra (item_pid INTEGER, location TEXT);
             CREATE TABLE item_store (item_pid INTEGER, sync_id INTEGER);
             CREATE TABLE base_location (base_location_id INTEGER, path TEXT);
             INSERT INTO base_location VALUES (3840, 'iTunes_Control/Music/F00');
             INSERT INTO item VALUES (1, 3840), (2, 3840), (3, 0);
             INSERT INTO item_extra VALUES (1, 'ABCD.m4a'), (2, 'EFGH.mp3'), (3, '');
             INSERT INTO item_store VALUES (1, 101), (2, -2), (3, 0);
             CREATE TABLE container (container_pid INTEGER, sync_id INTEGER, name TEXT,
               distinguished_kind INTEGER);
             INSERT INTO container VALUES (50, 500, 'mix', 0), (51, 0, 'made on phone', 0),
               (88, 880, 'My iPad', 0), (52, 520, 'Voice Memos', 17);
             CREATE TABLE container_item (container_pid INTEGER, item_pid INTEGER, position INTEGER);
             INSERT INTO container_item VALUES (50, 2, 0), (50, 1, 1), (50, 3, 2);
             CREATE TABLE artwork_token (artwork_token TEXT, artwork_source_type INTEGER);
             INSERT INTO artwork_token VALUES ('106', 300), ('3096', 300), ('https://x/9999.jpg', 500);
             CREATE TABLE artwork_info (cache_id TEXT, format_id INTEGER, length INTEGER);
             INSERT INTO artwork_info VALUES ('4100', 8913032, 3081), ('99', 8913032, 10);",
        )
        .unwrap();
        path
    }

    #[test]
    fn uses_copies_another_library_put_on_the_phone() {
        // The phone has two songs and a playlist iTunes put there, under
        // iTunes' IDs (900, 901, 950).
        let key = |t: &str, ms| SongKey::new(Some(t), Some("The  Band"), Some("Album"), Some(ms));
        let phone = PhoneLibrary {
            tracks: HashSet::from([900, 901]),
            songs: HashMap::from([
                (900, key("Song One", 200_000)),
                (901, key("Song Two", 100_000)),
            ]),
            playlists: HashMap::from([(950, ("mix".to_string(), vec![900]))]),
            stats: HashMap::from([(
                900,
                PhoneStats {
                    plays_recent: 4,
                    ..PhoneStats::default()
                },
            )]),
            ..PhoneLibrary::default()
        };
        let track = |id: u64, title: &str, ms: u32| Track {
            persistent_id: id,
            title: Some(title.into()),
            artist: Some("the band".into()),
            album: Some("ALBUM".into()),
            location: Some(PathBuf::from(format!("/m/{id}.m4a"))),
            duration_ms: Some(ms),
            ..Track::default()
        };
        let lib = Library {
            // 1 is iTunes' "Song One" (a second off); 2 has the name of
            // "Song Two" but is another length; 3 is new.
            tracks: vec![
                track(1, "Song One", 201_000),
                track(2, "Song Two", 180_000),
                track(3, "Three", 1000),
            ],
            playlists: vec![Playlist {
                persistent_id: Some(5),
                name: "mix".into(),
                track_ids: vec![1, 3],
                ..Playlist::default()
            }],
        };
        let selection = Selection {
            everything: true,
            playlists: vec![PlaylistRef::new(&lib.playlists[0])],
            ..Selection::default()
        };
        let plan = sync::plan(&lib, &selection, Conversion::Off, &Remap::default(), false);
        let c = changes(&plan, &phone, &lib, true);
        assert_eq!(c.matched, HashMap::from([(1, 900)]));
        let mut sent: Vec<u64> = c.inserts.iter().map(|t| t.persistent_id).collect();
        sent.sort_unstable();
        assert_eq!(sent, [2, 3]);
        // iTunes' playlist of the same name is updated, with its copy of
        // song 1; its "Song Two" isn't chosen (2 isn't it) and goes.
        assert_eq!(c.playlists, [(950, "mix".to_string(), vec![900, 3], true)]);
        assert_eq!(c.removals, [901]);
        assert!(c.playlist_removals.is_empty());
        // Plays of the copy count for the library's song.
        let stats = library_stats(&phone, &c.matched);
        assert_eq!(stats[&1].plays_recent, 4);
        assert!(!stats.contains_key(&900));
    }

    #[test]
    fn reads_the_phone_and_plans_only_additions() {
        let dir = std::env::temp_dir().join(format!("bt-phone-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let phone = read_library(&phone_db(&dir)).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            (phone.db_pid, phone.primary_container_pid, phone.anchor),
            (-77, 88, 10)
        );
        assert_eq!(phone.tracks, HashSet::from([101, (-2i64) as u64]));
        assert_eq!(
            phone.playlists[&500],
            ("mix".to_string(), vec![(-2i64) as u64, 101])
        );
        assert!(phone.paths.contains("iTunes_Control/Music/F00/ABCD.m4a"));
        // The main list and built-in playlists aren't synced playlists.
        assert_eq!(phone.playlists.len(), 1);
        // iOS 6 keeps no tokens, only the caches; a new cover must not
        // take the number of one there.
        assert_eq!(phone.max_artwork_id, 4100);

        let track = |id: u64| Track {
            persistent_id: id,
            title: Some(format!("song {id}")),
            location: Some(PathBuf::from(format!("/m/{id}.m4a"))),
            duration_ms: Some(1000),
            bit_rate: Some(256),
            ..Track::default()
        };
        let playlist = |id: u64, name: &str, tracks: &[u64]| Playlist {
            persistent_id: Some(id),
            name: name.into(),
            track_ids: tracks.to_vec(),
            ..Playlist::default()
        };
        let lib = Library {
            tracks: vec![track(101), track(102), track(103)],
            playlists: vec![
                playlist(500, "mix", &[101, 102]),
                playlist(501, "new", &[103]),
            ],
        };
        let selection = Selection {
            playlists: lib.playlists.iter().map(PlaylistRef::new).collect(),
            ..Selection::default()
        };
        let plan = sync::plan(&lib, &selection, Conversion::Off, &Remap::default(), false);
        let c = changes(&plan, &phone, &lib, false);
        // 101 is on the phone already; -2 is there but not chosen.
        assert_eq!(
            c.inserts
                .iter()
                .map(|t| t.persistent_id)
                .collect::<Vec<_>>(),
            [102, 103]
        );
        assert_eq!(c.extra_on_phone, 1);
        assert_eq!(
            c.playlists,
            [
                (500, "mix".to_string(), vec![101, 102], true),
                (501, "new".to_string(), vec![103], false),
            ]
        );
        assert!(c.removals.is_empty());

        // Removing what isn't chosen: -2 goes, and the playlist 500 no
        // longer lists it.
        let only_new = Selection {
            playlists: vec![PlaylistRef::new(&lib.playlists[1])],
            ..Selection::default()
        };
        let plan = sync::plan(&lib, &only_new, Conversion::Off, &Remap::default(), false);
        let c = changes(&plan, &phone, &lib, true);
        let mut gone = c.removals.clone();
        gone.sort();
        assert_eq!(gone, [101, (-2i64) as u64]);
        assert_eq!(c.playlist_removals, [(500, "mix".to_string())]);
        assert!(describe(&c)
            .iter()
            .any(|l| l == "Remove 2 songs that aren't chosen"));

        // Unticked, without remove-others: the library's song 101 and its
        // playlist go; -2, which the library doesn't have, stays.
        let c = changes(&plan, &phone, &lib, false);
        assert_eq!(c.removals, [101]);
        assert_eq!(c.playlist_removals, [(500, "mix".to_string())]);
        assert_eq!(c.extra_on_phone, 1);
    }

    #[test]
    fn reads_play_statistics_and_older_layouts() {
        let dir = std::env::temp_dir().join(format!("bt-phone-old-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("MediaLibrary.sqlitedb");
        let conn = rusqlite::Connection::open(&path).unwrap();
        // An older layout: the sync ID in `item`, no anchor yet, no file tables.
        conn.execute_batch(
            "CREATE TABLE db_info (db_pid INTEGER, primary_container_pid INTEGER);
             INSERT INTO db_info VALUES (5, 6);
             CREATE TABLE _MLDatabaseProperties (key TEXT, value TEXT);
             CREATE TABLE item (item_pid INTEGER, sync_id INTEGER);
             INSERT INTO item VALUES (1, 101), (2, 0);
             CREATE TABLE container (container_pid INTEGER, sync_id INTEGER, name TEXT);
             CREATE TABLE container_item (container_pid INTEGER, item_pid INTEGER, position INTEGER);
             CREATE TABLE item_stats (item_pid INTEGER, user_rating INTEGER, play_count_recent INTEGER,
               skip_count_recent INTEGER, date_played REAL);
             INSERT INTO item_stats VALUES (1, 80, 3, 1, 816283873.8), (2, 0, 9, 0, 0);",
        )
        .unwrap();
        drop(conn);
        let phone = read_library(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(phone.anchor, 0);
        assert_eq!(phone.tracks, HashSet::from([101]));
        let s = phone.stats[&101];
        assert_eq!((s.plays_recent, s.skips_recent, s.rating), (3, 1, 80));
        // 2026-11-13, give or take the time zone.
        let mac = s.last_played.unwrap();
        assert!((3_877_380_000..3_877_490_000).contains(&mac), "{mac}");
        assert_eq!(phone.stats.len(), 1);
    }

    #[test]
    fn reads_the_ios_6_layout() {
        let dir = std::env::temp_dir().join(format!("bt-phone-ios6-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("MediaLibrary.sqlitedb");
        let conn = rusqlite::Connection::open(&path).unwrap();
        // No sync IDs: the library's persistent IDs are the pids, and
        // members are packed little-endian in `container_items`.
        conn.execute_batch(
            "CREATE TABLE db_info (db_pid INTEGER, primary_container_pid INTEGER);
             INSERT INTO db_info VALUES (5, 6);
             CREATE TABLE _MLDatabaseProperties (key TEXT, value TEXT);
             INSERT INTO _MLDatabaseProperties VALUES ('MLSyncClientSyncAnchor', '36');
             CREATE TABLE item (item_pid INTEGER, base_location_id INTEGER);
             INSERT INTO item VALUES (-2, 1), (7, 1);
             CREATE TABLE container (container_pid INTEGER, distinguished_kind INTEGER, name TEXT,
               is_src_remote INTEGER);
             INSERT INTO container VALUES (6, 0, 'Device', 1), (40, 0, 'Mix', 1),
               (41, 0, 'Genius', 0), (42, 17, 'Voice Memos', 1);
             CREATE TABLE container_items (container_pid INTEGER, item_pid_data BLOB);
             INSERT INTO container_items VALUES
               (40, X'0700000000000000FEFFFFFFFFFFFFFF'), (6, X'0700000000000000');",
        )
        .unwrap();
        drop(conn);
        let phone = read_library(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(phone.anchor, 36);
        assert_eq!(phone.tracks, HashSet::from([7, (-2i64) as u64]));
        assert_eq!(
            phone.playlists,
            HashMap::from([(40, ("Mix".to_owned(), vec![7, (-2i64) as u64]))])
        );
    }

    #[test]
    fn reads_the_ios_7_layout() {
        let dir = std::env::temp_dir().join(format!("bt-phone-ios7-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("MediaLibrary.sqlitedb");
        let conn = rusqlite::Connection::open(&path).unwrap();
        // Sync IDs in `item_store`, none on playlists; members are packed
        // item pids, which differ from the sync IDs.
        conn.execute_batch(
            "CREATE TABLE db_info (db_pid INTEGER, primary_container_pid INTEGER);
             INSERT INTO db_info VALUES (5, 6);
             CREATE TABLE _MLDatabaseProperties (key TEXT, value TEXT);
             CREATE TABLE item (item_pid INTEGER, base_location_id INTEGER);
             INSERT INTO item VALUES (1, 1), (2, 1), (3, 1);
             CREATE TABLE item_store (item_pid INTEGER, sync_id INTEGER);
             INSERT INTO item_store VALUES (1, 101), (2, 102), (3, 0);
             CREATE TABLE container (container_pid INTEGER, distinguished_kind INTEGER, name TEXT,
               is_src_remote INTEGER);
             INSERT INTO container VALUES (6, 0, 'Device', 1), (40, 0, 'Mix', 1), (41, 0, 'Mine', 0);
             CREATE TABLE container_items (container_pid INTEGER, item_pid_data BLOB);
             INSERT INTO container_items VALUES
               (40, X'020000000000000001000000000000000300000000000000');",
        )
        .unwrap();
        drop(conn);
        let phone = read_library(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(phone.tracks, HashSet::from([101, 102]));
        // The phone's own song (no sync ID) isn't a member.
        assert_eq!(
            phone.playlists,
            HashMap::from([(40, ("Mix".to_owned(), vec![102, 101]))])
        );
    }

    /// Reads a real copy of a phone's database:
    /// `BT_PHONE_DB=.../MediaLibrary.sqlitedb cargo test -p bettertunes-cli real_phone -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs BT_PHONE_DB"]
    fn reads_a_real_phone_database() {
        let phone = read_library(Path::new(&std::env::var("BT_PHONE_DB").unwrap())).unwrap();
        println!(
            "db {} primary {} anchor {} tracks {} playlists {} paths {} max art {}",
            phone.db_pid,
            phone.primary_container_pid,
            phone.anchor,
            phone.tracks.len(),
            phone.playlists.len(),
            phone.paths.len(),
            phone.max_artwork_id
        );
        assert!(!phone.tracks.is_empty());
        // With BT_ITL too: what syncing every playlist would change.
        if let Ok(itl) = std::env::var("BT_ITL") {
            let lib = Library::open(Path::new(&itl)).unwrap();
            let selection = Selection {
                playlists: lib
                    .playlists
                    .iter()
                    .filter(|p| p.is_user())
                    .map(PlaylistRef::new)
                    .collect(),
                ..Selection::default()
            };
            let plan = sync::plan(&lib, &selection, Conversion::Off, &Remap::default(), false);
            for line in describe(&changes(&plan, &phone, &lib, false)) {
                println!("{line}");
            }
        }
    }
}
