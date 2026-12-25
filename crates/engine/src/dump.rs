//! `bt apps dump`: installed App Store apps saved as IPAs by the tools that
//! run on the device itself, for keeping: ipainstaller (IPA Installer
//! Console) packs the app as installed, still encrypted, with its
//! iTunesMetadata (it reinstalls for the Apple ID that bought it), and
//! Clutch decrypts it (it opens anywhere with AppSync).
//!
//! On iOS 8 to 10 bt decrypts with its own helper instead (helpers/
//! fairplay.c): it has the kernel decrypt each program file in the app
//! without starting anything, so it needs little memory and one part that
//! won't load doesn't cost the whole app, as it does with Clutch. Big apps'
//! originals are copied file by file and packed here, as ipainstaller
//! packing them can freeze a device with little memory.
//!
//! On iPhone OS 3 and 4 neither tool runs (their builds are armv7, and the
//! iPhone 3G and iPod touch 2G are armv6), so bt needs neither: every
//! original is copied file by file, and its armv6 helper (helpers/
//! decrypt.c built by way of start-ios4.c) starts the app suspended and
//! reads its executable back from memory, decrypted. That gives the slice
//! the device runs, armv6 on those, which opens on every 32-bit device.
//!
//! ipainstaller and Clutch don't ship with betterTunes: bt looks for them in
//! a folder laid out like Legacy-iOS-Kit's resources/appdump (clutch13 for
//! iOS 5, clutch204 for 6 and 7, clutch for 8 to 12.0; ipainstaller_legacy up
//! to iOS 10, ipainstaller later). It copies the right ones to the device's
//! /usr/bin over SSH, under names of their own (bt-clutch, bt-ipainstaller)
//! so a packaged copy isn't overwritten. Each IPA comes back as soon as it's
//! made. Those already in the folder are skipped, so running it again saves
//! only new and updated apps; each one saved is added to manifest.tsv there
//! (with its MD5). A dropped connection is waited out.

use bettertunes_core::profile;
use bettertunes_device::apps::{App, Installer};
use bettertunes_device::Device;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};

fn fail(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// What a dump makes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// ipainstaller: the app as installed, encrypted.
    Original,
    /// Decrypted, the best way for the firmware: bt's own helpers on
    /// iPhone OS 3 and 4 and on iOS 8 to 10, else Clutch.
    Decrypted,
    /// Decrypted with Clutch, whatever the firmware.
    Clutch,
}

impl Kind {
    fn folder(self) -> &'static str {
        match self {
            Kind::Original => "original",
            Kind::Decrypted | Kind::Clutch => "decrypted",
        }
    }
    fn tool(self) -> &'static str {
        match self {
            Kind::Original => "ipainstaller",
            Kind::Decrypted => "bt-fairplay",
            Kind::Clutch => "Clutch",
        }
    }
}

/// The kinds named by tool (`ipainstaller`, `clutch`) or by what they
/// make (`original`, `decrypted`); both when none are.
pub fn kinds(only: &[String]) -> Result<Vec<Kind>, String> {
    if only.is_empty() {
        return Ok(vec![Kind::Original, Kind::Decrypted]);
    }
    let mut kinds = Vec::new();
    for name in only.iter().flat_map(|s| s.split(',')) {
        let k = match name.trim().to_ascii_lowercase().as_str() {
            "ipainstaller" | "original" | "encrypted" => Kind::Original,
            "decrypted" => Kind::Decrypted,
            "clutch" => Kind::Clutch,
            other => {
                return Err(format!(
                    "unknown kind {other:?} (original, decrypted, or clutch: decrypted with Clutch)"
                ))
            }
        };
        if !kinds.contains(&k) {
            kinds.push(k);
        }
    }
    Ok(kinds)
}

/// The folder the tools are taken from: `given`, else $BT_APPDUMP_DIR,
/// else betterTunes' data folder's appdump, else Legacy-iOS-Kit's.
fn tools_dir(given: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(dir) = given {
        return Ok(dir.to_path_buf());
    }
    let mut tried = Vec::new();
    if let Some(dir) = std::env::var_os("BT_APPDUMP_DIR") {
        tried.push(PathBuf::from(dir));
    }
    if let Ok(data) = profile::data_dir() {
        tried.push(data.join("appdump"));
    }
    if let Some(home) = std::env::var_os("HOME") {
        tried.push(Path::new(&home).join("Legacy-iOS-Kit/resources/appdump"));
    }
    tried.iter().find(|d| d.is_dir()).cloned().ok_or_else(|| {
        format!(
            "Clutch and ipainstaller aren't here: put them (named as in Legacy-iOS-Kit's \
             resources/appdump) in one of {}, or name the folder with --tools",
            tried.iter().map(|d| d.display().to_string()).collect::<Vec<_>>().join(", ")
        )
    })
}

/// The binary for this kind and iOS version, in `dir`, or why there's
/// none.
fn binary(dir: &Path, kind: Kind, major: u32) -> Result<PathBuf, String> {
    let names: &[&str] = match (kind, major) {
        (Kind::Original, 0..=10) => &["ipainstaller_legacy", "ipainstaller"],
        (Kind::Original, _) => &["ipainstaller"],
        (Kind::Clutch, 5) => &["clutch13"],
        (Kind::Clutch, 6 | 7) => &["clutch204", "clutch"],
        (Kind::Clutch, 8..=12) => &["clutch"],
        (Kind::Clutch | Kind::Decrypted, _) => {
            return Err(format!("Clutch doesn't run on iOS {major} (only 5 to 12.0)"))
        }
    };
    names
        .iter()
        .map(|n| dir.join(n))
        .find(|p| p.is_file())
        .ok_or_else(|| format!("no {} in {}", names.join(" or "), dir.display()))
}

/// One IPA to make: an app and a kind.
struct Task {
    id: String,
    name: String,
    version: String,
    kind: Kind,
    dest: PathBuf,
}

/// What came back for a task: bytes and MD5, or why not.
type Got = Result<(u64, String), String>;

/// How to dump.
#[derive(Default)]
pub struct Options<'a> {
    /// The folder with the tools (see [`tools_dir`]).
    pub tools: Option<&'a Path>,
    /// Make IPAs again even when they're there.
    pub again: bool,
    /// Save each app's data too, as `dir`/data/NAME.tar.
    pub data: bool,
    /// Remove each app from the device, with its data, once its IPAs are
    /// here and checked.
    pub delete: bool,
    /// Don't ask before removing.
    pub yes: bool,
}

/// From this size on (as installed), the app's files are copied off and
/// packed here: ipainstaller packing a big app can freeze a device with
/// little memory.
const BIG: u64 = 150_000_000;

