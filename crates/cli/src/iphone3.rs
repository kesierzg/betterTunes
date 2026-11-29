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
//! signed for the device, so the device must have been synced by iTunes at
//! least once (an empty sync will do).
//!
//! As on iOS 5 and later: chosen songs and playlists are added; with
//! `remove-others` on, songs and playlists that aren't chosen are removed,
//! otherwise nothing is.

use crate::itlp;
use crate::push::{self, Event, Report};
use bettertunes_core::hash72::{self, HashInfo};
use bettertunes_core::itunesdb::{self, DbPlaylist, Update};
use bettertunes_core::profile::Profile;
use bettertunes_core::sync::{self, Remap, Skip};
use bettertunes_core::{text, transcode, Library};
use bettertunes_device::afc::{self, Afc};
use bettertunes_device::Device;
use std::collections::{HashMap, HashSet};
use std::path::Path;

const CDB: &str = "/iTunes_Control/iTunes/iTunesCDB";
const ITLP: &str = "/iTunes_Control/iTunes/iTunes Library.itlp";
const MUSIC: &str = "/iTunes_Control/Music";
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
    report
        .warnings
        .push(format!("cover art isn't synced to iPhone OS {version} yet"));

    // The SQL the device wants run over its databases after writing them.
    let post_process = post_process_commands(device);

    let mut afc = Afc::new(device.start_service(afc::SERVICE).map_err(fail)?);
    progress(Event::Step("Reading the device's music database"));
    let cdb = match afc.file_info(CDB).map_err(fail)? {
        Some(_) => afc.read_file(CDB).map_err(fail)?,
        None => {
            return Err(format!(
                "the device has no music database from iTunes yet. betterTunes signs iPhone OS {version} \
                 databases with what it learns from one iTunes wrote: sync the device with iTunes once \
                 (nothing needs to be on it), then sync here"
            ))
        }
    };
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
        let cbk = std::fs::read(work.join(itlp::CBK)).ok();
        let info = hash_info(&cdb, cbk.as_deref()).ok_or(
            "the device's music database isn't signed the way betterTunes knows (hash72); \
             sync it with iTunes once, then try again",
        )?;
        sync_with(
            device,
            &mut afc,
            profile,
            &plan,
            &copies,
            &cdb,
            &info,
            has_sqlite.then_some(&*work),
            post_process.as_ref(),
            &mut report,
            progress,
        )
    })();
    let _ = std::fs::remove_dir_all(&work);
    result?;
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn sync_with(
    device: &Device,
    afc: &mut Afc,
    profile: &Profile,
    plan: &sync::Plan,
    copies: &[push::Copy],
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

    // Tracks already there, by persistent ID.
    let on_device: HashMap<u64, &itunesdb::DbTrack> =
        old.tracks.iter().map(|t| (t.dbid, t)).collect();
    let chosen: HashSet<u64> = copies.iter().map(|c| c.track.persistent_id).collect();
    let mut remove: HashSet<u32> = HashSet::new();
    let mut remove_files = Vec::new();
    if profile.remove_others {
        for t in &old.tracks {
            if !chosen.contains(&t.dbid) {
                remove.insert(t.id);
                remove_files.push(afc_path(&t.location));
            }
        }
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
                ids.insert(t.dbid, t.id);
                report.kept += 1;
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
            let t = push::db_track(c.track, next_id, &c.dest, c.size, c.kbps, now);
            if itunesdb::media::is_video(t.media_type) {
                report.videos += 1;
            }
            ids.insert(c.track.persistent_id, next_id);
            next_id += 1;
            add.push(t);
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
        let remove_playlists: HashSet<u64> = if profile.remove_others {
            old.playlists
                .iter()
                .filter(|p| {
                    p.name != old.name
                        && !playlists.iter().any(|n| n.id == p.id || n.name == p.name)
                })
                .map(|p| p.id)
                .collect()
        } else {
            HashSet::new()
        };
        let update = Update {
            add,
            remove,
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
        }
        Ok(())
    })();
    progress(Event::Step("Finishing"));
    let finished = push::end(device, afc, lock).map_err(|e| format!("finishing the sync: {e}"));
    result?;
    finished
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
    // For looking into it: BT_KEEP_PHONE_DB=folder.
    if let Some(keep) = std::env::var_os("BT_KEEP_PHONE_DB") {
        let _ = std::fs::create_dir_all(&keep);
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
        eprintln!("bt: the device gave no post-process commands for its music databases");
    }
    let mut afc = Afc::new(device.start_service(afc::SERVICE).map_err(fail)?);
    if afc.file_info(CDB).map_err(fail)?.is_none() {
        return Err(
            "the device has no music database from iTunes yet: sync it with iTunes once".into(),
        );
    }
    let cdb = afc.read_file(CDB).map_err(fail)?;
    let cbk_path = format!("{ITLP}/{}", itlp::CBK);
    let cbk = match afc.file_info(&cbk_path).map_err(fail)? {
        Some(_) => Some(afc.read_file(&cbk_path).map_err(fail)?),
        None => None,
    };
    if hash_info(&cdb, cbk.as_deref()).is_none() {
        return Err(
            "the device's music database isn't signed the way betterTunes knows (hash72)".into(),
        );
    }
    let old = itunesdb::parse(&itunesdb::cdb_decompress(&cdb).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let plan = sync::plan(lib, &profile.selection, profile.conversion, remap, false);
    let on_device: HashSet<u64> = old.tracks.iter().map(|t| t.dbid).collect();
    let chosen: HashSet<u64> = plan.items.iter().map(|i| i.track.persistent_id).collect();
    let mut lines = Vec::new();
    let adds: Vec<_> = plan
        .items
        .iter()
        .filter(|i| !on_device.contains(&i.track.persistent_id))
        .collect();
    if adds.is_empty() {
        lines.push("Nothing to add: the device has every chosen song.".to_owned());
    } else {
        lines.push(format!("Add {} songs:", adds.len()));
        for i in &adds {
            lines.push(format!("    + {}", crate::sync::track_name(i.track)));
        }
    }
    let extra: Vec<_> = old
        .tracks
        .iter()
        .filter(|t| !chosen.contains(&t.dbid))
        .collect();
    if !extra.is_empty() {
        if profile.remove_others {
            lines.push(format!("Remove {} songs that aren't chosen", extra.len()));
        } else {
            lines.push(format!(
                "{} songs on the device aren't in the selection; they stay (turn on `bt sync remove-others on` to remove them).",
                extra.len()
            ));
        }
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
    lines.push("Cover art isn't synced to iPhone OS 2.x–4.x yet.".to_owned());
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
}
