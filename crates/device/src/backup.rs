//! Full device backups, as iTunes makes them, through the device's
//! `com.apple.mobilebackup2` service (iPhone OS 4 and later).
//!
//! The device drives the backup: it sends DeviceLink messages asking this
//! computer to store files it uploads, hand back files from an earlier
//! backup, list, move, copy and remove files, and report free space. All
//! paths are relative to the backup folder, which holds one folder per
//! device (named by UDID) in iTunes' layout, so a backup made here can be
//! restored by iTunes or Finder and the other way round.
//!
//! Message and file framing follow libimobiledevice's `idevicebackup2`.

use crate::lockdown::Lockdown;
use crate::{Device, Error, Result, Stream};
use plist::{Dictionary, Value};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

pub const SERVICE: &str = "com.apple.mobilebackup2";

const CODE_SUCCESS: u8 = 0x00;
const CODE_ERROR_LOCAL: u8 = 0x06;
const CODE_ERROR_REMOTE: u8 = 0x0b;
const CODE_FILE_DATA: u8 = 0x0c;

const EMPTY: &str = "___EmptyParameterString___";

/// How far a backup or restore has got.
#[derive(Debug, Default, Clone)]
pub struct Progress {
    /// The device's estimate of the whole operation, 0-100.
    pub percent: Option<f64>,
    /// Bytes received (backup) or sent (restore) so far.
    pub bytes: u64,
    /// Files received or sent so far.
    pub files: u64,
}

/// What a restore puts back and how.
#[derive(Debug, Clone)]
pub struct RestoreOptions {
    /// Restart the device when done (iTunes always does).
    pub reboot: bool,
    /// Restore the system's own data too: contacts, calendars, messages,
    /// photos, settings. Without it only App Store apps' data is restored
    /// (nothing at all on a device without apps; seen on iOS 4.2.1).
    pub system_files: bool,
    /// Keep the device's settings (Wi-Fi, ...) instead of the backup's.
    pub preserve_settings: bool,
    /// Remove items on the device that the backup doesn't have.
    pub remove_not_restored: bool,
    /// The backup password, for encrypted backups.
    pub password: Option<String>,
}

impl Default for RestoreOptions {
    fn default() -> Self {
        RestoreOptions {
            reboot: true,
            system_files: true,
            preserve_settings: true,
            remove_not_restored: false,
            password: None,
        }
    }
}

/// A connection to the backup service, past both version handshakes.
pub struct Session {
    stream: Box<dyn Stream>,
    pub protocol_version: f64,
}

impl Session {
    pub fn open(device: &Device) -> Result<Session> {
        let mut stream = device.start_service(SERVICE)?;
        // DeviceLink: the device says its version, we accept it.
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
        // iOS 4 says 100, later ones 300; past this exchange they talk the
        // same protocol.
        if major < 100 {
            return Err(Error::Refused(format!(
                "the device's backup service is too old (DeviceLink {major})"
            )));
        }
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
        // mobilebackup2's own version exchange.
        let mut hello = Dictionary::new();
        hello.insert("MessageName".into(), "Hello".into());
        hello.insert(
            "SupportedProtocolVersions".into(),
            Value::Array(vec![2.0.into(), 2.1.into()]),
        );
        let mut session = Session {
            stream,
            protocol_version: 0.0,
        };
        session.send_process_message(hello)?;
        let reply = session.receive_process_message()?;
        if let Some(code) = error_code(&reply).filter(|&c| c != 0) {
            return Err(Error::Refused(format!(
                "the backup service refused the protocol version (error {code})"
            )));
        }
        session.protocol_version = reply
            .get("ProtocolVersion")
            .and_then(Value::as_real)
            .unwrap_or(0.0);
        Ok(session)
    }

    /// Backs `udid` up into `base/<udid>`. Unless `full`, a backup already
    /// there is brought up to date (only changed files are sent).
    pub fn backup(
        mut self,
        udid: &str,
        base: &Path,
        full: bool,
        progress: impl FnMut(&Progress),
    ) -> Result<Progress> {
        let dir = base.join(udid);
        fs::create_dir_all(&dir)?;
        let mut options = Dictionary::new();
        if full || !dir.join("Status.plist").exists() {
            options.insert("ForceFullBackup".into(), true.into());
        }
        self.send_request("Backup", udid, udid, options)?;
        self.run(base, progress)
    }

