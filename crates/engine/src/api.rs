//! Questions a front end asks, answered as JSON: which devices there are,
//! what's in the library, what a sync would put on a device. `bt serve`
//! passes them on from any program (see docs/FRONTENDS.md, which describes
//! each method); a front end in Rust can call [`Api::call`] itself.
//!
//! These only read, except for `profile.set`, which saves a device's sync
//! settings on this computer. Whatever changes a device is a command, run
//! as a job.
//!
//! IDs are strings (64-bit numbers don't survive JavaScript), sizes are
//! bytes, times are seconds since 1970, and values that aren't known are
//! left out.

use crate::library::remap;
use crate::store;
use bettertunes_core::profile::{self, Profile, Storage};
use bettertunes_core::sync::{self, AlbumRef, Conversion, PlaylistRef, Selection};
use bettertunes_core::{artwork, transcode, Library, MediaKind, Track, VideoKind};
use bettertunes_device::{apps::Installer, find_devices, ipod, model_name, Device};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Debug, PartialEq)]
pub enum ApiError {
    /// There's no such method.
    NoMethod,
    /// The parameters are wrong; says how.
    Params(String),
    /// It couldn't be done; says why, for showing to the person.
    Failed(String),
}

impl From<String> for ApiError {
    fn from(e: String) -> Self {
        ApiError::Failed(e)
    }
}

type Reply = Result<Value, ApiError>;

/// Every method [`Api::call`] knows, and whether it talks to a device.
pub const METHODS: &[(&str, bool)] = &[
    ("devices.list", true),
    ("device.storage", true),
    ("device.info", true),
    ("apps.list", true),
    ("apps.icons", true),
    ("media.list", true),
    ("media.thumbnails", true),
    ("files.list", true),
    ("library.info", false),
    ("library.reload", false),
    ("library.tracks", false),
    ("library.playlists", false),
    ("library.artwork", false),
    ("profile.list", false),
    ("profile.get", false),
    ("profile.set", false),
    ("plan.get", false),
    ("backups.list", false),
    ("settings.get", false),
    ("store.account", false),
    ("store.purchases", false),
    ("store.search", false),
    ("store.lookup", false),
    ("store.versions", false),
    ("store.version", false),
    ("ipas.list", false),
    ("ipas.icons", false),
];

/// Held while a profile is read, changed and written.
static PROFILES: Mutex<()> = Mutex::new(());

/// Holds the library open between calls.
#[derive(Default)]
pub struct Api {
    /// The library to use rather than the one chosen with `bt library`.
    pub library_path: Option<PathBuf>,
    library: Mutex<Option<Arc<Opened>>>,
}

struct Opened {
    lib: Library,
    path: PathBuf,
    by_id: std::collections::HashMap<u64, usize>,
}

impl Api {
    pub fn new(library_path: Option<PathBuf>) -> Api {
        Api { library_path, ..Api::default() }
    }

