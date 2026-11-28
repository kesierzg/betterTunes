//! Signing the operation files of an iPhone sync ("Grappa").
//!
//! In a sync session the host sends a Grappa request, the phone answers
//! with an 83-byte reply, and every operation file the host stages must be
//! accompanied by a 21-byte signature (`<name>.cig`) derived from that reply
//! and the file's exact bytes.
//!
//! Apple's own signer isn't public. This is the calculation for one fixed
//! host request, as published by the rustunes project (MIT, © 2026 Feim
//! Biba; see THIRD_PARTY_NOTICES.md), which reduced it to standard
//! primitives:
//!
//! 1. `D` = AES-128-CBC decryption of `reply[19..83]`, IV `reply[2..18]`,
//!    key sixteen `0x95` bytes.
//! 2. `K` = AES-128 encryption, under a fixed key, of
//!    `D[1..17] ^ D[39..55] ^ KEY_XOR`.
//! 3. The signature is `01` followed by `HMAC-SHA1(K, file) ^ D[18..38] ^
//!    TAG_XOR`.

use crate::{Error, Result};
use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use aes::Aes128;
use sha1::{Digest, Sha1};

/// The host request this calculation belongs to; sent as `HostInfo.Grappa`.
pub const HOST_REQUEST: [u8; 84] = [
    0x01, 0x01, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11,
    0x11, 0x11, 0x04, 0x40, 0xbc, 0x27, 0x85, 0xe0, 0xdb, 0xf1, 0x66, 0x36, 0x1e, 0x07, 0x98, 0x0a,
    0x5e, 0xa4, 0x8d, 0xba, 0x95, 0xb3, 0xb8, 0xea, 0x26, 0x5d, 0x62, 0xae, 0xfe, 0xa5, 0x1b, 0xb7,
    0xb1, 0x90, 0xe0, 0xb7, 0x71, 0x26, 0x29, 0x0a, 0xd3, 0x9b, 0xb1, 0x3f, 0xec, 0xc0, 0x8c, 0x25,
    0xa9, 0x56, 0x1c, 0x51, 0x7a, 0xc1, 0x1e, 0x64, 0x90, 0x5d, 0xa0, 0x29, 0xe6, 0x1b, 0xdf, 0xd0,
    0xba, 0x22, 0xc3, 0x13,
];

const WRAP_KEY: [u8; 16] = [
    0x77, 0x76, 0xeb, 0x98, 0xab, 0x6c, 0xe6, 0x02, 0xe8, 0xe8, 0x92, 0xe4, 0x1b, 0xa7, 0xe9, 0x15,
];
const KEY_XOR: [u8; 16] = [
    0xc6, 0xc7, 0xc4, 0xc5, 0xca, 0xcb, 0xc8, 0xc9, 0xce, 0xcf, 0xcc, 0xcd, 0xb2, 0xb3, 0xb0, 0xb1,
];
const TAG_XOR: [u8; 20] = [
    0xf9, 0xfa, 0xfb, 0xfc, 0xfd, 0xfe, 0xff, 0xf0, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xe8,
    0xe9, 0xea, 0xeb, 0xec,
];

/// Signs operation files for one session.
pub struct Signer {
    key: [u8; 16],
    tag_mask: [u8; 20],
}

impl Signer {
    /// From the phone's `ReadyForSync` Grappa reply. Only the reply shape
    /// seen for [`HOST_REQUEST`] is accepted: 83 bytes starting `01 01`,
    /// with byte 18 equal to `0x40`.
    pub fn from_reply(reply: &[u8]) -> Result<Signer> {
        if reply.len() != 83 || reply[..2] != [1, 1] || reply[18] != 0x40 {
            return Err(Error::Unsupported(format!(
                "the phone's Grappa reply has a shape betterTunes can't sign for ({} bytes)",
                reply.len()
            )));
        }
        let d = decode(reply);
        let mut key = [0u8; 16];
        for (i, k) in key.iter_mut().enumerate() {
            *k = d[1 + i] ^ d[39 + i] ^ KEY_XOR[i];
        }
        Aes128::new(&WRAP_KEY.into()).encrypt_block((&mut key).into());
        let mut tag_mask = [0u8; 20];
        for (i, m) in tag_mask.iter_mut().enumerate() {
            *m = d[18 + i] ^ TAG_XOR[i];
        }
        Ok(Signer { key, tag_mask })
    }

    /// The contents of `<name>.cig` for an operation file. The file must be
    /// staged byte for byte as signed.
    pub fn sign(&self, operation_file: &[u8]) -> [u8; 21] {
        let tag = hmac_sha1(&self.key, operation_file);
        let mut out = [0u8; 21];
        out[0] = 1;
        for (i, b) in out[1..].iter_mut().enumerate() {
            *b = tag[i] ^ self.tag_mask[i];
        }
        out
    }
}

/// AES-128-CBC decryption of `reply[19..83]` with IV `reply[2..18]`.
fn decode(reply: &[u8]) -> [u8; 64] {
    let cipher = Aes128::new(&[0x95; 16].into());
    let mut out = [0u8; 64];
    let mut previous: [u8; 16] = reply[2..18].try_into().unwrap();
    for (block, plain) in reply[19..83]
        .as_chunks::<16>()
        .0
        .iter()
        .zip(out.as_chunks_mut::<16>().0)
    {
        let mut b = *block;
        cipher.decrypt_block((&mut b).into());
        for i in 0..16 {
            plain[i] = b[i] ^ previous[i];
        }
        previous = *block;
    }
    out
}

fn hmac_sha1(key: &[u8; 16], data: &[u8]) -> [u8; 20] {
    let mut block = [0u8; 64];
    block[..16].copy_from_slice(key);
    let inner = Sha1::new()
        .chain_update(block.map(|b| b ^ 0x36))
        .chain_update(data)
        .finalize();
    Sha1::new()
        .chain_update(block.map(|b| b ^ 0x5c))
        .chain_update(inner)
        .finalize()
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use plist::Value;

    /// rustunes' independently verified vectors: request, reply, decoded
    /// reply, derived key, an operation file and its signature.
    #[test]
    fn matches_the_published_vectors() {
        let vectors = Value::from_reader(std::io::Cursor::new(include_bytes!(
            "../tests/fixtures/grappa-fixed-vectors.plist"
        )))
        .unwrap()
        .into_array()
        .unwrap();
        assert_eq!(vectors.len(), 4);
        for v in &vectors {
            let field = |name: &str| v.as_dictionary().unwrap()[name].as_data().unwrap();
            assert_eq!(field("request"), HOST_REQUEST);
            assert_eq!(decode(field("reply")), field("decoded"));
            let signer = Signer::from_reply(field("reply")).unwrap();
            assert_eq!(signer.key, field("key"));
            assert_eq!(signer.sign(field("operation")), field("sidecar"));
        }
    }

    #[test]
    fn refuses_other_reply_shapes() {
        assert!(Signer::from_reply(&[1; 82]).is_err());
        let mut reply = [1u8; 83];
        assert!(Signer::from_reply(&reply).is_err());
        reply[18] = 0x40;
        assert!(Signer::from_reply(&reply).is_ok());
    }
}
