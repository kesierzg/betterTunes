//! Lists a folder on a device's media partition, recursively, for looking
//! into how a firmware lays things out: `cargo run --example afc_ls -- UDID-START /DCIM`,
//! or a file's contents with `... /DCIM/.MISC/Info.plist cat`.
use bettertunes_device::afc::{self, Afc};

fn main() {
    let mut args = std::env::args().skip(1);
    let udid = args.next().unwrap_or_default();
    let path = args.next().unwrap_or_else(|| "/".into());
    let device = bettertunes_device::find_devices(|_| {})
        .into_iter()
        .find(|d| d.udid.starts_with(&udid))
        .expect("no such device");
    let mut afc = Afc::new(device.start_service(afc::SERVICE).expect("afc"));
    if args.next().as_deref() == Some("cat") {
        use std::io::Write;
        let data = afc.read_file(&path).expect("read");
        std::io::stdout().write_all(&data).unwrap();
        return;
    }
    let (entries, refused) = afc.walk_lenient(&path).expect("walk");
    for e in entries {
        match e.size {
            Some(s) => println!("{s:>10}  {}", e.path),
            None => println!("{:>10}  {}/", "", e.path),
        }
    }
    for r in refused {
        println!("{:>10}  {r}", "refused");
    }
}
