//! Device backups before iPhone OS 4, through `com.apple.mobilebackup`
//! (DeviceLink 100), in the layout iTunes 7 and 8 kept them in.
//!
//! The device sends every file it backs up, then a manifest it has signed
//! (`AuthSignature`), which goes back unchanged when restoring: the device
//! only takes files the manifest lists. iPhone OS 1.x sends each file as a
//! `BackupMessageSendFilePiece` whose data is a whole `.mdbackup` plist
//! (`Data`, `Path`, `Version`, `Greylist`); iPhone OS 2 and 3 send
//! `.mddata` and `.mdinfo` files through `DLSendFile`. A restore sends each
//! file back to `/tmp/RestoreFile.plist` as Apple's own backup tool does:
//! a `.mdbackup` as it is, or a `.mddata` with its `.mdinfo` as the info.
//!
//! The 1.x side was worked out against an iPod touch on 1.1.2, Apple's
//! AppleMobileBackup and its syslog; the 2.x/3.x side follows
//! libimobiledevice's `idevicebackup`.

use crate::backup::{read_array, write_array, Progress};
use crate::{Device, Error, Result, Stream};
use plist::{Dictionary, Value};
use std::fs;
use std::io::Write;
use std::path::Path;

pub const SERVICE: &str = "com.apple.mobilebackup";

/// The protocol version asked for; devices answer with their own.
const PROTOCOL: &str = "1.6";

/// Where restored files go on the device, whatever they are.
const RESTORE_DEST: &str = "/tmp/RestoreFile.plist";

const CHUNK: usize = 8192;

/// What a backup or restore moved.
#[derive(Debug, Default, Clone, Copy)]
pub struct Done {
    pub files: u64,
    pub bytes: u64,
}

/// How a restore treats the device.
#[derive(Debug, Clone, Copy)]
pub struct RestoreFlags {
    /// Tell SpringBoard, which shows the restore and restarts at the end.
    pub notify_springboard: bool,
    /// Keep the device's settings where the backup has its own.
    pub preserve_settings: bool,
}

struct Session {
    stream: Box<dyn Stream>,
}

impl Session {
    fn open(device: &Device) -> Result<Session> {
        let mut stream = device.start_service(SERVICE)?;
        let hello = read_array(&mut stream)?;
        if name(&hello) != Some("DLMessageVersionExchange") {
            return Err(Error::protocol(format!(
                "backup service opened with {hello:?}"
            )));
        }
        let major = hello
            .get(1)
            .and_then(Value::as_unsigned_integer)
            .unwrap_or(0);
        write_array(
            &mut stream,
            vec![
                "DLMessageVersionExchange".into(),
                "DLVersionsOk".into(),
                Value::Integer(major.into()),
            ],
        )?;
        let ready = read_array(&mut stream)?;
        if name(&ready) != Some("DLMessageDeviceReady") {
            return Err(Error::protocol(format!(
                "backup service not ready: {ready:?}"
            )));
        }
        Ok(Session { stream })
    }

    fn send(&mut self, message: Dictionary) -> Result<()> {
        write_array(
            &mut self.stream,
            vec!["DLMessageProcessMessage".into(), Value::Dictionary(message)],
        )
    }

    fn receive(&mut self) -> Result<Vec<Value>> {
        read_array(&mut self.stream)
    }

    /// Reads the next process message, failing on anything else or on
    /// the device's error and refusal messages.
    fn receive_message(&mut self) -> Result<Dictionary> {
        let msg = self.receive()?;
        match name(&msg) {
            Some("DLMessageProcessMessage") => {}
            Some("DLMessageDisconnect") => {
                return Err(Error::Refused(format!(
                    "the backup service disconnected: {}",
                    msg.get(1).and_then(Value::as_string).unwrap_or("")
                )))
            }
            _ => return Err(Error::protocol(format!("unexpected message {msg:?}"))),
        }
        let dict = msg
            .get(1)
            .and_then(Value::as_dictionary)
            .cloned()
            .unwrap_or_default();
        refused(&dict)?;
        Ok(dict)
    }

    fn disconnect(mut self) {
        let _ = write_array(
            &mut self.stream,
            vec![
                "DLMessageDisconnect".into(),
                "All done, thanks for the memories".into(),
            ],
        );
    }
}

fn message(kind: &str) -> Dictionary {
    let mut d = Dictionary::new();
    d.insert("BackupMessageTypeKey".into(), kind.into());
    d
}

