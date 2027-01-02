//! Safe Format 2.4 row-delta correction application (`corr_apply.c`),
//! contrib-tree signed cell patching (`contrib_patch.c`), and planner cost
//! synopsis wire decoding (`cost_synopsis.c`).

mod args;
use crate::fold::exact::{SIFT_PAG_MONTH_DAY_MAX, SIFT_PAG_MONTH_DAY_MIN};
pub use args::ApplyCorrectionsSectionArgs;
use core::cmp::Ordering;
use std::collections::HashMap;

use crate::assemble::assemble_section;
use crate::delta::subtract_cell;
use crate::distinct::{decode_int_distinct, retract_int_distinct, write_sorted_int_set};
use crate::merge::merge_cell;
use crate::merge_plan::dict_bsearch_bytes;
use crate::reader::{BytesPartSource, PreaggPartReader};
use crate::soa::pack::SoaPackOptions;
use crate::spec::{date_month, trunc_stride, trunc_value};
use crate::wire::{
    DimKind, MeasKind, PreaggBins, PreaggCell, PreaggCubeDesc, PreaggDistRef, PreaggElemEnum, PreaggGroupHdr,
    PreaggMeasure, SIFT_PAG_ENUM_SLOTS, SIFT_PAG_NBINS, SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN,
    SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_NULL_GROUPS, SIFT_PCUBE_PER_FACT, SIFT_PDIST_EMPTY, SIFT_PDIST_MODE_MASK,
    SIFT_PDIST_MULT_SAT, SIFT_PDIST_OVERFLOW, SIFT_PDIST_PATCHED, SIFT_PDIST_SAT_TOUCHED, SIFT_PGRP_DIST_OVERFLOW,
    SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_MEAS, enum_hash, key_cmp,
};

pub(crate) const SIFT_CORR_VAL_NULL: u8 = 0x01;
pub(crate) const SIFT_CORR_VAL_GROUP: u8 = 0x02;
pub(crate) const SIFT_CORR_VAL_CHILD: u8 = 0x04;
pub(crate) const SIFT_XFORM_CORR_PREAGG_SUB: u16 = 4;
pub(crate) const SIFT_XFORM_CORR_PREAGG_ADD: u16 = 5;
pub(crate) const SIFT_XFORM_CORR_F_DV: u16 = 1 << 0;
pub(crate) const SIFT_XFORM_CORR_F_CD: u16 = 1 << 1;

use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};
use sift_host::SiftError;

/// One row-delta correction descriptor (`SiftTransformCorrection`).
#[derive(Copy, Clone, Debug, Default)]
pub struct CorrRecord {
    pub source_gen: u64,
    pub src_granule: u32,
    pub kind: u16,
    pub flags: u16,
    pub payload_off: u32,
    pub payload_len: u32,
}

/// Filter selecting which corrections apply to a target granule (`SiftPreaggCorrFilter`).
#[derive(Copy, Clone, Debug, Default)]
pub struct CorrFilter {
    pub src_gen: u64,
    pub gran_lo: u32,
    pub gran_hi: u32,
    pub out_base: u32,
    pub apply_dv: bool,
    pub apply_cd: bool,
    pub reject_dv: bool,
}

use sift_f2_wire::common::CorrVal;

#[derive(Default)]
struct FactAcc {
    cell_idx: usize,
    cnt: [u32; SIFT_PREAGG_MAX_MEAS],
    isum: [i128; SIFT_PREAGG_MAX_MEAS],
    fsum: [f64; SIFT_PREAGG_MAX_MEAS],
    fcomp: [f64; SIFT_PREAGG_MAX_MEAS],
    nonfinite: [bool; SIFT_PREAGG_MAX_MEAS],
}

fn parse_corr_row(payload: &[u8], off: u32, len: u32) -> Option<(Vec<CorrVal>, &[u8])> {
    let start = off as usize;
    let total = len as usize;
    if total < 8 || start.checked_add(total)? > payload.len() {
        return None;
    }
    let slice = &payload[start..start + total];
    let nvals = u16::from_le_bytes([slice[0], slice[1]]) as usize;
    let str_bytes = u32::from_le_bytes([slice[4], slice[5], slice[6], slice[7]]) as usize;
    let vals_bytes = nvals.checked_mul(16)?;
    if 8usize.checked_add(vals_bytes)?.checked_add(str_bytes)? != total {
        return None;
    }
    let mut vals = Vec::with_capacity(nvals);
    for i in 0..nvals {
        let b = &slice[8 + i * 16..8 + (i + 1) * 16];
        vals.push(CorrVal {
            leaf: u16::from_le_bytes([b[0], b[1]]),
            kind: b[2],
            isnull: b[3],
            str_len: u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            val: i64::from_le_bytes([b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]]),
        });
    }
    Some((vals, &slice[8 + vals_bytes..]))
}

