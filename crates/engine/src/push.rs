//! Syncing a plan onto an iPhone OS 1.x device (the iPod touch 1G): copy the
//! songs into `iTunes_Control/Music`, then replace the iTunesDB with a new,
//! signed one. iOS 5 and later go through their sync service instead
//! (`phone`), and classic iPods are disks (`classic`).
//!
//! The sync is bracketed the way iTunes (and libgpod) do it: post
//! "syncWillStart", take the lock on `/com.apple.itunes.lock_sync` after
//! asking for it with "syncLockRequest", post "syncDidStart"; at the end
//! release the lock and post "syncDidFinish", which makes the device reload
//! its library.
//!
//! Songs are stored as `F<nn>/<persistent ID>.<ext>`, so a later sync can
//! keep files that are already there with the right size.

use bettertunes_core::artwork::{self, Format};
use bettertunes_core::itunesdb::{media, Database, DbPlaylist, DbTrack};
use bettertunes_core::profile::{self, Profile};
use bettertunes_core::sync::{self, Action, Encoding, Remap, Skip};
use bettertunes_core::transcode::{self, Encoder};
use bettertunes_core::{hash58, par_map, text, Library, MediaKind, Track, VideoKind};
use bettertunes_device::afc::{self, Afc};
use bettertunes_device::{notify, Device};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MUSIC: &str = "/iTunes_Control/Music";
const DATABASE: &str = "/iTunes_Control/iTunes/iTunesDB";
const ARTWORK: &str = "/iTunes_Control/Artwork";
const LOCK_FILE: &str = "/com.apple.itunes.lock_sync";
const FOLDERS: u64 = 50;

/// Finds the connected device with `udid`. A device that was just used may
/// take a moment to be free again, so this retries briefly.
pub fn find(udid: &str) -> Option<Device> {
    for attempt in 0..4 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(700));
        }
        let found = bettertunes_device::find_devices(|_| {})
            .into_iter()
            .find(|d| d.udid == udid);
        if found.is_some() {
            return found;
        }
    }
    None
}

/// Progress reports.
pub enum Event<'a> {
    Step(&'a str),
    Converting {
        done: usize,
        total: usize,
    },
    PreparingArt {
        done: usize,
        total: usize,
    },
    PreparingVideo {
        done: usize,
        total: usize,
    },
    /// Songs downloaded from a Navidrome server.
    Downloading {
        done: usize,
        total: usize,
    },
    Copying {
        done: usize,
        total: usize,
        track: &'a Track,
    },
}

#[derive(Debug, Default)]
pub struct Report {
    pub copied: usize,
    /// Of those copied, how many were videos.
    pub videos: usize,
    pub kept: usize,
    pub removed: usize,
    pub bytes: u64,
    pub songs: usize,
    pub playlists: usize,
    /// Songs that couldn't be converted or copied, with why.
    pub failed: Vec<String>,
    pub warnings: Vec<String>,
    /// Voice memos added to Voice Memos, and ones already there.
    pub memos: usize,
    pub kept_memos: usize,
    /// Ringtones added, already there, and taken off.
    pub ringtones: usize,
    pub kept_ringtones: usize,
    pub removed_ringtones: usize,
}

/// Syncs whichever device the profile is for: a classic iPod mounted here,
/// or an iPhone or iPod touch on USB.
pub fn sync(
    lib: &Library,
    profile: &Profile,
    remap: &Remap,
    progress: &(dyn Fn(Event) + Sync),
) -> Result<Report, String> {
    // Songs from a server come down first; ones that can't are reported.
    let not_downloaded = crate::navidrome::fetch(lib, profile, remap, progress);
    let mut report = if let Some(pod) = crate::classic::find(&profile.id) {
        crate::classic::run(&pod, lib, profile, remap, progress)?
    } else {
        let device =
            find(&profile.id).ok_or_else(|| format!("{} isn't connected", profile.name))?;
        let report = run(&device, lib, profile, remap, progress)?;
        if !profile.take_off.is_empty() {
            // Done; what was added to the list meanwhile stays on it.
            if let Ok(Some(mut p)) = Profile::load(&profile.id) {
                p.take_off.retain(|id| !profile.take_off.contains(id));
                let _ = p.save();
            }
        }
        report
    };
    report.failed.extend(not_downloaded);
    Ok(report)
}

