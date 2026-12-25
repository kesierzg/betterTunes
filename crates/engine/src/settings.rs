//! `bt jailbreak settings`: a device's own settings (Apple's, not tweaks')
//! saved to a folder and put on another device, for moving to a new phone
//! without a backup restore (which a tethered or mismatched device may
//! not take).
//!
//! Files are read through afc2. Loading writes them over SSH in one go:
//! the Apple apps that keep these files open are stopped first, so none
//! writes its old copy back, then the files are given to mobile and the
//! device resprings (no restart). What the device had is saved first.
//!
//! Passwords (Wi-Fi, Mail, accounts) aren't files here: they're in the
//! keychain, which is locked to the device, and keychain.rs moves them
//! item by item. Wallpapers are redrawn for the other
//! screen's size, in the layout of the other device's own wallpaper file.

use crate::afc2::Root;
use bettertunes_device::Device;
use clap::Subcommand;
use plist::{Dictionary, Value};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Subcommand)]
pub enum SettingsCommand {
    /// Save the device's settings into a folder.
    Save {
        dir: PathBuf,
        /// Which groups (comma-separated; default all): general,
        /// accessibility, sounds, keyboard, notifications, wifi, wallpaper,
        /// apps; and, only when named, messages, calls, notes.
        #[arg(long, value_delimiter = ',')]
        only: Vec<String>,
    },
    /// Put saved settings on the device. Its own are saved first, into
    /// "DIR/before <UDID> <time>". Needs SSH on the device; it resprings.
    Load {
        dir: PathBuf,
        #[arg(long, value_delimiter = ',')]
        only: Vec<String>,
        #[arg(long)]
        yes: bool,
    },
}

const PREFS: &str = "/var/mobile/Library/Preferences";
const SPRINGBOARD: &str = "/var/mobile/Library/SpringBoard";
const MANIFEST: &str = "Settings.plist";

/// A group of settings: files in the preferences folder, other files, and
/// whole folders.
struct Group {
    name: &'static str,
    what: &'static str,
    prefs: &'static [&'static str],
    folders: &'static [&'static str],
    /// Other single files, by full path.
    files: &'static [&'static str],
    /// Data rather than settings (Messages, calls, Notes): taken only when
    /// named. Its folders are replaced whole, databases and their
    /// journals together.
    data: bool,
    /// What holds these files open, stopped before they go in.
    holders: &'static [&'static str],
}

/// For the settings groups' fields that most leave empty.
const NONE: &[&str] = &[];

