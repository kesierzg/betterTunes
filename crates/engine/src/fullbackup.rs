//! `bt device full-backup` and `full-restore`: whole-device backups in
//! iTunes' format, through the device's backup service: mobilebackup2 on
//! iPhone OS 4 and later, the older mobilebackup before.

use bettertunes_core::profile;
use bettertunes_device::afc::{self, Afc};
use bettertunes_device::backup::{self, Progress, RestoreOptions, Session};
use bettertunes_device::backup1;
use bettertunes_device::Device;
use plist::{Dictionary, Value};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Files iTunes copies from `/iTunes_Control/iTunes` into Info.plist.
const ITUNES_FILES: [&str; 11] = [
    "ApertureAlbumPrefs",
    "IC-Info.sidb",
    "IC-Info.sidv",
    "PhotosFolderAlbums",
    "PhotosFolderName",
    "PhotosFolderPrefs",
    "VoiceMemos.plist",
    "iPhotoAlbumPrefs",
    "iTunesApplicationIDs",
    "iTunesPrefs",
    "iTunesPrefs.plist",
];

/// Where full backups go unless told otherwise: one folder per device
/// inside, as in iTunes' MobileSync/Backup.
pub fn default_dir() -> io::Result<PathBuf> {
    Ok(profile::data_dir()
        .map_err(io::Error::other)?
        .join("backups")
        .join("full"))
}

pub fn run_backup(
    device: &Device,
    base: Option<PathBuf>,
    full: bool,
    out: &mut impl Write,
) -> Result<(), String> {
    let result = backup_here(device, base, full, out);
    // Apple's tool backs up iOS 4 and later; also when betterTunes' own
    // backup failed, which is when it matters most.
    if firmware(device).is_ok_and(|f| major(&f) >= 4) {
        crate::applebackup::after_full_backup(device, out);
    }
    result
}

fn backup_here(
    device: &Device,
    base: Option<PathBuf>,
    full: bool,
    out: &mut impl Write,
) -> Result<(), String> {
    let base = match base {
        Some(b) => b,
        None => default_dir().map_err(|e| e.to_string())?,
    };
    let firmware = firmware(device)?;
    if major(&firmware) < 4 {
        return run_backup_old(device, &base, out);
    }
    let mut lockdown = device.session().map_err(|e| e.to_string())?;
    let encrypted = backup::will_encrypt(&mut lockdown).unwrap_or(false);
    drop(lockdown);
    let dir = base.join(&device.udid);
    let incremental = !full && dir.join("Status.plist").exists();
    let _ = writeln!(
        out,
        "{} backup of {} to {}{}",
        if incremental { "Updating the" } else { "Full" },
        device.udid,
        dir.display(),
        if encrypted {
            " (encrypted: the device has a backup password set)"
        } else {
            ""
        }
    );
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    let mut afc = Afc::new(
        device
            .start_service(afc::SERVICE)
            .map_err(|e| e.to_string())?,
    );
    let info = info_plist(device, &mut afc).map_err(|e| e.to_string())?;
    plist::to_file_xml(dir.join("Info.plist"), &Value::Dictionary(info))
        .map_err(|e| e.to_string())?;

    let lock = crate::push::begin(device, &mut afc).map_err(|e| e.to_string())?;
    let started = Instant::now();
    let result = Session::open(device)
        .and_then(|s| s.backup(&device.udid, &base, full, show_progress("Backing up")));
    let _ = crate::push::end(device, &mut afc, lock);
    let done = result.map_err(|e| e.to_string())?;
    let _ = writeln!(
        out,
        "Backed up {} files ({:.1} MB) in {:.0} s.",
        done.files,
        done.bytes as f64 / 1e6,
        started.elapsed().as_secs_f64()
    );
    Ok(())
}

/// Before iPhone OS 4: the device sends everything each time (settings,
/// contacts, calendars, messages, app data; a few hundred KB on 1.x), so
/// every backup is full. The last one is replaced only once the new one
/// has fully arrived.
fn run_backup_old(device: &Device, base: &Path, out: &mut impl Write) -> Result<(), String> {
    let dir = base.join(&device.udid);
    let _ = writeln!(out, "Backup of {} to {}", device.udid, dir.display());
    std::fs::create_dir_all(base).map_err(|e| e.to_string())?;
    let mut afc = Afc::new(
        device
            .start_service(afc::SERVICE)
            .map_err(|e| e.to_string())?,
    );
    let info = info_plist(device, &mut afc).map_err(|e| e.to_string())?;
    let lock = crate::push::begin(device, &mut afc).map_err(|e| e.to_string())?;
    let started = Instant::now();
    let result = backup1::backup(device, &dir, show_progress("Backing up"));
    let _ = crate::push::end(device, &mut afc, lock);
    let done = result.map_err(|e| e.to_string())?;
    plist::to_file_xml(dir.join("Info.plist"), &Value::Dictionary(info))
        .map_err(|e| e.to_string())?;
    let _ = writeln!(
        out,
        "Backed up {} files ({:.1} KB) in {:.0} s.",
        done.files,
        done.bytes as f64 / 1e3,
        started.elapsed().as_secs_f64()
    );
    Ok(())
}

