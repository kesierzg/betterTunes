//! `bt books`: ePub and PDF books into iBooks, over AFC.
//!
//! Books put on from a computer live in `Books/Purchases`, listed in
//! `Purchases.plist` (a `Books` array of `Name`, `Artist`, `Path` and
//! `Package Hash`, the file's MD5), the way side-loading tools have done
//! it since iOS 5 (reported working up to iOS 9; later versions are
//! untested). An ePub goes on unpacked, as a folder named like the file,
//! which iBooks 3.2 (iOS 7) and later want; a PDF as it is. iBooks reads
//! the list when it starts, so it has to be closed and opened again.
//! Books iTunes synced (`Books/Books.plist`) are listed but left alone.

use bettertunes_device::afc::{self, Afc};
use bettertunes_device::apps::Installer;
use bettertunes_device::Device;
use clap::{Args, Subcommand};
use md5::{Digest, Md5};
use plist::{Dictionary, Value};
use std::collections::HashSet;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

const PURCHASES: &str = "/Books/Purchases";
const LIST: &str = "/Books/Purchases/Purchases.plist";
const SYNCED_LISTS: [&str; 3] = [
    "/Books/Books.plist",
    "/Books/Sync/Books.plist",
    "/Books/Managed/Managed.plist",
];

#[derive(Args)]
pub struct BooksArgs {
    /// UDID (or its start) of the device; needed only when several are
    /// connected.
    #[arg(short, long, global = true)]
    device: Option<String>,
    #[command(subcommand)]
    command: BooksCommand,
}

#[derive(Subcommand)]
enum BooksCommand {
    /// List the books on the device.
    List,
    /// Put ePub and PDF files into iBooks (ones already there are left
    /// out). Close iBooks on the device first and open it afterwards.
    Add { files: Vec<PathBuf> },
    /// Take books put on by `add` (or another tool) off, by name.
    Remove {
        names: Vec<String>,
        #[arg(long)]
        yes: bool,
    },
}

fn fail(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn read_list(afc: &mut Afc, path: &str) -> Result<Vec<Dictionary>, String> {
    if afc.file_info(path).map_err(fail)?.is_none() {
        return Ok(Vec::new());
    }
    let data = afc.read_file(path).map_err(fail)?;
    let v = Value::from_reader(io::Cursor::new(data)).map_err(|e| format!("{path}: {e}"))?;
    Ok(v.as_dictionary()
        .and_then(|d| d.get("Books"))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|b| b.as_dictionary().cloned())
                .collect()
        })
        .unwrap_or_default())
}

fn write_list(afc: &mut Afc, books: Vec<Dictionary>) -> Result<(), String> {
    let mut d = Dictionary::new();
    d.insert(
        "Books".into(),
        Value::Array(books.into_iter().map(Value::Dictionary).collect()),
    );
    // iOS 8 and 9 keep it binary.
    let mut out = Vec::new();
    plist::to_writer_binary(&mut out, &Value::Dictionary(d)).map_err(fail)?;
    afc.write_file(LIST, &out[..]).map_err(fail)?;
    Ok(())
}

fn text(d: &Dictionary, key: &str) -> String {
    d.get(key)
        .and_then(Value::as_string)
        .unwrap_or_default()
        .to_owned()
}

/// Title and author from an ePub's package file.
fn epub_info(zip: &mut zip::ZipArchive<std::fs::File>) -> (Option<String>, Option<String>) {
    let mut read = |name: &str| -> Option<String> {
        let mut s = String::new();
        zip.by_name(name).ok()?.read_to_string(&mut s).ok()?;
        Some(s)
    };
    let Some(container) = read("META-INF/container.xml") else {
        return (None, None);
    };
    let Some(opf_path) = attribute(&container, "full-path") else {
        return (None, None);
    };
    let Some(opf) = read(&opf_path) else {
        return (None, None);
    };
    (element(&opf, "dc:title"), element(&opf, "dc:creator"))
}

fn attribute(xml: &str, name: &str) -> Option<String> {
    let at = xml.find(&format!("{name}=\""))? + name.len() + 2;
    Some(xml[at..].split('"').next()?.to_owned())
}

fn element(xml: &str, tag: &str) -> Option<String> {
    let open = xml.find(&format!("<{tag}"))?;
    let start = open + xml[open..].find('>')? + 1;
    let end = start + xml[start..].find(&format!("</{tag}>"))?;
    let raw = xml[start..end].trim();
    let s = raw
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'");
    (!s.is_empty()).then_some(s)
}

