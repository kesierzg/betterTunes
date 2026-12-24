//! `bt restore` and `bt transfer`: a folder made by `bt backup` put on a
//! device, part by part (what to take is chosen), and the two in one go
//! from an old phone to a new one: a move like iTunes' "restore from
//! backup", but selective, onto any firmware, and with the jailbreak.
//!
//! Parts go in an order where each has what it needs: the jailbreak first
//! (AppSync lets apps from another device install), then apps and their
//! data, photos, memos, contacts, calendars and bookmarks, iOS settings,
//! and the home screen layout last, once the apps are there.
//! Over SSH nothing restarts the device (a tethered jailbreak wouldn't
//! come back): packages install with dpkg and it resprings.

use crate::backupall::{self, BackupArgs};
use crate::jailbreak::ChoiceArgs;
use bettertunes_core::profile;
use bettertunes_device::Device;
use clap::Args;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Args)]
pub struct RestoreArgs {
    /// A folder made by `bt backup` (or `bt transfer`).
    dir: PathBuf,
    /// What to put back (asked when left out): jailbreak, apps, app-data,
    /// photos, memos, music, contacts, calendars, bookmarks, messages,
    /// calls, notes, passwords, settings, layout.
    #[arg(value_name = "PART")]
    parts: Vec<String>,
    /// UDID (or its start) of the device; needed only when several are
    /// connected.
    #[arg(short, long)]
    device: Option<String>,
    /// Only these apps, by bundle ID or name.
    #[arg(long = "app", value_name = "APP")]
    apps: Vec<String>,
    /// Go ahead without asking.
    #[arg(long)]
    yes: bool,
}

#[derive(Args)]
pub struct TransferArgs {
    /// The old device (UDID or its start, or name).
    #[arg(long)]
    from: String,
    /// The new device.
    #[arg(long)]
    to: String,
    /// What to move (asked when left out): jailbreak, apps, app-data,
    /// photos, memos, music, contacts, calendars, bookmarks, messages,
    /// calls, notes, passwords, settings, layout.
    #[arg(value_name = "PART")]
    parts: Vec<String>,
    /// Folder for the copy taken on the way (default: betterTunes'
    /// backups/<old udid>/<time>); it's kept.
    #[arg(long)]
    into: Option<PathBuf>,
    /// Only these apps, by bundle ID or name (default: asked, or all).
    #[arg(long = "app", value_name = "APP")]
    apps: Vec<String>,
    /// Go ahead without asking.
    #[arg(long)]
    yes: bool,
}

/// The parts in the order they go in, with what each is in the folder.
const ORDER: &[(&str, &str)] = &[
    ("jailbreak", "jailbreak"),
    ("apps", "apps"),
    ("app-data", "apps"),
    ("photos", "photos"),
    ("memos", "memos"),
    ("music", "music"),
    ("contacts", "contacts.vcf"),
    ("calendars", "calendars.ics"),
    ("bookmarks", "bookmarks.html"),
    ("messages", "messages"),
    ("calls", "calls"),
    ("notes", "notes"),
    ("passwords", crate::keychain::FILE),
    ("settings", "settings"),
    ("layout", "layout.plist"),
];

