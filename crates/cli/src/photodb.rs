//! Synced photos on iPhone OS 1.x, as iTunes 7 put them: thumbnails in the
//! sizes the device asks for (`ImageSpecifications` in its iTunes domain:
//! 640x480 full screen, 160x120, and cropped 79x79 and 55x55 squares) in
//! `/Photos/Thumbs/F<format>_<n>.ithmb`, described by `/Photos/Photo
//! Database`, with albums. The device has no camera: these are all the
//! photos it shows. A sync replaces the whole set.

use bettertunes_core::artwork::{self, Album, Format, Photo};
use bettertunes_device::afc::{self, Afc};
use bettertunes_device::Device;
use plist::Value;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

const DIR: &str = "/Photos";
const THUMBS: &str = "/Photos/Thumbs";
const DATABASE: &str = "/Photos/Photo Database";

/// Seconds from 1904 (the database's dates) to 1970.
const MAC_EPOCH: u64 = 2_082_844_800;

/// Whether this device keeps synced photos this way.
pub fn applies(device: &Device) -> bool {
    crate::apps::ios_major(device) == 1
}

/// A device's photo formats and whether each is cropped to fill.
fn formats(device: &Device) -> Vec<(Format, bool)> {
    let specs = device.session().ok().and_then(|mut l| {
        l.get_domain_value(Some("com.apple.mobile.iTunes"), Some("ImageSpecifications"))
            .ok()
            .flatten()
    });
    let parsed = specs.as_ref().map(parse_formats).unwrap_or_default();
    if parsed.is_empty() {
        // What an iPod touch on 1.1.2 asks for.
        [(3004, 55, 55, true, 4096), (3011, 79, 79, true, 1), (3008, 640, 480, false, 4096), (3009, 160, 120, false, 4096)]
            .into_iter()
            .map(|(id, width, height, crop, offset_alignment)| (format(id, width, height, offset_alignment), crop))
            .collect()
    } else {
        parsed
    }
}

fn format(id: u32, width: u32, height: u32, offset_alignment: u32) -> Format {
    Format {
        id,
        width,
        height,
        inset: 0,
        twiddled: false,
        background: [0, 0, 0, 255],
        row_alignment: 16,
        offset_alignment,
        rgb565: false,
    }
}

fn parse_formats(value: &Value) -> Vec<(Format, bool)> {
    let int = |d: &plist::Dictionary, k: &str| {
        d.get(k)
            .and_then(Value::as_unsigned_integer)
            .unwrap_or(0) as u32
    };
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_dictionary)
        .filter(|d| d.get("PixelFormat").and_then(Value::as_string) == Some("4C353535"))
        .map(|d| {
            let mut f = format(
                int(d, "FormatId"),
                int(d, "RenderWidth"),
                int(d, "RenderHeight"),
                int(d, "OffsetAlignment").max(1),
            );
            f.row_alignment = int(d, "RowBytesAlignment").max(1);
            let crop = d.get("Crop").and_then(Value::as_boolean).unwrap_or(false);
            (f, crop)
        })
        .filter(|(f, _)| f.id > 0 && f.width > 0 && f.height > 0)
        .collect()
}

fn is_photo(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ["jpg", "jpeg", "png"].contains(&e.to_ascii_lowercase().as_str()))
}

fn photos_in(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        let hidden = p
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with('.'));
        if hidden {
            continue;
        }
        if p.is_dir() {
            photos_in(&p, out);
        } else if is_photo(&p) {
            out.push(p);
        }
    }
}

/// Albums from the paths given: a folder is an album of the photos in it
/// (subfolders included); single files only go into the library.
fn albums_of(paths: &[PathBuf]) -> Vec<(Option<String>, Vec<PathBuf>)> {
    paths
        .iter()
        .map(|p| {
            if p.is_dir() {
                let mut files = Vec::new();
                photos_in(p, &mut files);
                let name = p
                    .canonicalize()
                    .ok()
                    .and_then(|c| c.file_name().map(|n| n.to_string_lossy().into_owned()))
                    .unwrap_or_else(|| "Photos".into());
                (Some(name), files)
            } else {
                (None, if is_photo(p) { vec![p.clone()] } else { Vec::new() })
            }
        })
        .collect()
}

