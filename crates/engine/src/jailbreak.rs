//! `bt jailbreak`: back up and restore what a jailbreak adds, through afc2:
//! package manager sources (Cydia, Sileo, Zebra, Installer), installed
//! packages as .deb files, and tweak preferences.
//!
//! A device with an SSH server but no afc2 is set up over SSH first
//! (`setup` installs afc2 and AppSync Unified with dpkg). With `--ssh`,
//! restore installs packages right away and resprings instead of
//! restarting, for devices that can't be restarted on their own (a
//! tethered jailbreak).
//!
//! Packages come from the package managers' download caches when the same
//! version is there; otherwise they're packed again from the installed
//! files, as `dpkg-repack` does. AFC doesn't report permissions, so those
//! are guessed (executables 0755, other files 0644; mobile owns what's
//! under /var/mobile).

use bettertunes_core::dpkg::{self, Package, TarKind};
use crate::afc2::Root;
use bettertunes_device::afc::Afc;
use bettertunes_device::Device;
use clap::{Args, Subcommand};
use plist::{Dictionary, Value};
use std::collections::BTreeMap;
use std::io::{self, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Args)]
pub struct JailbreakArgs {
    /// UDID (or its start) of the device; needed only when several are
    /// connected.
    #[arg(short, long, global = true)]
    device: Option<String>,
    #[command(subcommand)]
    command: JailbreakCommand,
}

#[derive(Subcommand)]
enum JailbreakCommand {
    /// Show the package manager sources, installed packages and tweak
    /// preferences on the device.
    List {
        /// Packages that are part of the jailbreak itself too.
        #[arg(long)]
        all: bool,
    },
    /// Copy sources, packages (.deb) and tweak preferences into a folder.
    /// Asks which packages and preferences to take, unless told.
    Backup {
        dir: PathBuf,
        #[command(flatten)]
        choice: ChoiceArgs,
    },
    /// Put a backup made by `backup` back: sources are added to the
    /// device's, preferences copied back, packages queued for Cydia to
    /// install at the next start.
    Restore {
        dir: PathBuf,
        #[command(flatten)]
        choice: ChoiceArgs,
        /// Don't restart (or respring) the device afterwards.
        #[arg(long)]
        no_restart: bool,
        /// Install packages now over SSH with dpkg and respring, instead
        /// of queueing them for Cydia and restarting. For a tethered
        /// jailbreak, which doesn't come back from a restart by itself.
        #[arg(long)]
        ssh: bool,
    },
    /// Install OpenSSH, afc2 and AppSync Unified on a jailbroken device,
    /// with no network. afc2 gives betterTunes the whole filesystem (for
    /// jailbreak backups and restores), AppSync lets apps backed up from
    /// another device install. A device without SSH gets OpenSSH (and
    /// OpenSSL) first: through afc2 into Cydia's AutoInstall folder and a
    /// restart, or, with no afc2 either (iPhone OS 2 and 3), inside a
    /// backup of the device restored to it. The rest goes over SSH, with no
    /// restart. The packages come from jailbreak backups of another device
    /// (`backup ... --packages all`), .deb files, or tar files of them
    /// (Legacy-iOS-Kit's resources/jailbreak/sshdeb.tar, used by default
    /// for OpenSSH). Asks for the device's root password (`alpine` unless
    /// changed; or set BT_SSH_PASSWORD).
    Setup {
        /// Jailbreak backup folders, .deb files or tar files of them.
        from: Vec<PathBuf>,
        /// Install without asking.
        #[arg(long)]
        yes: bool,
    },
    /// The device's own settings (language, keyboards, sounds,
    /// accessibility, notifications, wallpapers, Apple apps' settings):
    /// save them to a folder, or put saved ones on another device, for
    /// moving to a new phone. Passwords don't move.
    Settings {
        #[command(subcommand)]
        command: crate::settings::SettingsCommand,
    },
    /// Run a command as root on the device over SSH through USB (no
    /// network needed), or open a shell without one. Asks for the root
    /// password (or set BT_SSH_PASSWORD).
    Ssh {
        /// The command; a shell when left out.
        command: Vec<String>,
    },
}

/// The packages `setup` installs: afc2, and AppSync Unified.
const SETUP_PACKAGES: &[(&str, &str)] = &[
    ("com.saurik.afc2d", "afc2"),
    ("ai.akemi.appsyncunified", "AppSync Unified"),
];

/// What a device without SSH gets first, in this order.
const SSH_PACKAGES: &[(&str, &str)] = &[("openssl", "OpenSSL"), ("openssh", "OpenSSH")];

#[derive(Args, Clone, Default)]
pub struct ChoiceArgs {
    /// Which parts: sources, packages, prefs (comma-separated; default
    /// all three).
    #[arg(long, value_delimiter = ',')]
    pub only: Vec<String>,
    /// Packages to take, by ID or name, comma-separated; "all" for every
    /// installed one, base packages included. Default: the ones that aren't
    /// part of the jailbreak itself.
    #[arg(long, value_delimiter = ',')]
    pub packages: Vec<String>,
    /// Preference files to take (file names or package IDs), comma-
    /// separated; "all" for every one. Default: all non-Apple ones.
    #[arg(long, value_delimiter = ',')]
    pub prefs: Vec<String>,
    /// Take the defaults without asking.
    #[arg(long)]
    pub yes: bool,
}

const PREFS: &str = "/var/mobile/Library/Preferences";
const AUTO_INSTALL: &str = "/var/root/Media/Cydia/AutoInstall";
const MANIFEST: &str = "Backup.plist";

/// Where package managers keep their sources. Paths starting with "@" are
/// under the jailbreak's root (`/var/jb` on rootless jailbreaks).
const SOURCE_FILES: &[(&str, &str)] = &[
    ("Cydia", "@/etc/apt/sources.list.d/cydia.list"),
    ("Cydia", "@/var/lib/cydia/metadata.plist"),
    // Cydia 1.1 keeps its sources in its preferences ("CydiaSources") and
    // writes sources.list from there each time it starts.
    ("Cydia", "/var/mobile/Library/Preferences/com.saurik.Cydia.plist"),
    (
        "Cydia",
        "/var/mobile/Library/Caches/com.saurik.Cydia/sources.list",
    ),
    ("Sileo", "@/etc/apt/sources.list.d/sileo.sources"),
    ("Sileo", "@/etc/apt/sileo.list.d/sileo.sources"),
    (
        "Zebra",
        "/var/mobile/Library/Application Support/xyz.willy.Zebra/sources.list",
    ),
    (
        "Installer",
        "/var/mobile/Library/Installer/PackageSources.plist",
    ),
    (
        "Installer",
        "/var/mobile/Library/Installer/TrustedSources.plist",
    ),
    (
        "Installer",
        "/var/root/Library/Installer/PackageSources.plist",
    ),
    (
        "Installer",
        "/var/root/Library/Installer/TrustedSources.plist",
    ),
    ("apt", "@/etc/apt/sources.list"),
];

/// Folders searched for more source lists (any manager's).
const SOURCE_DIRS: &[(&str, &str)] = &[
    ("apt", "@/etc/apt/sources.list.d"),
    (
        "Installer",
        "/var/mobile/Library/Application Support/Installer",
    ),
];

/// Where package managers keep downloaded packages.
const DEB_CACHES: &[&str] = &[
    "@/var/cache/apt/archives",
    "/var/mobile/Library/Application Support/xyz.willy.Zebra/debs",
    "/var/mobile/Library/Caches/org.coolstar.SileoStore",
    "/var/mobile/Library/Caches/com.saurik.Cydia/archives",
];

/// What the jailbreak put on the device.
pub struct Found {
    /// "" or "/var/jb".
    pub root: String,
    pub sources: Vec<(String, String)>,
    pub packages: Vec<Package>,
    /// Non-Apple preference files: name, size, owning package.
    pub prefs: Vec<Pref>,
    /// Downloaded .debs by file name, with their folder.
    pub cached: BTreeMap<String, String>,
}

pub struct Pref {
    pub name: String,
    pub size: u64,
    pub package: Option<String>,
}

