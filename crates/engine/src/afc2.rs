//! The whole filesystem through afc2, started again where it has stopped.
//!
//! The afc2 package registers afc2 with lockdownd when it's installed. On
//! some jailbreaks that doesn't last: on an iPad mini on iOS 9.3.6 with an
//! untether, afc2 answered until the first restart, then lockdownd said
//! InvalidService. Running the package's own installer again over SSH
//! brings it back, so that's done once before giving up.
//!
//! Where there's no afc2 at all but the device answers on SSH, [`Root`]
//! reads through `tar` over SSH instead: in bulk, as reading file by file
//! would cost one SSH login each.

use bettertunes_device::afc::{Afc, Entry};
use bettertunes_device::apps;
use bettertunes_device::Device;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::time::Duration;

/// The afc2 package's installer, kept by dpkg.
const INSTALLER: &str = "/var/lib/dpkg/info/com.saurik.afc2d.extrainst_";

/// afc2, started again over SSH if it's installed but doesn't answer.
pub fn root_filesystem(device: &Device) -> Result<Afc, String> {
    let first = match apps::root_filesystem(device) {
        Ok(afc) => return Ok(afc),
        Err(e) => e.to_string(),
    };
    if !first.contains("InvalidService") || !crate::ssh::available(device) {
        return Err(first);
    }
    let script = format!("[ -x {INSTALLER} ] || exit 3\n{INSTALLER} upgrade >&2\n");
    match crate::ssh::run(device, &script, None) {
        Ok(0) => {}
        Ok(3) => return Err(first),
        Ok(code) => {
            return Err(format!(
                "{first}; starting afc2 again over SSH failed ({code}): its installer fetches a file \
                 from Apple, so the device needs internet access"
            ))
        }
        Err(e) => return Err(format!("{first}; starting it again over SSH failed: {e}")),
    }
    crate::note!("afc2 had stopped (it can after a restart); started it again over SSH.");
    // lockdownd is restarted by the installer and takes a moment.
    for _ in 0..10 {
        std::thread::sleep(Duration::from_secs(1));
        if let Ok(afc) = apps::root_filesystem(device) {
            return Ok(afc);
        }
    }
    apps::root_filesystem(device).map_err(|e| e.to_string())
}

/// The device's whole filesystem, for reading: through afc2, or through
/// `tar` over SSH where there's no afc2.
pub enum Root<'a> {
    Afc(Afc),
    Ssh(Box<SshRoot<'a>>),
}

