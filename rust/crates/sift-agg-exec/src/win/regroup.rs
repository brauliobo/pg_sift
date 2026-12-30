//! Safe in-memory partition regroup engine (`WinRegroup`) for `Sift Window`
//! (`#![forbid(unsafe_code)]`).
//!
//! Replaces the stateful partition hash table, columnar row store, string arena,
//! top-K per-partition pruning (`keep_best`), counting-sort (`sort_rows`), batch
//! emission, and spill peer tracking formerly in `src/agg/win/par.c` (929 LOC).

use crate::topn_scan::VEC_I32;
use core::cmp::Ordering;
use sift_abi::pg::PG_MAX_ALLOC_SIZE;

use sift_simd::agg::f8_cmp;

/// Cell state constants matching `src/agg/planning.h`.
pub const CELL_NULL: u8 = 0;
pub const CELL_VALUE: u8 = 1;
pub(crate) const CELL_NAN: u8 = 2;

/// Vector type constants matching `SiftVecType` (`src/agg/vec.h`).
pub(crate) const VEC_BOOL: u32 = 0;
pub const VEC_I64: u32 = 2;
pub const VEC_F64: u32 = 3;
pub(crate) const VEC_NUM64: u32 = 4;
pub(crate) const VEC_NUM128: u32 = 5;
pub const VEC_STRVIEW: u32 = 7;
pub(crate) const VEC_DATUM: u32 = 10;

const RG_FIRST_SLOTS: usize = 1024;
const RG_MAX_GROUPS: usize = 33_554_431;
const RG_MAX_ROWS: usize = PG_MAX_ALLOC_SIZE / 16;

/// Returns whether a vector type is supported by partition regrouping.
#[inline]
#[must_use]
pub const fn regroup_type_ok(t: u32) -> bool {
    matches!(
        t,
        VEC_BOOL | VEC_I32 | VEC_I64 | VEC_F64 | VEC_NUM64 | VEC_NUM128 | VEC_STRVIEW | VEC_DATUM
    )
}

/// Returns element byte width matching `sift_vec_cell_size`.
#[inline]
#[must_use]
pub(crate) const fn regroup_cell_size(t: u32) -> usize {
    match t {
        VEC_BOOL => 1,
        VEC_I32 => 4,
        VEC_NUM128 | VEC_STRVIEW => 16,
        _ => 8,
    }
}

/// Estimates per-row memory bytes (`row_bytes_of`).
#[must_use]
pub(crate) fn regroup_row_bytes(types: &[u32]) -> u64 {
    let mut b = 8u64 + 8u64;
    for &t in types {
        b += (regroup_cell_size(t) as u64)
            + 1
            + if t == VEC_STRVIEW || t == VEC_DATUM {
                32
            } else {
                0
            };
    }
    b
}

/// Estimates per-partition memory bytes (`regroup_group_bytes`).
#[inline]
#[must_use]
pub(crate) const fn regroup_group_bytes(n_part: usize) -> u64 {
    (n_part as u64) * 9 + 8
}

/// Planner memory-fit predicate (`sift_win_regroup_fits`).
#[must_use]
pub fn regroup_fits(
    types: &[u32],
    n_part: usize,
    mut rows: f64,
    groups: f64,
    keep: u64,
    max_bytes: u64,
) -> bool {
    if !types.iter().all(|&t| regroup_type_ok(t)) {
        return false;
    }
    if keep > 0 {
        rows = rows.min(2.0 * (keep as f64) * groups);
    }
    rows * (regroup_row_bytes(types) as f64) + groups * (regroup_group_bytes(n_part) as f64)
        <= (max_bytes as f64) * 0.9
}

