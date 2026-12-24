//! Cover art for iPods and iPhone OS devices: taken from the song files,
//! rendered in each size the device asks for, and described by an ArtworkDB.
//!
//! Each format's images go one after another into `F<format>_1.ithmb`, each
//! starting on the format's offset alignment (4096 on the iPod touch). Pixels
//! are 16-bit little-endian RGB555 with the top bit set. Formats with
//! "PixelOrder 1" (the Cover Flow sizes) are stored twiddled, in Morton
//! order with the y bit first, as the PowerVR GPU reads textures, and keep a
//! border ("inset") around the picture.
//!
//! The ArtworkDB mirrors the iTunesDB's record style:
//!
//! ```text
//! mhfd                         (header 132)
//!   mhsd 1  mhli               image list
//!     mhii                     one per image: ID, song dbid, original size
//!       mhod 2  mhni           one per format: offset, size, padding, w, h
//!         mhod 3               ithmb file name, ":F3005_1.ithmb"
//!                              (":Thumbs:F3008_1.ithmb" for photos)
//!   mhsd 2  mhla               albums (empty for covers)
//!     mhba                     photos: title (mhod 1), then one mhia per image
//!   mhsd 3  mhlf               files
//!     mhif                     one per format: image size
//! ```
//!
//! Tracks point at their image from the iTunesDB (mhit: has-artwork flag,
//! image ID, original size).

