//! `bt apps`: list, install and remove apps, and back up apps (IPA files)
//! and their data to this computer, and put data back.
//!
//! - IPA backups: iOS 6 and older pack the app themselves ("Archive");
//!   later firmware only hands out the app bundle through a jailbreak's
//!   afc2, which betterTunes zips into an IPA. App Store apps stay
//!   encrypted: they install anywhere with AppSync, but only launch where
//!   the Apple ID that bought them is signed in, unless `bt apps decrypt`
//!   decrypts them on a device where they do (decrypt.rs).
//! - Data backups copy the app's container (Documents, Library; not caches
//!   or tmp), through house arrest, or afc2 where the device won't vend it
//!   (iOS 8.3 and later, apps that don't share files).

use bettertunes_device::afc::Afc;
use bettertunes_device::apps::{self, App, Installer, STAGING};
use bettertunes_device::springboard;
use bettertunes_device::Device;
use clap::{Args, Subcommand};
use plist::Value;
use std::collections::HashSet;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Args)]
pub struct AppsArgs {
    /// UDID (or its start) of the device; needed only when several are
    /// connected.
    #[arg(short, long, global = true)]
    device: Option<String>,
    #[command(subcommand)]
    command: AppsCommand,
}

#[derive(Subcommand)]
enum AppsCommand {
    /// List the installed apps (with --system, Apple's too).
    List {
        #[arg(long)]
        system: bool,
    },
    /// Install (or upgrade) IPA files.
    Install { ipas: Vec<PathBuf> },
    /// Remove apps, by bundle ID or name.
    Uninstall {
        apps: Vec<String>,
        #[arg(long)]
        yes: bool,
    },
    /// Back up apps (an .ipa each) and their data into a folder here.
    Backup {
        dir: PathBuf,
        /// Apps by bundle ID or name; without any, every app.
        apps: Vec<String>,
        /// Only the data, no IPA.
        #[arg(long, conflicts_with = "no_data")]
        data_only: bool,
        /// Only the IPA, no data.
        #[arg(long)]
        no_data: bool,
    },
    /// Put an app's backed-up data back (the folder `backup` made for it).
    /// Files there replace the app's; close the app on the device first.
    RestoreData {
        app: String,
        dir: PathBuf,
        #[arg(long)]
        yes: bool,
    },
    /// Decrypt App Store apps (IPA files from `backup`) so they launch on
    /// a device whose Apple ID didn't buy them. Run it against a
    /// jailbroken device with SSH where the apps are installed and open;
    /// it writes "NAME (decrypted).ipa" beside each, or into --out.
    Decrypt {
        ipas: Vec<PathBuf>,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Save installed App Store apps as IPAs with the tools that run on a
    /// jailbroken device (SSH): ipainstaller packs each as installed (the
    /// original, encrypted, with its purchase details) into DIR/original
    /// (big apps are packed here instead), and it's decrypted into
    /// DIR/decrypted by bt's own helper on iOS 8 to 10, else by Clutch (an
    /// app installed decrypted is saved there as it is). IPAs already in DIR
    /// are skipped; each one saved is listed in DIR/manifest.tsv.
    Dump {
        dir: PathBuf,
        /// Apps by bundle ID or name; without any, every app.
        apps: Vec<String>,
        /// Only some: original, decrypted, or clutch (decrypted, with
        /// Clutch whatever the iOS version).
        #[arg(long, value_delimiter = ',')]
        only: Vec<String>,
        /// The folder with the tools, laid out like Legacy-iOS-Kit's
        /// resources/appdump (default: $BT_APPDUMP_DIR, betterTunes' data
        /// folder's appdump, or ~/Legacy-iOS-Kit/resources/appdump).
        #[arg(long)]
        tools: Option<PathBuf>,
        /// Dump apps again even when their IPA is already in DIR.
        #[arg(long)]
        again: bool,
        /// Save each app's data too, into DIR/data (a tar file each,
        /// without caches).
        #[arg(long)]
        data: bool,
        /// Remove each app and its data from the device once both its IPAs
        /// are saved and checked.
        #[arg(long)]
        delete: bool,
        /// Don't ask before removing.
        #[arg(long)]
        yes: bool,
    },
    /// Which IPAs (files, or folders of them) the iPhoneOS Obscura
    /// collection on archive.org already has, and which hold your Apple ID
    /// details. Nothing is uploaded.
    Archived { ipas: Vec<PathBuf> },
    /// The home screen layout (pages, dock, folders): save it, arrange the
    /// device from a saved one, or copy another connected device's.
    Layout {
        #[command(subcommand)]
        command: LayoutCommand,
    },
}

#[derive(Subcommand)]
enum LayoutCommand {
    /// Save the device's home screen layout to a file (a plist).
    Save { file: PathBuf },
    /// Arrange the device's home screen as a saved layout. Apps the device
    /// doesn't have are left out; its apps the layout doesn't mention go
    /// at the end. The current layout is saved first.
    Load {
        file: PathBuf,
        #[arg(long)]
        yes: bool,
    },
    /// Arrange the device's home screen like another connected device's
    /// (`--from`, UDID or its start), as `load` does.
    Copy {
        #[arg(long)]
        from: String,
        #[arg(long)]
        yes: bool,
    },
}

fn fail(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub fn run(args: AppsArgs, out: &mut impl Write) -> io::Result<ExitCode> {
    // Decrypting connects to a device only when an app needs one.
    if let AppsCommand::Decrypt { ipas, out: dir } = &args.command {
        return Ok(finish(crate::decrypt::decrypt(args.device.as_deref(), ipas, dir.as_deref(), out)));
    }
    if let AppsCommand::Archived { ipas } = &args.command {
        return Ok(finish(crate::archived::check(ipas, out)));
    }
    let Some(device) = crate::device::pick(args.device.as_deref()) else {
        return Ok(ExitCode::FAILURE);
    };
    let result = match args.command {
        AppsCommand::List { system } => list(&device, system, out),
        AppsCommand::Install { ipas } => install(&device, &ipas, out),
        AppsCommand::Uninstall { apps, yes } => uninstall(&device, &apps, yes, out),
        AppsCommand::Backup {
            dir,
            apps,
            data_only,
            no_data,
        } => backup(&device, &dir, &apps, !data_only, !no_data, out),
        AppsCommand::RestoreData { app, dir, yes } => restore_data(&device, &app, &dir, yes, out),
        AppsCommand::Dump { dir, apps, only, tools, again, data, delete, yes } => crate::dump::kinds(&only)
            .and_then(|kinds| {
                let options = crate::dump::Options { tools: tools.as_deref(), again, data, delete, yes };
                crate::dump::dump(&device, &dir, &apps, &kinds, &options, out)
            })
            .map(|()| {
                if crate::ipas::remember(&dir) == Ok(true) {
                    crate::note!("`bt ipas list` shows this folder's IPAs from now on.");
                }
            }),
        AppsCommand::Decrypt { .. } | AppsCommand::Archived { .. } => unreachable!(),
        AppsCommand::Layout { command } => layout(&device, command, out),
    };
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

pub fn ios_major(device: &Device) -> u32 {
    device
        .session()
        .ok()
        .and_then(|mut s| s.get_value("ProductVersion").ok().flatten())
        .and_then(|v| v.as_string()?.split('.').next()?.parse().ok())
        .unwrap_or(0)
}

fn size(bytes: u64) -> String {
    crate::sync::size(bytes)
}

fn list(device: &Device, system: bool, out: &mut impl Write) -> Result<(), String> {
    let apps = Installer::connect(device)
        .map_err(fail)?
        .list(system)
        .map_err(fail)?;
    for a in &apps {
        let sharing = if a.file_sharing { ", shares files" } else { "" };
        let used = a.size.map(|s| format!(", {}", size(s))).unwrap_or_default();
        writeln!(out, "{}  {}  ({}{used}{sharing})", a.name, a.version, a.id).map_err(fail)?;
    }
    writeln!(out, "{} apps", apps.len()).map_err(fail)?;
    Ok(())
}

/// Apps matching `wanted` (bundle IDs or names, case-insensitively).
fn choose<'a>(all: &'a [App], wanted: &[String]) -> Result<Vec<&'a App>, String> {
    if wanted.is_empty() {
        return Ok(all.iter().collect());
    }
    let mut chosen = Vec::new();
    for w in wanted {
        let lower = w.to_lowercase();
        let found: Vec<&App> = all
            .iter()
            .filter(|a| a.id.to_lowercase() == lower || a.name.to_lowercase() == lower)
            .collect();
        match found.len() {
            0 => return Err(format!("no app {w:?} (see `bt apps list`)")),
            _ => chosen.extend(found),
        }
    }
    Ok(chosen)
}

fn progress_line(out: &mut impl Write, what: &str, percent: u64, status: &str) {
    let _ = write!(out, "\r  {what}: {percent:3}% {status:<30}");
    let _ = out.flush();
}

fn install(device: &Device, ipas: &[PathBuf], out: &mut impl Write) -> Result<(), String> {
    if ipas.is_empty() {
        return Err("give one or more .ipa files".into());
    }
    let mut failed = 0;
    for ipa in ipas {
        let name = ipa
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        writeln!(out, "{name}").map_err(fail)?;
        match install_one(device, ipa, out) {
            Ok(()) => writeln!(out, "\n  Installed.").map_err(fail)?,
            Err(e) => {
                failed += 1;
                writeln!(out, "\n  Not installed: {e}").map_err(fail)?;
            }
        }
    }
    if failed > 0 {
        return Err(format!("{failed} of {} weren't installed", ipas.len()));
    }
    Ok(())
}

/// Copies one IPA to the device's staging folder and installs it. A
/// jailbroken device whose installation service doesn't start (iOS 6 on
/// newer hardware) but that has SSH installs it with IPA Installer
/// Console (`installipa`) instead.
pub fn install_one(device: &Device, ipa: &Path, out: &mut impl Write) -> Result<(), String> {
    match install_staged(device, ipa, out) {
        Err(e) if service_failed(&e) && crate::ssh::available(device) => {
            writeln!(out, "\n  The installation service doesn't start; using SSH.").map_err(fail)?;
            install_over_ssh(device, ipa, out)
        }
        other => other,
    }
}

/// Whether an error says a service on the device didn't start.
fn service_failed(e: &str) -> bool {
    e.contains("StartService") || e.contains("CheckinTimeout")
}

fn install_staged(device: &Device, ipa: &Path, out: &mut impl Write) -> Result<(), String> {
    let mut afc = Afc::new(
        device
            .start_service(bettertunes_device::afc::SERVICE)
            .map_err(fail)?,
    );
    if afc.file_info(STAGING).map_err(fail)?.is_none() {
        afc.make_dir(STAGING).map_err(fail)?;
    }
    let staged = format!("{STAGING}/bt-{}.ipa", std::process::id());
    let result = (|| -> Result<(), String> {
        let file = std::fs::File::open(ipa).map_err(fail)?;
        let len = file.metadata().map_err(fail)?.len();
        write!(out, "  Copying {}...", size(len)).map_err(fail)?;
        out.flush().map_err(fail)?;
        let written = afc
            .write_file(&staged, io::BufReader::new(file))
            .map_err(fail)?;
        writeln!(out).map_err(fail)?;
        if written != len {
            return Err(format!("copied {written} of {len} bytes"));
        }
        Installer::connect(device)
            .map_err(fail)?
            .install(&staged, |p, s| progress_line(out, "Installing", p, s))
            .map_err(fail)
    })();
    let _ = afc.remove(&staged);
    result
}

/// Shell lines that stop when IPA Installer Console isn't on the device.
const NEED_INSTALLIPA: &str = "command -v installipa >/dev/null || \
     { echo 'IPA Installer Console (com.autopear.installipa) is needed on the device: install it from Cydia' >&2; exit 3; }\n";

fn install_over_ssh(device: &Device, ipa: &Path, out: &mut impl Write) -> Result<(), String> {
    let len = std::fs::metadata(ipa).map_err(fail)?.len();
    write!(out, "  Copying {} over SSH and installing with installipa...", size(len)).map_err(fail)?;
    out.flush().map_err(fail)?;
    let archive = crate::ssh::tar(&[("app.ipa".into(), ipa)])?;
    // installipa's exit status says nothing (1 after a good install with
    // -q): its "installed ... successfully" line does.
    let script = format!(
        "{NEED_INSTALLIPA}\
         d=/tmp/bt-ipa.$$; rm -rf $d; mkdir -p $d && cd $d && tar xf - || exit 1\n\
         out=$(installipa -f app.ipa 2>&1); echo \"$out\" | grep -E 'rror|ailed' >&2\n\
         echo \"$out\" | grep -q 'successfully'; status=$?\n\
         cd / && rm -rf $d\n\
         exit $status\n"
    );
    match crate::ssh::run(device, &script, Some(archive))? {
        0 => Ok(()),
        code => Err(format!("installipa failed ({code})")),
    }
}

/// `restore-data` over SSH: the folder unpacked into the app's container
/// (found with installipa), owned by mobile.
fn restore_data_over_ssh(
    device: &Device,
    wanted: &str,
    dir: &Path,
    yes: bool,
    out: &mut impl Write,
) -> Result<(), String> {
    // A bundle ID as given, or the one the backup's metadata names.
    let id = if wanted.contains('.') && !wanted.contains(' ') {
        wanted.to_owned()
    } else {
        plist::from_file::<_, plist::Dictionary>(dir.join("iTunesMetadata.plist"))
            .ok()
            .and_then(|d| d.get("softwareVersionBundleId").and_then(|v| v.as_string()).map(str::to_owned))
            .ok_or("give the app's bundle ID (the installation service doesn't start here, so names can't be looked up)")?
    };
    if !id.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) {
        return Err(format!("{id}: not a bundle ID"));
    }
    if !confirm(
        &format!(
            "Copy {} into {id}'s data, replacing files of the same name? Close the app first",
            dir.display()
        ),
        yes,
    )? {
        return Ok(());
    }
    let mut files = Vec::new();
    fn walk(dir: &Path, base: &Path, out: &mut Vec<(String, PathBuf)>) {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, base, out);
                } else {
                    let rel = p.strip_prefix(base).unwrap_or(&p).to_string_lossy().into_owned();
                    out.push((rel, p));
                }
            }
        }
    }
    walk(dir, dir, &mut files);
    let mut tar = bettertunes_core::dpkg::Tar::new(Vec::new());
    for (rel, path) in &files {
        let data = std::fs::read(path).map_err(fail)?;
        tar.append(rel, bettertunes_core::dpkg::TarKind::File(&data), 0o644, (501, 501), 0)
            .map_err(fail)?;
    }
    let archive = tar.finish().map_err(fail)?;
    let script = format!(
        "{NEED_INSTALLIPA}\
         c=$(installipa -i {id} 2>/dev/null | sed -n 's/^Data: //p')\n\
         [ -n \"$c\" ] && [ -d \"$c\" ] || {{ echo '{id} is not installed' >&2; exit 4; }}\n\
         cd \"$c\" && tar xf - && chown -R mobile:mobile \"$c\"\n",
    );
    match crate::ssh::run(device, &script, Some(archive))? {
        0 => {
            writeln!(out, "Put back {} files into {id}'s data.", files.len()).map_err(fail)?;
            Ok(())
        }
        code => Err(format!("couldn't put the data back ({code})")),
    }
}

