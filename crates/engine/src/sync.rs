//! `bt sync`: choose what goes on each device, how it's converted, and see
//! whether it fits.

use bettertunes_core::profile::{self, Profile, Storage};
use bettertunes_core::sync::{
    self, Action, AlbumRef, Conversion, Encoding, Plan, PlaylistRef, Remap, Selection, Skip, RATES,
};
use bettertunes_core::transcode::{self, Encoder};
use bettertunes_core::{Library, MediaKind};
use bettertunes_device::{find_devices, ipod, model_name};
use clap::{Args, Subcommand};
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Mutex;

#[derive(Args)]
pub struct SyncArgs {
    /// Device to work on: UDID (or its start), FireWire GUID or name. Defaults
    /// to the connected device, or the only one set up.
    #[arg(short, long, global = true)]
    device: Option<String>,

    #[command(subcommand)]
    command: SyncCommand,
}

#[derive(Subcommand)]
enum SyncCommand {
    /// List the devices set up for syncing.
    List,
    /// Choose what goes on the device. With no options, asks interactively.
    Select(SelectArgs),
    /// Videos and songs to sync straight from files and folders, without
    /// adding them to iTunes (`bt sync music ...` is the same list).
    #[command(alias = "music", alias = "files")]
    Videos {
        #[command(subcommand)]
        action: VideosCommand,
    },
    /// The format of songs on this device: `lossless` (songs as they are),
    /// or `aac-256`, `mp3-192` and so on (128, 160, 192, 224, 256 or 320),
    /// which converts lossless songs and those above the rate. A Navidrome
    /// server does the converting if it can.
    Convert {
        #[arg(value_name = "FORMAT")]
        setting: String,
    },
    /// Whether syncing also removes songs and playlists another library put
    /// on the device that aren't chosen (`on`), or leaves them there (`off`,
    /// the default). This library's songs and playlists that aren't chosen
    /// are removed either way. The iPod touch 1G always matches the
    /// selection.
    RemoveOthers {
        #[arg(value_name = "on|off")]
        setting: String,
    },
    /// Show what would go on the device and whether it fits.
    Plan {
        /// List every song.
        #[arg(long)]
        tracks: bool,
        /// Don't check that song files exist (faster on network drives).
        #[arg(long)]
        no_check: bool,
    },
    /// Sync: put the chosen songs and playlists on the device. The iPod
    /// touch 1G is made to match the selection; other devices get what's
    /// missing and lose this library's songs and playlists that aren't
    /// chosen (and other libraries' too with `remove-others on`).
    Run {
        /// Only show what would change (classic iPods, iOS 5 and later).
        #[arg(long)]
        dry_run: bool,
    },
    /// Convert the songs that need it ahead of syncing, into the cache.
    Prepare {
        /// Conversions to run at once; defaults to the number of CPU cores.
        #[arg(short, long)]
        jobs: Option<usize>,
    },
}

#[derive(Subcommand)]
enum VideosCommand {
    /// Add video or song files, or folders (searched with their
    /// subfolders). Songs are described by their tags. What each video is
    /// comes from its tags and name ("Show.S01E08.Title.mp4"
    /// is a TV episode); `--as` says it for everything under the paths.
    Add {
        paths: Vec<PathBuf>,
        /// movie, tv, music-video or home (Home Videos).
        #[arg(long = "as", value_name = "KIND", value_parser = parse_video_kind)]
        kind: Option<bettertunes_core::VideoKind>,
    },
    /// Stop syncing these files or folders.
    Remove { paths: Vec<PathBuf> },
    /// Show the added files and folders and the videos found in them.
    List,
}

fn parse_video_kind(s: &str) -> Result<bettertunes_core::VideoKind, String> {
    bettertunes_core::VideoKind::parse(s)
        .ok_or_else(|| format!("{s:?} isn't a kind of video: use movie, tv, music-video or home"))
}

#[derive(Args)]
struct SelectArgs {
    /// Sync the whole library.
    #[arg(long, conflicts_with = "none")]
    all: bool,
    /// Clear the selection first.
    #[arg(long)]
    none: bool,
    /// Remove the named items instead of adding them.
    #[arg(long)]
    remove: bool,
    #[arg(short, long, value_name = "NAME")]
    playlist: Vec<String>,
    #[arg(long, value_name = "NAME")]
    artist: Vec<String>,
    /// Album name, optionally as "ARTIST/ALBUM".
    #[arg(long, value_name = "NAME")]
    album: Vec<String>,
    #[arg(long, value_name = "NAME")]
    genre: Vec<String>,
    /// Every track of a kind: podcasts, audiobooks, voice-memos (into the
    /// device's Voice Memos) or ringtones (into its tones).
    #[arg(long, value_name = "KIND", value_parser = parse_kind)]
    kind: Vec<MediaKind>,
}