impl<'a> Root<'a> {
    /// afc2 (started again if it stopped), else SSH. The error is afc2's
    /// when neither is there.
    pub fn open(device: &'a Device) -> Result<Root<'a>, String> {
        match root_filesystem(device) {
            Ok(afc) => Ok(Root::Afc(afc)),
            Err(_) if crate::ssh::available(device) => {
                crate::note!("No afc2 on the device; reading over SSH instead.");
                Ok(Root::Ssh(Box::new(SshRoot::new(device))))
            }
            Err(e) => Err(e),
        }
    }

    /// Fetches these paths in one go, where that's cheaper than one by one
    /// (over SSH): folders with all they hold when `recursive`, else just
    /// the paths named. What isn't there is remembered as not there.
    pub fn prefetch(&mut self, paths: &[String], recursive: bool) -> Result<(), String> {
        match self {
            Root::Afc(_) => Ok(()),
            Root::Ssh(s) => s.fetch(paths, recursive),
        }
    }

    pub fn read_file(&mut self, path: &str) -> Result<Vec<u8>, String> {
        match self {
            Root::Afc(a) => a.read_file(path).map_err(|e| e.to_string()),
            Root::Ssh(s) => s.read_file(path),
        }
    }

    /// The names in a folder, without "." and "..".
    pub fn read_dir(&mut self, path: &str) -> Result<Vec<String>, String> {
        match self {
            Root::Afc(a) => a.read_dir(path).map_err(|e| e.to_string()),
            Root::Ssh(s) => s.read_dir(path),
        }
    }

    /// As afc's: st_ifmt (S_IFREG, S_IFDIR, S_IFLNK), st_size, st_mtime in
    /// nanoseconds and LinkTarget; `None` when the path isn't there.
    pub fn file_info(&mut self, path: &str) -> Result<Option<BTreeMap<String, String>>, String> {
        match self {
            Root::Afc(a) => a.file_info(path).map_err(|e| e.to_string()),
            Root::Ssh(s) => s.file_info(path),
        }
    }

    /// Writes a file whole (over SSH as root: owners are the caller's to
    /// set).
    pub fn write_file(&mut self, path: &str, data: &[u8]) -> Result<(), String> {
        match self {
            Root::Afc(a) => a.write_file(path, data).map(|_| ()).map_err(|e| e.to_string()),
            Root::Ssh(s) => s.write_file(path, data),
        }
    }

    pub fn make_dir(&mut self, path: &str) -> Result<(), String> {
        match self {
            Root::Afc(a) => a.make_dir(path).map_err(|e| e.to_string()),
            Root::Ssh(s) => s.make_dir(path),
        }
    }

    /// Everything below a folder: files with their size, folders without.
    pub fn walk(&mut self, path: &str) -> Result<Vec<Entry>, String> {
        match self {
            Root::Afc(a) => a.walk(path).map_err(|e| e.to_string()),
            Root::Ssh(s) => s.walk(path),
        }
    }
}

enum Kind {
    File(Vec<u8>),
    Dir,
    Link(String),
}

struct Node {
    kind: Kind,
    mtime: u64,
}

/// What `tar` over SSH has brought so far.
pub struct SshRoot<'a> {
    device: &'a Device,
    nodes: HashMap<String, Node>,
    /// Folders fetched with all they hold.
    trees: Vec<String>,
    /// Paths fetched by themselves.
    exact: HashSet<String>,
    /// Folder listings, for folders not fetched whole.
    listings: HashMap<String, Vec<String>>,
}

fn clean(path: &str) -> String {
    match path.trim_end_matches('/') {
        "" => "/".to_owned(),
        p => p.to_owned(),
    }
}

fn parent(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) => "/",
        Some(i) => &path[..i],
        None => "",
    }
}

