//! A Navidrome server (or any Subsonic-compatible one) as the library.
//!
//! Songs, playlists, play counts and ratings come from the server's
//! Subsonic API; the song files are downloaded into the cache when a sync
//! needs them: the original, untouched (`download`), or a smaller copy the
//! server makes (`stream`) for a device set to AAC or MP3. Each track's
//! `location` is where its download goes, and `remote_id` the server's ID,
//! so a track whose file isn't there yet is fetched (see [`Server::fetch`]).
//!
//! Login uses the API's token scheme: the password never leaves this
//! computer or is stored, only `md5(password + salt)` and the salt. That
//! token still opens the account through the API, so the settings file
//! is kept private (mode 0600).
//!
//! IDs: persistent IDs are made from the server and the song's ID (FNV-1a),
//! so they stay the same from one run to the next and differ between
//! servers.

use crate::sync::Encoding;
use crate::transcode::Frames;
use crate::{Error, Library, Playlist, Result, Track};
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

const CLIENT: &str = "bettertunes";
const API: &str = "1.16.1";
/// Songs fetched per search page.
const PAGE: usize = 500;

/// Files downloaded at once.
const DOWNLOADS: usize = 4;

/// A song a device needs, and what to have it converted to, with where that
/// copy goes.
#[derive(Debug, Clone)]
pub struct Wanted<'a> {
    pub track: &'a Track,
    pub converted: Option<(Encoding, PathBuf)>,
}

/// Why a song didn't come converted.
enum NotConverted {
    /// The server doesn't make this format.
    Unsupported,
    /// Something about this song, or the connection.
    ThisOne,
}

/// A server and the account's login token, as saved in the settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Server {
    /// "https://music.example.com", without the `/rest` part.
    pub url: String,
    pub user: String,
    /// md5(password + salt), hex.
    pub token: String,
    pub salt: String,
}

impl Server {
    /// Logs in with a password, checks it, and returns the server to save.
    pub fn login(url: &str, user: &str, password: &str) -> Result<Server> {
        let mut salt = [0u8; 8];
        random(&mut salt);
        let salt: String = salt.iter().map(|b| format!("{b:02x}")).collect();
        let server = Server {
            url: url
                .trim_end_matches('/')
                .trim_end_matches("/rest")
                .to_owned(),
            user: user.to_owned(),
            token: hex(&Md5::digest(format!("{password}{salt}").as_bytes())),
            salt,
        };
        server.call("ping", &[])?;
        Ok(server)
    }

    /// A name for the server, for showing: its host.
    pub fn host(&self) -> &str {
        let rest = self
            .url
            .split_once("://")
            .map_or(self.url.as_str(), |(_, r)| r);
        rest.split('/').next().unwrap_or(rest)
    }

    fn endpoint(&self, method: &str, params: &[(&str, &str)]) -> String {
        let mut url = format!(
            "{}/rest/{method}?u={}&t={}&s={}&v={API}&c={CLIENT}&f=json",
            self.url,
            encode(&self.user),
            self.token,
            self.salt
        );
        for (k, v) in params {
            url.push('&');
            url.push_str(k);
            url.push('=');
            url.push_str(&encode(v));
        }
        url
    }

