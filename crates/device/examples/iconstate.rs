//! Read-only: a device's home screen layout, summarised.
//! `cargo run --example iconstate -p bettertunes-device -- UDID-start`
fn main() {
    let want = std::env::args().nth(1).unwrap_or_default();
    let devices = bettertunes_device::find_devices(|e| eprintln!("{e}"));
    let d = devices.into_iter().find(|d| d.udid.starts_with(&want)).expect("no device");
    match bettertunes_device::springboard::icon_state(&d) {
        Ok(pages) => {
            for (i, p) in pages.iter().enumerate() {
                println!("page {i}: {} items", p.as_array().map_or(0, Vec::len));
            }
            println!("{} apps", bettertunes_device::springboard::apps_in(&pages).len());
        }
        Err(e) => println!("{e}"),
    }
}
