//! `bt watch`: stays running and acts when a device is connected. For now,
//! that's copying its new photos to the folder `bt photos auto` set for it.
//!
//! Devices are looked for every few seconds rather than through usbmuxd's
//! notifications, so the ones only betterTunes reaches (on USB directly, or
//! on Wi-Fi) are seen too. `--install` makes it start at login: a launch
//! agent on macOS, a systemd user service on Linux.

use bettertunes_core::profile::{self, Settings};
use std::collections::HashSet;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

const LABEL: &str = "bettertunes.watch";

/// Whoever holds this copies new photos: `bt watch`, or a `bt serve` whose
/// front end asked for it. Two at once would get in each other's way, as
/// some devices take one user at a time. Let go of when dropped.
pub struct Turn(#[allow(dead_code)] std::fs::File);

/// None while someone else holds it.
pub fn turn() -> Option<Turn> {
    let dir = profile::data_dir().ok()?;
    std::fs::create_dir_all(&dir).ok()?;
    let file = std::fs::File::create(dir.join("photos.lock")).ok()?;
    use std::os::fd::AsRawFd;
    // SAFETY: the descriptor is open for as long as `file` is.
    let got = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    got.then_some(Turn(file))
}

/// Whether `bt watch --install` set it to start at login.
pub fn at_login() -> bool {
    let file = if cfg!(target_os = "macos") {
        format!("Library/LaunchAgents/{LABEL}.plist")
    } else {
        ".config/systemd/user/bettertunes-watch.service".to_owned()
    };
    home().is_ok_and(|h| h.join(file).exists())
}

pub fn run(
    interval: u64,
    install: bool,
    uninstall: bool,
    out: &mut impl Write,
) -> io::Result<ExitCode> {
    if install || uninstall {
        return match login_item(install, out) {
            Ok(()) => Ok(ExitCode::SUCCESS),
            Err(e) => {
                crate::note!("bt: {e}");
                Ok(ExitCode::FAILURE)
            }
        };
    }
    let interval = Duration::from_secs(interval.max(1));
    log(out, "watching for devices (ctrl-c stops)")?;
    // Devices dealt with while they stay connected.
    let mut done: HashSet<String> = HashSet::new();
    // Devices whose last try failed, so the error is logged once.
    let mut failing: HashSet<String> = HashSet::new();
    loop {
        // A front end is doing it: the devices are left to it.
        let Some(turn) = turn() else {
            std::thread::sleep(interval);
            continue;
        };
        let devices = bettertunes_device::find_devices(|_| {});
        let present: HashSet<String> = devices.iter().map(|d| d.udid.clone()).collect();
        // A device that went away is dealt with again when it's back.
        done.retain(|u| present.contains(u));
        failing.retain(|u| present.contains(u));
        let folders = Settings::load()
            .map(|s| s.photo_folders)
            .unwrap_or_default();
        for device in &devices {
            if done.contains(&device.udid) {
                continue;
            }
            let Some(dir) = folders.get(&device.udid) else {
                done.insert(device.udid.clone());
                continue;
            };
            let name = profile::Profile::load(&device.udid)
                .ok()
                .flatten()
                .map_or_else(|| device.udid.clone(), |p| p.name);
            let mut lines = Vec::new();
            match crate::media::export_photos(device, dir, None, &mut lines) {
                Ok(()) => {
                    let said = String::from_utf8_lossy(&lines);
                    let summary = said.lines().last().unwrap_or_default().trim();
                    log(out, &format!("{name}: {summary}"))?;
                    done.insert(device.udid.clone());
                    failing.remove(&device.udid);
                }
                // Locked, or still connecting: tried again next time round.
                Err(e) => {
                    if failing.insert(device.udid.clone()) {
                        log(
                            out,
                            &format!("{name}: couldn't copy photos yet ({e}); trying again"),
                        )?;
                    }
                }
            }
        }
        drop(turn);
        std::thread::sleep(interval);
    }
}

fn log(out: &mut impl Write, msg: &str) -> io::Result<()> {
    let now = std::process::Command::new("date")
        .arg("+%Y-%m-%d %H:%M:%S")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default();
    writeln!(out, "{now} {msg}")?;
    out.flush()
}

fn home() -> Result<PathBuf, String> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| "HOME is not set".to_owned())
}

/// Sets `bt watch` up to start at login, or undoes that.
fn login_item(install: bool, out: &mut impl Write) -> Result<(), String> {
    let exe = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .map_err(|e| e.to_string())?;
    if cfg!(target_os = "macos") {
        let agent = home()?
            .join("Library/LaunchAgents")
            .join(format!("{LABEL}.plist"));
        let launchctl = |args: &[&str]| {
            std::process::Command::new("launchctl")
                .args(args)
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        };
        let agent_str = agent.to_string_lossy().into_owned();
        if !install {
            launchctl(&["unload", "-w", &agent_str]);
            let _ = std::fs::remove_file(&agent);
            writeln!(out, "bt watch no longer starts at login.").map_err(|e| e.to_string())?;
            return Ok(());
        }
        let log = home()?.join("Library/Logs/betterTunes-watch.log");
        let mut plist = plist::Dictionary::new();
        plist.insert("Label".into(), LABEL.into());
        plist.insert(
            "ProgramArguments".into(),
            plist::Value::Array(vec![
                exe.to_string_lossy().into_owned().into(),
                "watch".into(),
            ]),
        );
        plist.insert("RunAtLoad".into(), true.into());
        plist.insert("KeepAlive".into(), true.into());
        plist.insert(
            "StandardOutPath".into(),
            log.to_string_lossy().into_owned().into(),
        );
        plist.insert(
            "StandardErrorPath".into(),
            log.to_string_lossy().into_owned().into(),
        );
        std::fs::create_dir_all(agent.parent().unwrap()).map_err(|e| e.to_string())?;
        launchctl(&["unload", &agent_str]);
        plist::to_file_xml(&agent, &plist).map_err(|e| e.to_string())?;
        if !launchctl(&["load", "-w", &agent_str]) {
            return Err(format!("launchctl couldn't load {agent_str}"));
        }
        writeln!(
            out,
            "bt watch runs now and at every login ({}); it logs to {}.",
            exe.display(),
            log.display()
        )
        .map_err(|e| e.to_string())?;
        return Ok(());
    }
    let unit = home()?.join(".config/systemd/user/bettertunes-watch.service");
    if !install {
        let _ = std::process::Command::new("systemctl")
            .args(["--user", "disable", "--now", "bettertunes-watch.service"])
            .status();
        let _ = std::fs::remove_file(&unit);
        writeln!(out, "bt watch no longer starts at login.").map_err(|e| e.to_string())?;
        return Ok(());
    }
    std::fs::create_dir_all(unit.parent().unwrap()).map_err(|e| e.to_string())?;
    std::fs::write(
        &unit,
        format!(
            "[Unit]\nDescription=betterTunes: act when a device is connected\n\n\
             [Service]\nExecStart={} watch\nRestart=always\n\n[Install]\nWantedBy=default.target\n",
            exe.display()
        ),
    )
    .map_err(|e| e.to_string())?;
    let ok = std::process::Command::new("systemctl")
        .args(["--user", "enable", "--now", "bettertunes-watch.service"])
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        return Err(format!(
            "wrote {}, but systemctl couldn't start it: run `systemctl --user enable --now bettertunes-watch.service`",
            unit.display()
        ));
    }
    writeln!(
        out,
        "bt watch runs now and at every login ({}).",
        exe.display()
    )
    .map_err(|e| e.to_string())
}