use image::imageops::{self, FilterType};
use image::{DynamicImage, Rgba, RgbaImage};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// A short fingerprint of a file's contents (hex SHA-1), to tell whether a
/// file already on a device needs sending again.
pub fn fingerprint(data: &[u8]) -> String {
    use sha1::{Digest, Sha1};
    Sha1::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Where a server's cover for the song at `song` is kept: next to it, as
/// `<file>.cover`. An empty file means the server has none.
pub fn server_cover(song: &Path) -> PathBuf {
    let mut name = song.as_os_str().to_owned();
    name.push(".cover");
    PathBuf::from(name)
}

/// One image size a device wants.
#[derive(Debug, Clone, PartialEq)]
pub struct Format {
    pub id: u32,
    pub width: u32,
    pub height: u32,
    /// Border around the picture, in pixels.
    pub inset: u32,
    /// Morton order instead of rows.
    pub twiddled: bool,
    /// Fills the space a non-square cover leaves, RGBA.
    pub background: [u8; 4],
    pub row_alignment: u32,
    pub offset_alignment: u32,
    /// RGB565 pixels (classic iPods) instead of RGB555.
    pub rgb565: bool,
}

impl Format {
    fn stride(&self) -> u32 {
        (self.width * 2).next_multiple_of(self.row_alignment.max(1))
    }

    /// Bytes of one image.
    pub fn image_size(&self) -> u32 {
        if self.twiddled {
            self.width * self.height * 2
        } else {
            self.stride() * self.height
        }
    }

    /// Bytes from one image's start to the next.
    fn slot(&self) -> u32 {
        self.image_size()
            .next_multiple_of(self.offset_alignment.max(1))
    }

    pub fn file_name(&self) -> String {
        self.file_name_at(1)
    }

    /// The name of the format's `index`th ithmb file.
    pub fn file_name_at(&self, index: u32) -> String {
        format!("F{}_{index}.ithmb", self.id)
    }

    /// The video iPod's (5th generation) two cover sizes.
    pub fn video_ipod() -> [Format; 2] {
        let format = |id, size| Format {
            id,
            width: size,
            height: size,
            inset: 0,
            twiddled: false,
            background: [0, 0, 0, 255],
            row_alignment: 1,
            offset_alignment: 1,
            rgb565: true,
        };
        [format(1028, 100), format(1029, 200)]
    }

    /// Renders `cover` to this format's pixels.
    pub fn render(&self, cover: &DynamicImage) -> Vec<u8> {
        let (w, h) = (self.width, self.height);
        let (inner_w, inner_h) = (w - 2 * self.inset, h - 2 * self.inset);
        let fitted = cover
            .resize(inner_w, inner_h, FilterType::Triangle)
            .to_rgba8();
        let mut canvas = RgbaImage::from_pixel(w, h, Rgba(self.background));
        let x = self.inset + (inner_w - fitted.width()) / 2;
        let y = self.inset + (inner_h - fitted.height()) / 2;
        imageops::overlay(&mut canvas, &fitted, i64::from(x), i64::from(y));
        self.pack(&canvas)
    }

    /// Renders a photo: filling the format, cropped, or (`crop` false)
    /// whole inside it with black around. Returns the pixels and the
    /// picture's size inside them.
    pub fn render_photo(&self, photo: &DynamicImage, crop: bool) -> (Vec<u8>, u32, u32) {
        let (w, h) = (self.width, self.height);
        let fitted = if crop {
            photo.resize_to_fill(w, h, FilterType::Triangle).to_rgba8()
        } else {
            photo.resize(w, h, FilterType::Triangle).to_rgba8()
        };
        let mut canvas = RgbaImage::from_pixel(w, h, Rgba([0, 0, 0, 255]));
        let (fw, fh) = (fitted.width(), fitted.height());
        imageops::overlay(&mut canvas, &fitted, i64::from((w - fw) / 2), i64::from((h - fh) / 2));
        (self.pack(&canvas), fw, fh)
    }

    fn pack(&self, canvas: &RgbaImage) -> Vec<u8> {
        let mut out = vec![0u8; self.image_size() as usize];
        for (x, y, &Rgba([r, g, b, _])) in canvas.enumerate_pixels() {
            let at = if self.twiddled {
                morton(x, y) as usize * 2
            } else {
                (y * self.stride() + x * 2) as usize
            };
            let px = if self.rgb565 {
                rgb565(r, g, b)
            } else {
                rgb555(r, g, b)
            };
            out[at..at + 2].copy_from_slice(&px.to_le_bytes());
        }
        out
    }
}

fn rgb565(r: u8, g: u8, b: u8) -> u16 {
    (u16::from(r >> 3) << 11) | (u16::from(g >> 2) << 5) | u16::from(b >> 3)
}

fn rgb555(r: u8, g: u8, b: u8) -> u16 {
    0x8000 | (u16::from(r >> 3) << 10) | (u16::from(g >> 3) << 5) | u16::from(b >> 3)
}

/// Morton index with y in the even bits and x in the odd ones.
fn morton(x: u32, y: u32) -> u32 {
    let spread = |mut v: u32| {
        v &= 0xFFFF;
        v = (v | (v << 8)) & 0x00FF_00FF;
        v = (v | (v << 4)) & 0x0F0F_0F0F;
        v = (v | (v << 2)) & 0x3333_3333;
        (v | (v << 1)) & 0x5555_5555
    };
    spread(y) | (spread(x) << 1)
}

/// The cover art embedded in a song file (MP4/M4A, MP3 or FLAC), as the
/// encoded image (usually JPEG or PNG).
pub fn extract(path: &Path) -> Option<Vec<u8>> {
    let mut f = File::open(path).ok()?;
    let mut magic = [0u8; 12];
    f.read_exact(&mut magic).ok()?;
    f.seek(SeekFrom::Start(0)).ok()?;
    if &magic[..3] == b"ID3" {
        id3_picture(&mut f)
    } else if &magic[..4] == b"fLaC" {
        flac_picture(&mut f)
    } else if &magic[4..8] == b"ftyp" || &magic[4..8] == b"moov" {
        mp4_cover(&mut f)
    } else {
        None
    }
}

/// Follows moov/udta/meta/ilst/covr/data.
fn mp4_cover(f: &mut File) -> Option<Vec<u8>> {
    let end = f.seek(SeekFrom::End(0)).ok()?;
    let mut range = (0, end);
    for name in [b"moov", b"udta", b"meta", b"ilst", b"covr", b"data"] {
        range = find_atom(f, range, name)?;
        if name == b"meta" {
            range.0 += 4; // version and flags
        }
    }
    // The data atom: type and locale, then the image.
    let (start, end) = (range.0 + 8, range.1);
    let len = usize::try_from(end.checked_sub(start)?).ok()?;
    if len > 32 << 20 {
        return None;
    }
    let mut data = vec![0; len];
    f.seek(SeekFrom::Start(start)).ok()?;
    f.read_exact(&mut data).ok()?;
    Some(data)
}

/// The body of the first child atom called `name` within `(start, end)`.
fn find_atom(f: &mut File, (start, end): (u64, u64), name: &[u8; 4]) -> Option<(u64, u64)> {
    let mut at = start;
    while at + 8 <= end {
        f.seek(SeekFrom::Start(at)).ok()?;
        let mut header = [0u8; 16];
        f.read_exact(&mut header[..8]).ok()?;
        let mut size = u64::from(u32::from_be_bytes(header[..4].try_into().unwrap()));
        let mut body = at + 8;
        if size == 1 {
            f.read_exact(&mut header[8..]).ok()?;
            size = u64::from_be_bytes(header[8..].try_into().unwrap());
            body += 8;
        } else if size == 0 {
            size = end - at;
        }
        if size < body - at || at + size > end {
            return None;
        }
        if &header[4..8] == name {
            return Some((body, at + size));
        }
        at += size;
    }
    None
}

/// The front cover from an ID3v2 tag (v2.2 PIC, v2.3/2.4 APIC frames), or
/// the first picture if none is marked as the front cover.
fn id3_picture(f: &mut File) -> Option<Vec<u8>> {
    let mut header = [0u8; 10];
    f.read_exact(&mut header).ok()?;
    let version = header[3];
    let size = syncsafe(&header[6..10]) as usize;
    if size > 64 << 20 || header[5] & 0x80 != 0 {
        return None; // too big, or unsynchronised (rare; not handled)
    }
    let mut tag = vec![0u8; size];
    f.read_exact(&mut tag).ok()?;
    let mut at = 0;
    if header[5] & 0x40 != 0 && version >= 3 {
        // Extended header.
        let len = u32::from_be_bytes(tag.get(..4)?.try_into().ok()?) as usize;
        at = if version == 4 {
            syncsafe(&tag[..4]) as usize
        } else {
            len + 4
        };
    }
    let mut first = None;
    while at + 10 <= tag.len() {
        let (id, len, body) = if version == 2 {
            let len = u32::from_be_bytes([0, tag[at + 3], tag[at + 4], tag[at + 5]]) as usize;
            (&tag[at..at + 3], len, at + 6)
        } else {
            let raw = &tag[at + 4..at + 8];
            let len = if version == 4 {
                syncsafe(raw)
            } else {
                u32::from_be_bytes(raw.try_into().unwrap())
            };
            (&tag[at..at + 4], len as usize, at + 10)
        };
        if id.iter().all(|&b| b == 0) || body + len > tag.len() {
            break;
        }
        if id == b"APIC" || id == b"PIC" {
            if let Some((kind, data)) = parse_apic(&tag[body..body + len], version == 2) {
                if kind == 3 {
                    return Some(data);
                }
                first.get_or_insert(data);
            }
        }
        at = body + len;
    }
    first
}

/// Picture type and image data of an APIC/PIC frame.
fn parse_apic(frame: &[u8], v22: bool) -> Option<(u8, Vec<u8>)> {
    let encoding = *frame.first()?;
    let mut at = 1;
    if v22 {
        at += 3; // image format, e.g. "JPG"
    } else {
        at += frame[at..].iter().position(|&b| b == 0)? + 1; // MIME type
    }
    let kind = *frame.get(at)?;
    at += 1;
    // Description, ended by one zero byte, or two for UTF-16.
    if encoding == 1 || encoding == 2 {
        let mut i = at;
        while i + 1 < frame.len() && (frame[i], frame[i + 1]) != (0, 0) {
            i += 2;
        }
        at = i + 2;
    } else {
        at += frame[at..].iter().position(|&b| b == 0)? + 1;
    }
    Some((kind, frame.get(at..)?.to_vec()))
}

fn syncsafe(b: &[u8]) -> u32 {
    b.iter().fold(0, |v, &x| (v << 7) | u32::from(x & 0x7F))
}

/// The front cover (or first picture) from FLAC metadata.
fn flac_picture(f: &mut File) -> Option<Vec<u8>> {
    f.seek(SeekFrom::Start(4)).ok()?;
    let mut first = None;
    loop {
        let mut header = [0u8; 4];
        f.read_exact(&mut header).ok()?;
        let len = u32::from_be_bytes([0, header[1], header[2], header[3]]) as usize;
        if header[0] & 0x7F == 6 && len < 32 << 20 {
            let mut block = vec![0u8; len];
            f.read_exact(&mut block).ok()?;
            let u32_at = |at: usize| {
                Some(u32::from_be_bytes(block.get(at..at + 4)?.try_into().ok()?) as usize)
            };
            let kind = u32_at(0)?;
            let mime = u32_at(4)?;
            let desc = u32_at(8 + mime)?;
            let data_len_at = 12 + mime + desc + 16;
            let data_len = u32_at(data_len_at)?;
            let data = block
                .get(data_len_at + 4..data_len_at + 4 + data_len)?
                .to_vec();
            if kind == 3 {
                return Some(data);
            }
            first.get_or_insert(data);
        } else {
            f.seek(SeekFrom::Current(len as i64)).ok()?;
        }
        if header[0] & 0x80 != 0 {
            return first;
        }
    }
}

/// A song's cover, ready for the ArtworkDB: identified by the fingerprint
/// of the image embedded in the song file.
#[derive(Debug, Clone, PartialEq)]
pub struct Cover {
    pub fingerprint: String,
    /// Size of the embedded image.
    pub source_size: u32,
}

/// Covers rendered for a set of formats, kept on disk between syncs:
/// which cover each song file has (keyed by path, size and modification
/// time, so unchanged files aren't read again), and each cover's rendered
/// pixels, compressed. Safe to use from several threads.
pub struct Cache {
    dir: PathBuf,
    formats: Vec<Format>,
    /// File key -> "fingerprint size", or "" for files without a cover.
    index: Mutex<HashMap<String, String>>,
}

impl Cache {
    /// Opens the cache in `dir` for `formats` (each set of formats gets its
    /// own rendered images).
    pub fn open(dir: &Path, formats: &[Format]) -> Cache {
        // Without the RGB565 flag where it's off, so caches made before it
        // existed stay valid.
        let key = fingerprint(
            format!("{formats:?}")
                .replace(", rgb565: false", "")
                .as_bytes(),
        );
        let index = plist::from_file(dir.join("index.plist")).unwrap_or_default();
        Cache {
            dir: dir.join(&key[..12]),
            formats: formats.to_vec(),
            index: Mutex::new(index),
        }
    }

    /// The cover of the song at `path`, rendered and cached if it wasn't.
    /// Songs without an embedded cover fall back to the one iTunes cached
    /// for `track` (its persistent ID) under `itunes_artwork`, iTunes'
    /// "Album Artwork" folder.
    pub fn prepare(&self, path: &Path, track: u64, itunes_artwork: Option<&Path>) -> Option<Cover> {
        // A server's song that came converted has only its cover here.
        let meta = std::fs::metadata(path)
            .or_else(|_| std::fs::metadata(server_cover(path)))
            .ok()?;
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        let key = format!("{}|{}|{mtime}", path.display(), meta.len());
        let known = self.index.lock().unwrap().get(&key).cloned();
        let from_itunes = || itunes_artwork.and_then(|dir| from_itunes_cache(dir, track));
        // A server's cover saved next to its song (see [`server_cover`]).
        let from_server = || {
            std::fs::read(server_cover(path))
                .ok()
                .filter(|b| !b.is_empty())
        };
        let source = match known.as_deref().map(parse_entry) {
            Some(Some(c)) if self.rendered_path(&c.fingerprint).exists() => return Some(c),
            // Known to have no embedded cover: only the server's or iTunes'
            // may have one now.
            Some(None) => from_server().or_else(from_itunes),
            _ => extract(path).or_else(from_server).or_else(from_itunes),
        };
        let cover = source.and_then(|bytes| {
            let fingerprint = fingerprint(&bytes);
            if !self.rendered_path(&fingerprint).exists() {
                self.render(&bytes, &fingerprint)?;
            }
            Some(Cover {
                fingerprint,
                source_size: bytes.len() as u32,
            })
        });
        let entry = cover.as_ref().map_or(String::new(), |c| {
            format!("{} {}", c.fingerprint, c.source_size)
        });
        self.index.lock().unwrap().insert(key, entry);
        cover
    }

    /// A prepared cover's pixels, one buffer per format.
    pub fn rendered(&self, fingerprint: &str) -> Option<Vec<Vec<u8>>> {
        let file = File::open(self.rendered_path(fingerprint)).ok()?;
        let mut all = Vec::new();
        flate2::read::ZlibDecoder::new(file)
            .read_to_end(&mut all)
            .ok()?;
        let mut out = Vec::new();
        let mut at = 0;
        for f in &self.formats {
            let size = f.image_size() as usize;
            out.push(all.get(at..at + size)?.to_vec());
            at += size;
        }
        Some(out)
    }

    /// Writes the index; call after preparing.
    pub fn save(&self) {
        let Some(parent) = self.dir.parent() else {
            return;
        };
        let _ = std::fs::create_dir_all(parent);
        let _ = plist::to_file_binary(parent.join("index.plist"), &*self.index.lock().unwrap());
    }

    fn rendered_path(&self, fingerprint: &str) -> PathBuf {
        self.dir.join(format!("{fingerprint}.z"))
    }

    fn render(&self, bytes: &[u8], fingerprint: &str) -> Option<()> {
        let image = image::load_from_memory(bytes).ok()?;
        // Shrink once to about twice the largest size, cheaply; each format
        // is then resized from that instead of the full picture.
        let largest = self
            .formats
            .iter()
            .map(|f| f.width.max(f.height))
            .max()
            .unwrap_or(320);
        let image = if image.width().max(image.height()) > largest * 2 {
            image.thumbnail(largest * 2, largest * 2)
        } else {
            image
        };
        std::fs::create_dir_all(&self.dir).ok()?;
        let tmp = self.dir.join(format!(
            "{fingerprint}.tmp{:?}",
            std::thread::current().id()
        ));
        let mut z =
            flate2::write::ZlibEncoder::new(File::create(&tmp).ok()?, flate2::Compression::fast());
        for f in &self.formats {
            z.write_all(&f.render(&image)).ok()?;
        }
        z.finish().ok()?;
        std::fs::rename(&tmp, self.rendered_path(fingerprint)).ok()
    }
}

fn parse_entry(entry: &str) -> Option<Cover> {
    let (fingerprint, size) = entry.split_once(' ')?;
    Some(Cover {
        fingerprint: fingerprint.to_owned(),
        source_size: size.parse().ok()?,
    })
}

/// The cover iTunes keeps for `track` in its artwork cache (`Album
/// Artwork/Cache/<library ID>/<d>/<d>/<d>/<library ID>-<track ID>.itc`,
/// the directories being the track ID's last three hex digits, reversed,
/// as two-digit numbers), as an encoded image (PNG or JPEG).
///
/// An .itc file is a big-endian `itch` header followed by `item`s, one per
/// size: size, "item", header length, ..., format at +48 ("ARGb" raw
/// pixels, "PNGf", or JPEG), width and height at +56, then the image.
pub fn from_itunes_cache(artwork_dir: &Path, track: u64) -> Option<Vec<u8>> {
    let hex = format!("{track:016X}");
    let digits: Vec<String> = hex
        .chars()
        .rev()
        .take(3)
        .map(|c| format!("{:02}", c.to_digit(16).unwrap_or(0)))
        .collect();
    let cache = artwork_dir.join("Cache");
    for library in std::fs::read_dir(&cache).ok()?.flatten() {
        let library = library.file_name();
        let library = library.to_string_lossy();
        let path = cache
            .join(&*library)
            .join(&digits[0])
            .join(&digits[1])
            .join(&digits[2])
            .join(format!("{library}-{hex}.itc"));
        if let Some(image) = std::fs::read(&path).ok().and_then(|d| parse_itc(&d)) {
            return Some(image);
        }
    }
    None
}

/// The largest image in an .itc file, as PNG or JPEG.
fn parse_itc(d: &[u8]) -> Option<Vec<u8>> {
    let be32 = |at: usize| {
        d.get(at..at + 4)
            .map(|b| u32::from_be_bytes(b.try_into().unwrap()) as usize)
    };
    let mut at = be32(0)?;
    let mut best: Option<(usize, usize, usize)> = None; // (pixels, start, end)
    while at + 64 <= d.len() {
        let size = be32(at)?;
        if size < 64 || &d[at + 4..at + 8] != b"item" || at + size > d.len() {
            break;
        }
        let pixels = be32(at + 56)? * be32(at + 60)?;
        if best.is_none_or(|b| pixels > b.0) {
            best = Some((pixels, at, at + size));
        }
        at += size;
    }
    let (_, start, end) = best?;
    let header = be32(start + 8)?;
    let data = d.get(start + header..end)?;
    if &d[start + 48..start + 52] != b"ARGb" {
        return Some(data.to_vec());
    }
    let (w, h) = (be32(start + 56)? as u32, be32(start + 60)? as u32);
    let mut rgba = Vec::with_capacity(data.len());
    for &[a, r, g, b] in data.as_chunks::<4>().0 {
        rgba.extend([r, g, b, a]);
    }
    let image = RgbaImage::from_raw(w, h, rgba)?;
    let mut png = Vec::new();
    DynamicImage::ImageRgba8(image)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some(png)
}

/// An image in the ArtworkDB.
pub struct Image {
    pub id: u32,
    /// dbid of the (first) track that uses it.
    pub song: u64,
    /// Size of the source image file.
    pub source_size: u32,
}

/// Builds the ArtworkDB and the ithmb files' contents. `rendered[i][f]` is
/// image `i` in format `f`.
pub fn build(
    formats: &[Format],
    images: &[Image],
    rendered: &[Vec<Vec<u8>>],
) -> (Vec<u8>, Vec<(String, Vec<u8>)>) {
    build_with(formats, images, rendered, 1, 1)
}

/// [`build`], with the images in the `file_index`th ithmb files and the
/// ArtworkDB flag at 0x30 (1 on iPhone OS devices, 2 on iPods).
pub fn build_with(
    formats: &[Format],
    images: &[Image],
    rendered: &[Vec<Vec<u8>>],
    file_index: u32,
    flag: u8,
) -> (Vec<u8>, Vec<(String, Vec<u8>)>) {
    let entries: Vec<Entry> = images
        .iter()
        .zip(rendered)
        .map(|(image, pixels)| Entry {
            id: image.id,
            song: image.song,
            source_size: image.source_size,
            date: 0,
            renders: formats
                .iter()
                .zip(pixels)
                .map(|(f, data)| Render {
                    data,
                    padding: (f.inset as u16, f.inset as u16),
                    size: (f.width as u16, f.height as u16),
                })
                .collect(),
        })
        .collect();
    let (db, mut files) = write_db(formats, &entries, &[], "", file_index, flag, u64::MAX);
    // Covers keep one (possibly empty) file per format.
    for f in formats {
        let name = f.file_name_at(file_index);
        if !files.iter().any(|(n, _)| *n == name) {
            files.push((name, Vec::new()));
        }
    }
    let order = |n: &str| formats.iter().position(|f| f.file_name_at(file_index) == n);
    files.sort_by_key(|(n, _)| order(n));
    (db, files)
}

/// One image of a database: its pixels in each format.
struct Entry<'a> {
    id: u32,
    song: u64,
    source_size: u32,
    /// Seconds since 1904 (photos), or 0.
    date: u32,
    renders: Vec<Render<'a>>,
}