    /// Restores the backup in `base/<source>` onto the device `udid`.
    pub fn restore(
        mut self,
        udid: &str,
        source: &str,
        base: &Path,
        options: &RestoreOptions,
        progress: impl FnMut(&Progress),
    ) -> Result<Progress> {
        let mut opts = Dictionary::new();
        opts.insert("RestoreShouldReboot".into(), options.reboot.into());
        opts.insert("RestoreDontCopyBackup".into(), true.into());
        opts.insert(
            "RestorePreserveSettings".into(),
            options.preserve_settings.into(),
        );
        opts.insert("RestoreSystemFiles".into(), options.system_files.into());
        opts.insert(
            "RemoveItemsNotRestored".into(),
            options.remove_not_restored.into(),
        );
        if let Some(p) = &options.password {
            opts.insert("Password".into(), p.as_str().into());
        }
        self.send_request("Restore", udid, source, opts)?;
        self.run(base, progress)
    }

    fn send_request(
        &mut self,
        request: &str,
        target: &str,
        source: &str,
        options: Dictionary,
    ) -> Result<()> {
        let mut msg = Dictionary::new();
        msg.insert("MessageName".into(), request.into());
        msg.insert("TargetIdentifier".into(), target.into());
        msg.insert("SourceIdentifier".into(), source.into());
        msg.insert("Options".into(), Value::Dictionary(options));
        self.send_process_message(msg)
    }

    fn send_process_message(&mut self, msg: Dictionary) -> Result<()> {
        write_array(
            &mut self.stream,
            vec!["DLMessageProcessMessage".into(), Value::Dictionary(msg)],
        )
    }

    fn receive_process_message(&mut self) -> Result<Dictionary> {
        let msg = read_array(&mut self.stream)?;
        match (name(&msg), msg.get(1)) {
            (Some("DLMessageProcessMessage"), Some(Value::Dictionary(d))) => Ok(d.clone()),
            _ => Err(Error::protocol(format!(
                "expected a process message: {msg:?}"
            ))),
        }
    }

    fn status(&mut self, code: i64, text: Option<&str>, value: Option<Value>) -> Result<()> {
        write_array(
            &mut self.stream,
            vec![
                "DLMessageStatusResponse".into(),
                Value::Integer(code.into()),
                text.unwrap_or(EMPTY).into(),
                value.unwrap_or_else(|| EMPTY.into()),
            ],
        )
    }

