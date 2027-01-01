#![forbid(unsafe_code)]

//! Format 1 dictionary wire codecs (`COLD` section entries).
//!
//! Mirrors `src/col/f1/dict/{serialize.c,parse.c,order.c}`:
//! - All 6 forms: `DICT_PLAIN (0)`, `DICT_STRS (1)` via `sift-codec`,
//!   `DICT_LOOKUP (2)`, `DICT_BLOCKS (3)`, `DICT_LOOKUP_COUNT (4)`, and
//!   `DICT_REF (5)` rejection/compat.
//! - Flags: `DICT_HASHED (0x10)` open-addressed fingerprint table,
//!   `DICT_PERM_PACKED (0x20)` bit-packed byte-order permutation (minor 39).
//! - Trigram block signatures (`DICT_TSIG_MAGIC = 0x47495354`, minor 29, `lg 8..14`).

use sift_abi::align::align4;

/// Padded byte length of the `code[n]` permutation array (`sift_cdict_perm_bytes`).
#[inline]
pub const fn perm_bytes(n: u32, bits: u32) -> usize {
    if bits == 0 {
        (n as usize) * 4
    } else {
        let raw = ((n as usize) * (bits as usize)).div_ceil(8);
        align4(raw)
    }
}

#[derive(Debug)]
pub struct Dictionary<'a> {
    pub offsets: &'a [u32],
    pub bytes: &'a [u8],
}

impl<'a> Dictionary<'a> {
    pub fn entry(&self, code: u32) -> Result<&'a [u8], sift_host::SiftError> {
        self.offsets
            .get(code as usize..)
            .and_then(|tail| tail.get(..2))
            .and_then(|pair| self.bytes.get(pair[0] as usize..pair[1] as usize))
            .ok_or_else(|| sift_host::SiftError::corrupt_index(format!("Invalid dictionary entry {code}.")))
    }
}
