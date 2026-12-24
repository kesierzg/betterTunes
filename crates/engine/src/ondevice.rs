//! What's on a device besides songs, as lists to manage: videos,
//! ringtones, voice memos, photos and books; and `bt videos` and
//! `bt ringtones`.

use crate::phone;
use crate::store::numbers;
use bettertunes_core::itunesdb::{self, media};
use bettertunes_core::profile::Profile;
use bettertunes_core::VideoKind;
use bettertunes_device::afc::{self, Afc};
use bettertunes_device::Device;
use clap::{Args, Subcommand};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

fn fail(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// One thing on the device.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Item {
    /// What the commands know it by.
    pub id: String,
    pub name: String,
    /// The artist, show, author...
    pub by: Option<String>,
    /// For videos, "movie", "tv-show", "music-video"; none when the device
    /// files it as something else.
    pub kind: Option<VideoKind>,
    pub season: Option<u32>,
    pub episode: Option<String>,
    /// On the device, where it's a file there.
    pub path: Option<String>,
    pub size: Option<u64>,
    pub seconds: Option<f64>,
    /// Seconds since 1970.
    pub date: Option<f64>,
    /// Whether betterTunes can take it off.
    pub removable: bool,
}

pub fn afc_of(device: &Device) -> Result<Afc, String> {
    Ok(Afc::new(device.start_service(afc::SERVICE).map_err(fail)?))
}

pub fn file_size(afc: &mut Afc, path: &str) -> Option<u64> {
    afc.file_info(path).ok().flatten()?.get("st_size")?.parse().ok()
}

/// The videos in the device's library.
pub fn videos(device: &Device) -> Result<Vec<Item>, String> {
    let mut afc = afc_of(device)?;
    let has = |afc: &mut Afc, p: &str| matches!(afc.file_info(p), Ok(Some(_)));
    let mut all = if has(&mut afc, "/iTunes_Control/iTunes/MediaLibrary.sqlitedb") {
        phone::with_database(&mut afc, |db| {
            library_videos(db).map_err(|e| format!("reading the device's library: {e}"))
        })?
    } else {
        let db = if has(&mut afc, "/iTunes_Control/iTunes/iTunesCDB") {
            let cdb = afc.read_file("/iTunes_Control/iTunes/iTunesCDB").map_err(fail)?;
            itunesdb::cdb_decompress(&cdb).map_err(fail)?
        } else if has(&mut afc, "/iTunes_Control/iTunes/iTunesDB") {
            afc.read_file("/iTunes_Control/iTunes/iTunesDB").map_err(fail)?
        } else {
            return Ok(Vec::new());
        };
        itunesdb::parse(&db)
            .map_err(fail)?
            .tracks
            .into_iter()
            .filter(|t| media::is_video(t.media_type) && !t.location.is_empty())
            .map(|t| Item {
                id: format!("{:016X}", t.dbid),
                name: t.title.clone().unwrap_or_default(),
                kind: VideoKind::ALL.into_iter().find(|k| t.media_type & k.media_kind() != 0),
                season: (t.season > 0).then_some(t.season),
                episode: t.episode_id.clone(),
                by: t.show.or(t.artist),
                path: Some(t.location.replace(':', "/")),
                size: Some(t.size.into()),
                seconds: Some(f64::from(t.length_ms) / 1000.0),
                date: None,
                removable: t.dbid != 0,
            })
            .collect()
    };
    let key = |v: &Item| (v.by.clone().unwrap_or_default().to_lowercase(), v.season, v.episode.clone(), v.name.to_lowercase());
    all.sort_by_cached_key(key);
    Ok(all)
}

