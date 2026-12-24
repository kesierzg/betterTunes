//! What to put on a device: the user's selection, the conversion setting, and
//! the plan worked out from them.
//!
//! The selection is a union: playlists (all their tracks), artists, albums
//! and genres, or the whole library. Conversion follows iTunes' "Convert
//! higher bit rate songs to AAC": a track is re-encoded when its bit rate is
//! above the target or it is lossless; MP3 can be the target too. Formats
//! iPods can't play are always converted: FLAC and other lossless ones to
//! Apple Lossless when conversion is off, the rest (Ogg...) to AAC.

use crate::{Library, MediaKind, Playlist, Track, VideoKind};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Bit rates offered for AAC and MP3, in kbit/s.
pub const RATES: [u32; 6] = [128, 160, 192, 224, 256, 320];
/// AAC rate for lossy formats that must be converted when conversion is off.
pub const FALLBACK_KBPS: u32 = 256;

/// What a song is converted to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Encoding {
    /// Lossless still, but 16-bit at 44.1 kHz (CD quality): every device
    /// plays it, while classic iPods skip or stutter on anything higher.
    Alac16,
    /// At this many kbit/s.
    Aac(u32),
    Mp3(u32),
}

impl Encoding {
    /// kbit/s; `None` for lossless, where it depends on the song.
    pub fn kbps(self) -> Option<u32> {
        match self {
            Encoding::Alac16 => None,
            Encoding::Aac(k) | Encoding::Mp3(k) => Some(k),
        }
    }

    /// The converted file's extension.
    pub fn extension(self) -> &'static str {
        match self {
            Encoding::Mp3(_) => "mp3",
            _ => "m4a",
        }
    }

    /// The sample rate to resample to, if a song at `rate` needs it: AAC
    /// and MP3 go up to 48 kHz here, and higher rates to their base rate.
    pub fn resampled(self, rate: Option<u32>) -> Option<u32> {
        match self {
            Encoding::Alac16 => Some(44_100),
            _ => rate
                .filter(|&r| r > 48_000)
                .map(|r| if r % 44_100 == 0 { 44_100 } else { 48_000 }),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Selection {
    /// The whole library; the lists below are then ignored.
    pub everything: bool,
    pub playlists: Vec<PlaylistRef>,
    pub artists: Vec<String>,
    pub albums: Vec<AlbumRef>,
    pub genres: Vec<String>,
    /// Video files and folders to sync from outside the library (see
    /// [`crate::videos`]); any track whose file is under one of them is
    /// included.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub videos: Vec<PathBuf>,
    /// What the videos under a path are, where the user said so (otherwise
    /// it's worked out from their tags and names).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub video_kinds: BTreeMap<PathBuf, VideoKind>,
    /// Every podcast, audiobook, voice memo or ringtone in the library, by
    /// kind, besides whatever the lists above bring in.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub kinds: BTreeSet<MediaKind>,
}

/// A playlist, by persistent ID where the library has one, else by name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct PlaylistRef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persistent_id: Option<String>,
    pub name: String,
}

impl PlaylistRef {
    pub fn new(p: &Playlist) -> PlaylistRef {
        PlaylistRef {
            persistent_id: p.persistent_id.map(|id| format!("{id:016X}")),
            name: p.name.clone(),
        }
    }

    pub fn matches(&self, p: &Playlist) -> bool {
        match (&self.persistent_id, p.persistent_id) {
            (Some(id), Some(pid)) => u64::from_str_radix(id, 16) == Ok(pid),
            _ => self.name == p.name,
        }
    }

    /// The playlist in `lib`. IDs change when the library does (from iTunes
    /// to a Navidrome server, say), so when none has the ID, it's the one
    /// with exactly this name, if there's just one.
    pub fn find<'a>(&self, lib: &'a Library) -> Option<&'a Playlist> {
        let lists = || lib.playlists.iter().filter(|p| !p.is_master);
        lists().find(|p| self.matches(p)).or_else(|| {
            let mut named = lists().filter(|p| p.name == self.name);
            named.next().filter(|_| named.next().is_none())
        })
    }
}