    pub fn call(&self, method: &str, params: &Value) -> Reply {
        let p = Params(params);
        match method {
            "devices.list" => {
                let mut problems = Vec::new();
                let devices = devices(&mut problems);
                Ok(json!({ "devices": devices, "problems": problems }))
            }
            "device.storage" => device_storage(p.str("device")?),
            "device.info" => {
                p.only(&["device", "quick"])?;
                let sections = crate::deviceinfo::sections(&device(p.str("device")?)?, p.bool("quick")?.unwrap_or(false))?;
                let sections: Vec<Value> = sections
                    .iter()
                    .map(|s| {
                        let rows: Vec<Value> =
                            s.rows.iter().map(|(k, v)| json!({ "label": k, "value": v })).collect();
                        json!({ "title": s.title, "rows": rows })
                    })
                    .collect();
                Ok(json!({ "sections": sections }))
            }
            "apps.list" => {
                p.only(&["device", "system"])?;
                apps(&device(p.str("device")?)?, p.bool("system")?.unwrap_or(false))
            }
            "apps.icons" => {
                p.only(&["device", "apps"])?;
                let apps = p.strings("apps")?.unwrap_or_default();
                let icons = bettertunes_device::springboard::icons(&device(p.str("device")?)?, &apps)
                    .map_err(fail)?;
                let icons: serde_json::Map<String, Value> =
                    icons.into_iter().map(|(id, png)| (id, json!(base64(&png)))).collect();
                Ok(json!({ "icons": icons }))
            }
            "store.account" => {
                p.only(&[])?;
                let a = store::account()?;
                Ok(match a {
                    Some(a) => json!({ "signed_in": true, "name": a.name, "apple_id": a.apple_id }),
                    None => json!({ "signed_in": false }),
                })
            }
            "store.purchases" => {
                p.only(&[])?;
                Ok(store_apps(&store::purchases()?))
            }
            "store.search" => {
                p.only(&["term", "country", "limit"])?;
                let limit = p.number("limit")?.unwrap_or(25).min(200) as u32;
                Ok(store_apps(&store::search(p.str("term")?, p.opt_str("country")?, limit)?))
            }
            "store.lookup" => {
                p.only(&["apps", "country"])?;
                let ids = p.read("apps", "a list of app numbers", |v| {
                    v.as_array()?.iter().map(Value::as_u64).collect::<Option<Vec<u64>>>()
                })?;
                Ok(store_apps(&store::lookup(&ids.unwrap_or_default(), p.opt_str("country")?)?))
            }
            "store.versions" => {
                p.only(&["app"])?;
                Ok(json!({ "versions": store::versions(p.str("app")?)? }))
            }
            "store.version" => {
                p.only(&["app", "version"])?;
                let (version, date) = store::version(p.str("app")?, p.str("version")?)?;
                Ok(json!({ "version": version, "released": date }))
            }
            "ipas.list" => {
                p.only(&[])?;
                let shelf = crate::ipas::shelf()?;
                let apps: Vec<Value> = shelf.ipas.iter().map(|a| object([
                    ("path", Some(json!(a.path))),
                    ("store_id", a.id.map(|i| json!(i))),
                    ("id", Some(json!(a.bundle_id))),
                    ("name", Some(json!(a.name))),
                    ("version", Some(json!(a.version))),
                    ("min_ios", a.min_ios.as_ref().map(|v| json!(v))),
                    ("size", Some(json!(a.size))),
                    ("processors", Some(json!(a.processors))),
                    ("encrypted", a.encrypted.map(|e| json!(e))),
                ])).collect();
                Ok(json!({ "folder": store::folder()?, "folders": shelf.folders, "missing": shelf.missing, "apps": apps }))
            }
            "ipas.icons" => {
                p.only(&["paths"])?;
                let paths = p.strings("paths")?.unwrap_or_default();
                let icons = bettertunes_core::par_map(&paths, |f| store::Ipa::icon(Path::new(f)).map(|i| base64(&i)));
                Ok(json!({ "icons": pictures(paths, icons) }))
            }
            "media.list" => {
                p.only(&["device", "kind"])?;
                let kind = p.str("kind")?;
                let known = ["video", "ringtone", "voice-memo", "photo", "book"];
                if !known.contains(&kind) {
                    return Err(ApiError::Params(format!("kind: one of {}", known.join(", "))));
                }
                let device = device(p.str("device")?)?;
                let mut albums = Vec::new();
                let items = match kind {
                    "video" => crate::ondevice::videos(&device)?,
                    "ringtone" => crate::tones::list(&mut crate::ondevice::afc_of(&device)?)?,
                    "voice-memo" => crate::media::memo_items(&device)?,
                    "book" => crate::books::items(&device)?,
                    _ => {
                        let (items, found) = crate::media::photo_items(&device)?;
                        albums = found;
                        items
                    }
                };
                let items: Vec<Value> = items.iter().map(|i| object([
                    ("id", Some(json!(i.id))),
                    ("name", Some(json!(i.name))),
                    ("by", i.by.as_ref().map(|v| json!(v))),
                    ("kind", i.kind.map(|v| json!(v))),
                    ("season", i.season.map(|v| json!(v))),
                    ("episode", i.episode.as_ref().map(|v| json!(v))),
                    ("path", i.path.as_ref().map(|v| json!(v))),
                    ("size", i.size.map(|v| json!(v))),
                    ("seconds", i.seconds.map(|v| json!(v))),
                    ("date", i.date.map(|v| json!(v))),
                    ("removable", Some(json!(i.removable))),
                ])).collect();
                let albums: Vec<Value> = albums.iter()
                    .map(|(name, synced, count)| json!({ "name": name, "synced": synced, "count": count }))
                    .collect();
                Ok(json!({ "items": items, "albums": albums }))
            }
            "media.thumbnails" => {
                p.only(&["device", "paths"])?;
                let paths = p.strings("paths")?.unwrap_or_default();
                let mut afc = crate::ondevice::afc_of(&device(p.str("device")?)?)?;
                let small: Vec<_> = paths.iter().map(|f| crate::ondevice::thumbnail(&mut afc, f).map(|i| base64(&i))).collect();
                Ok(json!({ "icons": pictures(paths, small) }))
            }
            "files.list" => {
                p.only(&["device", "path", "root", "app"])?;
                let root = p.bool("root")?.unwrap_or(false);
                let app = p.opt_str("app")?;
                if root && app.is_some() {
                    return Err(ApiError::Params("root and app don't go together".into()));
                }
                let path = p.opt_str("path")?.unwrap_or("");
                let (dir, entries) =
                    crate::files::list_dir(&device(p.str("device")?)?, root, app, path)?;
                let entries: Vec<Value> = entries
                    .into_iter()
                    .map(|e| {
                        object([
                            ("name", Some(json!(e.name))),
                            ("folder", Some(json!(e.is_dir))),
                            ("link", e.is_link.then_some(json!(true))),
                            ("size", (!e.is_dir).then(|| json!(e.size))),
                            ("modified", e.modified.map(|m| json!(m))),
                        ])
                    })
                    .collect();
                Ok(json!({ "path": dir, "entries": entries }))
            }
            "library.info" => self.library_info(),
            "library.reload" => {
                *self.library.lock().unwrap() = None;
                self.library_info()
            }
            "library.tracks" => {
                p.only(&["offset", "limit"])?;
                let lib = self.library()?;
                let offset = p.number("offset")?.unwrap_or(0) as usize;
                let limit = p.number("limit")?.map_or(usize::MAX, |n| n as usize);
                let tracks: Vec<Value> =
                    lib.lib.tracks.iter().skip(offset).take(limit).map(track).collect();
                Ok(json!({ "total": lib.lib.tracks.len(), "tracks": tracks }))
            }
            "library.playlists" => {
                let lib = self.library()?;
                let playlists: Vec<Value> = lib
                    .lib
                    .playlists
                    .iter()
                    .filter(|p| p.is_user())
                    .map(|p| {
                        object([
                            ("id", p.persistent_id.map(|id| json!(hex(id)))),
                            ("name", Some(json!(p.name))),
                            ("smart", Some(json!(p.is_smart))),
                            (
                                "tracks",
                                Some(p.track_ids.iter().map(|&id| hex(id)).collect()),
                            ),
                        ])
                    })
                    .collect();
                Ok(json!({ "playlists": playlists }))
            }
            "library.artwork" => {
                p.only(&["track", "size"])?;
                let size = p.number("size")?.unwrap_or(0).min(4096) as u32;
                self.artwork(p.str("track")?, size)
            }
            "profile.list" => {
                let all = Profile::all().map_err(fail)?;
                Ok(json!({ "profiles": all.iter().map(|p| self.profile_json(p)).collect::<Vec<_>>() }))
            }
            "profile.get" => {
                p.only(&["device"])?;
                Ok(self.profile_json(&find_profile(p.str("device")?)?))
            }
            "profile.set" => {
                let _one = PROFILES.lock().unwrap_or_else(|e| e.into_inner());
                let mut profile = find_profile(p.str("device")?)?;
                change_profile(&mut profile, params, &["device"])?;
                profile.save().map_err(fail)?;
                Ok(self.profile_json(&profile))
            }
            "plan.get" => self.plan(params),
            "backups.list" => backups(),
            "settings.get" => settings(),
            _ => Err(ApiError::NoMethod),
        }
    }

