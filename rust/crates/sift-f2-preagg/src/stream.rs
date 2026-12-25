//! Zero-UAF streaming preaggregate builder (`src/col/f2/preagg/v2.c` `SiftPreaggStream`).
//!
//! Cumulative `member_rows` and `cube_elems` live directly on `PreaggStream`
//! rather than on the transient per-run accumulator that gets reset on spill,
//! eliminating the `v2.c:922` `run_cx`-reset UAF (`c8c32de041`) by construction.

use std::collections::HashMap;

use sift_host::SiftError;

use crate::assemble::assemble_section;
use crate::distinct::{DistinctSet, SketchState};
use crate::merge::{MergePartInput, PreaggGranularity, merge_sections};
use crate::reader::{PartDict, PreaggPartReader};
use crate::soa_pack::SoaPackOptions;
use crate::spec::{PreaggPlan, date_month, trunc_stride, trunc_value};
use crate::wire::{
    DimKind, MeasKind, PreaggBins, PreaggCell, PreaggCubeDesc, PreaggElemEnum, PreaggGroupHdr,
    PreaggMeasure, SIFT_PAG_ENUM_SLOTS, SIFT_PAG_HAS_DISTINCT, SIFT_PAG_HAS_FLOAT,
    SIFT_PAG_HAS_PACKED_DIST, SIFT_PAG_NBINS, SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN,
    SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_NULL_GROUPS, SIFT_PCUBE_PER_FACT, SIFT_PREAGG_MAX_DIMS,
    SketchKind, corrupt, enum_hash, key_cmp,
};

/// Input column values for one granule batch fed into [`PreaggStream::add_granule`].
#[derive(Clone, Debug)]
pub enum ColInput<'a> {
    Int64 {
        vals: &'a [i64],
        isnull: Option<&'a [bool]>,
        scale: u32,
    },
    Float64 {
        vals: &'a [f64],
        isnull: Option<&'a [bool]>,
    },
    DictStr {
        codes: &'a [u32],
        dict: &'a PartDict,
        isnull: Option<&'a [bool]>,
    },
}

impl<'a> ColInput<'a> {
    #[inline]
    fn is_null(&self, r: usize) -> bool {
        match *self {
            Self::Int64 { isnull, .. }
            | Self::Float64 { isnull, .. }
            | Self::DictStr { isnull, .. } => isnull.is_some_and(|n| n[r]),
        }
    }

    fn dim_value(&self, kind: DimKind, r: usize) -> Option<i64> {
        if kind == DimKind::NullFlag {
            return Some(i64::from(!self.is_null(r)));
        }
        if self.is_null(r) {
            return None;
        }
        match *self {
            Self::Int64 { vals, .. } => {
                let raw = vals[r];
                if kind == DimKind::Month {
                    Some(i64::from(date_month(raw as i32)))
                } else if trunc_stride(kind) != 0 {
                    trunc_value(kind, raw)
                } else {
                    Some(raw)
                }
            }
            Self::DictStr { codes, .. } => Some(i64::from(codes[r])),
            Self::Float64 { .. } => None,
        }
    }
}

#[derive(Clone, Debug)]
struct GroupAcc {
    cell: PreaggCell,
    dists: Vec<DistinctSet>,
    sketches: Vec<SketchState>,
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct GroupKey {
    null_mask: u16,
    keys: [i64; SIFT_PREAGG_MAX_DIMS],
}

#[derive(Clone, Debug)]
struct CubeRunAcc {
    groups: Vec<GroupAcc>,
    index: HashMap<GroupKey, usize>,
    cube_flags: u8,
}

impl CubeRunAcc {
    fn new() -> Self {
        Self {
            groups: Vec::new(),
            index: HashMap::new(),
            cube_flags: 0,
        }
    }

