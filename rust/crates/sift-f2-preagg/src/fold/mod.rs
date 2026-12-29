#![forbid(unsafe_code)]

//! Safe granule-folding and streaming preaggregate accumulator backing
//! `src/col/f2/preagg/v2.c` (`sift_preagg_v2_cube_granule` and `SiftPreaggStream`).

pub mod exact;
pub mod stream;

pub(crate) use exact::{ColShape, SIFT_PAG_AGG_CAP, SIFT_PAG_ROLLUP_MIN_FOLD};
pub use exact::{
    FoldCol, FoldCubeOpts, FoldDict, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_COLTAG_JNULL,
    SIFT_PSK_HLL_BYTES, is_fact_rollup, measure_add_f8_exact, nan_fold,
};
pub use stream::{StreamFoldState, StreamFoldStep};

use core::hash::{BuildHasherDefault, Hasher};
use std::collections::HashMap;

use sift_host::Host;
use sift_sketches::hll::{hash_bytes, hash_i32, hash_i64};

use crate::distinct::{DistinctSet, SketchState};
use crate::wire::{
    DimKind, MeasKind, PreaggBins, PreaggCell, PreaggCubeDesc, PreaggElemEnum, PreaggGroupHdr,
    PreaggMeasure, PreaggSketchSpec, SIFT_PAG_ENUM_SLOTS, SIFT_PAG_NBINS, SIFT_PCUBE_ELEM_ENUM,
    SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_KIND, SIFT_PCUBE_NULL_GROUPS,
    SIFT_PCUBE_PER_FACT, SIFT_PGRP_DIST_OVERFLOW, SIFT_PM_EXTREMA_MASK, SIFT_PM_IS_FLOAT,
    SIFT_PM_IS_NUM64, SIFT_PREAGG_MAX_DIMS, SketchKind, WireLayout, enum_hash, key_cmp,
};

use exact::{
    FactSums, SIFT_PSK_HLL32, SIFT_PSK_HLL64, cube_exact, elem_group_leaf, kll_scaled_value,
    sketch_exact,
};

#[derive(Default)]
struct FxHasher {
    hash: u64,
}

impl FxHasher {
    const K: u64 = 0x517cc1b727220a95;

    #[inline]
    fn add_to_hash(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(Self::K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }

    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        while bytes.len() >= 8 {
            let w = u64::from_ne_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]);
            self.add_to_hash(w);
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            let w = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            self.add_to_hash(u64::from(w));
            bytes = &bytes[4..];
        }
        if bytes.len() >= 2 {
            let w = u16::from_ne_bytes([bytes[0], bytes[1]]);
            self.add_to_hash(u64::from(w));
            bytes = &bytes[2..];
        }
        if let Some(&b) = bytes.first() {
            self.add_to_hash(u64::from(b));
        }
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.add_to_hash(u64::from(i));
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add_to_hash(u64::from(i));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add_to_hash(i);
    }

    #[inline]
    fn write_i64(&mut self, i: i64) {
        self.add_to_hash(i as u64);
    }
}

type FxHashMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct GroupKey {
    nullmask: u16,
    key: [i64; SIFT_PREAGG_MAX_DIMS],
}

#[derive(Clone, Debug)]
struct FoldGroup {
    rows: u64,
    fact_count: u64,
    nullmask: u16,
    key: [i64; SIFT_PREAGG_MAX_DIMS],
    m: Vec<PreaggMeasure>,
    fm: Vec<PreaggMeasure>,
    d: Vec<DistinctSet>,
    sketch: Vec<SketchState>,
    bins: PreaggBins,
    fact_bins: PreaggBins,
    elem_enum: PreaggElemEnum,
    enum_nn: [u32; SIFT_PAG_ENUM_SLOTS],
    rf_row: usize,
    rf_slot: usize,
}

#[derive(Clone, Debug)]
struct RowFactAcc {
    group: usize,
    f: FactSums,
}

