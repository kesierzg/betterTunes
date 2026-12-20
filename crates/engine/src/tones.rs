//! Ringtones on iPhones (and the tones of iPod touches and iPads): `.m4r`
//! files in `iTunes_Control/Ringtones`, listed in
//! `iTunes_Control/iTunes/Ringtones.plist`, which maps each file to its
//! name, length and the library's ID for it, as iTunes writes it.
//!
//! A sync adds the chosen ringtones that aren't there and, with
//! remove-others on, takes off the ones this library put there that aren't
//! chosen any more. Tones from anywhere else are left alone. The device may
//! only list new tones in Settings › Sounds after a restart.

use bettertunes_core::sync::{Item, Remap};
use bettertunes_device::afc::{self, Afc};
use bettertunes_device::Device;
use plist::{Dictionary, Value};
use std::collections::HashSet;

const DIR: &str = "/iTunes_Control/Ringtones";
const LIST: &str = "/iTunes_Control/iTunes/Ringtones.plist";

#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    pub added: usize,
    pub kept: usize,
    pub removed: usize,
}

/// Puts `tones` on the device. `library` holds the IDs of every track in
/// the library, so tones it put there earlier can be told from others.
pub fn sync(
    device: &Device,
    tones: &[Item],
    library: &HashSet<u64>,
    remove_others: bool,
    remap: &Remap,
) -> Result<Outcome, String> {
    let fail = |e: bettertunes_device::Error| e.to_string();
    let mut afc = Afc::new(device.start_service(afc::SERVICE).map_err(fail)?);
    let mut list = match afc.file_info(LIST).map_err(fail)? {
        Some(_) => {
            let data = afc.read_file(LIST).map_err(fail)?;
            Value::from_reader(std::io::Cursor::new(data))
                .ok()
                .and_then(Value::into_dictionary)
                .unwrap_or_default()
        }
        None => Dictionary::new(),
    };
    let mut entries = list
        .remove("Ringtones")
        .and_then(Value::into_dictionary)
        .unwrap_or_default();
    let chosen: HashSet<u64> = tones.iter().map(|i| i.track.persistent_id).collect();
    let mut outcome = Outcome::default();

    let on_device: Vec<(String, Option<u64>)> = entries
        .iter()
        .map(|(file, e)| (file.clone(), entry_pid(e)))
        .collect();
    if remove_others {
        for (file, pid) in &on_device {
            let Some(pid) = pid else { continue };
            if library.contains(pid) && !chosen.contains(pid) {
                let path = format!("{DIR}/{file}");
                if afc.file_info(&path).map_err(fail)?.is_some() {
                    afc.remove(&path).map_err(fail)?;
                }
                entries.remove(file);
                outcome.removed += 1;
            }
        }
    }
    let present: HashSet<u64> = on_device.iter().filter_map(|(_, p)| *p).collect();
    let mut names: HashSet<String> = entries.keys().cloned().collect();
    if let Ok(files) = afc.read_dir(DIR) {
        names.extend(files);
    }
    let mut made_dir = false;
    for item in tones {
        let t = item.track;
        if present.contains(&t.persistent_id) {
            outcome.kept += 1;
            continue;
        }
        let source = remap.apply(t.location.as_ref().ok_or("no file")?);
        let data = std::fs::read(&source).map_err(|e| format!("{}: {e}", source.display()))?;
        if !made_dir {
            afc.make_dir(DIR).map_err(fail)?;
            made_dir = true;
        }
        let file = file_name(t.persistent_id, &names);
        afc.write_file(&format!("{DIR}/{file}"), &data[..])
            .map_err(fail)?;
        names.insert(file.clone());
        entries.insert(file, Value::Dictionary(entry(t)));
        outcome.added += 1;
    }
    if outcome.added + outcome.removed > 0 {
        list.insert("Ringtones".into(), Value::Dictionary(entries));
        let mut out = Vec::new();
        Value::Dictionary(list)
            .to_writer_xml(&mut out)
            .map_err(|e| e.to_string())?;
        afc.write_file(LIST, &out[..]).map_err(fail)?;
    }
    Ok(outcome)
}

/// The list's entry for a tone, with the keys iTunes writes.
fn entry(t: &bettertunes_core::Track) -> Dictionary {
    let mut d = Dictionary::new();
    let name = t
        .title
        .clone()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            t.location
                .as_ref()
                .and_then(|l| l.file_stem())
                .map(|s| s.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "Ringtone".into());
    d.insert("Name".into(), name.into());
    d.insert("GUID".into(), format!("{:016X}", t.persistent_id).into());
    // iTunes stores the ID as a signed number.
    d.insert("PID".into(), (t.persistent_id as i64).into());
    d.insert("Protected Content".into(), false.into());
    d.insert(
        "Total Time".into(),
        u64::from(t.duration_ms.unwrap_or(0)).into(),
    );
    d
}

/// The library ID an entry was put there with, if any.
fn entry_pid(e: &Value) -> Option<u64> {
    let d = e.as_dictionary()?;
    if let Some(g) = d.get("GUID").and_then(Value::as_string) {
        if let Ok(id) = u64::from_str_radix(g, 16) {
            return Some(id);
        }
    }
    let pid = d.get("PID")?;
    pid.as_signed_integer()
        .map(|p| p as u64)
        .or_else(|| pid.as_unsigned_integer())
}

/// Four capital letters, as iTunes names tones ("QWER.m4r"), taken from
/// the ID so the same tone gets the same name, moved on past names in use.
fn file_name(pid: u64, taken: &HashSet<String>) -> String {
    let mut n = pid;
    loop {
        let mut v = n;
        let name: String = (0..4)
            .map(|_| {
                let c = (b'A' + (v % 26) as u8) as char;
                v /= 26;
                c
            })
            .collect();
        let file = format!("{name}.m4r");
        if !taken.contains(&file) {
            return file;
        }
        n = n.wrapping_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bettertunes_core::Track;

    #[test]
    fn names_and_entries() {
        let taken = HashSet::new();
        let a = file_name(0, &taken);
        assert_eq!(a, "AAAA.m4r");
        let taken: HashSet<String> = [a.clone()].into();
        assert_eq!(file_name(0, &taken), "BAAA.m4r");

        let t = Track {
            persistent_id: 0xF000_0000_0000_0001,
            title: Some("Bell".into()),
            duration_ms: Some(25_000),
            ..Default::default()
        };
        let e = Value::Dictionary(entry(&t));
        assert_eq!(entry_pid(&e), Some(0xF000_0000_0000_0001));
        let d = e.as_dictionary().unwrap();
        assert_eq!(d["Name"].as_string(), Some("Bell"));
        assert_eq!(d["Total Time"].as_unsigned_integer(), Some(25_000));
        assert_eq!(d["GUID"].as_string(), Some("F000000000000001"));
    }
}
