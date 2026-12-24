//! The home screen layout, through SpringBoard's lockdown service
//! (`com.apple.springboardservices`), as iTunes reads and arranges it.
//!
//! The layout is a list of pages, the dock first. Each item is an app
//! (`displayIdentifier`, `bundleIdentifier`, `displayName`...) or a folder
//! (`listType` "folder", `displayName`, `iconLists`: its pages).

use crate::{lockdown, Device, Error, Result};
use plist::{Dictionary, Value};
use std::io::{Read, Write};

pub const SERVICE: &str = "com.apple.springboardservices";

fn send(w: &mut impl Write, msg: &Dictionary) -> Result<()> {
    lockdown::write_message(w, msg)
}

fn receive(r: &mut impl Read) -> Result<Value> {
    let mut len = [0; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len) as usize;
    if len > 1 << 26 {
        return Err(Error::protocol(format!("bad message length {len}")));
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body)?;
    Ok(plist::from_bytes(&body)?)
}

/// The layout: pages of items, the dock first.
pub fn icon_state(device: &Device) -> Result<Vec<Value>> {
    let mut s = device.start_service(SERVICE)?;
    let mut req = Dictionary::new();
    req.insert("command".into(), "getIconState".into());
    req.insert("formatVersion".into(), "2".into());
    send(&mut s, &req)?;
    match receive(&mut s)? {
        Value::Array(pages) => Ok(pages),
        other => Err(Error::protocol(format!("unexpected icon state: {other:?}"))),
    }
}

/// The icons of apps, as PNG files, by bundle ID; those it has none for
/// are left out.
pub fn icons(device: &Device, apps: &[String]) -> Result<Vec<(String, Vec<u8>)>> {
    let mut s = device.start_service(SERVICE)?;
    let mut found = Vec::new();
    for id in apps {
        let mut req = Dictionary::new();
        req.insert("command".into(), "getIconPNGData".into());
        req.insert("bundleId".into(), id.as_str().into());
        send(&mut s, &req)?;
        let reply = receive(&mut s)?;
        if let Some(png) = reply.as_dictionary().and_then(|d| d.get("pngData")?.as_data()) {
            found.push((id.clone(), png.to_vec()));
        }
    }
    Ok(found)
}

/// Arranges the home screen as `pages` (the dock first). SpringBoard
/// leaves out apps it doesn't have and puts its apps the layout doesn't
/// mention at the end.
pub fn set_icon_state(device: &Device, pages: &[Value]) -> Result<()> {
    let mut s = device.start_service(SERVICE)?;
    let mut req = Dictionary::new();
    req.insert("command".into(), "setIconState".into());
    req.insert("iconState".into(), Value::Array(pages.to_vec()));
    send(&mut s, &req)?;
    // No reply; SpringBoard acts once the request is read. Wait for it to
    // close the connection, so the change is in before returning.
    let mut buf = [0u8; 64];
    let _ = s.read(&mut buf);
    Ok(())
}

/// The bundle IDs in a layout, folders included, in order.
pub fn apps_in(pages: &[Value]) -> Vec<String> {
    fn walk(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Array(a) => a.iter().for_each(|v| walk(v, out)),
            Value::Dictionary(d) => {
                if let Some(lists) = d.get("iconLists") {
                    walk(lists, out);
                } else if let Some(id) = d
                    .get("bundleIdentifier")
                    .or_else(|| d.get("displayIdentifier"))
                    .and_then(Value::as_string)
                {
                    out.push(id.to_owned());
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    pages.iter().for_each(|p| walk(p, &mut out));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str) -> Value {
        let mut d = Dictionary::new();
        d.insert("displayIdentifier".into(), id.into());
        d.insert("bundleIdentifier".into(), id.into());
        Value::Dictionary(d)
    }

    #[test]
    fn lists_apps_in_folders_too() {
        let mut folder = Dictionary::new();
        folder.insert("listType".into(), "folder".into());
        folder.insert("displayName".into(), "Games".into());
        folder.insert(
            "iconLists".into(),
            Value::Array(vec![Value::Array(vec![app("c"), app("d")])]),
        );
        let pages = vec![
            Value::Array(vec![app("a")]),
            Value::Array(vec![app("b"), Value::Dictionary(folder)]),
        ];
        assert_eq!(apps_in(&pages), ["a", "b", "c", "d"]);
    }
}