/// Dumps the apps named in `wanted` (bundle IDs or names, done in that
/// order; all, smallest first, when empty) into `dir`/original and
/// `dir`/decrypted.
pub fn dump(
    device: &Device,
    dir: &Path,
    wanted: &[String],
    kinds: &[Kind],
    options: &Options,
    out: &mut impl Write,
) -> Result<(), String> {
    if !crate::ssh::available(device) {
        return Err("dumping apps needs SSH (OpenSSH from Cydia) on the device, and it doesn't \
                    answer on it"
            .into());
    }
    let major = crate::apps::ios_major(device);
    let version = device
        .session()
        .ok()
        .and_then(|mut s| s.get_value("ProductVersion").ok().flatten())
        .and_then(|v| v.as_string().map(str::to_owned))
        .unwrap_or_default();
    let helper = helper_for(major);
    let kinds: Vec<Kind> = kinds
        .iter()
        .map(|&k| if k == Kind::Decrypted && helper.is_none() { Kind::Clutch } else { k })
        .collect();
    if options.delete
        && !crate::apps::confirm(
            "Remove each app and its data from the device once its original and decrypted IPAs \
             are saved and checked?",
            options.yes,
        )?
    {
        return Ok(());
    }

    // The tools for this firmware.
    let mut usable = Vec::new();
    let mut files = Vec::new();
    let temp = Temp::new()?;
    if let (true, Some(h)) = (kinds.contains(&Kind::Decrypted), &helper) {
        let path = temp.0.join(h.name);
        std::fs::write(&path, h.binary).map_err(fail)?;
        files.push((h.name.to_owned(), path));
        usable.push(Kind::Decrypted);
    }
    // Before iOS 5 bt copies originals itself: ipainstaller is armv7.
    let own_originals = major <= 4;
    if own_originals && kinds.contains(&Kind::Original) {
        usable.push(Kind::Original);
    }
    let needs_tools = |k: &Kind| *k != Kind::Decrypted && !(own_originals && *k == Kind::Original);
    let tools = if kinds.iter().any(needs_tools) {
        tools_dir(options.tools)?
    } else {
        PathBuf::new()
    };
    for &kind in kinds.iter().filter(|k| needs_tools(k)) {
        match binary(&tools, kind, major) {
            Ok(path) => {
                let name = match kind {
                    Kind::Original => "bt-ipainstaller",
                    _ => "bt-clutch",
                };
                files.push((name.to_owned(), path));
                usable.push(kind);
            }
            Err(e) => writeln!(out, "No {} dumps: {e}.", kind.folder()).map_err(fail)?,
        }
    }
    if usable.is_empty() {
        return Err("no dumping tool for this device".into());
    }

    // The apps, from the installation service, or ipainstaller where it
    // doesn't start (iOS 6 userland on newer hardware).
    // Smallest first: a big one can crash a device short of memory.
    let listed = Installer::connect(device).and_then(|mut i| i.list(false)).map(|mut apps| {
        apps.sort_by_key(|a| a.size.unwrap_or(0));
        apps
    });
    let list_on_device = listed.is_err() && usable.contains(&Kind::Original);
    let refs: Vec<(String, &Path)> = files.iter().map(|(n, p)| (n.clone(), p.as_path())).collect();
    let script = format!(
        "cd /usr/bin && tar xf - >&2 && chmod 755 {} || exit 1\n{}",
        files.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(" "),
        if list_on_device { "bt-ipainstaller -l" } else { "" }
    );
    let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
    writeln!(out, "Copying {} to the device's /usr/bin...", names.join(" and ")).map_err(fail)?;
    let (code, printed) = crate::ssh::output_with(device, &script, crate::ssh::tar(&refs)?)?;
    if code != 0 {
        return Err(format!("couldn't put the tools in /usr/bin ({code}); the message is above"));
    }
    let details: Vec<App> = listed.as_ref().map(|a| a.to_vec()).unwrap_or_default();
    let detail = |id: &str| details.iter().find(|a| a.id == id);
    let apps: Vec<(String, String, String)> = match listed {
        Ok(apps) => apps.into_iter().map(|a| (a.id, a.name, a.version)).collect(),
        Err(_) if list_on_device => String::from_utf8_lossy(&printed)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.contains(' '))
            .map(|id| (id.to_owned(), id.to_owned(), String::new()))
            .collect(),
        Err(e) => return Err(format!("couldn't list the apps: {e}")),
    };
    let apps = choose(&apps, wanted)?;

    // What to make, leaving out IPAs already saved.
    // `direct`: those bt makes itself; `tasks`: those the tools make.
    let mut tasks = Vec::new();
    let mut direct = Vec::new();
    let mut kept = 0;
    for (id, name, version) in &apps {
        for &kind in &usable {
            let file = crate::apps::file_name_of(name, version, id);
            let dest = dir.join(kind.folder()).join(format!("{file}.ipa"));
            let task = Task { id: id.clone(), name: name.clone(), version: version.clone(), kind, dest };
            // One Clutch left files out of, or parts encrypted in, is redone.
            let original = dir.join("original").join(format!("{file}.ipa"));
            let redo = || kind == Kind::Decrypted && whole(&original, &task.dest, id).is_err();
            if task.dest.is_file() && !options.again && !redo() {
                kept += 1;
            } else if kind == Kind::Decrypted
                || (kind == Kind::Original
                    && detail(id).is_some_and(|a| a.path.is_some() && (own_originals || a.size.unwrap_or(0) >= BIG)))
            {
                direct.push(task);
            } else {
                tasks.push(task);
            }
        }
    }
    if kept > 0 {
        writeln!(out, "{kept} IPAs are already in {} (--again makes them anew).", dir.display())
            .map_err(fail)?;
    }
    for kind in &usable {
        std::fs::create_dir_all(dir.join(kind.folder())).map_err(fail)?;
    }

    writeln!(
        out,
        "Dumping {} IPAs from {} apps; big apps take minutes each.",
        tasks.len() + direct.len(),
        apps.len()
    )
    .map_err(fail)?;
    let manifest = dir.join("manifest.tsv");
    let total = tasks.len() + direct.len();
    // What wasn't saved: the IPA (or data) it was for, and why.
    let mut failed: Vec<(PathBuf, String)> = Vec::new();
    // A dropped connection (a crash, a reboot, a cable) doesn't end the
    // run: the app it happened on goes to the back of the queue for one
    // more try, and the rest carry on once SSH answers again.
    let mut dropped: Vec<PathBuf> = Vec::new();
    let mut reconnected: Option<Device> = None;
    while !tasks.is_empty() {
        let current = reconnected.as_ref().unwrap_or(device);
        let date = crate::device::timestamp();
        let lines: Vec<String> = tasks
            .iter()
            .map(|t| {
                format!(
                    "{date}\t{}\t{version}\t{}\t{}\t{}\t{}\t{}",
                    device.udid,
                    t.id,
                    t.name.replace('\t', " "),
                    t.version,
                    t.kind.tool(),
                    t.dest.strip_prefix(dir).unwrap_or(&t.dest).display()
                )
            })
            .collect();
        let dests: Vec<PathBuf> = tasks.iter().map(|t| t.dest.clone()).collect();
        let (results, got) = std::sync::mpsc::channel();
        let record = manifest.clone();
        let script = device_script(&tasks, major);
        let ended = crate::ssh::stream(current, &script, Vec::new(), move |r| {
            receive(r, &dests, &mut |i, result| {
                match &result {
                    Ok((n, _)) => crate::note!("  Saved {} ({})", dests[i].display(), crate::sync::size(*n)),
                    Err(e) => crate::note!("  Not saved: {e}"),
                }
                // Recorded as each comes, so nothing saved goes unlisted.
                let result = result.and_then(|(bytes, md5)| {
                    add_line(&record, &format!("{}\t{bytes}\t{md5}", lines[i]))
                });
                let _ = results.send(result);
            });
        });
        let got: Vec<Result<(), String>> = got.try_iter().collect();
        let mut rest = tasks.split_off(got.len().min(tasks.len()));
        for (t, result) in tasks.iter().zip(got) {
            if let Err(e) = result {
                failed.push((t.dest.clone(), format!("{} ({}): {e}", t.name, t.kind.tool())));
            }
        }
        // An original ipainstaller dropped the connection on is copied
        // file by file instead.
        if rest.first().is_some_and(|t| t.kind == Kind::Original && detail(&t.id).is_some_and(|a| a.path.is_some())) {
            let t = rest.remove(0);
            writeln!(out, "The connection dropped during {}; its files will be copied instead.", t.name)
                .map_err(fail)?;
            direct.insert(0, t);
            tasks = rest;
            reconnected = Some(wait_for_ssh(&device.udid, out).ok_or(GONE)?);
            continue;
        }
        if rest.is_empty() {
            break;
        }
        let t = rest.remove(0);
        writeln!(out, "The connection dropped during {} ({}).", t.name, t.kind.tool()).map_err(fail)?;
        if dropped.contains(&t.dest) {
            failed.push((t.dest.clone(), format!("{} ({}): the connection dropped both times", t.name, t.kind.tool())));
        } else {
            dropped.push(t.dest.clone());
            rest.push(t);
        }
        tasks = rest;
        if tasks.is_empty() {
            break;
        }
        if let Err(e) = ended {
            writeln!(out, "  ({e})").map_err(fail)?;
        }
        reconnected = Some(wait_for_ssh(&device.udid, out).ok_or(GONE)?);
    }

    // Those bt makes itself, app by app: the original first, as the
    // decrypted one is made from it.
    let ldid = crate::decrypt::which("ldid");
    if ldid.is_none() && direct.iter().any(|t| t.kind == Kind::Decrypted) {
        writeln!(out, "ldid isn't installed here, so decrypted apps won't be re-signed (brew install ldid).")
            .map_err(fail)?;
    }
    for (id, name, app_version) in &apps {
        let app = detail(id);
        let file = crate::apps::file_name_of(name, app_version, id);
        let original = dir.join("original").join(format!("{file}.ipa"));
        let mut mine: Vec<&Task> = direct.iter().filter(|t| t.id == *id).collect();
        mine.sort_by_key(|t| t.kind != Kind::Original);
        for t in mine {
            let Some(app) = app else { break };
            let how = match (t.kind, &helper) {
                (Kind::Original, _) => "bt",
                (Kind::Decrypted, Some(h)) => h.name,
                _ => t.kind.tool(),
            };
            writeln!(out, "{name} {app_version}: {}", t.kind.folder()).map_err(fail)?;
            let _ = out.flush();
            let mut again = true;
            let result = loop {
                let current = reconnected.as_ref().unwrap_or(device);
                let result = match t.kind {
                    Kind::Original => copy_app(current, app, &t.dest),
                    _ if original.is_file() => match &helper {
                        Some(h) => decrypt_app(current, app, &original, &t.dest, h.run, ldid.as_deref()),
                        None => Err("no helper decrypts on this firmware".into()),
                    },
                    _ => Err("it needs the original first".into()),
                };
                if result.is_err() && again && !crate::ssh::available(current) {
                    again = false;
                    reconnected = Some(wait_for_ssh(&device.udid, out).ok_or(GONE)?);
                    continue;
                }
                break result;
            };
            match result.and_then(|()| Ok((std::fs::metadata(&t.dest).map_err(fail)?.len(), md5_of(&t.dest)?))) {
                Ok((bytes, md5)) => {
                    writeln!(out, "  Saved ({})", crate::sync::size(bytes)).map_err(fail)?;
                    let date = crate::device::timestamp();
                    let rel = t.dest.strip_prefix(dir).unwrap_or(&t.dest).display();
                    add_line(
                        &manifest,
                        &format!(
                            "{date}\t{}\t{version}\t{id}\t{}\t{app_version}\t{how}\t{rel}\t{bytes}\t{md5}",
                            device.udid,
                            name.replace('\t', " ")
                        ),
                    )?;
                }
                Err(e) => {
                    writeln!(out, "  Not saved: {e}").map_err(fail)?;
                    failed.push((t.dest.clone(), format!("{name} ({}): {e}", t.kind.folder())));
                }
            }
        }

        // Clutch finds no encrypted app to decrypt in one installed
        // decrypted (from an IPA dumped before, with AppSync), and says it
        // can't find it: its original is its decrypted IPA too.
        let decrypted = dir.join("decrypted").join(format!("{file}.ipa"));
        if failed.iter().any(|(d, _)| *d == decrypted) {
            match already_decrypted(&original, &decrypted, id) {
                Ok(None) => {}
                Ok(Some((bytes, md5))) => {
                    writeln!(
                        out,
                        "{name} {app_version}: nothing in it is encrypted (it was installed decrypted), so \
                         its original is saved as the decrypted IPA too ({})",
                        crate::sync::size(bytes)
                    )
                    .map_err(fail)?;
                    let date = crate::device::timestamp();
                    let rel = decrypted.strip_prefix(dir).unwrap_or(&decrypted).display();
                    add_line(
                        &manifest,
                        &format!(
                            "{date}\t{}\t{version}\t{id}\t{}\t{app_version}\tcopy\t{rel}\t{bytes}\t{md5}",
                            device.udid,
                            name.replace('\t', " ")
                        ),
                    )?;
                    failed.retain(|(d, _)| *d != decrypted);
                }
                Err(e) => writeln!(out, "  {name}: its original couldn't be copied as decrypted: {e}").map_err(fail)?,
            }
        }

        let Some(app) = app else { continue };
        let current = reconnected.as_ref().unwrap_or(device);
        if options.data {
            let tar = dir.join("data").join(format!("{file}.tar"));
            if let Err(e) = copy_data(current, app, &tar) {
                writeln!(out, "  {name}: data not saved: {e}").map_err(fail)?;
                failed.push((tar, format!("{name} (data): {e}")));
                continue;
            }
        }
        if options.delete {
            let good = check(&original, id)
                .map_err(|e| format!("original: {e}"))
                .and_then(|_| whole(&original, &decrypted, id).map_err(|e| format!("decrypted: {e}")));
            match good.and_then(|()| {
                Installer::connect(current).and_then(|mut i| i.uninstall(id, |_, _| ())).map_err(fail)
            }) {
                Ok(()) => writeln!(out, "  {name}: both IPAs checked; removed from the device").map_err(fail)?,
                Err(e) => writeln!(out, "  {name}: kept on the device: {e}").map_err(fail)?,
            }
        }
    }
    let saved = total - failed.len();
    writeln!(out, "Saved {saved} IPAs to {}.", dir.display()).map_err(fail)?;
    if !failed.is_empty() {
        writeln!(out, "Not dumped:").map_err(fail)?;
        for (_, f) in &failed {
            writeln!(out, "  {f}").map_err(fail)?;
        }
        return Err(format!("{} of {} IPAs weren't dumped", failed.len(), total));
    }
    Ok(())
}

