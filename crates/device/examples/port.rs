//! Read-only: connect to a TCP port on a device through usbmux and print
//! what it says first (e.g. an SSH banner on port 22).
//! `cargo run --example port -p bettertunes-device -- UDID-start PORT`
use std::io::Read;
fn main() {
    let mut a = std::env::args().skip(1);
    let want = a.next().unwrap_or_default();
    let port: u16 = a.next().and_then(|p| p.parse().ok()).unwrap_or(22);
    let devices = bettertunes_device::find_devices(|e| eprintln!("{e}"));
    let Some(d) = devices.into_iter().find(|d| d.udid.starts_with(&want)) else {
        eprintln!("no device");
        std::process::exit(1);
    };
    match d.connect(port) {
        Ok(mut s) => {
            let mut buf = [0u8; 256];
            match s.read(&mut buf) {
                Ok(n) => println!("port {port}: {:?}", String::from_utf8_lossy(&buf[..n])),
                Err(e) => println!("port {port}: connected, read failed: {e}"),
            }
        }
        Err(e) => println!("port {port}: {e}"),
    }
}