    /// Answers the device's requests until it says it's done.
    fn run(mut self, base: &Path, mut progress: impl FnMut(&Progress)) -> Result<Progress> {
        let mut state = Progress::default();
        let result = loop {
            let msg = read_array(&mut self.stream)?;
            let Some(kind) = name(&msg).map(str::to_owned) else {
                return Err(Error::protocol(format!("unexpected message {msg:?}")));
            };
            if let Some(p) = overall_progress(&kind, &msg) {
                state.percent = Some(p);
            }
            if std::env::var_os("BT_BACKUP_DEBUG").is_some() {
                let mut text = format!("{msg:?}");
                if let Some((end, _)) = text.char_indices().nth(1500) {
                    text.truncate(end);
                }
                eprintln!("device: {text}");
            }
            match kind.as_str() {
                "DLMessageDownloadFiles" => {
                    let paths = strings(msg.get(1));
                    self.send_files(base, &paths, &mut state, &mut progress)?;
                }
                "DLMessageUploadFiles" => {
                    self.receive_files(base, &mut state, &mut progress)?;
                }
                "DLMessageGetFreeDiskSpace" => {
                    let free = free_space(base).unwrap_or(0);
                    self.status(0, None, Some(Value::Integer(free.into())))?;
                }
                "DLMessagePurgeDiskSpace" => {
                    self.status(
                        -1,
                        Some("Operation not supported"),
                        Some(Value::Dictionary(Dictionary::new())),
                    )?;
                }
                "DLContentsOfDirectory" => {
                    let listing = msg
                        .get(1)
                        .and_then(Value::as_string)
                        .map(|p| list_dir(base, p))
                        .unwrap_or_default();
                    self.status(0, None, Some(Value::Dictionary(listing)))?;
                }
                "DLMessageCreateDirectory" => {
                    let r = msg
                        .get(1)
                        .and_then(Value::as_string)
                        .ok_or_else(|| io::Error::other("no path"))
                        .and_then(|p| fs::create_dir_all(local(base, p)?));
                    self.io_status(r)?;
                }
                "DLMessageMoveFiles" | "DLMessageMoveItems" => {
                    let r = match msg.get(1) {
                        Some(Value::Dictionary(moves)) => {
                            moves.iter().try_for_each(|(from, to)| {
                                let to =
                                    to.as_string().ok_or_else(|| io::Error::other("bad move"))?;
                                let (from, to) = (local(base, from)?, local(base, to)?);
                                remove_any(&to)?;
                                if let Some(parent) = to.parent() {
                                    fs::create_dir_all(parent)?;
                                }
                                fs::rename(from, to)
                            })
                        }
                        _ => Ok(()),
                    };
                    self.io_status(r)?;
                }
                "DLMessageRemoveFiles" | "DLMessageRemoveItems" => {
                    let r = strings(msg.get(1))
                        .iter()
                        .try_for_each(|p| remove_any(&local(base, p)?));
                    self.io_status(r)?;
                }
                "DLMessageCopyItem" => {
                    let from = msg.get(1).and_then(Value::as_string);
                    let to = msg.get(2).and_then(Value::as_string);
                    let r = match (from, to) {
                        (Some(from), Some(to)) => (|| {
                            let (from, to) = (local(base, from)?, local(base, to)?);
                            remove_any(&to)?;
                            copy_any(&from, &to)
                        })(),
                        _ => Err(io::Error::other("bad copy request")),
                    };
                    self.io_status(r)?;
                }
                "DLMessageDisconnect" => break Ok(()),
                "DLMessageProcessMessage" => {
                    let reply = match msg.get(1) {
                        Some(Value::Dictionary(d)) => d.clone(),
                        _ => Dictionary::new(),
                    };
                    break match error_code(&reply) {
                        None | Some(0) => Ok(()),
                        Some(code) => Err(Error::Refused(describe_error(code, &reply))),
                    };
                }
                other => {
                    // Unknown requests get an error so the device doesn't
                    // wait forever.
                    self.status(
                        -1,
                        Some(&format!("{other} is not supported")),
                        Some(Value::Dictionary(Dictionary::new())),
                    )?;
                }
            }
            progress(&state);
        };
        let _ = write_array(
            &mut self.stream,
            vec!["DLMessageDisconnect".into(), EMPTY.into()],
        );
        result.map(|()| state)
    }

    fn io_status(&mut self, result: io::Result<()>) -> Result<()> {
        match result {
            Ok(()) => self.status(0, None, Some(Value::Dictionary(Dictionary::new()))),
            Err(e) => self.status(
                device_error(&e),
                Some(&e.to_string()),
                Some(Value::Dictionary(Dictionary::new())),
            ),
        }
    }

    /// Sends files the device asks for (from an earlier backup, or the
    /// backup being restored). Missing files are reported per file.
    fn send_files(
        &mut self,
        base: &Path,
        paths: &[String],
        state: &mut Progress,
        progress: &mut impl FnMut(&Progress),
    ) -> Result<()> {
        let mut errors = Dictionary::new();
        for path in paths {
            let s = &mut self.stream;
            s.write_all(&(path.len() as u32).to_be_bytes())?;
            s.write_all(path.as_bytes())?;
            match send_file(s, base, path, state) {
                Ok(()) => {
                    s.write_all(&1u32.to_be_bytes())?;
                    s.write_all(&[CODE_SUCCESS])?;
                    state.files += 1;
                }
                Err(SendError::Local(e)) => {
                    let text = e.to_string();
                    s.write_all(&(text.len() as u32 + 1).to_be_bytes())?;
                    s.write_all(&[CODE_ERROR_LOCAL])?;
                    s.write_all(text.as_bytes())?;
                    let mut entry = Dictionary::new();
                    entry.insert("DLFileErrorString".into(), text.into());
                    entry.insert(
                        "DLFileErrorCode".into(),
                        Value::Integer(device_error(&e).into()),
                    );
                    errors.insert(path.clone(), Value::Dictionary(entry));
                }
                Err(SendError::Link(e)) => return Err(e.into()),
            }
            progress(state);
        }
        self.stream.write_all(&0u32.to_be_bytes())?;
        if errors.is_empty() {
            self.status(0, None, Some(Value::Dictionary(Dictionary::new())))
        } else {
            self.status(-13, Some("Multi status"), Some(Value::Dictionary(errors)))
        }
    }

