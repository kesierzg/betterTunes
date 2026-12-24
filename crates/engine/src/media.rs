//! `bt photos` and `bt memos`: photos and voice memos between a computer
//! and an iPhone, iPad or iPod touch (iOS 5 and later), over AFC.
//!
//! - Photos taken on the device (the Camera Roll, `DCIM`) are copied off
//!   as they are; later exports only copy what's new.
//! - Photos from a computer go into the Camera Roll, not into a synced,
//!   read-only album as iTunes puts them: the files are added to `DCIM`
//!   and the device's photo database (`PhotoData/Photos.sqlite`) is
//!   removed, so that after a restart the device rebuilds it from `DCIM`.
//!   That forgets what only the database knew (albums made on the device,
//!   edits); the files themselves stay.
//! - An album synced from a computer can be moved into the Camera Roll the
//!   same way; its synced copies are deleted only once the rebuilt Camera
//!   Roll has them.
//! - Voice memos (`Recordings`) are copied off named by date and label, and
//!   copied on with an entry in the Voice Memos database.
//! - iPhone OS 2–4 has no photo database: the Camera Roll is what's in
//!   `DCIM`, read by the Photos app when it opens. Photos put on go into
//!   the camera's folder with its counter (`DCIM/.MISC/Info.plist`) moved
//!   past them, with no restart.

use bettertunes_core::profile::{self, Settings};
use bettertunes_device::afc::{self, Afc};
use bettertunes_device::Device;
use clap::{Args, Subcommand};
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Seconds from 1970 to 2001, where Core Data counts from.
const APPLE_EPOCH: f64 = 978_307_200.0;
const PHOTO_DB: &str = "/PhotoData/Photos.sqlite";
/// iOS 4's own index of the Camera Roll, set aside together so the device
/// makes it again: the database, places, and the thumbnails it numbers.
const LEGACY_INDEX: [&str; 3] = [
    PHOTO_DB,
    "/PhotoData/PhotosAux.sqlite",
    "/PhotoData/Thumbnails",
];
const DCIM_COUNTER: &str = "/PhotoData/MISC/DCIM_APPLE.plist";
/// iPhone OS 2–4: `LastFileGroupNumber-<folder>`, the last file number used.
const LEGACY_DCIM_COUNTER: &str = "/DCIM/.MISC/Info.plist";
const RECORDINGS: &str = "/Recordings";

#[derive(Args)]
pub struct PhotosArgs {
    /// UDID (or its start) of the device; needed only when several are
    /// connected.
    #[arg(short, long, global = true)]
    device: Option<String>,
    #[command(subcommand)]
    command: PhotosCommand,
}

#[derive(Subcommand)]
enum PhotosCommand {
    /// Copy the Camera Roll (or a synced album) to a folder here. Files
    /// already there are skipped, so running it again copies only new ones.
    Export {
        dir: PathBuf,
        /// A synced album instead of the Camera Roll.
        #[arg(long)]
        album: Option<String>,
        /// Only these, by their path on the device ("DCIM/100APPLE/IMG_0001.JPG").
        #[arg(long, value_name = "PATH", conflicts_with = "album")]
        only: Vec<String>,
    },
    /// Put photos and videos from this computer into the Camera Roll. The
    /// device restarts and rebuilds its photo library (albums made on it
    /// and edits are forgotten).
    Import {
        paths: Vec<PathBuf>,
        #[arg(long)]
        yes: bool,
    },
    /// Move an album synced from a computer (by iTunes) into the Camera
    /// Roll. Its photos are first copied here as a backup; the synced
    /// copies are deleted once the rebuilt Camera Roll has them.
    MoveToCameraRoll {
        album: String,
        #[arg(long)]
        yes: bool,
    },
    /// iPhone OS 1.x (no camera, no Camera Roll): replace the synced
    /// photos with these, as iTunes does. Each folder becomes an album
    /// (its subfolders included); every photo is in the Photo Library.
    /// JPEG and PNG.
    Sync {
        paths: Vec<PathBuf>,
        /// Take all synced photos off instead.
        #[arg(long, conflicts_with = "paths")]
        clear: bool,
        #[arg(long)]
        yes: bool,
    },
    /// List the Camera Roll and the albums.
    List,
    /// Copy the device's new photos to a folder whenever it's connected,
    /// while `bt watch` runs. Without a folder, shows the one set.
    Auto {
        dir: Option<PathBuf>,
        /// Stop copying this device's photos automatically.
        #[arg(long, conflicts_with = "dir")]
        off: bool,
    },
}

#[derive(Args)]
pub struct MemosArgs {
    /// UDID (or its start) of the device; needed only when several are
    /// connected.
    #[arg(short, long, global = true)]
    device: Option<String>,
    #[command(subcommand)]
    command: MemosCommand,
}

#[derive(Subcommand)]
enum MemosCommand {
    /// List the voice memos.
    List,
    /// Copy the voice memos to a folder here, named by date and label.
    /// Ones already there are skipped.
    Export {
        dir: PathBuf,
        /// Only these, by the name `list` shows (or its start).
        names: Vec<String>,
    },
    /// Add audio files (.m4a) to Voice Memos, labelled with their file
    /// names and dated by their modification times. Close Voice Memos on
    /// the device first.
    Import {
        files: Vec<PathBuf>,
        /// The label to show, for a single file (otherwise the file name).
        #[arg(long)]
        label: Option<String>,
    },
    /// Delete voice memos, by the name `bt memos list` shows (or its start).
    /// Close Voice Memos on the device first.
    Delete {
        names: Vec<String>,
        #[arg(long)]
        yes: bool,
    },
}