fn open_photo(path: &Path) -> Result<image::DynamicImage, String> {
    use image::ImageDecoder;
    let fail = |e: image::ImageError| format!("{}: {e}", path.display());
    let reader = image::ImageReader::open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .with_guessed_format()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let mut decoder = reader.into_decoder().map_err(fail)?;
    let orientation = decoder.orientation().map_err(fail)?;
    let mut img = image::DynamicImage::from_decoder(decoder).map_err(fail)?;
    img.apply_orientation(orientation);
    Ok(img)
}

/// `bt photos sync`: replaces the device's synced photos with these
/// (nothing, with `clear`).
pub fn sync(
    device: &Device,
    paths: &[PathBuf],
    clear: bool,
    yes: bool,
    out: &mut impl Write,
) -> Result<(), String> {
    let fail = |e: &dyn std::fmt::Display| e.to_string();
    let albums = albums_of(paths);
    // The library holds each file once, in the order given.
    let mut library: Vec<PathBuf> = Vec::new();
    for (_, files) in &albums {
        for f in files {
            if !library.contains(f) {
                library.push(f.clone());
            }
        }
    }
    if library.is_empty() && !clear {
        return Err("no JPEG or PNG photos there (`--clear` takes the synced photos off)".into());
    }
    let named = albums.iter().filter(|(n, _)| n.is_some()).count();
    let prompt = if clear {
        "Take all synced photos off the device?".to_owned()
    } else {
        format!(
            "Replace the device's synced photos with {} photos{}?",
            library.len(),
            if named > 0 { format!(" in {named} albums") } else { String::new() }
        )
    };
    if !yes && !crate::device::ask(&prompt, true).map_err(|e| fail(&e))? {
        writeln!(out, "Nothing changed.").map_err(|e| fail(&e))?;
        return Ok(());
    }

    let formats = formats(device);
    let plain: Vec<Format> = formats.iter().map(|(f, _)| f.clone()).collect();
    let mut photos = Vec::new();
    let mut ids = Vec::new();
    let mut skipped = Vec::new();
    for (i, path) in library.iter().enumerate() {
        eprint!("\rPreparing photos: {}/{}\x1b[K", i + 1, library.len());
        let _ = io::stderr().flush();
        let img = match open_photo(path) {
            Ok(img) => img,
            Err(e) => {
                skipped.push(e);
                ids.push(None);
                continue;
            }
        };
        let meta = std::fs::metadata(path).ok();
        let date = meta
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| (d.as_secs() + MAC_EPOCH) as u32);
        let id = 100 + photos.len() as u32;
        ids.push(Some(id));
        photos.push(Photo {
            id,
            source_size: meta.map_or(0, |m| m.len() as u32),
            date,
            rendered: formats.iter().map(|(f, crop)| f.render_photo(&img, *crop)).collect(),
        });
    }
    if !library.is_empty() {
        eprintln!();
    }
    let id_of = |p: &PathBuf| library.iter().position(|l| l == p).and_then(|i| ids[i]);
    let mut db_albums = vec![Album {
        title: "Photo Library".into(),
        images: photos.iter().map(|p| p.id).collect(),
    }];
    for (name, files) in &albums {
        if let Some(name) = name {
            let images: Vec<u32> = files.iter().filter_map(id_of).collect();
            if !images.is_empty() {
                db_albums.push(Album { title: name.clone(), images });
            }
        }
    }
    let (db, files) = artwork::build_photos(&plain, &photos, &db_albums);
    let size: u64 = files.iter().map(|(_, d)| d.len() as u64).sum::<u64>() + db.len() as u64;

    let mut afc = Afc::new(device.start_service(afc::SERVICE).map_err(|e| fail(&e))?);
    let old: u64 = afc
        .read_dir(THUMBS)
        .unwrap_or_default()
        .iter()
        .filter(|n| n.ends_with(".ithmb"))
        .filter_map(|n| afc.file_info(&format!("{THUMBS}/{n}")).ok().flatten())
        .filter_map(|i| i.get("st_size").and_then(|s| s.parse::<u64>().ok()))
        .sum();
    let free: u64 = afc
        .device_info()
        .map_err(|e| fail(&e))?
        .get("FSFreeBytes")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if size > free + old {
        return Err(format!(
            "the photos need {:.1} MB and the device has {:.1} MB free",
            size as f64 / 1e6,
            (free + old) as f64 / 1e6
        ));
    }
    let lock = crate::push::begin(device, &mut afc).map_err(|e| fail(&e))?;
    let result = (|| -> bettertunes_device::Result<()> {
        afc.make_dir(DIR)?;
        afc.make_dir(THUMBS)?;
        // The database first, so a device never sees one pointing past
        // the thumbnails it has.
        let _ = afc.remove(DATABASE);
        for name in afc.read_dir(THUMBS)? {
            if name.ends_with(".ithmb") {
                afc.remove(&format!("{THUMBS}/{name}"))?;
            }
        }
        if !clear {
            for (i, (name, data)) in files.iter().enumerate() {
                eprint!("\rCopying thumbnails: {}/{}\x1b[K", i + 1, files.len());
                let _ = io::stderr().flush();
                afc.write_file(&format!("{THUMBS}/{name}"), &data[..])?;
            }
            eprintln!();
            afc.write_file(DATABASE, &db[..])?;
        }
        Ok(())
    })();
    let _ = crate::push::end(device, &mut afc, lock);
    result.map_err(|e| fail(&e))?;
    for e in &skipped {
        writeln!(out, "Skipped {e}").map_err(|e| fail(&e))?;
    }
    if clear {
        writeln!(out, "Synced photos taken off.").map_err(|e| fail(&e))?;
    } else {
        writeln!(
            out,
            "Synced {} photos in {} albums ({:.1} MB).",
            photos.len(),
            db_albums.len() - 1,
            size as f64 / 1e6
        )
        .map_err(|e| fail(&e))?;
    }
    Ok(())
}

