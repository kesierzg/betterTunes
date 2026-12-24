//! `bt device info`: what the device says about itself (see
//! `bettertunes_device::info`), plus what betterTunes works out by looking
//! through it: a storage breakdown like iMazing's (audio, video, books,
//! photos, apps, documents, logs), what's on it, and with afc2 what the
//! jailbreak installed.

use crate::jailbreak;
use crate::phone;
use bettertunes_device::afc::{self, Afc};
use bettertunes_device::apps::Installer;
use bettertunes_device::info::{size, Builder, Section};
use bettertunes_device::Device;
use std::collections::BTreeMap;

/// Media in the device's library by kind: count and bytes.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Tally {
    pub count: u64,
    pub bytes: u64,
}

impl Tally {
    fn add(&mut self, bytes: u64) {
        self.count += 1;
        self.bytes += bytes;
    }

    fn show(self, noun: &str) -> Option<String> {
        (self.count > 0).then(|| format!("{} ({} {noun})", size(self.bytes), self.count))
    }
}

#[derive(Debug, Default)]
pub struct Media {
    pub audio: Tally,
    pub video: Tally,
    pub books: Tally,
}

/// Kinds of the iOS 5+ media library's `media_type`: songs are 8, TV
/// shows 512, movies 2048, books 65536 (all seen on devices); other audio
/// kinds are below 256, other video kinds between.
fn kind(media_type: i64) -> usize {
    match media_type {
        t if t >= 65536 => 2,
        t if t >= 256 => 1,
        _ => 0,
    }
}

fn media_library(db: &std::path::Path) -> rusqlite::Result<Media> {
    let conn = rusqlite::Connection::open(db)?;
    let size = if phone::has(&conn, "item_extra", Some("file_size")) {
        "e.file_size"
    } else {
        "0"
    };
    let mut q = conn.prepare(&format!(
        "SELECT i.media_type, {size} FROM item i JOIN item_extra e ON e.item_pid = i.item_pid
         WHERE e.location != ''"
    ))?;
    let mut m = Media::default();
    let rows = q.query_map([], |r| {
        Ok((
            r.get::<_, Option<i64>>(0)?.unwrap_or(8),
            r.get::<_, Option<i64>>(1)?.unwrap_or(0).max(0) as u64,
        ))
    })?;
    for row in rows {
        let (t, bytes) = row?;
        match kind(t) {
            0 => m.audio.add(bytes),
            1 => m.video.add(bytes),
            _ => m.books.add(bytes),
        }
    }
    Ok(m)
}

/// Music, videos and books in the device's library.
fn media(afc: &mut Afc) -> Option<Media> {
    let has = |afc: &mut Afc, p: &str| matches!(afc.file_info(p), Ok(Some(_)));
    if has(afc, "/iTunes_Control/iTunes/MediaLibrary.sqlitedb") {
        return phone::with_database(afc, |db| media_library(db).map_err(|e| e.to_string())).ok();
    }
    // Older firmware: every file the database lists, by its size there.
    let songs = crate::devicemusic::device_songs(afc).ok()?;
    let mut m = Media::default();
    for s in songs {
        let bytes = afc
            .file_info(&s.path)
            .ok()
            .flatten()
            .and_then(|i| i.get("st_size")?.parse().ok())
            .unwrap_or(0);
        let video = [".m4v", ".mp4", ".mov"]
            .iter()
            .any(|e| s.path.to_ascii_lowercase().ends_with(e));
        if video {
            m.video.add(bytes)
        } else {
            m.audio.add(bytes)
        }
    }
    Some(m)
}

/// Files and bytes under `path`.
fn tree(afc: &mut Afc, path: &str) -> Tally {
    let mut t = Tally::default();
    if let Ok((entries, _)) = afc.walk_lenient(path) {
        for e in entries {
            if let Some(s) = e.size {
                t.add(s);
            }
        }
    }
    t
}