fn find_val(vals: &[CorrVal], leaf: u16, elem_idx: Option<u32>) -> Option<CorrVal> {
    match elem_idx {
        None => vals
            .iter()
            .copied()
            .find(|v| v.leaf == leaf && (v.isnull & (SIFT_CORR_VAL_GROUP | SIFT_CORR_VAL_CHILD)) == 0),
        Some(target) => {
            let mut seen = 0u32;
            for &v in vals {
                if v.leaf != leaf {
                    continue;
                }
                if (v.isnull & (SIFT_CORR_VAL_GROUP | SIFT_CORR_VAL_CHILD)) == 0 {
                    return Some(v);
                }
                if (v.isnull & SIFT_CORR_VAL_CHILD) != 0 {
                    if seen == target {
                        return Some(v);
                    }
                    seen += 1;
                }
            }
            None
        }
    }
}

fn find_group_nelem(vals: &[CorrVal], group_leaf: i32) -> Option<u32> {
    if group_leaf < 0 {
        return None;
    }
    let gl = group_leaf as u16;
    for &v in vals {
        if (v.isnull & SIFT_CORR_VAL_GROUP) != 0 && v.leaf == gl {
            return (v.val >= 0 && v.val <= i64::from(i32::MAX)).then_some(v.val as u32);
        }
    }
    None
}

fn corr_str(v: CorrVal, strs: &[u8]) -> Option<&[u8]> {
    if v.val < 0 {
        return None;
    }
    let off = v.val as usize;
    let end = off.checked_add(v.str_len as usize)?;
    strs.get(off..end)
}

fn corr_decode_dim(
    cd: &PreaggCubeDesc,
    d: usize,
    dicts: &[Option<Vec<&[u8]>>],
    v: Option<CorrVal>,
    strs: &[u8],
    null_mask: &mut u16,
) -> Option<i64> {
    let v = v?;
    if (v.isnull & SIFT_CORR_VAL_NULL) != 0 {
        *null_mask |= 1u16 << d;
        return Some(0);
    }
    let dk = cd.dim_kind_at(d)?;
    if dk == DimKind::Int64 {
        return Some(v.val);
    }
    if dk == DimKind::Month {
        if v.val < SIFT_PAG_MONTH_DAY_MIN || v.val > SIFT_PAG_MONTH_DAY_MAX {
            return None;
        }
        return Some(i64::from(date_month(v.val as i32)));
    }
    if trunc_stride(dk) != 0 {
        return trunc_value(dk, v.val);
    }
    if dk == DimKind::Dict32 {
        let leaf = usize::from(cd.dim_leaf[d]);
        let table = dicts.get(leaf)?.as_ref()?;
        let s = corr_str(v, strs)?;
        let pos = table.iter().position(|&entry| entry == s)?;
        return Some(pos as i64);
    }
    None
}

fn corr_val_f8(v: CorrVal) -> Option<f64> {
    match u32::from(v.kind) {
        SIFT_CELL_F8 => Some(f64::from_bits(v.val as u64)),
        SIFT_CELL_INT => Some(v.val as f64),
        _ => None,
    }
}

fn corr_matches(c: &CorrRecord, filters: &[CorrFilter], g: u32, by_granule: bool) -> i32 {
    for f in filters {
        if c.source_gen != f.src_gen {
            continue;
        }
        if (c.flags & SIFT_XFORM_CORR_F_DV) != 0 && !f.apply_dv {
            continue;
        }
        if (c.flags & SIFT_XFORM_CORR_F_CD) != 0 && !f.apply_cd {
            continue;
        }
        if by_granule {
            if c.src_granule < f.gran_lo || c.src_granule >= f.gran_hi {
                continue;
            }
            if f.out_base + (c.src_granule - f.gran_lo) != g {
                continue;
            }
        }
        return if f.reject_dv && (c.flags & SIFT_XFORM_CORR_F_DV) != 0 { -1 } else { 1 };
    }
    0
}