/// Pixels in one format, with the picture's size inside them and the
/// margins around it (vertical, horizontal).
struct Render<'a> {
    data: &'a [u8],
    padding: (u16, u16),
    size: (u16, u16),
}

/// An album of a photo database: its title and its images' IDs.
pub struct Album {
    pub title: String,
    pub images: Vec<u32>,
}

/// Writes an ArtworkDB or Photo Database. `albums[0]`, if any, is the
/// master album ("Photo Library"). A format's images move on to its next
/// ithmb file (`_2`, `_3`, ...) once one would pass `file_limit` bytes.
/// `folder` is where the ithmb files are, from the database's own folder,
/// in the mhod 3 file names: "" for an ArtworkDB, "Thumbs:" for photos.
fn write_db(
    formats: &[Format],
    images: &[Entry],
    albums: &[Album],
    folder: &str,
    file_index: u32,
    flag: u8,
    file_limit: u64,
) -> (Vec<u8>, Vec<(String, Vec<u8>)>) {
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut current: Vec<u32> = vec![file_index; formats.len()];
    let mut b = Vec::new();
    let put = |b: &mut Vec<u8>, v: &[u8]| b.extend_from_slice(v);
    let le32 = |v: u32| v.to_le_bytes();
    let close = |b: &mut Vec<u8>, start: usize| {
        let len = (b.len() - start) as u32;
        b[start + 8..start + 12].copy_from_slice(&len.to_le_bytes());
    };

    // mhfd
    put(&mut b, b"mhfd");
    put(&mut b, &le32(132));
    put(&mut b, &le32(0));
    put(&mut b, &le32(0));
    put(&mut b, &le32(2));
    put(&mut b, &le32(3));
    put(&mut b, &le32(0));
    let last_image = images.iter().map(|i| i.id + 1).max().unwrap_or(100);
    let next_id = last_image + albums.len() as u32;
    put(&mut b, &le32(next_id));
    b.resize(132, 0);
    b[0x30] = flag;

    // Image list.
    let mhsd = |b: &mut Vec<u8>, kind: u16| {
        let start = b.len();
        b.extend_from_slice(b"mhsd");
        b.extend_from_slice(&96u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&kind.to_le_bytes());
        b.resize(start + 96, 0);
        start
    };
    let list = |b: &mut Vec<u8>, tag: &[u8; 4], count: u32| {
        let start = b.len();
        b.extend_from_slice(tag);
        b.extend_from_slice(&92u32.to_le_bytes());
        b.extend_from_slice(&count.to_le_bytes());
        b.resize(start + 92, 0);
    };
    let s = mhsd(&mut b, 1);
    list(&mut b, b"mhli", images.len() as u32);
    for image in images {
        let start = b.len();
        put(&mut b, b"mhii");
        put(&mut b, &le32(152));
        put(&mut b, &le32(0));
        put(&mut b, &le32(formats.len() as u32));
        put(&mut b, &le32(image.id));
        put(&mut b, &image.song.to_le_bytes());
        b.resize(start + 0x28, 0);
        put(&mut b, &le32(image.date));
        put(&mut b, &le32(image.date));
        put(&mut b, &le32(image.source_size));
        b.resize(start + 152, 0);
        for (f, (format, render)) in formats.iter().zip(&image.renders).enumerate() {
            let mut name = format.file_name_at(current[f]);
            let at = match files.iter().position(|(n, _)| *n == name) {
                Some(at) => at,
                None => {
                    files.push((name.clone(), Vec::new()));
                    files.len() - 1
                }
            };
            let at = if !files[at].1.is_empty()
                && files[at].1.len() as u64 + u64::from(format.slot()) > file_limit
            {
                current[f] += 1;
                name = format.file_name_at(current[f]);
                files.push((name.clone(), Vec::new()));
                files.len() - 1
            } else {
                at
            };
            let ithmb = &mut files[at].1;
            let offset = ithmb.len() as u32;
            ithmb.extend_from_slice(render.data);
            ithmb.resize((offset + format.slot()) as usize, 0);

            let container = b.len();
            put(&mut b, b"mhod");
            put(&mut b, &le32(24));
            put(&mut b, &le32(0));
            put(&mut b, &2u16.to_le_bytes());
            b.resize(container + 24, 0);
            let mhni = b.len();
            put(&mut b, b"mhni");
            put(&mut b, &le32(76));
            put(&mut b, &le32(0));
            put(&mut b, &le32(1));
            put(&mut b, &le32(format.id));
            put(&mut b, &le32(offset));
            put(&mut b, &le32(format.image_size()));
            let (vpad, hpad) = render.padding;
            let (w, h) = render.size;
            for v in [vpad, hpad, h, w] {
                put(&mut b, &v.to_le_bytes());
            }
            put(&mut b, &le32(0));
            put(&mut b, &le32(format.image_size()));
            b.resize(mhni + 76, 0);
            // File name, UTF-16LE.
            let name: Vec<u8> = format!(":{folder}{name}")
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect();
            string_mhod(&mut b, 3, &name, 2);
            close(&mut b, mhni);
            close(&mut b, container);
        }
        close(&mut b, start);
    }
    close(&mut b, s);

    let s = mhsd(&mut b, 2);
    list(&mut b, b"mhla", albums.len() as u32);
    for (i, album) in albums.iter().enumerate() {
        let id = last_image + i as u32;
        let start = b.len();
        put(&mut b, b"mhba");
        put(&mut b, &le32(148));
        put(&mut b, &le32(0));
        put(&mut b, &le32(1)); // the title
        put(&mut b, &le32(album.images.len() as u32));
        put(&mut b, &le32(id));
        b.resize(start + 30, 0);
        b.push(if i == 0 { 1 } else { 2 }); // master album, or a normal one
        b.resize(start + 36, 0);
        put(&mut b, &le32(3)); // seconds per slide
        put(&mut b, &le32(1)); // transition
        b.resize(start + 60, 0);
        put(&mut b, &le32(if i == 0 { 0 } else { id - 1 }));
        b.resize(start + 148, 0);
        string_mhod(&mut b, 1, album.title.as_bytes(), 1);
        for &image in &album.images {
            let mhia = b.len();
            put(&mut b, b"mhia");
            put(&mut b, &le32(40));
            put(&mut b, &le32(40));
            put(&mut b, &le32(0));
            put(&mut b, &le32(image));
            b.resize(mhia + 40, 0);
        }
        close(&mut b, start);
    }
    close(&mut b, s);

    let s = mhsd(&mut b, 3);
    list(&mut b, b"mhlf", formats.len() as u32);
    for format in formats {
        let start = b.len();
        put(&mut b, b"mhif");
        put(&mut b, &le32(124));
        put(&mut b, &le32(124));
        put(&mut b, &le32(0));
        put(&mut b, &le32(format.id));
        put(&mut b, &le32(format.image_size()));
        b.resize(start + 124, 0);
    }
    close(&mut b, s);
    close(&mut b, 0);
    (b, files)
}

