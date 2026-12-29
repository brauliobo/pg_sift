//! Compact cell / raw-fact / sketch AoS direct unpack helpers for `soa_read_aos`.

use sift_host::SiftError;

use crate::compact::{
    SIFT_WCELL_DIST_OVER, SIFT_WCELL_HAS_BINS, SIFT_WCELL_HAS_DIST, SIFT_WCELL_HAS_FACT,
    SIFT_WCELL_HAS_MEAS, SIFT_WCELL_HAS_NULL, SIFT_WCELL_HAS_SKETCH, SIFT_WCELL_SENTINEL,
    SIFT_WFACT_HAS_BINS, SIFT_WFACT_HAS_ENUM, SIFT_WFACT_HAS_MEAS, unpack_bins, unpack_measure,
};
use crate::soa::codec::SIFT_SOA_CODEC_BINS_ELIDE;
use crate::soa::codec::SIFT_SOA_CODEC_RAW;
use crate::soa::codec::decode_u64;
use crate::soa::codec::decode_u64_sparse;
use crate::soa::codec::get_bitmap_counted;
use crate::soa::prune::SoaBlockMeta;
use crate::soa::prune::filter_blocks;
use crate::soa::prune::parse_block_dir;
use crate::soa_read::aos::{
    AosCellLayout, put_u16_le, put_u32_le, put_u64_le, write_bins_at, write_dist_at,
    write_measure_at,
};
use crate::soa_read::{DecodedStreamEntry, PreaggReadSpec, SoaDecodeStats, resolve_stream_fast};
use crate::wire::{
    DimKind, MeasKind, PreaggCubeDesc, PreaggDistRef, PreaggMeasure, PreaggSketchRef,
    SIFT_PAG_ENUM_SLOTS, SIFT_PAG_NBINS, SIFT_PDIST_I64_COUNTED, SIFT_PDIST_I64_DELTA_C,
    SIFT_PDIST_I64_LIST, SIFT_PDIST_INLINE_I64, SIFT_PDIST_INLINE_U32, SIFT_PDIST_MODE_MASK,
    SIFT_PDIST_OVERFLOW, SIFT_PGRP_DIST_OVERFLOW, SIFT_PM_IS_FLOAT, Span, corrupt, unzigzag,
};