/// An album, by name and album artist (or artist when there's none).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct AlbumRef {
    pub album: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
}

impl AlbumRef {
    pub fn matches(&self, t: &Track) -> bool {
        t.album.as_deref() == Some(&self.album)
            && self
                .artist
                .as_ref()
                .is_none_or(|a| album_artist(t) == Some(a.as_str()))
    }
}

fn album_artist(t: &Track) -> Option<&str> {
    t.album_artist.as_deref().or(t.artist.as_deref())
}

impl Selection {
    pub fn is_empty(&self) -> bool {
        !self.everything
            && self.playlists.is_empty()
            && self.artists.is_empty()
            && self.albums.is_empty()
            && self.genres.is_empty()
            && self.videos.is_empty()
            && self.kinds.is_empty()
    }

    /// Whether the track's file is under one of the chosen video paths.
    pub fn has_video(&self, t: &Track) -> bool {
        t.location
            .as_ref()
            .is_some_and(|l| self.videos.iter().any(|v| l.starts_with(v)))
    }

    /// Selected playlists that are in the library, and the references that
    /// no longer match anything.
    pub fn resolve_playlists<'a>(
        &'a self,
        lib: &'a Library,
    ) -> (Vec<&'a Playlist>, Vec<&'a PlaylistRef>) {
        let mut found = Vec::new();
        let mut missing = Vec::new();
        for r in &self.playlists {
            match r.find(lib) {
                Some(p) => found.push(p),
                None => missing.push(r),
            }
        }
        (found, missing)
    }

    /// Points the playlists chosen in another library at this one's (see
    /// [`PlaylistRef::find`]).
    pub fn relink(&mut self, lib: &Library) {
        for r in &mut self.playlists {
            if let Some(p) = r.find(lib) {
                *r = PlaylistRef::new(p);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Conversion {
    /// Copy files as they are (unplayable formats are still converted).
    #[default]
    Off,
    /// Re-encode lossless files and anything above this many kbit/s to AAC.
    Aac { kbps: u32 },
    /// The same, to MP3.
    Mp3 { kbps: u32 },
}

impl Conversion {
    /// Every setting, in the order to offer them.
    pub fn all() -> Vec<Conversion> {
        let mut all = vec![Conversion::Off];
        all.extend(RATES.iter().rev().map(|&kbps| Conversion::Aac { kbps }));
        all.extend(RATES.iter().rev().map(|&kbps| Conversion::Mp3 { kbps }));
        all
    }

    /// "lossless", "aac-256", "mp3-192".
    pub fn id(self) -> String {
        match self {
            Conversion::Off => "lossless".into(),
            Conversion::Aac { kbps } => format!("aac-{kbps}"),
            Conversion::Mp3 { kbps } => format!("mp3-{kbps}"),
        }
    }

    /// Reads an [`id`](Self::id) or what a person may type: "off",
    /// "256", "aac 256", "mp3 192k".
    pub fn parse(s: &str) -> Option<Conversion> {
        let s = s.trim().to_ascii_lowercase();
        if ["off", "lossless", "original", "alac"].contains(&s.as_str()) {
            return Some(Conversion::Off);
        }
        let (mp3, rate) = match (s.strip_prefix("mp3"), s.strip_prefix("aac")) {
            (Some(rate), _) => (true, rate),
            (_, rate) => (false, rate.unwrap_or(&s)),
        };
        let kbps = rate
            .trim_start_matches(['-', ' '])
            .trim_end_matches("kbps")
            .trim_end_matches('k')
            .trim_end()
            .parse()
            .ok()
            .filter(|k| RATES.contains(k))?;
        Some(if mp3 {
            Conversion::Mp3 { kbps }
        } else {
            Conversion::Aac { kbps }
        })
    }

    /// A few words for a menu.
    pub fn name(self) -> String {
        match self {
            Conversion::Off => "Lossless (songs as they are)".into(),
            Conversion::Aac { kbps } => format!("AAC {kbps} kbps"),
            Conversion::Mp3 { kbps } => format!("MP3 {kbps} kbps"),
        }
    }

    fn target(self) -> Option<Encoding> {
        match self {
            Conversion::Off => None,
            Conversion::Aac { kbps } => Some(Encoding::Aac(kbps)),
            Conversion::Mp3 { kbps } => Some(Encoding::Mp3(kbps)),
        }
    }
}

/// Audio formats as far as syncing cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Mp3,
    Aac,
    /// Apple Lossless, WAV, AIFF: playable, but large.
    Lossless,
    /// FairPlay-protected (.m4p): plays only on authorised devices, and
    /// Apple Music downloads not at all.
    Protected,
    Video,
    /// Audio iPods can't play, such as FLAC or Ogg.
    Unplayable,
}

impl Format {
    pub fn of(t: &Track) -> Option<Format> {
        let path = t.location.as_ref()?;
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        Some(match ext.as_str() {
            "mp3" => Format::Mp3,
            // ALAC shares the .m4a container; lossless rates are far above
            // any AAC encoding.
            "m4a" | "m4b" | "aac" => {
                let lossless_kind = t.kind.as_deref().is_some_and(|k| k.contains("Lossless"));
                if lossless_kind || t.bit_rate.is_some_and(|r| r > 500) {
                    Format::Lossless
                } else {
                    Format::Aac
                }
            }
            "wav" | "aif" | "aiff" | "aifc" => Format::Lossless,
            "m4p" => Format::Protected,
            "mp4" | "m4v" | "mov" | "mkv" | "avi" | "webm" | "wmv" | "flv" | "mpg" | "mpeg"
            | "ts" | "m2ts" | "3gp" | "ogv" => Format::Video,
            _ => Format::Unplayable,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Copy,
    Convert {
        to: Encoding,
    },
    /// A video, rewrapped or re-encoded for the device (see
    /// `transcode::prepare_video`).
    Video,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    /// Cloud or streaming track with no local file.
    NoFile,
    /// The file isn't where the library says.
    Missing,
    Protected,
    /// A ringtone that isn't an AAC file, which is all devices take.
    ToneNotAac,
    /// A voice memo or ringtone on a device that has no place for it.
    NoPlace,
}

impl Skip {
    pub fn describe(self) -> &'static str {
        match self {
            Skip::NoFile => "not downloaded (no local file)",
            Skip::Missing => "file missing",
            Skip::Protected => "DRM-protected (.m4p)",
            Skip::ToneNotAac => "ringtone isn't an AAC file (.m4r/.m4a)",
            Skip::NoPlace => "this device has nowhere to put it",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Item<'a> {
    pub track: &'a Track,
    pub action: Action,
    /// Bytes on the device: the file's size, or an estimate after conversion.
    pub size: u64,
}

#[derive(Debug, Clone, Default)]
pub struct Plan<'a> {
    pub items: Vec<Item<'a>>,
    pub skipped: Vec<(&'a Track, Skip)>,
    /// Playlists to create on the device, with only the planned tracks.
    pub playlists: Vec<(&'a Playlist, Vec<u64>)>,
    pub missing_playlists: Vec<&'a PlaylistRef>,
    /// Voice memos, for the device's Voice Memos rather than its music;
    /// always copied as they are.
    pub memos: Vec<Item<'a>>,
    /// Ringtones, for the device's tones; always copied as they are.
    pub ringtones: Vec<Item<'a>>,
}

impl<'a> Plan<'a> {
    pub fn total_size(&self) -> u64 {
        self.items
            .iter()
            .chain(&self.memos)
            .chain(&self.ringtones)
            .map(|i| i.size)
            .sum()
    }

    /// For devices with no Voice Memos or tones of their own (classic
    /// iPods): memos go with the music, as audio, and ringtones are
    /// skipped.
    pub fn memos_as_music(&mut self) {
        self.items.append(&mut self.memos);
        self.items.sort_by_cached_key(|i| sort_key(i.track));
        let tones = std::mem::take(&mut self.ringtones);
        self.skipped
            .extend(tones.into_iter().map(|i| (i.track, Skip::NoPlace)));
    }

    /// Skips the voice memos and ringtones, for devices without a place
    /// for them betterTunes can fill.
    pub fn skip_memos(&mut self) {
        let memos = std::mem::take(&mut self.memos);
        self.skipped
            .extend(memos.into_iter().map(|i| (i.track, Skip::NoPlace)));
    }

    pub fn skip_ringtones(&mut self) {
        let tones = std::mem::take(&mut self.ringtones);
        self.skipped
            .extend(tones.into_iter().map(|i| (i.track, Skip::NoPlace)));
    }

    pub fn videos(&self) -> impl Iterator<Item = &Item<'a>> {
        self.items.iter().filter(|i| i.action == Action::Video)
    }

    pub fn converted(&self) -> impl Iterator<Item = &Item<'a>> {
        self.items
            .iter()
            .filter(|i| matches!(i.action, Action::Convert { .. }))
    }
}

/// Rewrites library paths (e.g. `/Users/me` to `/Volumes/Mac/Users/me`) when
/// the library was made on another machine.
#[derive(Debug, Clone, Default)]
pub struct Remap(pub Vec<(PathBuf, PathBuf)>);

impl Remap {
    /// A path that exists here as it is (such as a video added from this
    /// computer) is left alone.
    pub fn apply(&self, path: &Path) -> PathBuf {
        if !self.0.is_empty() && path.exists() {
            return path.to_path_buf();
        }
        for (from, to) in &self.0 {
            if let Ok(rest) = path.strip_prefix(from) {
                return to.join(rest);
            }
        }
        path.to_path_buf()
    }
}

/// Works out what to put on the device. With `check_files`, tracks whose
/// file isn't there (after `remap`) are skipped.
pub fn plan<'a>(
    lib: &'a Library,
    selection: &'a Selection,
    conversion: Conversion,
    remap: &Remap,
    check_files: bool,
) -> Plan<'a> {
    let by_id: HashMap<u64, &Track> = lib.tracks.iter().map(|t| (t.persistent_id, t)).collect();
    let (playlists, missing_playlists) = if selection.everything {
        let all = lib.playlists.iter().filter(|p| p.is_user()).collect();
        (all, Vec::new())
    } else {
        selection.resolve_playlists(lib)
    };

    let mut wanted: Vec<&Track> = Vec::new();
    let mut seen = HashSet::new();
    let mut want = |t: &'a Track| {
        if seen.insert(t.persistent_id) {
            wanted.push(t);
        }
    };
    if selection.everything {
        // Videos from outside the library only through `videos`.
        lib.tracks
            .iter()
            .filter(|t| !crate::videos::is_extra(t.persistent_id) || selection.has_video(t))
            .for_each(&mut want);
    } else {
        for p in &playlists {
            p.track_ids
                .iter()
                .filter_map(|id| by_id.get(id))
                .for_each(|t| want(t));
        }
        for t in &lib.tracks {
            let artist =
                |a: &String| t.artist.as_ref() == Some(a) || t.album_artist.as_ref() == Some(a);
            if selection.has_video(t)
                || (t.video_kind.is_none() && selection.kinds.contains(&t.media))
                || selection.artists.iter().any(artist)
                || selection.albums.iter().any(|a| a.matches(t))
                || selection.genres.iter().any(|g| t.genre.as_ref() == Some(g))
            {
                want(t);
            }
        }
    }
    wanted.sort_by_cached_key(|t| sort_key(t));

    let mut plan = Plan {
        missing_playlists,
        ..Plan::default()
    };
    for t in wanted {
        let kind = if t.video_kind.is_some() {
            MediaKind::Music
        } else {
            t.media
        };
        let outcome = match kind {
            MediaKind::VoiceMemo | MediaKind::Ringtone => as_is(t, remap, check_files),
            _ => decide(t, conversion, remap, check_files),
        };
        match outcome {
            Ok((action, size)) => {
                let item = Item {
                    track: t,
                    action,
                    size,
                };
                match kind {
                    MediaKind::VoiceMemo => plan.memos.push(item),
                    MediaKind::Ringtone => plan.ringtones.push(item),
                    _ => plan.items.push(item),
                }
            }
            Err(skip) => plan.skipped.push((t, skip)),
        }
    }
    let planned: HashSet<u64> = plan.items.iter().map(|i| i.track.persistent_id).collect();
    plan.playlists = playlists
        .into_iter()
        .map(|p| {
            let ids = p
                .track_ids
                .iter()
                .copied()
                .filter(|id| planned.contains(id))
                .collect();
            (p, ids)
        })
        .collect();
    plan
}

/// What happens to one track and its size on the device, without checking
/// that its file exists.
pub fn track_outcome(t: &Track, conversion: Conversion) -> Result<(Action, u64), Skip> {
    decide(t, conversion, &Remap::default(), false)
}

fn decide(
    t: &Track,
    conversion: Conversion,
    remap: &Remap,
    check_files: bool,
) -> Result<(Action, u64), Skip> {
    let path = t.location.as_ref().ok_or(Skip::NoFile)?;
    let format = Format::of(t).unwrap_or(Format::Unplayable);
    if format == Format::Protected {
        return Err(Skip::Protected);
    }
    // A server's song (Navidrome) is downloaded when a sync needs it, so a
    // file that isn't here yet isn't missing.
    if check_files && t.remote_id.is_none() && !remap.apply(path).is_file() {
        return Err(Skip::Missing);
    }
    let action = match (format, conversion.target()) {
        (Format::Video, _) => Action::Video,
        (Format::Unplayable, None) => Action::Convert {
            to: if lossless_but_unplayable(path) {
                Encoding::Alac16
            } else {
                Encoding::Aac(FALLBACK_KBPS)
            },
        },
        (Format::Unplayable | Format::Lossless, Some(to)) => Action::Convert { to },
        (Format::Mp3 | Format::Aac, Some(to)) if t.bit_rate > to.kbps() => Action::Convert { to },
        _ => Action::Copy,
    };
    let size = match action {
        Action::Copy => t.size.unwrap_or(0),
        Action::Convert { to } => estimate_size(t, to),
        // Re-encoded videos come out around 1.5 Mbit/s; never bigger.
        Action::Video => {
            let encoded = t
                .duration_ms
                .map_or(u64::MAX, |ms| u64::from(ms) * 1500 / 8);
            t.size.unwrap_or(encoded).min(encoded)
        }
    };
    Ok((action, size))
}

/// A voice memo or ringtone: copied as it is. Ringtones must be AAC.
fn as_is(t: &Track, remap: &Remap, check_files: bool) -> Result<(Action, u64), Skip> {
    let path = t.location.as_ref().ok_or(Skip::NoFile)?;
    if check_files && t.remote_id.is_none() && !remap.apply(path).is_file() {
        return Err(Skip::Missing);
    }
    if t.media == MediaKind::Ringtone && !is_aac_tone(path) {
        return Err(Skip::ToneNotAac);
    }
    Ok((Action::Copy, t.size.unwrap_or(0)))
}

/// Lossless formats Apple's devices can't play.
fn lossless_but_unplayable(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ["flac", "ape", "wv"].contains(&e.to_ascii_lowercase().as_str()))
}

/// Whether a ringtone's file is one devices take as a tone.
pub fn is_aac_tone(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(ext.as_str(), "m4r" | "m4a")
}

/// A song's size once converted. For AAC its bit rate plus 12%: Apple's constrained VBR averages
/// about 10% above the nominal rate (measured: 1078 MB for a 976 MB nominal
/// playlist), and the container adds a little. MP3 has a constant rate.
pub fn estimate_size(t: &Track, to: Encoding) -> u64 {
    let Some(kbps) = to.kbps() else {
        // At most the size of 16-bit 44.1 kHz stereo PCM; usually ~60%.
        let raw = t.duration_ms.map(|ms| u64::from(ms) * 1411 / 8);
        return match (raw, t.size) {
            (Some(r), Some(s)) => r.min(s),
            (r, s) => r.or(s).unwrap_or(0),
        };
    };
    let percent = if matches!(to, Encoding::Mp3(_)) { 101 } else { 112 };
    match t.duration_ms {
        Some(ms) => u64::from(ms) * u64::from(kbps) / 8 * percent / 100,
        None => t.size.unwrap_or(0),
    }
}

fn sort_key(t: &Track) -> (String, String, u16, u16, String) {
    let lower = |s: Option<&str>| s.unwrap_or_default().to_lowercase();
    (
        lower(album_artist(t)),
        lower(t.album.as_deref()),
        t.disc_number.unwrap_or(0),
        t.track_number.unwrap_or(0),
        lower(t.title.as_deref()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: u64, file: &str, kbps: u32) -> Track {
        Track {
            persistent_id: id,
            title: Some(format!("t{id}")),
            artist: Some("A".into()),
            album: Some("X".into()),
            genre: Some("Pop".into()),
            duration_ms: Some(200_000),
            size: Some(u64::from(kbps) * 200_000 / 8),
            bit_rate: Some(kbps),
            location: (!file.is_empty()).then(|| PathBuf::from(file)),
            ..Track::default()
        }
    }

    fn library() -> Library {
        Library {
            tracks: vec![
                track(1, "/m/a.mp3", 320),
                track(2, "/m/b.m4a", 256),
                track(3, "/m/c.m4a", 1000),
                track(4, "/m/d.flac", 900),
                track(5, "", 256),
                track(6, "/m/f.m4p", 256),
                Track {
                    artist: Some("B".into()),
                    genre: Some("Rock".into()),
                    ..track(7, "/m/g.mp3", 128)
                },
            ],
            playlists: vec![
                Playlist {
                    name: "Library".into(),
                    is_master: true,
                    track_ids: (1..=7).collect(),
                    ..Playlist::default()
                },
                Playlist {
                    persistent_id: Some(0xAB),
                    name: "mix".into(),
                    track_ids: vec![7, 2, 5],
                    ..Playlist::default()
                },
            ],
        }
    }

    fn ids(plan: &Plan) -> Vec<u64> {
        plan.items.iter().map(|i| i.track.persistent_id).collect()
    }

    #[test]
    fn memos_and_ringtones_go_apart() {
        let mut lib = library();
        lib.tracks.push(Track {
            genre: Some("Voice Memo".into()),
            ..track(8, "/m/Voice Memos/20251019 000921.m4a", 64)
        });
        lib.tracks.push(track(9, "/m/Tones/Bell.m4r", 256));
        lib.tracks.push(track(10, "/m/Tones/Bell.mp3", 256));
        lib.tracks.push(track(11, "/m/Audiobooks/Book.m4b", 64));
        lib.tracks.push(Track {
            genre: Some("Podcast".into()),
            ..track(12, "/m/show.mp3", 64)
        });
        lib.classify();
        let kinds: Vec<MediaKind> = lib.tracks[7..].iter().map(|t| t.media).collect();
        assert_eq!(
            kinds,
            [
                MediaKind::VoiceMemo,
                MediaKind::Ringtone,
                MediaKind::Ringtone,
                MediaKind::Audiobook,
                MediaKind::Podcast
            ]
        );
        let all = Selection {
            everything: true,
            ..Selection::default()
        };
        let mut plan = plan(&lib, &all, Conversion::Off, &Remap::default(), false);
        let of = |items: &[Item]| {
            items
                .iter()
                .map(|i| i.track.persistent_id)
                .collect::<Vec<_>>()
        };
        assert_eq!(of(&plan.memos), [8]);
        assert_eq!(of(&plan.ringtones), [9]);
        assert!(plan.skipped.contains(&(&lib.tracks[9], Skip::ToneNotAac)));
        assert!(ids(&plan).contains(&11) && ids(&plan).contains(&12));
        assert!(!ids(&plan).contains(&8));
        // Classic iPods: memos join the music, ringtones are left out.
        plan.memos_as_music();
        assert!(ids(&plan).contains(&8));
        assert!(plan.ringtones.is_empty());
        // Choosing a kind brings in all of it.
        let only = Selection {
            kinds: [MediaKind::Podcast, MediaKind::Ringtone].into(),
            ..Selection::default()
        };
        let plan = super::plan(&lib, &only, Conversion::Off, &Remap::default(), false);
        assert_eq!(ids(&plan), [12]);
        assert_eq!(of(&plan.ringtones), [9]);
    }

    #[test]
    fn server_songs_not_downloaded_yet_arent_missing() {
        let local = track(1, "/nowhere/a.m4a", 256);
        let remote = Track {
            remote_id: Some("song-1".into()),
            ..track(2, "/nowhere/b.m4a", 256)
        };
        let lib = Library {
            tracks: vec![local, remote],
            ..Library::default()
        };
        let sel = Selection {
            everything: true,
            ..Selection::default()
        };
        let plan = plan(&lib, &sel, Conversion::Off, &Remap::default(), true);
        assert_eq!(ids(&plan), [2]);
        assert_eq!(plan.skipped, [(&lib.tracks[0], Skip::Missing)]);
    }

    #[test]
    fn selects_playlists_and_filters() {
        let lib = library();
        let mut sel = Selection {
            playlists: vec![PlaylistRef::new(&lib.playlists[1])],
            ..Selection::default()
        };
        let plan = plan(&lib, &sel, Conversion::Off, &Remap::default(), false);
        // Sorted by artist; the cloud-only track is skipped.
        assert_eq!(ids(&plan), [2, 7]);
        assert_eq!(plan.skipped, [(&lib.tracks[4], Skip::NoFile)]);
        assert_eq!(plan.playlists[0].1, [7, 2]);

        sel.playlists.clear();
        sel.genres.push("Rock".into());
        sel.artists.push("A".into());
        let plan = super::plan(&lib, &sel, Conversion::Off, &Remap::default(), false);
        assert_eq!(ids(&plan), [1, 2, 3, 4, 7]);
        assert!(plan.playlists.is_empty());
    }

    #[test]
    fn converts_like_itunes() {
        let lib = library();
        let sel = Selection {
            everything: true,
            ..Selection::default()
        };
        let action = |plan: &Plan, id| {
            plan.items
                .iter()
                .find(|i| i.track.persistent_id == id)
                .map(|i| i.action)
        };
        let off = plan(&lib, &sel, Conversion::Off, &Remap::default(), false);
        assert_eq!(action(&off, 1), Some(Action::Copy));
        assert_eq!(action(&off, 3), Some(Action::Copy));
        assert_eq!(action(&off, 4), Some(Action::Convert { to: Encoding::Alac16 }));
        assert_eq!(action(&off, 6), None);

        let aac = plan(
            &lib,
            &sel,
            Conversion::Aac { kbps: 256 },
            &Remap::default(),
            false,
        );
        assert_eq!(action(&aac, 1), Some(Action::Convert { to: Encoding::Aac(256) }));
        assert_eq!(action(&aac, 2), Some(Action::Copy));
        assert_eq!(action(&aac, 3), Some(Action::Convert { to: Encoding::Aac(256) }));
        assert_eq!(action(&aac, 7), Some(Action::Copy));
        let converted = aac
            .items
            .iter()
            .find(|i| i.track.persistent_id == 1)
            .unwrap();
        assert_eq!(converted.size, 7_168_000);

        let to = Conversion::Mp3 { kbps: 192 };
        let mp3 = plan(&lib, &sel, to, &Remap::default(), false);
        let made = Some(Action::Convert { to: Encoding::Mp3(192) });
        assert_eq!([1, 2, 3, 4].map(|id| action(&mp3, id)), [made; 4]);
        assert_eq!(action(&mp3, 7), Some(Action::Copy));
    }

    #[test]
    fn finds_playlists_after_the_library_changed() {
        let mut lib = library();
        let old = PlaylistRef { persistent_id: Some("00000000000000FF".into()), name: "mix".into() };
        assert_eq!(old.find(&lib).unwrap().persistent_id, Some(0xAB));
        let mut sel = Selection { playlists: vec![old.clone()], ..Selection::default() };
        sel.relink(&lib);
        assert_eq!(sel.playlists[0].persistent_id.as_deref(), Some("00000000000000AB"));
        // A renamed playlist is still found by its ID.
        lib.playlists[1].name = "renamed".into();
        assert!(sel.playlists[0].find(&lib).is_some());
        assert!(old.find(&lib).is_none());
        // Two of the name: which one was meant isn't known.
        lib.playlists[1].name = "mix".into();
        lib.playlists.push(Playlist { persistent_id: Some(0xCD), ..lib.playlists[1].clone() });
        assert!(old.find(&lib).is_none());
    }

    #[test]
    fn names_conversions() {
        for c in Conversion::all() {
            assert_eq!(Conversion::parse(&c.id()), Some(c));
        }
        assert_eq!(Conversion::parse("off"), Some(Conversion::Off));
        assert_eq!(Conversion::parse("256"), Some(Conversion::Aac { kbps: 256 }));
        assert_eq!(Conversion::parse("MP3 192k"), Some(Conversion::Mp3 { kbps: 192 }));
        for bad in ["", "mp3", "aac-100", "ogg-192"] {
            assert_eq!(Conversion::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn adds_videos_from_outside_the_library() {
        let mut lib = library();
        let outside = Track {
            persistent_id: 0xB7B7_0000_0000_0001,
            title: Some("ep 1".into()),
            location: Some(PathBuf::from("/films/show/ep 1.mkv")),
            duration_ms: Some(1_200_000),
            size: Some(900_000_000),
            ..Track::default()
        };
        lib.tracks.push(outside);
        let everything = Selection {
            everything: true,
            ..Selection::default()
        };
        let ids = |s: &Selection| {
            plan(&lib, s, Conversion::Off, &Remap::default(), false)
                .items
                .iter()
                .map(|i| (i.track.persistent_id, i.action, i.size))
                .collect::<Vec<_>>()
        };
        // Not through "everything": only through its folder.
        assert!(!ids(&everything)
            .iter()
            .any(|(id, ..)| *id == 0xB7B7_0000_0000_0001));
        let folder = Selection {
            videos: vec![PathBuf::from("/films")],
            ..Selection::default()
        };
        // Re-encoded at about 1.5 Mbit/s: 20 minutes is 225 MB.
        assert_eq!(
            ids(&folder),
            [(0xB7B7_0000_0000_0001, Action::Video, 225_000_000)]
        );
    }

    #[test]
    fn remaps_paths() {
        let remap = Remap(vec![("/Users/me".into(), "/Volumes/Mac/Users/me".into())]);
        assert_eq!(
            remap.apply(Path::new("/Users/me/Music/a.mp3")),
            Path::new("/Volumes/Mac/Users/me/Music/a.mp3")
        );
        assert_eq!(remap.apply(Path::new("/other")), Path::new("/other"));
    }
}
