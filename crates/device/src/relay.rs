//! A usbmuxd of betterTunes' own, so another computer can sync devices
//! plugged into this one.
//!
//! It listens on a Unix socket and speaks usbmuxd's protocol. It lists the
//! devices this computer's usbmuxd has and, alongside them, the ones only
//! betterTunes can drive (an iPhone OS 1.x device on current macOS, opened
//! over USB directly, see [`crate::usb`]). Requests for the system's devices
//! are passed to the system's usbmuxd; connections to the others go over
//! USB here. Forward the socket over SSH and point `USBMUXD_SOCKET_ADDRESS`
//! at it on the other computer:
//!
//! ```text
//! this Mac:   bt serve-usb /tmp/bt-relay.sock
//! other Mac:  ssh -N -L /tmp/far.sock:/tmp/bt-relay.sock this-mac
//!             USBMUXD_SOCKET_ADDRESS=/tmp/far.sock bt devices
//! ```
//!
//! Pair records for the directly driven devices stay on the computer that
//! syncs; this one only carries bytes.

use crate::usbmux::{decode, encode};
use crate::{usb, Error, Result};
use plist::{Dictionary, Value};
use std::io::Write;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Device IDs of directly driven devices start here, clear of usbmuxd's.
const DIRECT_IDS: u64 = 0x00B7_0000;
const SYSTEM_SOCKET: &str = "/var/run/usbmuxd";

/// A device opened over USB here, by its relay ID.
struct Direct {
    id: u64,
    serial: String,
    product_id: u16,
    mux: usb::Mux,
}

#[derive(Default)]
struct State {
    direct: Vec<Direct>,
    next_id: u64,
}

/// Serves until the process ends; `log` hears what happens.
pub fn serve(socket: &Path, log: impl Fn(String) + Send + Sync + 'static) -> Result<()> {
    let _ = std::fs::remove_file(socket);
    let listener = UnixListener::bind(socket)?;
    let state = Arc::new(Mutex::new(State {
        next_id: DIRECT_IDS,
        ..State::default()
    }));
    let log = Arc::new(log);
    log(format!("listening on {}", socket.display()));
    refresh(&state, &*log);
    for client in listener.incoming() {
        let client = match client {
            Ok(c) => c,
            Err(e) => {
                log(format!("accept: {e}"));
                continue;
            }
        };
        let (state, log) = (state.clone(), log.clone());
        std::thread::spawn(move || {
            if let Err(e) = handle(client, &state, &*log) {
                log(format!("client: {e}"));
            }
        });
    }
    Ok(())
}

/// The system usbmuxd's devices, as it lists them.
fn system_devices() -> Vec<Value> {
    let Ok(mut s) = UnixStream::connect(SYSTEM_SOCKET) else {
        return Vec::new();
    };
    let mut req = Dictionary::new();
    req.insert("MessageType".into(), "ListDevices".into());
    req.insert("ProgName".into(), "bettertunes-relay".into());
    req.insert("kLibUSBMuxVersion".into(), 3u64.into());
    let reply = encode(&req, 1)
        .and_then(|b| s.write_all(&b).map_err(Error::from))
        .and_then(|()| decode(&mut s));
    match reply {
        Ok((_, mut d)) => match d.remove("DeviceList") {
            Some(Value::Array(list)) => list,
            _ => Vec::new(),
        },
        Err(_) => Vec::new(),
    }
}

fn serial_of(entry: &Value) -> Option<String> {
    Some(
        entry
            .as_dictionary()?
            .get("Properties")?
            .as_dictionary()?
            .get("SerialNumber")?
            .as_string()?
            .replace('-', "")
            .to_ascii_lowercase(),
    )
}

/// Whether the system usbmuxd has a device on USB (not only on Wi-Fi).
fn on_usb(entry: &Value) -> bool {
    entry
        .as_dictionary()
        .and_then(|d| d.get("Properties"))
        .and_then(Value::as_dictionary)
        .and_then(|p| p.get("ConnectionType"))
        .and_then(Value::as_string)
        == Some("USB")
}

/// Opens iOS devices on USB that the system usbmuxd doesn't have there
/// (some it knows only on Wi-Fi), and forgets ones that went away.
fn refresh(state: &Mutex<State>, log: &dyn Fn(String)) {
    let system: Vec<String> = system_devices()
        .iter()
        .filter(|e| on_usb(e))
        .filter_map(serial_of)
        .collect();
    let Ok(usb) = usb::list() else {
        return;
    };
    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
    let present: Vec<String> = usb
        .iter()
        .filter_map(|i| i.serial_number().map(|s| s.to_ascii_lowercase()))
        .collect();
    st.direct.retain(|d| {
        let keep = present.contains(&d.serial);
        if !keep {
            log(format!("{} unplugged", d.serial));
        }
        keep
    });
    for info in usb {
        let serial = info
            .serial_number()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if system.contains(&serial) || st.direct.iter().any(|d| d.serial == serial) {
            continue;
        }
        match usb::Mux::open(&info) {
            Ok(mux) => {
                let id = st.next_id;
                st.next_id += 1;
                log(format!("{serial}: opened over USB as device {id}"));
                st.direct.push(Direct {
                    id,
                    serial,
                    product_id: info.product_id(),
                    mux,
                });
            }
            Err(e) => log(format!("{serial}: {e}")),
        }
    }
}