fn fail(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn afc_of(device: &Device) -> Result<Afc, String> {
    Ok(Afc::new(device.start_service(afc::SERVICE).map_err(fail)?))
}

/// Copies a database (with its journal) off the device and hands `read`
/// the local copy. Without the database, `read` isn't called.
fn with_db<T>(
    afc: &mut Afc,
    path: &str,
    read: impl FnOnce(&Path) -> Result<T, String>,
) -> Result<Option<T>, String> {
    if afc.file_info(path).map_err(fail)?.is_none() {
        return Ok(None);
    }
    let dir = std::env::temp_dir().join(format!(
        "bettertunes-media-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    std::fs::create_dir_all(&dir).map_err(fail)?;
    let name = path.rsplit('/').next().unwrap_or("db");
    let result = (|| {
        for suffix in ["", "-wal", "-shm"] {
            let p = format!("{path}{suffix}");
            if afc.file_info(&p).map_err(fail)?.is_some() {
                let data = afc.read_file(&p).map_err(fail)?;
                std::fs::write(dir.join(format!("{name}{suffix}")), data).map_err(fail)?;
            }
        }
        read(&dir.join(name))
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result.map(Some)
}

/// A photo or video in the device's photo library.
#[derive(Debug, Clone)]
struct Asset {
    /// Relative to the media root: "DCIM/100APPLE/IMG_0001.JPG".
    path: String,
}

#[derive(Debug, Default)]
struct Library {
    camera_roll: Vec<Asset>,
    /// Albums by title, with their photos; synced ones flagged.
    albums: Vec<(String, bool, Vec<Asset>)>,
}

/// Reads the photo database. Albums are linked to photos through a
/// many-to-many table whose name depends on the model version
/// (`Z_8ASSETS` on iOS 6), so it's looked up.
fn read_photos(db: &Path) -> Result<Library, String> {
    let conn = rusqlite::Connection::open(db).map_err(fail)?;
    let asset = |dir: String, file: String| Asset {
        path: format!("{dir}/{file}"),
    };
    let mut lib = Library::default();
    let mut q = conn
        .prepare(
            "SELECT ZDIRECTORY, ZFILENAME FROM ZGENERICASSET
             WHERE ZDIRECTORY LIKE 'DCIM/%' ORDER BY ZDATECREATED",
        )
        .map_err(fail)?;
    lib.camera_roll = q
        .query_map([], |r| Ok(asset(r.get(0)?, r.get(1)?)))
        .map_err(fail)?
        .collect::<rusqlite::Result<_>>()
        .map_err(fail)?;
    // The link table: Z_<n>ASSETS with columns Z_<n>ALBUMS and Z_<m>ASSETS.
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE 'Z\\_%ASSETS' ESCAPE '\\'")
        .map_err(fail)?
        .query_map([], |r| r.get(0))
        .map_err(fail)?
        .collect::<rusqlite::Result<_>>()
        .map_err(fail)?;
    let mut link = None;
    for t in tables {
        let cols: Vec<String> = conn
            .prepare(&format!("PRAGMA table_info({t})"))
            .map_err(fail)?
            .query_map([], |r| r.get(1))
            .map_err(fail)?
            .collect::<rusqlite::Result<_>>()
            .map_err(fail)?;
        let albums = cols.iter().find(|c| c.ends_with("ALBUMS"));
        let assets = cols
            .iter()
            .find(|c| c.ends_with("ASSETS") && !c.starts_with("Z_FOK"));
        if let (Some(a), Some(b)) = (albums, assets) {
            link = Some((t.clone(), a.clone(), b.clone()));
        }
    }
    let mut q = conn
        .prepare("SELECT Z_PK, ZTITLE, ZKIND FROM ZGENERICALBUM WHERE ZTITLE IS NOT NULL")
        .map_err(fail)?;
    let albums: Vec<(i64, String, i64)> = q
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .map_err(fail)?
        .collect::<rusqlite::Result<_>>()
        .map_err(fail)?;
    for (pk, title, kind) in albums {
        // 2: made on the device; 1550: synced from a computer.
        if kind != 2 && kind != 1550 && kind != 1551 {
            continue;
        }
        let mut photos = Vec::new();
        if let Some((t, a, b)) = &link {
            let mut q = conn
                .prepare(&format!(
                    "SELECT g.ZDIRECTORY, g.ZFILENAME FROM {t} l JOIN ZGENERICASSET g ON g.Z_PK = l.{b}
                     WHERE l.{a} = ?1"
                ))
                .map_err(fail)?;
            photos = q
                .query_map([pk], |r| Ok(asset(r.get(0)?, r.get(1)?)))
                .map_err(fail)?
                .collect::<rusqlite::Result<_>>()
                .map_err(fail)?;
        }
        lib.albums.push((title, kind != 2, photos));
    }
    Ok(lib)
}

fn photo_library(afc: &mut Afc) -> Result<Library, String> {
    Ok(with_db(afc, PHOTO_DB, read_photos)?.unwrap_or_default())
}

/// iPhone OS 2–4, where the Camera Roll is `DCIM` itself. Decided by the
/// firmware, not by the database being missing: on iOS 5 and later it's
/// missing on purpose while the device rebuilds it.
fn legacy_photos(device: &Device) -> bool {
    (1..5).contains(&crate::apps::ios_major(device))
}

/// How many photos and videos iOS 4 shows: those its database lists. None
/// before iOS 4, which has no database and shows what's in `DCIM`.
fn legacy_shown(afc: &mut Afc) -> Result<Option<usize>, String> {
    with_db(afc, PHOTO_DB, |db| {
        rusqlite::Connection::open(db)
            .and_then(|c| c.query_row("SELECT COUNT(*) FROM Photo", [], |r| r.get::<_, i64>(0)))
            .map(|n| n as usize)
            .map_err(fail)
    })
}

/// The device's photo library: its database, or on iPhone OS 2–4 the
/// files in `DCIM` (with no albums).
fn library_of(device: &Device, afc: &mut Afc) -> Result<Library, String> {
    if legacy_photos(device) {
        let camera_roll = dcim_files(afc)?
            .into_iter()
            .map(|path| Asset { path })
            .collect();
        return Ok(Library {
            camera_roll,
            albums: Vec::new(),
        });
    }
    photo_library(afc)
}

/// Copies `files` (relative to the media root) into `dir`, keeping their
/// folders under `strip`. Returns how many were copied and skipped.
fn download(
    afc: &mut Afc,
    files: &[String],
    strip: &str,
    dir: &Path,
    out: &mut impl Write,
) -> Result<(usize, usize), String> {
    let (mut copied, mut skipped) = (0, 0);
    for (i, f) in files.iter().enumerate() {
        // With no prefix to strip, files go in flat.
        let rel = if strip.is_empty() {
            f.rsplit('/').next().unwrap_or(f)
        } else {
            f.strip_prefix(strip).unwrap_or(f).trim_start_matches('/')
        };
        let dest = dir.join(rel);
        let info = afc.file_info(&format!("/{f}")).map_err(fail)?;
        let Some(info) = info else { continue };
        let size: u64 = info
            .get("st_size")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        if std::fs::metadata(&dest).is_ok_and(|m| m.len() == size) {
            skipped += 1;
            continue;
        }
        write!(out, "\r  {} of {}: {rel}        ", i + 1, files.len()).map_err(fail)?;
        out.flush().map_err(fail)?;
        let data = afc.read_file(&format!("/{f}")).map_err(fail)?;
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(fail)?;
        }
        let tmp = dest.with_extension("part");
        std::fs::write(&tmp, &data).map_err(fail)?;
        if let Some(ns) = info.get("st_mtime").and_then(|s| s.parse::<u64>().ok()) {
            let when = UNIX_EPOCH + Duration::from_nanos(ns);
            if let Ok(file) = std::fs::File::options().write(true).open(&tmp) {
                let _ = file.set_modified(when);
            }
        }
        std::fs::rename(&tmp, &dest).map_err(fail)?;
        copied += 1;
    }
    if copied > 0 {
        writeln!(out).map_err(fail)?;
    }
    Ok((copied, skipped))
}

pub fn photos(args: PhotosArgs, out: &mut impl Write) -> io::Result<ExitCode> {
    let Some(device) = crate::device::pick(args.device.as_deref()) else {
        return Ok(ExitCode::FAILURE);
    };
    let result = match args.command {
        PhotosCommand::List => list_photos(&device, out),
        PhotosCommand::Sync { paths, clear, yes } => {
            if crate::photodb::applies(&device) {
                crate::photodb::sync(&device, &paths, clear, yes, out)
            } else {
                Err("`bt photos sync` is for iPhone OS 1.x; on later versions, \
                     `bt photos import` puts photos into the Camera Roll"
                    .into())
            }
        }
        PhotosCommand::Export { dir, only, .. } if !only.is_empty() => export_some(&device, &dir, &only, out),
        PhotosCommand::Export { dir, album, .. } => export_photos(&device, &dir, album.as_deref(), out),
        PhotosCommand::Import { paths, yes } => import_photos(&device, &paths, yes, out),
        PhotosCommand::MoveToCameraRoll { album, yes } => move_album(&device, &album, yes, out),
        PhotosCommand::Auto { dir, off } => auto_photos(&device, dir, off, out),
    };
    match result {
        Ok(()) => Ok(ExitCode::SUCCESS),
        Err(e) => {
            crate::note!("bt: {e}");
            Ok(ExitCode::FAILURE)
        }
    }
}

fn auto_photos(
    device: &Device,
    dir: Option<PathBuf>,
    off: bool,
    out: &mut impl Write,
) -> Result<(), String> {
    let mut settings = Settings::load().map_err(fail)?;
    if off {
        settings.photo_folders.remove(&device.udid);
        settings.save().map_err(fail)?;
        writeln!(
            out,
            "New photos from this device are no longer copied automatically."
        )
        .map_err(fail)?;
        return Ok(());
    }
    let Some(dir) = dir else {
        match settings.photo_folders.get(&device.udid) {
            Some(d) => writeln!(
                out,
                "New photos are copied to {} while `bt watch` runs.",
                d.display()
            ),
            None => writeln!(
                out,
                "Photos aren't copied automatically (`bt photos auto FOLDER` sets it up)."
            ),
        }
        .map_err(fail)?;
        return Ok(());
    };
    let dir = std::path::absolute(&dir).map_err(fail)?;
    std::fs::create_dir_all(&dir).map_err(fail)?;
    settings
        .photo_folders
        .insert(device.udid.clone(), dir.clone());
    settings.save().map_err(fail)?;
    writeln!(
        out,
        "New photos will be copied to {} whenever the device is connected while `bt watch` runs \
         (`bt watch --install` starts it at login).",
        dir.display()
    )
    .map_err(fail)?;
    Ok(())
}

fn list_photos(device: &Device, out: &mut impl Write) -> Result<(), String> {
    let mut afc = afc_of(device)?;
    if crate::photodb::applies(device) {
        let albums = crate::photodb::albums(&mut afc)?;
        if albums.is_empty() {
            writeln!(out, "No synced photos (`bt photos sync FOLDER` puts some on).").map_err(fail)?;
        }
        for (title, count) in albums {
            writeln!(out, "{title} (synced album): {count}").map_err(fail)?;
        }
        return Ok(());
    }
    let lib = library_of(device, &mut afc)?;
    writeln!(
        out,
        "Camera Roll: {} photos and videos",
        lib.camera_roll.len()
    )
    .map_err(fail)?;
    for (title, synced, photos) in &lib.albums {
        let kind = if *synced { "synced album" } else { "album" };
        writeln!(out, "{title} ({kind}): {}", photos.len()).map_err(fail)?;
    }
    Ok(())
}

/// Every file under `DCIM`, as the Camera Roll holds them.
fn dcim_files(afc: &mut Afc) -> Result<Vec<String>, String> {
    let mut files: Vec<String> = afc
        .walk("/DCIM")
        .map_err(fail)?
        .into_iter()
        .filter(|e| e.size.is_some())
        .map(|e| e.path.trim_start_matches('/').to_owned())
        .filter(|p| !p.contains("/.") && p.split('/').nth(1).is_some_and(|d| d.ends_with("APPLE")))
        .collect();
    files.sort();
    Ok(files)
}

/// Copies the chosen Camera Roll photos, straight into `dir`.
fn export_some(device: &Device, dir: &Path, only: &[String], out: &mut impl Write) -> Result<(), String> {
    let mut afc = afc_of(device)?;
    let all = dcim_files(&mut afc)?;
    if let Some(no) = only.iter().find(|p| !all.contains(p)) {
        return Err(format!("no {no} in the Camera Roll"));
    }
    let files: Vec<(String, String)> = only
        .iter()
        .map(|p| (format!("/{p}"), p.rsplit('/').next().unwrap_or(p).to_owned()))
        .collect();
    let (copied, there) = crate::ondevice::copy_off(&mut afc, &files, dir)?;
    writeln!(out, "Copied {copied} files to {} ({there} were there already).", dir.display()).map_err(fail)
}

/// An album: its name, whether a computer put it there, how many photos.
pub type Album = (String, bool, usize);

/// The Camera Roll's files, the newest first, and the albums.
pub fn photo_items(device: &Device) -> Result<(Vec<crate::ondevice::Item>, Vec<Album>), String> {
    let mut afc = afc_of(device)?;
    if crate::photodb::applies(device) {
        let albums = crate::photodb::albums(&mut afc)?;
        return Ok((Vec::new(), albums.into_iter().map(|(t, n)| (t, true, n)).collect()));
    }
    let sizes: HashMap<String, u64> = afc
        .walk("/DCIM")
        .map_err(fail)?
        .into_iter()
        .filter_map(|e| Some((e.path.trim_start_matches('/').to_owned(), e.size?)))
        .collect();
    let lib = library_of(device, &mut afc)?;
    let mut items: Vec<_> = lib
        .camera_roll
        .iter()
        .map(|a| crate::ondevice::Item {
            id: a.path.clone(),
            name: a.path.rsplit('/').next().unwrap_or(&a.path).to_owned(),
            path: Some(a.path.clone()),
            size: sizes.get(&a.path).copied(),
            ..Default::default()
        })
        .collect();
    items.reverse();
    Ok((items, lib.albums.into_iter().map(|(t, synced, p)| (t, synced, p.len())).collect()))
}

/// The voice memos; an item's ID is its file name on the device.
pub fn memo_items(device: &Device) -> Result<Vec<crate::ondevice::Item>, String> {
    let mut afc = afc_of(device)?;
    let memos = load_memos(&mut afc)?.0;
    Ok(memos
        .iter()
        .rev()
        .map(|m| {
            let path = format!("{RECORDINGS}/{}", m.file);
            crate::ondevice::Item {
                id: m.file.clone(),
                name: m.label.clone().unwrap_or_else(|| "Voice memo".into()),
                size: crate::ondevice::file_size(&mut afc, &path),
                path: Some(path),
                seconds: (m.duration > 0.0).then_some(m.duration),
                date: (m.date > 0.0).then_some(m.date),
                removable: true,
                ..Default::default()
            }
        })
        .collect())
}

pub fn export_photos(
    device: &Device,
    dir: &Path,
    album: Option<&str>,
    out: &mut impl Write,
) -> Result<(), String> {
    if crate::photodb::applies(device) {
        return crate::photodb::export(device, dir, album, out);
    }
    let mut afc = afc_of(device)?;
    let (files, strip) = match album {
        None => (dcim_files(&mut afc)?, "DCIM"),
        Some(name) => {
            let lib = library_of(device, &mut afc)?;
            let (_, _, photos) = lib
                .albums
                .iter()
                .find(|(t, _, _)| t == name)
                .ok_or_else(|| format!("no album named {name:?} (see `bt photos list`)"))?;
            (photos.iter().map(|a| a.path.clone()).collect(), "")
        }
    };
    let dir = match album {
        Some(name) => dir.join(name),
        None => dir.to_path_buf(),
    };
    let (copied, skipped) = download(&mut afc, &files, strip, &dir, out)?;
    writeln!(
        out,
        "Copied {copied} files to {} ({skipped} were there already).",
        dir.display()
    )
    .map_err(fail)?;
    Ok(())
}

/// Photo and video files at `paths` (files, or folders searched).
fn local_media(paths: &[PathBuf]) -> Vec<PathBuf> {
    fn collect(p: &Path, out: &mut Vec<PathBuf>) {
        if p.is_dir() {
            if let Ok(entries) = std::fs::read_dir(p) {
                let mut entries: Vec<_> = entries.flatten().map(|e| e.path()).collect();
                entries.sort();
                for e in entries {
                    if !e
                        .file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with('.'))
                    {
                        collect(&e, out);
                    }
                }
            }
        } else if p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
            ["jpg", "jpeg", "png", "mov", "mp4", "m4v", "heic"]
                .contains(&e.to_ascii_lowercase().as_str())
        }) {
            out.push(p.to_path_buf());
        }
    }
    let mut out = Vec::new();
    for p in paths {
        collect(p, &mut out);
    }
    out
}

/// Puts `files` into a new Camera Roll folder with names the camera would
/// give them, moving the camera's counter past them. Returns their paths.
fn add_to_dcim(
    afc: &mut Afc,
    files: &[(String, Vec<u8>)],
    out: &mut impl Write,
) -> Result<Vec<String>, String> {
    let mut counter: plist::Dictionary = match afc.file_info(DCIM_COUNTER).map_err(fail)? {
        Some(_) => plist::from_bytes(&afc.read_file(DCIM_COUNTER).map_err(fail)?).map_err(fail)?,
        None => plist::Dictionary::new(),
    };
    let number = |d: &plist::Dictionary, k: &str| {
        d.get(k)
            .and_then(plist::Value::as_unsigned_integer)
            .unwrap_or(0)
    };
    // The highest folder and file number in use, from the files too.
    let existing = dcim_files(afc)?;
    let mut folder = number(&counter, "DCIMLastDirectoryNumber").max(100);
    let mut last = number(&counter, "DCIMLastFileNumber");
    for f in &existing {
        let parts: Vec<&str> = f.split('/').collect();
        if let Some(n) = parts.get(1).and_then(|d| d.get(..3)?.parse::<u64>().ok()) {
            folder = folder.max(n);
        }
        if let Some(n) = parts
            .last()
            .and_then(|n| n.strip_prefix("IMG_")?.get(..4)?.parse::<u64>().ok())
        {
            last = last.max(n);
        }
    }
    let used: HashSet<&str> = existing.iter().map(String::as_str).collect();
    folder += 1;
    let dir = format!("DCIM/{folder}APPLE");
    if afc.file_info(&format!("/{dir}")).map_err(fail)?.is_none() {
        afc.make_dir(&format!("/{dir}")).map_err(fail)?;
    }
    let placed = write_numbered(afc, &dir, &mut last, &used, files, out)?;
    counter.insert("DCIMLastDirectoryNumber".into(), folder.into());
    counter.insert("DCIMLastFileNumber".into(), last.into());
    let mut bytes = Vec::new();
    plist::to_writer_xml(&mut bytes, &counter).map_err(fail)?;
    if afc.file_info("/PhotoData/MISC").map_err(fail)?.is_none() {
        afc.make_dir("/PhotoData/MISC").map_err(fail)?;
    }
    afc.write_file(DCIM_COUNTER, &bytes[..]).map_err(fail)?;
    Ok(placed)
}

/// Writes `files` into `dir` ("DCIM/100APPLE") as IMG_<n> after `last`,
/// skipping names in `used`; `last` ends at the last number given out.
fn write_numbered(
    afc: &mut Afc,
    dir: &str,
    last: &mut u64,
    used: &HashSet<&str>,
    files: &[(String, Vec<u8>)],
    out: &mut impl Write,
) -> Result<Vec<String>, String> {
    let mut placed = Vec::new();
    for (i, (ext, data)) in files.iter().enumerate() {
        let path = loop {
            *last += 1;
            if *last > 9999 {
                return Err("the camera's file numbers ran out (over 9999)".into());
            }
            let path = format!("{dir}/IMG_{:04}.{}", *last, ext.to_ascii_uppercase());
            if !used.contains(path.as_str()) {
                break path;
            }
        };
        write!(out, "\r  Adding {} of {}        ", i + 1, files.len()).map_err(fail)?;
        out.flush().map_err(fail)?;
        let written = afc
            .write_file(&format!("/{path}"), &data[..])
            .map_err(fail)?;
        if written != data.len() as u64 {
            return Err(format!(
                "copied {written} of {} bytes of {path}",
                data.len()
            ));
        }
        placed.push(path);
    }
    writeln!(out).map_err(fail)?;
    Ok(placed)
}

/// iPhone OS 2–4: puts `files` into the camera's newest folder after its
/// last file, and moves its counter (`LastFileGroupNumber-<folder>`) past
/// them, so new pictures don't take their names. Returns their paths.
fn add_to_dcim_legacy(
    afc: &mut Afc,
    files: &[(String, Vec<u8>)],
    out: &mut impl Write,
) -> Result<Vec<String>, String> {
    let mut counter: plist::Dictionary = match afc.file_info(LEGACY_DCIM_COUNTER).map_err(fail)? {
        Some(_) => {
            plist::from_bytes(&afc.read_file(LEGACY_DCIM_COUNTER).map_err(fail)?).map_err(fail)?
        }
        None => plist::Dictionary::new(),
    };
    let existing = dcim_files(afc)?;
    let folder_of = |f: &str| f.split('/').nth(1)?.get(..3)?.parse::<u64>().ok();
    let folder = existing
        .iter()
        .filter_map(|f| folder_of(f))
        .max()
        .unwrap_or(100);
    let key = format!("LastFileGroupNumber-{folder}");
    let mut last = counter
        .get(&key)
        .and_then(plist::Value::as_unsigned_integer)
        .unwrap_or(0);
    for f in existing.iter().filter(|f| folder_of(f) == Some(folder)) {
        if let Some(n) = f
            .rsplit('/')
            .next()
            .and_then(|n| n.strip_prefix("IMG_")?.get(..4)?.parse::<u64>().ok())
        {
            last = last.max(n);
        }
    }
    let used: HashSet<&str> = existing.iter().map(String::as_str).collect();
    let dir = format!("DCIM/{folder}APPLE");
    for d in ["/DCIM", &format!("/{dir}"), "/DCIM/.MISC"] {
        if afc.file_info(d).map_err(fail)?.is_none() {
            afc.make_dir(d).map_err(fail)?;
        }
    }
    let placed = write_numbered(afc, &dir, &mut last, &used, files, out)?;
    counter.insert(key, last.into());
    let mut bytes = Vec::new();
    plist::to_writer_xml(&mut bytes, &counter).map_err(fail)?;
    afc.write_file(LEGACY_DCIM_COUNTER, &bytes[..])
        .map_err(fail)?;
    Ok(placed)
}

/// Removes the photo database and restarts the device, then waits for the
/// rebuilt library to list at least `expect` Camera Roll items.
fn rebuild(device: &Device, expect: usize, out: &mut impl Write) -> Result<Library, String> {
    let udid = device.udid.clone();
    let legacy = legacy_photos(device);
    let aside = |p: &str| format!("{p}.bt-old");
    if legacy {
        let mut afc = afc_of(device)?;
        for p in LEGACY_INDEX {
            if afc.file_info(p).map_err(fail)?.is_some() {
                // One left by an earlier try goes first (AFC fails on a
                // path that isn't there).
                if afc.file_info(&aside(p)).map_err(fail)?.is_some() {
                    afc.remove_all(&aside(p)).map_err(fail)?;
                }
                afc.rename(p, &aside(p)).map_err(fail)?;
            }
        }
    } else {
        let mut afc = afc_of(device)?;
        for suffix in ["-wal", "-shm", ""] {
            let p = format!("{PHOTO_DB}{suffix}");
            if afc.file_info(&p).map_err(fail)?.is_some() {
                afc.remove(&p).map_err(fail)?;
            }
        }
    }
    writeln!(
        out,
        "Restarting the device so it rebuilds its photo library..."
    )
    .map_err(fail)?;
    device.restart().map_err(fail)?;
    // Wait for it to go and come back.
    std::thread::sleep(Duration::from_secs(20));
    let start = Instant::now();
    let device = loop {
        if let Some(d) = bettertunes_device::find_devices(|_| {})
            .into_iter()
            .find(|d| d.udid == udid && d.session().is_ok())
        {
            break d;
        }
        if start.elapsed() > Duration::from_secs(300) {
            return Err(
                "the device didn't come back after restarting; once it has, open Photos on it"
                    .into(),
            );
        }
        std::thread::sleep(Duration::from_secs(5));
    };
    writeln!(
        out,
        "The device is back. Unlock it and open the Photos app; waiting for the Camera Roll..."
    )
    .map_err(fail)?;
    let start = Instant::now();
    let mut last = usize::MAX;
    loop {
        let found = afc_of(&device).and_then(|mut afc| {
            let lib = library_of(&device, &mut afc)?;
            let n = if legacy {
                legacy_shown(&mut afc)?.unwrap_or(0)
            } else {
                lib.camera_roll.len()
            };
            Ok((lib, n))
        });
        if let Ok((lib, n)) = found {
            if n != last {
                writeln!(out, "  Camera Roll: {n} of {expect}").map_err(fail)?;
                last = n;
            }
            if n >= expect {
                if legacy {
                    let mut afc = afc_of(&device)?;
                    for p in LEGACY_INDEX {
                        let _ = afc.remove_all(&aside(p));
                    }
                }
                return Ok(lib);
            }
        }
        if start.elapsed() > Duration::from_secs(600) {
            if legacy {
                // Without a new index, the old one goes back.
                let mut afc = afc_of(&device)?;
                if afc.file_info(PHOTO_DB).map_err(fail)?.is_none() {
                    for p in LEGACY_INDEX {
                        let _ = afc.rename(&aside(p), p);
                    }
                }
            }
            return Err(format!(
                "the Camera Roll has {last} items, not the {expect} expected; nothing else was changed"
            ));
        }
        std::thread::sleep(Duration::from_secs(5));
    }
}

fn confirm(prompt: &str, yes: bool) -> Result<bool, String> {
    if yes {
        return Ok(true);
    }
    crate::host::get()
        .confirm(prompt, false)
        .map_err(fail)?
        .ok_or_else(|| format!("{prompt} (pass --yes to go ahead without a terminal)"))
}

/// The files the device's DCIM doesn't have yet, by their contents (names
/// change when they're added).
fn not_in_dcim(afc: &mut Afc, files: Vec<PathBuf>) -> Result<Vec<PathBuf>, String> {
    let mut by_size: HashMap<u64, Vec<String>> = HashMap::new();
    if afc.file_info("/DCIM").map_err(fail)?.is_some() {
        for e in afc.walk_lenient("/DCIM").map_err(fail)?.0 {
            if let Some(size) = e.size {
                by_size.entry(size).or_default().push(e.path);
            }
        }
    }
    let mut new = Vec::new();
    for f in files {
        let size = std::fs::metadata(&f).map_err(fail)?.len();
        let mut there = false;
        if let Some(paths) = by_size.get(&size) {
            let here = std::fs::read(&f).map_err(fail)?;
            for p in paths {
                if afc.read_file(p).map_err(fail)? == here {
                    there = true;
                    break;
                }
            }
        }
        if !there {
            new.push(f);
        }
    }
    Ok(new)
}

pub fn import_photos(
    device: &Device,
    paths: &[PathBuf],
    yes: bool,
    out: &mut impl Write,
) -> Result<(), String> {
    let files = local_media(paths);
    if files.is_empty() {
        return Err("no photos or videos found there".into());
    }
    let legacy = legacy_photos(device);
    let heic = files.iter().find(|f| {
        f.extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("heic"))
    });
    if let (true, Some(f)) = (legacy, heic) {
        return Err(format!(
            "{} is HEIC, which iPhone OS before 5 can't show; convert it to JPEG first",
            f.display()
        ));
    }
    let mut afc = afc_of(device)?;
    let given = files.len();
    let files = not_in_dcim(&mut afc, files)?;
    if files.len() < given {
        writeln!(
            out,
            "{} of {given} are in the Camera Roll already and are left out.",
            given - files.len()
        )
        .map_err(fail)?;
    }
    let before = library_of(device, &mut afc)?.camera_roll.len();
    let shown = if legacy {
        legacy_shown(&mut afc)?
    } else {
        None
    };
    // Files put into DCIM by other means aren't shown until it's rebuilt.
    let unseen = shown.map_or(0, |n| before.saturating_sub(n));
    if files.is_empty() && unseen == 0 {
        return Ok(());
    }
    let prompt = if files.is_empty() {
        format!(
            "Photos doesn't show {unseen} of the files in the Camera Roll's folder. Restart the \
             device so it rebuilds its photo library?"
        )
    } else if legacy && shown.is_none() {
        format!("Add {} files to the Camera Roll?", files.len())
    } else {
        format!(
            "Add {} files to the Camera Roll? The device restarts and rebuilds its photo library \
             (albums made on it and photo edits are forgotten)",
            files.len()
        )
    };
    if !confirm(&prompt, yes)? {
        return Ok(());
    }
    let data: Vec<(String, Vec<u8>)> = files
        .iter()
        .map(|f| {
            let ext = f.extension().and_then(|e| e.to_str()).unwrap_or("JPG");
            let ext = if ext.eq_ignore_ascii_case("jpeg") {
                "JPG"
            } else {
                ext
            };
            std::fs::read(f).map(|d| (ext.to_owned(), d)).map_err(fail)
        })
        .collect::<Result<_, _>>()?;
    let placed = if data.is_empty() {
        Vec::new()
    } else if legacy {
        add_to_dcim_legacy(&mut afc, &data, out)?
    } else {
        add_to_dcim(&mut afc, &data, out)?
    };
    if legacy && shown.is_none() {
        writeln!(
            out,
            "Done: the Camera Roll has {} photos and videos ({} added); they show when Photos next opens.",
            before + placed.len(),
            placed.len()
        )
        .map_err(fail)?;
        return Ok(());
    }
    drop(afc);
    let lib = rebuild(device, before + placed.len(), out)?;
    writeln!(
        out,
        "Done: the Camera Roll has {} photos and videos ({} added).",
        lib.camera_roll.len(),
        placed.len()
    )
    .map_err(fail)?;
    Ok(())
}

