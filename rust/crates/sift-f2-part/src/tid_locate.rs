//! Granule/part TID interval-tree construction & query, single-granule bloom
//! filtering, and TID-hash hit validation/deduplication (`src/col/f2/locate.c`).

/// Mirror of `SiftGranuleDesc` (`src/col/granule/granule.h`, 64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct GranuleDescC {
    pub data_off: u64,
    pub data_len: u32,
    pub nrows: u16,
    pub flags: u16,
    pub crc32c: u32,
    pub single_cmin: u32,
    pub min_xid: u64,
    pub max_xid: u64,
    pub tid_min: u64,
    pub tid_max: u64,
    pub row_base: u64,
}

/// Granule TID interval slot (24 bytes, ABI-compatible with `GranSlot`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct GranSlotC {
    pub tid_min: u64,
    pub tid_max: u64,
    pub gid: u32,
    pub pad: u32,
}

/// Part TID interval slot (24 bytes, ABI-compatible with `TidSlot`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TidSlotC {
    pub tid_min: u64,
    pub tid_max: u64,
    pub partition: i32,
    pub part: i32,
}

/// Mirror of `SiftTidIndexEntry` (`src/col/granule/granule.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TidIndexEntryC {
    pub tid_min: u64,
    pub tid_max: u64,
    pub blk_bloom: u64,
}

/// Mirror of `SiftTidHashHit` (`src/col/f2/tid/hash.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TidHashHitC {
    pub row_idx: u32,
    pub granule_id: u32,
}

pub const POINT_NO_GRANULE: i32 = -1;
pub const POINT_MULTIPLE_GRANULES: i32 = -2;

/// Smallest power of two `>= n.max(1)` matching `pg_nextpower2_32(Max(n, 1))`.
#[inline]
pub const fn tree_leaves(n: usize) -> u32 {
    let v = if n <= 1 { 1u32 } else { n as u32 };
    v.next_power_of_two()
}

/// Builds a complete binary max-tree in `tree_max[0..2 * leaves]` from `maxes[0..n]`.
pub fn fill_max_tree(maxes: &[u64], leaves: u32, tree_max: &mut [u64]) {
    let lv = leaves as usize;
    let total = lv * 2;
    for slot in &mut tree_max[..total] {
        *slot = 0;
    }
    for (i, &m) in maxes.iter().enumerate() {
        tree_max[lv + i] = m;
    }
    let mut v = lv.saturating_sub(1);
    while v >= 1 {
        tree_max[v] = tree_max[2 * v].max(tree_max[2 * v + 1]);
        v -= 1;
    }
}

/// Builds sorted `GranSlotC`s and max-tree from `SiftGranuleDesc`s (`gran_index`).
pub fn build_gran_interval_from_gdir(
    gdir: &[GranuleDescC],
    slots_out: &mut [GranSlotC],
    tree_max_out: &mut [u64],
    leaves: u32,
) {
    let n = gdir.len().min(slots_out.len());
    for g in 0..n {
        slots_out[g] = GranSlotC {
            tid_min: gdir[g].tid_min,
            tid_max: gdir[g].tid_max,
            gid: g as u32,
            pad: 0,
        };
    }
    slots_out[..n].sort_unstable_by(|a, b| a.tid_min.cmp(&b.tid_min).then(a.gid.cmp(&b.gid)));
    let maxes: Vec<u64> = slots_out[..n].iter().map(|s| s.tid_max).collect();
    fill_max_tree(&maxes, leaves, tree_max_out);
}

/// Builds sorted `GranSlotC`s and max-tree for `gran_index` (`locate.c`).
pub fn build_gran_interval(
    tid_mins: &[u64],
    tid_maxes: &[u64],
    slots_out: &mut [GranSlotC],
    tree_max_out: &mut [u64],
    leaves: u32,
) {
    let n = tid_mins.len().min(tid_maxes.len()).min(slots_out.len());
    for g in 0..n {
        slots_out[g] = GranSlotC {
            tid_min: tid_mins[g],
            tid_max: tid_maxes[g],
            gid: g as u32,
            pad: 0,
        };
    }
    slots_out[..n].sort_unstable_by(|a, b| a.tid_min.cmp(&b.tid_min).then(a.gid.cmp(&b.gid)));
    let maxes: Vec<u64> = slots_out[..n].iter().map(|s| s.tid_max).collect();
    fill_max_tree(&maxes, leaves, tree_max_out);
}

/// Queries the granule interval tree for granules overlapping `[lo, hi]` and
/// returns their IDs in ascending order into `gids_out`.
pub fn query_gran_interval(
    slots: &[GranSlotC],
    tree_max: &[u64],
    leaves: u32,
    lo: u64,
    hi: u64,
    gids_out: &mut [u32],
) -> usize {
    let first = slots.partition_point(|s| s.tid_min <= hi);
    if first == 0 || leaves == 0 || tree_max.len() < 2 || tree_max[1] < lo {
        return 0;
    }
    let mut stack = [(0u32, 0u32, 0u32); 64];
    let mut sp = 0usize;
    stack[sp] = (1, 0, leaves);
    sp += 1;
    let mut count = 0usize;
    while sp > 0 {
        sp -= 1;
        let (node, from, to) = stack[sp];
        if (from as usize) >= first || tree_max[node as usize] < lo {
            continue;
        }
        if node >= leaves {
            let idx = (node - leaves) as usize;
            if idx < slots.len() && count < gids_out.len() {
                gids_out[count] = slots[idx].gid;
                count += 1;
            }
            continue;
        }
        let mid = from + (to - from) / 2;
        stack[sp] = (2 * node, from, mid);
        sp += 1;
        stack[sp] = (2 * node + 1, mid, to);
        sp += 1;
    }
    gids_out[..count].sort_unstable();
    count
}

