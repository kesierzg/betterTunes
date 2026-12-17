//! The iTunesDB of classic iPods and iPhone OS 1.x devices: written for
//! syncing, read back for checking.
//!
//! Every record starts with a four-letter tag, its header length and (for
//! most) its total length, little-endian. The writer produces the layout of
//! iTunes 7.4 (database version 0x19), the oldest iTunes the iPod touch 1G
//! accepts, following libgpod's writer:
//!
//! ```text
//! mhbd                      database (header 244)
//!   mhsd type 1             track list
//!     mhlt                  count
//!       mhit, mhod...       track (header 0x248) and its strings
//!   mhsd type 3, type 2     playlists (3 is the "podcast" copy, with episodes
//!                           grouped by show in the Podcasts playlist)
//!     mhlp                  count
//!       mhyp, mhod...       playlist: name, view settings, and in the master
//!                           playlist the sorted indexes (mhod 52) and jump
//!                           tables (mhod 53)
//!         mhip, mhod 100    item: track ID and position
//! ```
//!
//! Strings (mhod) are UTF-16LE. Times are seconds since 1904.
//!
//! Classic iPods keep the database iTunes last wrote; [`update`] changes it
//! in place: records that stay are kept byte for byte, new ones are added
//! in this layout, so nothing iTunes knew about is lost.

use crate::pull::Plays;
use crate::{Error, Result};
use std::collections::{HashMap, HashSet};

pub const VERSION: u32 = 0x19;
const MHIT_HEADER: usize = 0x248;

/// Seconds between 1904 (Mac epoch) and 1970.
const MAC_EPOCH_OFFSET: u64 = 2_082_844_800;

pub mod mhod {
    pub const TITLE: u32 = 1;
    pub const LOCATION: u32 = 2;
    pub const ALBUM: u32 = 3;
    pub const ARTIST: u32 = 4;
    pub const GENRE: u32 = 5;
    pub const KIND: u32 = 6;
    pub const COMPOSER: u32 = 12;
    pub const DESCRIPTION: u32 = 14;
    pub const TV_SHOW: u32 = 19;
    pub const TV_EPISODE: u32 = 20;
    pub const ALBUM_ARTIST: u32 = 22;
    pub const LIBRARY_INDEX: u32 = 52;
    pub const LIBRARY_JUMP_TABLE: u32 = 53;
    /// Playlist view settings, or an item's position.
    pub const PLAYLIST: u32 = 100;
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct DbTrack {
    /// Unique within the database; playlists refer to tracks by it.
    pub id: u32,
    /// 64-bit ID; betterTunes uses the iTunes persistent ID.
    pub dbid: u64,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub genre: Option<String>,
    pub composer: Option<String>,
    /// E.g. "AAC audio file".
    pub kind: Option<String>,
    /// On the device, colon-separated: ":iTunes_Control:Music:F00:X.m4a".
    pub location: String,
    pub size: u32,
    pub length_ms: u32,
    pub track_number: u32,
    pub track_count: u32,
    pub disc_number: u32,
    pub disc_count: u32,
    pub year: u32,
    /// kbit/s.
    pub bit_rate: u32,
    pub sample_rate: u32,
    /// Unix time.
    pub added: u64,
    /// The cover's image ID in the ArtworkDB and the source image's size.
    pub artwork: Option<(u32, u32)>,
    /// What the track is: [`media::AUDIO`] (also when 0), [`media::MOVIE`]
    /// or [`media::MUSIC_VIDEO`].
    pub media_type: u32,
    /// 0-100 (20 per star).
    pub rating: u8,
    /// For TV episodes ([`media::TV_SHOW`]).
    pub show: Option<String>,
    pub episode_id: Option<String>,
    pub season: u32,
    pub episode: u32,
    pub description: Option<String>,
}

/// Media types in the mhit (libgpod's values).
pub mod media {
    pub const AUDIO: u32 = 0x01;
    pub const MOVIE: u32 = 0x02;
    pub const PODCAST: u32 = 0x04;
    pub const AUDIOBOOK: u32 = 0x08;
    pub const MUSIC_VIDEO: u32 = 0x20;
    pub const TV_SHOW: u32 = 0x40;

    pub fn is_video(t: u32) -> bool {
        t & (MOVIE | MUSIC_VIDEO | TV_SHOW) != 0
    }

    /// Played from where it was left and left out of shuffle, as iTunes
    /// marks podcasts and audiobooks.
    pub fn is_spoken(t: u32) -> bool {
        t & (PODCAST | AUDIOBOOK) != 0
    }
}

impl DbTrack {
    /// The file extension, uppercased and space-padded to four bytes, as
    /// the device wants it: "M4A ", "MP3 ".
    fn filetype(&self) -> u32 {
        let ext = self.location.rsplit('.').next().unwrap_or_default();
        let mut marker = 0u32;
        for i in 0..4 {
            let c = ext.as_bytes().get(i).map_or(b' ', u8::to_ascii_uppercase);
            marker = (marker << 8) | u32::from(c);
        }
        marker
    }