/// The books in iBooks' folder. An ePub is often kept unpacked, as a folder
/// of many files.
fn books(afc: &mut Afc) -> Tally {
    let mut names = std::collections::HashSet::new();
    let mut t = Tally::default();
    if let Ok((entries, _)) = afc.walk_lenient("/Books") {
        for e in entries {
            let Some(size) = e.size else { continue };
            t.bytes += size;
            names.extend(book_of(&e.path).map(str::to_owned));
        }
    }
    t.count = names.len() as _;
    t
}

/// The ePub or PDF a file is, or is part of.
fn book_of(path: &str) -> Option<&str> {
    let mut end = 0;
    for part in path.split_inclusive('/') {
        end += part.len();
        let name = part.trim_end_matches('/').to_ascii_lowercase();
        if name.ends_with(".epub") || name.ends_with(".pdf") {
            return Some(path[..end].trim_end_matches('/'));
        }
    }
    None
}

/// The device's own sections followed by betterTunes' findings. `quick`
/// leaves out what takes a while (walking photos, logs, the music
/// database).
pub fn sections(device: &Device, quick: bool) -> Result<Vec<Section>, String> {
    let mut sections = bettertunes_device::info::info(device).map_err(|e| e.to_string())?;
    if quick {
        return Ok(sections);
    }
    let mut b = Builder(Vec::new());
    let mut afc = Afc::new(
        device
            .start_service(afc::SERVICE)
            .map_err(|e| e.to_string())?,
    );
    let media = media(&mut afc).unwrap_or_default();
    let photos = tree(&mut afc, "/DCIM");
    let memos = tree(&mut afc, "/Recordings");
    let synced_books = books(&mut afc);
    drop(afc);
    let apps = Installer::connect(device)
        .and_then(|mut i| i.list(false))
        .unwrap_or_default();
    let app_total: u64 = apps.iter().filter_map(|a| a.size).sum();
    let app_data: u64 = apps.iter().filter_map(|a| a.data_size).sum();
    let logs = device
        .start_service("com.apple.crashreportcopymobile")
        .ok()
        .map(|s| tree(&mut Afc::new(s), "/"))
        .unwrap_or_default();
    let books = Tally {
        count: media.books.count.max(synced_books.count),
        bytes: media.books.bytes.max(synced_books.bytes),
    };

    // "Other": what's used that none of the above explains.
    let (used, free) = used_and_free(&sections);
    let counted = media.audio.bytes
        + media.video.bytes
        + books.bytes
        + photos.bytes
        + memos.bytes
        + app_total
        + logs.bytes;
    let other = used.map(|u| u.saturating_sub(counted));
    b.push(
        "Storage by kind",
        vec![
            ("Audio", media.audio.show("songs")),
            ("Video", media.video.show("videos")),
            ("Books", books.show("books")),
            ("Photos", photos.show("files")),
            ("Voice memos", memos.show("files")),
            (
                "Apps",
                (!apps.is_empty()).then(|| {
                    format!(
                        "{} ({} apps)",
                        size(app_total.saturating_sub(app_data)),
                        apps.len()
                    )
                }),
            ),
            (
                "Documents and data",
                (!apps.is_empty()).then(|| size(app_data)),
            ),
            ("Logs", logs.show("crash reports and logs")),
            ("Other", other.filter(|&o| o > 0).map(size)),
            ("Free", free.map(size)),
        ],
    );
    sections.extend(b.0);
    if let Some(jb) = jailbreak_section(device) {
        // In place of the device's own one-line answer.
        sections.retain(|s| s.title != "Jailbreak");
        sections.push(jb);
    }
    Ok(sections)
}

/// Used and free bytes from the device's Storage section.
fn used_and_free(sections: &[Section]) -> (Option<u64>, Option<u64>) {
    let parse = |s: &str| -> Option<u64> {
        let (n, unit) = s.split_once(' ')?;
        let n: f64 = n.parse().ok()?;
        let mult = match unit {
            "GB" => 1e9,
            "MB" => 1e6,
            "KB" => 1e3,
            _ => return None,
        };
        Some((n * mult) as u64)
    };
    let row = |name: &str| {
        sections
            .iter()
            .filter(|s| s.title == "Storage")
            .flat_map(|s| &s.rows)
            .find(|(l, _)| l == name)
            .and_then(|(_, v)| parse(v))
    };
    (row("Used"), row("Free"))
}

