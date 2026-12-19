//! Device access for betterTunes.
//!
//! iPhones and iPod touches are reached through usbmuxd (Apple's on macOS,
//! the open-source one on Linux), which tunnels TCP connections to services
//! on the device over USB. Devices the system usbmuxd ignores, such as the
//! first iPod touch on current macOS, are driven over USB directly. Classic
//! iPods are plain USB disks.

pub mod afc;
pub mod apps;
pub mod atc;
pub mod backup;
pub mod backup1;
pub mod info;
pub mod ipod;
pub mod lockdown;
pub mod mobilesync;
pub mod notify;
pub mod pair;
pub mod relay;
pub mod springboard;
pub mod usb;
pub mod usbmux;
pub mod wifi;

use std::fmt;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};

static FAST_TRANSFERS: AtomicBool = AtomicBool::new(true);

/// Turns faster copying on or off for this process: file reads and writes
/// sent ahead of their replies, USB writes queued, a wider USB receive
/// window. Off, every chunk waits for the device's answer, as before.
pub fn set_fast_transfers(on: bool) {
    FAST_TRANSFERS.store(on, Ordering::Relaxed);
}

pub fn fast_transfers() -> bool {
    FAST_TRANSFERS.load(Ordering::Relaxed)
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    /// The device or usbmuxd sent something unexpected.
    Protocol(String),
    /// The device or usbmuxd refused a request.
    Refused(String),
    /// The device has to be paired with this computer first.
    NotPaired,
}

impl Error {
    pub(crate) fn protocol(msg: impl Into<String>) -> Self {
        Error::Protocol(msg.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "{e}"),
            Error::Protocol(msg) => write!(f, "protocol error: {msg}"),
            Error::Refused(msg) => write!(f, "refused: {msg}"),
            Error::NotPaired => write!(f, "device isn't paired with this computer"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<nusb::Error> for Error {
    fn from(e: nusb::Error) -> Self {
        Error::Io(e.into())
    }
}

impl From<plist::Error> for Error {
    fn from(e: plist::Error) -> Self {
        Error::Protocol(format!("bad plist: {e}"))
    }
}

/// A byte stream to a service on a device.
pub trait Stream: Read + Write + Send {}
impl<T: Read + Write + Send> Stream for T {}

/// One half of a direct USB connection shared by a reader and a writer.
struct SharedConnection(std::sync::Arc<usb::Connection>);

impl Read for SharedConnection {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        (&*self.0).read(buf)
    }
}

impl Write for SharedConnection {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        (&*self.0).write(data)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        (&*self.0).flush()
    }
}

/// An iPhone, iPod touch or iPad.
pub struct Device {
    pub udid: String,
    link: Link,
}

enum Link {
    Usbmuxd(usbmux::Device),
    Direct(usb::Mux),
    /// Reached over Wi-Fi by betterTunes itself, at this address. The flag
    /// says whether the heartbeat runs (see [`wifi`]).
    Wifi(
        std::net::IpAddr,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
    ),
}

impl Device {
    /// "USB" or "Network" through usbmuxd, or "USB (direct)".
    pub fn connection(&self) -> &str {
        match &self.link {
            Link::Usbmuxd(d) => &d.connection,
            Link::Direct(_) => "USB (direct)",
            Link::Wifi(..) => "Wi-Fi (direct)",
        }
    }

    /// The USB product ID: from usbmuxd, or from USB itself for a device
    /// driven directly. `None` over Wi-Fi.
    pub fn usb_product_id(&self) -> Option<u16> {
        match &self.link {
            Link::Usbmuxd(d) => d.product_id,
            Link::Direct(_) => {
                let plain = |s: &str| s.replace('-', "").to_ascii_lowercase();
                usb::list().ok()?.into_iter().find_map(|i| {
                    (plain(i.serial_number().unwrap_or_default()) == plain(&self.udid))
                        .then(|| i.product_id())
                })
            }
            Link::Wifi(..) => None,
        }
    }

    /// Whether the device is reached over Wi-Fi rather than a cable.
    pub fn is_wifi(&self) -> bool {
        matches!(self.link, Link::Wifi(..)) || self.connection() == "Network"
    }

