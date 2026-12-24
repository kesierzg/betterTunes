//! Syncing iPhones and iPod touches on iPhone OS 2.x–4.x, without a
//! jailbreak: the music database is written straight to the device, as for
//! iPhone OS 1.x, but in the newer form these versions want.
//!
//! - `iTunes_Control/iTunes/iTunesCDB`: an iTunesDB with its body
//!   zlib-compressed, signed with hash72 ([`bettertunes_core::hash72`]).
//!   The device's own copy is updated in place, so the header, the built-in
//!   smart playlists and everything iTunes put there stay.
//! - On 3.x and later, the SQLite databases in `iTunes Library.itlp`, which
//!   the music player actually reads (see [`crate::itlp`]).
//!
//! hash72 can only be made with what's recovered from a database iTunes
//! signed for the device, so the device must have been synced by iTunes (or
//! Finder) once; an empty sync will do. What was recovered is good for that
//! device for ever, so it's kept here with an empty copy of the database,
//! and a device that has been wiped since needs no iTunes again.
//!
//! As on iOS 5 and later: chosen songs and playlists are added; with
//! `remove-others` on, songs and playlists that aren't chosen are removed,
//! otherwise nothing is.

use crate::itlp;
use crate::phone::SongKey;
use crate::push::{self, Event, Report};
use bettertunes_core::artwork;
use bettertunes_core::hash72::{self, HashInfo};
use bettertunes_core::itunesdb::{self, DbPlaylist, Update};
use bettertunes_core::profile::{self, Profile};
use bettertunes_core::pull::{Pending, PhoneStats};
use bettertunes_core::sync::{self, Remap, Skip};
use bettertunes_core::{text, transcode, Library};
use bettertunes_device::afc::{self, Afc};
use bettertunes_device::Device;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

const CDB: &str = "/iTunes_Control/iTunes/iTunesCDB";
const ITLP: &str = "/iTunes_Control/iTunes/iTunes Library.itlp";
const MUSIC: &str = "/iTunes_Control/Music";
const ARTWORK: &str = "/iTunes_Control/Artwork";
const FOLDERS: u64 = 50;

/// The device path of a database location (":iTunes_Control:Music:F00:A.m4a").
fn afc_path(location: &str) -> String {
    location.replace(':', "/")
}

/// What signs databases for this device: from its iTunesCDB, or failing
/// that its Locations.itdb.cbk.
fn hash_info(cdb: &[u8], cbk: Option<&[u8]>) -> Option<HashInfo> {
    hash72::extract_from_db(cdb).or_else(|| cbk.and_then(hash72::extract_from_cbk))
}

/// Where what signs a device's databases is kept.
fn kept_path(udid: &str) -> Result<PathBuf, String> {
    let dir = profile::data_dir().map_err(|e| e.to_string())?;
    Ok(dir.join("signing").join(format!("{udid}.plist")))
}

/// The database without its songs and playlists, to start a wiped device's
/// from.
fn emptied(cdb: &[u8]) -> Result<Vec<u8>, String> {
    let plain = itunesdb::cdb_decompress(cdb).map_err(|e| e.to_string())?;
    let db = itunesdb::parse(&plain).map_err(|e| e.to_string())?;
    let update = Update {
        remove: db.tracks.iter().map(|t| t.id).collect(),
        remove_playlists: db
            .playlists
            .iter()
            .filter(|p| p.name != db.name)
            .map(|p| p.id)
            .collect(),
        ..Update::default()
    };
    let empty = itunesdb::update_signed(&plain, &update).map_err(|e| e.to_string())?;
    itunesdb::cdb_compress(&empty).map_err(|e| e.to_string())
}

fn keep(path: &Path, cdb: &[u8], info: &HashInfo) -> Result<(), String> {
    let mut d = plist::Dictionary::new();
    d.insert("HashInfo".into(), plist::Value::Data(info.to_bytes().to_vec()));
    d.insert("EmptyDatabase".into(), plist::Value::Data(emptied(cdb)?));
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    plist::to_file_xml(path, &d).map_err(|e| e.to_string())
}

fn kept(path: &Path) -> Option<(Vec<u8>, HashInfo)> {
    let d: plist::Dictionary = plist::from_file(path).ok()?;
    let data = |k: &str| d.get(k).and_then(plist::Value::as_data);
    Some((
        data("EmptyDatabase")?.to_vec(),
        HashInfo::from_bytes(data("HashInfo")?)?,
    ))
}