/// A string mhod (1: album title, 3: file name), padded to 4 bytes with
/// the padding noted at 0x0f. Encoding 1 is UTF-8, 2 UTF-16LE.
fn string_mhod(b: &mut Vec<u8>, kind: u16, text: &[u8], encoding: u8) {
    let m = b.len();
    b.extend_from_slice(b"mhod");
    b.extend_from_slice(&24u32.to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    b.extend_from_slice(&kind.to_le_bytes());
    b.resize(m + 24, 0);
    b.extend_from_slice(&(text.len() as u32).to_le_bytes());
    b.extend_from_slice(&[encoding, 0, 0, 0]);
    b.extend_from_slice(&0u32.to_le_bytes());
    b.extend_from_slice(text);
    let pad = (4 - text.len() % 4) % 4;
    b.resize(b.len() + pad, 0);
    b[m + 15] = pad as u8;
    let len = (b.len() - m) as u32;
    b[m + 8..m + 12].copy_from_slice(&len.to_le_bytes());
}

/// A photo for a Photo Database, rendered in each of the device's photo
/// formats ([`Format::render_photo`]).
pub struct Photo {
    pub id: u32,
    pub source_size: u32,
    /// Seconds since 1904.
    pub date: u32,
    /// Per format: pixels, the picture's width and height inside them.
    pub rendered: Vec<(Vec<u8>, u32, u32)>,
}

/// Builds a Photo Database (iPhone OS 1.x keeps synced photos this way,
/// in `/Photos`) and its ithmb files, as the ArtworkDB with albums: the
/// first album is the whole library. ithmb files are split at 500 MB.
pub fn build_photos(
    formats: &[Format],
    photos: &[Photo],
    albums: &[Album],
) -> (Vec<u8>, Vec<(String, Vec<u8>)>) {
    let entries: Vec<Entry> = photos
        .iter()
        .map(|p| Entry {
            id: p.id,
            song: 0,
            source_size: p.source_size,
            date: p.date,
            renders: formats
                .iter()
                .zip(&p.rendered)
                .map(|(f, (data, w, h))| Render {
                    data,
                    padding: (
                        ((f.height - h) / 2) as u16,
                        ((f.width - w) / 2) as u16,
                    ),
                    size: (*w as u16, *h as u16),
                })
                .collect(),
        })
        .collect();
    // Thumbnails live in /Photos/Thumbs, named from /Photos.
    write_db(formats, &entries, albums, "Thumbs:", 1, 1, 500_000_000)
}

/// The ID the next image in an ArtworkDB gets.
pub fn next_image_id(db: &[u8]) -> Option<u32> {
    (db.starts_with(b"mhfd") && db.len() >= 0x20)
        .then(|| u32::from_le_bytes(db[0x1c..0x20].try_into().unwrap()))
}

/// Each list of an ArtworkDB: its mhsd type, the mhsd and list headers and
/// the items.
type Lists<'d> = Vec<(u16, &'d [u8], &'d [u8], Vec<&'d [u8]>)>;

