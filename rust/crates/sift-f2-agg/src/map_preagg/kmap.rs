//! Safe Rust logic for:
//! - `src/col/f2/agg/map_preagg_kmap.c`: `KmapInjectiveSet` (replacing C open-addressing HT + `palloc`),
//!   `StarChainDistinct` (replacing `chain_distinct_ok` open-addressing HT), and `f64` distinct bit canonicalization
//! - `src/col/f2/agg/map_preagg_dim.c`: `in_zone_bounds`, `i64_zone_slice`, `add_req_leaf_ex`,
//!   `select_best_in_pred`
//! - `src/col/f2/agg/map_preagg_contract.c` & `two_preagg_comp.c`: `pag_enum_hash`,
//!   `enum_hash_collision_free`, `enum_dict_all_collision_free`, `enum_hash_count`,
//!   `enum_aggs_count_only`, `cube_has_dist_leaf`.

use std::collections::{HashMap, HashSet};

use sift_shred::sift_fmix64;

use crate::key_buf::{KeyBuf, KeyPart};

use sift_abi::hash::SIFT_FOLD64;
const PAG_ENUM_SLOTS: usize = 4;

/// Canonical hash for one element enum string (`v2.h:sift_pag_enum_hash`).
#[inline]
pub fn pag_enum_hash(bytes: &[u8]) -> u64 {
    let mut h = sift_fmix64((bytes.len() as u64) + 1);
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(SIFT_FOLD64);
    }
    sift_fmix64(h) | 1
}

/// Checks whether `val` collides with any distinct string in dictionary `(offs, bytes)` under `pag_enum_hash`.
/// Returns `Some(hash)` when collision-free, `None` on hash collision.
pub fn enum_hash_collision_free(offs: &[u32], bytes: &[u8], val: &[u8]) -> Option<u64> {
    let th = pag_enum_hash(val);
    if offs.len() < 2 {
        return Some(th);
    }
    for c in 0..(offs.len() - 1) {
        let s = offs[c] as usize;
        let e = offs[c + 1] as usize;
        let cs = bytes.get(s..e)?;
        if pag_enum_hash(cs) == th && cs != val {
            return None;
        }
    }
    Some(th)
}

/// Checks that all entries in dictionary `(offs, bytes)` have pairwise distinct `pag_enum_hash` values.
pub fn enum_dict_all_collision_free(offs: &[u32], bytes: &[u8]) -> bool {
    if offs.len() < 2 {
        return true;
    }
    let n = offs.len() - 1;
    let mut seen: HashMap<u64, &[u8]> = HashMap::with_capacity(n);
    for c in 0..n {
        let s = offs[c] as usize;
        let e = offs[c + 1] as usize;
        let Some(cs) = bytes.get(s..e) else {
            return false;
        };
        let th = pag_enum_hash(cs);
        if let Some(&prev) = seen.get(&th) {
            if prev != cs {
                return false;
            }
        } else {
            seen.insert(th, cs);
        }
    }
    true
}

/// Looks up `th` in `SiftPreaggElemEnum` slots (`map_preagg_contract.c:sift_agg_map_enum_hash_count`).
#[inline]
pub fn enum_hash_count(
    hashes: &[u64; PAG_ENUM_SLOTS],
    cnts: &[u32; PAG_ENUM_SLOTS],
    nn_cnts: Option<&[u32; PAG_ENUM_SLOTS]>,
    th: u64,
) -> u64 {
    for s in 0..PAG_ENUM_SLOTS {
        if hashes[s] == th {
            return u64::from(match nn_cnts {
                Some(nn) => nn[s],
                None => cnts[s],
            });
        }
    }
    0
}

/// Checks whether every aggregate kind is count-only (`COUNT_STAR`, `COUNT_ROWS`, `GROUPING`).
#[inline]
pub fn enum_aggs_count_only(
    kinds: &[u32],
    count_star: u32,
    count_rows: u32,
    grouping: u32,
) -> bool {
    kinds
        .iter()
        .all(|&k| k == count_star || k == count_rows || k == grouping)
}

/// Checks whether `leaf` appears in `dim_leaves` or `dist_leaves` (`map_preagg_contract.c:cube_has_dist_leaf`).
#[inline]
pub fn cube_has_dist_leaf(leaf: i32, dim_leaves: &[u16], dist_leaves: &[u16]) -> bool {
    if leaf < 0 {
        return false;
    }
    let target = leaf as u16;
    dim_leaves.contains(&target) || dist_leaves.contains(&target)
}