/// Videos in an iOS 5+ MediaLibrary.sqlitedb. The kinds seen on devices are
/// 512 for TV shows and 2048 for movies; others are left unsaid.
fn library_videos(db: &Path) -> rusqlite::Result<Vec<Item>> {
    let conn = rusqlite::Connection::open(db)?;
    let has = |t: &str, c: &str| phone::has(&conn, t, Some(c));
    let sync_id = if has("item_store", "sync_id") {
        "(SELECT s.sync_id FROM item_store s WHERE s.item_pid = i.item_pid)"
    } else if has("item", "sync_id") {
        "i.sync_id"
    } else {
        "i.item_pid"
    };
    let or_null = |there: bool, sql: &'static str| if there { sql } else { "NULL" };
    let artist = has("item_artist", "item_artist");
    let sql = format!(
        "SELECT {sync_id}, i.media_type, e.title, {}, {}, {}, e.total_time_ms, {}, b.path, e.location
         FROM item i JOIN item_extra e ON e.item_pid = i.item_pid
         JOIN base_location b ON b.base_location_id = i.base_location_id
         {} {}
         WHERE e.location != '' AND i.media_type >= 256 AND i.media_type < 65536",
        or_null(artist, "ia.item_artist"),
        or_null(has("item_video", "season_number"), "v.season_number"),
        or_null(has("item_video", "episode_id"), "v.episode_id"),
        or_null(has("item_extra", "file_size"), "e.file_size"),
        if artist { "LEFT JOIN item_artist ia ON ia.item_artist_pid = i.item_artist_pid" } else { "" },
        if has("item_video", "item_pid") { "LEFT JOIN item_video v ON v.item_pid = i.item_pid" } else { "" },
    );
    let mut q = conn.prepare(&sql)?;
    let rows = q.query_map([], |r| {
        let id = r.get::<_, Option<i64>>(0)?.unwrap_or(0) as u64;
        let text = |i: usize| Ok::<_, rusqlite::Error>(r.get::<_, Option<String>>(i)?.filter(|s| !s.is_empty()));
        Ok(Item {
            id: format!("{id:016X}"),
            kind: match r.get::<_, i64>(1)? {
                512 => Some(VideoKind::TvShow),
                2048 => Some(VideoKind::Movie),
                _ => None,
            },
            name: text(2)?.unwrap_or_default(),
            by: text(3)?,
            season: r.get::<_, Option<u32>>(4)?.filter(|n| *n > 0),
            episode: text(5)?,
            seconds: r.get::<_, Option<f64>>(6)?.map(|ms| ms / 1000.0),
            size: r.get::<_, Option<i64>>(7)?.filter(|s| *s > 0).map(|s| s as u64),
            path: Some(format!("/{}/{}", r.get::<_, String>(8)?.trim_matches('/'), r.get::<_, String>(9)?)),
            date: None,
            removable: id != 0,
        })
    })?;
    rows.collect()
}

/// A small picture of a photo or video in the Camera Roll, as a JPEG: the
/// device's own, else the one inside the photo, else made from the photo.
pub fn thumbnail(afc: &mut Afc, path: &str) -> Option<Vec<u8>> {
    let path = path.trim_start_matches('/');
    if !path.starts_with("DCIM/") || path.contains("..") {
        return None;
    }
    let stem = path.rsplit_once('.').map_or(path, |(s, _)| s);
    for own in [
        format!("/PhotoData/Thumbnails/V2/{path}/5005.JPG"),
        format!("/PhotoData/Thumbnails/V2/{path}/5003.JPG"),
        format!("/PhotoData/Metadata/{stem}.THM"),
        format!("/{stem}.THM"),
    ] {
        if let Ok(Some(_)) = afc.file_info(&own) {
            if let Some(small) = afc.read_start(&own, 1 << 20).ok().and_then(|d| shrink(&d, 1)) {
                return Some(small);
            }
        }
    }
    let ext = path.rsplit('.').next()?.to_ascii_lowercase();
    if !["jpg", "jpeg", "png"].contains(&ext.as_str()) {
        return None;
    }
    let start = afc.read_start(&format!("/{path}"), 1 << 17).ok()?;
    let turn = orientation(&start);
    if let Some(small) = inner_jpeg(&start).and_then(|d| shrink(d, turn)) {
        return Some(small);
    }
    if file_size(afc, &format!("/{path}"))? > 12_000_000 {
        return None;
    }
    shrink(&afc.read_file(&format!("/{path}")).ok()?, turn)
}

