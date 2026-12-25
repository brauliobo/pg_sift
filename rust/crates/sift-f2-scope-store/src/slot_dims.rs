//! Safe slot lookup, generation hash map, exact-column mask builder, header-batch
//! planner, adaptive integer dimension cardinality tracker, and sorted dictionary
//! binary search replacing stateful C logic in `src/col/f2/scope/slot.c` and
//! `src/col/f2/scope/dims.c`.

use core::cmp::Ordering;

pub const DIM_MAX_CARD: u32 = 32;
pub const SCOPE_DIM_GROUPS: u32 = 4096;

/// Returns the power-of-two capacity (`>= 16`) for a `SiftGenMap` expecting
/// `expected` entries.
#[inline]
pub const fn gen_map_capacity(expected: u32) -> u32 {
    let mut cap = 16u32;
    let target = expected.saturating_mul(2);
    while cap < target {
        cap <<= 1;
    }
    cap
}

#[inline]
const fn gen_hash_slot(gen_val: u64, mask: u32) -> usize {
    ((gen_val.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) as u32 & mask) as usize
}

/// Inserts or updates `(gen_val -> val)` in an open-addressed `SiftGenMap`,
/// returning the number of probe steps performed (for `SIFT_TESTING` accounting).
pub fn gen_map_put(gens: &mut [u64], vals: &mut [u32], mask: u32, gen_val: u64, val: u32) -> u32 {
    let mut at = gen_hash_slot(gen_val, mask);
    let mut steps = 1u32;
    while gens[at] != 0 && gens[at] != gen_val {
        steps += 1;
        at = (at + 1) & (mask as usize);
    }
    gens[at] = gen_val;
    vals[at] = val;
    steps
}

/// Finds `gen_val` in an open-addressed `SiftGenMap`.
pub fn gen_map_find(gens: &[u64], vals: &[u32], mask: u32, gen_val: u64) -> Option<u32> {
    let mut at = gen_hash_slot(gen_val, mask);
    while gens[at] != 0 {
        if gens[at] == gen_val {
            return Some(vals[at]);
        }
        at = (at + 1) & (mask as usize);
    }
    None
}

/// Binary-searches lazy `slot_order` using `base_and_ng(slot_idx)` for `gidx`.
pub fn find_slot_ordered(
    order: &[u32],
    get_base_ng: impl Fn(usize) -> (u32, u32),
    gidx: u32,
) -> Option<usize> {
    if order.is_empty() {
        return None;
    }
    let mut lo = 0usize;
    let mut hi = order.len() - 1;
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let (base, _) = get_base_ng(order[mid] as usize);
        if base <= gidx {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let slot_idx = order[lo] as usize;
    let (base, ng) = get_base_ng(slot_idx);
    if base <= gidx && gidx < base + ng {
        Some(slot_idx)
    } else {
        None
    }
}

/// Builds the 64-bit exact-column bitmask from variant-exception column indices
/// and reports whether `phys` has any exception.
pub fn compute_exact_mask(exc_cols: &[u32], phys: u32) -> (u64, bool) {
    let mut mask = u64::MAX;
    let mut exact = true;
    for &col in exc_cols {
        if col < 64 {
            mask &= !(1u64 << col);
        }
        if col == phys {
            exact = false;
        }
    }
    (mask, exact)
}

/// Adaptive linear-to-open-addressed-hashtable integer cardinality tracker
/// mirroring `int_seen_add` in `src/col/f2/scope/dims.c`.
#[derive(Clone, Debug)]
pub struct IntDimCardTracker {
    limit: u32,
    seen: Vec<i64>,
    ht: Option<(Vec<i64>, Vec<bool>)>,
    ndist: u32,
}

impl IntDimCardTracker {
    pub fn new(allow_wide: bool) -> Self {
        let limit = if allow_wide {
            SCOPE_DIM_GROUPS
        } else {
            DIM_MAX_CARD
        };
        Self {
            limit,
            seen: Vec::with_capacity(DIM_MAX_CARD as usize),
            ht: None,
            ndist: 0,
        }
    }

    #[inline]
    pub fn ndist(&self) -> u32 {
        self.ndist
    }

    #[inline]
    const fn ht_slot(val: i64) -> usize {
        let mask = (SCOPE_DIM_GROUPS as usize * 2) - 1;
        (((val as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 51) as usize) & mask
    }

    /// Records `val`, returning `false` if distinct cardinality exceeds `limit`.
    pub fn add(&mut self, val: i64) -> bool {
        if self.ht.is_none() {
            if self.seen.contains(&val) {
                return true;
            }
            if self.ndist < DIM_MAX_CARD {
                self.seen.push(val);
                self.ndist += 1;
                return true;
            }
            if self.limit <= DIM_MAX_CARD {
                return false;
            }
            let cap = (SCOPE_DIM_GROUPS as usize) * 2;
            let mask = cap - 1;
            let mut ht = vec![0i64; cap];
            let mut used = vec![false; cap];
            for &v in &self.seen {
                let mut slot = Self::ht_slot(v);
                while used[slot] {
                    slot = (slot + 1) & mask;
                }
                used[slot] = true;
                ht[slot] = v;
            }
            self.ht = Some((ht, used));
        }
        let Some((ht, used)) = self.ht.as_mut() else {
            return false;
        };
        let mask = ht.len() - 1;
        let mut slot = Self::ht_slot(val);
        while used[slot] {
            if ht[slot] == val {
                return true;
            }
            slot = (slot + 1) & mask;
        }
        if self.ndist >= self.limit {
            return false;
        }
        used[slot] = true;
        ht[slot] = val;
        self.ndist += 1;
        true
    }

    /// Evaluates the final cardinality acceptance rule from `int_dim_card`.
    pub fn finish(&self, allow_wide: bool, nonnull: u64, nnull: u64) -> Option<u32> {
        if self.ndist == 0 || (!allow_wide && nonnull >= 32 && u64::from(self.ndist) * 4 > nonnull)
        {
            return None;
        }
        Some(self.ndist + u32::from(nnull > 0))
    }
}

/// Binary-searches a sorted dictionary of `n` byte slices provided by `get(idx)`.
pub fn plan_dict_binary_search<'a>(
    n: usize,
    get: impl Fn(usize) -> &'a [u8],
    target: &[u8],
) -> Option<usize> {
    let mut lo = 0usize;
    let mut hi = n;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        match get(mid).cmp(target) {
            Ordering::Equal => return Some(mid),
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
        }
    }
    None
}
