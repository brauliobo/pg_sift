//! PAG2 v5..v7 compact variable-width cell codec (`src/col/f2/preagg/v2_compact.h`)
//! and `per_fact` rollup elision (`src/col/f2/preagg/rollup_elide.c`).

use core::cmp::Ordering;

use sift_host::SiftError;

use crate::wire::{
    DimKind, MeasKind, PreaggBins, PreaggCell, PreaggCubeDesc, PreaggElemEnum, PreaggGroupHdr,
    PreaggMeasure, PreaggSketchRef, SIFT_PAG_ENUM_SLOTS, SIFT_PAG_NBINS, SIFT_PCUBE_ELEM_ENUM,
    SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_KIND, SIFT_PCUBE_PER_FACT, SIFT_PDIST_EMPTY,
    SIFT_PDIST_I64_COUNTED, SIFT_PDIST_I64_DELTA_C, SIFT_PDIST_I64_LIST, SIFT_PDIST_INLINE_I64,
    SIFT_PDIST_INLINE_U32, SIFT_PDIST_MODE_MASK, SIFT_PDIST_OVERFLOW, SIFT_PGRP_DIST_OVERFLOW,
    SIFT_PM_HAS_NAN, SIFT_PM_HAS_NINF, SIFT_PM_HAS_NONNAN, SIFT_PM_HAS_PINF, SIFT_PM_IS_FLOAT,
    SIFT_PM_IS_NUM64, SIFT_PREAGG_MAX_DIMS, Span, corrupt, key_cmp, put_varint, unzigzag, zigzag,
};

pub(crate) const SIFT_WCELL_SENTINEL: u8 = 1 << 0;
pub(crate) const SIFT_WCELL_HAS_NULL: u8 = 1 << 1;
pub(crate) const SIFT_WCELL_DIST_OVER: u8 = 1 << 2;
pub(crate) const SIFT_WCELL_HAS_MEAS: u8 = 1 << 3;
pub(crate) const SIFT_WCELL_HAS_BINS: u8 = 1 << 4;
pub(crate) const SIFT_WCELL_HAS_FACT: u8 = 1 << 5;
pub(crate) const SIFT_WCELL_HAS_SKETCH: u8 = 1 << 6;
pub(crate) const SIFT_WCELL_HAS_DIST: u8 = 1 << 7;

pub(crate) const SIFT_WFACT_HAS_MEAS: u8 = 1 << 0;
pub(crate) const SIFT_WFACT_HAS_BINS: u8 = 1 << 1;
pub(crate) const SIFT_WFACT_HAS_ENUM: u8 = 1 << 2;

const ROLLUP_SAME_CELLS: u8 =
    SIFT_PCUBE_KIND | SIFT_PCUBE_PER_FACT | SIFT_PCUBE_ELEM_ENUM | SIFT_PCUBE_ELEM_ENUM_NN;

pub(crate) fn pack_bins(b: &PreaggBins, out: &mut Vec<u8>) {
    let mut mask = 0u8;
    for (i, &cnt) in b.n.iter().enumerate() {
        if cnt != 0 {
            mask |= 1u8 << i;
        }
    }
    out.push(mask);
    for (i, &cnt) in b.n.iter().enumerate() {
        if (mask & (1u8 << i)) != 0 {
            put_varint(out, u64::from(cnt));
        }
    }
}

pub(crate) fn unpack_bins(sp: &mut Span<'_>) -> Option<PreaggBins> {
    let mask = sp.read_u8()?;
    if (mask >> SIFT_PAG_NBINS) != 0 {
        return None;
    }
    let mut b = PreaggBins::default();
    for i in 0..SIFT_PAG_NBINS {
        if (mask & (1u8 << i)) != 0 {
            b.n[i] = sp.read_varint32()?;
        }
    }
    Some(b)
}

pub(crate) fn pack_measure(pm: &PreaggMeasure, is_float: bool, out: &mut Vec<u8>) {
    put_varint(out, pm.count_nonnull);
    put_varint(out, u64::from(pm.flags));
    if is_float || (pm.flags & SIFT_PM_IS_FLOAT) != 0 {
        put_varint(out, u64::from(pm.scale_or_special));
        let has_float_data = pm.count_nonnull > 0
            || (pm.flags
                & (SIFT_PM_HAS_NAN | SIFT_PM_HAS_PINF | SIFT_PM_HAS_NINF | SIFT_PM_HAS_NONNAN))
                != 0;
        if has_float_data {
            for &w in &pm.words {
                out.extend_from_slice(&w.to_le_bytes());
            }
        }
        return;
    }
    if (pm.flags & SIFT_PM_IS_NUM64) != 0 {
        put_varint(out, u64::from(pm.scale_or_special));
    }
    if pm.count_nonnull > 0 {
        let sum_lo = pm.sum_lo_i();
        let sum_hi = pm.sum_hi_i();
        let min_i = pm.min_i();
        let max_i = pm.max_i();
        let wide = sum_hi != if sum_lo < 0 { -1 } else { 0 };
        put_varint(out, zigzag(min_i));
        put_varint(out, (max_i as u64).wrapping_sub(min_i as u64));
        out.push(u8::from(wide));
        put_varint(out, zigzag(sum_lo));
        if wide {
            put_varint(out, zigzag(sum_hi));
        }
    }
}