    /// Opens a connection to `port` on the device.
    pub fn connect(&self, port: u16) -> Result<Box<dyn Stream>> {
        Ok(match &self.link {
            Link::Usbmuxd(d) => Box::new(usbmux::Client::connect()?.connect_to(d, port)?),
            Link::Direct(mux) => Box::new(mux.connect(port)?),
            Link::Wifi(ip, _) => {
                let stream = std::net::TcpStream::connect_timeout(
                    &std::net::SocketAddr::new(*ip, port),
                    std::time::Duration::from_secs(10),
                )?;
                stream.set_nodelay(true)?;
                Box::new(stream)
            }
        })
    }

    /// Opens a connection to `port` as a reading half and a writing half,
    /// so that bytes can be copied both ways at once from two threads (to
    /// forward a local port to the device, e.g. to its SSH server).
    pub fn connect_split(&self, port: u16) -> Result<(Box<dyn Read + Send>, Box<dyn Write + Send>)> {
        Ok(match &self.link {
            Link::Usbmuxd(d) => {
                let s = usbmux::Client::connect()?.connect_to(d, port)?;
                (Box::new(s.try_clone()?), Box::new(s))
            }
            Link::Direct(mux) => {
                let c = std::sync::Arc::new(mux.connect(port)?);
                (Box::new(SharedConnection(c.clone())), Box::new(SharedConnection(c)))
            }
            Link::Wifi(ip, _) => {
                let s = std::net::TcpStream::connect_timeout(
                    &std::net::SocketAddr::new(*ip, port),
                    std::time::Duration::from_secs(10),
                )?;
                s.set_nodelay(true)?;
                (Box::new(s.try_clone()?), Box::new(s))
            }
        })
    }

    /// The pair record for this device: usbmuxd's, or betterTunes' own for
    /// devices driven directly. A device on a usbmuxd that has no record for
    /// it (an iPhone OS 1.x device on another Mac's usbmuxd, reached over a
    /// forwarded socket) uses betterTunes' own, when it has one.
    pub fn pair_record(&self) -> Result<Option<pair::PairRecord>> {
        match &self.link {
            // betterTunes' own record first: one exists only because `bt
            // pair` made it, as usbmuxd's was stale (from before the device
            // was erased) or missing.
            Link::Usbmuxd(_) => {
                if let Some(own) = pair::Store::open()?.get(&self.udid)? {
                    return Ok(Some(own));
                }
                usbmux::Client::connect()?
                    .read_pair_record(&self.udid)
                    .ok()
                    .flatten()
                    .map(|bytes| pair::PairRecord::from_plist(&bytes))
                    .transpose()
            }
            Link::Direct(_) | Link::Wifi(..) => pair::Store::open()?.get(&self.udid),
        }
    }

    /// Pairs a device that betterTunes drives directly and keeps the record.
    /// This stores betterTunes' certificates on the device, as iTunes does on
    /// first connection; old firmware doesn't ask the user.
    pub fn pair(&self) -> Result<()> {
        // A device usbmuxd has a working record for is its to pair.
        if matches!(self.link, Link::Usbmuxd(_)) && self.session().is_ok() {
            return Err(Error::Refused(
                "devices on the system usbmuxd are paired by it (iTunes, Finder or a trust prompt)"
                    .into(),
            ));
        }
        let store = pair::Store::open()?;
        let mut lockdown = lockdown::Lockdown::connect(self)?;
        let key = lockdown
            .get_value("DevicePublicKey")?
            .and_then(|v| v.as_data().map(<[u8]>::to_vec))
            .ok_or_else(|| Error::protocol("device has no DevicePublicKey"))?;
        let record = pair::PairRecord::generate(&key, &store.system_buid()?)?;
        lockdown.pair(&record)?;
        store.put(&self.udid, &record)?;
        // Make sure the pairing works before reporting success.
        lockdown::Lockdown::connect(self)?.start_session(&record)
    }

    /// Connects to lockdownd and starts a session.
    pub fn session(&self) -> Result<lockdown::Lockdown> {
        let record = self.pair_record()?.ok_or(Error::NotPaired)?;
        let mut lockdown = lockdown::Lockdown::connect(self)?;
        lockdown.start_session(&record)?;
        Ok(lockdown)
    }

