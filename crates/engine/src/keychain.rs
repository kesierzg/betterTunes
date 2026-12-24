//! Keychain passwords (Wi-Fi, Mail and accounts, apps' logins) moved to
//! another jailbroken device: the "passwords" part of `bt backup`,
//! `bt restore` and `bt transfer`.
//!
//! The keychain's file can't be copied: its items are encrypted with keys
//! locked to the device. A helper (helpers/keychain.c) asks securityd on
//! the old device for them and adds them on the new one. Which items it
//! may read or write is set by the keychain groups it's signed for, so bt
//! signs it with ldid before each run: with the groups named in the old
//! device's keychain database (stored unencrypted up to iOS 7), and then
//! with the saved items' groups.
//!
//! Items meant to stay on one device ("this device only") are left out,
//! as iTunes leaves them out of backups. The saved file holds passwords
//! unencrypted: it's readable only by you, and `bt transfer` deletes it
//! once the new device has them.

use bettertunes_device::Device;
use plist::{Dictionary, Value};
use std::io::Write;
use std::path::{Path, PathBuf};

const HELPER: &[u8] = include_bytes!("../helpers/bt-keychain");

/// The same helper for iOS 3 and 4 (built for armv6, which armv7 devices
/// run too; see helpers/start-ios4.c): the iOS 6 build dies at once there.
const HELPER_IOS4: &[u8] = include_bytes!("../helpers/bt-keychain-armv6");
pub const FILE: &str = "passwords.plist";
const DB: &str = "/var/Keychains/keychain-2.db";

/// Groups whose items belong to the device itself (its identity, push
/// certificates, iCloud keychain state), never moved.
const DEVICE_GROUPS: &[&str] = &[
    "lockdown-identities",
    "com.apple.apsd",
    "com.apple.security.sos",
    "com.apple.security.ckks",
    "com.apple.ProtectedCloudStorage",
];

/// What an item may be given when it's added: the rest (dates, hashes,
/// references) the keychain makes itself.
const SETTABLE: &[&str] = &[
    "class", "agrp", "pdmn", "labl", "desc", "icmt", "crtr", "type", "invi", "nega", "acct",
    "svce", "gena", "sdmn", "srvr", "ptcl", "atyp", "port", "path", "v_Data",
];

