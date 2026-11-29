//! The "hash72" signature of iPhone OS 2.x–4.x music databases (iPhone 3G,
//! iPod touch 2G/3G, iPhone 3GS and 4 on those versions), and of the
//! `Locations.itdb.cbk` file next to them.
//!
//! A signature is 46 bytes: `01 00`, 12 random bytes, then the SHA-1 of the
//! file and the same 12 bytes, encrypted with AES-128-CBC under a fixed key
//! and an IV that goes with the random bytes and the device. The IV can't be
//! worked out from the device's identifiers, but it can be recovered from
//! any file iTunes signed for it: the SHA-1 and the random bytes are known,
//! so decrypting the first block gives the IV. That pair ([`HashInfo`])
//! then signs anything for that device. Every file iTunes signs has its own
//! pair. Reimplemented from libgpod's itdb_hash72.c (Chris Lee, Christophe
//! Fergeau; the signing functions are under the WTFPL).

use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use aes::Aes128;
use sha1::{Digest, Sha1};

const AES_KEY: [u8; 16] = [
    0x61, 0x8c, 0xa1, 0x0d, 0xc7, 0xf5, 0x7f, 0xd3, 0xb4, 0x72, 0x3e, 0x08, 0x15, 0x74, 0x63, 0xd7,
];

/// Where the fields are in an `mhbd` header.
const DB_ID: std::ops::Range<usize> = 0x18..0x20;
const HASHING_SCHEME: std::ops::Range<usize> = 0x30..0x32;
const HASH58: std::ops::Range<usize> = 0x58..0x6c;
const HASH72: std::ops::Range<usize> = 0x72..0xa0;

/// `hashing_scheme` value for hash72.
pub const SCHEME: u16 = 2;

/// What signs files for one device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HashInfo {
    pub iv: [u8; 16],
    pub random: [u8; 12],
}

impl HashInfo {
    /// Stored as the IV then the random bytes.
    pub fn to_bytes(self) -> [u8; 28] {
        let mut out = [0; 28];
        out[..16].copy_from_slice(&self.iv);
        out[16..].copy_from_slice(&self.random);
        out
    }

    pub fn from_bytes(b: &[u8]) -> Option<HashInfo> {
        (b.len() == 28).then(|| HashInfo {
            iv: b[..16].try_into().unwrap(),
            random: b[16..].try_into().unwrap(),
        })
    }
}

/// The 46-byte signature of a file whose SHA-1 is `sha1`.
pub fn signature(sha1: &[u8; 20], info: &HashInfo) -> [u8; 46] {
    let mut plain = [0u8; 32];
    plain[..20].copy_from_slice(sha1);
    plain[20..].copy_from_slice(&info.random);
    let cipher = Aes128::new(&AES_KEY.into());
    // CBC over the two blocks.
    let mut prev = info.iv;
    let mut out = [0u8; 46];
    out[0] = 0x01;
    out[2..14].copy_from_slice(&info.random);
    for (i, chunk) in plain.as_chunks::<16>().0.iter().enumerate() {
        let mut block = [0u8; 16];
        for j in 0..16 {
            block[j] = chunk[j] ^ prev[j];
        }
        let mut b = block.into();
        cipher.encrypt_block(&mut b);
        prev = b.into();
        out[14 + i * 16..30 + i * 16].copy_from_slice(&prev);
    }
    out
}

/// Recovers the device's [`HashInfo`] from a signature known to be over a
/// file with this SHA-1. `None` if the signature isn't one (wrong prefix, or
/// it doesn't check out against the SHA-1).
pub fn extract(sig: &[u8; 46], sha1: &[u8; 20]) -> Option<HashInfo> {
    if sig[..2] != [0x01, 0x00] {
        return None;
    }
    let random: [u8; 12] = sig[2..14].try_into().unwrap();
    let cipher = Aes128::new(&AES_KEY.into());
    let mut b: [u8; 16] = sig[14..30].try_into().unwrap();
    let mut block = b.into();
    cipher.decrypt_block(&mut block);
    b = block.into();
    // The first plaintext block is the first 16 bytes of the SHA-1.
    let mut iv = [0u8; 16];
    for j in 0..16 {
        iv[j] = b[j] ^ sha1[j];
    }
    let info = HashInfo { iv, random };
    // The second block checks it.
    (signature(sha1, &info) == *sig).then_some(info)
}

/// The SHA-1 a database's signature is over: the whole file as written
/// (compressed, for an iTunesCDB), with the database ID and both
/// signatures zeroed.
pub fn db_sha1(db: &[u8]) -> Option<[u8; 20]> {
    if db.len() < HASH72.end || &db[..4] != b"mhbd" {
        return None;
    }
    let mut copy = db[..HASH72.end].to_vec();
    copy[DB_ID].fill(0);
    copy[HASH58].fill(0);
    copy[HASH72].fill(0);
    let mut h = Sha1::new();
    h.update(&copy);
    h.update(&db[HASH72.end..]);
    Some(h.finalize().into())
}