fn layout(device: &Device, command: LayoutCommand, out: &mut impl Write) -> Result<(), String> {
    let (pages, yes, source) = match command {
        LayoutCommand::Save { file } => {
            let pages = read_layout(device)?;
            plist::to_file_xml(&file, &Value::Array(pages.clone())).map_err(fail)?;
            writeln!(
                out,
                "Saved {} pages, {} apps, to {}.",
                pages.len(),
                springboard::apps_in(&pages).len(),
                file.display()
            )
            .map_err(fail)?;
            return Ok(());
        }
        LayoutCommand::Load { file, yes } => {
            let pages = match plist::from_file::<_, Value>(&file).map_err(fail)? {
                Value::Array(p) => p,
                _ => return Err(format!("{}: not a saved layout", file.display())),
            };
            (pages, yes, file.display().to_string())
        }
        LayoutCommand::Copy { from, yes } => {
            let other = bettertunes_device::find_devices(|_| {})
                .into_iter()
                .find(|d| d.udid.starts_with(&from) && d.udid != device.udid)
                .ok_or_else(|| format!("no other device {from} connected"))?;
            let pages = read_layout(&other)?;
            (pages, yes, format!("device {}", other.udid))
        }
    };
    let current = read_layout(device)?;
    let have: HashSet<String> = springboard::apps_in(&current).into_iter().collect();
    let wanted = springboard::apps_in(&pages);
    // Worked on as iOS 4 and later lay pages out (a list of items each),
    // then put the device's way: rows of four on iPhone OS 3.
    let arranged = only_apps(&flat_pages(&pages), &have);
    let arranged = if is_grid(&current) { grid_pages(&arranged) } else { arranged };
    let kept = springboard::apps_in(&arranged).len();
    let missing = wanted.len() - kept;
    let extra = have.len().saturating_sub(kept);
    writeln!(
        out,
        "Arrange the home screen like {source}: {kept} apps placed{}{}.",
        if missing > 0 { format!(", {missing} it doesn't have left out") } else { String::new() },
        if extra > 0 { format!(", {extra} of its own at the end") } else { String::new() },
    )
    .map_err(fail)?;
    if !confirm("Go ahead?", yes)? {
        writeln!(out, "Nothing changed.").map_err(fail)?;
        return Ok(());
    }
    // The layout as it was, to go back to with `load`.
    let dir = bettertunes_core::profile::data_dir()
        .map_err(fail)?
        .join("backups")
        .join(&device.udid);
    std::fs::create_dir_all(&dir).map_err(fail)?;
    let saved = dir.join(format!("layout-{}.plist", crate::device::timestamp()));
    plist::to_file_xml(&saved, &Value::Array(current)).map_err(fail)?;
    match springboard::set_icon_state(device, &arranged) {
        Err(e) if service_failed(&e.to_string()) && crate::ssh::available(device) => {
            writeln!(out, "SpringBoard's service doesn't start; writing its layout file over SSH.")
                .map_err(fail)?;
            layout_over_ssh(device, &arranged)?;
        }
        other => other.map_err(fail)?,
    }
    writeln!(out, "Done. The layout it had is saved in {}.", saved.display()).map_err(fail)?;
    Ok(())
}