fn fail(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub fn run(args: JailbreakArgs, out: &mut impl Write) -> io::Result<ExitCode> {
    let Some(device) = crate::device::pick(args.device.as_deref()) else {
        return Ok(ExitCode::FAILURE);
    };
    let result = match args.command {
        JailbreakCommand::List { all } => list(&device, all, out),
        JailbreakCommand::Backup { dir, choice } => backup(&device, &dir, &choice, out),
        JailbreakCommand::Restore {
            dir,
            choice,
            no_restart,
            ssh,
        } => restore(&device, &dir, &choice, !no_restart, ssh, out),
        JailbreakCommand::Setup { from, yes } => setup(&device, &from, yes, out),
        JailbreakCommand::Settings { command } => crate::settings::run(&device, command, out),
        JailbreakCommand::Ssh { command } => {
            return Ok(match crate::ssh::run(&device, &command.join(" "), None) {
                Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
                Err(e) => {
                    crate::note!("bt: {e}");
                    ExitCode::FAILURE
                }
            });
        }
    };
    match result {
        Ok(()) => Ok(ExitCode::SUCCESS),
        Err(e) => {
            crate::note!("bt: {e}");
            Ok(ExitCode::FAILURE)
        }
    }
}

fn root_fs(device: &Device) -> Result<Afc, String> {
    crate::afc2::root_filesystem(device)
}

fn under(root: &str, path: &str) -> String {
    match path.strip_prefix('@') {
        Some(p) => format!("{root}{p}"),
        None => path.to_owned(),
    }
}

fn exists(afc: &mut Root, path: &str) -> bool {
    matches!(afc.file_info(path), Ok(Some(_)))
}

fn is_file(afc: &mut Root, path: &str) -> bool {
    matches!(afc.file_info(path), Ok(Some(i)) if i.get("st_ifmt").map(String::as_str) == Some("S_IFREG"))
}

/// Looks through the device for what the jailbreak added.
pub fn survey(afc: &mut Root) -> Result<Found, String> {
    // Over SSH, the small places all in one go.
    let first: Vec<String> = ["/var/jb/var/lib/dpkg/status", "/var/lib/dpkg/status"]
        .iter()
        .map(|p| p.to_string())
        .chain(SOURCE_FILES.iter().flat_map(|(_, p)| [under("", p), under("/var/jb", p)]))
        .collect();
    afc.prefetch(&first, false)?;
    let dirs: Vec<String> = SOURCE_DIRS
        .iter()
        .flat_map(|(_, d)| [under("", d), under("/var/jb", d)])
        .chain([PREFS.to_owned()])
        .collect();
    afc.prefetch(&dirs, true)?;
    let root = if exists(afc, "/var/jb/var/lib/dpkg/status") {
        "/var/jb".to_owned()
    } else {
        String::new()
    };
    let status_path = format!("{root}/var/lib/dpkg/status");
    let packages: Vec<Package> = match afc.read_file(&status_path) {
        Ok(data) => dpkg::parse_status(&String::from_utf8_lossy(&data))
            .into_iter()
            .filter(Package::is_installed)
            .collect(),
        // Installer 3 on iPhone OS 1.x/2.x keeps no dpkg database.
        Err(_) => Vec::new(),
    };

    let mut sources: Vec<(String, String)> = Vec::new();
    for (manager, path) in SOURCE_FILES {
        let path = under(&root, path);
        if is_file(afc, &path) && !sources.iter().any(|(_, p)| *p == path) {
            sources.push(((*manager).to_owned(), path));
        }
    }
    for (manager, dir) in SOURCE_DIRS {
        let dir = under(&root, dir);
        for name in afc.read_dir(&dir).unwrap_or_default() {
            let lower = name.to_ascii_lowercase();
            let wanted = lower.ends_with(".list")
                || lower.ends_with(".sources")
                || (lower.contains("source") && lower.ends_with(".plist"));
            let path = format!("{dir}/{name}");
            if wanted && !sources.iter().any(|(_, p)| *p == path) && is_file(afc, &path) {
                sources.push(((*manager).to_owned(), path));
            }
        }
    }

    let mut prefs = Vec::new();
    for name in afc.read_dir(PREFS).unwrap_or_default() {
        if is_apple_pref(&name) || !name.ends_with(".plist") {
            continue;
        }
        let path = format!("{PREFS}/{name}");
        let Ok(Some(info)) = afc.file_info(&path) else {
            continue;
        };
        if info.get("st_ifmt").map(String::as_str) != Some("S_IFREG") {
            continue;
        }
        let stem = name.trim_end_matches(".plist");
        // The package whose ID is the longest start of the file's name.
        let package = packages
            .iter()
            .map(Package::id)
            .filter(|id| stem == *id || stem.starts_with(&format!("{id}.")))
            .max_by_key(|id| id.len())
            .map(str::to_owned);
        prefs.push(Pref {
            name,
            size: info
                .get("st_size")
                .and_then(|s| s.parse().ok())
                .unwrap_or(0),
            package,
        });
    }
    // Preferences that a package lists as its own configuration.
    for p in &packages {
        for conf in p.conffiles() {
            if let Some(name) = conf.strip_prefix(&format!("{PREFS}/")) {
                if let Some(pref) = prefs.iter_mut().find(|x| x.name == name) {
                    pref.package.get_or_insert_with(|| p.id().to_owned());
                }
            }
        }
    }

    let mut cached = BTreeMap::new();
    for dir in DEB_CACHES {
        let dir = under(&root, dir);
        for name in afc.read_dir(&dir).unwrap_or_default() {
            if name.ends_with(".deb") {
                cached.entry(name).or_insert_with(|| dir.clone());
            }
        }
    }
    Ok(Found {
        root,
        sources,
        packages,
        prefs,
        cached,
    })
}

/// The chosen packages and, from the device's, what they need: base
/// packages too, as another jailbreak may not have them (a restore installs
/// only what the device lacks). Not Cydia's stand-ins for iOS itself
/// ("firmware", gsc.*, cy+*), which every jailbreak makes for its own.
fn with_dependencies(installed: &[Package], mut chosen: Vec<String>) -> Vec<String> {
    let stand_in = |id: &str| id == "firmware" || id.starts_with("gsc.") || id.starts_with("cy+");
    let answers = |p: &Package, name: &str| p.id() == name || p.provides().iter().any(|n| n == name);
    let mut i = 0;
    while i < chosen.len() {
        let Some(p) = installed.iter().find(|p| p.id() == chosen[i]) else {
            i += 1;
            continue;
        };
        for group in p.depends() {
            let met = group.iter().any(|name| {
                stand_in(name)
                    || chosen.iter().any(|c| installed.iter().any(|q| q.id() == c && answers(q, name)))
            });
            if met {
                continue;
            }
            if let Some(dep) = group
                .iter()
                .find_map(|name| installed.iter().find(|q| answers(q, name) && !stand_in(q.id())))
            {
                chosen.push(dep.id().to_owned());
            }
        }
        i += 1;
    }
    chosen
}

fn is_apple_pref(name: &str) -> bool {
    name.starts_with("com.apple.")
        || name.starts_with("group.com.apple.")
        || name.starts_with("systemgroup.com.apple.")
        || name.starts_with(".Global")
        || name.starts_with("UITextInput")
        || name == "csidata"
}

fn list(device: &Device, all: bool, out: &mut impl Write) -> Result<(), String> {
    let mut afc = Root::open(device)?;
    let found = survey(&mut afc)?;
    let w = |out: &mut dyn Write, s: String| writeln!(out, "{s}").map_err(fail);
    if !found.root.is_empty() {
        w(out, format!("Rootless jailbreak ({}).", found.root))?;
    }
    w(out, "Sources:".into())?;
    if found.sources.is_empty() {
        w(out, "    (none found)".into())?;
    }
    for (manager, path) in &found.sources {
        let urls = repos_in(&mut afc, path);
        w(out, format!("    {manager}: {path} ({} repos)", urls.len()))?;
        for u in urls {
            w(out, format!("        {u}"))?;
        }
    }
    let shown: Vec<&Package> = found
        .packages
        .iter()
        .filter(|p| all || !p.is_base())
        .collect();
    w(
        out,
        format!(
            "Packages ({} of {} installed{}):",
            shown.len(),
            found.packages.len(),
            if all {
                ""
            } else {
                "; --all shows the jailbreak's own"
            }
        ),
    )?;
    for p in shown {
        let cached = if found.cached.contains_key(&p.deb_name()) {
            ", downloaded .deb on the device"
        } else {
            ""
        };
        w(
            out,
            format!(
                "    {} {} ({}{}{}){cached}",
                p.display_name(),
                p.version(),
                p.id(),
                if p.section().is_empty() { "" } else { ", " },
                p.section()
            ),
        )?;
    }
    w(
        out,
        format!("Preferences ({} non-Apple):", found.prefs.len()),
    )?;
    for p in &found.prefs {
        w(
            out,
            format!(
                "    {} ({}){}",
                p.name,
                crate::sync::size(p.size),
                p.package
                    .as_deref()
                    .map_or(String::new(), |id| format!(", from {id}"))
            ),
        )?;
    }
    Ok(())
}

/// Repository URLs in a source file on the device.
fn repos_in(afc: &mut Root, path: &str) -> Vec<String> {
    let Ok(data) = afc.read_file(path) else {
        return Vec::new();
    };
    repos_in_data(path, &data)
}

/// The key Cydia keeps its sources under in this file: "CydiaSources" in
/// its preferences (Cydia 1.1), "Sources" in metadata.plist (older).
fn cydia_sources_key(path: &str) -> &'static str {
    if path.ends_with("com.saurik.Cydia.plist") {
        "CydiaSources"
    } else {
        "Sources"
    }
}

