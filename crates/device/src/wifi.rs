//! Wi-Fi sync without usbmuxd.
//!
//! An iPhone, iPad or iPod touch (iOS 5 and later) with Wi-Fi sync turned on
//! (`EnableWifiConnections` in lockdown's `com.apple.mobile.wireless_lockdown`
//! domain, see [`set_enabled`]) announces itself over Bonjour as
//! `<Wi-Fi address>@<...>._apple-mobdev2._tcp` (iOS 5 and 6:
//! `._apple-mobdev._tcp`), and lockdown answers on TCP
//! port 62078. Apple's usbmuxd lists such devices as "Network" when it has
//! paired with them; this module reaches the rest (devices betterTunes
//! paired itself, or any device on Linux) directly: Bonjour gives the
//! address, the Wi-Fi address names the device (remembered when it was last
//! on USB), and betterTunes' own pair record opens the session.
//!
//! Over the network the device wants a heartbeat: on its
//! `com.apple.mobile.heartbeat` service it says "Marco" every few seconds
//! and drops the connection unless it hears "Polo". usbmuxd does this for
//! the devices it serves; for direct ones a thread here does.

use crate::lockdown::{read_message, write_message};
use crate::pair::Store;
use crate::{Device, Error, Result};
use plist::{Dictionary, Value};
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

pub const LOCKDOWN_PORT: u16 = 62078;
/// Bonjour service types: iOS 7 and later, then iOS 5 and 6.
const SERVICE_TYPES: [&str; 2] = ["_apple-mobdev2._tcp.local.", "_apple-mobdev._tcp.local."];
const DOMAIN: &str = "com.apple.mobile.wireless_lockdown";

/// Wi-Fi addresses (lowercase) of devices betterTunes knows, by UDID.
fn known_path(store: &Store) -> std::path::PathBuf {
    store.dir().join("wifi.plist")
}

pub fn known() -> BTreeMap<String, String> {
    Store::open()
        .ok()
        .and_then(|s| plist::from_file(known_path(&s)).ok())
        .unwrap_or_default()
}

/// Remembers the device's Wi-Fi address, so it can be found over Wi-Fi.
pub fn remember(udid: &str, wifi_address: &str) -> Result<()> {
    let store = Store::open()?;
    let mut map = known();
    let mac = wifi_address.to_ascii_lowercase();
    if map.get(&mac).map(String::as_str) == Some(udid) {
        return Ok(());
    }
    map.retain(|_, u| u != udid);
    map.insert(mac, udid.to_owned());
    std::fs::create_dir_all(store.dir())?;
    plist::to_file_xml(known_path(&store), &map).map_err(|e| Error::protocol(e.to_string()))
}

/// Whether the device offers itself for syncing over Wi-Fi.
pub fn enabled(device: &Device) -> Result<bool> {
    let value = device
        .session()?
        .get_domain_value(Some(DOMAIN), Some("EnableWifiConnections"))?;
    Ok(value.and_then(|v| v.as_boolean()) == Some(true))
}

/// Turns Wi-Fi sync on or off, as iTunes' "Sync with this device over
/// Wi-Fi" does, and remembers the device's Wi-Fi address and pairing so
/// betterTunes can reach it there by itself.
pub fn set_enabled(device: &Device, on: bool) -> Result<()> {
    let mut session = device.session()?;
    // Older ones store the setting but never listen on the network.
    let version = session
        .get_value("ProductVersion")?
        .and_then(|v| v.as_string().map(str::to_owned))
        .unwrap_or_default();
    let major = version.split('.').next().and_then(|v| v.parse::<u32>().ok());
    if on && major.is_some_and(|m| m < 5) {
        return Err(Error::Refused(format!(
            "Wi-Fi sync needs iOS 5 or later; this device has {version}"
        )));
    }
    session.set_value(Some(DOMAIN), "EnableWifiConnections", on.into())?;
    if let Some(mac) = session
        .get_value("WiFiAddress")?
        .and_then(|v| v.as_string().map(str::to_owned))
    {
        remember(&device.udid, &mac)?;
    }
    // A copy of usbmuxd's pairing, for reaching the device without it.
    if let Some(record) = device.pair_record()? {
        let store = Store::open()?;
        if store.get(&device.udid)?.is_none() {
            store.put(&device.udid, &record)?;
        }
    }
    Ok(())
}

/// Devices betterTunes knows that announce themselves on the network now,
/// with their addresses (IPv4 first). Waits up to `wait`.
pub fn discover(wait: Duration) -> Vec<(String, IpAddr)> {
    let known = known();
    if known.is_empty() {
        return Vec::new();
    }
    let Ok(daemon) = mdns_sd::ServiceDaemon::new() else {
        return Vec::new();
    };
    let receivers: Vec<_> = SERVICE_TYPES
        .iter()
        .filter_map(|t| daemon.browse(t).ok())
        .collect();
    if receivers.is_empty() {
        return Vec::new();
    }
    // One channel for both browses.
    let (tx, events) = std::sync::mpsc::channel();
    for rx in receivers {
        let tx = tx.clone();
        std::thread::spawn(move || {
            while let Ok(event) = rx.recv() {
                if tx.send(event).is_err() {
                    break;
                }
            }
        });
    }
    drop(tx);
    let mut found: Vec<(String, IpAddr)> = Vec::new();
    let end = Instant::now() + wait;
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        let Ok(event) = events.recv_timeout(left) else {
            break;
        };
        if let mdns_sd::ServiceEvent::ServiceResolved(info) = event {
            let name = info.get_fullname().to_ascii_lowercase();
            let mac = name.split('@').next().unwrap_or_default();
            let Some(udid) = known.get(mac) else {
                continue;
            };
            let mut addrs: Vec<IpAddr> = info.get_addresses().iter().copied().collect();
            addrs.sort_by_key(|a| !a.is_ipv4());
            if let Some(addr) = addrs.first() {
                if !found.iter().any(|(u, _)| u == udid) {
                    found.push((udid.clone(), *addr));
                }
            }
            // Everyone known is found: no need to wait longer.
            if found.len() == known.len() {
                break;
            }
        }
    }
    let _ = daemon.shutdown();
    found
}

/// Starts the device's heartbeat and answers it, in the background, until
/// the connection ends. The heartbeat is up when this returns: a device
/// just woken drops other connections made before it.
pub(crate) fn heartbeat(device: Device) {
    let Ok(mut stream) = device.start_service("com.apple.mobile.heartbeat") else {
        return;
    };
    std::thread::spawn(move || loop {
        let Ok(msg) = read_message(&mut stream) else {
            return;
        };
        if msg.get("Command").and_then(Value::as_string) == Some("Marco") {
            let mut reply = Dictionary::new();
            reply.insert("Command".into(), "Polo".into());
            if write_message(&mut stream, &reply).is_err() {
                return;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn names_devices_by_wifi_address() {
        let name = "a4:d1:8c:12:34:56@fe80::a6d1:8cff:fe12:3456._apple-mobdev2._tcp.local.";
        assert_eq!(name.split('@').next(), Some("a4:d1:8c:12:34:56"));
    }
}
