//! `bt apps decrypt`: App Store apps (IPA backups of them) decrypted, so
//! they launch on a device whose Apple ID didn't buy them (with AppSync).
//!
//! FairPlay keys belong to a device and the Apple ID signed in there, so
//! an encrypted app copied to another device quits as soon as it starts.
//! Decrypting needs a jailbroken device with SSH where the app is
//! installed and launches: bt copies a small helper there (helpers/
//! decrypt.c), which starts the app suspended and reads its executable
//! back from memory, where the kernel has already decrypted it. The IPA is
//! then rebuilt here with that executable, its FairPlay files (SC_Info)
//! removed, and re-signed with ldid when it's installed on this computer.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// The on-device helper, built by helpers/build.sh (armv7, iOS 6 and
/// later, signed for task_for_pid).
const HELPER: &[u8] = include_bytes!("../helpers/bt-decrypt");

/// The same helper for iPhone OS 3 and 4, built for armv6 (the iPhone 3G
/// and iPod touch 2G; see helpers/start-ios4.c).
const HELPER_ARMV6: &[u8] = include_bytes!("../helpers/bt-decrypt-armv6");

fn fail(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub fn decrypt(
    device_arg: Option<&str>,
    ipas: &[PathBuf],
    out_dir: Option<&Path>,
    out: &mut impl Write,
) -> Result<(), String> {
    if ipas.is_empty() {
        return Err("give the IPA files to decrypt (from `bt apps backup`)".into());
    }
    // Connected to only when an app needs it.
    let mut device = Source { arg: device_arg, device: None };
    let ldid = which("ldid");
    if ldid.is_none() {
        writeln!(
            out,
            "ldid isn't installed here, so the apps won't be re-signed: install it (brew install ldid) \
             if the other device won't open them."
        )
        .map_err(fail)?;
    }
    let mut problems = 0;
    for ipa in ipas {
        let name = ipa.file_stem().map_or_else(String::new, |s| s.to_string_lossy().into_owned());
        writeln!(out, "{name}").map_err(fail)?;
        let dir = out_dir.map_or_else(
            || ipa.parent().map_or_else(PathBuf::new, Path::to_path_buf),
            Path::to_path_buf,
        );
        let dest = dir.join(format!("{name} (decrypted).ipa"));
        match decrypt_one(&mut device, ipa, &dest, ldid.as_deref(), out) {
            Ok(()) => writeln!(out, "  Saved {}", dest.display()).map_err(fail)?,
            Err(e) => {
                writeln!(out, "  Not decrypted: {e}").map_err(fail)?;
                problems += 1;
            }
        }
    }
    if problems > 0 {
        return Err(format!("{problems} of {} apps weren't decrypted", ipas.len()));
    }
    Ok(())
}

/// An IPA that opens on a device with another Apple ID: the IPA itself
/// when it isn't encrypted, its "(decrypted)" copy when there is one, or
/// one made now (on `source`, the device where it opens, when every slice
/// is encrypted).
pub fn ready(ipa: &Path, source: Option<&str>, out: &mut impl Write) -> Result<PathBuf, String> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(ipa).map_err(fail)?).map_err(fail)?;
    let b = bundle(&mut zip)?;
    let mut exe = Vec::new();
    zip.by_name(&format!("{}{}", b.dir, b.executable))
        .map_err(fail)?
        .read_to_end(&mut exe)
        .map_err(fail)?;
    if encrypted(&exe) != Some(true) {
        return Ok(ipa.to_path_buf());
    }
    let stem = ipa.file_stem().map_or_else(String::new, |s| s.to_string_lossy().into_owned());
    let decrypted = ipa.with_file_name(format!("{stem} (decrypted).ipa"));
    if decrypted.is_file() {
        return Ok(decrypted);
    }
    if plain_slices(&exe).is_none() && source.is_none() {
        return Err("it's encrypted for the old phone's Apple ID and won't open here: connect the old \
                    phone and run `bt apps decrypt` on it (`bt transfer` does this by itself)"
            .into());
    }
    decrypt(source, &[ipa.to_path_buf()], None, out)?;
    Ok(decrypted)
}

/// Whether the app in an IPA is encrypted all through (FairPlay, for the
/// Apple ID that got it), with no decrypted copy beside it: it opens only
/// on a device signed in with that Apple ID.
pub fn needs_apple_id(ipa: &Path) -> Result<bool, String> {
    let stem = ipa.file_stem().map_or_else(String::new, |s| s.to_string_lossy().into_owned());
    if ipa.with_file_name(format!("{stem} (decrypted).ipa")).is_file() {
        return Ok(false);
    }
    let mut zip = zip::ZipArchive::new(std::fs::File::open(ipa).map_err(fail)?).map_err(fail)?;
    let b = bundle(&mut zip)?;
    let mut exe = Vec::new();
    zip.by_name(&format!("{}{}", b.dir, b.executable))
        .map_err(fail)?
        .read_to_end(&mut exe)
        .map_err(fail)?;
    Ok(encrypted(&exe) == Some(true) && plain_slices(&exe).is_none())
}