fn parse_kind(s: &str) -> Result<MediaKind, String> {
    match MediaKind::parse(s) {
        Some(MediaKind::Music) | None => {
            Err("expected podcasts, audiobooks, voice-memos or ringtones".into())
        }
        Some(k) => Ok(k),
    }
}

impl SelectArgs {
    fn is_empty(&self) -> bool {
        !self.all
            && !self.none
            && self.playlist.is_empty()
            && self.artist.is_empty()
            && self.album.is_empty()
            && self.genre.is_empty()
            && self.kind.is_empty()
    }
}

/// Runs a `bt sync` command. `library` opens the library when needed.
pub fn run(
    args: SyncArgs,
    remap: &Remap,
    library: impl FnOnce() -> Option<Library>,
    out: &mut impl Write,
) -> io::Result<ExitCode> {
    if let SyncCommand::List = args.command {
        return list(out);
    }
    let refresh = matches!(
        args.command,
        SyncCommand::Plan { .. } | SyncCommand::Select(_)
    );
    let Some(mut profile) = resolve(args.device.as_deref(), refresh) else {
        return Ok(ExitCode::FAILURE);
    };
    if let SyncCommand::Videos { action } = &args.command {
        return videos(&mut profile, action, out);
    }
    if let SyncCommand::RemoveOthers { setting } = &args.command {
        profile.remove_others = match setting.to_ascii_lowercase().as_str() {
            "on" | "yes" | "true" => true,
            "off" | "no" | "false" => false,
            _ => {
                crate::note!("bt: say `on` or `off`");
                return Ok(ExitCode::FAILURE);
            }
        };
        save(&profile)?;
        writeln!(out, "{}: {}", profile.name, describe_others(&profile))?;
        return Ok(ExitCode::SUCCESS);
    }
    if let SyncCommand::Convert { setting } = &args.command {
        let Some(conversion) = Conversion::parse(setting) else {
            crate::note!("bt: conversion is `lossless`, or `aac-` or `mp3-` and one of {RATES:?}");
            return Ok(ExitCode::FAILURE);
        };
        profile.conversion = conversion;
        save(&profile)?;
        writeln!(out, "{}: {}", profile.name, describe_conversion(conversion))?;
        return Ok(ExitCode::SUCCESS);
    }
    let Some(mut lib) = library() else {
        return Ok(ExitCode::FAILURE);
    };
    add_videos(
        &mut lib,
        &profile.selection.videos,
        &profile.selection.video_kinds,
    );
    match args.command {
        SyncCommand::Select(sel) if sel.is_empty() => {
            if !crate::host::get().interactive() {
                crate::note!("bt: no terminal to ask in; choose with --playlist, --artist and so on");
                return Ok(ExitCode::FAILURE);
            }
            if !pick(&lib, &mut profile)? {
                return Ok(ExitCode::SUCCESS);
            }
            save(&profile)?;
            summary(&lib, &profile, remap, true, out)
        }
        SyncCommand::Select(sel) => {
            if !apply_selection(&lib, &mut profile.selection, &sel) {
                return Ok(ExitCode::FAILURE);
            }
            save(&profile)?;
            summary(&lib, &profile, remap, false, out)
        }
        SyncCommand::Plan { tracks, no_check } => {
            // Keep the fresh storage figures for planning while disconnected.
            save(&profile)?;
            let code = summary(&lib, &profile, remap, !no_check, out)?;
            if tracks {
                let plan = sync::plan(
                    &lib,
                    &profile.selection,
                    profile.conversion,
                    remap,
                    !no_check,
                );
                list_tracks(&plan, out)?;
            }
            Ok(code)
        }
        SyncCommand::Prepare { jobs } => prepare(&lib, &profile, remap, jobs, out),
        SyncCommand::Run { dry_run } => run_sync(&lib, &profile, remap, dry_run, out),
        SyncCommand::List
        | SyncCommand::Convert { .. }
        | SyncCommand::RemoveOthers { .. }
        | SyncCommand::Videos { .. } => {
            unreachable!()
        }
    }
}

/// What a sync does with songs that aren't chosen.
pub fn describe_others(profile: &Profile) -> &'static str {
    if profile.remove_others {
        "songs and playlists that aren't chosen are removed when syncing, whichever library put them there"
    } else {
        "this library's songs and playlists that aren't chosen are removed when syncing; other libraries' stay"
    }
}

pub fn save(profile: &Profile) -> io::Result<()> {
    profile.save().map_err(io::Error::other)
}

