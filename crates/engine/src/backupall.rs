//! `bt backup`: back up the parts of a device chosen, into one folder.

use crate::jailbreak::ChoiceArgs;
use bettertunes_core::profile;
use clap::Args;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Args)]
pub struct BackupArgs {
    /// What to back up (several allowed; asked when left out):
    ///   everything  the whole device in this one folder, to put back
    ///             with `bt restore FOLDER everything` after a new
    ///             jailbreak, or onto another device: full, apps, media,
    ///             jailbreak and passwords
    ///   full      everything iTunes backs up, in iTunes' format
    ///             (settings, app data, messages, photos...)
    ///   media     the media folder as it is: music and its database,
    ///             videos, books, synced photos (goes back only onto the
    ///             same iOS version)
    ///   apps      apps (.ipa) and their data      app-data  only the data
    ///   photos    the Camera Roll                 memos     voice memos
    ///   music     songs on the device the library doesn't have
    ///   jailbreak sources, packages and prefs, or one of
    ///             sources / packages / prefs
    ///   settings  iOS settings (jailbreak: afc2)  layout    home screen
    ///   contacts  calendars  bookmarks  messages  calls  notes
    ///   passwords (Wi-Fi, Mail, apps; saved unencrypted)
    #[arg(value_name = "PART", verbatim_doc_comment)]
    parts: Vec<String>,
    /// UDID (or its start) of the device; needed only when several are
    /// connected.
    #[arg(short, long)]
    device: Option<String>,
    /// Folder to back up into (default: betterTunes' backups/<udid>/<time>;
    /// the full backup goes to backups/full and is updated each time).
    #[arg(long)]
    into: Option<PathBuf>,
    /// Full backup: start a new one instead of updating the last.
    #[arg(long)]
    fresh: bool,
    /// Apps to back up, by bundle ID or name (default: all).
    #[arg(long = "app", value_name = "APP")]
    apps: Vec<String>,
    /// Apps' data: keep their caches too (always with everything), for old
    /// apps whose servers can't send it again.
    #[arg(long)]
    caches: bool,
    /// Jailbreak packages to take (IDs or names, comma-separated; "all").
    #[arg(long, value_delimiter = ',')]
    packages: Vec<String>,
    /// Jailbreak preference files to take (comma-separated; "all").
    #[arg(long, value_delimiter = ',')]
    prefs: Vec<String>,
    /// Take the defaults without asking.
    #[arg(long)]
    yes: bool,
}

impl BackupArgs {
    /// The options `bt transfer` backs up with.
    pub fn for_transfer(apps: Vec<String>, yes: bool) -> Self {
        BackupArgs {
            parts: Vec::new(),
            device: None,
            into: None,
            fresh: false,
            apps,
            caches: false,
            packages: Vec::new(),
            prefs: Vec::new(),
            yes,
        }
    }
}

pub const PARTS: [(&str, &str); 18] = [
    (
        "full",
        "Full backup (iTunes format: settings, app data, messages...)",
    ),
    ("apps", "Apps and their data"),
    ("photos", "Camera Roll"),
    ("memos", "Voice memos"),
    ("music", "Music the library doesn't have"),
    (
        "media",
        "Media folder as it is: music, videos, books, synced photos (same iOS version only)",
    ),
    (
        "jailbreak",
        "Jailbreak: sources, packages, tweak preferences (afc2 or SSH)",
    ),
    ("app-data", "Only apps' data"),
    (
        "settings",
        "iOS settings: language, keyboards, sounds, wallpapers... (afc2 or SSH)",
    ),
    ("layout", "Home screen layout"),
    ("messages", "Messages and attachments (afc2 or SSH)"),
    ("calls", "Call history (afc2 or SSH)"),
    ("notes", "Notes (afc2 or SSH)"),
    (
        "passwords",
        "Passwords: Wi-Fi, Mail, apps' logins (SSH; saved unencrypted)",
    ),
    ("contacts", "Contacts"),
    ("calendars", "Calendars"),
    ("bookmarks", "Safari bookmarks"),
    (
        "dumps",
        "Apps as IPAs: original and decrypted (SSH, ipainstaller + Clutch)",
    ),
];

pub fn run(
    args: BackupArgs,
    library: Option<PathBuf>,
    out: &mut impl Write,
) -> io::Result<ExitCode> {
    let parts = match chosen_parts(&args) {
        Ok(p) => p,
        Err(e) => {
            crate::note!("bt: {e}");
            return Ok(ExitCode::FAILURE);
        }
    };
    if parts.is_empty() {
        writeln!(out, "Nothing chosen.")?;
        return Ok(ExitCode::SUCCESS);
    }
    let Some(device) = crate::device::pick(args.device.as_deref()) else {
        return Ok(ExitCode::FAILURE);
    };
    let base = match &args.into {
        Some(dir) => dir.clone(),
        None => profile::data_dir()
            .map_err(io::Error::other)?
            .join("backups")
            .join(&device.udid)
            .join(crate::device::timestamp()),
    };
    let failed = match back_up(&device, &parts, &base, &args, library, out) {
        Ok(f) => f,
        Err(e) => {
            crate::note!("bt: {e}");
            return Ok(ExitCode::FAILURE);
        }
    };
    if parts.iter().any(|p| p != "full") {
        writeln!(out, "Backup folder: {}", base.display())?;
    }
    if failed.is_empty() {
        Ok(ExitCode::SUCCESS)
    } else {
        crate::note!("bt: not backed up: {}", failed.join(", "));
        Ok(ExitCode::FAILURE)
    }
}

