//! `bt ipas`: the IPAs on this computer, in one list: those downloaded from
//! the App Store, those dumped off devices, and any folder added. Reading
//! hundreds of them takes a while, so what each says is kept by path, size
//! and date.

use crate::store::{self, Ipa, Target};
use bettertunes_core::profile::{self, Settings};
use clap::{Args, Subcommand};
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::UNIX_EPOCH;

fn fail(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[derive(Args)]
pub struct IpasArgs {
    #[command(subcommand)]
    command: IpasCommand,
}

#[derive(Subcommand)]
enum IpasCommand {
    /// List the IPAs: downloaded, dumped, and in the folders added.
    List {
        /// Only those with this in their name or bundle ID.
        filter: Option<String>,
    },
    /// Add IPA files (copied into betterTunes' folder) or folders of them
    /// (left where they are, and looked through each time).
    Add {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    /// Stop listing a folder; nothing in it is deleted.
    Forget { folder: PathBuf },
    /// Install IPAs, by file, name or bundle ID. Of several versions of an
    /// app it takes the newest the device runs.
    Install {
        #[arg(required = true)]
        apps: Vec<String>,
        /// UDID (or its start) of the device.
        #[arg(short, long)]
        device: Option<String>,
        /// Where there's both, take the decrypted one (needs AppSync on the
        /// device) and not the original (needs the Apple ID that got it).
        #[arg(long)]
        decrypted: bool,
    },
}

/// The IPAs, the folders added, and those of them that aren't there now.
#[derive(Default)]
pub struct Shelf {
    pub ipas: Vec<Ipa>,
    pub folders: Vec<PathBuf>,
    pub missing: Vec<PathBuf>,
}

fn collect(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = f.path();
        // Hidden ones hold downloads that aren't finished.
        if f.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("ipa")) && path.is_file() {
            out.push(path);
        } else if depth > 0 && f.file_type().is_ok_and(|t| t.is_dir()) {
            collect(&path, depth - 1, out);
        }
    }
}

type Known = BTreeMap<String, (u64, u64, Option<Ipa>)>;

pub fn shelf() -> Result<Shelf, String> {
    let folders = Settings::load().map_err(fail)?.ipa_folders;
    let mut files = Vec::new();
    collect(&store::folder()?, 6, &mut files);
    for f in &folders {
        collect(f, 6, &mut files);
    }
    files.sort();
    files.dedup();
    let cache = profile::cache_dir().map_err(fail)?.join("ipas.json");
    let known: Known = std::fs::read(&cache)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let read = bettertunes_core::par_map(&files, |path| {
        let m = std::fs::metadata(path).ok()?;
        let date = m.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs();
        let key = path.to_string_lossy().into_owned();
        let ipa = match known.get(&key) {
            Some((size, when, ipa)) if (*size, *when) == (m.len(), date) => ipa.clone(),
            _ => Ipa::read(path).ok(),
        };
        Some((key, (m.len(), date, ipa)))
    });
    let now: Known = read.into_iter().flatten().collect();
    if now != known {
        // Only a cache: without it they're read again. Each writer has a
        // file of its own.
        let tmp = cache.with_extension(format!("{}.tmp", std::process::id()));
        if let Some(d) = cache.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if std::fs::write(&tmp, serde_json::to_vec(&now).map_err(fail)?).is_ok() {
            let _ = std::fs::rename(&tmp, &cache);
        }
    }
    let mut ipas: Vec<Ipa> = now.into_values().filter_map(|(_, _, ipa)| ipa).collect();
    ipas.sort_by_cached_key(|a| (a.name.to_lowercase(), a.bundle_id.clone(), std::cmp::Reverse(store::numbers(&a.version))));
    let missing = folders.iter().filter(|f| !f.is_dir()).cloned().collect();
    Ok(Shelf { ipas, folders, missing })
}

