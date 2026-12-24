//! Syncing classic iPods, the ones that show up as a disk with an
//! `iPod_Control` folder (up to the 5th generation, the iPod video, and the
//! first nanos; later models sign their database, which isn't supported).
//!
//! The sync changes the database that's there instead of replacing it
//! (`itunesdb::update`): songs and playlists already on the iPod, with
//! everything iTunes recorded about them, stay exactly as they were. Chosen
//! songs that aren't on it yet are copied and added; chosen playlists are
//! written, replacing ones of the same name. Songs and playlists put there
//! from this library (its persistent IDs) that aren't chosen are removed;
//! with the profile's `remove-others` on, so are copies of the library's
//! songs that another library put there. Songs the library doesn't know
//! are never touched.
//!
//! Songs already on the iPod are recognised by persistent ID, or, for ones
//! an older iTunes put there under other IDs, by title, artist, album and
//! length.
//!
//! The play counts and On-The-Go playlists the iPod recorded are saved for
//! `bt pull` and folded into the database. Before each write the old
//! iTunesDB and ArtworkDB are copied to `backups/` in betterTunes' data
//! folder.
//!
//! The video iPod also gets covers (appended to its ArtworkDB, in new ithmb
//! files) and videos.

use crate::pull::Pulled;
use crate::push::{db_track, name_id, Event, Report};
use crate::sync::track_name;
use bettertunes_core::artwork::{self, Format};
use bettertunes_core::itunesdb::{self, Database, DbPlaylist, DbTrack, Update};
use bettertunes_core::profile::{self, Profile};
use bettertunes_core::pull::{Pending, PhoneStats, Plays, Seen};
use bettertunes_core::sync::{self, Action, Encoding, Remap, Skip};
use bettertunes_core::transcode::{self, Encoder};
use bettertunes_core::{par_map, text, Library, Track};
use bettertunes_device::ipod::{self, Ipod};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

const ITUNES: &str = "iPod_Control/iTunes";
const MUSIC: &str = "iPod_Control/Music";
const ARTWORK: &str = "iPod_Control/Artwork";
const PLAY_COUNTS: &str = "Play Counts";

/// The mounted iPod set up as `id`.
pub fn find(id: &str) -> Option<Ipod> {
    ipod::find().into_iter().find(|p| p.id() == id)
}

/// What an iPod model can take.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Generation {
    /// Music only, no covers (3rd generation and the like).
    Music,
    /// The iPod video (5th generation): covers and videos too.
    Video,
    /// Signs its database (iPod classic, nano 3rd generation and later).
    Signed,
}

impl Generation {
    /// From SysInfo's model number ("M9244", or "xA147" on later models).
    pub fn of(model: Option<&str>) -> Generation {
        let Some(m) = model.filter(|m| m.len() >= 4) else {
            return Generation::Music;
        };
        let last = &m[m.len() - 4..];
        const VIDEO: [&str; 10] = [
            "A002", "A003", "A146", "A147", "A444", "A446", "A448", "A450", "A452", "A664",
        ];
        if VIDEO.contains(&last) {
            Generation::Video
        } else if last.starts_with(['B', 'C', 'D']) {
            Generation::Signed
        } else {
            Generation::Music
        }
    }
}

/// The iPod's database, with its songs matched to the library.
struct OnIpod {
    bytes: Option<Vec<u8>>,
    db: Database,
    /// Library persistent ID of each database track ID, where known.
    lib_of: HashMap<u32, u64>,
}

