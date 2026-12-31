//! Pure-Rust Space-Saving heavy-hitter and HyperLogLog NDV accumulators for
//! Format 2 partition MStats (`#![forbid(unsafe_code)]`).

use crate::kll::Kll;

pub const SS_HT_LEN: usize = 128;
pub const SS_CAP: usize = 64;
pub const SS_HT_MASK: usize = SS_HT_LEN - 1;
pub const SIFT_MSTATS_NDV_REGS: usize = 256;

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SsSlot {
    pub val: u64,
    pub count: u64,
    pub err: u64,
}

/// C-ABI mirror of `SiftMStatsNdv` (256 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SiftMStatsNdv {
    pub reg: [u8; SIFT_MSTATS_NDV_REGS],
}

impl Default for SiftMStatsNdv {
    fn default() -> Self {
        Self { reg: [0u8; SIFT_MSTATS_NDV_REGS] }
    }
}

#[derive(Debug)]
pub struct MColAcc {
    pub ndv: SiftMStatsNdv,
    pub ss: [SsSlot; SS_CAP],
    // Open-addressed index into `ss` (`0` = empty, `idx + 1` = `ss[idx]`).
    pub ss_ht: [u8; SS_HT_LEN],
    pub ss_min_val: u64,
    pub ss_min_cursor: usize,
    pub n_ss: usize,
    pub hist: Kll,
    pub min_i64: i64,
    pub max_i64: i64,
    pub nonnull: u64,
    pub exact_ndv: u32,
    pub is_int: bool,
    pub is_str: bool,
    pub exact: bool,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct MJointAcc {
    pub col_a: u16,
    pub col_b: u16,
    pub active: bool,
    pub ndv: SiftMStatsNdv,
}

#[inline]
pub const fn mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

#[inline]
pub const fn ss_bucket(val: u64) -> usize {
    (val.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 57) as usize
}

#[inline]
pub fn ndv_add_inline(ndv: &mut SiftMStatsNdv, h: u64) {
    let idx = (h >> 56) as usize;
    let rank = (((h << 8) | (1u64 << 7)).leading_zeros() + 1) as u8;
    if rank > ndv.reg[idx] {
        ndv.reg[idx] = rank;
    }
}

#[inline]
pub fn ss_find_min(a: &mut MColAcc) -> usize {
    let cur_min = a.ss_min_val;
    let start = a.ss_min_cursor;
    for off in 0..SS_CAP {
        let i = (start + off) & (SS_CAP - 1);
        if a.ss[i].count <= cur_min {
            a.ss_min_cursor = (i + 1) & (SS_CAP - 1);
            return i;
        }
    }
    let mut min_idx = 0usize;
    let mut min_cnt = a.ss[0].count;
    for i in 1..SS_CAP {
        if a.ss[i].count < min_cnt {
            min_cnt = a.ss[i].count;
            min_idx = i;
        }
    }
    a.ss_min_val = min_cnt;
    a.ss_min_cursor = (min_idx + 1) & (SS_CAP - 1);
    min_idx
}

#[inline]
pub fn ss_ht_remove(ht: &mut [u8; SS_HT_LEN], ss: &[SsSlot; SS_CAP], old_val: u64, slot: usize) {
    let target = (slot + 1) as u8;
    let mut pos = ss_bucket(old_val);
    while ht[pos] != target {
        pos = (pos + 1) & SS_HT_MASK;
    }
    // Backward-shift deletion avoids tombstones in the 128-entry probe table.
    let mut hole = pos;
    let mut cur = (pos + 1) & SS_HT_MASK;
    while ht[cur] != 0 {
        let entry = ht[cur];
        let home = ss_bucket(ss[(entry.wrapping_sub(1) as usize) & (SS_CAP - 1)].val);
        let dist_cur = cur.wrapping_sub(home) & SS_HT_MASK;
        let dist_hole = hole.wrapping_sub(home) & SS_HT_MASK;
        if dist_hole < dist_cur {
            ht[hole] = entry;
            hole = cur;
        }
        cur = (cur + 1) & SS_HT_MASK;
    }
    ht[hole] = 0;
}

#[inline]
pub fn ss_ht_insert(ht: &mut [u8; SS_HT_LEN], val: u64, slot: usize) {
    let mut pos = ss_bucket(val);
    while ht[pos] != 0 {
        pos = (pos + 1) & SS_HT_MASK;
    }
    ht[pos] = (slot + 1) as u8;
}

#[cold]
fn ss_add_miss(a: &mut MColAcc, val: u64, repeat: u64, pos: usize) {
    if a.n_ss < SS_CAP {
        let slot = a.n_ss;
        a.ss[slot] = SsSlot { val, count: repeat, err: 0 };
        a.ss_ht[pos] = (slot + 1) as u8;
        a.n_ss += 1;
        if a.n_ss == SS_CAP {
            let mut mn = a.ss[0].count;
            for i in 1..SS_CAP {
                if a.ss[i].count < mn {
                    mn = a.ss[i].count;
                }
            }
            a.ss_min_val = mn;
            a.ss_min_cursor = 0;
        }
    } else {
        let min_idx = ss_find_min(a);
        let old_val = a.ss[min_idx].val;
        ss_ht_remove(&mut a.ss_ht, &a.ss, old_val, min_idx);
        a.ss[min_idx].err = a.ss[min_idx].count;
        a.ss[min_idx].val = val;
        a.ss[min_idx].count += repeat;
        ss_ht_insert(&mut a.ss_ht, val, min_idx);
    }
}

#[inline]
pub fn ss_add(a: &mut MColAcc, val: u64, repeat: u64) {
    let mut pos = ss_bucket(val);
    loop {
        let e = a.ss_ht[pos];
        if e == 0 {
            break;
        }
        let idx = (e.wrapping_sub(1) as usize) & (SS_CAP - 1);
        if a.ss[idx].val == val {
            a.ss[idx].count += repeat;
            return;
        }
        pos = (pos + 1) & SS_HT_MASK;
    }
    ss_add_miss(a, val, repeat, pos);
}