fn kind(d: &Dictionary) -> &str {
    d.get("BackupMessageTypeKey")
        .and_then(Value::as_string)
        .unwrap_or("")
}

fn refused(d: &Dictionary) -> Result<()> {
    match kind(d) {
        "BackupMessageError" | "BackupMessageBackupReplyRefused" | "BackupMessageRestoreReplyRefused" => {
            let reason = d
                .get("BackupErrorReasonKey")
                .and_then(Value::as_string)
                .unwrap_or("no reason given");
            Err(Error::Refused(format!("the device's backup service: {reason}")))
        }
        _ => Ok(()),
    }
}

fn name(msg: &[Value]) -> Option<&str> {
    msg.first().and_then(Value::as_string)
}

/// A file name the device chose, kept inside the backup folder.
fn safe_name(dest: &str) -> Result<String> {
    let name = dest.trim_start_matches('/');
    if name.is_empty() || name.contains('/') || name.contains('\\') || name.starts_with('.') {
        return Err(Error::protocol(format!("bad file name from the device: {dest:?}")));
    }
    Ok(name.to_owned())
}

/// Backs the device up into `dir`, replacing what's there only once the
/// whole backup has arrived. Writes `Manifest.plist` and the files; the
/// caller adds Info.plist.
pub fn backup(device: &Device, dir: &Path, mut progress: impl FnMut(&Progress)) -> Result<Done> {
    let partial = dir.with_extension("partial");
    if partial.exists() {
        fs::remove_dir_all(&partial)?;
    }
    fs::create_dir_all(&partial)?;
    let mut session = Session::open(device)?;
    let mut request = message("BackupMessageBackupRequest");
    request.insert("BackupComputerBasePathKey".into(), "/".into());
    request.insert("BackupProtocolVersion".into(), PROTOCOL.into());
    session.send(request)?;

    let mut done = Done::default();
    let mut total = 0u64;
    let manifest = loop {
        let msg = session.receive()?;
        match name(&msg) {
            // iPhone OS 2 and 3: files through DeviceLink.
            Some("DLSendFile") => {
                let data = msg.get(1).and_then(Value::as_data).unwrap_or(&[]);
                let info = msg
                    .get(2)
                    .and_then(Value::as_dictionary)
                    .cloned()
                    .unwrap_or_default();
                if save_piece(&partial, &info, data)? {
                    done.files += 1;
                    session.send(message("kBackupMessageBackupFileReceived"))?;
                }
                done.bytes += data.len() as u64;
            }
            Some("DLMessageProcessMessage") => {
                let d = msg
                    .get(1)
                    .and_then(Value::as_dictionary)
                    .cloned()
                    .unwrap_or_default();
                refused(&d)?;
                match kind(&d) {
                    // iPhone OS 2 and 3 want their reply echoed first.
                    "BackupMessageBackupReplyOK" => session.send(d)?,
                    // iPhone OS 1: the file comes inside the message.
                    "BackupMessageSendFilePiece" => {
                        let data = d
                            .get("BackupFileDataKey")
                            .and_then(Value::as_data)
                            .unwrap_or(&[]);
                        let mut info = d
                            .get("BackupFileInfoKey")
                            .and_then(Value::as_dictionary)
                            .cloned()
                            .unwrap_or_default();
                        if let Some(t) = info.get("BackupTotalSizeKey").and_then(Value::as_unsigned_integer) {
                            total = t;
                        }
                        let dest = info
                            .get("DLFileDest")
                            .and_then(Value::as_string)
                            .unwrap_or("")
                            .to_owned();
                        info.insert("DLFileDest".into(), format!("{dest}.mdbackup").into());
                        done.bytes += data.len() as u64;
                        if save_piece(&partial, &info, data)? {
                            done.files += 1;
                            session.send(message("kBackupMessageBackupFileReceived"))?;
                        }
                    }
                    "BackupMessageBackupFinished" => {
                        let manifest = d
                            .get("BackupManifestKey")
                            .and_then(Value::as_dictionary)
                            .cloned()
                            .ok_or_else(|| Error::protocol("the backup finished without a manifest"))?;
                        break manifest;
                    }
                    other => {
                        return Err(Error::protocol(format!("unexpected backup message {other:?}")))
                    }
                }
            }
            _ => return Err(Error::protocol(format!("unexpected message {msg:?}"))),
        }
        progress(&Progress {
            percent: (total > 0).then(|| (done.bytes as f64 * 100.0 / total as f64).min(100.0)),
            bytes: done.bytes,
            files: done.files,
        });
    };
    session.disconnect();
    plist::to_file_xml(partial.join("Manifest.plist"), &Value::Dictionary(manifest))?;
    // Files from an earlier backup's Info.plist are kept by the caller.
    if dir.exists() {
        let old = dir.with_extension("old");
        if old.exists() {
            fs::remove_dir_all(&old)?;
        }
        fs::rename(dir, &old)?;
        fs::rename(&partial, dir)?;
        fs::remove_dir_all(&old)?;
    } else {
        fs::rename(&partial, dir)?;
    }
    Ok(done)
}