fn lists(d: &[u8]) -> crate::Result<(usize, Lists<'_>)> {
    let bad = || crate::Error::format("ArtworkDB is damaged");
    let u32_at = |at: usize| -> crate::Result<usize> {
        d.get(at..at + 4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize)
            .ok_or_else(bad)
    };
    if !d.starts_with(b"mhfd") {
        return Err(bad());
    }
    let header = u32_at(4)?;
    let mut out = Vec::new();
    let mut at = header;
    while at + 12 <= d.len() {
        let (sd_header, total) = (u32_at(at + 4)?, u32_at(at + 8)?);
        if d.get(at..at + 4) != Some(b"mhsd") || total < sd_header || at + total > d.len() {
            return Err(bad());
        }
        let kind = u16::from_le_bytes(d[at + 12..at + 14].try_into().unwrap());
        let list = at + sd_header;
        let (list_header, count) = (u32_at(list + 4)?, u32_at(list + 8)?);
        let mut items = Vec::new();
        let mut item = list + list_header;
        for _ in 0..count {
            let len = u32_at(item + 8)?;
            items.push(d.get(item..item + len).ok_or_else(bad)?);
            item += len;
        }
        out.push((kind, &d[at..list], &d[list..list + list_header], items));
        at += total;
    }
    Ok((header, out))
}

