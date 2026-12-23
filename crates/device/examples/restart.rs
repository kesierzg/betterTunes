//! Restarts a device: `cargo run --example restart -p bettertunes-device -- UDID-start`
fn main() {
    let udid = std::env::args().nth(1).expect("UDID");
    bettertunes_device::find_devices(|e| eprintln!("{e}"))
        .into_iter()
        .find(|d| d.udid.starts_with(&udid))
        .expect("device")
        .restart()
        .expect("restart");
}
