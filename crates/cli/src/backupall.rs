//! `bt backup`: back up the parts of a device chosen, into one folder.

use crate::jailbreak::ChoiceArgs;
use bettertunes_core::profile;
use clap::Args;
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Args)]
pub struct BackupArgs {
    /// What to back up (several allowed; asked when left out):
    ///   full      everything iTunes backs up, in iTunes' format
    ///             (settings, app data, messages, photos...)
    ///   apps      apps (.ipa) and their data      app-data  only the data
    ///   photos    the Camera Roll                 memos     voice memos
    ///   music     songs on the device the library doesn't have
    ///   jailbreak sources, packages and prefs, or one of
    ///             sources / packages / prefs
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

const PARTS: [(&str, &str); 7] = [
    (
        "full",
        "Full backup (iTunes format: settings, app data, messages...)",
    ),
    ("apps", "Apps and their data"),
    ("photos", "Camera Roll"),
    ("memos", "Voice memos"),
    ("music", "Music the library doesn't have"),
    (
        "jailbreak",
        "Jailbreak: sources, packages, tweak preferences (afc2)",
    ),
    ("app-data", "Only apps' data"),
];

pub fn run(
    args: BackupArgs,
    library: Option<PathBuf>,
    out: &mut impl Write,
) -> io::Result<ExitCode> {
    let parts = match chosen_parts(&args) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("bt: {e}");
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
    let mut failed = Vec::new();
    for part in &parts {
        writeln!(out, "== {} ==", label(part))?;
        let _ = out.flush();
        let result = match part.as_str() {
            "full" => {
                let into = args.into.as_ref().map(|d| d.join("full"));
                crate::fullbackup::run_backup(&device, into, args.fresh, out)
            }
            "apps" | "app-data" => crate::apps::backup(
                &device,
                &base.join("apps"),
                &args.apps,
                part == "apps",
                true,
                out,
            ),
            "photos" => crate::media::export_photos(&device, &base.join("photos"), None, out),
            "memos" => crate::media::export_all_memos(&device, &base.join("memos")).map(
                |(copied, there)| {
                    let _ = writeln!(out, "Copied {copied} memos ({there} were there already).");
                },
            ),
            "music" => match crate::open_library(library.clone()) {
                None => Err("no library to compare with (see `bt library`)".to_owned()),
                Some((lib, _)) => crate::devicemusic::backup_missing(
                    &device,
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
                crate::jailbreak::backup(&device, &base.join("jailbreak"), &choice, out)
            }
            _ => unreachable!("checked in chosen_parts"),
        };
        if let Err(e) = result {
            writeln!(out, "{}: failed: {e}", label(part))?;
            failed.push(part.clone());
        }
    }
    if parts.iter().any(|p| p != "full") {
        writeln!(out, "Backup folder: {}", base.display())?;
    }
    if failed.is_empty() {
        Ok(ExitCode::SUCCESS)
    } else {
        eprintln!("bt: not backed up: {}", failed.join(", "));
        Ok(ExitCode::FAILURE)
    }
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
    const ORDER: [&str; 10] = [
        "full",
        "apps",
        "app-data",
        "photos",
        "memos",
        "music",
        "jailbreak",
        "sources",
        "packages",
        "prefs",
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
                    other => other.to_owned(),
                };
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
    if args.yes || !io::stdin().is_terminal() {
        return Err(format!(
            "say what to back up: bt backup PART... ({})",
            ORDER.join(", ")
        ));
    }
    let labels: Vec<&str> = PARTS.iter().map(|(_, l)| *l).collect();
    let defaults = [false, true, true, true, true, false, false];
    let picked = dialoguer::MultiSelect::with_theme(&dialoguer::theme::ColorfulTheme::default())
        .with_prompt("What to back up (space toggles, enter confirms)")
        .items(&labels)
        .defaults(&defaults)
        .interact_opt()
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let mut parts: Vec<String> = picked.into_iter().map(|i| PARTS[i].0.to_owned()).collect();
    if parts.iter().any(|p| p == "apps") {
        parts.retain(|p| p != "app-data");
    }
    parts.sort_by_key(|p| ORDER.iter().position(|o| o == p));
    Ok(parts)
}
