//! What a device says about itself: everything iMazing and 3uTools show
//! that the device gives out without a jailbreak.
//!
//! Sources:
//! - lockdown: its global domain and the named domains (disk usage,
//!   battery, international settings, Find My, backups, Wi-Fi sync,
//!   accessibility, ...);
//! - the power source in the I/O registry and MobileGestalt answers,
//!   through `com.apple.mobile.diagnostics_relay` (iOS 7 and later;
//!   MobileGestalt stops answering on iOS 10);
//! - the configuration service `com.apple.mobile.MCInstall`: supervision,
//!   MDM enrolment and installed profiles.
//!
//! Whatever a device doesn't answer is left out rather than shown as
//! unknown. [`raw`] returns all of it unprocessed.

use crate::lockdown::{read_message, write_message, Lockdown};
use crate::{model_name, Device, Result};
use plist::{Dictionary, Value};

/// A titled group of labelled values.
#[derive(Debug, Clone, PartialEq)]
pub struct Section {
    pub title: &'static str,
    pub rows: Vec<(String, String)>,
}

/// Lockdown domains read besides the global one. Old firmware lacks some.
pub const DOMAINS: &[&str] = &[
    "com.apple.disk_usage",
    "com.apple.disk_usage.factory",
    "com.apple.mobile.battery",
    "com.apple.international",
    "com.apple.fmip",
    "com.apple.mobile.backup",
    "com.apple.mobile.wireless_lockdown",
    "com.apple.Accessibility",
    "com.apple.mobile.chaperone",
    "com.apple.mobile.restriction",
    "com.apple.mobile.iTunes",
    "com.apple.mobile.iTunes.store",
    "com.apple.mobile.iTunes.accessories",
    "com.apple.mobile.data_sync",
    "com.apple.mobile.sync_data_class",
    "com.apple.mobile.software_behavior",
    "com.apple.mobile.lockdown_cache",
    "com.apple.mobile.tethered_sync",
    "com.apple.mobile.mobile_application_usage",
    "com.apple.mobile.user_preferences",
    "com.apple.mobile.internal",
    "com.apple.mobile.debug",
    "com.apple.mobile.nikita",
    "com.apple.mobile.third_party_termination",
    "com.apple.xcode.developerdomain",
    "com.apple.purplebuddy",
    "com.apple.PurpleBuddy",
    "com.apple.iTunes",
    "com.apple.iqagent",
    "com.apple.springboard.curvedBatteryCapacity",
];

/// MobileGestalt questions; the device answers those it knows.
const GESTALT_KEYS: &[&str] = &[
    "DieId",
    "UniqueChipID",
    "ChipID",
    "BoardId",
    "HardwarePlatform",
    "ProductionSOC",
    "MLBSerialNumber",
    "WirelessBoardSerialNumber",
    "EthernetMacAddress",
    "DeviceColor",
    "DeviceEnclosureColor",
    "DeviceRGBColor",
    "main-screen-width",
    "main-screen-height",
    "main-screen-scale",
    "main-screen-pitch",
    "RegionCode",
    "RegionInfo",
    "CertificateProductionStatus",
    "CertificateSecurityMode",
    "SigningFuse",
    "InternalBuild",
    "ReleaseType",
    "HasBaseband",
    "AirplaneMode",
    "PartitionType",
    "ActivationProtocol",
    "BatteryIsFullyCharged",
    "HWModelStr",
    "CPUType",
    "CPUSubType",
    "CPUFrequency",
    "MemorySize",
    "PhysicalHardwareNameString",
    "MarketingNameString",
    "DeviceSupportsFaceTime",
    "DeviceSupportsNFC",
    "SupportsForceTouch",
    "IsUIBuild",
    "IsSimulator",
];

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
pub fn size(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1e9 {
        format!("{:.2} GB", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.0} MB", b / 1e6)
    } else {
        format!("{:.0} KB", b / 1e3)
    }
}