/// Voice memos into Voice Memos (iOS 5 and later) and ringtones into the
/// device's tones, after the music. What fails is added to the report.
fn put_extras(
    device: &Device,
    major: u32,
    lib: &Library,
    profile: &Profile,
    remap: &Remap,
    progress: &(dyn Fn(Event) + Sync),
    report: &mut Report,
) {
    let plan = sync::plan(lib, &profile.selection, profile.conversion, remap, true);
    if !plan.memos.is_empty() {
        if major >= 5 {
            progress(Event::Step("Adding voice memos"));
            let files: Vec<crate::media::MemoFile> = plan
                .memos
                .iter()
                .map(|i| crate::media::MemoFile {
                    path: remap.apply(i.track.location.as_ref().expect("planned memos have files")),
                    label: i.track.title.clone(),
                    pid: Some(i.track.persistent_id),
                })
                .collect();
            match crate::media::sync_memos(device, &files) {
                Ok((added, there)) => {
                    report.memos = added;
                    report.kept_memos = there;
                }
                Err(e) if e.contains("no Voice Memos database") => report.warnings.push(format!(
                    "{} voice memos weren't sent: the device has no Voice Memos list yet \
                     (record one memo on it first; iPads before iOS 12 have no Voice Memos)",
                    files.len()
                )),
                Err(e) => report.failed.push(format!("voice memos: {e}")),
            }
        } else {
            report.warnings.push(format!(
                "{} voice memos weren't sent: putting them into Voice Memos needs iOS 5 or later",
                plan.memos.len()
            ));
        }
    }
    // Tones are only touched when some are chosen: then, with
    // remove-others, the library's other tones on the device come off.
    if !plan.ringtones.is_empty() {
        let library: HashSet<u64> = lib.tracks.iter().map(|t| t.persistent_id).collect();
        progress(Event::Step("Adding ringtones"));
        match crate::tones::sync(
            device,
            &plan.ringtones,
            &library,
            profile.remove_others,
            remap,
        ) {
            Ok(o) => {
                report.ringtones = o.added;
                report.kept_ringtones = o.kept;
                report.removed_ringtones = o.removed;
                if o.added + o.removed > 0 {
                    report.warnings.push(
                        "the device may only list changed ringtones in Settings › Sounds after a restart"
                            .into(),
                    );
                }
            }
            Err(e) => report.failed.push(format!("ringtones: {e}")),
        }
    }
    for (t, skip) in &plan.skipped {
        if matches!(skip, sync::Skip::ToneNotAac) {
            report.failed.push(format!(
                "{}: {}",
                crate::sync::track_name(t),
                skip.describe()
            ));
        }
    }
}