fn move_album(device: &Device, album: &str, yes: bool, out: &mut impl Write) -> Result<(), String> {
    if legacy_photos(device) {
        return Err(
            "moving a synced album isn't supported on iPhone OS before 5 (iTunes puts only \
             thumbnails of it on the device)"
                .into(),
        );
    }
    let mut afc = afc_of(device)?;
    let lib = photo_library(&mut afc)?;
    let (_, synced, photos) = lib
        .albums
        .iter()
        .find(|(t, _, _)| t == album)
        .ok_or_else(|| format!("no album named {album:?} (see `bt photos list`)"))?;
    if !synced {
        return Err(format!(
            "{album:?} was made on the device; only synced albums can be moved"
        ));
    }
    let files: Vec<String> = photos.iter().map(|a| a.path.clone()).collect();
    let before = lib.camera_roll.len();
    if !confirm(
        &format!(
            "Move {} photos from {album:?} into the Camera Roll ({before} now)? They're copied to \
             this computer first; the device restarts and rebuilds its photo library",
            files.len()
        ),
        yes,
    )? {
        return Ok(());
    }
    // 1. A copy here, which is also what goes back on.
    let backup = profile::data_dir()
        .map_err(fail)?
        .join("backups")
        .join(format!("{}-photos", device.udid))
        .join(album);
    writeln!(out, "Copying the album to {}...", backup.display()).map_err(fail)?;
    download(&mut afc, &files, "", &backup, out)?;
    // In the album's order, which follows the dates.
    let data: Vec<(String, Vec<u8>)> = files
        .iter()
        .map(|f| {
            let local = backup.join(f.rsplit('/').next().unwrap_or(f));
            let ext = f.rsplit('.').next().unwrap_or("JPG").to_owned();
            std::fs::read(&local).map(|d| (ext, d)).map_err(fail)
        })
        .collect::<Result<_, _>>()?;
    // 2. Into the Camera Roll.
    let placed = add_to_dcim(&mut afc, &data, out)?;
    if placed.len() != files.len() {
        return Err(format!(
            "only {} of {} were added",
            placed.len(),
            files.len()
        ));
    }
    drop(afc);
    // 3. Rebuilt, and checked.
    let lib = rebuild(device, before + placed.len(), out)?;
    writeln!(out, "The Camera Roll has {} items.", lib.camera_roll.len()).map_err(fail)?;
    // 4. The synced copies and what describes them go; one more rebuild so
    //    the album isn't listed any more.
    let device = bettertunes_device::find_devices(|_| {})
        .into_iter()
        .find(|d| d.udid == device.udid)
        .ok_or("the device went away")?;
    let mut afc = afc_of(&device)?;
    writeln!(out, "Deleting the synced copies...").map_err(fail)?;
    for f in &files {
        let _ = afc.remove(&format!("/{f}"));
    }
    remove_photo_sync(&mut afc)?;
    drop(afc);
    let lib = rebuild(&device, before + placed.len(), out)?;
    writeln!(
        out,
        "Done: {} photos moved; the Camera Roll has {}. A copy stays in {}.",
        placed.len(),
        lib.camera_roll.len(),
        backup.display()
    )
    .map_err(fail)?;
    Ok(())
}