impl OnIpod {
    fn read(pod: &Ipod, lib: &Library) -> Result<OnIpod, String> {
        let path = pod.database_path();
        let bytes = match std::fs::read(&path) {
            Ok(b) => Some(b),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("reading {}: {e}", path.display())),
        };
        let db = match &bytes {
            Some(b) => {
                if itunesdb::is_signed(b) {
                    return Err("this iPod signs its database, which betterTunes can't do".into());
                }
                itunesdb::parse(b).map_err(|e| format!("reading the iPod's database: {e}"))?
            }
            None => Database {
                id: name_id(&pod.id()) ^ crate::push::unix_now(),
                name: text::for_old_device(&pod.name()).unwrap_or_else(|| "iPod".into()),
                ..Database::default()
            },
        };
        let lib_of = match_tracks(&db.tracks, lib);
        Ok(OnIpod { bytes, db, lib_of })
    }

    /// The file of a track in the database.
    fn file(&self, pod: &Ipod, t: &DbTrack) -> PathBuf {
        let relative = t.location.trim_start_matches(':').replace(':', "/");
        pod.mount_point.join(relative)
    }

    /// Plays recorded since the database was written, by track ID.
    fn play_counts(&self, pod: &Ipod) -> Result<HashMap<u32, Plays>, String> {
        let path = pod.mount_point.join(ITUNES).join(PLAY_COUNTS);
        let data = match std::fs::read(&path) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(HashMap::new()),
            Err(e) => return Err(format!("reading {}: {e}", path.display())),
        };
        let counts = itunesdb::parse_play_counts(&data).map_err(|e| e.to_string())?;
        Ok(self
            .db
            .tracks
            .iter()
            .zip(counts)
            .map(|(t, p)| (t.id, p))
            .collect())
    }

    /// On-The-Go playlists: each file and its songs (library IDs).
    fn on_the_go(&self, pod: &Ipod) -> Vec<(PathBuf, Vec<u64>)> {
        let dir = pod.mount_point.join(ITUNES);
        let mut files: Vec<String> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n == "OTGPlaylistInfo" || n.starts_with("OTGPlaylistInfo_"))
            .collect();
        files.sort_by_key(|n| {
            n.rsplit('_')
                .next()
                .and_then(|i| i.parse::<u32>().ok())
                .unwrap_or(0)
        });
        files
            .into_iter()
            .filter_map(|name| {
                let path = dir.join(name);
                let positions = itunesdb::parse_otg(&std::fs::read(&path).ok()?).ok()?;
                let ids = positions
                    .iter()
                    .filter_map(|&i| self.db.tracks.get(i as usize))
                    .filter_map(|t| self.lib_of.get(&t.id).copied())
                    .collect();
                Some((path, ids))
            })
            .collect()
    }

    /// Records the iPod's play counts and On-The-Go playlists in the pending
    /// list. Counts already recorded by an earlier pull aren't added again.
    fn record(&self, pod: &Ipod, pending: &mut Pending, lib: &Library) -> Result<usize, String> {
        let counts = self.play_counts(pod)?;
        let mut stats = HashMap::new();
        for t in &self.db.tracks {
            let Some(&id) = self.lib_of.get(&t.id) else {
                continue;
            };
            // The rating the database had is the library's, as far as the
            // iPod knows; only a different one is news.
            pending.seen.entry(format!("{id:016X}")).or_insert(Seen {
                rating: t.rating,
                ..Seen::default()
            });
            let p = counts.get(&t.id).copied().unwrap_or_default();
            stats.insert(
                id,
                PhoneStats {
                    plays_recent: p.plays,
                    skips_recent: p.skips,
                    rating: p.rating.unwrap_or(t.rating),
                    last_played: p.last_played,
                },
            );
        }
        let before = pending.stats.clone();
        pending.record_phone(lib, &stats);
        let lists: Vec<Vec<u64>> = self.on_the_go(pod).into_iter().map(|(_, t)| t).collect();
        crate::pull::merge_otg(pending, &lists);
        Ok(pending.stats.iter().filter(|s| !before.contains(s)).count())
    }
}

/// Library persistent IDs of the database's tracks: by ID, else by title,
/// artist, album and a length within two seconds.
fn match_tracks(tracks: &[DbTrack], lib: &Library) -> HashMap<u32, u64> {
    let key = |title: &Option<String>, artist: &Option<String>, album: &Option<String>| {
        let k = |s: &Option<String>| s.as_deref().unwrap_or_default().trim().to_lowercase();
        (k(title), k(artist), k(album))
    };
    let mut by_key: HashMap<_, Vec<&Track>> = HashMap::new();
    for t in &lib.tracks {
        by_key
            .entry(key(&t.title, &t.artist, &t.album))
            .or_default()
            .push(t);
    }
    let mut claimed = HashSet::new();
    let mut out = HashMap::new();
    for t in tracks {
        if lib.track(t.dbid).is_some() && claimed.insert(t.dbid) {
            out.insert(t.id, t.dbid);
        }
    }
    let unmatched: Vec<&DbTrack> = tracks.iter().filter(|t| !out.contains_key(&t.id)).collect();
    for t in unmatched {
        // Titles on the iPod may have been simplified for its font.
        let candidates = by_key.get(&key(&t.title, &t.artist, &t.album));
        let found = candidates.into_iter().flatten().find(|l| {
            !claimed.contains(&l.persistent_id)
                && l.duration_ms
                    .is_none_or(|d| d.abs_diff(t.length_ms) <= 2000)
        });
        if let Some(l) = found {
            claimed.insert(l.persistent_id);
            out.insert(t.id, l.persistent_id);
        }
    }
    out
}

