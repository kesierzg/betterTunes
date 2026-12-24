//! `bt store`: the App Store account's apps, as iTunes used to show them:
//! what it owns, a search, older versions, and downloads as IPA files that
//! install on a device where that Apple ID is signed in.
//!
//! Apple's store protocol is `ipatool`'s work (github.com/majd/ipatool,
//! MIT), a separate program that keeps the login in the system's keychain.
//! Signing in goes through a terminal of its own made here, so the password
//! is never on a command line, in a file or in a log. Searching and app
//! details come from Apple's public search service and need no account.

use crate::host;
use bettertunes_core::profile;
use clap::{Args, Subcommand};
use serde_json::Value;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

/// Shown when someone has to sign in first.
pub const NOT_SIGNED_IN: &str = "not signed in to the App Store (`bt store login`)";

fn fail(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[derive(Args)]
pub struct StoreArgs {
    #[command(subcommand)]
    command: StoreCommand,
}

#[derive(Subcommand)]
enum StoreCommand {
    /// Sign in with an Apple ID; asks for it, its password and the code
    /// Apple sends. ipatool keeps the login in the system's keychain.
    Login {
        /// The Apple ID; asked for when left out.
        apple_id: Option<String>,
    },
    /// Sign out: the login is removed from this computer.
    Logout,
    /// Who is signed in.
    Account,
    /// List the apps the account owns, delisted ones too.
    Purchases {
        /// Only those with this in their name or bundle ID.
        filter: Option<String>,
    },
    /// Search the App Store for iPhone and iPad apps.
    Search {
        term: String,
        /// The store's country, such as us (default: this computer's).
        #[arg(long)]
        country: Option<String>,
        #[arg(long, default_value_t = 25)]
        limit: u32,
    },
    /// List an app's versions, the newest first.
    Versions {
        /// The app's number or bundle ID.
        app: String,
        /// How many to look up the version number and date of (each takes a
        /// moment).
        #[arg(long, default_value_t = 20)]
        details: usize,
    },
    /// Download apps the account owns (or free ones, after asking) as IPA
    /// files into betterTunes' data folder.
    Get {
        /// Numbers or bundle IDs.
        #[arg(required = true)]
        apps: Vec<String>,
        /// One of the app's versions, by its ID from `versions`.
        #[arg(long)]
        version: Option<String>,
        /// Get the newest version this device runs (UDID or its start),
        /// trying older ones until one fits.
        #[arg(long, conflicts_with = "version")]
        device: Option<String>,
        /// Install it on the device too.
        #[arg(long)]
        install: bool,
        /// Save the IPAs here instead.
        #[arg(long)]
        to: Option<PathBuf>,
        /// Add free apps to the account without asking.
        #[arg(long)]
        yes: bool,
    },
}

/// An app in the store.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct App {
    pub id: u64,
    pub bundle_id: String,
    pub name: String,
    pub version: String,
    /// "Free", "$0.99"; not known for purchases.
    pub price: Option<String>,
    pub seller: Option<String>,
    /// The iOS version the current version needs.
    pub min_ios: Option<String>,
    pub size: Option<u64>,
    /// Address of its icon.
    pub icon: Option<String>,
    /// When it was bought, as Apple writes it ("2012-05-01T...").
    pub purchased: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Account {
    pub name: String,
    pub apple_id: String,
}

fn ipatool() -> Command {
    Command::new(std::env::var_os("BT_IPATOOL").unwrap_or_else(|| "ipatool".into()))
}

fn start_error(e: io::Error) -> String {
    if e.kind() == io::ErrorKind::NotFound {
        "this needs ipatool: `brew install ipatool`, or github.com/majd/ipatool".into()
    } else {
        format!("ipatool: {e}")
    }
}

/// The last JSON object ipatool printed; an error if it says so.
fn answer(output: &str) -> Result<Value, String> {
    let last = output
        .lines()
        .rev()
        .find_map(|l| serde_json::from_str::<Value>(l.get(l.find('{')?..)?.trim()).ok())
        .ok_or("ipatool gave no answer")?;
    match last["error"].as_str() {
        Some(e) if e.contains("failed to get account") => Err(NOT_SIGNED_IN.into()),
        Some(e) => Err(format!("App Store: {e}")),
        None => Ok(last),
    }
}

fn call(args: &[&str]) -> Result<Value, String> {
    let out = ipatool()
        .args(args)
        .args(["--format", "json", "--non-interactive"])
        .stdin(Stdio::null())
        .output()
        .map_err(start_error)?;
    answer(&(String::from_utf8_lossy(&out.stderr) + String::from_utf8_lossy(&out.stdout)))
}

/// Who is signed in, if anyone.
pub fn account() -> Result<Option<Account>, String> {
    match call(&["auth", "info"]) {
        Ok(v) => Ok(Some(Account {
            name: v["name"].as_str().unwrap_or_default().to_owned(),
            apple_id: v["email"].as_str().unwrap_or_default().to_owned(),
        })),
        Err(e) if e == NOT_SIGNED_IN => Ok(None),
        Err(e) => Err(e),
    }
}

pub fn logout() -> Result<(), String> {
    call(&["auth", "revoke"]).map(drop)
}

/// What signing in asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    AppleId,
    Password,
    Code,
}