pub fn run(
    device: &Device,
    lib: &Library,
    profile: &Profile,
    remap: &Remap,
    progress: &(dyn Fn(Event) + Sync),
) -> Result<Report, String> {
    let fail = |e: bettertunes_device::Error| e.to_string();
    // The device's videos from outside the library, scanned afresh so files
    // added to its folders since are included.
    let with_videos;
    let lib = if profile.selection.videos.is_empty() && profile.take_off.is_empty() {
        lib
    } else {
        let mut l = lib.clone();
        l.tracks
            .retain(|t| !bettertunes_core::videos::is_extra(t.persistent_id));
        crate::sync::add_videos(
            &mut l,
            &profile.selection.videos,
            &profile.selection.video_kinds,
        );
        crate::sync::add_take_off(&mut l, profile);
        with_videos = l;
        &with_videos
    };
    let (version, art_formats) = {
        let mut session = device.session().map_err(fail)?;
        let version = session
            .get_value("ProductVersion")
            .map_err(fail)?
            .and_then(|v| v.as_string().map(str::to_owned))
            .unwrap_or_default();
        let art = session
            .get_domain_value(Some("com.apple.mobile.iTunes"), Some("AlbumArt"))
            .ok()
            .flatten();
        (version, art.as_ref().map(art_formats).unwrap_or_default())
    };
    let major: u32 = version
        .split('.')
        .next()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if major >= 2 {
        let plan = sync::plan(lib, &profile.selection, profile.conversion, remap, false);
        let extras = !plan.memos.is_empty() || !plan.ringtones.is_empty();
        // Only memos or ringtones chosen: the music is left as it is.
        let mut report = if plan.items.is_empty() && extras {
            Report::default()
        } else if major >= 5 {
            // iOS 5 and later keep their library behind the sync service.
            crate::phone::run(device, &version, lib, profile, remap, progress)?
        } else {
            // The database is written to the device, compressed and signed.
            crate::iphone3::run(device, &version, lib, profile, remap, progress)?
        };
        if extras {
            put_extras(device, major, lib, profile, remap, progress, &mut report);
        }
        return Ok(report);
    }
    if major != 1 {
        return Err(format!("syncing iOS {version} isn't supported"));
    }
    let guid = firewire_guid(&device.udid).ok_or("device UDID isn't 40 hex digits")?;

    progress(Event::Step("Checking song files"));
    let mut plan = sync::plan(lib, &profile.selection, profile.conversion, remap, true);
    plan.skip_memos();
    plan.skip_ringtones();
    if plan.items.is_empty() {
        return Err("nothing chosen to sync".into());
    }
    let mut report = Report::default();
    // Like iTunes, set the device's clock from this computer's.
    if let Err(e) = device.set_clock(unix_now(), local_time_zone().as_deref()) {
        report
            .warnings
            .push(format!("couldn't set the device's clock: {e}"));
    }
    for (t, skip) in &plan.skipped {
        if *skip == Skip::Missing {
            report.failed.push(format!("{}: file not found", name(t)));
        }
    }

    // iPhone OS 1.x devices all play 640x480 Baseline.
    let target = transcode::VideoTarget::SD;
    let copies = prepare_copies(&plan, remap, target, &mut report, progress)?;
    let cache = profile::cache_dir().map_err(|e| e.to_string())?;

    // Covers are prepared before the device is touched: this can take a
    // while the first time, and the device drops connections left idle.
    let (art_cache, covers) = prepare_covers(&copies, &art_formats, &cache, remap, progress);

    let mut afc = Afc::new(device.start_service(afc::SERVICE).map_err(fail)?);
    let info = afc.device_info().map_err(fail)?;
    let free: u64 = info
        .get("FSFreeBytes")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);

    // The device is made to match the selection, so a selection that's
    // empty or wrong would quietly empty it: ask before taking off most
    // of what's there.
    {
        let wanted: HashSet<&str> = copies.iter().map(|c| c.dest.as_str()).collect();
        let there: Vec<(String, u64)> = afc
            .walk(MUSIC)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|e| Some((e.path, e.size?)))
            .collect();
        let going: Vec<&(String, u64)> = there.iter().filter(|(p, _)| !wanted.contains(p.as_str())).collect();
        if !going.is_empty() && 2 * going.len() > there.len() {
            let gb = going.iter().map(|(_, s)| s).sum::<u64>() as f64 / 1e9;
            let prompt = format!(
                "This sync takes {} of the {} songs and videos on {} off it ({gb:.2} GB){}. Go ahead?",
                going.len(),
                there.len(),
                profile.name,
                if copies.is_empty() { ", leaving it empty: nothing is selected" } else { "" },
            );
            if !crate::device::confirm(&prompt)? {
                return Err("nothing changed (`bt sync select` chooses what goes on it)".into());
            }
        }
    }
    progress(Event::Step("Starting the sync on the device"));
    let lock = begin(device, &mut afc).map_err(|e| format!("starting the sync: {e}"))?;
    if lock.is_none() {
        report.warnings.push(
            "the device's sync lock was held (left over from an interrupted sync?), so it \
             won't reload its library by itself: restart it to see the new music"
                .into(),
        );
    }
    // Play counts and On-The-Go playlists refer to the old database; keep
    // them before replacing it.
    let saved = crate::pull::save_device_changes(&mut afc, &profile.id, lib);
    if let Err(e) = saved {
        let _ = end(device, &mut afc, lock);
        return Err(format!("couldn't save the device's play counts: {e}"));
    }
    let result = (|| {
        let existing: HashMap<String, u64> = afc
            .walk(MUSIC)
            .map_err(|e| format!("listing the songs on the device: {e}"))?
            .into_iter()
            .filter_map(|e| Some((e.path, e.size?)))
            .collect();
        let wanted: HashSet<&str> = copies.iter().map(|c| c.dest.as_str()).collect();
        let reclaimable: u64 = existing
            .iter()
            .filter(|(p, _)| !wanted.contains(p.as_str()))
            .map(|(_, s)| s)
            .sum();
        let to_copy: u64 = copies
            .iter()
            .filter(|c| existing.get(&c.dest) != Some(&c.size))
            .map(|c| c.size)
            .sum();
        // Keep 200 MB free, as the fit check does.
        if to_copy + (200 << 20) > free + reclaimable {
            return Err(format!(
                "doesn't fit: {} MB to copy, {} MB free",
                to_copy >> 20,
                (free + reclaimable) >> 20
            ));
        }

        // Remove what's no longer wanted first, to make room.
        progress(Event::Step("Removing songs no longer chosen"));
        for path in existing.keys().filter(|p| !wanted.contains(p.as_str())) {
            afc.remove(path).map_err(fail)?;
            report.removed += 1;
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

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let mut tracks = Vec::new();
        let mut db_ids = HashMap::new();
        for (i, c) in copies.iter().enumerate() {
            progress(Event::Copying {
                done: i,
                total: copies.len(),
                track: c.track,
            });
            if existing.get(&c.dest) == Some(&c.size) {
                report.kept += 1;
            } else {
                let copy = |afc: &mut Afc| {
                    let f = std::fs::File::open(&c.source).map_err(|e| e.to_string())?;
                    afc.write_file(&c.dest, std::io::BufReader::new(f))
                        .map_err(fail)
                };
                let mut copied = copy(&mut afc);
                if copied.is_err() {
                    // The device may have dropped the connection; try once
                    // more on a new one.
                    if let Ok(stream) = device.start_service(afc::SERVICE) {
                        afc = Afc::new(stream);
                        copied = copy(&mut afc);
                    }
                }
                match copied {
                    Ok(n) => {
                        report.copied += 1;
                        report.bytes += n;
                    }
                    Err(e) => {
                        report.failed.push(format!("{}: {e}", name(c.track)));
                        let _ = afc.remove(&c.dest);
                        continue;
                    }
                }
            }
            let id = 100 + tracks.len() as u32;
            db_ids.insert(c.track.persistent_id, id);
            let mut t = db_track(c.track, id, &c.dest, c.size, c.converted, now);
            t.artwork = covers
                .get(&c.track.persistent_id)
                .map(|cover| (0, cover.source_size));
            tracks.push(t);
        }

        if let Some(art_cache) = &art_cache {
            progress(Event::Step("Copying cover art"));
            let (db, files) = cover_art(&art_formats, art_cache, &mut tracks, &covers);
            write_artwork(&mut afc, &device.udid, &db, &files).map_err(fail)?;
        }

        progress(Event::Step("Writing the music database"));
        let playlists = plan
            .playlists
            .iter()
            .map(|(p, ids)| DbPlaylist {
                id: p.persistent_id.unwrap_or_else(|| name_id(&p.name)),
                name: text::for_old_device(&p.name).unwrap_or_else(|| "Playlist".into()),
                tracks: ids
                    .iter()
                    .filter_map(|id| db_ids.get(id).copied())
                    .collect(),
            })
            .collect::<Vec<_>>();
        report.songs = tracks.len();
        report.playlists = playlists.len();
        let db = Database {
            id: name_id(&device.udid) ^ now,
            name: text::for_old_device(&profile.name).unwrap_or_else(|| "iPod".into()),
            tracks,
            playlists,
        };
        let mut bytes = db.to_bytes();
        hash58::sign(&mut bytes, guid);
        let tmp = format!("{DATABASE}.bettertunes");
        afc.write_file(&tmp, &bytes[..]).map_err(fail)?;
        afc.rename(&tmp, DATABASE).map_err(fail)?;
        Ok(())
    })();
    progress(Event::Step("Finishing"));
    let finished = end(device, &mut afc, lock).map_err(|e| format!("finishing the sync: {e}"));
    result?;
    finished?;
    Ok(report)
}