/// What a sync will do.
struct Changes<'a> {
    /// Chosen songs not on the iPod.
    add: Vec<&'a sync::Item<'a>>,
    /// Database tracks to remove.
    remove: Vec<u32>,
    /// Playlists of the library not chosen, to remove (by database ID).
    remove_playlists: HashSet<u64>,
    /// Songs on the iPod that stay although not chosen.
    others: usize,
    /// Database ID of each chosen song already there.
    present: HashMap<u64, u32>,
}

/// The library's songs and playlists that aren't chosen are to be
/// removed: with `remove`, also copies of its songs another library put
/// there; songs the library doesn't have always stay.
fn changes<'a>(plan: &'a sync::Plan<'a>, on: &OnIpod, lib: &Library, remove: bool) -> Changes<'a> {
    let present: HashMap<u64, u32> = on.lib_of.iter().map(|(&db, &id)| (id, db)).collect();
    let planned: HashSet<u64> = plan.items.iter().map(|i| i.track.persistent_id).collect();
    let add = plan
        .items
        .iter()
        .filter(|i| !present.contains_key(&i.track.persistent_id))
        .collect();
    let not_chosen: Vec<u32> = on
        .db
        .tracks
        .iter()
        .filter(|t| on.lib_of.get(&t.id).is_none_or(|id| !planned.contains(id)))
        .map(|t| t.id)
        .collect();
    // Put there from this library: the song's ID is the library's.
    let ours: HashSet<u32> = on
        .db
        .tracks
        .iter()
        .filter(|t| lib.track(t.dbid).is_some())
        .map(|t| t.id)
        .collect();
    let remove_tracks: Vec<u32> = not_chosen
        .iter()
        .copied()
        .filter(|t| on.lib_of.contains_key(t) && (remove || ours.contains(t)))
        .collect();
    let others = not_chosen.len() - remove_tracks.len();
    let chosen: HashSet<&str> = plan
        .playlists
        .iter()
        .map(|(p, _)| p.name.as_str())
        .collect();
    let mut remove_playlists = HashSet::new();
    for p in on.db.playlists.iter().skip(1) {
        let of_library = lib.playlists.iter().any(|l| {
            l.is_user() && (l.persistent_id == Some(p.id) || (remove && l.name == p.name))
        });
        if of_library && !chosen.contains(p.name.as_str()) {
            remove_playlists.insert(p.id);
        }
    }
    Changes {
        add,
        remove: remove_tracks,
        remove_playlists,
        others,
        present,
    }
}

/// The plan for the iPod: what the model can't take is left out, with a
/// note why.
fn plan_for<'a>(
    pod: &Ipod,
    lib: &'a Library,
    profile: &'a Profile,
    remap: &Remap,
    check: bool,
    notes: &mut Vec<String>,
) -> Result<(sync::Plan<'a>, Generation), String> {
    let generation = Generation::of(pod.model_number.as_deref());
    if generation == Generation::Signed {
        return Err(
            "this iPod model signs its database (iPod classic, nano 3rd generation and later), which isn't supported yet"
                .into(),
        );
    }
    let mut plan = sync::plan(lib, &profile.selection, profile.conversion, remap, check);
    // Classic iPods have no Voice Memos list or ringtones of their own.
    plan.memos_as_music();
    let hi_res = lossless_to_16_bit(&mut plan, remap);
    if hi_res > 0 {
        notes.push(format!(
            "{hi_res} lossless songs above 16-bit or 44.1 kHz are made 16-bit 44.1 kHz Apple Lossless: classic iPods skip or stutter on them otherwise"
        ));
    }
    if generation != Generation::Video {
        let before = plan.items.len();
        plan.items.retain(|i| i.action != Action::Video);
        if plan.items.len() < before {
            notes.push(format!(
                "{} videos were left out: this iPod doesn't play video",
                before - plan.items.len()
            ));
        }
    }
    Ok((plan, generation))
}

