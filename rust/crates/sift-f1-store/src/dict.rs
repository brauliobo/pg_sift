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
use sift_abi::align::align8;
use std::collections::HashMap;

use sift_codec::{CcAlg, CcPolicy, decode_strs, encode_strs};
use sift_host::{Host, SiftError};

use crate::enc::{SIFT_COL_DICT_MAX_ENTRY, get_bits_le, put_bits_le};
use crate::wire::{WireCursor, corrupt_data};

pub const DICT_PLAIN: u32 = 0;
pub const DICT_STRS: u32 = 1;
pub const DICT_LOOKUP: u32 = 2;
pub const DICT_BLOCKS: u32 = 3;
pub const DICT_LOOKUP_COUNT: u32 = 4;
pub const DICT_REF: u32 = 5;

pub const DICT_HASHED: u32 = 0x10;
pub const DICT_PERM_PACKED: u32 = 0x20;
pub const DICT_FLAGS: u32 = DICT_HASHED | DICT_PERM_PACKED;

pub const DICT_HEAD: usize = 8;
pub const DICT_HEAD_LOOKUP: usize = 16;
pub const DICT_BLOCK: usize = 64;
pub const DICT_BLOCK_HEAD: usize = 4;
pub const DICT_BLOCK_RAW_MAX: usize = DICT_BLOCK * (SIFT_COL_DICT_MAX_ENTRY + 1);

pub const DICT_TSIG_MAGIC: u32 = 0x4749_5354;
pub const DICT_TSIG_LO_LG: u32 = 8;
pub const DICT_TSIG_HI_LG: u32 = 14;

/// Bits per code for a dictionary of `n` strings (`sift_cdict_perm_bits`).
#[inline]
pub const fn perm_bits(n: u32) -> u32 {
    let mut b = 1u32;
    while (1u64 << b) < n as u64 {
        b += 1;
    }
    b
}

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

#[inline]
pub const fn count_nb(n: u32) -> usize {
    (n as usize).div_ceil(DICT_BLOCK)
}

#[inline]
pub const fn count_head_bytes(n: u32) -> usize {
    let nb = count_nb(n);
    8 * (nb + 1) + align4(nb)
}

#[inline]
pub const fn hash_slots(n: u32) -> usize {
    (n as usize) + (n as usize) / 4 + 8
}

#[inline]
pub const fn hash_cb(n: u32) -> u32 {
    let mut b = 1u32;
    while (1u64 << b) <= n as u64 {
        b += 1;
    }
    b
}

#[inline]
pub const fn hash_pos(h: u64, nslots: usize) -> usize {
    (((h >> 32) * (nslots as u64)) >> 32) as usize
}

#[inline]
pub const fn hash_slot_val(h: u64, cb: u32, code: u32) -> u32 {
    let fp = (h as u32) & (u32::MAX >> cb);
    (fp << cb) | (code + 1)
}

#[inline]
pub const fn tsig_bit(tri: [u8; 3], lg: u32) -> u32 {
    let v = (tri[0] as u32) | ((tri[1] as u32) << 8) | ((tri[2] as u32) << 16);
    v.wrapping_mul(0x9E37_79B1) >> (32 - lg)
}

/// Options controlling [`F1Dict::serialize`].
#[derive(Clone, Debug, Default)]
pub struct DictSerializeOpts {
    pub form: u32,
    pub hashed: bool,
    pub pack_perm: bool,
    pub tsig: bool,
    pub policy: Option<CcPolicy>,
}

/// Decoded Format 1 column dictionary (`SiftCDict`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct F1Dict {
    /// Byte offsets into `bytes` (`len == n + 1`, `offsets[0] == 0`).
    pub offsets: Vec<u32>,
    pub bytes: Vec<u8>,
    /// Optional row count per code (used for `DICT_LOOKUP_COUNT`).
    pub rows: Option<Vec<u32>>,
    /// Codes sorted in ascending byte order of their strings.
    pub sorted: Option<Vec<u32>>,
    /// Open-addressed hash table (populated when serialized/parsed with `DICT_HASHED`).
    pub hash_table: Option<Vec<u32>>,
    /// Optional trigram signature `(lg, block_sigs)` when `DICT_TSIG_MAGIC` is present.
    pub tsig: Option<(u32, Vec<u8>)>,
    /// Wire form code read or written (without flag bits).
    pub base_form: u32,
}