const GONE: &str = "SSH didn't come back. If the device restarted, run its jailbreak app again, then \
                    this command again: it carries on from here";

/// The helper that decrypts one file on the device (helpers/fairplay.c).
const FAIRPLAY: &[u8] = include_bytes!("../helpers/bt-fairplay");

/// The one for iPhone OS 3 and 4 (helpers/decrypt.c, built for armv6):
/// it starts the app suspended and reads its executable from memory.
const SPAWNED: &[u8] = include_bytes!("../helpers/bt-decrypt-armv6");

/// A helper of bt's that decrypts on the device.
struct Helper {
    name: &'static str,
    binary: &'static [u8],
    /// Shell that decrypts the program file "$1" into "$2", its messages
    /// on standard error.
    run: &'static str,
}

/// bt's helper for this firmware, if it has one. bt-fairplay needs
/// mremap_encrypted (iOS 8) and 32-bit programs (up to iOS 10); the
/// spawning one runs on armv6, which Clutch's builds don't.
fn helper_for(major: u32) -> Option<Helper> {
    match major {
        3 | 4 => Some(Helper {
            name: "bt-decrypt",
            binary: SPAWNED,
            run: "bt-decrypt \"$1\" > \"$2\"",
        }),
        8..=10 => Some(Helper {
            name: "bt-fairplay",
            binary: FAIRPLAY,
            run: "bt-fairplay \"$1\" \"$2\" >&2",
        }),
        _ => None,
    }
}