const GROUPS: &[Group] = &[
    Group {
        name: "general",
        what: "language, region, keyboards, auto-lock, Settings' own choices",
        prefs: &[
            ".GlobalPreferences.plist",
            "com.apple.Preferences.plist",
            "com.apple.springboard.plist",
            "com.apple.preferences.datetime.plist",
            "com.apple.keyboard.plist",
        ],
        folders: &[],
        files: NONE,
        data: false,
        holders: NONE,
    },
    Group {
        name: "accessibility",
        what: "Accessibility",
        prefs: &["com.apple.Accessibility.plist"],
        folders: &[],
        files: NONE,
        data: false,
        holders: NONE,
    },
    Group {
        name: "sounds",
        what: "sounds and vibration",
        // iOS 6 names it with a hyphen.
        prefs: &["com.apple.preferences-sounds.plist", "com.apple.preferences.sounds.plist"],
        folders: &[],
        files: NONE,
        data: false,
        holders: NONE,
    },
    Group {
        name: "keyboard",
        what: "learned words and text shortcuts",
        prefs: &[],
        folders: &["/var/mobile/Library/Keyboard"],
        files: NONE,
        data: false,
        holders: NONE,
    },
    Group {
        name: "notifications",
        what: "Notification Center and Do Not Disturb",
        prefs: &[],
        folders: &["/var/mobile/Library/BulletinBoard"],
        files: NONE,
        data: false,
        holders: &["BTServer", "bulletinboardd"],
    },
    Group {
        name: "wifi",
        what: "known Wi-Fi networks (their passwords move with \"passwords\")",
        prefs: &[],
        folders: &[],
        files: &["/var/preferences/SystemConfiguration/com.apple.wifi.plist"],
        data: false,
        holders: &["wifid"],
    },
    Group {
        name: "wallpaper",
        what: "home and lock screen wallpapers",
        prefs: &[],
        folders: &[],
        files: NONE,
        data: false,
        holders: NONE,
    },
    Group {
        name: "apps",
        what: "Apple apps' settings: Safari, Messages, Phone, Music, Mail, Clock alarms, \
               Weather and Stocks lists, Calendar, Notes, Camera, Photos, Maps, Compass",
        prefs: &[
            "com.apple.mobilesafari.plist",
            "com.apple.MobileSMS.plist",
            "com.apple.mobilephone.plist",
            "com.apple.mobileipod.plist",
            "com.apple.mobilemail.plist",
            "com.apple.mobiletimer.plist",
            "com.apple.weather.plist",
            "com.apple.stocks.plist",
            "com.apple.mobilecal.plist",
            "com.apple.mobilenotes.plist",
            "com.apple.camera.plist",
            "com.apple.mobileslideshow.plist",
            "com.apple.Maps.plist",
            "com.apple.compass.plist",
            "com.apple.VoiceMemos.plist",
            "com.apple.youtube.plist",
        ],
        folders: &[],
        files: NONE,
        data: false,
        holders: NONE,
    },
    Group {
        name: "messages",
        what: "Messages: conversations and their attachments",
        prefs: &[],
        folders: &["/var/mobile/Library/SMS"],
        files: NONE,
        data: true,
        holders: &["MobileSMS", "imagent", "IMDPersistenceAgent", "CommCenter", "CommCenterClassic"],
    },
    Group {
        name: "calls",
        what: "call history",
        prefs: &[],
        // iOS 7 and older, then 8 and later.
        folders: &["/var/wireless/Library/CallHistory", "/var/mobile/Library/CallHistoryDB"],
        files: NONE,
        data: true,
        holders: &["MobilePhone", "CommCenter", "CommCenterClassic", "callhistorysyncd"],
    },
    Group {
        name: "notes",
        what: "Notes",
        prefs: &[],
        folders: &["/var/mobile/Library/Notes"],
        files: NONE,
        data: true,
        holders: &["MobileNotes", "dataaccessd"],
    },
];

/// Processes that hold these files and would write them back: stopped
/// before the files go in (SpringBoard last, by the respring).
const HOLDERS: &[&str] = &[
    "Preferences",
    "MobileSafari",
    "MobileSMS",
    "MobilePhone",
    "MobileMail",
    "MobileTimer",
    "Weather",
    "Stocks",
    "MobileCal",
    "MobileNotes",
    "MobileSlideShow",
    "Camera",
    "Maps",
    "Compass",
    "VoiceMemos",
    "MobileMusicPlayer",
    "YouTube",
];

fn fail(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// The device's settings (of these groups; all when empty) saved into
/// `dir`.
pub fn save_to(device: &Device, dir: &Path, only: &[String], out: &mut impl Write) -> Result<(), String> {
    let groups = chosen(only)?;
    let mut afc = afc2(device)?;
    let saved = save(device, &mut afc, dir, &groups, out)?;
    writeln!(out, "Saved {saved} settings files.").map_err(fail)
}

pub fn run(device: &Device, command: SettingsCommand, out: &mut impl Write) -> Result<(), String> {
    match command {
        SettingsCommand::Save { dir, only } => {
            let groups = chosen(&only)?;
            let mut afc = afc2(device)?;
            let saved = save(device, &mut afc, &dir, &groups, out)?;
            writeln!(out, "Saved {} files to {}.", saved, dir.display()).map_err(fail)
        }
        SettingsCommand::Load { dir, only, yes } => load(device, &dir, &only, yes, out),
    }
}

fn chosen(only: &[String]) -> Result<Vec<&'static Group>, String> {
    if only.is_empty() {
        return Ok(GROUPS.iter().filter(|g| !g.data).collect());
    }
    only.iter()
        .map(|n| {
            GROUPS.iter().find(|g| g.name == n.as_str()).ok_or_else(|| {
                let names: Vec<_> = GROUPS.iter().map(|g| g.name).collect();
                format!("no settings group \"{n}\" (there are {})", names.join(", "))
            })
        })
        .collect()
}