/// Signs in. `ask` is called for each thing the store wants; `None` stops.
/// `tell` gets what ipatool says meanwhile.
pub fn login(
    mut ask: impl FnMut(Ask) -> io::Result<Option<String>>,
    tell: impl Fn(&str),
) -> Result<Account, String> {
    use std::os::fd::{FromRawFd, OwnedFd};
    let (mut ours, mut theirs) = (0, 0);
    // Safety: openpty fills in two descriptors, owned from here on.
    let (mut ours, theirs) = unsafe {
        let none = std::ptr::null_mut();
        if libc::openpty(&mut ours, &mut theirs, none, none as _, none as _) != 0 {
            return Err(fail(io::Error::last_os_error()));
        }
        for fd in [ours, theirs] {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        (std::fs::File::from_raw_fd(ours), OwnedFd::from_raw_fd(theirs))
    };
    let copy = || theirs.try_clone().map(Stdio::from).map_err(fail);
    let mut child = ipatool()
        .args(["auth", "login", "--format", "json"])
        .stdin(copy()?)
        .stdout(copy()?)
        .stderr(copy()?)
        .spawn()
        .map_err(start_error)?;
    drop(theirs);

    let (mut said, mut seen, mut told) = (Vec::new(), 0, 0);
    let mut buf = [0; 4096];
    // Reading fails (Linux) or ends (macOS) when ipatool has.
    while let Ok(n @ 1..) = ours.read(&mut buf) {
        said.extend(&buf[..n]);
        while let Some(end) = said[told..].iter().position(|&b| b == b'\n') {
            let line = String::from_utf8_lossy(&said[told..told + end]).into_owned();
            told += end + 1;
            // Only its messages: a line can hold the typed Apple ID too.
            let v = line.find('{').and_then(|at| serde_json::from_str::<Value>(line[at..].trim()).ok());
            if let Some(m) = v.as_ref().and_then(|v| v["message"].as_str()) {
                tell(m);
            }
        }
        let new = String::from_utf8_lossy(&said[seen..]).into_owned();
        let wants = [
            ("enter Apple ID", Ask::AppleId),
            ("enter password:", Ask::Password),
            ("enter 2FA code:", Ask::Code),
        ]
        .into_iter()
        .find(|(prompt, _)| new.contains(prompt) && new.trim_end().ends_with(':'));
        let Some((_, what)) = wants else { continue };
        seen = said.len();
        let reply = ask(what).map_err(fail)?.map(|r| r.trim_end_matches(['\r', '\n']).to_owned());
        // A control character would be taken as a key press.
        match reply.filter(|r| !r.is_empty() && !r.chars().any(char::is_control)) {
            Some(r) => ours.write_all(format!("{r}\n").as_bytes()).map_err(fail)?,
            None => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("not signed in".into());
            }
        }
    }
    let _ = child.wait();
    let v = answer(&String::from_utf8_lossy(&said))?;
    if v["success"].as_bool() != Some(true) {
        return Err("not signed in".into());
    }
    Ok(Account {
        name: v["name"].as_str().unwrap_or_default().to_owned(),
        apple_id: v["email"].as_str().unwrap_or_default().to_owned(),
    })
}

/// Everything the account owns for iPhone and iPad, the latest first.
pub fn purchases() -> Result<Vec<App>, String> {
    let mut all: Vec<App> = Vec::new();
    let mut listed = 0;
    for page in 1.. {
        let v = call(&["list-purchases", "--max-results", "100", "--page", &page.to_string()])?;
        let apps = v["apps"].as_array().cloned().unwrap_or_default();
        listed += apps.len();
        for a in &apps {
            // Those that don't say are kept: they're old.
            let mobile = a["platforms"].as_array().is_none_or(|p| {
                p.is_empty() || p.iter().any(|p| matches!(p.as_str(), Some("iphone" | "ipad" | "unknown")))
            });
            let app = App {
                id: a["id"].as_u64().unwrap_or(0),
                bundle_id: a["bundleID"].as_str().unwrap_or_default().into(),
                name: a["name"].as_str().unwrap_or_default().into(),
                version: a["version"].as_str().unwrap_or_default().into(),
                purchased: a["purchaseDate"].as_str().map(str::to_owned),
                ..App::default()
            };
            if mobile && app.id != 0 && !all.iter().any(|b| b.id == app.id) {
                all.push(app);
            }
        }
        let total = v["totalCount"].as_u64().unwrap_or(0) as usize;
        if apps.is_empty() || listed >= total {
            break;
        }
    }
    all.sort_by(|a, b| b.purchased.cmp(&a.purchased));
    Ok(all)
}

/// This computer's country, for the store to search.
fn country() -> String {
    let from = |locale: &str| {
        let c = locale.split(['.', '@']).next()?.split(['_', '-']).next_back()?;
        (c.len() == 2 && locale.contains(['_', '-'])).then(|| c.to_ascii_lowercase())
    };
    let mac = || {
        let out = Command::new("/usr/bin/defaults").args(["read", "-g", "AppleLocale"]).output().ok()?;
        from(String::from_utf8_lossy(&out.stdout).trim())
    };
    mac()
        .or_else(|| ["LC_ALL", "LANG"].iter().find_map(|k| from(&std::env::var(k).ok()?)))
        .unwrap_or_else(|| "us".into())
}

