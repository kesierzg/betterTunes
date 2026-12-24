//! Using a Navidrome (Subsonic) server as the library: downloading the
//! songs a device needs before syncing, converted by the server where the
//! device's settings ask for smaller ones.

use crate::push::Event;
use bettertunes_core::profile::{self, Profile, Settings};
use bettertunes_core::pull::{Changes, Pending};
use bettertunes_core::subsonic::Wanted;
use bettertunes_core::sync::{self, Action, Remap};
use bettertunes_core::{transcode, Library};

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
    let there = Settings::load().ok().and_then(|s| s.server_conversion) != Some(false);
    let cache = match profile::cache_dir() {
        Ok(c) => c,
        Err(e) => return vec![e.to_string()],
    };
    let wanted: Vec<Wanted> = plan
        .items
        .iter()
        .map(|i| Wanted {
            track: i.track,
            converted: match i.action {
                Action::Convert { to } if there => {
                    Some((to, transcode::cached_path(&cache, i.track, to)))
                }
                _ => None,
            },
        })
        .collect();
    progress(Event::Step("Downloading songs from the server"));
    server
        .fetch(&wanted, |done, total| {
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

/// Whether the library is a Navidrome server's.
pub fn is_server_library(lib: &Library) -> bool {
    lib.tracks.iter().any(|t| t.remote_id.is_some())
}

/// Unix time in milliseconds of a "last played" date (seconds since 1904,
/// local time).
fn unix_ms(mac_local: u32) -> u64 {
    let local = i64::from(mac_local) - 2_082_844_800;
    let unix = local - crate::phone::utc_offset(local);
    (unix.max(0) as u64) * 1000
}

/// Sends a device's changes to the server: plays (as scrobbles, one per
/// play), ratings, and songs added to playlists or new playlists. Skips
/// have nowhere to go. Then the pending list is pruned against the server's
/// library as it is now. Returns what was done, in words.
pub fn apply(lib: &Library, changes: &Changes, profile: &Profile) -> Result<String, String> {
    let server = Settings::load()
        .ok()
        .and_then(|s| s.navidrome)
        .ok_or("the library is from a Navidrome server that isn't set up any more")?;
    let fail = |e: bettertunes_core::Error| e.to_string();
    let remote = |id: u64| lib.track(id).and_then(|t| t.remote_id.as_deref());
    let (mut plays, mut ratings) = (0u32, 0usize);
    let now_ms = crate::push::unix_now() * 1000;
    for stat in &changes.stats {
        let Some(id) = u64::from_str_radix(&stat.track, 16).ok() else {
            continue;
        };
        let (Some(track), Some(song)) = (lib.track(id), remote(id)) else {
            continue;
        };
        // Scrobbles a second apart, ending at the last play.
        let new = stat.play_count.saturating_sub(track.play_count);
        let last = stat.last_played.map_or(now_ms, unix_ms);
        for i in 0..new {
            server
                .scrobble(song, last.saturating_sub(u64::from(new - 1 - i) * 1000))
                .map_err(fail)?;
            plays += 1;
        }
        if let Some(r) = stat.rating {
            if Some(r) != track.rating {
                server.set_rating(song, r.div_ceil(20)).map_err(fail)?;
                ratings += 1;
            }
        }
    }
    let mut added = 0;
    if !changes.additions.is_empty() {
        let ids = server.playlist_ids().map_err(fail)?;
        for a in &changes.additions {
            let Some(list) = ids.get(&a.playlist) else {
                continue;
            };
            let songs: Vec<&str> = a.tracks.iter().filter_map(|&t| remote(t)).collect();
            if !songs.is_empty() {
                server.add_to_playlist(list, &songs).map_err(fail)?;
                added += songs.len();
            }
        }
    }
    for (name, tracks) in &changes.new_playlists {
        let songs: Vec<&str> = tracks.iter().filter_map(|&t| remote(t)).collect();
        server.create_playlist(name, &songs).map_err(fail)?;
    }
    // What the server shows now no longer needs to wait.
    if let Ok(fresh) = open(&server) {
        if let Ok(mut pending) = Pending::load(&profile.id) {
            pending.prune(&fresh);
            let _ = pending.save(&profile.id);
        }
    }
    Ok(format!(
        "Sent to {}: {plays} plays, {ratings} ratings, {added} songs added to playlists, {} new playlists.",
        server.host(),
        changes.new_playlists.len()
    ))
}

#[cfg(test)]
mod tests {
    #[test]
    fn last_played_dates_become_unix_milliseconds() {
        // 2024-05-01 12:00:00 in local time, as the device keeps it.
        let unix = 1_714_564_800_i64;
        let local = unix + crate::phone::utc_offset(unix);
        let mac = (local + 2_082_844_800) as u32;
        assert_eq!(super::unix_ms(mac), unix as u64 * 1000);
    }
}