fn corr_dist_add_one(
    ref_in: PreaggDistRef,
    bytes: &[u8],
    val: i64,
    dst_dist: &mut Vec<u8>,
) -> Result<Option<PreaggDistRef>, SiftError> {
    let mode = ref_in.mode & SIFT_PDIST_MODE_MASK;
    if mode == SIFT_PDIST_OVERFLOW {
        return Ok(None);
    }
    let mut pairs = if mode == SIFT_PDIST_EMPTY { Vec::new() } else { decode_int_distinct(&ref_in, bytes)? };
    match pairs.binary_search_by_key(&val, |&(v, _)| v) {
        Ok(idx) => {
            if pairs[idx].1 == SIFT_PDIST_MULT_SAT {
                return Ok(None);
            }
            pairs[idx].1 += 1;
        }
        Err(idx) => pairs.insert(idx, (val, 1)),
    }
    let mut kept = write_sorted_int_set(dst_dist, pairs);
    kept.mode |= SIFT_PDIST_PATCHED;
    Ok(Some(kept))
}

fn corr_dist_apply(
    reader: &PreaggPartReader<BytesPartSource>,
    local_dist: &mut Vec<u8>,
    dref: &mut PreaggDistRef,
    val: i64,
    is_add: bool,
) -> Result<bool, SiftError> {
    let mode = dref.mode & SIFT_PDIST_MODE_MASK;
    if mode == SIFT_PDIST_OVERFLOW {
        return Ok(false);
    }
    let raw_bytes: Vec<u8> = if dref.len == 0 || mode == SIFT_PDIST_EMPTY {
        Vec::new()
    } else if (dref.mode & SIFT_PDIST_PATCHED) != 0 {
        let s = dref.off as usize;
        let Some(e) = s.checked_add(usize::from(dref.len)) else {
            return Ok(false);
        };
        let Some(sl) = local_dist.get(s..e) else {
            return Ok(false);
        };
        sl.to_vec()
    } else {
        reader.read_dist_span(u64::from(dref.off), u64::from(dref.len))?
    };
    if is_add {
        let Some(kept) = corr_dist_add_one(*dref, &raw_bytes, val, local_dist)? else {
            return Ok(false);
        };
        *dref = kept;
        Ok(true)
    } else {
        let (mut kept, sat) = retract_int_distinct(local_dist, dref, &raw_bytes, &[val])?;
        if sat {
            return Ok(false);
        }
        kept.mode |= SIFT_PDIST_PATCHED;
        *dref = kept;
        Ok(true)
    }
}

fn apply_elem_enum(cell: &mut PreaggCell, v: Option<CorrVal>, strs: &[u8], is_add: bool) -> Option<Option<usize>> {
    let v = v?;
    if (v.isnull & SIFT_CORR_VAL_NULL) != 0 {
        return Some(None);
    }
    let s = corr_str(v, strs)?;
    let h = enum_hash(s);
    let ee = cell.fact_enum.get_or_insert_with(PreaggElemEnum::default);
    for slot in 0..SIFT_PAG_ENUM_SLOTS {
        if ee.hash[slot] == h || (is_add && ee.hash[slot] == 0) {
            if is_add {
                ee.hash[slot] = h;
                ee.cnt[slot] = ee.cnt[slot].checked_add(1)?;
            } else if ee.cnt[slot] == 0 {
                return None;
            } else {
                ee.cnt[slot] -= 1;
                if ee.cnt[slot] == 0 {
                    ee.hash[slot] = 0;
                }
            }
            return Some(Some(slot));
        }
    }
    None
}