/// A folder of our own for passing files, removed afterwards.
struct Temp(PathBuf);

impl Temp {
    fn new() -> Result<Self, String> {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("bt-dump-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(fail)?;
        Ok(Self(dir))
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn zip_options(mode: u32) -> zip::write::SimpleFileOptions {
    zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .large_file(true)
        .unix_permissions(mode)
}

/// The original without packing on the device: the app's files come as a
/// tar stream and are zipped here, laid out as ipainstaller does.
fn copy_app(device: &Device, app: &App, dest: &Path) -> Result<(), String> {
    let path = app.path.as_deref().ok_or("the device didn't say where the app is")?;
    let (folder, bundle) = path.trim_end_matches('/').rsplit_once('/').ok_or("odd app path")?;
    let q = crate::ssh::quote;
    let script = format!(
        "cd {} || exit 1; set -- {}; for f in iTunesMetadata.plist iTunesArtwork; do \
         [ -f $f ] && set -- \"$@\" $f; done; tar cf - \"$@\"",
        q(folder),
        q(bundle)
    );
    let tmp = dest.with_extension("part");
    let to = tmp.clone();
    let result = crate::ssh::stream(device, &script, Vec::new(), move |r| {
        let result = tar_to_ipa(r, &to);
        // Read to the end, so the device isn't left writing.
        let _ = std::io::copy(r, &mut std::io::sink());
        result
    });
    let result = match result {
        Ok((0, r)) => r,
        Ok((code, _)) => Err(format!("tar on the device failed ({code})")),
        Err(e) => Err(e),
    };
    finish_ipa(result, &tmp, dest, &app.id).map(|_| ())
}

/// Checks a new IPA and puts it in its place, or removes it. Returns the
/// parts still encrypted.
fn finish_ipa(result: Result<(), String>, tmp: &Path, dest: &Path, id: &str) -> Result<Vec<String>, String> {
    let checked = result.and_then(|()| check(tmp, id));
    match checked {
        Ok(left) => std::fs::rename(tmp, dest).map(|()| left).map_err(fail),
        Err(e) => {
            let _ = std::fs::remove_file(tmp);
            Err(e)
        }
    }
}

/// Turns a tar stream of `X.app` (and iTunes' files beside it) into an IPA.
fn tar_to_ipa(r: &mut dyn Read, to: &Path) -> Result<(), String> {
    let mut zip = zip::ZipWriter::new(std::fs::File::create(to).map_err(fail)?);
    let mut tar = tar::Archive::new(r);
    for entry in tar.entries().map_err(fail)? {
        let mut entry = entry.map_err(fail)?;
        let path = entry.path().map_err(fail)?.to_string_lossy().into_owned();
        let name = if path.starts_with("iTunes") { path } else { format!("Payload/{path}") };
        let mode = entry.header().mode().unwrap_or(0o644) & 0o777;
        let kind = entry.header().entry_type();
        if kind.is_dir() {
            zip.add_directory(name.trim_end_matches('/'), zip_options(mode)).map_err(fail)?;
        } else if kind.is_symlink() {
            let target = entry.link_name().map_err(fail)?.ok_or("a link without a target")?;
            zip.add_symlink(name, target.to_string_lossy(), zip_options(0o777)).map_err(fail)?;
        } else if kind.is_file() {
            zip.start_file(name, zip_options(mode)).map_err(fail)?;
            std::io::copy(&mut entry, &mut zip).map_err(fail)?;
        } else {
            // A hard link, say: better no IPA than one missing a file.
            return Err(format!("{name}: a kind of file an IPA can't hold ({kind:?})"));
        }
    }
    zip.finish().map_err(fail)?;
    Ok(())
}

/// The decrypted IPA, from the original and the installed app: every
/// encrypted program in it (the app, its frameworks and extensions) is
/// decrypted on the device, without being started. What's private to the
/// buyer (iTunesMetadata.plist, SC_Info) is left out.
fn decrypt_app(
    device: &Device,
    app: &App,
    original: &Path,
    dest: &Path,
    run: &str,
    ldid: Option<&Path>,
) -> Result<(), String> {
    let path = app.path.as_deref().ok_or("the device didn't say where the app is")?;
    let mut zip = open(original)?;
    let b = crate::decrypt::bundle(&mut zip)?;
    let (dir, executable) = folder_and_executable(&mut zip, &b)?;
    let mut parts = Vec::new();
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(fail)?;
        if let Some(data) = macho(&mut entry)? {
            if crate::decrypt::encrypted(&data) == Some(true) {
                parts.push(name_of(&entry));
            }
        }
    }
    let temp = Temp::new()?;
    let dests: Vec<PathBuf> = (0..parts.len()).map(|i| temp.0.join(i.to_string())).collect();
    if !parts.is_empty() {
        let q = crate::ssh::quote;
        let mut script = format!("{SEND}dec() {{ {run}; }}\na={}\n", q(path.trim_end_matches('/')));
        for (i, p) in parts.iter().enumerate() {
            let rel = p.strip_prefix(&dir).ok_or("a program outside the app")?;
            script += &format!("rm -f $o/x; dec \"$a\"/{} $o/x || rm -f $o/x; send {i} $o/x\n", q(rel));
        }
        script += "rm -rf $o\n";
        let to = dests.clone();
        crate::ssh::stream(device, &script, Vec::new(), move |r| receive(r, &to, &mut |_, _| ()))?;
    }

    let tmp = dest.with_extension("part");
    let result = (|| {
        let mut new = zip::ZipWriter::new(std::fs::File::create(&tmp).map_err(fail)?);
        for i in 0..zip.len() {
            let entry = zip.by_index_raw(i).map_err(fail)?;
            let name = name_of(&entry);
            if name == "iTunesMetadata.plist" || name.contains("/SC_Info/") {
                continue;
            }
            let Some(n) = parts.iter().position(|p| *p == name).filter(|n| dests[*n].is_file()) else {
                new.raw_copy_file_rename(entry, name).map_err(fail)?;
                continue;
            };
            drop(entry);
            let mut data = std::fs::read(&dests[n]).map_err(fail)?;
            // Slices for other processors that couldn't be done are dropped
            // where another was.
            if crate::decrypt::encrypted(&data) == Some(true) {
                data = crate::decrypt::plain_slices(&data).unwrap_or(data);
            }
            if let Some(ldid) = ldid {
                let mut before = Vec::new();
                zip.by_index(i).map_err(fail)?.read_to_end(&mut before).map_err(fail)?;
                let id = if same(&name, &executable) {
                    b.id.as_str()
                } else {
                    name.rsplit('/').next().unwrap_or(&name)
                };
                data = crate::decrypt::sign(ldid, id, &before, data)?;
            }
            new.start_file(name, zip_options(0o755)).map_err(fail)?;
            new.write_all(&data).map_err(fail)?;
        }
        new.finish().map_err(fail)?;
        Ok(())
    })();
    let left = finish_ipa(result, &tmp, dest, &app.id)?;
    if !left.is_empty() {
        crate::note!("  Still encrypted: {}", left.join(", "));
    }
    if !complete(&left) {
        let _ = std::fs::remove_file(dest);
        return Err(format!("couldn't decrypt {}", left.join(", ")));
    }
    Ok(())
}

/// The app's data folder as a tar file, without caches.
fn copy_data(device: &Device, app: &App, dest: &Path) -> Result<(), String> {
    let container = app.container.as_deref().ok_or("the device didn't say where its data is")?;
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).map_err(fail)?;
    }
    let tmp = dest.with_extension("part");
    let to = tmp.clone();
    // Before iOS 8 the data and the app share a folder.
    let script = format!(
        "cd {} && tar cf - --exclude='./*.app' --exclude=./Library/Caches --exclude=./tmp .",
        crate::ssh::quote(container)
    );
    let (code, copied) = crate::ssh::stream(device, &script, Vec::new(), move |r| {
        std::io::copy(r, &mut std::fs::File::create(&to)?)
    })?;
    copied.map_err(fail)?;
    if code != 0 {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("tar on the device failed ({code})"));
    }
    std::fs::rename(&tmp, dest).map_err(fail)
}