/// The device's [`HashInfo`], from a database iTunes signed for it.
pub fn extract_from_db(db: &[u8]) -> Option<HashInfo> {
    let sha1 = db_sha1(db)?;
    extract(db[HASH72].try_into().ok()?, &sha1)
}

/// Signs a database in place (`hashing_scheme` set to hash72).
pub fn sign_db(db: &mut [u8], info: &HashInfo) -> Option<()> {
    db.get(HASH72)?;
    db[HASHING_SCHEME].copy_from_slice(&SCHEME.to_le_bytes());
    let sha1 = db_sha1(db)?;
    db[HASH72].copy_from_slice(&signature(&sha1, info));
    Some(())
}

/// The SHA-1 a `Locations.itdb.cbk` is signed over: the SHA-1 of the SHA-1s
/// of each 1024-byte block of `Locations.itdb`, which follow it in the file.
fn cbk_sha1s(locations: &[u8]) -> ([u8; 20], Vec<u8>) {
    let blocks: Vec<u8> = locations
        .chunks(1024)
        .flat_map(|b| <[u8; 20]>::from(Sha1::digest(b)))
        .collect();
    (Sha1::digest(&blocks).into(), blocks)
}

/// `Locations.itdb.cbk` for this `Locations.itdb`: signature, SHA-1 of the
/// block SHA-1s, then the block SHA-1s.
pub fn cbk(locations: &[u8], info: &HashInfo) -> Vec<u8> {
    let (sha1, blocks) = cbk_sha1s(locations);
    let mut out = signature(&sha1, info).to_vec();
    out.extend_from_slice(&sha1);
    out.extend_from_slice(&blocks);
    out
}

/// The device's [`HashInfo`], from a `Locations.itdb.cbk` iTunes wrote.
pub fn extract_from_cbk(cbk: &[u8]) -> Option<HashInfo> {
    let sig: &[u8; 46] = cbk.get(..46)?.try_into().ok()?;
    let sha1: &[u8; 20] = cbk.get(46..66)?.try_into().ok()?;
    extract(sig, sha1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> HashInfo {
        HashInfo {
            iv: *b"0123456789abcdef",
            random: *b"rnd-12-bytes",
        }
    }

    #[test]
    fn a_signature_gives_back_what_made_it() {
        let sha1: [u8; 20] = Sha1::digest(b"some database").into();
        let sig = signature(&sha1, &info());
        assert_eq!(&sig[..2], &[1, 0]);
        assert_eq!(extract(&sig, &sha1), Some(info()));
        // Over another file it doesn't check out.
        let other: [u8; 20] = Sha1::digest(b"another").into();
        assert_eq!(extract(&sig, &other), None);
    }

    #[test]
    fn signs_databases_and_cbk_files() {
        let mut db = vec![0u8; 0xf4];
        db[..4].copy_from_slice(b"mhbd");
        db[0x18] = 7; // the database ID isn't covered
        db.extend_from_slice(b"compressed body");
        sign_db(&mut db, &info()).unwrap();
        assert_eq!(&db[0x30..0x32], &[2, 0]);
        assert_eq!(extract_from_db(&db), Some(info()));
        db[0x18] = 9;
        assert_eq!(extract_from_db(&db), Some(info()));
        db[0xf5] ^= 1;
        assert_eq!(extract_from_db(&db), None);

        let locations = vec![5u8; 2500];
        let cbk = cbk(&locations, &info());
        assert_eq!(cbk.len(), 46 + 20 + 3 * 20);
        assert_eq!(extract_from_cbk(&cbk), Some(info()));
    }

    /// Checks the signatures of files iTunes wrote to a device:
    /// `BT_HASH72_DIR=.../iTunes_Control/iTunes cargo test -p bettertunes-core hash72 -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs BT_HASH72_DIR"]
    fn checks_real_itunes_files() {
        let dir = std::path::PathBuf::from(std::env::var("BT_HASH72_DIR").unwrap());
        let cdb = std::fs::read(dir.join("iTunesCDB")).unwrap();
        let from_db = extract_from_db(&cdb).expect("iTunesCDB signature checks out");
        let lib = dir.join("iTunes Library.itlp");
        let cbk_file = std::fs::read(lib.join("Locations.itdb.cbk")).unwrap();
        let from_cbk = extract_from_cbk(&cbk_file).expect("cbk signature checks out");
        // Each file iTunes signs has its own random bytes, and so its own
        // IV: a pair from either signs anything for the device.
        assert_ne!(from_db, from_cbk);
        let locations = std::fs::read(lib.join("Locations.itdb")).unwrap();
        assert_eq!(
            cbk(&locations, &from_cbk),
            cbk_file,
            "cbk rebuilt byte for byte"
        );
        let mut resigned = cdb.clone();
        sign_db(&mut resigned, &from_db).unwrap();
        assert_eq!(resigned, cdb, "iTunesCDB re-signed byte for byte");
        println!("hash72 checks out for {}", dir.display());
    }
}