pub fn repos_in_data(path: &str, data: &[u8]) -> Vec<String> {
    if path.ends_with(".plist") {
        plist::from_bytes::<Value>(data)
            .map(|v| {
                // Only Cydia's sources, not every link in its metadata.
                let v = v
                    .as_dictionary()
                    .and_then(|d| d.get(cydia_sources_key(path)))
                    .cloned()
                    .unwrap_or(v);
                dpkg::repo_urls_in_plist(&v)
            })
            .unwrap_or_default()
    } else {
        dpkg::repo_urls(&String::from_utf8_lossy(data))
    }
}

/// The parts chosen, packages and preference files.
struct Chosen {
    sources: bool,
    packages: Vec<String>,
    prefs: Vec<String>,
}

fn parts(choice: &ChoiceArgs) -> Result<(bool, bool, bool), String> {
    if choice.only.is_empty() {
        return Ok((true, true, true));
    }
    let mut p = (false, false, false);
    for part in &choice.only {
        match part.trim().to_ascii_lowercase().as_str() {
            "sources" | "repos" => p.0 = true,
            "packages" | "debs" | "tweaks" => p.1 = true,
            "prefs" | "preferences" => p.2 = true,
            other => return Err(format!("unknown part {other:?} (sources, packages, prefs)")),
        }
    }
    Ok(p)
}

/// Picks from `items` (ID, label, chosen by default): by the names given,
/// or asked on the terminal, or the defaults.
fn pick(
    what: &str,
    items: &[(String, String, bool)],
    named: &[String],
    yes: bool,
) -> Result<Vec<String>, String> {
    if named.iter().any(|n| n.eq_ignore_ascii_case("all")) {
        return Ok(items.iter().map(|(id, _, _)| id.clone()).collect());
    }
    if !named.is_empty() {
        let mut chosen = Vec::new();
        for n in named {
            let hits: Vec<&String> = items
                .iter()
                .filter(|(id, label, _)| {
                    id.eq_ignore_ascii_case(n)
                        || label.eq_ignore_ascii_case(n)
                        || id.trim_end_matches(".plist").eq_ignore_ascii_case(n)
                })
                .map(|(id, _, _)| id)
                .collect();
            if hits.is_empty() {
                return Err(format!("no {what} {n:?} on the device"));
            }
            chosen.extend(hits.into_iter().cloned());
        }
        return Ok(chosen);
    }
    let defaults: Vec<String> = items
        .iter()
        .filter(|(_, _, d)| *d)
        .map(|(id, _, _)| id.clone())
        .collect();
    if yes || items.is_empty() || !crate::host::get().interactive() {
        return Ok(defaults);
    }
    let labels: Vec<String> = items.iter().map(|(_, l, _)| l.clone()).collect();
    let checked: Vec<bool> = items.iter().map(|(_, _, d)| *d).collect();
    let chosen = crate::host::get()
        .choose_many(&format!("{what} to take (space toggles, enter confirms)"), &labels, &checked)
        .map_err(fail)?
        .ok_or("cancelled")?;
    Ok(chosen.into_iter().map(|i| items[i].0.clone()).collect())
}

fn choose(found: &Found, choice: &ChoiceArgs) -> Result<Chosen, String> {
    let (sources, packages, prefs) = parts(choice)?;
    let packages = if packages {
        // Everything named "all" includes the base; otherwise the base is
        // listed but not ticked.
        let items: Vec<(String, String, bool)> = found
            .packages
            .iter()
            .map(|p| {
                (
                    p.id().to_owned(),
                    format!("{} {} ({})", p.display_name(), p.version(), p.id()),
                    !p.is_base(),
                )
            })
            .collect();
        let picked = pick("Packages", &items, &choice.packages, choice.yes)?;
        with_dependencies(&found.packages, picked)
    } else {
        Vec::new()
    };
    let prefs = if prefs {
        let items: Vec<(String, String, bool)> = found
            .prefs
            .iter()
            .map(|p| {
                (
                    p.name.clone(),
                    match &p.package {
                        Some(id) => format!("{} ({id})", p.name),
                        None => p.name.clone(),
                    },
                    true,
                )
            })
            .collect();
        // Package IDs pick their preference files.
        let named: Vec<String> = choice
            .prefs
            .iter()
            .flat_map(|n| {
                let by_package: Vec<String> = found
                    .prefs
                    .iter()
                    .filter(|p| p.package.as_deref() == Some(n.as_str()))
                    .map(|p| p.name.clone())
                    .collect();
                if by_package.is_empty() {
                    vec![n.clone()]
                } else {
                    by_package
                }
            })
            .collect();
        pick("Preferences", &items, &named, choice.yes)?
    } else {
        Vec::new()
    };
    Ok(Chosen {
        sources,
        packages,
        prefs,
    })
}

/// Saves the device's jailbreak data into `dir`: `sources/` (files at
/// their device paths), `repos.txt`, `packages/*.deb`, `packages.txt`,
/// `status`, `prefs/`, and `Backup.plist` describing it for `restore`.
pub fn backup(
    device: &Device,
    dir: &Path,
    choice: &ChoiceArgs,
    out: &mut impl Write,
) -> Result<(), String> {
    let mut afc = Root::open(device)?;
    let found = survey(&mut afc)?;
    if found.packages.is_empty() && found.sources.is_empty() {
        return Err("no jailbreak package manager found on the device".into());
    }
    let chosen = choose(&found, choice)?;
    std::fs::create_dir_all(dir).map_err(fail)?;
    let mut manifest = Dictionary::new();
    manifest.insert("Root".into(), found.root.clone().into());
    manifest.insert("Device".into(), device.udid.clone().into());
    let mut problems = Vec::new();

    if chosen.sources {
        let mut saved = Vec::new();
        let mut repos: Vec<(String, String)> = Vec::new();
        for (manager, path) in &found.sources {
            let data = match afc.read_file(path) {
                Ok(d) => d,
                Err(e) => {
                    problems.push(format!("{path}: {e}"));
                    continue;
                }
            };
            let local = dir.join("sources").join(path.trim_start_matches('/'));
            write(&local, &data)?;
            for u in repos_in_data(path, &data) {
                if !repos.iter().any(|(_, r)| *r == u) {
                    repos.push((manager.clone(), u));
                }
            }
            let mut entry = Dictionary::new();
            entry.insert("Manager".into(), manager.clone().into());
            entry.insert("Path".into(), path.clone().into());
            saved.push(Value::Dictionary(entry));
        }
        let text: String = repos.iter().map(|(m, u)| format!("{u}\t{m}\n")).collect();
        write(&dir.join("repos.txt"), text.as_bytes())?;
        writeln!(
            out,
            "Sources: {} files, {} repositories (repos.txt).",
            saved.len(),
            repos.len()
        )
        .map_err(fail)?;
        manifest.insert("Sources".into(), Value::Array(saved));
    }

    if !chosen.packages.is_empty() {
        let status = afc
            .read_file(&format!("{}/var/lib/dpkg/status", found.root))
            .map_err(fail)?;
        write(&dir.join("status"), &status)?;
        let pkg_dir = dir.join("packages");
        std::fs::create_dir_all(&pkg_dir).map_err(fail)?;
        let mut listing = String::new();
        let mut saved = Vec::new();
        let total = chosen.packages.len();
        for (i, id) in chosen.packages.iter().enumerate() {
            let Some(p) = found.packages.iter().find(|p| p.id() == id) else {
                continue;
            };
            write!(
                out,
                "[{}/{total}] {} {} ",
                i + 1,
                p.display_name(),
                p.version()
            )
            .map_err(fail)?;
            let _ = out.flush();
            let dest = pkg_dir.join(p.deb_name());
            let how = match found.cached.get(&p.deb_name()) {
                Some(cache) => afc
                    .read_file(&format!("{cache}/{}", p.deb_name()))
                    .map_err(fail)
                    .and_then(|data| write(&dest, &data))
                    .map(|()| "downloaded .deb".to_owned()),
                None => Err(String::new()),
            }
            .or_else(|_| repack(&mut afc, &found.root, p, &dest));
            match how {
                Ok(how) => {
                    writeln!(out, "({how})").map_err(fail)?;
                    listing.push_str(&format!(
                        "{}\t{}\t{}\t{}\t{how}\n",
                        p.id(),
                        p.version(),
                        p.display_name(),
                        p.section()
                    ));
                    let mut entry = Dictionary::new();
                    entry.insert("ID".into(), p.id().into());
                    entry.insert("Version".into(), p.version().into());
                    entry.insert("File".into(), p.deb_name().into());
                    saved.push(Value::Dictionary(entry));
                }
                Err(e) => {
                    writeln!(out, "(not saved: {e})").map_err(fail)?;
                    problems.push(format!("{}: {e}", p.id()));
                }
            }
        }
        write(&dir.join("packages.txt"), listing.as_bytes())?;
        manifest.insert("Packages".into(), Value::Array(saved));
    }

    if !chosen.prefs.is_empty() {
        let mut saved = Vec::new();
        for name in &chosen.prefs {
            match afc.read_file(&format!("{PREFS}/{name}")) {
                Ok(data) => {
                    write(&dir.join("prefs").join(name), &data)?;
                    saved.push(Value::String(name.clone()));
                }
                Err(e) => problems.push(format!("{name}: {e}")),
            }
        }
        writeln!(out, "Preferences: {} files.", saved.len()).map_err(fail)?;
        manifest.insert("Preferences".into(), Value::Array(saved));
    }

    plist::to_file_xml(dir.join(MANIFEST), &Value::Dictionary(manifest)).map_err(fail)?;
    writeln!(out, "Saved to {}.", dir.display()).map_err(fail)?;
    if !problems.is_empty() {
        for p in &problems {
            crate::note!("bt: {p}");
        }
        return Err(format!("{} items weren't saved", problems.len()));
    }
    Ok(())
}

