//! The whole filesystem through afc2, started again where it has stopped.
//!
//! The afc2 package registers afc2 with lockdownd when it's installed. On
//! some jailbreaks that doesn't last: on an iPad mini on iOS 9.3.6 with an
//! untether, afc2 answered until the first restart, then lockdownd said
//! InvalidService. Running the package's own installer again over SSH
//! brings it back, so that's done once before giving up.

use bettertunes_device::afc::Afc;
use bettertunes_device::apps;
use bettertunes_device::Device;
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
