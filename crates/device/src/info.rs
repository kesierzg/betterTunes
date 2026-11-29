//! What a device says about itself, in the sections 3uTools and iMazing
//! show: the device and its firmware, identifiers, storage and battery.
//!
//! Most of it comes from lockdown (its global domain, `com.apple.disk_usage`
//! and `com.apple.mobile.battery`); the battery's wear (cycle count, design
//! and full-charge capacity) from the power source in the I/O registry,
//! read through `com.apple.mobile.diagnostics_relay` (iOS 7 and later; older
//! firmware just leaves those out). Whatever a device doesn't answer is
//! left out rather than shown as unknown.

use crate::lockdown::{read_message, write_message};
use crate::{model_name, Device, Result};
use plist::{Dictionary, Value};

/// A titled group of labelled values.
#[derive(Debug, Clone, PartialEq)]
pub struct Section {
    pub title: &'static str,
    pub rows: Vec<(&'static str, String)>,
}

fn text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Integer(i) => Some(i.to_string()),
        Value::Boolean(b) => Some(if *b { "yes" } else { "no" }.into()),
        Value::Real(r) => Some(format!("{r}")),
        Value::Data(d) if d.len() <= 32 => Some(d.iter().map(|b| format!("{b:02x}")).collect()),
        _ => None,
    }
}

/// Decimal storage units, as Apple counts them.
fn size(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1e9 {
        format!("{:.2} GB", b / 1e9)
    } else {
        format!("{:.0} MB", b / 1e6)
    }
}

/// The power source's registry entry: AppleSmartBattery on most devices.
fn battery_registry(device: &Device) -> Option<Dictionary> {
    let mut stream = device
        .start_service("com.apple.mobile.diagnostics_relay")
        .ok()?;
    for (key, name) in [
        ("EntryClass", "IOPMPowerSource"),
        ("EntryName", "AppleARMPMUCharger"),
    ] {
        let mut req = Dictionary::new();
        req.insert("Request".into(), "IORegistry".into());
        req.insert(key.into(), name.into());
        write_message(&mut stream, &req).ok()?;
        let reply = read_message(&mut stream).ok()?;
        if reply.get("Status").and_then(Value::as_string) != Some("Success") {
            continue;
        }
        if let Some(reg) = reply
            .get("Diagnostics")
            .and_then(Value::as_dictionary)
            .and_then(|d| d.get("IORegistry"))
            .and_then(Value::as_dictionary)
        {
            let mut done = Dictionary::new();
            done.insert("Request".into(), "Goodbye".into());
            let _ = write_message(&mut stream, &done);
            return Some(reg.clone());
        }
    }
    None
}

