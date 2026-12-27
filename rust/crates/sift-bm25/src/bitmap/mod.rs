//! Portable ctid posting codec (`sift_bitmap`): Elias-Fano `LIST`, `GROUPED`
//! (`BITMAP` / `ARRAY` / `PACKED` containers, 32-bit & 64-bit `poff`), standalone chunks,
//! `gallop_tid`, `om_scan`, `ef_pack`, and composable group cursors (`AND`, `OR`, `ANDNOT`).
//!
//! Matches `src/bm25/bitmap/{bitmap.h,int.h,kern.h,bitmap.c}` and `src/bm25/blob.c` byte-for-byte.

pub mod blob;
pub mod check;
pub mod chunk;
pub mod combinator;
pub mod ffi_wrap;

pub use blob::{ListEncoder, ef_decode, ef_pack, ef_rank, encode_blob, encode_blob_size};
pub use check::{
    blob_kind, blob_n, check_blob, decode_blob_tids, decode_group_payload, decode_keylist,
};
pub use chunk::{
    chunk_check, chunk_count, chunk_encode, chunk_offsets, chunk_pagemask, chunk_width, grp_and2,
    grp_andnot, grp_count, grp_count_mask, grp_or2, grp_tids, offmask_and, offmask_andnot,
    offmask_or, offmask_popcount,
};
pub use ffi_wrap::{
    check_blob_cstr, chunk_check_cstr, chunk_decode_array_into, chunk_encode_with_scan,
    decode_keylist_cstr,
};

use crate::{SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SIFT_SB_SHIFT};
use sift_abi::bytes::u32_at;

pub const SIFT_GROUP_SHIFT: u32 = SIFT_SB_SHIFT;
pub const SIFT_GROUP_PAGES: usize = SIFT_SB_PAGES;
pub const SIFT_MAX_OFF: u32 = 512;
pub const SIFT_LIST_OB_MAX: u8 = 9;
pub const SIFT_MAX_W: usize = 64;
pub const SIFT_LIST_BLOCK: usize = 256;

pub const SIFT_BLOB_LIST: u8 = 1;
pub const SIFT_BLOB_GROUPED: u8 = 2;

pub const SIFT_F_TF: u8 = 1;
pub const SIFT_F_POFF64: u8 = 2;

pub const PACKED_TYPE: u8 = 0xE0;
pub const PACKED_W: [u8; 11] = [1, 2, 4, 8, 16, 24, 32, 40, 48, 56, 64];

/// Heap document key: `(block << 16) | offset`, where `offset` is 1-based (`1..=512`).
pub type SiftTid = u64;

#[inline]
pub const fn sift_tid(blk: u32, off: u16) -> SiftTid {
    ((blk as u64) << 16) | (off as u64)
}

#[inline]
pub const fn tid_blk(t: SiftTid) -> u32 {
    (t >> 16) as u32
}

#[inline]
pub const fn tid_off(t: SiftTid) -> u32 {
    (t & 0xFFFF) as u32
}

#[inline]
pub const fn tid_gid(t: SiftTid) -> u32 {
    (t >> (16 + SIFT_GROUP_SHIFT)) as u32
}

/// Container type policy for `GROUPED` blobs and standalone chunks (`SIFT_CT_*`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum ContainerType {
    #[default]
    Auto,
    Bitmap,
    Array,
    Packed,
}

/// Forced or cost-selected posting blob format.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum BlobKind {
    List,
    Grouped,
}

/// Options for [`encode_blob`] matching `sift_enc_opts`.
#[derive(Copy, Clone, Debug)]
pub struct EncodeOpts {
    pub kind: Option<BlobKind>,
    pub ctype: ContainerType,
    pub bias: f64,
    pub store_tf: bool,
    pub poff64: bool,
}

impl Default for EncodeOpts {
    fn default() -> Self {
        Self {
            kind: None,
            ctype: ContainerType::Auto,
            bias: 1.0,
            store_tf: false,
            poff64: false,
        }
    }
}

/// Decoded view of one 256-page superblock group (`sift_grp`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftGrp {
    pub gid: u32,
    pub w: usize,
    pub base: u32,
    pub n: u32,
    pub pages: [u64; SIFT_PAGEMASK_WORDS],
    pub off: Vec<u8>,
}

#[inline]
pub const fn nbits64(x: u64) -> u32 {
    if x == 0 { 0 } else { 64 - x.leading_zeros() }
}