/// Stateful per-cube granule/stream folding accumulator (`GranCtx` in `v2.c`).
#[derive(Clone, Debug)]
pub struct GranFoldAcc {
    pub cd: PreaggCubeDesc,
    pub sketches: Vec<PreaggSketchSpec>,
    pub opts: FoldCubeOpts,
    groups: Vec<FoldGroup>,
    index: FxHashMap<GroupKey, usize>,
    rfa: Vec<RowFactAcc>,
    len_idx: Option<usize>,
    enum_dict_n: u32,
    enum_hash: [u64; SIFT_PAG_ENUM_SLOTS],
    approx_bytes: u64,
    last_group: Option<(u16, [i64; SIFT_PREAGG_MAX_DIMS], usize)>,
    probes: u64,
}

impl GranFoldAcc {
    pub fn new(cd: PreaggCubeDesc, sketches: Vec<PreaggSketchSpec>, opts: FoldCubeOpts) -> Self {
        Self {
            cd,
            sketches,
            opts,
            groups: Vec::new(),
            index: FxHashMap::default(),
            rfa: Vec::new(),
            len_idx: None,
            enum_dict_n: 0,
            enum_hash: [0; SIFT_PAG_ENUM_SLOTS],
            approx_bytes: 0,
            last_group: None,
            probes: 0,
        }
    }

    pub fn reset_groups(&mut self) {
        self.groups.clear();
        self.index.clear();
        self.rfa.clear();
        self.approx_bytes = 0;
        self.last_group = None;
    }

    /// Reconfigures this accumulator for another cube/granule while retaining
    /// allocated `groups` and `index` capacities.
    pub fn reconfigure(
        &mut self,
        cd: PreaggCubeDesc,
        sketches: &[PreaggSketchSpec],
        opts: FoldCubeOpts,
    ) {
        self.cd = cd;
        self.sketches.clear();
        self.sketches.extend_from_slice(sketches);
        self.opts = opts;
        self.reset();
        self.probes = 0;
    }

    #[inline]
    pub fn take_probes(&mut self) -> u64 {
        core::mem::take(&mut self.probes)
    }

    pub fn reset(&mut self) {
        self.reset_groups();
        self.len_idx = None;
        self.enum_dict_n = 0;
        self.enum_hash = [0; SIFT_PAG_ENUM_SLOTS];
    }

    #[inline]
    pub fn ngroups(&self) -> usize {
        self.groups.len()
    }

    #[inline]
    pub(crate) fn approx_bytes(&self) -> u64 {
        self.approx_bytes
    }

    fn init_group(&mut self, nullmask: u16, key: [i64; SIFT_PREAGG_MAX_DIMS]) -> Option<usize> {
        if self.groups.len() >= self.cd.max_groups_per_gran as usize {
            return None;
        }
        let nm = usize::from(self.cd.nmeasures);
        let nd = self.cd.cell_ndist();
        let nsk = usize::from(self.cd.nsketches);
        let per_fact = (self.cd.flags & SIFT_PCUBE_PER_FACT) != 0;
        let id = self.groups.len();
        self.groups.push(FoldGroup {
            rows: 0,
            fact_count: 0,
            nullmask,
            key,
            m: vec![PreaggMeasure::default(); nm],
            fm: if per_fact {
                vec![PreaggMeasure::default(); nm]
            } else {
                Vec::new()
            },
            d: vec![DistinctSet::new(self.opts.packed_distinct); nd],
            sketch: vec![SketchState::Empty; nsk],
            bins: PreaggBins::default(),
            fact_bins: PreaggBins::default(),
            elem_enum: PreaggElemEnum::default(),
            enum_nn: [0; SIFT_PAG_ENUM_SLOTS],
            rf_row: 0,
            rf_slot: 0,
        });
        let base = if id == 0 { 16384u64 } else { 0u64 };
        let per_grp = 512u64
            + (nm as u64) * 48 * if per_fact { 2 } else { 1 }
            + (nd as u64) * 64
            + (nsk as u64) * 64;
        self.approx_bytes = self
            .approx_bytes
            .saturating_add(base)
            .saturating_add(per_grp);
        if self.approx_bytes > SIFT_PAG_AGG_CAP {
            return None;
        }
        Some(id)
    }

