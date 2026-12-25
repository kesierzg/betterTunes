//! A second full backup, made by Apple's own tool, the one Finder and iTunes
//! run, so that a bug in betterTunes' backup can't leave anyone without one.
//!
//! macOS has the tool as part of the system (AppleMobileBackup, in the
//! MobileDevice framework). It writes where Finder keeps backups,
//! `~/Library/Application Support/MobileSync/Backup/UDID`, so Finder can
//! restore it. It updates that one backup in place; the one there before is
//! kept as a copy first (`UDID-bt-TIME`, an instant clone on APFS), the last
//! two of them. macOS lets only apps with Full Disk Access write there.
//! `bt settings apple-backup off` turns it off.

use bettertunes_core::profile::Settings;
use bettertunes_device::Device;
use std::io::Write;
use std::path::{Path, PathBuf};

const TOOL: &str = "/System/Library/PrivateFrameworks/MobileDevice.framework/Versions/A/\
                    AppleMobileDeviceHelper.app/Contents/Resources/AppleMobileBackup";

/// Copies of the previous Apple backup kept per device.
const KEEP: usize = 2;

/// Whether this computer has Apple's tool and it isn't turned off.
pub fn wanted() -> bool {
    cfg!(target_os = "macos")
        && Path::new(TOOL).exists()
        && Settings::load().ok().and_then(|s| s.apple_backup) != Some(false)
}

fn backup_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join("Library/Application Support/MobileSync/Backup"))
}

/// Makes Apple's backup of `device` after betterTunes' own, saying what
/// happened. A reason it couldn't is reported, not returned: betterTunes'
/// backup stands either way.
pub fn after_full_backup(device: &Device, out: &mut impl Write) {
    if !wanted() {
        return;
    }
    let _ = writeln!(out, "Apple's own backup too (as Finder makes it; `bt settings apple-backup off` stops this):");
    match run(device) {
        Ok(dir) => {
            let _ = writeln!(
                out,
                "  Done: {}. Finder can restore it.",
                dir.display()
            );
        }
        Err(e) => {
            let _ = writeln!(out, "  Not made: {e}");
        }
    }
}

fn run(device: &Device) -> Result<PathBuf, String> {
    if std::env::var_os("USBMUXD_SOCKET_ADDRESS").is_some() {
        return Err("the device is reached through another computer, and Apple's tool sees only \
                    devices plugged into this one"
            .into());
    }
    let root = backup_root().ok_or("HOME is not set")?;
    let denied = |e: &std::io::Error| e.kind() == std::io::ErrorKind::PermissionDenied;
    let no_access = || {
        format!(
            "macOS lets only apps with Full Disk Access write where Finder keeps backups ({}). \
             Give it to the app bt runs in (Terminal, or betterTunes) in System Settings > Privacy & \
             Security > Full Disk Access, then back up again",
            root.display()
        )
    };
    match std::fs::read_dir(&root) {
        Ok(_) => {}
        Err(e) if denied(&e) => return Err(no_access()),
        Err(_) => {
            if let Err(e) = std::fs::create_dir_all(&root) {
                return Err(if denied(&e) { no_access() } else { format!("{}: {e}", root.display()) });
            }
        }
    }
    let dir = root.join(&device.udid);
    if dir.exists() {
        keep_previous(&root, &device.udid)?;
    }
    let output = std::process::Command::new(TOOL)
        .args(["--backup", "--target", &device.udid])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("Apple's tool didn't start: {e}"))?;
    if output.status.success() && dir.join("Manifest.plist").exists() {
        return Ok(dir);
    }
    let said = String::from_utf8_lossy(&output.stdout).to_string() + &String::from_utf8_lossy(&output.stderr);
    let said = said.trim();
    Err(if said.is_empty() {
        "Apple's tool stopped without saying why (Console shows its messages, under \
         AppleMobileBackup); the device must be plugged into this computer and trust it"
            .into()
    } else {
        format!("Apple's tool: {}", said.lines().last().unwrap_or(said))
    })
}

/// Keeps the device's backup as it is now, as `UDID-bt-TIME` beside it,
/// before Apple's tool updates it: a clone where the disk can make one (no
/// space taken until files change), else the folder moved aside (the next
/// backup is then a whole new one). Only the newest `KEEP` such copies stay.
fn keep_previous(root: &Path, udid: &str) -> Result<(), String> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let dir = root.join(udid);
    let copy = root.join(format!("{udid}-bt-{stamp}"));
    if !clone(&dir, &copy) {
        std::fs::rename(&dir, &copy).map_err(|e| format!("couldn't keep the backup there before: {e}"))?;
    }
    let prefix = format!("{udid}-bt-");
    let mut copies: Vec<PathBuf> = std::fs::read_dir(root)
        .map_err(|e| e.to_string())?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(&prefix)))
        .collect();
    let stamp_of = |p: &PathBuf| -> u64 {
        p.file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_prefix(&prefix))
            .and_then(|n| n.parse().ok())
            .unwrap_or(0)
    };
    copies.sort_by_key(stamp_of);
    let extra = copies.len().saturating_sub(KEEP);
    for old in &copies[..extra] {
        let _ = std::fs::remove_dir_all(old);
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn clone(from: &Path, to: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let (Ok(a), Ok(b)) = (
        CString::new(from.as_os_str().as_bytes()),
        CString::new(to.as_os_str().as_bytes()),
    ) else {
        return false;
    };
    // SAFETY: both are valid NUL-terminated paths.
    unsafe { libc::clonefile(a.as_ptr(), b.as_ptr(), 0) == 0 }
}

#[cfg(not(target_os = "macos"))]
fn clone(_: &Path, _: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_newest_copies() {
        let root = std::env::temp_dir().join(format!("bt-applebackup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("U/sub")).unwrap();
        std::fs::write(root.join("U/Manifest.plist"), b"x").unwrap();
        for old in ["U-bt-100", "U-bt-200", "U-bt-300", "V-bt-100"] {
            std::fs::create_dir_all(root.join(old)).unwrap();
        }
        keep_previous(&root, "U").unwrap();
        let mut names: Vec<String> = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        // The copy just made, U-bt-300 and the other device's stay.
        assert_eq!(names.len(), 4, "{names:?}");
        assert!(names.contains(&"U-bt-300".to_string()));
        assert!(names.contains(&"V-bt-100".to_string()));
        let copy = names.iter().find(|n| n.starts_with("U-bt-") && *n != "U-bt-300").unwrap();
        assert_eq!(std::fs::read(root.join(copy).join("Manifest.plist")).unwrap(), b"x");
        let _ = std::fs::remove_dir_all(&root);
    }
}
