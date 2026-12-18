//! iPhone OS 1-2: copies crash reports through com.apple.crashreportcopy
//! (DeviceLink) into OUT. Read-only.
//! `cargo run --example crashlogs1 -p bettertunes-device -- UDID-start OUT`
use plist::Value;
use std::io::{Read, Write};

fn read(s: &mut impl Read) -> Option<Value> {
    let mut len = [0; 4];
    s.read_exact(&mut len).ok()?;
    let mut body = vec![0; u32::from_be_bytes(len) as usize];
    s.read_exact(&mut body).ok()?;
    plist::from_bytes(&body).ok()
}

fn write(s: &mut impl Write, v: Value) {
    let mut body = Vec::new();
    plist::to_writer_binary(&mut body, &v).unwrap();
    s.write_all(&(body.len() as u32).to_be_bytes()).unwrap();
    s.write_all(&body).unwrap();
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let out = std::path::PathBuf::from(&args[1]);
    std::fs::create_dir_all(&out).unwrap();
    let d = bettertunes_device::find_devices(|e| eprintln!("{e}"))
        .into_iter()
        .find(|d| d.udid.starts_with(&args[0]))
        .expect("device");
    let mut s = d.start_service("com.apple.crashreportcopy").expect("service");
    let hello = read(&mut s).unwrap();
    println!("< {hello:?}");
    let major = hello.as_array().unwrap()[1].as_unsigned_integer().unwrap();
    write(&mut s, Value::Array(vec!["DLMessageVersionExchange".into(), "DLVersionsOk".into(), Value::Integer(major.into())]));
    let mut req = plist::Dictionary::new();
    req.insert("CrashReportRequest".into(), "SendNewCrashLogs".into());
    req.insert("FileDestPath".into(), "/".into());
    req.insert("VersionNumber".into(), Value::Integer(101.into()));
    let mut sent = false;
    while let Some(msg) = read(&mut s) {
        if !sent {
            write(&mut s, Value::Array(vec!["DLMessageProcessMessage".into(), Value::Dictionary(req.clone())]));
            sent = true;
        }
        let a = msg.as_array().cloned().unwrap_or_default();
        match a.first().and_then(Value::as_string) {
            Some("DLSendFile") => {
                let data = a.get(1).and_then(Value::as_data).unwrap_or(&[]);
                let info = a.get(2).and_then(Value::as_dictionary).cloned().unwrap_or_default();
                let dest = info.get("DLFileDest").and_then(Value::as_string).unwrap_or("unnamed");
                let name = dest.rsplit('/').next().unwrap_or("unnamed").to_owned();
                let mut f = std::fs::OpenOptions::new().create(true).append(true).open(out.join(&name)).unwrap();
                f.write_all(data).unwrap();
                println!("< file {name} {} {:?}", data.len(), info.get("DLFileStatusKey"));
            }
            _ => {
                println!("< {msg:?}");
                if a.first().and_then(Value::as_string) == Some("DLMessageDisconnect") { break; }
                if format!("{msg:?}").contains("CrashReportDoneCopying") || format!("{msg:?}").contains("CrashReportError") {
                    write(&mut s, Value::Array(vec!["DLMessageDisconnect".into(), "bye".into()]));
                    break;
                }
                if a.first().and_then(Value::as_string) == Some("DLMessageDeviceReady") { continue; }
            }
        }
    }
}