pub(crate) fn unpack_measure(sp: &mut Span<'_>, is_float: bool) -> Option<PreaggMeasure> {
    let mut pm = PreaggMeasure {
        count_nonnull: sp.read_varint()?,
        flags: sp.read_varint32()?,
        scale_or_special: 0,
        words: [0; 4],
    };
    if is_float || (pm.flags & SIFT_PM_IS_FLOAT) != 0 {
        pm.scale_or_special = sp.read_varint32()?;
        let has_float_data = pm.count_nonnull > 0
            || (pm.flags
                & (SIFT_PM_HAS_NAN | SIFT_PM_HAS_PINF | SIFT_PM_HAS_NINF | SIFT_PM_HAS_NONNAN))
                != 0;
        if has_float_data {
            for slot in &mut pm.words {
                *slot = sp.read_u64_le()?;
            }
        }
        return Some(pm);
    }
    if (pm.flags & SIFT_PM_IS_NUM64) != 0 {
        pm.scale_or_special = sp.read_varint32()?;
    }
    if pm.count_nonnull > 0 {
        let min_i = unzigzag(sp.read_varint()?);
        let delta = sp.read_varint()?;
        let max_i = (min_i as u64).wrapping_add(delta) as i64;
        let wide = sp.read_u8()?;
        if wide > 1 {
            return None;
        }
        let sum_lo = unzigzag(sp.read_varint()?);
        let sum_hi = if wide == 1 {
            unzigzag(sp.read_varint()?)
        } else if sum_lo < 0 {
            -1
        } else {
            0
        };
        pm.set_int_parts(sum_lo, sum_hi, min_i, max_i);
    }
    Some(pm)
}