/// `layout save` and `layout load`, for `bt backup` and `bt restore`.
pub fn save_layout(device: &Device, file: &Path, out: &mut impl Write) -> Result<(), String> {
    layout(device, LayoutCommand::Save { file: file.to_path_buf() }, out)
}

pub fn load_layout(device: &Device, file: &Path, yes: bool, out: &mut impl Write) -> Result<(), String> {
    layout(device, LayoutCommand::Load { file: file.to_path_buf(), yes }, out)
}

/// The layout through SpringBoard's service, or from its layout file over
/// SSH when the service doesn't start.
fn read_layout(device: &Device) -> Result<Vec<Value>, String> {
    match springboard::icon_state(device) {
        Err(e) if service_failed(&e.to_string()) && crate::ssh::available(device) => {
            let (code, data) =
                crate::ssh::output(device, "cat /var/mobile/Library/SpringBoard/IconState.plist")?;
            if code != 0 {
                return Err(format!("couldn't read the layout file ({code})"));
            }
            let file = Value::from_reader(std::io::Cursor::new(data)).map_err(fail)?;
            Ok(pages_from_file(&file))
        }
        other => other.map_err(fail),
    }
}

/// SpringBoard's layout file as the service's pages: apps as dictionaries
/// with their bundle ID, folders kept.
fn pages_from_file(file: &Value) -> Vec<Value> {
    fn items(list: &[Value]) -> Vec<Value> {
        list.iter()
            .filter_map(|item| match item {
                Value::String(id) => {
                    let mut d = plist::Dictionary::new();
                    d.insert("displayIdentifier".into(), id.as_str().into());
                    d.insert("bundleIdentifier".into(), id.as_str().into());
                    Some(Value::Dictionary(d))
                }
                Value::Dictionary(f) => {
                    let mut f = f.clone();
                    if let Some(Value::Array(lists)) = f.get("iconLists").cloned() {
                        let lists = lists
                            .iter()
                            .map(|l| Value::Array(items(l.as_array().map(Vec::as_slice).unwrap_or_default())))
                            .collect();
                        f.insert("iconLists".into(), Value::Array(lists));
                    }
                    Some(Value::Dictionary(f))
                }
                _ => None,
            })
            .collect()
    }
    let Some(d) = file.as_dictionary() else {
        return Vec::new();
    };
    let list = |v: Option<&Value>| Value::Array(items(v.and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default()));
    let mut pages = vec![list(d.get("buttonBar"))];
    if let Some(Value::Array(lists)) = d.get("iconLists") {
        pages.extend(lists.iter().map(|l| list(Some(l))));
    }
    pages
}

