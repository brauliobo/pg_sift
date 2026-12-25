#![forbid(unsafe_code)]

//! Safe open-addressed hash-set sampling and pair-cardinality counting
//! drained from `src/col/f1/keycols/pg_sample.c` + in-memory rowfile block queue
//! drained from `src/col/f1/rowfile.c`.

use std::collections::VecDeque;

const SIFT_FIB64_MUL: u64 = 0x9E37_79B9_7F4A_7C15;
use sift_abi::hash::SIFT_XXP64_2;

/// Fibonacci hash helper matching `sift_fib64` in `src/core/hash.h`.
#[inline]
#[must_use]
pub const fn fib64(x: u64) -> u64 {
    x.wrapping_mul(SIFT_FIB64_MUL)
}

/// Inserts a non-zero key `k` into a power-of-two open-addressed `set`, incrementing `*seen`
/// iff newly inserted (`pg_sample.c:sift_r3_kc_cube_sample`).
#[inline]
pub fn cube_set_insert(set: &mut [u64], seen: &mut u32, k: u64) -> bool {
    let mask = set.len() - 1;
    let mut at = ((k >> 40) as usize) & mask;
    loop {
        if set[at] == 0 {
            set[at] = k;
            *seen += 1;
            return true;
        }
        if set[at] == k {
            return false;
        }
        at = (at + 1) & mask;
    }
}

/// Counts distinct `(x, y)` key pairs up to `limit` using an open-addressed table `tab`
/// (`pg_sample.c:sift_r3_kc_rows_sample`). Returns `Some(cells)` if `cells <= limit`, else `None`.
pub fn rows_pair_count_cells(kx: &[u64], ky: &[u64], limit: u32, tab: &mut [u64]) -> Option<u32> {
    tab.fill(0);
    let mask = tab.len() - 1;
    let mut cells = 0u32;
    for (&a, &b) in kx.iter().zip(ky) {
        if cells > limit {
            return None;
        }
        let h = fib64(a ^ b.wrapping_mul(SIFT_XXP64_2)) | 1;
        let mut at = ((h >> 40) as usize) & mask;
        loop {
            if tab[at] == 0 {
                tab[at] = h;
                cells += 1;
                break;
            }
            if tab[at] == h {
                break;
            }
            at = (at + 1) & mask;
        }
    }
    (cells <= limit).then_some(cells)
}

/// Inserts hash `h` into a 50%-capped open-addressed array/element sample set (`pg_sample.c:r3_arr_set_add`).
pub fn arr_set_insert(slot: &mut [u64], count: &mut u64, mut h: u64) -> bool {
    let mask = (slot.len() as u64) - 1;
    h |= 1;
    if *count >= (mask >> 1) {
        return false;
    }
    let mut p = (h >> 20) & mask;
    loop {
        let idx = p as usize;
        if slot[idx] == h {
            return false;
        }
        if slot[idx] == 0 {
            slot[idx] = h;
            *count += 1;
            return true;
        }
        p = (p + 1) & mask;
    }
}

/// In-memory compressed block queue replacing `MemBlock` linked list in `src/col/f1/rowfile.c`.
#[derive(Debug, Default)]
pub struct RowFileMemQueue {
    blocks: VecDeque<(u32, Vec<u8>)>,
}

impl RowFileMemQueue {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, raw_len: u32, stored: &[u8]) {
        self.blocks.push_back((raw_len, stored.to_vec()));
    }

    pub fn pop(&mut self) -> Option<(u32, Vec<u8>)> {
        self.blocks.pop_front()
    }
}

/// Encodes `(xmin, cmin)` as two LEB128 varints into `dst`, returning bytes written (`rowfile.c`).
pub fn rowfile_encode_ver(xmin: u32, cmin: u32, dst: &mut [u8]) -> usize {
    let mut pos = 0usize;
    for mut v in [u64::from(xmin), u64::from(cmin)] {
        while v >= 0x80 {
            dst[pos] = ((v & 0x7f) as u8) | 0x80;
            pos += 1;
            v >>= 7;
        }
        dst[pos] = v as u8;
        pos += 1;
    }
    pos
}

/// Decodes `(xmin, cmin)` from two LEB128 varints at the start of `src`, returning `(xmin, cmin, consumed)`.
#[must_use]
pub fn rowfile_decode_ver(src: &[u8]) -> Option<(u32, u32, usize)> {
    let mut pos = 0usize;
    let mut out = [0u32; 2];
    for slot in &mut out {
        let mut v = 0u64;
        let mut shift = 0u32;
        loop {
            let b = *src.get(pos)?;
            pos += 1;
            v |= u64::from(b & 0x7f) << shift;
            if (b & 0x80) == 0 {
                break;
            }
            shift += 7;
            if shift >= 64 {
                return None;
            }
        }
        *slot = v as u32;
    }
    Some((out[0], out[1], pos))
}