fn afc2(device: &Device) -> Result<Root<'_>, String> {
    Root::open(device)
        .map_err(|e| format!("settings need afc2 or SSH on the device (`bt jailbreak setup`): {e}"))
}

fn value(device: &Device, key: &str) -> String {
    device
        .session()
        .ok()
        .and_then(|mut s| s.get_value(key).ok().flatten())
        .and_then(|v| v.as_string().map(str::to_owned))
        .unwrap_or_default()
}

/// Where a device file goes in the folder: under "files", by its path.
fn local(dir: &Path, path: &str) -> PathBuf {
    dir.join("files").join(path.trim_start_matches('/'))
}

/// The device's files of these groups into `dir`, with a manifest: the
/// files by group, and the device they came from.
fn save(
    device: &Device,
    afc: &mut Root,
    dir: &Path,
    groups: &[&Group],
    out: &mut impl Write,
) -> Result<usize, String> {
    std::fs::create_dir_all(dir).map_err(fail)?;
    let mut manifest = Dictionary::new();
    for key in ["ProductType", "ProductVersion", "DeviceName"] {
        manifest.insert(key.into(), value(device, key).into());
    }
    let mut total = 0;
    let mut by_group = Dictionary::new();
    // Over SSH, everything in two goes rather than file by file.
    let named: Vec<String> = groups
        .iter()
        .flat_map(|g| g.prefs.iter().map(|p| format!("{PREFS}/{p}")).chain(g.files.iter().map(|f| f.to_string())))
        .collect();
    afc.prefetch(&named, false)?;
    let folders: Vec<String> = groups
        .iter()
        .flat_map(|g| g.folders.iter().map(|f| f.to_string()))
        .collect();
    afc.prefetch(&folders, true)?;
    for g in groups {
        let mut paths: Vec<String> = Vec::new();
        for p in g.prefs {
            paths.push(format!("{PREFS}/{p}"));
        }
        paths.extend(g.files.iter().map(|f| f.to_string()));
        for folder in g.folders {
            if let Ok(entries) = afc.walk(folder) {
                paths.extend(entries.into_iter().filter(|e| e.size.is_some()).map(|e| e.path));
            }
        }
        if g.name == "wallpaper" {
            if let Ok(names) = afc.read_dir(SPRINGBOARD) {
                paths.extend(
                    names
                        .into_iter()
                        .filter(|n| is_wallpaper(n))
                        .map(|n| format!("{SPRINGBOARD}/{n}")),
                );
            }
        }
        let mut got = Vec::new();
        for path in paths {
            // A file the device doesn't have is simply left out.
            let Ok(data) = afc.read_file(&path) else { continue };
            let dest = local(dir, &path);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).map_err(fail)?;
            }
            std::fs::write(&dest, &data).map_err(fail)?;
            got.push(Value::String(path));
        }
        writeln!(out, "  {:14} {} files", g.name, got.len()).map_err(fail)?;
        total += got.len();
        by_group.insert(g.name.into(), Value::Array(got));
    }
    manifest.insert("Groups".into(), Value::Dictionary(by_group));
    plist::to_file_xml(dir.join(MANIFEST), &manifest).map_err(fail)?;
    Ok(total)
}

fn is_wallpaper(name: &str) -> bool {
    name.contains("Background") && (name.ends_with(".cpbitmap") || name.ends_with(".jpg") || name.ends_with(".png"))
}

pub fn load(device: &Device, dir: &Path, only: &[String], yes: bool, out: &mut impl Write) -> Result<(), String> {
    load_then(device, dir, only, yes, true, out)
}

