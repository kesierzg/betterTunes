//! `bt pull`: bring changes made on a device back into the iTunes library.
//!
//! - iPod touch 1G (iPhone OS 1.x): play counts, skips, ratings and last
//!   played dates from its `PlayCounts.plist` (iPods: "Play Counts").
//!   These wait in betterTunes' pending list, and the file is removed from
//!   the device so they're never counted twice.
//! - iPhones (iOS 5 and later): playlist edits and play statistics, from the
//!   music database (`MediaLibrary.sqlitedb`). Editing a playlist synced
//!   from iTunes makes the phone fork it into a new playlist, which iTunes
//!   then imports as "Name 1"; both the fork and such copies are merged into
//!   the original. Plays are counted from the phone's "recent" counters,
//!   which a sync session resets; betterTunes remembers what it read, so
//!   pulling twice doesn't count them twice. (A phone that iTunes also still
//!   syncs would have them counted by iTunes as well.)
//! - Classic iPods: play counts and On-The-Go playlists, as for the touch.
//!
//! The changes are applied with an AppleScript: run directly where iTunes is
//! installed, otherwise saved for running on the Mac that has it.

use crate::sync::track_name;
use bettertunes_core::itunesdb;
use bettertunes_core::profile::{self, Profile};
use bettertunes_core::pull::{self, Changes, DevicePlaylist, Pending, PendingPlaylist, Plays};
use bettertunes_core::Library;
use bettertunes_device::afc::{self, Afc};
use bettertunes_device::Device;
use std::collections::HashMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

const ITUNES_DIR: &str = "/iTunes_Control/iTunes";
const PLAY_COUNTS: &str = "/iTunes_Control/iTunes/Play Counts";
const PLAY_COUNTS_PLIST: &str = "/iTunes_Control/iTunes/PlayCounts.plist";
const ITUNES: &str = "/Applications/iTunes.app";

/// What a device has that the library doesn't, gathered and saved.
pub struct Pulled {
    pub changes: Changes,
    pub plays_recorded: usize,
    /// Songs played that this library doesn't have: their plays are kept
    /// for a pull with their own library.
    pub elsewhere: usize,
}

/// Reads the device's changes. Play statistics go into the pending list
/// (and are removed from the device); the returned changes include
/// everything still pending.
pub fn gather(device: &Device, profile: &Profile, lib: &Library) -> Result<Pulled, String> {
    let fail = |e: bettertunes_device::Error| e.to_string();
    let version = device
        .session()
        .and_then(|mut s| s.get_value("ProductVersion"))
        .map_err(fail)?
        .and_then(|v| v.as_string().map(str::to_owned))
        .unwrap_or_default();
    let mut afc = Afc::new(device.start_service(afc::SERVICE).map_err(fail)?);
    let mut pending = Pending::load(&profile.id).map_err(|e| e.to_string())?;
    let mut device_playlists = Vec::new();
    let plays_recorded;
    let major: u32 = version
        .split('.')
        .next()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if version.starts_with("1.") {
        plays_recorded = save_device_changes(&mut afc, &profile.id, lib)?;
        pending = Pending::load(&profile.id).map_err(|e| e.to_string())?;
    } else if (2..=4).contains(&major) {
        // iPhone OS 2.x–4.x: the counters in the SQLite databases. They
        // start afresh at the next sync; until then betterTunes remembers
        // what it read, so pulling again doesn't count plays twice.
        let stats = crate::iphone3::play_stats(&mut afc, lib)?;
        let before = pending.stats.clone();
        pending.record_phone(lib, &stats);
        plays_recorded = pending.stats.iter().filter(|s| !before.contains(s)).count();
    } else {
        let (playlists, phone) = crate::phone::with_database(&mut afc, |db| {
            let playlists = read_playlists(db).map_err(|e| e.to_string())?;
            let phone = crate::phone::read_library(db).map_err(|e| e.to_string())?;
            Ok((playlists, phone))
        })?;
        device_playlists = playlists;
        let before = pending.stats.clone();
        pending.record_phone(lib, &phone.stats);
        plays_recorded = pending.stats.iter().filter(|s| !before.contains(s)).count();
    }
    finish(pending, &profile.id, lib, device_playlists, plays_recorded)
}