fn fail(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Backs up these parts of the device into `base`; returns the parts that
/// failed.
pub fn back_up(
    device: &bettertunes_device::Device,
    parts: &[String],
    base: &std::path::Path,
    args: &BackupArgs,
    library: Option<PathBuf>,
    out: &mut impl Write,
) -> Result<Vec<String>, String> {
    let mut failed = Vec::new();
    std::fs::create_dir_all(base).map_err(|e| format!("{}: {e}", base.display()))?;
    // Which apps: as named, else asked at a terminal, else all (empty).
    let mut apps = args.apps.clone();
    let mut no_apps = false;
    if parts.iter().any(|p| p == "apps" || p == "app-data" || p == "dumps") && apps.is_empty() && !args.yes && crate::host::get().interactive() {
        apps = pick_apps(device)?;
        no_apps = apps.is_empty();
    }
    crate::apps::keep_caches(args.caches || everything(args));
    for part in parts {
        writeln!(out, "== {} ==", label(part)).map_err(fail)?;
        let _ = out.flush();
        let result = match part.as_str() {
            "full" => {
                // With everything, it's kept in the folder with the rest.
                let into = match &args.into {
                    Some(d) => Some(d.join("full")),
                    None if everything(args) => Some(base.join("full")),
                    None => None,
                };
                crate::fullbackup::run_backup(device, into, args.fresh, out)
            }
            "media" => crate::mediacopy::backup(device, base, out),
            "apps" | "app-data" | "dumps" if no_apps => {
                let _ = writeln!(out, "No apps chosen.");
                Ok(())
            }
            "apps" | "app-data" => crate::apps::backup(
                device,
                &base.join("apps"),
                &apps,
                part == "apps",
                true,
                out,
            ),
            "dumps" => crate::dump::dump(
                device,
                &base.join("dumps"),
                &apps,
                &[crate::dump::Kind::Original, crate::dump::Kind::Decrypted],
                &crate::dump::Options::default(),
                out,
            ),
            "photos" => crate::media::export_photos(device, &base.join("photos"), None, out),
            "memos" => crate::media::export_all_memos(device, &base.join("memos")).map(
                |(copied, there)| {
                    let _ = writeln!(out, "Copied {copied} memos ({there} were there already).");
                },
            ),
            "music" => match crate::library::open_library(library.clone()) {
                None => Err("no library to compare with (see `bt library`)".to_owned()),
                Some((lib, _)) => crate::devicemusic::backup_missing(
                    device,
                    &lib,
                    &base.join("music"),
                    out,
                )
                .map(|(copied, there)| {
                    let _ = writeln!(out, "Copied {copied} songs ({there} were there already).");
                }),
            },
            "jailbreak" | "sources" | "packages" | "prefs" => {
                let choice = ChoiceArgs {
                    only: if part == "jailbreak" {
                        Vec::new()
                    } else {
                        vec![part.clone()]
                    },
                    packages: args.packages.clone(),
                    prefs: args.prefs.clone(),
                    yes: args.yes,
                };
                crate::jailbreak::backup(device, &base.join("jailbreak"), &choice, out)
            }
            "settings" => crate::settings::save_to(device, &base.join("settings"), &[], out),
            "messages" | "calls" | "notes" => {
                crate::settings::save_to(device, &base.join(part), std::slice::from_ref(part), out)
            }
            "passwords" => crate::keychain::save(device, base, out),
            "layout" if crate::apps::ios_major(device) == 1 => {
                let _ = writeln!(out, "iPhone OS 1.x has no way to read the home screen layout without a jailbreak; skipped.");
                Ok(())
            }
            "layout" => crate::apps::save_layout(device, &base.join("layout.plist"), out),
            "contacts" => crate::pim::export_contacts(device, &base.join("contacts.vcf"))
                .map(|n| { let _ = writeln!(out, "Saved {n} contacts."); }),
            "calendars" => crate::pim::export_events(device, &base.join("calendars.ics"), None)
                .map(|n| { let _ = writeln!(out, "Saved {n} events."); }),
            "bookmarks" => crate::pim::export_bookmarks(device, &base.join("bookmarks.html"))
                .map(|n| { let _ = writeln!(out, "Saved {n} bookmarks."); }),
            _ => unreachable!("checked in chosen_parts"),
        };
        if let Err(e) = result {
            writeln!(out, "{}: failed: {e}", label(part)).map_err(fail)?;
            failed.push(part.clone());
        }
    }
    Ok(failed)
}

/// What "everything" backs up: what `bt restore FOLDER everything` puts
/// back.
const EVERYTHING: &[&str] = &["full", "apps", "media", "jailbreak", "passwords"];

fn everything(args: &BackupArgs) -> bool {
    args.parts
        .iter()
        .flat_map(|p| p.split(','))
        .any(|p| matches!(p.trim().to_ascii_lowercase().as_str(), "everything" | "all"))
}

/// Asks which of the device's apps to take (all ticked); returns their
/// bundle IDs.
fn pick_apps(device: &bettertunes_device::Device) -> Result<Vec<String>, String> {
    let all = bettertunes_device::apps::Installer::connect(device)
        .and_then(|mut i| i.list(false))
        .map_err(|e| format!("couldn't list the apps: {e}"))?;
    let labels: Vec<String> = all.iter().map(|a| format!("{} {} ({})", a.name, a.version, a.id)).collect();
    let picked = crate::host::get()
        .choose_many("Which apps (space toggles, enter confirms)", &labels, &vec![true; labels.len()])
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    Ok(picked.into_iter().map(|i| all[i].id.clone()).collect())
}

fn label(part: &str) -> &str {
    match part {
        "sources" => "Jailbreak sources",
        "packages" => "Jailbreak packages",
        "prefs" => "Tweak preferences",
        _ => PARTS
            .iter()
            .find(|(p, _)| *p == part)
            .map_or(part, |(_, l)| l),
    }
}

/// The parts named (checked, in a fixed order), or asked for.
fn chosen_parts(args: &BackupArgs) -> Result<Vec<String>, String> {
    const ORDER: [&str; 21] = [
        "full",
        "apps",
        "app-data",
        "dumps",
        "photos",
        "memos",
        "music",
        "media",
        "jailbreak",
        "sources",
        "packages",
        "prefs",
        "settings",
        "layout",
        "contacts",
        "calendars",
        "bookmarks",
        "messages",
        "calls",
        "notes",
        "passwords",
    ];
    if !args.parts.is_empty() {
        let mut named: Vec<String> = Vec::new();
        for p in &args.parts {
            for p in p.split(',') {
                let p = match p.trim().to_ascii_lowercase().as_str() {
                    "camera-roll" | "camera" => "photos".to_owned(),
                    "voice-memos" => "memos".to_owned(),
                    "jb" => "jailbreak".to_owned(),
                    "repos" => "sources".to_owned(),
                    "tweaks" | "debs" => "packages".to_owned(),
                    "preferences" => "prefs".to_owned(),
                    "ios-settings" | "system-settings" => "settings".to_owned(),
                    "home-screen" | "icons" => "layout".to_owned(),
                    "calendar" | "events" => "calendars".to_owned(),
                    "safari" => "bookmarks".to_owned(),
                    "sms" | "imessage" | "imessages" => "messages".to_owned(),
                    "call-history" | "phone" => "calls".to_owned(),
                    "keychain" | "wifi-passwords" => "passwords".to_owned(),
                    "dump" | "ipas" | "clutch" => "dumps".to_owned(),
                    "full-backup" | "itunes" => "full".to_owned(),
                    other => other.to_owned(),
                };
                if p == "everything" || p == "all" {
                    for e in EVERYTHING {
                        if !named.iter().any(|n| n == e) {
                            named.push((*e).to_owned());
                        }
                    }
                    continue;
                }
                if !ORDER.contains(&p.as_str()) {
                    return Err(format!("unknown part {p:?} (one of: {})", ORDER.join(", ")));
                }
                if !named.contains(&p) {
                    named.push(p);
                }
            }
        }
        // "jailbreak" covers its three parts; "apps" covers "app-data".
        if named.iter().any(|p| p == "jailbreak") {
            named.retain(|p| !matches!(p.as_str(), "sources" | "packages" | "prefs"));
        }
        if named.iter().any(|p| p == "apps") {
            named.retain(|p| p != "app-data");
        }
        named.sort_by_key(|p| ORDER.iter().position(|o| o == p));
        return Ok(named);
    }
    if args.yes || !crate::host::get().interactive() {
        return Err(format!(
            "say what to back up: bt backup PART... ({})",
            ORDER.join(", ")
        ));
    }
    let labels: Vec<String> = PARTS.iter().map(|(_, l)| l.to_string()).collect();
    let defaults = [
        false, true, true, true, true, false, false, false, false, true, true, true, true, true,
        true, true, false, false,
    ];
    let picked = crate::host::get()
        .choose_many("What to back up (space toggles, enter confirms)", &labels, &defaults)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let mut parts: Vec<String> = picked.into_iter().map(|i| PARTS[i].0.to_owned()).collect();
    if parts.iter().any(|p| p == "apps") {
        parts.retain(|p| p != "app-data");
    }
    parts.sort_by_key(|p| ORDER.iter().position(|o| o == p));
    Ok(parts)
}