/// What an IPA's app is: its folder in the archive, bundle ID and
/// executable.
pub(crate) struct Bundle {
    pub dir: String,
    pub id: String,
    pub executable: String,
}

pub(crate) fn bundle(zip: &mut zip::ZipArchive<std::fs::File>) -> Result<Bundle, String> {
    let info = zip
        .file_names()
        .find(|n| {
            let parts: Vec<&str> = n.split('/').collect();
            parts.len() == 3 && parts[0] == "Payload" && parts[1].ends_with(".app") && parts[2] == "Info.plist"
        })
        .map(str::to_owned)
        .ok_or("no Payload/X.app/Info.plist: not an app's IPA")?;
    let mut data = Vec::new();
    zip.by_name(&info).map_err(fail)?.read_to_end(&mut data).map_err(fail)?;
    let plist: plist::Dictionary = plist::from_bytes(&data).map_err(|e| format!("Info.plist: {e}"))?;
    let get = |k: &str| plist.get(k).and_then(|v| v.as_string()).map(str::to_owned);
    Ok(Bundle {
        dir: info.trim_end_matches("Info.plist").to_owned(),
        id: get("CFBundleIdentifier").ok_or("Info.plist has no CFBundleIdentifier")?,
        executable: get("CFBundleExecutable").ok_or("Info.plist has no CFBundleExecutable")?,
    })
}

/// The device apps are decrypted on, connected to when first needed.
struct Source<'a> {
    arg: Option<&'a str>,
    device: Option<bettertunes_device::Device>,
}

impl Source<'_> {
    fn get(&mut self) -> Result<&bettertunes_device::Device, String> {
        if self.device.is_none() {
            let d = crate::device::pick(self.arg)
                .ok_or("connect the jailbroken device where the app is installed and launches")?;
            if !crate::ssh::available(&d) {
                return Err(format!(
                    "decrypting needs SSH (OpenSSH from Cydia) on the device where the app launches, \
                     and {} doesn't answer on it",
                    d.udid
                ));
            }
            self.device = Some(d);
        }
        Ok(self.device.as_ref().unwrap())
    }
}

fn decrypt_one(
    device: &mut Source,
    ipa: &Path,
    dest: &Path,
    ldid: Option<&Path>,
    out: &mut impl Write,
) -> Result<(), String> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(ipa).map_err(fail)?).map_err(fail)?;
    let b = bundle(&mut zip)?;
    let exe_entry = format!("{}{}", b.dir, b.executable);
    let mut original = Vec::new();
    zip.by_name(&exe_entry)
        .map_err(|e| format!("{exe_entry}: {e}"))?
        .read_to_end(&mut original)
        .map_err(fail)?;
    if encrypted(&original) != Some(true) {
        return Err("it isn't encrypted: it should already launch anywhere".into());
    }
    let safe = |s: &str| !s.is_empty() && !s.contains(['\'', '\n', '/']);
    let app_dir = b.dir.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    if !safe(&b.id) || !safe(&b.executable) || !safe(app_dir) {
        return Err("odd characters in the app's name".into());
    }

    // Slices left plain (often armv7 beside an encrypted armv7s) are
    // enough without the device: the encrypted ones are dropped.
    let decrypted = match plain_slices(&original) {
        Some(thin) => {
            writeln!(out, "  Only some slices are encrypted: keeping the others").map_err(fail)?;
            thin
        }
        None => on_device(device.get()?, &b, out)?,
    };
    if encrypted(&decrypted) != Some(false) {
        return Err("the device sent back something that isn't a decrypted executable".into());
    }

    let decrypted = match ldid {
        Some(ldid) => sign(ldid, &b.id, &original, decrypted)?,
        None => decrypted,
    };

    // The IPA again, with that executable and without SC_Info.
    let tmp = dest.with_extension("part");
    let mut new = zip::ZipWriter::new(std::fs::File::create(&tmp).map_err(fail)?);
    let sc_info = format!("{}SC_Info/", b.dir);
    for i in 0..zip.len() {
        let entry = zip.by_index_raw(i).map_err(fail)?;
        let name = entry.name().to_owned();
        if name == exe_entry || name.starts_with(&sc_info) {
            continue;
        }
        new.raw_copy_file(entry).map_err(fail)?;
    }
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .unix_permissions(0o755);
    new.start_file(exe_entry.as_str(), options).map_err(fail)?;
    new.write_all(&decrypted).map_err(fail)?;
    new.finish().map_err(fail)?;
    std::fs::rename(&tmp, dest).map_err(fail)?;
    Ok(())
}