    fn group_of(&mut self, nullmask: u16, key: [i64; SIFT_PREAGG_MAX_DIMS]) -> Option<usize> {
        if self.cd.ndims == 0 {
            if self.groups.is_empty() {
                self.init_group(0, [0; SIFT_PREAGG_MAX_DIMS])?;
            }
            return (self.approx_bytes <= SIFT_PAG_AGG_CAP).then_some(0);
        }
        if let Some((lm, lk, id)) = self.last_group
            && lm == nullmask
            && lk == key
        {
            return (self.approx_bytes <= SIFT_PAG_AGG_CAP).then_some(id);
        }
        self.probes += 1;
        let gkey = GroupKey { nullmask, key };
        if let Some(&id) = self.index.get(&gkey) {
            self.last_group = Some((nullmask, key, id));
            return (self.approx_bytes <= SIFT_PAG_AGG_CAP).then_some(id);
        }
        let id = self.init_group(nullmask, key)?;
        self.index.insert(gkey, id);
        self.last_group = Some((nullmask, key, id));
        Some(id)
    }

    fn empty_group(&mut self) -> bool {
        let nullmask = ((1u32 << self.cd.ndims) - 1) as u16;
        self.group_of(nullmask, [0; SIFT_PREAGG_MAX_DIMS]).is_some()
    }