    fn library(&self) -> Result<Arc<Opened>, ApiError> {
        let mut held = self.library.lock().unwrap();
        if let Some(l) = held.as_ref() {
            return Ok(l.clone());
        }
        // Why it didn't open is said through the host.
        let (lib, path) = crate::library::open_library(self.library_path.clone())
            .ok_or_else(|| ApiError::Failed("the library can't be opened".into()))?;
        let by_id = lib.tracks.iter().enumerate().map(|(i, t)| (t.persistent_id, i)).collect();
        let opened = Arc::new(Opened { lib, path, by_id });
        *held = Some(opened.clone());
        Ok(opened)
    }

    /// A profile, with its playlists' IDs as they are in the library that's
    /// open, if it is by now.
    fn profile_json(&self, p: &Profile) -> Value {
        let mut p = p.clone();
        if let Some(l) = self.library.try_lock().ok().and_then(|l| l.clone()) {
            p.selection.relink(&l.lib);
        }
        profile_json(&p)
    }

    fn library_info(&self) -> Reply {
        let lib = self.library()?;
        let server = crate::navidrome::is_server_library(&lib.lib);
        Ok(json!({
            "path": lib.path,
            "source": if server { "navidrome" } else { "file" },
            "tracks": lib.lib.tracks.len(),
            "playlists": lib.lib.playlists.iter().filter(|p| p.is_user()).count(),
            "conversions": Conversion::all().iter()
                .map(|c| json!({ "id": c.id(), "name": c.name() }))
                .collect::<Vec<_>>(),
        }))
    }