/// Whether the file list has anything inside `path`.
fn is_parent(listed: &[&str], path: &str) -> bool {
    let prefix = format!("{}/", path.trim_end_matches('/'));
    listed.iter().any(|p| p.starts_with(&prefix))
}

/// Packs an installed package into a .deb from its files on the device.
/// Returns how it went, in words.
fn repack(afc: &mut Root, root: &str, p: &Package, dest: &Path) -> Result<String, String> {
    let info = format!("{root}/var/lib/dpkg/info");
    afc.prefetch(std::slice::from_ref(&info), true)?;
    let list_path = [
        format!("{info}/{}.list", p.id()),
        format!("{info}/{}:{}.list", p.id(), p.arch()),
    ]
    .into_iter()
    .find(|path| is_file(afc, path))
    .ok_or("dpkg has no file list for it")?;
    let list = String::from_utf8_lossy(&afc.read_file(&list_path).map_err(fail)?).into_owned();
    let script_base = list_path.trim_end_matches(".list").to_owned();
    let paths: Vec<String> = list
        .lines()
        .map(str::trim)
        .filter(|p| p.starts_with('/') && *p != "/.")
        .map(str::to_owned)
        .collect();
    afc.prefetch(&paths, false)?;

    // data.tar.gz into a temporary file next to the .deb.
    let tmp = dest.with_extension("data.tar.gz");
    let file = std::fs::File::create(&tmp).map_err(fail)?;
    let mut tar = dpkg::tar_gz(io::BufWriter::new(file));
    let mut missing = 0;
    let mut files = 0;
    let listed: Vec<&str> = list.lines().map(str::trim).collect();
    for path in list.lines().map(str::trim) {
        if path.is_empty() || path == "/." || !path.starts_with('/') {
            continue;
        }
        let Ok(Some(st)) = afc.file_info(path) else {
            missing += 1;
            continue;
        };
        let mtime = st
            .get("st_mtime")
            .and_then(|t| t.parse::<u64>().ok())
            .map_or(0, |ns| ns / 1_000_000_000);
        let owner = dpkg::guess_owner(path);
        let name = format!(".{path}");
        match st.get("st_ifmt").map(String::as_str) {
            Some("S_IFDIR") => tar
                .append(&format!("{name}/"), TarKind::Dir, 0o755, owner, mtime)
                .map_err(fail)?,
            // A folder the jailbreak moved elsewhere and left a link to
            // (Cydia's stashing of /Applications, /usr/include...): in the
            // package it's a folder, as dpkg and the other packages know it.
            Some("S_IFLNK") if is_parent(&listed, path) => tar
                .append(&format!("{name}/"), TarKind::Dir, 0o755, owner, mtime)
                .map_err(fail)?,
            Some("S_IFLNK") => {
                let target = st.get("LinkTarget").cloned().unwrap_or_default();
                tar.append(&name, TarKind::Symlink(&target), 0o755, owner, mtime)
                    .map_err(fail)?
            }
            Some("S_IFREG") => {
                let data = afc.read_file(path).map_err(|e| format!("{path}: {e}"))?;
                let mode = dpkg::guess_mode(path, &data[..data.len().min(4)]);
                tar.append(&name, TarKind::File(&data), mode, owner, mtime)
                    .map_err(fail)?;
                files += 1;
            }
            _ => missing += 1,
        }
    }
    let mut data = dpkg::finish_tar_gz(tar)
        .map_err(fail)?
        .into_inner()
        .map_err(|e| e.to_string())?;
    data.flush().map_err(fail)?;
    let data_len = data.metadata().map_err(fail)?.len();

    // control.tar.gz: control, maintainer scripts, conffiles.
    let mut control = dpkg::tar_gz(Vec::new());
    control
        .append("./", TarKind::Dir, 0o755, (0, 0), 0)
        .map_err(fail)?;
    control
        .append(
            "./control",
            TarKind::File(p.control().as_bytes()),
            0o644,
            (0, 0),
            0,
        )
        .map_err(fail)?;
    for script in [
        "preinst",
        "postinst",
        "prerm",
        "postrm",
        "extrainst_",
        "triggers",
    ] {
        if let Ok(body) = afc.read_file(&format!("{script_base}.{script}")) {
            let mode = if script == "triggers" { 0o644 } else { 0o755 };
            control
                .append(
                    &format!("./{script}"),
                    TarKind::File(&body),
                    mode,
                    (0, 0),
                    0,
                )
                .map_err(fail)?;
        }
    }
    let conffiles = p.conffiles();
    if !conffiles.is_empty() {
        let text: String = conffiles.iter().map(|c| format!("{c}\n")).collect();
        control
            .append(
                "./conffiles",
                TarKind::File(text.as_bytes()),
                0o644,
                (0, 0),
                0,
            )
            .map_err(fail)?;
    }
    let control = dpkg::finish_tar_gz(control).map_err(fail)?;

    let mut data = std::fs::File::open(&tmp).map_err(fail)?;
    data.rewind().map_err(fail)?;
    let mut deb = io::BufWriter::new(std::fs::File::create(dest).map_err(fail)?);
    let now = crate::push::unix_now();
    dpkg::write_deb(&mut deb, &control, &mut data, data_len, now).map_err(fail)?;
    deb.flush().map_err(fail)?;
    let _ = std::fs::remove_file(&tmp);
    Ok(if missing > 0 {
        format!("packed from {files} installed files; {missing} listed files are gone")
    } else {
        format!("packed from {files} installed files")
    })
}

fn write(path: &Path, data: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(fail)?;
    }
    std::fs::write(path, data).map_err(|e| format!("{}: {e}", path.display()))
}