    /// Stores the files the device sends, until it sends an empty name.
    fn receive_files(
        &mut self,
        base: &Path,
        state: &mut Progress,
        progress: &mut impl FnMut(&Progress),
    ) -> Result<()> {
        let s = &mut self.stream;
        let mut buf = vec![0u8; 1 << 16];
        // The device's own path, then where it goes in the backup.
        while let Some(_device_path) = read_name(s)? {
            let Some(path) = read_name(s)? else {
                break;
            };
            let target = local(base, &path)?;
            let (mut len, mut code) = read_block_header(s)?;
            if len == 0 {
                break;
            }
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            remove_any(&target)?;
            let mut file = io::BufWriter::new(fs::File::create(&target)?);
            let mut last = code;
            while code == CODE_FILE_DATA {
                let mut left = len as usize - 1;
                while left > 0 {
                    let n = left.min(buf.len());
                    s.read_exact(&mut buf[..n])?;
                    file.write_all(&buf[..n])?;
                    left -= n;
                    state.bytes += n as u64;
                }
                last = code;
                (len, code) = read_block_header(s)?;
                if len == 0 {
                    break;
                }
            }
            file.flush()?;
            drop(file);
            if len == 0 {
                break;
            }
            match code {
                CODE_SUCCESS => state.files += 1,
                CODE_ERROR_REMOTE => {
                    let mut msg = vec![0; len as usize - 1];
                    s.read_exact(&mut msg)?;
                    // After file data, a "remote error" just ends the file.
                    if last == CODE_FILE_DATA {
                        state.files += 1;
                    } else {
                        let _ = fs::remove_file(&target);
                        if std::env::var_os("BT_BACKUP_DEBUG").is_some() {
                            eprintln!(
                                "device couldn't send {path}: {}",
                                String::from_utf8_lossy(&msg)
                            );
                        }
                    }
                }
                other => {
                    // Skip whatever came with an unknown code.
                    let mut rest = vec![0; len as usize - 1];
                    s.read_exact(&mut rest)?;
                    if std::env::var_os("BT_BACKUP_DEBUG").is_some() {
                        eprintln!("unknown block code {other:#x} for {path}");
                    }
                }
            }
            progress(state);
        }
        // iOS 4 sends nothing more until it's told they arrived.
        self.status(0, None, Some(Value::Dictionary(Dictionary::new())))
    }
}

enum SendError {
    /// The file couldn't be read here: reported to the device.
    Local(io::Error),
    /// The connection failed.
    Link(io::Error),
}

fn send_file(
    s: &mut Box<dyn Stream>,
    base: &Path,
    path: &str,
    state: &mut Progress,
) -> Result<(), SendError> {
    let local = local(base, path).map_err(SendError::Local)?;
    let mut file = fs::File::open(&local).map_err(SendError::Local)?;
    let mut buf = vec![0u8; 1 << 15];
    loop {
        let n = file.read(&mut buf).map_err(SendError::Local)?;
        if n == 0 {
            return Ok(());
        }
        let mut block = Vec::with_capacity(n + 5);
        block.extend_from_slice(&(n as u32 + 1).to_be_bytes());
        block.push(CODE_FILE_DATA);
        block.extend_from_slice(&buf[..n]);
        s.write_all(&block).map_err(SendError::Link)?;
        state.bytes += n as u64;
    }
}

