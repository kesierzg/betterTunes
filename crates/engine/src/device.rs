//! `bt device`: back up and clear the music on an iPhone or iPod touch,
//! and whole-device backups.

use bettertunes_core::profile;
use bettertunes_device::afc::{self, Afc};
use bettertunes_device::{find_devices, Device};
use clap::{Args, Subcommand};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Args)]
pub struct DeviceArgs {
    /// UDID (or its start) of the device; needed only when several are
    /// connected.
    #[arg(short, long, global = true)]
    device: Option<String>,

    #[command(subcommand)]
    command: DeviceCommand,
}

#[derive(Subcommand)]
enum DeviceCommand {
    /// Sync over Wi-Fi: `on` or `off` (with the device on USB), or without
    /// either, whether it's on. With it on, the device can be synced and
    /// managed whenever it's on the same network.
    Wifi {
        #[arg(value_parser = ["on", "off"])]
        state: Option<String>,
    },
    /// Show everything about the device: model, hardware, identifiers,
    /// phone, security and management, accessibility, storage (by kind),
    /// battery, and with afc2 what the jailbreak installed.
    Info {
        /// Leave out what takes a while (storage by kind, jailbreak).
        #[arg(long)]
        quick: bool,
        /// Print everything the device answers, unprocessed, as a plist.
        #[arg(long)]
        raw: bool,
    },
    /// Rename the device (shown on it, in iTunes, and in betterTunes).
    Rename { name: String },
    /// Set the device's clock and time zone from this computer's (syncing
    /// does this too).
    SetClock,
    /// Restart the device (Cydia installs what's waiting in its AutoInstall
    /// folder as it starts). Before iOS 4, only a jailbroken device with
    /// OpenSSH can be restarted (over SSH). A tethered jailbreak doesn't
    /// come back on its own, so this asks first.
    Restart {
        #[arg(long)]
        yes: bool,
    },
    /// Print the device's system log as it's written (ctrl-c stops), or
    /// for --seconds.
    Syslog {
        #[arg(long)]
        seconds: Option<u64>,
    },
    /// Copy the device's music, database and artwork (`iTunes_Control`) to
    /// this computer.
    Backup,
    /// Back up the whole device as iTunes does (settings, app data,
    /// messages, photos, ...; not the music or apps themselves), in
    /// iTunes' format. Later runs update the same backup (before iPhone OS
    /// 4, each run makes a new one: the device always sends everything).
    FullBackup {
        /// Folder holding backups, one per device (default: betterTunes'
        /// backups/full). iTunes' is ~/Library/Application
        /// Support/MobileSync/Backup.
        #[arg(long)]
        into: Option<PathBuf>,
        /// Make a new full backup instead of updating the last one.
        #[arg(long)]
        full: bool,
    },
    /// Put a full backup back on the device, replacing its contacts,
    /// calendars, messages, photos and app data. Asks whether to back the
    /// device up first.
    FullRestore {
        /// Folder holding backups (default: betterTunes' backups/full).
        #[arg(long)]
        from: Option<PathBuf>,
        /// UDID of the device the backup was made from (default: this one).
        #[arg(long)]
        source: Option<String>,
        /// Restore only what App Store apps keep, and leave the device's own
        /// data (contacts, calendars, messages, photos, settings) as it is.
        #[arg(long)]
        apps_only: bool,
        /// The default now; kept so older commands still work.
        #[arg(long, hide = true, conflicts_with = "apps_only")]
        system: bool,
        /// Use the backup's settings instead of keeping the device's.
        #[arg(long)]
        settings: bool,
        /// Keep what the device has that the backup doesn't. Its databases
        /// (contacts, messages, ...) may then not take the backup's copy:
        /// a newer write-ahead log of the device's own is read over it.
        #[arg(long)]
        keep_others: bool,
        /// The default now (unless --apps-only); kept so older commands
        /// still work.
        #[arg(long, hide = true, conflicts_with = "keep_others")]
        remove_others: bool,
        /// Don't restart the device afterwards.
        #[arg(long)]
        no_reboot: bool,
        /// Password of an encrypted backup.
        #[arg(long)]
        password: Option<String>,
        /// Don't ask for confirmation.
        #[arg(long)]
        yes: bool,
        /// Back up first without asking.
        #[arg(long, conflicts_with = "no_backup")]
        backup: bool,
        /// Don't back up first, without asking.
        #[arg(long)]
        no_backup: bool,
    },
    /// Remove all synced music, its database and artwork. Asks whether to
    /// back it up first. Settings, photos and the iTunes preferences stay.
    EraseMusic {
        /// Don't ask for confirmation.
        #[arg(long)]
        yes: bool,
        /// Back up first without asking.
        #[arg(long, conflicts_with = "no_backup")]
        backup: bool,
        /// Don't back up, without asking.
        #[arg(long)]
        no_backup: bool,
    },
}