/// Files jailbreak tools leave at the root, and the tool each means.
const MARKERS: &[(&str, &str)] = &[
    ("/.installed_taig", "TaiG"),
    ("/.installed_pangu", "Pangu"),
    ("/.installed_evasi0n", "evasi0n"),
    ("/.installed_yalu", "Yalu"),
    ("/.installed_h3lix", "h3lix"),
    ("/.installed_doubleh3lix", "doubleH3lix"),
    ("/.installed_g0blin", "g0blin"),
    ("/.installed_unc0ver", "unc0ver"),
    ("/.bootstrapped_electra", "Electra"),
    ("/.installed_odyssey", "Odyssey"),
    ("/.installed_taurine", "Taurine"),
    ("/.installed_home_depot", "Home Depot"),
    ("/.installed_phoenix", "Phoenix"),
    ("/.installed_p0laris", "p0laris"),
    ("/.procursus_strapped", "Procursus bootstrap"),
    ("/.cydia_no_stash", "Cydia (no stashing)"),
];

/// Packages that say something about the jailbreak, by what they are.
const NOTABLE: &[(&str, &str)] = &[
    ("cydia", "Cydia"),
    ("org.coolstar.sileo", "Sileo"),
    ("xyz.willy.zebra", "Zebra"),
    ("me.apptapp.installer", "Installer"),
    ("mobilesubstrate", "Substrate"),
    ("com.saurik.substrate.safemode", "Substrate Safe Mode"),
    ("com.ex.substitute", "Substitute"),
    ("science.xnu.substitute", "Substitute"),
    ("org.coolstar.libhooker", "libhooker"),
    ("com.saurik.afc2d", "afc2"),
    ("net.angelxwind.appsyncunified", "AppSync Unified"),
    ("ai.akemi.appsyncunified", "AppSync Unified"),
    ("openssh", "OpenSSH"),
    ("org.thebigboss.preferenceloader", "PreferenceLoader"),
    ("preferenceloader", "PreferenceLoader"),
];

/// What the jailbreak installed, read through afc2.
fn jailbreak_section(device: &Device) -> Option<Section> {
    let mut afc = crate::afc2::Root::Afc(bettertunes_device::apps::root_filesystem(device).ok()?);
    let found = jailbreak::survey(&mut afc).ok()?;
    let mut tools: Vec<&str> = MARKERS
        .iter()
        .filter(|(path, _)| matches!(afc.file_info(path), Ok(Some(_))))
        .map(|(_, name)| *name)
        .collect();
    if !found.root.is_empty() {
        tools.push("rootless (/var/jb)");
    }
    let installed: BTreeMap<&str, &str> = found
        .packages
        .iter()
        .map(|p| (p.id(), p.version()))
        .collect();
    let notable: Vec<String> = NOTABLE
        .iter()
        .filter_map(|(id, name)| installed.get(id).map(|v| format!("{name} {v}")))
        .collect();
    let tweaks = found.packages.iter().filter(|p| !p.is_base()).count();
    let managers: Vec<&str> = {
        let mut m: Vec<&str> = found.sources.iter().map(|(m, _)| m.as_str()).collect();
        m.dedup();
        m
    };
    let repos: usize = {
        let mut urls = Vec::new();
        for (_, path) in &found.sources {
            if let Ok(data) = afc.read_file(path) {
                for u in jailbreak::repos_in_data(path, &data) {
                    if !urls.contains(&u) {
                        urls.push(u);
                    }
                }
            }
        }
        urls.len()
    };
    let apticket = [
        "/System/Library/Caches/apticket.der",
        "/var/mobile/apticket.der",
    ]
    .iter()
    .find_map(|p| {
        afc.file_info(p).ok().flatten().map(|i| {
            format!(
                "{p} ({} bytes)",
                i.get("st_size").cloned().unwrap_or_default()
            )
        })
    });
    let mut b = Builder(Vec::new());
    b.push(
        "Jailbreak",
        vec![
            ("Jailbroken", Some("yes (afc2 installed)".into())),
            ("Tool", (!tools.is_empty()).then(|| tools.join(", "))),
            (
                "Packages",
                Some(format!(
                    "{} installed, {tweaks} of them added (not the jailbreak's own)",
                    found.packages.len()
                )),
            ),
            ("Notable", (!notable.is_empty()).then(|| notable.join(", "))),
            (
                "Sources",
                (!managers.is_empty())
                    .then(|| format!("{repos} repositories ({})", managers.join(", "))),
            ),
            ("Tweak preferences", Some(found.prefs.len().to_string())),
            (
                "Downloaded .debs kept",
                (!found.cached.is_empty()).then(|| found.cached.len().to_string()),
            ),
            ("APTicket", apticket),
        ],
    );
    b.0.pop()
}

