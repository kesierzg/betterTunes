//! Per-device sync settings, kept as plists in betterTunes' data folder
//! (`~/Library/Application Support/betterTunes/devices` on macOS,
//! `$XDG_DATA_HOME/bettertunes/devices` elsewhere).

use crate::sync::{Conversion, Selection};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Profile {
    /// UDID for iPhones and iPod touches, FireWire GUID for classic iPods.
    pub id: String,
    /// Device name and model when last seen, for showing and matching.
    pub name: String,
    pub model: String,
    pub storage: Option<Storage>,
    pub selection: Selection,
    pub conversion: Conversion,
    /// Remove songs and playlists from the device that aren't chosen. Off,
    /// songs only get added, except on the iPod touch 1G, which is always
    /// synced to match the selection.
    pub remove_others: bool,
    /// Videos on the device to take off at the next sync, by ID: ones
    /// that aren't in the library or in `selection` any more.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub take_off: std::collections::BTreeSet<u64>,
}

impl Profile {
    /// What videos are made into for this device.
    pub fn video_target(&self) -> crate::transcode::VideoTarget {
        crate::transcode::VideoTarget::for_product(&self.model)
    }
}

/// Storage figures from the last time the device was connected.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Storage {
    pub total: u64,
    pub free: u64,
    /// Taken by synced music now; freed when the device is re-synced.
    pub music: u64,
}

impl Storage {
    /// Room for music after a sync, keeping a little free as iTunes does.
    /// The music already there counts only when the sync may replace all
    /// of it (`replaces_music`); otherwise songs another library or iTunes
    /// put there stay, and only free space is room.
    pub fn room_for_music(&self, replaces_music: bool) -> u64 {
        let reserve = (self.total / 100).max(200 << 20);
        let reusable = if replaces_music { self.music } else { 0 };
        (self.free + reusable).saturating_sub(reserve)
    }
}

impl Profile {
    /// Room for music on the device, when its storage is known. Music
    /// already there counts only where a sync replaces it all: with
    /// `remove_others`, or on the iPod touch 1G, which always matches the
    /// selection. (Songs of this selection that are already there count
    /// in the plan too, so the figure is on the safe side.)
    pub fn room_for_music(&self) -> Option<u64> {
        self.storage.map(|s| s.room_for_music(self.replaces_music()))
    }

    /// Whether a sync leaves only the selection on the device: with
    /// `remove_others`, or always on the iPod touch 1G.
    pub fn replaces_music(&self) -> bool {
        self.remove_others || self.model.contains("1st generation")
    }

    pub fn load(id: &str) -> Result<Option<Profile>> {
        match std::fs::read(path(id)?) {
            Ok(bytes) => plist::from_bytes(&bytes)
                .map(Some)
                .map_err(|e| Error::format(format!("profile {id}: {e}"))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self) -> Result<()> {
        let path = path(&self.id)?;
        std::fs::create_dir_all(path.parent().unwrap())?;
        let tmp = path.with_extension("tmp");
        plist::to_file_xml(&tmp, self).map_err(|e| Error::format(e.to_string()))?;
        // It can hold a server login token.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        }
        std::fs::rename(tmp, path)?;
        Ok(())
    }

    /// All saved profiles, by name.
    pub fn all() -> Result<Vec<Profile>> {
        let dir = devices_dir()?;
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut all = Vec::new();
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().is_some_and(|e| e == "plist") {
                if let Some(id) = p.file_stem().and_then(|s| s.to_str()) {
                    all.extend(Profile::load(id)?);
                }
            }
        }
        all.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(all)
    }
}

/// Settings that apply to every device.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Settings {
    /// The library to use instead of this computer's own.
    pub library: Option<PathBuf>,
    /// How the library's song paths map to paths here.
    pub remap: Vec<PathMap>,
    /// The library identity given to iPhones that no iTunes ever synced,
    /// made up once (16 hex digits).
    pub library_id: Option<String>,
    /// A Navidrome (Subsonic) server to use as the library, instead of a
    /// library file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub navidrome: Option<crate::subsonic::Server>,
    /// Where `bt watch` copies each device's new photos when it's plugged
    /// in, by UDID.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub photo_folders: std::collections::BTreeMap<String, PathBuf>,
    /// Faster copying to and from devices (`bt settings fast-transfers`);
    /// on unless turned off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_transfers: Option<bool>,
    /// Whether a Navidrome server converts the songs a device wants
    /// smaller, so only those are downloaded (`bt settings
    /// server-conversion`); on unless turned off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_conversion: Option<bool>,
    /// Whether each full backup is also made by Apple's own tool, as
    /// Finder makes it, where the computer has it (`bt settings
    /// apple-backup`); on unless turned off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apple_backup: Option<bool>,
    /// Folders of IPAs `bt ipas` lists besides its own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ipa_folders: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PathMap {
    pub from: PathBuf,
    pub to: PathBuf,
}