/// `load`, respringing afterwards only with `respring` (`bt restore` puts
/// in several such parts, and resprings after the last).
pub fn load_then(
    device: &Device,
    dir: &Path,
    only: &[String],
    yes: bool,
    respring: bool,
    out: &mut impl Write,
) -> Result<(), String> {
    let manifest: Dictionary = plist::from_file(dir.join(MANIFEST))
        .map_err(|e| format!("{}: not a settings folder from `settings save` ({e})", dir.display()))?;
    let saved = manifest
        .get("Groups")
        .and_then(Value::as_dictionary)
        .ok_or("the settings folder lists no groups")?;
    let groups: Vec<&Group> = chosen(only)?
        .into_iter()
        .filter(|g| saved.get(g.name).and_then(Value::as_array).is_some_and(|a| !a.is_empty()))
        .collect();
    if groups.is_empty() {
        return Err("nothing saved in those groups".into());
    }
    if !crate::ssh::available(device) {
        return Err("putting settings in needs SSH on the device (OpenSSH from Cydia)".into());
    }
    let from = |k: &str| manifest.get(k).and_then(Value::as_string).unwrap_or("?").to_owned();
    let (from_version, here_version) = (from("ProductVersion"), value(device, "ProductVersion"));
    writeln!(
        out,
        "From {} ({}, iOS {from_version}) onto {} ({}, iOS {here_version}):",
        from("DeviceName"),
        from("ProductType"),
        value(device, "DeviceName"),
        value(device, "ProductType"),
    )
    .map_err(fail)?;
    for g in &groups {
        let n = saved[g.name].as_array().map_or(0, Vec::len);
        writeln!(out, "  {:14} {n} files: {}", g.name, g.what).map_err(fail)?;
    }
    let major = |v: &str| v.split('.').next().unwrap_or("").to_owned();
    if major(&from_version) != major(&here_version) {
        writeln!(
            out,
            "These settings come from another iOS version: some may not be understood, or may be reset."
        )
        .map_err(fail)?;
    }
    writeln!(
        out,
        "Passwords (Wi-Fi, Mail, accounts) aren't among these settings: the passwords part of \
         `bt backup` and `bt restore` moves them."
    )
    .map_err(fail)?;
    if !yes && !crate::device::confirm("Replace this device's settings and respring it?")? {
        writeln!(out, "Nothing changed.").map_err(fail)?;
        return Ok(());
    }

    // What the device has now, first.
    let stamp = chrono_stamp();
    let before = dir.join(format!("before {} {stamp}", device.udid));
    writeln!(out, "Saving this device's settings to {}:", before.display()).map_err(fail)?;
    let mut afc = afc2(device)?;
    save(device, &mut afc, &before, &groups, out)?;
    drop(afc);

    // The files to send: (device path, local file).
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    let staging = dir.join(format!(".converted {stamp}"));
    let mut notes = Vec::new();
    for g in &groups {
        for path in saved[g.name].as_array().into_iter().flatten().filter_map(Value::as_string) {
            if !safe_path(path) {
                return Err(format!("odd path in the settings folder: {path}"));
            }
            let src = local(dir, path);
            if path.ends_with(".cpbitmap") {
                // Redrawn in the layout of this device's own file.
                let template = std::fs::read(local(&before, path)).ok();
                let data = std::fs::read(&src).map_err(fail)?;
                match template.as_deref().and_then(|t| convert_cpbitmap(&data, t)) {
                    Some(new) => {
                        let dest = local(&staging, path);
                        std::fs::create_dir_all(dest.parent().unwrap()).map_err(fail)?;
                        std::fs::write(&dest, new).map_err(fail)?;
                        files.push((path.to_owned(), dest));
                    }
                    None => notes.push(format!(
                        "{} not changed: this device has no wallpaper there to match, or its format isn't known",
                        path.rsplit('/').next().unwrap_or(path)
                    )),
                }
                continue;
            }
            files.push((path.to_owned(), src));
        }
    }
    let named: Vec<(String, &Path)> = files
        .iter()
        .map(|(p, f)| (p.trim_start_matches('/').to_owned(), f.as_path()))
        .collect();
    let archive = crate::ssh::tar(&named)?;
    let _ = std::fs::remove_dir_all(&staging);

    let mut holders: Vec<&str> = HOLDERS.to_vec();
    for g in &groups {
        holders.extend(g.holders.iter().filter(|h| !holders.contains(h)).collect::<Vec<_>>());
    }
    // Folders replaced whole: the ones of data groups that files go into.
    let replaced: Vec<&str> = groups
        .iter()
        .filter(|g| g.data)
        .flat_map(|g| g.folders.iter().copied())
        .filter(|f| files.iter().any(|(p, _)| p.starts_with(&format!("{f}/"))))
        .collect();
    let mut script = String::new();
    script.push_str(&format!("killall -9 {} 2>/dev/null\n", holders.join(" ")));
    for f in &replaced {
        let q = crate::ssh::quote(f);
        let old = crate::ssh::quote(&format!("{f}.bt-old"));
        script.push_str(&format!("rm -rf {old}; [ -e {q} ] && mv {q} {old}\n"));
    }
    // If unpacking fails, what the device had goes back where it was.
    let mut undo = String::new();
    for f in &replaced {
        let q = crate::ssh::quote(f);
        let old = crate::ssh::quote(&format!("{f}.bt-old"));
        undo.push_str(&format!("[ -e {old} ] && {{ rm -rf {q}; mv {old} {q}; }}; "));
    }
    script.push_str(&format!("cd / && tar xf - || {{ {undo}exit 1; }}\n"));
    for f in &replaced {
        // The owner the folder had (CallHistory is _wireless's), else mobile.
        let q = crate::ssh::quote(f);
        let old = crate::ssh::quote(&format!("{f}.bt-old"));
        let fallback = if f.starts_with("/var/wireless/") { "_wireless:_wireless" } else { "mobile:mobile" };
        script.push_str(&format!(
            "chown -R --reference={old} {q} 2>/dev/null || chown -R {fallback} {q}\nrm -rf {old}\n"
        ));
    }
    for (p, _) in &files {
        if p.starts_with("/var/mobile/") && !replaced.iter().any(|f| p.starts_with(&format!("{f}/"))) {
            script.push_str(&format!("chown mobile:mobile {}\n", crate::ssh::quote(p)));
        }
    }
    if respring {
        script.push_str("killall -9 backboardd SpringBoard 2>/dev/null\n");
    }
    script.push_str("exit 0\n");
    writeln!(out, "Putting {} files in over SSH...", files.len()).map_err(fail)?;
    if crate::ssh::run(device, &script, Some(archive))? != 0 {
        return Err("the files couldn't be unpacked on the device".into());
    }
    for n in notes {
        writeln!(out, "  {n}").map_err(fail)?;
    }
    let when = if respring { "the device resprings" } else { "it takes effect at the respring after the last part" };
    writeln!(out, "Done; {when}. To undo: bt jailbreak settings load \"{}\"", before.display())
        .map_err(fail)?;
    Ok(())
}