fn fail(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Whether an item may move to another device.
fn movable(item: &Dictionary) -> bool {
    let get = |k: &str| item.get(k).and_then(Value::as_string).unwrap_or("");
    matches!(get("class"), "genp" | "inet")
        && item.get("v_Data").is_some()
        // ak, ck, dk, ... and *u: "this device only" (aku, cku, dku, akpu).
        && !get("pdmn").ends_with('u')
        && !DEVICE_GROUPS.contains(&get("agrp"))
}

/// An item with only what may be set when adding it.
fn settable(item: &Dictionary) -> Dictionary {
    item.iter()
        .filter(|(k, _)| SETTABLE.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// The helper here, signed for these keychain groups.
fn signed_helper(device: &Device, groups: &[String]) -> Result<PathBuf, String> {
    let ldid = crate::decrypt::which("ldid")
        .ok_or("moving passwords needs ldid on this computer (brew install ldid)")?;
    let dir = std::env::temp_dir().join(format!("bt-keychain-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(fail)?;
    let (exe, ents) = (dir.join("bt-keychain"), dir.join("ents.plist"));
    let binary = if crate::apps::ios_major(device) <= 4 { HELPER_IOS4 } else { HELPER };
    std::fs::write(&exe, binary).map_err(fail)?;
    let mut e = Dictionary::new();
    e.insert(
        "keychain-access-groups".into(),
        Value::Array(groups.iter().map(|g| Value::String(g.clone())).collect()),
    );
    e.insert("platform-application".into(), Value::Boolean(true));
    plist::to_file_xml(&ents, &e).map_err(fail)?;
    let status = std::process::Command::new(ldid)
        .arg(format!("-S{}", ents.display()))
        .arg(&exe)
        .status()
        .map_err(fail)?;
    if !status.success() {
        return Err(format!("ldid couldn't sign the keychain helper ({status})"));
    }
    Ok(exe)
}

/// The keychain groups the device's items are in, from its keychain
/// database (copied off through afc2, or over SSH).
fn device_groups(device: &Device) -> Result<Vec<String>, String> {
    let mut afc = crate::afc2::Root::open(device)
        .map_err(|e| format!("passwords need afc2 or SSH on the device (`bt jailbreak setup`): {e}"))?;
    let dir = std::env::temp_dir().join(format!("bt-keychain-db-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(fail)?;
    let result = (|| {
        for suffix in ["", "-wal", "-shm"] {
            if let Ok(data) = afc.read_file(&format!("{DB}{suffix}")) {
                std::fs::write(dir.join(format!("keychain-2.db{suffix}")), data).map_err(fail)?;
            }
        }
        let conn = rusqlite::Connection::open(dir.join("keychain-2.db")).map_err(fail)?;
        let mut stmt = conn
            .prepare("SELECT DISTINCT agrp FROM genp UNION SELECT DISTINCT agrp FROM inet")
            .map_err(|e| format!("the keychain database can't be read here: {e}"))?;
        let groups: Vec<String> = stmt
            .query_map([], |r| r.get::<_, Option<String>>(0))
            .map_err(fail)?
            .filter_map(|g| g.ok().flatten())
            .filter(|g| !g.is_empty() && g.is_ascii())
            .collect();
        Ok(groups)
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// The device's movable passwords saved into `dir/passwords.plist`.
pub fn save(device: &Device, dir: &Path, out: &mut impl Write) -> Result<(), String> {
    if !crate::ssh::available(device) {
        return Err("passwords need SSH on the device (OpenSSH from Cydia)".into());
    }
    let mut groups = device_groups(device)?;
    if !groups.iter().any(|g| g == "apple") {
        groups.push("apple".into());
    }
    let helper = signed_helper(device, &groups)?;
    let archive = crate::ssh::tar(&[("bt-keychain".into(), helper.as_path())]);
    let _ = std::fs::remove_dir_all(helper.parent().unwrap());
    let script = "d=/tmp/bt-keychain.$$; rm -rf $d; mkdir -p $d && cd $d && tar xf - >&2 || exit 1\n\
                  chmod 755 bt-keychain\n\
                  ./bt-keychain export; s=$?\n\
                  cd /; rm -rf $d; exit $s\n";
    let (code, data) = crate::ssh::output_with(device, script, archive?)?;
    if code != 0 {
        return Err(format!("the keychain helper failed ({code}); its message is above"));
    }
    let all: Vec<Value> = plist::from_bytes(&data).map_err(|e| format!("the helper's answer: {e}"))?;
    let items: Vec<Value> = all
        .iter()
        .filter_map(Value::as_dictionary)
        .filter(|i| movable(i))
        .map(|i| Value::Dictionary(settable(i)))
        .collect();
    let wifi = items
        .iter()
        .filter_map(Value::as_dictionary)
        .filter(|i| i.get("svce").and_then(Value::as_string) == Some("AirPort"))
        .count();
    std::fs::create_dir_all(dir).map_err(fail)?;
    let file = dir.join(FILE);
    write_private(&file, &Value::Array(items.clone()))?;
    writeln!(
        out,
        "Saved {} passwords ({wifi} Wi-Fi networks); {} stay, being for this device only.\n\
         {} holds them unencrypted: keep it safe, or delete it after use.",
        items.len(),
        all.len() - items.len(),
        file.display()
    )
    .map_err(fail)
}

/// A file only its owner can read.
fn write_private(file: &Path, value: &Value) -> Result<(), String> {
    let mut f = {
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        o.open(file).map_err(fail)?
    };
    plist::to_writer_binary(&mut f, value).map_err(fail)
}

/// The passwords in `dir/passwords.plist` added to the device (ones there
/// already get the saved password).
pub fn load(device: &Device, dir: &Path, out: &mut impl Write) -> Result<(), String> {
    if !crate::ssh::available(device) {
        return Err("passwords need SSH on the device (OpenSSH from Cydia)".into());
    }
    let file = dir.join(FILE);
    let items: Vec<Value> = plist::from_file(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let mut groups: Vec<String> = items
        .iter()
        .filter_map(|i| i.as_dictionary()?.get("agrp")?.as_string().map(str::to_owned))
        .collect();
    groups.sort();
    groups.dedup();
    let helper = signed_helper(device, &groups)?;
    let archive = crate::ssh::tar(&[
        ("bt-keychain".into(), helper.as_path()),
        ("items.plist".into(), file.as_path()),
    ]);
    let _ = std::fs::remove_dir_all(helper.parent().unwrap());
    // wifid restarted: it reads the passwords of known networks again.
    let script = "d=/tmp/bt-keychain.$$; rm -rf $d; mkdir -p $d && cd $d && tar xf - || exit 1\n\
                  chmod 755 bt-keychain\n\
                  ./bt-keychain import < items.plist; s=$?\n\
                  cd /; rm -rf $d\n\
                  killall -9 wifid 2>/dev/null\n\
                  exit $s\n";
    writeln!(out, "Adding {} passwords over SSH...", items.len()).map_err(fail)?;
    match crate::ssh::run(device, script, Some(archive?))? {
        0 => writeln!(out, "Done.").map_err(fail),
        2 => Err("some passwords weren't added (see above)".into()),
        code => Err(format!("the keychain helper failed ({code})")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(pairs: &[(&str, &str)]) -> Dictionary {
        let mut d: Dictionary = pairs.iter().map(|(k, v)| (k.to_string(), Value::from(*v))).collect();
        d.insert("v_Data".into(), Value::Data(b"secret".to_vec()));
        d
    }

    #[test]
    fn this_device_only_and_device_groups_stay() {
        assert!(movable(&item(&[("class", "genp"), ("svce", "AirPort"), ("agrp", "apple"), ("pdmn", "ck")])));
        assert!(!movable(&item(&[("class", "genp"), ("agrp", "apple"), ("pdmn", "cku")])));
        assert!(!movable(&item(&[("class", "genp"), ("agrp", "lockdown-identities"), ("pdmn", "ck")])));
        assert!(!movable(&item(&[("class", "keys"), ("agrp", "apple"), ("pdmn", "ck")])));
    }

    #[test]
    fn only_settable_attributes_go_back() {
        let mut i = item(&[("class", "inet"), ("srvr", "mail.example.com"), ("sha1", "x")]);
        i.insert("cdat".into(), Value::from("2013"));
        let s = settable(&i);
        assert!(s.contains_key("srvr") && s.contains_key("v_Data"));
        assert!(!s.contains_key("sha1") && !s.contains_key("cdat"));
    }

    #[test]
    fn the_helper_is_an_armv7_executable() {
        assert_eq!(&HELPER[..4], &0xfeedface_u32.to_le_bytes());
    }
}