fn itunes(path: &str, query: &[(&str, &str)]) -> Result<Vec<App>, String> {
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(30)).build();
    let mut request = agent.get(&format!("https://itunes.apple.com/{path}"));
    for (k, v) in query {
        request = request.query(k, v);
    }
    let v: Value = request.call().map_err(fail)?.into_json().map_err(fail)?;
    Ok(v["results"].as_array().into_iter().flatten().filter_map(app).collect())
}

fn app(v: &Value) -> Option<App> {
    let text = |k: &str| v[k].as_str().map(str::to_owned);
    Some(App {
        id: v["trackId"].as_u64()?,
        bundle_id: text("bundleId")?,
        name: text("trackName")?,
        version: text("version").unwrap_or_default(),
        price: text("formattedPrice"),
        seller: text("artistName"),
        min_ios: text("minimumOsVersion"),
        size: text("fileSizeBytes").and_then(|s| s.parse().ok()),
        icon: text("artworkUrl100"),
        purchased: None,
    })
}

fn checked_country(c: Option<&str>) -> Result<String, String> {
    match c {
        None => Ok(country()),
        Some(c) if c.len() == 2 && c.chars().all(|c| c.is_ascii_alphabetic()) => Ok(c.to_ascii_lowercase()),
        Some(c) => Err(format!("{c}: a country is two letters, such as us")),
    }
}

pub fn search(term: &str, country: Option<&str>, limit: u32) -> Result<Vec<App>, String> {
    let limit = limit.clamp(1, 200).to_string();
    let country = checked_country(country)?;
    itunes(
        "search",
        &[("term", term), ("country", &country), ("limit", &limit), ("entity", "software")],
    )
}

/// Details (icon, price, the iOS version needed) of apps still in the
/// store; those taken down are left out.
pub fn lookup(ids: &[u64], country: Option<&str>) -> Result<Vec<App>, String> {
    let country = checked_country(country)?;
    let mut all = Vec::new();
    for some in ids.chunks(150) {
        let ids: Vec<String> = some.iter().map(u64::to_string).collect();
        all.extend(itunes("lookup", &[("id", &ids.join(",")), ("country", &country)])?);
    }
    Ok(all)
}

/// How ipatool is told which app: by number or bundle ID.
fn which(app: &str) -> Result<[&str; 2], String> {
    if app.chars().all(|c| c.is_ascii_digit()) && !app.is_empty() {
        Ok(["--app-id", app])
    } else if app.contains('.') && app.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) && !app.starts_with('-') {
        Ok(["--bundle-identifier", app])
    } else {
        Err(format!("{app}: not an app's number or bundle ID (`bt store search` finds them)"))
    }
}

/// The IDs of an app's versions, the newest first.
pub fn versions(app: &str) -> Result<Vec<String>, String> {
    let [k, v] = which(app)?;
    let reply = call(&["list-versions", k, v])?;
    let mut ids: Vec<String> = reply["externalVersionIdentifiers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned).or_else(|| v.as_u64().map(|n| n.to_string())))
        .collect();
    ids.sort_by_key(|id| std::cmp::Reverse(id.parse::<u64>().unwrap_or(0)));
    ids.dedup();
    Ok(ids)
}

/// A version's number and release date.
pub fn version(app: &str, id: &str) -> Result<(String, String), String> {
    let [k, v] = which(app)?;
    let reply = call(&["get-version-metadata", k, v, "--external-version-id", version_id(id)?])?;
    let text = |k: &str| reply[k].as_str().unwrap_or_default().to_owned();
    Ok((text("displayVersion"), text("releaseDate").chars().take(10).collect()))
}

fn version_id(id: &str) -> Result<&str, String> {
    if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) {
        Ok(id)
    } else {
        Err(format!("{id}: not a version's ID (see `bt store versions`)"))
    }
}

/// Where downloads go.
pub fn folder() -> Result<PathBuf, String> {
    Ok(profile::data_dir().map_err(fail)?.join("Apps"))
}

/// What an IPA says about itself.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Ipa {
    pub path: PathBuf,
    /// Its number in the store.
    pub id: Option<u64>,
    pub bundle_id: String,
    pub name: String,
    pub version: String,
    pub min_ios: Option<String>,
    pub size: u64,
    /// Processors it has code for: "armv6", "armv7", "arm64".
    pub processors: Vec<String>,
    /// Whether it opens only with the Apple ID that got it; none if its
    /// program can't be read.
    pub encrypted: Option<bool>,
}

impl Ipa {
    pub fn read(path: &Path) -> Result<Ipa, String> {
        let file = std::fs::File::open(path).map_err(fail)?;
        let size = file.metadata().map_err(fail)?.len();
        let mut zip = zip::ZipArchive::new(file).map_err(fail)?;
        let b = crate::decrypt::bundle(&mut zip)?;
        let mut plist = |name: &str| -> Option<plist::Dictionary> {
            let mut data = Vec::new();
            zip.by_name(name).ok()?.read_to_end(&mut data).ok()?;
            plist::from_bytes(&data).ok()
        };
        let info = plist(&format!("{}Info.plist", b.dir)).ok_or("its Info.plist can't be read")?;
        let bought = plist("iTunesMetadata.plist").unwrap_or_default();
        let text = |d: &plist::Dictionary, k: &str| {
            d.get(k).and_then(|v| v.as_string()).filter(|s| !s.trim().is_empty()).map(str::to_owned)
        };
        let mut start = Vec::new();
        if let Ok(exe) = zip.by_name(&format!("{}{}", b.dir, b.executable)) {
            let _ = exe.take(1 << 30).read_to_end(&mut start);
        }
        Ok(Ipa {
            path: path.to_owned(),
            id: bought.get("itemId").and_then(|v| v.as_unsigned_integer()),
            name: text(&info, "CFBundleDisplayName")
                .or_else(|| text(&bought, "itemName"))
                .or_else(|| text(&info, "CFBundleName"))
                .unwrap_or_else(|| b.id.clone()),
            version: text(&info, "CFBundleShortVersionString")
                .or_else(|| text(&info, "CFBundleVersion"))
                .unwrap_or_default(),
            min_ios: text(&info, "MinimumOSVersion"),
            bundle_id: b.id,
            size,
            processors: processors(&start).into_iter().map(str::to_owned).collect(),
            encrypted: crate::decrypt::encrypted(&start),
        })
    }

