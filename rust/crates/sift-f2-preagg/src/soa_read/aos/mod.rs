//! Zero-copy flat-buffer projected AoS decoder for PAG2 v8/v9 SoA granule slices
//! (`soa_gran_unpack_projected_into`).
//!
//! Writes decoded SoA columns directly into a caller-supplied flat `&mut [u8]` buffer
//! (sized `kept_cells * cd.cell_size()`) without allocating intermediate `Vec<PreaggCell>`,
//! per-cell inner `Vec`s, or re-encoding AoS bytes.

mod args;
pub(crate) use args::{AosCellLayout, DecodeScratch};
pub use args::SoaAosUnpackResult;
pub(crate) mod compact_aos;
mod prefilter;
mod streams;
pub(crate) use streams::{decode_five_bins_flat, ensure_aos_bins_flat, ensure_aos_meas_flat};
use streams::{unpack_aos_present, unpack_dist_stream_flat};

use sift_host::SiftError;

use crate::soa::codec::SIFT_SOA_CODEC_FACT_SOA;
use crate::soa::codec::SIFT_SOA_CODEC_OMIT;
use crate::soa::codec::SIFT_SOA_CODEC_RAW;
use crate::soa::codec::decode_u64;
use crate::soa::codec::decode_u64_sparse;
use crate::soa::fact::{FactStreams, unpack_fact_columns_flat};
use crate::soa::float::FloatDecodeScratch;
use crate::soa::pack::SIFT_SOA_MAX_STREAMS;
use crate::soa::pack::SIFT_SOA_SLICE_ROW;
use crate::soa::pack::SIFT_SOA_STR_FACT;
use crate::soa::pack::SIFT_SOA_STR_FLAGS;
use crate::soa::pack::SIFT_SOA_STR_ROWS;
use crate::soa::pack::SIFT_SOA_STR_SKETCH;
use crate::soa::pack::str_dim;
use crate::soa::pack::str_dist;
use crate::soa::prune::PreaggReadSpec;
use crate::soa::prune::SoaDecodeStats;
use crate::soa_read::{DecodedStreamEntry, parse_block_entries, resolve_stream_fast};
use crate::wire::cube::compact_gran_unpack_into;
use crate::wire::{
    DimKind, MeasKind, PreaggBins, PreaggCubeDesc, PreaggDistRef, PreaggElemEnum, PreaggGroupHdr,
    PreaggMeasure, PreaggSketchRef, SIFT_PAG_NBINS, SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN,
    SIFT_PCUBE_PER_FACT, SIFT_PM_IS_FLOAT, SIFT_PREAGG_MAX_MEAS, Span, corrupt,
};
use compact_aos::{unpack_fact_body_into_aos, unpack_sketch_body_into_aos};

#[inline(always)]
pub(crate) fn ensure_len<T: Clone + Default>(v: &mut Vec<T>, n: usize) {
    if v.len() < n {
        v.resize(n, T::default());
    }
}

