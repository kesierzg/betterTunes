//! Songs on a device that the library doesn't have: found by comparing the
//! device's music database with the library (by the library's persistent
//! IDs, then by name, artist, album and length), and copied off.

use crate::phone::{self, SongKey};
use bettertunes_core::{itunesdb, Library};
use bettertunes_device::afc::{self, Afc};
use bettertunes_device::Device;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::Path;

/// A song file on the device.
#[derive(Debug, Clone)]
pub struct DeviceSong {
    pub id: u64,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub length_ms: Option<u32>,
    /// On the device, from the media root: "/iTunes_Control/Music/F00/X.m4a".
    pub path: String,
}

impl DeviceSong {
    fn key(&self) -> SongKey {
        SongKey::new(
            self.title.as_deref(),
            self.artist.as_deref(),
            self.album.as_deref(),
            self.length_ms,
        )
    }
}

fn fail(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Every song (and video) file the device's music database lists.
pub fn device_songs(afc: &mut Afc) -> Result<Vec<DeviceSong>, String> {
    let has = |afc: &mut Afc, p: &str| matches!(afc.file_info(p), Ok(Some(_)));
    if has(afc, "/iTunes_Control/iTunes/MediaLibrary.sqlitedb") {
        return phone::with_database(afc, |db| {
            read_media_library(db).map_err(|e| format!("reading the device's music database: {e}"))
        });
    }
    let db = if has(afc, "/iTunes_Control/iTunes/iTunesCDB") {
        let cdb = afc
            .read_file("/iTunes_Control/iTunes/iTunesCDB")
            .map_err(fail)?;
        itunesdb::cdb_decompress(&cdb).map_err(fail)?
    } else if has(afc, "/iTunes_Control/iTunes/iTunesDB") {
        afc.read_file("/iTunes_Control/iTunes/iTunesDB")
            .map_err(fail)?
    } else {
        return Ok(Vec::new());
    };
    let db = itunesdb::parse(&db).map_err(fail)?;
    Ok(db
        .tracks
        .into_iter()
        .filter(|t| !t.location.is_empty())
        .map(|t| DeviceSong {
            id: t.dbid,
            path: t.location.replace(':', "/"),
            title: t.title,
            artist: t.artist,
            album: t.album,
            length_ms: (t.length_ms > 0).then_some(t.length_ms),
        })
        .collect())
}

/// Songs in an iOS 5+ MediaLibrary.sqlitedb with their files.
fn read_media_library(db: &Path) -> rusqlite::Result<Vec<DeviceSong>> {
    let conn = rusqlite::Connection::open(db)?;
    let sync_id = if phone::has(&conn, "item_store", Some("sync_id")) {
        "(SELECT s.sync_id FROM item_store s WHERE s.item_pid = i.item_pid)"
    } else if phone::has(&conn, "item", Some("sync_id")) {
        "i.sync_id"
    } else {
        "i.item_pid"
    };
    let artist = phone::has(&conn, "item_artist", Some("item_artist"));
    let album = phone::has(&conn, "album", Some("album"));
    let sql = format!(
        "SELECT {sync_id}, e.title, {}, {}, e.total_time_ms, b.path, e.location
         FROM item i JOIN item_extra e ON e.item_pid = i.item_pid
         JOIN base_location b ON b.base_location_id = i.base_location_id
         {} {}
         WHERE e.location != ''",
        if artist { "ia.item_artist" } else { "NULL" },
        if album { "al.album" } else { "NULL" },
        if artist {
            "LEFT JOIN item_artist ia ON ia.item_artist_pid = i.item_artist_pid"
        } else {
            ""
        },
        if album {
            "LEFT JOIN album al ON al.album_pid = i.album_pid"
        } else {
            ""
        },
    );
    let mut q = conn.prepare(&sql)?;
    let rows = q.query_map([], |r| {
        let ms: Option<f64> = r.get(4)?;
        let base: String = r.get(5)?;
        let location: String = r.get(6)?;
        Ok(DeviceSong {
            id: r.get::<_, Option<i64>>(0)?.unwrap_or(0) as u64,
            title: r.get(1)?,
            artist: r.get(2)?,
            album: r.get(3)?,
            length_ms: ms.filter(|ms| *ms > 0.0).map(|ms| ms as u32),
            path: format!("/{}/{location}", base.trim_matches('/')),
        })
    })?;
    rows.collect()
}

/// The device's songs the library doesn't have.
pub fn not_in_library(songs: Vec<DeviceSong>, lib: &Library) -> Vec<DeviceSong> {
    let ids: HashSet<u64> = lib.tracks.iter().map(|t| t.persistent_id).collect();
    let mut by_name: HashMap<(String, String, String), Vec<SongKey>> = HashMap::new();
    for t in &lib.tracks {
        let k = SongKey::of(t);
        by_name
            .entry((k.title.clone(), k.artist.clone(), k.album.clone()))
            .or_default()
            .push(k);
    }
    songs
        .into_iter()
        .filter(|s| {
            if s.id != 0 && ids.contains(&s.id) {
                return false;
            }
            let k = s.key();
            !by_name
                .get(&(k.title.clone(), k.artist.clone(), k.album.clone()))
                .is_some_and(|keys| keys.iter().any(|l| k.matches(l)))
        })
        .collect()
}

/// Copies the device's songs that aren't in `lib` into `dir`, as
/// "Artist - Title.ext"; ones copied before (same name and size) are
/// skipped. Returns how many were copied and how many were there.
pub fn backup_missing(
    device: &Device,
    lib: &Library,
    dir: &Path,
    out: &mut impl Write,
) -> Result<(usize, usize), String> {
    let mut afc = Afc::new(device.start_service(afc::SERVICE).map_err(fail)?);
    let all = device_songs(&mut afc)?;
    let total = all.len();
    let missing = not_in_library(all, lib);
    writeln!(
        out,
        "{} of the device's {total} songs aren't in the library.",
        missing.len()
    )
    .map_err(fail)?;
    if missing.is_empty() {
        return Ok((0, 0));
    }
    std::fs::create_dir_all(dir).map_err(fail)?;
    let mut used = HashSet::new();
    let mut listing = String::new();
    let (mut copied, mut there) = (0, 0);
    let mut bar = crate::progress::Bar::new();
    for (i, s) in missing.iter().enumerate() {
        let ext = s.path.rsplit_once('.').map_or("m4a", |(_, e)| e);
        let base = file_name(s);
        let mut name = format!("{base}.{ext}");
        let mut n = 2;
        while !used.insert(name.to_lowercase()) {
            name = format!("{base} ({n}).{ext}");
            n += 1;
        }
        bar.update("Copying", i + 1, missing.len(), &name);
        listing.push_str(&format!("{name}\t{}\n", s.path));
        let dest = dir.join(&name);
        let size = afc
            .file_info(&s.path)
            .ok()
            .flatten()
            .and_then(|i| i.get("st_size").and_then(|v| v.parse::<u64>().ok()));
        let Some(size) = size else {
            bar.end_line();
            crate::note!("bt: {}: the file isn't on the device", s.path);
            continue;
        };
        if std::fs::metadata(&dest).is_ok_and(|m| m.len() == size) {
            there += 1;
            continue;
        }
        let tmp = dest.with_extension("part");
        let file = std::fs::File::create(&tmp).map_err(fail)?;
        afc.read_file_to(&s.path, std::io::BufWriter::new(file))
            .map_err(|e| format!("{}: {e}", s.path))?;
        std::fs::rename(&tmp, &dest).map_err(fail)?;
        copied += 1;
    }
    bar.end_line();
    std::fs::write(dir.join("songs.txt"), listing).map_err(fail)?;
    Ok((copied, there))
}

/// "Artist - Title", without characters file systems refuse.
fn file_name(s: &DeviceSong) -> String {
    let title = s.title.as_deref().filter(|t| !t.trim().is_empty());
    let name = match (s.artist.as_deref().filter(|a| !a.trim().is_empty()), title) {
        (Some(a), Some(t)) => format!("{a} - {t}"),
        (None, Some(t)) => t.to_owned(),
        _ => s
            .path
            .rsplit('/')
            .next()
            .and_then(|f| f.rsplit_once('.').map(|(b, _)| b))
            .unwrap_or("Unknown")
            .to_owned(),
    };
    let clean: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let clean = clean.trim().trim_start_matches('.').to_owned();
    clean.chars().take(150).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use bettertunes_core::Track;

    fn song(id: u64, title: &str, artist: &str, ms: u32) -> DeviceSong {
        DeviceSong {
            id,
            title: Some(title.into()),
            artist: Some(artist.into()),
            album: Some("Album".into()),
            length_ms: Some(ms),
            path: format!("/iTunes_Control/Music/F00/{id}.m4a"),
        }
    }

    #[test]
    fn finds_songs_the_library_lacks() {
        let lib = Library {
            tracks: vec![
                Track {
                    persistent_id: 1,
                    title: Some("One".into()),
                    artist: Some("A".into()),
                    album: Some("Album".into()),
                    duration_ms: Some(200_000),
                    ..Default::default()
                },
                Track {
                    persistent_id: 2,
                    title: Some("Two".into()),
                    artist: Some("A".into()),
                    album: Some("Album".into()),
                    duration_ms: Some(180_000),
                    ..Default::default()
                },
            ],
            playlists: Vec::new(),
        };
        let device = vec![
            song(1, "Renamed", "A", 1),      // same ID
            song(99, "two", "a", 181_000),   // another library's copy
            song(98, "Three", "A", 100_000), // not in the library
            song(97, "Two", "A", 100_000),   // same name, other length
        ];
        let missing = not_in_library(device, &lib);
        let ids: Vec<u64> = missing.iter().map(|s| s.id).collect();
        assert_eq!(ids, [98, 97]);
        assert_eq!(file_name(&missing[0]), "A - Three");
        let mut odd = song(5, "a/b: c?", "", 1);
        odd.artist = None;
        assert_eq!(file_name(&odd), "a_b_ c_");
    }
}