/// Everything the device tells, by section.
pub fn info(device: &Device) -> Result<Vec<Section>> {
    let mut session = device.session()?;
    let domain = |session: &mut crate::lockdown::Lockdown, d: Option<&str>| -> Dictionary {
        match session.get_domain_value(d, None) {
            Ok(Some(Value::Dictionary(dict))) => dict,
            _ => Dictionary::new(),
        }
    };
    let global = domain(&mut session, None);
    let disk = domain(&mut session, Some("com.apple.disk_usage"));
    let battery = domain(&mut session, Some("com.apple.mobile.battery"));
    drop(session);
    let g = |k: &str| global.get(k).and_then(text);

    let mut sections = Vec::new();
    let mut push = |title, rows: Vec<(&'static str, Option<String>)>| {
        let rows: Vec<_> = rows
            .into_iter()
            .filter_map(|(l, v)| Some((l, v?)))
            .collect();
        if !rows.is_empty() {
            sections.push(Section { title, rows });
        }
    };

    let product = g("ProductType");
    let os = match (g("ProductVersion"), g("BuildVersion")) {
        (Some(v), Some(b)) => Some(format!("{v} ({b})")),
        (v, _) => v,
    };
    let model_number = match (g("ModelNumber"), g("RegionInfo")) {
        (Some(m), Some(r)) => Some(format!("{m}{r}")),
        (m, _) => m,
    };
    let jailbroken = device
        .start_service(crate::apps::AFC2)
        .ok()
        .map(|_| "yes (afc2 installed)".to_owned());
    push(
        "Device",
        vec![
            ("Name", g("DeviceName")),
            (
                "Model",
                product
                    .as_deref()
                    .map(|p| model_name(p).map_or_else(|| p.to_owned(), |m| format!("{m} ({p})"))),
            ),
            ("Model number", model_number),
            ("Colour", g("DeviceColor")),
            ("Board", g("HardwareModel")),
            ("Processor", g("CPUArchitecture")),
            ("iOS", os),
            ("Bootloader", g("FirmwareVersion")),
            ("Baseband", g("BasebandVersion")),
            ("Activation", g("ActivationState")),
            ("Passcode set", g("PasswordProtected")),
            (
                "Jailbroken",
                jailbroken
                    .or_else(|| Some("no afc2 (not jailbroken, or afc2 not installed)".into())),
            ),
            ("Time zone", g("TimeZone")),
        ],
    );
    let ecid = global
        .get("UniqueChipID")
        .and_then(Value::as_unsigned_integer)
        .map(|e| format!("{e:X}"));
    push(
        "Identifiers",
        vec![
            ("Serial number", g("SerialNumber")),
            ("UDID", g("UniqueDeviceID")),
            ("ECID", ecid),
            ("IMEI", g("InternationalMobileEquipmentIdentity")),
            ("MEID", g("MobileEquipmentIdentifier")),
            ("ICCID (SIM)", g("IntegratedCircuitCardIdentity")),
            ("Phone number", g("PhoneNumber")),
            ("Wi-Fi address", g("WiFiAddress")),
            ("Bluetooth address", g("BluetoothAddress")),
        ],
    );
    let n = |d: &Dictionary, k: &str| d.get(k).and_then(Value::as_unsigned_integer);
    let total = n(&disk, "TotalDiskCapacity");
    let data = n(&disk, "TotalDataCapacity");
    let free = n(&disk, "TotalDataAvailable").or_else(|| n(&disk, "AmountDataAvailable"));
    push(
        "Storage",
        vec![
            ("Capacity", total.map(size)),
            (
                "System",
                match (total, data) {
                    (Some(t), Some(d)) if t > d => Some(size(t - d)),
                    _ => None,
                },
            ),
            ("For data", data.map(size)),
            ("Free", free.map(size)),
            (
                "Used",
                match (data, free) {
                    (Some(d), Some(f)) if d >= f => Some(size(d - f)),
                    _ => None,
                },
            ),
        ],
    );
    let reg = battery_registry(device).unwrap_or_default();
    let design = n(&reg, "DesignCapacity");
    // The real full-charge capacity; MaxCapacity is a percentage on newer
    // firmware.
    let full = n(&reg, "AppleRawMaxCapacity")
        .or_else(|| n(&reg, "NominalChargeCapacity"))
        .or_else(|| n(&reg, "MaxCapacity").filter(|&m| m > 100));
    let health = match (full, design) {
        (Some(f), Some(d)) if d > 0 => Some(format!("{}% ({f} of {d} mAh)", f * 100 / d)),
        _ => None,
    };
    let charge = n(&battery, "BatteryCurrentCapacity")
        .or_else(|| n(&reg, "CurrentCapacity").filter(|&c| c <= 100))
        .map(|c| format!("{c}%"));
    let charging = battery
        .get("BatteryIsCharging")
        .or_else(|| reg.get("IsCharging"))
        .and_then(Value::as_boolean)
        .map(|c| if c { "charging" } else { "not charging" }.to_owned());
    let temperature = n(&reg, "Temperature").map(|t| format!("{:.1} °C", t as f64 / 100.0));
    let voltage = n(&reg, "Voltage").map(|v| format!("{:.2} V", v as f64 / 1000.0));
    push(
        "Battery",
        vec![
            ("Charge", charge),
            ("State", charging),
            ("Health", health),
            ("Cycle count", n(&reg, "CycleCount").map(|c| c.to_string())),
            ("Temperature", temperature),
            ("Voltage", voltage),
            ("Serial", reg.get("Serial").and_then(text)),
        ],
    );
    Ok(sections)
}
