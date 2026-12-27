//! Live Rust replacement for `src/col/f2/cube/cubewire.c`.
//!
//! Scope cube binary wire serialization, LZ4/compact header framing,
//! external dset/group stream loading, leaf-null fast path, and raw dump/undump.

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::{ptr, slice};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2::cube::abi::{
    SIFT_OPT_STREAM_MAGIC_DSET, SIFT_OPT_STREAM_MAGIC_GROUP, SIFT_SCOPE_DIMS_CAP,
    SIFT_SCOPE_DSETS_CAP, SIFT_SCOPE_MEAS_CAP, SIFT_SCOPE_ROLLUPS_CAP, SIFT_SLA_BINS,
    SIFT_SLA_FLOAT, SiftMeasMaskC, SiftOptWritersC, SiftScopeCubeAccC, SiftScopeCubeHeaderC,
    SiftScopeDimC, SiftScopeLeafAggC, SiftScopeNeedMaskC, SiftScopeRollupDefC, SiftScopeSectionC,
    SiftScopeShapeC, sift_f2a_bytes_read, sift_f2a_meta_rollups_info, sift_f2a_section_len,
};
use crate::f2::cube::cube::{
    scube_init_group_inner, sift_dim_size, sift_scube_dset_append, sift_scube_dset_ids,
    sift_scube_free, sift_scube_sort,
};
use crate::f2::cube::dayblock::{SIFT_AGG_USECS_PER_DAY, sift_test_scope_force_dense};
use crate::f2::cube::extrema::{
    dim_rec, i128_from_a8, i128_to_a8, leaf_at, leaf_flags, mm_andnot, mm_any, mm_low_bits, mm_or,
    mm_popcount, mm_set, mm_test, rec_bins_mut, rec_cnt_mut, rec_ext_mut, rec_m_mut, rec_size,
    shape_bin_ord,
};
use crate::f2::cube::opt_stream::{
    opt_stream_append_inner, opt_stream_read_frame_inner, put_dim_sparse_vec, put_dset_frame_vec,
    put_group_frame_vec, put_one_dset_vec, sift_opt_dset_present_mask, sift_opt_get_dim_head,
    sift_opt_get_dim_meas_tail, sift_opt_get_dim_sparse, sift_opt_get_dset_frame,
    sift_opt_get_extrema, sift_opt_get_group_frame, sift_opt_get_one_dset,
    sift_opt_group_present_mask,
};
use crate::f2::cube::wire::{
    SIFT_EXT_TOP2_MIN_ROWS, SIFT_EXT_WIRE_COUNTS, SIFT_EXT_WIRE_TOP2, SIFT_EXT_WIRE_TOP2_FULL,
    SIFT_SCUBE_COLUMNS, SIFT_SCUBE_COMPACT, SIFT_SCUBE_DIM_BINS, SIFT_SCUBE_DSET_FRAME,
    SIFT_SCUBE_EXTERNAL_DSETS, SIFT_SCUBE_EXTERNAL_GROUPS, SIFT_SCUBE_EXTREMA_COUNTS,
    SIFT_SCUBE_EXTREMA_TOP2, SIFT_SCUBE_FLOAT_BITS, SIFT_SCUBE_HAS_DSETS, SIFT_SCUBE_HAS_ROLLUP,
    SIFT_SCUBE_KNOWN, SIFT_SCUBE_LZ4, SIFT_SCUBE_LZ4_MIN, SIFT_SCUBE_MINMAX,
    SIFT_SCUBE_NULL_LEAVES, SIFT_SCUBE_SPARSE_DIM, WireCurC, cube_has_exact_counts,
    cube_has_ext_top2, ext_top2_min_rows, ext_wire_mode, get_leaf_ext_counts, get_leaf_ext_top2,
    get_time_counts, lz4_decompress_exact, lz4_try_compress, put_leaf_ext_counts,
    put_leaf_ext_top2, put_mm, put_pod, put_time_counts, put_u8, put_var, require_lz4,
    scope_inner_lz4, si_append, wire_mm_len, wire_unzig, wire_unzig128, wire_zig,
};
use crate::f2::cube::{palloc, pfree, set_err};