    /// The cover of a track: embedded, else iTunes' own, else the server's.
    fn artwork(&self, id: &str, size: u32) -> Reply {
        let lib = self.library()?;
        let id = u64::from_str_radix(id, 16)
            .map_err(|_| ApiError::Params("track: not a track ID".into()))?;
        let t = lib
            .by_id
            .get(&id)
            .map(|&i| &lib.lib.tracks[i])
            .ok_or_else(|| ApiError::Failed("no such track in the library".into()))?;
        let file = t.location.as_ref().map(|l| remap(Vec::new()).apply(l));
        let bytes = file
            .as_deref()
            .and_then(artwork::extract)
            .or_else(|| {
                let kept = std::fs::read(artwork::server_cover(file.as_deref()?)).ok()?;
                (!kept.is_empty()).then_some(kept)
            })
            .or_else(|| {
                artwork::from_itunes_cache(&crate::push::itunes_artwork_dir()?, id)
            })
            .or_else(|| {
                let remote = t.remote_id.as_deref()?;
                let server = profile::Settings::load().ok()?.navidrome?;
                server.cover(remote, if size == 0 { 1200 } else { size })
            });
        let Some(mut bytes) = bytes else {
            return Ok(Value::Null);
        };
        if size > 0 {
            if let Ok(image) = image::load_from_memory(&bytes) {
                if image.width() > size || image.height() > size {
                    let mut small = std::io::Cursor::new(Vec::new());
                    let image = image.thumbnail(size, size).into_rgb8();
                    if image.write_to(&mut small, image::ImageFormat::Jpeg).is_ok() {
                        bytes = small.into_inner();
                    }
                }
            }
        }
        let mime = if bytes.starts_with(b"\x89PNG") { "image/png" } else { "image/jpeg" };
        Ok(json!({
            "mime": mime,
            "data": base64(&bytes),
        }))
    }

    /// What a sync would put on the device and whether it fits, with the
    /// saved settings or with others being tried out.
    fn plan(&self, params: &Value) -> Reply {
        let p = Params(params);
        let mut profile = find_profile(p.str("device")?)?;
        let check = p.bool("check_files")?.unwrap_or(false);
        change_profile(&mut profile, params, &["device", "check_files"])?;
        let opened = self.library()?;
        let with_videos;
        let lib = if profile.selection.videos.is_empty() {
            &opened.lib
        } else {
            let mut l = opened.lib.clone();
            crate::sync::add_videos(&mut l, &profile.selection.videos, &profile.selection.video_kinds);
            with_videos = l;
            &with_videos
        };
        let remap = remap(Vec::new());
        let mut plan = sync::plan(lib, &profile.selection, profile.conversion, &remap, check);
        if let Ok(cache) = profile::cache_dir() {
            transcode::use_prepared_sizes(&mut plan, &cache, profile.video_target());
        }
        let bytes = plan.total_size();
        let room = profile.room_for_music();
        let mut skipped: BTreeMap<&str, usize> = BTreeMap::new();
        for (_, why) in &plan.skipped {
            *skipped.entry(why.describe()).or_default() += 1;
        }
        let videos = plan.videos().count();
        Ok(object([
            ("songs", Some(json!(plan.items.len() - videos))),
            ("videos", Some(json!(videos))),
            ("voice_memos", Some(json!(plan.memos.len()))),
            ("ringtones", Some(json!(plan.ringtones.len()))),
            ("playlists", Some(json!(plan.playlists.len()))),
            ("bytes", Some(json!(bytes))),
            ("converted", Some(json!(plan.converted().count()))),
            ("converted_bytes", Some(json!(plan.converted().map(|i| i.size).sum::<u64>()))),
            ("room", room.map(|r| json!(r))),
            ("fits", room.map(|r| json!(bytes <= r))),
            ("replaces_music", Some(json!(profile.replaces_music()))),
            (
                "skipped",
                Some(skipped.iter().map(|(why, n)| json!({ "reason": why, "count": n })).collect()),
            ),
            (
                "missing_playlists",
                Some(plan.missing_playlists.iter().map(|r| json!(r.name)).collect()),
            ),
            (
                "selection_text",
                Some(json!(crate::sync::describe_selection(&profile.selection))),
            ),
        ]))
    }
}

fn fail(e: impl std::fmt::Display) -> ApiError {
    ApiError::Failed(e.to_string())
}

fn hex(id: u64) -> String {
    format!("{id:016X}")
}

/// A JSON object of the values there are.
fn object<const N: usize>(fields: [(&str, Option<Value>); N]) -> Value {
    Value::Object(
        fields
            .into_iter()
            .filter_map(|(k, v)| Some((k.to_owned(), v?)))
            .collect(),
    )
}

/// Reads parameters, saying what's wrong with them.
struct Params<'a>(&'a Value);