pub struct RestoreArgs {
    pub base: Option<PathBuf>,
    /// UDID of the device the backup was made from; this device's own by
    /// default.
    pub source: Option<String>,
    pub options: RestoreOptions,
}

pub fn run_restore(device: &Device, args: RestoreArgs, out: &mut impl Write) -> Result<(), String> {
    let base = match args.base {
        Some(b) => b,
        None => default_dir().map_err(|e| e.to_string())?,
    };
    let source = args.source.unwrap_or_else(|| device.udid.clone());
    let dir = base.join(&source);
    if !dir.join("Manifest.plist").exists() && !dir.join("Manifest.mbdb").exists() {
        return Err(format!("no backup of {source} in {}", base.display()));
    }
    describe(&dir, out);
    let old_device = major(&firmware(device)?) < 4;
    if backup1::is_backup(&dir) != old_device {
        return Err(if old_device {
            "this backup is from iPhone OS 4 or later; this device needs one made before 4".into()
        } else {
            "this backup is from before iPhone OS 4; this device needs one made on 4 or later".into()
        });
    }
    if old_device {
        return run_restore_old(device, &dir, &args.options, out);
    }
    let mut afc = Afc::new(
        device
            .start_service(afc::SERVICE)
            .map_err(|e| e.to_string())?,
    );
    let lock = crate::push::begin(device, &mut afc).map_err(|e| e.to_string())?;
    let started = Instant::now();
    let result = Session::open(device).and_then(|s| {
        s.restore(
            &device.udid,
            &source,
            &base,
            &args.options,
            show_progress("Restoring"),
        )
    });
    // The device may already be restarting.
    let _ = crate::push::end(device, &mut afc, lock);
    let done = result.map_err(|e| e.to_string())?;
    // The device always reads the backup's index: Status.plist and up to
    // three Manifest files.
    if done.files <= 4 {
        return Err("the device took nothing from the backup but its index, so nothing was restored".into());
    }
    let _ = writeln!(
        out,
        "Restored {} files ({:.1} MB) in {:.0} s.{}",
        done.files,
        done.bytes as f64 / 1e6,
        started.elapsed().as_secs_f64(),
        if args.options.reboot {
            " The device restarts now."
        } else {
            ""
        }
    );
    Ok(())
}

fn run_restore_old(
    device: &Device,
    dir: &Path,
    options: &RestoreOptions,
    out: &mut impl Write,
) -> Result<(), String> {
    // Checked before anything is sent: every file the manifest lists.
    let files = backup1::open(dir).map_err(|e| e.to_string())?.files.len();
    if options.password.is_some() {
        let _ = writeln!(out, "(--password doesn't apply before iPhone OS 4.)");
    }
    let mut afc = Afc::new(
        device
            .start_service(afc::SERVICE)
            .map_err(|e| e.to_string())?,
    );
    let lock = crate::push::begin(device, &mut afc).map_err(|e| e.to_string())?;
    let started = Instant::now();
    let flags = backup1::RestoreFlags {
        notify_springboard: options.reboot,
        preserve_settings: options.preserve_settings,
    };
    let result = backup1::restore(device, dir, flags, show_progress("Restoring"));
    let _ = crate::push::end(device, &mut afc, lock);
    let done = result.map_err(|e| e.to_string())?;
    let _ = writeln!(
        out,
        "Restored {} of {files} files ({:.1} KB) in {:.0} s.{}",
        done.files,
        done.bytes as f64 / 1e3,
        started.elapsed().as_secs_f64(),
        if options.reboot {
            " The device restarts now."
        } else {
            ""
        }
    );
    Ok(())
}

/// Whether restoring this backup folder takes a password.
pub fn is_encrypted(dir: &Path) -> bool {
    plist::from_file::<_, Value>(dir.join("Manifest.plist"))
        .ok()
        .and_then(|v| v.as_dictionary()?.get("IsEncrypted")?.as_boolean())
        .unwrap_or(false)
}