    /// Total and free bytes of the media partition, and bytes taken by
    /// synced music.
    pub fn storage(&self) -> Result<(u64, u64, u64)> {
        let mut afc = afc::Afc::new(self.start_service(afc::SERVICE)?);
        let info = afc.device_info()?;
        let number = |key: &str| {
            info.get(key)
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0)
        };
        let music = afc.disk_usage("/iTunes_Control/Music").unwrap_or(0);
        Ok((number("FSTotalBytes"), number("FSFreeBytes"), music))
    }

    /// Restarts the device, through its diagnostics service (iOS 5 and
    /// later). It drops off USB shortly after.
    pub fn restart(&self) -> Result<()> {
        let mut stream = self.start_service("com.apple.mobile.diagnostics_relay")?;
        let mut request = plist::Dictionary::new();
        request.insert("Request".into(), "Restart".into());
        request.insert("WaitForDisconnect".into(), false.into());
        lockdown::write_message(&mut stream, &request)?;
        let reply = lockdown::read_message(&mut stream)?;
        match reply.get("Status").and_then(plist::Value::as_string) {
            Some("Success") => Ok(()),
            other => Err(Error::Refused(format!(
                "the device didn't restart ({})",
                other.unwrap_or("no reply")
            ))),
        }
    }

    /// Renames the device, as shown on it and in iTunes.
    pub fn rename(&self, name: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::Refused("the name can't be empty".into()));
        }
        self.session()?.set_value(None, "DeviceName", name.into())
    }

    /// Sets the device's clock, and its time zone when given (an Olson name
    /// such as "Europe/Warsaw"), as iTunes does when syncing. Newer firmware
    /// takes the time as a real number, older as an integer; both are tried.
    pub fn set_clock(&self, unix_seconds: u64, time_zone: Option<&str>) -> Result<()> {
        let mut session = self.session()?;
        let real = session.set_value(None, "TimeIntervalSince1970", (unix_seconds as f64).into());
        if real.is_err() {
            session.set_value(None, "TimeIntervalSince1970", unix_seconds.into())?;
        }
        if let Some(zone) = time_zone {
            session.set_value(None, "TimeZone", zone.into())?;
        }
        Ok(())
    }

    /// Starts a service such as "com.apple.afc" and connects to it.
    pub fn start_service(&self, service: &str) -> Result<Box<dyn Stream>> {
        // Over Wi-Fi the device drops connections without a heartbeat.
        if let Link::Wifi(ip, started) = &self.link {
            if service != "com.apple.mobile.heartbeat"
                && !started.swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                wifi::heartbeat(Device {
                    udid: self.udid.clone(),
                    link: Link::Wifi(*ip, started.clone()),
                });
            }
        }
        let record = self.pair_record()?.ok_or(Error::NotPaired)?;
        let start = || -> Result<Box<dyn Stream>> {
            let mut lockdown = lockdown::Lockdown::connect(self)?;
            lockdown.start_session(&record)?;
            let (port, ssl) = lockdown.start_service(service)?;
            let stream = self.connect(port)?;
            if ssl {
                lockdown::tls(stream, &record, lockdown.legacy_tls())
            } else {
                Ok(stream)
            }
        };
        match start() {
            // Over Wi-Fi a device waking up sometimes hangs up on the first
            // try ("failed to fill whole buffer"); once more is enough.
            Err(Error::Io(e))
                if matches!(self.link, Link::Wifi(..))
                    && matches!(
                        e.kind(),
                        std::io::ErrorKind::UnexpectedEof
                            | std::io::ErrorKind::ConnectionReset
                            | std::io::ErrorKind::BrokenPipe
                    ) =>
            {
                std::thread::sleep(std::time::Duration::from_millis(500));
                start()
            }
            other => other,
        }
    }
}