/// An entry's name. Packed on the device, IPAs don't say that names are
/// UTF-8, and the zip reader then takes accents for something else.
pub(crate) fn name_of<R: Read>(entry: &zip::read::ZipFile<'_, R>) -> String {
    String::from_utf8(entry.name_raw().to_vec()).unwrap_or_else(|_| entry.name().to_owned())
}

/// The app's folder in the IPA and its executable, as [`name_of`] has them.
/// The disk may spell an accented name in another Unicode form than
/// Info.plist, so names are compared with [`same`].
pub(crate) fn folder_and_executable(
    zip: &mut zip::ZipArchive<std::fs::File>,
    b: &crate::decrypt::Bundle,
) -> Result<(String, String), String> {
    let i = zip.index_for_name(&format!("{}Info.plist", b.dir)).ok_or("no Info.plist")?;
    let info = name_of(&zip.by_index_raw(i).map_err(fail)?);
    let dir = info.strip_suffix("Info.plist").unwrap_or(&info).to_owned();
    let executable = format!("{dir}{}", b.executable);
    Ok((dir, executable))
}

pub(crate) fn same(a: &str, b: &str) -> bool {
    use unicode_normalization::UnicodeNormalization;
    a.nfc().eq(b.nfc())
}

/// Copies the original IPA to `decrypted` when no program in it is
/// encrypted, and returns the copy's size and MD5; None when something is.
fn already_decrypted(original: &Path, decrypted: &Path, id: &str) -> Result<Option<(u64, String)>, String> {
    if !original.is_file() || !check(original, id)?.is_empty() {
        return Ok(None);
    }
    let part = decrypted.with_extension("ipa.part");
    std::fs::copy(original, &part).map_err(fail)?;
    std::fs::rename(&part, decrypted).map_err(fail)?;
    Ok(Some((std::fs::metadata(decrypted).map_err(fail)?.len(), md5_of(decrypted)?)))
}