/// Everything readable without a jailbreak, unprocessed: the global
/// domain, each named domain that answers, the battery's registry entry,
/// MobileGestalt answers, and the configuration service's answers.
pub fn raw(device: &Device) -> Result<Dictionary> {
    let mut session = device.session()?;
    let mut all = Dictionary::new();
    if let Some(v) = session.get_domain_value(None, None)? {
        all.insert("Lockdown".into(), v);
    }
    let mut domains = Dictionary::new();
    for d in DOMAINS {
        if let Ok(Some(v)) = session.get_domain_value(Some(d), None) {
            if !matches!(&v, Value::Dictionary(x) if x.is_empty()) {
                domains.insert((*d).into(), v);
            }
        }
    }
    drop(session);
    all.insert("Domains".into(), Value::Dictionary(domains));
    if let Some(reg) = battery_registry(device) {
        all.insert("Battery registry".into(), Value::Dictionary(reg));
    }
    if let Some(g) = gestalt(device) {
        all.insert("MobileGestalt".into(), Value::Dictionary(g));
    }
    if let Some(c) = configuration(device, "GetCloudConfiguration") {
        all.insert("Cloud configuration".into(), Value::Dictionary(c));
    }
    if let Some(p) = configuration(device, "GetProfileList") {
        all.insert("Profiles".into(), Value::Dictionary(p));
    }
    Ok(all)
}

fn diagnostics(device: &Device, request: Dictionary) -> Option<Dictionary> {
    let mut stream = device
        .start_service("com.apple.mobile.diagnostics_relay")
        .ok()?;
    write_message(&mut stream, &request).ok()?;
    let reply = read_message(&mut stream).ok()?;
    let mut bye = Dictionary::new();
    bye.insert("Request".into(), "Goodbye".into());
    let _ = write_message(&mut stream, &bye);
    (reply.get("Status").and_then(Value::as_string) == Some("Success"))
        .then(|| reply.get("Diagnostics")?.as_dictionary().cloned())
        .flatten()
}

/// The power source's registry entry: AppleSmartBattery on most devices.
fn battery_registry(device: &Device) -> Option<Dictionary> {
    for (key, name) in [
        ("EntryClass", "IOPMPowerSource"),
        ("EntryName", "AppleARMPMUCharger"),
    ] {
        let mut req = Dictionary::new();
        req.insert("Request".into(), "IORegistry".into());
        req.insert(key.into(), name.into());
        if let Some(reg) =
            diagnostics(device, req).and_then(|d| d.get("IORegistry")?.as_dictionary().cloned())
        {
            return Some(reg);
        }
    }
    None
}

/// MobileGestalt answers (iOS 7 to 9; later firmware says it's deprecated).
fn gestalt(device: &Device) -> Option<Dictionary> {
    let mut req = Dictionary::new();
    req.insert("Request".into(), "MobileGestalt".into());
    req.insert(
        "MobileGestaltKeys".into(),
        Value::Array(GESTALT_KEYS.iter().map(|&k| k.into()).collect()),
    );
    let mut g = diagnostics(device, req)?
        .get("MobileGestalt")?
        .as_dictionary()?
        .clone();
    match g.get("Status").and_then(Value::as_string) {
        Some("MobileGestaltSuccess") | None => {
            g.remove("Status");
            Some(g)
        }
        _ => None,
    }
}

/// A request to the configuration service: "GetCloudConfiguration"
/// (supervision, MDM) or "GetProfileList".
fn configuration(device: &Device, request: &str) -> Option<Dictionary> {
    let mut stream = device.start_service("com.apple.mobile.MCInstall").ok()?;
    let mut req = Dictionary::new();
    req.insert("RequestType".into(), request.into());
    write_message(&mut stream, &req).ok()?;
    let mut reply = read_message(&mut stream).ok()?;
    let mut bye = Dictionary::new();
    bye.insert("RequestType".into(), "Flush".into());
    let _ = write_message(&mut stream, &bye);
    if reply.get("Status").and_then(Value::as_string) != Some("Acknowledged") {
        return None;
    }
    reply.remove("Status");
    Some(match reply.remove("CloudConfiguration") {
        Some(Value::Dictionary(d)) => d,
        _ => reply,
    })
}