/// The device's music database and what signs it: its own, or what an
/// earlier sync kept when the device has none (any more).
fn signed_db(afc: &mut Afc, udid: &str, version: &str) -> Result<(Vec<u8>, HashInfo), String> {
    let mut read = |path: &str| -> Result<Option<Vec<u8>>, String> {
        let fail = |e: bettertunes_device::Error| e.to_string();
        match afc.file_info(path).map_err(fail)? {
            Some(_) => afc.read_file(path).map(Some).map_err(fail),
            None => Ok(None),
        }
    };
    let cdb = read(CDB)?.filter(|c| !c.is_empty());
    let cbk = read(&format!("{ITLP}/{}", itlp::CBK))?;
    let path = kept_path(udid)?;
    if let Some(cdb) = &cdb {
        if let Some(info) = hash_info(cdb, cbk.as_deref()) {
            if !path.exists() {
                if let Err(e) = keep(&path, cdb, &info) {
                    crate::note!("bt: couldn't keep what signs this device's music database: {e}");
                }
            }
            return Ok((cdb.clone(), info));
        }
    }
    let had = cdb.is_some();
    if let Some((empty, info)) = kept(&path) {
        return Ok((cdb.unwrap_or(empty), info));
    }
    Err(format!(
        "{}. betterTunes signs iPhone OS {version} databases with what it learns from one iTunes \
         wrote: sync the device with iTunes or Finder once (nothing needs to be on it), then sync \
         here. It's remembered, so once is enough for this device",
        if had {
            "the device's music database isn't signed the way betterTunes knows (hash72)"
        } else {
            "the device has no music database from iTunes yet"
        }
    ))
}

pub fn run(
    device: &Device,
    version: &str,
    lib: &Library,
    profile: &Profile,
    remap: &Remap,
    progress: &(dyn Fn(Event) + Sync),
) -> Result<Report, String> {
    let fail = |e: bettertunes_device::Error| e.to_string();
    progress(Event::Step("Checking song files"));
    let plan = sync::plan(lib, &profile.selection, profile.conversion, remap, true);
    if plan.items.is_empty() {
        return Err("nothing chosen to sync".into());
    }
    // Before downloading and converting anything for it.
    signed_db(
        &mut Afc::new(device.start_service(afc::SERVICE).map_err(fail)?),
        &device.udid,
        version,
    )?;
    let mut report = Report::default();
    if let Err(e) = device.set_clock(push::unix_now(), push::local_time_zone().as_deref()) {
        report
            .warnings
            .push(format!("couldn't set the device's clock: {e}"));
    }
    for (t, skip) in &plan.skipped {
        if *skip == Skip::Missing {
            report
                .failed
                .push(format!("{}: file not found", crate::sync::track_name(t)));
        }
    }
    let copies = push::prepare_copies(
        &plan,
        remap,
        transcode::VideoTarget::SD,
        &mut report,
        progress,
    )?;
    // Covers, in the formats the device lists, prepared before the device is
    // touched (it drops connections left idle).
    let formats = device
        .session()
        .ok()
        .and_then(|mut s| {
            s.get_domain_value(Some("com.apple.mobile.iTunes"), Some("AlbumArt"))
                .ok()
                .flatten()
        })
        .map(|v| push::art_formats(&v))
        .unwrap_or_default();
    let cache = profile::cache_dir().map_err(|e| e.to_string())?;
    let (art_cache, covers) = push::prepare_covers(&copies, &formats, &cache, remap, progress);
    let art = art_cache.as_ref().map(|c| (formats.as_slice(), c, &covers));

    // The SQL the device wants run over its databases after writing them.
    let post_process = post_process_commands(device);

    let mut afc = Afc::new(device.start_service(afc::SERVICE).map_err(fail)?);
    progress(Event::Step("Reading the device's music database"));
    let (cdb, info) = signed_db(&mut afc, &device.udid, version)?;
    let major: u32 = version
        .split('.')
        .next()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let has_sqlite = afc
        .file_info(&format!("{ITLP}/Library.itdb"))
        .map_err(fail)?
        .is_some();
    let work = std::env::temp_dir().join(format!("bettertunes-itlp-{}", std::process::id()));
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let result = (|| -> Result<(), String> {
        if has_sqlite {
            for f in itlp::FILES.iter().chain([&itlp::CBK]) {
                let path = format!("{ITLP}/{f}");
                if afc.file_info(&path).map_err(fail)?.is_some() {
                    let data = afc.read_file(&path).map_err(fail)?;
                    std::fs::write(work.join(f), data).map_err(|e| e.to_string())?;
                }
            }
        }
        sync_with(
            device,
            &mut afc,
            lib,
            profile,
            &plan,
            &copies,
            art,
            &cdb,
            &info,
            // iPhone OS 3 and later play from these, so a wiped device gets
            // them too.
            (has_sqlite || major >= 3).then_some(&*work),
            post_process.as_ref(),
            &mut report,
            progress,
        )
    })();
    let _ = std::fs::remove_dir_all(&work);
    result?;
    Ok(report)
}