/// A song or video to put on the device: its file here (converted if it
/// had to be) and its path there.
pub struct Copy<'a> {
    pub track: &'a Track,
    pub source: PathBuf,
    pub dest: String,
    pub size: u64,
    pub converted: Option<Encoding>,
}

/// Converts what the plan needs converted (songs to AAC, videos to
/// `target`) and works out where each file goes on the device. Failures go
/// into the report; those songs are left out.
pub fn prepare_copies<'a>(
    plan: &sync::Plan<'a>,
    remap: &Remap,
    target: transcode::VideoTarget,
    report: &mut Report,
    progress: &(dyn Fn(Event) + Sync),
) -> Result<Vec<Copy<'a>>, String> {
    // Convert first, so the copy can't stall on the encoder.
    let cache = profile::cache_dir().map_err(|e| e.to_string())?;
    let (todo, _) = transcode::jobs(plan, &cache, remap);
    let mut not_converted = HashSet::new();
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
        for (id, e) in failures.into_inner().unwrap() {
            not_converted.insert(id);
            report.failed.push(e);
        }
    }
    for (id, e) in prepare_videos(plan, &cache, remap, target, |done, total| {
        progress(Event::PreparingVideo { done, total })
    }) {
        not_converted.insert(id);
        report.failed.push(e);
    }

    let mut copies = Vec::new();
    for item in &plan.items {
        let t = item.track;
        if not_converted.contains(&t.persistent_id) {
            continue;
        }
        let (source, converted) = match item.action {
            Action::Convert { to } => (transcode::cached_path(&cache, t, to), Some(to)),
            Action::Copy => (remap.apply(t.location.as_ref().unwrap()), None),
            Action::Video => (transcode::video_path(&cache, t, target), None),
        };
        let Ok(meta) = std::fs::metadata(&source) else {
            report.failed.push(format!("{}: file not found", name(t)));
            continue;
        };
        let ext = source
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("m4a")
            .to_ascii_lowercase();
        let dest = format!(
            "{MUSIC}/F{:02}/{:016X}.{ext}",
            t.persistent_id % FOLDERS,
            t.persistent_id
        );
        copies.push(Copy {
            track: t,
            source,
            dest,
            size: meta.len(),
            converted,
        });
    }
    Ok(copies)
}