/// Files of the original that the decrypted IPA lacks, but for those left
/// out on purpose. (Clutch leaves out Watch apps, and says so only in
/// passing.)
fn missing(original: &Path, decrypted: &Path) -> Result<Vec<String>, String> {
    let names = |p: &Path| -> Result<Vec<String>, String> {
        let mut zip = open(p)?;
        (0..zip.len()).map(|i| Ok(name_of(&zip.by_index_raw(i).map_err(fail)?))).collect()
    };
    let there: std::collections::HashSet<String> = names(decrypted)?.into_iter().collect();
    Ok(names(original)?
        .into_iter()
        .filter(|n| {
            !n.ends_with('/')
                && !n.starts_with("iTunes")
                && !["/SC_Info/", "/_CodeSignature/"].iter().any(|d| n.contains(d))
                && !there.contains(n)
        })
        .collect())
}

/// Whether the decrypted IPA is whole: every file reads back, nothing of the
/// original's is missing, and all is decrypted that can be.
fn whole(original: &Path, decrypted: &Path, id: &str) -> Result<(), String> {
    let left = check(decrypted, id)?;
    if !complete(&left) {
        return Err(format!("still encrypted: {}", left.join(", ")));
    }
    if original.is_file() {
        let missing = missing(original, decrypted)?;
        if let Some(first) = missing.first() {
            return Err(format!("{} files missing ({first}...)", missing.len()));
        }
    }
    Ok(())
}

fn open(ipa: &Path) -> Result<zip::ZipArchive<std::fs::File>, String> {
    zip::ZipArchive::new(std::fs::File::open(ipa).map_err(fail)?).map_err(fail)
}

/// The entry's bytes when it's a Mach-O; it's read to its end either way,
/// which checks its CRC.
fn macho(entry: &mut impl Read) -> Result<Option<Vec<u8>>, String> {
    let mut data = Vec::new();
    entry.by_ref().take(4).read_to_end(&mut data).map_err(fail)?;
    let magic = [[0xca, 0xfe, 0xba, 0xbe], [0xce, 0xfa, 0xed, 0xfe], [0xcf, 0xfa, 0xed, 0xfe]];
    if !magic.iter().any(|m| data == m) {
        std::io::copy(entry, &mut std::io::sink()).map_err(fail)?;
        return Ok(None);
    }
    entry.read_to_end(&mut data).map_err(fail)?;
    Ok(Some(data))
}

/// Reads all of an IPA: every file must be whole, and the app must be
/// `id` with its executable there. Returns the programs still encrypted.
fn check(ipa: &Path, id: &str) -> Result<Vec<String>, String> {
    let mut zip = open(ipa)?;
    let b = crate::decrypt::bundle(&mut zip)?;
    if b.id != id {
        return Err(format!("it holds {} instead", b.id));
    }
    let (dir, executable) = folder_and_executable(&mut zip, &b)?;
    let (mut left, mut found) = (Vec::new(), false);
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(fail)?;
        let name = name_of(&entry);
        if let Some(data) = macho(&mut entry).map_err(|e| format!("{name}: {e}"))? {
            found |= same(&name, &executable);
            if crate::decrypt::encrypted(&data) == Some(true) {
                left.push(name.strip_prefix(&dir).unwrap_or(&name).to_owned());
            }
        }
    }
    if !found {
        return Err("its executable is missing".into());
    }
    Ok(left)
}

/// Whether what's left encrypted is only Apple Watch programs, which a
/// phone or tablet can't decrypt.
fn complete(left: &[String]) -> bool {
    left.iter().all(|p| p.starts_with("Watch/") || p.contains("WatchKit"))
}

/// Adds a line to the manifest, with its header first when it's new.
fn add_line(manifest: &Path, line: &str) -> Result<(), String> {
    let new = !manifest.is_file();
    let header = "date\tdevice\tios\tbundle id\tname\tversion\ttool\tfile\tbytes\tmd5\n";
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(manifest)
        .and_then(|mut m| m.write_all(format!("{}{line}\n", if new { header } else { "" }).as_bytes()))
        .map_err(|e| format!("{}: {e}", manifest.display()))
}

/// Waits up to three minutes for the device to answer on SSH again.
fn wait_for_ssh(udid: &str, out: &mut impl Write) -> Option<Device> {
    let _ = writeln!(out, "Waiting for the device's SSH...");
    let _ = out.flush();
    for _ in 0..18 {
        std::thread::sleep(std::time::Duration::from_secs(10));
        if let Some(d) = crate::device::pick(Some(udid)) {
            if crate::ssh::available(&d) {
                return Some(d);
            }
        }
    }
    None
}

/// Apps matching `wanted` by bundle ID or name, case ignored.
fn choose(
    all: &[(String, String, String)],
    wanted: &[String],
) -> Result<Vec<(String, String, String)>, String> {
    if wanted.is_empty() {
        return Ok(all.to_vec());
    }
    let mut chosen = Vec::new();
    for w in wanted {
        let w = w.to_lowercase();
        let found: Vec<_> =
            all.iter().filter(|(id, name, _)| id.to_lowercase() == w || name.to_lowercase() == w).collect();
        if found.is_empty() {
            return Err(format!("no app {w:?} (see `bt apps list`)"));
        }
        chosen.extend(found.into_iter().cloned());
    }
    Ok(chosen)
}

/// The start of every script: its work folder, and `send TASK FILE`, which
/// writes the file to standard output as [`receive`] reads it.
///
/// The size comes from ls: some jailbreaks have only coreutils-bin, which
/// lacks wc, head and stat. A dropped session can leave its dumpers running
/// and holding memory, so they're stopped first (by hand: killall isn't
/// always there), matching the program's name only, as this script's own
/// command line has them.
const SEND: &str = "ps ax 2>/dev/null | while read -r p _ _ _ c _; do\n\
           case \"$c\" in bt-clutch|clutch|bt-ipainstaller|*/bt-clutch|*/bt-ipainstaller) kill -9 $p 2>/dev/null;; esac\n\
         done\n\
         o=/tmp/bt-dump; rm -rf $o; mkdir -p $o || exit 1\n\
         send() {\n\
           if [ -s \"$2\" ]; then\n\
             ls -ln \"$2\" | { read -r _ _ _ _ n _; printf 'BT-FILE %s %s\\n' \"$1\" \"$n\"; }; cat \"$2\"; rm -f \"$2\"\n\
           else printf 'BT-FAIL %s\\n' \"$1\"; fi\n\
         }\n";