/// Reads the changes of whichever device the profile is for: a classic iPod
/// mounted here, or an iPhone or iPod touch on USB.
pub fn gather_any(profile: &Profile, lib: &Library) -> Result<Pulled, String> {
    if let Some(pod) = crate::classic::find(&profile.id) {
        return crate::classic::gather(&pod, profile, lib);
    }
    let device = crate::push::find(&profile.id)
        .ok_or_else(|| format!("{} isn't connected", profile.name))?;
    gather(&device, profile, lib)
}

/// Saves the pending list and works out the changes, with the saved
/// On-The-Go playlists counted as playlists made on the device.
pub fn finish(
    mut pending: Pending,
    device_id: &str,
    lib: &Library,
    mut device_playlists: Vec<DevicePlaylist>,
    plays_recorded: usize,
) -> Result<Pulled, String> {
    pending.adopt(lib);
    pending.prune(lib);
    pending.save(device_id).map_err(|e| e.to_string())?;
    let elsewhere = pending.elsewhere.len();
    device_playlists.extend(pending.playlists.iter().map(|p| p.device_playlist()));
    let mut changes = pull::playlist_changes(lib, &device_playlists);
    changes.stats = pending.stats;
    Ok(Pulled {
        changes,
        plays_recorded,
        elsewhere,
    })
}

/// Adds On-The-Go playlists (the first is "On-The-Go 1") to the pending
/// list; songs already listed aren't added twice.
pub fn merge_otg(pending: &mut Pending, lists: &[Vec<u64>]) {
    for (n, tracks) in lists.iter().enumerate() {
        let name = format!("On-The-Go {}", n + 1);
        let new = PendingPlaylist::new(&name, tracks);
        match pending.playlists.iter_mut().find(|p| p.name == name) {
            Some(p) => {
                for t in new.tracks {
                    if !p.tracks.contains(&t) {
                        p.tracks.push(t);
                    }
                }
            }
            None => pending.playlists.push(new),
        }
    }
}

/// Saves what the device recorded against its current iTunesDB (play
/// counts and On-The-Go playlists) into the pending list and removes those
/// files, so the device starts afresh. Must run before a sync replaces the
/// iTunesDB, which those files refer to. Returns how many songs had plays
/// recorded.
pub fn save_device_changes(afc: &mut Afc, device_id: &str, lib: &Library) -> Result<usize, String> {
    let fail = |e: bettertunes_device::Error| e.to_string();
    let mut pending = Pending::load(device_id).map_err(|e| e.to_string())?;
    let mut recorded = 0;
    if let Some((plays, file)) = touch_plays(afc, device_id).map_err(fail)? {
        pending.record(lib, &plays);
        recorded = plays
            .values()
            .filter(|p| p.plays + p.skips > 0 || p.rating.is_some())
            .count();
        pending.save(device_id).map_err(|e| e.to_string())?;
        afc.remove(file).map_err(fail)?;
    }
    let otg = on_the_go(afc).map_err(fail)?;
    if !otg.is_empty() {
        let lists: Vec<Vec<u64>> = otg.iter().map(|(_, t)| t.clone()).collect();
        merge_otg(&mut pending, &lists);
        pending.save(device_id).map_err(|e| e.to_string())?;
        for (file, _) in &otg {
            afc.remove(file).map_err(fail)?;
        }
    }
    Ok(recorded)
}

