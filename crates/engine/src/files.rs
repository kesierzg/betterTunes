//! `bt files`: browse and move files on an iPhone, iPad or iPod touch over
//! its file service (AFC). Three places can be opened:
//!
//! - the media area (default): what iTunes calls the device's disk, with
//!   `DCIM`, `iTunes_Control`, `Recordings`, `Books` and so on;
//! - the whole filesystem with `--root`, through a jailbreak's afc2;
//! - an app's container with `--app ID` (its Documents only, for apps
//!   that share files, on iOS 8.3 and later without afc2).
//!
//! Paths on the device are absolute or relative to the top of the place
//! opened. Copies go both ways recursively; deleting asks first.

use bettertunes_device::afc::Afc;
use bettertunes_device::Device;
use clap::{Args, Subcommand};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Args)]
pub struct FilesArgs {
    /// UDID (or its start) of the device; needed only when several are
    /// connected.
    #[arg(short, long, global = true)]
    device: Option<String>,
    /// The whole filesystem, through a jailbreak's afc2.
    #[arg(long, global = true, conflicts_with = "app")]
    root: bool,
    /// An app's container, by bundle ID (or its Documents, for apps that
    /// share files).
    #[arg(long, global = true, value_name = "BUNDLE_ID")]
    app: Option<String>,
    #[command(subcommand)]
    command: FilesCommand,
}

#[derive(Subcommand)]
enum FilesCommand {
    /// List a folder (the top without a path), with sizes and dates.
    Ls {
        path: Option<String>,
        /// Everything below it too.
        #[arg(short = 'R', long)]
        recursive: bool,
    },
    /// Copy files or folders from the device to a folder here (the
    /// current one without it).
    Get {
        #[arg(required = true)]
        paths: Vec<String>,
        #[arg(short, long, value_name = "DIR")]
        to: Option<PathBuf>,
    },
    /// Copy files or folders from here into a folder on the device.
    Put {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Folder on the device (made if missing).
        #[arg(short, long, value_name = "DIR")]
        to: String,
    },
    /// Make a folder (and the ones above it).
    Mkdir { path: String },
    /// Rename or move a file or folder.
    Mv { from: String, to: String },
    /// Delete files or folders, with everything in them.
    Rm {
        #[arg(required = true)]
        paths: Vec<String>,
        #[arg(long)]
        yes: bool,
    },
}

pub fn run(args: FilesArgs, out: &mut impl Write) -> io::Result<ExitCode> {
    let Some(device) = crate::device::pick(args.device.as_deref()) else {
        return Ok(ExitCode::FAILURE);
    };
    let result = open(&device, args.root, args.app.as_deref())
        .and_then(|(mut afc, place)| command(&mut afc, &place, args.command, args.root, out));
    match result {
        Ok(()) => Ok(ExitCode::SUCCESS),
        Err(e) => {
            crate::note!("bt: {e}");
            Ok(ExitCode::FAILURE)
        }
    }
}

/// Where paths go in the file service opened: `top` can't be climbed out
/// of (typed absolute paths start there), and relative paths start at
/// `start`.
struct Place {
    top: String,
    start: String,
}

impl Place {
    fn whole(top: &str) -> Place {
        Place {
            top: top.into(),
            start: top.into(),
        }
    }
}

/// The file service for the place asked for. An app's files come through
/// house arrest: its whole container, or for apps that share files its
/// Documents (iOS 8.3 and later open no more without afc2); else, with
/// afc2, the container on the filesystem.
fn open(device: &Device, root: bool, app: Option<&str>) -> Result<(Afc, Place), String> {
    use bettertunes_device::apps;
    if root {
        return crate::afc2::root_filesystem(device)
            .map(|afc| (afc, Place::whole("/")))
            .map_err(|e| e.to_string());
    }
    let Some(id) = app else {
        return device
            .start_service(bettertunes_device::afc::SERVICE)
            .map(|s| (Afc::new(s), Place::whole("/")))
            .map_err(|e| e.to_string());
    };
    let whole = match apps::container(device, id, false) {
        Ok(afc) => return Ok((afc, Place::whole("/"))),
        Err(e) => e,
    };
    let listed = apps::Installer::connect(device)
        .and_then(|mut i| i.list(false))
        .map_err(|e| e.to_string())?;
    let found = listed
        .iter()
        .find(|a| a.id == id || a.name.eq_ignore_ascii_case(id))
        .ok_or_else(|| format!("no app {id} on the device (see `bt apps list`)"))?;
    if found.file_sharing {
        if let Ok(afc) = apps::container(device, &found.id, true) {
            let place = Place {
                top: "/".into(),
                start: "/Documents".into(),
            };
            return Ok((afc, place));
        }
    }
    match (crate::afc2::root_filesystem(device), found.container.as_deref()) {
        (Ok(afc), Some(c)) => Ok((afc, Place::whole(c))),
        _ => Err(whole.to_string()),
    }
}