/// Puts a backup back. Sources: the backup's repositories missing from the
/// device's lists are added (Cydia's through its preferences or
/// metadata.plist, which it writes sources.list from). Prefs:
/// copied over. Packages: queued in Cydia's AutoInstall folder, which
/// Cydia installs from when the device starts.
pub fn restore(
    device: &Device,
    dir: &Path,
    choice: &ChoiceArgs,
    restart: bool,
    over_ssh: bool,
    out: &mut impl Write,
) -> Result<(), String> {
    if over_ssh && !crate::ssh::available(device) {
        return Err("the device doesn't answer on its SSH port (install OpenSSH on it)".into());
    }
    let manifest: Dictionary = plist::from_file(dir.join(MANIFEST))
        .map_err(|e| format!("{}: not a jailbreak backup ({e})", dir.display()))?;
    let (want_sources, want_packages, want_prefs) = parts(choice)?;
    let list = |key: &str| -> Vec<Value> {
        manifest
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let field = |v: &Value, k: &str| -> String {
        v.as_dictionary()
            .and_then(|d| d.get(k))
            .and_then(Value::as_string)
            .unwrap_or("")
            .to_owned()
    };
    let mut afc = Root::open(device)?;
    let found = survey(&mut afc)?;

    // What would change.
    let sources: Vec<(String, String)> = if want_sources {
        list("Sources")
            .iter()
            .map(|v| (field(v, "Manager"), field(v, "Path")))
            .filter(|(_, p)| !p.is_empty())
            .collect()
    } else {
        Vec::new()
    };
    let packages: Vec<(String, String)> = if want_packages {
        let saved: Vec<(String, String, String)> = list("Packages")
            .iter()
            .map(|v| (field(v, "ID"), field(v, "Version"), field(v, "File")))
            .collect();
        // The old device's package details, to tell its untether.
        let old: Vec<Package> = std::fs::read(dir.join("status"))
            .map(|d| dpkg::parse_status(&String::from_utf8_lossy(&d)))
            .unwrap_or_default();
        let boot = |id: &str| {
            old.iter().find(|p| p.id() == id).map_or_else(|| dpkg::is_boot_name(id), Package::is_boot)
        };
        let items: Vec<(String, String, bool)> = saved
            .iter()
            .map(|(id, version, _)| {
                let installed = found
                    .packages
                    .iter()
                    .find(|p| p.id() == id)
                    .map(|p| p.version().to_owned());
                let label = match &installed {
                    Some(v) if v == version => format!("{id} {version} (installed)"),
                    Some(v) => format!("{id} {version} (device has {v})"),
                    None if boot(id) => format!("{id} {version} (the old jailbreak's own start-up: not ticked)"),
                    None => format!("{id} {version}"),
                };
                (id.clone(), label, installed.is_none() && !boot(id))
            })
            .collect();
        let chosen = pick("Packages", &items, &choice.packages, choice.yes)?;
        saved
            .into_iter()
            .filter(|(id, _, _)| chosen.contains(id))
            .map(|(id, _, file)| (id, file))
            .collect()
    } else {
        Vec::new()
    };
    let prefs: Vec<String> = if want_prefs {
        let saved: Vec<(String, String, bool)> = list("Preferences")
            .iter()
            .filter_map(Value::as_string)
            .map(|n| (n.to_owned(), n.to_owned(), true))
            .collect();
        pick("Preferences", &saved, &choice.prefs, choice.yes)?
    } else {
        Vec::new()
    };

    let mut added_repos = Vec::new();
    for (manager, path) in &sources {
        let Ok(data) = std::fs::read(dir.join("sources").join(path.trim_start_matches('/'))) else {
            continue;
        };
        let device_path = relocate(path, &found.root);
        let have = afc
            .read_file(&device_path)
            .map(|d| repos_in_data(&device_path, &d))
            .unwrap_or_default();
        let missing: Vec<String> = repos_in_data(path, &data)
            .into_iter()
            .filter(|u| !have.contains(u))
            .collect();
        if !missing.is_empty() {
            added_repos.push((manager.clone(), device_path, data, missing));
        }
    }
    if added_repos.is_empty() && packages.is_empty() && prefs.is_empty() {
        writeln!(out, "Nothing to put back: the device has it all already.").map_err(fail)?;
        return Ok(());
    }
    for (manager, path, _, missing) in &added_repos {
        writeln!(
            out,
            "{manager}: add {} repositories to {path}",
            missing.len()
        )
        .map_err(fail)?;
    }
    if !packages.is_empty() && over_ssh {
        writeln!(out, "Packages: {} installed now over SSH", packages.len()).map_err(fail)?;
    } else if !packages.is_empty() {
        writeln!(
            out,
            "Packages: {} queued for Cydia to install at the next start ({AUTO_INSTALL})",
            packages.len()
        )
        .map_err(fail)?;
    }
    if !prefs.is_empty() {
        writeln!(
            out,
            "Preferences: {} files replaced in {PREFS}",
            prefs.len()
        )
        .map_err(fail)?;
    }
    if !choice.yes && !crate::device::confirm("Go ahead?")? {
        writeln!(out, "Nothing changed.").map_err(fail)?;
        return Ok(());
    }

    for (_, path, data, missing) in &added_repos {
        let current = afc.read_file(path).ok();
        let merged = if path.ends_with("metadata.plist") || path.ends_with("com.saurik.Cydia.plist") {
            merge_cydia_metadata(current.as_deref(), data, cydia_sources_key(path))?
        } else {
            merge_list(current.as_deref().unwrap_or_default(), data, missing)
        };
        afc.write_file(path, &merged[..])?;
    }
    if !packages.is_empty() && !over_ssh {
        ensure_dirs(&mut afc, AUTO_INSTALL)?;
        for (id, file) in &packages {
            let local = dir.join("packages").join(file);
            let data = std::fs::read(&local).map_err(|e| format!("{id}: {e}"))?;
            afc.write_file(&format!("{AUTO_INSTALL}/{file}"), &data)
                .map_err(|e| format!("{id}: {e}"))?;
        }
    }
    let mut new_prefs = Vec::new();
    for name in &prefs {
        let path = format!("{PREFS}/{name}");
        if !matches!(afc.file_info(&path), Ok(Some(_))) {
            new_prefs.push(path.clone());
        }
        let data = std::fs::read(dir.join("prefs").join(name)).map_err(fail)?;
        afc.write_file(&path, &data[..])?;
    }
    if over_ssh {
        return finish_over_ssh(device, dir, &packages, &new_prefs, restart, out);
    }
    // Files afc2 makes belong to root; preferences have to be mobile's, so
    // a tiny package fixes their owner when Cydia installs it.
    if !new_prefs.is_empty() {
        let deb = owner_fix_deb(&new_prefs)?;
        ensure_dirs(&mut afc, AUTO_INSTALL)?;
        afc.write_file(
            &format!("{AUTO_INSTALL}/org.bettertunes.prefs-owner.deb"),
            &deb[..],
        )?;
    }
    writeln!(out, "Done.").map_err(fail)?;
    if restart && (!packages.is_empty() || !prefs.is_empty()) {
        writeln!(out, "Restarting the device so the changes take effect.").map_err(fail)?;
        device.restart().map_err(fail)?;
    } else if !packages.is_empty() || !prefs.is_empty() {
        writeln!(
            out,
            "Restart the device for packages to install and preferences to load."
        )
        .map_err(fail)?;
    }
    Ok(())
}

/// The rest of a restore over SSH: the packages installed with dpkg, the
/// new preference files given to mobile, then a respring (no restart).
fn finish_over_ssh(
    device: &Device,
    dir: &Path,
    packages: &[(String, String)],
    new_prefs: &[String],
    respring: bool,
    out: &mut impl Write,
) -> Result<(), String> {
    let paths: Vec<(String, PathBuf)> = packages
        .iter()
        .enumerate()
        .map(|(i, (_, file))| (format!("{:03}.deb", i + 1), dir.join("packages").join(file)))
        .collect();
    let files: Vec<(String, &Path)> = paths.iter().map(|(n, p)| (n.clone(), p.as_path())).collect();
    let archive = crate::ssh::tar(&files)?;
    let mut script = String::from(
        "d=/tmp/bt-restore; rm -rf $d; mkdir -p $d && cd $d && tar xf - || exit 1\n\
         status=0\n",
    );
    if !packages.is_empty() {
        // Packages depend on "firmware" (the iOS version), which Cydia makes
        // when it first opens: on a new jailbreak it may not have yet.
        script.push_str(
            "if ! dpkg -s firmware >/dev/null 2>&1 && [ -x /usr/libexec/cydia/firmware.sh ]; then \
             /usr/libexec/cydia/firmware.sh >/dev/null 2>&1; fi\n",
        );
        // A second pass for packages that had to wait for another one to be
        // configured first (pre-dependencies).
        script.push_str(
            "dpkg -i *.deb || { dpkg --configure -a; dpkg -i --skip-same-version *.deb && dpkg --configure -a; } \
             || status=1\n",
        );
    }
    for p in new_prefs {
        script.push_str(&format!("chown mobile:mobile {}\n", crate::ssh::quote(p)));
    }
    script.push_str("cd / && rm -rf $d\n");
    if !packages.is_empty() {
        // Apps among the packages show up on the home screen.
        script.push_str("su mobile -c uicache 2>/dev/null\n");
    }
    if respring {
        script.push_str("killall -9 backboardd SpringBoard 2>/dev/null\n");
    }
    script.push_str("exit $status\n");
    writeln!(out, "Connecting over SSH...").map_err(fail)?;
    let code = crate::ssh::run(device, &script, Some(archive))?;
    if code != 0 {
        return Err(
            "dpkg couldn't install every package (see its messages above); \
             preferences and sources were put back"
                .into(),
        );
    }
    writeln!(
        out,
        "Done.{}",
        if respring { " The device resprings." } else { " Respring the device for the changes to load." }
    )
    .map_err(fail)?;
    Ok(())
}

/// `setup`: afc2 and AppSync Unified installed over SSH.
fn setup(device: &Device, from: &[PathBuf], yes: bool, out: &mut impl Write) -> Result<(), String> {
    let temp = std::env::temp_dir().join(format!("bt-setup-{}", std::process::id()));
    let result = setup_from(device, from, &temp, yes, out);
    let _ = std::fs::remove_dir_all(&temp);
    result
}

/// The packages bt sets up that are in `from` (backup folders, .debs, tar
/// files of .debs, which are unpacked into `temp`), by package ID; later
/// ones win.
fn setup_packages(from: &[PathBuf], temp: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let wanted = |id: &str| SETUP_PACKAGES.iter().chain(SSH_PACKAGES).any(|(w, _)| *w == id);
    let mut debs: Vec<(String, PathBuf)> = Vec::new();
    let mut add = |id: String, path: PathBuf| {
        debs.retain(|(have, _)| *have != id);
        debs.push((id, path));
    };
    for path in from {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if path.is_dir() {
            let manifest: Dictionary = plist::from_file(path.join(MANIFEST))
                .map_err(|e| format!("{}: not a jailbreak backup ({e})", path.display()))?;
            for v in manifest.get("Packages").and_then(Value::as_array).into_iter().flatten() {
                let Some(d) = v.as_dictionary() else { continue };
                let get = |k: &str| d.get(k).and_then(Value::as_string).unwrap_or("");
                if wanted(get("ID")) {
                    add(get("ID").to_owned(), path.join("packages").join(get("File")));
                }
            }
        } else if name.ends_with(".tar") && path.is_file() {
            // Named id_version_arch.deb inside, maybe after an order
            // number ("2-openssh_...").
            let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
            let mut tar = tar::Archive::new(file);
            std::fs::create_dir_all(temp).map_err(fail)?;
            for entry in tar.entries().map_err(fail)? {
                let mut entry = entry.map_err(fail)?;
                let inner = entry.path().map_err(fail)?.to_string_lossy().into_owned();
                let base = inner.rsplit('/').next().unwrap_or("").to_owned();
                if !base.ends_with(".deb") {
                    continue;
                }
                let id = deb_id(&base);
                if wanted(&id) {
                    let to = temp.join(&base);
                    entry.unpack(&to).map_err(fail)?;
                    add(id, to);
                }
            }
        } else {
            if !name.ends_with(".deb") || !path.is_file() {
                return Err(format!("{}: not a .deb or .tar file or backup folder", path.display()));
            }
            add(deb_id(name), path.clone());
        }
    }
    Ok(debs)
}

/// A package ID from a .deb's name, `[N-]id_version_arch.deb`.
fn deb_id(name: &str) -> String {
    let name = name.trim_end_matches(".deb");
    let name = match name.split_once('-') {
        Some((n, rest)) if n.chars().all(|c| c.is_ascii_digit()) => rest,
        _ => name,
    };
    name.split('_').next().unwrap_or(name).to_owned()
}

/// Gets OpenSSH (`debs`, OpenSSL first) onto a device that has no SSH,
/// with no network, the way Legacy-iOS-Kit does: into Cydia's AutoInstall
/// folder, whose packages Cydia installs as the device starts. Through afc2
/// when it's there; otherwise (iPhone OS 2 and 3) inside a backup of the
/// device, restored to it (see backup1::add_files). Returns the device
/// once SSH answers.
fn install_ssh(
    device: &Device,
    debs: &[(String, PathBuf)],
    temp: &Path,
    yes: bool,
    out: &mut impl Write,
) -> Result<Device, String> {
    let via_afc2 = root_fs(device).is_ok();
    let major = crate::apps::ios_major(device);
    if !via_afc2 && !(1..4).contains(&major) {
        return Err("the device has neither SSH nor afc2, and from iOS 4 on bt can't put packages on it \
                    without one of them: install OpenSSH or afc2 from Cydia"
            .into());
    }
    let names: Vec<&str> = debs
        .iter()
        .map(|(id, _)| SSH_PACKAGES.iter().find(|(s, _)| s == id).map_or(id.as_str(), |(_, n)| *n))
        .collect();
    let names = names.join(" and ");
    if via_afc2 {
        writeln!(
            out,
            "The device has no SSH. {names} go into Cydia's AutoInstall folder through afc2, then the \
             device restarts, Cydia installs them as it starts, and the device restarts once more \
             for sshd to start."
        )
        .map_err(fail)?;
    } else {
        writeln!(
            out,
            "The device has no SSH or afc2. It's backed up, {names} are added to that backup (for \
             Cydia's AutoInstall folder) and it's restored, so its data stays as it is now. It \
             restarts at the end, Cydia installs them as it starts, and it restarts once more for \
             sshd to start."
        )
        .map_err(fail)?;
    }
    if !yes && !crate::device::confirm("Go ahead? (With a tethered jailbreak, the device won't start again by itself)")? {
        return Err("nothing changed".into());
    }
    let files: Vec<(String, Vec<u8>)> = debs
        .iter()
        .enumerate()
        .map(|(i, (id, path))| {
            let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
            Ok((format!("{}-{id}.deb", i + 1), data))
        })
        .collect::<Result<_, String>>()?;
    let mut files = files;
    files.push((format!("{}-org.bettertunes.restart.deb", files.len() + 1), restart_deb()?));
    let mut restarted = false;
    if via_afc2 {
        let mut afc = Root::Afc(root_fs(device)?);
        ensure_dirs(&mut afc, AUTO_INSTALL)?;
        for (name, data) in &files {
            afc.write_file(&format!("{AUTO_INSTALL}/{name}"), &data[..])?;
        }
        restarted = device.restart().is_ok();
        if !restarted {
            writeln!(out, "Restart the device now (hold the power button, then slide to power off and \
                           start it again).")
                .map_err(fail)?;
        }
    } else {
        use bettertunes_device::backup1;
        let dir = temp.join("backup");
        // As iTunes does, and bt's full backups and restores: inside a sync
        // session, with its lock held.
        let mut afc = Afc::new(device.start_service(bettertunes_device::afc::SERVICE).map_err(fail)?);
        writeln!(out, "Backing the device up...").map_err(fail)?;
        let lock = crate::push::begin(device, &mut afc).map_err(fail)?;
        let backed = backup1::backup(device, &dir, |_| ());
        let _ = crate::push::end(device, &mut afc, lock);
        backed.map_err(|e| format!("backing up: {e}"))?;
        let paths: Vec<String> = files.iter().map(|(name, _)| format!("Media/Cydia/AutoInstall/{name}")).collect();
        let extras: Vec<backup1::Extra> = files
            .iter()
            .zip(&paths)
            .map(|((_, data), path)| backup1::Extra {
                domain: "RootDomain",
                path,
                data,
                mode: 0o644,
                owner: 0,
            })
            .collect();
        backup1::add_files(&dir, &extras).map_err(fail)?;
        writeln!(out, "Restoring it with {names}...").map_err(fail)?;
        let flags = backup1::RestoreFlags { notify_springboard: true, preserve_settings: true };
        let lock = crate::push::begin(device, &mut afc).map_err(fail)?;
        let restored = backup1::restore(device, &dir, flags, |_| ());
        let _ = crate::push::end(device, &mut afc, lock);
        restored.map_err(|e| format!("restoring: {e}"))?;
    }
    writeln!(out, "Waiting for the device to start twice and answer on SSH (a few minutes)...").map_err(fail)?;
    let _ = out.flush();
    if let Some(d) = crate::ssh::wait(&device.udid, 600) {
        return Ok(d);
    }
    // launchd may have read its daemons before Cydia installed sshd's: it
    // does at the next start.
    if restarted {
        if let Some(d) = crate::device::pick(Some(&device.udid)) {
            if d.restart().is_ok() {
                writeln!(out, "Restarting once more, for launchd to start sshd...").map_err(fail)?;
                if let Some(d) = crate::ssh::wait(&device.udid, 600) {
                    return Ok(d);
                }
            }
        }
    }
    Err("SSH doesn't answer: restart the device by hand and run this again (Cydia may have \
         installed OpenSSH, and sshd starts at the next start)"
        .into())
}

/// Legacy-iOS-Kit's OpenSSH and OpenSSL, where it usually is.
fn default_ssh_packages() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let tar = Path::new(&home).join("Legacy-iOS-Kit/resources/jailbreak/sshdeb.tar");
    tar.is_file().then_some(tar)
}