/// Covers to put on the device: its formats, the rendered covers' cache,
/// and the covers by persistent ID.
type Art<'a> = (
    &'a [artwork::Format],
    &'a artwork::Cache,
    &'a HashMap<u64, artwork::Cover>,
);

/// The play counters in the device's Dynamic.itdb (3.x), by item pid: what
/// was played since iTunes or betterTunes last read them.
fn device_stats(itlp_dir: &Path) -> Result<HashMap<u64, PhoneStats>, String> {
    if !itlp_dir.join("Dynamic.itdb").exists() {
        return Ok(HashMap::new());
    }
    let read = || -> rusqlite::Result<HashMap<u64, PhoneStats>> {
        let conn = rusqlite::Connection::open_with_flags(
            itlp_dir.join("Dynamic.itdb"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let mut q = conn.prepare(
            "SELECT item_pid, play_count_recent, skip_count_recent, user_rating, date_played FROM item_stats",
        )?;
        let rows = q.query_map([], |r| {
            // iOS 4 writes the dates with fractions, iPhone OS 3 without.
            let n = |i| {
                use rusqlite::types::ValueRef;
                r.get_ref(i).map(|v| match v {
                    ValueRef::Integer(v) => v,
                    ValueRef::Real(v) => v as i64,
                    _ => 0,
                })
            };
            Ok((
                r.get::<_, i64>(0)? as u64,
                PhoneStats {
                    plays_recent: n(1)?.clamp(0, i64::from(u32::MAX)) as u32,
                    skips_recent: n(2)?.clamp(0, i64::from(u32::MAX)) as u32,
                    rating: n(3)?.clamp(0, 100) as u8,
                    last_played: crate::phone::mac_local(n(4)? as f64),
                },
            ))
        })?;
        rows.collect()
    };
    // An error, not nothing: a sync resets the counters once they're read.
    read().map_err(|e| format!("reading the device's play counts: {e}"))
}

/// Each chosen song's track on the device: the one with its persistent ID,
/// or else a copy another library put there (same title, artist, album and
/// length), each copy standing in for one song. Also the device's tracks
/// that stand for no chosen song.
fn match_tracks<'d>(
    chosen: &[&bettertunes_core::Track],
    old: &'d itunesdb::Database,
) -> (
    HashMap<u64, &'d itunesdb::DbTrack>,
    Vec<&'d itunesdb::DbTrack>,
) {
    let by_dbid: HashMap<u64, &itunesdb::DbTrack> =
        old.tracks.iter().map(|t| (t.dbid, t)).collect();
    let ids: HashSet<u64> = chosen.iter().map(|t| t.persistent_id).collect();
    let mut spare: Vec<&itunesdb::DbTrack> = old
        .tracks
        .iter()
        .filter(|t| !ids.contains(&t.dbid))
        .collect();
    let mut on_device = HashMap::new();
    for t in chosen {
        if let Some(d) = by_dbid.get(&t.persistent_id) {
            on_device.insert(t.persistent_id, *d);
        } else {
            let key = SongKey::of(t);
            if let Some(pos) = spare.iter().position(|d| key_of(d).matches(&key)) {
                on_device.insert(t.persistent_id, spare.remove(pos));
            }
        }
    }
    (on_device, spare)
}

/// Takes the songs whose files are gone from the device out of
/// `on_device`, so they're copied again; returns their records' IDs.
fn drop_lost(
    afc: &mut Afc,
    on_device: &mut HashMap<u64, &itunesdb::DbTrack>,
) -> bettertunes_device::Result<HashSet<u32>> {
    let mut folders: HashMap<String, HashSet<String>> = HashMap::new();
    let mut lost = HashSet::new();
    for t in on_device.values() {
        let path = afc_path(&t.location);
        let Some((folder, file)) = path.rsplit_once('/') else {
            continue;
        };
        if !folders.contains_key(folder) {
            let files = match afc.file_info(folder)? {
                Some(_) => afc.read_dir(folder)?.into_iter().collect(),
                None => HashSet::new(),
            };
            folders.insert(folder.to_owned(), files);
        }
        if !folders[folder].contains(file) {
            lost.insert(t.id);
        }
    }
    on_device.retain(|_, t| !lost.contains(&t.id));
    Ok(lost)
}

/// The device's play counters, by the library's persistent ID: songs the
/// device has as another library's copy count for the matching library
/// song. For `bt pull`; needs the SQLite databases of iPhone OS 3 and later.
pub fn play_stats(afc: &mut Afc, lib: &Library) -> Result<HashMap<u64, PhoneStats>, String> {
    let fail = |e: bettertunes_device::Error| e.to_string();
    let dynamic = format!("{ITLP}/Dynamic.itdb");
    if afc.file_info(&dynamic).map_err(fail)?.is_none() {
        return Err(
            "this device keeps no play counts betterTunes can read yet (iPhone OS 2.x)".into(),
        );
    }
    let work = std::env::temp_dir().join(format!("bettertunes-stats-{}", std::process::id()));
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let result = (|| -> Result<HashMap<u64, PhoneStats>, String> {
        std::fs::write(
            work.join("Dynamic.itdb"),
            afc.read_file(&dynamic).map_err(fail)?,
        )
        .map_err(|e| e.to_string())?;
        let stats = device_stats(&work)?;
        // What each device track is, to recognise other libraries' copies.
        let old = match afc.file_info(CDB).map_err(fail)? {
            Some(_) => itunesdb::cdb_decompress(&afc.read_file(CDB).map_err(fail)?)
                .and_then(|plain| itunesdb::parse(&plain))
                .map_err(|e| e.to_string())?,
            None => itunesdb::Database::default(),
        };
        let mut by_key: HashMap<(String, String, String), Vec<&bettertunes_core::Track>> =
            HashMap::new();
        for t in &lib.tracks {
            let k = SongKey::of(t);
            by_key
                .entry((k.title, k.artist, k.album))
                .or_default()
                .push(t);
        }
        let mut out = HashMap::new();
        for (dbid, s) in stats {
            if lib.track(dbid).is_some() {
                out.insert(dbid, s);
                continue;
            }
            let Some(d) = old.tracks.iter().find(|t| t.dbid == dbid) else {
                continue;
            };
            let key = key_of(d);
            let found = by_key
                .get(&(key.title.clone(), key.artist.clone(), key.album.clone()))
                .and_then(|ts| ts.iter().find(|t| key.matches(&SongKey::of(t))));
            if let Some(t) = found {
                out.entry(t.persistent_id).or_insert(s);
            }
        }
        Ok(out)
    })();
    let _ = std::fs::remove_dir_all(&work);
    result
}

/// Splits the device's songs that stand for no chosen song into those to
/// remove and those that stay: the library's own (its persistent IDs) are
/// removed, being unticked; another library's only with `remove_all`.
fn unchosen<'d>(
    lib: &Library,
    spare: Vec<&'d itunesdb::DbTrack>,
    remove_all: bool,
) -> (Vec<&'d itunesdb::DbTrack>, Vec<&'d itunesdb::DbTrack>) {
    spare
        .into_iter()
        .partition(|t| remove_all || lib.track(t.dbid).is_some())
}