/// Adds the images of `new` (made by [`build_with`], with IDs from
/// [`next_image_id`]) to the ArtworkDB `old`, keeping what's there, and the
/// file entries of formats `old` lacks.
pub fn append(old: &[u8], new: &[u8]) -> crate::Result<Vec<u8>> {
    let (header, old_lists) = lists(old)?;
    let (_, new_lists) = lists(new)?;
    let added = |kind: u16| {
        new_lists
            .iter()
            .find(|l| l.0 == kind)
            .map(|l| l.3.clone())
            .unwrap_or_default()
    };
    let format_of = |mhif: &[u8]| mhif.get(16..20).map(<[u8]>::to_vec);
    let mut b = old[..header].to_vec();
    for (kind, sd, list, items) in old_lists {
        let mut items = items;
        match kind {
            1 => items.extend(added(1)),
            3 => {
                let have: Vec<_> = items.iter().filter_map(|i| format_of(i)).collect();
                items.extend(
                    added(3)
                        .into_iter()
                        .filter(|i| !have.contains(&format_of(i).unwrap_or_default())),
                );
            }
            _ => {}
        }
        let start = b.len();
        b.extend(sd);
        let at = b.len();
        b.extend(list);
        b[at + 8..at + 12].copy_from_slice(&(items.len() as u32).to_le_bytes());
        for i in items {
            b.extend(i);
        }
        let len = (b.len() - start) as u32;
        b[start + 8..start + 12].copy_from_slice(&len.to_le_bytes());
    }
    let next = next_image_id(old)
        .unwrap_or(0)
        .max(next_image_id(new).unwrap_or(0));
    b[0x1c..0x20].copy_from_slice(&next.to_le_bytes());
    let len = b.len() as u32;
    b[8..12].copy_from_slice(&len.to_le_bytes());
    Ok(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_images_to_an_artwork_db() {
        let formats = Format::video_ipod();
        let image = |id| Image {
            id,
            song: u64::from(id),
            source_size: 10,
        };
        let pixels = |n: usize| -> Vec<Vec<Vec<u8>>> {
            (0..n)
                .map(|_| {
                    formats
                        .iter()
                        .map(|f| vec![1; f.image_size() as usize])
                        .collect()
                })
                .collect()
        };
        let (old, _) = build_with(&formats, &[image(100), image(101)], &pixels(2), 1, 2);
        let next = next_image_id(&old).unwrap();
        assert_eq!(next, 102);
        let (new, files) = build_with(&formats, &[image(next)], &pixels(1), 2, 2);
        assert_eq!(files[0].0, "F1028_2.ithmb");
        assert_eq!(files[1].1.len(), 80_000);
        let merged = append(&old, &new).unwrap();
        let u32_at = |at: usize| u32::from_le_bytes(merged[at..at + 4].try_into().unwrap());
        assert_eq!(u32_at(8) as usize, merged.len());
        assert_eq!(u32_at(0x1c), 103);
        let count = |tag: &[u8]| merged.windows(4).filter(|w| *w == tag).count();
        assert_eq!((count(b"mhii"), count(b"mhni"), count(b"mhif")), (3, 6, 2));
        // The list counts follow.
        let mhli = merged.windows(4).position(|w| w == b"mhli").unwrap();
        assert_eq!(u32_at(mhli + 8), 3);
        assert_eq!(rgb565(255, 255, 255), 0xFFFF);
        assert_eq!(rgb565(0, 255, 0), 0x07E0);
    }

    fn format(id: u32, size: u32, inset: u32, twiddled: bool) -> Format {
        Format {
            id,
            width: size,
            height: size,
            inset,
            twiddled,
            background: [0, 0, 0, 0],
            row_alignment: 16,
            offset_alignment: 4096,
            rgb565: false,
        }
    }

    #[test]
    fn lays_out_pixels_like_the_device() {
        assert_eq!(morton(0, 1), 1);
        assert_eq!(morton(1, 0), 2);
        assert_eq!(morton(3, 3), 15);
        assert_eq!(rgb555(255, 0, 8), 0x8000 | (31 << 10) | 1);
        // 55 px rows are padded to 112 bytes.
        let small = format(3006, 55, 0, false);
        assert_eq!((small.image_size(), small.slot()), (6160, 8192));
        let red = DynamicImage::ImageRgba8(RgbaImage::from_pixel(10, 20, Rgba([255, 0, 0, 255])));
        let px = small.render(&red);
        // A tall cover is centred; the sides keep the background.
        let at = |x: u32, y: u32| {
            u16::from_le_bytes([
                px[(y * 112 + x * 2) as usize],
                px[(y * 112 + x * 2) as usize + 1],
            ])
        };
        assert_eq!(at(27, 27), rgb555(255, 0, 0));
        assert_eq!(at(0, 27), 0x8000);
        // Twiddled formats keep a border.
        let cover = format(3003, 64, 1, true);
        let px = cover.render(&red);
        let at = |x: u32, y: u32| {
            u16::from_le_bytes(px[morton(x, y) as usize * 2..][..2].try_into().unwrap())
        };
        assert_eq!(at(0, 0), 0x8000);
        assert_eq!(at(32, 32), rgb555(255, 0, 0));
    }

    #[test]
    fn builds_a_database_and_files() {
        let formats = [format(3005, 320, 0, false), format(3006, 55, 0, false)];
        let images = [
            Image {
                id: 100,
                song: 0xAB,
                source_size: 1000,
            },
            Image {
                id: 101,
                song: 0xCD,
                source_size: 2000,
            },
        ];
        let rendered: Vec<Vec<Vec<u8>>> = images
            .iter()
            .map(|_| {
                formats
                    .iter()
                    .map(|f| vec![0u8; f.image_size() as usize])
                    .collect()
            })
            .collect();
        let (db, files) = build(&formats, &images, &rendered);
        let u32_at = |at: usize| u32::from_le_bytes(db[at..at + 4].try_into().unwrap());
        assert_eq!(u32_at(8) as usize, db.len());
        assert_eq!(u32_at(0x1c), 102); // next ID
        assert_eq!(files[0], ("F3005_1.ithmb".into(), vec![0; 2 * 204_800]));
        assert_eq!(files[1].1.len(), 2 * 8192);
        // The second image's small version sits at the next 4096 boundary.
        let mhni: Vec<usize> = db
            .windows(4)
            .enumerate()
            .filter(|(_, w)| w == b"mhni")
            .map(|(i, _)| i)
            .collect();
        assert_eq!(u32_at(mhni[3] + 20), 8192);
        let name = db.windows(28).any(|w| {
            w == ":F3006_1.ithmb"
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>()
                .as_slice()
        });
        assert!(name);
    }

    #[test]
    fn builds_a_photo_database_with_albums() {
        let mut full = format(3008, 0, 0, false);
        (full.width, full.height) = (64, 48);
        let mut thumb = format(3004, 16, 0, false);
        thumb.background = [255, 255, 255, 255];
        let formats = [full.clone(), thumb.clone()];
        let tall = DynamicImage::ImageRgba8(RgbaImage::from_pixel(30, 60, Rgba([0, 255, 0, 255])));
        let (px, w, h) = full.render_photo(&tall, false);
        assert_eq!((w, h), (24, 48));
        let at = |x: u32, y: u32| u16::from_le_bytes(px[(y * 128 + x * 2) as usize..][..2].try_into().unwrap());
        assert_eq!(at(0, 10), 0x8000); // black bars at the sides
        assert_eq!(at(32, 10), rgb555(0, 255, 0));
        assert_eq!(thumb.render_photo(&tall, true).1, 16);
        let photo = |id| Photo {
            id,
            source_size: 5,
            date: 7,
            rendered: formats.iter().map(|f| f.render_photo(&tall, f.id == 3004)).collect(),
        };
        let photos = [photo(100), photo(101), photo(102)];
        let albums = [
            Album { title: "Photo Library".into(), images: vec![100, 101, 102] },
            Album { title: "Trip".into(), images: vec![101] },
        ];
        let (db, files) = build_photos(&formats, &photos, &albums);
        let u32_at = |at: usize| u32::from_le_bytes(db[at..at + 4].try_into().unwrap());
        assert_eq!(u32_at(8) as usize, db.len());
        assert_eq!(u32_at(0x1c), 105); // after 3 images and 2 albums
        let all = |tag: &[u8]| -> Vec<usize> {
            db.windows(4).enumerate().filter(|(_, w)| *w == tag).map(|(i, _)| i).collect()
        };
        let mhba = all(b"mhba");
        assert_eq!(mhba.len(), 2);
        assert_eq!((u32_at(mhba[0] + 16), db[mhba[0] + 30]), (3, 1));
        assert_eq!((u32_at(mhba[1] + 16), db[mhba[1] + 30], u32_at(mhba[1] + 20)), (1, 2, 104));
        assert_eq!(all(b"mhia").len(), 4);
        assert!(db.windows(4).any(|w| w == b"Trip"));
        // Margins and the picture's size go into each mhni.
        let mhni = all(b"mhni")[0];
        let u16_at = |at: usize| u16::from_le_bytes(db[at..at + 2].try_into().unwrap());
        assert_eq!((u16_at(mhni + 28), u16_at(mhni + 30), u16_at(mhni + 32), u16_at(mhni + 34)), (0, 20, 48, 24));
        let mhla = all(b"mhla")[0];
        assert_eq!(u32_at(mhla + 8), 2);
        // Every mhod string is padded to 4 bytes.
        let mhod_title = mhba[1] + 148;
        assert_eq!(u32_at(mhod_title + 8), 24 + 12 + 4);
        assert_eq!(files.len(), 2);
        // Files split once they'd pass the limit.
        let entries: Vec<Entry> = photos
            .iter()
            .map(|p| Entry {
                id: p.id,
                song: 0,
                source_size: 0,
                date: 0,
                renders: p.rendered.iter().map(|(d, w, h)| Render { data: d, padding: (0, 0), size: (*w as u16, *h as u16) }).collect(),
            })
            .collect();
        let (db, files) = write_db(&formats, &entries, &[], "Thumbs:", 1, 1, 2 * 8192);
        let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["F3008_1.ithmb", "F3004_1.ithmb", "F3008_2.ithmb"]);
        assert!(db.windows(42).any(|w| w
            == ":Thumbs:F3008_2.ithmb".encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>().as_slice()));
    }

    #[test]
    fn caches_rendered_covers() {
        let dir = std::env::temp_dir().join(format!("bt-artcache-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut png = Vec::new();
        DynamicImage::ImageRgba8(RgbaImage::from_pixel(700, 700, Rgba([0, 0, 255, 255])))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let atom = |name: &[u8], body: &[u8]| {
            let mut a = ((body.len() + 8) as u32).to_be_bytes().to_vec();
            a.extend(name);
            a.extend(body);
            a
        };
        let data = atom(
            b"data",
            &[[0, 0, 0, 14, 0, 0, 0, 0].as_slice(), &png].concat(),
        );
        let meta = atom(
            b"meta",
            &[[0; 4].as_slice(), &atom(b"ilst", &atom(b"covr", &data))].concat(),
        );
        let song = dir.join("song.m4a");
        std::fs::write(
            &song,
            [atom(b"ftyp", b"M4A "), atom(b"moov", &atom(b"udta", &meta))].concat(),
        )
        .unwrap();

        let formats = [format(3006, 55, 0, false), format(3003, 64, 1, true)];
        let cache = Cache::open(&dir.join("cache"), &formats);
        let cover = cache.prepare(&song, 1, None).unwrap();
        assert_eq!(cover.source_size as usize, png.len());
        let pixels = cache.rendered(&cover.fingerprint).unwrap();
        assert_eq!(pixels[0].len(), 6160);
        assert_eq!(&pixels[1][..2], &[0x00, 0x80]); // the border
        cache.save();
        // A second cache finds it without reading the song.
        let again = Cache::open(&dir.join("cache"), &formats);
        std::fs::write(dir.join("other.m4a"), b"not a song").unwrap();
        assert_eq!(again.prepare(&song, 1, None), Some(cover));
        assert_eq!(again.prepare(&dir.join("other.m4a"), 2, None), None);
        // A song without a cover gets the one iTunes cached for it.
        let itc_dir = dir.join("Album Artwork/Cache/AAAA000000000001/02/00/01");
        std::fs::create_dir_all(&itc_dir).unwrap();
        let mut itc = 0x11Cu32.to_be_bytes().to_vec();
        itc.extend(b"itch");
        itc.resize(0x11C, 0);
        let mut item = vec![0u8; 196];
        item[..4].copy_from_slice(&(196u32 + 2 * 2 * 4).to_be_bytes());
        item[4..8].copy_from_slice(b"item");
        item[8..12].copy_from_slice(&196u32.to_be_bytes());
        item[48..52].copy_from_slice(b"ARGb");
        item[56..60].copy_from_slice(&2u32.to_be_bytes());
        item[60..64].copy_from_slice(&2u32.to_be_bytes());
        item.extend([255, 255, 0, 0].repeat(4)); // opaque red
        itc.extend(item);
        std::fs::write(itc_dir.join("AAAA000000000001-0000000000000102.itc"), itc).unwrap();
        let png = from_itunes_cache(&dir.join("Album Artwork"), 0x102).unwrap();
        let decoded = image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!(decoded.get_pixel(1, 1), &Rgba([255, 0, 0, 255]));
        let other = dir.join("plain.m4a");
        std::fs::write(&other, b"no tags").unwrap();
        let cover = again
            .prepare(&other, 0x102, Some(&dir.join("Album Artwork")))
            .unwrap();
        assert_eq!(cover.source_size as usize, png.len());
        // A server's song without one built in has the server's, saved
        // next to it; an empty file there means the server has none.
        let served = dir.join("served.m4a");
        std::fs::write(&served, b"no tags").unwrap();
        std::fs::write(server_cover(&served), &png).unwrap();
        let cover = again.prepare(&served, 3, None).unwrap();
        assert_eq!(cover.source_size as usize, png.len());
        let bare = dir.join("bare.m4a");
        std::fs::write(&bare, b"no tags").unwrap();
        std::fs::write(server_cover(&bare), b"").unwrap();
        assert_eq!(again.prepare(&bare, 4, None), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn finds_cover_art_in_mp4_and_id3() {
        let dir = std::env::temp_dir().join(format!("bt-art-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let image = b"\xFF\xD8fake jpeg";
        let atom = |name: &[u8], body: &[u8]| {
            let mut a = ((body.len() + 8) as u32).to_be_bytes().to_vec();
            a.extend(name);
            a.extend(body);
            a
        };
        let data = atom(
            b"data",
            &[[0, 0, 0, 13, 0, 0, 0, 0].as_slice(), image].concat(),
        );
        let meta = atom(
            b"meta",
            &[[0; 4].as_slice(), &atom(b"ilst", &atom(b"covr", &data))].concat(),
        );
        let mp4 = [atom(b"ftyp", b"M4A "), atom(b"moov", &atom(b"udta", &meta))].concat();
        std::fs::write(dir.join("a.m4a"), mp4).unwrap();
        assert_eq!(extract(&dir.join("a.m4a")).as_deref(), Some(&image[..]));

        let mut frame = vec![0u8];
        frame.extend(b"image/jpeg\0");
        frame.push(3);
        frame.extend(b"cover\0");
        frame.extend(image);
        let mut tag = b"APIC".to_vec();
        tag.extend((frame.len() as u32).to_be_bytes());
        tag.extend([0, 0]);
        tag.extend(&frame);
        let mut mp3 = b"ID3\x03\x00\x00".to_vec();
        let n = tag.len() as u32;
        mp3.extend([
            (n >> 21) as u8 & 0x7F,
            (n >> 14) as u8 & 0x7F,
            (n >> 7) as u8 & 0x7F,
            n as u8 & 0x7F,
        ]);
        mp3.extend(tag);
        std::fs::write(dir.join("a.mp3"), mp3).unwrap();
        assert_eq!(extract(&dir.join("a.mp3")).as_deref(), Some(&image[..]));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