/// Files a jailbroken device gives out through afc2 that hold more than
/// lockdown tells: lockdown's own store, the system version, and the
/// installed packages.
const RAW_FILES: &[(&str, &str)] = &[
    (
        "Lockdown store",
        "/var/root/Library/Lockdown/data_ark.plist",
    ),
    (
        "System version",
        "/System/Library/CoreServices/SystemVersion.plist",
    ),
    (
        "Carrier settings",
        "/var/wireless/Library/Preferences/com.apple.commcenter.plist",
    ),
    (
        "SpringBoard",
        "/var/mobile/Library/Preferences/com.apple.springboard.plist",
    ),
];

/// With afc2: the files above (property lists; keys are dropped from the
/// lockdown store's private parts), and the dpkg package list.
pub fn raw_jailbreak(device: &Device) -> Option<plist::Dictionary> {
    use plist::Value;
    let mut afc = crate::afc2::Root::Afc(bettertunes_device::apps::root_filesystem(device).ok()?);
    let mut out = plist::Dictionary::new();
    for (name, path) in RAW_FILES {
        if let Ok(data) = afc.read_file(path) {
            if let Ok(mut v) = plist::from_bytes::<Value>(&data) {
                if let Value::Dictionary(d) = &mut v {
                    // Private keys and certificates stay on the device.
                    let secret: Vec<String> = d
                        .keys()
                        .filter(|k| {
                            let k = k.to_ascii_lowercase();
                            k.contains("privatekey")
                                || k.contains("escrow")
                                || k.contains("certificate")
                        })
                        .cloned()
                        .collect();
                    for k in secret {
                        d.remove(&k);
                    }
                }
                out.insert((*name).into(), v);
            }
        }
    }
    if let Ok(found) = jailbreak::survey(&mut afc) {
        let packages: Vec<Value> = found
            .packages
            .iter()
            .map(|p| {
                let mut d = plist::Dictionary::new();
                for (k, v) in &p.fields {
                    d.insert(k.clone(), v.clone().into());
                }
                Value::Dictionary(d)
            })
            .collect();
        out.insert("Packages".into(), Value::Array(packages));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorts_media_kinds() {
        assert_eq!(kind(8), 0);
        assert_eq!(kind(512), 1);
        assert_eq!(kind(2048), 1);
        assert_eq!(kind(65536), 2);
    }

    #[test]
    fn reads_used_and_free_back() {
        let s = vec![Section {
            title: "Storage",
            rows: vec![
                ("Used".into(), "18.30 GB".into()),
                ("Free".into(), "134 MB".into()),
            ],
        }];
        assert_eq!(used_and_free(&s), (Some(18_300_000_000), Some(134_000_000)));
    }

    #[test]
    fn an_unpacked_book_is_one_book() {
        let book = Some("/Books/Purchases/Alice.epub");
        assert_eq!(book_of("/Books/Purchases/Alice.epub/OEBPS/1.html"), book);
        assert_eq!(book_of("/Books/Purchases/Alice.epub"), book);
        assert_eq!(book_of("/Books/Manual.PDF"), Some("/Books/Manual.PDF"));
        assert_eq!(book_of("/Books/Books.plist"), None);
    }
}
