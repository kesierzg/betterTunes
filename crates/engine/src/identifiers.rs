//! What tells devices of the same name apart: serial number, IMEI, ECID,
//! UDID. They never change, so they're read once and kept on this computer
//! (`identifiers.json`), for the devices that aren't connected. For one not
//! seen since betterTunes keeps them, its full backup has some.

use bettertunes_core::profile::data_dir;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Identifiers {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imei: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ecid: Option<u64>,
}

/// Held while the file is read, changed and written; the devices asked
/// since this started.
static ASKED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

type All = BTreeMap<String, Identifiers>;

fn load() -> All {
    data_dir()
        .ok()
        .and_then(|d| std::fs::read(d.join("identifiers.json")).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Only a convenience: when it can't be written, they're read again later.
fn save(all: &All) {
    let Ok(dir) = data_dir() else { return };
    let _ = std::fs::create_dir_all(&dir);
    let tmp = dir.join(format!("identifiers.json.{}", std::process::id()));
    if let Ok(b) = serde_json::to_vec_pretty(all) {
        if std::fs::write(&tmp, b).is_ok() {
            let _ = std::fs::rename(&tmp, dir.join("identifiers.json"));
        }
    }
}

impl Identifiers {
    /// What `new` says, and what only `self` knows.
    fn with(&self, new: Identifiers) -> Identifiers {
        Identifiers {
            serial: new.serial.or_else(|| self.serial.clone()),
            imei: new.imei.or_else(|| self.imei.clone()),
            meid: new.meid.or_else(|| self.meid.clone()),
            ecid: new.ecid.or(self.ecid),
        }
    }

    /// For showing, in this order.
    fn list(&self, id: &str) -> Value {
        let ecid = self.ecid.or_else(|| ecid_in(id)).map(|e| format!("0x{e:016x}"));
        let own = if id.starts_with("0x") { "FireWire GUID" } else { "UDID" };
        let rows = [
            ("Serial number", self.serial.clone()),
            ("IMEI", self.imei.clone()),
            ("MEID", self.meid.clone()),
            ("ECID", ecid),
            (own, Some(id.to_owned())),
        ];
        rows.into_iter()
            .filter_map(|(label, v)| v.map(|v| json!({ "label": label, "value": v })))
            .collect()
    }
}

/// Since 2018 a UDID is the chip's ID and the ECID: 8 digits, a dash, 16.
fn ecid_in(udid: &str) -> Option<u64> {
    let (chip, ecid) = udid.split_once('-')?;
    (chip.len() == 8 && ecid.len() == 16).then(|| u64::from_str_radix(ecid, 16).ok())?
}

/// Of a connected, paired device: asked for with `read` the first time.
pub fn connected(id: &str, read: impl FnOnce() -> Identifiers) -> Value {
    let mut asked = ASKED.lock().unwrap_or_else(|e| e.into_inner());
    let mut all = load();
    let mut ids = all.get(id).cloned().unwrap_or_default();
    if !asked.contains(id) {
        let new = ids.with(read());
        if new.serial.is_some() {
            asked.insert(id.to_owned());
        }
        if new != ids {
            all.insert(id.to_owned(), new.clone());
            save(&all);
            ids = new;
        }
    }
    ids.list(id)
}

/// Of a device that may be away.
pub fn known(id: &str) -> Value {
    let _one = ASKED.lock().unwrap_or_else(|e| e.into_inner());
    let mut all = load();
    if let Some(ids) = all.get(id) {
        return ids.list(id);
    }
    let ids = in_backup(id).unwrap_or_default();
    if ids != Identifiers::default() {
        all.insert(id.to_owned(), ids.clone());
        save(&all);
    }
    ids.list(id)
}

fn in_backup(id: &str) -> Option<Identifiers> {
    let info = data_dir().ok()?.join("backups/full").join(id).join("Info.plist");
    let info: plist::Dictionary = plist::from_file(info).ok()?;
    let text = |k: &str| Some(info.get(k)?.as_string()?.to_owned()).filter(|v| !v.is_empty());
    Some(Identifiers { serial: text("Serial Number"), imei: text("IMEI"), meid: text("MEID"), ecid: None })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listed_in_order_and_kept() {
        let old = Identifiers { serial: Some("AAA".into()), imei: Some("35".into()), ..Default::default() };
        let ids = old.with(Identifiers { serial: Some("AAA".into()), ecid: Some(0x1a2b), ..Default::default() });
        let list = ids.list("ab12");
        let labels: Vec<_> = list.as_array().unwrap().iter().map(|r| r["label"].as_str().unwrap()).collect();
        assert_eq!(labels, ["Serial number", "IMEI", "ECID", "UDID"]);
        assert_eq!(list[2]["value"], "0x0000000000001a2b");
    }

    #[test]
    fn ecid_from_newer_udids_only() {
        assert_eq!(ecid_in("00008030-000000000000ABCD"), Some(0xabcd));
        assert_eq!(ecid_in(&"f".repeat(40)), None);
        assert_eq!(Identifiers::default().list("0x000A27")[0]["label"], "FireWire GUID");
    }
}