#[inline]
fn need_dset_mask(need: SiftScopeNeedMaskC) -> u8 {
    if need.dset_mask != 0 {
        need.dset_mask
    } else if need.distinct {
        u8::MAX
    } else {
        0
    }
}

fn put_null_leaves(out: &mut Vec<u8>, a: &SiftScopeCubeAccC) -> SiftMeasMaskC {
    let mut nulls = SiftMeasMaskC::default();
    let mut floats = SiftMeasMaskC::default();
    let mut bins = SiftMeasMaskC::default();
    let nmeas = u32::from(a.shape.nmeas);
    for m in 0..nmeas {
        let l = leaf_at(a, m);
        if l.nnull != a.row_count || (l.zflags & !(SIFT_SLA_FLOAT | SIFT_SLA_BINS)) != 0 {
            continue;
        }
        mm_set(&mut nulls, m);
        if (l.zflags & SIFT_SLA_FLOAT) != 0 {
            mm_set(&mut floats, m);
        }
        if (l.zflags & SIFT_SLA_BINS) != 0 {
            mm_set(&mut bins, m);
        }
    }
    if !mm_any(nulls) {
        return SiftMeasMaskC::default();
    }
    let hdr_cost =
        wire_mm_len(nulls, nmeas) + wire_mm_len(floats, nmeas) + wire_mm_len(bins, nmeas);
    let saved = 5 * mm_popcount(nulls) + 8 * mm_popcount(floats) + 5 * mm_popcount(bins);
    if hdr_cost >= saved {
        return SiftMeasMaskC::default();
    }
    put_mm(out, nulls, nmeas);
    put_mm(out, floats, nmeas);
    put_mm(out, bins, nmeas);
    nulls
}

fn get_null_leaves(
    c: &mut WireCurC,
    h: &SiftScopeCubeHeaderC,
    s: &mut SiftScopeShapeC,
) -> SiftMeasMaskC {
    if (h.flags & SIFT_SCUBE_NULL_LEAVES) == 0 {
        return SiftMeasMaskC::default();
    }
    let nmeas = u32::from(h.nleaf_aggs);
    let nulls = c.get_mm(nmeas);
    let floats = c.get_mm(nmeas);
    let bins = c.get_mm(nmeas);
    if !mm_any(nulls)
        || mm_any(mm_andnot(nulls, mm_low_bits(nmeas)))
        || mm_any(mm_andnot(mm_or(floats, bins), nulls))
    {
        c.bad = true;
    }
    s.float_meas = floats;
    s.bin_meas = bins;
    nulls
}

fn get_leaf(
    c: &mut WireCurC,
    l: &mut SiftScopeLeafAggC,
    s: &mut SiftScopeShapeC,
    m: u32,
    nulls: SiftMeasMaskC,
    rows: u64,
    float_bits: bool,
) {
    if mm_test(nulls, m) {
        l.zflags = leaf_flags(s, m);
        l.nnull = rows;
        return;
    }
    l.zflags = u16::from(c.get_u8());
    l.nnull = c.get_var();
    // SAFETY: reads extrema pair into `l.min`/`l.max`.
    unsafe {
        sift_opt_get_extrema(
            c,
            &mut l.min,
            &mut l.max,
            float_bits && (l.zflags & SIFT_SLA_FLOAT) != 0,
        );
    }
    l.sum = i128_to_a8(wire_unzig128(c.get_var128()));
    if (l.zflags & SIFT_SLA_FLOAT) != 0 {
        let mut b = [0u8; 8];
        c.get_bytes(&mut b);
        l.sum_f = f64::from_ne_bytes(b);
        mm_set(&mut s.float_meas, m);
    }
    if (l.zflags & SIFT_SLA_BINS) != 0 {
        mm_set(&mut s.bin_meas, m);
        for b in 0..5 {
            l.bin_n[b] = c.get_var();
        }
    }
}