/// The executable decrypted by the helper on the device, where the app
/// is installed and launches.
fn on_device(
    device: &bettertunes_device::Device,
    b: &Bundle,
    out: &mut impl Write,
) -> Result<Vec<u8>, String> {
    let app_dir = b.dir.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    write!(out, "  Decrypting on the device...").map_err(fail)?;
    out.flush().map_err(fail)?;
    let helper = std::env::temp_dir().join(format!("bt-decrypt-{}", std::process::id()));
    let binary = if crate::apps::ios_major(device) <= 4 { HELPER_ARMV6 } else { HELPER };
    std::fs::write(&helper, binary).map_err(fail)?;
    let archive = crate::ssh::tar(&[("bt-decrypt".into(), helper.as_path())]);
    let _ = std::fs::remove_file(&helper);
    // The installed copy: the app's folder (iOS 2-7, then 8 and later)
    // whose Info.plist names the bundle ID.
    let script = format!(
        "d=/tmp/bt-decrypt.$$; rm -rf $d; mkdir -p $d && cd $d && tar xf - >&2 || exit 1\n\
         chmod 755 bt-decrypt\n\
         app=\n\
         for a in /var/mobile/Applications/*/{dir} /var/containers/Bundle/Application/*/{dir}; do\n\
           [ -f \"$a/Info.plist\" ] && grep -q {id} \"$a/Info.plist\" && app=$a && break\n\
         done\n\
         if [ -z \"$app\" ]; then echo 'bt-decrypt: the app is not installed on this device' >&2; cd /; rm -rf $d; exit 4; fi\n\
         ./bt-decrypt \"$app\"/{exe}; s=$?\n\
         cd /; rm -rf $d; exit $s\n",
        dir = crate::ssh::quote(app_dir),
        id = crate::ssh::quote(&b.id),
        exe = crate::ssh::quote(&b.executable),
    );
    let (code, decrypted) = crate::ssh::output_with(device, &script, archive?)?;
    writeln!(out).map_err(fail)?;
    if code != 0 {
        return Err(format!("the helper failed ({code}); its message is above"));
    }
    Ok(decrypted)
}

