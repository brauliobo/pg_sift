//! Leaf, group, dim, distinct-set, and `SiftScopeCubeAcc` accumulators.

use sift_f2_wire::meas_mask::{SIFT_SCOPE_MEAS_CAP, SiftMeasMask};
use sift_host::SiftError;

use crate::shape::{
    SIFT_SCOPE_DIM_GROUPS, SIFT_SCOPE_DIM_NULL, SIFT_SCOPE_DSET_CAP, SIFT_SCOPE_RDIMS_CAP,
    SIFT_SCOPE_ROLLUP_TUPLES, SIFT_SLA_BINS, SIFT_SLA_SKIP, SIFT_SLA_SUMSQ_OVF, SiftScopeShape,
    ext_merge2, f8_add, time_merge,
};

// ---------------------------------------------------------------------------
// Leaf, group, dim, dset, and cube accumulators
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeLeafAgg {
    pub sum: i128,
    pub sumsq: i128,
    pub nnull: u64,
    pub min: i64,
    pub max: i64,
    pub sum_f: f64,
    pub bin_n: [u64; 5],
    pub min_cnt: u32,
    pub max_cnt: u32,
    pub min2_pack: u32,
    pub max2_pack: u32,
    pub zflags: u16,
}

impl SiftScopeLeafAgg {
    #[inline]
    pub fn empty_for(shape: &SiftScopeShape, m: u32, rows: u64) -> Self {
        Self {
            zflags: shape.leaf_flags(m),
            nnull: rows,
            ..Self::default()
        }
    }

    pub fn add_val(
        &mut self,
        shape: &SiftScopeShape,
        bin_cut: Option<&[[f64; 2]]>,
        m: u32,
        first: bool,
        v: i64,
    ) {
        if shape.float_meas.test(m) {
            if !f8_add(&mut self.sum_f, f64::from_bits(v as u64)) {
                self.zflags |= SIFT_SLA_SKIP;
            }
        } else {
            self.sum = self.sum.wrapping_add(i128::from(v));
            let sq = i128::from(v).wrapping_mul(i128::from(v));
            let (next, ovf) = self.sumsq.overflowing_add(sq);
            self.sumsq = next;
            if ovf {
                self.zflags |= SIFT_SLA_SUMSQ_OVF;
            }
        }
        ext_merge2(
            shape,
            m,
            !first,
            true,
            &mut self.min,
            &mut self.max,
            &mut self.min_cnt,
            &mut self.max_cnt,
            &mut self.min2_pack,
            &mut self.max2_pack,
            v,
            v,
            1,
            1,
            0,
            0,
        );
        if shape.bin_meas.test(m) {
            if let Some(cuts) = bin_cut {
                self.zflags |= SIFT_SLA_BINS;
                let bi = shape.bin_idx(cuts, m, v);
                self.bin_n[bi] += 1;
            } else {
                self.zflags &= !SIFT_SLA_BINS;
            }
        }
    }

    pub fn merge_from(
        &mut self,
        shape: &SiftScopeShape,
        m: u32,
        dst_rows: u64,
        other: &Self,
        src_rows: u64,
    ) {
        if (other.zflags & SIFT_SLA_SKIP) != 0 {
            self.zflags |= SIFT_SLA_SKIP;
            if shape.float_meas.test(m) {
                self.sum_f += other.sum_f;
            }
            return;
        }
        let dst_has = dst_rows > self.nnull;
        let src_has = src_rows > other.nnull;
        ext_merge2(
            shape,
            m,
            dst_has,
            src_has,
            &mut self.min,
            &mut self.max,
            &mut self.min_cnt,
            &mut self.max_cnt,
            &mut self.min2_pack,
            &mut self.max2_pack,
            other.min,
            other.max,
            other.min_cnt,
            other.max_cnt,
            other.min2_pack,
            other.max2_pack,
        );
        self.nnull += other.nnull;
        self.sum = self.sum.wrapping_add(other.sum);
        if !f8_add(&mut self.sum_f, other.sum_f) {
            self.zflags |= SIFT_SLA_SKIP;
        }
        self.zflags |= other.zflags & SIFT_SLA_SUMSQ_OVF;
        let (next, ovf) = self.sumsq.overflowing_add(other.sumsq);
        self.sumsq = next;
        if ovf {
            self.zflags |= SIFT_SLA_SUMSQ_OVF;
        }
        if (self.zflags & SIFT_SLA_BINS) != 0 && (other.zflags & SIFT_SLA_BINS) != 0 {
            for b in 0..5 {
                self.bin_n[b] += other.bin_n[b];
            }
        } else {
            self.zflags &= !SIFT_SLA_BINS;
        }
    }