/// The thumbnail inside a photo's EXIF block.
fn inner_jpeg(data: &[u8]) -> Option<&[u8]> {
    let find = |from: usize, what: &[u8]| data.get(from..)?.windows(what.len()).position(|w| w == what).map(|p| from + p);
    if !data.starts_with(&[0xFF, 0xD8]) || find(0, b"Exif\0\0").is_none_or(|p| p > 64) {
        return None;
    }
    // Only inside the block, whose length follows its marker.
    let app1 = find(2, &[0xFF, 0xE1])?;
    let end = app1 + 2 + usize::from(u16::from_be_bytes(data.get(app1 + 2..app1 + 4)?.try_into().ok()?));
    let from = find(app1, &[0xFF, 0xD8, 0xFF]).filter(|p| *p < end)?;
    data.get(from..end)
}

/// How a photo is to be turned (EXIF's orientation, 1 to 8).
fn orientation(data: &[u8]) -> u16 {
    (|| {
        let at = data.get(..256)?.windows(6).position(|w| w == b"Exif\0\0")? + 6;
        let tiff = &data[at..];
        let big = tiff.starts_with(b"MM");
        let short = |o: usize| {
            let b: [u8; 2] = tiff.get(o..o + 2)?.try_into().ok()?;
            Some(if big { u16::from_be_bytes(b) } else { u16::from_le_bytes(b) })
        };
        let first: [u8; 4] = tiff.get(4..8)?.try_into().ok()?;
        let ifd = if big { u32::from_be_bytes(first) } else { u32::from_le_bytes(first) } as usize;
        (0..usize::from(short(ifd)?))
            .map(|i| ifd + 2 + i * 12)
            .find(|&e| short(e) == Some(0x0112))
            .and_then(|e| short(e + 8))
    })()
    .unwrap_or(1)
}

fn shrink(data: &[u8], turn: u16) -> Option<Vec<u8>> {
    let small = image::load_from_memory(data).ok()?.thumbnail(256, 256);
    let small = match turn {
        3 => small.rotate180(),
        6 => small.rotate90(),
        8 => small.rotate270(),
        _ => small,
    };
    let mut out = io::Cursor::new(Vec::new());
    small.to_rgb8().write_to(&mut out, image::ImageFormat::Jpeg).ok()?;
    Some(out.into_inner())
}

/// A name for a copy here, without what file systems refuse.
pub fn safe_name(s: &str) -> String {
    let s: String = s.chars().map(|c| if c == '/' || c == ':' || c == '\\' || c.is_control() { '-' } else { c }).collect();
    let s = s.trim().trim_start_matches('.');
    if s.is_empty() { "Untitled".into() } else { s.chars().take(120).collect() }
}

/// Copies files off the device: each `(path there, name here)`. Those here
/// already, of the same size, are skipped. Returns how many were copied and
/// skipped.
pub fn copy_off(afc: &mut Afc, files: &[(String, String)], dir: &Path) -> Result<(usize, usize), String> {
    std::fs::create_dir_all(dir).map_err(fail)?;
    let mut bar = crate::progress::Bar::new();
    let (mut copied, mut there) = (0, 0);
    let mut used = std::collections::HashSet::new();
    for (i, (path, name)) in files.iter().enumerate() {
        bar.update("Copying", i + 1, files.len(), name);
        let (stem, ext) = name.rsplit_once('.').unwrap_or((name, "bin"));
        let mut own = name.clone();
        let mut n = 2;
        while !used.insert(own.to_lowercase()) {
            own = format!("{stem} ({n}).{ext}");
            n += 1;
        }
        let dest = dir.join(own);
        let size = file_size(afc, path).ok_or_else(|| format!("{name}: the file isn't on the device"))?;
        if std::fs::metadata(&dest).is_ok_and(|m| m.len() == size) {
            there += 1;
            continue;
        }
        let tmp = dest.with_extension("part");
        let file = std::fs::File::create(&tmp).map_err(fail)?;
        if let Err(e) = afc.read_file_to(path, io::BufWriter::new(file)) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("{name}: {e}"));
        }
        std::fs::rename(&tmp, &dest).map_err(fail)?;
        copied += 1;
    }
    Ok((copied, there))
}