impl AosCellLayout {
    pub(crate) fn from_cube(cd: &PreaggCubeDesc) -> Self {
        let nmeas = usize::from(cd.nmeasures);
        let nsketches = usize::from(cd.nsketches);
        let ndist = cd.cell_ndist();
        let has_bins = cd.bin_meas != 0;
        let per_fact = (cd.flags & SIFT_PCUBE_PER_FACT) != 0;
        let has_enum = per_fact && (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0;
        let has_enum_nn = has_enum && (cd.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0;

        let meas_off = PreaggGroupHdr::WIRE_SIZE;
        let bins_off = meas_off + nmeas * PreaggMeasure::WIRE_SIZE;
        let fact_off = bins_off + cd.bins_size();
        let fact_meas_off = fact_off + 8;
        let fact_bins_off = fact_meas_off + nmeas * PreaggMeasure::WIRE_SIZE;
        let fact_enum_off = fact_bins_off + cd.bins_size();
        let fact_enum_nn_off = fact_enum_off + PreaggElemEnum::WIRE_SIZE;
        let sketches_off = fact_off + cd.fact_size();
        let dists_off = sketches_off + nsketches * PreaggSketchRef::WIRE_SIZE;
        let cell_size = cd.cell_size();

        let mut default_meas_flags = [0u32; SIFT_PREAGG_MAX_MEAS];
        for (m, slot) in default_meas_flags.iter_mut().enumerate().take(nmeas) {
            *slot = cd
                .meas_kind_at(m)
                .unwrap_or(MeasKind::Int64)
                .default_flags();
        }

        Self {
            cell_size,
            meas_off,
            bins_off,
            fact_off,
            fact_meas_off,
            fact_bins_off,
            fact_enum_off,
            fact_enum_nn_off,
            sketches_off,
            dists_off,
            has_bins,
            per_fact,
            has_enum,
            has_enum_nn,
            nmeas,
            nsketches,
            ndist,
            default_meas_flags,
        }
    }
}

pub(crate) use sift_abi::bytes::{
    put_u16_at as put_u16_le, put_u32_at as put_u32_le, put_u64_at as put_u64_le,
};

#[inline(always)]
pub(crate) fn write_five_bins_le(dst: &mut [u8], vals: [u32; SIFT_PAG_NBINS]) {
    dst[0..4].copy_from_slice(&vals[0].to_le_bytes());
    dst[4..8].copy_from_slice(&vals[1].to_le_bytes());
    dst[8..12].copy_from_slice(&vals[2].to_le_bytes());
    dst[12..16].copy_from_slice(&vals[3].to_le_bytes());
    dst[16..20].copy_from_slice(&vals[4].to_le_bytes());
}

#[inline(always)]
pub(crate) fn write_measure_at(cell: &mut [u8], off: usize, pm: &PreaggMeasure) {
    let mut buf = [0u8; PreaggMeasure::WIRE_SIZE];
    buf[0..8].copy_from_slice(&pm.count_nonnull.to_le_bytes());
    buf[8..12].copy_from_slice(&pm.flags.to_le_bytes());
    buf[12..16].copy_from_slice(&pm.scale_or_special.to_le_bytes());
    buf[16..24].copy_from_slice(&pm.words[0].to_le_bytes());
    buf[24..32].copy_from_slice(&pm.words[1].to_le_bytes());
    buf[32..40].copy_from_slice(&pm.words[2].to_le_bytes());
    buf[40..48].copy_from_slice(&pm.words[3].to_le_bytes());
    cell[off..off + PreaggMeasure::WIRE_SIZE].copy_from_slice(&buf);
}

#[inline(always)]
pub(crate) fn write_measures_into_aos(
    aos_blk: &mut [u8],
    csize: usize,
    off: usize,
    meas: &[PreaggMeasure],
    sel: Option<&[u32]>,
) {
    if let Some(sel_sl) = sel {
        for (cell, &idx_u) in aos_blk.chunks_exact_mut(csize).zip(sel_sl) {
            write_measure_at(cell, off, &meas[idx_u as usize]);
        }
    } else {
        for (cell, pm) in aos_blk.chunks_exact_mut(csize).zip(meas) {
            write_measure_at(cell, off, pm);
        }
    }
}

#[inline(always)]
pub(crate) fn write_bins_at(cell: &mut [u8], off: usize, b: &PreaggBins) {
    let dst = &mut cell[off..off + PreaggBins::WIRE_SIZE];
    write_five_bins_le(&mut dst[..20], b.n);
    dst[20..24].copy_from_slice(&b.pad.to_le_bytes());
}

#[inline(always)]
pub(crate) fn write_dist_at(
    cell: &mut [u8],
    off: usize,
    d_off: u32,
    d_len: u16,
    mode: u8,
    count: u8,
) {
    let dst = &mut cell[off..off + PreaggDistRef::WIRE_SIZE];
    dst[0..4].copy_from_slice(&d_off.to_le_bytes());
    dst[4..6].copy_from_slice(&d_len.to_le_bytes());
    dst[6] = mode;
    dst[7] = count;
}

#[inline(always)]
pub(crate) fn copy_within_cells(
    aos_blk: &mut [u8],
    csize: usize,
    src_off: usize,
    dst_off: usize,
    len: usize,
) {
    assert!(csize >= src_off + len && csize >= dst_off + len);
    for cell in aos_blk.chunks_exact_mut(csize) {
        cell.copy_within(src_off..src_off + len, dst_off);
    }
}

#[inline(always)]
pub(crate) fn read_five_bins_at(bv: &[u64], np: usize, p: usize) -> [u32; SIFT_PAG_NBINS] {
    [
        bv[p] as u32,
        bv[np + p] as u32,
        bv[2 * np + p] as u32,
        bv[3 * np + p] as u32,
        bv[4 * np + p] as u32,
    ]
}

#[allow(clippy::too_many_arguments)]
fn decode_block_aos(
    cd: &PreaggCubeDesc,
    layout: &AosCellLayout,
    blk: &[u8],
    n: usize,
    spec: Option<&PreaggReadSpec>,
    aos_buf_rest: &mut [u8],
    scratch: &mut DecodeScratch,
    entries_buf: &mut [DecodedStreamEntry; SIFT_SOA_MAX_STREAMS],
    id_to_idx: &mut [u8; 256],
    verified: &mut [bool; SIFT_SOA_MAX_STREAMS],
    stats: &mut SoaDecodeStats,
) -> Result<usize, SiftError> {
    let (nent, payload) = parse_block_entries(blk, entries_buf, id_to_idx)?;
    let entries = &entries_buf[..nent];
    let res = (|| -> Result<usize, SiftError> {
        let flags_or = match resolve_stream_fast(
            entries,
            id_to_idx,
            payload,
            SIFT_SOA_STR_FLAGS,
            verified,
            stats,
        )? {
            None => 0u64,
            Some(e) if e.codec == SIFT_SOA_CODEC_OMIT => {
                if e.len != 0 {
                    return Err(corrupt("invalid soa flags stream"));
                }
                0u64
            }
            Some(e) => {
                ensure_len(&mut scratch.flags, n);
                if !decode_u64(
                    e.codec,
                    &payload[e.off..e.off + e.len],
                    n,
                    false,
                    &mut scratch.flags[..n],
                ) {
                    return Err(corrupt("invalid soa flags stream"));
                }
                let mut acc = 0u64;
                for &fv in &scratch.flags[..n] {
                    acc |= fv;
                }
                acc
            }
        };

        let (nsel, decoded_dim_mask, sparse_dim_mask, zero_dim_mask) = if let Some(s) = spec
            && s.bound_mask != 0
        {
            let pf = prefilter::prefilter_block_dims(
                cd, s, entries, id_to_idx, payload, verified, stats, n, flags_or, scratch,
            )?;
            if pf.nsel == 0 {
                return Ok(0);
            }
            (
                pf.nsel,
                pf.decoded_dim_mask,
                pf.sparse_dim_mask,
                pf.zero_dim_mask,
            )
        } else {
            (n, 0u16, 0u16, 0u16)
        };

        let csize = layout.cell_size;
        let aos_blk = &mut aos_buf_rest[..nsel * csize];
        aos_blk.fill(0);
        assert!(csize >= PreaggGroupHdr::WIRE_SIZE);

        let sel_owned = if nsel < n {
            core::mem::take(&mut scratch.sel)
        } else {
            Vec::new()
        };
        let sel: Option<&[u32]> = (nsel < n).then(|| &sel_owned[..nsel]);
        let use_sparse = nsel * 2 < n;

        let body_res = (|| -> Result<(), SiftError> {
            let rows_sparse = if let Some(sel_sl) = sel
                && use_sparse
            {
                ensure_len(&mut scratch.rows, nsel);
                compact_aos::decode_u64_stream_sparse_or_zero(
                    entries,
                    id_to_idx,
                    payload,
                    SIFT_SOA_STR_ROWS,
                    n,
                    sel_sl,
                    verified,
                    stats,
                    &mut scratch.rows[..nsel],
                    true,
                    "invalid soa rows stream",
                )?;
                true
            } else {
                ensure_len(&mut scratch.rows, n);
                compact_aos::decode_u64_stream_or_zero(
                    entries,
                    id_to_idx,
                    payload,
                    SIFT_SOA_STR_ROWS,
                    n,
                    verified,
                    stats,
                    &mut scratch.rows[..n],
                    true,
                    "invalid soa rows stream",
                )?;
                false
            };

            let proj_meas_mask = spec.map_or(u16::MAX, |s| s.meas_mask);
            let need_bins = spec.is_none_or(|s| s.need_bins);
            let mut defaults = [(0usize, 0u32); SIFT_PREAGG_MAX_MEAS * 2];
            let mut ndefaults = 0;
            for m in 0..layout.nmeas {
                let flag_offset = m * PreaggMeasure::WIRE_SIZE + 8;
                if proj_meas_mask & (1 << m) == 0 && layout.default_meas_flags[m] != 0 {
                    defaults[ndefaults] =
                        (layout.meas_off + flag_offset, layout.default_meas_flags[m]);
                    ndefaults += 1;
                }
                if layout.per_fact {
                    defaults[ndefaults] = (layout.fact_meas_off + flag_offset, SIFT_PM_IS_FLOAT);
                    ndefaults += 1;
                }
            }
            let defs = &defaults[..ndefaults];
            if let Some(sel_sl) = sel {
                if rows_sparse {
                    if flags_or == 0 {
                        for (cell, &rv) in aos_blk
                            .chunks_exact_mut(csize)
                            .zip(&scratch.rows[..nsel])
                        {
                            put_u64_le(cell, 0, rv);
                            for &(off, flags) in defs {
                                put_u32_le(cell, off, flags);
                            }
                        }
                    } else {
                        let flags_sl = &scratch.flags[..n];
                        for (cell, (&rv, &idx_u)) in aos_blk
                            .chunks_exact_mut(csize)
                            .zip(scratch.rows[..nsel].iter().zip(sel_sl))
                        {
                            put_u64_le(cell, 0, rv);
                            put_u64_le(cell, 8, flags_sl[idx_u as usize] & 0x00ff_ffff);
                            for &(off, flags) in defs {
                                put_u32_le(cell, off, flags);
                            }
                        }
                    }
                } else if flags_or == 0 {
                    let rows_sl = &scratch.rows[..n];
                    for (cell, &idx_u) in aos_blk.chunks_exact_mut(csize).zip(sel_sl) {
                        put_u64_le(cell, 0, rows_sl[idx_u as usize]);
                        for &(off, flags) in defs {
                            put_u32_le(cell, off, flags);
                        }
                    }
                } else {
                    let (rows_sl, flags_sl) = (&scratch.rows[..n], &scratch.flags[..n]);
                    for (cell, &idx_u) in aos_blk.chunks_exact_mut(csize).zip(sel_sl) {
                        let i = idx_u as usize;
                        put_u64_le(cell, 0, rows_sl[i]);
                        put_u64_le(cell, 8, flags_sl[i] & 0x00ff_ffff);
                        for &(off, flags) in defs {
                            put_u32_le(cell, off, flags);
                        }
                    }
                }
            } else if flags_or == 0 {
                let rows_sl = &scratch.rows[..n];
                for (cell, &rv) in aos_blk.chunks_exact_mut(csize).zip(rows_sl) {
                    put_u64_le(cell, 0, rv);
                    if !defs.is_empty() {
                        for &(off, flags) in defs {
                            put_u32_le(cell, off, flags);
                        }
                    }
                }
            } else {
                let (rows_sl, flags_sl) = (&scratch.rows[..n], &scratch.flags[..n]);
                for (cell, (&rv, &fv)) in aos_blk
                    .chunks_exact_mut(csize)
                    .zip(rows_sl.iter().zip(flags_sl))
                {
                    put_u64_le(cell, 0, rv);
                    put_u64_le(cell, 8, fv & 0x00ff_ffff);
                    if !defs.is_empty() {
                        for &(off, flags) in defs {
                            put_u32_le(cell, off, flags);
                        }
                    }
                }
            }

            for d in 0..usize::from(cd.ndims) {
                if spec.is_some_and(|s| (s.dim_mask & (1u16 << d)) == 0) {
                    continue;
                }
                if (zero_dim_mask & (1u16 << d)) != 0 {
                    continue;
                }
                let key_off = 16 + d * 8;
                assert!(key_off + 8 <= csize);
                let (vals, vals_sparse): (&[u64], bool) =
                    if (sparse_dim_mask & (1u16 << d)) != 0 {
                        (&scratch.bound_dims[d][..nsel], true)
                    } else if (decoded_dim_mask & (1u16 << d)) != 0 {
                        (&scratch.bound_dims[d][..n], false)
                    } else {
                        let Some(se) = resolve_stream_fast(
                            entries,
                            id_to_idx,
                            payload,
                            str_dim(d),
                            verified,
                            stats,
                        )?
                        else {
                            continue;
                        };
                        if se.codec == SIFT_SOA_CODEC_OMIT {
                            if se.len != 0 {
                                return Err(corrupt("invalid soa dim stream"));
                            }
                            continue;
                        }
                        let uns = cd.dim_kind_at(d).is_some_and(DimKind::is_unsigned);
                        if let Some(sel_sl) = sel
                            && use_sparse
                        {
                            ensure_len(&mut scratch.tmp, nsel);
                            if !decode_u64_sparse(
                                se.codec,
                                &payload[se.off..se.off + se.len],
                                n,
                                !uns,
                                sel_sl,
                                &mut scratch.tmp[..nsel],
                            ) {
                                return Err(corrupt("invalid soa dim stream"));
                            }
                            (&scratch.tmp[..nsel], true)
                        } else {
                            ensure_len(&mut scratch.tmp, n);
                            if !decode_u64(
                                se.codec,
                                &payload[se.off..se.off + se.len],
                                n,
                                !uns,
                                &mut scratch.tmp[..n],
                            ) {
                                return Err(corrupt("invalid soa dim stream"));
                            }
                            (&scratch.tmp[..n], false)
                        }
                    };
                if vals_sparse {
                    let sel_sl = sel.unwrap();
                    if (flags_or & (1u64 << d)) == 0 {
                        for (cell, &val) in aos_blk.chunks_exact_mut(csize).zip(vals) {
                            put_u64_le(cell, key_off, val);
                        }
                    } else {
                        let flags_sl = &scratch.flags[..n];
                        for (cell, (&idx_u, &val)) in
                            aos_blk.chunks_exact_mut(csize).zip(sel_sl.iter().zip(vals))
                        {
                            if ((flags_sl[idx_u as usize] >> d) & 1) == 0 {
                                put_u64_le(cell, key_off, val);
                            }
                        }
                    }
                } else if let Some(sel_sl) = sel {
                    if (flags_or & (1u64 << d)) == 0 {
                        for (cell, &idx_u) in aos_blk.chunks_exact_mut(csize).zip(sel_sl) {
                            put_u64_le(cell, key_off, vals[idx_u as usize]);
                        }
                    } else {
                        let flags_sl = &scratch.flags[..n];
                        for (cell, &idx_u) in aos_blk.chunks_exact_mut(csize).zip(sel_sl) {
                            let i = idx_u as usize;
                            if ((flags_sl[i] >> d) & 1) == 0 {
                                put_u64_le(cell, key_off, vals[i]);
                            }
                        }
                    }
                } else if (flags_or & (1u64 << d)) == 0 {
                    for (cell, &val) in aos_blk.chunks_exact_mut(csize).zip(vals) {
                        put_u64_le(cell, key_off, val);
                    }
                } else {
                    for (cell, (&fv, &val)) in aos_blk
                        .chunks_exact_mut(csize)
                        .zip(scratch.flags[..n].iter().zip(vals.iter()))
                    {
                        if ((fv >> d) & 1) == 0 {
                            put_u64_le(cell, key_off, val);
                        }
                    }
                }
            }

            let rows_len = if rows_sparse { nsel } else { n };
            let mut decoded_meas_mask = 0u32;
            let mut decoded_bins = false;
            for m in 0..layout.nmeas {
                if (proj_meas_mask & (1u16 << m)) == 0 {
                    continue;
                }
                let rows_ref = core::mem::take(&mut scratch.rows);
                let res = ensure_aos_meas_flat(
                    cd,
                    layout,
                    entries,
                    id_to_idx,
                    payload,
                    verified,
                    stats,
                    n,
                    m,
                    &rows_ref[..rows_len],
                    rows_sparse,
                    sel,
                    aos_blk,
                    scratch,
                    &mut decoded_meas_mask,
                );
                scratch.rows = rows_ref;
                res?;
            }

            if layout.has_bins && need_bins {
                ensure_aos_bins_flat(
                    layout,
                    entries,
                    id_to_idx,
                    payload,
                    verified,
                    stats,
                    n,
                    &scratch.rows[..rows_len],
                    rows_sparse,
                    sel,
                    aos_blk,
                    &mut scratch.bm,
                    &mut scratch.tmp,
                    &mut decoded_bins,
                )?;
            }

            if layout.per_fact
                && spec.is_none_or(|s| s.need_fact)
                && let Some((codec, data)) = compact_aos::resolve_stream_slice(
                    entries,
                    id_to_idx,
                    payload,
                    SIFT_SOA_STR_FACT,
                    verified,
                    stats,
                )?
            {
                if codec == SIFT_SOA_CODEC_FACT_SOA {
                    let rows_ref = core::mem::take(&mut scratch.rows);
                    let res = unpack_fact_columns_flat(
                        FactStreams {
                            cd,
                            n,
                            rows: &rows_ref[..rows_len],
                            rows_sparse,
                            entries,
                            payload,
                            verified,
                            stats,
                            decoded_meas_mask: &mut decoded_meas_mask,
                            decoded_bins: &mut decoded_bins,
                            proj_meas_mask,
                            need_bins,
                            sel,
                        },
                        layout,
                        data,
                        id_to_idx,
                        aos_blk,
                        scratch,
                    );
                    scratch.rows = rows_ref;
                    res?;
                } else if codec == SIFT_SOA_CODEC_RAW {
                    unpack_aos_present(
                        data,
                        n,
                        sel,
                        &mut scratch.bm,
                        aos_blk,
                        csize,
                        (
                            "raw fact present",
                            "raw fact body",
                            "trailing raw fact bytes",
                        ),
                        |fsp, cell| unpack_fact_body_into_aos(fsp, cd, layout, cell),
                    )?;
                } else {
                    return Err(corrupt("unknown fact codec"));
                }
            }

            if layout.nsketches > 0
                && spec.is_none_or(|s| s.sketch_mask != 0)
                && let Some((_, data)) = compact_aos::resolve_stream_slice(
                    entries,
                    id_to_idx,
                    payload,
                    SIFT_SOA_STR_SKETCH,
                    verified,
                    stats,
                )?
            {
                unpack_aos_present(
                    data,
                    n,
                    sel,
                    &mut scratch.bm,
                    aos_blk,
                    csize,
                    ("sketch present", "sketch body", "trailing sketch bytes"),
                    |ssp, cell| unpack_sketch_body_into_aos(ssp, cd, layout, cell),
                )?;
            }

            for slot in 0..layout.ndist {
                if spec.is_some_and(|s| (s.dist_mask & (1u64 << slot)) == 0) {
                    continue;
                }
                if let Some((_, data)) = compact_aos::resolve_stream_slice(
                    entries,
                    id_to_idx,
                    payload,
                    str_dist(slot),
                    verified,
                    stats,
                )? && !unpack_dist_stream_flat(layout, data, n, slot, sel, aos_blk, scratch)
                {
                    return Err(corrupt("invalid soa dist stream"));
                }
            }
            Ok(())
        })();

        if nsel < n {
            scratch.sel = sel_owned;
        }
        body_res?;
        Ok(nsel)
    })();
    for e in entries {
        id_to_idx[usize::from(e.id)] = u8::MAX;
    }
    verified[..nent].fill(false);
    res
}

/// Direct flat-buffer projected AoS decoder for PAG2 v8/v9 SoA granule slices.
///
/// Calls `alloc_buf(total_bytes)` once after block pruning and work-budget gating when
/// `kept_cells > 0`, then decodes every kept block directly into the returned `&mut [u8]`
/// with zero intermediate `PreaggCell` heap structs, zero `encode_aos_into`, and zero
/// output buffer copies.
pub fn soa_gran_unpack_projected_into<'a, F>(
    cd: &PreaggCubeDesc,
    wire: &[u8],
    spec: Option<&PreaggReadSpec>,
    alloc_buf: F,
) -> Result<SoaAosUnpackResult, SiftError>
where
    F: FnOnce(usize) -> Option<&'a mut [u8]>,
{
    let mut stats = SoaDecodeStats::default();
    if wire.is_empty() {
        return Ok(SoaAosUnpackResult {
            ncells: 0,
            pruned_all: false,
            budget_exceeded: false,
            stats,
        });
    }
    let layout = AosCellLayout::from_cube(cd);
    let mut sp = Span::new(wire);
    let slice_kind = sp.read_u8().ok_or_else(|| corrupt("soa slice kind"))?;
    if slice_kind == SIFT_SOA_SLICE_ROW {
        if compact_aos::row_slice_exceeds_budget(spec, sp.remaining()) {
            return Ok(SoaAosUnpackResult {
                ncells: 0,
                pruned_all: false,
                budget_exceeded: true,
                stats,
            });
        }
        stats.blocks_total = 1;
        stats.blocks_decoded = 1;
        stats.stream_bytes_decoded = sp.remaining() as u64;
        let ncells = compact_gran_unpack_into(cd, sp.rest(), alloc_buf)?;
        return Ok(SoaAosUnpackResult {
            ncells,
            pruned_all: false,
            budget_exceeded: false,
            stats,
        });
    }

    let (metas, keep, payload, kept_cells, max_blk_cells, budget_exceeded) =
        compact_aos::block_slice_select(cd, slice_kind, &mut sp, spec, &mut stats)?;
    if budget_exceeded || kept_cells == 0 {
        return Ok(SoaAosUnpackResult {
            ncells: 0,
            pruned_all: !budget_exceeded,
            budget_exceeded,
            stats,
        });
    }
    let iter = metas.iter().enumerate().filter_map(|(b, bm)| {
        keep[b].then(|| {
            let s = bm.block_off as usize;
            (bm.ncells as usize, &payload[s..s + bm.block_len as usize])
        })
    });
    decode_aos_blocks_into(cd, &layout, kept_cells, max_blk_cells, iter, spec, stats, alloc_buf)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_aos_blocks_into<'a, 'b, I, F>(
    cd: &PreaggCubeDesc,
    layout: &AosCellLayout,
    kept_cells: usize,
    max_blk_cells: usize,
    blocks: I,
    spec: Option<&PreaggReadSpec>,
    mut stats: SoaDecodeStats,
    alloc_buf: F,
) -> Result<SoaAosUnpackResult, SiftError>
where
    I: Iterator<Item = (usize, &'b [u8])>,
    F: FnOnce(usize) -> Option<&'a mut [u8]>,
{
    let total_bytes = kept_cells
        .checked_mul(layout.cell_size)
        .ok_or_else(|| corrupt("aos buffer size overflow"))?;
    let aos_buf = alloc_buf(total_bytes).ok_or_else(|| corrupt("aos buffer allocation failed"))?;
    if aos_buf.len() < total_bytes {
        return Err(corrupt("aos buffer shorter than requested"));
    }
    const MAX_RETAIN_SCRATCH_ELEMS: usize = 16384;
    thread_local! {
        static AOS_SCRATCH: std::cell::RefCell<DecodeScratch> =
            std::cell::RefCell::new(DecodeScratch::with_capacity(0));
    }
    let mut scratch = AOS_SCRATCH.with(|cell| {
        cell.try_borrow_mut()
            .map(|mut s| core::mem::replace(&mut *s, DecodeScratch::with_capacity(0)))
            .unwrap_or_else(|_| DecodeScratch::with_capacity(max_blk_cells))
    });
    let mut entries_buf = [DecodedStreamEntry::default(); SIFT_SOA_MAX_STREAMS];
    let mut id_to_idx = [u8::MAX; 256];
    let mut verified = [false; SIFT_SOA_MAX_STREAMS];
    let mut out_pos = 0usize;
    let csize = layout.cell_size;
    if let Some(s) = spec
        && s.bound_mask != 0
    {
        prefilter::prepare_prefilter(cd, s, &mut scratch);
    } else {
        scratch.bound_order_len = 0;
    }
    let res = (|| -> Result<(), SiftError> {
        for (n, blk) in blocks {
            let written = decode_block_aos(
                cd,
                layout,
                blk,
                n,
                spec,
                &mut aos_buf[out_pos * csize..],
                &mut scratch,
                &mut entries_buf,
                &mut id_to_idx,
                &mut verified,
                &mut stats,
            )?;
            out_pos += written;
        }
        Ok(())
    })();
    if scratch.rows.capacity() <= MAX_RETAIN_SCRATCH_ELEMS
        && scratch.tmp.capacity() <= MAX_RETAIN_SCRATCH_ELEMS * 5
        && scratch.bm.capacity() <= MAX_RETAIN_SCRATCH_ELEMS
    {
        for m in &mut scratch.dim_matchers {
            m.trim_oversized();
        }
        AOS_SCRATCH.with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                *slot = scratch;
            }
        });
    }
    res?;
    Ok(SoaAosUnpackResult {
        ncells: out_pos,
        pruned_all: out_pos == 0,
        budget_exceeded: false,
        stats,
    })
}