/// Removes what iTunes' photo sync left: its catalogue and the synced
/// photos' folders, so no synced album is rebuilt.
fn remove_photo_sync(afc: &mut Afc) -> Result<(), String> {
    for dir in ["/Photos/Sync", "/PhotoData/Sync"] {
        if afc.file_info(dir).map_err(fail)?.is_none() {
            continue;
        }
        let mut entries = afc.walk(dir).map_err(fail)?;
        // Files first, then folders deepest first.
        entries.sort_by_key(|e| (e.size.is_none(), std::cmp::Reverse(e.path.len())));
        for e in entries {
            if e.path != dir {
                let _ = afc.remove(&e.path);
            }
        }
    }
    Ok(())
}

// ---- Voice memos ----

#[derive(Debug, Clone, PartialEq)]
struct Memo {
    /// File name in `Recordings`.
    file: String,
    /// Unix time.
    date: f64,
    duration: f64,
    label: Option<String>,
}

fn read_memos(db: &Path) -> Result<Vec<Memo>, String> {
    let conn = rusqlite::Connection::open(db).map_err(fail)?;
    let mut q = conn
        .prepare("SELECT ZPATH, ZDATE, ZDURATION, ZCUSTOMLABEL FROM ZRECORDING ORDER BY ZDATE")
        .map_err(fail)?;
    let memos = q
        .query_map([], |r| {
            let path: String = r.get(0)?;
            Ok(Memo {
                file: path.rsplit('/').next().unwrap_or_default().to_owned(),
                date: r.get::<_, Option<f64>>(1)?.unwrap_or(0.0) + APPLE_EPOCH,
                duration: r.get::<_, Option<f64>>(2)?.unwrap_or(0.0),
                label: r
                    .get::<_, Option<String>>(3)?
                    .filter(|l| !l.trim().is_empty()),
            })
        })
        .map_err(fail)?
        .collect::<rusqlite::Result<_>>()
        .map_err(fail)?;
    Ok(memos)
}