impl<'a> SshRoot<'a> {
    fn new(device: &'a Device) -> SshRoot<'a> {
        SshRoot {
            device,
            nodes: HashMap::new(),
            trees: Vec::new(),
            exact: HashSet::new(),
            listings: HashMap::new(),
        }
    }

    /// Whether what's at `path` (or that nothing is) is already known.
    fn known(&self, path: &str) -> bool {
        self.exact.contains(path) || self.in_tree(path)
    }

    fn in_tree(&self, path: &str) -> bool {
        self.trees.iter().any(|t| {
            path == t || (path.starts_with(t.as_str()) && (t == "/" || path[t.len()..].starts_with('/')))
        })
    }

    fn fetch(&mut self, paths: &[String], recursive: bool) -> Result<(), String> {
        let wanted: BTreeSet<String> = paths
            .iter()
            .map(|p| clean(p))
            .filter(|p| if recursive { !self.in_tree(p) } else { !self.known(p) })
            .collect();
        if wanted.is_empty() {
            return Ok(());
        }
        let names: String = wanted.iter().map(|p| format!("{p}\n")).collect();
        // Only what's there goes to tar, which would complain of the rest.
        // -P keeps the names whole; --no-recursion takes folders alone.
        let script = format!(
            "while IFS= read -r p; do if [ -e \"$p\" ] || [ -h \"$p\" ]; then printf '%s\\n' \"$p\"; fi; done \\
             | tar -c -f - -P{} -T - 2>/dev/null\n",
            if recursive { "" } else { " --no-recursion" }
        );
        let (code, data) = crate::ssh::output_with(self.device, &script, names.into_bytes())?;
        let found = self.add_tar(&data).map_err(|e| format!("reading over SSH: {e}"))?;
        // 1: a file changed while tar read it, which a live device does.
        if code > 1 && found == 0 {
            return Err(format!("reading over SSH: tar failed ({code})"));
        }
        if recursive {
            self.trees.extend(wanted);
        } else {
            self.exact.extend(wanted);
        }
        Ok(())
    }

    /// The entries of a tar archive into `nodes`; returns how many.
    fn add_tar(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let mut archive = tar::Archive::new(data);
        let mut count = 0;
        for entry in archive.entries()? {
            let mut entry = entry?;
            let path = clean(&String::from_utf8_lossy(&entry.path_bytes()));
            let mtime = entry.header().mtime().unwrap_or(0);
            let link = entry
                .link_name_bytes()
                .map(|l| String::from_utf8_lossy(&l).into_owned())
                .unwrap_or_default();
            let kind = match entry.header().entry_type() {
                tar::EntryType::Directory => Kind::Dir,
                tar::EntryType::Symlink => Kind::Link(link),
                // A second name for a file tar has already sent.
                tar::EntryType::Link => match self.nodes.get(&clean(&link)) {
                    Some(Node { kind: Kind::File(d), .. }) => Kind::File(d.clone()),
                    _ => continue,
                },
                t if t.is_file() => {
                    let mut buf = Vec::new();
                    entry.read_to_end(&mut buf)?;
                    Kind::File(buf)
                }
                _ => continue,
            };
            self.nodes.insert(path, Node { kind, mtime });
            count += 1;
        }
        Ok(count)
    }

    fn node(&mut self, path: &str) -> Result<Option<&Node>, String> {
        let path = clean(path);
        if !self.known(&path) {
            self.fetch(std::slice::from_ref(&path), false)?;
        }
        Ok(self.nodes.get(&path))
    }

    fn read_file(&mut self, path: &str) -> Result<Vec<u8>, String> {
        let mut path = clean(path);
        // Links followed, as reading through afc does.
        for _ in 0..8 {
            match self.node(&path)? {
                Some(Node { kind: Kind::File(d), .. }) => return Ok(d.clone()),
                Some(Node { kind: Kind::Dir, .. }) => return Err(format!("{path}: is a folder")),
                Some(Node { kind: Kind::Link(t), .. }) => {
                    path = if t.starts_with('/') { clean(t) } else { clean(&format!("{}/{t}", parent(&path))) };
                }
                None => return Err(format!("{path}: not found")),
            }
        }
        Err(format!("{path}: too many links"))
    }

    fn read_dir(&mut self, path: &str) -> Result<Vec<String>, String> {
        let path = clean(path);
        if self.in_tree(&path) {
            if !matches!(self.nodes.get(&path), Some(Node { kind: Kind::Dir, .. })) {
                return Err(format!("{path}: not found"));
            }
            let mut names: Vec<String> = self
                .nodes
                .keys()
                .filter(|k| *k != &path && parent(k) == path)
                .map(|k| k.rsplit('/').next().unwrap_or_default().to_owned())
                .collect();
            names.sort();
            return Ok(names);
        }
        if let Some(names) = self.listings.get(&path) {
            return Ok(names.clone());
        }
        // Just the names: the folder may hold more than is worth fetching.
        let script = format!(
            "cd {} 2>/dev/null || exit 2\nfor f in * .[!.]* ..?*; do if [ -e \"$f\" ] || [ -h \"$f\" ]; then printf '%s\\0' \"$f\"; fi; done\n",
            crate::ssh::quote(&path)
        );
        let (code, data) = crate::ssh::output(self.device, &script)?;
        if code != 0 {
            return Err(format!("{path}: not found"));
        }
        let mut names: Vec<String> = data
            .split(|b| *b == 0)
            .filter(|n| !n.is_empty())
            .map(|n| String::from_utf8_lossy(n).into_owned())
            .collect();
        names.sort();
        self.listings.insert(path, names.clone());
        Ok(names)
    }

    fn file_info(&mut self, path: &str) -> Result<Option<BTreeMap<String, String>>, String> {
        let Some(node) = self.node(path)? else {
            return Ok(None);
        };
        let mut info = BTreeMap::new();
        let (ifmt, size) = match &node.kind {
            Kind::File(d) => ("S_IFREG", d.len()),
            Kind::Dir => ("S_IFDIR", 0),
            Kind::Link(t) => {
                info.insert("LinkTarget".to_owned(), t.clone());
                ("S_IFLNK", t.len())
            }
        };
        info.insert("st_ifmt".to_owned(), ifmt.to_owned());
        info.insert("st_size".to_owned(), size.to_string());
        info.insert("st_mtime".to_owned(), (node.mtime * 1_000_000_000).to_string());
        Ok(Some(info))
    }

    fn write_file(&mut self, path: &str, data: &[u8]) -> Result<(), String> {
        let path = clean(path);
        // Its folder made if missing, and what's new in mobile's home given
        // to mobile, as afc2 doesn't need but apps reading it do.
        let script = format!(
            "p={}\nd=\"${{p%/*}}\"\nnd=\nnf=\n\
             if [ ! -d \"$d\" ]; then mkdir -p \"$d\" || exit 1; nd=1; fi\n\
             [ -e \"$p\" ] || nf=1\n\
             cat > \"$p\" || exit 1\n\
             case \"$p\" in /var/mobile/*|/private/var/mobile/*)\n\
             [ -n \"$nd\" ] && chown mobile:mobile \"$d\"\n\
             [ -n \"$nf\" ] && chown mobile:mobile \"$p\" ;;\nesac\nexit 0\n",
            crate::ssh::quote(&path)
        );
        match crate::ssh::run(self.device, &script, Some(data.to_vec()))? {
            0 => {}
            code => return Err(format!("{path}: writing over SSH failed ({code})")),
        }
        self.nodes.insert(path.clone(), Node { kind: Kind::File(data.to_vec()), mtime: 0 });
        self.listings.remove(parent(&path));
        Ok(())
    }

    fn make_dir(&mut self, path: &str) -> Result<(), String> {
        let path = clean(path);
        let script = format!(
            "p={}\nmkdir -p \"$p\" || exit 1\ncase \"$p\" in /var/mobile/*|/private/var/mobile/*) chown mobile:mobile \"$p\" ;; esac\nexit 0\n",
            crate::ssh::quote(&path)
        );
        match crate::ssh::run(self.device, &script, Some(Vec::new()))? {
            0 => {}
            code => return Err(format!("{path}: making the folder over SSH failed ({code})")),
        }
        self.nodes.insert(path.clone(), Node { kind: Kind::Dir, mtime: 0 });
        self.listings.remove(parent(&path));
        Ok(())
    }

    fn walk(&mut self, path: &str) -> Result<Vec<Entry>, String> {
        let path = clean(path);
        self.fetch(std::slice::from_ref(&path), true)?;
        if !matches!(self.nodes.get(&path), Some(Node { kind: Kind::Dir, .. })) {
            return Err(format!("{path}: not found"));
        }
        let prefix = if path == "/" { "/".to_owned() } else { format!("{path}/") };
        let mut entries: Vec<Entry> = self
            .nodes
            .iter()
            .filter(|(k, _)| k.starts_with(&prefix))
            .map(|(k, n)| Entry {
                path: k.clone(),
                size: match &n.kind {
                    Kind::Dir => None,
                    Kind::File(d) => Some(d.len() as u64),
                    Kind::Link(t) => Some(t.len() as u64),
                },
            })
            .collect();
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert_eq!(clean("/var/mobile/"), "/var/mobile");
        assert_eq!(clean("/"), "/");
        assert_eq!(parent("/var/mobile"), "/var");
        assert_eq!(parent("/var"), "/");
    }
}