fn safe_path(p: &str) -> bool {
    p.starts_with("/var/") && !p.split('/').any(|c| c == "..") && !p.contains('\n')
}

fn chrono_stamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    secs.to_string()
}

/// A cpbitmap's layout: rows of BGRA pixels, each row padded to a multiple
/// of 8 pixels, then a trailer: on iOS 6 a small binary plist, its length,
/// the width and height, and two more words (70 bytes for a 640x960
/// wallpaper). The width and height are found by trying the words near the
/// end until the pixels and a trailer that holds them add up to the
/// file's length.
#[derive(Debug, PartialEq)]
struct Layout {
    width: usize,
    height: usize,
    trailer: usize,
}

fn cpbitmap_layout(data: &[u8]) -> Option<Layout> {
    let le = |o: usize| data.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize);
    for back in (8..=32).step_by(4) {
        let at = data.len().checked_sub(back)?;
        let (Some(width), Some(height)) = (le(at), le(at + 4)) else { continue };
        if !(16..=4096).contains(&width) || !(16..=4096).contains(&height) {
            continue;
        }
        let pixels = width.div_ceil(8) * 8 * height * 4;
        let Some(trailer) = data.len().checked_sub(pixels) else { continue };
        if (back..=1024).contains(&trailer) {
            return Some(Layout { width, height, trailer });
        }
    }
    None
}