/// Local time parts of a Unix time: year, month, day, hour, minute, second.
pub fn local_parts(unix: f64) -> (i32, u32, u32, u32, u32, u32) {
    let t = unix as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are valid for the call.
    unsafe { libc::localtime_r(&t, &mut tm) };
    (
        tm.tm_year + 1900,
        (tm.tm_mon + 1) as u32,
        tm.tm_mday as u32,
        tm.tm_hour as u32,
        tm.tm_min as u32,
        tm.tm_sec as u32,
    )
}

/// "2024-05-01 18.30.00 Label.m4a": sorts by date, and safe in file names.
fn memo_name(m: &Memo) -> String {
    let (y, mo, d, h, mi, s) = local_parts(m.date);
    let ext = m.file.rsplit('.').next().unwrap_or("m4a");
    let label = m
        .label
        .as_deref()
        .map(|l| format!(" {}", l.replace(['/', ':'], "-")))
        .unwrap_or_default();
    format!("{y:04}-{mo:02}-{d:02} {h:02}.{mi:02}.{s:02}{label}.{ext}")
}

/// A voice memo as the full-screen view lists it.
pub struct MemoRow {
    pub name: String,
    pub length: String,
}

/// The device's voice memos, for listing.
pub fn list_memos(device: &Device) -> Result<Vec<MemoRow>, String> {
    let mut afc = afc_of(device)?;
    Ok(load_memos(&mut afc)?
        .0
        .iter()
        .map(|m| MemoRow {
            name: memo_name(m).trim_end_matches(".m4a").to_owned(),
            length: if m.duration > 0.0 {
                format!("{}:{:02}", m.duration as u64 / 60, m.duration as u64 % 60)
            } else {
                String::new()
            },
        })
        .collect())
}