fn fail(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn label(part: &str) -> &str {
    backupall::PARTS.iter().find(|(p, _)| *p == part).map_or(part, |(_, l)| l)
}

/// The parts named (checked against what the folder has, when it exists),
/// or asked for; in the order they go in.
fn choose(named: &[String], dir: Option<&Path>, yes: bool, verb: &str) -> Result<Vec<String>, String> {
    let there = |part: &str| {
        dir.is_none_or(|d| {
            ORDER.iter().any(|(p, f)| *p == part && d.join(f).exists())
        })
    };
    let available: Vec<&str> = ORDER.iter().map(|(p, _)| *p).filter(|p| there(p)).collect();
    if available.is_empty() {
        return Err("nothing in that folder to put back (make one with `bt backup`)".into());
    }
    let mut parts: Vec<String> = Vec::new();
    if named.is_empty() {
        if yes || !crate::host::get().interactive() {
            return Err(format!("say what to {verb}: {}", available.join(", ")));
        }
        let shown: Vec<&str> = available.iter().filter(|p| **p != "app-data").copied().collect();
        let labels: Vec<String> = shown.iter().map(|p| label(p).to_string()).collect();
        // The jailbreak isn't ticked: it changes the most.
        let defaults: Vec<bool> = shown.iter().map(|p| *p != "jailbreak").collect();
        let picked = crate::host::get()
            .choose_many(&format!("What to {verb} (space toggles, enter confirms)"), &labels, &defaults)
            .map_err(fail)?
            .unwrap_or_default();
        parts = picked.into_iter().map(|i| shown[i].to_owned()).collect();
    } else {
        for p in named.iter().flat_map(|p| p.split(',')) {
            let p = p.trim().to_ascii_lowercase();
            let p = match p.as_str() {
                "jb" => "jailbreak".to_owned(),
                "ios-settings" | "system-settings" => "settings".to_owned(),
                "home-screen" | "icons" => "layout".to_owned(),
                "calendar" | "events" => "calendars".to_owned(),
                "sms" | "imessage" | "imessages" => "messages".to_owned(),
                "call-history" | "phone" => "calls".to_owned(),
                "keychain" | "wifi-passwords" => "passwords".to_owned(),
                _ => p,
            };
            if !ORDER.iter().any(|(o, _)| *o == p) {
                let all: Vec<&str> = ORDER.iter().map(|(o, _)| *o).collect();
                return Err(format!("unknown part {p:?} (one of: {})", all.join(", ")));
            }
            if !there(&p) {
                return Err(format!("the folder has no {p}"));
            }
            if !parts.contains(&p) {
                parts.push(p);
            }
        }
    }
    if parts.iter().any(|p| p == "apps") {
        parts.retain(|p| p != "app-data");
    }
    parts.sort_by_key(|p| ORDER.iter().position(|(o, _)| *o == p.as_str()));
    Ok(parts)
}

pub fn restore_cmd(args: RestoreArgs, out: &mut impl Write) -> io::Result<ExitCode> {
    let result = (|| {
        let mut parts = choose(&args.parts, Some(&args.dir), args.yes, "put back")?;
        let mut apps = args.apps.clone();
        let with_apps = |p: &String| p == "apps" || p == "app-data";
        if parts.iter().any(with_apps) && apps.is_empty() && !args.yes && crate::host::get().interactive() {
            apps = pick_saved_apps(&args.dir.join("apps"))?;
            if apps.is_empty() {
                parts.retain(|p| !with_apps(p));
            }
        }
        if parts.is_empty() {
            writeln!(out, "Nothing chosen.").map_err(fail)?;
            return Ok(());
        }
        let device = crate::device::pick(args.device.as_deref()).ok_or("no device")?;
        restore(&device, &args.dir, &parts, &apps, None, args.yes, out)
    })();
    Ok(finish(result))
}

pub fn transfer_cmd(args: TransferArgs, library: Option<PathBuf>, out: &mut impl Write) -> io::Result<ExitCode> {
    let result = (|| {
        let from = crate::device::pick(Some(&args.from)).ok_or("the old device isn't connected")?;
        let to = crate::device::pick(Some(&args.to)).ok_or("the new device isn't connected")?;
        if from.udid == to.udid {
            return Err("--from and --to are the same device".into());
        }
        let parts = choose(&args.parts, None, args.yes, "move")?;
        if parts.is_empty() {
            writeln!(out, "Nothing chosen.").map_err(fail)?;
            return Ok(());
        }
        let base = match &args.into {
            Some(d) => d.clone(),
            None => profile::data_dir()
                .map_err(fail)?
                .join("backups")
                .join(&from.udid)
                .join(crate::device::timestamp()),
        };
        writeln!(out, "Copying from the old device into {}", base.display()).map_err(fail)?;
        // The jailbreak's packages and preferences: the defaults (what
        // isn't part of the jailbreak itself), asked unless --yes.
        let backup_args = BackupArgs::for_transfer(args.apps.clone(), args.yes);
        let failed = backupall::back_up(&from, &parts, &base, &backup_args, library, out)?;
        if !failed.is_empty() {
            writeln!(out, "Not copied: {} (the rest goes on).", failed.join(", ")).map_err(fail)?;
        }
        let parts: Vec<String> = parts.into_iter().filter(|p| !failed.contains(p)).collect();
        writeln!(out, "\nPutting it on the new device").map_err(fail)?;
        let done = restore(&to, &base, &parts, &[], Some(&from.udid), args.yes, out);
        // Passwords are kept unencrypted only as long as they're needed.
        let passwords = base.join(crate::keychain::FILE);
        if done.is_ok() && passwords.exists() {
            let _ = std::fs::remove_file(&passwords);
            writeln!(out, "Deleted the copy of the passwords.").map_err(fail)?;
        }
        done?;
        writeln!(out, "The copy stays in {} (delete it when you're happy).", base.display()).map_err(fail)
    })();
    Ok(finish(result))
}

fn finish(result: Result<(), String>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            crate::note!("bt: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Puts these parts of `dir` on the device. `source` is the old device,
/// when connected, for decrypting App Store apps.
fn restore(
    device: &Device,
    dir: &Path,
    parts: &[String],
    apps: &[String],
    source: Option<&str>,
    yes: bool,
    out: &mut impl Write,
) -> Result<(), String> {
    let ssh = crate::ssh::available(device);
    writeln!(out, "Onto {}:", device.udid).map_err(fail)?;
    for p in parts {
        writeln!(out, "  {}", label(p)).map_err(fail)?;
    }
    if parts.iter().any(|p| p == "jailbreak") && !ssh {
        writeln!(
            out,
            "  (no SSH on the device: packages wait for Cydia at the next restart, which you do)"
        )
        .map_err(fail)?;
    }
    if !yes && !crate::device::confirm("Go ahead?")? {
        writeln!(out, "Nothing changed.").map_err(fail)?;
        return Ok(());
    }
    let mut failed = Vec::new();
    for part in parts {
        writeln!(out, "== {} ==", label(part)).map_err(fail)?;
        let _ = out.flush();
        let result = match part.as_str() {
            "jailbreak" => {
                let choice = ChoiceArgs { yes, ..Default::default() };
                // Over SSH: installed now, then a respring; never a restart.
                crate::jailbreak::restore(device, &dir.join("jailbreak"), &choice, ssh, ssh, out)
            }
            "apps" | "app-data" => restore_apps(device, &dir.join("apps"), apps, part == "apps", source, out),
            "photos" if crate::photodb::applies(device) => crate::photodb::restore(device, &dir.join("photos"), out),
            "photos" => crate::media::import_photos(device, &[dir.join("photos")], true, out),
            "memos" => restore_memos(device, &dir.join("memos"), out),
            "music" => restore_music(device, &dir.join("music"), out),
            "contacts" => crate::pim::add_contacts(device, &[dir.join("contacts.vcf")], true, out),
            "calendars" => crate::pim::add_events(device, &[dir.join("calendars.ics")], None, true, out),
            "bookmarks" => crate::pim::add_bookmarks(device, &[dir.join("bookmarks.html")], None, true, out),
            "messages" | "calls" | "notes" => {
                crate::settings::load(device, &dir.join(part), std::slice::from_ref(part), true, out)
            }
            "passwords" => crate::keychain::load(device, dir, out),
            "settings" => crate::settings::load(device, &dir.join("settings"), &[], true, out),
            "layout" => crate::apps::load_layout(device, &dir.join("layout.plist"), true, out),
            _ => unreachable!("checked in choose"),
        };
        if let Err(e) = result {
            writeln!(out, "{}: failed: {e}", label(part)).map_err(fail)?;
            failed.push(part.as_str());
        }
    }
    if !failed.is_empty() {
        return Err(format!("not put back: {}", failed.join(", ")));
    }
    writeln!(out, "All done.").map_err(fail)
}

/// The bundle ID in a name `bt apps backup` gave: "Name 1.0 (com.x.y)".
fn bundle_id(name: &str) -> Option<&str> {
    let inner = name.trim_end().strip_suffix(')')?;
    let id = &inner[inner.rfind('(')? + 1..];
    (!id.is_empty() && !id.contains(' ')).then_some(id)
}

/// The apps in a backup's folder, by bundle ID, with their names.
fn saved_apps(dir: &Path) -> std::collections::BTreeMap<String, String> {
    let files = std::fs::read_dir(dir).into_iter().flatten().flatten();
    files
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let name = name.strip_suffix(" data").or_else(|| name.strip_suffix(".ipa"))?;
            let id = bundle_id(name).filter(|id| *id != "decrypted")?;
            Some((id.to_owned(), name.to_owned()))
        })
        .collect()
}

/// Asks which apps of a backup to put back (all ticked); their bundle IDs.
fn pick_saved_apps(dir: &Path) -> Result<Vec<String>, String> {
    let mut all: Vec<(String, String)> = saved_apps(dir).into_iter().collect();
    all.sort_by_key(|(_, name)| name.to_lowercase());
    let labels: Vec<String> = all.iter().map(|(_, name)| name.clone()).collect();
    let picked = crate::host::get()
        .choose_many("Which apps (space toggles, enter confirms)", &labels, &vec![true; labels.len()])
        .map_err(fail)?
        .unwrap_or_default();
    Ok(picked.into_iter().map(|i| all[i].0.clone()).collect())
}

/// Apps (each made ready to open here) installed, and their data put in.
fn restore_apps(
    device: &Device,
    dir: &Path,
    wanted: &[String],
    install: bool,
    source: Option<&str>,
    out: &mut impl Write,
) -> Result<(), String> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    entries.sort();
    let named = |name: &str, id: &str| {
        wanted.is_empty()
            || wanted.iter().any(|w| w == id || name.to_lowercase().starts_with(&w.to_lowercase()))
    };
    let mut problems = 0;
    // Apps first, then each one's data.
    if install {
        for ipa in entries.iter().filter(|p| {
            p.extension().is_some_and(|e| e == "ipa")
                && !p.to_string_lossy().ends_with("(decrypted).ipa")
        }) {
            let name = ipa.file_stem().map_or_else(String::new, |s| s.to_string_lossy().into_owned());
            let Some(id) = bundle_id(&name) else { continue };
            if !named(&name, id) {
                continue;
            }
            writeln!(out, "{name}").map_err(fail)?;
            let done = crate::decrypt::ready(ipa, source, out)
                .and_then(|file| crate::apps::install_one(device, &file, out));
            if let Err(e) = done {
                writeln!(out, "  Not installed: {e}").map_err(fail)?;
                problems += 1;
            }
        }
    }
    for data in entries.iter().filter(|p| p.is_dir() && p.to_string_lossy().ends_with(" data")) {
        let name = data.file_name().map_or_else(String::new, |s| s.to_string_lossy().into_owned());
        let Some(id) = bundle_id(name.trim_end_matches(" data")) else { continue };
        if !named(&name, id) {
            continue;
        }
        writeln!(out, "{name}").map_err(fail)?;
        if let Err(e) = crate::apps::restore_data(device, id, data, true, out) {
            writeln!(out, "  Data not put back: {e}").map_err(fail)?;
            problems += 1;
        }
    }
    if problems > 0 {
        return Err(format!("{problems} apps or data folders didn't go in"));
    }
    Ok(())
}

