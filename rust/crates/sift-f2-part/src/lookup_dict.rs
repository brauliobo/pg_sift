//! Safe Rust lookup dictionary builder, granule FK prefetch collector, btree
//! probe candidate planner/scorer, and lookup-read helpers for
//! `src/col/f2/lookup/{build.c, raw_cube.c, cache.c, probe.c, read.c}`.

use std::collections::HashMap;

use sift_granule::key_row_present;

use crate::lookup_codecs::lookup_dict_write_wire;

pub const DERIVED_DICT_BYTES: u64 = 32u64 << 20;
pub const DERIVED_LOOKUP_MAX_KEYS: usize = 8;

/// Bounded per-build string dictionary builder replacing PG `HTAB` + `SiftPartBuf`
/// in `build.c` and `raw_cube.c`.
#[derive(Clone, Debug)]
pub struct LookupDictBuilder {
    map: HashMap<Vec<u8>, u32>,
    entries: Vec<Vec<u8>>,
    bytes: u64,
    max_bytes: u64,
}

impl Default for LookupDictBuilder {
    fn default() -> Self {
        Self::new(DERIVED_DICT_BYTES)
    }
}

impl LookupDictBuilder {
    pub fn new(max_bytes: u64) -> Self {
        Self {
            map: HashMap::with_capacity(128),
            entries: Vec::with_capacity(128),
            bytes: 0,
            max_bytes,
        }
    }

    pub fn used_bytes(&self) -> u64 {
        self.bytes
    }

    pub fn len(&self) -> u32 {
        self.entries.len() as u32
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Interns `s`, returning its sequential code or `None` if `max_bytes` would overflow.
    pub fn intern(&mut self, s: &[u8]) -> Option<u32> {
        if let Some(&code) = self.map.get(s) {
            return Some(code);
        }
        let need = (s.len() as u64).saturating_add(4);
        if self.bytes.saturating_add(need) > self.max_bytes {
            return None;
        }
        let code = self.entries.len() as u32;
        let owned = s.to_vec();
        self.entries.push(owned.clone());
        self.map.insert(owned, code);
        self.bytes += need;
        Some(code)
    }

    /// Sorts entries bytewise and returns `(wire_bytes, rank_by_orig_code)`.
    pub fn finish_wire(&self) -> (Vec<u8>, Vec<u32>) {
        let pairs: Vec<(&[u8], u32)> = self
            .entries
            .iter()
            .enumerate()
            .map(|(i, v)| (v.as_slice(), i as u32))
            .collect();
        lookup_dict_write_wire(&pairs)
    }
}

/// Extracts `(bnull, bval)` bypass arrays for `sift_lookup_raw_add` (`raw_cube.c`).
pub fn extract_bypass_column(
    isnull: Option<&[bool]>,
    tags: Option<&[u8]>,
    nrows: usize,
    bnull_out: &mut [bool],
    bval_out: &mut [i64],
) {
    let n = nrows.min(bnull_out.len()).min(bval_out.len());
    for row in 0..n {
        let is_n = isnull.is_some_and(|sl| sl[row]);
        let tag = tags.map_or(0, |sl| sl[row]);
        let bypass = key_row_present(is_n, tag);
        bnull_out[row] = !bypass;
        bval_out[row] = i64::from(bypass);
    }
}

/// Checks whether a finished raw cube fits within the size limits (`sift_derived_list_finish`).
#[inline]
pub const fn raw_cube_within_limit(rlen: u64, pa_len: u64, base_bytes: u64) -> bool {
    let floor = 64u64 << 10;
    let raw_limit = if pa_len > floor { pa_len } else { floor };
    if rlen > raw_limit {
        return false;
    }
    if base_bytes > 0 {
        let twice = base_bytes.saturating_mul(2);
        let base_limit = if twice > floor { twice } else { floor };
        if rlen > base_limit {
            return false;
        }
    }
    true
}

/// Collects run-length deduplicated candidate FKs for one granule
/// (`sift_derived_cache_prefetch_entities` in `src/col/f2/lookup/cache.c`).
pub fn collect_granule_prefetch_fks(
    fks: &[i64],
    fk_nulls: Option<&[bool]>,
    has_flag: bool,
    flag_nulls: Option<&[bool]>,
    flag_tags: Option<&[u8]>,
    selected: Option<&[bool]>,
) -> Vec<i64> {
    let mut out = Vec::new();
    let mut prev = 0i64;
    let mut have_prev = false;
    for (row, &key) in fks.iter().enumerate() {
        if selected.is_some_and(|s| !s[row]) {
            continue;
        }
        if has_flag {
            let fnul = flag_nulls.is_some_and(|s| s[row]);
            let ftag = flag_tags.map_or(0, |s| s[row]);
            if key_row_present(fnul, ftag) {
                continue;
            }
        }
        if fk_nulls.is_some_and(|s| s[row]) {
            continue;
        }
        if have_prev && key == prev {
            continue;
        }
        prev = key;
        have_prev = true;
        out.push(key);
    }
    out
}

/// Prefix scan outcome for `eval_lookup_btree` (`src/col/f2/lookup/probe.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct BtreePrefixScore {
    pub mask: u32,
    pub score: i32,
    pub ok: bool,
    pub pad: [u8; 3],
}