/// Finds and renders the cover of each song to copy, in the device's
/// formats (none if it has none). Covers by persistent ID.
pub fn prepare_covers(
    copies: &[Copy],
    formats: &[Format],
    cache: &std::path::Path,
    remap: &Remap,
    progress: &(dyn Fn(Event) + Sync),
) -> (Option<artwork::Cache>, HashMap<u64, artwork::Cover>) {
    let mut covers: HashMap<u64, artwork::Cover> = HashMap::new();
    if formats.is_empty() {
        return (None, covers);
    }
    let art_cache = artwork::Cache::open(&cache.join("artwork"), formats);
    let itunes_art = itunes_artwork_dir();
    progress(Event::Step("Preparing cover art"));
    let done = AtomicUsize::new(0);
    let found = par_map(copies, |c| {
        let cover = c.track.location.as_ref().and_then(|l| {
            art_cache.prepare(
                &remap.apply(l),
                c.track.persistent_id,
                itunes_art.as_deref(),
            )
        });
        progress(Event::PreparingArt {
            done: done.fetch_add(1, Ordering::Relaxed) + 1,
            total: copies.len(),
        });
        cover
    });
    art_cache.save();
    for (c, cover) in copies.iter().zip(found) {
        if let Some(cover) = cover {
            covers.insert(c.track.persistent_id, cover);
        }
    }
    (Some(art_cache), covers)
}

/// The cover art formats a device lists under "AlbumArt": format IDs, each
/// followed by its description. Only 16-bit RGB555 ("L555") is supported,
/// and formats tied to another one (video, chapters) are left out, as iTunes
/// does.
pub fn art_formats(value: &plist::Value) -> Vec<Format> {
    let Some(list) = value.as_array() else {
        return Vec::new();
    };
    let int = |d: &plist::Dictionary, k: &str| {
        d.get(k)
            .and_then(plist::Value::as_unsigned_integer)
            .unwrap_or(0) as u32
    };
    list.iter()
        .filter_map(plist::Value::as_dictionary)
        .filter(|d| d.get("PixelFormat").and_then(plist::Value::as_string) == Some("4C353535"))
        .filter(|d| !d.contains_key("AssociatedFormat"))
        .map(|d| {
            let color = d
                .get("BackColor")
                .and_then(plist::Value::as_string)
                .unwrap_or("00000000");
            let color = u32::from_str_radix(color, 16).unwrap_or(0).to_be_bytes();
            Format {
                id: int(d, "FormatId"),
                width: int(d, "RenderWidth"),
                height: int(d, "RenderHeight"),
                inset: int(d, "TopInset"),
                twiddled: int(d, "PixelOrder") == 1,
                background: color,
                row_alignment: int(d, "RowBytesAlignment").max(1),
                offset_alignment: int(d, "OffsetAlignment").max(1),
                rgb565: false,
            }
        })
        .filter(|f| f.width > 2 * f.inset && f.height > 2 * f.inset)
        .collect()
}

/// Prepares the plan's videos that aren't cached yet, one at a time
/// (ffmpeg uses every core on its own). Returns the ones that failed.
pub fn prepare_videos(
    plan: &sync::Plan,
    cache: &std::path::Path,
    remap: &Remap,
    target: transcode::VideoTarget,
    mut progress: impl FnMut(usize, usize),
) -> Vec<(u64, String)> {
    let (videos, _) = transcode::video_jobs(plan, cache, remap, target);
    let mut failed = Vec::new();
    for (i, job) in videos.iter().enumerate() {
        progress(i, videos.len());
        if let Err(e) = transcode::prepare_video(&job.source, &job.dest, target) {
            failed.push((job.track.persistent_id, format!("{}: {e}", name(job.track))));
        }
    }
    failed
}

/// Builds the ArtworkDB and ithmb files from prepared covers, one image
/// per distinct cover, and links the tracks to them.
pub fn cover_art(
    formats: &[Format],
    cache: &artwork::Cache,
    tracks: &mut [DbTrack],
    covers: &HashMap<u64, artwork::Cover>,
) -> (Vec<u8>, Vec<(String, Vec<u8>)>) {
    let mut distinct: Vec<(&artwork::Cover, u64)> = Vec::new();
    let mut index_of: HashMap<&str, usize> = HashMap::new();
    let mut image_of = vec![None; tracks.len()];
    for (i, t) in tracks.iter().enumerate() {
        let Some(cover) = covers.get(&t.dbid) else {
            continue;
        };
        let index = *index_of.entry(&cover.fingerprint).or_insert_with(|| {
            distinct.push((cover, t.dbid));
            distinct.len() - 1
        });
        image_of[i] = Some(index);
    }
    let rendered = par_map(&distinct, |(cover, _)| cache.rendered(&cover.fingerprint));
    let mut images = Vec::new();
    let mut pixels = Vec::new();
    let mut id_of = vec![None; distinct.len()];
    for (index, (r, (cover, song))) in rendered.into_iter().zip(&distinct).enumerate() {
        if let Some(r) = r {
            let id = 100 + images.len() as u32;
            id_of[index] = Some((id, cover.source_size));
            images.push(artwork::Image {
                id,
                song: *song,
                source_size: cover.source_size,
            });
            pixels.push(r);
        }
    }
    for (t, image) in tracks.iter_mut().zip(image_of) {
        t.artwork = image.and_then(|i| id_of[i]);
    }
    artwork::build(formats, &images, &pixels)
}

