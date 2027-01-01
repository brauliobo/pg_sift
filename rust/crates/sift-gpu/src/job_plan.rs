//! Pure-Rust Vulkan job memory sizing, hash table layout, and chunk descriptor
//! word calculations (`#![forbid(unsafe_code)]`).

use crate::vk_consts::{
    SIFT_VK_DC_ALL_NULL, SIFT_VK_DC_ALL_VALID, SIFT_VK_FIN_DENSE_COUNT, SIFT_VK_FIN_GROUPS, SIFT_VK_FIN_TOPK,
    SIFT_VK_MAX_DENSE_WORDS, SIFT_VK_SLAB_BYTES, SiftVkTopk,
};
use crate::vk_types::{SIFT_VK_CF_ALL_NULL, SIFT_VK_CF_ALL_VALID};

#[derive(Copy, Clone, Debug, Default)]
pub struct HashSizingInput {
    pub finish: u32,
    pub nkeys: u32,
    pub naggs: u32,
    pub est_groups: u64,
    pub dense_span: [u32; 2],
    pub topk: SiftVkTopk,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct HashSizingOut {
    pub groups: u32,
    pub stride: u32,
    pub ht_mask: u32,
    pub ht_maxload: u32,
    pub ht_bytes: u64,
    pub out_bytes: u64,
    pub cand_cap: u32,
}

impl HashSizingOut {
    /// A claim increments the counter before checking the load limit. An overflow
    /// below that count is a stalled probe. Partial jobs already have row masks.
    pub fn needs_serial_probe(&self, used: u64, retry_words: u32) -> bool {
        retry_words == 0 && used <= u64::from(self.ht_maxload)
    }
}

pub fn pow2_ge(x: u64) -> u32 {
    let mut p = 4096u32;
    while u64::from(p) < x && p < (1u32 << 30) {
        p <<= 1;
    }
    p
}

pub fn plan_finish_sizing(inp: &HashSizingInput, p: &mut HashSizingOut) -> bool {
    if inp.finish == SIFT_VK_FIN_GROUPS {
        return true;
    }
    p.out_bytes = 0;
    if inp.finish == SIFT_VK_FIN_TOPK {
        let rec_b = u64::from(p.stride - 1) * 8;
        p.cand_cap = (SIFT_VK_SLAB_BYTES / rec_b).min(u64::from(p.ht_maxload)) as u32;
        p.out_bytes = u64::from(p.cand_cap) * rec_b;
        return inp.topk.k > 0 && (1..=2).contains(&inp.topk.ncomp);
    }
    if inp.finish == SIFT_VK_FIN_DENSE_COUNT {
        if !(2..=3).contains(&inp.nkeys) {
            return false;
        }
        let mut g = 1u64;
        for j in 0..(inp.nkeys - 1) as usize {
            g = g.saturating_mul(u64::from(inp.dense_span[j]));
        }
        p.groups = g as u32;
        p.out_bytes = g * 8;
        return g > 0 && g <= u64::from(SIFT_VK_MAX_DENSE_WORDS);
    }
    inp.nkeys >= 1
}

pub fn hash_bytes_total(finish: u32, retry_words: u32, p: &HashSizingOut) -> u64 {
    let out =
        if finish == SIFT_VK_FIN_TOPK { u64::from(p.ht_maxload) * u64::from(p.stride - 1) * 8 } else { p.out_bytes };
    p.ht_bytes + out + u64::from(retry_words) * 8
}

pub fn size_hash_plan(inp: &HashSizingInput, retry_words: u32, room: u64, p: &mut HashSizingOut) -> bool {
    let est = if inp.est_groups != 0 { inp.est_groups } else { 4096 };
    p.stride = inp.nkeys + 3 + 3 * inp.naggs;
    let mut slots = u64::from(pow2_ge(est * 2));
    while slots >= 4096 {
        p.ht_mask = (slots as u32) - 1;
        p.ht_maxload = ((slots / 4) * 3) as u32;
        p.ht_bytes = slots * u64::from(p.stride) * 8;
        p.out_bytes = u64::from(p.ht_maxload) * u64::from(p.stride - 1) * 8;
        if !plan_finish_sizing(inp, p) {
            return false;
        }
        if hash_bytes_total(inp.finish, retry_words, p) <= room {
            return true;
        }
        slots >>= 1;
    }
    false
}

/// The bytes of the hash table of a job and of what is read back of it, when room is no limit.
pub fn hash_table_need(inp: &HashSizingInput) -> u64 {
    let mut out = HashSizingOut::default();
    if size_hash_plan(inp, 0, u64::MAX, &mut out) { hash_bytes_total(inp.finish, 0, &out) } else { 0 }
}

#[inline]
pub const fn round2(x: u32) -> u32 {
    (x + 1) & !1
}

pub fn dcol_words_for(nrows: u32, w: u32, flags: u32) -> (u32, u32) {
    let dw = if w != 0 { round2((nrows * w).div_ceil(4)) } else { 0 };
    let vw = if (flags & (SIFT_VK_CF_ALL_VALID | SIFT_VK_CF_ALL_NULL)) != 0 { 0 } else { round2(nrows.div_ceil(32)) };
    (dw + vw, vw)
}

pub fn set_chunk_desc(nrows: u32, w: u32, flags: u32, base: i64, woff: u32, vw: u32) -> [u32; 8] {
    let dw = if w != 0 { round2((nrows * w).div_ceil(4)) } else { 0 };
    let voff = if (flags & SIFT_VK_CF_ALL_NULL) != 0 {
        SIFT_VK_DC_ALL_NULL
    } else if vw == 0 {
        SIFT_VK_DC_ALL_VALID
    } else {
        woff + dw
    };
    let base_u = base as u64;
    [woff, voff, base_u as u32, (base_u >> 32) as u32, w, nrows, 0, 0]
}