    fn approx_bytes(&self, cd: &PreaggCubeDesc) -> usize {
        self.groups.len() * (cd.cell_size() + 64)
    }
}

/// Streaming preaggregate builder with bounded-memory run spilling and UAF-free
/// cumulative `member_rows` / `cube_elems` ownership (`SiftPreaggStream`).
#[derive(Debug)]
pub struct PreaggStream {
    plan: PreaggPlan,
    pack_opts: SoaPackOptions,
    run_mem_cap: usize,
    /// Cumulative member rows owned directly on `PreaggStream` (never invalidated by spills).
    member_rows: u64,
    /// Cumulative element counts per cube owned directly on `PreaggStream`.
    cube_elems: Vec<u64>,
    /// Current in-memory run (replaced on spill; `None` only after `finish()`).
    active_run: Option<Vec<CubeRunAcc>>,
    active_rows: u64,
    spilled_runs: Vec<Vec<u8>>,
    dict_lens: Vec<Option<u32>>,
    sec_flags: u32,
}

impl PreaggStream {
    /// Creates a new stream for `plan`. Set `run_mem_cap > 0` to spill intermediate runs
    /// whenever the active run exceeds `run_mem_cap` bytes.
    pub fn begin(
        plan: PreaggPlan,
        run_mem_cap: usize,
        pack_opts: SoaPackOptions,
    ) -> Result<Self, SiftError> {
        if plan.cubes.is_empty() {
            return Err(corrupt("PreaggPlan must have at least one cube"));
        }
        let ncubes = plan.cubes.len();
        let mut sec_flags = 0u32;
        if plan.packed_distinct {
            sec_flags |= SIFT_PAG_HAS_PACKED_DIST;
        }
        for cd in &plan.cubes {
            if cd.ndistinct > 0 {
                sec_flags |= SIFT_PAG_HAS_DISTINCT;
            }
            for m in 0..usize::from(cd.nmeasures) {
                if cd.meas_kind_at(m).is_some_and(MeasKind::is_float) {
                    sec_flags |= SIFT_PAG_HAS_FLOAT;
                }
            }
        }
        Ok(Self {
            dict_lens: vec![None; plan.ncols],
            cube_elems: vec![0u64; ncubes],
            active_run: Some((0..ncubes).map(|_| CubeRunAcc::new()).collect()),
            plan,
            pack_opts,
            run_mem_cap,
            member_rows: 0,
            active_rows: 0,
            spilled_runs: Vec::new(),
            sec_flags,
        })
    }

    #[inline]
    pub const fn member_rows(&self) -> u64 {
        self.member_rows
    }

    #[inline]
    pub fn cube_elems(&self) -> &[u64] {
        &self.cube_elems
    }

    #[inline]
    pub fn spilled_run_count(&self) -> usize {
        self.spilled_runs.len()
    }