/// An ArtworkDB and its ithmb files (name, contents).
pub type ArtworkFiles = (Vec<u8>, Vec<(String, Vec<u8>)>);

/// Covers for `tracks` added to the ArtworkDB `old` (or a new one), in
/// ithmb files numbered after the highest of `names` (the Artwork folder's
/// files), so what's there stays. Links the tracks to their images; returns
/// the new ArtworkDB and the files to write, or `None` with no covers.
/// `flag`: 1 on iPhone OS devices, 2 on iPods.
pub fn added_covers(
    formats: &[Format],
    cache: &artwork::Cache,
    tracks: &mut [DbTrack],
    covers: &HashMap<u64, artwork::Cover>,
    old: Option<&[u8]>,
    names: &[String],
    flag: u8,
) -> Result<Option<ArtworkFiles>, String> {
    let first_id = old.and_then(artwork::next_image_id).unwrap_or(100).max(100);
    let file_index = names
        .iter()
        .filter_map(|n| {
            n.strip_suffix(".ithmb")?
                .rsplit('_')
                .next()?
                .parse::<u32>()
                .ok()
        })
        .max()
        .map_or(1, |n| n + 1);
    let mut distinct: Vec<(&artwork::Cover, u64)> = Vec::new();
    let mut index_of: HashMap<&str, usize> = HashMap::new();
    let mut image_of = vec![None; tracks.len()];
    for (i, t) in tracks.iter().enumerate() {
        if let Some(cover) = covers.get(&t.dbid) {
            let index = *index_of.entry(&cover.fingerprint).or_insert_with(|| {
                distinct.push((cover, t.dbid));
                distinct.len() - 1
            });
            image_of[i] = Some(index);
        }
    }
    let rendered = par_map(&distinct, |(cover, _)| cache.rendered(&cover.fingerprint));
    let mut images = Vec::new();
    let mut pixels = Vec::new();
    let mut id_of = vec![None; distinct.len()];
    for (index, (r, (cover, song))) in rendered.into_iter().zip(&distinct).enumerate() {
        if let Some(r) = r {
            let id = first_id + images.len() as u32;
            id_of[index] = Some((id, cover.source_size));
            images.push(artwork::Image {
                id,
                song: *song,
                source_size: cover.source_size,
            });
            pixels.push(r);
        }
    }
    for (t, image) in tracks.iter_mut().zip(image_of) {
        t.artwork = image.and_then(|i| id_of[i]);
    }
    if images.is_empty() {
        return Ok(None);
    }
    let (new_db, files) = artwork::build_with(formats, &images, &pixels, file_index, flag);
    let db = match old {
        Some(old) => artwork::append(old, &new_db).map_err(|e| e.to_string())?,
        None => new_db,
    };
    Ok(Some((db, files)))
}

/// Uploads the artwork files, skipping those the device already has: same
/// fingerprint as last sent (remembered per device) and same size there.
pub fn write_artwork(
    afc: &mut Afc,
    udid: &str,
    db: &[u8],
    files: &[(String, Vec<u8>)],
) -> bettertunes_device::Result<()> {
    if afc.file_info(ARTWORK)?.is_none() {
        afc.make_dir(ARTWORK)?;
    }
    let record = profile::data_dir()
        .ok()
        .map(|d| d.join("artwork").join(format!("{udid}.plist")));
    let mut sent: HashMap<String, String> = record
        .as_ref()
        .and_then(|p| plist::from_file(p).ok())
        .unwrap_or_default();
    for (name, data) in files {
        let path = format!("{ARTWORK}/{name}");
        let print = artwork::fingerprint(data);
        let on_device = afc
            .file_info(&path)?
            .and_then(|i| i.get("st_size").and_then(|s| s.parse::<usize>().ok()));
        if sent.get(name) == Some(&print) && on_device == Some(data.len()) {
            continue;
        }
        sent.remove(name);
        afc.write_file(&path, &data[..])?;
        sent.insert(name.clone(), print);
    }
    sent.retain(|name, _| files.iter().any(|(n, _)| n == name));
    if let Some(path) = record {
        // Only a speed-up: a lost record just means sending again.
        let _ = std::fs::create_dir_all(path.parent().unwrap());
        let _ = plist::to_file_xml(&path, &sent);
    }
    let keep: HashSet<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
    for name in afc.read_dir(ARTWORK)? {
        if name.ends_with(".ithmb") && !keep.contains(name.as_str()) {
            afc.remove(&format!("{ARTWORK}/{name}"))?;
        }
    }
    let tmp = format!("{ARTWORK}/ArtworkDB.bettertunes");
    afc.write_file(&tmp, db)?;
    afc.rename(&tmp, &format!("{ARTWORK}/ArtworkDB"))
}