fn put_time_compact(out: &mut Vec<u8>, a: &SiftScopeCubeAccC) {
    if !a.has_time {
        put_u8(out, 0);
        return;
    }
    if a.time_min % SIFT_AGG_USECS_PER_DAY == 0
        && a.time_max % SIFT_AGG_USECS_PER_DAY == 0
        && a.time_max >= a.time_min
    {
        let d0 = a.time_min / SIFT_AGG_USECS_PER_DAY;
        let d1 = a.time_max / SIFT_AGG_USECS_PER_DAY;
        put_u8(out, 1);
        put_var(out, wire_zig(d0));
        put_var(out, (d1 - d0) as u64);
        return;
    }
    put_u8(out, 2);
    out.extend_from_slice(&a.time_min.to_ne_bytes());
    out.extend_from_slice(&a.time_max.to_ne_bytes());
}

fn get_time_compact(c: &mut WireCurC, has_time: &mut bool, tmin: &mut i64, tmax: &mut i64) {
    let tag = c.get_u8();
    if c.bad {
        return;
    }
    if tag == 0 {
        *has_time = false;
        *tmin = 0;
        *tmax = 0;
        return;
    }
    if tag == 1 {
        let d0 = wire_unzig(c.get_var());
        let span = c.get_var();
        if c.bad || span > i64::MAX as u64 {
            c.bad = true;
            return;
        }
        let Some(t0) = d0.checked_mul(SIFT_AGG_USECS_PER_DAY) else {
            c.bad = true;
            return;
        };
        let Some(d1) = d0.checked_add(span as i64) else {
            c.bad = true;
            return;
        };
        let Some(t1) = d1.checked_mul(SIFT_AGG_USECS_PER_DAY) else {
            c.bad = true;
            return;
        };
        *has_time = true;
        *tmin = t0;
        *tmax = t1;
        return;
    }
    if tag == 2 {
        let mut b = [0u8; 16];
        c.get_bytes(&mut b);
        if c.bad {
            return;
        }
        *has_time = true;
        *tmin = i64::from_ne_bytes(b[0..8].try_into().unwrap_or([0; 8]));
        *tmax = i64::from_ne_bytes(b[8..16].try_into().unwrap_or([0; 8]));
        return;
    }
    c.bad = true;
}

fn put_payload(
    out: &mut Vec<u8>,
    a: &SiftScopeCubeAccC,
    wire_bin_meas: SiftMeasMaskC,
    ext_groups: bool,
    ext_mode: u8,
    compact_time: bool,
) -> bool {
    let s = a.shape;
    if compact_time {
        put_time_compact(out, a);
    } else {
        put_u8(out, u8::from(a.has_time));
        out.extend_from_slice(&a.time_min.to_ne_bytes());
        out.extend_from_slice(&a.time_max.to_ne_bytes());
    }
    if (ext_mode & SIFT_EXT_WIRE_COUNTS) != 0 {
        put_time_counts(out, a);
    }
    let nulls = put_null_leaves(out, a);
    for m in 0..u32::from(s.nmeas) {
        if mm_test(nulls, m) {
            continue;
        }
        let l = leaf_at(a, m);
        sift_f2_cube::wire::encode_leaf_body(
            out,
            l.zflags,
            l.nnull,
            l.min,
            l.max,
            i128_from_a8(l.sum),
            l.sum_f,
            &l.bin_n,
        );
    }
    if (ext_mode & SIFT_EXT_WIRE_COUNTS) != 0 {
        put_leaf_ext_counts(out, a);
    }
    if (ext_mode & SIFT_EXT_WIRE_TOP2) != 0 {
        put_leaf_ext_top2(out, a, ext_top2_min_rows(ext_mode));
    }
    if !ext_groups {
        let n = u32::from(s.ndims) + u32::from(s.nrollups);
        for i in 0..n {
            put_dim_sparse_vec(out, a, i, wire_bin_meas, true, ext_mode);
        }
    }
    if s.ndsets > 0 {
        put_u8(out, s.ndsets);
    }
    mm_any(nulls)
}