    /// Why `on` can't run it, if so.
    pub fn problem(&self, on: &Target) -> Option<String> {
        if let Some(min) = &self.min_ios {
            if numbers(min) > numbers(&on.ios) {
                return Some(format!("needs iOS {min}"));
            }
        }
        // Newer processors run older code, except that iOS 11 dropped 32 bits.
        let runs: &[&str] = match on.processor.as_str() {
            "armv6" => &["armv6"],
            "armv7" | "armv7s" | "armv7k" => &["armv6", "armv7"],
            p if p.starts_with("arm64") && numbers(&on.ios) >= vec![11] => &["arm64"],
            p if p.starts_with("arm64") => &["armv6", "armv7", "arm64"],
            _ => return None,
        };
        if self.processors.is_empty() || self.processors.iter().any(|p| runs.contains(&p.as_str())) {
            return None;
        }
        Some(format!("is only for {} processors", self.processors.join(" and ")))
    }

    /// Its icon: `iTunesArtwork`, in App Store IPAs, as a small JPEG, else
    /// the app's biggest icon as it is (a PNG, often Apple's own variant,
    /// which macOS and iOS read).
    pub fn icon(path: &Path) -> Option<Vec<u8>> {
        let mut zip = zip::ZipArchive::new(std::fs::File::open(path).ok()?).ok()?;
        let mut data = Vec::new();
        if let Ok(f) = zip.by_name("iTunesArtwork") {
            f.take(1 << 24).read_to_end(&mut data).ok()?;
        }
        if data.is_empty() {
            let icons: Vec<String> = zip
                .file_names()
                .filter(|n| {
                    let parts: Vec<String> = n.split('/').map(str::to_lowercase).collect();
                    parts.len() == 3 && parts[1].ends_with(".app") && parts[2].contains("icon") && parts[2].ends_with(".png")
                })
                .map(str::to_owned)
                .collect();
            let best = icons.into_iter().max_by_key(|n| zip.by_name(n).map_or(0, |f| f.size()))?;
            zip.by_name(&best).ok()?.take(1 << 22).read_to_end(&mut data).ok()?;
            return Some(data);
        }
        let small = image::load_from_memory(&data).ok()?.thumbnail(128, 128).to_rgb8();
        let mut out = io::Cursor::new(Vec::new());
        small.write_to(&mut out, image::ImageFormat::Jpeg).ok()?;
        Some(out.into_inner())
    }
}

/// Compares versions number by number.
pub fn numbers(v: &str) -> Vec<u32> {
    let mut n: Vec<u32> = v.split('.').map(|p| p.parse().unwrap_or(0)).collect();
    while n.last() == Some(&0) {
        n.pop();
    }
    n
}

/// What the executable starting with `b` has code for.
fn processors(b: &[u8]) -> Vec<&'static str> {
    let word = |at: usize, big: bool| {
        let w: [u8; 4] = b.get(at..at + 4)?.try_into().ok()?;
        Some(if big { u32::from_be_bytes(w) } else { u32::from_le_bytes(w) })
    };
    let name = |cpu: Option<u32>, sub: Option<u32>| match (cpu?, sub? & 0xFF_FFFF) {
        (12, 6) => Some("armv6"),
        (12, _) => Some("armv7"),
        (0x0100_000C, _) => Some("arm64"),
        _ => None,
    };
    let mut found: Vec<_> = match word(0, true) {
        Some(0xCAFE_BABE) => (0..word(4, true).unwrap_or(0).min(16) as usize)
            .filter_map(|i| name(word(8 + i * 20, true), word(12 + i * 20, true)))
            .collect(),
        Some(0xCEFA_EDFE | 0xCFFA_EDFE) => name(word(4, false), word(8, false)).into_iter().collect(),
        _ => Vec::new(),
    };
    found.dedup();
    found
}

/// A device to find a version for.
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    pub ios: String,
    /// "armv6", "armv7", "arm64"...; empty when it doesn't say.
    pub processor: String,
}

impl Target {
    pub fn of(device: &bettertunes_device::Device) -> Result<Target, String> {
        let mut s = device.session().map_err(fail)?;
        let mut get = |k: &str| {
            s.get_value(k).ok().flatten().and_then(|v| v.as_string().map(str::to_owned))
        };
        Ok(Target {
            ios: get("ProductVersion").ok_or("the device doesn't say which iOS it has")?,
            processor: get("CPUArchitecture").unwrap_or_default(),
        })
    }
}