impl<'a> Params<'a> {
    fn get(&self, key: &str) -> Option<&'a Value> {
        self.0.get(key).filter(|v| !v.is_null())
    }

    fn read<T>(
        &self,
        key: &str,
        what: &str,
        f: impl FnOnce(&'a Value) -> Option<T>,
    ) -> Result<Option<T>, ApiError> {
        match self.get(key) {
            None => Ok(None),
            Some(v) => f(v)
                .map(Some)
                .ok_or_else(|| ApiError::Params(format!("{key}: expected {what}"))),
        }
    }

    fn opt_str(&self, key: &str) -> Result<Option<&'a str>, ApiError> {
        self.read(key, "text", Value::as_str)
    }

    /// Text that has to be there, and not be empty.
    fn str(&self, key: &str) -> Result<&'a str, ApiError> {
        self.opt_str(key)?
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ApiError::Params(format!("{key} is missing")))
    }

    fn bool(&self, key: &str) -> Result<Option<bool>, ApiError> {
        self.read(key, "true or false", Value::as_bool)
    }

    fn number(&self, key: &str) -> Result<Option<u64>, ApiError> {
        self.read(key, "a whole number", Value::as_u64)
    }

    fn strings(&self, key: &str) -> Result<Option<Vec<String>>, ApiError> {
        self.read(key, "a list of text", |v| {
            v.as_array()?.iter().map(|s| s.as_str().map(str::to_owned)).collect()
        })
    }

    /// Refuses names that aren't known, so a typing mistake isn't passed
    /// over in silence.
    fn only(&self, known: &[&str]) -> Result<(), ApiError> {
        let extra = self.0.as_object().and_then(|o| o.keys().find(|k| !known.contains(&k.as_str())));
        match extra {
            Some(k) => Err(ApiError::Params(format!("{k}: no such parameter"))),
            None => Ok(()),
        }
    }
}

/// The connected device with exactly this ID.
fn device(id: &str) -> Result<Device, ApiError> {
    crate::device::pick(Some(id))
        .filter(|d| d.udid == id)
        .ok_or_else(|| ApiError::Failed("the device isn't connected".into()))
}

/// Everything connected: iPhones, iPads and iPod touches, then iPods
/// mounted as disks.
pub fn devices(problems: &mut Vec<String>) -> Vec<Value> {
    let mut list = Vec::new();
    for d in find_devices(|e| problems.push(e.to_string())) {
        let session = d.session();
        let paired = session.is_ok();
        let mut lockdown = session.or_else(|_| bettertunes_device::lockdown::Lockdown::connect(&d)).ok();
        let mut value = |key: &str| {
            let v = lockdown.as_mut()?.get_value(key).ok().flatten()?;
            v.as_string()
                .map(str::to_owned)
                .or_else(|| v.as_unsigned_integer().map(|n| n.to_string()))
        };
        let product = value("ProductType");
        let model = product
            .as_deref()
            .map(|p| model_name(p).unwrap_or(p).to_owned())
            .or_else(|| value("DeviceClass"));
        let name = value("DeviceName");
        let version = value("ProductVersion");
        let identifiers = paired.then(|| {
            crate::identifiers::connected(&d.udid, || crate::identifiers::Identifiers {
                serial: value("SerialNumber"),
                imei: value("InternationalMobileEquipmentIdentity"),
                meid: value("MobileEquipmentIdentifier"),
                ecid: value("UniqueChipID").and_then(|v| v.parse().ok()),
            })
        });
        list.push(object([
            ("id", Some(json!(d.udid))),
            ("kind", Some(json!("ios"))),
            ("name", name.map(|v| json!(v))),
            ("model", model.map(|v| json!(v))),
            ("product", product.map(|v| json!(v))),
            ("version", version.map(|v| json!(v))),
            ("connection", Some(json!(if d.is_wifi() { "wifi" } else { "usb" }))),
            ("paired", Some(json!(paired))),
            ("identifiers", Some(identifiers.unwrap_or_else(|| crate::identifiers::known(&d.udid)))),
        ]));
    }
    for pod in ipod::find() {
        list.push(object([
            ("id", Some(json!(pod.id()))),
            ("kind", Some(json!("ipod"))),
            ("name", Some(json!(pod.name()))),
            (
                "model",
                Some(json!(match &pod.model_number {
                    Some(n) => format!("iPod ({n})"),
                    None => "iPod".into(),
                })),
            ),
            ("connection", Some(json!("disk"))),
            ("mounted_at", Some(json!(pod.mount_point))),
            ("paired", Some(json!(true))),
            ("identifiers", Some(crate::identifiers::known(&pod.id()))),
        ]));
    }
    list
}

