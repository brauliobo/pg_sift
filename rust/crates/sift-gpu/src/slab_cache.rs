//! Pure-Rust Vulkan VRAM slab cache index, intrusive per-slab LRU lists,
//! open-addressed hash table with backward-shift deletion, and table sizing.

use crate::vk_consts::{
    SIFT_VK_CACHE_MIN, SIFT_VK_VRAM_FIXED, SLAB_BYTES, SLAB_WORDS, VK_ENT_NONE,
};
use crate::vk_types::SiftVkKey;

pub const ENT_PER_SLAB: u64 = 1024;
pub const ENT_START_SLAB: u64 = 128;

#[derive(Copy, Clone, Debug)]
pub struct Slab {
    pub used: u32,
    pub ent_head: u32,
    pub ent_count: u32,
    pub stamp: u64,
    pub pin: u64,
    pub slab_gen: u64,
    pub held: bool,
}

impl Default for Slab {
    fn default() -> Self {
        Self {
            used: 0,
            ent_head: VK_ENT_NONE,
            ent_count: 0,
            stamp: 0,
            pin: 0,
            slab_gen: 0,
            held: false,
        }
    }
}

#[derive(Copy, Clone, Default, Debug)]
pub struct Ent {
    pub key: SiftVkKey,
    pub desc: [u32; 8],
    pub hash: u32,
    pub slab: u32,
    pub slab_prev: u32,
    pub slab_next: u32,
    pub used: u8,
}

pub fn vk_key_hash(k: &SiftVkKey) -> u64 {
    let words = [
        u64::from(k.spc) | (u64::from(k.db) << 32),
        k.rel,
        u64::from(k.part_id) | (u64::from(k.col_id) << 32),
        k.part_gen,
        u64::from(k.granule_id) | (u64::from(k.flags) << 32),
    ];
    let mut h = 0x9E37_79B9_7F4A_7C15u64;
    for w in words {
        h ^= w
            .wrapping_add(0x9E37_79B9_7F4A_7C15)
            .wrapping_add(h << 6)
            .wrapping_add(h >> 2);
        h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
        h ^= h >> 33;
    }
    h
}

pub fn cache_slabs_for_budget(max_storage_buffer_range: u32, envelope: u64, bytes: u64) -> u32 {
    let limit = u64::from(max_storage_buffer_range).min((4u64 << 30) - SLAB_BYTES);
    let room = if envelope > SIFT_VK_VRAM_FIXED {
        envelope - SIFT_VK_VRAM_FIXED
    } else {
        SIFT_VK_CACHE_MIN
    };
    (bytes.min(limit).min(room) / SLAB_BYTES) as u32
}

pub fn compute_ent_sizes(nslab: u32) -> (u32, u32) {
    let mut nent_max = 4096u32;
    while u64::from(nent_max) < u64::from(nslab) * ENT_PER_SLAB * 2 {
        nent_max <<= 1;
    }
    let mut nent = 4096u32;
    while u64::from(nent) < u64::from(nslab) * ENT_START_SLAB * 2 {
        nent <<= 1;
    }
    (nent, nent_max)
}

pub fn cache_find_idx_raw(ent: &[Ent], k: &SiftVkKey) -> Option<usize> {
    if ent.is_empty() {
        return None;
    }
    let h = vk_key_hash(k) as u32;
    let mask = (ent.len() as u32) - 1;
    let mut i = h & mask;
    loop {
        let e = &ent[i as usize];
        if e.used == 0 {
            return None;
        }
        if e.hash == h && e.key == *k {
            return Some(i as usize);
        }
        i = (i + 1) & mask;
    }
}

pub fn slab_link(slab: &mut [Slab], ent: &mut [Ent], idx: u32) {
    let si = ent[idx as usize].slab as usize;
    let head = slab[si].ent_head;
    ent[idx as usize].slab_prev = VK_ENT_NONE;
    ent[idx as usize].slab_next = head;
    if head != VK_ENT_NONE {
        ent[head as usize].slab_prev = idx;
    }
    slab[si].ent_head = idx;
    slab[si].ent_count += 1;
}

pub fn slab_unlink(slab: &mut [Slab], ent: &mut [Ent], idx: u32) {
    let e = ent[idx as usize];
    let si = e.slab as usize;
    if e.slab_prev != VK_ENT_NONE {
        ent[e.slab_prev as usize].slab_next = e.slab_next;
    } else {
        slab[si].ent_head = e.slab_next;
    }
    if e.slab_next != VK_ENT_NONE {
        ent[e.slab_next as usize].slab_prev = e.slab_prev;
    }
    slab[si].ent_count = slab[si].ent_count.saturating_sub(1);
}