/// Announces the sync and takes the sync lock on
/// `/com.apple.itunes.lock_sync`, as iTunes does. Holding it is what shows
/// "Sync in progress" on the device and makes the music player reload its
/// library afterwards. A lock left behind by an interrupted sync stays held
/// until the device restarts; after 5 seconds the sync goes ahead without
/// it (returning `None`), and the device then needs a restart to show the
/// new music.
pub fn begin(device: &Device, afc: &mut Afc) -> bettertunes_device::Result<Option<u64>> {
    notify::post(device, notify::SYNC_WILL_START)?;
    let handle = afc.open_rw(LOCK_FILE)?;
    notify::post(device, notify::SYNC_LOCK_REQUEST)?;
    let mut locked = false;
    for _ in 0..25 {
        if afc.lock(handle, true)? {
            locked = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    notify::post(device, notify::SYNC_DID_START)?;
    if locked {
        Ok(Some(handle))
    } else {
        afc.close(handle)?;
        Ok(None)
    }
}

pub fn end(
    device: &Device,
    afc: &mut Afc,
    lock: Option<u64>,
) -> bettertunes_device::Result<()> {
    if let Some(lock) = lock {
        afc.lock(lock, false)?;
        afc.close(lock)?;
    }
    notify::post(device, notify::SYNC_DID_FINISH)
}

/// iTunes' "Album Artwork" folder, next to the library chosen with `bt
/// library` (or the usual one), for covers songs don't carry themselves.
pub fn itunes_artwork_dir() -> Option<PathBuf> {
    let library = profile::Settings::load().ok().and_then(|s| s.library);
    let folder = match library {
        Some(p) if p.is_dir() => p,
        Some(p) => p.parent()?.to_path_buf(),
        None => PathBuf::from(std::env::var_os("HOME")?).join("Music/iTunes"),
    };
    let dir = folder.join("Album Artwork");
    dir.is_dir().then_some(dir)
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// This computer's time zone as an Olson name ("Europe/Warsaw"): from `TZ`,
/// or where `/etc/localtime` points (macOS and most Linux systems).
pub fn local_time_zone() -> Option<String> {
    if let Ok(tz) = std::env::var("TZ") {
        let tz = tz.trim_start_matches(':');
        if tz.contains('/') && !tz.starts_with('/') {
            return Some(tz.to_owned());
        }
    }
    let target = std::fs::read_link("/etc/localtime").ok()?;
    let target = target.to_string_lossy();
    let (_, zone) = target.split_once("zoneinfo/")?;
    Some(zone.to_owned())
}

/// On iPhone OS devices the FireWire GUID is the first 8 bytes of the UDID.
fn firewire_guid(udid: &str) -> Option<[u8; 8]> {
    let mut guid = [0u8; 8];
    for (i, b) in guid.iter_mut().enumerate() {
        *b = u8::from_str_radix(udid.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    (udid.len() == 40).then_some(guid)
}

pub fn db_track(
    t: &Track,
    id: u32,
    dest: &str,
    size: u64,
    converted: Option<Encoding>,
    now: u64,
) -> DbTrack {
    let ext = dest.rsplit('.').next().unwrap_or_default();
    let video = matches!(ext, "m4v" | "mp4" | "mov");
    let tv = video && t.video_kind_or_guess() == VideoKind::TvShow;
    let kind = match (ext, converted) {
        _ if video => "MPEG-4 video file",
        ("mp3", _) => "MPEG audio file",
        ("wav", _) => "WAV audio file",
        ("aif" | "aiff", _) => "AIFF audio file",
        (_, Some(Encoding::Alac16)) => "Apple Lossless audio file",
        (_, None) if t.bit_rate.is_some_and(|r| r > 500) => "Apple Lossless audio file",
        _ => "AAC audio file",
    };
    let sample_rate = converted
        .and_then(|to| to.resampled(t.sample_rate))
        .or(t.sample_rate)
        .unwrap_or(44_100);
    DbTrack {
        id,
        dbid: t.persistent_id,
        // Without the original name the song would be blank in lists.
        title: shown(&t.title).or_else(|| t.title.as_ref().map(|_| "Untitled".into())),
        // An episode without them is listed under its show, as iTunes does.
        artist: shown(&t.artist).or_else(|| tv.then(|| shown(&t.show)).flatten()),
        album: shown(&t.album).or_else(|| {
            let show = tv.then(|| shown(&t.show)).flatten()?;
            Some(match t.season {
                Some(s) => format!("{show}, Season {s}"),
                None => show,
            })
        }),
        album_artist: shown(&t.album_artist),
        genre: shown(&t.genre),
        composer: shown(&t.composer),
        kind: Some(kind.into()),
        location: dest.replace('/', ":"),
        size: size.min(u64::from(u32::MAX)) as u32,
        length_ms: t.duration_ms.unwrap_or(0),
        track_number: t.track_number.map_or(0, u32::from),
        track_count: t.track_count.map_or(0, u32::from),
        disc_number: t.disc_number.map_or(0, u32::from),
        disc_count: t.disc_count.map_or(0, u32::from),
        year: t.year.unwrap_or(0),
        bit_rate: match converted {
            // Lossless: what the file came to.
            Some(Encoding::Alac16) => t
                .duration_ms
                .filter(|&ms| ms > 0)
                .map_or(0, |ms| (size * 8 / u64::from(ms)) as u32),
            _ => converted.and_then(Encoding::kbps).or(t.bit_rate).unwrap_or(0),
        },
        sample_rate,
        added: now,
        artwork: None,
        // iPhone OS 1.x and classic iPods have no Home Videos; those count
        // as movies.
        media_type: match (video, t.video_kind_or_guess()) {
            // Voice memos, where they get here (classic iPods), are audio.
            (false, _) => match t.media {
                MediaKind::Podcast => media::PODCAST,
                MediaKind::Audiobook => media::AUDIOBOOK,
                _ => media::AUDIO,
            },
            (true, VideoKind::MusicVideo) => media::MUSIC_VIDEO,
            (true, VideoKind::TvShow) => media::TV_SHOW,
            (true, VideoKind::Movie | VideoKind::HomeVideo) => media::MOVIE,
        },
        rating: t.rating.unwrap_or(0),
        show: tv.then(|| shown(&t.show)).flatten(),
        episode_id: tv.then(|| t.episode_id.clone()).flatten(),
        season: if tv { t.season.unwrap_or(0) } else { 0 },
        episode: if tv { t.episode.unwrap_or(0) } else { 0 },
        description: video.then(|| shown(&t.description)).flatten(),
    }
}

/// Text as iPhone OS 1.x can draw it: symbols its fonts lack replaced or
/// removed.
fn shown(s: &Option<String>) -> Option<String> {
    s.as_deref().and_then(text::for_old_device)
}

/// A stable 64-bit ID from a name (FNV-1a), for playlists without one.
pub fn name_id(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn name(t: &Track) -> String {
    crate::sync::track_name(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_the_firewire_guid_from_the_udid() {
        assert_eq!(
            firewire_guid("0123456789abcdef0123456789abcdef01234567"),
            Some([0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef])
        );
        assert_eq!(firewire_guid("00008000-0011223344556677"), None);
    }

    #[test]
    fn reads_the_devices_art_formats() {
        let xml = br#"<plist version="1.0"><array>
            <string>3001</string><dict><key>FormatId</key><integer>3001</integer>
              <key>PixelFormat</key><string>4C353535</string><key>PixelOrder</key><integer>1</integer>
              <key>RenderWidth</key><integer>256</integer><key>RenderHeight</key><integer>256</integer>
              <key>TopInset</key><integer>1</integer><key>BackColor</key><string>00000000</string>
              <key>RowBytesAlignment</key><integer>16</integer><key>OffsetAlignment</key><integer>4096</integer></dict>
            <string>3006</string><dict><key>FormatId</key><integer>3006</integer>
              <key>PixelFormat</key><string>4C353535</string><key>BackColor</key><string>FFFFFFFF</string>
              <key>RenderWidth</key><integer>55</integer><key>RenderHeight</key><integer>55</integer></dict>
            <string>3007</string><dict><key>FormatId</key><integer>3007</integer><key>AssociatedFormat</key><integer>2</integer>
              <key>PixelFormat</key><string>4C353535</string><key>RenderWidth</key><integer>88</integer><key>RenderHeight</key><integer>88</integer></dict>
            <string>1019</string><dict><key>FormatId</key><integer>1019</integer><key>PixelFormat</key><string>4C353635</string>
              <key>RenderWidth</key><integer>320</integer><key>RenderHeight</key><integer>320</integer></dict>
          </array></plist>"#;
        let formats = art_formats(&plist::from_bytes(xml).unwrap());
        assert_eq!(
            formats.iter().map(|f| f.id).collect::<Vec<_>>(),
            [3001, 3006]
        );
        assert!(formats[0].twiddled && formats[0].inset == 1);
        assert_eq!(formats[1].background, [255; 4]);
    }

    #[test]
    fn describes_tracks_for_the_database() {
        let t = Track {
            persistent_id: 0xAB,
            title: Some("Gila".into()),
            duration_ms: Some(300_000),
            bit_rate: Some(1411),
            sample_rate: Some(96_000),
            ..Track::default()
        };
        let d = db_track(
            &t,
            100,
            "/iTunes_Control/Music/F21/00000000000000AB.m4a",
            9_000_000,
            Some(Encoding::Aac(256)),
            0,
        );
        assert_eq!(d.location, ":iTunes_Control:Music:F21:00000000000000AB.m4a");
        assert_eq!((d.bit_rate, d.sample_rate), (256, 48_000));
        assert_eq!(d.kind.as_deref(), Some("AAC audio file"));
        let wav = db_track(&t, 101, "/x/a.wav", 1, None, 0);
        assert_eq!(
            (wav.kind.as_deref(), wav.sample_rate),
            (Some("WAV audio file"), 96_000)
        );
    }
}