/// The script that dumps every task in turn. Each result goes to standard
/// output as a line, `BT-FILE <task> <bytes>` and then the IPA, or
/// `BT-FAIL <task>`; the tools' own messages go to standard error, which is
/// this terminal.
fn device_script(tasks: &[Task], major: u32) -> String {
    let q = crate::ssh::quote;
    let mut s = SEND.to_owned();
    s += "original() {\n\
           rm -f $o/a.ipa; bt-ipainstaller -b \"$2\" -o $o/a.ipa 1>&2; send \"$1\" $o/a.ipa\n\
         }\n\
         decrypted() {\n\
           touch $o/mark; sleep 1; rm -f $o/c.ipa\n\
           bt-clutch $3 \"$2\" 1>&2\n\
           f=\n\
           for x in /private/var/mobile/Documents/Dumped/*.ipa /var/root/Documents/Cracked/*.ipa; do\n\
             [ -f \"$x\" ] && [ \"$x\" -nt $o/mark ] && f=$x\n\
           done\n\
           [ -n \"$f\" ] && mv \"$f\" $o/c.ipa\n\
           send \"$1\" $o/c.ipa\n\
         }\n";
    for (i, t) in tasks.iter().enumerate() {
        let what = format!("[{}/{}] {} {}: {}", i + 1, tasks.len(), t.name, t.version, t.kind.tool());
        s += &format!("echo {} >&2\n", q(&what));
        s += &match t.kind {
            Kind::Original => format!("original {i} {}\n", q(&t.id)),
            // Clutch 1.3 (iOS 5) goes by the app's name, 2.x by bundle ID.
            _ if major == 5 => format!("decrypted {i} {} ''\n", q(&t.name)),
            _ => format!("decrypted {i} {} -d\n", q(&t.id)),
        };
    }
    s += "rm -rf $o\n";
    s
}

/// Reads the script's results, writing each IPA to its task's `dests`
/// entry; hands `each` a result per task, in order, as far as they came. A
/// file cut short isn't one: the connection dropped during that task.
fn receive(r: &mut dyn Read, dests: &[PathBuf], each: &mut dyn FnMut(usize, Got)) {
    let mut next = 0;
    let mut r = BufReader::new(r);
    let mut line = String::new();
    loop {
        line.clear();
        match r.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let words: Vec<&str> = line.split_whitespace().collect();
        let task = words.get(1).and_then(|w| w.parse::<usize>().ok());
        let Some(task) = task.filter(|&t| t < dests.len()) else {
            continue;
        };
        while next < task {
            each(next, Err("no result".into()));
            next += 1;
        }
        match (words[0], words.get(2).and_then(|w| w.parse::<u64>().ok())) {
            ("BT-FILE", Some(bytes)) => {
                let mut body = (&mut r).take(bytes);
                let result = save(&mut body, bytes, &dests[task]);
                if body.limit() > 0 {
                    break;
                }
                each(task, result);
            }
            _ => each(task, Err("the tool made no IPA (its message is above)".into())),
        }
        next = task + 1;
    }
}

/// Copies `bytes` bytes to `dest` (through a .part file), with their MD5.
fn save(r: &mut impl Read, bytes: u64, dest: &Path) -> Result<(u64, String), String> {
    use md5::{Digest, Md5};
    let tmp = dest.with_extension("part");
    let mut file = std::fs::File::create(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let mut hash = Md5::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut n = 0u64;
    let mut write_err = None;
    loop {
        let k = match r.read(&mut buf) {
            Ok(0) => break,
            Ok(k) => k,
            Err(e) => return Err(e.to_string()),
        };
        // On a full disk the rest is still read, so the next result lines
        // up.
        if write_err.is_none() {
            if let Err(e) = file.write_all(&buf[..k]) {
                write_err = Some(e);
            }
        }
        hash.update(&buf[..k]);
        n += k as u64;
    }
    drop(file);
    if let Some(e) = write_err {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{}: {e}", tmp.display()));
    }
    if n < bytes {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("the connection ended after {n} of {bytes} bytes"));
    }
    std::fs::rename(&tmp, dest).map_err(fail)?;
    let md5 = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok((n, md5))
}