fn list(out: &mut impl Write) -> io::Result<ExitCode> {
    let profiles = Profile::all().map_err(io::Error::other)?;
    if profiles.is_empty() {
        writeln!(
            out,
            "No devices set up yet; connect one and run `bt sync select`."
        )?;
    }
    for p in profiles {
        writeln!(out, "{} ({}), {}", p.name, p.model, p.id)?;
        writeln!(out, "    {}", describe_selection(&p.selection))?;
        writeln!(out, "    {}", describe_conversion(p.conversion))?;
    }
    Ok(ExitCode::SUCCESS)
}

/// A device seen on the bus or on disk.
pub struct Seen {
    pub id: String,
    pub name: String,
    pub model: String,
    /// Reads the storage figures, which can take a while.
    pub storage: Box<dyn FnOnce() -> Option<Storage> + Send>,
}

pub fn connected() -> Vec<Seen> {
    let mut seen = Vec::new();
    for d in find_devices(|_| {}) {
        let Ok(mut session) = d.session() else {
            continue;
        };
        let mut value = |key| {
            session
                .get_value(key)
                .ok()
                .flatten()
                .and_then(|v| v.as_string().map(str::to_owned))
        };
        let product = value("ProductType").unwrap_or_default();
        let name = value("DeviceName").unwrap_or_else(|| product.clone());
        let model = model_name(&product).map_or(product, str::to_owned);
        seen.push(Seen {
            id: d.udid.clone(),
            name,
            model,
            storage: Box::new(move || {
                let (total, free, music) = d.storage().ok()?;
                Some(Storage { total, free, music })
            }),
        });
    }
    for pod in ipod::find() {
        seen.push(Seen {
            id: pod.id(),
            name: pod.name(),
            model: format!(
                "iPod ({})",
                pod.model_number.as_deref().unwrap_or("unknown model")
            ),
            storage: Box::new(move || {
                let (total, free, music) = pod.storage().ok()?;
                Some(Storage { total, free, music })
            }),
        });
    }
    seen
}

/// Finds the profile to work on, creating it for a newly seen device. With
/// `refresh`, re-reads the storage figures of a connected device.
pub fn resolve(wanted: Option<&str>, refresh: bool) -> Option<Profile> {
    let matches = |id: &str, name: &str| {
        wanted.is_none_or(|w| id.starts_with(w) || name.eq_ignore_ascii_case(w))
    };
    let mut seen: Vec<Seen> = connected()
        .into_iter()
        .filter(|s| matches(&s.id, &s.name))
        .collect();
    let profiles = Profile::all().unwrap_or_default();
    match seen.len() {
        1 => {
            let s = seen.pop().unwrap();
            let mut p = profiles
                .into_iter()
                .find(|p| p.id == s.id)
                .unwrap_or_default();
            p.id.clone_from(&s.id);
            p.name.clone_from(&s.name);
            p.model.clone_from(&s.model);
            if refresh || p.storage.is_none() {
                p.storage = (s.storage)().or(p.storage);
            }
            Some(p)
        }
        0 => {
            let mut known: Vec<_> = profiles
                .into_iter()
                .filter(|p| matches(&p.id, &p.name))
                .collect();
            if known.len() == 1 {
                return known.pop();
            }
            if known.is_empty() {
                crate::note!("bt: no matching device connected or set up (see `bt devices`)");
            } else {
                crate::note!("bt: several devices set up; pick one with --device:");
                known
                    .iter()
                    .for_each(|p| crate::note!("    {} ({})", p.name, p.id));
            }
            None
        }
        _ => {
            crate::note!("bt: several devices connected; pick one with --device:");
            seen.iter()
                .for_each(|s| crate::note!("    {} ({})", s.name, s.id));
            None
        }
    }
}

pub fn describe_conversion(c: Conversion) -> String {
    match c {
        Conversion::Off => {
            "Lossless: songs as they are (only formats the device can't play are converted)".into()
        }
        Conversion::Aac { kbps } => {
            format!("Convert lossless and higher bit rate songs to {kbps} kbps AAC")
        }
        Conversion::Mp3 { kbps } => {
            format!("Convert lossless and higher bit rate songs to {kbps} kbps MP3")
        }
    }
}