    fn is_mp3(&self) -> bool {
        self.location.to_ascii_lowercase().ends_with(".mp3")
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct DbPlaylist {
    pub id: u64,
    pub name: String,
    /// Track IDs, in order.
    pub tracks: Vec<u32>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Database {
    pub id: u64,
    /// The name of the master playlist, shown as the device's name.
    pub name: String,
    pub tracks: Vec<DbTrack>,
    /// Ordinary playlists; the master playlist is made from all tracks.
    pub playlists: Vec<DbPlaylist>,
}

pub fn mac_time(unix: u64) -> u32 {
    (unix + MAC_EPOCH_OFFSET).min(u64::from(u32::MAX)) as u32
}

struct Buf(Vec<u8>);

impl Buf {
    fn pos(&self) -> usize {
        self.0.len()
    }
    fn tag(&mut self, tag: &[u8; 4]) {
        self.0.extend(tag);
    }
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.0.extend(v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend(v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend(v.to_le_bytes());
    }
    fn zeros(&mut self, n: usize) {
        self.0.resize(self.0.len() + n, 0);
    }
    fn put_u32(&mut self, at: usize, v: u32) {
        self.0[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    /// Writes the total length of the record that started at `start`.
    fn close(&mut self, start: usize) {
        let len = (self.pos() - start) as u32;
        self.put_u32(start + 8, len);
    }
}

impl Database {
    /// The unsigned database; sign it with [`crate::hash58::sign`].
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut b = Buf(Vec::new());
        self.mhbd(&mut b);
        self.track_list(&mut b);
        // The "podcast" playlist list comes before the ordinary one.
        self.playlist_list(&mut b, 3);
        self.playlist_list(&mut b, 2);
        b.close(0);
        b.0
    }

    fn mhbd(&self, b: &mut Buf) {
        b.tag(b"mhbd");
        b.u32(244);
        b.u32(0); // total, later
        b.u32(1);
        b.u32(VERSION);
        b.u32(3); // children
        b.u64(self.id);
        b.u16(1); // platform: Mac
        b.u16(0);
        b.u64(self.id.rotate_left(32)); // unknown ID, repeated in each mhit
        b.u32(0);
        b.u16(0); // hashing scheme, set when signing
        b.zeros(20);
        b.0.extend(b"en"); // language
        b.u64(self.id); // library persistent ID
        b.u32(1);
        b.u32(0x0f);
        b.zeros(20); // hash58
        b.u32(0); // time zone offset
        b.zeros(244 - b.pos());
    }

    fn mhsd(b: &mut Buf, kind: u32) -> usize {
        let start = b.pos();
        b.tag(b"mhsd");
        b.u32(96);
        b.u32(0);
        b.u32(kind);
        b.zeros(80);
        start
    }

    fn track_list(&self, b: &mut Buf) {
        let start = Self::mhsd(b, 1);
        b.tag(b"mhlt");
        b.u32(92);
        b.u32(self.tracks.len() as u32);
        b.zeros(80);
        for t in &self.tracks {
            self.mhit(b, t);
        }
        b.close(start);
    }

    fn mhit(&self, b: &mut Buf, t: &DbTrack) {
        let start = b.pos();
        let mut h = vec![0u8; MHIT_HEADER];
        let mut put32 = |at: usize, v: u32| h[at..at + 4].copy_from_slice(&v.to_le_bytes());
        put32(0x04, MHIT_HEADER as u32);
        put32(0x10, t.id);
        put32(0x14, 1); // visible
        put32(0x18, t.filetype());
        put32(0x20, mac_time(t.added));
        put32(0x24, t.size);
        put32(0x28, t.length_ms);
        put32(0x2c, t.track_number);
        put32(0x30, t.track_count);
        put32(0x34, t.year);
        put32(0x38, t.bit_rate);
        put32(0x3c, t.sample_rate.min(0xFFFF) << 16);
        put32(0x5c, t.disc_number);
        put32(0x60, t.disc_count);
        put32(0x68, mac_time(t.added));
        put32(0x88, (t.sample_rate as f32).to_bits());
        put32(
            0xd0,
            if t.media_type == 0 {
                media::AUDIO
            } else {
                t.media_type
            },
        );
        put32(0xd4, t.season);
        put32(0xd8, t.episode);
        put32(0x12c, t.size);
        put32(0x168, 1);
        h[..4].copy_from_slice(b"mhit");
        h[0x1f] = t.rating;
        if t.is_mp3() {
            h[0x1c] = 1;
            h[0x1d] = 1;
        }
        if media::is_video(t.media_type) {
            h[0xb1] = 1; // movie flag
        }
        if media::is_spoken(t.media_type) {
            h[0xa5] = 1; // skip when shuffling
            h[0xa6] = 1; // remember playback position
        }
        if t.media_type & media::PODCAST != 0 {
            h[0xa7] = 1; // podcast: shows its description and release date
            h[0xb2] = 2; // unplayed (the blue dot)
        }
        h[0x70..0x78].copy_from_slice(&t.dbid.to_le_bytes());
        h[0xa8..0xb0].copy_from_slice(&t.dbid.to_le_bytes());
        h[0x7e..0x80].copy_from_slice(&0xFFFFu16.to_le_bytes());
        let unk144: u16 = if t.is_mp3() { 0x0c } else { 0x33 };
        h[0x90..0x92].copy_from_slice(&unk144.to_le_bytes());
        h[0x124..0x12c].copy_from_slice(&self.id.rotate_left(32).to_le_bytes());
        h[0x134..0x13c].copy_from_slice(&0x8080_8080_8080u64.to_le_bytes());
        if let Some((image, size)) = t.artwork {
            h[0x7c..0x7e].copy_from_slice(&1u16.to_le_bytes()); // artwork count
            h[0x80..0x84].copy_from_slice(&size.to_le_bytes());
            h[0xa4] = 1; // has artwork
            h[0x160..0x164].copy_from_slice(&image.to_le_bytes());
        }
        b.0.extend(h);

        let strings = [
            (mhod::TITLE, t.title.as_deref()),
            (mhod::LOCATION, Some(t.location.as_str())),
            (mhod::ALBUM, t.album.as_deref()),
            (mhod::ARTIST, t.artist.as_deref()),
            (mhod::GENRE, t.genre.as_deref()),
            (mhod::KIND, t.kind.as_deref()),
            (mhod::COMPOSER, t.composer.as_deref()),
            (mhod::ALBUM_ARTIST, t.album_artist.as_deref()),
            (mhod::DESCRIPTION, t.description.as_deref()),
            (mhod::TV_SHOW, t.show.as_deref()),
            (mhod::TV_EPISODE, t.episode_id.as_deref()),
        ];
        let mut count = 0;
        for (kind, s) in strings {
            if let Some(s) = s.filter(|s| !s.is_empty()) {
                string_mhod(b, kind, s);
                count += 1;
            }
        }
        b.put_u32(start + 12, count);
        b.close(start);
    }

    fn playlist_list(&self, b: &mut Buf, kind: u32) {
        let podcasts: Vec<&DbTrack> = self
            .tracks
            .iter()
            .filter(|t| t.media_type & media::PODCAST != 0)
            .collect();
        let start = Self::mhsd(b, kind);
        b.tag(b"mhlp");
        b.u32(92);
        b.u32(1 + self.playlists.len() as u32 + u32::from(!podcasts.is_empty()));
        b.zeros(80);
        let master = DbPlaylist {
            id: self.id ^ 0x4D41_5354_4552, // "MASTER"
            name: self.name.clone(),
            tracks: self.tracks.iter().map(|t| t.id).collect(),
        };
        self.mhyp(b, &master, true);
        for p in &self.playlists {
            self.mhyp(b, p, false);
        }
        if !podcasts.is_empty() {
            self.podcasts_mhyp(b, &podcasts, kind == 3);
        }
        b.close(start);
    }

    /// The Podcasts playlist, which iPods build their Podcasts menu from:
    /// in the "podcast" list (`grouped`) each show is a group item named
    /// after it (the album) with its episodes pointing at the group, as
    /// libgpod writes it; in the ordinary list the episodes are plain.
    fn podcasts_mhyp(&self, b: &mut Buf, episodes: &[&DbTrack], grouped: bool) {
        let mut shows: Vec<(&str, Vec<&DbTrack>)> = Vec::new();
        for t in episodes {
            let show = t.album.as_deref().unwrap_or("");
            match shows.iter_mut().find(|(s, _)| *s == show) {
                Some((_, list)) => list.push(t),
                None => shows.push((show, vec![t])),
            }
        }
        let start = b.pos();
        b.tag(b"mhyp");
        b.u32(108);
        b.u32(0);
        b.u32(2); // mhods
        let count_at = b.pos();
        b.u32(0); // items, later
        b.u8(0);
        b.zeros(3);
        b.u32(0); // timestamp
        b.u64(self.id ^ 0x504F_4443_4153); // "PODCAS"
        b.u32(0);
        b.u16(1); // string mhods
        b.u16(1); // podcasts
        b.u32(1); // sort order: manual
        b.zeros(60);
        string_mhod(b, mhod::TITLE, "Podcasts");
        view_settings_mhod(b);
        let mut items = 0u32;
        let mut pos = 0u32;
        let first_group = self.tracks.iter().map(|t| t.id).max().unwrap_or(0) + 1;
        let mhip = |b: &mut Buf, flag: u16, group: u32, track: u32, group_ref: u32| {
            let item = b.pos();
            b.tag(b"mhip");
            b.u32(76);
            b.u32(0);
            b.u32(1); // children
            b.u16(flag);
            b.zeros(2);
            b.u32(group);
            b.u32(track);
            b.u32(0); // timestamp
            b.u32(group_ref);
            b.zeros(40);
            item
        };
        for (group, (show, list)) in (first_group..).zip(&shows) {
            if grouped {
                let item = mhip(b, 0x100, group, 0, 0);
                string_mhod(b, mhod::TITLE, show);
                b.close(item);
                items += 1;
            }
            for t in list {
                let item = mhip(b, 0, 0, t.id, if grouped { group } else { 0 });
                b.tag(b"mhod");
                b.u32(24);
                b.u32(44);
                b.u32(mhod::PLAYLIST);
                b.zeros(8);
                b.u32(pos);
                b.zeros(16);
                b.close(item);
                pos += 1;
                items += 1;
            }
        }
        b.put_u32(count_at, items);
        b.close(start);
    }

    fn mhyp(&self, b: &mut Buf, p: &DbPlaylist, master: bool) {
        let start = b.pos();
        b.tag(b"mhyp");
        b.u32(108);
        b.u32(0);
        b.u32(if master { 12 } else { 2 }); // mhods
        b.u32(p.tracks.len() as u32);
        b.u8(u8::from(master));
        b.zeros(3);
        b.u32(0); // timestamp
        b.u64(p.id);
        b.u32(0);
        b.u16(1); // string mhods
        b.u16(0); // not podcasts
        b.u32(1); // sort order: manual
        b.zeros(60);
        string_mhod(b, mhod::TITLE, &p.name);
        view_settings_mhod(b);
        if master {
            self.library_indexes(b);
        }
        for (pos, &id) in p.tracks.iter().enumerate() {
            let item = b.pos();
            b.tag(b"mhip");
            b.u32(76);
            b.u32(0);
            b.u32(1); // children
            b.u32(0);
            b.u32(0);
            b.u32(id);
            b.zeros(4 + 4 + 40);
            // The position record counts as part of the item.
            b.tag(b"mhod");
            b.u32(24);
            b.u32(44);
            b.u32(mhod::PLAYLIST);
            b.zeros(8);
            b.u32(pos as u32);
            b.zeros(16);
            b.close(item);
        }
        b.close(start);
    }

    /// The master playlist's indexes: track positions sorted by title,
    /// artist, album, genre and composer (mhod 52), each followed by a
    /// table of where each first letter starts (mhod 53).
    fn library_indexes(&self, b: &mut Buf) {
        let key = |s: &Option<String>| s.as_deref().unwrap_or_default().to_lowercase();
        let sorted = |order: &dyn Fn(&DbTrack) -> Vec<String>| {
            let mut idx: Vec<usize> = (0..self.tracks.len()).collect();
            idx.sort_by_cached_key(|&i| {
                let t = &self.tracks[i];
                (order(t), t.disc_number, t.track_number, key(&t.title))
            });
            idx
        };
        // Sort type, sorted track positions, and the field the jump table uses.
        type Index = (u32, Vec<usize>, fn(&DbTrack) -> &Option<String>);
        let indexes: [Index; 5] = [
            (0x03, sorted(&|t| vec![key(&t.title)]), |t| &t.title),
            (
                0x05,
                sorted(&|t| vec![key(&t.artist), key(&t.album)]),
                |t| &t.artist,
            ),
            (0x04, sorted(&|t| vec![key(&t.album)]), |t| &t.album),
            (
                0x07,
                sorted(&|t| vec![key(&t.genre), key(&t.artist), key(&t.album)]),
                |t| &t.genre,
            ),
            (
                0x12,
                sorted(&|t| vec![key(&t.composer), key(&t.album)]),
                |t| &t.composer,
            ),
        ];
        for (sort, order, field) in indexes {
            b.tag(b"mhod");
            b.u32(24);
            b.u32(72 + 4 * order.len() as u32);
            b.u32(mhod::LIBRARY_INDEX);
            b.zeros(8);
            b.u32(sort);
            b.u32(order.len() as u32);
            b.zeros(40);
            for &i in &order {
                b.u32(i as u32);
            }
            // Runs of the same first letter, in sorted order.
            let mut runs: Vec<(u16, u32, u32)> = Vec::new();
            for (n, &i) in order.iter().enumerate() {
                let letter = jump_letter(field(&self.tracks[i]).as_deref().unwrap_or_default());
                match runs.last_mut() {
                    Some(run) if run.0 == letter => run.2 += 1,
                    _ => runs.push((letter, n as u32, 1)),
                }
            }
            b.tag(b"mhod");
            b.u32(24);
            b.u32(40 + 12 * runs.len() as u32);
            b.u32(mhod::LIBRARY_JUMP_TABLE);
            b.zeros(8);
            b.u32(sort);
            b.u32(runs.len() as u32);
            b.zeros(8);
            for (letter, start, count) in runs {
                b.u16(letter);
                b.u16(0);
                b.u32(start);
                b.u32(count);
            }
        }
    }
}

/// The first letter or digit of `s`, uppercased; '0' for digits and for
/// strings with neither.
fn jump_letter(s: &str) -> u16 {
    match s.chars().find(|c| c.is_alphanumeric()) {
        Some(c) if c.is_alphabetic() => {
            let upper = c.to_uppercase().next().unwrap_or(c);
            let mut units = [0u16; 2];
            upper.encode_utf16(&mut units)[0]
        }
        _ => u16::from(b'0'),
    }
}

fn string_mhod(b: &mut Buf, kind: u32, s: &str) {
    let utf16: Vec<u8> = s.encode_utf16().flat_map(u16::to_le_bytes).collect();
    b.tag(b"mhod");
    b.u32(24);
    b.u32(40 + utf16.len() as u32);
    b.u32(kind);
    b.zeros(8);
    b.u32(1); // UTF-16
    b.u32(utf16.len() as u32);
    b.u32(1);
    b.u32(0);
    b.0.extend(utf16);
}

/// The playlist view settings iTunes writes (column layout); without them
/// iTunes shows the playlist empty. Values from libgpod.
fn view_settings_mhod(b: &mut Buf) {
    let start = b.pos();
    b.tag(b"mhod");
    b.u32(0x18);
    b.u32(0x288);
    b.u32(mhod::PLAYLIST);
    b.zeros(24);
    for v in [0x010084, 0x05, 0x09, 0x03, 0x120001] {
        b.u32(v);
    }
    for v in [0xc80002, 0x3c000d, 0x7d0004, 0x7d0003, 0x640008] {
        b.zeros(12);
        b.u32(v);
    }
    b.zeros(12);
    for v in [0x640017, 0x500014, 0x7d0015] {
        b.u32(v);
        b.u32(1);
        b.zeros(8);
    }
    b.zeros(0x288 - (b.pos() - start));
}

/// Changes to make to a database already on an iPod.
#[derive(Debug, Default)]
pub struct Update {
    /// New tracks. One with the ID of a track already there replaces it
    /// (and stays in its playlists).
    pub add: Vec<DbTrack>,
    /// IDs of tracks to drop (from playlists too).
    pub remove: HashSet<u32>,
    /// Playlists to write, replacing ordinary playlists of the same ID or
    /// name.
    pub playlists: Vec<DbPlaylist>,
    /// IDs of playlists to drop.
    pub remove_playlists: HashSet<u64>,
    /// Plays to add to tracks, by track ID (from the device's Play Counts).
    pub plays: HashMap<u32, Plays>,
}

/// The ID a new track can take: one past the highest in use.
pub fn next_track_id(db: &Database) -> u32 {
    db.tracks
        .iter()
        .map(|t| t.id + 1)
        .max()
        .unwrap_or(100)
        .max(100)
}

/// Whether the database is signed (iPod classic, nano 3G and later), which
/// [`update`] can't do.
pub fn is_signed(data: &[u8]) -> bool {
    data.get(0x30..0x32).is_some_and(|s| s != [0, 0])
        || data
            .get(0x58..0x6c)
            .is_some_and(|h| h.iter().any(|&b| b != 0))
}

/// Applies `u` to the database `data`, keeping every record that stays as
/// it was. The master playlists are rebuilt over the new track list.
pub fn update(data: &[u8], u: &Update) -> Result<Vec<u8>> {
    if is_signed(data) {
        return Err(Error::format(
            "this iPod's database is signed, which isn't supported",
        ));
    }
    update_any(data, u)
}

/// [`update`] for a database the caller signs afterwards (the hash72 of
/// iPhone OS 2.x–4.x); the old signature is left for it to replace.
pub fn update_signed(data: &[u8], u: &Update) -> Result<Vec<u8>> {
    update_any(data, u)
}

fn update_any(data: &[u8], u: &Update) -> Result<Vec<u8>> {
    let old = parse(data)?;
    let replacing: HashSet<u32> = u.add.iter().map(|t| t.id).collect();
    let u32_at = |at: usize| -> Result<usize> {
        data.get(at..at + 4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize)
            .ok_or_else(|| Error::format("iTunesDB truncated"))
    };
    let all: Vec<DbTrack> = old
        .tracks
        .iter()
        .filter(|t| !u.remove.contains(&t.id) && !replacing.contains(&t.id))
        .chain(&u.add)
        .cloned()
        .collect();
    let db = Database {
        id: old.id,
        name: old.name.clone(),
        tracks: all,
        playlists: Vec::new(),
    };
    let replaced = |p: &DbPlaylist| {
        u.remove_playlists.contains(&p.id)
            || u.playlists.iter().any(|n| n.id == p.id || n.name == p.name)
    };

    let header = u32_at(4)?;
    let mut b = Buf(data[..header].to_vec());
    let mut at = header;
    while at < data.len() {
        let (sd_header, total, kind) = (u32_at(at + 4)?, u32_at(at + 8)?, u32_at(at + 12)?);
        if data.get(at..at + 4) != Some(b"mhsd") || total < sd_header || at + total > data.len() {
            return Err(Error::format("bad mhsd"));
        }
        let list = at + sd_header;
        // Not every section holds a list of records: iTunes 12 adds one
        // (type 9) of raw data. Those go back as they were.
        if data.get(list..list + 3) != Some(b"mhl") {
            b.0.extend(&data[at..at + total]);
            at += total;
            continue;
        }
        let list_header = u32_at(list + 4)?;
        let count = u32_at(list + 8)?;
        let mut items = Vec::new();
        let mut item = list + list_header;
        for _ in 0..count {
            let len = u32_at(item + 8)?;
            items.push(
                data.get(item..item + len)
                    .ok_or_else(|| Error::format("iTunesDB truncated"))?,
            );
            item += len;
        }
        match kind {
            1 => {
                let start = b.pos();
                b.0.extend(&data[at..list + list_header]);
                b.put_u32(list + 8 - at + start, db.tracks.len() as u32);
                for rec in items {
                    let id = u32::from_le_bytes(rec[0x10..0x14].try_into().unwrap());
                    if u.remove.contains(&id) || replacing.contains(&id) {
                        continue;
                    }
                    let mut rec = rec.to_vec();
                    if let Some(p) = u.plays.get(&id) {
                        add_plays(&mut rec, p);
                    }
                    b.0.extend(rec);
                }
                for t in &u.add {
                    db.mhit(&mut b, t);
                }
                b.close(start);
            }
            2 | 3 => {
                let start = b.pos();
                b.0.extend(&data[at..list + list_header]);
                let mut written = 0;
                for rec in items {
                    if rec.get(..4) != Some(b"mhyp") {
                        b.0.extend(rec);
                        written += 1;
                        continue;
                    }
                    // Made again below from the tracks there now.
                    if is_podcasts(rec) {
                        continue;
                    }
                    let p = parse_mhyp(rec)?;
                    if rec[20] == 1 {
                        let master = DbPlaylist {
                            id: p.id,
                            name: p.name,
                            tracks: db.tracks.iter().map(|t| t.id).collect(),
                        };
                        db.mhyp(&mut b, &master, true);
                    } else if is_smart(rec) || !replaced(&p) {
                        b.0.extend(without_tracks(rec, &u.remove));
                    } else {
                        continue;
                    }
                    written += 1;
                }
                for p in &u.playlists {
                    db.mhyp(&mut b, p, false);
                    written += 1;
                }
                let podcasts: Vec<&DbTrack> = db
                    .tracks
                    .iter()
                    .filter(|t| t.media_type & media::PODCAST != 0)
                    .collect();
                if !podcasts.is_empty() {
                    db.podcasts_mhyp(&mut b, &podcasts, kind == 3);
                    written += 1;
                }
                b.put_u32(list + 8 - at + start, written);
                b.close(start);
            }
            _ => b.0.extend(&data[at..at + total]),
        }
        at += total;
    }
    b.close(0);
    Ok(b.0)
}

/// Where the iTunesCDB header says its body is compressed.
const CDB_COMPRESSED: usize = 0xa8;

/// The iTunesDB inside an iTunesCDB (iPhone OS 2.x–4.x): the header as it
/// is, then the body zlib-compressed. Lengths and the flag are set back for
/// the uncompressed form.
pub fn cdb_decompress(cdb: &[u8]) -> Result<Vec<u8>> {
    use std::io::Read;
    let header = cdb
        .get(4..8)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize)
        .filter(|&h| h > CDB_COMPRESSED && h <= cdb.len() && &cdb[..4] == b"mhbd")
        .ok_or_else(|| Error::format("not an iTunesCDB"))?;
    let mut out = cdb[..header].to_vec();
    flate2::read::ZlibDecoder::new(&cdb[header..])
        .read_to_end(&mut out)
        .map_err(|e| Error::format(format!("iTunesCDB doesn't decompress: {e}")))?;
    out[CDB_COMPRESSED] = 0;
    let len = out.len() as u32;
    out[8..12].copy_from_slice(&len.to_le_bytes());
    Ok(out)
}

/// The reverse of [`cdb_decompress`]; sign the result afterwards
/// ([`crate::hash72::sign_db`]), as the signature is over the compressed file.
pub fn cdb_compress(db: &[u8]) -> Result<Vec<u8>> {
    use std::io::Write;
    let header = db
        .get(4..8)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize)
        .filter(|&h| h > CDB_COMPRESSED && h <= db.len())
        .ok_or_else(|| Error::format("iTunesDB header too short to compress"))?;
    let mut out = db[..header].to_vec();
    out[CDB_COMPRESSED] = 1;
    let mut z = flate2::write::ZlibEncoder::new(out, flate2::Compression::default());
    z.write_all(&db[header..])?;
    let mut out = z.finish()?;
    let len = out.len() as u32;
    out[8..12].copy_from_slice(&len.to_le_bytes());
    Ok(out)
}

/// Adds plays, skips, the last played date and a new rating to an mhit, as
/// far as its header has the fields.
fn add_plays(rec: &mut [u8], p: &Plays) {
    let header = u32::from_le_bytes(rec[4..8].try_into().unwrap()) as usize;
    let mut add = |at: usize, n: u32| {
        if at + 4 <= header {
            let v = u32::from_le_bytes(rec[at..at + 4].try_into().unwrap());
            rec[at..at + 4].copy_from_slice(&v.saturating_add(n).to_le_bytes());
        }
    };
    add(0x50, p.plays);
    add(0x54, p.plays);
    add(0x9c, p.skips);
    if let Some(when) = p.last_played {
        let last = u32::from_le_bytes(rec[0x58..0x5c].try_into().unwrap());
        rec[0x58..0x5c].copy_from_slice(&last.max(when).to_le_bytes());
    }
    if let Some(r) = p.rating {
        rec[0x1f] = r;
    }
}

/// Smart playlists carry their rules in mhods 50 and 51.
fn is_smart(rec: &[u8]) -> bool {
    let header = u32::from_le_bytes(rec[4..8].try_into().unwrap()) as usize;
    children(rec, header).any(|c| {
        c.starts_with(b"mhod")
            && matches!(
                c.get(12..16)
                    .map(|k| u32::from_le_bytes(k.try_into().unwrap())),
                Some(50 | 51)
            )
    })
}

/// A playlist record without the items of `removed` tracks.
fn without_tracks(rec: &[u8], removed: &HashSet<u32>) -> Vec<u8> {
    let header = u32::from_le_bytes(rec[4..8].try_into().unwrap()) as usize;
    let mut out = rec[..header].to_vec();
    let mut items = 0u32;
    for c in children(rec, header) {
        if c.starts_with(b"mhip") {
            let id = u32::from_le_bytes(c[24..28].try_into().unwrap());
            if removed.contains(&id) {
                continue;
            }
            items += 1;
        }
        out.extend(c);
    }
    out[16..20].copy_from_slice(&items.to_le_bytes());
    let len = out.len() as u32;
    out[8..12].copy_from_slice(&len.to_le_bytes());
    out
}

/// Reads a device's "Play Counts" file: what was played, skipped and rated
/// since the iTunesDB was written, one entry per track in database order.
/// Entries are 12 to 28 bytes depending on the firmware: plays, last played,
/// bookmark, then rating, an unknown field, skips and last skipped.
pub fn parse_play_counts(data: &[u8]) -> Result<Vec<crate::pull::Plays>> {
    let u32_at = |at: usize| {
        data.get(at..at + 4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
    };
    if !data.starts_with(b"mhdp") {
        return Err(Error::format("not a Play Counts file"));
    }
    let (header, entry, count) = match (u32_at(4), u32_at(8), u32_at(12)) {
        (Some(h), Some(e), Some(n)) if e >= 12 => (h as usize, e as usize, n as usize),
        _ => return Err(Error::format("bad Play Counts header")),
    };
    (0..count)
        .map(|i| {
            let at = header + i * entry;
            let field = |off: usize| {
                if off + 4 <= entry {
                    u32_at(at + off)
                } else {
                    Some(0)
                }
            };
            let plays = field(0).ok_or_else(|| Error::format("Play Counts truncated"))?;
            Ok(crate::pull::Plays {
                plays,
                skips: field(20).unwrap_or(0),
                last_played: field(4).filter(|&t| t != 0),
                rating: field(12)
                    .and_then(|r| u8::try_from(r).ok())
                    .filter(|&r| r > 0),
            })
        })
        .collect()
}

/// Reads an On-The-Go playlist file (`OTGPlaylistInfo`, `_1`, ...): the
/// songs' positions in the iTunesDB's track list, in playlist order.
pub fn parse_otg(data: &[u8]) -> Result<Vec<u32>> {
    let u32_at = |at: usize| {
        data.get(at..at + 4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
    };
    if !data.starts_with(b"mhpo") {
        return Err(Error::format("not an On-The-Go playlist"));
    }
    let (header, entry, count) = match (u32_at(4), u32_at(8), u32_at(12)) {
        (Some(h), Some(e), Some(n)) if e >= 4 => (h as usize, e as usize, n as usize),
        _ => return Err(Error::format("bad On-The-Go header")),
    };
    (0..count)
        .map(|i| {
            u32_at(header + i * entry).ok_or_else(|| Error::format("On-The-Go playlist truncated"))
        })
        .collect()
}

/// Reads a database: tracks and playlists (the master playlist included,
/// first).
pub fn parse(data: &[u8]) -> Result<Database> {
    let u32_at = |at: usize| -> Result<u32> {
        data.get(at..at + 4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
            .ok_or_else(|| Error::format("iTunesDB truncated"))
    };
    if !data.starts_with(b"mhbd") {
        return Err(Error::format("not an iTunesDB"));
    }
    let mut db = Database {
        id: u64::from_le_bytes(data[0x18..0x20].try_into().unwrap()),
        ..Database::default()
    };
    let mut podcast_lists = Vec::new();
    let mut has_type2 = false;
    let mut at = u32_at(4)? as usize;
    while at < data.len() {
        let (header, total, kind) = (
            u32_at(at + 4)? as usize,
            u32_at(at + 8)? as usize,
            u32_at(at + 12)?,
        );
        if &data[at..at + 4] != b"mhsd" || total < header {
            return Err(Error::format("bad mhsd"));
        }
        let list = at + header;
        // A section of raw data, not a list of records (iTunes 12's type 9).
        if data.get(list..list + 3) != Some(b"mhl") {
            at += total;
            continue;
        }
        let list_header = u32_at(list + 4)? as usize;
        let count = u32_at(list + 8)?;
        let mut item = list + list_header;
        for _ in 0..count {
            let item_total = u32_at(item + 8)? as usize;
            match (kind, &data[item..item + 4]) {
                (1, b"mhit") => db.tracks.push(parse_mhit(&data[item..item + item_total])?),
                // The Podcasts playlist is the device's, not one of the
                // user's.
                (2 | 3, b"mhyp") if is_podcasts(&data[item..item + item_total]) => {}
                (2 | 3, b"mhyp") => {
                    let p = parse_mhyp(&data[item..item + item_total])?;
                    if data[item + 20] == 1 {
                        db.name = p.name.clone();
                    }
                    if kind == 2 {
                        db.playlists.push(p);
                    } else {
                        podcast_lists.push(p);
                    }
                    has_type2 |= kind == 2;
                }
                _ => {}
            }
            item += item_total;
        }
        has_type2 |= kind == 2;
        at += total;
    }
    // iTunes writes no ordinary list (type 2) for iPhone OS 3: its
    // playlists are only in the "podcast" one (type 3).
    if !has_type2 {
        db.playlists = podcast_lists;
    }
    Ok(db)
}

fn children(rec: &[u8], from: usize) -> impl Iterator<Item = &[u8]> {
    let mut at = from;
    std::iter::from_fn(move || {
        let total = rec.get(at + 8..at + 12)?;
        let total = u32::from_le_bytes(total.try_into().unwrap()) as usize;
        let child = rec.get(at..at + total.max(12))?;
        at += total.max(12);
        Some(child)
    })
}

fn mhod_string(m: &[u8]) -> Option<String> {
    let len = u32::from_le_bytes(m.get(28..32)?.try_into().unwrap()) as usize;
    Some(crate::bytes::utf16le(m.get(40..40 + len)?))
}

fn parse_mhit(rec: &[u8]) -> Result<DbTrack> {
    if rec.len() < 0x9c {
        return Err(Error::format("mhit too short"));
    }
    let u32_at = |at: usize| u32::from_le_bytes(rec[at..at + 4].try_into().unwrap());
    let header = u32_at(4) as usize;
    let mut t = DbTrack {
        id: u32_at(0x10),
        size: u32_at(0x24),
        length_ms: u32_at(0x28),
        track_number: u32_at(0x2c),
        track_count: u32_at(0x30),
        year: u32_at(0x34),
        bit_rate: u32_at(0x38),
        sample_rate: u32_at(0x3c) >> 16,
        disc_number: u32_at(0x5c),
        disc_count: u32_at(0x60),
        dbid: u64::from_le_bytes(rec[0x70..0x78].try_into().unwrap()),
        added: u64::from(u32_at(0x68)).saturating_sub(MAC_EPOCH_OFFSET),
        // Older databases have shorter headers, without these fields.
        artwork: (header >= 0x164 && rec[0xa4] == 1).then(|| (u32_at(0x160), u32_at(0x80))),
        media_type: if header >= 0xd4 { u32_at(0xd0) } else { 0 },
        season: if header >= 0xd8 { u32_at(0xd4) } else { 0 },
        episode: if header >= 0xdc { u32_at(0xd8) } else { 0 },
        rating: rec[0x1f],
        ..DbTrack::default()
    };
    for m in children(rec, header).filter(|m| m.starts_with(b"mhod")) {
        let kind = u32::from_le_bytes(m[12..16].try_into().unwrap());
        let s = mhod_string(m);
        match kind {
            mhod::TITLE => t.title = s,
            mhod::LOCATION => t.location = s.unwrap_or_default(),
            mhod::ALBUM => t.album = s,
            mhod::ARTIST => t.artist = s,
            mhod::GENRE => t.genre = s,
            mhod::KIND => t.kind = s,
            mhod::COMPOSER => t.composer = s,
            mhod::ALBUM_ARTIST => t.album_artist = s,
            mhod::DESCRIPTION => t.description = s,
            mhod::TV_SHOW => t.show = s,
            mhod::TV_EPISODE => t.episode_id = s,
            _ => {}
        }
    }
    Ok(t)
}

/// Whether a playlist record is the Podcasts playlist (its podcast flag).
fn is_podcasts(rec: &[u8]) -> bool {
    rec.get(20) != Some(&1) && rec.get(42..44) == Some(&[1, 0])
}

fn parse_mhyp(rec: &[u8]) -> Result<DbPlaylist> {
    let header = u32::from_le_bytes(rec[4..8].try_into().unwrap()) as usize;
    let mut p = DbPlaylist {
        id: u64::from_le_bytes(rec[28..36].try_into().unwrap()),
        ..DbPlaylist::default()
    };
    for child in children(rec, header) {
        match &child[..4] {
            b"mhod" if u32::from_le_bytes(child[12..16].try_into().unwrap()) == mhod::TITLE => {
                p.name = mhod_string(child).unwrap_or_default();
            }
            // A podcast show's group item points at no track.
            b"mhip" => match u32::from_le_bytes(child[24..28].try_into().unwrap()) {
                0 => {}
                id => p.tracks.push(id),
            },
            _ => {}
        }
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn database() -> Database {
        let track = |id, title: &str, artist: &str, ext: &str| DbTrack {
            id,
            dbid: 0x1000_2000_3000_4000 + u64::from(id),
            title: Some(title.into()),
            artist: Some(artist.into()),
            album: Some("Debut".into()),
            kind: Some("AAC audio file".into()),
            location: format!(":iTunes_Control:Music:F01:{id}.{ext}"),
            size: 4_000_000,
            length_ms: 200_000,
            bit_rate: 256,
            sample_rate: 44_100,
            added: 1_700_000_000,
            artwork: (id == 100).then_some((100, 96_999)),
            media_type: if ext == "m4v" {
                media::MUSIC_VIDEO
            } else {
                media::AUDIO
            },
            ..DbTrack::default()
        };
        Database {
            id: 0x1122_3344_5566_7788,
            name: "My iPod".into(),
            tracks: vec![
                track(100, "Night Drive", "Yellow Lake", "m4a"),
                track(101, "ǅungla", "Ćma Trio", "mp3"),
                track(102, "2 Steps", "Anna Lind", "m4a"),
            ],
            playlists: vec![DbPlaylist {
                id: 0x1111_2222_3333_4444,
                name: "★ night ☾".into(),
                tracks: vec![102, 100],
            }],
        }
    }

    #[test]
    fn writes_what_it_reads_back() {
        let mut db = database();
        // One of them a TV episode.
        db.tracks[2] = DbTrack {
            media_type: media::TV_SHOW,
            show: Some("Some Show".into()),
            episode_id: Some("S01E08".into()),
            season: 1,
            episode: 8,
            description: Some("What happens in it".into()),
            location: ":iTunes_Control:Music:F01:102.m4v".into(),
            ..db.tracks[2].clone()
        };
        let bytes = db.to_bytes();
        assert_eq!(
            u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize,
            bytes.len()
        );
        let back = parse(&bytes).unwrap();
        assert_eq!(back.tracks, db.tracks);
        assert_eq!(back.name, db.name);
        // The master playlist comes first, with every track.
        assert_eq!(back.playlists[0].tracks, [100, 101, 102]);
        assert_eq!(back.playlists[1], db.playlists[0]);
    }

    #[test]
    fn records_have_the_sizes_devices_expect() {
        let bytes = database().to_bytes();
        let find = |tag: &[u8]| bytes.windows(4).position(|w| w == tag).unwrap();
        let u32_at = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        assert_eq!(u32_at(4), 244);
        assert_eq!(u32_at(0x10), VERSION);
        assert_eq!(u32_at(find(b"mhsd") + 4), 96);
        assert_eq!(u32_at(find(b"mhit") + 4), 0x248);
        let mhit = find(b"mhit");
        assert_eq!(&bytes[mhit + 0x18..mhit + 0x1c], b" A4M"); // "M4A " as a u32
        let mhyp = find(b"mhyp");
        assert_eq!(u32_at(mhyp + 4), 108);
        // Name, then the 0x288-byte view settings.
        let settings = mhyp + 108 + u32_at(mhyp + 108 + 8) as usize;
        assert_eq!(u32_at(settings + 8), 0x288);
        assert_eq!(u32_at(settings + 12), mhod::PLAYLIST);
        assert_eq!(u32_at(find(b"mhip") + 8), 76 + 44);
    }

    #[test]
    fn updates_a_database_in_place() {
        let mut old = database();
        old.tracks[1].rating = 40;
        let bytes = old.to_bytes();
        // Something only iTunes knows, in a track record: it must survive.
        let mut bytes = bytes;
        let mhit = bytes.windows(4).position(|w| w == b"mhit").unwrap();
        bytes[mhit + 0x150] = 0x5A;
        let mut new = database().tracks[2].clone();
        new.id = next_track_id(&old);
        new.dbid = 0xFEED;
        new.title = Some("Fresh".into());
        let u = Update {
            add: vec![new.clone()],
            remove: HashSet::from([102]),
            playlists: vec![DbPlaylist {
                id: 0x77,
                name: "fresh".into(),
                tracks: vec![new.id, 100],
            }],
            plays: HashMap::from([(
                100,
                Plays {
                    plays: 3,
                    skips: 1,
                    last_played: Some(3_900_000_000),
                    rating: Some(80),
                },
            )]),
            ..Update::default()
        };
        assert_eq!(new.id, 103);
        let out = update(&bytes, &u).unwrap();
        let u32_at = |at: usize| u32::from_le_bytes(out[at..at + 4].try_into().unwrap());
        assert_eq!(u32_at(8) as usize, out.len());
        assert_eq!(out[mhit + 0x150], 0x5A);
        assert_eq!(u32_at(mhit + 0x50), 3);
        assert_eq!(u32_at(mhit + 0x9c), 1);
        assert_eq!(u32_at(mhit + 0x58), 3_900_000_000);
        let back = parse(&out).unwrap();
        assert_eq!(
            back.tracks.iter().map(|t| t.id).collect::<Vec<_>>(),
            [100, 101, 103]
        );
        assert_eq!(back.tracks[0].rating, 80);
        assert_eq!(back.tracks[1].rating, 40);
        assert_eq!(back.tracks[2].title.as_deref(), Some("Fresh"));
        // The master, the old playlist without the removed track, the new
        // one (in the ordinary list; the podcast list matches).
        assert_eq!(back.playlists.len(), 3);
        assert_eq!(back.playlists[0].tracks, [100, 101, 103]);
        assert_eq!(back.playlists[1].tracks, [100]);
        assert_eq!(back.playlists[2].tracks, [103, 100]);
        assert_eq!(back.name, "My iPod");
        // A playlist of the same name is replaced, not doubled.
        let again = Update {
            playlists: vec![DbPlaylist {
                id: 0x99,
                name: "★ night ☾".into(),
                tracks: vec![101],
            }],
            ..Update::default()
        };
        let back = parse(&update(&out, &again).unwrap()).unwrap();
        let names: Vec<&str> = back.playlists.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["My iPod", "fresh", "★ night ☾"]);
        // Signed databases are refused.
        let mut signed = bytes.clone();
        signed[0x30] = 1;
        assert!(update(&signed, &Update::default()).is_err());
    }

    #[test]
    fn podcasts_get_their_playlist() {
        let mut db = database();
        db.tracks[0].media_type = media::PODCAST;
        db.tracks[1].media_type = media::PODCAST;
        db.tracks[1].album = Some("Another show".into());
        db.tracks[2].media_type = media::AUDIOBOOK;
        let bytes = db.to_bytes();
        let u32_at = |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
        // Flags in the episodes' and the audiobook's records.
        let mhits: Vec<usize> = bytes
            .windows(4)
            .enumerate()
            .filter(|(_, w)| *w == b"mhit")
            .map(|(i, _)| i)
            .collect();
        assert_eq!(&bytes[mhits[0] + 0xa5..mhits[0] + 0xa8], [1, 1, 1]);
        assert_eq!(bytes[mhits[0] + 0xb2], 2);
        assert_eq!(&bytes[mhits[2] + 0xa5..mhits[2] + 0xa8], [1, 1, 0]);
        assert_eq!(u32_at(&bytes, mhits[2] + 0xd0), media::AUDIOBOOK);
        // In the "podcast" list each show is a group with its episodes
        // under it: 2 groups + 2 episodes.
        let podcasts = bytes
            .windows(4)
            .enumerate()
            .filter(|(_, w)| *w == b"mhyp")
            .map(|(i, _)| i)
            .find(|&i| bytes[i + 42] == 1)
            .unwrap();
        assert_eq!(u32_at(&bytes, podcasts + 16), 4);
        // Read back, it isn't one of the user's playlists.
        let back = parse(&bytes).unwrap();
        assert!(back.playlists.iter().all(|p| p.name != "Podcasts"));
        assert_eq!(back.tracks[0].media_type, media::PODCAST);
        // An update writes it again from the tracks there then.
        let out = update(
            &bytes,
            &Update {
                remove: HashSet::from([100]),
                ..Update::default()
            },
        )
        .unwrap();
        let count = |b: &[u8]| {
            b.windows(4)
                .enumerate()
                .filter(|(i, w)| *w == b"mhyp" && b[i + 42] == 1)
                .map(|(i, _)| u32_at(b, i + 16))
                .collect::<Vec<_>>()
        };
        // Type 3 (one show, grouped: 2 items), then type 2 (1 episode).
        assert_eq!(count(&out), [2, 1]);
        assert_eq!(u32_at(&out, 8) as usize, out.len());
    }

    #[test]
    fn reads_on_the_go_playlists() {
        let mut data = b"mhpo".to_vec();
        for v in [0x14u32, 4, 3, 0] {
            data.extend(v.to_le_bytes());
        }
        for v in [2u32, 0, 1] {
            data.extend(v.to_le_bytes());
        }
        assert_eq!(parse_otg(&data).unwrap(), [2, 0, 1]);
        assert!(parse_otg(&data[..24]).is_err());
    }

    #[test]
    fn reads_play_counts() {
        let mut data = b"mhdp".to_vec();
        for v in [0x60u32, 0x1c, 2] {
            data.extend(v.to_le_bytes());
        }
        data.resize(0x60, 0);
        for entry in [[3u32, 3_900_000_000, 0, 60, 0, 1, 0], [0; 7]] {
            for v in entry {
                data.extend(v.to_le_bytes());
            }
        }
        let plays = parse_play_counts(&data).unwrap();
        assert_eq!(plays[0].plays, 3);
        assert_eq!(plays[0].skips, 1);
        assert_eq!(plays[0].rating, Some(60));
        assert_eq!(plays[0].last_played, Some(3_900_000_000));
        assert_eq!(plays[1], crate::pull::Plays::default());
    }

    #[test]
    fn jump_letters_follow_libgpod() {
        assert_eq!(jump_letter("yoshi"), u16::from(b'Y'));
        assert_eq!(jump_letter("2 Steps"), u16::from(b'0'));
        assert_eq!(jump_letter("...ćpaj"), 'Ć' as u16);
        assert_eq!(jump_letter("☆ ✮"), u16::from(b'0'));
    }

    /// iTunes 12 ends the database with a section (type 9) that holds raw
    /// data, not a list of records; it's read past and kept as it was.
    #[test]
    fn keeps_a_section_of_raw_data() {
        let db = Database {
            id: 9,
            name: "iPod".into(),
            tracks: vec![DbTrack {
                id: 100,
                dbid: 100,
                title: Some("Song".into()),
                location: ":iPod_Control:Music:F00:A.mp3".into(),
                ..Default::default()
            }],
            playlists: Vec::new(),
        };
        let mut bytes = db.to_bytes();
        let mut raw = b"mhsd".to_vec();
        for v in [96u32, 128, 9] {
            raw.extend(v.to_le_bytes());
        }
        raw.resize(96, 0);
        raw.extend(b"0220");
        raw.resize(128, 0xAB);
        bytes.extend(&raw);
        let len = bytes.len() as u32;
        bytes[8..12].copy_from_slice(&len.to_le_bytes());
        let children = u32::from_le_bytes(bytes[0x14..0x18].try_into().unwrap()) + 1;
        bytes[0x14..0x18].copy_from_slice(&children.to_le_bytes());

        assert_eq!(parse(&bytes).unwrap().tracks.len(), 1);
        let u = Update {
            remove: HashSet::from([100]),
            ..Default::default()
        };
        let updated = update(&bytes, &u).unwrap();
        assert!(parse(&updated).unwrap().tracks.is_empty());
        assert!(updated.ends_with(&raw));
    }

    #[test]
    fn a_track_added_with_its_id_replaces_it() {
        let song = |id: u32, title: &str| DbTrack {
            id,
            dbid: u64::from(id),
            title: Some(title.into()),
            location: format!(":iTunes_Control:Music:F00:{id}.m4a"),
            ..Default::default()
        };
        let db = Database {
            id: 9,
            name: "Device".into(),
            tracks: vec![song(100, "Old"), song(101, "Other")],
            playlists: vec![DbPlaylist {
                id: 7,
                name: "Kept".into(),
                tracks: vec![101, 100],
            }],
        };
        let u = Update {
            add: vec![DbTrack {
                artwork: Some((5, 1000)),
                ..song(100, "New")
            }],
            ..Default::default()
        };
        let back = parse(&update(&db.to_bytes(), &u).unwrap()).unwrap();
        let titles: Vec<_> = back
            .tracks
            .iter()
            .map(|t| t.title.clone().unwrap())
            .collect();
        assert_eq!(titles, ["Other", "New"]);
        // The playlist nobody touched still lists it.
        let kept = back.playlists.iter().find(|p| p.name == "Kept").unwrap();
        assert_eq!(kept.tracks, [101, 100]);
    }

    #[test]
    fn compresses_like_an_itunescdb() {
        let db = Database {
            id: 9,
            name: "Device".into(),
            tracks: vec![DbTrack {
                id: 100,
                title: Some("Song".into()),
                location: ":iTunes_Control:Music:F00:A.m4a".into(),
                ..Default::default()
            }],
            playlists: Vec::new(),
        };
        let plain = db.to_bytes();
        let cdb = cdb_compress(&plain).unwrap();
        assert_eq!(cdb[0xa8], 1);
        assert_eq!(
            u32::from_le_bytes(cdb[8..12].try_into().unwrap()) as usize,
            cdb.len()
        );
        assert!(cdb.len() < plain.len());
        assert_eq!(cdb_decompress(&cdb).unwrap(), plain);
    }

    /// Adds a track and a playlist to an iTunesCDB iTunes wrote, as the
    /// iPhone OS 3 sync does:
    /// `BT_HASH72_DIR=.../iTunes_Control/iTunes cargo test -p bettertunes-core cdb_from_itunes -- --ignored`.
    #[test]
    #[ignore = "needs BT_HASH72_DIR"]
    fn updates_an_itunes_cdb_from_itunes() {
        let dir = std::path::PathBuf::from(std::env::var("BT_HASH72_DIR").unwrap());
        let cdb = std::fs::read(dir.join("iTunesCDB")).unwrap();
        let info = crate::hash72::extract_from_db(&cdb).unwrap();
        let plain = cdb_decompress(&cdb).unwrap();
        // Unchanged, it compresses back to a file the same signature covers.
        let track = DbTrack {
            id: next_track_id(&parse(&plain).unwrap()),
            dbid: 0x1234_5678_9abc_def0,
            title: Some("Song".into()),
            location: ":iTunes_Control:Music:F00:ABCD.m4a".into(),
            media_type: media::AUDIO,
            ..Default::default()
        };
        let u = Update {
            add: vec![track.clone()],
            playlists: vec![DbPlaylist {
                id: 77,
                name: "Mix".into(),
                tracks: vec![track.id],
            }],
            ..Default::default()
        };
        let updated = update_signed(&plain, &u).unwrap();
        let mut out = cdb_compress(&updated).unwrap();
        crate::hash72::sign_db(&mut out, &info).unwrap();
        assert!(crate::hash72::extract_from_db(&out).is_some());
        let back = parse(&cdb_decompress(&out).unwrap()).unwrap();
        assert_eq!(back.tracks.len(), 1);
        assert_eq!(back.tracks[0].title.as_deref(), Some("Song"));
        assert!(back
            .playlists
            .iter()
            .any(|p| p.name == "Mix" && p.tracks == [track.id]));
        // The built-in smart playlists (mhsd 5) and the rest stay.
        let count = |d: &[u8], tag: &[u8]| d.windows(4).filter(|w| *w == tag).count();
        assert_eq!(count(&updated, b"mhsd"), count(&plain, b"mhsd"));
        assert!(count(&updated, b"mhyp") > count(&plain, b"mhyp"));
    }
}