/// Lossless songs copied as they are but above CD quality (16-bit,
/// 44.1 kHz), which old iPods skip or play badly, are converted to 16-bit
/// 44.1 kHz Apple Lossless instead.
/// Returns how many. The file's own header says, where it can be read;
/// else the library's sample rate.
fn lossless_to_16_bit(plan: &mut sync::Plan, remap: &Remap) -> usize {
    let mut changed = 0;
    for item in &mut plan.items {
        if item.action != Action::Copy
            || sync::Format::of(item.track) != Some(sync::Format::Lossless)
        {
            continue;
        }
        let header = item
            .track
            .location
            .as_ref()
            .and_then(|l| transcode::pcm_format(&remap.apply(l)));
        let (bits, rate) = match header {
            Some((bits, rate)) => (bits, rate),
            None => (16, item.track.sample_rate.unwrap_or(44_100)),
        };
        if bits > 16 || rate > 44_100 {
            item.action = Action::Convert {
                to: Encoding::Alac16,
            };
            item.size = sync::estimate_size(item.track, Encoding::Alac16);
            changed += 1;
        }
    }
    changed
}

/// What a sync would change, without changing anything.
pub fn preview(
    pod: &Ipod,
    lib: &Library,
    profile: &Profile,
    remap: &Remap,
) -> Result<Vec<String>, String> {
    let mut lines = Vec::new();
    let (plan, _) = plan_for(pod, lib, profile, remap, false, &mut lines)?;
    let on = OnIpod::read(pod, lib)?;
    let c = changes(&plan, &on, lib, profile.remove_others);
    if on.bytes.is_none() {
        lines.push("The iPod has no music database yet; a new one will be made.".into());
    }
    let unmatched = on.db.tracks.len() - on.lib_of.len();
    lines.push(format!(
        "{} songs on the iPod, {} of them found in the library.",
        on.db.tracks.len(),
        on.lib_of.len()
    ));
    if c.add.is_empty() {
        lines.push("No songs to add.".into());
    } else {
        lines.push(format!("Add {} songs:", c.add.len()));
        for i in c.add.iter().take(20) {
            lines.push(format!("    + {}", track_name(i.track)));
        }
        if c.add.len() > 20 {
            lines.push(format!("    ... and {} more", c.add.len() - 20));
        }
    }
    for (p, _) in &plan.playlists {
        lines.push(format!("Write playlist \"{}\"", p.name));
    }
    if !c.remove.is_empty() {
        lines.push(format!(
            "Remove {} songs that aren't chosen",
            c.remove.len()
        ));
    }
    for p in on
        .db
        .playlists
        .iter()
        .filter(|p| c.remove_playlists.contains(&p.id))
    {
        lines.push(format!("Remove playlist \"{}\"", p.name));
    }
    if c.others > 0 {
        lines.push(format!(
            "{} songs that aren't chosen stay{}.",
            c.others,
            if profile.remove_others {
                " (the library doesn't have them)"
            } else {
                " (another library put them there; `bt sync remove-others on` removes those the library has too)"
            }
        ));
    }
    if unmatched > 0 && !profile.remove_others {
        lines.push(format!(
            "{unmatched} songs on the iPod aren't in the library; they're kept."
        ));
    }
    Ok(lines)
}

/// Reads the iPod's play counts and On-The-Go playlists for `bt pull`,
/// without changing the iPod.
pub fn gather(pod: &Ipod, profile: &Profile, lib: &Library) -> Result<Pulled, String> {
    let on = OnIpod::read(pod, lib)?;
    let mut pending = Pending::load(&profile.id).map_err(|e| e.to_string())?;
    let plays_recorded = on.record(pod, &mut pending, lib)?;
    crate::pull::finish(pending, &profile.id, lib, Vec::new(), plays_recorded)
}