    fn agent() -> ureq::Agent {
        ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(15))
            .timeout_read(Duration::from_secs(120))
            .build()
    }

    /// Calls an API method and returns its `subsonic-response`. Dropped
    /// connections are tried again, twice.
    fn call(&self, method: &str, params: &[(&str, &str)]) -> Result<Value> {
        let url = self.endpoint(method, params);
        let agent = Self::agent();
        let mut attempt = 0;
        let response = loop {
            match agent.get(&url).call() {
                Ok(r) => break r,
                Err(ureq::Error::Transport(_)) if attempt < 2 => {
                    attempt += 1;
                    std::thread::sleep(Duration::from_secs(2 * attempt));
                }
                Err(e) => return Err(server_error(format!("{}: {}", self.host(), short(&e)))),
            }
        };
        let reply: Value = response
            .into_json()
            .map_err(|e| server_error(format!("{}: not a Subsonic server ({e})", self.host())))?;
        let body = reply
            .get("subsonic-response")
            .cloned()
            .ok_or_else(|| server_error(format!("{}: not a Subsonic server", self.host())))?;
        if body.get("status").and_then(Value::as_str) != Some("ok") {
            let message = body
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("request failed");
            return Err(server_error(format!("{}: {message}", self.host())));
        }
        Ok(body)
    }

    /// Every song and playlist on the server. Downloads go under `cache`.
    pub fn library(&self, cache: &Path) -> Result<Library> {
        let dir = self.download_dir(cache);
        let mut tracks = Vec::new();
        let mut offset = 0;
        loop {
            let off = offset.to_string();
            let count = PAGE.to_string();
            let page = self.call(
                "search3",
                &[
                    ("query", ""),
                    ("songCount", &count),
                    ("songOffset", &off),
                    ("artistCount", "0"),
                    ("albumCount", "0"),
                ],
            )?;
            let songs = page
                .pointer("/searchResult3/song")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let n = songs.len();
            tracks.extend(songs.iter().filter_map(|s| self.track(s, &dir)));
            if n < PAGE {
                break;
            }
            offset += n;
        }
        let playlists = self.playlists(&dir)?;
        Ok(Library { tracks, playlists })
    }

    /// The playlists with their songs. Their contents are cached by when
    /// the server last changed them, so only changed ones are fetched (a
    /// few at a time).
    fn playlists(&self, dir: &Path) -> Result<Vec<Playlist>> {
        #[derive(Serialize, Deserialize, Clone)]
        struct Cached {
            changed: String,
            songs: Vec<String>,
        }
        let cache_file = dir.join("playlists.json");
        let mut cache: std::collections::HashMap<String, Cached> = std::fs::read(&cache_file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let list = self.call("getPlaylists", &[])?;
        let listed: Vec<(String, String, String)> = list
            .pointer("/playlists/playlist")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|p| {
                Some((
                    p.get("id")?.as_str()?.to_owned(),
                    p.get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("Playlist")
                        .to_owned(),
                    p.get("changed")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                ))
            })
            .collect();
        let stale: Vec<&(String, String, String)> = listed
            .iter()
            .filter(|(id, _, changed)| {
                changed.is_empty() || cache.get(id).is_none_or(|c| c.changed != *changed)
            })
            .collect();
        let fetched = crate::par_map(&stale, |(id, _, changed)| {
            let full = self.call("getPlaylist", &[("id", id)])?;
            let songs = full
                .pointer("/playlist/entry")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|e| e.get("id").and_then(Value::as_str).map(str::to_owned))
                .collect();
            Ok::<_, Error>((
                id.clone(),
                Cached {
                    changed: changed.clone(),
                    songs,
                },
            ))
        });
        for f in fetched {
            let (id, c) = f?;
            cache.insert(id, c);
        }
        cache.retain(|id, _| listed.iter().any(|(l, _, _)| l == id));
        if std::fs::create_dir_all(dir).is_ok() {
            if let Ok(bytes) = serde_json::to_vec(&cache) {
                let _ = std::fs::write(&cache_file, bytes);
            }
        }
        Ok(listed
            .iter()
            .map(|(id, name, _)| Playlist {
                persistent_id: Some(self.id_for("playlist", id)),
                name: name.clone(),
                track_ids: cache
                    .get(id)
                    .map(|c| c.songs.iter().map(|s| self.id_for("song", s)).collect())
                    .unwrap_or_default(),
                ..Playlist::default()
            })
            .collect())
    }

    fn download_dir(&self, cache: &Path) -> PathBuf {
        cache
            .join("navidrome")
            .join(format!("{}-{}", self.host().replace(':', "_"), self.user))
    }

    fn id_for(&self, kind: &str, id: &str) -> u64 {
        [self.url.as_str(), kind, id]
            .iter()
            .flat_map(|p| p.bytes().chain([0]))
            .fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
                (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
            })
    }

    fn track(&self, s: &Value, dir: &Path) -> Option<Track> {
        let text = |k: &str| {
            s.get(k)
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        };
        let num = |k: &str| s.get(k).and_then(Value::as_u64);
        let id = text("id")?;
        // Videos are left out; Subsonic servers list them separately.
        if s.get("isVideo").and_then(Value::as_bool) == Some(true) {
            return None;
        }
        let suffix = text("suffix")
            .unwrap_or_else(|| "mp3".into())
            .to_ascii_lowercase();
        let safe: String = id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        Some(Track {
            persistent_id: self.id_for("song", &id),
            title: text("title"),
            artist: text("artist"),
            album: text("album"),
            album_artist: text("displayAlbumArtist").or_else(|| {
                s.pointer("/albumArtists/0/name")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            }),
            genre: text("genre"),
            composer: text("displayComposer"),
            kind: Some(kind_of(&suffix, num("bitRate")).into()),
            track_number: num("track").and_then(|n| n.try_into().ok()),
            disc_number: num("discNumber").and_then(|n| n.try_into().ok()),
            year: num("year").and_then(|n| n.try_into().ok()),
            duration_ms: num("duration").map(|d| (d * 1000) as u32),
            size: num("size"),
            bit_rate: num("bitRate").and_then(|n| n.try_into().ok()),
            sample_rate: num("samplingRate").and_then(|n| n.try_into().ok()),
            location: Some(dir.join(format!("{safe}.{suffix}"))),
            play_count: num("playCount").map_or(0, |n| n.min(u64::from(u32::MAX)) as u32),
            rating: num("userRating")
                .filter(|&r| (1..=5).contains(&r))
                .map(|r| (r * 20) as u8),
            remote_id: Some(id),
            ..Track::default()
        })
    }

    /// Downloads what isn't in the cache yet: a song's converted copy, made
    /// by the server, where one is wanted, else its original file. A song
    /// whose original is here already is left to be converted here, and so
    /// is one the server doesn't convert as asked: its original comes down.
    /// `progress` hears (done, total); it returns false to stop. Returns
    /// the tracks that failed, with why.
    pub fn fetch<'a>(
        &self,
        wanted: &[Wanted<'a>],
        progress: impl Fn(usize, usize) -> bool + Sync,
    ) -> Vec<(&'a Track, String)> {
        let here = |p: &Option<PathBuf>| p.as_ref().is_some_and(|p| p.is_file());
        let todo: Vec<&Wanted> = wanted
            .iter()
            .filter(|w| w.track.remote_id.is_some() && w.track.location.is_some())
            .filter(|w| !here(&w.track.location) && !here(&w.converted.as_ref().map(|c| c.1.clone())))
            .collect();
        let agent = Self::agent();
        let (next, done) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let (stop, converts) = (AtomicBool::new(false), AtomicBool::new(true));
        let failed = Mutex::new(Vec::new());
        let one = |w: &Wanted| -> std::io::Result<()> {
            if let Some((to, dest)) = &w.converted {
                if converts.load(Ordering::Relaxed) {
                    match self.fetch_converted(&agent, w.track, *to, dest) {
                        Ok(()) => return Ok(()),
                        // It won't do better with the next song.
                        Err(NotConverted::Unsupported) => converts.store(false, Ordering::Relaxed),
                        Err(NotConverted::ThisOne) => {}
                    }
                }
            }
            self.fetch_original(&agent, w.track)
        };
        progress(0, todo.len());
        std::thread::scope(|s| {
            for _ in 0..DOWNLOADS.min(todo.len()) {
                s.spawn(|| {
                    while !stop.load(Ordering::Relaxed) {
                        let Some(w) = todo.get(next.fetch_add(1, Ordering::Relaxed)) else {
                            break;
                        };
                        if let Err(e) = one(w) {
                            failed.lock().unwrap().push((w.track, e.to_string()));
                        }
                        if !progress(done.fetch_add(1, Ordering::Relaxed) + 1, todo.len()) {
                            stop.store(true, Ordering::Relaxed);
                        }
                    }
                });
            }
        });
        let failed = failed.into_inner().unwrap();
        let tracks: Vec<&Track> = wanted
            .iter()
            .map(|w| w.track)
            .filter(|t| !failed.iter().any(|(f, _)| f.persistent_id == t.persistent_id))
            .collect();
        self.fetch_covers(&agent, &tracks);
        failed
    }

    fn fetch_original(&self, agent: &ureq::Agent, t: &Track) -> std::io::Result<()> {
        let (Some(id), Some(dest)) = (&t.remote_id, &t.location) else {
            return Ok(());
        };
        let reply = self.get(agent, &self.endpoint("download", &[("id", id)]))?;
        if let Some(dir) = dest.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = dest.with_extension("part");
        let mut file = std::fs::File::create(&tmp)?;
        std::io::copy(&mut reply.into_reader(), &mut file)?;
        drop(file);
        std::fs::rename(&tmp, dest)
    }

    /// The song as the server converts it. It sends the original when it
    /// isn't set up for the format, and can't say when it breaks off half
    /// way, so what comes is checked before it's kept.
    fn fetch_converted(
        &self,
        agent: &ureq::Agent,
        t: &Track,
        to: Encoding,
        dest: &Path,
    ) -> std::result::Result<(), NotConverted> {
        let (format, kbps) = match to {
            Encoding::Aac(k) => ("aac", k),
            Encoding::Mp3(k) => ("mp3", k),
            // Servers have no 16-bit Apple Lossless by default.
            Encoding::Alac16 => return Err(NotConverted::ThisOne),
        };
        let id = t.remote_id.as_deref().ok_or(NotConverted::ThisOne)?;
        let kbps = kbps.to_string();
        let url = self.endpoint("stream", &[("id", id), ("format", format), ("maxBitRate", &kbps)]);
        let reply = self.get(agent, &url).map_err(|_| NotConverted::ThisOne)?;
        // Told by its start, so an original isn't downloaded for nothing.
        let mut body = reply.into_reader();
        let mut bytes = Vec::new();
        let read = |r: &mut dyn std::io::Read, b: &mut Vec<u8>| {
            r.read_to_end(b).map_err(|_| NotConverted::ThisOne)
        };
        read(&mut std::io::Read::take(&mut body, 64), &mut bytes)?;
        let mp3 = format == "mp3";
        let tagged = bytes.starts_with(b"ID3");
        let frame = |mask: u8, is: u8| matches!(bytes[..], [0xFF, b, ..] if b & mask == is);
        if !(if mp3 { tagged || frame(0xE6, 0xE2) } else { frame(0xF6, 0xF0) }) {
            return Err(NotConverted::Unsupported);
        }
        read(&mut body, &mut bytes)?;
        let frames = Frames::read(&bytes).ok_or(NotConverted::ThisOne)?;
        let rate = to.resampled(t.sample_rate).or(t.sample_rate);
        let enough = u64::from(t.duration_ms.unwrap_or(0)).saturating_sub(2500);
        if frames.mp3 != mp3
            || rate.is_some_and(|r| r != frames.sample_rate)
            || frames.duration_ms < enough
        {
            return Err(NotConverted::ThisOne);
        }
        (|| -> Result<()> {
            if let Some(dir) = dest.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = dest.with_extension(if mp3 { "part" } else { "part.aac" });
            std::fs::write(&tmp, &bytes)?;
            if mp3 {
                std::fs::rename(&tmp, dest)?;
                return Ok(());
            }
            let wrapped = crate::transcode::wrap_aac(&tmp, dest);
            let _ = std::fs::remove_file(&tmp);
            wrapped
        })()
        .map_err(|_| NotConverted::ThisOne)
    }

    /// Asks for a file, trying again when the connection fails.
    fn get(&self, agent: &ureq::Agent, url: &str) -> std::io::Result<ureq::Response> {
        let mut attempt = 0;
        let reply = loop {
            match agent.get(url).call() {
                Ok(r) => break r,
                Err(ureq::Error::Transport(_)) if attempt < 2 => {
                    attempt += 1;
                    std::thread::sleep(Duration::from_secs(2 * attempt));
                }
                Err(e) => return Err(std::io::Error::other(short(&e))),
            }
        };
        // An error comes back as JSON instead of the file.
        if reply.content_type().contains("json") {
            let body = reply.into_string().unwrap_or_default();
            return Err(std::io::Error::other(format!("the server refused: {body}")));
        }
        Ok(reply)
    }

    /// A song's cover from the server, at most `size` pixels wide; `None`
    /// when it has none or can't be reached.
    pub fn cover(&self, id: &str, size: u32) -> Option<Vec<u8>> {
        let url = self.endpoint("getCoverArt", &[("id", id), ("size", &size.to_string())]);
        let reply = Self::agent().get(&url).call().ok()?;
        if !reply.content_type().starts_with("image/") {
            return None;
        }
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut reply.into_reader(), &mut bytes).ok()?;
        Some(bytes)
    }

    /// Saves the server's cover of each track next to its file
    /// ([`crate::artwork::server_cover`]), for songs whose files have none
    /// built in. Asked for once: a song without one gets an empty file.
    /// Problems reaching the server are left for next time.
    fn fetch_covers(&self, agent: &ureq::Agent, tracks: &[&Track]) {
        for t in tracks {
            let (Some(id), Some(song)) = (&t.remote_id, &t.location) else {
                continue;
            };
            let dest = crate::artwork::server_cover(song);
            if dest.exists() {
                continue;
            }
            // A song that came converted may be the first thing here.
            if let Some(dir) = dest.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let url = self.endpoint("getCoverArt", &[("id", id), ("size", "600")]);
            let bytes = match agent.get(&url).call() {
                Ok(r) if r.content_type().starts_with("image/") => {
                    let mut bytes = Vec::new();
                    if std::io::Read::read_to_end(&mut r.into_reader(), &mut bytes).is_err() {
                        continue;
                    }
                    bytes
                }
                // An error in JSON, or "not found": the server has none.
                Ok(_) | Err(ureq::Error::Status(404, _)) => Vec::new(),
                Err(_) => continue,
            };
            let _ = std::fs::write(&dest, bytes);
        }
    }

    /// Counts a play of the song `id` at `unix_ms`, as a player does.
    pub fn scrobble(&self, id: &str, unix_ms: u64) -> Result<()> {
        self.call(
            "scrobble",
            &[
                ("id", id),
                ("time", &unix_ms.to_string()),
                ("submission", "true"),
            ],
        )
        .map(drop)
    }

    /// Sets the song's rating: 0 (none) to 5 stars.
    pub fn set_rating(&self, id: &str, stars: u8) -> Result<()> {
        self.call(
            "setRating",
            &[("id", id), ("rating", &stars.min(5).to_string())],
        )
        .map(drop)
    }

    /// The server's ID of each playlist, by the persistent ID the library
    /// gives it.
    pub fn playlist_ids(&self) -> Result<std::collections::HashMap<u64, String>> {
        let reply = self.call("getPlaylists", &[])?;
        Ok(reply
            .pointer("/playlists/playlist")
            .and_then(Value::as_array)
            .map(|lists| {
                lists
                    .iter()
                    .filter_map(|p| p.get("id").and_then(Value::as_str))
                    .map(|id| (self.id_for("playlist", id), id.to_owned()))
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Adds songs (server IDs) to the end of a playlist.
    pub fn add_to_playlist(&self, playlist: &str, songs: &[&str]) -> Result<()> {
        let mut params = vec![("playlistId", playlist)];
        params.extend(songs.iter().map(|s| ("songIdToAdd", *s)));
        self.call("updatePlaylist", &params).map(drop)
    }

    /// Makes a playlist of these songs (server IDs).
    pub fn create_playlist(&self, name: &str, songs: &[&str]) -> Result<()> {
        let mut params = vec![("name", name)];
        params.extend(songs.iter().map(|s| ("songId", *s)));
        self.call("createPlaylist", &params).map(drop)
    }
}

fn server_error(msg: impl Into<String>) -> Error {
    Error::Io(std::io::Error::other(msg.into()))
}

/// What iTunes would call the file.
fn kind_of(suffix: &str, bit_rate: Option<u64>) -> &'static str {
    match suffix {
        "mp3" => "MPEG audio file",
        "m4a" | "mp4" | "aac" if bit_rate.is_some_and(|r| r > 500) => "Apple Lossless audio file",
        "m4a" | "mp4" | "aac" => "AAC audio file",
        "flac" => "FLAC audio file",
        "wav" => "WAV audio file",
        "aif" | "aiff" => "AIFF audio file",
        "ogg" | "oga" => "Ogg Vorbis audio file",
        "opus" => "Opus audio file",
        _ => "Audio file",
    }
}

/// The error without its URL, which carries the login token.
fn short(e: &ureq::Error) -> String {
    match e {
        ureq::Error::Status(401 | 403, _) => "the server refused the login".into(),
        ureq::Error::Status(code, _) => format!("the server answered {code}"),
        ureq::Error::Transport(t) => match t.message() {
            Some(m) => format!("{} ({m})", t.kind()),
            None => t.kind().to_string(),
        },
    }
}

/// Percent-encodes a query value.
fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn random(buf: &mut [u8]) {
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = std::io::Read::read_exact(&mut f, buf);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> Server {
        Server {
            url: "https://music.example.com".into(),
            user: "me".into(),
            // md5("sesame" + "c19b2d")
            token: hex(&Md5::digest(b"sesamec19b2d")),
            salt: "c19b2d".into(),
        }
    }

    #[test]
    fn builds_authenticated_requests() {
        let s = server();
        let url = s.endpoint("getPlaylist", &[("id", "a b&c")]);
        assert!(url.starts_with("https://music.example.com/rest/getPlaylist?u=me&t="));
        assert!(url.contains("&s=c19b2d&v=1.16.1&c=bettertunes&f=json&id=a%20b%26c"));
        assert!(!url.contains("sesame"));
        assert_eq!(s.host(), "music.example.com");
    }

    #[test]
    fn errors_leave_the_token_out() {
        let s = server();
        // Nothing listens on port 9 here.
        let local = Server {
            url: "http://127.0.0.1:9".into(),
            ..s
        };
        let e = local.call("ping", &[]).unwrap_err().to_string();
        assert!(!e.contains(&local.token) && !e.contains("t="), "{e}");
        assert!(!e.contains("invalid library file"), "{e}");
    }

    #[test]
    fn reads_songs() {
        let s = server();
        let song: Value = serde_json::from_str(
            r#"{"id":"12Cy/VV","title":"Song","album":"Album","artist":"Band","track":3,"year":2010,
                "size":4459520,"suffix":"MP3","duration":189,"bitRate":188,"playCount":8,"userRating":4,
                "displayAlbumArtist":"Band","samplingRate":44100}"#,
        )
        .unwrap();
        let t = s.track(&song, Path::new("/cache")).unwrap();
        assert_eq!(t.title.as_deref(), Some("Song"));
        assert_eq!(
            (t.track_number, t.year, t.duration_ms),
            (Some(3), Some(2010), Some(189_000))
        );
        assert_eq!((t.play_count, t.rating), (8, Some(80)));
        assert_eq!(t.kind.as_deref(), Some("MPEG audio file"));
        assert_eq!(t.location, Some(PathBuf::from("/cache/12Cy_VV.mp3")));
        assert_eq!(t.remote_id.as_deref(), Some("12Cy/VV"));
        // Stable, and different per server.
        assert_eq!(
            t.persistent_id,
            s.track(&song, Path::new("/x")).unwrap().persistent_id
        );
        let other = Server {
            url: "https://other.example".into(),
            ..server()
        };
        assert_ne!(
            t.persistent_id,
            other
                .track(&song, Path::new("/cache"))
                .unwrap()
                .persistent_id
        );
    }

    /// A server that answers `stream` with `streamed` and `download` with
    /// "original"; returns its address and what it was asked for.
    fn serve(streamed: Vec<u8>) -> (String, std::sync::Arc<Mutex<Vec<String>>>) {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let asked = std::sync::Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        std::thread::spawn(move || {
            for mut c in listener.incoming().flatten() {
                let mut lines = BufReader::new(c.try_clone().unwrap()).lines();
                let line = lines.next().unwrap().unwrap();
                lines.find(|l| l.as_ref().is_ok_and(String::is_empty));
                let what = line.split(['/', '?']).nth(2).unwrap_or_default().to_owned();
                let (kind, body) = match what.as_str() {
                    "stream" => ("audio/mpeg", streamed.clone()),
                    "download" => ("audio/mp4", b"original".to_vec()),
                    _ => ("application/json", b"{}".to_vec()),
                };
                if what == "stream" {
                    assert!(line.contains("&id=s1&format=mp3&maxBitRate=192"), "{line}");
                }
                if what != "getCoverArt" {
                    log.lock().unwrap().push(what);
                }
                let _ = write!(
                    c,
                    "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = c.write_all(&body);
            }
        });
        (url, asked)
    }

    #[test]
    fn takes_songs_the_server_converted() {
        let mut frame = vec![0u8; 626];
        frame[..4].copy_from_slice(&[0xFF, 0xFB, 0xB0, 0]);
        let mp3 = frame.repeat(1000); // 26 seconds
        let dir = std::env::temp_dir().join(format!("bt-served-{}", std::process::id()));
        let original = b"\0\0\0\x20ftypM4A ".to_vec();
        // What the server streams, how long the song is, what's asked for,
        // and whether the converted copy is there at the end.
        for (i, (streamed, ms, asked, converted)) in [
            (mp3.clone(), 26_000, vec!["stream"], true),
            // Broken off half way.
            (mp3, 60_000, vec!["stream", "download"], false),
            // Not set up to convert.
            (original, 26_000, vec!["stream", "download"], false),
        ]
        .into_iter()
        .enumerate()
        {
            let dir = dir.join(i.to_string());
            let (url, log) = serve(streamed);
            let s = Server { url, ..server() };
            let t = Track {
                remote_id: Some("s1".into()),
                location: Some(dir.join("s1.m4a")),
                duration_ms: Some(ms),
                sample_rate: Some(44_100),
                ..Track::default()
            };
            let made = dir.join("mp3-192/s1.mp3");
            let wanted = [Wanted {
                track: &t,
                converted: Some((Encoding::Mp3(192), made.clone())),
            }];
            assert!(s.fetch(&wanted, |_, _| true).is_empty());
            assert_eq!(*log.lock().unwrap(), asked);
            assert_eq!(made.is_file(), converted);
            assert_eq!(dir.join("s1.m4a").is_file(), !converted);
            // Nothing more to ask for the next time.
            s.fetch(&wanted, |_, _| true);
            assert_eq!(log.lock().unwrap().len(), asked.len());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
