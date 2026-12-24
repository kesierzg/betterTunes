//! Commands on a jailbroken device through its SSH server (OpenSSH, port
//! 22), for what afc2 can't do: installing packages with dpkg, restarting
//! a daemon, respringing. Needs no network: a local port is forwarded to
//! the device's port 22 over USB, the way `iproxy` does, and this
//! computer's own `ssh` connects to it.
//!
//! ssh asks for the root password in the terminal (on a jailbreak it's
//! `alpine` unless it was changed). With `BT_SSH_PASSWORD` set it is
//! answered from there instead: bt runs itself as ssh's askpass program.
//! Under a front end without a terminal, the password is asked through the
//! host, once per device.
//! Each call is one ssh session, so the password is asked once per call;
//! files go along in the same session as a tar archive on ssh's input.

use bettertunes_core::dpkg;
use bettertunes_device::Device;
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

/// Set in the environment of the ssh bt starts, so that when ssh runs bt
/// as its askpass program, bt answers with the password and does nothing
/// else.
pub const ASKPASS_FLAG: &str = "BT_ASKPASS";
pub const PASSWORD_VAR: &str = "BT_SSH_PASSWORD";

/// Answers ssh's password question, when bt was started as its askpass
/// program. Returns whether it was.
pub fn askpass() -> bool {
    if std::env::var_os(ASKPASS_FLAG).is_none() {
        return false;
    }
    crate::say!("{}", std::env::var(PASSWORD_VAR).unwrap_or_default());
    true
}

/// Whether the device answers on its SSH port.
pub fn available(device: &Device) -> bool {
    let Ok(mut s) = device.connect(22) else {
        return false;
    };
    let mut buf = [0u8; 4];
    matches!(s.read(&mut buf), Ok(4) if &buf == b"SSH-")
}

/// The device with this UDID once it's connected and answers on SSH,
/// waiting up to `seconds` (through restarts).
pub fn wait(udid: &str, seconds: u64) -> Option<Device> {
    let start = std::time::Instant::now();
    while start.elapsed() < Duration::from_secs(seconds) {
        std::thread::sleep(Duration::from_secs(10));
        if let Some(d) = crate::device::pick_quietly(udid) {
            if available(&d) {
                return Some(d);
            }
        }
    }
    None
}

/// Runs `script` with `sh` as root on the device, with `input` on its
/// standard input, or this terminal's when `None` (an empty script then
/// opens a shell). The script's output goes to this terminal. Returns its
/// exit status.
pub fn run(device: &Device, script: &str, input: Option<Vec<u8>>) -> Result<i32, String> {
    session::<()>(device, script, input, None).map(|(code, _)| code)
}

/// Runs `script` like [`run`], with nothing on its input, and returns what
/// it printed (its errors still go to this terminal) with its exit status.
pub fn output(device: &Device, script: &str) -> Result<(i32, Vec<u8>), String> {
    output_with(device, script, Vec::new())
}

/// Runs `script` like [`output`], with `input` on its standard input.
pub fn output_with(device: &Device, script: &str, input: Vec<u8>) -> Result<(i32, Vec<u8>), String> {
    stream(device, script, input, |out| {
        let mut buf = Vec::new();
        let _ = out.read_to_end(&mut buf);
        buf
    })
}

/// Runs `script` like [`output_with`], handing what it prints to `read`
/// as it comes (on another thread), for output too big to hold: whole
/// apps. Returns the exit status and what `read` returned.
pub fn stream<R: Send + 'static>(
    device: &Device,
    script: &str,
    input: Vec<u8>,
    read: impl FnOnce(&mut dyn Read) -> R + Send + 'static,
) -> Result<(i32, R), String> {
    let (code, got) = session(device, script, Some(input), Some(Box::new(read)))?;
    got.map(|r| (code, r)).ok_or_else(|| "lost the device's output".into())
}

/// Passwords the host was asked for, by UDID, kept until bt ends or the
/// device refuses one.
static PASSWORDS: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

/// The password to answer ssh with: from the environment, or asked through
/// the host where ssh has no terminal to ask in. `None` leaves it to ssh.
fn password(device: &Device) -> Result<Option<String>, String> {
    if let Ok(p) = std::env::var(PASSWORD_VAR) {
        return Ok(Some(p));
    }
    let host = crate::host::get();
    if host.has_terminal() || !host.interactive() {
        return Ok(None);
    }
    let mut known = PASSWORDS.lock().unwrap();
    if let Some(p) = known.get(&device.udid) {
        return Ok(Some(p.clone()));
    }
    let asked = host
        .password("Root password of the device (alpine unless it was changed)")
        .map_err(|e| e.to_string())?
        .ok_or("the device's root password is needed")?;
    known.insert(device.udid.clone(), asked.clone());
    Ok(Some(asked))
}