pub fn run(
    pod: &Ipod,
    lib: &Library,
    profile: &Profile,
    remap: &Remap,
    progress: &(dyn Fn(Event) + Sync),
) -> Result<Report, String> {
    let mut report = Report::default();
    progress(Event::Step("Checking song files"));
    let (plan, generation) = plan_for(pod, lib, profile, remap, true, &mut report.warnings)?;
    if plan.items.is_empty() {
        return Err("nothing chosen to sync".into());
    }
    for (t, skip) in &plan.skipped {
        if *skip == Skip::Missing {
            report
                .failed
                .push(format!("{}: file not found", track_name(t)));
        }
    }
    progress(Event::Step("Reading the iPod's music database"));
    let on = OnIpod::read(pod, lib)?;
    let c = changes(&plan, &on, lib, profile.remove_others);

    // Convert and prepare what's new.
    let cache = profile::cache_dir().map_err(|e| e.to_string())?;
    let new: HashSet<u64> = c.add.iter().map(|i| i.track.persistent_id).collect();
    let mut failed: HashSet<u64> = HashSet::new();
    let (mut todo, _) = transcode::jobs(&plan, &cache, remap);
    todo.retain(|j| new.contains(&j.track.persistent_id));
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
            failed.insert(id);
            report.failed.push(e);
        }
    }
    let mut video_plan = plan.clone();
    video_plan
        .items
        .retain(|i| new.contains(&i.track.persistent_id));
    for (id, e) in crate::push::prepare_videos(
        &video_plan,
        &cache,
        remap,
        transcode::VideoTarget::SD,
        |done, total| progress(Event::PreparingVideo { done, total }),
    ) {
        failed.insert(id);
        report.failed.push(e);
    }

    // Where each new song goes.
    let music = pod.mount_point.join(MUSIC);
    let mut folders: Vec<String> = std::fs::read_dir(&music)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.len() == 3 && n.starts_with('F') && n[1..].parse::<u8>().is_ok())
        .collect();
    if folders.is_empty() {
        folders = (0..20).map(|n| format!("F{n:02}")).collect();
    }
    folders.sort();
    struct Copy<'a> {
        track: &'a Track,
        source: PathBuf,
        /// Relative to the mount point.
        dest: String,
        size: u64,
        converted: Option<Encoding>,
    }
    let mut copies = Vec::new();
    for item in &c.add {
        let t = item.track;
        if failed.contains(&t.persistent_id) {
            continue;
        }
        let (source, converted) = match item.action {
            Action::Convert { to } => (transcode::cached_path(&cache, t, to), Some(to)),
            Action::Copy => (remap.apply(t.location.as_ref().unwrap()), None),
            Action::Video => (
                transcode::video_path(&cache, t, transcode::VideoTarget::SD),
                None,
            ),
        };
        let Ok(meta) = std::fs::metadata(&source) else {
            report
                .failed
                .push(format!("{}: file not found", track_name(t)));
            continue;
        };
        let ext = source
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("m4a")
            .to_ascii_lowercase();
        let folder = &folders[(t.persistent_id % folders.len() as u64) as usize];
        copies.push(Copy {
            track: t,
            source,
            dest: format!("{MUSIC}/{folder}/{:016X}.{ext}", t.persistent_id),
            size: meta.len(),
            converted,
        });
    }

    // Does it fit? Keep 200 MB free, as the plan does.
    let removed_files: Vec<PathBuf> = on
        .db
        .tracks
        .iter()
        .filter(|t| c.remove.contains(&t.id))
        .map(|t| on.file(pod, t))
        .collect();
    let freed: u64 = removed_files
        .iter()
        .filter_map(|f| std::fs::metadata(f).ok())
        .map(|m| m.len())
        .sum();
    let (_, free, _) = pod.storage().map_err(|e| e.to_string())?;
    let needed: u64 = copies.iter().map(|c| c.size).sum();
    if needed + (200 << 20) > free + freed {
        return Err(format!(
            "doesn't fit: {} MB to copy, {} MB free",
            needed >> 20,
            (free + freed) >> 20
        ));
    }

    // Covers for the new songs, on the video iPod.
    let formats = Format::video_ipod();
    let art_cache = (generation == Generation::Video)
        .then(|| artwork::Cache::open(&cache.join("artwork"), &formats));
    let mut covers: HashMap<u64, artwork::Cover> = HashMap::new();
    if let Some(art_cache) = &art_cache {
        progress(Event::Step("Preparing cover art"));
        let itunes_art = crate::push::itunes_artwork_dir();
        let done = AtomicUsize::new(0);
        let found = par_map(&copies, |c| {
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
    }

    // Keep what the iPod recorded before touching it.
    let mut pending = Pending::load(&profile.id).map_err(|e| e.to_string())?;
    let plays = on.play_counts(pod)?;
    on.record(pod, &mut pending, lib)?;
    pending.save(&profile.id).map_err(|e| e.to_string())?;
    let otg_files: Vec<PathBuf> = on.on_the_go(pod).into_iter().map(|(f, _)| f).collect();

    // Copy the songs.
    let now = crate::push::unix_now();
    let mut next_id = itunesdb::next_track_id(&on.db);
    let mut added: Vec<DbTrack> = Vec::new();
    let mut db_ids: HashMap<u64, u32> = c.present.clone();
    for (i, copy) in copies.iter().enumerate() {
        progress(Event::Copying {
            done: i,
            total: copies.len(),
            track: copy.track,
        });
        let dest = pod.mount_point.join(&copy.dest);
        let result = std::fs::create_dir_all(dest.parent().unwrap())
            .and_then(|()| std::fs::copy(&copy.source, &dest));
        match result {
            Ok(n) => {
                report.copied += 1;
                report.bytes += n;
            }
            Err(e) => {
                report
                    .failed
                    .push(format!("{}: {e}", track_name(copy.track)));
                let _ = std::fs::remove_file(&dest);
                if e.raw_os_error() == Some(libc::ENOSPC) {
                    break;
                }
                continue;
            }
        }
        let mut t = db_track(
            copy.track,
            next_id,
            &format!("/{}", copy.dest),
            copy.size,
            copy.converted,
            now,
        );
        t.artwork = covers
            .get(&copy.track.persistent_id)
            .map(|cover| (0, cover.source_size));
        db_ids.insert(copy.track.persistent_id, next_id);
        next_id += 1;
        added.push(t);
    }

    let backup = backup(pod).map_err(|e| format!("backing up the iPod's database: {e}"))?;
    if let Some(art_cache) = art_cache.as_ref().filter(|_| !covers.is_empty()) {
        progress(Event::Step("Writing cover art"));
        write_covers(pod, &formats, art_cache, &mut added, &covers)
            .map_err(|e| format!("writing cover art: {e}"))?;
    }

    progress(Event::Step("Writing the music database"));
    let mut remove_playlists = c.remove_playlists.clone();
    let mut playlists = Vec::new();
    for (p, ids) in &plan.playlists {
        let name = text::for_old_device(&p.name).unwrap_or_else(|| "Playlist".into());
        // An older copy of it, under the original or the simplified name.
        for old in on.db.playlists.iter().skip(1) {
            if old.name == p.name || old.name == name || Some(old.id) == p.persistent_id {
                remove_playlists.insert(old.id);
            }
        }
        playlists.push(DbPlaylist {
            id: p.persistent_id.unwrap_or_else(|| name_id(&p.name)),
            name,
            tracks: ids
                .iter()
                .filter_map(|id| db_ids.get(id).copied())
                .collect(),
        });
    }
    report.removed = c.remove.len();
    report.kept = c.present.len();
    report.songs = on.db.tracks.len() - c.remove.len() + added.len();
    report.playlists = playlists.len();
    let update = Update {
        add: added,
        remove: c.remove.iter().copied().collect(),
        playlists,
        remove_playlists,
        plays,
    };
    let bytes = match &on.bytes {
        Some(old) => itunesdb::update(old, &update).map_err(|e| e.to_string())?,
        None => {
            let db = Database {
                tracks: update.add,
                playlists: update.playlists,
                ..on.db
            };
            db.to_bytes()
        }
    };
    let path = pod.database_path();
    let tmp = path.with_extension("bettertunes");
    std::fs::write(&tmp, &bytes).map_err(|e| e.to_string())?;
    // The counts are in the new database now; the iPod starts afresh.
    let _ = std::fs::remove_file(pod.mount_point.join(ITUNES).join(PLAY_COUNTS));
    for f in &otg_files {
        let _ = std::fs::remove_file(f);
    }
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    pending.phone_counters_reset();
    if let Err(e) = pending.save(&profile.id) {
        report
            .warnings
            .push(format!("couldn't save the play counts: {e}"));
    }
    for f in &removed_files {
        let _ = std::fs::remove_file(f);
    }
    // SAFETY: sync() has no preconditions.
    unsafe { libc::sync() };
    report.warnings.push(format!(
        "eject the iPod before unplugging it (the old database is in {})",
        backup.display()
    ));
    Ok(report)
}

/// Copies the iPod's iTunesDB and ArtworkDB into the data folder, keeping
/// the last ten backups.
fn backup(pod: &Ipod) -> std::io::Result<PathBuf> {
    let root = profile::data_dir()
        .map_err(std::io::Error::other)?
        .join("backups")
        .join(pod.id());
    let dir = root.join(crate::push::unix_now().to_string());
    std::fs::create_dir_all(&dir)?;
    for file in [
        pod.database_path(),
        pod.mount_point.join(ARTWORK).join("ArtworkDB"),
    ] {
        if file.is_file() {
            std::fs::copy(&file, dir.join(file.file_name().unwrap()))?;
        }
    }
    let mut all: Vec<PathBuf> = std::fs::read_dir(&root)?
        .flatten()
        .map(|e| e.path())
        .collect();
    all.sort();
    let old = all.len().saturating_sub(10);
    for d in &all[..old] {
        let _ = std::fs::remove_dir_all(d);
    }
    Ok(dir)
}

/// Adds the new songs' covers to the ArtworkDB, in ithmb files of their
/// own, and links the tracks to them.
fn write_covers(
    pod: &Ipod,
    formats: &[Format],
    cache: &artwork::Cache,
    tracks: &mut [DbTrack],
    covers: &HashMap<u64, artwork::Cover>,
) -> Result<(), String> {
    let dir = pod.mount_point.join(ARTWORK);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let db_path = dir.join("ArtworkDB");
    let old = std::fs::read(&db_path).ok();
    let names: Vec<String> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    let Some((db, files)) =
        crate::push::added_covers(formats, cache, tracks, covers, old.as_deref(), &names, 2)?
    else {
        return Ok(());
    };
    for (name, data) in &files {
        std::fs::write(dir.join(name), data).map_err(|e| e.to_string())?;
    }
    let tmp = dir.join("ArtworkDB.bettertunes");
    std::fs::write(&tmp, db).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &db_path).map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_models_apart() {
        assert_eq!(Generation::of(Some("M9244")), Generation::Music);
        assert_eq!(Generation::of(Some("xA147")), Generation::Video);
        assert_eq!(Generation::of(Some("MA450")), Generation::Video);
        assert_eq!(Generation::of(Some("xB029")), Generation::Signed);
        assert_eq!(Generation::of(None), Generation::Music);
    }

    #[test]
    fn matches_songs_put_there_by_an_older_itunes() {
        let lib = Library {
            tracks: vec![
                Track {
                    persistent_id: 1,
                    title: Some("Gila".into()),
                    artist: Some("Beach House".into()),
                    album: Some("Devotion".into()),
                    duration_ms: Some(300_000),
                    ..Track::default()
                },
                Track {
                    persistent_id: 2,
                    title: Some("Other".into()),
                    ..Track::default()
                },
            ],
            playlists: Vec::new(),
        };
        let on_ipod = |id, dbid, title: &str, length_ms| DbTrack {
            id,
            dbid,
            title: Some(title.into()),
            artist: Some("beach house".into()),
            album: Some("Devotion".into()),
            length_ms,
            ..DbTrack::default()
        };
        let tracks = [
            on_ipod(100, 0xDEAD, "Gila", 300_900),
            on_ipod(101, 2, "whatever", 0),
            on_ipod(102, 0xBEEF, "Gila", 100_000),
        ];
        let m = match_tracks(&tracks, &lib);
        assert_eq!(m.get(&100), Some(&1));
        assert_eq!(m.get(&101), Some(&2));
        // Too different a length, and the library song is taken anyway.
        assert_eq!(m.get(&102), None);
    }

    /// A whole sync onto a folder laid out like a 3rd generation iPod that
    /// iTunes filled: its song stays, a new one is added beside it.
    #[test]
    fn syncs_onto_an_ipod_folder() {
        let dir = std::env::temp_dir().join(format!("bt-classic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mount = dir.join("POD");
        std::fs::create_dir_all(mount.join("iPod_Control/iTunes")).unwrap();
        std::fs::create_dir_all(mount.join("iPod_Control/Music/F00")).unwrap();
        std::fs::create_dir_all(mount.join("iPod_Control/Device")).unwrap();
        std::fs::write(
            mount.join("iPod_Control/Device/SysInfo"),
            "ModelNumStr: M9244\n",
        )
        .unwrap();
        std::fs::write(mount.join("iPod_Control/Music/F00/ABCD.mp3"), b"old song").unwrap();
        let existing = Database {
            id: 7,
            name: "POD".into(),
            tracks: vec![DbTrack {
                id: 52,
                dbid: 0x1234,
                title: Some("Old".into()),
                location: ":iPod_Control:Music:F00:ABCD.mp3".into(),
                size: 8,
                ..DbTrack::default()
            }],
            playlists: Vec::new(),
        };
        std::fs::write(
            mount.join("iPod_Control/iTunes/iTunesDB"),
            existing.to_bytes(),
        )
        .unwrap();
        let song = dir.join("new.mp3");
        std::fs::write(&song, vec![0xFF; 1000]).unwrap();
        let lib = Library {
            tracks: vec![Track {
                persistent_id: 0xABC,
                title: Some("New".into()),
                location: Some(song),
                bit_rate: Some(128),
                ..Track::default()
            }],
            playlists: Vec::new(),
        };
        let pod = ipod::at(&mount).unwrap();
        let profile = Profile {
            id: format!("test-classic-{}", std::process::id()),
            selection: sync::Selection {
                everything: true,
                ..sync::Selection::default()
            },
            ..Profile::default()
        };
        let preview = preview(&pod, &lib, &profile, &Remap::default()).unwrap();
        assert!(preview.iter().any(|l| l == "Add 1 songs:"), "{preview:?}");
        let r = match run(&pod, &lib, &profile, &Remap::default(), &|_| {}) {
            Ok(r) => r,
            // Not enough room where the tests run: nothing was changed.
            Err(e) if e.starts_with("doesn't fit") => return,
            Err(e) => panic!("{e}"),
        };
        assert_eq!((r.copied, r.songs), (1, 2), "{r:?}");
        let db = itunesdb::parse(&std::fs::read(pod.database_path()).unwrap()).unwrap();
        assert_eq!(db.tracks[0].id, 52);
        assert_eq!(db.tracks[1].title.as_deref(), Some("New"));
        let file = mount.join(
            db.tracks[1]
                .location
                .trim_start_matches(':')
                .replace(':', "/"),
        );
        assert_eq!(std::fs::metadata(file).unwrap().len(), 1000);
        assert!(mount.join("iPod_Control/Music/F00/ABCD.mp3").exists());
        // Played on the iPod since: the counts go into the database, the
        // file goes, and syncing again copies nothing.
        let mut counts = b"mhdp".to_vec();
        for v in [0x60u32, 0x10, 2] {
            counts.extend(v.to_le_bytes());
        }
        counts.resize(0x60, 0);
        for v in [0u32, 0, 0, 0, 4, 3_900_000_000, 0, 0] {
            counts.extend(v.to_le_bytes());
        }
        let counts_path = mount.join("iPod_Control/iTunes/Play Counts");
        std::fs::write(&counts_path, counts).unwrap();
        let r = run(&pod, &lib, &profile, &Remap::default(), &|_| {}).unwrap();
        assert_eq!((r.copied, r.kept, r.songs), (0, 1, 2));
        assert!(!counts_path.exists());
        let bytes = std::fs::read(pod.database_path()).unwrap();
        let mhit = bytes
            .windows(4)
            .enumerate()
            .filter(|(_, w)| *w == b"mhit")
            .map(|(i, _)| i)
            .nth(1)
            .unwrap();
        assert_eq!(
            u32::from_le_bytes(bytes[mhit + 0x50..mhit + 0x54].try_into().unwrap()),
            4
        );
        let pending = Pending::load(&profile.id).unwrap();
        assert_eq!(pending.stats.len(), 1);
        assert_eq!(pending.stats[0].play_count, 4);
        let _ = Pending::default().save(&profile.id);
        if let Ok(d) = profile::data_dir() {
            let _ = std::fs::remove_dir_all(d.join("backups").join(pod.id()));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