/// Songs that were only on the old phone: their folder added to this
/// device's sync, so they go on with the next `bt sync run` (as songs from
/// files, beside the library's).
fn restore_music(device: &Device, dir: &Path, out: &mut impl Write) -> Result<(), String> {
    let songs = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(|e| e.ok())
        .filter(|e| bettertunes_core::videos::is_audio(&e.path()))
        .count();
    let dir = std::path::absolute(dir).map_err(fail)?;
    let mut profile = crate::sync::resolve(Some(&device.udid), false)
        .ok_or("couldn't set up syncing for this device")?;
    if !profile.selection.videos.contains(&dir) {
        profile.selection.videos.push(dir.clone());
    }
    crate::sync::save(&profile).map_err(fail)?;
    writeln!(
        out,
        "{songs} songs added to this device's sync from {}: they go on with `bt sync run`.",
        dir.display()
    )
    .map_err(fail)
}

fn restore_memos(device: &Device, dir: &Path, out: &mut impl Write) -> Result<(), String> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| ["m4a", "caf", "aac", "wav", "mp3", "amr"].contains(&e.to_ascii_lowercase().as_str()))
        })
        .collect();
    files.sort();
    if files.is_empty() {
        return writeln!(out, "No voice memos in the backup.").map_err(fail);
    }
    let files: Vec<crate::media::MemoFile> = files
        .into_iter()
        .map(|path| crate::media::MemoFile { path, label: None, pid: None })
        .collect();
    let (added, there) = crate::media::sync_memos(device, &files)?;
    writeln!(
        out,
        "Added {added} voice memos ({there} were there already). Open Voice Memos once for them to show."
    )
    .map_err(fail)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apps_of_a_backup_once_each() {
        let dir = std::env::temp_dir().join(format!("bt-saved-apps-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Some App 1.0 (com.example.some) data")).unwrap();
        for f in ["Some App 1.0 (com.example.some).ipa", "Some App 1.0 (com.example.some) (decrypted).ipa", "notes.txt"] {
            std::fs::write(dir.join(f), "").unwrap();
        }
        let apps = saved_apps(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(apps.len(), 1);
        assert_eq!(apps["com.example.some"], "Some App 1.0 (com.example.some)");
    }

    #[test]
    fn bundle_ids_from_backup_names() {
        assert_eq!(bundle_id("Pou 1.4.69 (me.pou.app)"), Some("me.pou.app"));
        assert_eq!(bundle_id("Alien Blue (com.designshed.alienblue)"), Some("com.designshed.alienblue"));
        assert_eq!(bundle_id("No id here"), None);
    }

    #[test]
    fn parts_checked_against_the_folder() {
        let dir = std::env::temp_dir().join(format!("bt-transfer-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("apps")).unwrap();
        std::fs::write(dir.join("layout.plist"), b"").unwrap();
        let named = |p: &[&str]| p.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // In their order, apps covering app-data.
        assert_eq!(
            choose(&named(&["layout", "app-data", "apps"]), Some(&dir), true, "x").unwrap(),
            ["apps", "layout"]
        );
        assert!(choose(&named(&["photos"]), Some(&dir), true, "x").is_err());
        assert!(choose(&named(&["nope"]), Some(&dir), true, "x").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