#[derive(Args)]
pub struct VideosArgs {
    /// UDID (or its start) of the device.
    #[arg(short, long, global = true)]
    device: Option<String>,
    #[command(subcommand)]
    command: VideosCommand,
}

#[derive(Subcommand)]
enum VideosCommand {
    /// List the movies, TV shows and music videos on the device.
    List,
    /// Copy videos off the device, by the ID `list` shows (all without any).
    Export { dir: PathBuf, ids: Vec<String> },
    /// Take videos off at the next sync, by ID. `bt sync videos add` puts
    /// videos on.
    Remove {
        #[arg(required = true)]
        ids: Vec<String>,
        /// Leave them on the device after all.
        #[arg(long)]
        undo: bool,
    },
}

fn chosen(all: Vec<Item>, ids: &[String]) -> Result<Vec<Item>, String> {
    if let Some(no) = ids.iter().find(|id| !all.iter().any(|v| v.id.eq_ignore_ascii_case(id))) {
        return Err(format!("no video {no} on the device"));
    }
    Ok(all.into_iter().filter(|v| ids.is_empty() || ids.iter().any(|id| v.id.eq_ignore_ascii_case(id))).collect())
}

/// "Show S01E02 Title", "Artist - Title" or the title.
fn video_name(v: &Item) -> String {
    match (&v.by, &v.episode) {
        (Some(by), Some(e)) => format!("{by} {e} {}", v.name),
        (Some(by), None) => format!("{by} - {}", v.name),
        _ => v.name.clone(),
    }
}

pub fn run_videos(args: VideosArgs, out: &mut impl Write) -> io::Result<ExitCode> {
    let Some(device) = crate::device::pick(args.device.as_deref()) else {
        return Ok(ExitCode::FAILURE);
    };
    let result = (|| -> Result<(), String> {
        let all = videos(&device)?;
        match args.command {
            VideosCommand::List => {
                for v in &all {
                    let kind = v.kind.map_or("Video", |k| k.label());
                    writeln!(out, "{}  {}  ({kind}, {})", v.id, video_name(v), crate::sync::size(v.size.unwrap_or(0))).map_err(fail)?;
                }
                writeln!(out, "{} videos", all.len()).map_err(fail)
            }
            VideosCommand::Export { dir, ids } => {
                let files: Vec<(String, String)> = chosen(all, &ids)?
                    .iter()
                    .filter_map(|v| {
                        let path = v.path.clone()?;
                        let ext = path.rsplit('.').next().unwrap_or("m4v").to_owned();
                        Some((path, format!("{}.{ext}", safe_name(&video_name(v)))))
                    })
                    .collect();
                let (copied, there) = copy_off(&mut afc_of(&device)?, &files, &dir)?;
                writeln!(out, "Copied {copied} videos to {} ({there} were there already).", dir.display()).map_err(fail)
            }
            VideosCommand::Remove { ids, undo } => {
                let mut p = Profile::load(&device.udid)
                    .map_err(fail)?
                    .ok_or("this device isn't set up for syncing yet (`bt sync select`)")?;
                let gone = chosen(all, &ids)?;
                if let Some(v) = gone.iter().find(|v| !v.removable) {
                    return Err(format!("{} wasn't put there by a sync, so a sync can't remove it: delete it on the device", v.name));
                }
                // One that's on the list to sync would come back.
                let mut listed = bettertunes_core::Library::default();
                crate::sync::add_videos(&mut listed, &p.selection.videos, &p.selection.video_kinds);
                for v in &gone {
                    let id = u64::from_str_radix(&v.id, 16).map_err(fail)?;
                    if undo {
                        p.take_off.remove(&id);
                    } else {
                        if let Some(file) = listed.track(id).and_then(|t| t.location.clone()) {
                            if !p.selection.videos.contains(&file) {
                                return Err(format!(
                                    "{} comes from {}, in a folder that's synced: move it out of the folder, or stop \
                                     syncing the folder (`bt sync videos remove`), then try again",
                                    v.name,
                                    file.display()
                                ));
                            }
                            p.selection.videos.retain(|f| *f != file);
                            p.selection.video_kinds.remove(&file);
                        }
                        p.take_off.insert(id);
                    }
                    writeln!(out, "  {}", video_name(v)).map_err(fail)?;
                }
                p.save().map_err(fail)?;
                let what = if undo { "stay on the device" } else { "come off at the next sync" };
                writeln!(out, "{} videos {what}.", gone.len()).map_err(fail)
            }
        }
    })();
    Ok(finish(result))
}