/// An entry of a folder on the device.
pub struct DirEntry {
    pub name: String,
    pub is_dir: bool,
    pub is_link: bool,
    pub size: u64,
    /// Seconds since 1970.
    pub modified: Option<u64>,
}

/// What a folder on the device holds, and its full path there. `root` and
/// `app` choose the place, as `bt files` does.
pub fn list_dir(
    device: &Device,
    root: bool,
    app: Option<&str>,
    path: &str,
) -> Result<(String, Vec<DirEntry>), String> {
    let (mut afc, place) = open(device, root, app)?;
    let dir = remote_path(&place, path);
    let mut names = afc.read_dir(&dir).map_err(|e| format!("{dir}: {e}"))?;
    names.sort_by_key(|n| n.to_lowercase());
    let mut entries = Vec::new();
    for name in names {
        // One the device won't describe is still listed.
        let info = stat(&mut afc, &join(&dir, &name)).ok().flatten();
        entries.push(DirEntry {
            is_dir: info.as_ref().is_some_and(|i| i.is_dir),
            is_link: info.as_ref().is_some_and(|i| i.is_link),
            size: info.as_ref().map_or(0, |i| i.size),
            modified: info.and_then(|i| i.modified),
            name,
        });
    }
    Ok((dir, entries))
}

fn command(
    afc: &mut Afc,
    place: &Place,
    command: FilesCommand,
    root: bool,
    out: &mut impl Write,
) -> Result<(), String> {
    let at = |p: &str| remote_path(place, p);
    let w = |e: io::Error| e.to_string();
    match command {
        FilesCommand::Ls { path, recursive } => {
            let dir = at(path.as_deref().unwrap_or(""));
            let info = stat(afc, &dir)?.ok_or_else(|| format!("{dir}: not found"))?;
            if !info.is_dir {
                writeln!(out, "{}", line(&info, &dir)).map_err(w)?;
                return Ok(());
            }
            list(afc, &dir, &dir, recursive, out)?;
        }
        FilesCommand::Get { paths, to } => {
            let dest = to.unwrap_or_else(|| PathBuf::from("."));
            std::fs::create_dir_all(&dest).map_err(w)?;
            let mut copied = (0u64, 0u64);
            for p in &paths {
                let path = at(p);
                let name = path.rsplit('/').find(|s| !s.is_empty()).unwrap_or("root");
                get(afc, &path, &dest.join(name), &mut copied, out)?;
            }
            writeln!(
                out,
                "Copied {} files ({}) to {}",
                copied.0,
                human(copied.1),
                std::fs::canonicalize(&dest).unwrap_or(dest).display()
            )
            .map_err(w)?;
        }
        FilesCommand::Put { paths, to } => {
            let dir = at(&to);
            make_dirs(afc, &dir)?;
            let mut copied = (0u64, 0u64);
            for p in &paths {
                let name = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .ok_or_else(|| format!("{}: no file name", p.display()))?;
                put(afc, p, &join(&dir, name), &mut copied, out)?;
            }
            writeln!(
                out,
                "Copied {} files ({}) to {dir}.",
                copied.0,
                human(copied.1)
            )
            .map_err(w)?;
        }
        FilesCommand::Mkdir { path } => make_dirs(afc, &at(&path))?,
        FilesCommand::Mv { from, to } => {
            let (from, mut to) = (at(&from), at(&to));
            // Into a folder that's there, as mv does.
            if stat(afc, &to)?.is_some_and(|i| i.is_dir) {
                let name = from.rsplit('/').next().unwrap_or_default();
                to = join(&to, name);
            }
            afc.rename(&from, &to).map_err(|e| format!("{from}: {e}"))?;
        }
        FilesCommand::Rm { paths, yes } => {
            let paths: Vec<String> = paths.iter().map(|p| at(p)).collect();
            for p in &paths {
                if *p == place.top {
                    return Err("won't delete the top of the device's files".into());
                }
                if stat(afc, p)?.is_none() {
                    return Err(format!("{p}: not found"));
                }
            }
            let where_ = if root {
                " from the device's own filesystem (afc2): deleting system files can stop it starting"
            } else {
                ""
            };
            let prompt = format!(
                "Delete {} with everything in {}{where_}?",
                paths.join(", "),
                if paths.len() == 1 { "it" } else { "them" }
            );
            if !crate::apps::confirm(&prompt, yes)? {
                return Ok(());
            }
            for p in &paths {
                remove_tree(afc, p)?;
            }
            writeln!(out, "Deleted {}.", paths.join(", ")).map_err(w)?;
        }
    }
    Ok(())
}