/// Removed by `erase-music`, besides the song files themselves.
const MUSIC_DATA: [&str; 2] = [
    "/iTunes_Control/iTunes/iTunesDB",
    "/com.apple.itunes.syncing",
];

pub fn run(args: DeviceArgs, out: &mut impl Write) -> io::Result<ExitCode> {
    let Some(device) = pick(args.device.as_deref()) else {
        return Ok(ExitCode::FAILURE);
    };
    if let DeviceCommand::Wifi { state } = &args.command {
        let result = match state.as_deref() {
            None => bettertunes_device::wifi::enabled(&device).map(|on| {
                if on {
                    "Wi-Fi sync is on.".to_owned()
                } else {
                    "Wi-Fi sync is off (`bt device wifi on` turns it on).".to_owned()
                }
            }),
            Some(s) if device.is_wifi() => Err(bettertunes_device::Error::Refused(format!(
                "connect the device with USB to turn Wi-Fi sync {s}"
            ))),
            Some(s) => bettertunes_device::wifi::set_enabled(&device, s == "on").map(|()| {
                if s == "on" {
                    "Wi-Fi sync is on: the device can be synced and managed when it's on the same \
                     network as this computer (and awake, or charging)."
                        .to_owned()
                } else {
                    "Wi-Fi sync is off.".to_owned()
                }
            }),
        };
        return match result {
            Ok(text) => {
                writeln!(out, "{text}")?;
                Ok(ExitCode::SUCCESS)
            }
            Err(e) => {
                crate::note!("bt: {e}");
                Ok(ExitCode::FAILURE)
            }
        };
    }
    if let DeviceCommand::Info { quick, raw } = &args.command {
        if *raw {
            return match bettertunes_device::info::raw(&device) {
                Ok(mut all) => {
                    if let Some(jb) = crate::deviceinfo::raw_jailbreak(&device) {
                        all.insert("Through afc2".into(), plist::Value::Dictionary(jb));
                    }
                    plist::to_writer_xml(&mut *out, &plist::Value::Dictionary(all))
                        .map_err(io::Error::other)?;
                    writeln!(out)?;
                    Ok(ExitCode::SUCCESS)
                }
                Err(e) => {
                    crate::note!("bt: {e}");
                    Ok(ExitCode::FAILURE)
                }
            };
        }
        return match crate::deviceinfo::sections(&device, *quick) {
            Ok(sections) => {
                print_info(&sections, out)?;
                Ok(ExitCode::SUCCESS)
            }
            Err(e) => {
                crate::note!("bt: {e}");
                Ok(ExitCode::FAILURE)
            }
        };
    }
    if let DeviceCommand::SetClock = &args.command {
        let zone = crate::push::local_time_zone();
        return match device.set_clock(crate::push::unix_now(), zone.as_deref()) {
            Ok(()) => {
                writeln!(
                    out,
                    "Clock set{}.",
                    zone.map_or(String::new(), |z| format!(" ({z})"))
                )?;
                Ok(ExitCode::SUCCESS)
            }
            Err(e) => {
                crate::note!("bt: {e}");
                Ok(ExitCode::FAILURE)
            }
        };
    }
    if let DeviceCommand::Syslog { seconds } = &args.command {
        return Ok(report(syslog(&device, *seconds, out)));
    }
    if let DeviceCommand::Restart { yes } = &args.command {
        let asked = crate::apps::confirm(
            "Restart the device? With a tethered jailbreak it won't start again by itself",
            *yes,
        );
        return Ok(report(asked.and_then(|go| {
            if go {
                // Before iOS 4 there's no diagnostics service to ask: a
                // jailbroken device with SSH restarts from there.
                if let Err(e) = device.restart() {
                    if !crate::ssh::available(&device) {
                        return Err(format!("{e} (it restarts over SSH where it has OpenSSH)"));
                    }
                    crate::ssh::run(&device, "reboot", Some(Vec::new()))?;
                }
                let _ = writeln!(out, "Restarting.");
            }
            Ok(())
        })));
    }
    if let DeviceCommand::FullBackup { into, full } = &args.command {
        return Ok(report(crate::fullbackup::run_backup(
            &device,
            into.clone(),
            *full,
            out,
        )));
    }
    if let DeviceCommand::FullRestore {
        from,
        source,
        apps_only,
        system: _,
        settings,
        keep_others,
        remove_others: _,
        no_reboot,
        password,
        yes,
        backup: always,
        no_backup,
    } = &args.command
    {
        let base = match from {
            Some(f) => f.clone(),
            None => crate::fullbackup::default_dir()?,
        };
        let src = source.clone().unwrap_or_else(|| device.udid.clone());
        crate::fullbackup::describe(&base.join(&src), out);
        // Without removing what isn't restored, a restored database can sit
        // beside the device's newer -wal file, which SQLite then reads over
        // it: on an iPad on iOS 9.3.6 a contact added after the backup was
        // still there after a full restore (and the databases are a mix).
        let remove = !apps_only && !keep_others;
        writeln!(
            out,
            "This replaces {} on {} with the backup's{}.",
            if *apps_only {
                "the apps' data"
            } else {
                "the contacts, calendars, messages, photos and app data"
            },
            device.udid,
            if remove { "; what the backup doesn't have there is removed" } else { "" }
        )?;
        if !yes && !ask("Restore it?", false)? {
            writeln!(out, "Nothing changed.")?;
            return Ok(ExitCode::SUCCESS);
        }
        if want_backup_before_restore(*always, *no_backup)? {
            // Somewhere else, so the backup being restored isn't replaced.
            let before = base
                .parent()
                .unwrap_or(&base)
                .join("before-restore")
                .join(timestamp());
            if let Err(e) = crate::fullbackup::run_backup(&device, Some(before), true, out) {
                crate::note!("bt: {e}");
                writeln!(out, "The backup failed, so nothing was restored.")?;
                return Ok(ExitCode::FAILURE);
            }
        }
        // Asked for rather than failing halfway, and so that it needn't be
        // on the command line, where other programs can read it.
        let mut password = password.clone();
        if password.is_none() && crate::fullbackup::is_encrypted(&base.join(&src)) {
            password = crate::host::get().password("Password of the encrypted backup")?;
            if password.is_none() {
                writeln!(out, "Nothing was restored: the backup needs its password.")?;
                return Ok(ExitCode::FAILURE);
            }
        }
        let options = bettertunes_device::backup::RestoreOptions {
            reboot: !no_reboot,
            system_files: !apps_only,
            preserve_settings: !settings,
            remove_not_restored: remove,
            password,
        };
        let args = crate::fullbackup::RestoreArgs {
            base: Some(base),
            source: source.clone(),
            options,
        };
        return Ok(report(crate::fullbackup::run_restore(&device, args, out)));
    }
    if let DeviceCommand::Rename { name } = &args.command {
        return match rename(&device, name) {
            Ok(()) => {
                writeln!(out, "Renamed to \"{}\".", name.trim())?;
                Ok(ExitCode::SUCCESS)
            }
            Err(e) => {
                crate::note!("bt: {e}");
                Ok(ExitCode::FAILURE)
            }
        };
    }
    let mut afc = Afc::new(
        device
            .start_service(afc::SERVICE)
            .map_err(io::Error::other)?,
    );
    match args.command {
        DeviceCommand::Rename { .. }
        | DeviceCommand::FullBackup { .. }
        | DeviceCommand::FullRestore { .. }
        | DeviceCommand::SetClock
        | DeviceCommand::Restart { .. }
        | DeviceCommand::Syslog { .. }
        | DeviceCommand::Info { .. }
        | DeviceCommand::Wifi { .. } => {
            unreachable!()
        }
        DeviceCommand::Backup => {
            let (dir, skipped) = backup(&device, &mut afc, out)?;
            writeln!(out, "Backed up to {}", dir.display())?;
            if skipped > 0 {
                return Ok(ExitCode::FAILURE);
            }
        }
        DeviceCommand::EraseMusic {
            yes,
            backup: always,
            no_backup,
        } => {
            let entries = afc.walk("/iTunes_Control").map_err(io::Error::other)?;
            let doomed: Vec<_> = entries
                .iter()
                .filter(|e| e.size.is_some())
                .filter(|e| {
                    e.path.starts_with("/iTunes_Control/Music/")
                        || e.path.starts_with("/iTunes_Control/Artwork/")
                })
                .map(|e| e.path.clone())
                .collect();
            let bytes: u64 = entries
                .iter()
                .filter(|e| doomed.contains(&e.path))
                .filter_map(|e| e.size)
                .sum();
            writeln!(
                out,
                "This removes {} files ({:.0} MB) of music and artwork, and the music database, from {}.",
                doomed.len(),
                bytes as f64 / 1e6,
                device.udid
            )?;
            if !yes && !ask("Remove it?", false)? {
                writeln!(out, "Nothing changed.")?;
                return Ok(ExitCode::SUCCESS);
            }
            let backed_up = want_backup(always, no_backup)?;
            if backed_up {
                let (dir, skipped) = backup(&device, &mut afc, out)?;
                writeln!(out, "Backed up to {}", dir.display())?;
                // Nothing is removed that the backup doesn't have.
                if skipped > 0 {
                    writeln!(out, "The backup is incomplete, so nothing was removed.")?;
                    return Ok(ExitCode::FAILURE);
                }
            }
            let mut failed = 0;
            let databases = if crate::iphone3::handles(&device) {
                crate::iphone3::database_files()
            } else {
                Vec::new()
            };
            let doomed = doomed.iter().chain(&databases).map(String::as_str);
            for path in doomed.chain(MUSIC_DATA) {
                match afc.remove(path) {
                    Ok(()) => {}
                    Err(bettertunes_device::Error::Refused(msg)) if msg.contains("not found") => {}
                    Err(e) => {
                        crate::note!("bt: {path}: {e}");
                        failed += 1;
                    }
                }
            }
            if failed > 0 {
                writeln!(out, "{failed} files could not be removed.")?;
                return Ok(ExitCode::FAILURE);
            }
            writeln!(out, "Music removed.")?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Renames the device and keeps its betterTunes profile in step; the next
/// sync of an iPod touch also names its music library after it.
pub fn rename(device: &Device, name: &str) -> Result<(), String> {
    device.rename(name).map_err(|e| e.to_string())?;
    if let Ok(Some(mut profile)) = bettertunes_core::profile::Profile::load(&device.udid) {
        profile.name = name.trim().to_owned();
        profile.save().map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// The one USB-connected iOS device, or the one matching `wanted`.
/// The sections, labels aligned.
pub fn print_info(
    sections: &[bettertunes_device::info::Section],
    out: &mut impl Write,
) -> io::Result<()> {
    let width = sections
        .iter()
        .flat_map(|s| s.rows.iter().map(|(l, _)| l.chars().count()))
        .max()
        .unwrap_or(0);
    for (i, s) in sections.iter().enumerate() {
        if i > 0 {
            writeln!(out)?;
        }
        writeln!(out, "{}", s.title)?;
        for (label, value) in &s.rows {
            writeln!(out, "  {label:<width$}  {value}")?;
        }
    }
    Ok(())
}

/// The device with this UDID if it's connected, saying nothing when it
/// isn't (while waiting for one to start, say).
pub fn pick_quietly(udid: &str) -> Option<Device> {
    find_devices(|_| {}).into_iter().find(|d| d.udid == udid)
}

pub fn pick(wanted: Option<&str>) -> Option<Device> {
    let matching = |d: &Device| wanted.is_none_or(|w| d.udid.starts_with(w));
    let mut devices: Vec<_> = find_devices(|e| crate::note!("bt: {e}"))
        .into_iter()
        .filter(matching)
        .collect();
    // A device on Wi-Fi sometimes misses one discovery (an iPhone 5 on iOS
    // 8.4.1 right after an app install): look again for one asked for by
    // name that is set up for Wi-Fi.
    let on_wifi = wanted.is_some_and(|w| {
        bettertunes_device::wifi::known()
            .values()
            .any(|u| u.starts_with(w))
    });
    for _ in 0..3 {
        if !devices.is_empty() || !on_wifi {
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
        devices = find_devices(|_| {}).into_iter().filter(matching).collect();
    }
    match devices.len() {
        1 => devices.pop(),
        0 => {
            crate::note!(
                "bt: no matching iPhone, iPad or iPod touch on USB or Wi-Fi (see `bt devices`)"
            );
            None
        }
        _ => {
            crate::note!("bt: several devices connected; pick one with --device:");
            devices.iter().for_each(|d| crate::note!("    {}", d.udid));
            None
        }
    }
}

/// Asks a yes/no question. Without a terminal, says how to answer with
/// options and returns `None`.
fn ask_opt(prompt: &str, default: bool) -> io::Result<Option<bool>> {
    crate::host::get().confirm(prompt, default)
}

/// Asks before a change; without a terminal, refuses (pass --yes).
pub fn confirm(prompt: &str) -> Result<bool, String> {
    ask_opt(prompt, false)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "nothing was changed: there's no terminal to ask in; pass --yes to go ahead".into())
}

pub fn ask(prompt: &str, default: bool) -> io::Result<bool> {
    let answer = ask_opt(prompt, default)?;
    if answer.is_none() {
        crate::note!("bt: no terminal to ask in; pass --yes to go ahead");
    }
    Ok(answer == Some(true))
}

/// Whether to back up before erasing: as the options say, or else asked,
/// with a second question before going without. Without a terminal to ask
/// in, backs up.
fn want_backup(always: bool, never: bool) -> io::Result<bool> {
    if always || never {
        return Ok(always);
    }
    let Some(first) = ask_opt("Back up the music to this computer first?", true)? else {
        return Ok(true);
    };
    if first {
        return Ok(true);
    }
    let skip = ask_opt(
        "Erase without a backup? The songs can't be restored.",
        false,
    )?;
    Ok(skip != Some(true))
}

fn report(result: Result<(), String>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            crate::note!("bt: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Whether to back the device up before a restore: asked, with a second
/// question before going without. Without a terminal, backs up.
fn want_backup_before_restore(always: bool, never: bool) -> io::Result<bool> {
    if always || never {
        return Ok(always);
    }
    let Some(first) = ask_opt("Back the device up first?", true)? else {
        return Ok(true);
    };
    if first {
        return Ok(true);
    }
    let skip = ask_opt(
        "Restore without a backup? What's on the device now can't be brought back.",
        false,
    )?;
    Ok(skip != Some(true))
}

/// Copies `/iTunes_Control` into a new timestamped backup folder, checking
/// every file's size.
/// Copies the device's music, database and artwork here. Returns the
/// folder and how many files couldn't be copied.
fn backup(device: &Device, afc: &mut Afc, out: &mut impl Write) -> io::Result<(PathBuf, usize)> {
    let base = profile::data_dir().map_err(io::Error::other)?;
    let dir = base.join("backups").join(&device.udid).join(timestamp());
    let entries = afc.walk("/iTunes_Control").map_err(io::Error::other)?;
    let total: u64 = entries.iter().filter_map(|e| e.size).sum();
    writeln!(
        out,
        "Backing up {} files ({:.0} MB)...",
        entries.len(),
        total as f64 / 1e6
    )?;
    // A file that can't be read (the device dropped the connection, or the
    // file changed while being read) is tried once more on a new
    // connection, then skipped: the rest is still worth having.
    let mut skipped = Vec::new();
    for e in &entries {
        let local = dir.join(e.path.trim_start_matches('/'));
        let Some(size) = e.size else {
            std::fs::create_dir_all(&local)?;
            continue;
        };
        let read = |afc: &mut Afc| -> Result<Vec<u8>, String> {
            let data = afc.read_file(&e.path).map_err(|e| e.to_string())?;
            if data.len() as u64 == size {
                Ok(data)
            } else {
                Err(format!("read {} bytes, expected {size}", data.len()))
            }
        };
        let entry_path = &e.path;
        let data = match read(afc) {
            Ok(data) => data,
            Err(first) => {
                let again = device
                    .start_service(bettertunes_device::afc::SERVICE)
                    .map_err(|e| e.to_string())
                    .and_then(|stream| {
                        *afc = Afc::new(stream);
                        read(afc)
                    });
                match again {
                    Ok(data) => data,
                    Err(e) => {
                        skipped.push(format!("{}: {first}; again: {e}", entry_path));
                        continue;
                    }
                }
            }
        };
        write_new(&local, &data)?;
    }
    if !skipped.is_empty() {
        writeln!(out, "Couldn't copy {} files:", skipped.len())?;
        for s in &skipped {
            writeln!(out, "    {s}")?;
        }
    }
    Ok((dir, skipped.len()))
}

fn write_new(path: &Path, data: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?
        .write_all(data)
}

/// UTC "YYYYMMDD-HHMMSS".
pub fn timestamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (days, rem) = (secs / 86_400, secs % 86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

/// The device's system log (syslog_relay), line by line, until `seconds`
/// have passed or the connection ends.
fn syslog(device: &Device, seconds: Option<u64>, out: &mut impl Write) -> Result<(), String> {
    use std::io::Read;
    let mut stream = device
        .start_service("com.apple.syslog_relay")
        .map_err(|e| e.to_string())?;
    let end = seconds.map(|s| std::time::Instant::now() + std::time::Duration::from_secs(s));
    // A watchdog ends the read when the time is up (the stream blocks).
    if let Some(s) = seconds {
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(s));
            std::process::exit(0);
        });
    }
    let mut buf = [0u8; 4096];
    let mut line = Vec::new();
    loop {
        if end.is_some_and(|e| std::time::Instant::now() >= e) {
            return Ok(());
        }
        let n = stream.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(());
        }
        for &b in &buf[..n] {
            match b {
                0 => {}
                b'\n' => {
                    writeln!(out, "{}", String::from_utf8_lossy(&line)).map_err(|e| e.to_string())?;
                    line.clear();
                }
                _ => line.push(b),
            }
        }
        let _ = out.flush();
    }
}