/// Signs the decrypted executable with ldid, keeping the original's
/// entitlements.
pub(crate) fn sign(ldid: &Path, id: &str, original: &[u8], decrypted: Vec<u8>) -> Result<Vec<u8>, String> {
    let dir = std::env::temp_dir().join(format!("bt-sign-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(fail)?;
    let result = (|| {
        let (orig, exe, ents) = (dir.join("original"), dir.join("app"), dir.join("ents.plist"));
        std::fs::write(&orig, original).map_err(fail)?;
        std::fs::write(&exe, &decrypted).map_err(fail)?;
        let got = std::process::Command::new(ldid).arg("-e").arg(&orig).output().map_err(fail)?;
        let mut cmd = std::process::Command::new(ldid);
        cmd.arg(format!("-I{id}"));
        // A fat file prints one plist per slice: the first is kept.
        let end = got.stdout.windows(8).position(|w| w == b"</plist>").map(|i| i + 8);
        if let (true, true, Some(end)) = (got.status.success(), got.stdout.starts_with(b"<?xml"), end) {
            std::fs::write(&ents, &got.stdout[..end]).map_err(fail)?;
            cmd.arg(format!("-S{}", ents.display()));
        } else {
            cmd.arg("-S");
        }
        let status = cmd.arg(&exe).status().map_err(fail)?;
        if !status.success() {
            return Err(format!("ldid couldn't sign it ({status})"));
        }
        std::fs::read(&exe).map_err(fail)
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

pub fn which(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH")?
        .to_str()?
        .split(':')
        .map(|d| Path::new(d).join(name))
        .find(|p| p.is_file())
}

/// A fat file's slices: (cputype, cpusubtype, align, bytes).
fn fat_slices(data: &[u8]) -> Option<Vec<(u32, u32, u32, &[u8])>> {
    let be = |o: usize| data.get(o..o + 4).map(|b| u32::from_be_bytes(b.try_into().unwrap()));
    if be(0)? != 0xcafebabe {
        return None;
    }
    (0..be(4)? as usize)
        .map(|i| {
            let at = 8 + i * 20;
            let (off, size) = (be(at + 8)? as usize, be(at + 12)? as usize);
            Some((be(at)?, be(at + 4)?, be(at + 16)?, data.get(off..off.checked_add(size)?)?))
        })
        .collect()
}

/// A fat executable with its encrypted slices left out, when some are
/// plain: the plain one alone, or a fat file of them.
pub(crate) fn plain_slices(data: &[u8]) -> Option<Vec<u8>> {
    let plain: Vec<_> = fat_slices(data)?
        .into_iter()
        .filter(|s| encrypted(s.3) == Some(false))
        .collect();
    match plain.len() {
        0 => None,
        1 => Some(plain[0].3.to_vec()),
        n => {
            let mut fat = Vec::new();
            fat.extend(0xcafebabe_u32.to_be_bytes());
            fat.extend((n as u32).to_be_bytes());
            let mut at = 8 + 20 * n;
            let mut placed = Vec::new();
            for (cpu, sub, align, bytes) in &plain {
                let step = 1usize << (*align).min(16);
                at = at.div_ceil(step) * step;
                for v in [*cpu, *sub, at as u32, bytes.len() as u32, *align] {
                    fat.extend(v.to_be_bytes());
                }
                placed.push((at, *bytes));
                at += bytes.len();
            }
            for (off, bytes) in placed {
                fat.resize(off, 0);
                fat.extend(bytes);
            }
            Some(fat)
        }
    }
}

/// Whether a Mach-O (thin or fat, 32- or 64-bit) has a slice with FairPlay
/// encryption on; `None` when it isn't a Mach-O.
pub(crate) fn encrypted(data: &[u8]) -> Option<bool> {
    let be = |o: usize| data.get(o..o + 4).map(|b| u32::from_be_bytes(b.try_into().unwrap()));
    match be(0)? {
        0xcafebabe => {
            let mut any = false;
            for s in fat_slices(data)? {
                any |= encrypted(s.3)?;
            }
            Some(any)
        }
        _ => {
            let le = |o: usize| data.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
            let header = match le(0)? {
                0xfeedface => 28,
                0xfeedfacf => 32,
                _ => return None,
            };
            let (ncmds, mut at) = (le(16)?, header);
            for _ in 0..ncmds {
                let (cmd, size) = (le(at)?, le(at + 4)? as usize);
                // LC_ENCRYPTION_INFO, LC_ENCRYPTION_INFO_64: cryptid at 16.
                if (cmd == 0x21 || cmd == 0x2c) && le(at + 16)? != 0 {
                    return Some(true);
                }
                if size < 8 {
                    return None;
                }
                at += size;
            }
            Some(false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn macho(cryptid: u32) -> Vec<u8> {
        let mut d = Vec::new();
        for v in [0xfeedface_u32, 12, 9, 2, 1, 20, 0] {
            d.extend(v.to_le_bytes());
        }
        for v in [0x21_u32, 20, 0x1000, 0x2000, cryptid] {
            d.extend(v.to_le_bytes());
        }
        d
    }

    #[test]
    fn finds_fairplay_encryption() {
        assert_eq!(encrypted(&macho(1)), Some(true));
        assert_eq!(encrypted(&macho(0)), Some(false));
        assert_eq!(encrypted(b"not a mach-o"), None);
        // Fat, with one encrypted slice.
        let (a, b) = (macho(0), macho(1));
        let mut fat = Vec::new();
        for v in [0xcafebabe_u32, 2] {
            fat.extend(v.to_be_bytes());
        }
        let first = 8 + 2 * 20;
        for (off, len) in [(first, a.len()), (first + a.len(), b.len())] {
            for v in [12_u32, 9, off as u32, len as u32, 0] {
                fat.extend(v.to_be_bytes());
            }
        }
        fat.extend(&a);
        fat.extend(&b);
        assert_eq!(encrypted(&fat), Some(true));
        // The plain slice, alone.
        assert_eq!(plain_slices(&fat), Some(a.clone()));
        assert_eq!(plain_slices(&macho(1)), None);
        // Two plain ones stay fat, aligned.
        let mut two = fat.clone();
        two[8 + 20 + 8..8 + 20 + 12].copy_from_slice(&(first as u32).to_be_bytes());
        two[8 + 20 + 12..8 + 20 + 16].copy_from_slice(&(a.len() as u32).to_be_bytes());
        two[8 + 16..8 + 20].copy_from_slice(&6u32.to_be_bytes());
        let kept = plain_slices(&two).unwrap();
        assert_eq!(encrypted(&kept), Some(false));
        assert_eq!(fat_slices(&kept).unwrap().len(), 2);
        assert_eq!(u32::from_be_bytes(kept[16..20].try_into().unwrap()), 64);
    }

    #[test]
    fn the_helper_is_an_armv7_executable() {
        assert_eq!(&HELPER[..4], &0xfeedface_u32.to_le_bytes());
        assert_eq!(encrypted(HELPER), Some(false));
    }
}
