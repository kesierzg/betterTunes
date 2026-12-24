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
use std::path::PathBuf;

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

fn read_list(afc: &mut Afc) -> Result<(Dictionary, Dictionary), String> {
    let mut list = match afc.file_info(LIST).map_err(|e| e.to_string())? {
        Some(_) => {
            let data = afc.read_file(LIST).map_err(|e| e.to_string())?;
            // One that can't be read isn't written over.
            Value::from_reader(std::io::Cursor::new(data))
                .ok()
                .and_then(Value::into_dictionary)
                .ok_or("the device's list of ringtones can't be read")?
        }
        None => Dictionary::new(),
    };
    let entries = list.remove("Ringtones").and_then(Value::into_dictionary).unwrap_or_default();
    Ok((list, entries))
}

fn write_list(afc: &mut Afc, mut list: Dictionary, entries: Dictionary) -> Result<(), String> {
    list.insert("Ringtones".into(), Value::Dictionary(entries));
    let mut out = Vec::new();
    Value::Dictionary(list).to_writer_xml(&mut out).map_err(|e| e.to_string())?;
    afc.write_file(LIST, &out[..]).map(drop).map_err(|e| e.to_string())
}

/// The ringtones on the device; an item's ID is its file name there.
pub fn list(afc: &mut Afc) -> Result<Vec<crate::ondevice::Item>, String> {
    let (_, entries) = read_list(afc)?;
    let mut all: Vec<_> = entries
        .iter()
        .filter(|(file, _)| !file.contains('/'))
        .map(|(file, e)| {
            let d = e.as_dictionary();
            let path = format!("{DIR}/{file}");
            crate::ondevice::Item {
                id: file.clone(),
                name: d.and_then(|d| d.get("Name")?.as_string()).unwrap_or(file).to_owned(),
                seconds: d.and_then(|d| d.get("Total Time")?.as_unsigned_integer()).map(|ms| ms as f64 / 1000.0),
                size: crate::ondevice::file_size(afc, &path),
                path: Some(path),
                removable: true,
                ..Default::default()
            }
        })
        .collect();
    all.sort_by_cached_key(|t| t.name.to_lowercase());
    Ok(all)
}

/// Takes ringtones off by file name.
pub fn remove(afc: &mut Afc, files: &[&str]) -> Result<(), String> {
    let (list, mut entries) = read_list(afc)?;
    for f in files {
        let path = format!("{DIR}/{f}");
        if entries.remove(f).is_some() && afc.file_info(&path).map_err(|e| e.to_string())?.is_some() {
            afc.remove(&path).map_err(|e| e.to_string())?;
        }
    }
    write_list(afc, list, entries)
}

/// The longest ringtone iPhones take.
const LONGEST: f64 = 40.0;