/// Computes `[lo, hi]` bounds of IN-list integer values falling inside `[zmin, zmax]`
/// (`map_preagg_dim.c:sift_agg_map_in_zone_bounds`).
pub fn in_zone_bounds(vals: &[i64], zmin: i64, zmax: i64) -> (i64, i64) {
    let mut lo = i64::MAX;
    let mut hi = i64::MIN;
    for &v in vals {
        if v >= zmin && v <= zmax {
            lo = lo.min(v);
            hi = hi.max(v);
        }
    }
    (lo, hi)
}

/// Binary-searches sorted `vals` for slice `[zlo, zhi]`, returning `(first, count)`
/// (`map_preagg_dim.c:sift_agg_map_i64_zone_slice`).
pub fn i64_zone_slice(vals: &[i64], zlo: i64, zhi: i64) -> (u32, u32) {
    let first = vals.partition_point(|&v| v < zlo);
    let end = vals[first..].partition_point(|&v| v <= zhi) + first;
    (first as u32, (end - first) as u32)
}

/// Canonical distinct float64 bits matching `sift_distinct_f64_bits`:
/// `-0.0 -> +0.0`, all NaNs -> canonical quiet NaN `0x7FF8_0000_0000_0000`.
#[inline]
pub fn canonical_f64_distinct_bits(bits: u64) -> u64 {
    let f = f64::from_bits(bits);
    if f.is_nan() {
        0x7FF8_0000_0000_0000
    } else if f == 0.0 {
        0
    } else {
        bits
    }
}

/// Safe Rust replacement for `chain_distinct_ok` open-addressing hash table in `map_preagg_kmap.c`.
#[derive(Debug, Default)]
pub struct StarChainDistinct {
    seen: HashSet<Box<[u8]>>,
    row: KeyBuf,
}

impl StarChainDistinct {
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            seen: HashSet::with_capacity(cap),
            row: KeyBuf::default(),
        }
    }

    pub fn insert_unique<'a>(&mut self, row: impl IntoIterator<Item = KeyPart<'a>>) -> bool {
        self.row.clear();
        for cell in row {
            self.row.push(cell);
        }
        if self.seen.contains(self.row.as_slice()) {
            return false;
        }
        self.seen.insert(self.row.as_slice().into())
    }
}

/// Safe Rust replacement for `inj_check_cell` + open-addressing hash table in
/// `map_preagg_kmap.c:sift_agg_map_dim_kmap_gran_injective`.
#[derive(Debug, Default)]
pub struct KmapInjectiveSet {
    seen: HashMap<Box<[u8]>, i64>,
    key: KeyBuf,
}

impl KmapInjectiveSet {
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            seen: HashMap::with_capacity(cap),
            key: KeyBuf::default(),
        }
    }

    /// Inserts `(row_ctx, key_vals) -> key_code`. Returns `false` on collision with a different `key_code`.
    pub fn check_insert<'a>(
        &mut self,
        dim_null_mask: u16,
        dim_keys: &[i64],
        key_dim: usize,
        key_vals: impl IntoIterator<Item = KeyPart<'a>>,
        key_code: i64,
    ) -> bool {
        let ctx_mask = dim_null_mask & !(1u16 << (key_dim as u32));
        self.key.clear();
        self.key.push(KeyPart::Word(u64::from(ctx_mask)));
        self.key.push(KeyPart::Word(dim_keys.len() as u64));
        for (d, &dk) in dim_keys.iter().enumerate() {
            if d != key_dim {
                let null = (ctx_mask >> d) & 1 != 0;
                self.key
                    .push(KeyPart::Word(if null { 0 } else { dk as u64 }));
            }
        }
        for v in key_vals {
            self.key.push(v);
        }
        match self.seen.get(self.key.as_slice()) {
            Some(&prev) => prev == key_code,
            None => {
                self.seen.insert(self.key.as_slice().into(), key_code);
                true
            }
        }
    }
}

/// SplitMix64 mixer matching `sift_star_mix64` (`src/agg/star/int.h`).
#[inline]
#[must_use]
pub fn star_mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// FNV-1a + SplitMix64 byte-slice hash matching `sift_star_hash_bytes64` (`src/agg/star/int.h`).
#[inline]
#[must_use]
pub fn star_hash_bytes64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 1_469_598_103_934_665_603;
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(1_099_511_628_211);
    }
    star_mix64(h)
}

/// Returns whether a base type OID is supported as a `kdim` attribute key (`kdim_attr_type_ok`).
#[inline]
#[must_use]
pub fn kdim_attr_type_ok(base_typid: u32) -> bool {
    matches!(base_typid, 21 | 23 | 20 | 25 | 1043)
}