fn finish(r: Result<(), String>) -> ExitCode {
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            crate::note!("bt: {e}");
            ExitCode::FAILURE
        }
    }
}

#[derive(Args)]
pub struct RingtonesArgs {
    /// UDID (or its start) of the device.
    #[arg(short, long, global = true)]
    device: Option<String>,
    #[command(subcommand)]
    command: RingtonesCommand,
}

#[derive(Subcommand)]
enum RingtonesCommand {
    /// List the ringtones put on from a computer.
    List,
    /// Add ringtones: .m4r files as they are; from any other song or sound,
    /// its first 40 seconds.
    Add {
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// Copy ringtones off the device (all without any named).
    Export { dir: PathBuf, names: Vec<String> },
    /// Take ringtones off, by name or file name.
    Remove {
        #[arg(required = true)]
        names: Vec<String>,
        #[arg(long)]
        yes: bool,
    },
}

pub fn run_ringtones(args: RingtonesArgs, out: &mut impl Write) -> io::Result<ExitCode> {
    let Some(device) = crate::device::pick(args.device.as_deref()) else {
        return Ok(ExitCode::FAILURE);
    };
    let result = (|| -> Result<(), String> {
        let mut afc = afc_of(&device)?;
        let all = crate::tones::list(&mut afc)?;
        let named = |names: &[String]| -> Result<Vec<Item>, String> {
            if let Some(no) = names.iter().find(|n| !all.iter().any(|t| t.name == **n || t.id == **n)) {
                return Err(format!("no ringtone {no:?} (see `bt ringtones list`)"));
            }
            Ok(all.iter().filter(|t| names.is_empty() || names.contains(&t.name) || names.contains(&t.id)).cloned().collect())
        };
        match args.command {
            RingtonesCommand::List => {
                for t in &all {
                    writeln!(out, "{}  ({}, {:.0} s)", t.name, t.id, t.seconds.unwrap_or(0.0)).map_err(fail)?;
                }
                writeln!(out, "{} ringtones", all.len()).map_err(fail)
            }
            RingtonesCommand::Add { files } => {
                let version = device.session().map_err(fail)?.get_value("ProductVersion").ok().flatten();
                let version = version.as_ref().and_then(|v| v.as_string()).unwrap_or("0").to_owned();
                if numbers(&version) < vec![2] {
                    return Err("ringtones need iPhone OS 2 or later".into());
                }
                let added = crate::tones::add(&mut afc, &files)?;
                writeln!(out, "Added {added} ringtones ({} were there already).", files.len() - added).map_err(fail)?;
                writeln!(out, "Choose them in Settings > Sounds. If they aren't listed, restart the device.").map_err(fail)
            }
            RingtonesCommand::Export { dir, names } => {
                let files: Vec<(String, String)> = named(&names)?
                    .iter()
                    .filter_map(|t| Some((t.path.clone()?, format!("{}.m4r", safe_name(&t.name)))))
                    .collect();
                let (copied, there) = copy_off(&mut afc, &files, &dir)?;
                writeln!(out, "Copied {copied} ringtones to {} ({there} were there already).", dir.display()).map_err(fail)
            }
            RingtonesCommand::Remove { names, yes } => {
                let gone = named(&names)?;
                for t in &gone {
                    writeln!(out, "  {}", t.name).map_err(fail)?;
                }
                if !yes && !crate::device::confirm(&format!("Remove these {} ringtones from the device?", gone.len()))? {
                    return Ok(());
                }
                let files: Vec<&str> = gone.iter().map(|t| t.id.as_str()).collect();
                crate::tones::remove(&mut afc, &files)?;
                writeln!(out, "Removed {} ringtones.", gone.len()).map_err(fail)
            }
        }
    })();
    Ok(finish(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_videos() {
        let db = std::env::temp_dir().join(format!("bt-videos-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db);
        let c = rusqlite::Connection::open(&db).unwrap();
        c.execute_batch(
            "CREATE TABLE item (item_pid INTEGER, media_type INTEGER, base_location_id INTEGER, item_artist_pid INTEGER);
             CREATE TABLE item_extra (item_pid INTEGER, title TEXT, total_time_ms REAL, location TEXT, file_size INTEGER);
             CREATE TABLE item_store (item_pid INTEGER, sync_id INTEGER);
             CREATE TABLE item_artist (item_artist_pid INTEGER, item_artist TEXT);
             CREATE TABLE item_video (item_pid INTEGER, season_number INTEGER, episode_id TEXT);
             CREATE TABLE base_location (base_location_id INTEGER, path TEXT);
             INSERT INTO base_location VALUES (1, 'iTunes_Control/Music/F00');
             INSERT INTO item_artist VALUES (5, 'Some Show');
             INSERT INTO item VALUES (1, 8, 1, 5), (2, 512, 1, 5), (3, 2048, 1, NULL), (4, 1024, 1, NULL);
             INSERT INTO item_extra VALUES (1, 'Song', 1000, 'A.m4a', 1), (2, 'Pilot', 60000, 'B.m4v', 500),
                 (3, 'Film', 1000, 'C.m4v', 9), (4, 'Else', 1000, 'D.m4v', 9);
             INSERT INTO item_store VALUES (2, 171), (3, 0);
             INSERT INTO item_video VALUES (2, 1, 'S01E01');",
        )
        .unwrap();
        drop(c);
        let v = library_videos(&db).unwrap();
        std::fs::remove_file(&db).unwrap();
        assert_eq!(v.len(), 3);
        assert_eq!((v[0].id.as_str(), v[0].kind, v[0].removable), ("00000000000000AB", Some(VideoKind::TvShow), true));
        assert_eq!(video_name(&v[0]), "Some Show S01E01 Pilot");
        assert_eq!(v[0].path.as_deref(), Some("/iTunes_Control/Music/F00/B.m4v"));
        assert_eq!((v[1].kind, v[1].removable), (Some(VideoKind::Movie), false));
        assert_eq!(v[2].kind, None);
    }

    #[test]
    fn finds_a_photos_thumbnail_and_turn() {
        let mut tiny = io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(8, 4, image::Rgb([200, 10, 10])).write_to(&mut tiny, image::ImageFormat::Jpeg).unwrap();
        let tiny = tiny.into_inner();
        let mut exif = b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0".to_vec();
        exif.extend(&tiny);
        let mut photo = vec![0xFF, 0xD8, 0xFF, 0xE1];
        photo.extend((exif.len() as u16 + 2).to_be_bytes());
        photo.extend(&exif);
        photo.extend([0xFF, 0xD8, 0xFF, 0xD9]);
        assert_eq!(orientation(&photo), 6);
        assert_eq!(inner_jpeg(&photo).unwrap(), &tiny[..]);
        let small = image::load_from_memory(&shrink(&tiny, 6).unwrap()).unwrap();
        assert!(small.height() > small.width());
        assert!(inner_jpeg(b"\x89PNG").is_none());
        assert_eq!(orientation(b"short"), 1);
    }

    #[test]
    fn names_are_safe() {
        assert_eq!(safe_name("../a/b:c"), "-a-b-c".trim_start_matches('.'));
        assert_eq!(safe_name(" "), "Untitled");
    }
}