/// Adds ringtones from files, making those that aren't `.m4r` or are too
/// long into ones with ffmpeg. Returns how many weren't there yet.
pub fn add(afc: &mut Afc, files: &[PathBuf]) -> Result<usize, String> {
    let fail = |e: bettertunes_device::Error| e.to_string();
    let tmp = std::env::temp_dir().join(format!("bt-tones-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let mut bar = crate::progress::Bar::new();
    let result = (|| {
        // All are made before anything is put on the device.
        let mut ready = Vec::new();
        for (i, f) in files.iter().enumerate() {
            let name = f.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            bar.update("Preparing", i + 1, files.len(), &name);
            let seconds = crate::media::audio_seconds(f).ok_or_else(|| format!("{}: can't be read as a sound (ffprobe, which comes with ffmpeg, is needed)", f.display()))?;
            let as_is = f.extension().is_some_and(|e| e.eq_ignore_ascii_case("m4r")) && seconds <= LONGEST + 0.5;
            let source = if as_is { f.clone() } else {
                let to = tmp.join(format!("{i}.m4a"));
                let out = std::process::Command::new("ffmpeg")
                    .args(["-v", "error", "-y", "-i"]).arg(f)
                    .args(["-t", "40", "-map", "0:a:0", "-map_metadata", "-1", "-c:a", "aac", "-b:a", "256k", "-ar", "44100", "-ac", "2", "-f", "ipod"])
                    .arg(&to).stdin(std::process::Stdio::null()).output()
                    .map_err(|e| format!("ffmpeg: {e}"))?;
                if !out.status.success() {
                    return Err(format!("{}: {}", f.display(), String::from_utf8_lossy(&out.stderr).trim()));
                }
                to
            };
            let data = std::fs::read(&source).map_err(|e| e.to_string())?;
            ready.push((name, seconds.min(LONGEST), data));
        }
        let (list, mut entries) = read_list(afc)?;
        let mut names: HashSet<String> = entries.keys().cloned().collect();
        names.extend(afc.read_dir(DIR).unwrap_or_default());
        let mut there: HashSet<u64> = entries.iter().filter_map(|(_, e)| entry_pid(e)).collect();
        if afc.file_info(DIR).map_err(fail)?.is_none() {
            afc.make_dir(DIR).map_err(fail)?;
        }
        let mut added = 0;
        for (i, (name, seconds, data)) in ready.iter().enumerate() {
            bar.update("Copying", i + 1, ready.len(), name);
            // The same name and length is the same tone.
            let id = crate::push::name_id(&format!("ringtone {name} {:.1}", seconds));
            if !there.insert(id) {
                continue;
            }
            let file = file_name(id, &names);
            afc.write_file(&format!("{DIR}/{file}"), &data[..]).map_err(fail)?;
            names.insert(file.clone());
            let t = bettertunes_core::Track {
                persistent_id: id,
                title: Some(name.clone()),
                duration_ms: Some((seconds * 1000.0) as u32),
                ..Default::default()
            };
            entries.insert(file, Value::Dictionary(entry(&t)));
            added += 1;
        }
        if added > 0 {
            write_list(afc, list, entries)?;
        }
        Ok(added)
    })();
    bar.end_line();
    let _ = std::fs::remove_dir_all(&tmp);
    result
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

    /// A device's file service in memory, as far as ringtones need it.
    #[derive(Default, Clone)]
    struct Fake(std::rc::Rc<std::cell::RefCell<State>>);
    #[derive(Default)]
    struct State {
        files: std::collections::BTreeMap<String, Vec<u8>>,
        dirs: HashSet<String>,
        open: Vec<(String, usize)>,
        sent: Vec<u8>,
        replies: std::collections::VecDeque<u8>,
    }
    // Used by one thread only.
    unsafe impl Send for Fake {}

    impl State {
        fn answer(&mut self, op: u64, args: &[u8], payload: &[u8]) {
            let text = || String::from_utf8_lossy(args).trim_end_matches('\0').to_owned();
            let num = |i: usize| u64::from_le_bytes(args[i * 8..i * 8 + 8].try_into().unwrap());
            let status = |c: u64| (1, c.to_le_bytes().to_vec());
            let (op, body) = match op {
                0x03 => {
                    let dir = format!("{}/", text());
                    let names: Vec<_> = self.files.keys().filter_map(|f| f.strip_prefix(&dir)).collect();
                    (2, (names.join("\0") + "\0").into_bytes())
                }
                0x08 => status(if self.files.remove(&text()).is_some() { 0 } else { 8 }),
                0x09 => {
                    self.dirs.insert(text());
                    status(0)
                }
                0x0a => match self.files.get(&text()) {
                    Some(f) => (2, format!("st_size\0{}\0st_ifmt\0S_IFREG\0", f.len()).into_bytes()),
                    None if self.dirs.contains(&text()) => (2, b"st_size\x000\0st_ifmt\0S_IFDIR\0".to_vec()),
                    None => status(8),
                },
                0x0d => {
                    let path = String::from_utf8_lossy(&args[8..]).trim_end_matches('\0').to_owned();
                    if num(0) != 1 {
                        self.files.insert(path.clone(), Vec::new());
                    }
                    self.open.push((path, 0));
                    (0x0e, (self.open.len() as u64).to_le_bytes().to_vec())
                }
                0x0f => {
                    let (path, at) = &mut self.open[num(0) as usize - 1];
                    let f = &self.files[path];
                    let end = (*at + num(1) as usize).min(f.len());
                    let part = f[*at..end].to_vec();
                    *at = end;
                    (2, part)
                }
                0x10 => {
                    let path = &self.open[num(0) as usize - 1].0;
                    self.files.get_mut(path).unwrap().extend(payload);
                    status(0)
                }
                0x14 => status(0),
                other => panic!("operation {other:#x}"),
            };
            self.replies.extend(b"CFA6LPAA");
            let len = 40 + body.len() as u64;
            for v in [len, len, 0, op] {
                self.replies.extend(v.to_le_bytes());
            }
            self.replies.extend(body);
        }
    }
    impl std::io::Write for Fake {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            let mut s = self.0.borrow_mut();
            s.sent.extend(data);
            while s.sent.len() >= 40 {
                let n = |i: usize| u64::from_le_bytes(s.sent[8 + i * 8..16 + i * 8].try_into().unwrap());
                let (total, this, op) = (n(0) as usize, n(1) as usize, n(3));
                if s.sent.len() < total {
                    break;
                }
                let packet: Vec<u8> = s.sent.drain(..total).collect();
                s.answer(op, &packet[40..this], &packet[this..]);
            }
            Ok(data.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl std::io::Read for Fake {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            std::io::Read::read(&mut self.0.borrow_mut().replies, out)
        }
    }

    #[test]
    fn adds_lists_and_removes() {
        let fake = Fake::default();
        // One iTunes put there, and a key of the list bt doesn't know.
        let mut d = Dictionary::new();
        let mut old = Dictionary::new();
        old.insert("Name".into(), "Old".into());
        old.insert("GUID".into(), "00000000000000AA".into());
        let mut rs = Dictionary::new();
        rs.insert("ABCD.m4r".into(), Value::Dictionary(old));
        d.insert("Ringtones".into(), Value::Dictionary(rs));
        d.insert("Other".into(), 7.into());
        let mut data = Vec::new();
        Value::Dictionary(d).to_writer_xml(&mut data).unwrap();
        fake.0.borrow_mut().files.insert(LIST.into(), data);
        fake.0.borrow_mut().files.insert(format!("{DIR}/ABCD.m4r"), vec![1, 2, 3]);
        let mut afc = Afc::new(Box::new(fake.clone()));

        assert_eq!(list(&mut afc).unwrap()[0].name, "Old");
        let have = |tool: &str| std::process::Command::new(tool).arg("-version").output().is_ok();
        if have("ffmpeg") && have("ffprobe") {
            let wav = std::env::temp_dir().join(format!("Beep {}.wav", std::process::id()));
            let ok = std::process::Command::new("ffmpeg")
                .args(["-v", "error", "-y", "-f", "lavfi", "-i", "sine=d=45"])
                .arg(&wav)
                .status()
                .unwrap();
            assert!(ok.success());
            assert_eq!(add(&mut afc, std::slice::from_ref(&wav)), Ok(1));
            assert_eq!(add(&mut afc, std::slice::from_ref(&wav)), Ok(0));
            let _ = std::fs::remove_file(&wav);
            let all = list(&mut afc).unwrap();
            assert_eq!(all.len(), 2);
            let new = all.iter().find(|t| t.name.starts_with("Beep")).unwrap();
            assert_eq!(new.seconds, Some(40.0));
            assert!(new.id.ends_with(".m4r") && new.size.unwrap() > 1000);
            assert!(fake.0.borrow().files[new.path.as_ref().unwrap()][4..].starts_with(b"ftyp"));
            remove(&mut afc, &[&new.id]).unwrap();
            assert!(!fake.0.borrow().files.contains_key(new.path.as_ref().unwrap()));
        }
        // What was there stays as it was.
        assert_eq!(list(&mut afc).unwrap().len(), 1);
        assert_eq!(fake.0.borrow().files[&format!("{DIR}/ABCD.m4r")], [1, 2, 3]);
        let after: Dictionary = plist::from_bytes(&fake.0.borrow().files[LIST]).unwrap();
        assert_eq!(after["Other"].as_unsigned_integer(), Some(7));
        // A list that can't be read isn't replaced.
        fake.0.borrow_mut().files.insert(LIST.into(), b"junk".to_vec());
        assert!(remove(&mut afc, &["ABCD.m4r"]).is_err());
        assert_eq!(fake.0.borrow().files[LIST], b"junk");
    }
}