pub(crate) unsafe fn scube_write_ex_vec(
    out: &mut Vec<u8>,
    a: &SiftScopeCubeAccC,
    opt: *mut SiftOptWritersC,
    top2_min_rows: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if a.partial {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope cube: refusing to serialize partially loaded cube",
            );
        }
        let ext_dsets = !opt.is_null() && a.shape.ndsets > 0;
        let ext_groups = !opt.is_null() && (a.shape.ndims > 0 || a.shape.nrollups > 0);
        let ext_counts = cube_has_exact_counts(a);
        let ext_top2 = ext_counts && cube_has_ext_top2(a, top2_min_rows);
        let ext_mode = (if ext_counts { SIFT_EXT_WIRE_COUNTS } else { 0 })
            | (if ext_top2 {
                SIFT_EXT_WIRE_TOP2
                    | (if top2_min_rows <= 2 {
                        SIFT_EXT_WIRE_TOP2_FULL
                    } else {
                        0
                    })
            } else {
                0
            });
        let mut wire_bin_meas = SiftMeasMaskC::default();
        if a.shape.dim_bins && (a.shape.ndims > 0 || a.shape.nrollups > 0) {
            for m in 0..u32::from(a.shape.nmeas) {
                if mm_test(a.shape.bin_meas, m) && (leaf_at(a, m).zflags & SIFT_SLA_BINS) != 0 {
                    mm_set(&mut wire_bin_meas, m);
                }
            }
        }

        let mut raw = Vec::new();
        let has_nulls = put_payload(&mut raw, a, wire_bin_meas, ext_groups, ext_mode, false);
        let mut flags = SIFT_SCUBE_FLOAT_BITS | if has_nulls { SIFT_SCUBE_NULL_LEAVES } else { 0 };
        if a.shape.minmax {
            flags |= SIFT_SCUBE_MINMAX;
        }
        if a.shape.ndsets > 0 {
            flags |= SIFT_SCUBE_HAS_DSETS
                | if ext_dsets {
                    SIFT_SCUBE_EXTERNAL_DSETS
                } else {
                    SIFT_SCUBE_DSET_FRAME
                };
        }
        if a.shape.nrollups > 0 {
            flags |= SIFT_SCUBE_HAS_ROLLUP;
        }
        if ext_groups {
            flags |= SIFT_SCUBE_EXTERNAL_GROUPS;
        } else if a.shape.ndims > 0 || a.shape.nrollups > 0 {
            flags |= SIFT_SCUBE_SPARSE_DIM | SIFT_SCUBE_COLUMNS;
        }
        if !ext_groups && mm_any(wire_bin_meas) {
            flags |= SIFT_SCUBE_DIM_BINS;
        }
        if ext_counts {
            flags |= SIFT_SCUBE_EXTREMA_COUNTS;
        }
        if ext_top2 {
            flags |= SIFT_SCUBE_EXTREMA_TOP2;
        }

        let mut h = SiftScopeCubeHeaderC {
            flags,
            nleaf_aggs: a.shape.nmeas,
            ndims: a.shape.ndims,
            nrollups: u16::from(a.shape.nrollups),
            raw_len: raw.len() as u32,
            comp_len: raw.len() as u32,
            row_count: a.row_count,
        };
        let packed = if size_of::<SiftScopeCubeHeaderC>() + raw.len() >= SIFT_SCUBE_LZ4_MIN
            && scope_inner_lz4()
        {
            lz4_try_compress(&raw)
        } else {
            None
        };
        if let Some(ref p) = packed {
            h.flags |= SIFT_SCUBE_LZ4;
            h.comp_len = p.len() as u32;
        }
        let clen = h.comp_len as usize;

        let mut wrote_compact = false;
        let force_dense = sift_test_scope_force_dense.load(core::sync::atomic::Ordering::Relaxed);
        if !force_dense
            && !opt.is_null()
            && (h.flags & SIFT_SCUBE_LZ4) == 0
            && h.nleaf_aggs <= u16::from(u8::MAX)
            && h.ndims <= 15
            && h.nrollups <= 15
        {
            let mut craw = Vec::new();
            let mut cflags = h.flags | SIFT_SCUBE_COMPACT;
            if put_payload(&mut craw, a, wire_bin_meas, ext_groups, ext_mode, true) {
                cflags |= SIFT_SCUBE_NULL_LEAVES;
            } else {
                cflags &= !SIFT_SCUBE_NULL_LEAVES;
            }
            let mut chdr = Vec::with_capacity(24);
            put_pod(&mut chdr, &cflags);
            put_u8(&mut chdr, h.nleaf_aggs as u8);
            put_u8(&mut chdr, ((h.ndims as u8) << 4) | (h.nrollups as u8));
            put_var(&mut chdr, h.row_count);
            if (cflags
                & (SIFT_SCUBE_DSET_FRAME | SIFT_SCUBE_EXTERNAL_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS))
                != 0
            {
                put_var(&mut chdr, craw.len() as u64);
            }
            if chdr.len() + craw.len() < size_of::<SiftScopeCubeHeaderC>() + clen {
                out.extend_from_slice(&chdr);
                out.extend_from_slice(&craw);
                wrote_compact = true;
            }
        }
        if !wrote_compact {
            put_pod(out, &h);
            match &packed {
                Some(p) => out.extend_from_slice(p),
                None => out.extend_from_slice(&raw),
            }
        }

        if ext_dsets || ext_groups {
            let dmask = if ext_dsets {
                sift_opt_dset_present_mask(a)
            } else {
                0
            };
            let gmask = if ext_groups {
                sift_opt_group_present_mask(a)
            } else {
                0
            };
            put_u8(out, dmask);
            put_pod(out, &gmask);
            let opt_ref = &mut *opt;
            if ext_dsets && dmask != 0 {
                let mut f = Vec::new();
                put_dset_frame_vec(&mut f, a, dmask);
                let ord = match opt_stream_append_inner(&mut opt_ref.dset, &f, err) {
                    Ok(o) => o,
                    Err(st) => return st,
                };
                put_var(out, u64::from(ord));
            }
            if ext_groups && gmask != 0 {
                let mut f = Vec::new();
                put_group_frame_vec(&mut f, a, gmask, wire_bin_meas, ext_mode);
                let ord = match opt_stream_append_inner(&mut opt_ref.group, &f, err) {
                    Ok(o) => o,
                    Err(st) => return st,
                };
                put_var(out, u64::from(ord));
            }
        } else if a.shape.ndsets > 0 {
            for d in 0..u32::from(a.shape.ndsets) {
                put_one_dset_vec(out, a, d);
            }
        }
        SiftStatus::Ok
    }
}