/// SpringBoard's own layout file (iOS 4 to 6): the dock as `buttonBar`,
/// pages as `iconLists`, each a list of bundle IDs and folders.
fn icon_state_file(pages: &[Value]) -> Value {
    fn items(list: &[Value]) -> Vec<Value> {
        list.iter()
            .filter_map(|item| {
                let d = item.as_dictionary()?;
                if let Some(Value::Array(lists)) = d.get("iconLists") {
                    let mut f = plist::Dictionary::new();
                    f.insert(
                        "displayName".into(),
                        d.get("displayName").cloned().unwrap_or_else(|| "".into()),
                    );
                    f.insert("listType".into(), "folder".into());
                    f.insert(
                        "iconLists".into(),
                        Value::Array(
                            lists
                                .iter()
                                .map(|l| Value::Array(items(l.as_array().map(Vec::as_slice).unwrap_or_default())))
                                .collect(),
                        ),
                    );
                    return Some(Value::Dictionary(f));
                }
                springboard::apps_in(std::slice::from_ref(item))
                    .into_iter()
                    .next()
                    .map(Value::from)
            })
            .collect()
    }
    let list = |p: &Value| Value::Array(items(p.as_array().map(Vec::as_slice).unwrap_or_default()));
    let mut d = plist::Dictionary::new();
    d.insert(
        "buttonBar".into(),
        pages.first().map(list).unwrap_or_else(|| Value::Array(Vec::new())),
    );
    d.insert(
        "iconLists".into(),
        Value::Array(pages.iter().skip(1).map(list).collect()),
    );
    Value::Dictionary(d)
}

/// Arranges the home screen by writing SpringBoard's layout file over SSH
/// and respringing, for a device whose SpringBoard service doesn't start.
fn layout_over_ssh(device: &Device, pages: &[Value]) -> Result<(), String> {
    let mut data = Vec::new();
    icon_state_file(pages).to_writer_xml(&mut data).map_err(fail)?;
    let mut tar = bettertunes_core::dpkg::Tar::new(Vec::new());
    tar.append("IconState.plist", bettertunes_core::dpkg::TarKind::File(&data), 0o644, (501, 501), 0)
        .map_err(fail)?;
    let archive = tar.finish().map_err(fail)?;
    let script = "set -e\n\
                  d=/var/mobile/Library/SpringBoard; cd $d\n\
                  tar xf -\n\
                  chown mobile:mobile IconState.plist; chmod 644 IconState.plist\n\
                  rm -f DesiredIconState.plist\n\
                  killall -9 SpringBoard\n";
    match crate::ssh::run(device, script, Some(archive))? {
        0 => Ok(()),
        code => Err(format!("couldn't write the layout ({code})")),
    }
}