/// On-The-Go playlists made on the device: each file and its songs.
fn on_the_go(afc: &mut Afc) -> bettertunes_device::Result<Vec<(String, Vec<u64>)>> {
    let names = afc.read_dir(ITUNES_DIR)?;
    let mut files: Vec<String> = names
        .into_iter()
        .filter(|n| n == "OTGPlaylistInfo" || n.starts_with("OTGPlaylistInfo_"))
        .collect();
    // OTGPlaylistInfo, then _1, _2, ...
    files.sort_by_key(|n| {
        n.rsplit('_')
            .next()
            .and_then(|i| i.parse::<u32>().ok())
            .unwrap_or(0)
    });
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let bad = |e: bettertunes_core::Error| bettertunes_device::Error::Protocol(e.to_string());
    let db = afc.read_file(&format!("{ITUNES_DIR}/iTunesDB"))?;
    let tracks = itunesdb::parse(&db).map_err(bad)?.tracks;
    let mut out = Vec::new();
    for name in files {
        let path = format!("{ITUNES_DIR}/{name}");
        let positions = itunesdb::parse_otg(&afc.read_file(&path)?).map_err(bad)?;
        let ids = positions
            .iter()
            .filter_map(|&i| tracks.get(i as usize).map(|t| t.dbid))
            .collect();
        out.push((path, ids));
    }
    Ok(out)
}

/// What the device recorded since the last sync, by track dbid (the
/// library persistent ID), and the file it came from: iPods' binary "Play
/// Counts", or iPhone OS 1.x's `PlayCounts.plist`. A plist that can't be
/// read is copied to `play-counts/` in the data folder before giving up.
fn touch_plays(
    afc: &mut Afc,
    device_id: &str,
) -> bettertunes_device::Result<Option<(HashMap<u64, Plays>, &'static str)>> {
    let bad = |e: bettertunes_core::Error| bettertunes_device::Error::Protocol(e.to_string());
    if afc.file_info(PLAY_COUNTS)?.is_some() {
        let counts = afc.read_file(PLAY_COUNTS)?;
        let db = afc.read_file("/iTunes_Control/iTunes/iTunesDB")?;
        let tracks = itunesdb::parse(&db).map_err(bad)?.tracks;
        let counts = itunesdb::parse_play_counts(&counts).map_err(bad)?;
        let plays = tracks
            .iter()
            .zip(counts)
            .map(|(t, p)| (t.dbid, p))
            .collect();
        return Ok(Some((plays, PLAY_COUNTS)));
    }
    if afc.file_info(PLAY_COUNTS_PLIST)?.is_none() {
        return Ok(None);
    }
    let data = afc.read_file(PLAY_COUNTS_PLIST)?;
    let now = itunesdb::mac_time(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
    );
    match pull::parse_play_counts_plist(&data, now) {
        Ok(plays) if plays.is_empty() => Ok(None),
        Ok(plays) => Ok(Some((plays, PLAY_COUNTS_PLIST))),
        Err(e) => {
            let dir = profile::data_dir().map_err(bad)?.join("play-counts");
            std::fs::create_dir_all(&dir)?;
            std::fs::write(dir.join(format!("{device_id}-unreadable.plist")), &data)?;
            Err(bad(e))
        }
    }
}