/// FFI entrypoint for `sift_scube_write_ex`.
///
/// # Safety
/// `out` and `a` must be valid; `opt` may be null.
pub unsafe fn sift_rs_f2a_scube_write_ex(
    out: *mut c_void,
    a: *const SiftScopeCubeAccC,
    opt: *mut SiftOptWritersC,
    top2_min_rows: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut buf = Vec::new();
    // SAFETY: `a` is valid.
    crate::try_status!(unsafe { scube_write_ex_vec(&mut buf, &*a, opt, top2_min_rows, err) });
    // SAFETY: appends to `StringInfo`.
    unsafe { si_append(out, &buf, err) }
}

/// FFI entrypoint for `sift_scube_write_opt`.
///
/// # Safety
/// `out` and `a` must be valid; `opt` may be null.
pub unsafe fn sift_rs_f2a_scube_write_opt(
    out: *mut c_void,
    a: *const SiftScopeCubeAccC,
    opt: *mut SiftOptWritersC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `sift_rs_f2a_scube_write_ex`.
    unsafe { sift_rs_f2a_scube_write_ex(out, a, opt, SIFT_EXT_TOP2_MIN_ROWS, err) }
}

/// FFI entrypoint for `sift_scube_write`.
///
/// # Safety
/// `out` and `a` must be valid.
pub unsafe fn sift_rs_f2a_scube_write(
    out: *mut c_void,
    a: *const SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `sift_rs_f2a_scube_write_ex`.
    unsafe { sift_rs_f2a_scube_write_ex(out, a, ptr::null_mut(), 2, err) }
}

pub(crate) mod dump;
pub(crate) mod read;

pub use dump::*;
pub use read::*;

pub(crate) use dump::scube_read_slice;
pub(crate) use read::{scube_read_ext_inner, scube_read_header_inner};