/// Finds iOS devices: those the system usbmuxd knows, over USB rather than
/// Wi-Fi when both, plus any on USB that it ignores, which are opened
/// directly. Problems that don't stop the search go to `warn`.
pub fn find_devices(mut warn: impl FnMut(Error)) -> Vec<Device> {
    let mut known = match usbmux::Client::connect().and_then(|mut c| c.list_devices()) {
        Ok(list) => list,
        Err(e) => {
            warn(e);
            Vec::new()
        }
    };
    known.sort_by_key(|d| d.connection != "USB");
    let mut devices: Vec<Device> = Vec::new();
    for d in known {
        if !devices.iter().any(|seen| seen.udid == d.udid) {
            devices.push(Device {
                udid: d.udid.clone(),
                link: Link::Usbmuxd(d),
            });
        }
    }
    // USB serial numbers are UDIDs, without the dash on newer devices.
    let plain = |s: &str| s.replace('-', "").to_ascii_lowercase();
    let usb = usb::list().unwrap_or_else(|e| {
        warn(e);
        Vec::new()
    });
    for info in usb {
        let serial = info.serial_number().unwrap_or_default().to_owned();
        // usbmuxd may know a device plugged in here only by its network
        // link (an iPhone 4S on iOS 6.1.3 with macOS 10.13's): then USB is
        // used directly.
        let known = devices
            .iter()
            .position(|d| plain(&d.udid) == plain(&serial));
        if known.is_some_and(|i| devices[i].connection() != "Network") {
            continue;
        }
        match usb::Mux::open(&info) {
            Ok(mux) => {
                let direct = Device {
                    udid: serial,
                    link: Link::Direct(mux),
                };
                match known {
                    Some(i) => {
                        devices[i] = Device {
                            udid: devices[i].udid.clone(),
                            ..direct
                        }
                    }
                    None => devices.push(direct),
                }
            }
            // usbmuxd holds it: its network link stays.
            Err(e) if known.is_some() => {
                if std::env::var_os("BT_USB_TRACE").is_some() {
                    warn(Error::Refused(format!("USB device {serial}: {e}")));
                }
            }
            Err(e) => warn(Error::Refused(format!("USB device {serial}: {e}"))),
        }
    }
    // Devices on Wi-Fi that betterTunes set up, reached directly: those no
    // usbmuxd here serves, and those the system's usbmuxd only has over the
    // network. Through usbmuxd's network link an iPhone 4S on iOS 6.1.3
    // drops every service connection during TLS, while the direct link
    // works.
    let known = wifi::known();
    let wants_direct = |d: &Device| d.connection() == "Network";
    let missing = known.values().any(|udid| {
        devices
            .iter()
            .find(|d| plain(&d.udid) == plain(udid))
            .is_none_or(wants_direct)
    });
    if missing {
        let wait = std::env::var("BT_WIFI_WAIT_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1500);
        for (udid, ip) in wifi::discover(std::time::Duration::from_millis(wait)) {
            let direct = Device {
                udid: udid.clone(),
                link: Link::Wifi(ip, Default::default()),
            };
            match devices.iter().position(|d| plain(&d.udid) == plain(&udid)) {
                None => devices.push(direct),
                Some(i)
                    if wants_direct(&devices[i])
                        && pair::Store::open()
                            .and_then(|s| s.get(&udid))
                            .is_ok_and(|r| r.is_some()) =>
                {
                    devices[i] = Device {
                        udid: devices[i].udid.clone(),
                        ..direct
                    };
                }
                Some(_) => {}
            }
        }
    }
    devices
}

/// Marketing name for an Apple `ProductType` such as "iPhone7,2".
pub fn model_name(product_type: &str) -> Option<&'static str> {
    Some(match product_type {
        "iPod1,1" => "iPod touch (1st generation)",
        "iPod2,1" => "iPod touch (2nd generation)",
        "iPod3,1" => "iPod touch (3rd generation)",
        "iPod4,1" => "iPod touch (4th generation)",
        "iPod5,1" => "iPod touch (5th generation)",
        "iPhone1,1" => "iPhone",
        "iPhone1,2" => "iPhone 3G",
        "iPhone2,1" => "iPhone 3GS",
        "iPhone3,1" | "iPhone3,2" | "iPhone3,3" => "iPhone 4",
        "iPhone4,1" => "iPhone 4S",
        "iPhone5,1" | "iPhone5,2" => "iPhone 5",
        "iPhone5,3" | "iPhone5,4" => "iPhone 5c",
        "iPhone6,1" | "iPhone6,2" => "iPhone 5s",
        "iPhone7,2" => "iPhone 6",
        "iPhone7,1" => "iPhone 6 Plus",
        _ => return None,
    })
}