#[inline]
const fn mix_u64(mut h: u64, v: u64) -> u64 {
    h ^= v
        .wrapping_add(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(h << 6)
        .wrapping_add(h >> 2);
    h = h.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    h ^ (h >> 32)
}

#[inline]
fn hash_part_key(key: &[i64], nulls: &[bool]) -> u64 {
    let mut h = 0u64;
    for (&k, &n) in key.iter().zip(nulls.iter()) {
        h = mix_u64(h, if n { 0x9E37_79B9_7F4A_7C15 } else { k as u64 });
    }
    h
}

/// Order key descriptor for `keep_best` sorting.
#[derive(Clone, Copy, Debug, Default)]
pub struct RegroupOrdKey {
    pub slot: usize,
    pub desc: bool,
    pub nulls_first: bool,
    pub non_c_coll: bool,
}

/// Safe in-memory partition regrouping engine (`Regroup`).
#[derive(Debug)]
pub struct WinRegroup {
    pub ncols: usize,
    pub n_part: usize,
    pub types: Vec<u32>,
    pub esz: Vec<usize>,
    pub ord: Vec<RegroupOrdKey>,
    pub keep: u64,
    pub max_bytes: u64,
    pub max_rows_limit: usize,
    pub max_groups_limit: usize,
    pub per_row_bytes: u64,
    pub extra_bytes: u64,

    // Columnar row storage: `cols[c]` holds `n * esz[c]` bytes (for `VEC_STRVIEW`,
    // each 16-byte cell stores `[off: u64, len: u64]` into `str_arena`).
    pub cols: Vec<Vec<u8>>,
    pub valid: Vec<Vec<u8>>,
    pub tags: Vec<u64>,
    pub gids: Vec<u32>,
    pub str_arena: Vec<u8>,

    // Partition hash table.
    pub ngroups: usize,
    pub gkey: Vec<i64>,
    pub gnull: Vec<bool>,
    pub slots: Vec<u32>,

    // Final partition-grouped row permutation and read cursor.
    pub order: Vec<u32>,
    pub pos: usize,

    // Spill-mode partition-change tracker.
    pub spill_part_id: i64,
    pub spill_prev_part: Vec<i64>,
    pub spill_have_prev: bool,
}

impl WinRegroup {
    /// Creates a new `WinRegroup` instance with initial hash table capacity.
    #[must_use]
    pub fn new(
        types: Vec<u32>,
        n_part: usize,
        ord: Vec<RegroupOrdKey>,
        keep: u64,
        max_bytes: u64,
        max_rows_limit: usize,
        max_groups_limit: usize,
    ) -> Self {
        let ncols = types.len();
        let esz: Vec<usize> = types.iter().map(|&t| regroup_cell_size(t)).collect();
        let mut per_row_bytes = 16u64;
        for &e in &esz {
            per_row_bytes += (e as u64) + 1;
        }
        Self {
            ncols,
            n_part,
            types,
            esz,
            ord,
            keep,
            max_bytes,
            max_rows_limit: max_rows_limit.min(RG_MAX_ROWS),
            max_groups_limit: max_groups_limit
                .min(RG_MAX_GROUPS)
                .min(PG_MAX_ALLOC_SIZE / (n_part.max(1) * 8)),
            per_row_bytes,
            extra_bytes: 0,
            cols: (0..ncols).map(|_| Vec::new()).collect(),
            valid: (0..ncols).map(|_| Vec::new()).collect(),
            tags: Vec::new(),
            gids: Vec::new(),
            str_arena: Vec::new(),
            ngroups: 0,
            gkey: Vec::new(),
            gnull: Vec::new(),
            slots: vec![0u32; RG_FIRST_SLOTS],
            order: Vec::new(),
            pos: 0,
            spill_part_id: 0,
            spill_prev_part: vec![0i64; n_part],
            spill_have_prev: false,
        }
    }

    /// Number of buffered rows.
    #[inline]
    #[must_use]
    pub fn nrows(&self) -> usize {
        self.tags.len()
    }

    #[inline]
    fn mem_used_bytes(&self, genkey_bytes: u64) -> u64 {
        let rows_b = (self.tags.len() as u64).saturating_mul(self.per_row_bytes);
        let grp_b = (self.ngroups as u64).saturating_mul(regroup_group_bytes(self.n_part));
        rows_b
            .saturating_add(grp_b)
            .saturating_add(self.extra_bytes)
            .saturating_add(genkey_bytes)
    }

    /// Returns whether another row fits within `max_bytes` and `max_rows_limit`.
    #[inline]
    #[must_use]
    pub fn has_row_room(&self, genkey_bytes: u64) -> bool {
        let next_n = self.tags.len() + 1;
        if next_n > self.max_rows_limit {
            return false;
        }
        let next_mem = self
            .mem_used_bytes(genkey_bytes)
            .saturating_add(self.per_row_bytes);
        next_mem <= self.max_bytes
    }

    fn rehash(&mut self, nslot: usize) {
        self.slots = vec![0u32; nslot];
        let mask = nslot - 1;
        let np = self.n_part;
        for id in 0..self.ngroups {
            let base = id * np;
            let mut i = (hash_part_key(&self.gkey[base..base + np], &self.gnull[base..base + np])
                as usize)
                & mask;
            while self.slots[i] != 0 {
                i = (i + 1) & mask;
            }
            self.slots[i] = (id as u32) + 1;
        }
    }

    /// Interns `(key, nulls)` into the partition hash table, returning `Some(gid)` or `None`
    /// if adding a new partition would exceed memory/group limits.
    pub fn group_of(&mut self, key: &[i64], nulls: &[bool], genkey_bytes: u64) -> Option<u32> {
        let np = self.n_part;
        let mask = self.slots.len() - 1;
        let mut i = (hash_part_key(key, nulls) as usize) & mask;
        while self.slots[i] != 0 {
            let id = (self.slots[i] - 1) as usize;
            let base = id * np;
            if &self.gnull[base..base + np] == nulls && &self.gkey[base..base + np] == key {
                return Some(id as u32);
            }
            i = (i + 1) & mask;
        }
        if self.ngroups >= self.max_groups_limit {
            return None;
        }
        let next_mem = self
            .mem_used_bytes(genkey_bytes)
            .saturating_add(regroup_group_bytes(np));
        if self.ngroups > 0 && next_mem > self.max_bytes {
            return None;
        }
        let gid = self.ngroups;
        self.gkey.extend_from_slice(key);
        self.gnull.extend_from_slice(nulls);
        self.ngroups += 1;
        self.slots[i] = self.ngroups as u32;
        if self.ngroups * 2 > self.slots.len() {
            let nslot = self.slots.len() * 2;
            self.rehash(nslot);
        }
        Some(gid as u32)
    }

    /// Appends one row into columnar buffers. For `VEC_STRVIEW` columns, `str_slices[c]`
    /// supplies the raw string bytes which are copied into `str_arena`.
    pub fn push_row(
        &mut self,
        tag: u64,
        gid: u32,
        states: &[u8],
        raw_cells: &[&[u8]],
        str_slices: &[&[u8]],
        extra_datum_bytes: u64,
    ) {
        for c in 0..self.ncols {
            let st = states[c];
            self.valid[c].push(st);
            let esz = self.esz[c];
            if st != CELL_VALUE {
                let start = self.cols[c].len();
                self.cols[c].resize(start + esz, 0);
                continue;
            }
            if self.types[c] == VEC_STRVIEW {
                let bytes = str_slices[c];
                let off = self.str_arena.len() as u64;
                let len = bytes.len() as u64;
                self.str_arena.extend_from_slice(bytes);
                self.extra_bytes = self.extra_bytes.saturating_add(len);
                self.cols[c].extend_from_slice(&off.to_ne_bytes());
                self.cols[c].extend_from_slice(&len.to_ne_bytes());
            } else {
                self.cols[c].extend_from_slice(&raw_cells[c][..esz]);
            }
        }
        self.extra_bytes = self.extra_bytes.saturating_add(extra_datum_bytes);
        self.tags.push(tag);
        self.gids.push(gid);
    }

    /// Reads the raw bytes slice for `(col, row)` of a `VEC_STRVIEW` column.
    #[inline]
    #[must_use]
    pub fn str_bytes_at(&self, col: usize, row: usize) -> &[u8] {
        let base = row * 16;
        let cell = &self.cols[col][base..base + 16];
        let off = u64::from_ne_bytes([
            cell[0], cell[1], cell[2], cell[3], cell[4], cell[5], cell[6], cell[7],
        ]) as usize;
        let len = u64::from_ne_bytes([
            cell[8], cell[9], cell[10], cell[11], cell[12], cell[13], cell[14], cell[15],
        ]) as usize;
        &self.str_arena[off..off + len]
    }

    /// Reads the raw `esz[col]` cell bytes for `(col, row)` of a non-`VEC_STRVIEW` column.
    #[inline]
    #[must_use]
    pub fn raw_cell_at(&self, col: usize, row: usize) -> &[u8] {
        let esz = self.esz[col];
        let base = row * esz;
        &self.cols[col][base..base + esz]
    }

    fn cmp_cell<FStr, FDat>(
        &self,
        col: usize,
        ord_k: usize,
        i: usize,
        j: usize,
        cmp_str: &mut FStr,
        cmp_datum: &mut FDat,
    ) -> i32
    where
        FStr: FnMut(usize, &[u8], &[u8]) -> i32,
        FDat: FnMut(usize, u64, u64) -> i32,
    {
        match self.types[col] {
            VEC_BOOL => {
                let a = i32::from(self.cols[col][i] != 0);
                let b = i32::from(self.cols[col][j] != 0);
                a - b
            }
            VEC_I32 => {
                let a = i32::from_ne_bytes(self.raw_cell_at(col, i).try_into().unwrap_or([0; 4]));
                let b = i32::from_ne_bytes(self.raw_cell_at(col, j).try_into().unwrap_or([0; 4]));
                i32::from(a > b) - i32::from(a < b)
            }
            VEC_F64 => {
                let a = f64::from_ne_bytes(self.raw_cell_at(col, i).try_into().unwrap_or([0; 8]));
                let b = f64::from_ne_bytes(self.raw_cell_at(col, j).try_into().unwrap_or([0; 8]));
                f8_cmp(a, b)
            }
            VEC_NUM128 => {
                let ac = self.raw_cell_at(col, i);
                let bc = self.raw_cell_at(col, j);
                let alo = u64::from_ne_bytes(ac[0..8].try_into().unwrap_or([0; 8]));
                let ahi = i64::from_ne_bytes(ac[8..16].try_into().unwrap_or([0; 8]));
                let blo = u64::from_ne_bytes(bc[0..8].try_into().unwrap_or([0; 8]));
                let bhi = i64::from_ne_bytes(bc[8..16].try_into().unwrap_or([0; 8]));
                let av = ((ahi as i128) << 64) | (alo as i128);
                let bv = ((bhi as i128) << 64) | (blo as i128);
                i32::from(av > bv) - i32::from(av < bv)
            }
            VEC_STRVIEW => {
                let a = self.str_bytes_at(col, i);
                let b = self.str_bytes_at(col, j);
                if self.ord[ord_k].non_c_coll {
                    cmp_str(ord_k, a, b)
                } else {
                    match a.cmp(b) {
                        Ordering::Less => -1,
                        Ordering::Equal => 0,
                        Ordering::Greater => 1,
                    }
                }
            }
            VEC_DATUM => {
                let a = u64::from_ne_bytes(self.raw_cell_at(col, i).try_into().unwrap_or([0; 8]));
                let b = u64::from_ne_bytes(self.raw_cell_at(col, j).try_into().unwrap_or([0; 8]));
                cmp_datum(ord_k, a, b)
            }
            _ => {
                let a = i64::from_ne_bytes(self.raw_cell_at(col, i).try_into().unwrap_or([0; 8]));
                let b = i64::from_ne_bytes(self.raw_cell_at(col, j).try_into().unwrap_or([0; 8]));
                i32::from(a > b) - i32::from(a < b)
            }
        }
    }

    fn cmp_rows<FStr, FDat>(
        &self,
        i: usize,
        j: usize,
        cmp_str: &mut FStr,
        cmp_datum: &mut FDat,
    ) -> Ordering
    where
        FStr: FnMut(usize, &[u8], &[u8]) -> i32,
        FDat: FnMut(usize, u64, u64) -> i32,
    {
        if self.gids[i] != self.gids[j] {
            return self.gids[i].cmp(&self.gids[j]);
        }
        for (k, o) in self.ord.iter().enumerate() {
            let si = self.valid[o.slot][i];
            let sj = self.valid[o.slot][j];
            let r = if si == CELL_NULL || sj == CELL_NULL {
                if si == sj {
                    0
                } else if (si == CELL_NULL) == o.nulls_first {
                    -1
                } else {
                    1
                }
            } else {
                let base = if si != sj {
                    if si == CELL_NAN { 1 } else { -1 }
                } else if si == CELL_NAN {
                    0
                } else {
                    self.cmp_cell(o.slot, k, i, j, cmp_str, cmp_datum)
                };
                if o.desc { -base } else { base }
            };
            if r != 0 {
                return if r < 0 {
                    Ordering::Less
                } else {
                    Ordering::Greater
                };
            }
        }
        i.cmp(&j)
    }

    /// Prunes each partition down to its best `keep` rows in window order, preserving
    /// arrival order, and compacts the string arena. Returns `true` when at least 25% of
    /// row slots were freed (matching `keep_best` in `src/agg/win/par.c`).
    pub fn keep_best<E, FStr, FDat, FDatSz>(
        &mut self,
        genkey_bytes: u64,
        mut cmp_str: FStr,
        mut cmp_datum: FDat,
        mut datum_size: FDatSz,
    ) -> Result<bool, E>
    where
        FStr: FnMut(usize, &[u8], &[u8]) -> Result<i32, E>,
        FDat: FnMut(usize, u64, u64) -> Result<i32, E>,
        FDatSz: FnMut(usize, u64) -> Result<u64, E>,
    {
        let before = self.tags.len();
        if self.keep == 0 || before == 0 {
            return Ok(false);
        }
        let err_slot = core::cell::RefCell::new(None::<E>);
        let mut perm: Vec<usize> = (0..before).collect();
        sift_host::sort::sort_unstable_by(&mut perm[..], &mut |&a, &b| {
            if err_slot.borrow().is_some() {
                return Ordering::Equal;
            }
            self.cmp_rows(
                a,
                b,
                &mut |ok, x, y| match cmp_str(ok, x, y) {
                    Ok(v) => v,
                    Err(e) => {
                        *err_slot.borrow_mut() = Some(e);
                        0
                    }
                },
                &mut |ok, x, y| match cmp_datum(ok, x, y) {
                    Ok(v) => v,
                    Err(e) => {
                        *err_slot.borrow_mut() = Some(e);
                        0
                    }
                },
            )
        });
        if let Some(e) = err_slot.into_inner() {
            return Err(e);
        }
        let mut take = vec![false; before];
        let mut run = 0u64;
        for (idx, &row) in perm.iter().enumerate() {
            run = if idx > 0 && self.gids[row] == self.gids[perm[idx - 1]] {
                run + 1
            } else {
                0
            };
            if run < self.keep {
                take[row] = true;
            }
        }
        let mut new_arena = Vec::new();
        let mut new_extra = 0u64;
        let mut out_n = 0usize;
        for (i, &keep_row) in take.iter().enumerate() {
            if !keep_row {
                continue;
            }
            for c in 0..self.ncols {
                let st = self.valid[c][i];
                let esz = self.esz[c];
                if out_n != i {
                    self.valid[c][out_n] = st;
                    let src_off = i * esz;
                    let dst_off = out_n * esz;
                    self.cols[c].copy_within(src_off..src_off + esz, dst_off);
                }
                if self.types[c] == VEC_STRVIEW && st == CELL_VALUE {
                    let bytes = self.str_bytes_at(c, out_n);
                    let off = new_arena.len() as u64;
                    let len = bytes.len() as u64;
                    new_arena.extend_from_slice(bytes);
                    new_extra = new_extra.saturating_add(len);
                    let dst = out_n * 16;
                    self.cols[c][dst..dst + 8].copy_from_slice(&off.to_ne_bytes());
                    self.cols[c][dst + 8..dst + 16].copy_from_slice(&len.to_ne_bytes());
                } else if self.types[c] == VEC_DATUM && st == CELL_VALUE {
                    let d =
                        u64::from_ne_bytes(self.raw_cell_at(c, out_n).try_into().unwrap_or([0; 8]));
                    new_extra = new_extra.saturating_add(datum_size(c, d)?);
                }
            }
            if out_n != i {
                self.tags[out_n] = self.tags[i];
                self.gids[out_n] = self.gids[i];
            }
            out_n += 1;
        }
        for c in 0..self.ncols {
            self.valid[c].truncate(out_n);
            self.cols[c].truncate(out_n * self.esz[c]);
        }
        self.tags.truncate(out_n);
        self.gids.truncate(out_n);
        self.str_arena = new_arena;
        self.extra_bytes = new_extra;
        let freed_enough = (out_n as u64) * 4 <= (before as u64) * 3;
        Ok(freed_enough && self.has_row_room(genkey_bytes))
    }

    /// Releases all in-memory row/hash buffers after handing rows off to `SiftWinSpill`.
    pub fn clear_for_spill(&mut self) {
        for c in &mut self.cols {
            *c = Vec::new();
        }
        for v in &mut self.valid {
            *v = Vec::new();
        }
        self.tags = Vec::new();
        self.gids = Vec::new();
        self.str_arena = Vec::new();
        self.gkey = Vec::new();
        self.gnull = Vec::new();
        self.slots = Vec::new();
        self.ngroups = 0;
        self.extra_bytes = 0;
    }

    /// Stable counting-sort of buffered rows by partition `gid` (`sort_rows`).
    pub fn sort_by_partition(&mut self) {
        let n = self.tags.len();
        let mut next = vec![0usize; self.ngroups + 1];
        for &g in &self.gids {
            next[(g as usize) + 1] += 1;
        }
        for p in 0..self.ngroups {
            next[p + 1] += next[p];
        }
        self.order = vec![0u32; n];
        for (i, &g) in self.gids.iter().enumerate() {
            let slot = next[g as usize];
            next[g as usize] += 1;
            self.order[slot] = i as u32;
        }
        self.slots = Vec::new();
        self.gkey = Vec::new();
        self.gnull = Vec::new();
        self.pos = 0;
    }

    /// Tracks monotonic partition IDs across spilled peer-change columns (`spill_batch`).
    pub fn advance_spill_peers(&mut self, peer_cols: &[&[i64]], m: usize, opart_dst: &mut [i64]) {
        for i in 0..m {
            let mut chg = !self.spill_have_prev;
            for (k, col) in peer_cols.iter().enumerate().take(self.n_part) {
                if self.spill_have_prev && col[i] != self.spill_prev_part[k] {
                    chg = true;
                }
                self.spill_prev_part[k] = col[i];
            }
            if self.spill_have_prev && chg {
                self.spill_part_id += 1;
            }
            self.spill_have_prev = true;
            opart_dst[i] = self.spill_part_id;
        }
    }
}

/// Seals `m` cell states (`CELL_NULL`/`CELL_VALUE`/`CELL_NAN`) into `valid`/`nan` bitmaps.
/// Returns `(all_valid, has_nan)`.
pub fn seal_cell_states(states: &[u8], valid: &mut [u64], nan: &mut [u64]) -> (bool, bool) {
    valid.fill(0);
    nan.fill(0);
    let mut all_valid = true;
    let mut has_nan = false;
    for (i, &st) in states.iter().enumerate() {
        if st == CELL_VALUE {
            valid[i >> 6] |= 1u64 << (i & 63);
        } else {
            all_valid = false;
            if st == CELL_NAN {
                nan[i >> 6] |= 1u64 << (i & 63);
                has_nan = true;
            }
        }
    }
    (all_valid, has_nan)
}