impl Settings {
    fn path() -> Result<PathBuf> {
        Ok(data_dir()?.join("settings.plist"))
    }

    pub fn load() -> Result<Settings> {
        match std::fs::read(Settings::path()?) {
            Ok(bytes) => {
                plist::from_bytes(&bytes).map_err(|e| Error::format(format!("settings: {e}")))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self) -> Result<()> {
        let path = Settings::path()?;
        std::fs::create_dir_all(path.parent().unwrap())?;
        let tmp = path.with_extension("tmp");
        plist::to_file_xml(&tmp, self).map_err(|e| Error::format(e.to_string()))?;
        // It can hold a server login token.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        }
        std::fs::rename(tmp, path)?;
        Ok(())
    }
}

/// For a library on another Mac's disk mounted here, such as
/// `/Volumes/macOS/Users/me/Music/iTunes`, maps that Mac's home folder
/// (`/Users/me`) to where it's mounted (`/Volumes/macOS/Users/me`).
pub fn guess_remap(library: &Path) -> Option<PathMap> {
    let parts: Vec<Component> = library.components().collect();
    let users = parts
        .iter()
        .skip(2)
        .position(|c| c.as_os_str() == "Users")?
        + 2;
    let user = parts.get(users + 1)?;
    let to: PathBuf = parts[..users + 2].iter().collect();
    let from = Path::new("/Users").join(user);
    Some(PathMap { from, to })
}

fn path(id: &str) -> Result<PathBuf> {
    if id.is_empty() || id.contains(['/', '\\']) || id.starts_with('.') {
        return Err(Error::format(format!("bad device id {id:?}")));
    }
    Ok(devices_dir()?.join(format!("{id}.plist")))
}

fn devices_dir() -> Result<PathBuf> {
    Ok(data_dir()?.join("devices"))
}

fn home() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| Error::format("HOME is not set"))
}

/// betterTunes' data folder.
pub fn data_dir() -> Result<PathBuf> {
    let home = home()?;
    Ok(if cfg!(target_os = "macos") {
        home.join("Library/Application Support/betterTunes")
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/share"))
            .join("bettertunes")
    })
}

/// This computer's name, as shown to devices.
pub fn host_name() -> String {
    std::process::Command::new("hostname")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().trim_end_matches(".local").to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "betterTunes".into())
}

/// Where converted files are kept between syncs.
pub fn cache_dir() -> Result<PathBuf> {
    let home = home()?;
    Ok(if cfg!(target_os = "macos") {
        home.join("Library/Caches/betterTunes")
    } else {
        std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".cache"))
            .join("bettertunes")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::PlaylistRef;

    #[test]
    fn round_trips_as_plist() {
        let profile = Profile {
            id: "abc".into(),
            name: "iPod".into(),
            storage: Some(Storage {
                total: 16 << 30,
                free: 15 << 30,
                music: 1 << 29,
            }),
            selection: Selection {
                playlists: vec![PlaylistRef {
                    persistent_id: Some("1111222233334444".into()),
                    name: "Favourites".into(),
                }],
                genres: vec!["Pop".into()],
                ..Selection::default()
            },
            conversion: Conversion::Aac { kbps: 256 },
            take_off: [0xB7B7_0000_0000_0001].into(),
            ..Profile::default()
        };
        let mut xml = Vec::new();
        plist::to_writer_xml(&mut xml, &profile).unwrap();
        let back: Profile = plist::from_bytes(&xml).unwrap();
        assert_eq!(back, profile);
        assert!(path("../x").is_err());
    }

    #[test]
    fn guesses_where_another_macs_home_is_mounted() {
        let map = guess_remap(Path::new(
            "/Volumes/macOS/Users/me/Music/iTunes/iTunes Library.itl",
        ))
        .unwrap();
        assert_eq!(map.from, Path::new("/Users/me"));
        assert_eq!(map.to, Path::new("/Volumes/macOS/Users/me"));
        let linux = guess_remap(Path::new("/media/me/macOS/Users/me/Music/iTunes")).unwrap();
        assert_eq!(linux.to, Path::new("/media/me/macOS/Users/me"));
        // This computer's own library needs no mapping.
        assert_eq!(guess_remap(Path::new("/Users/me/Music/iTunes")), None);
    }
}
