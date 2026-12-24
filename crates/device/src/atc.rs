//! Client for `com.apple.atc`, the sync service of iOS 5 and later that
//! iTunes and Finder use to change the Music library.
//!
//! Messages are binary plists, each preceded by its length as a
//! little-endian u32 (unlike other lockdown services): a dictionary with
//! `Command`, `Session` and optional `Params`. A sync runs:
//!
//! ```text
//! host                                      phone
//!  |-- Ping ------------------------------->|
//!  |<- Pong, Capabilities, InstalledAssets, |
//!  |   AssetMetrics, SyncAllowed -----------|
//!  |-- RequestingSync (anchors, HostInfo    |
//!  |   with the Grappa request) ----------->|
//!  |<- ReadyForSync (anchors, Grappa reply) |
//!  |   host stages the signed operation     |
//!  |   file over AFC                        |
//!  |-- FinishedSyncingMetadata ------------>|
//!  |<- AssetManifest (files it wants) ------|   or SyncFinished at once
//!  |   host uploads each over AFC           |
//!  |-- FileComplete / FileError per asset ->|
//!  |<- SyncFinished ------------------------|
//! ```
//!
//! After the rustunes project's description of the protocol (MIT, © 2026
//! Feim Biba), which recovered it from Apple's host and an iPhone on iOS 27.

use crate::{Device, Error, Result, Stream};
use plist::{Dictionary, Value};

pub const SERVICE: &str = "com.apple.atc";

/// What betterTunes sends: songs and the four kinds of video.
pub const ASSET_TYPES: [&str; 5] = ["Music", "Movie", "TVEpisode", "MusicVideo", "HomeVideo"];

/// `FileError` code for a part the host doesn't have ("Unavailable").
pub const ERROR_UNAVAILABLE: i64 = 16;

pub struct Atc {
    stream: Box<dyn Stream>,
    /// The session number of our last request.
    session: i64,
    /// The device said a computer syncs it automatically when it's
    /// connected ("AutoSync" in SyncAllowed): that computer's iTunes or
    /// Finder then replaces its music with its own library.
    pub auto_sync: bool,
}

/// What identifies the host and its library to the phone.
pub struct HostInfo<'a> {
    /// 16 uppercase hex digits; the library the phone is synced with.
    pub library_id: &'a str,
    pub host_name: &'a str,
    /// The Grappa request (`grappa::HOST_REQUEST` in the core crate).
    pub grappa: &'a [u8],
}

/// The phone's answer to a sync request.
#[derive(Debug)]
pub struct Ready {
    /// The phone's current Media anchor, a decimal number.
    pub anchor: String,
    /// The Grappa reply, for signing operation files.
    pub grappa: Vec<u8>,
}

/// A file the phone asks for.
#[derive(Debug, Clone, PartialEq)]
pub struct Asset {
    /// The track's persistent ID as a signed decimal.
    pub id: String,
    /// "Music", ...
    pub kind: String,
    /// Bits: 1 audio, 2 artwork, 4 Genius data, 8 lyrics.
    pub parts: u64,
}

#[derive(Debug, PartialEq)]
pub enum Event {
    Manifest(Vec<Asset>),
    /// 0 to 1.
    Progress(f64),
    Finished,
    /// The phone refused or abandoned the sync, with its error code.
    Failed(i64),
}

impl Atc {
    pub fn connect(device: &Device) -> Result<Atc> {
        Ok(Atc::new(device.start_service(SERVICE)?))
    }

    pub fn new(stream: Box<dyn Stream>) -> Atc {
        Atc { stream, session: 1, auto_sync: false }
    }