    pub(crate) fn cube_begin(
        &mut self,
        cols: &[FoldCol<'_>],
        nrows: usize,
        dicts: &[Option<FoldDict<'_>>],
        selected: Option<&[bool]>,
    ) -> bool {
        self.len_idx = if (self.cd.flags & SIFT_PCUBE_ELEMENTS) != 0 {
            let gl = elem_group_leaf(&self.cd, cols);
            cols[gl].group1.checked_sub(1).map(usize::from)
        } else {
            None
        };
        let nvals = if let Some(lidx) = self.len_idx {
            let Some(eoff) = cols[lidx].eoff else {
                return false;
            };
            (eoff[nrows] - eoff[0]) as usize
        } else {
            nrows
        };
        let row_dim = self.len_idx.is_some()
            && (self.cd.flags & SIFT_PCUBE_KIND) == SIFT_PCUBE_ELEMENTS
            && cols[usize::from(self.cd.dim_leaf[0])].group1 == 0;
        if !cube_exact(&self.cd, cols, self.len_idx, nrows, nvals, selected) {
            return false;
        }
        for i in 0..usize::from(self.cd.nsketches) {
            let sp = &self.sketches[i];
            let leaf = usize::from(sp.leaf);
            let c = &cols[leaf];
            let dict = dicts.get(leaf).copied().flatten();
            let n = if c.group1 == 0 { nrows } else { nvals };
            if !sketch_exact(*sp, c, dict, n) {
                return false;
            }
        }
        if (self.cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0 {
            if (self.cd.flags & SIFT_PCUBE_PER_FACT) == 0 {
                return false;
            }
            let eleaf = usize::from(self.cd.enum_leaf);
            let Some(ed) = dicts.get(eleaf).copied().flatten() else {
                return false;
            };
            if cols[eleaf].kind != SIFT_CELL_STR || cols[eleaf].dcode.is_none() {
                return false;
            }
            let dn = ed.len().min(SIFT_PAG_ENUM_SLOTS as u32);
            self.enum_dict_n = dn;
            for k in 0..(dn as usize) {
                let Some(entry) = ed.get(k) else {
                    return false;
                };
                self.enum_hash[k] = enum_hash(entry);
            }
        }
        nvals != 0 || row_dim || self.empty_group()
    }

    fn fold_row<H: Host>(
        &mut self,
        host: &H,
        cols: &[FoldCol<'_>],
        dicts: &[Option<FoldDict<'_>>],
        r: usize,
        e: usize,
        gid: usize,
        rfa_slot: Option<usize>,
    ) -> bool {
        if rfa_slot.is_some() && self.approx_bytes > SIFT_PAG_AGG_CAP {
            return false;
        }
        let mut bin = SIFT_PAG_NBINS;
        let mut eslot: isize = -1;
        let g = &mut self.groups[gid];
        g.rows += 1;

        if (self.cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0 {
            let eleaf = usize::from(self.cd.enum_leaf);
            let c = &cols[eleaf];
            let dr = if c.group1 == 0 { r } else { e };
            if let Some(v) = c.dim_value(DimKind::Dict32, dr) {
                let code = v as u32;
                let h = if code < self.enum_dict_n {
                    self.enum_hash[code as usize]
                } else {
                    let Some(entry) = dicts
                        .get(eleaf)
                        .copied()
                        .flatten()
                        .and_then(|ed| ed.get(code as usize))
                    else {
                        return false;
                    };
                    enum_hash(entry)
                };
                let mut found = false;
                for s in 0..SIFT_PAG_ENUM_SLOTS {
                    if g.elem_enum.hash[s] == h || g.elem_enum.hash[s] == 0 {
                        g.elem_enum.hash[s] = h;
                        g.elem_enum.cnt[s] += 1;
                        eslot = s as isize;
                        found = true;
                        break;
                    }
                }
                if !found {
                    return false;
                }
            }
        }

        for m in 0..usize::from(self.cd.nmeasures) {
            let c = &cols[usize::from(self.cd.meas_leaf[m])];
            let mr = if c.group1 == 0 { r } else { e };
            if c.is_null(mr) {
                continue;
            }
            let mk = self.cd.meas_kind_at(m).unwrap_or(MeasKind::Int64);
            let is_float = mk.is_float();
            let is_f4 = mk == MeasKind::F4;
            if is_float {
                let fv = c.f[mr];
                measure_add_f8_exact(&mut g.m[m], fv, is_f4, self.opts.nan_next);
                if let Some(slot) = rfa_slot {
                    self.rfa[slot].f.add_f8(m, fv, is_f4, self.opts.nan_next);
                }
            } else {
                let iv = c.i[mr];
                g.m[m].add_i64(iv);
                if let Some(slot) = rfa_slot {
                    self.rfa[slot].f.cnt[m] += 1;
                    self.rfa[slot].f.isum[m] += i128::from(iv);
                }
            }
            if usize::from(self.cd.bin_meas) == m + 1 {
                bin = if is_float {
                    PreaggBins::bin_f8(self.cd.bin_cut, c.f[mr])
                } else {
                    PreaggBins::bin_i64(self.cd.bin_cut, c.i[mr])
                };
                g.bins.n[bin] += 1;
                if eslot >= 0 && (self.cd.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0 {
                    g.enum_nn[eslot as usize] += 1;
                }
            }
        }

        for d in 0..usize::from(self.cd.ndistinct) {
            let leaf = usize::from(self.cd.dist_leaf[d]);
            let c = &cols[leaf];
            let dr = if c.group1 == 0 { r } else { e };
            let slot = if self.cd.bin_meas != 0 {
                d * (SIFT_PAG_NBINS + 1) + bin
            } else {
                d
            };
            if let Some(v) = c.dim_value(DimKind::Int64, dr) {
                let before_len = g.d[slot].entry_count();
                g.d[slot].packed = self.opts.packed_distinct;
                if c.kind == SIFT_CELL_STR {
                    let dict_len = dicts.get(leaf).copied().flatten().map_or(0, |dt| dt.len());
                    g.d[slot].add_dict_code(v as u32, dict_len);
                } else {
                    g.d[slot].add_i64(v, 1);
                }
                if g.d[slot].entry_count() > before_len {
                    self.approx_bytes = self.approx_bytes.saturating_add(16);
                    if self.approx_bytes > SIFT_PAG_AGG_CAP {
                        return false;
                    }
                }
            }
        }

        for i in 0..usize::from(self.cd.nsketches) {
            let sp = &self.sketches[i];
            let leaf = usize::from(sp.leaf);
            let c = &cols[leaf];
            let sr = if c.group1 == 0 { r } else { e };
            if c.is_null(sr) {
                continue;
            }
            let was_empty = matches!(g.sketch[i], SketchState::Empty);
            match sp.kind {
                SIFT_PSK_HLL32 => g.sketch[i].add_hll_hash(hash_i32(host, c.i[sr] as i32)),
                SIFT_PSK_HLL64 => g.sketch[i].add_hll_hash(hash_i64(host, c.i[sr])),
                SIFT_PSK_HLL_BYTES => {
                    let bytes = if let Some(sv) = &c.s {
                        sv[sr]
                    } else {
                        let Some(dcode) = c.dcode else {
                            return false;
                        };
                        let Some(bytes) = dicts
                            .get(leaf)
                            .copied()
                            .flatten()
                            .and_then(|dict| dict.get(dcode[sr] as usize))
                        else {
                            return false;
                        };
                        bytes
                    };
                    g.sketch[i].add_hll_hash(hash_bytes(host, bytes));
                }
                _ => {
                    let val = if c.kind == SIFT_CELL_F8 {
                        let fv = c.f[sr];
                        if !fv.is_finite() {
                            continue;
                        }
                        fv
                    } else if let Some(fv) = kll_scaled_value(sp.kind, c.scale, c.i[sr]) {
                        fv
                    } else {
                        continue;
                    };
                    if g.sketch[i].add_kll_f64(sp.k, val).is_err() {
                        return false;
                    }
                }
            }
            if was_empty && !matches!(g.sketch[i], SketchState::Empty) {
                let add = if SketchKind::from_u16(sp.kind).is_some_and(SketchKind::is_kll) {
                    2048u64
                } else {
                    1024u64
                };
                self.approx_bytes = self.approx_bytes.saturating_add(add);
                if self.approx_bytes > SIFT_PAG_AGG_CAP {
                    return false;
                }
            }
        }
        true
    }

    fn flush_row_facts(&mut self) {
        let nan_next = self.opts.nan_next;
        for rf in self.rfa.drain(..) {
            let g = &mut self.groups[rf.group];
            g.rf_row = 0;
            g.fact_count += 1;
            for m in 0..usize::from(self.cd.nmeasures) {
                if rf.f.cnt[m] == 0 {
                    continue;
                }
                let mk = self.cd.meas_kind_at(m).unwrap_or(MeasKind::Int64);
                let is_float = mk.is_float();
                let is_f4 = mk == MeasKind::F4;
                let favg = rf.f.mean(m, is_float);
                measure_add_f8_exact(&mut g.fm[m], favg, is_f4, nan_next);
                if usize::from(self.cd.bin_meas) == m + 1 {
                    g.fact_bins.n[PreaggBins::bin_f8(self.cd.bin_cut, favg)] += 1;
                }
            }
        }
    }

    pub(crate) fn fold_rows<H: Host>(
        &mut self,
        host: &H,
        cols: &[FoldCol<'_>],
        dicts: &[Option<FoldDict<'_>>],
        r0: usize,
        r1: usize,
        selected: Option<&[bool]>,
    ) -> bool {
        let len_eoff = self.len_idx.and_then(|i| cols[i].eoff);
        let row_dim = self.len_idx.is_some()
            && (self.cd.flags & SIFT_PCUBE_KIND) == SIFT_PCUBE_ELEMENTS
            && cols[usize::from(self.cd.dim_leaf[0])].group1 == 0;
        let per_fact = (self.cd.flags & SIFT_PCUBE_PER_FACT) != 0;

        for r in r0..r1 {
            if selected.is_some_and(|s| !s[r]) {
                continue;
            }
            let (first, end): (isize, isize) = if let Some(eoff) = len_eoff {
                let base = eoff[0];
                ((eoff[r] - base) as isize, (eoff[r + 1] - base) as isize)
            } else {
                (r as isize, (r + 1) as isize)
            };
            self.rfa.clear();
            let start_e = first - isize::from(row_dim);
            let mut e = start_e;
            while e < end {
                let mut key = [0i64; SIFT_PREAGG_MAX_DIMS];
                let mut nullmask = 0u16;
                for d in 0..usize::from(self.cd.ndims) {
                    let c = &cols[usize::from(self.cd.dim_leaf[d])];
                    let dk = self.cd.dim_kind_at(d).unwrap_or(DimKind::Int64);
                    if (c.group1 != 0 && e < first)
                        || match c.dim_value(dk, if c.group1 == 0 { r } else { e as usize }) {
                            Some(v) => {
                                key[d] = v;
                                false
                            }
                            None => true,
                        }
                    {
                        nullmask |= 1u16 << d;
                    }
                }
                let Some(gid) = self.group_of(nullmask, key) else {
                    return false;
                };
                if e < first {
                    self.groups[gid].rows += 1;
                } else {
                    let rfa_slot = if per_fact {
                        let stamp = r + 1;
                        let g = &mut self.groups[gid];
                        if g.rf_row == stamp {
                            Some(g.rf_slot)
                        } else {
                            let slot = self.rfa.len();
                            g.rf_row = stamp;
                            g.rf_slot = slot;
                            self.rfa.push(RowFactAcc {
                                group: gid,
                                f: FactSums::default(),
                            });
                            Some(slot)
                        }
                    } else {
                        None
                    };
                    if !self.fold_row(host, cols, dicts, r, e as usize, gid, rfa_slot) {
                        return false;
                    }
                }
                e += 1;
            }
            if per_fact && !self.rfa.is_empty() {
                self.flush_row_facts();
            }
        }
        true
    }

    pub(crate) fn cube_end(&mut self) -> bool {
        !self.opts.packed_distinct || !self.groups.is_empty() || self.empty_group()
    }

    fn rollup_kept(&self, unfolded: &mut u64, slack: u64) -> bool {
        if !self.opts.fact_rollup {
            return true;
        }
        let ng = self.groups.len() as u64;
        let bytes = ng * (self.cd.cell_size() as u64);
        let mut facts = 0u64;
        let mut rows = 0u64;
        for g in &self.groups {
            facts += g.fact_count;
            rows += g.rows;
        }
        if facts >= SIFT_PAG_ROLLUP_MIN_FOLD * ng
            || (self.opts.keep_rollup && (facts > ng || rows > ng))
        {
            return true;
        }
        if *unfolded + bytes > slack {
            return false;
        }
        *unfolded += bytes;
        true
    }

    /// Computes cumulative element count (excluding element-null sentinel rows) matching `v2.c`.
    pub(crate) fn elem_row_total(&self) -> u64 {
        let is_elem = (self.cd.flags & SIFT_PCUBE_ELEMENTS) != 0 && self.cd.ndims > 1;
        let mask = if is_elem {
            1u16 << (self.cd.ndims - 1)
        } else {
            0
        };
        let mut sum = 0u64;
        for g in &self.groups {
            if !is_elem || (g.nullmask & mask) == 0 {
                sum += g.rows;
            }
        }
        sum
    }

    /// Emits sorted cells into `cells_out` and sidecar data into `dist_out` (starting at `dist_base`).
    /// Returns `(ncells, extra_cube_flags)`.
    pub fn emit(
        &mut self,
        shapes: &[ColShape],
        dicts: &[Option<u32>],
        unfolded: &mut u64,
        slack: u64,
        cells_out: &mut Vec<u8>,
        dist_out: &mut Vec<u8>,
        dist_base: u32,
    ) -> (u32, u8) {
        if !self.rollup_kept(unfolded, slack) {
            return (0, 0);
        }
        let ndims = usize::from(self.cd.ndims);
        let canonical = self.groups.windows(2).all(|w| {
            key_cmp(w[0].nullmask, &w[0].key, w[1].nullmask, &w[1].key, ndims)
                != core::cmp::Ordering::Greater
        });
        if !canonical {
            sift_host::sort::sort_by(&mut self.groups[..], &mut |a, b| {
                key_cmp(a.nullmask, &a.key, b.nullmask, &b.key, SIFT_PREAGG_MAX_DIMS)
            });
        }

        let extrema_mask = if self.opts.extrema_counts {
            u32::MAX
        } else {
            !SIFT_PM_EXTREMA_MASK
        };
        let nd = self.cd.cell_ndist();
        let nm = usize::from(self.cd.nmeasures);
        let per_fact = (self.cd.flags & SIFT_PCUBE_PER_FACT) != 0;
        let has_bins = self.cd.bin_meas != 0;
        let has_enum = per_fact && (self.cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0;
        let has_enum_nn = has_enum && (self.cd.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0;

        let mut cflags = 0u8;
        let mut local_dist = Vec::new();
        for g in &mut self.groups {
            if g.nullmask != 0 {
                cflags |= SIFT_PCUBE_NULL_GROUPS;
            }
            let mut flags = 0u8;
            for d in &g.d {
                if d.overflow {
                    flags |= SIFT_PGRP_DIST_OVERFLOW;
                }
            }
            let mut measures = Vec::with_capacity(nm);
            for m in 0..nm {
                let mut pm = g.m[m];
                pm.flags &= extrema_mask;
                let mk = self.cd.meas_kind_at(m).unwrap_or(MeasKind::Int64);
                if mk.is_float() {
                    pm.flags |= SIFT_PM_IS_FLOAT;
                } else if mk == MeasKind::Num64 {
                    pm.flags |= SIFT_PM_IS_NUM64;
                    pm.scale_or_special =
                        u32::from(shapes[usize::from(self.cd.meas_leaf[m])].scale);
                }
                measures.push(pm);
            }
            let fact_measures = if per_fact {
                let mut fms = Vec::with_capacity(nm);
                for m in 0..nm {
                    let mut pm = g.fm[m];
                    pm.flags = (pm.flags & extrema_mask) | SIFT_PM_IS_FLOAT;
                    fms.push(pm);
                }
                fms
            } else {
                Vec::new()
            };
            let mut sketches = Vec::with_capacity(usize::from(self.cd.nsketches));
            for sk in &g.sketch {
                let mut sref = sk.write_to(&mut local_dist);
                if sref.len > 0 {
                    sref.off = sref.off.wrapping_add(dist_base);
                }
                sketches.push(sref);
            }
            let mut dists = Vec::with_capacity(nd);
            for slot in 0..nd {
                let d_idx = if self.cd.bin_meas != 0 {
                    slot / (SIFT_PAG_NBINS + 1)
                } else {
                    slot
                };
                let leaf = usize::from(self.cd.dist_leaf[d_idx]);
                let dict_len = if shapes[leaf].kind == SIFT_CELL_STR {
                    dicts.get(leaf).copied().flatten()
                } else {
                    None
                };
                let mut dref = g.d[slot].write_to(&mut local_dist, dict_len);
                if dref.mode == crate::wire::SIFT_PDIST_OVERFLOW {
                    flags |= SIFT_PGRP_DIST_OVERFLOW;
                }
                if !matches!(
                    dref.mode & crate::wire::SIFT_PDIST_MODE_MASK,
                    crate::wire::SIFT_PDIST_INLINE_I64 | crate::wire::SIFT_PDIST_INLINE_U32
                ) {
                    dref.off = dref.off.wrapping_add(dist_base);
                }
                dists.push(dref);
            }
            let cell = PreaggCell {
                hdr: PreaggGroupHdr {
                    row_count: g.rows,
                    dim_null_mask: g.nullmask,
                    flags,
                    pad: 0,
                    pad2: 0,
                    keys: g.key,
                },
                measures,
                bins: has_bins.then_some(g.bins),
                fact_count: g.fact_count,
                fact_measures,
                fact_bins: (per_fact && has_bins).then_some(g.fact_bins),
                fact_enum: has_enum.then_some(g.elem_enum),
                fact_enum_nn: has_enum_nn.then_some(g.enum_nn),
                sketches,
                dists,
            };
            cell.encode_aos_into(&self.cd, WireLayout::Compact, cells_out);
        }
        dist_out.extend_from_slice(&local_dist);
        (self.groups.len() as u32, cflags)
    }
    /// Folds one granule into this reusable accumulator, resetting any prior group state.
    pub fn fold_granule<H: Host>(
        &mut self,
        host: &H,
        cols: &[FoldCol<'_>],
        nrows: usize,
        dicts: &[Option<FoldDict<'_>>],
        selected: Option<&[bool]>,
        unfolded: &mut u64,
        slack: u64,
        cells_out: &mut Vec<u8>,
        dist_out: &mut Vec<u8>,
        dist_base: u32,
        probes_out: &mut u64,
    ) -> Option<(u32, u8)> {
        *probes_out = 0;
        if self.cd.ndims == 0
            && self.cd.nmeasures == 0
            && self.cd.ndistinct == 0
            && self.cd.nsketches == 0
            && self.cd.flags == 0
        {
            let row_count = match selected {
                None => nrows as u64,
                Some(sel) => sel.iter().take(nrows).filter(|&&b| b).count() as u64,
            };
            let hdr = PreaggGroupHdr {
                row_count,
                ..PreaggGroupHdr::default()
            };
            hdr.encode_into(WireLayout::Compact, cells_out);
            return Some((1, 0));
        }
        self.reset();
        let ok = self.cube_begin(cols, nrows, dicts, selected)
            && self.fold_rows(host, cols, dicts, 0, nrows, selected)
            && self.cube_end();
        *probes_out = self.take_probes();
        if !ok {
            return None;
        }
        let shapes: Vec<ColShape> = cols
            .iter()
            .map(|c| ColShape {
                kind: c.kind,
                scale: c.scale,
            })
            .collect();
        let dict_lens: Vec<Option<u32>> = dicts.iter().map(|d| d.map(|dt| dt.len())).collect();
        Some(self.emit(
            &shapes, &dict_lens, unfolded, slack, cells_out, dist_out, dist_base,
        ))
    }
}

/// Folds one granule for a single cube (`sift_preagg_v2_cube_granule` in `v2.c`).
pub fn fold_cube_granule<H: Host>(
    host: &H,
    cd: &PreaggCubeDesc,
    sketches: &[PreaggSketchSpec],
    cols: &[FoldCol<'_>],
    nrows: usize,
    dicts: &[Option<FoldDict<'_>>],
    selected: Option<&[bool]>,
    opts: FoldCubeOpts,
    unfolded: &mut u64,
    slack: u64,
    cells_out: &mut Vec<u8>,
    dist_out: &mut Vec<u8>,
    dist_base: u32,
    probes_out: &mut u64,
) -> Option<(u32, u8)> {
    let mut acc = GranFoldAcc::new(*cd, sketches.to_vec(), opts);
    acc.fold_granule(
        host, cols, nrows, dicts, selected, unfolded, slack, cells_out, dist_out, dist_base,
        probes_out,
    )
}