/// Copies files into betterTunes' folder and remembers folders. Returns how
/// many files were copied and folders added.
pub fn add(paths: &[PathBuf]) -> Result<(usize, usize), String> {
    let (mut files, mut folders) = (Vec::new(), Vec::new());
    for p in paths {
        let p = std::path::absolute(p).map_err(fail)?;
        if p.is_dir() {
            folders.push(p);
        } else {
            files.push(Ipa::read(&p).map_err(|e| format!("{}: {e}", p.display()))?);
        }
    }
    let dir = store::folder()?;
    std::fs::create_dir_all(&dir).map_err(fail)?;
    for (i, ipa) in files.iter().enumerate() {
        crate::host::get().progress(crate::host::Progress::Update {
            label: "Copying".into(),
            done: i + 1,
            total: files.len(),
            detail: ipa.name.clone(),
        });
        // One that's in the folder already is listed as it is.
        if ipa.path.starts_with(&dir) {
            continue;
        }
        let stem = ipa.path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let mut to = dir.join(format!("{stem}.ipa"));
        let mut n = 2;
        while let Ok(m) = std::fs::metadata(&to) {
            if m.len() == ipa.size {
                break;
            }
            to = dir.join(format!("{stem} ({n}).ipa"));
            n += 1;
        }
        if !to.exists() {
            let tmp = dir.join(format!(".adding-{}", std::process::id()));
            let copied = std::fs::copy(&ipa.path, &tmp).and_then(|_| std::fs::rename(&tmp, &to));
            if let Err(e) = copied {
                let _ = std::fs::remove_file(&tmp);
                return Err(format!("{}: {e}", ipa.path.display()));
            }
        }
    }
    crate::host::get().progress(crate::host::Progress::End);
    let mut added = 0;
    for f in folders {
        added += usize::from(remember(&f)?);
    }
    Ok((files.len(), added))
}

/// Lists `folder`'s IPAs from now on; false if they are already.
pub fn remember(folder: &Path) -> Result<bool, String> {
    let folder = std::path::absolute(folder).map_err(fail)?;
    let mut s = Settings::load().map_err(fail)?;
    if folder.starts_with(store::folder()?) || s.ipa_folders.iter().any(|f| folder.starts_with(f)) {
        return Ok(false);
    }
    s.ipa_folders.push(folder);
    s.save().map_err(fail)?;
    Ok(true)
}

pub fn forget(folder: &Path) -> Result<(), String> {
    let folder = std::path::absolute(folder).map_err(fail)?;
    let mut s = Settings::load().map_err(fail)?;
    let before = s.ipa_folders.len();
    s.ipa_folders.retain(|f| *f != folder);
    if s.ipa_folders.len() == before {
        return Err(format!("{} isn't one of the folders added", folder.display()));
    }
    s.save().map_err(fail)
}

/// The IPAs to install for `wanted`, one for each app: the newest that
/// `target` runs; and why the others can't be.
fn pick<'a>(ipas: &'a [Ipa], target: &Target, decrypted: bool) -> (Vec<&'a Ipa>, Vec<String>) {
    let mut apps: Vec<(&str, Vec<&Ipa>)> = Vec::new();
    for i in ipas {
        match apps.iter_mut().find(|(id, _)| *id == i.bundle_id) {
            Some((_, all)) => all.push(i),
            None => apps.push((&i.bundle_id, vec![i])),
        }
    }
    let (mut chosen, mut refused) = (Vec::new(), Vec::new());
    for (_, all) in apps {
        let best = all
            .iter()
            .filter(|i| i.problem(target).is_none())
            .max_by_key(|i| (store::numbers(&i.version), (i.encrypted != Some(true)) == decrypted));
        match best {
            Some(i) => chosen.push(*i),
            None => refused.push(format!(
                "{} {}: {}",
                all[0].name,
                all[0].version,
                all[0].problem(target).unwrap_or_default()
            )),
        }
    }
    (chosen, refused)
}