pub(crate) fn parse_bins_elide_codec(sp: &mut Span<'_>, codec: u8) -> Option<Option<usize>> {
    if codec == SIFT_SOA_CODEC_BINS_ELIDE {
        let tag = usize::from(sp.read_u8()?);
        (tag < SIFT_PAG_NBINS).then_some(Some(tag))
    } else if codec == SIFT_SOA_CODEC_RAW {
        Some(None)
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_u64_stream_or_zero(
    entries: &[DecodedStreamEntry],
    id_to_idx: &[u8; 256],
    payload: &[u8],
    sid: u8,
    n: usize,
    verified: &mut [bool],
    stats: &mut SoaDecodeStats,
    out: &mut [u64],
    zero_if_absent: bool,
    err_msg: &'static str,
) -> Result<(), SiftError> {
    match resolve_stream_fast(entries, id_to_idx, payload, sid, verified, stats)? {
        Some(se) => {
            if !decode_u64(se.codec, &payload[se.off..se.off + se.len], n, false, out) {
                return Err(corrupt(err_msg));
            }
        }
        None if zero_if_absent => out.fill(0),
        None => {}
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_u64_stream_sparse_or_zero(
    entries: &[DecodedStreamEntry],
    id_to_idx: &[u8; 256],
    payload: &[u8],
    sid: u8,
    n: usize,
    sel: &[u32],
    verified: &mut [bool],
    stats: &mut SoaDecodeStats,
    out: &mut [u64],
    zero_if_absent: bool,
    err_msg: &'static str,
) -> Result<(), SiftError> {
    match resolve_stream_fast(entries, id_to_idx, payload, sid, verified, stats)? {
        Some(se) => {
            if !decode_u64_sparse(
                se.codec,
                &payload[se.off..se.off + se.len],
                n,
                false,
                sel,
                out,
            ) {
                return Err(corrupt(err_msg));
            }
        }
        None if zero_if_absent => out.fill(0),
        None => {}
    }
    Ok(())
}

pub(crate) fn unpack_present_stream_records(
    data: &[u8],
    n: usize,
    bm: &mut Vec<u8>,
    present_err: &'static str,
    body_err: &'static str,
    trail_err: &'static str,
    mut decode_one: impl FnMut(&mut Span<'_>, usize) -> Option<()>,
) -> Result<(), SiftError> {
    let mut sp = Span::new(data);
    bm.resize(n, 0);
    let _ = get_bitmap_counted(&mut sp, n, &mut bm[..n]).ok_or_else(|| corrupt(present_err))?;
    for (i, &p) in bm.iter().enumerate().take(n) {
        if p != 0 && decode_one(&mut sp, i).is_none() {
            return Err(corrupt(body_err));
        }
    }
    if !sp.is_empty() {
        return Err(corrupt(trail_err));
    }
    Ok(())
}

pub(crate) fn row_slice_exceeds_budget(spec: Option<&PreaggReadSpec>, remaining: usize) -> bool {
    spec.is_some_and(|s| {
        s.max_stored_work > 0.0
            && remaining >= 4096
            && (remaining as f64) / 64.0 >= s.max_stored_work
    })
}

pub(crate) type BlockSliceSelection<'a> =
    (Vec<SoaBlockMeta>, Vec<bool>, &'a [u8], usize, usize, bool);

pub(crate) fn block_slice_select<'a>(
    cd: &PreaggCubeDesc,
    slice_kind: u8,
    sp: &mut Span<'a>,
    spec: Option<&PreaggReadSpec>,
    stats: &mut SoaDecodeStats,
) -> Result<BlockSliceSelection<'a>, SiftError> {
    let (nblocks, _total_cells, dir_buf, payload) =
        crate::soa::prune::split_soa_block_slice(slice_kind, sp, "soa")?;
    let metas = parse_block_dir(cd, dir_buf, slice_kind, nblocks, payload.len() as u32)?;
    let keep = filter_blocks(cd, &metas, Some(dir_buf), spec);

    let mut kept_cells = 0usize;
    let mut kept_blocks = 0u32;
    let mut max_blk_cells = 0usize;
    for (b, &k) in keep.iter().enumerate() {
        if k {
            let n = metas[b].ncells as usize;
            kept_cells += n;
            kept_blocks += 1;
            max_blk_cells = max_blk_cells.max(n);
        }
    }
    stats.blocks_total = nblocks;
    stats.blocks_decoded = kept_blocks;
    stats.blocks_pruned = nblocks - kept_blocks;

    let budget_exceeded = spec.is_some_and(|s| {
        kept_cells >= 64
            && s.max_stored_work > 0.0
            && (kept_cells as f64) * s.cell_work >= s.max_stored_work
    });
    Ok((
        metas,
        keep,
        payload,
        kept_cells,
        max_blk_cells,
        budget_exceeded,
    ))
}

pub(crate) fn resolve_stream_slice<'a>(
    entries: &[DecodedStreamEntry],
    id_to_idx: &[u8; 256],
    payload: &'a [u8],
    sid: u8,
    verified: &mut [bool],
    stats: &mut SoaDecodeStats,
) -> Result<Option<(u8, &'a [u8])>, SiftError> {
    Ok(
        resolve_stream_fast(entries, id_to_idx, payload, sid, verified, stats)?
            .map(|se| (se.codec, &payload[se.off..se.off + se.len])),
    )
}

fn unpack_bins_into_aos(
    sp: &mut Span<'_>,
    has_bins: bool,
    off: usize,
    cell: &mut [u8],
) -> Option<()> {
    if !has_bins {
        return None;
    }
    let b = unpack_bins(sp)?;
    write_bins_at(cell, off, &b);
    Some(())
}

fn unpack_measures_into_aos(
    sp: &mut Span<'_>,
    cd: &PreaggCubeDesc,
    layout: &AosCellLayout,
    cell: &mut [u8],
    base_off: usize,
    force_float: bool,
) -> Option<()> {
    let mmask = sp.read_varint32()?;
    if (mmask >> cd.nmeasures) != 0 {
        return None;
    }
    for m in 0..layout.nmeas {
        if (mmask & (1u32 << m)) != 0 {
            let is_float = force_float || cd.meas_kind_at(m).is_some_and(MeasKind::is_float);
            let pm = unpack_measure(sp, is_float)?;
            write_measure_at(cell, base_off + m * PreaggMeasure::WIRE_SIZE, &pm);
        }
    }
    Some(())
}

pub(crate) fn unpack_fact_body_into_aos(
    sp: &mut Span<'_>,
    cd: &PreaggCubeDesc,
    layout: &AosCellLayout,
    cell: &mut [u8],
) -> Option<()> {
    let fact_count = sp.read_varint()?;
    put_u64_le(cell, layout.fact_off, fact_count);
    let fflags = sp.read_u8()?;
    if (fflags & !7u8) != 0 {
        return None;
    }
    if (fflags & SIFT_WFACT_HAS_MEAS) != 0 {
        unpack_measures_into_aos(sp, cd, layout, cell, layout.fact_meas_off, true)?;
    }
    if (fflags & SIFT_WFACT_HAS_BINS) != 0 {
        unpack_bins_into_aos(sp, layout.has_bins, layout.fact_bins_off, cell)?;
    }
    if (fflags & SIFT_WFACT_HAS_ENUM) != 0 {
        if !layout.has_enum {
            return None;
        }
        let emask = sp.read_u8()?;
        if (emask >> SIFT_PAG_ENUM_SLOTS) != 0 {
            return None;
        }
        for s in 0..SIFT_PAG_ENUM_SLOTS {
            if (emask & (1u8 << s)) != 0 {
                let h = sp.read_u64_le()?;
                let cnt = sp.read_varint32()?;
                put_u64_le(cell, layout.fact_enum_off + s * 8, h);
                put_u32_le(cell, layout.fact_enum_off + 32 + s * 4, cnt);
                if layout.has_enum_nn {
                    let nn = sp.read_varint32()?;
                    put_u32_le(cell, layout.fact_enum_nn_off + s * 4, nn);
                }
            }
        }
    }
    Some(())
}

pub(crate) fn unpack_sketch_body_into_aos(
    sp: &mut Span<'_>,
    cd: &PreaggCubeDesc,
    layout: &AosCellLayout,
    cell: &mut [u8],
) -> Option<()> {
    let smask = sp.read_varint32()?;
    if (smask >> cd.nsketches) != 0 {
        return None;
    }
    for s in 0..layout.nsketches {
        if (smask & (1u32 << s)) != 0 {
            let off = sp.read_varint32()?;
            let len = sp.read_varint32()?;
            let s_off = layout.sketches_off + s * PreaggSketchRef::WIRE_SIZE;
            put_u32_le(cell, s_off, off);
            put_u32_le(cell, s_off + 4, len);
        }
    }
    Some(())
}

pub(crate) fn unpack_compact_cell_into_aos(
    cd: &PreaggCubeDesc,
    layout: &AosCellLayout,
    sp: &mut Span<'_>,
    cell: &mut [u8],
) -> Option<()> {
    for m in 0..layout.nmeas {
        let df = layout.default_meas_flags[m];
        if df != 0 {
            put_u32_le(cell, layout.meas_off + m * PreaggMeasure::WIRE_SIZE + 8, df);
        }
    }
    if layout.per_fact {
        for m in 0..layout.nmeas {
            put_u32_le(
                cell,
                layout.fact_meas_off + m * PreaggMeasure::WIRE_SIZE + 8,
                SIFT_PM_IS_FLOAT,
            );
        }
    }

    let cflags = sp.read_u8()?;
    let row_count = sp.read_varint()?;
    put_u64_le(cell, 0, row_count);
    if (cflags & SIFT_WCELL_DIST_OVER) != 0 {
        cell[10] |= SIFT_PGRP_DIST_OVERFLOW;
    }
    let mut dim_null_mask = 0u16;
    if (cflags & SIFT_WCELL_HAS_NULL) != 0 {
        let v = sp.read_varint()?;
        if (v >> cd.ndims) != 0 {
            return None;
        }
        dim_null_mask = v as u16;
        put_u16_le(cell, 8, dim_null_mask);
    }
    for d in 0..usize::from(cd.ndims) {
        if (dim_null_mask & (1u16 << d)) != 0 {
            continue;
        }
        let v = sp.read_varint()?;
        let uns = cd.dim_kind_at(d).is_some_and(DimKind::is_unsigned);
        let key = if uns { v } else { unzigzag(v) as u64 };
        put_u64_le(cell, 16 + d * 8, key);
    }
    if (cflags & SIFT_WCELL_SENTINEL) != 0 {
        let payload_bits = SIFT_WCELL_HAS_MEAS
            | SIFT_WCELL_HAS_BINS
            | SIFT_WCELL_HAS_FACT
            | SIFT_WCELL_HAS_SKETCH
            | SIFT_WCELL_HAS_DIST;
        return ((cflags & payload_bits) == 0).then_some(());
    }
    if (cflags & SIFT_WCELL_HAS_MEAS) != 0 {
        unpack_measures_into_aos(sp, cd, layout, cell, layout.meas_off, false)?;
    }
    if (cflags & SIFT_WCELL_HAS_BINS) != 0 {
        unpack_bins_into_aos(sp, layout.has_bins, layout.bins_off, cell)?;
    }
    if (cflags & SIFT_WCELL_HAS_FACT) != 0 {
        if !layout.per_fact {
            return None;
        }
        unpack_fact_body_into_aos(sp, cd, layout, cell)?;
    }
    if (cflags & SIFT_WCELL_HAS_SKETCH) != 0 {
        unpack_sketch_body_into_aos(sp, cd, layout, cell)?;
    }
    if (cflags & SIFT_WCELL_HAS_DIST) != 0 {
        let dmask = sp.read_varint()?;
        if layout.ndist < 64 && (dmask >> layout.ndist) != 0 {
            return None;
        }
        for d in 0..layout.ndist {
            if (dmask & (1u64 << d)) == 0 {
                continue;
            }
            let tag = sp.read_u8()?;
            let mode = tag & SIFT_PDIST_MODE_MASK;
            let (off, len, count) = if mode == SIFT_PDIST_INLINE_I64 {
                let c = (tag >> 4) & 3;
                if c == 0 {
                    return None;
                }
                let iv = unzigzag(sp.read_varint()?);
                let i32_v = i32::try_from(iv).ok()?;
                (i32_v as u32, 0u16, c)
            } else if mode == SIFT_PDIST_INLINE_U32 {
                (sp.read_varint32()?, 0u16, 1u8)
            } else if mode == SIFT_PDIST_OVERFLOW {
                (0u32, 0u16, 0u8)
            } else {
                let off = sp.read_varint32()?;
                let len32 = sp.read_varint32()?;
                let len = u16::try_from(len32).ok()?;
                let count = if matches!(
                    mode,
                    SIFT_PDIST_I64_LIST | SIFT_PDIST_I64_DELTA_C | SIFT_PDIST_I64_COUNTED
                ) {
                    sp.read_u8()?
                } else {
                    0u8
                };
                (off, len, count)
            };
            write_dist_at(
                cell,
                layout.dists_off + d * PreaggDistRef::WIRE_SIZE,
                off,
                len,
                mode,
                count,
            );
        }
    }
    Some(())
}

/// Counts SoA blocks and distinct leading-dimension keys in a slice (`sift_preagg_soa_gran_lead_keys`).
pub fn soa_gran_lead_keys(cd: &PreaggCubeDesc, wire: &[u8]) -> Result<(u64, u64), SiftError> {
    if wire.is_empty() || cd.ndims == 0 {
        return Ok((0, 0));
    }
    let mut sp = Span::new(wire);
    let slice_kind = sp
        .read_u8()
        .ok_or_else(|| corrupt("lead_keys slice kind"))?;
    if slice_kind == crate::soa::pack::SIFT_SOA_SLICE_ROW {
        let cells = crate::compact::unpack_granule(cd, sp.rest())?;
        let mut runs = u64::from(!cells.is_empty());
        for i in 1..cells.len() {
            let n0 = (cells[i].hdr.dim_null_mask & 1) != 0;
            let p0 = (cells[i - 1].hdr.dim_null_mask & 1) != 0;
            if n0 != p0 || (!n0 && cells[i].hdr.keys[0] != cells[i - 1].hdr.keys[0]) {
                runs += 1;
            }
        }
        return Ok((1, runs));
    }
    let (nblocks, _total_cells, dir_buf, payload) =
        crate::soa::prune::split_soa_block_slice(slice_kind, &mut sp, "lead_keys")?;
    let metas = parse_block_dir(cd, dir_buf, slice_kind, nblocks, payload.len() as u32)?;
    if slice_kind == crate::soa::pack::SIFT_SOA_SLICE_SEEK_BLOCKS {
        let mut keys = 0u64;
        for bm in &metas {
            keys += u64::from(bm.nlead_keys) + u64::from((bm.has_null_mask & 1) != 0);
        }
        return Ok((u64::from(nblocks), keys));
    }
    let spec = PreaggReadSpec {
        dim_mask: 1,
        meas_mask: 0,
        dist_mask: 0,
        sketch_mask: 0,
        need_bins: false,
        need_fact: false,
        soa_only: true,
        ..PreaggReadSpec::default()
    };
    let unpacked = crate::soa_read::soa_gran_unpack_projected(cd, wire, Some(&spec))?;
    let mut keys = 0u64;
    if let Some(soa) = unpacked.soa {
        let mut base = 0usize;
        let is_dict = cd.dim_kind_at(0).is_some_and(crate::wire::DimKind::is_dict);
        for bm in &metas {
            let n = bm.ncells as usize;
            if n > 0 {
                keys += 1;
                for i in 1..n {
                    let cur_i = base + i;
                    let prev_i = cur_i - 1;
                    let n0 = soa
                        .dim_null_mask
                        .as_ref()
                        .is_some_and(|m| (m[cur_i] & 1) != 0);
                    let p0 = soa
                        .dim_null_mask
                        .as_ref()
                        .is_some_and(|m| (m[prev_i] & 1) != 0);
                    let cur_k = if is_dict {
                        i64::from(soa.dim_u32[0][cur_i])
                    } else {
                        soa.dim_i64[0][cur_i]
                    };
                    let prev_k = if is_dict {
                        i64::from(soa.dim_u32[0][prev_i])
                    } else {
                        soa.dim_i64[0][prev_i]
                    };
                    if n0 != p0 || (!n0 && cur_k != prev_k) {
                        keys += 1;
                    }
                }
                base += n;
            }
        }
    }
    Ok((u64::from(nblocks), keys))
}