/// A file name the device takes: no slashes or colons.
fn safe_name(s: &str) -> String {
    s.chars()
        .map(|c| {
            if matches!(c, '/' | ':' | '\\') {
                '_'
            } else {
                c
            }
        })
        .collect()
}

fn add(afc: &mut Afc, files: &[PathBuf], out: &mut impl Write) -> Result<(), String> {
    let mut books = read_list(afc, LIST)?;
    let hashes: HashSet<String> = books.iter().map(|b| text(b, "Package Hash")).collect();
    let mut paths: HashSet<String> = books.iter().map(|b| text(b, "Path")).collect();
    afc.make_dir("/Books").map_err(fail)?;
    afc.make_dir(PURCHASES).map_err(fail)?;
    let mut added = 0;
    for f in files {
        let ext = f
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ext != "epub" && ext != "pdf" {
            writeln!(out, "  {}: not an ePub or PDF, left out", f.display()).map_err(fail)?;
            continue;
        }
        let data = std::fs::read(f).map_err(|e| format!("{}: {e}", f.display()))?;
        let hash = format!("{:X}", Md5::digest(&data));
        if hashes.contains(&hash) {
            writeln!(out, "  {}: already there", f.display()).map_err(fail)?;
            continue;
        }
        let stem = f
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Book".into());
        let mut path = format!("{}.{ext}", safe_name(&stem));
        let mut n = 1;
        while paths.contains(&path) {
            n += 1;
            path = format!("{} {n}.{ext}", safe_name(&stem));
        }
        let dest = format!("{PURCHASES}/{path}");
        let (title, author) = if ext == "epub" {
            let file = std::fs::File::open(f).map_err(fail)?;
            let mut zip = zip::ZipArchive::new(file)
                .map_err(|e| format!("{}: not a valid ePub ({e})", f.display()))?;
            let info = epub_info(&mut zip);
            put_unpacked(afc, &mut zip, &dest).map_err(|e| format!("{}: {e}", f.display()))?;
            info
        } else {
            afc.write_file(&dest, &data[..]).map_err(fail)?;
            (None, None)
        };
        let mut b = Dictionary::new();
        b.insert("Name".into(), title.unwrap_or(stem).into());
        if let Some(a) = author {
            b.insert("Artist".into(), a.into());
        }
        b.insert("Path".into(), path.clone().into());
        b.insert("Package Hash".into(), hash.into());
        b.insert("Inserted-By-iBooks".into(), false.into());
        paths.insert(path);
        books.push(b);
        added += 1;
        writeln!(out, "  {}", f.display()).map_err(fail)?;
    }
    if added > 0 {
        write_list(afc, books)?;
    }
    writeln!(
        out,
        "Added {added} books. Close iBooks on the device (swipe it away) and open it again to see them."
    )
    .map_err(fail)
}

/// Unpacks an ePub into a folder on the device.
fn put_unpacked(
    afc: &mut Afc,
    zip: &mut zip::ZipArchive<std::fs::File>,
    dest: &str,
) -> Result<(), String> {
    afc.make_dir(dest).map_err(fail)?;
    let mut made: HashSet<String> = HashSet::new();
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(fail)?;
        let Some(rel) = entry.enclosed_name() else {
            continue;
        };
        let rel = rel.to_string_lossy().replace('\\', "/");
        let target = format!("{dest}/{rel}");
        if entry.is_dir() {
            afc.make_dir(&target).map_err(fail)?;
            made.insert(target);
            continue;
        }
        // Folders aren't always listed before their files.
        let mut parent = String::new();
        for part in rel
            .split('/')
            .collect::<Vec<_>>()
            .iter()
            .rev()
            .skip(1)
            .rev()
        {
            parent.push('/');
            parent.push_str(part);
            let dir = format!("{dest}{parent}");
            if made.insert(dir.clone()) {
                afc.make_dir(&dir).map_err(fail)?;
            }
        }
        let mut data = Vec::new();
        entry.read_to_end(&mut data).map_err(fail)?;
        afc.write_file(&target, &data[..]).map_err(fail)?;
    }
    Ok(())
}

