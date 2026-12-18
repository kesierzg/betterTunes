//! Read-only look at a device: its `com.apple.mobile.iTunes` lockdown
//! domain and which services it starts. Changes nothing.
//! `cargo run --example probe -p bettertunes-device -- [UDID-start]`
fn main() {
    let want = std::env::args().nth(1).unwrap_or_default();
    let devices = bettertunes_device::find_devices(|e| eprintln!("{e}"));
    let Some(d) = devices.into_iter().find(|d| d.udid.starts_with(&want)) else {
        eprintln!("no device");
        std::process::exit(1);
    };
    let mut l = d.session().expect("session");
    for domain in ["com.apple.mobile.iTunes", "com.apple.mobile.sync_data_class", "com.apple.mobile.backup"] {
        match l.get_domain_value(Some(domain), None) {
            Ok(Some(v)) => {
                println!("== {domain}");
                v.to_writer_xml(std::io::stdout()).unwrap();
                println!();
            }
            Ok(None) => println!("== {domain}: none"),
            Err(e) => println!("== {domain}: {e}"),
        }
    }
    drop(l);
    for s in [
        "com.apple.afc",
        "com.apple.afc2",
        "com.apple.mobilebackup",
        "com.apple.mobilebackup2",
        "com.apple.mobilesync",
        "com.apple.mobile.notification_proxy",
        "com.apple.mobile.installation_proxy",
        "com.apple.mobile.house_arrest",
        "com.apple.crashreportcopy",
        "com.apple.mobile.diagnostics_relay",
        "com.apple.syslog_relay",
        "com.apple.atc",
    ] {
        match d.start_service(s) {
            Ok(_) => println!("service {s}: starts"),
            Err(e) => println!("service {s}: {e}"),
        }
    }
}