/// Copies every voice memo into `dir`; returns how many were copied and
/// how many were there already.
pub fn export_all_memos(device: &Device, dir: &Path) -> Result<(usize, usize), String> {
    let mut afc = afc_of(device)?;
    let (memos, _) = load_memos(&mut afc)?;
    export_memos(&mut afc, &memos, dir)
}

/// The memos Voice Memos lists, plus recordings it lost track of (left
/// from before the device was erased, say; their names hold dates), by
/// date. Also returns how many were unlisted.
fn load_memos(afc: &mut Afc) -> Result<(Vec<Memo>, usize), String> {
    let db = format!("{RECORDINGS}/Recordings.db");
    let mut memos = with_db(afc, &db, read_memos)?.unwrap_or_default();
    let listed: HashSet<String> = memos.iter().map(|m| m.file.clone()).collect();
    let orphans: Vec<Memo> = afc
        .read_dir(RECORDINGS)
        .unwrap_or_default()
        .into_iter()
        .filter(|f| {
            let lower = f.to_ascii_lowercase();
            (lower.ends_with(".m4a") || lower.ends_with(".caf")) && !listed.contains(f)
        })
        .map(|f| Memo {
            date: date_from_name(&f).unwrap_or(0.0),
            duration: 0.0,
            label: None,
            file: f,
        })
        .collect();
    let unlisted = orphans.len();
    memos.extend(orphans);
    memos.sort_by(|a, b| a.date.total_cmp(&b.date));
    Ok((memos, unlisted))
}

fn export_memos(afc: &mut Afc, memos: &[Memo], dir: &Path) -> Result<(usize, usize), String> {
    std::fs::create_dir_all(dir).map_err(fail)?;
    let (mut copied, mut skipped) = (0, 0);
    for m in memos {
        let dest = dir.join(memo_name(m));
        let src = format!("{RECORDINGS}/{}", m.file);
        let Some(info) = afc.file_info(&src).map_err(fail)? else {
            continue;
        };
        let size: u64 = info
            .get("st_size")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        if std::fs::metadata(&dest).is_ok_and(|md| md.len() == size) {
            skipped += 1;
            continue;
        }
        std::fs::write(&dest, afc.read_file(&src).map_err(fail)?).map_err(fail)?;
        if let Ok(f) = std::fs::File::options().write(true).open(&dest) {
            let _ = f.set_modified(UNIX_EPOCH + Duration::from_secs_f64(m.date.max(0.0)));
        }
        copied += 1;
    }
    Ok((copied, skipped))
}

pub fn memos(args: MemosArgs, out: &mut impl Write) -> io::Result<ExitCode> {
    let Some(device) = crate::device::pick(args.device.as_deref()) else {
        return Ok(ExitCode::FAILURE);
    };
    let result = (|| -> Result<(), String> {
        let mut afc = afc_of(&device)?;
        let db = format!("{RECORDINGS}/Recordings.db");
        let (memos, unlisted) = load_memos(&mut afc)?;
        if unlisted > 0 && matches!(args.command, MemosCommand::List) {
            writeln!(out, "({unlisted} recordings aren't in Voice Memos' list; they're shown and exported too)")
                .map_err(fail)?;
        }
        match args.command {
            MemosCommand::List => {
                for m in &memos {
                    let length = if m.duration > 0.0 {
                        format!("{}:{:02}", m.duration as u64 / 60, m.duration as u64 % 60)
                    } else {
                        "length unknown".into()
                    };
                    writeln!(out, "{}  ({length})", memo_name(m)).map_err(fail)?;
                }
                writeln!(out, "{} voice memos", memos.len()).map_err(fail)?;
            }
            MemosCommand::Export { dir, names } => {
                let mut memos = memos;
                memos.retain(|m| {
                    let shown = memo_name(m);
                    names.is_empty() || names.iter().any(|n| shown.starts_with(n.as_str()) || m.file == *n)
                });
                if memos.is_empty() && !names.is_empty() {
                    return Err("no voice memo matches (see `bt memos list`)".into());
                }
                let (copied, skipped) = export_memos(&mut afc, &memos, &dir)?;
                writeln!(
                    out,
                    "Copied {copied} voice memos to {} ({skipped} were there already).",
                    dir.display()
                )
                .map_err(fail)?;
            }
            MemosCommand::Delete { names, yes } => {
                let chosen: Vec<&Memo> = memos
                    .iter()
                    .filter(|m| {
                        let shown = memo_name(m);
                        names
                            .iter()
                            .any(|n| shown.starts_with(n.as_str()) || m.file == *n)
                    })
                    .collect();
                if chosen.is_empty() {
                    return Err("no voice memo matches (see `bt memos list`)".into());
                }
                for m in &chosen {
                    writeln!(out, "  {}", memo_name(m)).map_err(fail)?;
                }
                if !confirm(
                    &format!("Delete these {} voice memos from the device?", chosen.len()),
                    yes,
                )? {
                    return Ok(());
                }
                let files: Vec<String> = chosen.iter().map(|m| m.file.clone()).collect();
                edit_memo_db(&mut afc, &db, |conn| {
                    for f in &files {
                        conn.execute("DELETE FROM ZRECORDING WHERE ZPATH LIKE '%/' || ?1", [f])
                            .map_err(fail)?;
                    }
                    Ok(())
                })?;
                for f in &files {
                    let path = format!("{RECORDINGS}/{f}");
                    if afc.file_info(&path).map_err(fail)?.is_some() {
                        afc.remove(&path).map_err(fail)?;
                    }
                }
                writeln!(out, "Deleted {} voice memos.", files.len()).map_err(fail)?;
            }
            MemosCommand::Import { files, label } => {
                if label.is_some() && files.len() != 1 {
                    return Err("--label is for importing one file".into());
                }
                let added = import_memos(&mut afc, &db, &memos, &files, label.as_deref())?;
                writeln!(
                    out,
                    "Added {added} voice memos. If Voice Memos was open on the device, close it \
                     (swipe it away) and open it again."
                )
                .map_err(fail)?;
            }
        }
        Ok(())
    })();
    match result {
        Ok(()) => Ok(ExitCode::SUCCESS),
        Err(e) => {
            crate::note!("bt: {e}");
            Ok(ExitCode::FAILURE)
        }
    }
}