pub fn slab_moved(slab: &mut [Slab], ent: &mut [Ent], to: u32) {
    let e = ent[to as usize];
    if e.slab_prev != VK_ENT_NONE {
        ent[e.slab_prev as usize].slab_next = to;
    } else {
        slab[e.slab as usize].ent_head = to;
    }
    if e.slab_next != VK_ENT_NONE {
        ent[e.slab_next as usize].slab_prev = to;
    }
}

pub fn cache_delete_slot(slab: &mut [Slab], ent: &mut [Ent], used: &mut u32, mut hole: u32) {
    let mask = (ent.len() as u32) - 1;
    let mut cur = hole;
    slab_unlink(slab, ent, hole);
    *used = used.saturating_sub(1);
    loop {
        cur = (cur + 1) & mask;
        let e = ent[cur as usize];
        if e.used == 0 {
            break;
        }
        if (cur.wrapping_sub(e.hash) & mask) >= (cur.wrapping_sub(hole) & mask) {
            ent[hole as usize] = e;
            slab_moved(slab, ent, hole);
            hole = cur;
        }
    }
    ent[hole as usize].used = 0;
}

pub fn slab_evict(
    slab: &mut [Slab],
    ent: &mut [Ent],
    used: &mut u32,
    evict_gen: &mut u64,
    si: usize,
) {
    while slab[si].ent_head != VK_ENT_NONE {
        let head = slab[si].ent_head;
        cache_delete_slot(slab, ent, used, head);
    }
    slab[si].used = 0;
    slab[si].slab_gen += 1;
    *evict_gen += 1;
}

pub fn slab_lru(slab: &[Slab], nslab: usize, done_batch: u64) -> Option<usize> {
    let mut best: Option<usize> = None;
    for (i, s) in slab.iter().enumerate().take(nslab) {
        if (s.ent_head != VK_ENT_NONE || s.used > 0)
            && s.pin <= done_batch
            && !s.held
            && best.is_none_or(|b| s.stamp < slab[b].stamp)
        {
            best = Some(i);
        }
    }
    best
}

#[allow(clippy::too_many_arguments)]
pub fn slab_for(
    slab: &mut [Slab],
    ent: &mut [Ent],
    nslab: usize,
    cur: i64,
    done_batch: u64,
    used: &mut u32,
    evict_gen: &mut u64,
    words: u32,
) -> Option<usize> {
    if cur >= 0 {
        let c = cur as usize;
        if slab[c].used + words <= SLAB_WORDS {
            return Some(c);
        }
    }
    let mut fit: Option<usize> = None;
    for (i, s) in slab.iter().enumerate().take(nslab) {
        if s.used > 0 && s.used + words <= SLAB_WORDS && fit.is_none_or(|f| s.used > slab[f].used) {
            fit = Some(i);
        }
    }
    if fit.is_some() {
        return fit;
    }
    for (i, s) in slab.iter().enumerate().take(nslab) {
        if s.used == 0 && s.pin <= done_batch {
            return Some(i);
        }
    }
    if let Some(best) = slab_lru(slab, nslab, done_batch) {
        slab_evict(slab, ent, used, evict_gen, best);
        return Some(best);
    }
    None
}

pub fn ent_grow_table(slab: &mut [Slab], ent: &mut Vec<Ent>, nslab: usize) -> i64 {
    let old_n = ent.len();
    let n = old_n * 2;
    let mask = (n as u32) - 1;
    let old = core::mem::replace(ent, vec![Ent::default(); n]);
    for s in slab.iter_mut().take(nslab) {
        s.ent_head = VK_ENT_NONE;
        s.ent_count = 0;
    }
    for e in old {
        if e.used == 0 {
            continue;
        }
        let mut j = e.hash & mask;
        while ent[j as usize].used != 0 {
            j = (j + 1) & mask;
        }
        ent[j as usize] = e;
        slab_link(slab, ent, j);
    }
    ((n - old_n) * core::mem::size_of::<Ent>()) as i64
}

pub fn release_held_slabs(slab: &mut [Slab], nslab: usize) {
    for s in slab.iter_mut().take(nslab) {
        s.held = false;
    }
}