/// Separates part envelopes into sorted `slots_out` (`tid_max != 0`) and
/// `loose_out` (`tid_max == 0`), returning `(nslots, nloose)`.
pub fn build_tid_index_slots(
    raw: &[TidSlotC],
    slots_out: &mut [TidSlotC],
    loose_out: &mut [TidSlotC],
) -> (usize, usize) {
    let mut n = 0usize;
    let mut nloose = 0usize;
    for &s in raw {
        if s.tid_max != 0 {
            if n < slots_out.len() {
                slots_out[n] = s;
                n += 1;
            }
        } else if nloose < loose_out.len() {
            loose_out[nloose] = s;
            nloose += 1;
        }
    }
    slots_out[..n]
        .sort_unstable_by(|a, b| a.tid_min.cmp(&b.tid_min).then(a.tid_max.cmp(&b.tid_max)));
    (n, nloose)
}

/// Builds the max-tree directly from sorted `TidSlotC`s.
pub fn fill_tid_slots_tree(slots: &[TidSlotC], leaves: u32, tree_max_out: &mut [u64]) {
    let maxes: Vec<u64> = slots.iter().map(|s| s.tid_max).collect();
    fill_max_tree(&maxes, leaves, tree_max_out);
}

#[inline]
pub const fn tid_block_bit(tid: u64) -> u64 {
    1u64 << (((tid >> 16).wrapping_mul(0x9E37_79B9_7F4A_7C15)) >> 58)
}

/// Scans `tidx` for a single point `tid` (`point_granule` in `locate.c`).
pub fn point_granule(tidx: &[TidIndexEntryC], tid: u64) -> i32 {
    let bit = tid_block_bit(tid);
    let mut sole = POINT_NO_GRANULE;
    for (g, t) in tidx.iter().enumerate() {
        if tid < t.tid_min || tid > t.tid_max || (t.blk_bloom & bit) == 0 {
            continue;
        }
        if sole != POINT_NO_GRANULE {
            return POINT_MULTIPLE_GRANULES;
        }
        sole = g as i32;
    }
    sole
}

/// Error returned when a TID hash hit references an out-of-range granule or row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidHashHit;

/// Validates every `SiftTidHashHit` against `SiftGranuleDesc` and deduplicates
/// ascending `granule_id`s into `gids_out` (`hashed_granules`).
pub fn validate_dedup_hash_hits_gdir(
    hits: &[TidHashHitC],
    gdir: &[GranuleDescC],
    gids_out: &mut [u32],
) -> Result<usize, InvalidHashHit> {
    let mut n = 0usize;
    for h in hits {
        let g = h.granule_id as usize;
        if g >= gdir.len() {
            return Err(InvalidHashHit);
        }
        let r = u64::from(h.row_idx);
        let base = gdir[g].row_base;
        if r < base || r - base >= u64::from(gdir[g].nrows) {
            return Err(InvalidHashHit);
        }
        if (n == 0 || gids_out[n - 1] != h.granule_id) && n < gids_out.len() {
            gids_out[n] = h.granule_id;
            n += 1;
        }
    }
    Ok(n)
}

/// Validates every `SiftTidHashHit` against `(gdir_row_bases, gdir_nrows)` and
/// deduplicates ascending `granule_id`s into `gids_out` (`hashed_granules`).
pub fn validate_dedup_hash_hits(
    hits: &[TidHashHitC],
    gdir_row_bases: &[u64],
    gdir_nrows: &[u16],
    gids_out: &mut [u32],
) -> Result<usize, InvalidHashHit> {
    let ng = gdir_row_bases.len().min(gdir_nrows.len());
    let mut n = 0usize;
    for h in hits {
        let g = h.granule_id as usize;
        if g >= ng {
            return Err(InvalidHashHit);
        }
        let r = u64::from(h.row_idx);
        let base = gdir_row_bases[g];
        if r < base || r - base >= u64::from(gdir_nrows[g]) {
            return Err(InvalidHashHit);
        }
        if (n == 0 || gids_out[n - 1] != h.granule_id) && n < gids_out.len() {
            gids_out[n] = h.granule_id;
            n += 1;
        }
    }
    Ok(n)
}

/// Packs `(partition, part, gid)` into the 64-bit locate order key (`order_part`).
#[inline]
pub const fn pack_order_key(partition: i32, part: i32, gid: u32) -> u64 {
    ((partition as u64) << 48) | ((part as u64) << 32) | (gid as u64)
}