/// What downloading tells, and asks, whoever started it.
pub trait Watch {
    /// `total` is 0 while it isn't known.
    fn progress(&self, label: &str, done: u64, total: u64);
    fn say(&self, text: &str);
    /// Whether to add this free app to the account.
    fn may_add(&self, app: &str) -> bool;
}

/// Downloads one version (the newest without one) into `dir` and returns
/// it. An app the account doesn't own is added if it's free and `watch`
/// agrees.
pub fn download(app: &str, version: Option<&str>, dir: &Path, watch: &dyn Watch) -> Result<Ipa, String> {
    let [k, v] = which(app)?;
    std::fs::create_dir_all(dir).map_err(fail)?;
    clear_stopped(dir);
    // A folder of its own, so half a file is never taken for an app.
    let tmp = dir.join(format!(".getting-{}-{app}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(fail)?;
    let result = (|| {
        let file = tmp.join("app.ipa");
        let size = match version {
            None => app.parse().ok().and_then(|id| lookup(&[id], None).ok()?.first()?.size),
            Some(_) => None,
        };
        let get = |more: &[&str]| -> Result<Value, String> {
            let mut c = ipatool();
            c.args(["download", k, v, "--output"]).arg(&file).args(more);
            if let Some(id) = version {
                c.args(["--external-version-id", version_id(id)?]);
            }
            c.args(["--format", "json", "--non-interactive"]);
            run_watched(c, &tmp, size.unwrap_or(0), app, watch)
        };
        match get(&[]) {
            Err(e) if e.contains("license is required") => {
                if !watch.may_add(app) {
                    return Err(format!("{app} isn't among the account's apps"));
                }
                get(&["--purchase"]).map_err(|e| {
                    if e.contains("paid apps") {
                        format!("{app} isn't free, and has to be bought in the App Store first")
                    } else {
                        e
                    }
                })?
            }
            other => other?,
        };
        let ipa = Ipa::read(&file)?;
        let clean = |s: &str| s.replace(['/', ':', '\\', '\0', '\n'], "-").trim_start_matches('.').trim().to_owned();
        let to = dir.join(format!("{} {} ({}).ipa", clean(&ipa.name), clean(&ipa.version), clean(&ipa.bundle_id)));
        std::fs::rename(&file, &to).map_err(fail)?;
        Ok(Ipa { path: to, ..ipa })
    })();
    let _ = std::fs::remove_dir_all(&tmp);
    result
}

/// Removes what downloads that were stopped half way left.
fn clear_stopped(dir: &Path) {
    for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = f.file_name().to_string_lossy().into_owned();
        let pid = name.strip_prefix(".getting-").and_then(|r| r.split('-').next()?.parse::<i32>().ok());
        // Safety: signal 0 only asks whether the process is there.
        if pid.is_some_and(|p| p > 0 && unsafe { libc::kill(p, 0) } != 0) {
            let _ = std::fs::remove_dir_all(f.path());
        }
    }
}

/// Runs a download, telling its progress by what's in its folder.
fn run_watched(mut c: Command, dir: &Path, total: u64, app: &str, watch: &dyn Watch) -> Result<Value, String> {
    let mut child = c
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(start_error)?;
    let (mut out, mut err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    // Its answers are a line or two, and never fill a pipe.
    loop {
        let done = child.try_wait().map_err(fail)?.is_some();
        let have = std::fs::read_dir(dir)
            .map(|d| d.flatten().filter_map(|f| f.metadata().ok()).map(|m| m.len()).max().unwrap_or(0))
            .unwrap_or(0);
        watch.progress(&format!("Downloading {app}"), have, total);
        if done {
            break;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    let mut text = String::new();
    let _ = err.read_to_string(&mut text);
    let _ = out.read_to_string(&mut text);
    answer(&text)
}

/// Downloads the newest version `target` runs. The store doesn't say what
/// a version needs, so versions are downloaded and looked at, halving what's
/// left each time.
pub fn download_for(app: &str, target: &Target, dir: &Path, watch: &dyn Watch) -> Result<Ipa, String> {
    // Tried in a folder of their own; only the one that fits is kept.
    let trying = dir.join(format!(".getting-{}-tries-{app}", std::process::id()));
    let best = newest_for(app, target, &trying, watch).and_then(|ipa| {
        let to = dir.join(ipa.path.file_name().unwrap_or_default());
        std::fs::rename(&ipa.path, &to).map_err(fail)?;
        Ok(Ipa { path: to, ..ipa })
    });
    let _ = std::fs::remove_dir_all(&trying);
    best
}

fn newest_for(app: &str, target: &Target, trying: &Path, watch: &dyn Watch) -> Result<Ipa, String> {
    which(app)?;
    let _ = std::fs::remove_dir_all(trying);
    // A folder each: two builds of a version have the same file name.
    let mut tries = 0;
    let mut get = |app: &str, version: Option<&str>| {
        tries += 1;
        download(app, version, &trying.join(tries.to_string()), watch)
    };
    let had = |ipa: &Ipa| {
        let _ = std::fs::remove_file(&ipa.path);
    };
    let newest = get(app, None)?;
    let Some(why) = newest.problem(target) else { return Ok(newest) };
    watch.say(&format!("{} {} {why}; looking for an older version.", newest.name, newest.version));
    had(&newest);
    let id = newest.id.map_or_else(|| app.to_owned(), |id| id.to_string());
    let ids = versions(&id)?;
    // The first that fits is in low..high (the newest, at 0, doesn't).
    let (mut low, mut high) = (1, ids.len());
    let mut best: Option<Ipa> = None;
    let mut trouble = None;
    while low < high {
        let mid = low + (high - low) / 2;
        match get(&id, Some(&ids[mid])) {
            Ok(ipa) => {
                let problem = ipa.problem(target);
                watch.say(&format!("  {}: {}", ipa.version, problem.as_deref().unwrap_or("runs on it")));
                if problem.is_none() {
                    if let Some(b) = best.replace(ipa) {
                        had(&b);
                    }
                    high = mid;
                } else {
                    had(&ipa);
                    low = mid + 1;
                }
            }
            // Some old versions can't be had any more: try newer ones.
            Err(e) => {
                watch.say(&format!("  version {}: {e}", ids[mid]));
                trouble = Some(e);
                high = mid;
            }
        }
    }
    best.ok_or_else(|| match trouble {
        Some(e) => format!("no version for iOS {} could be downloaded ({e})", target.ios),
        None => format!("no version of {} runs on iOS {}", newest.name, target.ios),
    })
}

/// Tells the host, for the commands.
struct Told {
    yes: bool,
}

impl Watch for Told {
    fn progress(&self, label: &str, done: u64, total: u64) {
        let mb = |b: u64| (b / 1_000_000) as usize;
        if total > 0 {
            host::get().progress(host::Progress::Update {
                label: label.into(),
                done: mb(done.min(total)),
                total: mb(total).max(1),
                detail: "MB".into(),
            });
        } else if done == 0 {
            host::get().progress(host::Progress::Step(label.into()));
        }
    }
    fn say(&self, text: &str) {
        crate::note!("{text}");
    }
    fn may_add(&self, app: &str) -> bool {
        let name = app.parse().ok().and_then(|id| Some(lookup(&[id], None).ok()?.first()?.name.clone()));
        let name = name.unwrap_or_else(|| app.to_owned());
        self.yes
            || host::get()
                .confirm(&format!("{name} isn't among the account's apps. If it's free, add it?"), true)
                .ok()
                .flatten()
                .unwrap_or(false)
    }
}

pub fn run(args: StoreArgs, out: &mut impl Write) -> io::Result<ExitCode> {
    Ok(match command(args.command, out) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            crate::note!("bt: {e}");
            ExitCode::FAILURE
        }
    })
}

/// Signs in, asking through the host for what isn't given.
pub fn login_asking(apple_id: Option<String>) -> Result<Account, String> {
    let mut apple_id = apple_id;
    let step = |text: &str| host::get().progress(host::Progress::Step(text.into()));
    step("Starting ipatool");
    let result = login(
        |what| {
            let answer = match what {
                Ask::AppleId => match apple_id.take() {
                    Some(id) => Ok(Some(id)),
                    None => host::get().text("Apple ID"),
                },
                Ask::Password => host::get().password("Password for the Apple ID"),
                Ask::Code => host::get().text("Code Apple sent to your devices (6 digits)"),
            };
            step(match what {
                Ask::AppleId => "Apple ID entered",
                Ask::Password => "Password sent; waiting for Apple (the first time this can take a few minutes)",
                Ask::Code => "Code sent; waiting for Apple",
            });
            answer
        },
        |text| crate::note!("ipatool: {text}"),
    );
    host::get().progress(host::Progress::End);
    result
}

fn command(command: StoreCommand, out: &mut impl Write) -> Result<(), String> {
    match command {
        StoreCommand::Login { apple_id } => {
            let a = login_asking(apple_id)?;
            writeln!(out, "Signed in as {} ({}).", a.name, a.apple_id).map_err(fail)
        }
        StoreCommand::Logout => {
            logout()?;
            writeln!(out, "Signed out.").map_err(fail)
        }
        StoreCommand::Account => {
            let a = account()?.ok_or(NOT_SIGNED_IN)?;
            writeln!(out, "{} ({})", a.name, a.apple_id).map_err(fail)
        }
        StoreCommand::Purchases { filter } => {
            let filter = filter.unwrap_or_default().to_lowercase();
            let mut apps = purchases()?;
            apps.retain(|a| {
                a.name.to_lowercase().contains(&filter) || a.bundle_id.to_lowercase().contains(&filter)
            });
            for a in &apps {
                let date = a.purchased.as_deref().and_then(|d| d.get(..10)).unwrap_or("");
                writeln!(out, "{:<11} {date:<10}  {}  ({})", a.id, a.name, a.bundle_id).map_err(fail)?;
            }
            writeln!(out, "{} apps", apps.len()).map_err(fail)
        }
        StoreCommand::Search { term, country, limit } => {
            for a in search(&term, country.as_deref(), limit)? {
                let needs = a.min_ios.map(|v| format!(", iOS {v}")).unwrap_or_default();
                writeln!(
                    out,
                    "{:<11} {}  {}  ({}{needs})  {}",
                    a.id,
                    a.name,
                    a.version,
                    a.bundle_id,
                    a.price.unwrap_or_default()
                )
                .map_err(fail)?;
            }
            Ok(())
        }
        StoreCommand::Versions { app, details } => {
            let ids = versions(&app)?;
            for (i, id) in ids.iter().enumerate() {
                let about = match i < details {
                    true => version(&app, id).map_or_else(|e| e, |(v, date)| format!("{v:<12} {date}")),
                    false => String::new(),
                };
                writeln!(out, "{id:<12} {about}").map_err(fail)?;
            }
            writeln!(out, "{} versions", ids.len()).map_err(fail)
        }
        StoreCommand::Get { apps, version, device, install, to, yes } => {
            if version.is_some() && apps.len() > 1 {
                return Err("--version goes with one app".into());
            }
            let dir = to.map_or_else(folder, Ok)?;
            let device = match device.is_some() || install {
                true => Some(crate::device::pick(device.as_deref()).ok_or("no device to get it for")?),
                false => None,
            };
            let target = device.as_ref().map(Target::of).transpose()?;
            let watch = Told { yes };
            let mut failed = 0;
            for app in &apps {
                let got = match (&target, &version) {
                    (Some(t), None) => download_for(app, t, &dir, &watch),
                    _ => download(app, version.as_deref(), &dir, &watch),
                };
                host::get().progress(host::Progress::End);
                let result = got.and_then(|ipa| {
                    writeln!(out, "Got {} {}: {}", ipa.name, ipa.version, ipa.path.display()).map_err(fail)?;
                    match (&device, install) {
                        (Some(d), true) => {
                            if let Some(why) = target.as_ref().and_then(|t| ipa.problem(t)) {
                                return Err(format!("not installed: it {why}"));
                            }
                            crate::apps::install_one(d, &ipa.path, out)?;
                            writeln!(out, "\n  Installed. It opens where this Apple ID is signed in.").map_err(fail)
                        }
                        _ => Ok(()),
                    }
                });
                if let Err(e) = result {
                    crate::note!("{app}: {e}");
                    if e == NOT_SIGNED_IN {
                        return Err(e);
                    }
                    failed += 1;
                }
            }
            match failed {
                0 => Ok(()),
                n => Err(format!("{n} of {} apps failed", apps.len())),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_answers() {
        let e = r#"{"level":"error","error":"failed to get account: failed to get item: x","success":false}"#;
        assert_eq!(answer(e), Err(NOT_SIGNED_IN.into()));
        assert_eq!(answer("enter password: ***\r\n{\"success\":true}\n").unwrap()["success"], true);
        assert!(answer("").is_err());
    }

    #[test]
    fn takes_only_apps_and_versions() {
        assert_eq!(which("123"), Ok(["--app-id", "123"]));
        assert_eq!(which("com.example.app"), Ok(["--bundle-identifier", "com.example.app"]));
        for bad in ["", "-x.y", "some app", "x"] {
            assert!(which(bad).is_err(), "{bad}");
        }
        assert!(version_id("--output").is_err());
        assert!(checked_country(Some("usa")).is_err());
    }

    #[test]
    fn tells_what_a_device_runs() {
        let on = |ios: &str, processor: &str| Target { ios: ios.into(), processor: processor.into() };
        let ipa = |min: &str, processors: &[&str]| Ipa {
            min_ios: Some(min.into()),
            processors: processors.iter().map(|p| p.to_string()).collect(),
            ..Ipa::default()
        };
        assert_eq!(ipa("4.2", &["armv6"]).problem(&on("4.2.1", "armv6")), None);
        assert_eq!(ipa("4.3", &["armv6"]).problem(&on("4.2.1", "armv6")).unwrap(), "needs iOS 4.3");
        assert!(ipa("4.0", &["armv7"]).problem(&on("4.2.1", "armv6")).is_some());
        assert_eq!(ipa("9.0", &["armv7", "arm64"]).problem(&on("9.3.5", "armv7s")), None);
        assert!(ipa("8.0", &["armv7"]).problem(&on("11.0", "arm64")).is_some());
        assert_eq!(ipa("8.0", &["armv7"]).problem(&on("10.3.3", "arm64")), None);
        assert_eq!(ipa("10.0", &[]).problem(&on("10", "")), None);
    }

    #[test]
    fn reads_an_executables_processors() {
        let mut fat = vec![0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 2];
        for (cpu, sub) in [(12u32, 9u32), (0x0100_000C, 0)] {
            fat.extend(cpu.to_be_bytes());
            fat.extend(sub.to_be_bytes());
            fat.extend([0; 12]);
        }
        assert_eq!(processors(&fat), ["armv7", "arm64"]);
        assert_eq!(processors(&[0xCE, 0xFA, 0xED, 0xFE, 12, 0, 0, 0, 6, 0, 0, 0]), ["armv6"]);
        assert!(processors(b"#!/bin/sh").is_empty());
    }

    /// An IPA of `com.example.game` for armv6 or armv7.
    fn make_ipa(path: &Path, version: &str, min: &str, sub: u8) {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let info = format!(
            "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict>\
             <key>CFBundleIdentifier</key><string>com.example.game</string>\
             <key>CFBundleExecutable</key><string>Game</string>\
             <key>CFBundleDisplayName</key><string>Old/Game</string>\
             <key>CFBundleShortVersionString</key><string>{version}</string>\
             <key>MinimumOSVersion</key><string>{min}</string></dict></plist>"
        );
        let exe = [0xCE, 0xFA, 0xED, 0xFE, 12, 0, 0, 0, sub, 0, 0, 0];
        for (name, data) in [("Info.plist", info.as_bytes()), ("Game", &exe[..])] {
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file(format!("Payload/Game.app/{name}"), options).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
    }

    struct Quiet(std::cell::RefCell<Vec<String>>, bool);
    impl Watch for Quiet {
        fn progress(&self, _: &str, _: u64, _: u64) {}
        fn say(&self, text: &str) {
            self.0.borrow_mut().push(text.into());
        }
        fn may_add(&self, _: &str) -> bool {
            self.1
        }
    }

    /// The whole way with a script in ipatool's place, which asks in its
    /// terminal as ipatool does.
    #[test]
    fn signs_in_and_downloads() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("bt-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Versions 10 (the oldest) to 17; those up to 12 run on iOS 3.1.3.
        for v in 10..18 {
            let min = if v <= 12 { "3.0" } else { "4.3" };
            let sub = if v <= 14 { 6 } else { 9 };
            make_ipa(&dir.join(format!("{v}.ipa")), &format!("1.{v}"), min, sub);
        }
        let tool = dir.join("ipatool");
        let script = r#"#!/bin/sh
cd "$(dirname "$0")"
echo "$*" >> log
case "$1 $2" in
"auth login")
    [ -t 0 ] || exit 9
    printf 'enter Apple ID (email address or phone number): ' >&2; read id
    stty -echo; printf 'enter password: ' >&2; read pass; stty echo; echo >&2
    echo '{"level":"info","message":"preparing authentication"}'
    printf 'enter 2FA code: ' >&2; read code
    [ "$pass/$code" = 'pass "word"/123456' ] || { echo '{"error":"wrong","success":false}'; exit 1; }
    echo '{"name":"Some One","email":"'"$id"'","success":true}' ;;
"list-purchases "*)
    case "$*" in
    *"--page 1 "*) echo '{"count":2,"totalCount":3,"page":1,"apps":[{"id":1,"bundleID":"a.a","name":"A","version":"1","price":0,"purchaseDate":"2010-01-01T00:00:00Z","platforms":["iphone"]},{"id":2,"bundleID":"b.b","name":"B","version":"1","price":0,"platforms":["macos"]}]}' ;;
    *) echo '{"count":1,"totalCount":3,"page":2,"apps":[{"id":3,"bundleID":"c.c","name":"C","version":"1","price":0,"purchaseDate":"2012-01-01T00:00:00Z"}]}' ;;
    esac ;;
"list-versions "*) echo '{"externalVersionIdentifiers":["10","11","12","13","14","15","16","17"],"success":true}' ;;
"download "*)
    v=17; out=
    while [ $# -gt 0 ]; do
        case "$1" in
        --output) out=$2 ;;
        --external-version-id) v=$2 ;;
        --purchase) touch owned ;;
        esac
        shift
    done
    [ -f owned ] || { echo '{"error":"license is required","success":false}' >&2; exit 1; }
    cp "$v.ipa" "$out"; echo '{"output":"x","purchased":false,"success":true}' ;;