/// Where a device was sold, from the model number's region code ("LL/A").
/// Only codes whose meaning is well established are named.
fn region(code: &str) -> String {
    let name = match code.split('/').next().unwrap_or("") {
        "LL" => "United States",
        "C" => "Canada",
        "B" => "United Kingdom and Ireland",
        "J" => "Japan",
        "CH" => "China",
        "ZP" => "Hong Kong and Macau",
        "X" => "Australia and New Zealand",
        "KH" => "South Korea",
        "TA" => "Taiwan",
        _ => return code.to_owned(),
    };
    format!("{code} ({name})")
}

/// The week a device was made, from its serial number: 11 characters
/// (until 2010) give the year's last digit and the week; 12 characters
/// (2010-2020) a half-year letter and a week-in-half character. Later
/// serials are random.
fn made(serial: &str) -> Option<String> {
    let s: Vec<char> = serial.trim().chars().collect();
    match s.len() {
        11 => {
            let year = 2000 + s[2].to_digit(10)?;
            let week: u32 = s[3..5].iter().collect::<String>().parse().ok()?;
            (1..=53)
                .contains(&week)
                .then(|| format!("{year}, week {week}"))
        }
        12 => {
            const HALVES: &str = "CDFGHJKLMNPQRSTVWXYZ";
            const WEEKS: &str = "123456789CDFGHJKLMNPQRTVWXY";
            let h = HALVES.find(s[3].to_ascii_uppercase())? as u32;
            let w = WEEKS.find(s[4].to_ascii_uppercase())? as u32 + 1;
            let year = 2010 + h / 2;
            let week = w + if h % 2 == 1 { 26 } else { 0 };
            Some(format!("{year}, week {week}"))
        }
        _ => None,
    }
}

fn yes_no(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_boolean)
        .map(|b| if b { "yes" } else { "no" }.to_owned())
}

/// A signed registry number (amperage is negative while discharging, and
/// can come as a huge unsigned value).
fn signed(v: Option<&Value>) -> Option<i64> {
    v.and_then(|v| {
        v.as_signed_integer()
            .or_else(|| v.as_unsigned_integer().map(|u| u as i64))
    })
}

/// Collects sections, leaving out rows without a value.
pub struct Builder(pub Vec<Section>);

impl Builder {
    pub fn push(&mut self, title: &'static str, rows: Vec<(&str, Option<String>)>) {
        let rows: Vec<(String, String)> = rows
            .into_iter()
            .filter_map(|(l, v)| Some((l.to_owned(), v?)))
            .collect();
        if !rows.is_empty() {
            self.0.push(Section { title, rows });
        }
    }
}