/// The layout with only the apps in `have`; folders and pages left empty
/// are dropped (the dock stays, even empty).
/// Whether a layout has its pages in rows, as iPhone OS 3 does: each page
/// a list of rows of four, empty places `false`, the dock one row.
fn is_grid(pages: &[Value]) -> bool {
    pages.iter().any(|p| p.as_array().and_then(|items| items.first()).is_some_and(|i| i.as_array().is_some()))
}

/// Pages as lists of items, from rows or not, without empty places.
fn flat_pages(pages: &[Value]) -> Vec<Value> {
    fn items(v: &Value, out: &mut Vec<Value>) {
        match v {
            Value::Array(rows) => rows.iter().for_each(|r| items(r, out)),
            Value::Dictionary(_) => out.push(v.clone()),
            _ => {}
        }
    }
    pages
        .iter()
        .map(|p| {
            let mut out = Vec::new();
            p.as_array().into_iter().flatten().for_each(|i| items(i, &mut out));
            Value::Array(out)
        })
        .collect()
}

/// Flat pages in rows of four, as iPhone OS 3 has them: folders (which it
/// doesn't have) opened out where they were, at most four in the dock (the
/// rest go to the first page) and sixteen to a page (the rest onto new
/// pages after it).
fn grid_pages(pages: &[Value]) -> Vec<Value> {
    /// The apps in these items, folders' apps where the folder was.
    fn apps(items: &[Value]) -> Vec<Value> {
        let mut out = Vec::new();
        for i in items {
            match i {
                Value::Array(list) => out.extend(apps(list)),
                Value::Dictionary(d) => match d.get("iconLists") {
                    Some(Value::Array(lists)) => out.extend(apps(lists)),
                    _ => out.push(i.clone()),
                },
                _ => {}
            }
        }
        out
    }
    let rows = |items: &[Value], count: usize| -> Value {
        let mut rows = Vec::new();
        for r in 0..count {
            let row: Vec<Value> = (0..4)
                .map(|c| items.get(r * 4 + c).cloned().unwrap_or(Value::Boolean(false)))
                .collect();
            rows.push(Value::Array(row));
        }
        Value::Array(rows)
    };
    let mut lists: Vec<Vec<Value>> = pages.iter().map(|p| apps(p.as_array().map(Vec::as_slice).unwrap_or_default())).collect();
    if lists.is_empty() {
        lists.push(Vec::new());
    }
    let mut dock = lists.remove(0);
    let spill = if dock.len() > 4 { dock.split_off(4) } else { Vec::new() };
    if !spill.is_empty() {
        if lists.is_empty() {
            lists.push(Vec::new());
        }
        lists[0].splice(0..0, spill);
    }
    let mut out = vec![rows(&dock, 1)];
    for page in lists {
        for chunk in page.chunks(16) {
            out.push(rows(chunk, 4));
        }
    }
    out
}

fn only_apps(pages: &[Value], have: &HashSet<String>) -> Vec<Value> {
    fn keep(items: &[Value], have: &HashSet<String>) -> Vec<Value> {
        items
            .iter()
            .filter_map(|item| {
                let d = item.as_dictionary()?;
                if let Some(Value::Array(lists)) = d.get("iconLists") {
                    let lists: Vec<Value> = lists
                        .iter()
                        .filter_map(|l| {
                            let kept = keep(l.as_array()?, have);
                            (!kept.is_empty()).then_some(Value::Array(kept))
                        })
                        .collect();
                    if lists.is_empty() {
                        return None;
                    }
                    let mut d = d.clone();
                    d.insert("iconLists".into(), Value::Array(lists));
                    return Some(Value::Dictionary(d));
                }
                let id = springboard::apps_in(std::slice::from_ref(item));
                id.first().filter(|id| have.contains(*id))?;
                Some(item.clone())
            })
            .collect()
    }
    pages
        .iter()
        .enumerate()
        .filter_map(|(i, page)| {
            let kept = keep(page.as_array().map(Vec::as_slice).unwrap_or_default(), have);
            (i == 0 || !kept.is_empty()).then_some(Value::Array(kept))
        })
        .collect()
}

pub fn confirm(prompt: &str, yes: bool) -> Result<bool, String> {
    if yes {
        return Ok(true);
    }
    crate::host::get()
        .confirm(prompt, false)
        .map_err(fail)?
        .ok_or_else(|| format!("{prompt} (pass --yes to go ahead without a terminal)"))
}

fn uninstall(
    device: &Device,
    wanted: &[String],
    yes: bool,
    out: &mut impl Write,
) -> Result<(), String> {
    if wanted.is_empty() {
        return Err("name the apps to remove".into());
    }
    let all = Installer::connect(device)
        .map_err(fail)?
        .list(false)
        .map_err(fail)?;
    let chosen = choose(&all, wanted)?;
    for a in &chosen {
        writeln!(out, "  {} ({})", a.name, a.id).map_err(fail)?;
    }
    if !confirm(
        &format!(
            "Remove these {} apps and their data from the device?",
            chosen.len()
        ),
        yes,
    )? {
        return Ok(());
    }
    for a in chosen {
        Installer::connect(device)
            .map_err(fail)?
            .uninstall(&a.id, |p, s| progress_line(out, &a.name, p, s))
            .map_err(fail)?;
        writeln!(out, "\r  Removed {}.{:30}", a.name, "").map_err(fail)?;
    }
    Ok(())
}