pub fn describe_selection(s: &Selection) -> String {
    if s.everything {
        return "Entire library".into();
    }
    if s.is_empty() {
        return "Nothing selected".into();
    }
    let quoted = |v: Vec<&str>| {
        v.iter()
            .map(|n| format!("\"{n}\""))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut parts = Vec::new();
    let mut part = |label: &str, names: Vec<&str>| {
        if !names.is_empty() {
            parts.push(format!("{label}: {}", quoted(names)));
        }
    };
    part(
        "playlists",
        s.playlists.iter().map(|p| p.name.as_str()).collect(),
    );
    part("artists", s.artists.iter().map(String::as_str).collect());
    part(
        "albums",
        s.albums.iter().map(|a| a.album.as_str()).collect(),
    );
    part("genres", s.genres.iter().map(String::as_str).collect());
    if !s.kinds.is_empty() {
        let kinds: Vec<String> = s
            .kinds
            .iter()
            .map(|k| format!("all {}s", k.label().to_lowercase()))
            .collect();
        parts.push(kinds.join(", "));
    }
    parts.join("; ")
}

/// Applies `select` options. Returns false (after saying why) if a name
/// isn't in the library.
fn apply_selection(lib: &Library, sel: &mut Selection, args: &SelectArgs) -> bool {
    if args.none {
        *sel = Selection::default();
    }
    if args.all {
        sel.everything = true;
    }
    let mut ok = true;
    let unknown = |kind: &str, name: &str| {
        crate::note!("bt: no {kind} named {name:?} in the library");
        false
    };
    for name in &args.playlist {
        let found = lib.find_playlists(name);
        let same_name = found.iter().all(|p| p.name == found[0].name);
        match found[..] {
            [] => ok = unknown("playlist", name),
            [p] => toggle(&mut sel.playlists, PlaylistRef::new(p), args.remove),
            _ if !same_name => {
                crate::note!("bt: {name:?} matches several playlists; use more of the name or the ID from `bt playlists`:");
                for p in &found {
                    crate::note!(
                        "    {}  {}",
                        p.persistent_id
                            .map_or_else(String::new, |id| format!("{id:016X}")),
                        p.name
                    );
                }
                ok = false;
            }
            _ => {
                crate::note!("bt: several playlists named {name:?}; adding all of them");
                found
                    .into_iter()
                    .for_each(|p| toggle(&mut sel.playlists, PlaylistRef::new(p), args.remove));
            }
        }
    }
    for name in &args.artist {
        let known = lib
            .tracks
            .iter()
            .any(|t| t.artist.as_ref() == Some(name) || t.album_artist.as_ref() == Some(name));
        if known || args.remove {
            toggle(&mut sel.artists, name.clone(), args.remove);
        } else {
            ok = unknown("artist", name);
        }
    }
    for name in &args.album {
        let album = match name.split_once('/') {
            Some((artist, album)) => AlbumRef {
                album: album.into(),
                artist: Some(artist.into()),
            },
            None => AlbumRef {
                album: name.clone(),
                artist: None,
            },
        };
        if args.remove || lib.tracks.iter().any(|t| album.matches(t)) {
            toggle(&mut sel.albums, album, args.remove);
        } else {
            ok = unknown("album", name);
        }
    }
    for name in &args.genre {
        if args.remove || lib.tracks.iter().any(|t| t.genre.as_ref() == Some(name)) {
            toggle(&mut sel.genres, name.clone(), args.remove);
        } else {
            ok = unknown("genre", name);
        }
    }
    for &kind in &args.kind {
        if args.remove {
            sel.kinds.remove(&kind);
        } else {
            if !lib.tracks.iter().any(|t| t.media == kind) {
                crate::note!(
                    "bt: the library has no {}s yet; they'll be synced when it does",
                    kind.label().to_lowercase()
                );
            }
            sel.kinds.insert(kind);
        }
    }
    if !args.playlist.is_empty()
        || !args.artist.is_empty()
        || !args.album.is_empty()
        || !args.genre.is_empty()
        || !args.kind.is_empty()
    {
        // Naming items means syncing just those.
        sel.everything = sel.everything && args.all;
    }
    ok
}

fn toggle<T: PartialEq>(list: &mut Vec<T>, item: T, remove: bool) {
    if remove {
        list.retain(|x| *x != item);
    } else if !list.contains(&item) {
        list.push(item);
    }
}

/// Asks for the conversion and the playlists. Returns false if cancelled.
fn pick(lib: &Library, profile: &mut Profile) -> io::Result<bool> {
    let host = crate::host::get();

    let all = Conversion::all();
    let options: Vec<String> = all.iter().map(|c| c.name()).collect();
    let current = all.iter().position(|c| *c == profile.conversion).unwrap_or(0);
    let Some(choice) = host.choose_one(
        "Format on this device (AAC and MP3 apply to lossless and higher bit rate songs)",
        &options,
        current,
    )?
    else {
        return Ok(false);
    };
    profile.conversion = all[choice];

    let playlists: Vec<_> = lib.playlists.iter().filter(|p| p.is_user()).collect();
    let size_of = |sel: &Selection| {
        sync::plan(lib, sel, profile.conversion, &Remap::default(), false).total_size()
    };
    let everything = Selection {
        everything: true,
        ..Selection::default()
    };
    let mut items = vec![format!(
        "Entire library ({} songs, {})",
        lib.tracks.len(),
        size(size_of(&everything))
    )];
    let mut checked = vec![profile.selection.everything];
    for p in &playlists {
        let one = Selection {
            playlists: vec![PlaylistRef::new(p)],
            ..Selection::default()
        };
        let smart = if p.is_smart { ", smart" } else { "" };
        items.push(format!(
            "{} ({} songs, {}{smart})",
            p.name,
            p.track_ids.len(),
            size(size_of(&one))
        ));
        checked.push(profile.selection.playlists.iter().any(|r| r.find(lib).is_some_and(|f| std::ptr::eq(f, *p))));
    }
    if let Some(room) = profile.room_for_music() {
        crate::note!("Room for music on {}: {}", profile.name, size(room));
    }
    let Some(chosen) =
        host.choose_many("Playlists to sync (space to toggle, enter to confirm)", &items, &checked)?
    else {
        return Ok(false);
    };
    profile.selection.everything = chosen.contains(&0);
    profile.selection.playlists = chosen
        .iter()
        .filter(|&&i| i > 0)
        .map(|&i| PlaylistRef::new(playlists[i - 1]))
        .collect();
    Ok(true)
}

fn summary(
    lib: &Library,
    profile: &Profile,
    remap: &Remap,
    check_files: bool,
    out: &mut impl Write,
) -> io::Result<ExitCode> {
    let mut plan = sync::plan(
        lib,
        &profile.selection,
        profile.conversion,
        remap,
        check_files,
    );
    if let Ok(cache) = profile::cache_dir() {
        bettertunes_core::transcode::use_prepared_sizes(&mut plan, &cache, profile.video_target());
    }
    writeln!(out, "{} ({}), {}", profile.name, profile.model, profile.id)?;
    writeln!(
        out,
        "Selection:  {}",
        describe_selection(&profile.selection)
    )?;
    writeln!(
        out,
        "Conversion: {}",
        describe_conversion(profile.conversion)
    )?;
    for r in &plan.missing_playlists {
        writeln!(
            out,
            "Warning:    playlist \"{}\" is no longer in the library",
            r.name
        )?;
    }
    let converted: Vec<_> = plan.converted().collect();
    let total = plan.total_size();
    let videos = plan.videos().count();
    let count =
        |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let what = match (plan.items.len() - videos, videos) {
        (songs, 0) => count(songs, "song", "songs"),
        (0, videos) => count(videos, "video", "videos"),
        (songs, videos) => format!(
            "{}, {}",
            count(songs, "song", "songs"),
            count(videos, "video", "videos")
        ),
    };
    writeln!(
        out,
        "Plan:       {what}, {}{}",
        size(total),
        if converted.is_empty() {
            String::new()
        } else {
            format!(
                " ({} converted, {})",
                converted.len(),
                size(converted.iter().map(|i| i.size).sum())
            )
        }
    )?;
    if !plan.playlists.is_empty() {
        let n = plan.playlists.len();
        writeln!(
            out,
            "            {n} {}",
            if n == 1 { "playlist" } else { "playlists" }
        )?;
    }
    let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
    for i in plan.items.iter().filter(|i| i.track.video_kind.is_none()) {
        if i.track.media != MediaKind::Music {
            *kinds.entry(i.track.media.label()).or_default() += 1;
        }
    }
    for (label, n) in [
        ("Voice memo", plan.memos.len()),
        ("Ringtone", plan.ringtones.len()),
    ] {
        if n > 0 {
            kinds.insert(label, n);
        }
    }
    if !kinds.is_empty() {
        let list: Vec<String> = kinds
            .iter()
            .map(|(k, n)| format!("{n} {}", k.to_lowercase()))
            .collect();
        writeln!(
            out,
            "Kinds:      {} (voice memos go into Voice Memos, ringtones into the tones)",
            list.join(", ")
        )?;
    }
    if !plan.skipped.is_empty() {
        let mut reasons: BTreeMap<&str, usize> = BTreeMap::new();
        for (_, skip) in &plan.skipped {
            *reasons.entry(skip.describe()).or_default() += 1;
        }
        let reasons: Vec<_> = reasons.iter().map(|(r, n)| format!("{n} {r}")).collect();
        writeln!(out, "Skipped:    {}", reasons.join(", "))?;
    }
    let Some(storage) = profile.storage else {
        writeln!(
            out,
            "Storage:    unknown (connect the device to check it fits)"
        )?;
        return Ok(ExitCode::SUCCESS);
    };
    let room = profile.room_for_music().unwrap_or(0);
    writeln!(
        out,
        "Device:     {} total, {} free, {} room for music{}",
        size(storage.total),
        size(storage.free),
        size(room),
        if profile.replaces_music() {
            " (a sync leaves only what's chosen: everything else on it is removed)"
        } else {
            " (songs other libraries put there stay)"
        }
    )?;
    if total <= room {
        writeln!(out, "Fits, with {} to spare.", size(room - total))?;
        return Ok(ExitCode::SUCCESS);
    }
    writeln!(out, "Does NOT fit: {} too much.", size(total - room))?;
    // Show what lower bit rates would do.
    for &kbps in RATES.iter().rev() {
        let current = match profile.conversion {
            Conversion::Aac { kbps: k } | Conversion::Mp3 { kbps: k } => k,
            Conversion::Off => u32::MAX,
        };
        if kbps >= current {
            continue;
        }
        let at = sync::plan(
            lib,
            &profile.selection,
            Conversion::Aac { kbps },
            remap,
            false,
        )
        .total_size();
        let verdict = if at <= room { "fits" } else { "too big" };
        writeln!(out, "    at {kbps} kbps AAC: {} ({verdict})", size(at))?;
    }
    Ok(ExitCode::FAILURE)
}

fn list_tracks(plan: &Plan, out: &mut impl Write) -> io::Result<()> {
    writeln!(out)?;
    for item in &plan.items {
        let action = match item.action {
            Action::Copy => "copy       ".to_owned(),
            Action::Convert { to } => match to {
                Encoding::Alac16 => "alac 16-bit".to_owned(),
                Encoding::Aac(kbps) => format!("aac {kbps:<7}"),
                Encoding::Mp3(kbps) => format!("mp3 {kbps:<7}"),
            },
            Action::Video => "video      ".to_owned(),
        };
        writeln!(
            out,
            "{action} {}  ({})",
            track_name(item.track),
            size(item.size)
        )?;
    }
    for (t, skip) in &plan.skipped {
        writeln!(out, "skip        {}  ({})", track_name(t), skip.describe())?;
    }
    Ok(())
}

fn prepare(
    lib: &Library,
    profile: &Profile,
    remap: &Remap,
    jobs: Option<usize>,
    out: &mut impl Write,
) -> io::Result<ExitCode> {
    // A server's songs (and covers) are downloaded first.
    if crate::navidrome::is_server_library(lib) {
        writeln!(out, "Downloading from the server...")?;
        for e in crate::navidrome::fetch(lib, profile, remap, &|_| {}) {
            crate::note!("bt: {e}");
        }
    }
    let plan = sync::plan(lib, &profile.selection, profile.conversion, remap, true);
    let missing = plan
        .skipped
        .iter()
        .filter(|(_, s)| *s == Skip::Missing)
        .count();
    if missing > 0 {
        crate::note!(
            "bt: {missing} song files not found (see `bt sync plan --tracks`; --remap may help)"
        );
    }
    let cache = profile::cache_dir().map_err(io::Error::other)?;
    let video_failures = crate::push::prepare_videos(
        &plan,
        &cache,
        remap,
        profile.video_target(),
        |done, total| crate::note!("[video {}/{total}]", done + 1),
    );
    for (_, e) in &video_failures {
        crate::note!("bt: {e}");
    }
    let encoders = Encoder::available();
    if encoders.is_empty() && plan.converted().next().is_some() {
        crate::note!("bt: no AAC encoder found; install ffmpeg");
        return Ok(ExitCode::FAILURE);
    }
    let (todo, cached) = transcode::jobs(&plan, &cache, remap);
    if todo.is_empty() {
        writeln!(out, "Nothing to convert ({cached} already in the cache).")?;
        return Ok(ExitCode::SUCCESS);
    }
    let threads = jobs
        .unwrap_or_else(transcode::default_threads)
        .clamp(1, todo.len());
    writeln!(
        out,
        "Converting {} songs with {}, {threads} at a time ({cached} already in the cache)",
        todo.len(),
        encoders.first().map_or_else(String::new, Encoder::describe)
    )?;
    let failures = Mutex::new(Vec::new());
    transcode::run(&todo, &encoders, threads, |n, job, result| {
        crate::note!("[{n}/{}] {}", todo.len(), track_name(job.track));
        if let Err(e) = result {
            failures.lock().unwrap().push(e);
        }
        true
    });
    let failures = failures.into_inner().unwrap();
    writeln!(
        out,
        "Converted {} songs into {}",
        todo.len() - failures.len(),
        cache.display()
    )?;
    if failures.is_empty() {
        return Ok(ExitCode::SUCCESS);
    }
    writeln!(out, "{} failed:", failures.len())?;
    for f in &failures {
        writeln!(out, "    {f}")?;
    }
    Ok(ExitCode::FAILURE)
}

fn run_sync(
    lib: &Library,
    profile: &Profile,
    remap: &Remap,
    dry_run: bool,
    out: &mut impl Write,
) -> io::Result<ExitCode> {
    if dry_run {
        let mut with = lib.clone();
        add_take_off(&mut with, profile);
        let lib = &with;
        let preview = match crate::classic::find(&profile.id) {
            Some(pod) => crate::classic::preview(&pod, lib, profile, remap),
            None => match crate::push::find(&profile.id) {
                Some(device) if crate::iphone3::handles(&device) => {
                    crate::iphone3::preview(&device, lib, profile, remap)
                }
                Some(device) => crate::phone::preview(&device, lib, profile, remap),
                None => Err(format!("{} isn't connected", profile.name)),
            },
        };
        return match preview {
            Ok(lines) => {
                for line in lines {
                    writeln!(out, "{line}")?;
                }
                if crate::classic::find(&profile.id).is_none() {
                    let plan =
                        sync::plan(lib, &profile.selection, profile.conversion, remap, false);
                    if !plan.memos.is_empty() {
                        writeln!(
                            out,
                            "{} voice memos go into Voice Memos (those there already are left).",
                            plan.memos.len()
                        )?;
                    }
                    if !plan.ringtones.is_empty() {
                        writeln!(
                            out,
                            "{} ringtones go into the device's tones.",
                            plan.ringtones.len()
                        )?;
                    }
                }
                Ok(ExitCode::SUCCESS)
            }
            Err(e) => {
                crate::note!("bt: {e} (a dry run needs a classic iPod or an iPhone or iPod touch on iPhone OS 2 or later; see `bt sync plan` otherwise)");
                Ok(ExitCode::FAILURE)
            }
        };
    }
    writeln!(
        out,
        "Syncing {} ({})",
        profile.name,
        describe_selection(&profile.selection)
    )?;
    let bar = std::sync::Mutex::new(crate::progress::Bar::new());
    let progress = |e: crate::push::Event| {
        let mut bar = bar.lock().unwrap();
        match e {
            crate::push::Event::Step(s) => bar.step(s),
            crate::push::Event::Converting { done, total } => {
                bar.update("Converting", done, total, "")
            }
            crate::push::Event::PreparingArt { done, total } => {
                bar.update("Cover art ", done, total, "")
            }
            crate::push::Event::PreparingVideo { done, total } => {
                bar.update("Videos    ", done, total, "")
            }
            crate::push::Event::Downloading { done, total } => {
                bar.update("Download  ", done, total, "")
            }
            crate::push::Event::Copying { done, total, track } => {
                bar.update("Copying   ", done + 1, total, &track_name(track))
            }
        }
    };
    let result = crate::push::sync(lib, profile, remap, &progress);
    bar.lock().unwrap().end_line();
    match result {
        Ok(r) => {
            let videos = if r.videos > 0 {
                format!(" ({} of them videos)", r.videos)
            } else {
                String::new()
            };
            writeln!(
                out,
                "Done: {} songs and videos, {} playlists on {}. Copied {}{videos} ({}), kept {}, removed {}.",
                r.songs,
                r.playlists,
                profile.name,
                r.copied,
                size(r.bytes),
                r.kept,
                r.removed
            )?;
            if r.memos + r.kept_memos > 0 {
                writeln!(
                    out,
                    "Voice memos: added {}, {} were there already.",
                    r.memos, r.kept_memos
                )?;
            }
            if r.ringtones + r.kept_ringtones + r.removed_ringtones > 0 {
                writeln!(
                    out,
                    "Ringtones: added {}, kept {}, removed {}.",
                    r.ringtones, r.kept_ringtones, r.removed_ringtones
                )?;
            }
            for f in &r.failed {
                writeln!(out, "    not synced: {f}")?;
            }
            for w in &r.warnings {
                writeln!(out, "Warning: {w}")?;
            }
            Ok(if r.failed.is_empty() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        Err(e) => {
            crate::note!("bt: sync failed: {e}");
            Ok(ExitCode::FAILURE)
        }
    }
}

/// Adds the videos from these files and folders to the library, for
/// planning and syncing.
/// Adds stand-ins for the videos to take off the device: a sync removes the
/// library's tracks that aren't chosen, and these are then such.
pub fn add_take_off(lib: &mut Library, profile: &Profile) {
    let gone: Vec<u64> = profile.take_off.iter().copied().filter(|&id| lib.track(id).is_none()).collect();
    lib.tracks.extend(gone.into_iter().map(|id| bettertunes_core::Track { persistent_id: id, ..Default::default() }));
}

pub fn add_videos(
    lib: &mut Library,
    paths: &[PathBuf],
    kinds: &std::collections::BTreeMap<PathBuf, bettertunes_core::VideoKind>,
) {
    if paths.is_empty() {
        return;
    }
    lib.tracks.extend(bettertunes_core::videos::scan(
        paths,
        kinds,
        probe_cache().as_deref(),
    ));
}

/// Where what ffprobe said about added videos is kept.
fn probe_cache() -> Option<PathBuf> {
    profile::cache_dir()
        .ok()
        .map(|d| d.join("video").join("probe.plist"))
}

fn videos(
    profile: &mut Profile,
    action: &VideosCommand,
    out: &mut impl Write,
) -> io::Result<ExitCode> {
    let selection = &mut profile.selection;
    let paths = &mut selection.videos;
    match action {
        VideosCommand::Add { paths: new, kind } => {
            for p in new {
                let p = std::path::absolute(p)?;
                if !p.is_dir() && !bettertunes_core::videos::is_video(&p) && !bettertunes_core::videos::is_audio(&p) {
                    crate::note!("bt: {} isn't a folder, a video or a song", p.display());
                    return Ok(ExitCode::FAILURE);
                }
                match kind {
                    Some(k) => {
                        selection.video_kinds.insert(p.clone(), *k);
                    }
                    None => {
                        selection.video_kinds.remove(&p);
                    }
                }
                if !paths.contains(&p) {
                    paths.push(p);
                }
            }
        }
        VideosCommand::Remove { paths: gone } => {
            for p in gone {
                let p = std::path::absolute(p)?;
                if !paths.contains(&p) {
                    crate::note!("bt: {} wasn't added", p.display());
                    return Ok(ExitCode::FAILURE);
                }
                paths.retain(|x| *x != p);
                selection.video_kinds.remove(&p);
            }
        }
        VideosCommand::List => {}
    }
    save(profile)?;
    let paths = &profile.selection.videos;
    if paths.is_empty() {
        writeln!(
            out,
            "No videos added for {}; add some with `bt sync videos add PATH`.",
            profile.name
        )?;
        return Ok(ExitCode::SUCCESS);
    }
    let kinds = &profile.selection.video_kinds;
    let found = bettertunes_core::videos::scan(paths, kinds, probe_cache().as_deref());
    for p in paths {
        let under: Vec<_> = found
            .iter()
            .filter(|t| t.location.as_ref().is_some_and(|l| l.starts_with(p)))
            .collect();
        let given = kinds
            .get(p)
            .map(|k| format!(", as {}", k.label().to_lowercase()))
            .unwrap_or_default();
        writeln!(out, "{}  ({} videos{given})", p.display(), under.len())?;
        for t in under.iter().take(30) {
            writeln!(out, "    {}", video_name(t))?;
        }
        if under.len() > 30 {
            writeln!(out, "    ... and {} more", under.len() - 30)?;
        }
    }
    let total: u64 = found.iter().filter_map(|t| t.size).sum();
    writeln!(
        out,
        "{} videos, {} before conversion",
        found.len(),
        size(total)
    )?;
    Ok(ExitCode::SUCCESS)
}

/// A video as the device will file it: "TV show: Some Show S01E08 The Episode".
pub fn video_name(t: &bettertunes_core::Track) -> String {
    let kind = t.video_kind_or_guess();
    let title = t.title.as_deref().unwrap_or("(untitled)");
    match (kind, &t.show) {
        (bettertunes_core::VideoKind::TvShow, Some(show)) => format!(
            "{}: {show} {} {title}",
            kind.label(),
            t.episode_id.as_deref().unwrap_or_default()
        ),
        (bettertunes_core::VideoKind::MusicVideo, _) => {
            format!("{}: {}", kind.label(), track_name(t))
        }
        _ => format!("{}: {title}", kind.label()),
    }
}

pub fn track_name(t: &bettertunes_core::Track) -> String {
    format!(
        "{} - {}",
        t.artist.as_deref().unwrap_or("Unknown Artist"),
        t.title.as_deref().unwrap_or("(untitled)")
    )
}

/// Decimal units, as Apple uses for storage.
pub fn size(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1e9 {
        format!("{:.2} GB", b / 1e9)
    } else {
        format!("{:.0} MB", b / 1e6)
    }
}

#[cfg(test)]
mod take_off_tests {
    use super::*;

    /// Videos to take off count as the library's own, unchosen.
    #[test]
    fn takes_off_what_was_asked() {
        let mut p = Profile::default();
        p.take_off = [5, 7].into();
        let mut lib = Library::default();
        lib.tracks.push(bettertunes_core::Track { persistent_id: 7, title: Some("kept".into()), ..Default::default() });
        add_take_off(&mut lib, &p);
        assert_eq!(lib.tracks.len(), 2);
        assert!(lib.track(5).is_some());
        assert_eq!(lib.track(7).unwrap().title.as_deref(), Some("kept"));
        p.selection.everything = true;
        let plan = sync::plan(&lib, &p.selection, p.conversion, &Remap::default(), false);
        assert!(plan.items.is_empty());
    }
}