/// The books, those a computer synced too; only betterTunes' own (and
/// other tools') can be taken off. An item's ID is its path, or its name.
pub fn items(device: &Device) -> Result<Vec<crate::ondevice::Item>, String> {
    let mut afc = afc_of(device)?;
    let mut all = Vec::new();
    for (own, path) in std::iter::once((true, LIST)).chain(SYNCED_LISTS.iter().map(|p| (false, *p))) {
        for b in read_list(&mut afc, path)? {
            let (name, file, by) = (text(&b, "Name"), text(&b, "Path"), text(&b, "Artist"));
            all.push(crate::ondevice::Item {
                id: if file.is_empty() { name.clone() } else { file },
                name,
                by: Some(by).filter(|b| !b.is_empty()),
                removable: own,
                ..Default::default()
            });
        }
    }
    all.sort_by_cached_key(|b| b.name.to_lowercase());
    Ok(all)
}

fn remove(afc: &mut Afc, names: &[String], yes: bool, out: &mut impl Write) -> Result<(), String> {
    let books = read_list(afc, LIST)?;
    let (gone, keep): (Vec<_>, Vec<_>) = books.into_iter().partition(|b| {
        let name = text(b, "Name");
        names
            .iter()
            .any(|n| name.starts_with(n.as_str()) || text(b, "Path") == *n)
    });
    if gone.is_empty() {
        return Err("no book put on from a computer matches (see `bt books list`)".into());
    }
    for b in &gone {
        writeln!(out, "  {}", text(b, "Name")).map_err(fail)?;
    }
    if !yes && !crate::device::confirm(&format!("Remove these {} books?", gone.len()))? {
        return Ok(());
    }
    for b in &gone {
        let path = text(b, "Path");
        if !path.is_empty() && !path.contains("..") {
            let full = format!("{PURCHASES}/{path}");
            if afc.file_info(&full).map_err(fail)?.is_some() {
                afc.remove_all(&full).map_err(fail)?;
            }
        }
    }
    write_list(afc, keep)?;
    writeln!(
        out,
        "Removed {} books. Reopen iBooks to see it.",
        gone.len()
    )
    .map_err(fail)
}

pub fn run(args: BooksArgs, out: &mut impl Write) -> io::Result<ExitCode> {
    let Some(device) = crate::device::pick(args.device.as_deref()) else {
        return Ok(ExitCode::FAILURE);
    };
    let result = (|| -> Result<(), String> {
        let mut afc = afc_of(&device)?;
        match args.command {
            BooksCommand::List => {
                let mut n = 0;
                for (label, path) in std::iter::once(("put on from a computer", LIST)).chain(
                    SYNCED_LISTS
                        .iter()
                        .map(|p| ("synced by iTunes or iBooks", *p)),
                ) {
                    for b in read_list(&mut afc, path)? {
                        let artist = text(&b, "Artist");
                        let by = if artist.is_empty() {
                            String::new()
                        } else {
                            format!(" — {artist}")
                        };
                        writeln!(out, "{}{by}  ({label})", text(&b, "Name")).map_err(fail)?;
                        n += 1;
                    }
                }
                writeln!(out, "{n} books").map_err(fail)
            }
            BooksCommand::Add { files } => {
                add(&mut afc, &files, out)?;
                // Before iOS 8 iBooks comes from the App Store.
                let missing = Installer::connect(&device)
                    .and_then(|mut i| i.list(true))
                    .is_ok_and(|apps| !apps.iter().any(|a| a.id == "com.apple.iBooks"));
                if missing {
                    writeln!(
                        out,
                        "iBooks isn't installed on the device: the books show once it is."
                    )
                    .map_err(fail)?;
                }
                Ok(())
            }
            BooksCommand::Remove { names, yes } => remove(&mut afc, &names, yes, out),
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

fn afc_of(device: &Device) -> Result<Afc, String> {
    Ok(Afc::new(device.start_service(afc::SERVICE).map_err(fail)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_epub_metadata() {
        let opf = r#"<package><metadata><dc:title id="t">Pride &amp; Prejudice</dc:title>
            <dc:creator opf:role="aut">Jane Austen</dc:creator></metadata></package>"#;
        assert_eq!(
            element(opf, "dc:title").as_deref(),
            Some("Pride & Prejudice")
        );
        assert_eq!(element(opf, "dc:creator").as_deref(), Some("Jane Austen"));
        let container = r#"<rootfile full-path="OEBPS/content.opf" media-type="x"/>"#;
        assert_eq!(
            attribute(container, "full-path").as_deref(),
            Some("OEBPS/content.opf")
        );
        assert_eq!(safe_name("a/b:c"), "a_b_c");
    }
}