fn setup_from(device: &Device, from: &[PathBuf], temp: &Path, yes: bool, out: &mut impl Write) -> Result<(), String> {
    let mut debs = setup_packages(from, temp)?;
    let mut reconnected = None;
    if !crate::ssh::available(device) {
        let mut ssh: Vec<(String, PathBuf)> = Vec::new();
        for (id, _) in SSH_PACKAGES {
            if let Some(i) = debs.iter().position(|(have, _)| have == id) {
                ssh.push(debs.remove(i));
            }
        }
        if !ssh.iter().any(|(id, _)| id == "openssh") {
            if let Some(tar) = default_ssh_packages() {
                let more = setup_packages(&[tar], &temp.join("default"))?;
                for (id, _) in SSH_PACKAGES {
                    if !ssh.iter().any(|(have, _)| have == id) {
                        ssh.extend(more.iter().filter(|(have, _)| have == id).cloned());
                    }
                }
            }
        }
        if !ssh.iter().any(|(id, _)| id == "openssh") {
            return Err("the device has no SSH, and no OpenSSH package was given: name its .deb, or \
                        Legacy-iOS-Kit's resources/jailbreak/sshdeb.tar"
                .into());
        }
        reconnected = Some(install_ssh(device, &ssh, temp, yes, out)?);
    } else {
        debs.retain(|(id, _)| !SSH_PACKAGES.iter().any(|(s, _)| s == id));
    }
    let device = reconnected.as_ref().unwrap_or(device);
    let missing: Vec<&str> = SETUP_PACKAGES
        .iter()
        .filter(|(id, _)| !debs.iter().any(|(have, _)| have == id))
        .map(|(_, name)| *name)
        .collect();
    if debs.is_empty() {
        if reconnected.is_some() {
            writeln!(out, "Done: SSH works. (No afc2 or AppSync Unified package given, so they weren't installed.)")
                .map_err(fail)?;
            return Ok(());
        }
        return Err("no afc2 or AppSync Unified package there (a jailbreak backup made with \
                    `--packages all`, or their .deb files)"
            .into());
    }
    for (id, path) in &debs {
        writeln!(out, "Install {id} from {}", path.display()).map_err(fail)?;
    }
    if !missing.is_empty() {
        writeln!(out, "Not found, not installed: {}", missing.join(", ")).map_err(fail)?;
    }
    writeln!(
        out,
        "Over SSH as root; the device isn't restarted, only lockdownd and installd."
    )
    .map_err(fail)?;
    if !yes && !crate::device::confirm("Go ahead?")? {
        writeln!(out, "Nothing changed.").map_err(fail)?;
        return Ok(());
    }
    let files: Vec<(String, &Path)> = debs
        .iter()
        .enumerate()
        .map(|(i, (_, p))| (format!("{}.deb", i + 1), p.as_path()))
        .collect();
    let archive = crate::ssh::tar(&files)?;
    // lockdownd reads its list of services (afc2's included) when it
    // starts, installd loads AppSync when it starts; launchd starts both
    // again once stopped.
    let script = "d=/tmp/bt-setup; rm -rf $d; mkdir -p $d && cd $d && tar xf - || exit 1\n\
                  dpkg -i *.deb; status=$?\n\
                  cd / && rm -rf $d\n\
                  launchctl stop com.apple.mobile.installd\n\
                  launchctl stop com.apple.mobile.lockdown\n\
                  exit $status\n";
    writeln!(out, "Connecting over SSH...").map_err(fail)?;
    let code = crate::ssh::run(device, script, Some(archive))?;
    if code != 0 {
        return Err("dpkg couldn't install the packages (see its messages above)".into());
    }
    // lockdownd takes a moment to come back.
    if wait_for_afc2(device, 40) {
        writeln!(out, "Done: afc2 works.").map_err(fail)?;
        return Ok(());
    }
    if afc2_as_xpc_service(device, out)? && wait_for_afc2(device, 30) {
        writeln!(out, "Done: afc2 works.").map_err(fail)?;
        return Ok(());
    }
    writeln!(
        out,
        "Installed, but afc2 doesn't answer yet; respring the device (or unplug and replug it)."
    )
    .map_err(fail)?;
    Ok(())
}

