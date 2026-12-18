//! Sends the records in a plist file (a dict of record ID -> record) to a
//! data class through mobilesync, then prints what the device has.
//! Changes the device: for test devices.
//! `cargo run --example sendrecords -p bettertunes-device -- UDID-start CLASS FILE [VERSION]`
use bettertunes_device::mobilesync::{Records, Session};
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let d = bettertunes_device::find_devices(|e| eprintln!("{e}"))
        .into_iter()
        .find(|d| d.udid.starts_with(&args[0]))
        .expect("device");
    let records: Records = plist::from_file(&args[2]).expect("records");
    let version: u64 = args.get(3).and_then(|v| v.parse().ok()).unwrap_or(106);
    let mut s = Session::start_with_version(&d, &args[1], version, None, "bt-test-anchor").expect("start");
    println!("version {version}: {:?}", s.sync_type);
    let had = s.records(true).expect("records");
    println!("had {}", had.len());
    match s.send(&records) {
        Ok(remap) => println!("remap {remap:?}"),
        Err(e) => { println!("send: {e}"); return; }
    }
    s.finish().expect("finish");
    let mut s = Session::start(&d, &args[1], None, "bt-test-anchor2").expect("start");
    let now = s.records(true).expect("records");
    let _ = s.cancel("read");
    for (id, r) in now { println!("{id}: {r:?}"); }
}