/// A device path from what the user typed: from the top of the place when
/// it starts with `/`, else from where the place starts; never above the
/// top.
fn remote_path(place: &Place, typed: &str) -> String {
    let start = place
        .start
        .strip_prefix(place.top.trim_end_matches('/'))
        .unwrap_or("");
    let joined = if typed.starts_with('/') {
        typed.to_owned()
    } else {
        format!("{start}/{typed}")
    };
    // Resolve "." and "..", and drop doubled slashes.
    let mut parts: Vec<&str> = Vec::new();
    for part in joined.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    let top = place.top.trim_end_matches('/');
    if parts.is_empty() {
        return if top.is_empty() {
            "/".into()
        } else {
            top.into()
        };
    }
    format!("{top}/{}", parts.join("/"))
}

fn join(dir: &str, name: &str) -> String {
    format!("{}/{}", dir.trim_end_matches('/'), name)
}

struct Info {
    is_dir: bool,
    is_link: bool,
    size: u64,
    /// Seconds since 1970.
    modified: Option<u64>,
}

fn stat(afc: &mut Afc, path: &str) -> Result<Option<Info>, String> {
    let info = afc.file_info(path).map_err(|e| format!("{path}: {e}"))?;
    Ok(info.map(|i| Info {
        is_dir: i.get("st_ifmt").map(String::as_str) == Some("S_IFDIR"),
        is_link: i.get("st_ifmt").map(String::as_str) == Some("S_IFLNK"),
        size: i.get("st_size").and_then(|s| s.parse().ok()).unwrap_or(0),
        modified: i
            .get("st_mtime")
            .and_then(|s| s.parse::<u64>().ok())
            .map(|ns| ns / 1_000_000_000),
    }))
}

fn line(info: &Info, name: &str) -> String {
    let date = info
        .modified
        .map(|s| {
            let (y, mo, d, h, mi, _) = crate::media::local_parts(s as f64);
            format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}")
        })
        .unwrap_or_default();
    let size = if info.is_dir {
        "-".to_owned()
    } else {
        human(info.size)
    };
    let kind = if info.is_dir {
        "/"
    } else if info.is_link {
        "@"
    } else {
        ""
    };
    format!("{size:>10}  {date:16}  {name}{kind}")
}

fn list(
    afc: &mut Afc,
    dir: &str,
    top: &str,
    recursive: bool,
    out: &mut impl Write,
) -> Result<(), String> {
    let mut names = afc.read_dir(dir).map_err(|e| format!("{dir}: {e}"))?;
    names.sort_by_key(|n| n.to_lowercase());
    for name in names {
        let path = join(dir, &name);
        let Some(info) = stat(afc, &path)? else {
            continue;
        };
        let shown = path
            .strip_prefix(top)
            .unwrap_or(&path)
            .trim_start_matches('/');
        writeln!(out, "{}", line(&info, shown)).map_err(|e| e.to_string())?;
        if recursive && info.is_dir && !info.is_link {
            list(afc, &path, top, true, out)?;
        }
    }
    Ok(())
}

fn get(
    afc: &mut Afc,
    path: &str,
    dest: &Path,
    copied: &mut (u64, u64),
    out: &mut impl Write,
) -> Result<(), String> {
    let info = stat(afc, path)?.ok_or_else(|| format!("{path}: not found"))?;
    if info.is_dir {
        std::fs::create_dir_all(dest).map_err(|e| format!("{}: {e}", dest.display()))?;
        let names = afc.read_dir(path).map_err(|e| format!("{path}: {e}"))?;
        for name in names {
            get(afc, &join(path, &name), &dest.join(&name), copied, out)?;
        }
        return Ok(());
    }
    let tmp = dest.with_extension("bt-part");
    let file = std::fs::File::create(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let n = match afc.read_file_to(path, io::BufWriter::new(file)) {
        Ok(n) => n,
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("{path}: {e}"));
        }
    };
    std::fs::rename(&tmp, dest).map_err(|e| format!("{}: {e}", dest.display()))?;
    if let Some(secs) = info.modified {
        let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        let _ = std::fs::File::options()
            .write(true)
            .open(dest)
            .and_then(|f| f.set_modified(when));
    }
    copied.0 += 1;
    copied.1 += n;
    let _ = writeln!(out, "  {path}");
    Ok(())
}