    /// Greets the phone and waits until it says syncing is allowed. Fails if
    /// it isn't: locked since startup, or taking no music from computers
    /// (iCloud Music Library on). Returns the asset types it takes from no
    /// computer ("Movie", "TVEpisode", "HomeVideo" without a Videos app).
    pub fn handshake(&mut self) -> Result<Vec<String>> {
        self.send("Ping", None)?;
        let mut grappa = false;
        loop {
            let (command, params) = self.read()?;
            // For looking into a device's answers: BT_ATC_DEBUG=1.
            if std::env::var_os("BT_ATC_DEBUG").is_some() {
                eprintln!("atc <- {command}: {params:?}");
            }
            match command.as_str() {
                "Capabilities" => grappa = params.contains_key("GrappaSupportInfo"),
                "SyncAllowed" => {
                    let flag = |k: &str| params.get(k).and_then(Value::as_boolean);
                    self.auto_sync = flag("AutoSync") == Some(true);
                    if flag("DataProtected") == Some(true) {
                        return Err(Error::Refused(
                            "unlock the device once, then sync again".into(),
                        ));
                    }
                    // "ManualSync" false: iTunes manages the device's music
                    // itself ("Manually manage music" off). An iPod touch on
                    // iOS 8.4.1 saying so erased all its music after a sync
                    // from here, so that's refused, before anything changes.
                    if flag("ManualSync") == Some(false) {
                        return Err(Error::Refused(
                            "iTunes manages this device's music by itself (\"Manually manage music\" is off), \
                             and syncing such a device from betterTunes made an iPod touch on iOS 8.4.1 erase \
                             all its music. Turn on \"Manually manage music\" for it in iTunes (or Finder) and \
                             sync there once, then sync here"
                                .into(),
                        ));
                    }
                    let disabled = params.get("DisabledAssetTypes").and_then(Value::as_array);
                    if disabled.is_some_and(|d| d.iter().any(|t| t.as_string() == Some("Music"))) {
                        return Err(Error::Refused(
                            "the device takes no music from computers (iCloud Music Library is on)"
                                .into(),
                        ));
                    }
                    if !grappa {
                        return Err(Error::protocol("the device didn't announce Grappa support"));
                    }
                    return Ok(disabled
                        .into_iter()
                        .flatten()
                        .filter_map(|t| t.as_string().map(str::to_owned))
                        .collect());
                }
                "SyncFailed" => return Err(failed(&params)),
                _ => {}
            }
        }
    }

    /// Asks to sync Media with the phone's current `anchor`.
    pub fn request_sync(&mut self, host: &HostInfo, anchor: &str) -> Result<Ready> {
        self.session += 1;
        let mut info = Dictionary::new();
        info.insert("Type".into(), "iTunes".into());
        // A compatibility profile: phones want at least 10.5.0.115.
        info.insert("Version".into(), "12.8.3.1".into());
        info.insert("MacOSVersion".into(), "10.13.6".into());
        info.insert("SyncHostName".into(), host.host_name.into());
        info.insert("LibraryID".into(), host.library_id.into());
        info.insert(
            "SyncedDataclasses".into(),
            Value::Array(vec!["Media".into()]),
        );
        info.insert(
            "SyncedAssetTypes".into(),
            Value::Array(ASSET_TYPES.iter().map(|&t| t.into()).collect()),
        );
        info.insert("Wakeable".into(), 0u64.into());
        info.insert("Grappa".into(), Value::Data(host.grappa.to_vec()));
        let mut params = Dictionary::new();
        params.insert(
            "Dataclasses".into(),
            Value::Array(vec!["Media".into(), "Book".into(), "Keybag".into()]),
        );
        params.insert("DataclassAnchors".into(), anchors(anchor));
        params.insert("HostInfo".into(), Value::Dictionary(info));
        self.send("RequestingSync", Some(params))?;
        loop {
            let (command, params) = self.read()?;
            match command.as_str() {
                "ReadyForSync" => {
                    let anchor = params
                        .get("DataclassAnchors")
                        .and_then(Value::as_dictionary)
                        .and_then(|a| a.get("Media"))
                        .and_then(anchor_string)
                        .ok_or_else(|| Error::protocol("ReadyForSync without a Media anchor"))?;
                    let grappa = params
                        .get("DeviceInfo")
                        .and_then(Value::as_dictionary)
                        .and_then(|d| d.get("Grappa"))
                        .and_then(Value::as_data)
                        .ok_or_else(|| Error::protocol("ReadyForSync without a Grappa reply"))?
                        .to_vec();
                    return Ok(Ready { anchor, grappa });
                }
                "SyncFailed" => return Err(failed(&params)),
                _ => {}
            }
        }
    }