/// The albums of the device's synced photos: title and photo count.
pub fn albums(afc: &mut Afc) -> Result<Vec<(String, usize)>, String> {
    let db = match afc.read_file(DATABASE) {
        Ok(db) => db,
        Err(_) => return Ok(Vec::new()),
    };
    Ok(read_albums(&db))
}

/// Album titles and sizes from a Photo Database.
fn read_albums(db: &[u8]) -> Vec<(String, usize)> {
    let u32_at = |at: usize| {
        db.get(at..at + 4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize)
    };
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(pos) = db[at..].windows(4).position(|w| w == b"mhba") {
        let start = at + pos;
        let (Some(header), Some(count)) = (u32_at(start + 4), u32_at(start + 16)) else {
            break;
        };
        let m = start + header;
        let title = (db.get(m..m + 4) == Some(b"mhod"))
            .then(|| {
                let len = u32_at(m + 24)?;
                let text = db.get(m + 36..m + 36 + len)?;
                Some(if db.get(m + 28) == Some(&2) {
                    let units: Vec<u16> = text
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|c| u16::from_le_bytes(*c))
                        .collect();
                    String::from_utf16_lossy(&units)
                } else {
                    String::from_utf8_lossy(text).into_owned()
                })
            })
            .flatten()
            .unwrap_or_default();
        out.push((title, count));
        at = start + 4;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_formats_and_albums_back() {
        let mut spec = plist::Dictionary::new();
        spec.insert("FormatId".into(), Value::Integer(3011.into()));
        spec.insert("RenderWidth".into(), Value::Integer(79.into()));
        spec.insert("RenderHeight".into(), Value::Integer(79.into()));
        spec.insert("RowBytesAlignment".into(), Value::Integer(16.into()));
        spec.insert("PixelFormat".into(), "4C353535".into());
        spec.insert("Crop".into(), true.into());
        let list = Value::Array(vec!["3011".into(), Value::Dictionary(spec)]);
        let parsed = parse_formats(&list);
        assert_eq!(parsed.len(), 1);
        assert!(parsed[0].1);
        assert_eq!((parsed[0].0.width, parsed[0].0.offset_alignment), (79, 1));

        let f = parsed[0].0.clone();
        let img = image::DynamicImage::new_rgb8(10, 10);
        let photo = Photo { id: 100, source_size: 1, date: 0, rendered: vec![f.render_photo(&img, true)] };
        let albums = [
            Album { title: "Photo Library".into(), images: vec![100] },
            Album { title: "Zakopane ✮".into(), images: vec![100] },
        ];
        let (db, _) = artwork::build_photos(&[f], &[photo], &albums);
        assert_eq!(
            read_albums(&db),
            [("Photo Library".to_owned(), 1), ("Zakopane ✮".to_owned(), 1)]
        );
    }
}