    pub fn equal_wire(&self, other: &Self, is_float: bool) -> bool {
        self.zflags == other.zflags
            && self.nnull == other.nnull
            && self.min == other.min
            && self.max == other.max
            && self.sum == other.sum
            && (!is_float || self.sum_f.to_bits() == other.sum_f.to_bits())
            && self.bin_n == other.bin_n
            && self.min_cnt == other.min_cnt
            && self.max_cnt == other.max_cnt
            && self.min2_pack == other.min2_pack
            && self.max2_pack == other.max2_pack
    }
}

#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeGroupM {
    pub nn: u64,
    pub sum: i128,
    pub sum_f: f64,
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeGroupExt {
    pub min: i64,
    pub max: i64,
    pub min_cnt: u32,
    pub max_cnt: u32,
    pub min2_pack: u32,
    pub max2_pack: u32,
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeGroupBins {
    pub bin_n: [u64; 5],
}

#[derive(Clone, Debug, Default)]
pub struct SiftScopeGroupRec {
    pub keys: [i64; SIFT_SCOPE_RDIMS_CAP],
    pub cnt: u64,
    pub m: Vec<SiftScopeGroupM>,
    pub ext: Vec<SiftScopeGroupExt>,
    pub bins: Vec<SiftScopeGroupBins>,
}

impl SiftScopeGroupRec {
    pub fn new_zeroed(shape: &SiftScopeShape, keys: &[i64]) -> Self {
        let mut k = [0i64; SIFT_SCOPE_RDIMS_CAP];
        let n = keys.len().min(SIFT_SCOPE_RDIMS_CAP);
        k[..n].copy_from_slice(&keys[..n]);
        let nm = usize::from(shape.nmeas);
        let ext = if shape.minmax {
            vec![SiftScopeGroupExt::default(); nm]
        } else {
            Vec::new()
        };
        let bins = if shape.dim_bins {
            vec![SiftScopeGroupBins::default(); shape.nbins() as usize]
        } else {
            Vec::new()
        };
        Self {
            keys: k,
            cnt: 0,
            m: vec![SiftScopeGroupM::default(); nm],
            ext,
            bins,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct SiftScopeDim {
    pub nk: u8,
    pub overflow: bool,
    pub groups: Vec<SiftScopeGroupRec>,
}

impl SiftScopeDim {
    #[inline]
    pub const fn limit(&self) -> usize {
        if self.nk <= 1 {
            SIFT_SCOPE_DIM_GROUPS
        } else {
            SIFT_SCOPE_ROLLUP_TUPLES
        }
    }

    pub fn sort(&mut self) {
        let nk = usize::from(self.nk.max(1));
        self.groups.sort_by(|a, b| a.keys[..nk].cmp(&b.keys[..nk]));
    }

    pub fn get_or_insert_mut(
        &mut self,
        shape: &SiftScopeShape,
        key: &[i64],
    ) -> Option<&mut SiftScopeGroupRec> {
        if self.overflow {
            return None;
        }
        let nk = usize::from(self.nk.max(1));
        if let Some(pos) = self.groups.iter().position(|g| g.keys[..nk] == key[..nk]) {
            return Some(&mut self.groups[pos]);
        }
        if self.groups.len() >= self.limit() {
            self.overflow = true;
            self.groups.clear();
            return None;
        }
        self.groups.push(SiftScopeGroupRec::new_zeroed(shape, key));
        self.groups.last_mut()
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeDSet {
    pub ids: Vec<i64>,
    pub overflow: bool,
}

impl SiftScopeDSet {
    pub fn append_ids(&mut self, incoming: &[i64]) {
        if self.overflow || incoming.is_empty() {
            return;
        }
        self.ids.extend_from_slice(incoming);
        self.normalize();
    }

    pub fn mark_overflow(&mut self) {
        self.ids.clear();
        self.overflow = true;
    }

    pub fn normalize(&mut self) {
        if self.overflow {
            return;
        }
        self.ids.sort_unstable();
        self.ids.dedup();
        if self.ids.len() > SIFT_SCOPE_DSET_CAP {
            self.mark_overflow();
        }
    }

    pub fn merge_from(&mut self, other: &Self) {
        if self.overflow {
            return;
        }
        if other.overflow {
            self.mark_overflow();
            return;
        }
        self.append_ids(&other.ids);
    }
}

/// Pure-Rust scope summary cube accumulator (`SiftScopeCubeAcc`).
#[derive(Clone, Debug)]
pub struct SiftScopeCubeAcc {
    pub shape: SiftScopeShape,
    pub row_count: u64,
    pub time_min: i64,
    pub time_max: i64,
    pub time_nn: u64,
    pub time_min_cnt: u64,
    pub time_max_cnt: u64,
    pub has_time: bool,
    pub partial: bool,
    pub leaf: Vec<SiftScopeLeafAgg>,
    pub dims: Vec<SiftScopeDim>,
    pub rollups: Vec<SiftScopeDim>,
    pub dsets: Vec<SiftScopeDSet>,
}

/// One row offered to [`SiftScopeCubeAcc::add_row`].
#[derive(Copy, Clone, Debug)]
pub struct ScopeRowInput<'a> {
    pub time: Option<i64>,
    /// Per-measure value (`None` = SQL NULL, `Some(Err(()))` = `SIFT_MEAS_ASIDE`,
    /// `Some(Ok(v))` = non-NULL raw `i64` / float8 bits).
    pub meas: &'a [Option<Result<i64, ()>>],
    pub dims: &'a [i64],
    pub dsets: &'a [Option<i64>],
}

impl SiftScopeCubeAcc {
    pub fn new(shape: SiftScopeShape) -> Result<Self, SiftError> {
        shape.validate()?;
        let nm = usize::from(shape.nmeas);
        let mut leaf = Vec::with_capacity(nm);
        for m in 0..nm {
            leaf.push(SiftScopeLeafAgg::empty_for(&shape, m as u32, 0));
        }
        let dims = (0..usize::from(shape.ndims))
            .map(|_| SiftScopeDim {
                nk: 1,
                overflow: false,
                groups: Vec::new(),
            })
            .collect();
        let rollups = (0..usize::from(shape.nrollups))
            .map(|r| SiftScopeDim {
                nk: shape.rollup[r].nd,
                overflow: false,
                groups: Vec::new(),
            })
            .collect();
        let dsets = (0..usize::from(shape.ndsets))
            .map(|_| SiftScopeDSet::default())
            .collect();
        Ok(Self {
            shape,
            row_count: 0,
            time_min: 0,
            time_max: 0,
            time_nn: 0,
            time_min_cnt: 0,
            time_max_cnt: 0,
            has_time: false,
            partial: false,
            leaf,
            dims,
            rollups,
            dsets,
        })
    }

    pub fn sort(&mut self) {
        for d in &mut self.dims {
            d.sort();
        }
        for r in &mut self.rollups {
            r.sort();
        }
        for ds in &mut self.dsets {
            ds.normalize();
        }
    }

    pub fn add_row(&mut self, row: &ScopeRowInput<'_>, bin_cut: Option<&[[f64; 2]]>) {
        let nm = usize::from(self.shape.nmeas);
        let mut valid = [false; SIFT_SCOPE_MEAS_CAP as usize];
        let mut vals = [0i64; SIFT_SCOPE_MEAS_CAP as usize];
        for m in 0..nm {
            match row.meas.get(m).copied().flatten() {
                None => {
                    self.leaf[m].nnull += 1;
                }
                Some(Err(())) => {
                    self.leaf[m].zflags |= SIFT_SLA_SKIP;
                }
                Some(Ok(v)) => {
                    valid[m] = true;
                    vals[m] = v;
                    let first = self.row_count == self.leaf[m].nnull;
                    self.leaf[m].add_val(&self.shape, bin_cut, m as u32, first, v);
                }
            }
        }
        if let Some(ts) = row.time {
            time_merge(
                &mut self.has_time,
                &mut self.time_min,
                &mut self.time_max,
                &mut self.time_nn,
                &mut self.time_min_cnt,
                &mut self.time_max_cnt,
                true,
                ts,
                ts,
                1,
                1,
                1,
            );
        }
        let shape = self.shape;
        for d in 0..self.dims.len() {
            let dk = row.dims.get(d).copied().unwrap_or(SIFT_SCOPE_DIM_NULL);
            if let Some(rec) = self.dims[d].get_or_insert_mut(&shape, &[dk]) {
                update_group_rec(&shape, rec, &valid[..nm], &vals[..nm], bin_cut);
            }
        }
        for r in 0..self.rollups.len() {
            let def = shape.rollup[r];
            let mut key = [0i64; SIFT_SCOPE_RDIMS_CAP];
            for (j, slot) in key.iter_mut().enumerate().take(usize::from(def.nd)) {
                *slot = row
                    .dims
                    .get(usize::from(def.dim[j]))
                    .copied()
                    .unwrap_or(SIFT_SCOPE_DIM_NULL);
            }
            if let Some(rec) =
                self.rollups[r].get_or_insert_mut(&shape, &key[..usize::from(def.nd)])
            {
                update_group_rec(&shape, rec, &valid[..nm], &vals[..nm], bin_cut);
            }
        }
        for ds in 0..self.dsets.len() {
            if let Some(id) = row.dsets.get(ds).copied().flatten() {
                self.dsets[ds].append_ids(&[id]);
            }
        }
        self.row_count += 1;
    }

    pub fn widen(&mut self, to: &SiftScopeShape) -> Result<(), SiftError> {
        to.validate()?;
        if to.nmeas <= self.shape.nmeas {
            return Ok(());
        }
        let from = usize::from(self.shape.nmeas);
        let kept = SiftMeasMask::low_bits(u32::from(self.shape.nmeas));
        let grown = SiftMeasMask::low_bits(u32::from(to.nmeas)).andnot(kept);
        self.shape.nmeas = to.nmeas;
        self.shape.float_meas = (self.shape.float_meas & kept) | (to.float_meas & grown);
        self.shape.bin_meas = (self.shape.bin_meas & kept) | (to.bin_meas & grown);
        for m in from..usize::from(to.nmeas) {
            self.leaf.push(SiftScopeLeafAgg::empty_for(
                &self.shape,
                m as u32,
                self.row_count,
            ));
        }
        let new_nm = usize::from(to.nmeas);
        let new_nbins = self.shape.nbins() as usize;
        for dim in self.dims.iter_mut().chain(self.rollups.iter_mut()) {
            for rec in &mut dim.groups {
                rec.m.resize(new_nm, SiftScopeGroupM::default());
                if self.shape.minmax {
                    rec.ext.resize(new_nm, SiftScopeGroupExt::default());
                }
                if self.shape.dim_bins {
                    rec.bins.resize(new_nbins, SiftScopeGroupBins::default());
                }
            }
        }
        Ok(())
    }

    pub fn merge_from(&mut self, src: &Self) -> Result<(), SiftError> {
        if src.row_count == 0 {
            return Ok(());
        }
        if !self.shape.shape_compatible(&src.shape) {
            return Err(SiftError::InvalidParam {
                msg: "cannot merge scope cubes with incompatible shapes".to_owned(),
            });
        }
        if src.shape.nmeas > self.shape.nmeas {
            self.widen(&src.shape)?;
        }
        let dst_rows = self.row_count;
        let src_rows = src.row_count;
        let shape = self.shape;
        for m in 0..usize::from(shape.nmeas) {
            let other_leaf = if m < src.leaf.len() {
                src.leaf[m]
            } else {
                SiftScopeLeafAgg::empty_for(&shape, m as u32, src_rows)
            };
            self.leaf[m].merge_from(&shape, m as u32, dst_rows, &other_leaf, src_rows);
        }
        let mut dst_t = crate::shape::TimeAcc {
            has: self.has_time,
            min: self.time_min,
            max: self.time_max,
            nn: self.time_nn,
            min_cnt: self.time_min_cnt,
            max_cnt: self.time_max_cnt,
        };
        dst_t.merge_from(crate::shape::TimeAcc {
            has: src.has_time,
            min: src.time_min,
            max: src.time_max,
            nn: src.time_nn,
            min_cnt: src.time_min_cnt,
            max_cnt: src.time_max_cnt,
        });
        self.has_time = dst_t.has;
        self.time_min = dst_t.min;
        self.time_max = dst_t.max;
        self.time_nn = dst_t.nn;
        self.time_min_cnt = dst_t.min_cnt;
        self.time_max_cnt = dst_t.max_cnt;
        self.row_count += src_rows;
        for d in 0..self.dims.len().min(src.dims.len()) {
            merge_dim(&shape, &mut self.dims[d], &src.dims[d]);
        }
        for r in 0..self.rollups.len().min(src.rollups.len()) {
            merge_dim(&shape, &mut self.rollups[r], &src.rollups[r]);
        }
        for ds in 0..self.dsets.len().min(src.dsets.len()) {
            self.dsets[ds].merge_from(&src.dsets[ds]);
        }
        Ok(())
    }
}

fn update_group_rec(
    shape: &SiftScopeShape,
    rec: &mut SiftScopeGroupRec,
    valid: &[bool],
    vals: &[i64],
    bin_cut: Option<&[[f64; 2]]>,
) {
    rec.cnt += 1;
    for m in 0..usize::from(shape.nmeas) {
        if !valid[m] {
            continue;
        }
        let v = vals[m];
        let first = rec.m[m].nn == 0;
        rec.m[m].nn += 1;
        if shape.float_meas.test(m as u32) {
            rec.m[m].sum_f += f64::from_bits(v as u64);
        } else {
            rec.m[m].sum = rec.m[m].sum.wrapping_add(i128::from(v));
        }
        if shape.minmax {
            let ext = &mut rec.ext[m];
            ext_merge2(
                shape,
                m as u32,
                !first,
                true,
                &mut ext.min,
                &mut ext.max,
                &mut ext.min_cnt,
                &mut ext.max_cnt,
                &mut ext.min2_pack,
                &mut ext.max2_pack,
                v,
                v,
                1,
                1,
                0,
                0,
            );
        }
        if shape.dim_bins
            && shape.bin_meas.test(m as u32)
            && let Some(cuts) = bin_cut
        {
            let ord = shape.bin_ord(m as u32);
            let bi = shape.bin_idx(cuts, m as u32, v);
            rec.bins[ord].bin_n[bi] += 1;
        }
    }
}

fn merge_dim(shape: &SiftScopeShape, dst: &mut SiftScopeDim, src: &SiftScopeDim) {
    if dst.overflow {
        return;
    }
    if src.overflow {
        dst.overflow = true;
        dst.groups.clear();
        return;
    }
    let nk = usize::from(dst.nk.max(1));
    for sg in &src.groups {
        let Some(dg) = dst.get_or_insert_mut(shape, &sg.keys[..nk]) else {
            return;
        };
        dg.cnt += sg.cnt;
        for m in 0..usize::from(shape.nmeas).min(sg.m.len()) {
            let sm = sg.m[m];
            if sm.nn == 0 {
                continue;
            }
            let dst_has = dg.m[m].nn > 0;
            dg.m[m].nn += sm.nn;
            if shape.float_meas.test(m as u32) {
                dg.m[m].sum_f += sm.sum_f;
            } else {
                dg.m[m].sum = dg.m[m].sum.wrapping_add(sm.sum);
            }
            if shape.minmax && m < sg.ext.len() {
                let se = sg.ext[m];
                let de = &mut dg.ext[m];
                ext_merge2(
                    shape,
                    m as u32,
                    dst_has,
                    true,
                    &mut de.min,
                    &mut de.max,
                    &mut de.min_cnt,
                    &mut de.max_cnt,
                    &mut de.min2_pack,
                    &mut de.max2_pack,
                    se.min,
                    se.max,
                    se.min_cnt,
                    se.max_cnt,
                    se.min2_pack,
                    se.max2_pack,
                );
            }
        }
        if shape.dim_bins {
            for bi in 0..dg.bins.len().min(sg.bins.len()) {
                for b in 0..5 {
                    dg.bins[bi].bin_n[b] += sg.bins[bi].bin_n[b];
                }
            }
        }
    }
}