    /// Tells the phone the operation files are staged; it imports them and
    /// stores `new_anchor`. From here the sync changes the phone.
    pub fn finished_metadata(&mut self, new_anchor: &str) -> Result<()> {
        let mut types = Dictionary::new();
        // 1 is a delta: only the staged changes. (2 would be a reset.)
        types.insert("Media".into(), 1u64.into());
        types.insert("Book".into(), 0u64.into());
        types.insert("Keybag".into(), 1u64.into());
        let mut params = Dictionary::new();
        params.insert("DataclassAnchors".into(), anchors(new_anchor));
        params.insert("SyncTypes".into(), Value::Dictionary(types));
        self.send("FinishedSyncingMetadata", Some(params))
    }

    /// The next thing the phone has to say after the metadata phase.
    pub fn next_event(&mut self) -> Result<Event> {
        loop {
            let (command, params) = self.read()?;
            match command.as_str() {
                "AssetManifest" => {
                    let media = params
                        .get("AssetManifest")
                        .and_then(Value::as_dictionary)
                        .and_then(|m| m.get("Media"))
                        .and_then(Value::as_array);
                    let assets = media
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_dictionary)
                        .filter_map(|a| {
                            Some(Asset {
                                id: a.get("AssetID")?.as_string()?.to_owned(),
                                kind: a
                                    .get("AssetType")
                                    .and_then(Value::as_string)
                                    .unwrap_or_default()
                                    .to_owned(),
                                parts: a
                                    .get("Variant")
                                    .and_then(Value::as_dictionary)
                                    .and_then(|v| v.get("AssetParts"))
                                    .and_then(Value::as_unsigned_integer)
                                    .unwrap_or(1),
                            })
                        })
                        .collect();
                    return Ok(Event::Manifest(assets));
                }
                "Progress" => {
                    let p = params.get("OverallProgress").and_then(Value::as_real);
                    return Ok(Event::Progress(p.unwrap_or(0.0)));
                }
                "SyncFinished" => return Ok(Event::Finished),
                "SyncFailed" => {
                    let code = params.get("ErrorCode").and_then(Value::as_signed_integer);
                    return Ok(Event::Failed(code.unwrap_or(0)));
                }
                _ => {}
            }
        }
    }

    /// Reports an uploaded file. `path` is where the phone should keep it,
    /// relative to the media root; empty for a cover.
    pub fn file_complete(&mut self, asset_id: &str, path: &str) -> Result<()> {
        let mut params = Dictionary::new();
        params.insert("AssetID".into(), asset_id.into());
        params.insert("Dataclass".into(), "Media".into());
        params.insert("AssetPath".into(), path.into());
        self.send("FileComplete", Some(params))
    }

    /// Declines a file the phone asked for.
    pub fn file_error(&mut self, asset_id: &str, code: i64) -> Result<()> {
        let mut params = Dictionary::new();
        params.insert("AssetID".into(), asset_id.into());
        params.insert("Dataclass".into(), "Media".into());
        params.insert("ErrorCode".into(), Value::Integer(code.into()));
        params.insert("ErrorIsVisible".into(), false.into());
        self.send("FileError", Some(params))
    }

    fn send(&mut self, command: &str, params: Option<Dictionary>) -> Result<()> {
        let mut msg = Dictionary::new();
        msg.insert("Session".into(), Value::Integer(self.session.into()));
        msg.insert("Command".into(), command.into());
        if let Some(params) = params {
            msg.insert("Params".into(), Value::Dictionary(params));
        }
        let mut body = Vec::new();
        plist::to_writer_binary(&mut body, &Value::Dictionary(msg))?;
        self.stream.write_all(&(body.len() as u32).to_le_bytes())?;
        self.stream.write_all(&body)?;
        Ok(())
    }

    /// The next message's command and parameters. A Ping is answered here.
    fn read(&mut self) -> Result<(String, Dictionary)> {
        loop {
            let mut len = [0u8; 4];
            self.stream.read_exact(&mut len)?;
            let len = u32::from_le_bytes(len) as usize;
            if len > 64 << 20 {
                return Err(Error::protocol(format!("bad ATC message length {len}")));
            }
            let mut body = vec![0; len];
            self.stream.read_exact(&mut body)?;
            let mut msg: Dictionary = plist::from_bytes(&body)?;
            let command = msg
                .get("Command")
                .and_then(Value::as_string)
                .ok_or_else(|| Error::protocol("ATC message without a Command"))?
                .to_owned();
            if command == "Ping" {
                self.send("Pong", None)?;
                continue;
            }
            let params = match msg.remove("Params") {
                Some(Value::Dictionary(p)) => p,
                _ => Dictionary::new(),
            };
            return Ok((command, params));
        }
    }
}

