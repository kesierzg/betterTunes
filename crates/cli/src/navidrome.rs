//! Using a Navidrome (Subsonic) server as the library: downloading the
//! songs a device needs before syncing or converting them.

use crate::push::Event;
use bettertunes_core::profile::{self, Profile, Settings};
use bettertunes_core::sync::{self, Remap};
use bettertunes_core::Library;

/// Downloads the songs `profile` would put on its device that aren't in
/// the cache yet. Returns the ones that failed, as messages.
pub fn fetch(
    lib: &Library,
    profile: &Profile,
    remap: &Remap,
    progress: &(dyn Fn(Event) + Sync),
) -> Vec<String> {
    if !lib.tracks.iter().any(|t| t.remote_id.is_some()) {
        return Vec::new();
    }
    let Some(server) = Settings::load().ok().and_then(|s| s.navidrome) else {
        return vec!["the library is from a Navidrome server that isn't set up any more (`bt library --navidrome URL`)".into()];
    };
    let plan = sync::plan(lib, &profile.selection, profile.conversion, remap, false);
    let tracks: Vec<_> = plan.items.iter().map(|i| i.track).collect();
    progress(Event::Step("Downloading songs from the server"));
    server
        .fetch(&tracks, |done, total, _| {
            if total > 0 {
                progress(Event::Downloading { done, total });
            }
            true
        })
        .into_iter()
        .map(|(t, e)| format!("{}: couldn't download ({e})", crate::sync::track_name(t)))
        .collect()
}

/// The server's library, read afresh.
pub fn open(server: &bettertunes_core::subsonic::Server) -> Result<Library, String> {
    let cache = profile::cache_dir().map_err(|e| e.to_string())?;
    server.library(&cache).map_err(|e| e.to_string())
}