#[inline]
pub const fn w_for(maxoff: u32) -> usize {
    let b = maxoff.div_ceil(8);
    if b <= 1 {
        1
    } else if b <= 2 {
        2
    } else if b <= 4 {
        4
    } else {
        ((b + 7) & !7) as usize
    }
}

#[inline]
pub const fn group_width_ok(w: usize) -> bool {
    w > 0 && ((w <= 8 && (w & (w - 1)) == 0) || (w <= SIFT_MAX_W && (w & 7) == 0))
}

#[inline]
pub const fn packed_w_of(ctype: u8) -> usize {
    let idx = (ctype & 0x1F) as usize;
    if idx < PACKED_W.len() {
        PACKED_W[idx] as usize
    } else {
        0
    }
}

#[inline]
pub fn packed_type(w: usize) -> u8 {
    let idx = PACKED_W
        .iter()
        .position(|&pw| usize::from(pw) == w)
        .unwrap_or(0);
    PACKED_TYPE | (idx as u8)
}

#[inline]
pub const fn packed_bytes(n: u32, ob: u32) -> usize {
    33 + ((n as u64) * (ob as u64)).div_ceil(8) as usize + (n as usize).div_ceil(8)
}

#[inline]
pub const fn ef_l(u: u64, cnt: u32) -> u32 {
    if u > cnt as u64 {
        nbits64(u / (cnt as u64)) - 1
    } else {
        0
    }
}

#[inline]
pub const fn ef_lows(cnt: u32, l: u32) -> usize {
    ((cnt as u64) * (l as u64)).div_ceil(8) as usize
}

#[inline]
pub const fn ef_highs(u: u64, cnt: u32, l: u32) -> usize {
    ((cnt as u64) + ((u - 1) >> l)).div_ceil(8) as usize
}

#[inline]
pub const fn grouped_table_bytes(ng: u32, poff64: bool) -> usize {
    let g = ng as usize;
    if poff64 {
        24 + 16 * g
    } else {
        12 + 4 * (3 * g + 2)
    }
}

#[inline]
pub const fn tf_quant(tf: u8) -> u8 {
    if tf > 15 {
        15
    } else if tf == 0 {
        1
    } else {
        tf
    }
}

#[inline]
pub fn popcount(data: &[u8]) -> u64 {
    let mut c = 0u64;
    let mut chunks = data.chunks_exact(8);
    for ch in &mut chunks {
        let w = u64::from_le_bytes([ch[0], ch[1], ch[2], ch[3], ch[4], ch[5], ch[6], ch[7]]);
        c += u64::from(w.count_ones());
    }
    for &b in chunks.remainder() {
        c += u64::from(b.count_ones());
    }
    c
}

#[inline]
pub const fn pages_empty(p: &[u64; 4]) -> bool {
    (p[0] | p[1] | p[2] | p[3]) == 0
}

#[inline]
pub const fn pages_count(p: &[u64; 4]) -> u32 {
    p[0].count_ones() + p[1].count_ones() + p[2].count_ones() + p[3].count_ones()
}

/// Scans canonical 8-word offset masks across pages, returning `(total_count, max_bit_1based)`.
/// Mirrors `om_scan` in `src/bm25/bitmap/kern.h`.
pub fn om_scan(om: &[u64]) -> (u32, u32) {
    let mut count = 0u32;
    let mut maxbit = 1u32;
    for (k, &w) in om.iter().enumerate() {
        if w == 0 {
            continue;
        }
        let top = ((k & 7) as u32) * 64 + nbits64(w);
        count += w.count_ones();
        if top > maxbit {
            maxbit = top;
        }
    }
    (count, maxbit)
}