*) echo '{"error":"failed to get account: x","success":false}'; exit 1 ;;
esac
"#;
        std::fs::write(&tool, script).unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::env::set_var("BT_IPATOOL", &tool);

        assert_eq!(account(), Ok(None));
        let mut asked = Vec::new();
        let told = std::cell::RefCell::new(Vec::new());
        let who = login(
            |what| {
                asked.push(what);
                Ok(Some(match what {
                    Ask::AppleId => "some@example.com".into(),
                    Ask::Password => "pass \"word\"".into(),
                    Ask::Code => "123456".into(),
                }))
            },
            |text| told.borrow_mut().push(text.to_owned()),
        )
        .unwrap();
        assert_eq!(*told.borrow(), ["preparing authentication"]);
        assert_eq!(asked, [Ask::AppleId, Ask::Password, Ask::Code]);
        assert_eq!((who.name.as_str(), who.apple_id.as_str()), ("Some One", "some@example.com"));
        // Nothing secret on the command line.
        assert!(!std::fs::read_to_string(dir.join("log")).unwrap().contains("word"));
        // Stopping at the password.
        assert!(login(|w| Ok((w == Ask::AppleId).then(|| "x@example.com".into())), |_| ()).is_err());

        let ids: Vec<u64> = purchases().unwrap().iter().map(|a| a.id).collect();
        assert_eq!(ids, [3, 1]);

        let to = dir.join("Apps");
        let app = "com.example.game";
        let old = Target { ios: "3.1.3".into(), processor: "armv6".into() };
        // Not owned, and not to be added.
        assert!(download(app, None, &to, &Quiet(Default::default(), false)).is_err());
        let yes = Quiet(Default::default(), true);
        let got = download_for(app, &old, &to, &yes).unwrap();
        assert_eq!(got.version, "1.12");
        assert_eq!(got.path, to.join("Old-Game 1.12 (com.example.game).ipa"));
        // Only that one is kept.
        assert_eq!(std::fs::read_dir(&to).unwrap().count(), 1);
        let new = Target { ios: "6.1".into(), processor: "armv7".into() };
        assert_eq!(download_for(app, &new, &to, &yes).unwrap().version, "1.17");
        let older = Target { ios: "2.2".into(), processor: "armv6".into() };
        assert!(download_for(app, &older, &to, &yes).unwrap_err().contains("runs on iOS 2.2"));
        std::env::remove_var("BT_IPATOOL");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