/// A name safe for files: "Name 1.2 (com.example.app)".
fn file_name(a: &App, with_version: bool) -> String {
    file_name_of(&a.name, if with_version { &a.version } else { "" }, &a.id)
}

/// "Name 1.2 (bundle.id)", safe as a file name; without the version when
/// it's empty.
pub fn file_name_of(name: &str, version: &str, id: &str) -> String {
    let clean = |s: &str| s.replace(['/', ':', '\\'], "-");
    if version.is_empty() {
        format!("{} ({})", clean(name), clean(id))
    } else {
        format!("{} {} ({})", clean(name), clean(version), clean(id))
    }
}

/// What was copied off the device, and what it wouldn't give out.
#[derive(Debug, Default)]
struct Downloaded {
    files: usize,
    bytes: u64,
    /// Paths (below the copied folder) the device refused to read.
    refused: Vec<String>,
}

/// Whether app data backups keep the apps' caches (`bt backup everything`):
/// iOS leaves them out of its own backups, but for an old app whose
/// servers are gone the cache can hold what it downloaded and can't again
/// (Club Penguin kept 195 MB of its game there).
static KEEP_CACHES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn keep_caches(on: bool) {
    KEEP_CACHES.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Copies a folder off the device into `dest`, skipping caches. Files and
/// folders the device won't give out are skipped and listed; anything else
/// going wrong (the connection, the disk here) stops the copy.
fn download_tree(afc: &mut Afc, root: &str, dest: &Path) -> Result<Downloaded, String> {
    let mut got = Downloaded::default();
    // Also the links to system-wide preferences that iOS 6 and earlier put
    // in every app's folder, which the device won't read through and makes
    // again for each app.
    let caches = KEEP_CACHES.load(std::sync::atomic::Ordering::Relaxed);
    let skip = |rel: &str| {
        rel.starts_with("tmp")
            || (!caches && rel.starts_with("Library/Caches"))
            || rel.contains("/.com.apple.mobile_container_manager")
            || rel == "Library/Preferences/.GlobalPreferences.plist"
            || rel == "Library/Preferences/com.apple.PeoplePicker.plist"
    };
    let relative = |path: &str| {
        path.strip_prefix(root)
            .unwrap_or(path)
            .trim_start_matches('/')
            .to_owned()
    };
    let (entries, refused) = afc.walk_lenient(root).map_err(fail)?;
    got.refused = refused
        .iter()
        .map(|p| relative(p))
        .filter(|rel| !skip(rel))
        .collect();
    for e in entries {
        let Some(len) = e.size else { continue };
        let rel = relative(&e.path);
        if rel.is_empty() || skip(&rel) || rel.ends_with(".app") || rel.contains(".app/") {
            continue;
        }
        let data = match afc.read_file(&e.path) {
            Ok(data) => data,
            Err(bettertunes_device::Error::Refused(_)) => {
                got.refused.push(rel);
                continue;
            }
            Err(e) => return Err(e.to_string()),
        };
        let target = dest.join(&rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(fail)?;
        }
        std::fs::write(&target, &data).map_err(fail)?;
        got.files += 1;
        got.bytes += len;
    }
    Ok(got)
}

/// The app's data: house arrest's container, its Documents for apps that
/// share files, or afc2.
fn backup_data(
    device: &Device,
    a: &App,
    dest: &Path,
) -> Result<(Downloaded, &'static str), String> {
    match apps::container(device, &a.id, false) {
        Ok(mut afc) => Ok((download_tree(&mut afc, "/", dest)?, "container")),
        Err(e) => {
            if a.file_sharing {
                if let Ok(mut afc) = apps::container(device, &a.id, true) {
                    let got = download_tree(&mut afc, "/Documents", &dest.join("Documents"))?;
                    return Ok((got, "Documents only"));
                }
            }
            if let (Ok(mut afc), Some(c)) = (crate::afc2::root_filesystem(device), a.container.as_deref())
            {
                return Ok((download_tree(&mut afc, c, dest)?, "container, through afc2"));
            }
            Err(e.to_string())
        }
    }
}

/// The app as an IPA: Archive on iOS 6 and older, else zipped from afc2.
fn backup_ipa(
    device: &Device,
    a: &App,
    major: u32,
    dest: &Path,
    out: &mut impl Write,
) -> Result<u64, String> {
    if (1..7).contains(&major) {
        let mut installer = Installer::connect(device).map_err(fail)?;
        let packed = installer.archive(&a.id, false, |p, s| progress_line(out, "Packing", p, s));
        if let Err(e) = packed {
            // One left from an interrupted backup (maybe half made): it's
            // removed and the app packed again.
            if !e.to_string().contains("AlreadyArchived") {
                return Err(e.to_string());
            }
            let mut installer = Installer::connect(device).map_err(fail)?;
            installer.remove_archive(&a.id).map_err(fail)?;
            installer
                .archive(&a.id, false, |p, s| progress_line(out, "Packing", p, s))
                .map_err(fail)?;
        }
        let mut afc = Afc::new(
            device
                .start_service(bettertunes_device::afc::SERVICE)
                .map_err(fail)?,
        );
        let path = format!("/ApplicationArchives/{}.zip", a.id);
        let data = afc.read_file(&path).map_err(fail)?;
        std::fs::write(dest, &data).map_err(fail)?;
        let _ = Installer::connect(device).and_then(|mut i| i.remove_archive(&a.id));
        let _ = afc.remove(&path);
        return Ok(data.len() as u64);
    }
    let mut afc = crate::afc2::root_filesystem(device).map_err(|_| {
        "iOS 7 and later only give out an app through a jailbreak's afc2".to_string()
    })?;
    let bundle = a
        .path
        .as_deref()
        .ok_or("the device didn't say where the app is")?;
    zip_bundle(&mut afc, bundle, dest)
}

/// Zips an app bundle (and the iTunesMetadata.plist beside it) into an IPA:
/// `Payload/X.app/...`.
fn zip_bundle(afc: &mut Afc, bundle: &str, dest: &Path) -> Result<u64, String> {
    use zip::write::SimpleFileOptions;
    let app_dir = bundle.rsplit('/').next().unwrap_or("App.app");
    let parent = bundle.rsplit_once('/').map_or("", |(p, _)| p);
    let tmp = dest.with_extension("part");
    let file = std::fs::File::create(&tmp).map_err(fail)?;
    let mut zip = zip::ZipWriter::new(file);
    let options = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .large_file(true);
    for e in afc.walk(bundle).map_err(fail)? {
        let rel = e
            .path
            .strip_prefix(bundle)
            .unwrap_or(&e.path)
            .trim_start_matches('/');
        let name = if rel.is_empty() {
            format!("Payload/{app_dir}/")
        } else {
            format!("Payload/{app_dir}/{rel}")
        };
        match e.size {
            None => zip.add_directory(name, options).map_err(fail)?,
            Some(_) => {
                let data = afc.read_file(&e.path).map_err(fail)?;
                zip.start_file(name, options).map_err(fail)?;
                zip.write_all(&data).map_err(fail)?;
            }
        }
    }
    for extra in ["iTunesMetadata.plist", "iTunesArtwork"] {
        let p = format!("{parent}/{extra}");
        if let Ok(data) = afc.read_file(&p) {
            zip.start_file(extra, options).map_err(fail)?;
            zip.write_all(&data).map_err(fail)?;
        }
    }
    zip.finish().map_err(fail)?;
    std::fs::rename(&tmp, dest).map_err(fail)?;
    Ok(std::fs::metadata(dest).map_or(0, |m| m.len()))
}

pub fn backup(
    device: &Device,
    dir: &Path,
    wanted: &[String],
    ipa: bool,
    data: bool,
    out: &mut impl Write,
) -> Result<(), String> {
    let all = Installer::connect(device)
        .map_err(fail)?
        .list(false)
        .map_err(fail)?;
    let chosen = choose(&all, wanted)?;
    let major = ios_major(device);
    std::fs::create_dir_all(dir).map_err(fail)?;
    let mut problems = Vec::new();
    for a in &chosen {
        writeln!(out, "{} {} ({})", a.name, a.version, a.id).map_err(fail)?;
        if ipa {
            let dest = dir.join(format!("{}.ipa", file_name(a, true)));
            match backup_ipa(device, a, major, &dest, out) {
                Ok(n) => writeln!(out, "\r  App: {} {:30}", size(n), "").map_err(fail)?,
                Err(e) => {
                    writeln!(out, "\r  App not saved: {e}").map_err(fail)?;
                    problems.push(format!("{}: {e}", a.name));
                }
            }
        }
        if data {
            let dest = dir.join(format!("{} data", file_name(a, false)));
            match backup_data(device, a, &dest) {
                Ok((got, how)) => {
                    writeln!(
                        out,
                        "  Data: {} files, {} ({how})",
                        got.files,
                        size(got.bytes)
                    )
                    .map_err(fail)?;
                    if !got.refused.is_empty() {
                        writeln!(
                            out,
                            "  Not saved, the device wouldn't give them out: {}",
                            got.refused.join(", ")
                        )
                        .map_err(fail)?;
                        problems.push(format!(
                            "{} data: {} files or folders not saved",
                            a.name,
                            got.refused.len()
                        ));
                    }
                }
                Err(e) => {
                    writeln!(out, "  Data not saved: {e}").map_err(fail)?;
                    problems.push(format!("{} data: {e}", a.name));
                }
            }
        }
    }
    writeln!(out, "Saved to {}.", dir.display()).map_err(fail)?;
    if !problems.is_empty() {
        return Err(format!("{} items weren't saved", problems.len()));
    }
    Ok(())
}

pub fn restore_data(
    device: &Device,
    wanted: &str,
    dir: &Path,
    yes: bool,
    out: &mut impl Write,
) -> Result<(), String> {
    let listed = Installer::connect(device).and_then(|mut i| i.list(false));
    let all = match listed {
        Ok(all) => all,
        Err(e) if service_failed(&e.to_string()) && crate::ssh::available(device) => {
            return restore_data_over_ssh(device, wanted, dir, yes, out);
        }
        Err(e) => return Err(e.to_string()),
    };
    let a = *choose(&all, &[wanted.to_owned()])?
        .first()
        .ok_or("no such app")?;
    if !dir.is_dir() {
        return Err(format!("{} isn't a folder", dir.display()));
    }
    if !confirm(
        &format!(
            "Copy {} into {}'s data, replacing files of the same name? Close the app first",
            dir.display(),
            a.name
        ),
        yes,
    )? {
        return Ok(());
    }
    let (mut afc, root) = match apps::container(device, &a.id, false) {
        Ok(afc) => (afc, String::new()),
        Err(e) => match (crate::afc2::root_filesystem(device), a.container.clone()) {
            (Ok(afc), Some(c)) => (afc, c),
            _ => return Err(e.to_string()),
        },
    };
    let mut files = 0;
    fn walk(dir: &Path, base: &Path, out: &mut Vec<(String, PathBuf, bool)>) {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for e in entries.flatten() {
                let p = e.path();
                let rel = p
                    .strip_prefix(base)
                    .unwrap_or(&p)
                    .to_string_lossy()
                    .into_owned();
                if p.is_dir() {
                    out.push((rel, p.clone(), true));
                    walk(&p, base, out);
                } else {
                    out.push((rel, p, false));
                }
            }
        }
    }
    let mut entries = Vec::new();
    walk(dir, dir, &mut entries);
    for (rel, local, is_dir) in entries {
        let remote = format!("{root}/{rel}");
        if is_dir {
            if afc.file_info(&remote).map_err(fail)?.is_none() {
                afc.make_dir(&remote).map_err(fail)?;
            }
        } else {
            let data = std::fs::read(&local).map_err(fail)?;
            afc.write_file(&remote, &data[..]).map_err(fail)?;
            files += 1;
        }
    }
    writeln!(out, "Put back {files} files into {}'s data.", a.name).map_err(fail)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_file_has_dock_pages_and_folders() {
        let app = |id: &str| {
            let mut d = plist::Dictionary::new();
            d.insert("bundleIdentifier".into(), id.into());
            Value::Dictionary(d)
        };
        let mut folder = plist::Dictionary::new();
        folder.insert("displayName".into(), "Social".into());
        folder.insert("listType".into(), "folder".into());
        folder.insert("iconLists".into(), Value::Array(vec![Value::Array(vec![app("c")])]));
        let pages = vec![
            Value::Array(vec![app("a")]),
            Value::Array(vec![app("b"), Value::Dictionary(folder)]),
        ];
        let f = icon_state_file(&pages);
        // And back.
        assert_eq!(springboard::apps_in(&pages_from_file(&f)), ["a", "b", "c"]);
        let d = f.as_dictionary().unwrap();
        assert_eq!(d["buttonBar"], Value::Array(vec!["a".into()]));
        let page = d["iconLists"].as_array().unwrap()[0].as_array().unwrap();
        assert_eq!(page[0], Value::from("b"));
        let f = page[1].as_dictionary().unwrap();
        assert_eq!(f["displayName"], Value::from("Social"));
        assert_eq!(f["iconLists"], Value::Array(vec![Value::Array(vec!["c".into()])]));
    }

    #[test]
    fn layout_drops_missing_apps_and_empty_folders() {
        let app = |id: &str| {
            let mut d = plist::Dictionary::new();
            d.insert("bundleIdentifier".into(), id.into());
            Value::Dictionary(d)
        };
        let folder = |apps: Vec<Value>| {
            let mut d = plist::Dictionary::new();
            d.insert("listType".into(), "folder".into());
            d.insert("iconLists".into(), Value::Array(vec![Value::Array(apps)]));
            Value::Dictionary(d)
        };
        let pages = vec![
            Value::Array(vec![app("gone")]),
            Value::Array(vec![app("a"), folder(vec![app("gone2")])]),
            Value::Array(vec![app("gone3")]),
            Value::Array(vec![folder(vec![app("b"), app("gone4")])]),
        ];
        let have: HashSet<String> = ["a", "b"].iter().map(|s| s.to_string()).collect();
        let kept = only_apps(&pages, &have);
        assert_eq!(kept.len(), 3, "dock, page with a, page with the folder");
        assert_eq!(springboard::apps_in(&kept), ["a", "b"]);
    }

    /// iPhone OS 3's pages are rows of four with `false` for empty places
    /// (as an iPhone 3G on 3.1.3 sent them); its own layout loads back as
    /// it was, and flat ones with folders go into rows.
    #[test]
    fn layouts_in_rows() {
        use plist::Dictionary;
        let app = |id: &str| {
            let mut d = Dictionary::new();
            d.insert("bundleIdentifier".into(), id.into());
            Value::Dictionary(d)
        };
        let row = |ids: &[&str]| {
            Value::Array((0..4).map(|i| ids.get(i).map_or(Value::Boolean(false), |id| app(id))).collect())
        };
        let grid = vec![
            Value::Array(vec![row(&["p", "m"])]),
            Value::Array(vec![row(&["a", "b", "c", "d"]), row(&["e"]), row(&[]), row(&[])]),
        ];
        assert!(is_grid(&grid));
        let have: HashSet<String> = springboard::apps_in(&grid).into_iter().collect();
        let back = grid_pages(&only_apps(&flat_pages(&grid), &have));
        assert_eq!(back, grid, "its own layout comes back unchanged");

        let mut folder = Dictionary::new();
        folder.insert("listType".into(), "folder".into());
        folder.insert("iconLists".into(), Value::Array(vec![Value::Array(vec![app("c"), app("d")])]));
        let flat = vec![
            Value::Array(vec![app("p"), app("m"), app("x1"), app("x2"), app("x3")]),
            Value::Array(vec![app("a"), Value::Dictionary(folder)]),
        ];
        assert!(!is_grid(&flat));
        let g = grid_pages(&flat);
        assert_eq!(g.len(), 2);
        assert_eq!(springboard::apps_in(&g), ["p", "m", "x1", "x2", "x3", "a", "c", "d"]);
        assert_eq!(g[0].as_array().unwrap().len(), 1, "the dock is one row");
        assert_eq!(g[1].as_array().unwrap().len(), 4, "a page is four rows");
    }

    fn app(id: &str, name: &str) -> App {
        App {
            id: id.into(),
            name: name.into(),
            version: "1.2".into(),
            kind: "User".into(),
            path: None,
            container: None,
            file_sharing: false,
            size: None,
            data_size: None,
        }
    }

    #[test]
    fn chooses_apps_by_id_or_name() {
        let all = [
            app("com.example.notes", "Notes"),
            app("com.example.game", "Game"),
        ];
        let picked = choose(&all, &["game".into()]).unwrap();
        assert_eq!(picked[0].id, "com.example.game");
        assert_eq!(
            choose(&all, &["com.example.notes".into()]).unwrap().len(),
            1
        );
        assert_eq!(choose(&all, &[]).unwrap().len(), 2);
        assert!(choose(&all, &["nope".into()]).is_err());
        assert_eq!(file_name(&all[0], true), "Notes 1.2 (com.example.notes)");
        assert_eq!(file_name(&app("a.b", "A/B: C"), false), "A-B- C (a.b)");
    }

    #[test]
    fn lays_out_ipa_payloads() {
        // The IPA layout: Payload/<bundle>.app/...
        let bundle = "/var/mobile/Applications/UUID/Notes.app";
        assert_eq!(bundle.rsplit('/').next(), Some("Notes.app"));
        assert_eq!(
            bundle.rsplit_once('/').map(|(p, _)| p),
            Some("/var/mobile/Applications/UUID")
        );
    }
}