fn install(wanted: &[String], device: Option<&str>, decrypted: bool, out: &mut impl Write) -> Result<(), String> {
    let mut all = None;
    let mut ipas = Vec::new();
    for w in wanted {
        let path = Path::new(w);
        if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("ipa")) {
            ipas.push(Ipa::read(path).map_err(|e| format!("{w}: {e}"))?);
            continue;
        }
        if all.is_none() {
            all = Some(shelf()?.ipas);
        }
        let low = w.to_lowercase();
        let found: Vec<Ipa> = all.iter().flatten().filter(|i| i.bundle_id.to_lowercase() == low || i.name.to_lowercase() == low).cloned().collect();
        if found.is_empty() {
            return Err(format!("no IPA of {w:?} (see `bt ipas list`)"));
        }
        ipas.extend(found);
    }
    let device = crate::device::pick(device).ok_or("no device to install on")?;
    let (chosen, refused) = pick(&ipas, &Target::of(&device)?, decrypted);
    for r in &refused {
        crate::note!("Left out: {r}");
    }
    let mut failed = refused.len();
    for (n, i) in chosen.iter().enumerate() {
        writeln!(out, "{} {} ({} of {})", i.name, i.version, n + 1, chosen.len()).map_err(fail)?;
        match crate::apps::install_one(&device, &i.path, out) {
            Ok(()) => writeln!(out, "\n  Installed.").map_err(fail)?,
            Err(e) => {
                crate::note!("{}: {e}", i.name);
                failed += 1;
            }
        }
    }
    match failed {
        0 => Ok(()),
        n => Err(format!("{n} of {} apps weren't installed", chosen.len() + refused.len())),
    }
}

pub fn run(args: IpasArgs, out: &mut impl Write) -> io::Result<ExitCode> {
    let result = (|| -> Result<(), String> {
        match args.command {
            IpasCommand::List { filter } => {
                let shelf = shelf()?;
                let filter = filter.unwrap_or_default().to_lowercase();
                let mut n = 0;
                for a in &shelf.ipas {
                    if !a.name.to_lowercase().contains(&filter) && !a.bundle_id.to_lowercase().contains(&filter) {
                        continue;
                    }
                    n += 1;
                    let needs = a.min_ios.as_ref().map(|v| format!(", iOS {v}")).unwrap_or_default();
                    let kind = if a.encrypted == Some(true) { "original" } else { "decrypted" };
                    writeln!(out, "{}  {}  ({}{needs}, {kind}, {})", a.name, a.version, a.bundle_id, crate::sync::size(a.size)).map_err(fail)?;
                    writeln!(out, "    {}", a.path.display()).map_err(fail)?;
                }
                for f in &shelf.missing {
                    crate::note!("{} isn't there now", f.display());
                }
                writeln!(out, "{n} IPAs").map_err(fail)
            }
            IpasCommand::Add { paths } => {
                let (files, folders) = add(&paths)?;
                writeln!(out, "Added {files} files and {folders} folders.").map_err(fail)
            }
            IpasCommand::Forget { folder } => {
                forget(&folder)?;
                writeln!(out, "No longer listed: {}", folder.display()).map_err(fail)
            }
            IpasCommand::Install { apps, device, decrypted } => install(&apps, device.as_deref(), decrypted, out),
        }
    })();
    Ok(match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            crate::note!("bt: {e}");
            ExitCode::FAILURE
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_newest_that_runs() {
        let ipa = |id: &str, version: &str, min: &str, encrypted: bool| Ipa {
            bundle_id: id.into(),
            name: id.into(),
            version: version.into(),
            min_ios: Some(min.into()),
            encrypted: Some(encrypted),
            ..Ipa::default()
        };
        let all = [
            ipa("a", "1.9", "3.0", true),
            ipa("a", "1.10", "4.0", true),
            ipa("a", "1.10", "4.0", false),
            ipa("a", "2.0", "9.0", true),
            ipa("b", "1.0", "12.0", true),
        ];
        let on = Target { ios: "6.1.6".into(), processor: "armv7".into() };
        let (chosen, refused) = pick(&all, &on, false);
        assert_eq!(chosen, [&all[1]]);
        assert_eq!(refused, ["b 1.0: needs iOS 12.0"]);
        assert_eq!(pick(&all, &on, true).0, [&all[2]]);
    }
}