/// Ordinary playlists (not smart, not folders, not built-in) with their
/// songs as library persistent IDs. Songs that didn't come from the library
/// are left out.
///
/// iOS 9 and later keep a playlist's library ID in `sync_id` and its songs
/// as `container_item` rows. Before that (seen on 5 to 8.4.1) the library
/// ID is the `container_pid` of playlists marked `is_src_remote`, and the
/// songs are item pids packed little-endian in `container_items`.
fn read_playlists(db: &Path) -> rusqlite::Result<Vec<DevicePlaylist>> {
    use crate::phone::has;
    let conn = rusqlite::Connection::open(db)?;
    let sync_column = if has(&conn, "container", Some("sync_id")) {
        "sync_id"
    } else {
        "container_pid"
    };
    let mut filters = String::new();
    for (column, test) in [
        ("distinguished_kind", "distinguished_kind = 0"),
        ("is_hidden", "is_hidden = 0"),
        ("smart_is_folder", "smart_is_folder = 0"),
        ("smart_criteria", "smart_criteria IS NULL"),
    ] {
        if has(&conn, "container", Some(column)) {
            filters.push_str(" AND ");
            filters.push_str(test);
        }
    }
    let mut containers = conn.prepare(&format!(
        "SELECT container_pid, name, {sync_column}, is_src_remote FROM container WHERE 1{filters}"
    ))?;
    let rows: Vec<(i64, String, i64, i64)> = containers
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let packed = !has(&conn, "container_item", None) && has(&conn, "container_items", None);
    // Where each song's library ID is kept, as `phone::read_library` finds it.
    let sync_table = if has(&conn, "item_store", Some("sync_id")) {
        "item_store"
    } else {
        "item"
    };
    let sync_id = if has(&conn, sync_table, Some("sync_id")) {
        "sync_id"
    } else {
        "item_pid"
    };
    let pid_to_sync: HashMap<i64, u64> = {
        let mut q = conn.prepare(&format!(
            "SELECT item_pid, {sync_id} FROM {sync_table} WHERE {sync_id} != 0"
        ))?;
        let map = q
            .query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)))?
            .collect::<rusqlite::Result<_>>()?;
        map
    };
    let members = |pid: i64| -> rusqlite::Result<Vec<u64>> {
        if packed {
            let blob: Option<Vec<u8>> = conn
                .query_row(
                    "SELECT item_pid_data FROM container_items WHERE container_pid = ?1",
                    [pid],
                    |r| r.get(0),
                )
                .unwrap_or_default();
            return Ok(blob
                .unwrap_or_default()
                .as_chunks::<8>()
                .0
                .iter()
                .filter_map(|c| pid_to_sync.get(&i64::from_le_bytes(*c)).copied())
                .collect());
        }
        let mut q = conn.prepare_cached(
            "SELECT item_pid FROM container_item WHERE container_pid = ?1 ORDER BY position",
        )?;
        let pids = q
            .query_map([pid], |r| r.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(pids
            .into_iter()
            .filter_map(|p| pid_to_sync.get(&p).copied())
            .collect())
    };
    rows.into_iter()
        .map(|(pid, name, sync_id, remote)| {
            Ok(DevicePlaylist {
                sync_id: (remote != 0 && sync_id != 0).then_some(sync_id as u64),
                name,
                tracks: members(pid)?,
            })
        })
        .collect()
}

/// Lists the changes, then applies them: directly where iTunes is
/// installed, otherwise by saving the script.
pub fn run(
    profile: &Profile,
    lib: &Library,
    script_path: Option<PathBuf>,
    yes: bool,
    out: &mut impl Write,
) -> io::Result<ExitCode> {
    let pulled = match gather_any(profile, lib) {
        Ok(p) => p,
        Err(e) => {
            crate::note!("bt: pull failed: {e}");
            return Ok(ExitCode::FAILURE);
        }
    };
    let c = &pulled.changes;
    if pulled.elsewhere > 0 {
        writeln!(
            out,
            "{} songs played on {} aren't in this library; their plays are kept for a pull with the library they came from.",
            pulled.elsewhere, profile.name
        )?;
    }
    if pulled.plays_recorded > 0 {
        writeln!(
            out,
            "Saved play counts for {} songs from {}.",
            pulled.plays_recorded, profile.name
        )?;
    }
    if c.is_empty() {
        writeln!(out, "Nothing to bring back from {}.", profile.name)?;
        return Ok(ExitCode::SUCCESS);
    }
    describe(lib, c, out)?;
    // A Navidrome library takes the changes itself.
    if crate::navidrome::is_server_library(lib) && script_path.is_none() {
        if !yes && !confirm("Send these changes to the server?")? {
            writeln!(out, "Not sent. (Play counts stay pending for next time.)")?;
            return Ok(ExitCode::SUCCESS);
        }
        return match crate::navidrome::apply(lib, c, profile) {
            Ok(msg) => {
                writeln!(out, "{msg}")?;
                Ok(ExitCode::SUCCESS)
            }
            Err(e) => {
                crate::note!("bt: {e}");
                Ok(ExitCode::FAILURE)
            }
        };
    }
    if itunes_here() && script_path.is_none() && !yes && !confirm("Apply these changes in iTunes?")?
    {
        writeln!(
            out,
            "Not applied. (Play counts stay pending for next time.)"
        )?;
        return Ok(ExitCode::SUCCESS);
    }
    match apply(c, profile, script_path) {
        Ok(msg) => {
            writeln!(out, "{msg}")?;
            Ok(ExitCode::SUCCESS)
        }
        Err(e) => {
            crate::note!("bt: {e}");
            Ok(ExitCode::FAILURE)
        }
    }
}