fn wait_for_afc2(device: &Device, seconds: u64) -> bool {
    let start = std::time::Instant::now();
    loop {
        std::thread::sleep(std::time::Duration::from_secs(2));
        if root_fs(device).is_ok() {
            return true;
        }
        if start.elapsed() > std::time::Duration::from_secs(seconds) {
            return false;
        }
    }
}

const LOCKDOWN_SERVICES: &str = "/System/Library/Lockdown/Services.plist";
const AFC2_JOB: &str = "/Library/LaunchDaemons/com.apple.afc2d.plist";

/// afc2 as an XPC service. The afc2 package lists afc2 with lockdownd as a
/// program to start; where lockdownd starts that kind of service no more
/// (a device whose lockdownd and afcd are newer than the rest, as on iOS 6
/// put on newer hardware) but its own afc runs as an XPC service, afc2 is
/// made one too: a launchd job running afcd on the whole filesystem under
/// its own service name, and lockdownd's entry pointing at it. The
/// original list stays next to it as Services.plist.bt-orig. Returns
/// whether it changed anything.
fn afc2_as_xpc_service(device: &Device, out: &mut impl Write) -> Result<bool, String> {
    let (code, raw) = crate::ssh::output(device, &format!("cat {LOCKDOWN_SERVICES}"))?;
    if code != 0 {
        return Ok(false);
    }
    let Ok(Value::Dictionary(mut services)) = Value::from_reader(std::io::Cursor::new(&raw)) else {
        return Ok(false);
    };
    let xpc_name = |d: &Dictionary, key: &str| {
        d.get(key)
            .and_then(Value::as_dictionary)
            .and_then(|e| e.get("XPCServiceName"))
            .and_then(Value::as_string)
            .map(str::to_owned)
    };
    if xpc_name(&services, "com.apple.afc").is_none() || xpc_name(&services, "com.apple.afc2").is_some() {
        return Ok(false);
    }
    let (_, names) = crate::ssh::output(device, "grep -a -c -- --service-name /usr/libexec/afcd")?;
    if String::from_utf8_lossy(&names).trim().parse::<u32>().unwrap_or(0) == 0 {
        return Ok(false);
    }
    writeln!(
        out,
        "afc2 doesn't start the old way here; making it an XPC service like afc."
    )
    .map_err(fail)?;
    let mut entry = Dictionary::new();
    entry.insert("AllowUnactivatedService".into(), true.into());
    entry.insert("Label".into(), "com.apple.afc2".into());
    entry.insert("XPCServiceName".into(), "com.apple.afc2d".into());
    services.insert("com.apple.afc2".into(), entry.into());
    let mut list = Vec::new();
    let value = Value::Dictionary(services);
    if raw.starts_with(b"bplist") {
        value.to_writer_binary(&mut list).map_err(fail)?;
    } else {
        value.to_writer_xml(&mut list).map_err(fail)?;
    }
    let mut job = Dictionary::new();
    job.insert("Label".into(), "com.apple.afc2d".into());
    job.insert("EnableTransactions".into(), true.into());
    let mut mach = Dictionary::new();
    mach.insert("com.apple.afc2d".into(), true.into());
    job.insert("MachServices".into(), mach.into());
    job.insert(
        "ProgramArguments".into(),
        Value::Array(
            ["/usr/libexec/afcd", "--xpc", "-N", "com.apple.afc2d", "-S", "-d", "/"]
                .iter()
                .map(|&a| a.into())
                .collect(),
        ),
    );
    let mut job_xml = Vec::new();
    Value::Dictionary(job).to_writer_xml(&mut job_xml).map_err(fail)?;

    let mut tar = dpkg::Tar::new(Vec::new());
    tar.append("Services.plist", TarKind::File(&list), 0o644, (0, 0), 0)
        .map_err(fail)?;
    tar.append("afc2d.plist", TarKind::File(&job_xml), 0o644, (0, 0), 0)
        .map_err(fail)?;
    let archive = tar.finish().map_err(fail)?;
    let script = format!(
        "set -e\n\
         d=/tmp/bt-afc2; rm -rf $d; mkdir -p $d; cd $d; tar xf -\n\
         chown root:wheel Services.plist afc2d.plist; chmod 644 Services.plist afc2d.plist\n\
         [ -e {LOCKDOWN_SERVICES}.bt-orig ] || cp -p {LOCKDOWN_SERVICES} {LOCKDOWN_SERVICES}.bt-orig\n\
         launchctl unload {AFC2_JOB} 2>/dev/null || true\n\
         cp Services.plist {LOCKDOWN_SERVICES}\n\
         cp afc2d.plist {AFC2_JOB}\n\
         cd /; rm -rf $d\n\
         launchctl load {AFC2_JOB}\n\
         killall -9 lockdownd\n"
    );
    let code = crate::ssh::run(device, &script, Some(archive))?;
    Ok(code == 0)
}

/// A device path from the backup, moved under this device's jailbreak root
/// when the two differ (rootless one way, not the other).
fn relocate(path: &str, root: &str) -> String {
    let bare = path.strip_prefix("/var/jb").unwrap_or(path);
    if bare.starts_with("/etc/") || bare.starts_with("/var/lib/") {
        format!("{root}{bare}")
    } else {
        path.to_owned()
    }
}

/// The device's list with the backup's entries for `missing` repositories
/// added: whole stanzas for deb822 `.sources`, lines otherwise.
fn merge_list(current: &[u8], backup: &[u8], missing: &[String]) -> Vec<u8> {
    let current = String::from_utf8_lossy(current);
    let backup = String::from_utf8_lossy(backup);
    let mut merged = current.trim_end().to_owned();
    let deb822 = backup.lines().any(|l| l.starts_with("URIs:"));
    let blocks: Vec<String> = if deb822 {
        backup.split("\n\n").map(str::to_owned).collect()
    } else {
        backup.lines().map(str::to_owned).collect()
    };
    for block in blocks {
        if dpkg::repo_urls(&block).iter().any(|u| missing.contains(u)) {
            if !merged.is_empty() {
                merged.push_str(if deb822 { "\n\n" } else { "\n" });
            }
            merged.push_str(block.trim());
        }
    }
    merged.push('\n');
    merged.into_bytes()
}