fn reply(client: &mut UnixStream, tag: u32, number: u64) -> Result<()> {
    let mut d = Dictionary::new();
    d.insert("MessageType".into(), "Result".into());
    d.insert("Number".into(), number.into());
    client.write_all(&encode(&d, tag)?)?;
    Ok(())
}

fn handle(mut client: UnixStream, state: &Arc<Mutex<State>>, log: &dyn Fn(String)) -> Result<()> {
    loop {
        let (tag, msg) = match decode(&mut client) {
            Ok(m) => m,
            // The client hung up.
            Err(Error::Io(_)) => return Ok(()),
            Err(e) => return Err(e),
        };
        let kind = msg
            .get("MessageType")
            .and_then(Value::as_string)
            .unwrap_or_default()
            .to_owned();
        match kind.as_str() {
            "ListDevices" => {
                refresh(state, log);
                let mut list = system_devices();
                let st = state.lock().unwrap_or_else(|e| e.into_inner());
                for d in &st.direct {
                    let mut props = Dictionary::new();
                    props.insert("ConnectionType".into(), "USB".into());
                    props.insert("DeviceID".into(), d.id.into());
                    props.insert("SerialNumber".into(), d.serial.clone().into());
                    props.insert("ProductID".into(), u64::from(d.product_id).into());
                    props.insert("LocationID".into(), 0u64.into());
                    let mut entry = Dictionary::new();
                    entry.insert("MessageType".into(), "Attached".into());
                    entry.insert("DeviceID".into(), d.id.into());
                    entry.insert("Properties".into(), Value::Dictionary(props));
                    list.push(Value::Dictionary(entry));
                }
                drop(st);
                let mut d = Dictionary::new();
                d.insert("DeviceList".into(), Value::Array(list));
                client.write_all(&encode(&d, tag)?)?;
            }
            "Connect" => {
                let id = msg
                    .get("DeviceID")
                    .and_then(Value::as_unsigned_integer)
                    .unwrap_or(0);
                if id >= DIRECT_IDS {
                    // The port arrives in network byte order.
                    let port = msg
                        .get("PortNumber")
                        .and_then(Value::as_unsigned_integer)
                        .map_or(0, |p| u16::from_be(p as u16));
                    let conn = {
                        let st = state.lock().unwrap_or_else(|e| e.into_inner());
                        st.direct
                            .iter()
                            .find(|d| d.id == id)
                            .map(|d| d.mux.connect(port))
                    };
                    match conn {
                        Some(Ok(conn)) => {
                            reply(&mut client, tag, 0)?;
                            bridge_direct(client, conn);
                            return Ok(());
                        }
                        Some(Err(e)) => {
                            log(format!("device {id} port {port}: {e}"));
                            reply(&mut client, tag, 3)?;
                        }
                        None => reply(&mut client, tag, 2)?,
                    }
                } else {
                    // The system's device: its usbmuxd answers, then the
                    // connection is passed through as it is.
                    let mut system = UnixStream::connect(SYSTEM_SOCKET)?;
                    system.write_all(&encode(&msg, tag)?)?;
                    let (_, answer) = decode(&mut system)?;
                    let ok = answer.get("Number").and_then(Value::as_unsigned_integer) == Some(0);
                    client.write_all(&encode(&answer, tag)?)?;
                    if ok {
                        bridge_sockets(client, system)?;
                        return Ok(());
                    }
                }
            }
            "ReadPairRecord" | "ReadBUID" => {
                let id = msg.get("PairRecordID").and_then(Value::as_string);
                let direct = id.is_some_and(|id| {
                    let id = id.replace('-', "").to_ascii_lowercase();
                    let st = state.lock().unwrap_or_else(|e| e.into_inner());
                    st.direct.iter().any(|d| d.serial == id)
                });
                if direct {
                    // Not here: the syncing computer uses its own.
                    reply(&mut client, tag, 2)?;
                } else {
                    let mut system = UnixStream::connect(SYSTEM_SOCKET)?;
                    system.write_all(&encode(&msg, tag)?)?;
                    let (_, answer) = decode(&mut system)?;
                    client.write_all(&encode(&answer, tag)?)?;
                }
            }
            other => {
                log(format!("unsupported request {other:?}"));
                reply(&mut client, tag, 1)?;
            }
        }
    }
}

/// Copies bytes both ways between a client and a device connection until
/// either side closes.
fn bridge_direct(client: UnixStream, conn: usb::Connection) {
    let conn = Arc::new(conn);
    let (mut from_client, mut to_client) = match client.try_clone() {
        Ok(c) => (client, c),
        Err(_) => return,
    };
    let up = {
        let conn = conn.clone();
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut from_client, &mut &*conn);
            // The client hung up: close the device's end too, which also
            // ends the copy below. Some services act only on the hang-up
            // (diagnostics_relay restarts the device then).
            conn.close();
        })
    };
    let _ = std::io::copy(&mut &*conn, &mut to_client);
    let _ = to_client.shutdown(std::net::Shutdown::Both);
    let _ = up.join();
}

fn bridge_sockets(client: UnixStream, system: UnixStream) -> Result<()> {
    let (mut c_in, mut c_out) = (client.try_clone()?, client);
    let (mut s_in, mut s_out) = (system.try_clone()?, system);
    let up = std::thread::spawn(move || {
        let _ = std::io::copy(&mut c_in, &mut s_out);
        let _ = s_out.shutdown(std::net::Shutdown::Write);
    });
    let _ = std::io::copy(&mut s_in, &mut c_out);
    let _ = c_out.shutdown(std::net::Shutdown::Both);
    let _ = up.join();
    Ok(())
}