/// Appends a piece at its offset; true once the file is complete.
fn save_piece(dir: &Path, info: &Dictionary, data: &[u8]) -> Result<bool> {
    let dest = info
        .get("DLFileDest")
        .and_then(Value::as_string)
        .ok_or_else(|| Error::protocol("a file without a name"))?;
    let path = dir.join(safe_name(dest)?);
    let offset = info
        .get("DLFileOffsetKey")
        .and_then(Value::as_unsigned_integer)
        .unwrap_or(0);
    let mut f = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(offset == 0)
        .open(&path)?;
    use std::io::Seek;
    f.seek(std::io::SeekFrom::Start(offset))?;
    f.write_all(data)?;
    Ok(info.get("DLFileStatusKey").and_then(Value::as_unsigned_integer) == Some(2))
}

/// The manifest of a backup in `dir`, and the files it lists (by name in
/// the folder) with the entries the device wrote for them.
pub struct Backup {
    pub manifest: Dictionary,
    pub files: Vec<(String, Dictionary)>,
}

/// Whether `dir` holds a backup in this older format.
pub fn is_backup(dir: &Path) -> bool {
    matches!(
        plist::from_file::<_, Value>(dir.join("Manifest.plist")),
        Ok(Value::Dictionary(d)) if d.contains_key("AuthSignature")
    )
}

/// Reads and checks a backup: every listed file has to be there.
pub fn open(dir: &Path) -> Result<Backup> {
    let manifest = match plist::from_file::<_, Value>(dir.join("Manifest.plist"))? {
        Value::Dictionary(d) => d,
        _ => return Err(Error::protocol("Manifest.plist isn't a dictionary")),
    };
    let data = manifest
        .get("Data")
        .and_then(Value::as_data)
        .ok_or_else(|| Error::protocol("Manifest.plist has no Data"))?;
    let inner: Dictionary = plist::from_bytes(data)?;
    let mut files = Vec::new();
    for (hash, entry) in inner
        .get("Files")
        .and_then(Value::as_dictionary)
        .into_iter()
        .flatten()
    {
        let entry = entry.as_dictionary().cloned().unwrap_or_default();
        safe_name(hash)?;
        let present = dir.join(format!("{hash}.mdbackup")).exists()
            || (dir.join(format!("{hash}.mddata")).exists() && dir.join(format!("{hash}.mdinfo")).exists());
        if !present {
            return Err(Error::protocol(format!("the backup is missing file {hash}")));
        }
        files.push((hash.clone(), entry));
    }
    Ok(Backup { manifest, files })
}

/// The device path a backed-up file came from, for messages.
pub fn file_path(dir: &Path, hash: &str) -> Option<String> {
    let read = |p: &Path| plist::from_file::<_, Value>(p).ok();
    let path = |d: &Dictionary| d.get("Path").and_then(Value::as_string).map(str::to_owned);
    if let Some(Value::Dictionary(d)) = read(&dir.join(format!("{hash}.mdbackup"))) {
        return path(&d);
    }
    let info = read(&dir.join(format!("{hash}.mdinfo")))?;
    let meta = info.as_dictionary()?.get("Metadata")?.as_data()?;
    let meta: Dictionary = plist::from_bytes(meta).ok()?;
    path(&meta)
}