fn itunes_here() -> bool {
    cfg!(target_os = "macos") && Path::new(ITUNES).exists()
}

/// Runs the script in iTunes if it's on this Mac (and no file was asked
/// for), otherwise saves it. Returns what happened.
pub fn apply(
    c: &Changes,
    profile: &Profile,
    script_path: Option<PathBuf>,
) -> Result<String, String> {
    let script = pull::script(c);
    if itunes_here() && script_path.is_none() {
        let mut child = Command::new("osascript")
            .arg("-")
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(script.as_bytes())
            .map_err(|e| e.to_string())?;
        let status = child.wait().map_err(|e| e.to_string())?;
        return if status.success() {
            Ok("Applied in iTunes.".into())
        } else {
            Err("iTunes reported a problem; see its dialog".into())
        };
    }
    let path = match script_path {
        Some(p) => p,
        None => {
            let dir = profile::data_dir()
                .map_err(|e| e.to_string())?
                .join("scripts");
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            dir.join(format!("pull-{}-{stamp}.applescript", profile.id))
        }
    };
    std::fs::write(&path, script).map_err(|e| e.to_string())?;
    Ok(format!(
        "iTunes isn't on this Mac, so the changes were saved as a script:\n    {}\n\
         Run it on the Mac with your iTunes library (double-click, or `osascript FILE`). \
         It's safe to run more than once.",
        path.display()
    ))
}

fn describe(lib: &Library, c: &Changes, out: &mut impl Write) -> io::Result<()> {
    let name = |id: &u64| {
        lib.track(*id)
            .map_or_else(|| format!("{id:016X}"), track_name)
    };
    for a in &c.additions {
        writeln!(out, "Add to \"{}\":", a.name)?;
        for t in &a.tracks {
            writeln!(out, "    + {}", name(t))?;
        }
    }
    for (playlist, tracks) in &c.new_playlists {
        writeln!(out, "New playlist \"{playlist}\" ({} songs)", tracks.len())?;
    }
    for copy in &c.copies {
        writeln!(
            out,
            "Delete the copy \"{}\" once its songs are in the original",
            copy.name
        )?;
    }
    if !c.stats.is_empty() {
        let plays: u32 = c
            .stats
            .iter()
            .filter_map(|s| {
                let id = u64::from_str_radix(&s.track, 16).ok()?;
                Some(s.play_count.saturating_sub(lib.track(id)?.play_count))
            })
            .sum();
        writeln!(
            out,
            "Update play counts and ratings of {} songs ({plays} plays)",
            c.stats.len()
        )?;
    }
    Ok(())
}

fn confirm(prompt: &str) -> io::Result<bool> {
    let answer = crate::host::get().confirm(prompt, true)?;
    answer.ok_or_else(|| io::Error::other("no terminal to ask in; pass --yes to apply"))
}
