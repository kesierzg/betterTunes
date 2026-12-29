//! The `media` part of `bt backup` and `bt restore`: the device's media
//! folder (all that plain AFC shows: the music and its database, videos,
//! podcasts, books, photos synced from a computer, the Camera Roll, voice
//! memos) copied as it is, with no jailbreak needed.
//!
//! The databases in it belong to the iOS version that wrote them, so the
//! copy goes back only onto that version. Onto the same device (after a
//! new jailbreak, from a tethered one to an untethered one) it goes back as
//! it is. Another device won't play music whose database entries were
//! signed by the first one (it shows the songs and skips each one), so
//! there everything else goes back as it is, and the music, videos and
//! podcasts are synced from the copy, for that device to sign (iOS 5 and
//! later; before that they come back by syncing them from a library).

use bettertunes_device::afc::{self, Afc};
use bettertunes_device::Device;
use plist::{Dictionary, Value};
use std::io::{self, Write};
use std::path::Path;

/// The copy, inside a `bt backup` folder.
pub const FOLDER: &str = "media";
/// What it was copied from, beside it.
pub const MANIFEST: &str = "media.plist";

/// Left out: scratch space of bt and of installs (archives being made,
/// apps being installed, synced items arriving), downloads in progress,
/// and the sync lock.
const SKIP: &[&str] = &[
    "ApplicationArchives",
    "PublicStaging",
    "Airlock",
    "Downloads",
    "com.apple.itunes.lock_sync",
];

/// The music database's folder: replaced whole on the way back.
const MUSIC_DB: &str = "/iTunes_Control/iTunes";