/// Reads how full the device is, and keeps it in its profile (if it has
/// one) for planning while it's away.
fn device_storage(id: &str) -> Reply {
    let (total, free, music) = match ipod::find().into_iter().find(|p| p.id() == id) {
        Some(pod) => pod.storage().map_err(fail)?,
        None => device(id)?.storage().map_err(fail)?,
    };
    let storage = Storage { total, free, music };
    let _one = PROFILES.lock().unwrap_or_else(|e| e.into_inner());
    if let Ok(Some(mut p)) = Profile::load(id) {
        p.storage = Some(storage);
        p.save().map_err(fail)?;
    }
    Ok(storage_json(&storage))
}

fn storage_json(s: &Storage) -> Value {
    json!({ "total": s.total, "free": s.free, "music": s.music })
}

fn base64(data: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(data)
}

/// Pictures by what they're of, without those there's none for.
fn pictures(of: Vec<String>, data: Vec<Option<String>>) -> Value {
    of.into_iter().zip(data).filter_map(|(k, d)| Some((k, json!(d?)))).collect::<serde_json::Map<_, _>>().into()
}

fn store_apps(apps: &[store::App]) -> Value {
    let text = |v: &Option<String>| v.as_ref().map(|v| json!(v));
    let apps: Vec<Value> = apps.iter().map(|a| object([
        ("store_id", Some(json!(a.id))),
        ("id", Some(json!(a.bundle_id))),
        ("name", Some(json!(a.name))),
        ("version", Some(json!(a.version))),
        ("price", text(&a.price)),
        ("seller", text(&a.seller)),
        ("min_ios", text(&a.min_ios)),
        ("size", a.size.map(|s| json!(s))),
        ("icon", text(&a.icon)),
        ("purchased", text(&a.purchased)),
    ])).collect();
    json!({ "apps": apps })
}

fn apps(device: &Device, system: bool) -> Reply {
    let list = Installer::connect(device).and_then(|mut i| i.list(system)).map_err(fail)?;
    let list: Vec<Value> = list
        .iter()
        .map(|a| {
            object([
                ("id", Some(json!(a.id))),
                ("name", Some(json!(a.name))),
                ("version", Some(json!(a.version))),
                ("system", Some(json!(a.kind == "System"))),
                ("file_sharing", Some(json!(a.file_sharing))),
                ("size", a.size.map(|s| json!(s))),
                ("data_size", a.data_size.map(|s| json!(s))),
            ])
        })
        .collect();
    Ok(json!({ "apps": list }))
}

fn track(t: &Track) -> Value {
    fn text(v: &Option<String>) -> Option<Value> {
        v.as_ref().map(|v| json!(v))
    }
    object([
        ("id", Some(json!(hex(t.persistent_id)))),
        ("title", text(&t.title)),
        ("artist", text(&t.artist)),
        ("album", text(&t.album)),
        ("album_artist", text(&t.album_artist)),
        ("genre", text(&t.genre)),
        ("track", t.track_number.map(|v| json!(v))),
        ("disc", t.disc_number.map(|v| json!(v))),
        ("year", t.year.map(|v| json!(v))),
        ("duration_ms", t.duration_ms.map(|v| json!(v))),
        ("size", t.size.map(|v| json!(v))),
        ("bit_rate", t.bit_rate.map(|v| json!(v))),
        ("format", text(&t.kind)),
        ("kind", Some(json!(t.media))),
        ("video", t.video_kind.map(|v| json!(v))),
        ("play_count", (t.play_count > 0).then(|| json!(t.play_count))),
        ("rating", t.rating.map(|v| json!(v))),
        // Cloud-only tracks can't be synced; a server's are downloaded.
        ("syncable", Some(json!(t.location.is_some()))),
    ])
}

/// The settings saved for a device, or fresh ones if it's connected and
/// was never set up.
fn find_profile(id: &str) -> Result<Profile, ApiError> {
    if let Some(p) = Profile::load(id).map_err(fail)? {
        return Ok(p);
    }
    crate::sync::resolve(Some(id), true)
        .filter(|p| p.id == id)
        .ok_or_else(|| ApiError::Failed("the device isn't connected and was never set up".into()))
}

