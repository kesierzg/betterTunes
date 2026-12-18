//! Prints a device's syslog for N seconds (default 30). Read-only.
//! `cargo run --example syslog -p bettertunes-device -- UDID-start [SECONDS]`
use std::io::Read;
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let secs: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(30);
    let d = bettertunes_device::find_devices(|e| eprintln!("{e}"))
        .into_iter()
        .find(|d| d.udid.starts_with(&args[0]))
        .expect("device");
    let mut s = d.start_service("com.apple.syslog_relay").expect("service");
    let end = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    let mut buf = [0u8; 4096];
    while std::time::Instant::now() < end {
        match s.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let text: Vec<u8> = buf[..n].iter().copied().filter(|&b| b != 0).collect();
                print!("{}", String::from_utf8_lossy(&text));
            }
        }
    }
}