#[inline]
fn gallop_ge<T: Ord>(
    slice: &[T],
    start: usize,
    target: T,
    below: impl FnOnce(&[T], T) -> usize,
) -> usize {
    let mut step = 1usize;
    let mut lo = start;
    let mut hi = start;
    while hi < slice.len() && slice[hi] < target {
        lo = hi + 1;
        hi = hi.saturating_add(step);
        step = step.saturating_mul(2);
    }
    hi = hi.min(slice.len());
    while hi > lo + 64 {
        let mid = lo + (hi - lo) / 2;
        if slice[mid] < target {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if hi > lo + 8 {
        return lo + below(&slice[lo..hi], target);
    }
    lo + slice[lo..hi].partition_point(|x| *x < target)
}

#[inline]
pub fn gallop_tid(
    tids: &[SiftTid],
    start: usize,
    gid: u32,
    below: impl FnOnce(&[u64], u64) -> usize,
) -> usize {
    gallop_ge(
        tids,
        start,
        u64::from(gid) << (16 + SIFT_GROUP_SHIFT),
        below,
    )
}

pub fn gallop32(keys: &[u32], start: usize, target: u64) -> usize {
    let Ok(t) = u32::try_from(target) else {
        return keys.len();
    };
    gallop_ge(keys, start, t, |values, limit| {
        values.iter().filter(|&&x| x < limit).count()
    })
}

#[inline]
pub(crate) fn decode_array_entry(entries: &[u8], k: usize, w: usize) -> (u32, u32) {
    if w <= 32 {
        let e = u32::from(u16::from_le_bytes([entries[2 * k], entries[2 * k + 1]]));
        (e >> 8, e & 0xFF)
    } else {
        let e = u32::from_le_bytes([
            entries[4 * k],
            entries[4 * k + 1],
            entries[4 * k + 2],
            entries[4 * k + 3],
        ]);
        (e >> 16, e & 0xFFFF)
    }
}

#[derive(Copy, Clone)]
pub(crate) struct GroupedTableLayout {
    pub(crate) key_off: usize,
    pub(crate) base_off: usize,
    pub(crate) poff_off: usize,
    pub(crate) p64: bool,
}

impl GroupedTableLayout {
    #[inline]
    pub(crate) const fn new(ng: u32, p64: bool) -> Self {
        let key_off = 12usize;
        let n = ng as usize;
        let base_off = if p64 {
            key_off + 4 * n
        } else {
            key_off + 4 * n + 4 * (n + 1)
        };
        let poff_off = if p64 {
            base_off + 4 * (n + 1)
        } else {
            key_off + 4 * n
        };
        Self {
            key_off,
            base_off,
            poff_off,
            p64,
        }
    }

    #[inline]
    pub(crate) fn read_poff(&self, blob: &[u8], idx: usize) -> u64 {
        if self.p64 {
            let o = self.poff_off + 8 * idx;
            u64::from_le_bytes([
                blob[o],
                blob[o + 1],
                blob[o + 2],
                blob[o + 3],
                blob[o + 4],
                blob[o + 5],
                blob[o + 6],
                blob[o + 7],
            ])
        } else {
            u64::from(u32_at(blob, self.poff_off + 4 * idx))
        }
    }
}

#[inline]
pub(crate) fn read_pages4(src: &[u8]) -> [u64; 4] {
    let mut pages = [0u64; 4];
    for (i, pw) in pages.iter_mut().enumerate() {
        let o = i * 8;
        *pw = u64::from_le_bytes([
            src[o],
            src[o + 1],
            src[o + 2],
            src[o + 3],
            src[o + 4],
            src[o + 5],
            src[o + 6],
            src[o + 7],
        ]);
    }
    pages
}

#[inline]
pub(crate) const fn key_of(t: SiftTid, ob: u32) -> u64 {
    ((tid_blk(t) as u64) << ob) | ((tid_off(t) - 1) as u64)
}

#[inline]
pub(crate) fn ld_upto8(src: &[u8]) -> u64 {
    let mut buf = [0u8; 8];
    let n = src.len().min(8);
    buf[..n].copy_from_slice(&src[..n]);
    u64::from_le_bytes(buf)
}

#[inline]
pub(crate) fn ldn(p: &[u8], w: usize) -> u64 {
    match w {
        1 => u64::from(p[0]),
        2 => u64::from(u16::from_le_bytes([p[0], p[1]])),
        4 => u64::from(u32::from_le_bytes([p[0], p[1], p[2], p[3]])),
        _ => u64::from_le_bytes([p[0], p[1], p[2], p[3], p[4], p[5], p[6], p[7]]),
    }
}

#[inline]
pub(crate) fn stn(p: &mut [u8], w: usize, x: u64) {
    match w {
        1 => p[0] = x as u8,
        2 => p[..2].copy_from_slice(&(x as u16).to_le_bytes()),
        4 => p[..4].copy_from_slice(&(x as u32).to_le_bytes()),
        _ => p[..8].copy_from_slice(&x.to_le_bytes()),
    }
}