fn profile_json(p: &Profile) -> Value {
    let s = &p.selection;
    object([
        ("device", Some(json!(p.id))),
        ("name", Some(json!(p.name))),
        ("model", Some(json!(p.model))),
        ("identifiers", Some(crate::identifiers::known(&p.id))),
        ("storage", p.storage.as_ref().map(storage_json)),
        ("remove_others", Some(json!(p.remove_others))),
        ("replaces_music", Some(json!(p.replaces_music()))),
        ("take_off", (!p.take_off.is_empty()).then(|| json!(p.take_off.iter().map(|&i| hex(i)).collect::<Vec<_>>()))),
        (
            "conversion",
            Some(json!(p.conversion.id())),
        ),
        (
            "selection",
            Some(json!({
                "everything": s.everything,
                "playlists": s.playlists.iter().map(|r| object([
                    ("id", r.persistent_id.as_ref().map(|i| json!(i))),
                    ("name", Some(json!(r.name))),
                ])).collect::<Vec<_>>(),
                "artists": s.artists,
                "albums": s.albums.iter().map(|a| object([
                    ("album", Some(json!(a.album))),
                    ("artist", a.artist.as_ref().map(|a| json!(a))),
                ])).collect::<Vec<_>>(),
                "genres": s.genres,
                "kinds": s.kinds,
                "videos": s.videos,
                "video_kinds": s.video_kinds,
            })),
        ),
    ])
}

/// Changes what `params` names and leaves the rest as it is.
fn change_profile(profile: &mut Profile, params: &Value, others: &[&str]) -> Result<(), ApiError> {
    let p = Params(params);
    let mut known = vec!["selection", "conversion", "remove_others"];
    known.extend(others);
    p.only(&known)?;
    if let Some(on) = p.bool("remove_others")? {
        profile.remove_others = on;
    }
    let conversion = |v: &'_ Value| v.as_str().and_then(Conversion::parse);
    if let Some(c) = p.read("conversion", "an id from library.info's conversions", conversion)? {
        profile.conversion = c;
    }
    if let Some(s) = p.read("selection", "an object", |v| v.is_object().then_some(v))? {
        change_selection(&mut profile.selection, s)?;
    }
    Ok(())
}

fn change_selection(sel: &mut Selection, v: &Value) -> Result<(), ApiError> {
    let p = Params(v);
    p.only(&[
        "everything", "playlists", "artists", "albums", "genres", "kinds", "videos", "video_kinds",
    ])?;
    if let Some(all) = p.bool("everything")? {
        sel.everything = all;
    }
    let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).map(str::to_owned);
    if let Some(list) = p.read("playlists", "a list of {id, name}", |v| {
        v.as_array()?
            .iter()
            .map(|v| Some(PlaylistRef { persistent_id: text(v, "id"), name: text(v, "name")? }))
            .collect()
    })? {
        sel.playlists = list;
    }
    if let Some(list) = p.read("albums", "a list of {album, artist}", |v| {
        v.as_array()?
            .iter()
            .map(|v| Some(AlbumRef { album: text(v, "album")?, artist: text(v, "artist") }))
            .collect()
    })? {
        sel.albums = list;
    }
    if let Some(list) = p.strings("artists")? {
        sel.artists = list;
    }
    if let Some(list) = p.strings("genres")? {
        sel.genres = list;
    }
    if let Some(list) = p.read("kinds", "a list of podcast, audiobook, voice-memo, ringtone", |v| {
        v.as_array()?
            .iter()
            .map(|k| MediaKind::parse(k.as_str()?).filter(|k| *k != MediaKind::Music))
            .collect()
    })? {
        sel.kinds = list;
    }
    if let Some(list) = p.strings("videos")? {
        if let Some(bad) = list.iter().find(|f| !Path::new(f).is_absolute()) {
            return Err(ApiError::Params(format!("videos: {bad:?} isn't a full path")));
        }
        sel.videos = list.into_iter().map(PathBuf::from).collect();
        let videos = &sel.videos;
        sel.video_kinds.retain(|p, _| videos.contains(p));
    }
    if let Some(kinds) = p.read(
        "video_kinds",
        "paths with movie, tv-show, music-video or home-video",
        |v| {
            v.as_object()?
                .iter()
                .map(|(path, k)| Some((PathBuf::from(path), VideoKind::parse(k.as_str()?)?)))
                .collect()
        },
    )? {
        sel.video_kinds = kinds;
    }
    Ok(())
}

/// The backups in betterTunes' folder: full ones (iTunes' format, one per
/// device) and folders of parts, newest first.
/// The settings for every device; `bt settings`, `library`, `watch` and
/// `photos auto` change them.
fn settings() -> Reply {
    let s = profile::Settings::load().map_err(fail)?;
    Ok(json!({
        "fast_transfers": s.fast_transfers.unwrap_or(true),
        "server_conversion": s.server_conversion.unwrap_or(true),
        "apple_backup": s.apple_backup.unwrap_or(true),
        "remap": s.remap.iter().map(|m| json!({ "from": m.from, "to": m.to })).collect::<Vec<_>>(),
        "photo_folders": s.photo_folders,
        "watch_at_login": crate::watch::at_login(),
    }))
}

