//! `bt apps archived`: which IPAs the iPhoneOS Obscura collection on
//! archive.org already has, from its public file list, and which IPAs hold
//! things to keep private. It only reads: nothing is sent but the request
//! for the list. The project takes contributions through its Discord.
//!
//! Files there are named `Name-(bundle.id)-version-(iOS_min)-md5.ipa`,
//! where the version is sometimes the marketing one and sometimes the
//! build number, so both are compared.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

const LIST: &str = "https://archive.org/metadata/iOSObscura/files";

fn fail(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// The collection: versions by bundle ID (lower case), and every MD5.
#[derive(Default)]
struct Index {
    versions: HashMap<String, HashSet<String>>,
    md5s: HashSet<String>,
}

impl Index {
    fn add(&mut self, name: &str, md5: Option<&str>) {
        if let Some(m) = md5 {
            self.md5s.insert(m.to_lowercase());
        }
        if let Some((id, version)) = parse(name) {
            self.versions.entry(id.to_lowercase()).or_default().insert(version.to_owned());
        }
    }

    fn fetch() -> Result<Self, String> {
        let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(180)).build();
        let list: serde_json::Value = agent.get(LIST).call().map_err(fail)?.into_json().map_err(fail)?;
        let mut index = Self::default();
        for f in list["result"].as_array().ok_or("archive.org sent no file list")? {
            index.add(f["name"].as_str().unwrap_or(""), f["md5"].as_str());
        }
        if index.versions.is_empty() {
            return Err("no app names were recognized in archive.org's file list".into());
        }
        Ok(index)
    }
}

/// The bundle ID and version in one of the collection's file names.
fn parse(path: &str) -> Option<(&str, &str)> {
    let name = path.rsplit('/').next()?;
    let (head, _) = name.rsplit_once("-(iOS_")?;
    let (head, version) = head.rsplit_once(")-")?;
    let (_, id) = head.rsplit_once("-(")?;
    Some((id, version))
}

struct Ipa {
    name: String,
    id: String,
    versions: Vec<String>,
    /// Holds the buyer's account details or purchase receipt.
    private: bool,
    encrypted: Option<bool>,
}

fn read(path: &Path) -> Result<Ipa, String> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(path).map_err(fail)?).map_err(fail)?;
    let b = crate::decrypt::bundle(&mut zip)?;
    let mut data = Vec::new();
    zip.by_name(&format!("{}Info.plist", b.dir)).map_err(fail)?.read_to_end(&mut data).map_err(fail)?;
    let info: plist::Dictionary = plist::from_bytes(&data).map_err(fail)?;
    let versions = ["CFBundleShortVersionString", "CFBundleVersion"]
        .iter()
        .filter_map(|k| info.get(k)?.as_string().map(str::to_owned))
        .collect();
    let private = zip.file_names().any(|n| n == "iTunesMetadata.plist" || n.ends_with(".sinf"));
    let (_, executable) = crate::dump::folder_and_executable(&mut zip, &b)?;
    let mut exe = Vec::new();
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(fail)?;
        if crate::dump::same(&crate::dump::name_of(&entry), &executable) {
            entry.read_to_end(&mut exe).map_err(fail)?;
            break;
        }
    }
    Ok(Ipa {
        name: path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        id: b.id,
        versions,
        private,
        encrypted: crate::decrypt::encrypted(&exe),
    })
}

/// The IPAs named, and those in the folders named (and below).
fn find(paths: &[PathBuf], into: &mut Vec<PathBuf>) -> Result<(), String> {
    for p in paths {
        if p.is_dir() {
            let mut inside: Vec<PathBuf> = std::fs::read_dir(p)
                .map_err(|e| format!("{}: {e}", p.display()))?
                .filter_map(|e| Some(e.ok()?.path()))
                .filter(|p| p.is_dir() || p.extension().is_some_and(|e| e.eq_ignore_ascii_case("ipa")))
                .collect();
            inside.sort();
            find(&inside, into)?;
        } else {
            into.push(p.clone());
        }
    }
    Ok(())
}

pub fn check(paths: &[PathBuf], out: &mut impl Write) -> Result<(), String> {
    let mut files = Vec::new();
    find(paths, &mut files)?;
    if files.is_empty() {
        return Err("no IPA files there".into());
    }
    writeln!(out, "Getting the iPhoneOS Obscura file list from archive.org...").map_err(fail)?;
    let index = Index::fetch()?;
    let (mut missing, mut unread, mut private) = (0, 0, 0);
    for f in &files {
        let ipa = match read(f) {
            Ok(i) => i,
            Err(e) => {
                writeln!(out, "{}: can't read it: {e}", f.display()).map_err(fail)?;
                unread += 1;
                continue;
            }
        };
        let there = index.versions.get(&ipa.id.to_lowercase());
        let state = match there {
            _ if index.md5s.contains(&crate::dump::md5_of(f)?) => "there (the same file)".to_owned(),
            Some(v) if ipa.versions.iter().any(|x| v.contains(x)) => "there (this version)".to_owned(),
            Some(v) => {
                missing += 1;
                format!("this version is missing ({} others there)", v.len())
            }
            None => {
                missing += 1;
                "missing".to_owned()
            }
        };
        writeln!(out, "{}: {state}", ipa.name).map_err(fail)?;
        if ipa.encrypted == Some(true) {
            writeln!(out, "  Still encrypted").map_err(fail)?;
        }
        if ipa.private {
            private += 1;
            writeln!(out, "  Private: holds the buyer's Apple ID details or receipt; don't share it").map_err(fail)?;
        }
    }
    writeln!(out, "{} IPAs, {missing} not in the collection, {private} with private details.", files.len())
        .map_err(fail)?;
    if unread > 0 {
        return Err(format!("{unread} IPAs couldn't be read"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_collection_names() {
        let p = |s| parse(s);
        assert_eq!(
            p("iOS 5/com.a.B/Music (HD)-(com.a.B)-2.4.1-(iOS_5.1)-879188f43b7c0d52112abcc1f917df8e.ipa"),
            Some(("com.a.B", "2.4.1"))
        );
        assert_eq!(p("PossiblyBroken/Pinball v1.0-4c75.ipa"), None);
    }
}