fn anchors(media: &str) -> Value {
    let mut a = Dictionary::new();
    a.insert("Media".into(), media.into());
    a.insert("VoiceMemo".into(), "1".into());
    Value::Dictionary(a)
}

/// Anchors are decimal strings; older firmware may send numbers.
fn anchor_string(v: &Value) -> Option<String> {
    v.as_string()
        .map(str::to_owned)
        .or_else(|| v.as_unsigned_integer().map(|n| n.to_string()))
}

fn failed(params: &Dictionary) -> Error {
    let code = params
        .get("ErrorCode")
        .and_then(Value::as_signed_integer)
        .unwrap_or(0);
    let why = match code {
        4 => "it didn't accept the host's authorisation (Grappa)",
        9 => "syncing is disallowed",
        12 => "it wants a newer host version",
        _ => "no reason given",
    };
    Error::Refused(format!("the device refused the sync (error {code}: {why})"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Read, Write};
    use std::sync::{Arc, Mutex};

    /// A phone that has already said everything it will say.
    struct Script {
        incoming: Cursor<Vec<u8>>,
        sent: Arc<Mutex<Vec<u8>>>,
    }

    impl Read for Script {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.incoming.read(buf)
        }
    }

    impl Write for Script {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.sent.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn frame(command: &str, params: Option<Value>) -> Vec<u8> {
        let mut msg = Dictionary::new();
        msg.insert("Command".into(), command.into());
        msg.insert("Session".into(), 2u64.into());
        if let Some(p) = params {
            msg.insert("Params".into(), p);
        }
        let mut body = Vec::new();
        plist::to_writer_binary(&mut body, &Value::Dictionary(msg)).unwrap();
        let mut out = (body.len() as u32).to_le_bytes().to_vec();
        out.extend(body);
        out
    }

    fn dict(entries: Vec<(&str, Value)>) -> Value {
        Value::Dictionary(
            entries
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v))
                .collect(),
        )
    }

    fn sent_commands(sent: &[u8]) -> Vec<(String, Dictionary)> {
        let mut out = Vec::new();
        let mut at = 0;
        while at < sent.len() {
            let len = u32::from_le_bytes(sent[at..at + 4].try_into().unwrap()) as usize;
            let msg: Dictionary = plist::from_bytes(&sent[at + 4..at + 4 + len]).unwrap();
            out.push((msg["Command"].as_string().unwrap().to_owned(), msg));
            at += 4 + len;
        }
        out
    }

    #[test]
    fn refuses_a_device_itunes_manages() {
        // As an iPod touch on iOS 8.4.1 said before erasing its music.
        let allowed = dict(vec![
            ("DataProtected", false.into()),
            ("ManualSync", false.into()),
            ("AutoSync", false.into()),
            ("PurgeAllowed", true.into()),
            ("DisabledAssetTypes", Value::Array(vec![])),
        ]);
        let mut phone = Vec::new();
        phone.extend(frame(
            "Capabilities",
            Some(dict(vec![("GrappaSupportInfo", dict(vec![]))])),
        ));
        phone.extend(frame("Pong", None));
        phone.extend(frame("SyncAllowed", Some(allowed)));
        let sent = Arc::new(Mutex::new(Vec::new()));
        let mut atc = Atc::new(Box::new(Script {
            incoming: Cursor::new(phone),
            sent: sent.clone(),
        }));
        let err = atc.handshake().unwrap_err().to_string();
        assert!(err.contains("Manually manage music"), "{err}");
        // Nothing but the greeting was sent.
        let sent = sent_commands(&sent.lock().unwrap());
        assert_eq!(
            sent.iter().map(|(c, _)| c.as_str()).collect::<Vec<_>>(),
            ["Ping"]
        );
    }

    #[test]
    fn runs_a_session() {
        let allowed = dict(vec![
            ("ManualSync", true.into()),
            ("AutoSync", true.into()),
            ("DataProtected", false.into()),
            ("DisabledAssetTypes", Value::Array(vec!["Photo".into()])),
        ]);
        let mut phone = Vec::new();
        phone.extend(frame("Pong", None));
        phone.extend(frame(
            "Capabilities",
            Some(dict(vec![("GrappaSupportInfo", dict(vec![]))])),
        ));
        phone.extend(frame("SyncAllowed", Some(allowed.clone())));
        // After the request: allowed again, then ready.
        phone.extend(frame("SyncAllowed", Some(allowed)));
        phone.extend(frame(
            "ReadyForSync",
            Some(dict(vec![
                ("DataclassAnchors", dict(vec![("Media", "10".into())])),
                (
                    "DeviceInfo",
                    dict(vec![("Grappa", Value::Data(vec![1; 83]))]),
                ),
            ])),
        ));
        // After the metadata: progress, a ping, a manifest, the end.
        phone.extend(frame(
            "Progress",
            Some(dict(vec![("OverallProgress", Value::Real(0.5))])),
        ));
        phone.extend(frame("Ping", None));
        phone.extend(frame(
            "AssetManifest",
            Some(dict(vec![(
                "AssetManifest",
                dict(vec![(
                    "Media",
                    Value::Array(vec![dict(vec![
                        ("AssetID", "-5".into()),
                        ("AssetType", "Music".into()),
                        ("Variant", dict(vec![("AssetParts", 3u64.into())])),
                    ])]),
                )]),
            )])),
        ));
        phone.extend(frame("SyncFinished", None));

        let sent = Arc::new(Mutex::new(Vec::new()));
        let mut atc = Atc::new(Box::new(Script {
            incoming: Cursor::new(phone),
            sent: sent.clone(),
        }));
        assert_eq!(atc.handshake().unwrap(), ["Photo"]);
        assert!(atc.auto_sync);
        let host = HostInfo {
            library_id: "0123456789ABCDEF",
            host_name: "test",
            grappa: &[9; 84],
        };
        let ready = atc.request_sync(&host, "10").unwrap();
        assert_eq!((ready.anchor.as_str(), ready.grappa.len()), ("10", 83));
        atc.finished_metadata("11").unwrap();
        assert_eq!(atc.next_event().unwrap(), Event::Progress(0.5));
        let manifest = atc.next_event().unwrap();
        assert_eq!(
            manifest,
            Event::Manifest(vec![Asset {
                id: "-5".into(),
                kind: "Music".into(),
                parts: 3
            }])
        );
        atc.file_complete("-5", "iTunes_Control/Music/F01/ABCD.m4a")
            .unwrap();
        assert_eq!(atc.next_event().unwrap(), Event::Finished);

        let sent = sent_commands(&sent.lock().unwrap());
        let names: Vec<&str> = sent.iter().map(|(c, _)| c.as_str()).collect();
        assert_eq!(
            names,
            [
                "Ping",
                "RequestingSync",
                "FinishedSyncingMetadata",
                "Pong",
                "FileComplete"
            ]
        );
        // The ping uses session 1, the request and everything after it 2.
        assert_eq!(sent[0].1["Session"].as_signed_integer(), Some(1));
        assert_eq!(sent[1].1["Session"].as_signed_integer(), Some(2));
        let request = sent[1].1["Params"].as_dictionary().unwrap();
        let info = request["HostInfo"].as_dictionary().unwrap();
        assert_eq!(info["LibraryID"].as_string(), Some("0123456789ABCDEF"));
        assert_eq!(info["Grappa"].as_data().map(<[u8]>::len), Some(84));
        let finished = sent[2].1["Params"].as_dictionary().unwrap();
        let types = finished["SyncTypes"].as_dictionary().unwrap();
        assert_eq!(types["Media"].as_unsigned_integer(), Some(1));
        assert_eq!(
            finished["DataclassAnchors"].as_dictionary().unwrap()["Media"].as_string(),
            Some("11")
        );
    }

    #[test]
    fn stops_when_music_sync_is_off() {
        let mut phone = frame(
            "Capabilities",
            Some(dict(vec![("GrappaSupportInfo", dict(vec![]))])),
        );
        phone.extend(frame(
            "SyncAllowed",
            Some(dict(vec![
                ("ManualSync", true.into()),
                ("DisabledAssetTypes", Value::Array(vec!["Music".into()])),
            ])),
        ));
        let mut atc = Atc::new(Box::new(Script {
            incoming: Cursor::new(phone),
            sent: Arc::default(),
        }));
        assert!(matches!(atc.handshake(), Err(Error::Refused(_))));
    }
}
