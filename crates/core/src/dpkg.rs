//! Jailbreak packages: reading dpkg's status database and packing installed
//! packages back into .deb files (as `dpkg-repack` does), and the sources
//! (repositories) of the package managers people use on jailbroken devices.

use flate2::write::GzEncoder;
use flate2::Compression;
use std::io::{self, Read, Write};

/// One package from dpkg's `status` file: its fields, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    pub fields: Vec<(String, String)>,
}

impl Package {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }

    pub fn id(&self) -> &str {
        self.get("Package").unwrap_or("")
    }

    pub fn version(&self) -> &str {
        self.get("Version").unwrap_or("")
    }

    pub fn arch(&self) -> &str {
        self.get("Architecture").unwrap_or("iphoneos-arm")
    }

    /// The name people see ("Name:", else the package ID).
    pub fn display_name(&self) -> &str {
        self.get("Name").unwrap_or_else(|| self.id())
    }

    pub fn section(&self) -> &str {
        self.get("Section").unwrap_or("")
    }

    /// Installed, rather than removed with its settings kept or half done.
    pub fn is_installed(&self) -> bool {
        self.get("Status")
            .is_some_and(|s| s.split_whitespace().last() == Some("installed"))
    }

    /// Part of the jailbreak itself rather than something added: essential
    /// or required packages, Cydia's firmware stand-ins ("gsc.*", "cy+*"),
    /// and the jailbreak's own bootstrap.
    pub fn is_base(&self) -> bool {
        let id = self.id();
        id.starts_with("gsc.")
            || id.starts_with("cy+")
            || self.get("Essential") == Some("yes")
            || matches!(self.get("Priority"), Some("required" | "important"))
            || self.section().eq_ignore_ascii_case("Base")
            || matches!(
                id,
                "firmware"
                    | "base"
                    | "cydia"
                    | "cydia-lproj"
                    | "apt"
                    | "apt7"
                    | "apt7-lib"
                    | "apt7-key"
                    | "dpkg"
                    | "org.coolstar.sileo"
                    | "xyz.willy.zebra"
            )
    }

    /// What it needs installed first (Pre-Depends and Depends): each entry
    /// the alternatives that would do, by package name.
    pub fn depends(&self) -> Vec<Vec<String>> {
        ["Pre-Depends", "Depends"]
            .iter()
            .filter_map(|k| self.get(k))
            .flat_map(|v| v.split(','))
            .map(|group| group.split('|').map(name_only).filter(|n| !n.is_empty()).collect::<Vec<_>>())
            .filter(|g| !g.is_empty())
            .collect()
    }

    /// The other names it answers to (Provides).
    pub fn provides(&self) -> Vec<String> {
        self.get("Provides")
            .map(|v| v.split(',').map(name_only).filter(|n| !n.is_empty()).collect())
            .unwrap_or_default()
    }

    /// What makes the jailbreak start at boot (an untether) or belongs to
    /// one jailbreak tool: tied to the jailbreak it came with. Moved onto
    /// another, two untethers could stop the device starting.
    pub fn is_boot(&self) -> bool {
        is_boot_name(self.id()) || is_boot_name(self.display_name()) || self.section().to_ascii_lowercase().contains("untether")
    }

    /// The file name a repository would give its .deb:
    /// `id_version_arch.deb`, with an epoch's colon as `%3a`.
    pub fn deb_name(&self) -> String {
        format!(
            "{}_{}_{}.deb",
            self.id(),
            self.version().replace(':', "%3a"),
            self.arch()
        )
    }

    /// Files dpkg treats as configuration (kept on upgrades): from the
    /// `Conffiles` field, "path checksum" per line.
    pub fn conffiles(&self) -> Vec<String> {
        self.get("Conffiles")
            .map(|v| {
                v.lines()
                    .filter_map(|l| l.split_whitespace().next())
                    .filter(|p| p.starts_with('/'))
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The `control` file of a repacked .deb: the package's fields without
    /// what only dpkg's own database keeps.
    pub fn control(&self) -> String {
        let mut out = String::new();
        for (k, v) in &self.fields {
            if matches!(k.as_str(), "Status" | "Conffiles" | "Config-Version") {
                continue;
            }
            out.push_str(k);
            out.push(':');
            for (i, line) in v.split('\n').enumerate() {
                if i == 0 {
                    if !line.is_empty() {
                        out.push(' ');
                    }
                } else {
                    out.push_str("\n ");
                }
                out.push_str(line);
            }
            out.push('\n');
        }
        out
    }
}

/// Parses dpkg's `status` file (or a repository's `Packages`): stanzas of
/// "Field: value" separated by blank lines; continuation lines start with
/// a space.
pub fn parse_status(text: &str) -> Vec<Package> {
    let mut packages = Vec::new();
    let mut fields: Vec<(String, String)> = Vec::new();
    for line in text.lines().chain(std::iter::once("")) {
        if line.trim().is_empty() {
            if fields.iter().any(|(k, _)| k == "Package") {
                packages.push(Package {
                    fields: std::mem::take(&mut fields),
                });
            }
            fields.clear();
        } else if line.starts_with([' ', '\t']) {
            if let Some((_, v)) = fields.last_mut() {
                v.push('\n');
                v.push_str(&line[1..]);
            }
        } else if let Some((k, v)) = line.split_once(':') {
            fields.push((k.trim().to_owned(), v.trim().to_owned()));
        }
    }
    packages
}

/// What kind of file a tar entry is.
pub enum TarKind<'a> {
    Dir,
    File(&'a [u8]),
    Symlink(&'a str),
}

/// A small tar writer (GNU format, long names as `././@LongLink`), enough
/// for .deb contents.
pub struct Tar<W: Write> {
    out: W,
}

impl<W: Write> Tar<W> {
    pub fn new(out: W) -> Tar<W> {
        Tar { out }
    }

    pub fn append(
        &mut self,
        name: &str,
        kind: TarKind,
        mode: u32,
        owner: (u32, u32),
        mtime: u64,
    ) -> io::Result<()> {
        let (flag, size, link) = match &kind {
            TarKind::Dir => (b'5', 0, ""),
            TarKind::File(data) => (b'0', data.len() as u64, ""),
            TarKind::Symlink(target) => (b'2', 0, *target),
        };
        if link.len() > 99 {
            self.long(b'K', link)?;
        }
        if name.len() > 99 {
            self.long(b'L', name)?;
        }
        let header = header(name, mode, owner, size, mtime, flag, link);
        self.out.write_all(&header)?;
        if let TarKind::File(data) = kind {
            self.out.write_all(data)?;
            self.pad(data.len() as u64)?;
        }
        Ok(())
    }

    /// A GNU long name (`L`) or long link target (`K`) record.
    fn long(&mut self, flag: u8, text: &str) -> io::Result<()> {
        let mut data = text.as_bytes().to_vec();
        data.push(0);
        let h = header(
            "././@LongLink",
            0o644,
            (0, 0),
            data.len() as u64,
            0,
            flag,
            "",
        );
        self.out.write_all(&h)?;
        self.out.write_all(&data)?;
        self.pad(data.len() as u64)
    }

    fn pad(&mut self, len: u64) -> io::Result<()> {
        let rest = (512 - len % 512) % 512;
        self.out.write_all(&vec![0; rest as usize])
    }

    /// Writes the two empty blocks that end an archive.
    pub fn finish(mut self) -> io::Result<W> {
        self.out.write_all(&[0; 1024])?;
        Ok(self.out)
    }
}

fn header(
    name: &str,
    mode: u32,
    (uid, gid): (u32, u32),
    size: u64,
    mtime: u64,
    flag: u8,
    link: &str,
) -> [u8; 512] {
    let mut h = [0u8; 512];
    let put = |h: &mut [u8; 512], at: usize, len: usize, s: &[u8]| {
        let n = s.len().min(len);
        h[at..at + n].copy_from_slice(&s[..n]);
    };
    let octal = |h: &mut [u8; 512], at: usize, len: usize, v: u64| {
        let s = format!("{v:0width$o}", width = len - 1);
        put(h, at, len - 1, s.as_bytes());
    };
    put(&mut h, 0, 100, name.as_bytes());
    octal(&mut h, 100, 8, u64::from(mode));
    octal(&mut h, 108, 8, u64::from(uid));
    octal(&mut h, 116, 8, u64::from(gid));
    octal(&mut h, 124, 12, size);
    octal(&mut h, 136, 12, mtime);
    h[156] = flag;
    put(&mut h, 157, 100, link.as_bytes());
    put(&mut h, 257, 8, b"ustar  \0");
    let (user, group) = match uid {
        501 => ("mobile", "mobile"),
        _ => ("root", "wheel"),
    };
    put(&mut h, 265, 32, user.as_bytes());
    put(&mut h, 297, 32, group.as_bytes());
    h[148..156].copy_from_slice(b"        ");
    let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
    let s = format!("{sum:06o}\0 ");
    h[148..156].copy_from_slice(s.as_bytes());
    h
}

/// A gzip-compressed tar being written.
pub type TarGz<W> = Tar<GzEncoder<W>>;

pub fn tar_gz<W: Write>(out: W) -> TarGz<W> {
    Tar::new(GzEncoder::new(out, Compression::default()))
}

pub fn finish_tar_gz<W: Write>(tar: TarGz<W>) -> io::Result<W> {
    tar.finish()?.finish()
}

/// Writes a .deb: an `ar` archive of `debian-binary`, `control.tar.gz` and
/// `data.tar.gz` (read from `data`, `data_len` bytes).
pub fn write_deb(
    out: &mut impl Write,
    control_tar_gz: &[u8],
    mut data: impl Read,
    data_len: u64,
    mtime: u64,
) -> io::Result<()> {
    out.write_all(b"!<arch>\n")?;
    ar_member(out, "debian-binary", 4, mtime)?;
    out.write_all(b"2.0\n")?;
    ar_member(out, "control.tar.gz", control_tar_gz.len() as u64, mtime)?;
    out.write_all(control_tar_gz)?;
    if control_tar_gz.len() % 2 == 1 {
        out.write_all(b"\n")?;
    }
    ar_member(out, "data.tar.gz", data_len, mtime)?;
    let copied = io::copy(&mut data, out)?;
    if copied != data_len {
        return Err(io::Error::other(format!(
            "data.tar.gz: {copied} bytes, expected {data_len}"
        )));
    }
    if data_len % 2 == 1 {
        out.write_all(b"\n")?;
    }
    Ok(())
}

fn ar_member(out: &mut impl Write, name: &str, size: u64, mtime: u64) -> io::Result<()> {
    writeln!(
        out,
        "{:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`",
        name, mtime, 0, 0, "100644", size
    )
}

/// Permissions for a repacked file, which AFC doesn't report: executables
/// (Mach-O or scripts) and dylibs get 0755, other files 0644, folders 0755.
pub fn guess_mode(path: &str, head: &[u8]) -> u32 {
    const MACHO: [[u8; 4]; 5] = [
        [0xfe, 0xed, 0xfa, 0xce],
        [0xfe, 0xed, 0xfa, 0xcf],
        [0xce, 0xfa, 0xed, 0xfe],
        [0xcf, 0xfa, 0xed, 0xfe],
        [0xca, 0xfe, 0xba, 0xbe],
    ];
    let macho = head.len() >= 4 && MACHO.iter().any(|m| head[..4] == *m);
    let script = head.starts_with(b"#!");
    let in_bin = ["/bin/", "/sbin/", "/libexec/"]
        .iter()
        .any(|d| path.contains(d));
    if macho || script || in_bin {
        0o755
    } else {
        0o644
    }
}

/// Owner of a file on the device: mobile (501) under /var/mobile, else
/// root.
pub fn guess_owner(path: &str) -> (u32, u32) {
    if path.starts_with("/var/mobile") || path.starts_with("/private/var/mobile") {
        (501, 501)
    } else {
        (0, 0)
    }
}

/// Repository URLs in package manager source lists: one-line `deb URL
/// suite [components]` lists (Cydia, Zebra, Installer 5) and deb822
/// `.sources` files (Sileo: "URIs: ..."). Duplicates are dropped.
pub fn repo_urls(text: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let mut push = |u: &str| {
        let u = u.trim().trim_end_matches('/').to_owned();
        if (u.starts_with("http://") || u.starts_with("https://")) && !urls.contains(&u) {
            urls.push(u);
        }
    };
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line
            .strip_prefix("deb ")
            .or_else(|| line.strip_prefix("deb-src "))
        {
            // Skip "[options]" before the URL.
            let rest = match rest.trim_start().strip_prefix('[') {
                Some(r) => r.split_once(']').map_or("", |(_, r)| r),
                None => rest,
            };
            if let Some(url) = rest.split_whitespace().next() {
                push(url);
            }
        } else if let Some(rest) = line.strip_prefix("URIs:") {
            rest.split_whitespace().for_each(&mut push);
        }
    }
    urls
}

/// Repository URLs in a property list (Cydia's `metadata.plist` "Sources",
/// Installer 3's `PackageSources.plist`): every string that looks like a
/// web address.
pub fn repo_urls_in_plist(value: &plist::Value) -> Vec<String> {
    let mut urls = Vec::new();
    fn walk(v: &plist::Value, urls: &mut Vec<String>) {
        match v {
            plist::Value::String(s) => {
                let s = s.trim().trim_end_matches('/');
                if (s.starts_with("http://") || s.starts_with("https://"))
                    && !urls.iter().any(|u| u == s)
                {
                    urls.push(s.to_owned());
                }
            }
            plist::Value::Array(a) => a.iter().for_each(|v| walk(v, urls)),
            plist::Value::Dictionary(d) => d.iter().for_each(|(k, v)| {
                // Cydia keys its sources by "deb:URL:suite".
                if let Some(rest) = k.strip_prefix("deb:") {
                    walk(
                        &plist::Value::String(
                            rest.rsplit_once(':').map_or(rest, |(u, _)| u).to_owned(),
                        ),
                        urls,
                    );
                }
                walk(v, urls)
            }),
            _ => {}
        }
    }
    walk(value, &mut urls);
    urls
}

/// A package name from a dependency: "foo (>= 1.0)" or "foo:any" is foo.
fn name_only(dep: &str) -> String {
    dep.trim()
        .split(|c: char| c.is_whitespace() || c == '(')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("")
        .to_owned()
}

/// Whether a package ID or name looks like an untether or a jailbreak
/// tool's own package.
pub fn is_boot_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [
        "untether", "p0sixspwn", "evasi0n", "iocaste", "daibutsu", "openpwnage", "pangu", "taig",
        "absinthe", "greenpois0n", "redsn0w", "jailbreakme", "spirit",
    ]
    .iter()
    .any(|k| n.contains(k))
}

#[cfg(test)]
mod tests {

    #[test]
    fn dependencies() {
        let p = &parse_status(
            "Package: a\nStatus: install ok installed\nPre-Depends: firmware (>= 5.0)\n\
             Depends: zip, unzip | p7zip, mobilesubstrate:any\nProvides: b, c (= 1)\n",
        )[0];
        assert_eq!(
            p.depends(),
            vec![vec!["firmware"], vec!["zip"], vec!["unzip", "p7zip"], vec!["mobilesubstrate"]]
        );
        assert_eq!(p.provides(), vec!["b", "c"]);
        assert!(!p.is_boot());
        let u = &parse_status("Package: jp.daibutsu.untether841\nStatus: install ok installed\n")[0];
        assert!(u.is_boot());
    }

    use super::*;

    const STATUS: &str = "\
Package: com.example.tweak
Status: install ok installed
Priority: optional
Section: Tweaks
Installed-Size: 120
Maintainer: Someone <a@b.c>
Architecture: iphoneos-arm
Version: 1:1.2-3
Depends: mobilesubstrate
Conffiles:
 /var/mobile/Library/Preferences/com.example.tweak.plist 0123456789abcdef
Description: Does a thing
 at length.
Name: Example Tweak

Package: gsc.wifi
Status: install ok installed
Version: 1

Package: com.example.gone
Status: deinstall ok config-files
Version: 2
";

    #[test]
    fn reads_dpkg_status() {
        let p = parse_status(STATUS);
        assert_eq!(p.len(), 3);
        let t = &p[0];
        assert_eq!(t.id(), "com.example.tweak");
        assert_eq!(t.display_name(), "Example Tweak");
        assert!(t.is_installed() && !t.is_base());
        assert!(p[1].is_base());
        assert!(!p[2].is_installed());
        assert_eq!(t.deb_name(), "com.example.tweak_1%3a1.2-3_iphoneos-arm.deb");
        assert_eq!(
            t.conffiles(),
            ["/var/mobile/Library/Preferences/com.example.tweak.plist"]
        );
        let control = t.control();
        assert!(control.contains("Description: Does a thing\n at length.\n"));
        assert!(!control.contains("Status:") && !control.contains("Conffiles"));
        // What comes out parses back to the same fields.
        let again = parse_status(&control);
        assert_eq!(again[0].get("Description"), t.get("Description"));
    }

    #[test]
    fn writes_tar_that_reads_back() {
        let mut tar = Tar::new(Vec::new());
        let long = format!("./{}/file", "d".repeat(120));
        tar.append("./usr/", TarKind::Dir, 0o755, (0, 0), 0)
            .unwrap();
        tar.append("./usr/a", TarKind::File(b"hi"), 0o644, (0, 0), 0)
            .unwrap();
        tar.append(&long, TarKind::File(b"x"), 0o644, (501, 501), 0)
            .unwrap();
        tar.append("./l", TarKind::Symlink("usr/a"), 0o777, (0, 0), 0)
            .unwrap();
        let bytes = tar.finish().unwrap();
        assert_eq!(bytes.len() % 512, 0);
        // Checksums: each header's sum, with the field as spaces.
        let h = &bytes[..512];
        let stored = u32::from_str_radix(std::str::from_utf8(&h[148..154]).unwrap(), 8).unwrap();
        let mut copy = h.to_vec();
        copy[148..156].copy_from_slice(b"        ");
        assert_eq!(stored, copy.iter().map(|&b| u32::from(b)).sum::<u32>());
        // The long name comes as a LongLink record before its header.
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("././@LongLink") && text.contains(&long));
        // bsdtar/gnu tar, where present, list it the same.
        let path = std::env::temp_dir().join(format!("bt-tar-{}.tar", std::process::id()));
        std::fs::write(&path, &bytes).unwrap();
        if let Ok(out) = std::process::Command::new("tar")
            .arg("tf")
            .arg(&path)
            .output()
        {
            let list = String::from_utf8_lossy(&out.stdout);
            assert!(
                list.contains("./usr/a") && list.contains(&long[..60]),
                "{list}"
            );
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn writes_ar_debs() {
        let mut deb = Vec::new();
        write_deb(&mut deb, b"ctl", &b"data!"[..], 5, 0).unwrap();
        assert!(deb.starts_with(b"!<arch>\ndebian-binary   "));
        // Members start on even offsets.
        let at = deb
            .windows(14)
            .position(|w| w == b"control.tar.gz")
            .unwrap();
        assert_eq!(at % 2, 0);
        let at = deb.windows(11).position(|w| w == b"data.tar.gz").unwrap();
        assert_eq!(at % 2, 0);
        assert!(deb.ends_with(b"data!\n"));
    }

    #[test]
    fn finds_repositories() {
        let list = "deb http://apt.thebigboss.org/repofiles/cydia/ stable main\n\
                    deb [trusted=yes] https://repo.example.com/ ./\n# deb http://no.example/ ./\n";
        assert_eq!(
            repo_urls(list),
            [
                "http://apt.thebigboss.org/repofiles/cydia",
                "https://repo.example.com"
            ]
        );
        let sources = "Types: deb\nURIs: https://repo.chariz.com/\nSuites: ./\n";
        assert_eq!(repo_urls(sources), ["https://repo.chariz.com"]);
        let mut d = plist::Dictionary::new();
        d.insert(
            "deb:http://repo.example.org/:./".into(),
            plist::Value::Dictionary(Default::default()),
        );
        assert_eq!(
            repo_urls_in_plist(&plist::Value::Dictionary(d)),
            ["http://repo.example.org"]
        );
    }

    #[test]
    fn guesses_modes() {
        assert_eq!(guess_mode("/usr/bin/x", b""), 0o755);
        assert_eq!(
            guess_mode(
                "/Library/MobileSubstrate/DynamicLibraries/X.dylib",
                &[0xcf, 0xfa, 0xed, 0xfe]
            ),
            0o755
        );
        assert_eq!(guess_mode("/Library/X.plist", b"<?xml"), 0o644);
        assert_eq!(
            guess_owner("/var/mobile/Library/Preferences/x.plist"),
            (501, 501)
        );
    }
}