/// The device's playlists to remove: the library's that aren't chosen any
/// more, and with `remove_all` any other that isn't chosen. The main list
/// always stays.
fn unchosen_playlists(
    lib: &Library,
    old: &itunesdb::Database,
    chosen: &[DbPlaylist],
    remove_all: bool,
) -> HashSet<u64> {
    let of_library: HashSet<u64> = lib
        .playlists
        .iter()
        .filter_map(|p| p.persistent_id)
        .collect();
    old.playlists
        .iter()
        .filter(|p| {
            p.name != old.name
                && !chosen.iter().any(|n| n.id == p.id || n.name == p.name)
                && (remove_all || of_library.contains(&p.id))
        })
        .map(|p| p.id)
        .collect()
}

fn key_of(t: &itunesdb::DbTrack) -> SongKey {
    SongKey::new(
        t.title.as_deref(),
        t.artist.as_deref(),
        t.album.as_deref(),
        (t.length_ms > 0).then_some(t.length_ms),
    )
}

#[allow(clippy::too_many_arguments)]
fn sync_with(
    device: &Device,
    afc: &mut Afc,
    lib: &Library,
    profile: &Profile,
    plan: &sync::Plan,
    copies: &[push::Copy],
    art: Option<Art>,
    cdb: &[u8],
    info: &HashInfo,
    itlp_dir: Option<&Path>,
    post_process: Option<&plist::Value>,
    report: &mut Report,
    progress: &(dyn Fn(Event) + Sync),
) -> Result<(), String> {
    let fail = |e: bettertunes_device::Error| e.to_string();
    let plain = itunesdb::cdb_decompress(cdb).map_err(|e| e.to_string())?;
    let old =
        itunesdb::parse(&plain).map_err(|e| format!("reading the device's music database: {e}"))?;

    let chosen_tracks: Vec<&bettertunes_core::Track> = copies.iter().map(|c| c.track).collect();
    let (mut on_device, spare) = match_tracks(&chosen_tracks, &old);
    let lost = drop_lost(afc, &mut on_device).map_err(fail)?;
    if !lost.is_empty() {
        report.warnings.push(format!(
            "{} songs the device listed had no file any more; they were copied again",
            lost.len()
        ));
    }
    let matched = on_device.iter().filter(|(id, t)| **id != t.dbid).count();
    if matched > 0 {
        report.warnings.push(format!(
            "{matched} chosen songs were on the device already, put there by another library; those copies were used"
        ));
    }
    // The songs nobody chose: this library's go (unticked), and with
    // remove-others so do those another library put there.
    let (gone, others) = unchosen(lib, spare, profile.remove_others);
    let remove: HashSet<u32> = gone.iter().map(|t| t.id).chain(lost).collect();
    let remove_files: Vec<String> = gone.iter().map(|t| afc_path(&t.location)).collect();
    // When every song left on the device is chosen, its track list is
    // written afresh, covers and all; otherwise it's updated in place, and
    // the new songs' covers are added to the ArtworkDB next to what's there.
    let rebuild = art.is_some() && others.is_empty();

    // What the device counted since its counters were last read, before
    // they're reset below; plays of another library's copy count for the
    // library's song.
    let mut pending = Pending::load(&profile.id).map_err(|e| e.to_string())?;
    if let Some(dir) = itlp_dir {
        let mut stats = device_stats(dir)?;
        for (&library, t) in &on_device {
            if library != t.dbid {
                if let Some(s) = stats.remove(&t.dbid) {
                    stats.insert(library, s);
                }
            }
        }
        pending.record_phone(lib, &stats);
        pending.save(&profile.id).map_err(|e| e.to_string())?;
    }

    let free: u64 = afc
        .device_info()
        .map_err(fail)?
        .get("FSFreeBytes")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let to_copy: u64 = copies
        .iter()
        .filter(|c| !on_device.contains_key(&c.track.persistent_id))
        .map(|c| c.size)
        .sum();
    if to_copy + (200 << 20) > free {
        return Err(format!(
            "doesn't fit: {} MB to copy, {} MB free",
            to_copy >> 20,
            free >> 20
        ));
    }

    progress(Event::Step("Starting the sync on the device"));
    let lock = push::begin(device, afc).map_err(|e| format!("starting the sync: {e}"))?;
    if lock.is_none() {
        report.warnings.push(
            "the device's sync lock was held (left over from an interrupted sync?), so it won't \
             reload its library by itself: restart it to see the new music"
                .into(),
        );
    }
    let result = (|| -> Result<(), String> {
        for path in &remove_files {
            match afc.remove(path) {
                Ok(()) => report.removed += 1,
                Err(e) => report.warnings.push(format!("couldn't remove {path}: {e}")),
            }
        }
        let dirs: HashSet<String> = afc
            .read_dir(MUSIC)
            .unwrap_or_default()
            .into_iter()
            .collect();
        for n in 0..FOLDERS {
            let dir = format!("F{n:02}");
            if !dirs.contains(&dir) {
                afc.make_dir(&format!("{MUSIC}/{dir}")).map_err(fail)?;
            }
        }

        let now = push::unix_now();
        let mut next_id = itunesdb::next_track_id(&old);
        let mut ids: HashMap<u64, u32> = HashMap::new();
        let mut add = Vec::new();
        for (i, c) in copies.iter().enumerate() {
            progress(Event::Copying {
                done: i,
                total: copies.len(),
                track: c.track,
            });
            if let Some(t) = on_device.get(&c.track.persistent_id) {
                report.kept += 1;
                ids.insert(c.track.persistent_id, t.id);
                // Without a cover on the device but with one here: its
                // record is written afresh too, so the cover goes on.
                let needs_cover = t.artwork.is_none()
                    && art
                        .is_some_and(|(_, _, covers)| covers.contains_key(&c.track.persistent_id));
                if rebuild || needs_cover {
                    // Written afresh where it is, keeping its IDs (it
                    // replaces its old record).
                    let mut fresh = push::db_track(
                        c.track,
                        t.id,
                        &afc_path(&t.location),
                        u64::from(t.size),
                        c.converted,
                        now,
                    );
                    fresh.dbid = t.dbid;
                    fresh.added = t.added;
                    fresh.rating = t.rating;
                    add.push(fresh);
                }
                continue;
            }
            let f = std::fs::File::open(&c.source).map_err(|e| e.to_string())?;
            match afc.write_file(&c.dest, std::io::BufReader::new(f)) {
                Ok(n) => {
                    report.copied += 1;
                    report.bytes += n;
                }
                Err(e) => {
                    report
                        .failed
                        .push(format!("{}: {e}", crate::sync::track_name(c.track)));
                    let _ = afc.remove(&c.dest);
                    continue;
                }
            }
            let t = push::db_track(c.track, next_id, &c.dest, c.size, c.converted, now);
            if itunesdb::media::is_video(t.media_type) {
                report.videos += 1;
            }
            ids.insert(c.track.persistent_id, next_id);
            next_id += 1;
            add.push(t);
        }

        if let Some((formats, cache, covers)) = art {
            progress(Event::Step("Copying cover art"));
            // Covers by the ID each track has on the device.
            let by_dbid: HashMap<u64, artwork::Cover> = copies
                .iter()
                .filter_map(|c| {
                    let cover = covers.get(&c.track.persistent_id)?.clone();
                    let dbid = on_device
                        .get(&c.track.persistent_id)
                        .map_or(c.track.persistent_id, |t| t.dbid);
                    Some((dbid, cover))
                })
                .collect();
            if rebuild {
                for t in &mut add {
                    t.artwork = by_dbid.get(&t.dbid).map(|c| (0, c.source_size));
                }
                let (db, files) = push::cover_art(formats, cache, &mut add, &by_dbid);
                push::write_artwork(afc, &device.udid, &db, &files).map_err(fail)?;
            } else {
                // `add` holds the new songs and those without a cover.
                add_covers(afc, formats, cache, &mut add, &by_dbid)?;
            }
        }

        progress(Event::Step("Writing the music database"));
        let playlists: Vec<DbPlaylist> = plan
            .playlists
            .iter()
            .map(|(p, members)| DbPlaylist {
                id: p.persistent_id.unwrap_or_else(|| push::name_id(&p.name)),
                name: text::for_old_device(&p.name).unwrap_or_else(|| "Playlist".into()),
                tracks: members
                    .iter()
                    .filter_map(|id| ids.get(id).copied())
                    .collect(),
            })
            .collect();
        let remove_playlists = unchosen_playlists(lib, &old, &playlists, profile.remove_others);
        let update = Update {
            add,
            remove: remove.clone(),
            playlists,
            remove_playlists,
            plays: HashMap::new(),
        };
        let updated = itunesdb::update_signed(&plain, &update).map_err(|e| e.to_string())?;
        let new = itunesdb::parse(&updated).map_err(|e| e.to_string())?;
        report.songs = new.tracks.len();
        report.playlists = update.playlists.len();
        let mut out = itunesdb::cdb_compress(&updated).map_err(|e| e.to_string())?;
        hash72::sign_db(&mut out, info).ok_or("couldn't sign the music database")?;

        // The new SQLite databases go next to the phone's old ones, which
        // only lend what carries over.
        let made = itlp_dir.map(|d| d.join("new"));
        if let (Some(old), Some(made)) = (itlp_dir, &made) {
            // The device's main list: the iTunesCDB's master playlist.
            let master = match new.playlists.iter().find(|p| p.name == new.name) {
                Some(p) => (p.id as i64, new.name.clone()),
                None => master_container(old)
                    .map_err(|e| format!("reading the device's music library: {e}"))?,
            };
            itlp::write(
                Some(old),
                made,
                &new,
                (master.0, &master.1),
                info,
                post_process,
            )?;
        }
        write_atomically(afc, CDB, &out)?;
        if let Some(made) = &made {
            for f in itlp::FILES.iter().chain([&itlp::CBK]) {
                let data = std::fs::read(made.join(f)).map_err(|e| e.to_string())?;
                write_atomically(afc, &format!("{ITLP}/{f}"), &data)?;
            }
            // The new databases start the counters afresh, as iTunes'
            // do; what they showed is in the pending list.
            pending.phone_counters_reset();
            if let Err(e) = pending.save(&profile.id) {
                report
                    .warnings
                    .push(format!("couldn't save the play counts: {e}"));
            }
        }
        Ok(())
    })();
    progress(Event::Step("Finishing"));
    let finished = push::end(device, afc, lock).map_err(|e| format!("finishing the sync: {e}"));
    result?;
    finished
}