/// Prints what a backup folder holds: device, firmware and date.
pub fn describe(dir: &Path, out: &mut impl Write) {
    let Ok(Value::Dictionary(info)) = plist::from_file::<_, Value>(dir.join("Info.plist")) else {
        return;
    };
    let get = |k: &str| info.get(k).and_then(Value::as_string).unwrap_or("?");
    let date = info
        .get("Last Backup Date")
        .and_then(Value::as_date)
        .map(|d| d.to_xml_format())
        .unwrap_or_default();
    // iPhone OS 1.x has no product name ("iPhone OS").
    let os = match info.get("Product Name").and_then(Value::as_string) {
        Some(name) => format!("{name} {}", get("Product Version")),
        None => format!("iPhone OS {}", get("Product Version")),
    };
    let _ = writeln!(
        out,
        "Backup of \"{}\" ({}, {os}), made {date}",
        get("Device Name"),
        get("Product Type"),
    );
}

/// Progress in percent when the device says it, with files and megabytes
/// so far as the detail. The stage ends when the closure is dropped.
fn show_progress(label: &'static str) -> impl FnMut(&Progress) {
    let mut last = Instant::now();
    let mut bar = crate::progress::Bar::new();
    move |p: &Progress| {
        if last.elapsed().as_millis() < 250 {
            return;
        }
        last = Instant::now();
        let detail = format!("{} files, {:.1} MB", p.files, p.bytes as f64 / 1e6);
        let percent = p.percent.map_or(0, |p| p.clamp(0.0, 100.0) as usize);
        bar.update(label, percent, 100, &detail);
    }
}

fn firmware(device: &Device) -> Result<String, String> {
    let mut lockdown = device.session().map_err(|e| e.to_string())?;
    Ok(lockdown
        .get_value("ProductVersion")
        .map_err(|e| e.to_string())?
        .and_then(|v| v.as_string().map(str::to_owned))
        .unwrap_or_default())
}

fn major(version: &str) -> u32 {
    version
        .split('.')
        .next()
        .and_then(|m| m.parse().ok())
        .unwrap_or(0)
}

/// The Info.plist iTunes writes next to a backup: what the device is, when
/// it was backed up, and some iTunes data. Restores and backup browsers
/// read it.
fn info_plist(device: &Device, afc: &mut Afc) -> bettertunes_device::Result<Dictionary> {
    let mut lockdown = device.session()?;
    let mut all = match lockdown.get_domain_value(None, None)? {
        Some(Value::Dictionary(d)) => d,
        _ => Dictionary::new(),
    };
    let mut take = |key: &str| all.remove(key);
    let mut info = Dictionary::new();
    let put = |info: &mut Dictionary, name: &str, v: Option<Value>| {
        if let Some(v) = v {
            info.insert(name.into(), v);
        }
    };
    put(&mut info, "Build Version", take("BuildVersion"));
    let name = take("DeviceName");
    put(&mut info, "Device Name", name.clone());
    put(&mut info, "Display Name", name);
    put(&mut info, "GUID", Some(random_guid().into()));
    put(&mut info, "ICCID", take("IntegratedCircuitCardIdentity"));
    put(
        &mut info,
        "IMEI",
        take("InternationalMobileEquipmentIdentity"),
    );
    put(&mut info, "MEID", take("MobileEquipmentIdentifier"));
    put(&mut info, "Phone Number", take("PhoneNumber"));
    put(
        &mut info,
        "Last Backup Date",
        Some(Value::Date(std::time::SystemTime::now().into())),
    );
    put(&mut info, "Product Name", take("ProductName"));
    put(&mut info, "Product Type", take("ProductType"));
    put(&mut info, "Product Version", take("ProductVersion"));
    put(&mut info, "Serial Number", take("SerialNumber"));
    put(
        &mut info,
        "Target Identifier",
        Some(device.udid.clone().into()),
    );
    put(&mut info, "Target Type", Some("Device".into()));
    put(
        &mut info,
        "Unique Identifier",
        Some(device.udid.to_uppercase().into()),
    );
    put(&mut info, "iTunes Version", Some("12.8.3".into()));
    if let Ok(Some(settings)) = lockdown.get_domain_value(Some("com.apple.iTunes"), None) {
        info.insert("iTunes Settings".into(), settings);
    }
    drop(lockdown);

    let mut files = Dictionary::new();
    for name in ITUNES_FILES {
        if let Ok(data) = afc.read_file(&format!("/iTunes_Control/iTunes/{name}")) {
            files.insert(name.into(), Value::Data(data));
        }
    }
    info.insert("iTunes Files".into(), Value::Dictionary(files));

    let apps = bettertunes_device::apps::Installer::connect(device)
        .and_then(|mut i| i.list(false))
        .map(|apps| apps.into_iter().map(|a| Value::String(a.id)).collect())
        .unwrap_or_default();
    info.insert("Installed Applications".into(), Value::Array(apps));
    Ok(info)
}

fn random_guid() -> String {
    let mut bytes = [0u8; 16];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = io::Read::read_exact(&mut f, &mut bytes);
    }
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}