/// Copies Voice Memos' database here, lets `edit` change it, and puts it
/// back as one file (its journal folded in, the device's removed).
fn edit_memo_db(
    afc: &mut Afc,
    db: &str,
    edit: impl FnOnce(&rusqlite::Connection) -> Result<(), String>,
) -> Result<(), String> {
    let dir = std::env::temp_dir().join(format!("bettertunes-memodb-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(fail)?;
    let local = dir.join("Recordings.db");
    let result = (|| {
        for suffix in ["", "-wal", "-shm"] {
            let p = format!("{db}{suffix}");
            if afc.file_info(&p).map_err(fail)?.is_some() {
                std::fs::write(
                    dir.join(format!("Recordings.db{suffix}")),
                    afc.read_file(&p).map_err(fail)?,
                )
                .map_err(fail)?;
            }
        }
        let conn = rusqlite::Connection::open(&local).map_err(fail)?;
        edit(&conn)?;
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .map_err(fail)?;
        conn.query_row("PRAGMA journal_mode = DELETE", [], |_| Ok(()))
            .map_err(fail)?;
        drop(conn);
        let bytes = std::fs::read(&local).map_err(fail)?;
        for suffix in ["-wal", "-shm"] {
            let p = format!("{db}{suffix}");
            if afc.file_info(&p).map_err(fail)?.is_some() {
                afc.remove(&p).map_err(fail)?;
            }
        }
        afc.write_file(db, &bytes[..]).map_err(fail)?;
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// Length of an audio file in seconds, from ffprobe or afinfo.
pub fn audio_seconds(path: &Path) -> Option<f64> {
    let out = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

/// Copies `files` into `Recordings` and adds them to the Voice Memos
/// database, which is rewritten whole (with its journal folded in).
fn import_memos(
    afc: &mut Afc,
    db: &str,
    existing: &[Memo],
    files: &[PathBuf],
    label: Option<&str>,
) -> Result<usize, String> {
    let files: Vec<MemoFile> = files
        .iter()
        .map(|f| MemoFile {
            path: f.clone(),
            label: label.map(str::to_owned),
            pid: None,
        })
        .collect();
    add_memos(afc, db, existing, &files).map(|(added, _)| added)
}

/// A recording to put in Voice Memos: its file, the label to show (else
/// one taken from the file's name), and the library's ID for it.
pub struct MemoFile {
    pub path: PathBuf,
    pub label: Option<String>,
    pub pid: Option<u64>,
}

/// Puts the library's voice memos into the device's Voice Memos (iOS 5
/// and later), leaving the ones already there: returns how many were added
/// and how many were there.
pub fn sync_memos(device: &Device, files: &[MemoFile]) -> Result<(usize, usize), String> {
    let mut afc = afc_of(device)?;
    let db = format!("{RECORDINGS}/Recordings.db");
    let (memos, _) = load_memos(&mut afc)?;
    add_memos(&mut afc, &db, &memos, files)
}

fn add_memos(
    afc: &mut Afc,
    db: &str,
    existing: &[Memo],
    files: &[MemoFile],
) -> Result<(usize, usize), String> {
    if afc.file_info(db).map_err(fail)?.is_none() {
        return Err(
            "the device has no Voice Memos database yet: record one memo on it first".into(),
        );
    }
    let dir = std::env::temp_dir().join(format!("bettertunes-memos-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(fail)?;
    let local = dir.join("Recordings.db");
    let result = (|| {
        for suffix in ["", "-wal", "-shm"] {
            let p = format!("{db}{suffix}");
            if afc.file_info(&p).map_err(fail)?.is_some() {
                std::fs::write(
                    dir.join(format!("Recordings.db{suffix}")),
                    afc.read_file(&p).map_err(fail)?,
                )
                .map_err(fail)?;
            }
        }
        let conn = rusqlite::Connection::open(&local).map_err(fail)?;
        let cols: HashSet<String> = conn
            .prepare("PRAGMA table_info(ZRECORDING)")
            .map_err(fail)?
            .query_map([], |r| r.get(1))
            .map_err(fail)?
            .collect::<rusqlite::Result<_>>()
            .map_err(fail)?;
        let ent: i64 = conn
            .query_row(
                "SELECT Z_ENT FROM Z_PRIMARYKEY WHERE Z_NAME = 'Recording'",
                [],
                |r| r.get(0),
            )
            .map_err(fail)?;
        let mut max: i64 = conn
            .query_row(
                "SELECT Z_MAX FROM Z_PRIMARYKEY WHERE Z_NAME = 'Recording'",
                [],
                |r| r.get(0),
            )
            .map_err(fail)?;
        // The preset existing custom-labelled memos carry (7 on iOS 10).
        let preset: Option<i64> = conn
            .query_row(
                "SELECT ZLABELPRESET FROM ZRECORDING WHERE ZCUSTOMLABEL IS NOT NULL AND ZLABELPRESET IS NOT NULL LIMIT 1",
                [],
                |r| r.get(0),
            )
            .ok();
        // Names the database lists; unlisted files may be taken over.
        let listed: Vec<String> = conn
            .prepare("SELECT ZPATH FROM ZRECORDING")
            .map_err(fail)?
            .query_map([], |r| r.get::<_, Option<String>>(0))
            .map_err(fail)?
            .filter_map(|p| p.ok().flatten())
            .filter_map(|p| p.rsplit('/').next().map(str::to_owned))
            .collect();
        let _ = existing;
        let taken: HashSet<&str> = listed.iter().map(String::as_str).collect();
        // Memos the library put there before, by its ID.
        let synced: HashSet<i64> = if cols.contains("ZITUNESPERSISTENTID") {
            conn.prepare("SELECT ZITUNESPERSISTENTID FROM ZRECORDING")
                .map_err(fail)?
                .query_map([], |r| r.get::<_, Option<i64>>(0))
                .map_err(fail)?
                .filter_map(|p| p.ok().flatten())
                .collect()
        } else {
            HashSet::new()
        };
        let mut added = 0;
        let mut there = 0;
        for MemoFile {
            path: f,
            label,
            pid,
        } in files
        {
            if pid.is_some_and(|p| synced.contains(&((p & i64::MAX as u64) as i64))) {
                there += 1;
                continue;
            }
            let meta = std::fs::metadata(f).map_err(fail)?;
            // A recording's own name ("20251019 000921.m4a") dates it best.
            let file_name = f
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let date = date_from_name(&file_name).unwrap_or_else(|| {
                meta.modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0.0, |d| d.as_secs_f64())
            });
            let (y, mo, d, h, mi, s) = local_parts(date);
            let ext = f
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("m4a")
                .to_ascii_lowercase();
            let mut name = format!("{y:04}{mo:02}{d:02} {h:02}{mi:02}{s:02}.{ext}");
            let size_of = |afc: &mut Afc, name: &str| -> Result<Option<u64>, String> {
                Ok(afc
                    .file_info(&format!("{RECORDINGS}/{name}"))
                    .map_err(fail)?
                    .and_then(|i| i.get("st_size")?.parse().ok()))
            };
            // The same recording already listed: nothing to do.
            if taken.contains(name.as_str()) && size_of(afc, &name)? == Some(meta.len()) {
                there += 1;
                continue;
            }
            // The same recording already there but not listed (dropped from
            // the list) is listed again rather than copied twice.
            let already =
                !taken.contains(name.as_str()) && size_of(afc, &name)? == Some(meta.len());
            if !already {
                let mut n = 1;
                while taken.contains(name.as_str()) || size_of(afc, &name)?.is_some() {
                    n += 1;
                    name = format!("{y:04}{mo:02}{d:02} {h:02}{mi:02}{s:02} {n}.{ext}");
                }
                let data = std::fs::read(f).map_err(fail)?;
                afc.write_file(&format!("{RECORDINGS}/{name}"), &data[..])
                    .map_err(fail)?;
            }
            // An exported memo's name starts with its date; the rest is its
            // label. A bare recording name ("20251019 000921") has none.
            let label = label
                .clone()
                .or_else(|| f.file_stem().map(|s| s.to_string_lossy().into_owned()))
                .map(|s| strip_date_prefix(&s).to_owned())
                .filter(|s| !s.is_empty() && date_from_name(&format!("{s}.m4a")).is_none());
            max += 1;
            let mut fields: Vec<(&str, rusqlite::types::Value)> = vec![
                ("Z_PK", max.into()),
                ("Z_ENT", ent.into()),
                ("Z_OPT", 1i64.into()),
                ("ZDATE", (date - APPLE_EPOCH).into()),
                ("ZDURATION", audio_seconds(f).unwrap_or(0.0).into()),
                (
                    "ZPATH",
                    format!("/var/mobile/Media/Recordings/{name}").into(),
                ),
            ];
            if let Some(l) = label {
                fields.push(("ZCUSTOMLABEL", l.into()));
                if let Some(p) = preset {
                    fields.push(("ZLABELPRESET", p.into()));
                }
            }
            // iOS 10 numbers recordings like their rows.
            fields.push(("ZRECORDINGID", max.into()));
            if cols.contains("ZITUNESPERSISTENTID") {
                let id = pid.map_or_else(
                    || {
                        let mut b = [0u8; 8];
                        openssl_free_random(&mut b);
                        u64::from_le_bytes(b)
                    },
                    |p| p,
                );
                fields.push((
                    "ZITUNESPERSISTENTID",
                    ((id & i64::MAX as u64) as i64).into(),
                ));
            }
            fields.retain(|(c, _)| cols.contains(*c));
            let names: Vec<&str> = fields.iter().map(|(c, _)| *c).collect();
            let marks: Vec<String> = (1..=fields.len()).map(|i| format!("?{i}")).collect();
            conn.execute(
                &format!(
                    "INSERT INTO ZRECORDING ({}) VALUES ({})",
                    names.join(", "),
                    marks.join(", ")
                ),
                rusqlite::params_from_iter(fields.into_iter().map(|(_, v)| v)),
            )
            .map_err(fail)?;
            added += 1;
        }
        if added == 0 {
            return Ok((0, there));
        }
        conn.execute(
            "UPDATE Z_PRIMARYKEY SET Z_MAX = ?1 WHERE Z_NAME = 'Recording'",
            [max],
        )
        .map_err(fail)?;
        // One file, no journal: the device's -wal and -shm go with it.
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .map_err(fail)?;
        conn.query_row("PRAGMA journal_mode = DELETE", [], |_| Ok(()))
            .map_err(fail)?;
        drop(conn);
        let bytes = std::fs::read(&local).map_err(fail)?;
        for suffix in ["-wal", "-shm"] {
            let p = format!("{db}{suffix}");
            if afc.file_info(&p).map_err(fail)?.is_some() {
                afc.remove(&p).map_err(fail)?;
            }
        }
        afc.write_file(db, &bytes[..]).map_err(fail)?;
        Ok((added, there))
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

fn openssl_free_random(buf: &mut [u8]) {
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = std::io::Read::read_exact(&mut f, buf);
    }
}

/// The Unix time in a recording's name, "20251018 233336.m4a" (local time).
fn date_from_name(name: &str) -> Option<f64> {
    let b = name.as_bytes();
    if b.len() < 15 || b[8] != b' ' || !b[..8].iter().chain(&b[9..15]).all(u8::is_ascii_digit) {
        return None;
    }
    let n = |r: std::ops::Range<usize>| name[r].parse::<i32>().ok();
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = n(0..4)? - 1900;
    tm.tm_mon = n(4..6)? - 1;
    tm.tm_mday = n(6..8)?;
    tm.tm_hour = n(9..11)?;
    tm.tm_min = n(11..13)?;
    tm.tm_sec = n(13..15)?;
    tm.tm_isdst = -1;
    // SAFETY: tm is a valid, initialised struct.
    let t = unsafe { libc::mktime(&mut tm) };
    (t > 0).then_some(t as f64)
}

/// "2024-05-01 18.30.00 Idea" -> "Idea"; other names stay.
fn strip_date_prefix(s: &str) -> &str {
    let b = s.as_bytes();
    let dated = b.len() >= 19
        && b[4] == b'-'
        && b[7] == b'-'
        && b[10] == b' '
        && b[13] == b'.'
        && b[16] == b'.'
        && b[..4].iter().all(u8::is_ascii_digit);
    if dated {
        s[19..].trim_start()
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_memos_by_date_and_label() {
        let m = Memo {
            file: "20260626 193154.m4a".into(),
            date: 1_782_495_114.0,
            duration: 3.0,
            label: Some("Idea/1".into()),
        };
        let name = memo_name(&m);
        assert!(name.starts_with("2026-06-2"), "{name}");
        assert!(name.ends_with(" Idea-1.m4a"), "{name}");
        assert_eq!(strip_date_prefix(&name[..name.len() - 4]), "Idea-1");
        assert_eq!(strip_date_prefix("plain name"), "plain name");
        let t = date_from_name("20251018 233336.m4a").unwrap();
        assert_eq!(local_parts(t), (2025, 10, 18, 23, 33, 36));
        assert_eq!(date_from_name("New Recording.m4a"), None);
    }

    #[test]
    fn reads_an_ios6_photo_database() {
        let dir = std::env::temp_dir().join(format!("bt-photos-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("Photos.sqlite");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE ZGENERICASSET (Z_PK INTEGER PRIMARY KEY, ZDIRECTORY VARCHAR, ZFILENAME VARCHAR, ZDATECREATED TIMESTAMP);
             INSERT INTO ZGENERICASSET VALUES (1, 'DCIM/100APPLE', 'IMG_0001.JPG', 2), (2, 'PhotoData/Sync/100SYNCD', 'IMG_0001.JPG', 1),
               (3, 'DCIM/100APPLE', 'IMG_0002.MOV', 1);
             CREATE TABLE ZGENERICALBUM (Z_PK INTEGER PRIMARY KEY, ZKIND INTEGER, ZTITLE VARCHAR);
             INSERT INTO ZGENERICALBUM VALUES (14, 1550, 'Camera'), (6, 1601, 'Photos');
             CREATE TABLE Z_8ASSETS (Z_8ALBUMS INTEGER, Z_14ASSETS INTEGER, Z_FOK_14ASSETS INTEGER);
             INSERT INTO Z_8ASSETS VALUES (14, 2, 1);",
        )
        .unwrap();
        drop(conn);
        let lib = read_photos(&db).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let roll: Vec<&str> = lib.camera_roll.iter().map(|a| a.path.as_str()).collect();
        assert_eq!(
            roll,
            ["DCIM/100APPLE/IMG_0002.MOV", "DCIM/100APPLE/IMG_0001.JPG"]
        );
        assert_eq!(lib.albums.len(), 1);
        assert_eq!(lib.albums[0].0, "Camera");
        assert!(lib.albums[0].1);
        assert_eq!(
            lib.albums[0].2[0].path,
            "PhotoData/Sync/100SYNCD/IMG_0001.JPG"
        );
    }
}
