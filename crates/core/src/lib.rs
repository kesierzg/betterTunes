//! Core of betterTunes: the library data model and readers for the
//! iTunes / Music.app library formats.

pub mod artwork;
pub mod atc;
mod bytes;
pub mod bookmarks;
pub mod calendars;
mod chunks;
pub mod clones;
pub mod contacts;
pub mod dpkg;
mod error;
pub mod grappa;
pub mod hash58;
pub mod hash72;
pub mod itl;
pub mod itunesdb;
mod model;
pub mod musicdb;
pub mod plist_xml;
pub mod profile;
pub mod pull;
pub mod subsonic;
pub mod subtitles;
pub mod sync;
pub mod text;
pub mod transcode;
pub mod videos;

pub use error::{Error, Result};
pub use model::{Library, MediaKind, Playlist, Track, VideoKind};

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

impl Library {
    /// Opens a library, detecting its format from the file contents.
    ///
    /// Accepts an iTunes `iTunes Library.itl` or its folder, a Music.app
    /// `Music Library.musiclibrary` bundle or its `Library.musicdb`, or an
    /// XML library export (`iTunes Library.xml`).
    pub fn open(path: &Path) -> Result<Library> {
        let file = if path.is_dir() {
            ["Library.musicdb", "iTunes Library.itl"]
                .iter()
                .map(|name| path.join(name))
                .find(|p| p.exists())
                .ok_or_else(|| Error::format("folder contains no library"))?
        } else {
            path.to_path_buf()
        };
        let data = std::fs::read(&file)?;
        let mut lib = match data.get(..4) {
            Some(b"hfma") => musicdb::parse(&data),
            Some(b"hdfm") => itl::parse(&data),
            _ => plist_xml::parse(&data),
        }?;
        lib.classify();
        Ok(lib)
    }

    /// Works out each track's kind (see [`Track::classify`]).
    pub fn classify(&mut self) {
        self.tracks.iter_mut().for_each(Track::classify);
    }

    /// Default library locations for the current user, most likely first.
    pub fn default_paths() -> Vec<PathBuf> {
        let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
            return Vec::new();
        };
        let music = home.join("Music");
        vec![
            music.join("iTunes/iTunes Library.itl"),
            music.join("Music/Music Library.musiclibrary"),
            music.join("iTunes/iTunes Library.xml"),
            music.join("iTunes/iTunes Music Library.xml"),
        ]
    }
}

/// Maps `f` over `items` on all cores, keeping the order.
pub fn par_map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let results = Mutex::new((0..items.len()).map(|_| None).collect::<Vec<Option<R>>>());
    std::thread::scope(|s| {
        for _ in 0..transcode::default_threads().min(items.len().max(1)) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(item) = items.get(i) else { break };
                let r = f(item);
                results.lock().unwrap()[i] = Some(r);
            });
        }
    });
    results
        .into_inner()
        .unwrap()
        .into_iter()
        .map(Option::unwrap)
        .collect()
}