fn backups() -> Reply {
    let base = profile::data_dir().map_err(fail)?.join("backups");
    let folders = |dir: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect()
    };
    let name = |p: &Path| p.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let modified = |p: &Path| {
        let t = p.metadata().ok()?.modified().ok()?;
        t.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_secs())
    };
    let known: BTreeMap<String, String> = Profile::all()
        .unwrap_or_default()
        .into_iter()
        .map(|p| (p.id, p.name))
        .collect();
    let mut found: Vec<(u64, Value)> = Vec::new();
    for dir in folders(&base.join("full")) {
        let id = name(&dir);
        let Ok(info) = plist::from_file::<_, plist::Dictionary>(dir.join("Info.plist")) else {
            continue;
        };
        let text = |k: &str| info.get(k).and_then(|v| v.as_string()).map(|v| json!(v));
        let made = info
            .get("Last Backup Date")
            .and_then(|v| v.as_date())
            .and_then(|d| {
                let t: std::time::SystemTime = d.into();
                t.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_secs())
            })
            .or_else(|| modified(&dir))
            .unwrap_or(0);
        found.push((
            made,
            object([
                ("kind", Some(json!("full"))),
                ("path", Some(json!(dir))),
                ("name", text("Device Name")),
                ("product", text("Product Type")),
                ("version", text("Product Version")),
                ("device", Some(json!(id))),
                ("made", Some(json!(made))),
            ]),
        ));
    }
    for device_dir in folders(&base) {
        let id = name(&device_dir);
        if id == "full" || id == "contacts-calendars" || id == "before-restore" {
            continue;
        }
        for dir in folders(&device_dir) {
            let mut parts = std::collections::BTreeSet::new();
            for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                // "contacts.vcf" is the contacts.
                let part = n.split('.').next().unwrap_or(&n);
                if crate::backupall::PARTS.iter().any(|(p, _)| *p == part) {
                    parts.insert(part.to_owned());
                }
            }
            if parts.is_empty() {
                continue;
            }
            let made = modified(&dir).unwrap_or(0);
            found.push((
                made,
                object([
                    ("kind", Some(json!("parts"))),
                    ("path", Some(json!(dir))),
                    ("name", known.get(&id).map(|n| json!(n))),
                    ("device", Some(json!(id))),
                    ("parts", Some(json!(parts))),
                    ("made", Some(json!(made))),
                ]),
            ));
        }
    }
    found.sort_by_key(|(made, _)| std::cmp::Reverse(*made));
    Ok(json!({ "backups": found.into_iter().map(|(_, b)| b).collect::<Vec<_>>() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_only_what_is_named() {
        let mut p = Profile {
            id: "x".into(),
            remove_others: true,
            selection: Selection {
                genres: vec!["Pop".into()],
                videos: vec!["/v/Some Show".into()],
                ..Selection::default()
            },
            ..Profile::default()
        };
        let change = json!({
            "device": "x",
            "conversion": "aac-256",
            "selection": {
                "playlists": [{ "id": "00000000000000AB", "name": "Some List" }],
                "albums": [{ "album": "Some Album" }],
                "kinds": ["podcast"],
            }
        });
        change_profile(&mut p, &change, &["device"]).unwrap();
        assert!(p.remove_others);
        assert_eq!(p.conversion, Conversion::Aac { kbps: 256 });
        assert_eq!(p.selection.genres, ["Pop"]);
        assert_eq!(p.selection.videos.len(), 1);
        assert_eq!(p.selection.playlists[0].name, "Some List");
        assert!(p.selection.kinds.contains(&MediaKind::Podcast));
        // What it says about itself can be sent back as it is.
        let said = profile_json(&p);
        let mut again = p.clone();
        again.selection = Selection::default();
        change_profile(&mut again, &json!({ "selection": said["selection"] }), &[]).unwrap();
        assert_eq!(again, p);
    }

    #[test]
    fn refuses_mistakes() {
        let mut p = Profile::default();
        for bad in [
            json!({ "conversion": "aac-100" }),
            json!({ "removeOthers": true }),
            json!({ "selection": { "artist": ["x"] } }),
            json!({ "selection": { "kinds": ["music"] } }),
            json!({ "selection": { "videos": ["relative/path"] } }),
        ] {
            assert!(
                matches!(change_profile(&mut p, &bad, &[]), Err(ApiError::Params(_))),
                "{bad}"
            );
        }
        let api = Api::default();
        assert_eq!(api.call("nothing", &Value::Null), Err(ApiError::NoMethod));
        assert!(matches!(api.call("device.info", &json!({ "device": "" })), Err(ApiError::Params(_))));
    }
}