fn read_name(s: &mut impl Read) -> Result<Option<String>> {
    let mut len = [0; 4];
    s.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len) as usize;
    if len == 0 {
        return Ok(None);
    }
    if len > 4096 {
        return Err(Error::protocol(format!("file name of {len} bytes")));
    }
    let mut name = vec![0; len];
    s.read_exact(&mut name)?;
    Ok(Some(String::from_utf8_lossy(&name).into_owned()))
}

/// A block's length (counting the code byte) and code. Length 0 ends the
/// transfer and has no code.
fn read_block_header(s: &mut impl Read) -> Result<(u32, u8)> {
    let mut len = [0; 4];
    s.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len);
    if len == 0 {
        return Ok((0, 0));
    }
    let mut code = [0; 1];
    s.read_exact(&mut code)?;
    Ok((len, code[0]))
}

/// A device-given path inside the backup folder. Absolute paths and ".."
/// are refused, so the device can't reach outside it.
fn local(base: &Path, path: &str) -> io::Result<PathBuf> {
    let rel = Path::new(path);
    if rel
        .components()
        .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("path outside the backup: {path}"),
        ));
    }
    Ok(base.join(rel))
}

fn remove_any(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn copy_any(from: &Path, to: &Path) -> io::Result<()> {
    if fs::metadata(from)?.is_dir() {
        fs::create_dir_all(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            copy_any(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(from, to).map(|_| ())
    }
}

fn list_dir(base: &Path, path: &str) -> Dictionary {
    let mut out = Dictionary::new();
    let Ok(dir) = local(base, path) else {
        return out;
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        let kind = if meta.is_dir() {
            "DLFileTypeDirectory"
        } else if meta.is_file() {
            "DLFileTypeRegular"
        } else {
            "DLFileTypeUnknown"
        };
        let mut info = Dictionary::new();
        info.insert("DLFileType".into(), kind.into());
        info.insert("DLFileSize".into(), Value::Integer(meta.len().into()));
        if let Ok(modified) = meta.modified() {
            info.insert(
                "DLFileModificationDate".into(),
                Value::Date(modified.into()),
            );
        }
        out.insert(
            entry.file_name().to_string_lossy().into_owned(),
            Value::Dictionary(info),
        );
    }
    out
}

/// Bytes free on the disk holding `path`.
pub fn free_space(path: &Path) -> io::Result<u64> {
    use std::os::unix::ffi::OsStrExt;
    let mut probe = path.to_path_buf();
    while !probe.exists() {
        if !probe.pop() {
            break;
        }
    }
    let c = std::ffi::CString::new(probe.as_os_str().as_bytes()).map_err(io::Error::other)?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: c is a valid NUL-terminated path and st a valid out pointer.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(st.f_bavail as u64 * st.f_frsize as u64)
}

/// The DeviceLink error code for a local file error.
fn device_error(e: &io::Error) -> i64 {
    match e.raw_os_error() {
        Some(libc::ENOENT) => -6,
        Some(libc::EEXIST) => -7,
        Some(libc::ENOTDIR) => -8,
        Some(libc::EISDIR) => -9,
        Some(libc::ELOOP) => -10,
        Some(libc::EIO) => -11,
        Some(libc::ENOSPC) => -15,
        _ => match e.kind() {
            io::ErrorKind::NotFound => -6,
            _ => -1,
        },
    }
}

fn describe_error(code: i64, reply: &Dictionary) -> String {
    let text = reply
        .get("ErrorDescription")
        .and_then(Value::as_string)
        .unwrap_or("");
    let hint = match code {
        // Seen when the device is locked with a passcode on newer firmware,
        // or when another backup is running.
        208 => " (unlock the device and try again)",
        211 => " (Find My iPhone is on; turn it off to restore)",
        105 => " (not enough space on this computer)",
        _ => "",
    };
    if text.is_empty() {
        format!("the device stopped with error {code}{hint}")
    } else {
        format!("the device stopped with error {code}: {text}{hint}")
    }
}

fn error_code(reply: &Dictionary) -> Option<i64> {
    reply.get("ErrorCode").and_then(|v| {
        v.as_signed_integer()
            .or_else(|| v.as_unsigned_integer().map(|u| u as i64))
    })
}

fn overall_progress(kind: &str, msg: &[Value]) -> Option<f64> {
    let index = match kind {
        "DLMessageUploadFiles" => 2,
        "DLMessageDownloadFiles"
        | "DLMessageMoveFiles"
        | "DLMessageMoveItems"
        | "DLMessageRemoveFiles"
        | "DLMessageRemoveItems" => 3,
        _ => return None,
    };
    msg.get(index)
        .and_then(|v| {
            v.as_real()
                .or_else(|| v.as_signed_integer().map(|i| i as f64))
        })
        .filter(|p| *p > 0.0)
}

fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_string)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn name(msg: &[Value]) -> Option<&str> {
    msg.first().and_then(Value::as_string)
}

pub(crate) fn write_array(w: &mut impl Write, items: Vec<Value>) -> Result<()> {
    let mut body = Vec::new();
    plist::to_writer_binary(&mut body, &Value::Array(items))?;
    let mut msg = Vec::with_capacity(body.len() + 4);
    msg.extend_from_slice(&(body.len() as u32).to_be_bytes());
    msg.extend_from_slice(&body);
    w.write_all(&msg)?;
    Ok(())
}

pub(crate) fn read_array(r: &mut impl Read) -> Result<Vec<Value>> {
    let mut len = [0; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len) as usize;
    if len > 1 << 26 {
        return Err(Error::protocol(format!("bad message length {len}")));
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body)?;
    match plist::from_bytes::<Value>(&body)? {
        Value::Array(a) => Ok(a),
        other => Err(Error::protocol(format!("expected an array: {other:?}"))),
    }
}

/// Whether the device encrypts its backups (set on the device by iTunes;
/// restoring one needs its password).
pub fn will_encrypt(lockdown: &mut Lockdown) -> Result<bool> {
    Ok(lockdown
        .get_domain_value(Some("com.apple.mobile.backup"), Some("WillEncrypt"))?
        .and_then(|v| v.as_boolean())
        .unwrap_or(false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_paths_inside_the_backup() {
        let base = Path::new("/b");
        assert_eq!(
            local(base, "udid/Manifest.db").unwrap(),
            base.join("udid/Manifest.db")
        );
        assert!(local(base, "../etc/passwd").is_err());
        assert!(local(base, "udid/../../x").is_err());
        assert!(local(base, "/etc/passwd").is_err());
    }

    #[test]
    fn reads_uploaded_files() {
        // Two files: one in two data blocks, one empty; then the end.
        let mut wire = Vec::new();
        let name = |w: &mut Vec<u8>, s: &str| {
            w.extend_from_slice(&(s.len() as u32).to_be_bytes());
            w.extend_from_slice(s.as_bytes());
        };
        let block = |w: &mut Vec<u8>, code: u8, data: &[u8]| {
            w.extend_from_slice(&(data.len() as u32 + 1).to_be_bytes());
            w.push(code);
            w.extend_from_slice(data);
        };
        name(&mut wire, "/var/mobile/a");
        name(&mut wire, "U/ab/abcd");
        block(&mut wire, CODE_FILE_DATA, b"hello ");
        block(&mut wire, CODE_FILE_DATA, b"world");
        block(&mut wire, CODE_SUCCESS, b"");
        name(&mut wire, "/var/mobile/b");
        name(&mut wire, "U/Status.plist");
        block(&mut wire, CODE_SUCCESS, b"");
        wire.extend_from_slice(&0u32.to_be_bytes());

        let dir = std::env::temp_dir().join(format!("bt-backup-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut session = Session {
            stream: Box::new(Duplex(io::Cursor::new(wire), Vec::new())),
            protocol_version: 2.1,
        };
        let mut state = Progress::default();
        session
            .receive_files(&dir, &mut state, &mut |_| {})
            .unwrap();
        assert_eq!(fs::read(dir.join("U/ab/abcd")).unwrap(), b"hello world");
        assert_eq!(fs::read(dir.join("U/Status.plist")).unwrap(), b"");
        assert_eq!((state.files, state.bytes), (2, 11));
        fs::remove_dir_all(&dir).unwrap();
    }

    struct Duplex(io::Cursor<Vec<u8>>, Vec<u8>);
    impl Read for Duplex {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.0.read(buf)
        }
    }
    impl Write for Duplex {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.1.write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
}