/// A file's MD5, in hex.
pub(crate) fn md5_of(path: &Path) -> Result<String, String> {
    use md5::{Digest, Md5};
    let mut hash = Md5::new();
    let mut file = std::fs::File::open(path).map_err(fail)?;
    std::io::copy(&mut file, &mut hash).map_err(fail)?;
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_tool_for_the_firmware() {
        let dir = std::env::temp_dir().join(format!("bt-dump-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for n in ["clutch", "clutch13", "clutch204", "ipainstaller", "ipainstaller_legacy"] {
            std::fs::write(dir.join(n), b"").unwrap();
        }
        let name = |k, v| binary(&dir, k, v).map(|p| p.file_name().unwrap().to_string_lossy().into_owned());
        assert_eq!(name(Kind::Clutch, 5).unwrap(), "clutch13");
        assert_eq!(name(Kind::Clutch, 6).unwrap(), "clutch204");
        assert_eq!(name(Kind::Clutch, 9).unwrap(), "clutch");
        assert!(name(Kind::Clutch, 13).is_err());
        assert_eq!(name(Kind::Original, 6).unwrap(), "ipainstaller_legacy");
        assert_eq!(name(Kind::Original, 11).unwrap(), "ipainstaller");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn receives_files_and_failures() {
        let dir = std::env::temp_dir().join(format!("bt-dump-recv-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dests = vec![dir.join("a.ipa"), dir.join("b.ipa"), dir.join("c.ipa")];
        let mut stream = b"BT-FILE 0 5\nhelloBT-FAIL 1\nBT-FILE 2 3\nab".to_vec();
        let mut got = Vec::new();
        receive(&mut stream.as_slice(), &dests, &mut |_, g| got.push(g));
        assert_eq!(got.len(), 2, "the file cut short is left for another try");
        assert_eq!(got[0].as_ref().unwrap().0, 5);
        assert_eq!(std::fs::read(&dests[0]).unwrap(), b"hello");
        assert!(got[1].is_err());
        assert!(!dests[2].exists());
        stream.clear();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn kinds_by_tool_or_result() {
        assert_eq!(kinds(&[]).unwrap(), vec![Kind::Original, Kind::Decrypted]);
        assert_eq!(kinds(&["clutch".into()]).unwrap(), vec![Kind::Clutch]);
        assert!(kinds(&["frida".into()]).is_err());
    }
}

#[cfg(test)]
mod script_tests {
    use super::*;

    /// The device script against stand-ins for the tools, run here.
    #[test]
    fn script_sends_what_the_tools_make() {
        let tmp = std::env::temp_dir().join(format!("bt-dump-sh-{}", std::process::id()));
        let bin = tmp.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        // ipainstaller writes its -o file; Clutch fails for "bad".
        std::fs::write(bin.join("bt-ipainstaller"), "#!/bin/sh\necho packing $2\nprintf IPA-$2 > \"$4\"\n").unwrap();
        std::fs::write(bin.join("bt-clutch"), "#!/bin/sh\necho clutch $2 >&2\nexit 1\n").unwrap();
        for f in ["bt-ipainstaller", "bt-clutch"] {
            std::process::Command::new("chmod").arg("755").arg(bin.join(f)).status().unwrap();
        }
        let task = |id: &str, kind| Task {
            id: id.into(),
            name: format!("{id} app"),
            version: "1.0".into(),
            kind,
            dest: tmp.join(format!("{id}-{kind:?}.ipa")),
        };
        let tasks = vec![task("good", Kind::Original), task("bad", Kind::Clutch), task("it's", Kind::Original)];
        let script = device_script(&tasks, 6).replace("o=/tmp/bt-dump", &format!("o={}/work", tmp.display()));
        let output = std::process::Command::new("sh")
            .arg("-c")
            .arg(&script)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .output()
            .unwrap();
        let dests: Vec<PathBuf> = tasks.iter().map(|t| t.dest.clone()).collect();
        let mut got = Vec::new();
        receive(&mut output.stdout.as_slice(), &dests, &mut |_, g| got.push(g));
        assert_eq!(got.len(), 3, "{}", String::from_utf8_lossy(&output.stderr));
        assert!(got[0].is_ok() && got[1].is_err() && got[2].is_ok());
        assert_eq!(std::fs::read(&dests[2]).unwrap(), b"IPA-it's");
        std::fs::remove_dir_all(&tmp).unwrap();
    }
}

#[cfg(test)]
mod ipa_tests {
    use super::*;

    fn macho_with(cryptid: u32) -> Vec<u8> {
        [0xfeedface_u32, 12, 9, 2, 1, 20, 0, 0x21, 20, 0x1000, 0x2000, cryptid]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect()
    }

    /// An app as the device's tar sends it, packed and checked here.
    #[test]
    fn packs_and_checks_a_copied_app() {
        let info = br#"<?xml version="1.0"?><plist version="1.0"><dict>
            <key>CFBundleIdentifier</key><string>a.b</string>
            <key>CFBundleExecutable</key><string>X</string></dict></plist>"#;
        let mut t = tar::Builder::new(Vec::new());
        let mut add = |name: &str, data: &[u8]| {
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(0o755);
            h.set_cksum();
            t.append_data(&mut h, name, data).unwrap();
        };
        add("X.app/Info.plist", info);
        add("X.app/X", &macho_with(0));
        add("X.app/Frameworks/Y.framework/Y", &macho_with(1));
        add("X.app/Watch/W.app/W", &macho_with(1));
        add("iTunesMetadata.plist", b"private");
        let data = t.into_inner().unwrap();

        let temp = Temp::new().unwrap();
        let ipa = temp.0.join("x.ipa");
        tar_to_ipa(&mut data.as_slice(), &ipa).unwrap();
        let left = check(&ipa, "a.b").unwrap();
        assert_eq!(left, ["Frameworks/Y.framework/Y", "Watch/W.app/W"]);
        assert!(!complete(&left), "a framework left encrypted isn't done");
        assert!(complete(&left[1..]), "a watch app is as good as it gets");
        assert!(check(&ipa, "c.d").is_err(), "another app");
        let names: Vec<String> = open(&ipa).unwrap().file_names().map(str::to_owned).collect();
        assert!(names.contains(&"iTunesMetadata.plist".to_owned()));

        // Info.plist's accents, the disk's (decomposed) and a name the zip
        // doesn't mark as UTF-8 are all the same app.
        assert!(same("Caf\u{e9}", "Cafe\u{301}"));
        // A decrypted copy without the Watch app isn't whole.
        let part = temp.0.join("part.ipa");
        let mut new = zip::ZipWriter::new(std::fs::File::create(&part).unwrap());
        for (n, d) in [("Payload/X.app/Info.plist", &info[..]), ("Payload/X.app/X", &macho_with(0))] {
            new.start_file(n, zip_options(0o755)).unwrap();
            new.write_all(d).unwrap();
        }
        new.finish().unwrap();
        assert_eq!(missing(&ipa, &part).unwrap().len(), 2);
        assert!(whole(&ipa, &part, "a.b").is_err());

        // Cut short inside a file. (Cut between files, only ssh's exit status
        // tells, which copy_app checks.)
        assert!(tar_to_ipa(&mut &data[..512 + 100], &ipa).is_err());
    }

    #[test]
    fn an_original_with_nothing_encrypted_is_the_decrypted_one() {
        let info = br#"<?xml version="1.0"?><plist version="1.0"><dict>
            <key>CFBundleIdentifier</key><string>a.b</string>
            <key>CFBundleExecutable</key><string>X</string></dict></plist>"#;
        let temp = Temp::new().unwrap();
        let ipa = |name: &str, framework: u32| {
            let path = temp.0.join(name);
            let mut new = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
            for (n, d) in [
                ("Payload/X.app/Info.plist", info.to_vec()),
                ("Payload/X.app/X", macho_with(0)),
                ("Payload/X.app/Frameworks/Y.framework/Y", macho_with(framework)),
            ] {
                new.start_file(n, zip_options(0o755)).unwrap();
                new.write_all(&d).unwrap();
            }
            new.finish().unwrap();
            path
        };
        let plain = ipa("plain.ipa", 0);
        let copy = temp.0.join("copy.ipa");
        let (bytes, md5) = already_decrypted(&plain, &copy, "a.b").unwrap().unwrap();
        assert_eq!(std::fs::read(&copy).unwrap(), std::fs::read(&plain).unwrap());
        assert_eq!((bytes, md5), (std::fs::metadata(&plain).unwrap().len(), md5_of(&plain).unwrap()));

        let partly = ipa("partly.ipa", 1);
        let none = temp.0.join("none.ipa");
        assert_eq!(already_decrypted(&partly, &none, "a.b").unwrap(), None, "a framework is encrypted");
        assert_eq!(already_decrypted(&temp.0.join("gone.ipa"), &none, "a.b").unwrap(), None);
        assert!(!none.exists());
        assert!(already_decrypted(&plain, &none, "c.d").is_err(), "another app");
    }
}