/// Sends a backup in `dir` back to the device. Its settings, contacts,
/// calendars and so on are replaced by the backup's.
pub fn restore(
    device: &Device,
    dir: &Path,
    flags: RestoreFlags,
    mut progress: impl FnMut(&Progress),
) -> Result<Done> {
    let backup = open(dir)?;
    let mut session = Session::open(device)?;
    let mut request = message("kBackupMessageRestoreRequest");
    request.insert("BackupManifestKey".into(), Value::Dictionary(backup.manifest.clone()));
    request.insert("BackupProtocolVersion".into(), PROTOCOL.into());
    request.insert("BackupNotifySpringBoard".into(), flags.notify_springboard.into());
    request.insert("BackupPreserveSettings".into(), flags.preserve_settings.into());
    request.insert("BackupPreserveCameraRoll".into(), true.into());
    session.send(request)?;
    let reply = session.receive_message()?;
    if kind(&reply) != "BackupMessageRestoreReplyOK" {
        return Err(Error::protocol(format!("the device answered the restore with {reply:?}")));
    }

    let mut done = Done::default();
    let count = backup.files.len().max(1) as f64;
    for (hash, entry) in &backup.files {
        let (data, mut info) = match fs::read(dir.join(format!("{hash}.mdbackup"))) {
            Ok(data) => (data, Dictionary::new()),
            Err(_) => {
                let info = match plist::from_file::<_, Value>(dir.join(format!("{hash}.mdinfo")))? {
                    Value::Dictionary(d) => d,
                    _ => Dictionary::new(),
                };
                (fs::read(dir.join(format!("{hash}.mddata")))?, info)
            }
        };
        let encrypted = info
            .get("IsEncrypted")
            .and_then(Value::as_boolean)
            .unwrap_or(false);
        info.insert("DLFileAttributesKey".into(), Value::Dictionary(entry.clone()));
        info.insert("DLFileSource".into(), hash.clone().into());
        info.insert("DLFileDest".into(), RESTORE_DEST.into());
        info.insert("DLFileIsEncrypted".into(), encrypted.into());
        let mut offset = 0;
        loop {
            let end = (offset + CHUNK).min(data.len());
            let last = end == data.len();
            info.insert("DLFileOffsetKey".into(), Value::Integer((offset as u64).into()));
            info.insert("DLFileStatusKey".into(), Value::Integer((if last { 2u64 } else { 1 }).into()));
            write_array(
                &mut session.stream,
                vec![
                    "DLSendFile".into(),
                    Value::Data(data[offset..end].to_vec()),
                    Value::Dictionary(info.clone()),
                ],
            )?;
            done.bytes += (end - offset) as u64;
            offset = end;
            if last {
                break;
            }
        }
        let ack = session.receive_message()?;
        if kind(&ack) != "BackupMessageRestoreFileReceived" {
            return Err(Error::protocol(format!("expected a file acknowledgement, got {ack:?}")));
        }
        if let Some(e) = ack.get("BackupRestoreError").filter(|e| !matches!(e, Value::Integer(i) if i.as_signed() == Some(0))) {
            return Err(Error::Refused(format!(
                "the device couldn't restore {}: {e:?}",
                file_path(dir, hash).unwrap_or_else(|| hash.clone())
            )));
        }
        done.files += 1;
        progress(&Progress {
            percent: Some(done.files as f64 * 100.0 / count),
            bytes: done.bytes,
            files: done.files,
        });
    }
    session.send(message("BackupMessageRestoreComplete"))?;
    // The device says goodbye (and may already be restarting).
    let _ = session.receive();
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_names_stay_in_the_folder() {
        assert_eq!(safe_name("/6ba2c420da4bbfe39511345a9d82114de868e9f1").unwrap(), "6ba2c420da4bbfe39511345a9d82114de868e9f1");
        assert_eq!(safe_name("abc.mdinfo").unwrap(), "abc.mdinfo");
        assert!(safe_name("/../x").is_err());
        assert!(safe_name("a/b").is_err());
        assert!(safe_name("/").is_err());
    }

    #[test]
    fn pieces_land_at_their_offsets() {
        let dir = std::env::temp_dir().join(format!("bt-backup1-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut info = Dictionary::new();
        info.insert("DLFileDest".into(), "/f.mdbackup".into());
        info.insert("DLFileOffsetKey".into(), Value::Integer(0u64.into()));
        info.insert("DLFileStatusKey".into(), Value::Integer(1u64.into()));
        assert!(!save_piece(&dir, &info, b"hello ").unwrap());
        info.insert("DLFileOffsetKey".into(), Value::Integer(6u64.into()));
        info.insert("DLFileStatusKey".into(), Value::Integer(2u64.into()));
        assert!(save_piece(&dir, &info, b"world").unwrap());
        assert_eq!(fs::read(dir.join("f.mdbackup")).unwrap(), b"hello world");
        fs::remove_dir_all(&dir).unwrap();
    }
}