impl F1Dict {
    pub fn from_strings(strings: &[&[u8]]) -> Result<Self, SiftError> {
        let mut offsets = Vec::with_capacity(strings.len() + 1);
        let mut bytes = Vec::new();
        offsets.push(0);
        for s in strings {
            if s.len() > SIFT_COL_DICT_MAX_ENTRY {
                return Err(SiftError::InvalidParam {
                    msg: format!(
                        "dictionary string length {} exceeds {SIFT_COL_DICT_MAX_ENTRY}",
                        s.len()
                    ),
                });
            }
            bytes.extend_from_slice(s);
            offsets.push(bytes.len() as u32);
        }
        Ok(Self {
            offsets,
            bytes,
            rows: None,
            sorted: None,
            hash_table: None,
            tsig: None,
            base_form: DICT_PLAIN,
        })
    }

    pub fn from_strings_with_counts(
        strings: &[&[u8]],
        counts: Vec<u32>,
    ) -> Result<Self, SiftError> {
        if strings.len() != counts.len() {
            return Err(SiftError::InvalidParam {
                msg: "dictionary string count != row count length".to_owned(),
            });
        }
        let mut d = Self::from_strings(strings)?;
        d.rows = Some(counts);
        Ok(d)
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn get(&self, code: u32) -> Option<&[u8]> {
        let c = code as usize;
        let lo = *self.offsets.get(c)? as usize;
        let hi = *self.offsets.get(c + 1)? as usize;
        self.bytes.get(lo..hi)
    }

    /// Computes (or returns cached) byte-order code permutation.
    pub fn ensure_sorted(&mut self) -> &[u32] {
        if self.sorted.is_none() {
            let n = self.len() as u32;
            let mut order: Vec<u32> = (0..n).collect();
            order.sort_by(|&a, &b| {
                let sa = &self.bytes
                    [self.offsets[a as usize] as usize..self.offsets[a as usize + 1] as usize];
                let sb = &self.bytes
                    [self.offsets[b as usize] as usize..self.offsets[b as usize + 1] as usize];
                sa.cmp(sb)
            });
            self.sorted = Some(order);
        }
        self.sorted.as_deref().unwrap_or(&[])
    }

    /// Looks up a string via the `DICT_HASHED` table if present, or binary search on `sorted`.
    pub fn find<H: Host>(&self, host: &H, needle: &[u8]) -> Option<u32> {
        if let Some(table) = &self.hash_table {
            let n = self.len() as u32;
            if n == 0 {
                return None;
            }
            let ns = table.len();
            let cb = hash_cb(n);
            let h = host.hash_bytes_ext(needle, 0);
            let fp = (h as u32) & (u32::MAX >> cb);
            let mut idx = hash_pos(h, ns);
            for _ in 0..ns {
                let slot = table[idx];
                if slot == 0 {
                    return None;
                }
                if (slot >> cb) == fp {
                    let code = (slot & ((1u32 << cb) - 1)) - 1;
                    if self.get(code) == Some(needle) {
                        return Some(code);
                    }
                }
                idx += 1;
                if idx == ns {
                    idx = 0;
                }
            }
            return None;
        }
        if let Some(order) = &self.sorted {
            let res = order.binary_search_by(|&c| self.get(c).unwrap_or(&[]).cmp(needle));
            return res.ok().map(|pos| order[pos]);
        }
        (0..self.len() as u32).find(|&c| self.get(c) == Some(needle))
    }

    /// Computes trigram block signatures (`sift_cdict_tsig_fill`) for `lg` in `8..=14`.
    pub fn build_tsig(&self, lg: u32) -> Vec<u8> {
        let nblk = self.len().div_ceil(DICT_BLOCK);
        let bbytes = (1usize << lg) / 8;
        let mut sig = vec![0u8; nblk * bbytes];
        for c in 0..self.len() {
            let s = &self.bytes[self.offsets[c] as usize..self.offsets[c + 1] as usize];
            let block_sig = &mut sig[(c / DICT_BLOCK) * bbytes..(c / DICT_BLOCK + 1) * bbytes];
            for w in s.windows(3) {
                let bit = tsig_bit([w[0], w[1], w[2]], lg) as usize;
                block_sig[bit >> 3] |= 1u8 << (bit & 7);
            }
        }
        sig
    }

    /// Tests whether block `blk` can contain substring `needle` using stored `TSIG`.
    pub fn tsig_may_match_block(&self, blk: usize, needle: &[u8]) -> bool {
        let Some((lg, sig)) = &self.tsig else {
            return true;
        };
        if needle.len() < 3 {
            return true;
        }
        let bbytes = (1usize << lg) / 8;
        let Some(block_sig) = sig.get(blk * bbytes..(blk + 1) * bbytes) else {
            return true;
        };
        for w in needle.windows(3) {
            let bit = tsig_bit([w[0], w[1], w[2]], *lg) as usize;
            if ((block_sig[bit >> 3] >> (bit & 7)) & 1) == 0 {
                return false;
            }
        }
        true
    }

    /// Serializes this dictionary in exact Format 1 wire layout (`sift_cdict_serialize`).
    pub fn serialize<H: Host>(
        &mut self,
        host: &H,
        opts: &DictSerializeOpts,
    ) -> Result<Vec<u8>, SiftError> {
        let n = self.len() as u32;
        let base_form = opts.form & !DICT_FLAGS;
        if base_form == DICT_REF {
            return Err(SiftError::unsupported(
                "DICT_REF (minor 46 value store reference) is retired",
                "Use DICT_PLAIN, DICT_STRS, DICT_BLOCKS, DICT_LOOKUP, or DICT_LOOKUP_COUNT.",
            ));
        }

        if base_form == DICT_PLAIN {
            let mut out = Vec::with_capacity(DICT_HEAD + self.offsets.len() * 4 + self.bytes.len());
            out.extend_from_slice(&DICT_PLAIN.to_le_bytes());
            out.extend_from_slice(&n.to_le_bytes());
            for &off in &self.offsets {
                out.extend_from_slice(&off.to_le_bytes());
            }
            out.extend_from_slice(&self.bytes);
            return Ok(out);
        }

        if base_form == DICT_STRS {
            let pol = opts.policy.unwrap_or_default();
            let mut blob = Vec::new();
            encode_strs(&mut blob, &self.offsets, &self.bytes, &pol, None, host)?;
            let mut out = Vec::with_capacity(DICT_HEAD + blob.len());
            out.extend_from_slice(&DICT_STRS.to_le_bytes());
            out.extend_from_slice(&n.to_le_bytes());
            out.extend_from_slice(&blob);
            return Ok(out);
        }

        if n == 0 {
            return Err(SiftError::InvalidParam {
                msg: "block dictionary forms require at least 1 string".to_owned(),
            });
        }

        let mut form = if base_form == DICT_LOOKUP && self.rows.is_some() {
            DICT_LOOKUP_COUNT
        } else {
            base_form
        };
        if !matches!(form, DICT_BLOCKS | DICT_LOOKUP | DICT_LOOKUP_COUNT) {
            return Err(SiftError::InvalidParam {
                msg: format!("unsupported dictionary form {form}"),
            });
        }
        if matches!(form, DICT_LOOKUP | DICT_LOOKUP_COUNT) {
            self.ensure_sorted();
        }
        if opts.hashed {
            form |= DICT_HASHED;
        }
        if opts.pack_perm && matches!(form & !DICT_FLAGS, DICT_LOOKUP | DICT_LOOKUP_COUNT) {
            form |= DICT_PERM_PACKED;
        }

        let first_len = self.offsets[1] - self.offsets[0];
        let mut fixed = first_len;
        for c in 1..self.len() {
            if self.offsets[c + 1] - self.offsets[c] != fixed {
                fixed = 0;
                break;
            }
        }
        let nbytes = self.bytes.len() as u32;
        let nblk = self.len().div_ceil(DICT_BLOCK);

        let mut out = Vec::new();
        out.extend_from_slice(&form.to_le_bytes());
        out.extend_from_slice(&n.to_le_bytes());
        out.extend_from_slice(&fixed.to_le_bytes());
        out.extend_from_slice(&nbytes.to_le_bytes());

        let tab_pos = out.len();
        out.resize(tab_pos + (nblk + 1) * 4, 0);
        let blk0 = out.len();
        let mut boff = vec![0u32; nblk + 1];

        for b in 0..nblk {
            let lo = b * DICT_BLOCK;
            let cnt = DICT_BLOCK.min(self.len() - lo);
            let mut raw = Vec::new();
            if fixed == 0 {
                for i in 0..cnt {
                    raw.push((self.offsets[lo + i + 1] - self.offsets[lo + i]) as u8);
                }
            }
            raw.extend_from_slice(
                &self.bytes[self.offsets[lo] as usize..self.offsets[lo + cnt] as usize],
            );
            let rawlen = raw.len() as u16;
            let mut hdr = [0u8; DICT_BLOCK_HEAD];
            hdr[2] = (rawlen & 0xFF) as u8;
            hdr[3] = (rawlen >> 8) as u8;

            let compressed = opts.policy.as_ref().and_then(|pol| {
                let mut z = vec![0u8; raw.len() + 128];
                match pol.alg {
                    CcAlg::Lz4 => host
                        .lz4_compress(&raw, &mut z)
                        .ok()
                        .filter(|&cl| cl > 0 && cl < raw.len())
                        .map(|cl| (CcAlg::Lz4 as u8, z[..cl].to_vec())),
                    CcAlg::Zstd | CcAlg::ZstdDict | CcAlg::Auto => host
                        .zstd_compress(&raw, 1, &mut z)
                        .ok()
                        .filter(|&cl| cl > 0 && cl < raw.len())
                        .map(|cl| (CcAlg::Zstd as u8, z[..cl].to_vec())),
                    CcAlg::None => None,
                }
            });
            if let Some((alg, cbytes)) = compressed {
                hdr[0] = alg;
                out.extend_from_slice(&hdr);
                out.extend_from_slice(&cbytes);
            } else {
                out.extend_from_slice(&hdr);
                out.extend_from_slice(&raw);
            }
            boff[b + 1] = (out.len() - blk0) as u32;
        }
        for (i, &off) in boff.iter().enumerate() {
            out[tab_pos + i * 4..tab_pos + i * 4 + 4].copy_from_slice(&off.to_le_bytes());
        }

        let bform = form & !DICT_FLAGS;
        if bform == DICT_LOOKUP || bform == DICT_LOOKUP_COUNT {
            out.resize(align4(out.len()), 0);
            let sorted = self.sorted.as_deref().unwrap_or(&[]);
            if (form & DICT_PERM_PACKED) != 0 {
                let pb = perm_bits(n);
                let pbytes = perm_bytes(n, pb);
                let p0 = out.len();
                out.resize(p0 + pbytes, 0);
                for (i, &code) in sorted.iter().enumerate() {
                    put_bits_le(
                        &mut out[p0..],
                        i * pb as usize,
                        u64::from(code),
                        pb as usize,
                    );
                }
            } else {
                for &code in sorted {
                    out.extend_from_slice(&code.to_le_bytes());
                }
            }
            if bform == DICT_LOOKUP_COUNT {
                let rows = self.rows.as_deref().unwrap_or(&[]);
                put_dict_counts(sorted, rows, &mut out);
            }
            if (form & DICT_HASHED) != 0 {
                put_dict_hash(host, self, &mut out);
            }
        } else if (form & DICT_HASHED) != 0 {
            out.resize(align4(out.len()), 0);
            put_dict_hash(host, self, &mut out);
        }

        if opts.tsig {
            out.resize(align8(out.len()), 0);
            let lg = choose_tsig_lg(self, nblk);
            let sig = self.build_tsig(lg);
            out.extend_from_slice(&DICT_TSIG_MAGIC.to_le_bytes());
            out.extend_from_slice(&lg.to_le_bytes());
            out.extend_from_slice(&sig);
        }

        Ok(out)
    }

    /// Parses any Format 1 serialized dictionary (`sift_cdict_parse`) and returns `(dict, bytes_used)`.
    pub fn parse<H: Host>(host: &H, data: &[u8]) -> Result<(Self, usize), SiftError> {
        if data.len() < DICT_HEAD {
            return Err(corrupt_data("dictionary header truncated"));
        }
        let mut c = WireCursor::new(data);
        let raw_form = c.read_u32()?;
        let n = c.read_u32()?;
        let base_form = raw_form & !DICT_FLAGS;
        if base_form == DICT_REF {
            return Err(SiftError::unsupported(
                "DICT_REF (minor 46 shared value store dictionary) is not supported in 6.0",
                "Run REINDEX on the Format 1 index.",
            ));
        }

        if raw_form == DICT_PLAIN {
            let offs_bytes = (n as usize + 1) * 4;
            if c.remaining() < offs_bytes {
                return Err(corrupt_data("plain dictionary offsets truncated"));
            }
            let mut offsets = Vec::with_capacity(n as usize + 1);
            for _ in 0..=n {
                offsets.push(c.read_u32()?);
            }
            if offsets[0] != 0 {
                return Err(corrupt_data("plain dictionary offset[0] != 0"));
            }
            let nbytes = offsets[n as usize] as usize;
            let bytes = c.read_bytes(nbytes)?.to_vec();
            validate_dict_offsets(&offsets)?;
            let used = c.pos();
            return Ok((
                Self {
                    offsets,
                    bytes,
                    rows: None,
                    sorted: None,
                    hash_table: None,
                    tsig: None,
                    base_form: DICT_PLAIN,
                },
                used,
            ));
        }

        if raw_form == DICT_STRS {
            let (offsets, bytes) = decode_strs(&data[DICT_HEAD..], n, host)?;
            validate_dict_offsets(&offsets)?;
            return Ok((
                Self {
                    offsets,
                    bytes,
                    rows: None,
                    sorted: None,
                    hash_table: None,
                    tsig: None,
                    base_form: DICT_STRS,
                },
                data.len(),
            ));
        }

        // Block forms (2, 3, 4) with optional DICT_HASHED / DICT_PERM_PACKED / DICT_TSIG_MAGIC.
        if !matches!(base_form, DICT_BLOCKS | DICT_LOOKUP | DICT_LOOKUP_COUNT) {
            return Err(corrupt_data(format!(
                "unknown dictionary form 0x{raw_form:x}"
            )));
        }
        let hashed = (raw_form & DICT_HASHED) != 0;
        let packed = (raw_form & DICT_PERM_PACKED) != 0;
        if packed && base_form == DICT_BLOCKS {
            return Err(corrupt_data("DICT_PERM_PACKED invalid on DICT_BLOCKS"));
        }
        if data.len() < DICT_HEAD_LOOKUP {
            return Err(corrupt_data("block dictionary header truncated"));
        }
        let fixed = c.read_u32()?;
        let nbytes = c.read_u32()?;
        if n == 0
            || fixed as usize > SIFT_COL_DICT_MAX_ENTRY
            || (fixed != 0 && u64::from(n) * u64::from(fixed) != u64::from(nbytes))
        {
            return Err(corrupt_data("invalid block dictionary header fields"));
        }
        let nblk = (n as usize).div_ceil(DICT_BLOCK);
        let mut boff = Vec::with_capacity(nblk + 1);
        for _ in 0..=nblk {
            boff.push(c.read_u32()?);
        }
        if boff[0] != 0 {
            return Err(corrupt_data("block dictionary boff[0] != 0"));
        }
        for b in 0..nblk {
            if boff[b + 1] < boff[b] || ((boff[b + 1] - boff[b]) as usize) < DICT_BLOCK_HEAD {
                return Err(corrupt_data("block dictionary offsets invalid"));
            }
        }
        let blk0 = c.pos();
        let blk_end = blk0
            .checked_add(boff[nblk] as usize)
            .ok_or_else(|| corrupt_data("block dictionary size overflow"))?;
        if blk_end > data.len() {
            return Err(corrupt_data("block dictionary blocks truncated"));
        }

        let mut offsets = vec![0u32; n as usize + 1];
        let mut bytes = Vec::with_capacity(nbytes as usize);
        for b in 0..nblk {
            let lo = b * DICT_BLOCK;
            let cnt = DICT_BLOCK.min(n as usize - lo);
            let slice = &data[blk0 + boff[b] as usize..blk0 + boff[b + 1] as usize];
            let alg = slice[0];
            let rawlen = usize::from(u16::from_le_bytes([slice[2], slice[3]]));
            if rawlen > DICT_BLOCK_RAW_MAX {
                return Err(corrupt_data("dictionary block rawlen exceeds max"));
            }
            let raw_buf: Vec<u8> = if alg == 0 {
                if slice.len() - DICT_BLOCK_HEAD != rawlen {
                    return Err(corrupt_data("raw dictionary block length mismatch"));
                }
                slice[DICT_BLOCK_HEAD..].to_vec()
            } else if alg == CcAlg::Lz4 as u8 {
                let mut dst = vec![0u8; rawlen];
                host.lz4_decompress(&slice[DICT_BLOCK_HEAD..], &mut dst)?;
                dst
            } else if alg == CcAlg::Zstd as u8 {
                let mut dst = vec![0u8; rawlen];
                host.zstd_decompress(&slice[DICT_BLOCK_HEAD..], &mut dst)?;
                dst
            } else {
                return Err(corrupt_data(format!("unknown dict block alg {alg}")));
            };

            if fixed != 0 {
                if raw_buf.len() != cnt * fixed as usize {
                    return Err(corrupt_data("fixed-length dict block size mismatch"));
                }
                for i in 0..cnt {
                    offsets[lo + i] = bytes.len() as u32 + (i as u32) * fixed;
                }
                bytes.extend_from_slice(&raw_buf);
            } else {
                if raw_buf.len() < cnt {
                    return Err(corrupt_data("variable-length dict block truncated"));
                }
                let mut sum = 0usize;
                for i in 0..cnt {
                    offsets[lo + i] = (bytes.len() + sum) as u32;
                    sum += usize::from(raw_buf[i]);
                }
                if sum != raw_buf.len() - cnt {
                    return Err(corrupt_data("variable-length dict block sum mismatch"));
                }
                bytes.extend_from_slice(&raw_buf[cnt..]);
            }
        }
        if bytes.len() != nbytes as usize {
            return Err(corrupt_data("block dictionary total bytes mismatch"));
        }
        offsets[n as usize] = nbytes;
        validate_dict_offsets(&offsets)?;

        let mut pos = blk_end;
        let mut sorted = None;
        let mut rows = None;
        if base_form == DICT_LOOKUP || base_form == DICT_LOOKUP_COUNT {
            pos = align4(pos);
            let pb = if packed { perm_bits(n) } else { 0 };
            let pbytes = perm_bytes(n, pb);
            let pslice = data
                .get(pos..pos + pbytes)
                .ok_or_else(|| corrupt_data("dictionary permutation truncated"))?;
            let mut order = Vec::with_capacity(n as usize);
            if packed {
                for i in 0..n as usize {
                    let code = get_bits_le(pslice, i * pb as usize, pb as usize) as u32;
                    if code >= n {
                        return Err(corrupt_data("dictionary packed code out of range"));
                    }
                    order.push(code);
                }
            } else {
                let mut pc = WireCursor::new(pslice);
                for _ in 0..n {
                    let code = pc.read_u32()?;
                    if code >= n {
                        return Err(corrupt_data("dictionary code out of range"));
                    }
                    order.push(code);
                }
            }
            pos += pbytes;

            if base_form == DICT_LOOKUP_COUNT {
                let (cnts, cused) = parse_dict_counts(&data[pos..], n, &order)?;
                rows = Some(cnts);
                pos += cused;
            }
            sorted = Some(order);
        }

        let mut hash_table = None;
        if hashed {
            if base_form == DICT_BLOCKS {
                pos = align4(pos);
            }
            let ns = hash_slots(n);
            let hbytes = ns * 4;
            let hslice = data
                .get(pos..pos + hbytes)
                .ok_or_else(|| corrupt_data("dictionary hash table truncated"))?;
            let mut hc = WireCursor::new(hslice);
            let mut table = Vec::with_capacity(ns);
            for _ in 0..ns {
                table.push(hc.read_u32()?);
            }
            hash_table = Some(table);
            pos += hbytes;
        }

        let mut tsig = None;
        let tsig_pos = align8(pos);
        if tsig_pos + 8 <= data.len() {
            let magic = u32::from_le_bytes([
                data[tsig_pos],
                data[tsig_pos + 1],
                data[tsig_pos + 2],
                data[tsig_pos + 3],
            ]);
            if magic == DICT_TSIG_MAGIC {
                let lg = u32::from_le_bytes([
                    data[tsig_pos + 4],
                    data[tsig_pos + 5],
                    data[tsig_pos + 6],
                    data[tsig_pos + 7],
                ]);
                if !(DICT_TSIG_LO_LG..=DICT_TSIG_HI_LG).contains(&lg) {
                    return Err(corrupt_data(format!("invalid TSIG lg {lg}")));
                }
                let sig_bytes = nblk * ((1usize << lg) / 8);
                let sslice = data
                    .get(tsig_pos + 8..tsig_pos + 8 + sig_bytes)
                    .ok_or_else(|| corrupt_data("dictionary TSIG payload truncated"))?;
                tsig = Some((lg, sslice.to_vec()));
                pos = tsig_pos + 8 + sig_bytes;
            }
        }

        Ok((
            Self {
                offsets,
                bytes,
                rows,
                sorted,
                hash_table,
                tsig,
                base_form,
            },
            pos,
        ))
    }
}

fn validate_dict_offsets(offsets: &[u32]) -> Result<(), SiftError> {
    if offsets.is_empty() || offsets[0] != 0 {
        return Err(corrupt_data("dictionary offsets must start at 0"));
    }
    for w in offsets.windows(2) {
        if w[1] < w[0] || (w[1] - w[0]) as usize > SIFT_COL_DICT_MAX_ENTRY {
            return Err(corrupt_data(
                "dictionary entry offset invalid or > 255 bytes",
            ));
        }
    }
    Ok(())
}

fn put_dict_counts(sorted: &[u32], rows: &[u32], out: &mut Vec<u8>) {
    let n = sorted.len() as u32;
    let nb = count_nb(n);
    let mut recs = vec![0u32; (nb + 1) * 2];
    let mut cmin = vec![0u8; align4(nb)];
    let mut packed = Vec::new();
    let mut cum = 0u32;

    for b in 0..nb {
        let lo = b * DICT_BLOCK;
        let cnt = DICT_BLOCK.min(sorted.len() - lo);
        let mut least = u32::MAX;
        for i in 0..cnt {
            least = least.min(rows[sorted[lo + i] as usize]);
        }
        cmin[b] = least.min(255) as u8;
        let mut most = 0u32;
        for i in 0..cnt {
            most = most.max(rows[sorted[lo + i] as usize] - u32::from(cmin[b]));
        }
        let mut w = 0u32;
        while (most >> w) != 0 {
            w += 1;
        }
        recs[2 * b] = cum;
        recs[2 * b + 1] = packed.len() as u32;
        let p0 = packed.len();
        packed.resize(p0 + (DICT_BLOCK * w as usize) / 8, 0);
        for i in 0..cnt {
            let r = rows[sorted[lo + i] as usize];
            cum = cum.wrapping_add(r);
            let x = r - u32::from(cmin[b]);
            put_bits_le(&mut packed[p0..], i * w as usize, u64::from(x), w as usize);
        }
    }
    recs[2 * nb] = cum;
    recs[2 * nb + 1] = packed.len() as u32;
    for v in &recs {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&cmin);
    out.extend_from_slice(&packed);
}

fn parse_dict_counts(data: &[u8], n: u32, sorted: &[u32]) -> Result<(Vec<u32>, usize), SiftError> {
    let nb = count_nb(n);
    let head_len = count_head_bytes(n);
    if data.len() < head_len {
        return Err(corrupt_data("DICT_LOOKUP_COUNT header truncated"));
    }
    let mut c = WireCursor::new(data);
    let mut base = Vec::with_capacity(nb + 1);
    let mut off = Vec::with_capacity(nb + 1);
    for _ in 0..=nb {
        base.push(c.read_u32()?);
        off.push(c.read_u32()?);
    }
    let cmin = c.read_bytes(align4(nb))?;
    let total_packed = off[nb] as usize;
    let packed = c.read_bytes(total_packed)?;
    let mut rows = vec![0u32; n as usize];
    for b in 0..nb {
        let lo = b * DICT_BLOCK;
        let cnt = DICT_BLOCK.min(n as usize - lo);
        if off[b + 1] < off[b] || (off[b + 1] - off[b]) % 8 != 0 {
            return Err(corrupt_data("DICT_LOOKUP_COUNT block offset invalid"));
        }
        let w = ((off[b + 1] - off[b]) / 8) as usize;
        if w > 32 {
            return Err(corrupt_data("DICT_LOOKUP_COUNT bit width > 32"));
        }
        let bslice = &packed[off[b] as usize..off[b + 1] as usize];
        for i in 0..cnt {
            let x = get_bits_le(bslice, i * w, w) as u32;
            rows[sorted[lo + i] as usize] = x + u32::from(cmin[b]);
        }
    }
    Ok((rows, head_len + total_packed))
}

fn put_dict_hash<H: Host>(host: &H, d: &F1Dict, out: &mut Vec<u8>) {
    let n = d.len() as u32;
    let ns = hash_slots(n);
    let cb = hash_cb(n);
    let mut table = vec![0u32; ns];
    for c in 0..n {
        let s = d.get(c).unwrap_or(&[]);
        let h = host.hash_bytes_ext(s, 0);
        let mut i = hash_pos(h, ns);
        loop {
            if table[i] == 0 {
                table[i] = hash_slot_val(h, cb, c);
                break;
            }
            i += 1;
            if i == ns {
                i = 0;
            }
        }
    }
    for slot in &table {
        out.extend_from_slice(&slot.to_le_bytes());
    }
}

fn choose_tsig_lg(d: &F1Dict, nblk: usize) -> u32 {
    let ns = nblk.clamp(1, 16);
    let mut distinct = 0u64;
    for k in 0..ns {
        let lo = (k * nblk / ns) * DICT_BLOCK;
        let hi = (lo + DICT_BLOCK).min(d.len());
        let mut seen: HashMap<[u8; 3], ()> = HashMap::new();
        for c in lo..hi {
            if let Some(s) = d.get(c as u32) {
                for w in s.windows(3) {
                    seen.insert([w[0], w[1], w[2]], ());
                }
            }
        }
        distinct += seen.len() as u64;
    }
    distinct /= ns as u64;
    let mut lg = DICT_TSIG_LO_LG;
    while lg < DICT_TSIG_HI_LG && (1u64 << lg) < distinct {
        lg += 1;
    }
    lg
}