/// Validates a btree probe mask and computes its candidate score (`eval_lookup_btree`).
pub const fn score_lookup_btree(
    mask: u32,
    want: u32,
    is_unique: bool,
    is_partial: bool,
    nconst: i32,
    nind: i32,
) -> BtreePrefixScore {
    if mask != want && (mask & 6) == 0 {
        return BtreePrefixScore {
            mask,
            score: 0,
            ok: false,
            pad: [0; 3],
        };
    }
    let score = (if mask == want { 1000 } else { 0 })
        + (mask.count_ones() as i32) * 100
        + (if is_unique { 20 } else { 0 })
        + (if is_partial { 15 } else { 0 })
        + nconst * 5
        - nind;
    BtreePrefixScore {
        mask,
        score,
        ok: true,
        pad: [0; 3],
    }
}

/// Computes `last_key` index for `eval_lookup_btree` prefix scan (`probe.c`).
pub fn btree_last_distinct_key(keys: &[i8]) -> i32 {
    let mut seen = 0u32;
    let mut last_key = -1i32;
    for (i, &k) in keys.iter().enumerate() {
        if k >= 0 && (seen & (1u32 << (k as u32))) == 0 {
            seen |= 1u32 << (k as u32);
            last_key = i as i32;
        }
    }
    last_key
}

/// Computes the base journal attribute mask for a lookup table from header attnums
/// (`lookup_attrs_mask` in `src/col/f2/lookup/read.c`).
#[inline]
pub const fn journal_attr_bit(att: i16) -> u64 {
    if att > 0 && att <= 64 {
        1u64 << ((att - 1) as u32)
    } else {
        u64::MAX
    }
}

pub const fn lookup_hdr_attrs_mask(
    lk_attr: i16,
    key0: i16,
    key1: i16,
    n_out: u16,
    out0: i16,
    out1: i16,
) -> u64 {
    let mut mask = journal_attr_bit(lk_attr) | journal_attr_bit(key0);
    if key1 > 0 {
        mask |= journal_attr_bit(key1);
    }
    if n_out >= 1 {
        mask |= journal_attr_bit(out0);
    }
    if n_out >= 2 {
        mask |= journal_attr_bit(out1);
    }
    mask
}

/// Compares stored ref outputs against live probed outputs (`sift_derived_list_refs_match`).
pub fn lookup_ref_outputs_match(
    n_out: u16,
    rec_outs: [Option<&[u8]>; 2],
    cur_outs: [Option<&[u8]>; 2],
) -> bool {
    let n = usize::from(n_out).min(2);
    for i in 0..n {
        if rec_outs[i] != cur_outs[i] {
            return false;
        }
    }
    true
}