fn fact_flags(cd: &PreaggCubeDesc, cell: &PreaggCell) -> (u8, u32, u8) {
    let mut fm_mask = 0u32;
    let mut fflags = 0u8;
    let mut emask = 0u8;
    for m in 0..usize::from(cd.nmeasures) {
        if let Some(fm) = cell.fact_measures.get(m)
            && !fm.is_default(MeasKind::F8)
        {
            fm_mask |= 1u32 << m;
        }
    }
    if fm_mask != 0 {
        fflags |= SIFT_WFACT_HAS_MEAS;
    }
    if cd.bin_meas != 0 && cell.fact_bins.is_some_and(|b| b.is_nonzero()) {
        fflags |= SIFT_WFACT_HAS_BINS;
    }
    if (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0 {
        let ee = cell.fact_enum.unwrap_or_default();
        let nn = if (cd.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0 {
            cell.fact_enum_nn
        } else {
            None
        };
        for s in 0..SIFT_PAG_ENUM_SLOTS {
            if ee.hash[s] != 0 || ee.cnt[s] != 0 || nn.is_some_and(|a| a[s] != 0) {
                emask |= 1u8 << s;
            }
        }
        if emask != 0 {
            fflags |= SIFT_WFACT_HAS_ENUM;
        }
    }
    (fflags, fm_mask, emask)
}

pub(crate) fn pack_fact_body(
    cd: &PreaggCubeDesc,
    cell: &PreaggCell,
    fflags: u8,
    fm_mask: u32,
    emask: u8,
    out: &mut Vec<u8>,
) {
    put_varint(out, cell.fact_count);
    out.push(fflags);
    if (fflags & SIFT_WFACT_HAS_MEAS) != 0 {
        put_varint(out, u64::from(fm_mask));
        for m in 0..usize::from(cd.nmeasures) {
            if (fm_mask & (1u32 << m)) != 0 {
                pack_measure(&cell.fact_measures[m], true, out);
            }
        }
    }
    if (fflags & SIFT_WFACT_HAS_BINS) != 0 {
        pack_bins(&cell.fact_bins.unwrap_or_default(), out);
    }
    if (fflags & SIFT_WFACT_HAS_ENUM) != 0 {
        let ee = cell.fact_enum.unwrap_or_default();
        let nn = if (cd.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0 {
            Some(cell.fact_enum_nn.unwrap_or([0; SIFT_PAG_ENUM_SLOTS]))
        } else {
            None
        };
        out.push(emask);
        for s in 0..SIFT_PAG_ENUM_SLOTS {
            if (emask & (1u8 << s)) != 0 {
                out.extend_from_slice(&ee.hash[s].to_le_bytes());
                put_varint(out, u64::from(ee.cnt[s]));
                if let Some(nn_arr) = nn {
                    put_varint(out, u64::from(nn_arr[s]));
                }
            }
        }
    }
}

pub(crate) fn unpack_fact_body(
    sp: &mut Span<'_>,
    cd: &PreaggCubeDesc,
    cell: &mut PreaggCell,
) -> Option<()> {
    cell.fact_count = sp.read_varint()?;
    let fflags = sp.read_u8()?;
    if (fflags & !7u8) != 0 {
        return None;
    }
    unpack_measures_and_bins_compact(
        sp,
        cd,
        (fflags & SIFT_WFACT_HAS_MEAS) != 0,
        (fflags & SIFT_WFACT_HAS_BINS) != 0,
        true,
        &mut cell.fact_measures,
        &mut cell.fact_bins,
    )?;
    if (fflags & SIFT_WFACT_HAS_ENUM) != 0 {
        if (cd.flags & SIFT_PCUBE_ELEM_ENUM) == 0 {
            return None;
        }
        let emask = sp.read_u8()?;
        if (emask >> SIFT_PAG_ENUM_SLOTS) != 0 {
            return None;
        }
        let mut ee = PreaggElemEnum::default();
        let has_nn = (cd.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0;
        let mut nn = [0u32; SIFT_PAG_ENUM_SLOTS];
        for (s, nn_slot) in nn.iter_mut().enumerate().take(SIFT_PAG_ENUM_SLOTS) {
            if (emask & (1u8 << s)) != 0 {
                ee.hash[s] = sp.read_u64_le()?;
                ee.cnt[s] = sp.read_varint32()?;
                if has_nn {
                    *nn_slot = sp.read_varint32()?;
                }
            }
        }
        cell.fact_enum = Some(ee);
        if has_nn {
            cell.fact_enum_nn = Some(nn);
        }
    }
    Some(())
}

pub(crate) fn unpack_sketch_body(
    sp: &mut Span<'_>,
    cd: &PreaggCubeDesc,
    cell: &mut PreaggCell,
) -> Option<()> {
    let smask = sp.read_varint32()?;
    if (smask >> cd.nsketches) != 0 {
        return None;
    }
    for s in 0..usize::from(cd.nsketches) {
        if (smask & (1u32 << s)) != 0 {
            cell.sketches[s] = PreaggSketchRef {
                off: sp.read_varint32()?,
                len: sp.read_varint32()?,
            };
        }
    }
    Some(())
}

/// Packs one cell in PAG2 v5..v7 compact format (`sift_preagg_cell_pack`).
pub(crate) fn pack_cell(cd: &PreaggCubeDesc, cell: &PreaggCell, out: &mut Vec<u8>) {
    let nd = cd.cell_ndist();
    let mut cflags = 0u8;
    let mut meas_mask = 0u32;
    let has_bins = cd.bin_meas != 0 && cell.bins.is_some_and(|b| b.is_nonzero());
    let mut fflags = 0u8;
    let mut fm_mask = 0u32;
    let mut emask = 0u8;
    let mut smask = 0u32;
    let mut dmask = 0u64;

    if cell.hdr.dim_null_mask != 0 {
        cflags |= SIFT_WCELL_HAS_NULL;
    }
    if (cell.hdr.flags & SIFT_PGRP_DIST_OVERFLOW) != 0 {
        cflags |= SIFT_WCELL_DIST_OVER;
    }
    for m in 0..usize::from(cd.nmeasures) {
        let mk = cd.meas_kind_at(m).unwrap_or(MeasKind::Int64);
        if !cell.measures[m].is_default(mk) {
            meas_mask |= 1u32 << m;
        }
    }
    if meas_mask != 0 {
        cflags |= SIFT_WCELL_HAS_MEAS;
    }
    if has_bins {
        cflags |= SIFT_WCELL_HAS_BINS;
    }
    if (cd.flags & SIFT_PCUBE_PER_FACT) != 0 {
        let (ff, fm, em) = fact_flags(cd, cell);
        fflags = ff;
        fm_mask = fm;
        emask = em;
        if cell.fact_count != 0 || fflags != 0 {
            cflags |= SIFT_WCELL_HAS_FACT;
        }
    }
    for s in 0..usize::from(cd.nsketches) {
        if cell.sketches[s].len != 0 {
            smask |= 1u32 << s;
        }
    }
    if smask != 0 {
        cflags |= SIFT_WCELL_HAS_SKETCH;
    }
    for d in 0..nd {
        if cell.dists[d].base_mode() != SIFT_PDIST_EMPTY {
            dmask |= 1u64 << d;
        }
    }
    if dmask != 0 {
        cflags |= SIFT_WCELL_HAS_DIST;
    }
    if (cflags
        & (SIFT_WCELL_HAS_MEAS
            | SIFT_WCELL_HAS_BINS
            | SIFT_WCELL_HAS_FACT
            | SIFT_WCELL_HAS_SKETCH
            | SIFT_WCELL_HAS_DIST))
        == 0
    {
        cflags |= SIFT_WCELL_SENTINEL;
    }

    out.push(cflags);
    put_varint(out, cell.hdr.row_count);
    if (cflags & SIFT_WCELL_HAS_NULL) != 0 {
        put_varint(out, u64::from(cell.hdr.dim_null_mask));
    }
    for d in 0..usize::from(cd.ndims) {
        if (cell.hdr.dim_null_mask & (1u16 << d)) != 0 {
            continue;
        }
        let uns = cd.dim_kind_at(d).is_some_and(DimKind::is_unsigned);
        if uns {
            put_varint(out, cell.hdr.keys[d] as u64);
        } else {
            put_varint(out, zigzag(cell.hdr.keys[d]));
        }
    }
    if (cflags & SIFT_WCELL_SENTINEL) != 0 {
        return;
    }
    if (cflags & SIFT_WCELL_HAS_MEAS) != 0 {
        put_varint(out, u64::from(meas_mask));
        for m in 0..usize::from(cd.nmeasures) {
            if (meas_mask & (1u32 << m)) != 0 {
                let is_float = cd.meas_kind_at(m).is_some_and(MeasKind::is_float);
                pack_measure(&cell.measures[m], is_float, out);
            }
        }
    }
    if (cflags & SIFT_WCELL_HAS_BINS) != 0 {
        pack_bins(&cell.bins.unwrap_or_default(), out);
    }
    if (cflags & SIFT_WCELL_HAS_FACT) != 0 {
        pack_fact_body(cd, cell, fflags, fm_mask, emask, out);
    }
    if (cflags & SIFT_WCELL_HAS_SKETCH) != 0 {
        put_varint(out, u64::from(smask));
        for s in 0..usize::from(cd.nsketches) {
            if (smask & (1u32 << s)) != 0 {
                put_varint(out, u64::from(cell.sketches[s].off));
                put_varint(out, u64::from(cell.sketches[s].len));
            }
        }
    }
    if (cflags & SIFT_WCELL_HAS_DIST) != 0 {
        put_varint(out, dmask);
        for d in 0..nd {
            if (dmask & (1u64 << d)) == 0 {
                continue;
            }
            let dr = cell.dists[d];
            let mode = dr.base_mode();
            if mode == SIFT_PDIST_INLINE_I64 {
                out.push(mode | ((dr.count & 3) << 4));
                put_varint(out, zigzag(i64::from(dr.off as i32)));
            } else if mode == SIFT_PDIST_INLINE_U32 {
                out.push(mode);
                put_varint(out, u64::from(dr.off));
            } else if mode == SIFT_PDIST_OVERFLOW {
                out.push(mode);
            } else {
                out.push(mode);
                put_varint(out, u64::from(dr.off));
                put_varint(out, u64::from(dr.len));
                if matches!(
                    mode,
                    SIFT_PDIST_I64_LIST | SIFT_PDIST_I64_DELTA_C | SIFT_PDIST_I64_COUNTED
                ) {
                    out.push(dr.count);
                }
            }
        }
    }
}

/// Unpacks one compact cell (`sift_preagg_cell_unpack_compact`).
pub fn unpack_cell(cd: &PreaggCubeDesc, sp: &mut Span<'_>) -> Option<PreaggCell> {
    let nd = cd.cell_ndist();
    let mut cell = PreaggCell::empty_for_cube(cd);
    let cflags = sp.read_u8()?;
    cell.hdr.row_count = sp.read_varint()?;
    if (cflags & SIFT_WCELL_DIST_OVER) != 0 {
        cell.hdr.flags |= SIFT_PGRP_DIST_OVERFLOW;
    }
    if (cflags & SIFT_WCELL_HAS_NULL) != 0 {
        let v = sp.read_varint()?;
        if (v >> cd.ndims) != 0 {
            return None;
        }
        cell.hdr.dim_null_mask = v as u16;
    }
    for d in 0..usize::from(cd.ndims) {
        if (cell.hdr.dim_null_mask & (1u16 << d)) != 0 {
            continue;
        }
        let v = sp.read_varint()?;
        let uns = cd.dim_kind_at(d).is_some_and(DimKind::is_unsigned);
        cell.hdr.keys[d] = if uns { v as i64 } else { unzigzag(v) };
    }
    if (cflags & SIFT_WCELL_SENTINEL) != 0 {
        let payload_bits = SIFT_WCELL_HAS_MEAS
            | SIFT_WCELL_HAS_BINS
            | SIFT_WCELL_HAS_FACT
            | SIFT_WCELL_HAS_SKETCH
            | SIFT_WCELL_HAS_DIST;
        return ((cflags & payload_bits) == 0).then_some(cell);
    }
    unpack_measures_and_bins_compact(
        sp,
        cd,
        (cflags & SIFT_WCELL_HAS_MEAS) != 0,
        (cflags & SIFT_WCELL_HAS_BINS) != 0,
        false,
        &mut cell.measures,
        &mut cell.bins,
    )?;
    if (cflags & SIFT_WCELL_HAS_FACT) != 0 {
        if (cd.flags & SIFT_PCUBE_PER_FACT) == 0 {
            return None;
        }
        unpack_fact_body(sp, cd, &mut cell)?;
    }
    if (cflags & SIFT_WCELL_HAS_SKETCH) != 0 {
        unpack_sketch_body(sp, cd, &mut cell)?;
    }
    if (cflags & SIFT_WCELL_HAS_DIST) != 0 {
        let dmask = sp.read_varint()?;
        if nd < 64 && (dmask >> nd) != 0 {
            return None;
        }
        for d in 0..nd {
            if (dmask & (1u64 << d)) == 0 {
                continue;
            }
            let tag = sp.read_u8()?;
            let mode = tag & SIFT_PDIST_MODE_MASK;
            let dr = &mut cell.dists[d];
            dr.mode = mode;
            if mode == SIFT_PDIST_INLINE_I64 {
                dr.count = (tag >> 4) & 3;
                if dr.count == 0 {
                    return None;
                }
                let iv = unzigzag(sp.read_varint()?);
                let i32_v = i32::try_from(iv).ok()?;
                dr.off = i32_v as u32;
                dr.len = 0;
            } else if mode == SIFT_PDIST_INLINE_U32 {
                dr.off = sp.read_varint32()?;
                dr.len = 0;
                dr.count = 1;
            } else if mode == SIFT_PDIST_OVERFLOW {
                dr.off = 0;
                dr.len = 0;
                dr.count = 0;
            } else {
                dr.off = sp.read_varint32()?;
                let len32 = sp.read_varint32()?;
                dr.len = u16::try_from(len32).ok()?;
                if matches!(
                    mode,
                    SIFT_PDIST_I64_LIST | SIFT_PDIST_I64_DELTA_C | SIFT_PDIST_I64_COUNTED
                ) {
                    dr.count = sp.read_u8()?;
                }
            }
        }
    }
    Some(cell)
}

/// Packs all cells of one granule in compact format (`sift_preagg_gran_pack`).
pub fn pack_granule(cd: &PreaggCubeDesc, cells: &[PreaggCell], out: &mut Vec<u8>) {
    if cells.is_empty() {
        return;
    }
    put_varint(out, cells.len() as u64);
    for c in cells {
        pack_cell(cd, c, out);
    }
}

/// Unpacks all cells of one compact granule (`sift_preagg_gran_unpack`).
pub fn unpack_granule(cd: &PreaggCubeDesc, wire: &[u8]) -> Result<Vec<PreaggCell>, SiftError> {
    if wire.is_empty() {
        return Ok(Vec::new());
    }
    let mut sp = Span::new(wire);
    let ncells = sp
        .read_varint32()
        .ok_or_else(|| corrupt("truncated compact granule count"))?;
    if ncells == 0 || (ncells as usize) > wire.len() {
        return Err(corrupt("invalid compact granule cell count"));
    }
    let mut out = Vec::with_capacity(ncells as usize);
    for _ in 0..ncells {
        let c = unpack_cell(cd, &mut sp).ok_or_else(|| corrupt("malformed compact cell record"))?;
        out.push(c);
    }
    if !sp.is_empty() {
        return Err(corrupt("trailing bytes in compact granule"));
    }
    Ok(out)
}

fn unpack_measures_and_bins_compact(
    sp: &mut Span<'_>,
    cd: &PreaggCubeDesc,
    has_meas: bool,
    has_bins: bool,
    force_float: bool,
    measures: &mut [PreaggMeasure],
    bins: &mut Option<PreaggBins>,
) -> Option<()> {
    if has_meas {
        let mmask = sp.read_varint32()?;
        if (mmask >> cd.nmeasures) != 0 {
            return None;
        }
        for (m, slot) in measures
            .iter_mut()
            .enumerate()
            .take(usize::from(cd.nmeasures))
        {
            if (mmask & (1u32 << m)) != 0 {
                let is_float = force_float || cd.meas_kind_at(m).is_some_and(MeasKind::is_float);
                *slot = unpack_measure(sp, is_float)?;
            }
        }
    }
    if has_bins {
        if cd.bin_meas == 0 {
            return None;
        }
        *bins = Some(unpack_bins(sp)?);
    }
    Some(())
}

#[inline]
fn projected_mask(hdr: &PreaggGroupHdr, ndims: usize) -> u16 {
    let mask = if ndims >= 16 {
        u16::MAX
    } else {
        (1u16 << ndims) - 1
    };
    hdr.dim_null_mask & mask
}

#[inline]
fn project_cell(child: &PreaggCell, ndims: usize) -> PreaggCell {
    let mut c = child.clone();
    c.hdr.dim_null_mask = projected_mask(&child.hdr, ndims);
    for d in ndims..SIFT_PREAGG_MAX_DIMS {
        c.hdr.keys[d] = 0;
    }
    c
}

/// True when `cd` is a per-fact prefix rollup of `full` eligible for cell elision
/// (`sift_preagg_rollup_elidable`).
pub fn rollup_elidable(full: &PreaggCubeDesc, cd: &PreaggCubeDesc) -> bool {
    let nd = usize::from(cd.ndims);
    (full.flags & SIFT_PCUBE_PER_FACT) != 0
        && ((full.flags ^ cd.flags) & ROLLUP_SAME_CELLS) == 0
        && cd.ndims < full.ndims
        && cd.dim_leaf[..nd] == full.dim_leaf[..nd]
        && cd.dim_kind[..nd] == full.dim_kind[..nd]
        && cd.nmeasures == full.nmeasures
        && cd.ndistinct == full.ndistinct
        && cd.nsketches == full.nsketches
        && cd.meas_kind == full.meas_kind
        && cd.meas_leaf == full.meas_leaf
        && cd.dist_leaf == full.dist_leaf
        && cd.bin_meas == full.bin_meas
        && cd.bin_cut[0].to_bits() == full.bin_cut[0].to_bits()
        && cd.bin_cut[1].to_bits() == full.bin_cut[1].to_bits()
        && ((cd.flags & SIFT_PCUBE_ELEM_ENUM) == 0 || cd.enum_leaf == full.enum_leaf)
        && cd.cell_size() == full.cell_size()
}

fn children_by_group(full: &[PreaggCell], ndims: usize) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..full.len()).collect();
    sift_host::sort::sort_by(&mut idx[..], &mut |&a, &b| {
        key_cmp(
            projected_mask(&full[a].hdr, ndims),
            &full[a].hdr.keys,
            projected_mask(&full[b].hdr, ndims),
            &full[b].hdr.keys,
            ndims,
        )
    });
    idx
}

fn group_end(full: &[PreaggCell], ndims: usize, idx: &[usize], at: usize) -> usize {
    let first = &full[idx[at]].hdr;
    let fmask = projected_mask(first, ndims);
    let mut end = at + 1;
    while end < idx.len()
        && key_cmp(
            projected_mask(&full[idx[end]].hdr, ndims),
            &full[idx[end]].hdr.keys,
            fmask,
            &first.keys,
            ndims,
        ) == Ordering::Equal
    {
        end += 1;
    }
    end
}

fn same_cell_payload(a: &PreaggCell, b: &PreaggCell, dist: &[u8]) -> bool {
    if a.hdr != b.hdr
        || a.measures != b.measures
        || a.bins != b.bins
        || a.fact_count != b.fact_count
        || a.fact_measures != b.fact_measures
        || a.fact_bins != b.fact_bins
        || a.fact_enum != b.fact_enum
        || a.fact_enum_nn != b.fact_enum_nn
        || a.sketches.len() != b.sketches.len()
        || a.dists.len() != b.dists.len()
    {
        return false;
    }
    for (sa, sb) in a.sketches.iter().zip(&b.sketches) {
        if sa.len != sb.len {
            return false;
        }
        if sa.len == 0 {
            if sa.off != sb.off {
                return false;
            }
        } else {
            let ea = (sa.off as usize).checked_add(sa.len as usize);
            let eb = (sb.off as usize).checked_add(sb.len as usize);
            match (ea, eb) {
                (Some(ea), Some(eb)) if ea <= dist.len() && eb <= dist.len() => {
                    if dist[sa.off as usize..ea] != dist[sb.off as usize..eb] {
                        return false;
                    }
                }
                _ => return false,
            }
        }
    }
    for (da, db) in a.dists.iter().zip(&b.dists) {
        if da.len != db.len || da.mode != db.mode || da.count != db.count {
            return false;
        }
        if da.len == 0 {
            if da.off != db.off {
                return false;
            }
        } else {
            let ea = (da.off as usize).checked_add(usize::from(da.len));
            let eb = (db.off as usize).checked_add(usize::from(db.len));
            match (ea, eb) {
                (Some(ea), Some(eb)) if ea <= dist.len() && eb <= dist.len() => {
                    if dist[da.off as usize..ea] != dist[db.off as usize..eb] {
                        return false;
                    }
                }
                _ => return false,
            }
        }
    }
    true
}

/// Elides single-child rollup cells across granules (`sift_preagg_rollup_elide`).
/// Returns `Some(elided_granules)` only if `2 * saved >= extra`.
pub(crate) fn rollup_elide(
    full_grans: &[Vec<PreaggCell>],
    cd: &PreaggCubeDesc,
    rollup_grans: &[Vec<PreaggCell>],
    dist: &[u8],
) -> Option<Vec<Vec<PreaggCell>>> {
    if full_grans.len() != rollup_grans.len() {
        return None;
    }
    let nd = usize::from(cd.ndims);
    let mut saved = 0u64;
    let mut extra = 0u64;
    let mut out_grans = Vec::with_capacity(rollup_grans.len());

    for (full, cells) in full_grans.iter().zip(rollup_grans.iter()) {
        if full.is_empty() || cells.is_empty() {
            out_grans.push(cells.clone());
            continue;
        }
        let idx = children_by_group(full, nd);
        let mut kept = Vec::new();
        let mut at = 0usize;
        let mut j = 0usize;
        while at < full.len() {
            let end = group_end(full, nd, &idx, at);
            if j >= cells.len()
                || key_cmp(
                    projected_mask(&full[idx[at]].hdr, nd),
                    &full[idx[at]].hdr.keys,
                    cells[j].hdr.dim_null_mask,
                    &cells[j].hdr.keys,
                    nd,
                ) != Ordering::Equal
            {
                return None;
            }
            let same = end - at == 1 && {
                let proj = project_cell(&full[idx[at]], nd);
                same_cell_payload(&proj, &cells[j], dist)
            };
            if !same {
                kept.push(cells[j].clone());
            }
            at = end;
            j += 1;
        }
        if j != cells.len() {
            return None;
        }
        if kept.is_empty() {
            kept.push(cells[0].clone());
        }
        saved += (cells.len() - kept.len()) as u64;
        extra += full.len() as u64;
        out_grans.push(kept);
    }

    if saved == 0 || 2 * saved < extra {
        return None;
    }
    Some(out_grans)
}

/// Reconstructs full rollup cells from cube-0 cells + stored elided cells (`sift_preagg_rollup_fill`).
pub(crate) fn rollup_fill(
    cd: &PreaggCubeDesc,
    full: &[PreaggCell],
    stored: &[PreaggCell],
) -> Result<Vec<PreaggCell>, SiftError> {
    let nd = usize::from(cd.ndims);
    let idx = children_by_group(full, nd);
    let mut out = Vec::with_capacity(full.len().max(stored.len()));
    let mut at = 0usize;
    let mut j = 0usize;
    while at < full.len() || j < stored.len() {
        let end = if at < full.len() {
            group_end(full, nd, &idx, at)
        } else {
            at
        };
        let cmp = if at >= full.len() {
            Ordering::Greater
        } else if j >= stored.len() {
            Ordering::Less
        } else {
            key_cmp(
                projected_mask(&full[idx[at]].hdr, nd),
                &full[idx[at]].hdr.keys,
                stored[j].hdr.dim_null_mask,
                &stored[j].hdr.keys,
                nd,
            )
        };
        match cmp {
            Ordering::Greater | Ordering::Equal => {
                out.push(stored[j].clone());
                j += 1;
            }
            Ordering::Less => {
                if end - at != 1 {
                    return Err(corrupt("elided rollup missing multi-child group"));
                }
                out.push(project_cell(&full[idx[at]], nd));
            }
        }
        if matches!(cmp, Ordering::Less | Ordering::Equal) {
            at = end;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{DimKind, PreaggGroupHdr, PreaggMeasure, SIFT_PREAGG_MAX_DIMS};

    fn make_cube(ndims: u8, nmeasures: u8) -> PreaggCubeDesc {
        let mut cd = PreaggCubeDesc::default();
        cd.ndims = ndims;
        cd.nmeasures = nmeasures;
        for d in 0..usize::from(ndims) {
            cd.dim_leaf[d] = d as u16;
            cd.dim_kind[d] = DimKind::Int64 as u8;
        }
        cd
    }

    fn make_cell(keys: &[i64], dim_null_mask: u16, row_count: u64, sum: i64) -> PreaggCell {
        let mut key_arr = [0i64; SIFT_PREAGG_MAX_DIMS];
        for (i, &k) in keys.iter().enumerate() {
            key_arr[i] = k;
        }
        let mut m = PreaggMeasure::default();
        m.count_nonnull = row_count;
        m.words[0] = sum as u64;
        PreaggCell {
            hdr: PreaggGroupHdr {
                row_count,
                dim_null_mask,
                flags: 0,
                pad: 0,
                pad2: 0,
                keys: key_arr,
            },
            measures: vec![m],
            ..PreaggCell::default()
        }
    }

    #[test]
    fn rollup_fill_with_empty_stored_projects_single_child_cells() {
        // Cube 0 has dims (d0, d1); rollup cube 1 has prefix dim (d0).
        // Under a spec bound matching only single-child groups (d0 in {10, 30}),
        // stored (cube 1) has 0 cells while full (cube 0) has 2 single-child cells.
        let rcd = make_cube(1, 1);
        let full = vec![
            make_cell(&[10, 100], 0b10, 5, 50),
            make_cell(&[30, 200], 0b00, 3, 90),
        ];
        let filled = rollup_fill(&rcd, &full, &[]).expect("rollup_fill must handle ns == 0");
        assert_eq!(filled.len(), 2);
        assert_eq!(filled[0].hdr.keys[0], 10);
        assert_eq!(filled[0].hdr.keys[1], 0);
        assert_eq!(filled[0].hdr.dim_null_mask, 0);
        assert_eq!(filled[0].hdr.row_count, 5);
        assert_eq!(filled[0].measures[0].words[0], 50);

        assert_eq!(filled[1].hdr.keys[0], 30);
        assert_eq!(filled[1].hdr.keys[1], 0);
        assert_eq!(filled[1].hdr.dim_null_mask, 0);
        assert_eq!(filled[1].hdr.row_count, 3);
        assert_eq!(filled[1].measures[0].words[0], 90);
    }

    #[test]
    fn rollup_fill_empty_both_and_multi_child_missing_from_stored() {
        let rcd = make_cube(1, 1);
        assert!(rollup_fill(&rcd, &[], &[]).unwrap().is_empty());

        // If full has a multi-child group (d0 = 10 with two d1 values) that is missing
        // from stored, rollup_fill must reject it as corrupt (proving gran_read_filled
        // must filter full cells against fill_spec when stored was block-pruned).
        let full_multi = vec![
            make_cell(&[10, 1], 0, 2, 20),
            make_cell(&[10, 2], 0, 3, 30),
        ];
        assert!(rollup_fill(&rcd, &full_multi, &[]).is_err());

        // When both full and stored are filtered by the same prefix bound (d0 >= 20),
        // multi-child group d0 = 20 is present in both and single-child d0 = 30 is projected.
        let full_filtered = vec![
            make_cell(&[20, 1], 0, 2, 20),
            make_cell(&[20, 2], 0, 4, 40),
            make_cell(&[30, 9], 0, 1, 15),
        ];
        let stored_filtered = vec![make_cell(&[20], 0, 6, 60)];
        let filled = rollup_fill(&rcd, &full_filtered, &stored_filtered).unwrap();
        assert_eq!(filled.len(), 2);
        assert_eq!(filled[0].hdr.keys[0], 20);
        assert_eq!(filled[0].hdr.row_count, 6);
        assert_eq!(filled[1].hdr.keys[0], 30);
        assert_eq!(filled[1].hdr.row_count, 1);
    }
}