/// Everything the device tells, by section.
pub fn info(device: &Device) -> Result<Vec<Section>> {
    let mut session = device.session()?;
    let domain = |session: &mut Lockdown, d: Option<&str>| -> Dictionary {
        match session.get_domain_value(d, None) {
            Ok(Some(Value::Dictionary(dict))) => dict,
            _ => Dictionary::new(),
        }
    };
    let global = domain(&mut session, None);
    let disk = domain(&mut session, Some("com.apple.disk_usage"));
    let factory = domain(&mut session, Some("com.apple.disk_usage.factory"));
    let battery = domain(&mut session, Some("com.apple.mobile.battery"));
    let intl = domain(&mut session, Some("com.apple.international"));
    let fmip = domain(&mut session, Some("com.apple.fmip"));
    let backup = domain(&mut session, Some("com.apple.mobile.backup"));
    let wireless = domain(&mut session, Some("com.apple.mobile.wireless_lockdown"));
    let access = domain(&mut session, Some("com.apple.Accessibility"));
    let chaperone = domain(&mut session, Some("com.apple.mobile.chaperone"));
    let restriction = domain(&mut session, Some("com.apple.mobile.restriction"));
    let developer = domain(&mut session, Some("com.apple.xcode.developerdomain"));
    let store = domain(&mut session, Some("com.apple.mobile.iTunes.store"));
    drop(session);
    let gestalt = gestalt(device).unwrap_or_default();
    let cloud = configuration(device, "GetCloudConfiguration").unwrap_or_default();
    let profiles = configuration(device, "GetProfileList").unwrap_or_default();
    let reg = battery_registry(device).unwrap_or_default();
    let g = |k: &str| {
        global
            .get(k)
            .and_then(text)
            .or_else(|| gestalt.get(k).and_then(text))
    };
    let n = |d: &Dictionary, k: &str| d.get(k).and_then(Value::as_unsigned_integer);
    let mut b = Builder(Vec::new());

    // Device.
    let product = g("ProductType");
    let os = match (g("ProductVersion"), g("BuildVersion")) {
        (Some(v), Some(build)) => Some(format!("{v} ({build})")),
        (v, _) => v,
    };
    let model_number = match (g("ModelNumber"), g("RegionInfo")) {
        (Some(m), Some(r)) => Some(format!("{m}{r}")),
        (m, _) => m,
    };
    let screen = match (
        n(&gestalt, "main-screen-width"),
        n(&gestalt, "main-screen-height"),
    ) {
        (Some(w), Some(h)) => Some(match gestalt.get("main-screen-scale").and_then(text) {
            Some(s) => format!("{w} × {h} (scale {s})"),
            None => format!("{w} × {h}"),
        }),
        _ => None,
    };
    b.push(
        "Device",
        vec![
            ("Name", g("DeviceName")),
            (
                "Model",
                product
                    .as_deref()
                    .map(|p| model_name(p).map_or_else(|| p.to_owned(), |m| format!("{m} ({p})"))),
            ),
            ("Device class", g("DeviceClass")),
            ("Model number", model_number),
            ("Sales region", g("RegionInfo").map(|r| region(&r))),
            ("Made", g("SerialNumber").and_then(|s| made(&s))),
            ("Colour", g("DeviceColor")),
            ("Enclosure colour", g("DeviceEnclosureColor")),
            ("Screen", screen),
            ("iOS", os),
            ("Bootloader", g("FirmwareVersion")),
            ("Activation", g("ActivationState")),
            ("Language", intl.get("Language").and_then(text)),
            ("Region format", intl.get("Locale").and_then(text)),
            ("Time zone", g("TimeZone")),
            ("24-hour clock", yes_no(global.get("Uses24HourClock"))),
        ],
    );

    // Hardware.
    let ecid = global
        .get("UniqueChipID")
        .or_else(|| gestalt.get("UniqueChipID"))
        .and_then(Value::as_unsigned_integer);
    b.push(
        "Hardware",
        vec![
            ("Board", g("HardwareModel")),
            ("Platform", g("HardwarePlatform")),
            ("Processor", g("CPUArchitecture")),
            ("Chip ID", g("ChipID")),
            ("Board ID", g("BoardId")),
            ("ECID", ecid.map(|e| format!("0x{e:016x}"))),
            ("Unique chip ID", ecid.map(|e| e.to_string())),
            ("Die ID", g("DieId")),
            ("Production SoC", g("ProductionSOC")),
            ("Certificate status", g("CertificateProductionStatus")),
            ("Security mode", g("CertificateSecurityMode")),
            ("Partition type", g("PartitionType")),
            ("Brick state", g("BrickState")),
            ("Release type", g("ReleaseType")),
            ("Lockdown protocol", g("ProtocolVersion")),
        ],
    );

    // Identifiers. iPhone OS 1.x gives 00:00:00:00:00:00 for an address it
    // won't tell (the touch 1G's Wi-Fi, when off): that's no address.
    let addr = |k: &str| g(k).filter(|a| a.chars().any(|c| c.is_ascii_hexdigit() && c != '0'));
    b.push(
        "Identifiers",
        vec![
            ("Serial number", g("SerialNumber")),
            ("UDID", g("UniqueDeviceID")),
            ("Logic board serial", g("MLBSerialNumber")),
            ("Wireless board serial", g("WirelessBoardSerialNumber")),
            ("Wi-Fi address", addr("WiFiAddress")),
            ("Bluetooth address", addr("BluetoothAddress")),
            (
                "Ethernet address",
                addr("EthernetAddress").or_else(|| addr("EthernetMacAddress")),
            ),
            (
                "USB product ID",
                device.usb_product_id().map(|p| format!("0x{p:04x} ({p})")),
            ),
        ],
    );

    // Phone and SIM.
    let carrier = global
        .get("CarrierBundleInfoArray")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_dictionary)
        .and_then(|c| {
            c.get("CFBundleIdentifier")
                .or_else(|| c.get("CFBundleName"))
                .and_then(text)
        });
    b.push(
        "Phone",
        vec![
            ("Telephony", yes_no(global.get("TelephonyCapability"))),
            ("IMEI", g("InternationalMobileEquipmentIdentity")),
            ("IMEI 2", g("InternationalMobileEquipmentIdentity2")),
            ("MEID", g("MobileEquipmentIdentifier")),
            ("ICCID (SIM)", g("IntegratedCircuitCardIdentity")),
            ("IMSI", g("InternationalMobileSubscriberIdentity")),
            ("Phone number", g("PhoneNumber")),
            ("Carrier", carrier),
            ("SIM", g("SIMStatus")),
            ("SIM tray", g("SIMTrayStatus")),
            ("Baseband", g("BasebandVersion")),
            ("Baseband status", g("BasebandStatus")),
            ("Baseband serial", g("BasebandSerialNumber")),
        ],
    );

    // Security, management and sync.
    let flag = |d: &Dictionary, k: &str, yes: &str, no: &str| {
        d.get(k)
            .and_then(Value::as_boolean)
            .map(|b| if b { yes } else { no }.to_owned())
    };
    let profile_names: Vec<String> = profiles
        .get("ProfileMetadata")
        .and_then(Value::as_dictionary)
        .map(|m| {
            m.values()
                .filter_map(|p| p.as_dictionary()?.get("PayloadDisplayName").and_then(text))
                .collect()
        })
        .unwrap_or_default();
    let profile_count = profiles
        .get("OrderedIdentifiers")
        .and_then(Value::as_array)
        .map(Vec::len)
        .or_else(|| (!profile_names.is_empty()).then_some(profile_names.len()));
    let supervised = flag(&cloud, "IsSupervised", "yes", "no")
        .or_else(|| flag(&chaperone, "DeviceIsChaperoned", "yes", "no"));
    b.push(
        "Security and management",
        vec![
            ("Passcode set", yes_no(global.get("PasswordProtected"))),
            (
                "Find My",
                flag(
                    &fmip,
                    "IsAssociated",
                    "on (turn off to restore a backup)",
                    "off",
                ),
            ),
            (
                "Backups",
                flag(
                    &backup,
                    "WillEncrypt",
                    "encrypted (password set)",
                    "not encrypted",
                ),
            ),
            (
                "iCloud backup",
                flag(&backup, "CloudBackupEnabled", "on", "off"),
            ),
            ("Supervised", supervised),
            ("MDM enrolment mandatory", yes_no(cloud.get("IsMandatory"))),
            ("MDM unremovable", yes_no(cloud.get("IsMDMUnremovable"))),
            (
                "Waits for configuration",
                yes_no(cloud.get("AwaitDeviceConfigured")),
            ),
            ("Pairing allowed", yes_no(cloud.get("AllowPairing"))),
            ("Shared iPad", yes_no(cloud.get("IsMultiUser"))),
            ("Organisation", cloud.get("OrganizationName").and_then(text)),
            (
                "Profiles",
                profile_count.map(|c| {
                    if profile_names.is_empty() {
                        c.to_string()
                    } else {
                        format!("{c}: {}", profile_names.join(", "))
                    }
                }),
            ),
            (
                "App installs",
                flag(&restriction, "ProhibitAppInstall", "prohibited", "allowed"),
            ),
            ("Developer", developer.get("DeveloperStatus").and_then(text)),
            (
                "Wi-Fi sync",
                flag(&wireless, "EnableWifiConnections", "on", "off"),
            ),
            ("Host attached", yes_no(global.get("HostAttached"))),
            (
                "Trusted host attached",
                yes_no(global.get("TrustedHostAttached")),
            ),
            ("Airplane mode", yes_no(gestalt.get("AirplaneMode"))),
            (
                "App Store account",
                store
                    .get("AppleID")
                    .or_else(|| store.get("AccountKind"))
                    .and_then(text),
            ),
        ],
    );

    // Accessibility, as iTunes sets it.
    let a = |k: &str| yes_no(access.get(k));
    b.push(
        "Accessibility",
        vec![
            ("VoiceOver", a("VoiceOverTouchEnabledByiTunes")),
            ("Zoom", a("ZoomTouchEnabledByiTunes")),
            ("Invert colours", a("InvertDisplayEnabledByiTunes")),
            ("Speak auto-text", a("SpeakAutoCorrectionsEnabledByiTunes")),
            ("Mono audio", a("MonoAudioEnabledByiTunes")),
            ("Closed captions", a("ClosedCaptioningEnabledByiTunes")),
        ],
    );

    // Storage.
    let total = n(&disk, "TotalDiskCapacity");
    let data = n(&disk, "TotalDataCapacity");
    let free = n(&disk, "TotalDataAvailable").or_else(|| n(&disk, "AmountDataAvailable"));
    let system = match (
        n(&disk, "TotalSystemCapacity"),
        n(&disk, "TotalSystemAvailable"),
    ) {
        (Some(c), Some(a)) if c >= a => Some(c - a),
        _ => match (total, data) {
            (Some(t), Some(d)) if t > d => Some(t - d),
            _ => None,
        },
    };
    let usage = |k: &str| n(&disk, k).filter(|&b| b > 0).map(size);
    b.push(
        "Storage",
        vec![
            ("Capacity", total.map(size)),
            (
                "Factory capacity",
                n(&factory, "TotalDiskCapacity").map(size),
            ),
            ("System", system.map(size)),
            ("For data", data.map(size)),
            ("Free", free.map(size)),
            (
                "Used",
                match (data, free) {
                    (Some(d), Some(f)) if d >= f => Some(size(d - f)),
                    _ => None,
                },
            ),
            ("Reserved", usage("AmountDataReserved")),
            ("Apps (device's count)", usage("MobileApplicationUsage")),
            (
                "Photos (device's count)",
                match (n(&disk, "PhotoUsage"), n(&disk, "CameraUsage")) {
                    (None, None) => None,
                    (p, c) => Some(p.unwrap_or(0) + c.unwrap_or(0))
                        .filter(|&b| b > 0)
                        .map(size),
                },
            ),
            ("Voicemail", usage("VoicemailUsage")),
            ("Notes", usage("NotesUsage")),
            ("Calendar", usage("CalendarUsage")),
            ("Media cache", usage("MediaCacheUsed")),
            ("Web app caches", usage("WebAppCacheUsage")),
        ],
    );

    // Battery.
    let design = n(&reg, "DesignCapacity");
    // The real full-charge capacity; MaxCapacity is a percentage on newer
    // firmware.
    let full = n(&reg, "AppleRawMaxCapacity")
        .or_else(|| n(&reg, "NominalChargeCapacity"))
        .or_else(|| n(&reg, "MaxCapacity").filter(|&m| m > 100));
    let health = match (full, design) {
        (Some(f), Some(d)) if d > 0 => Some(format!(
            "{:.1}% ({f} of {d} mAh)",
            f as f64 * 100.0 / d as f64
        )),
        _ => None,
    };
    let percent = n(&battery, "BatteryCurrentCapacity")
        .or_else(|| n(&reg, "CurrentCapacity").filter(|&c| c <= 100));
    let raw_now = n(&reg, "AppleRawCurrentCapacity");
    let charge = match (percent, raw_now) {
        (Some(p), Some(m)) => Some(format!("{p}% ({m} mAh)")),
        (Some(p), None) => Some(format!("{p}%")),
        (None, Some(m)) => Some(format!("{m} mAh")),
        _ => None,
    };
    let amps = signed(reg.get("InstantAmperage")).or_else(|| signed(reg.get("Amperage")));
    let volts = n(&reg, "Voltage");
    let charging = battery
        .get("BatteryIsCharging")
        .or_else(|| reg.get("IsCharging"))
        .and_then(Value::as_boolean);
    let state = charging.map(|c| {
        let watts = match (amps, volts) {
            (Some(a), Some(v)) => format!(" ({:.1} W)", (a as f64 * v as f64 / 1e6).abs()),
            _ => String::new(),
        };
        let what = if c {
            "charging"
        } else if reg.get("FullyCharged").and_then(Value::as_boolean) == Some(true) {
            "fully charged"
        } else if reg.get("ExternalConnected").and_then(Value::as_boolean) == Some(true) {
            "plugged in, not charging"
        } else {
            "discharging"
        };
        format!("{what}{watts}")
    });
    let adapter = reg
        .get("AdapterDetails")
        .and_then(Value::as_dictionary)
        .and_then(|a| n(a, "Watts"))
        .filter(|&w| w > 0)
        .map(|w| format!("{w} W"));
    let temperature = n(&reg, "Temperature").map(|t| {
        let c = t as f64 / 100.0;
        format!("{c:.1} °C / {:.1} °F", c * 9.0 / 5.0 + 32.0)
    });
    b.push(
        "Battery",
        vec![
            ("Charge", charge),
            ("State", state),
            ("Charger", adapter),
            ("Health", health),
            ("Cycle count", n(&reg, "CycleCount").map(|c| c.to_string())),
            ("Temperature", temperature),
            ("Voltage", volts.map(|v| format!("{v} mV"))),
            ("Current", amps.map(|a| format!("{a} mA"))),
            ("At warning level", yes_no(reg.get("AtWarnLevel"))),
            ("At critical level", yes_no(reg.get("AtCriticalLevel"))),
            ("Model", reg.get("DeviceName").and_then(text)),
            (
                "Serial",
                reg.get("Serial")
                    .or_else(|| reg.get("BatterySerialNumber"))
                    .and_then(text),
            ),
            ("Manufacturer", reg.get("Manufacturer").and_then(text)),
            ("Made", reg.get("ManufactureDate").and_then(text)),
        ],
    );

    // Jailbreak, as far as can be seen without one: afc2 answering.
    let jailbroken = device
        .start_service(crate::apps::AFC2)
        .ok()
        .map(|_| "yes (afc2 installed)".to_owned());
    b.push(
        "Jailbreak",
        vec![(
            "Jailbroken",
            jailbroken.or_else(|| Some("no afc2 (not jailbroken, or afc2 not installed)".into())),
        )],
    );
    Ok(b.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_serial_numbers_and_regions() {
        // 2008, week 46 (an 11-character serial).
        assert_eq!(made("8K846XXXXXX").as_deref(), Some("2008, week 46"));
        // "D": 2010's second half; "5": its 5th week -> week 31.
        assert_eq!(made("F2LD5XXXXXXX").as_deref(), Some("2010, week 31"));
        // "Q": 2015's second half; "C": its 10th week -> week 36.
        assert_eq!(made("C39QCXXXXXXX").as_deref(), Some("2015, week 36"));
        assert_eq!(made("XYZ"), None);
        assert_eq!(region("LL/A"), "LL/A (United States)");
        assert_eq!(region("QQ/A"), "QQ/A");
    }

    #[test]
    fn reads_signed_amperage() {
        assert_eq!(signed(Some(&Value::Integer((-250i64).into()))), Some(-250));
        assert_eq!(
            signed(Some(&Value::Integer((u64::MAX - 9).into()))),
            Some(-10)
        );
    }
}