fn put(
    afc: &mut Afc,
    source: &Path,
    path: &str,
    copied: &mut (u64, u64),
    out: &mut impl Write,
) -> Result<(), String> {
    let meta = std::fs::metadata(source).map_err(|e| format!("{}: {e}", source.display()))?;
    if meta.is_dir() {
        make_dirs(afc, path)?;
        let mut entries: Vec<_> = std::fs::read_dir(source)
            .map_err(|e| format!("{}: {e}", source.display()))?
            .flatten()
            .collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let name = e.file_name();
            let Some(name) = name.to_str() else { continue };
            put(afc, &e.path(), &join(path, name), copied, out)?;
        }
        return Ok(());
    }
    let file = std::fs::File::open(source).map_err(|e| format!("{}: {e}", source.display()))?;
    let n = afc
        .write_file(path, io::BufReader::new(file))
        .map_err(|e| format!("{path}: {e}"))?;
    copied.0 += 1;
    copied.1 += n;
    let _ = writeln!(out, "  {path}");
    Ok(())
}

fn make_dirs(afc: &mut Afc, path: &str) -> Result<(), String> {
    let mut at = String::new();
    for part in path.split('/').filter(|p| !p.is_empty()) {
        at = join(&at, part);
        match stat(afc, &at)? {
            // A link (/var is one to /private/var) is gone through by the
            // device; one to a file fails on the next step instead.
            Some(i) if i.is_dir || i.is_link => {}
            Some(_) => return Err(format!("{at} is a file")),
            None => afc.make_dir(&at).map_err(|e| format!("{at}: {e}"))?,
        }
    }
    Ok(())
}

/// Deletes a file, or a folder after everything in it. Links are removed,
/// not followed.
fn remove_tree(afc: &mut Afc, path: &str) -> Result<(), String> {
    let info = stat(afc, path)?.ok_or_else(|| format!("{path}: not found"))?;
    if info.is_dir && !info.is_link {
        for name in afc.read_dir(path).map_err(|e| format!("{path}: {e}"))? {
            remove_tree(afc, &join(path, &name))?;
        }
    }
    afc.remove(path).map_err(|e| format!("{path}: {e}"))
}

/// Sizes as `ls -h` gives them: 512 B, 4.1 KB, 12 MB, 1.5 GB.
fn human(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    for unit in UNITS {
        value /= 1000.0;
        if value < 1000.0 || unit == "TB" {
            return if value < 10.0 {
                format!("{value:.1} {unit}")
            } else {
                format!("{value:.0} {unit}")
            };
        }
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_device_paths() {
        let media = Place::whole("/");
        assert_eq!(remote_path(&media, ""), "/");
        assert_eq!(remote_path(&media, "DCIM"), "/DCIM");
        assert_eq!(remote_path(&media, "DCIM/../Books/"), "/Books");
        assert_eq!(remote_path(&media, "../.."), "/");
        let docs = Place {
            top: "/".into(),
            start: "/Documents".into(),
        };
        assert_eq!(remote_path(&docs, "a.txt"), "/Documents/a.txt");
        assert_eq!(remote_path(&docs, "/Library"), "/Library");
        let app = Place::whole("/private/var/mobile/Containers/Data/Application/X");
        assert_eq!(remote_path(&app, ""), app.top);
        assert_eq!(
            remote_path(&app, "/Library"),
            format!("{}/Library", app.top)
        );
        assert_eq!(remote_path(&app, "../../.."), app.top);
        assert_eq!(join("/", "a"), "/a");
    }

    #[test]
    fn writes_sizes_for_people() {
        assert_eq!(human(512), "512 B");
        assert_eq!(human(4_100), "4.1 KB");
        assert_eq!(human(12_400_000), "12 MB");
        assert_eq!(human(1_500_000_000), "1.5 GB");
    }
}