fn fail(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn open(device: &Device) -> Result<Afc, String> {
    Ok(Afc::new(device.start_service(afc::SERVICE).map_err(fail)?))
}

fn value(device: &Device, key: &str) -> String {
    device
        .session()
        .ok()
        .and_then(|mut s| s.get_value(key).ok().flatten())
        .and_then(|v| v.as_string().map(str::to_owned))
        .unwrap_or_default()
}

/// Files whose content never changes under the same name (songs, videos,
/// photos, books): one of the same size is taken to be the same, so an
/// interrupted copy carries on where it stopped. Databases and the like
/// are copied each time.
fn settled(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [
        ".m4a", ".mp3", ".m4v", ".mp4", ".mov", ".m4b", ".m4r", ".m4p", ".aac", ".aif", ".aiff",
        ".wav", ".jpg", ".jpeg", ".png", ".heic", ".epub", ".pdf", ".ibooks",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

#[derive(Default)]
struct Tally {
    copied: u64,
    bytes: u64,
    there: u64,
    refused: Vec<String>,
}

impl Tally {
    fn progress(&self, out: &mut impl Write) {
        if self.copied > 0 && self.copied % 250 == 0 {
            let _ = writeln!(out, "  {} files ({:.1} GB) so far", self.copied, self.bytes as f64 / 1e9);
        }
    }
}

/// The device's media folder into `base/media`, with what it came from in
/// `base/media.plist`.
pub fn backup(device: &Device, base: &Path, out: &mut impl Write) -> Result<(), String> {
    let mut afc = open(device)?;
    let dest = base.join(FOLDER);
    std::fs::create_dir_all(&dest).map_err(|e| format!("{}: {e}", dest.display()))?;
    let mut tally = Tally::default();
    let mut names = afc.read_dir("/").map_err(fail)?;
    names.sort();
    for name in names {
        if SKIP.contains(&name.as_str()) || name.ends_with(".bt-part") {
            continue;
        }
        copy_out(&mut afc, &format!("/{name}"), &dest.join(&name), &mut tally, out)?;
    }
    let mut manifest = Dictionary::new();
    for key in ["ProductType", "ProductVersion", "BuildVersion", "DeviceName"] {
        manifest.insert(key.into(), value(device, key).into());
    }
    manifest.insert("Device".into(), device.udid.clone().into());
    plist::to_file_xml(base.join(MANIFEST), &Value::Dictionary(manifest)).map_err(fail)?;
    writeln!(
        out,
        "Copied {} files ({:.1} GB); {} were there already.",
        tally.copied,
        tally.bytes as f64 / 1e9,
        tally.there
    )
    .map_err(fail)?;
    report_refused(&tally, out)
}

fn report_refused(tally: &Tally, out: &mut impl Write) -> Result<(), String> {
    if tally.refused.is_empty() {
        return Ok(());
    }
    for p in tally.refused.iter().take(10) {
        crate::note!("bt: {p}");
    }
    writeln!(out, "{} files couldn't be copied.", tally.refused.len()).map_err(fail)?;
    Err(format!("{} files weren't copied", tally.refused.len()))
}

fn copy_out(afc: &mut Afc, path: &str, dest: &Path, tally: &mut Tally, out: &mut impl Write) -> Result<(), String> {
    let info = match afc.file_info(path) {
        Ok(Some(i)) => i,
        Ok(None) => return Ok(()),
        Err(e) => {
            tally.refused.push(format!("{path}: {e}"));
            return Ok(());
        }
    };
    match info.get("st_ifmt").map(String::as_str) {
        Some("S_IFDIR") => {
            std::fs::create_dir_all(dest).map_err(|e| format!("{}: {e}", dest.display()))?;
            let mut names = match afc.read_dir(path) {
                Ok(n) => n,
                Err(e) => {
                    tally.refused.push(format!("{path}: {e}"));
                    return Ok(());
                }
            };
            names.sort();
            for name in names {
                copy_out(afc, &format!("{path}/{name}"), &dest.join(&name), tally, out)?;
            }
        }
        Some("S_IFREG") => {
            let size: u64 = info.get("st_size").and_then(|s| s.parse().ok()).unwrap_or(0);
            if settled(path) && std::fs::metadata(dest).is_ok_and(|m| m.len() == size) {
                tally.there += 1;
                return Ok(());
            }
            let tmp = dest.with_extension("bt-part");
            let file = std::fs::File::create(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
            match afc.read_file_to(path, io::BufWriter::new(file)) {
                Ok(n) => {
                    std::fs::rename(&tmp, dest).map_err(|e| format!("{}: {e}", dest.display()))?;
                    tally.copied += 1;
                    tally.bytes += n;
                    tally.progress(out);
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&tmp);
                    tally.refused.push(format!("{path}: {e}"));
                }
            }
        }
        // Links and the like: none that matter live here.
        _ => {}
    }
    Ok(())
}

/// What `base/media.plist` says the copy came from: (version, build,
/// device UDID).
fn copied_from(base: &Path) -> Result<(String, String, String), String> {
    let manifest: Dictionary = plist::from_file(base.join(MANIFEST))
        .map_err(|e| format!("{}: not a media copy from `bt backup media` ({e})", base.display()))?;
    let get = |k: &str| manifest.get(k).and_then(Value::as_string).unwrap_or_default().to_owned();
    Ok((get("ProductVersion"), get("BuildVersion"), get("Device")))
}

/// Whether the copy in `base` was made from this very device.
pub fn same_device(device: &Device, base: &Path) -> bool {
    copied_from(base).is_ok_and(|(_, _, udid)| udid.eq_ignore_ascii_case(&device.udid))
}

/// What of the copy goes onto another device as it is: not the music
/// files, the music database and covers, or the device's DRM keys (all of
/// them its own). The link to the computer's library and the settings of
/// synced photos and ringtones go.
fn for_another_device(path: &str) -> bool {
    const KEPT: &[&str] = &[
        "iTunesPrefs",
        "iTunesPrefs.plist",
        "Ringtones.plist",
        "PhotosFolderAlbums",
        "PhotosFolderName",
        "PhotosFolderPrefs",
    ];
    match path.strip_prefix("/iTunes_Control/") {
        None => true,
        Some(rest) => {
            let (top, inner) = rest.split_once('/').unwrap_or((rest, ""));
            match top {
                "Music" | "Artwork" | "Sync" => false,
                "iTunes" => inner.is_empty() || KEPT.contains(&inner),
                _ => true,
            }
        }
    }
}

/// Whether the copy in `base` can go onto this device (the same iOS
/// build), and if not, why.
pub fn fits(device: &Device, base: &Path) -> Result<(), String> {
    let (version, build, _) = copied_from(base)?;
    let (here, here_build) = (value(device, "ProductVersion"), value(device, "BuildVersion"));
    if build.is_empty() || build != here_build {
        return Err(format!(
            "the media folder was copied from iOS {version} ({build}) and goes back only onto that version; \
             this device has {here} ({here_build}): sync the music from a library instead"
        ));
    }
    Ok(())
}

/// The copy in `base/media` put onto the device. Onto the device it came
/// from, the music database is replaced whole (a -wal of the device's own
/// beside the copied database would be read over it); onto another, the
/// music is synced from the copy (see the top). The device needs a restart
/// afterwards.
pub fn restore(device: &Device, base: &Path, out: &mut impl Write) -> Result<(), String> {
    fits(device, base)?;
    if !same_device(device, base) {
        return restore_onto_another(device, base, out);
    }
    let src = base.join(FOLDER);
    let mut afc = open(device)?;
    let local_db = src.join(MUSIC_DB.trim_start_matches('/'));
    if let Ok(names) = afc.read_dir(MUSIC_DB) {
        for name in names {
            if !local_db.join(&name).exists() {
                let path = format!("{MUSIC_DB}/{name}");
                if matches!(afc.file_info(&path), Ok(Some(i)) if i.get("st_ifmt").map(String::as_str) == Some("S_IFREG")) {
                    afc.remove(&path).map_err(|e| format!("{path}: {e}"))?;
                }
            }
        }
    }
    let mut tally = Tally::default();
    let mut names: Vec<String> = std::fs::read_dir(&src)
        .map_err(|e| format!("{}: {e}", src.display()))?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    for name in names {
        copy_in(&mut afc, &src.join(&name), &format!("/{name}"), &|_| true, &mut tally, out)?;
    }
    writeln!(
        out,
        "Put back {} files ({:.1} GB); {} were there already.",
        tally.copied,
        tally.bytes as f64 / 1e9,
        tally.there
    )
    .map_err(fail)?;
    report_refused(&tally, out)
}

/// The copy put onto a device it wasn't made from: all but the music as
/// it is, then the music synced from the copy. Songs a raw copy put there
/// before (signed by the other device) are sent again.
fn restore_onto_another(device: &Device, base: &Path, out: &mut impl Write) -> Result<(), String> {
    let src = base.join(FOLDER);
    let mut afc = open(device)?;
    let mut tally = Tally::default();
    let mut names: Vec<String> = std::fs::read_dir(&src)
        .map_err(|e| format!("{}: {e}", src.display()))?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    writeln!(out, "The copy is of another device: all but its music goes back as it is.").map_err(fail)?;
    for name in names {
        copy_in(&mut afc, &src.join(&name), &format!("/{name}"), &for_another_device, &mut tally, out)?;
    }
    writeln!(
        out,
        "Put back {} files ({:.1} GB); {} were there already.",
        tally.copied,
        tally.bytes as f64 / 1e9,
        tally.there
    )
    .map_err(fail)?;
    drop(afc);
    report_refused(&tally, out)?;

    let version = value(device, "ProductVersion");
    let major: u32 = version.split('.').next().and_then(|v| v.parse().ok()).unwrap_or(0);
    let db = src.join(crate::devicelibrary::DATABASE);
    if major < 5 || !db.is_file() {
        writeln!(
            out,
            "Its music doesn't go onto another device on iPhone OS {major}: sync it from your library (`bt sync run`)."
        )
        .map_err(fail)?;
        return Ok(());
    }
    let lib = crate::devicelibrary::load(&src)?;
    writeln!(
        out,
        "Syncing its music from the copy ({} songs, videos and podcasts, {} playlists), so that this device signs each:",
        lib.tracks.len(),
        lib.playlists.len()
    )
    .map_err(fail)?;
    let profile = bettertunes_core::profile::Profile {
        id: device.udid.clone(),
        name: value(device, "DeviceName"),
        model: value(device, "ProductType"),
        selection: bettertunes_core::sync::Selection { everything: true, ..Default::default() },
        ..Default::default()
    };
    let bar = std::sync::Mutex::new(crate::progress::Bar::new());
    let progress = |e: crate::push::Event| {
        let mut bar = bar.lock().unwrap();
        match e {
            crate::push::Event::Step(s) => bar.step(s),
            crate::push::Event::Converting { done, total } => bar.update("Converting", done, total, ""),
            crate::push::Event::PreparingArt { done, total } => bar.update("Cover art ", done, total, ""),
            crate::push::Event::PreparingVideo { done, total } => bar.update("Videos    ", done, total, ""),
            crate::push::Event::Downloading { done, total } => bar.update("Download  ", done, total, ""),
            crate::push::Event::Copying { done, total, track } => {
                bar.update("Copying   ", done + 1, total, &crate::sync::track_name(track))
            }
        }
    };
    let report = crate::phone::run_replacing(
        device,
        &version,
        &lib,
        &profile,
        &bettertunes_core::sync::Remap::default(),
        Some(&db),
        &progress,
    )?;
    bar.lock().unwrap().step("");
    writeln!(
        out,
        "Music: {} sent ({} videos, {:.1} GB), {} were there already, {} playlists.",
        report.copied,
        report.videos,
        report.bytes as f64 / 1e9,
        report.kept,
        report.playlists
    )
    .map_err(fail)?;
    for w in &report.warnings {
        writeln!(out, "  {w}").map_err(fail)?;
    }
    if !report.failed.is_empty() {
        for f in report.failed.iter().take(20) {
            writeln!(out, "  not sent: {f}").map_err(fail)?;
        }
        return Err(format!("{} songs weren't sent", report.failed.len()));
    }
    Ok(())
}

fn copy_in(
    afc: &mut Afc,
    local: &Path,
    path: &str,
    wanted: &dyn Fn(&str) -> bool,
    tally: &mut Tally,
    out: &mut impl Write,
) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(local).map_err(|e| format!("{}: {e}", local.display()))?;
    let name = local.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if name.ends_with(".bt-part") || name == ".DS_Store" || !wanted(path) {
        return Ok(());
    }
    let there = afc.file_info(path).ok().flatten();
    if meta.is_dir() {
        if there.is_none() {
            afc.make_dir(path).map_err(|e| format!("{path}: {e}"))?;
        }
        let mut names: Vec<String> = std::fs::read_dir(local)
            .map_err(|e| format!("{}: {e}", local.display()))?
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        for n in names {
            copy_in(afc, &local.join(&n), &format!("{path}/{n}"), wanted, tally, out)?;
        }
        return Ok(());
    }
    if !meta.is_file() {
        return Ok(());
    }
    let size = meta.len();
    let same_size = there
        .as_ref()
        .and_then(|i| i.get("st_size"))
        .and_then(|s| s.parse::<u64>().ok())
        == Some(size);
    if settled(path) && same_size {
        tally.there += 1;
        return Ok(());
    }
    // Written beside it, then renamed over it: whatever has the old file
    // open keeps the old one until the restart, and never sees half a file.
    let tmp = format!("{path}.bt-part");
    let file = std::fs::File::open(local).map_err(|e| format!("{}: {e}", local.display()))?;
    let result = afc
        .write_file(&tmp, io::BufReader::new(file))
        .and_then(|_| afc.rename(&tmp, path));
    match result {
        Ok(()) => {
            tally.copied += 1;
            tally.bytes += size;
            tally.progress(out);
        }
        Err(e) => {
            let _ = afc.remove(&tmp);
            tally.refused.push(format!("{path}: {e}"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settled_files() {
        assert!(settled("/iTunes_Control/Music/F00/ABCD.m4a"));
        assert!(settled("/DCIM/100APPLE/IMG_0001.JPG"));
        assert!(!settled("/iTunes_Control/iTunes/MediaLibrary.sqlitedb"));
        assert!(!settled("/PhotoData/Photos.sqlite-wal"));
    }

    #[test]
    fn onto_another_device_the_music_stays_behind() {
        for kept in [
            "/DCIM/100APPLE/IMG_0001.JPG",
            "/Books/Purchases/x.epub",
            "/iTunes_Control",
            "/iTunes_Control/iTunes",
            "/iTunes_Control/iTunes/iTunesPrefs",
            "/iTunes_Control/iTunes/Ringtones.plist",
            "/iTunes_Control/Ringtones/ABCD.m4r",
        ] {
            assert!(for_another_device(kept), "{kept}");
        }
        for left in [
            "/iTunes_Control/Music",
            "/iTunes_Control/Music/F00/ABCD.m4a",
            "/iTunes_Control/iTunes/MediaLibrary.sqlitedb",
            "/iTunes_Control/iTunes/MediaLibrary.sqlitedb-wal",
            "/iTunes_Control/iTunes/IC-Info.sidv",
            "/iTunes_Control/iTunes/Artwork/61/abc_1.jpg",
            "/iTunes_Control/Artwork/ArtworkDB",
            "/iTunes_Control/Sync/Media",
        ] {
            assert!(!for_another_device(left), "{left}");
        }
    }
}