/// Cydia's metadata.plist or preferences with the backup's sources added
/// under `key`; everything else in the device's file stays.
fn merge_cydia_metadata(current: Option<&[u8]>, backup: &[u8], key: &str) -> Result<Vec<u8>, String> {
    let mut current: Dictionary = match current {
        Some(data) => plist::from_bytes(data).map_err(fail)?,
        None => Dictionary::new(),
    };
    let backup: Dictionary = plist::from_bytes(backup).map_err(fail)?;
    let theirs = backup
        .get(key)
        .and_then(Value::as_dictionary)
        .cloned()
        .unwrap_or_default();
    let mut ours = current
        .get(key)
        .and_then(Value::as_dictionary)
        .cloned()
        .unwrap_or_default();
    for (k, v) in theirs {
        if !ours.contains_key(&k) {
            ours.insert(k, v);
        }
    }
    current.insert(key.into(), Value::Dictionary(ours));
    let mut out = Vec::new();
    plist::to_writer_binary(&mut out, &Value::Dictionary(current)).map_err(fail)?;
    Ok(out)
}

fn ensure_dirs(afc: &mut Root, path: &str) -> Result<(), String> {
    let mut at = String::new();
    for part in path.split('/').filter(|p| !p.is_empty()) {
        at.push('/');
        at.push_str(part);
        if !matches!(afc.file_info(&at), Ok(Some(_))) {
            afc.make_dir(&at)?;
        }
    }
    Ok(())
}

/// A package with no files whose install script gives `paths` to mobile.
fn owner_fix_deb(paths: &[String]) -> Result<Vec<u8>, String> {
    let quoted: Vec<String> = paths
        .iter()
        .map(|p| format!("'{}'", p.replace('\'', "'\\''")))
        .collect();
    let postinst = format!(
        "#!/bin/sh\nchown mobile:mobile {} 2>/dev/null\nexit 0\n",
        quoted.join(" ")
    );
    script_deb(
        "org.bettertunes.prefs-owner",
        "betterTunes preferences owner",
        "Gives restored preference files back to mobile.",
        &postinst,
    )
}

/// A package that restarts the device once Cydia has installed what was
/// queued with it, and takes itself off again. launchd reads its daemons
/// before Cydia installs anything, so sshd only starts at the next start;
/// before iOS 4 nothing else can restart a device with no SSH.
fn restart_deb() -> Result<Vec<u8>, String> {
    script_deb(
        "org.bettertunes.restart",
        "betterTunes restart",
        "Restarts the device once Cydia has installed the packages queued with it.",
        "#!/bin/sh\n( sleep 90; dpkg -r org.bettertunes.restart; reboot ) </dev/null >/dev/null 2>&1 &\nexit 0\n",
    )
}

/// A package with no files, only an install script.
fn script_deb(id: &str, name: &str, description: &str, postinst: &str) -> Result<Vec<u8>, String> {
    let version = crate::push::unix_now();
    let control = format!(
        "Package: {id}\nName: {name}\n\
         Version: {version}\nArchitecture: iphoneos-arm\nSection: System\n\
         Maintainer: betterTunes\nDescription: {description}\n"
    );
    let mut tar = dpkg::tar_gz(Vec::new());
    let add = |tar: &mut dpkg::TarGz<Vec<u8>>, name: &str, kind, mode| {
        tar.append(name, kind, mode, (0, 0), 0).map_err(fail)
    };
    add(&mut tar, "./", TarKind::Dir, 0o755)?;
    add(
        &mut tar,
        "./control",
        TarKind::File(control.as_bytes()),
        0o644,
    )?;
    add(
        &mut tar,
        "./postinst",
        TarKind::File(postinst.as_bytes()),
        0o755,
    )?;
    let control_tar = dpkg::finish_tar_gz(tar).map_err(fail)?;
    let mut data = dpkg::tar_gz(Vec::new());
    data.append("./", TarKind::Dir, 0o755, (0, 0), 0)
        .map_err(fail)?;
    let data = dpkg::finish_tar_gz(data).map_err(fail)?;
    let mut deb = Vec::new();
    dpkg::write_deb(
        &mut deb,
        &control_tar,
        &data[..],
        data.len() as u64,
        version,
    )
    .map_err(fail)?;
    Ok(deb)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_ids_from_deb_names() {
        assert_eq!(deb_id("2-openssh_6.7p1-13_iphoneos-arm.deb"), "openssh");
        assert_eq!(deb_id("com.saurik.afc2d_1.2_iphoneos-arm.deb"), "com.saurik.afc2d");
        assert_eq!(deb_id("ai.akemi.appsyncunified.deb"), "ai.akemi.appsyncunified");
        assert_eq!(deb_id("x-y_1_arm.deb"), "x-y");
    }

    #[test]
    fn the_restart_package_is_a_package() {
        let deb = restart_deb().unwrap();
        assert!(deb.starts_with(b"!<arch>\n"));
    }

    #[test]
    fn stashed_folders_are_parents_in_the_list() {
        let listed = ["/.", "/Applications", "/Applications/a.app", "/usr/bin/x"];
        assert!(is_parent(&listed, "/Applications"));
        assert!(!is_parent(&listed, "/usr/bin/x"));
        assert!(!is_parent(&listed, "/Applications/a.app"));
    }

    #[test]
    fn merges_source_lists() {
        let device = b"deb http://apt.saurik.com/ ios/793.00 main\n";
        let backup =
            b"deb http://apt.saurik.com/ ios/793.00 main\ndeb https://repo.example.com/ ./\n";
        let missing = vec!["https://repo.example.com".to_owned()];
        let merged = String::from_utf8(merge_list(device, backup, &missing)).unwrap();
        assert_eq!(
            merged,
            "deb http://apt.saurik.com/ ios/793.00 main\ndeb https://repo.example.com/ ./\n"
        );
        let device = b"Types: deb\nURIs: https://a.example/\nSuites: ./\n";
        let backup = b"Types: deb\nURIs: https://a.example/\nSuites: ./\n\nTypes: deb\nURIs: https://b.example/\nSuites: ./\n";
        let merged = merge_list(device, backup, &["https://b.example".to_owned()]);
        let merged = String::from_utf8(merged).unwrap();
        assert_eq!(
            dpkg::repo_urls(&merged),
            ["https://a.example", "https://b.example"]
        );
        assert!(merged.contains("\n\nTypes: deb\nURIs: https://b.example/"));
    }

    #[test]
    fn merges_cydia_sources() {
        let source = |url: &str| {
            let mut d = Dictionary::new();
            d.insert("URI".into(), url.into());
            Value::Dictionary(d)
        };
        let mut a = Dictionary::new();
        let mut sa = Dictionary::new();
        sa.insert(
            "deb:http://a.example/:./".into(),
            source("http://a.example/"),
        );
        a.insert("Sources".into(), Value::Dictionary(sa));
        a.insert("Other".into(), true.into());
        let mut b = Dictionary::new();
        let mut sb = Dictionary::new();
        sb.insert(
            "deb:http://b.example/:./".into(),
            source("http://b.example/"),
        );
        b.insert("Sources".into(), Value::Dictionary(sb));
        let enc = |d: &Dictionary| {
            let mut v = Vec::new();
            plist::to_writer_xml(&mut v, d).unwrap();
            v
        };
        let merged = merge_cydia_metadata(Some(&enc(&a)), &enc(&b), "Sources").unwrap();
        let merged: Dictionary = plist::from_bytes(&merged).unwrap();
        assert_eq!(merged.get("Other"), Some(&Value::Boolean(true)));
        assert_eq!(
            merged
                .get("Sources")
                .and_then(Value::as_dictionary)
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn moves_paths_between_root_layouts() {
        assert_eq!(
            relocate("/etc/apt/sources.list.d/x.list", "/var/jb"),
            "/var/jb/etc/apt/sources.list.d/x.list"
        );
        assert_eq!(relocate("/var/jb/etc/apt/x.list", ""), "/etc/apt/x.list");
        assert_eq!(
            relocate("/var/mobile/Library/x", "/var/jb"),
            "/var/mobile/Library/x"
        );
    }

    #[test]
    fn owner_fix_package_is_a_deb() {
        let deb = owner_fix_deb(&["/var/mobile/Library/Preferences/a b.plist".into()]).unwrap();
        assert!(deb.starts_with(b"!<arch>\n"));
        // macOS and Linux both have ar to list it.
        let path = std::env::temp_dir().join(format!("bt-fix-{}.deb", std::process::id()));
        std::fs::write(&path, &deb).unwrap();
        if let Ok(o) = std::process::Command::new("ar")
            .arg("t")
            .arg(&path)
            .output()
        {
            if o.status.success() {
                assert_eq!(
                    String::from_utf8_lossy(&o.stdout)
                        .split_whitespace()
                        .collect::<Vec<_>>(),
                    ["debian-binary", "control.tar.gz", "data.tar.gz"]
                );
            }
        }
        std::fs::remove_file(path).unwrap();
    }
}
