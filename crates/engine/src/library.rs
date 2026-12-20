//! Which library to read: `--library`, the one chosen with `bt library`
//! (another Mac's, or a Navidrome server), or this computer's own.

use crate::navidrome;
use bettertunes_core::profile::Settings;
use bettertunes_core::sync::Remap;
use bettertunes_core::Library;
use std::path::PathBuf;

/// The library to use: `--library`, else the one set with `bt library`,
/// else this computer's own. A set library that isn't there (another Mac's
/// disk not mounted) is an error rather than a reason to use this one's.
pub fn library_path(arg: Option<PathBuf>) -> Option<PathBuf> {
    if arg.is_some() {
        return arg;
    }
    if let Some(path) = Settings::load().unwrap_or_default().library {
        if path.exists() {
            return Some(path);
        }
        crate::note!(
            "bt: the library set with `bt library` isn't there: {}\n    \
             Is the other Mac's disk mounted? (`bt library --reset` uses this computer's)",
            path.display()
        );
        return None;
    }
    let found = Library::default_paths().into_iter().find(|p| p.exists());
    if found.is_none() {
        crate::note!("bt: no library found; choose one with `bt library PATH`");
    }
    found
}

/// `--remap` options, else the mapping saved with `bt library`.
pub fn remap(args: Vec<(PathBuf, PathBuf)>) -> Remap {
    if !args.is_empty() {
        return Remap(args);
    }
    let saved = Settings::load().unwrap_or_default().remap;
    Remap(saved.into_iter().map(|m| (m.from, m.to)).collect())
}

/// Opens the library to use (see [`library_path`]), or the Navidrome server
/// chosen with `bt library`. Says why on failure.
pub fn open_library(path: Option<PathBuf>) -> Option<(Library, PathBuf)> {
    if path.is_none() {
        if let Some(server) = Settings::load().unwrap_or_default().navidrome {
            return match navidrome::open(&server) {
                Ok(mut lib) => {
                    lib.classify();
                    Some((lib, PathBuf::from(&server.url)))
                }
                Err(e) => {
                    crate::note!("bt: {e}");
                    None
                }
            };
        }
    }
    let path = library_path(path)?;
    match Library::open(&path) {
        Ok(lib) => Some((lib, path)),
        Err(e) => {
            crate::note!("bt: {}: {e}", path.display());
            None
        }
    }
}