/// The music databases of these versions, for taking the music off.
pub fn database_files() -> Vec<String> {
    let itlp = itlp::FILES.iter().chain([&itlp::CBK, &"Genius.itdb", &"Genius.itdb-journal"]);
    std::iter::once(CDB.to_owned())
        .chain(itlp.map(|f| format!("{ITLP}/{f}")))
        .collect()
}

/// Whether the device is on iPhone OS 2.x–4.x, which this module syncs.
pub fn handles(device: &Device) -> bool {
    device
        .session()
        .ok()
        .and_then(|mut s| s.get_value("ProductVersion").ok().flatten())
        .and_then(|v| v.as_string()?.split('.').next()?.parse::<u32>().ok())
        .is_some_and(|m| (2..=4).contains(&m))
}

/// The device's post-process SQL for its databases, if it has any.
fn post_process_commands(device: &Device) -> Option<plist::Value> {
    let value = device.session().ok().and_then(|mut s| {
        s.get_domain_value(
            Some("com.apple.mobile.iTunes.SQLMusicLibraryPostProcessCommands"),
            None,
        )
        .ok()
        .flatten()
    })?;
    // For looking into it: BT_KEEP_PHONE_DB=folder (with the device's
    // iTunes settings: cover formats and so on).
    if let Some(keep) = std::env::var_os("BT_KEEP_PHONE_DB") {
        let _ = std::fs::create_dir_all(&keep);
        if let Some(itunes) = device.session().ok().and_then(|mut s| {
            s.get_domain_value(Some("com.apple.mobile.iTunes"), None)
                .ok()
                .flatten()
        }) {
            let _ = plist::to_file_xml(
                Path::new(&keep).join("com.apple.mobile.iTunes.plist"),
                &itunes,
            );
        }
        let _ = plist::to_file_xml(
            Path::new(&keep).join("SQLMusicLibraryPostProcessCommands.plist"),
            &value,
        );
    }
    Some(value)
}