    /// Folds one granule batch of `nrows` rows into the active run, spilling if
    /// `run_mem_cap` is exceeded (`sift_preagg_stream_add`).
    pub fn add_granule(
        &mut self,
        cols: &[ColInput<'_>],
        nrows: usize,
        selected: Option<&[bool]>,
    ) -> Result<(), SiftError> {
        if cols.len() < self.plan.ncols {
            return Err(corrupt("stream add_granule fewer columns than plan.ncols"));
        }
        for (c, col) in cols.iter().take(self.plan.ncols).enumerate() {
            if let ColInput::DictStr { dict, .. } = col {
                let dlen = dict.len() as u32;
                let slot = &mut self.dict_lens[c];
                *slot = Some(slot.map_or(dlen, |cur| cur.max(dlen)));
            }
        }

        let added_members = match selected {
            None => nrows as u64,
            Some(sel) => sel.iter().take(nrows).filter(|&&b| b).count() as u64,
        };
        self.member_rows += added_members;

        for r in 0..nrows {
            if selected.is_some_and(|sel| !sel[r]) {
                continue;
            }
            self.fold_row(cols, r)?;
            self.active_rows += 1;

            if self.run_mem_cap > 0 && self.active_mem_bytes() > self.run_mem_cap {
                self.spill_active_run()?;
            }
        }
        Ok(())
    }

    /// Folds a single fact row that expands into `elem_count` unnested elements
    /// (for `SIFT_PCUBE_PER_FACT` list cubes with optional `element_enum` + buckets).
    pub fn add_per_fact_row(
        &mut self,
        cols: &[ColInput<'_>],
        fact_row: usize,
        elem_rows: &[usize],
    ) -> Result<(), SiftError> {
        if cols.len() < self.plan.ncols {
            return Err(corrupt("add_per_fact_row fewer columns than plan.ncols"));
        }
        self.member_rows += 1;
        let run = self
            .active_run
            .as_mut()
            .ok_or_else(|| corrupt("PreaggStream already finished"))?;

        for (k, acc) in run.iter_mut().enumerate().take(self.plan.cubes.len()) {
            let cd = self.plan.cubes[k];
            let ndims = usize::from(cd.ndims);
            let nmeas = usize::from(cd.nmeasures);

            // Group this fact's elements by cube key to compute per-fact means.
            let mut per_key: HashMap<GroupKey, Vec<usize>> = HashMap::new();
            for &er in elem_rows {
                let mut gkey = GroupKey {
                    null_mask: 0,
                    keys: [0; SIFT_PREAGG_MAX_DIMS],
                };
                for d in 0..ndims {
                    let leaf = usize::from(cd.dim_leaf[d]);
                    let kind = cd.dim_kind_at(d).unwrap_or(DimKind::Int64);
                    // Fact-level dims read `fact_row`; element-level dims read `er`.
                    let row_idx = if er < col_len(&cols[leaf]) {
                        er
                    } else {
                        fact_row
                    };
                    match cols[leaf].dim_value(kind, row_idx) {
                        Some(v) => gkey.keys[d] = v,
                        None => gkey.null_mask |= 1u16 << d,
                    }
                }
                per_key.entry(gkey).or_default().push(er);
            }

            for (gkey, ers) in per_key {
                let gid = get_or_init_group(acc, &cd, &gkey, self.plan.packed_distinct);
                let grp = &mut acc.groups[gid];
                grp.cell.hdr.row_count += ers.len() as u64;
                if (cd.flags & SIFT_PCUBE_PER_FACT) != 0 {
                    grp.cell.fact_count += 1;
                }
                let mut fact_sums = vec![(0.0f64, 0u32); nmeas];
                for &er in &ers {
                    for (m, sum_slot) in fact_sums.iter_mut().enumerate().take(nmeas) {
                        let leaf = usize::from(cd.meas_leaf[m]);
                        let row_idx = if er < col_len(&cols[leaf]) {
                            er
                        } else {
                            fact_row
                        };
                        if let Some(fv) = add_measure_row(
                            &mut grp.cell.measures[m],
                            cd.meas_kind_at(m).unwrap_or(MeasKind::Int64),
                            &cols[leaf],
                            row_idx,
                        ) {
                            sum_slot.0 += fv;
                            sum_slot.1 += 1;
                            if usize::from(cd.bin_meas) == m + 1 {
                                let b = match cd.meas_kind_at(m).unwrap_or(MeasKind::Int64) {
                                    MeasKind::F4 | MeasKind::F8 => {
                                        PreaggBins::bin_f8(cd.bin_cut, fv)
                                    }
                                    _ => PreaggBins::bin_i64(cd.bin_cut, fv as i64),
                                };
                                grp.cell.bins.get_or_insert_with(PreaggBins::default).n[b] += 1;
                            }
                        }
                    }
                }
                if (cd.flags & SIFT_PCUBE_PER_FACT) != 0 {
                    for (m, &(sum, cnt)) in fact_sums.iter().enumerate() {
                        if cnt > 0 {
                            let mean = sum / f64::from(cnt);
                            grp.cell.fact_measures[m].add_f8(mean, true);
                            if usize::from(cd.bin_meas) == m + 1 {
                                let b = PreaggBins::bin_f8(cd.bin_cut, mean);
                                grp.cell.fact_bins.get_or_insert_with(PreaggBins::default).n[b] +=
                                    1;
                            }
                        }
                    }
                    if (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0 {
                        let eleaf = usize::from(cd.enum_leaf);
                        if let Some(&er0) = ers.first()
                            && let ColInput::DictStr {
                                codes,
                                dict,
                                isnull,
                            } = &cols[eleaf]
                        {
                            let row_idx = if er0 < codes.len() { er0 } else { fact_row };
                            if !isnull.is_some_and(|n| n[row_idx])
                                && let Some(bytes) = dict.get(codes[row_idx])
                            {
                                let h = enum_hash(bytes);
                                let ee = grp
                                    .cell
                                    .fact_enum
                                    .get_or_insert_with(PreaggElemEnum::default);
                                let mut slot = 0usize;
                                while slot < SIFT_PAG_ENUM_SLOTS
                                    && ee.hash[slot] != 0
                                    && ee.hash[slot] != h
                                {
                                    slot += 1;
                                }
                                if slot < SIFT_PAG_ENUM_SLOTS {
                                    ee.hash[slot] = h;
                                    ee.cnt[slot] += 1;
                                    if (cd.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0 {
                                        let nn = grp
                                            .cell
                                            .fact_enum_nn
                                            .get_or_insert([0; SIFT_PAG_ENUM_SLOTS]);
                                        nn[slot] += 1;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        self.active_rows += 1;
        if self.run_mem_cap > 0 && self.active_mem_bytes() > self.run_mem_cap {
            self.spill_active_run()?;
        }
        Ok(())
    }

    fn fold_row(&mut self, cols: &[ColInput<'_>], r: usize) -> Result<(), SiftError> {
        let run = self
            .active_run
            .as_mut()
            .ok_or_else(|| corrupt("PreaggStream already finished"))?;
        for (k, acc) in run.iter_mut().enumerate().take(self.plan.cubes.len()) {
            let cd = self.plan.cubes[k];
            let mut gkey = GroupKey {
                null_mask: 0,
                keys: [0; SIFT_PREAGG_MAX_DIMS],
            };
            for d in 0..usize::from(cd.ndims) {
                let leaf = usize::from(cd.dim_leaf[d]);
                let kind = cd.dim_kind_at(d).unwrap_or(DimKind::Int64);
                match cols[leaf].dim_value(kind, r) {
                    Some(v) => gkey.keys[d] = v,
                    None => gkey.null_mask |= 1u16 << d,
                }
            }
            let gid = get_or_init_group(acc, &cd, &gkey, self.plan.packed_distinct);
            let grp = &mut acc.groups[gid];
            grp.cell.hdr.row_count += 1;

            let mut bin_idx = SIFT_PAG_NBINS;
            for m in 0..usize::from(cd.nmeasures) {
                let leaf = usize::from(cd.meas_leaf[m]);
                let mk = cd.meas_kind_at(m).unwrap_or(MeasKind::Int64);
                if let Some(fv) = add_measure_row(&mut grp.cell.measures[m], mk, &cols[leaf], r)
                    && usize::from(cd.bin_meas) == m + 1
                {
                    bin_idx = match mk {
                        MeasKind::F4 | MeasKind::F8 => PreaggBins::bin_f8(cd.bin_cut, fv),
                        _ => PreaggBins::bin_i64(cd.bin_cut, fv as i64),
                    };
                    grp.cell.bins.get_or_insert_with(PreaggBins::default).n[bin_idx] += 1;
                }
            }

            let sks = self.plan.sketches.get(k).map(Vec::as_slice).unwrap_or(&[]);
            for (s, sk_spec) in sks.iter().enumerate() {
                let leaf = usize::from(sk_spec.leaf);
                if cols[leaf].is_null(r) {
                    continue;
                }
                let Some(kind) = SketchKind::from_u16(sk_spec.kind) else {
                    continue;
                };
                match (kind, &cols[leaf]) {
                    (SketchKind::Hll32, ColInput::Int64 { vals, .. }) => {
                        let h = sift_codec::fmix64(vals[r] as i32 as u64);
                        grp.sketches[s].add_hll_hash(h);
                    }
                    (SketchKind::Hll64, ColInput::Int64 { vals, .. }) => {
                        let h = sift_codec::fmix64(vals[r] as u64);
                        grp.sketches[s].add_hll_hash(h);
                    }
                    (SketchKind::HllBytes, ColInput::DictStr { codes, dict, .. }) => {
                        if let Some(bytes) = dict.get(codes[r]) {
                            let h = sift_codec::term_hash64(bytes);
                            grp.sketches[s].add_hll_hash(h);
                        }
                    }
                    (
                        SketchKind::Kll | SketchKind::KllDate | SketchKind::KllTimestamp,
                        ColInput::Float64 { vals, .. },
                    ) => {
                        grp.sketches[s].add_kll_f64(sk_spec.k, vals[r])?;
                    }
                    (
                        SketchKind::Kll | SketchKind::KllDate | SketchKind::KllTimestamp,
                        ColInput::Int64 { vals, scale, .. },
                    ) => {
                        let div = 10.0_f64.powi(*scale as i32);
                        grp.sketches[s].add_kll_f64(sk_spec.k, (vals[r] as f64) / div)?;
                    }
                    _ => {}
                }
            }

            for d in 0..usize::from(cd.ndistinct) {
                let leaf = usize::from(cd.dist_leaf[d]);
                if cols[leaf].is_null(r) {
                    continue;
                }
                let slot = if cd.bin_meas != 0 {
                    d * (SIFT_PAG_NBINS + 1) + bin_idx
                } else {
                    d
                };
                match &cols[leaf] {
                    ColInput::Int64 { vals, .. } => grp.dists[slot].add_i64(vals[r], 1),
                    ColInput::DictStr { codes, dict, .. } => {
                        grp.dists[slot].add_dict_code(codes[r], dict.len() as u32);
                    }
                    ColInput::Float64 { .. } => {}
                }
            }
        }
        Ok(())
    }

    fn active_mem_bytes(&self) -> usize {
        self.active_run.as_ref().map_or(0, |run| {
            run.iter()
                .zip(&self.plan.cubes)
                .map(|(acc, cd)| acc.approx_bytes(cd))
                .sum()
        })
    }

    fn emit_active_run_section(&mut self) -> Result<Vec<u8>, SiftError> {
        let Some(run) = self.active_run.take() else {
            return Err(corrupt("active run missing"));
        };
        let ncubes = self.plan.cubes.len();
        let mut cubes_out = self.plan.cubes.clone();
        let mut granules: Vec<Vec<Vec<PreaggCell>>> = Vec::with_capacity(ncubes);
        let mut dist = Vec::new();

        for (k, mut acc) in run.into_iter().enumerate() {
            let cd = &mut cubes_out[k];
            cd.flags |= acc.cube_flags;
            let ndims = usize::from(cd.ndims);

            // Update cumulative `cube_elems` directly on `PreaggStream` BEFORE
            // dropping `acc` (zero-UAF guarantee matching commit `c8c32de041`).
            for grp in &acc.groups {
                let is_sentinel = (cd.flags & SIFT_PCUBE_ELEMENTS) != 0
                    && ndims > 1
                    && (grp.cell.hdr.dim_null_mask & (1u16 << (ndims - 1))) != 0;
                if !is_sentinel {
                    self.cube_elems[k] += grp.cell.hdr.row_count;
                }
            }

            acc.groups.sort_by(|a, b| {
                key_cmp(
                    a.cell.hdr.dim_null_mask,
                    &a.cell.hdr.keys,
                    b.cell.hdr.dim_null_mask,
                    &b.cell.hdr.keys,
                    ndims,
                )
            });

            let mut cells = Vec::with_capacity(acc.groups.len());
            for mut grp in acc.groups {
                crate::merge::flush_cell_sidecars(
                    cd,
                    &mut grp.cell,
                    &grp.sketches,
                    &mut grp.dists,
                    &self.dict_lens,
                    &mut dist,
                );
                cells.push(grp.cell);
            }
            cd.max_groups_per_gran = cells.len() as u32;
            granules.push(vec![cells]);
        }

        self.active_rows = 0;
        assemble_section(
            &cubes_out,
            &self.plan.sketches,
            &granules,
            self.sec_flags,
            &dist,
            self.pack_opts,
        )
    }

    fn spill_active_run(&mut self) -> Result<(), SiftError> {
        let sec = self.emit_active_run_section()?;
        self.spilled_runs.push(sec);
        let ncubes = self.plan.cubes.len();
        self.active_run = Some((0..ncubes).map(|_| CubeRunAcc::new()).collect());
        Ok(())
    }

    /// Finalizes the stream, merging any spilled runs into a single `PAG2` section
    /// (`sift_preagg_stream_finish`). `member_rows()` and `cube_elems()` remain valid!
    pub fn finish(&mut self) -> Result<Vec<u8>, SiftError> {
        if self.spilled_runs.is_empty() {
            return self.emit_active_run_section();
        }
        if self.active_rows > 0 {
            let tail = self.emit_active_run_section()?;
            self.spilled_runs.push(tail);
        } else {
            self.active_run = None;
        }
        let mut readers = Vec::with_capacity(self.spilled_runs.len());
        for run_bytes in &self.spilled_runs {
            readers.push(PreaggPartReader::open_bytes(
                run_bytes.as_slice(),
                self.plan.ncols,
                0,
            )?);
        }
        let mut inputs: Vec<MergePartInput<'_>> = readers
            .iter_mut()
            .map(|r| MergePartInput {
                reader: r,
                first_gran: 0,
                ngrans: 1,
                dict_remap: None,
            })
            .collect();
        merge_sections(
            &mut inputs,
            PreaggGranularity::Part,
            &self.dict_lens,
            self.pack_opts,
        )
    }
}

fn col_len(col: &ColInput<'_>) -> usize {
    match *col {
        ColInput::Int64 { vals, .. } => vals.len(),
        ColInput::Float64 { vals, .. } => vals.len(),
        ColInput::DictStr { codes, .. } => codes.len(),
    }
}

fn get_or_init_group(
    acc: &mut CubeRunAcc,
    cd: &PreaggCubeDesc,
    gkey: &GroupKey,
    packed_distinct: bool,
) -> usize {
    if let Some(&id) = acc.index.get(gkey) {
        return id;
    }
    let id = acc.groups.len();
    let mut cell = PreaggCell::empty_for_cube(cd);
    cell.hdr = PreaggGroupHdr {
        row_count: 0,
        dim_null_mask: gkey.null_mask,
        flags: 0,
        pad: 0,
        pad2: 0,
        keys: gkey.keys,
    };
    if gkey.null_mask != 0 {
        acc.cube_flags |= SIFT_PCUBE_NULL_GROUPS;
    }
    acc.groups.push(GroupAcc {
        cell,
        dists: vec![DistinctSet::new(packed_distinct); cd.cell_ndist()],
        sketches: vec![SketchState::Empty; usize::from(cd.nsketches)],
    });
    acc.index.insert(gkey.clone(), id);
    id
}

fn add_measure_row(
    pm: &mut PreaggMeasure,
    mk: MeasKind,
    col: &ColInput<'_>,
    r: usize,
) -> Option<f64> {
    if col.is_null(r) {
        return None;
    }
    match (mk, col) {
        (MeasKind::Int64, ColInput::Int64 { vals, .. }) => {
            pm.add_i64(vals[r]);
            Some(vals[r] as f64)
        }
        (MeasKind::Num64, ColInput::Int64 { vals, scale, .. }) => {
            pm.scale_or_special = *scale;
            pm.add_i64(vals[r]);
            Some((vals[r] as f64) / 10.0_f64.powi(*scale as i32))
        }
        (MeasKind::F4 | MeasKind::F8, ColInput::Float64 { vals, .. }) => {
            pm.add_f8(vals[r], true);
            Some(vals[r])
        }
        (MeasKind::F4 | MeasKind::F8, ColInput::Int64 { vals, scale, .. }) => {
            let fv = (vals[r] as f64) / 10.0_f64.powi(*scale as i32);
            pm.add_f8(fv, true);
            Some(fv)
        }
        _ => None,
    }
}