fn apply_one_row_cell(
    cd: &PreaggCubeDesc,
    reader: &PreaggPartReader<BytesPartSource>,
    dicts: &[Option<Vec<&[u8]>>],
    cells: &mut Vec<PreaggCell>,
    local_dist: &mut Vec<u8>,
    vals: &[CorrVal],
    strs: &[u8],
    is_add: bool,
    elem_idx: Option<u32>,
    rfa: Option<&mut Vec<FactAcc>>,
) -> Result<Option<Option<usize>>, SiftError> {
    let mut null_mask = 0u16;
    let mut keys = [0i64; SIFT_PREAGG_MAX_DIMS];
    for (d, key_slot) in keys.iter_mut().enumerate().take(usize::from(cd.ndims)) {
        let v = find_val(vals, cd.dim_leaf[d], elem_idx);
        let Some(k) = corr_decode_dim(cd, d, dicts, v, strs, &mut null_mask) else {
            return Ok(None);
        };
        *key_slot = k;
    }
    let ndims = usize::from(cd.ndims);
    let cell_idx = match cells
        .iter()
        .position(|c| key_cmp(c.hdr.dim_null_mask, &c.hdr.keys, null_mask, &keys, ndims) == Ordering::Equal)
    {
        Some(idx) => idx,
        None if is_add => {
            let mut c = PreaggCell::empty_for_cube(cd);
            c.hdr.dim_null_mask = null_mask;
            c.hdr.keys = keys;
            cells.push(c);
            cells.len() - 1
        }
        None => return Ok(None),
    };
    let cell = &mut cells[cell_idx];
    if is_add {
        cell.hdr.row_count = cell.hdr.row_count.saturating_add(1);
    } else if cell.hdr.row_count == 0 {
        return Ok(None);
    } else {
        cell.hdr.row_count -= 1;
    }

    let eslot = if (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0 {
        let v = find_val(vals, cd.enum_leaf, elem_idx);
        let Some(es) = apply_elem_enum(cell, v, strs, is_add) else {
            return Ok(None);
        };
        es
    } else {
        None
    };

    let fa = rfa.map(|list| {
        if let Some(pos) = list.iter().position(|a| a.cell_idx == cell_idx) {
            pos
        } else {
            list.push(FactAcc { cell_idx, ..FactAcc::default() });
            list.len() - 1
        }
    });

    let mut bin_idx = SIFT_PAG_NBINS;
    for m in 0..usize::from(cd.nmeasures) {
        let Some(v) = find_val(vals, cd.meas_leaf[m], elem_idx) else {
            return Ok(None);
        };
        if (v.isnull & SIFT_CORR_VAL_NULL) != 0 {
            continue;
        }
        let Some(mk) = cd.meas_kind_at(m) else {
            return Ok(None);
        };
        let pm = &mut cell.measures[m];
        let mut this_bin = None;
        if mk == MeasKind::Int64 {
            if is_add {
                pm.add_i64(v.val);
            } else {
                let mut one = PreaggMeasure::default_for_kind(MeasKind::Int64);
                one.add_i64(v.val);
                if !pm.subtract_i64(&one) {
                    return Ok(None);
                }
            }
            if usize::from(cd.bin_meas) == m + 1 {
                this_bin = Some(PreaggBins::bin_i64(cd.bin_cut, v.val));
            }
        } else if matches!(mk, MeasKind::F4 | MeasKind::F8) {
            let Some(f) = corr_val_f8(v) else {
                return Ok(None);
            };
            if is_add {
                pm.add_f8(f, true);
            } else if !pm.sub_f8(f, true) {
                return Ok(None);
            }
            if usize::from(cd.bin_meas) == m + 1 {
                this_bin = Some(PreaggBins::bin_f8(cd.bin_cut, f));
            }
        } else {
            return Ok(None);
        }
        if let Some(b) = this_bin {
            bin_idx = b;
            let bins = cell.bins.get_or_insert_with(PreaggBins::default);
            if is_add {
                bins.n[b] += 1;
            } else if bins.n[b] == 0 {
                return Ok(None);
            } else {
                bins.n[b] -= 1;
            }
        }
        if let Some(es) = eslot
            && usize::from(cd.bin_meas) == m + 1
            && (cd.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0
        {
            let nn = cell.fact_enum_nn.get_or_insert([0; SIFT_PAG_ENUM_SLOTS]);
            if is_add {
                nn[es] += 1;
            } else if nn[es] == 0 {
                return Ok(None);
            } else {
                nn[es] -= 1;
            }
        }
    }
    for d in 0..usize::from(cd.ndistinct) {
        let Some(v) = find_val(vals, cd.dist_leaf[d], elem_idx) else {
            return Ok(None);
        };
        if (v.isnull & SIFT_CORR_VAL_NULL) != 0 {
            continue;
        }
        let slot = if cd.bin_meas != 0 { d * (SIFT_PAG_NBINS + 1) + bin_idx } else { d };
        if slot >= cell.dists.len() || !corr_dist_apply(reader, local_dist, &mut cell.dists[slot], v.val, is_add)? {
            return Ok(None);
        }
    }
    Ok(Some(fa))
}

/// Neumaier compensated addition used by per-fact float accumulators.
#[inline]
pub(crate) fn neumaier_accum(sum: &mut f64, comp: &mut f64, nonfinite: &mut bool, v: f64) {
    if !v.is_finite() {
        *nonfinite = true;
        return;
    }
    let t = *sum + v;
    *comp += if sum.abs() >= v.abs() { (*sum - t) + v } else { (v - t) + *sum };
    *sum = t;
}

fn update_fact_acc(cd: &PreaggCubeDesc, fa: &mut FactAcc, vals: &[CorrVal], elem_idx: Option<u32>) -> bool {
    for m in 0..usize::from(cd.nmeasures) {
        let Some(v) = find_val(vals, cd.meas_leaf[m], elem_idx) else {
            return false;
        };
        if (v.isnull & SIFT_CORR_VAL_NULL) != 0 {
            continue;
        }
        let Some(mk) = cd.meas_kind_at(m) else {
            return false;
        };
        if matches!(mk, MeasKind::F4 | MeasKind::F8) {
            let Some(f) = corr_val_f8(v) else {
                return false;
            };
            fa.cnt[m] += 1;
            neumaier_accum(&mut fa.fsum[m], &mut fa.fcomp[m], &mut fa.nonfinite[m], f);
        } else if mk == MeasKind::Int64 {
            fa.isum[m] += i128::from(v.val);
            fa.cnt[m] += 1;
        } else {
            return false;
        }
    }
    true
}

fn flush_fact_accs(cd: &PreaggCubeDesc, cells: &mut [PreaggCell], rfa: &[FactAcc], is_add: bool) -> bool {
    for a in rfa {
        let cell = &mut cells[a.cell_idx];
        if is_add {
            cell.fact_count += 1;
        } else if cell.fact_count == 0 {
            return false;
        } else {
            cell.fact_count -= 1;
        }
        for m in 0..usize::from(cd.nmeasures) {
            if a.cnt[m] == 0 {
                continue;
            }
            let Some(mk) = cd.meas_kind_at(m) else {
                return false;
            };
            let favg = if matches!(mk, MeasKind::F4 | MeasKind::F8) {
                if a.nonfinite[m] {
                    return false;
                }
                (a.fsum[m] + a.fcomp[m]) / f64::from(a.cnt[m])
            } else {
                (a.isum[m] as f64) / f64::from(a.cnt[m])
            };
            let fm = &mut cell.fact_measures[m];
            if is_add {
                fm.add_f8(favg, true);
            } else if !fm.sub_f8(favg, true) {
                return false;
            }
            if usize::from(cd.bin_meas) == m + 1 {
                let b = PreaggBins::bin_f8(cd.bin_cut, favg);
                let bins = cell.fact_bins.get_or_insert_with(PreaggBins::default);
                if is_add {
                    bins.n[b] += 1;
                } else if bins.n[b] == 0 {
                    return false;
                } else {
                    bins.n[b] -= 1;
                }
            }
        }
    }
    true
}

/// Applies Format 2.4 row-delta corrections directly to a serialized `PAG2`
/// section (`sift_preagg_apply_corrections` in `src/col/f2/preagg/corr_apply.c`).
pub fn apply_corrections_section(
    ApplyCorrectionsSectionArgs {
        pa_data,
        group_leaf,
        dicts,
        ngranules,
        by_granule,
        corrs,
        payload,
        filters,
        allow_seek,
    }: ApplyCorrectionsSectionArgs<'_, '_, '_, '_, '_, '_>,
) -> Result<Option<Vec<u8>>, SiftError> {
    let mut reader = PreaggPartReader::open(BytesPartSource::new(pa_data.to_vec()), dicts.len(), 0)?;
    let hdr_flags = reader.hdr().flags;
    let ncubes = usize::from(reader.hdr().ncubes);
    if ncubes == 0 || ncubes > SIFT_PREAGG_MAX_CUBES || reader.hdr().ngranules != ngranules {
        return Ok(None);
    }
    let mut cubes = reader.cubes().to_vec();
    for cd in &cubes {
        if cd.nsketches != 0 {
            return Ok(None);
        }
        for d in 0..usize::from(cd.ndims) {
            let Some(dk) = cd.dim_kind_at(d) else {
                return Ok(None);
            };
            if !matches!(dk, DimKind::Int64 | DimKind::Dict32 | DimKind::Month) && trunc_stride(dk) == 0 {
                return Ok(None);
            }
        }
        for m in 0..usize::from(cd.nmeasures) {
            if !cd.meas_kind_at(m).is_some_and(|mk| matches!(mk, MeasKind::Int64 | MeasKind::F4 | MeasKind::F8)) {
                return Ok(None);
            }
        }
    }

    let mut out_dist = Vec::new();
    let mut all_granules: Vec<Vec<Vec<PreaggCell>>> = Vec::with_capacity(ncubes);

    for (k, cd) in cubes.iter_mut().enumerate() {
        cd.flags &= !SIFT_PCUBE_NULL_GROUPS;
        let mut cube_grans = Vec::with_capacity(ngranules as usize);
        let mut cube_max = 0u32;
        let per_fact = (cd.flags & SIFT_PCUBE_PER_FACT) != 0;

        for g in 0..ngranules {
            let gran = reader.read_granule(k, g)?;
            let Some(base_cells) = gran.cells.as_cells() else {
                return Ok(None);
            };
            let mut cells = base_cells.to_vec();
            let mut local_dist = Vec::new();
            let orig_len = cells.len();

            for pass in 0..2 {
                let want = if pass == 0 { SIFT_XFORM_CORR_PREAGG_ADD } else { SIFT_XFORM_CORR_PREAGG_SUB };
                let is_add = want == SIFT_XFORM_CORR_PREAGG_ADD;
                for c in corrs {
                    if c.kind != want {
                        continue;
                    }
                    let m = corr_matches(c, filters, g, by_granule);
                    if m == 0 {
                        continue;
                    }
                    if m < 0 {
                        return Ok(None);
                    }
                    let Some((vals, strs)) = parse_corr_row(payload, c.payload_off, c.payload_len) else {
                        return Ok(None);
                    };
                    let mut rfa: Vec<FactAcc> = Vec::new();
                    if (cd.flags & SIFT_PCUBE_ELEMENTS) != 0 {
                        let Some(nelem) = find_group_nelem(&vals, group_leaf) else {
                            return Ok(None);
                        };
                        for e in 0..nelem {
                            let Some(fa_idx) = apply_one_row_cell(
                                cd,
                                &reader,
                                dicts,
                                &mut cells,
                                &mut local_dist,
                                &vals,
                                strs,
                                is_add,
                                Some(e),
                                per_fact.then_some(&mut rfa),
                            )?
                            else {
                                return Ok(None);
                            };
                            if let Some(fi) = fa_idx
                                && !update_fact_acc(cd, &mut rfa[fi], &vals, Some(e))
                            {
                                return Ok(None);
                            }
                        }
                    } else {
                        let Some(fa_idx) = apply_one_row_cell(
                            cd,
                            &reader,
                            dicts,
                            &mut cells,
                            &mut local_dist,
                            &vals,
                            strs,
                            is_add,
                            None,
                            per_fact.then_some(&mut rfa),
                        )?
                        else {
                            return Ok(None);
                        };
                        if let Some(fi) = fa_idx
                            && !update_fact_acc(cd, &mut rfa[fi], &vals, None)
                        {
                            return Ok(None);
                        }
                    }
                    if per_fact && !flush_fact_accs(cd, &mut cells, &rfa, is_add) {
                        return Ok(None);
                    }
                }
            }

            let ndims = usize::from(cd.ndims);
            if cells.len() > orig_len && cells.len() > 1 {
                sift_host::sort::sort_by(&mut cells[..], &mut |a, b| {
                    key_cmp(a.hdr.dim_null_mask, &a.hdr.keys, b.hdr.dim_null_mask, &b.hdr.keys, ndims)
                });
            }
            let mut live_cells = Vec::with_capacity(cells.len());
            for mut cell in cells {
                if cell.hdr.row_count == 0 {
                    continue;
                }
                if cell.hdr.dim_null_mask != 0 {
                    cd.flags |= SIFT_PCUBE_NULL_GROUPS;
                }
                cell.hdr.flags &= !SIFT_PGRP_DIST_OVERFLOW;
                for dref in &mut cell.dists {
                    let mode = dref.mode & SIFT_PDIST_MODE_MASK;
                    if (dref.mode & SIFT_PDIST_SAT_TOUCHED) != 0 {
                        return Ok(None);
                    }
                    if mode == crate::wire::SIFT_PDIST_INLINE_I64 || mode == crate::wire::SIFT_PDIST_INLINE_U32 {
                        dref.mode = mode;
                    } else if mode == SIFT_PDIST_EMPTY || mode == SIFT_PDIST_OVERFLOW || dref.len == 0 {
                        dref.off = out_dist.len() as u32;
                        dref.len = 0;
                        dref.mode = mode;
                        if mode == SIFT_PDIST_OVERFLOW {
                            cell.hdr.flags |= SIFT_PGRP_DIST_OVERFLOW;
                        }
                    } else {
                        let dbytes: Vec<u8> = if (dref.mode & SIFT_PDIST_PATCHED) != 0 {
                            let s = dref.off as usize;
                            let Some(e) = s.checked_add(usize::from(dref.len)) else {
                                return Ok(None);
                            };
                            let Some(sl) = local_dist.get(s..e) else {
                                return Ok(None);
                            };
                            sl.to_vec()
                        } else {
                            reader.read_dist_span(u64::from(dref.off), u64::from(dref.len))?
                        };
                        let off = out_dist.len() as u32;
                        out_dist.extend_from_slice(&dbytes);
                        dref.off = off;
                        dref.mode = mode;
                    }
                }
                live_cells.push(cell);
            }
            cube_max = cube_max.max(live_cells.len() as u32);
            cube_grans.push(live_cells);
        }
        cd.max_groups_per_gran = cube_max;
        all_granules.push(cube_grans);
    }

    let sketches = vec![Vec::new(); ncubes];
    assemble_section(
        &cubes,
        &sketches,
        &all_granules,
        hdr_flags,
        &out_dist,
        SoaPackOptions { allow_soa: true, allow_v9_seek: allow_seek, allow_rollup_elide: true },
    )
    .map(Some)
}

/// One part's serialized `SEC_PREAGG` bytes plus per-cube dictionary tables.
#[derive(Debug)]
pub struct ContribPatchPart<'a> {
    pub sec_bytes: &'a [u8],
    pub dicts: Vec<Option<Vec<&'a [u8]>>>,
}

fn remap_contrib_key(
    cd: &PreaggCubeDesc,
    pdicts: &[Option<Vec<&[u8]>>],
    sdicts: &[Option<Vec<&[u8]>>],
    hdr: &PreaggGroupHdr,
) -> Option<PreaggGroupHdr> {
    let mut out = *hdr;
    let ndims = usize::from(cd.ndims);
    for d in 0..SIFT_PREAGG_MAX_DIMS {
        if d >= ndims || (out.dim_null_mask & (1u16 << d)) != 0 {
            out.keys[d] = 0;
        } else if cd.dim_kind_at(d).is_some_and(DimKind::is_dict) {
            let leaf = usize::from(cd.dim_leaf[d]);
            let p_tbl = pdicts.get(leaf)?.as_ref()?;
            let s_tbl = sdicts.get(leaf)?.as_ref()?;
            let code = usize::try_from(out.keys[d]).ok()?;
            let needle = *s_tbl.get(code)?;
            let mapped = dict_bsearch_bytes(p_tbl, needle)?;
            out.keys[d] = i64::from(mapped);
        }
    }
    Some(out)
}

/// Exact signed patching `(prior + added - retired)` of single-granule contrib
/// `PAG2` sections (`sift_preagg_contrib_patch_parts` in `contrib_patch.c`).
pub fn patch_contrib_sections(
    prior: &ContribPatchPart<'_>,
    added: &[ContribPatchPart<'_>],
    retired: &[ContribPatchPart<'_>],
    allow_seek: bool,
) -> Result<Option<Vec<u8>>, SiftError> {
    if added.is_empty() && retired.is_empty() {
        return Ok(None);
    }
    let ncols = prior.dicts.len();
    let mut pr = PreaggPartReader::open(BytesPartSource::new(prior.sec_bytes.to_vec()), ncols, 0)?;
    let hdr_flags = pr.hdr().flags;
    let ncubes = usize::from(pr.hdr().ncubes);
    if ncubes == 0 || ncubes > SIFT_PREAGG_MAX_CUBES || pr.hdr().ngranules != 1 {
        return Ok(None);
    }
    let mut cubes = pr.cubes().to_vec();
    for cd in &cubes {
        if cd.ndistinct != 0 || cd.nsketches != 0 {
            return Ok(None);
        }
        for m in 0..usize::from(cd.nmeasures) {
            if !cd.meas_kind_at(m).is_some_and(|mk| matches!(mk, MeasKind::Int64 | MeasKind::Num64)) {
                return Ok(None);
            }
        }
    }

    let mut added_readers = Vec::with_capacity(added.len());
    for a in added {
        let r = PreaggPartReader::open(BytesPartSource::new(a.sec_bytes.to_vec()), a.dicts.len(), 0)?;
        if usize::from(r.hdr().ncubes) != ncubes || r.hdr().ngranules != 1 {
            return Ok(None);
        }
        added_readers.push((r, &a.dicts));
    }
    let mut retired_readers = Vec::with_capacity(retired.len());
    for t in retired {
        let r = PreaggPartReader::open(BytesPartSource::new(t.sec_bytes.to_vec()), t.dicts.len(), 0)?;
        if usize::from(r.hdr().ncubes) != ncubes || r.hdr().ngranules != 1 {
            return Ok(None);
        }
        retired_readers.push((r, &t.dicts));
    }

    let mut all_granules = Vec::with_capacity(ncubes);
    for (k, cd) in cubes.iter_mut().enumerate() {
        let base_gran = pr.read_granule(k, 0)?;
        let Some(base_slice) = base_gran.cells.as_cells() else {
            return Ok(None);
        };
        if base_slice.is_empty() {
            return Ok(None);
        }
        let mut cells: Vec<PreaggCell> = base_slice.to_vec();
        let ndims = usize::from(cd.ndims);
        let mut idx_map: HashMap<(u16, [i64; SIFT_PREAGG_MAX_DIMS]), usize> = HashMap::with_capacity(cells.len());
        for (i, c) in cells.iter().enumerate() {
            let mut ks = [0i64; SIFT_PREAGG_MAX_DIMS];
            ks[..ndims].copy_from_slice(&c.hdr.keys[..ndims]);
            idx_map.insert((c.hdr.dim_null_mask, ks), i);
        }

        for (ar, adicts) in &mut added_readers {
            let g = ar.read_granule(k, 0)?;
            let Some(scells) = g.cells.as_cells() else {
                return Ok(None);
            };
            if scells.is_empty() {
                return Ok(None);
            }
            for sc in scells {
                let Some(key) = remap_contrib_key(cd, &prior.dicts, adicts, &sc.hdr) else {
                    return Ok(None);
                };
                let map_k = (key.dim_null_mask, key.keys);
                if let Some(&pos) = idx_map.get(&map_k) {
                    if cells[pos].hdr.row_count == 0 {
                        let mut nc = sc.clone();
                        nc.hdr.dim_null_mask = key.dim_null_mask;
                        nc.hdr.keys = key.keys;
                        cells[pos] = nc;
                    } else if !merge_cell(cd, &mut cells[pos], sc) {
                        return Ok(None);
                    }
                } else {
                    let mut nc = sc.clone();
                    nc.hdr.dim_null_mask = key.dim_null_mask;
                    nc.hdr.keys = key.keys;
                    let pos = cells.len();
                    cells.push(nc);
                    idx_map.insert(map_k, pos);
                }
            }
        }
        for (rr, rdicts) in &mut retired_readers {
            let g = rr.read_granule(k, 0)?;
            let Some(scells) = g.cells.as_cells() else {
                return Ok(None);
            };
            if scells.is_empty() {
                return Ok(None);
            }
            for sc in scells {
                let Some(key) = remap_contrib_key(cd, &prior.dicts, rdicts, &sc.hdr) else {
                    return Ok(None);
                };
                let map_k = (key.dim_null_mask, key.keys);
                let Some(&pos) = idx_map.get(&map_k) else {
                    return Ok(None);
                };
                if !subtract_cell(cd, &mut cells[pos], sc) {
                    return Ok(None);
                }
            }
        }

        cells.retain(|c| c.hdr.row_count > 0);
        if cells.len() > 1 {
            sift_host::sort::sort_by(&mut cells[..], &mut |a, b| {
                key_cmp(a.hdr.dim_null_mask, &a.hdr.keys, b.hdr.dim_null_mask, &b.hdr.keys, ndims)
            });
        }
        cd.max_groups_per_gran = cells.len() as u32;
        all_granules.push(vec![cells]);
    }

    let sketches = vec![Vec::new(); ncubes];
    assemble_section(
        &cubes,
        &sketches,
        &all_granules,
        hdr_flags,
        &[],
        SoaPackOptions { allow_soa: true, allow_v9_seek: allow_seek, allow_rollup_elide: true },
    )
    .map(Some)
}

/// Validates and returns the per-cube wire size of a `SiftPreaggCostSynopsis` tail
/// (`synopsis_cube_wire_size` in `cost_synopsis.c`).
pub const fn synopsis_cube_wire_size(
    version: u16,
    ncubes: u16,
    tail_len: usize,
    hdr_len: usize,
    base_cell_sz: usize,
    v2_sz: usize,
    v3_sz: usize,
) -> usize {
    if tail_len < hdr_len {
        return 0;
    }
    let nc = ncubes as usize;
    if nc == 0 {
        return if tail_len == hdr_len && (version == 1 || version == 2 || version == 3) { v3_sz } else { 0 };
    }
    if version == 1 {
        if tail_len == hdr_len + nc * base_cell_sz { base_cell_sz } else { 0 }
    } else if version == 2 {
        if tail_len == hdr_len + nc * v2_sz {
            v2_sz
        } else if tail_len == hdr_len + nc * v3_sz {
            v3_sz
        } else {
            0
        }
    } else if version == 3 && tail_len == hdr_len + nc * v3_sz {
        v3_sz
    } else {
        0
    }
}