/// What a sync would change, in words, without changing anything.
pub fn preview(
    device: &Device,
    lib: &Library,
    profile: &Profile,
    remap: &Remap,
) -> Result<Vec<String>, String> {
    let fail = |e: bettertunes_device::Error| e.to_string();
    if post_process_commands(device).is_none() {
        crate::note!("bt: the device gave no post-process commands for its music databases");
    }
    let mut afc = Afc::new(device.start_service(afc::SERVICE).map_err(fail)?);
    let version = device
        .session()
        .ok()
        .and_then(|mut s| s.get_value("ProductVersion").ok().flatten())
        .and_then(|v| v.as_string().map(str::to_owned))
        .unwrap_or_default();
    let (cdb, _) = signed_db(&mut afc, &device.udid, &version)?;
    let old = itunesdb::parse(&itunesdb::cdb_decompress(&cdb).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let plan = sync::plan(lib, &profile.selection, profile.conversion, remap, false);
    let chosen_tracks: Vec<&bettertunes_core::Track> = plan.items.iter().map(|i| i.track).collect();
    let (mut on_device, extra) = match_tracks(&chosen_tracks, &old);
    drop_lost(&mut afc, &mut on_device).map_err(fail)?;
    let mut lines = Vec::new();
    let adds: Vec<_> = plan
        .items
        .iter()
        .filter(|i| !on_device.contains_key(&i.track.persistent_id))
        .collect();
    if adds.is_empty() {
        lines.push("Nothing to add: the device has every chosen song.".to_owned());
    } else {
        lines.push(format!("Add {} songs:", adds.len()));
        for i in &adds {
            lines.push(format!("    + {}", crate::sync::track_name(i.track)));
        }
    }
    let matched = on_device.iter().filter(|(id, t)| **id != t.dbid).count();
    if matched > 0 {
        lines.push(format!(
            "{matched} chosen songs are on the device already, put there by another library; those copies are used"
        ));
    }
    let (gone, stay) = unchosen(lib, extra, profile.remove_others);
    if !gone.is_empty() {
        lines.push(format!("Remove {} songs that aren't chosen", gone.len()));
    }
    if !stay.is_empty() {
        lines.push(format!(
            "{} songs another library put on the device stay (turn on `bt sync remove-others on` to remove them).",
            stay.len()
        ));
    }
    for (p, members) in &plan.playlists {
        let exists = old
            .playlists
            .iter()
            .any(|o| Some(o.id) == p.persistent_id || o.name == p.name);
        let verb = if exists { "Update" } else { "Create" };
        lines.push(format!(
            "{verb} playlist {:?} ({} songs)",
            p.name,
            members.len()
        ));
    }
    let chosen: Vec<DbPlaylist> = plan
        .playlists
        .iter()
        .map(|(p, _)| DbPlaylist {
            id: p.persistent_id.unwrap_or_else(|| push::name_id(&p.name)),
            name: text::for_old_device(&p.name).unwrap_or_else(|| "Playlist".into()),
            tracks: Vec::new(),
        })
        .collect();
    let gone = unchosen_playlists(lib, &old, &chosen, profile.remove_others);
    for p in old.playlists.iter().filter(|p| gone.contains(&p.id)) {
        lines.push(format!("Remove playlist {:?}", p.name));
    }
    let has_formats = device
        .session()
        .ok()
        .and_then(|mut s| {
            s.get_domain_value(Some("com.apple.mobile.iTunes"), Some("AlbumArt"))
                .ok()
                .flatten()
        })
        .is_some_and(|v| !push::art_formats(&v).is_empty());
    lines.push(if !has_formats {
        "Covers: the device lists no cover formats betterTunes can make.".to_owned()
    } else {
        "Covers are synced.".to_owned()
    });
    Ok(lines)
}

/// The device's own main list (named after it), from its Library.itdb.
fn master_container(dir: &Path) -> rusqlite::Result<(i64, String)> {
    let conn = rusqlite::Connection::open(dir.join("Library.itdb"))?;
    conn.query_row(
        "SELECT c.pid, c.name FROM db_info d JOIN container c ON c.pid = d.primary_container_pid",
        [],
        |r| {
            Ok((
                r.get(0)?,
                r.get::<_, Option<String>>(1)?.unwrap_or_default(),
            ))
        },
    )
}

/// Writes next to the file, then renames over it, so an interrupted write
/// leaves the old one.
/// Adds the covers of `tracks` to the device's ArtworkDB, keeping the
/// covers already there (another library's, say), and links the tracks.
fn add_covers(
    afc: &mut Afc,
    formats: &[artwork::Format],
    cache: &artwork::Cache,
    tracks: &mut [itunesdb::DbTrack],
    covers: &HashMap<u64, artwork::Cover>,
) -> Result<(), String> {
    let fail = |e: bettertunes_device::Error| e.to_string();
    let db_path = format!("{ARTWORK}/ArtworkDB");
    let (old, names) = match afc.file_info(ARTWORK).map_err(fail)? {
        Some(_) => (
            match afc.file_info(&db_path).map_err(fail)? {
                Some(_) => Some(afc.read_file(&db_path).map_err(fail)?),
                None => None,
            },
            afc.read_dir(ARTWORK).map_err(fail)?,
        ),
        None => {
            afc.make_dir(ARTWORK).map_err(fail)?;
            (None, Vec::new())
        }
    };
    let Some((db, files)) =
        push::added_covers(formats, cache, tracks, covers, old.as_deref(), &names, 1)?
    else {
        return Ok(());
    };
    for (name, data) in &files {
        afc.write_file(&format!("{ARTWORK}/{name}"), &data[..])
            .map_err(fail)?;
    }
    write_atomically(afc, &db_path, &db)
}

fn write_atomically(afc: &mut Afc, path: &str, data: &[u8]) -> Result<(), String> {
    let tmp = format!("{path}.bettertunes");
    afc.write_file(&tmp, data).map_err(|e| e.to_string())?;
    afc.rename(&tmp, path).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locations_map_to_device_paths() {
        assert_eq!(
            afc_path(":iTunes_Control:Music:F01:A.m4a"),
            "/iTunes_Control/Music/F01/A.m4a"
        );
    }

    /// iOS 4.2.1 keeps when a song was played with a fraction.
    #[test]
    fn plays_with_fractional_dates_count() {
        let dir = std::env::temp_dir().join(format!("bt-stats-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(device_stats(&dir).unwrap().is_empty());
        let conn = rusqlite::Connection::open(dir.join("Dynamic.itdb")).unwrap();
        conn.execute_batch(
            "CREATE TABLE item_stats (item_pid INTEGER, play_count_recent INTEGER,
                 skip_count_recent INTEGER, user_rating INTEGER, date_played REAL);
             INSERT INTO item_stats VALUES (1, 1, 0, 0, 819734522.31537902);
             INSERT INTO item_stats VALUES (2, 0, 2, NULL, 0);",
        )
        .unwrap();
        drop(conn);
        let stats = device_stats(&dir).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(stats[&1].plays_recent, 1);
        assert!(stats[&1].last_played.is_some());
        assert_eq!(stats[&2].skips_recent, 2);
    }
}