type Reader<R> = Box<dyn FnOnce(&mut dyn Read) -> R + Send>;

fn session<R: Send + 'static>(
    device: &Device,
    script: &str,
    input: Option<Vec<u8>>,
    reader: Option<Reader<R>>,
) -> Result<(i32, Option<R>), String> {
    if input.is_none() && script.is_empty() && !crate::host::get().has_terminal() {
        return Err("a shell needs a terminal: run `bt jailbreak ssh` in one".into());
    }
    let password = password(device)?;
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("local port: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;

    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let mut cmd = Command::new("ssh");
    cmd.args(["-p", &port.to_string()])
        .args(["-o", "StrictHostKeyChecking=no"])
        .args(["-o", &format!("UserKnownHostsFile={null}")])
        .args(["-o", "LogLevel=ERROR"])
        .args(["-o", "ConnectTimeout=30"])
        // Jailbreak OpenSSH has only an RSA host key, which new clients
        // no longer accept unless asked.
        .args(["-o", "HostKeyAlgorithms=+ssh-rsa"]);
    if let Some(password) = &password {
        let me = std::env::current_exe().map_err(|e| e.to_string())?;
        // One try: the same password again won't do better.
        cmd.args(["-o", "NumberOfPasswordPrompts=1"])
            .args(["-o", "PreferredAuthentications=keyboard-interactive,password"])
            .env("SSH_ASKPASS", me)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env("DISPLAY", ":0")
            .env(PASSWORD_VAR, password)
            .env(ASKPASS_FLAG, "1");
    }
    if input.is_none() && script.is_empty() {
        // A shell at this terminal.
        cmd.arg("-t");
    }
    cmd.arg("root@127.0.0.1");
    if !script.is_empty() {
        cmd.arg(script);
    }
    if input.is_some() {
        cmd.stdin(Stdio::piped());
    }
    if reader.is_some() {
        cmd.stdout(Stdio::piped());
    }
    let mut child = cmd.spawn().map_err(|e| format!("can't run ssh: {e}"))?;
    let reader = match (child.stdout.take(), reader) {
        (Some(mut out), Some(read)) => Some(std::thread::spawn(move || read(&mut out))),
        _ => None,
    };
    let mut stdin = child.stdin.take();
    let feeder = std::thread::spawn(move || {
        if let (Some(s), Some(input)) = (stdin.as_mut(), input) {
            let _ = s.write_all(&input);
        }
        drop(stdin);
    });

    // ssh makes one connection: forward it to the device's port 22.
    let tcp = loop {
        match listener.accept() {
            Ok((tcp, _)) => break tcp,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                    let _ = feeder.join();
                    return Err(format!("ssh ended before connecting ({status})"));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(e.to_string()),
        }
    };
    tcp.set_nonblocking(false).map_err(|e| e.to_string())?;
    let (mut from_device, mut to_device) = match device.connect_split(22) {
        Ok(halves) => halves,
        Err(e) => {
            let _ = child.kill();
            return Err(format!("the device's SSH port: {e}"));
        }
    };
    let (mut from_ssh, mut to_ssh) = (tcp.try_clone().map_err(|e| e.to_string())?, tcp);
    let up = std::thread::spawn(move || {
        let _ = io::copy(&mut from_ssh, &mut to_device);
    });
    let down = std::thread::spawn(move || {
        let _ = io::copy(&mut from_device, &mut to_ssh);
        let _ = to_ssh.shutdown(Shutdown::Both);
    });
    let status = child.wait().map_err(|e| e.to_string())?;
    let printed = reader.and_then(|r| r.join().ok());
    let _ = feeder.join();
    let _ = down.join();
    // The upload half ends when ssh's socket closes, which it has.
    let _ = up.join();
    match status.code() {
        Some(255) => {
            // Asked again next time.
            PASSWORDS.lock().unwrap().remove(&device.udid);
            Err("ssh couldn't log in to the device (wrong password, or SSH refused)".into())
        }
        Some(code) => Ok((code, printed)),
        None => Err("ssh was stopped".into()),
    }
}

/// Quotes a string for `sh`.
pub fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// A tar archive of files, under the given names.
pub fn tar(files: &[(String, &Path)]) -> Result<Vec<u8>, String> {
    let mut tar = dpkg::Tar::new(Vec::new());
    for (name, path) in files {
        let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        tar.append(name, dpkg::TarKind::File(&data), 0o644, (0, 0), 0)
            .map_err(|e| e.to_string())?;
    }
    tar.finish().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_for_sh() {
        assert_eq!(quote("it's"), r"'it'\''s'");
    }
}