/// A wallpaper redrawn to fill the screen of `template` (the other
/// device's own wallpaper file), in that file's layout and trailer.
fn convert_cpbitmap(data: &[u8], template: &[u8]) -> Option<Vec<u8>> {
    let (from, to) = (cpbitmap_layout(data)?, cpbitmap_layout(template)?);
    if from.width == to.width && from.height == to.height {
        return Some(data.to_vec());
    }
    let stride = from.width.div_ceil(8) * 8;
    let mut img = image::RgbaImage::new(from.width as u32, from.height as u32);
    for (x, y, px) in img.enumerate_pixels_mut() {
        let o = (y as usize * stride + x as usize) * 4;
        *px = image::Rgba([data[o + 2], data[o + 1], data[o], data[o + 3]]);
    }
    let img = image::DynamicImage::ImageRgba8(img)
        .resize_to_fill(to.width as u32, to.height as u32, image::imageops::FilterType::Lanczos3)
        .to_rgba8();
    let stride = to.width.div_ceil(8) * 8;
    let mut new = vec![0u8; stride * to.height * 4];
    for (x, y, px) in img.enumerate_pixels() {
        let o = (y as usize * stride + x as usize) * 4;
        new[o..o + 4].copy_from_slice(&[px[2], px[1], px[0], px[3]]);
    }
    new.extend_from_slice(&template[template.len() - to.trailer..]);
    Some(new)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As iOS 6 writes them: pixels, a 46-byte plist, then its length,
    /// width, height, 0, 1 and a last word.
    fn bitmap(width: usize, height: usize, bgra: [u8; 4]) -> Vec<u8> {
        let stride = width.div_ceil(8) * 8;
        let mut d: Vec<u8> = (0..stride * height).flat_map(|_| bgra).collect();
        d.extend(b"bplist00");
        d.extend([0u8; 38]);
        for v in [46, width as u32, height as u32, 0, 1, 0xcba4_3291] {
            d.extend(v.to_le_bytes());
        }
        d
    }

    #[test]
    fn reads_cpbitmap_sizes() {
        assert_eq!(
            cpbitmap_layout(&bitmap(20, 30, [0; 4])),
            Some(Layout { width: 20, height: 30, trailer: 70 })
        );
        assert_eq!(cpbitmap_layout(b"not a bitmap at all, really not"), None);
    }

    #[test]
    fn redraws_wallpaper_for_another_screen() {
        let old = bitmap(32, 48, [10, 20, 30, 255]);
        let template = bitmap(32, 57, [0, 0, 0, 255]);
        let new = convert_cpbitmap(&old, &template).unwrap();
        assert_eq!(new.len(), template.len());
        assert_eq!(cpbitmap_layout(&new), Some(Layout { width: 32, height: 57, trailer: 70 }));
        // Blue, green, red kept in their places.
        assert_eq!(&new[..4], &[10, 20, 30, 255]);
        // Same size: unchanged.
        assert_eq!(convert_cpbitmap(&old, &old).unwrap(), old);
    }

    #[test]
    fn groups_by_name() {
        // Data only when named.
        assert!(chosen(&[]).unwrap().iter().all(|g| !g.data));
        assert!(chosen(&["messages".into()]).unwrap()[0].data);
        assert_eq!(chosen(&["sounds".into()]).unwrap()[0].name, "sounds");
        assert!(chosen(&["nope".into()]).is_err());
    }

    #[test]
    fn only_paths_under_var() {
        assert!(safe_path("/var/mobile/Library/Preferences/a.plist"));
        assert!(!safe_path("/etc/passwd"));
        assert!(!safe_path("/var/mobile/../../etc/x"));
    }
}
