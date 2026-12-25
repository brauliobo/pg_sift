//! `ffi_guard!`-protected C-ABI exports backing stateful preagg relink/merge,
//! cube/range builder, dictionary sort/merge, and contrib-patch logic in
//! `src/col/f2/preagg/*.c` via `#![forbid(unsafe_code)]` `sift-f2-preagg::merge_plan`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_preagg::merge_plan::{
    RangeMeta, compose_dict_remap, compute_carried_slice_flags, compute_write_cube_plan,
    filter_selected_rows, is_gran_dv_clean, kway_merge_dict_order, plan_write_ranges,
    range_clean_in_plan, sort_dict_order, validate_col_lineage_granules,
};

use crate::f2_derived_compact_ffi::host_alloc_bytes;
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

use super::preagg_distinct::SiftDictEnc;

/// C-ABI mirror of `SiftPartDict` in `src/col/granule/granule.h` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPartDictC {
    pub col: u16,
    pub kind: u8,
    pub _pad0: u8,
    pub n: u32,
    pub off: *mut u32,
    pub bytes: *mut c_char,
    pub fsst: *mut c_void,
    pub zstd_ddict: *const c_void,
}

const _: () = assert!(size_of::<SiftPartDictC>() == 40);

/// C-ABI mirror of `SiftCompactLineageGran` in `src/col/f2/compact/lineage.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCompactLineageGranC {
    pub src_idx: u32,
    pub src_granule: u32,
    pub flags: u32,
    pub reserved: u32,
}

const _: () = assert!(size_of::<SiftCompactLineageGranC>() == 16);

/// C-ABI mirror of `SiftPreaggRange` in `src/col/f2/preagg/index_range.h` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggRangeC {
    pub first: u32,
    pub ngranules: u32,
    pub granule_rows: u32,
    pub flags: u32,
    pub format_flags: u32,
    pub _pad0: u32,
    pub rows: u64,
    pub len: u64,
    pub buffer_offset: u64,
}

const _: () = assert!(size_of::<SiftPreaggRangeC>() == 48);

/// C-ABI output for `sift_rs_preagg_write_cube_plan`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftWriteCubePlanC {
    pub batch_dv: bool,
    pub base_dict_ref: bool,
    pub need_dict_sec: bool,
    pub need_dv_sec: bool,
    pub out_ngranules: u32,
    pub extra_flags: u32,
}

/// C-ABI output for `sift_rs_preagg_plan_write_ranges`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftWriteRangesPlanC {
    pub whole_ngranules: u32,
    pub whole_flags: u32,
    pub complete: bool,
    pub part_partials: bool,
    pub should_merge: bool,
}

#[inline]
unsafe fn part_dict_entries(d: &SiftPartDictC) -> Vec<&[u8]> {
    let n = d.n as usize;
    if n == 0 || d.off.is_null() {
        return Vec::new();
    }
    // SAFETY: `d.off` holds `n + 1` offsets and `d.bytes` covers `d.off[n]` bytes.
    unsafe {
        let offs = opt_slice(d.off.cast_const(), n + 1);
        let total = offs[n] as usize;
        let bytes = opt_slice(d.bytes.cast::<u8>().cast_const(), total);
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let s = (offs[i] as usize).min(bytes.len());
            let e = (offs[i + 1] as usize).min(bytes.len());
            out.push(&bytes[s..e]);
        }
        out
    }
}

/// Evaluates `sift_merge_gran_dv_clean` in safe Rust.
///
/// # Safety
/// `out_clean` and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_merge_gran_dv_clean(
    rec_src_dv_gen: u64,
    rec_src_ndead: u32,
    gran_flags: u32,
    has_folded_entry: bool,
    folded_entry_flags: u16,
    out_clean: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out_clean` is writable.
        unsafe {
            *out_clean = is_gran_dv_clean(
                rec_src_dv_gen,
                rec_src_ndead,
                gran_flags,
                has_folded_entry.then_some(folded_entry_flags),
            );
        }
        Ok(())
    })
}

/// Validates column-lineage carry granules (`sift_merge_try_col_lineage_carry`).
///
/// # Safety
/// `grans` and `gran_att_bloom` cover `ng` elements; `out_ok`, `out_src_idx`, `err` valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_validate_col_lineage_grans(
    grans: *const SiftCompactLineageGranC,
    gran_att_bloom: *const u64,
    ng: u32,
    nsources: u32,
    spec_att_bloom: u64,
    out_ok: *mut bool,
    out_src_idx: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let n = ng as usize;
        // SAFETY: slices cover `n` elements; outputs writable.
        let (g_sl, b_sl, ok_p, si_p) = unsafe {
            (
                opt_slice(grans, n),
                opt_slice(gran_att_bloom, n),
                &mut *out_ok,
                &mut *out_src_idx,
            )
        };
        let src_idxs: Vec<u32> = g_sl.iter().map(|g| g.src_idx).collect();
        let src_grans: Vec<u32> = g_sl.iter().map(|g| g.src_granule).collect();
        let flags: Vec<u32> = g_sl.iter().map(|g| g.flags).collect();
        match validate_col_lineage_granules(
            &src_idxs,
            &src_grans,
            &flags,
            b_sl,
            nsources,
            spec_att_bloom,
        ) {
            Some(si) => {
                *ok_p = true;
                *si_p = si;
            }
            None => {
                *ok_p = false;
                *si_p = 0;
            }
        }
        Ok(())
    })
}

/// Safely composes two dictionary remap arrays (`out[k] = outer[inner[k]]`).
///
/// # Safety
/// `inner` covers `n_inner`, `outer` covers `n_outer`, `out` covers `n_inner`; `out_ok`, `err` valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_compose_dict_remap(
    inner: *const u32,
    n_inner: u32,
    outer: *const u32,
    n_outer: u32,
    out: *mut u32,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: slices match caller-provided lengths; `out_ok` writable.
        let (in_sl, out_sl, dst, ok_p) = unsafe {
            (
                opt_slice(inner, n_inner as usize),
                opt_slice(outer, n_outer as usize),
                opt_slice_mut(out, n_inner as usize),
                &mut *out_ok,
            )
        };
        match compose_dict_remap(in_sl, out_sl) {
            Some(composed) => {
                dst.copy_from_slice(&composed);
                *ok_p = true;
            }
            None => {
                *ok_p = false;
            }
        }
        Ok(())
    })
}

/// Checks if `[start, end)` is clean in `dirty_bits` (`range_clean_in_plan` in `build_index.c`).
///
/// # Safety
/// `dirty_bits` is null or covers `[0, end)`; `out_clean` and `err` are valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_range_clean_in_plan(
    dirty_bits: *const u64,
    start: u32,
    end: u32,
    out_clean: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let words = if dirty_bits.is_null() {
            None
        } else {
            let nwords = (end as usize).div_ceil(64);
            // SAFETY: `dirty_bits` covers `[0, end)` per caller contract.
            Some(unsafe { opt_slice(dirty_bits, nwords) })
        };
        // SAFETY: `out_clean` is writable.
        unsafe { *out_clean = range_clean_in_plan(words, start, end) };
        Ok(())
    })
}

/// Computes updated link flags for a carried slice (`emit_carried_slice` in `build_index.c`).
///
/// # Safety
/// `out_flags` and `err` are valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_carried_slice_flags(
    record_flags: u32,
    kept_flags: u32,
    kept_src_dv_gen: u64,
    out_flags: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out_flags` is writable.
        unsafe {
            *out_flags = compute_carried_slice_flags(record_flags, kept_flags, kept_src_dv_gen);
        }
        Ok(())
    })
}

/// Computes `write_cube` section & flag plan (`build_index.c`).
///
/// # Safety
/// `out_plan` and `err` are valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_preagg_write_cube_plan(
    granularity: u8,
    link_mode: u8,
    sec_tag: u16,
    has_sec_data: bool,
    partials_tag: u16,
    has_partials_data: bool,
    has_dict_leaves: bool,
    has_local_dicts: bool,
    has_remap: bool,
    has_dv: bool,
    has_lookup: bool,
    record_granule: u32,
    record_flags: u32,
    ng: u32,
    desc_ngranules: u32,
    out_plan: *mut SiftWriteCubePlanC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let p = compute_write_cube_plan(
            granularity,
            link_mode,
            sec_tag,
            has_sec_data,
            partials_tag,
            has_partials_data,
            has_dict_leaves,
            has_local_dicts,
            has_remap,
            has_dv,
            has_lookup,
            record_granule,
            record_flags,
            ng,
            desc_ngranules,
        );
        // SAFETY: `out_plan` is writable.
        unsafe {
            *out_plan = SiftWriteCubePlanC {
                batch_dv: p.batch_dv,
                base_dict_ref: p.base_dict_ref,
                need_dict_sec: p.need_dict_sec,
                need_dv_sec: p.need_dv_sec,
                out_ngranules: p.out_ngranules,
                extra_flags: p.extra_flags,
            };
        }
        Ok(())
    })
}

/// Computes the aggregate write/merge plan for `sift_preagg_write_ranges` (`build_write_ranges.c`).
///
/// # Safety
/// `ranges` covers `n` elements; `out_plan` and `err` are valid.
pub(crate) unsafe fn sift_rs_preagg_plan_write_ranges(
    granularity: u8,
    link_mode: u8,
    part_ngranules: u32,
    ranges: *const SiftPreaggRangeC,
    n: c_int,
    out_plan: *mut SiftWriteRangesPlanC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ranges` covers `n` elements; `out_plan` is writable.
        let (r_sl, op) = unsafe { (opt_slice(ranges, n.max(0) as usize), &mut *out_plan) };
        let metas: Vec<RangeMeta> = r_sl
            .iter()
            .map(|r| RangeMeta {
                flags: r.flags,
                len: r.len,
            })
            .collect();
        let p = plan_write_ranges(granularity, link_mode, part_ngranules, &metas);
        *op = SiftWriteRangesPlanC {
            whole_ngranules: p.whole_ngranules,
            whole_flags: p.whole_flags,
            complete: p.complete,
            part_partials: p.part_partials,
            should_merge: p.should_merge,
        };
        Ok(())
    })
}

/// Filters `diff_buf[..ndiff]` against optional `selected[..max_row]` (`build_index_cd.c`).
///
/// # Safety
/// `diff_buf` and `out_rows` cover `ndiff` elements; `selected` null or covers `sel_len`; `out_n`, `err` valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_filter_selected_rows(
    selected: *const bool,
    sel_len: u32,
    diff_buf: *const u16,
    ndiff: u16,
    out_rows: *mut u16,
    out_n: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nd = usize::from(ndiff);
        // SAFETY: slices match caller-provided counts.
        let (sel, diff, dst, on) = unsafe {
            let s = (!selected.is_null()).then(|| opt_slice(selected, sel_len as usize));
            (
                s,
                opt_slice(diff_buf, nd),
                opt_slice_mut(out_rows, nd),
                &mut *out_n,
            )
        };
        let kept = filter_selected_rows(sel, diff);
        let n = kept.len().min(dst.len());
        dst[..n].copy_from_slice(&kept[..n]);
        *on = n as u16;
        Ok(())
    })
}

/// Allocates and populates a PG-owned `SiftDictEnc` from unique byte slices and a code remap.
///
/// # Safety
/// Must be called on a PG thread with an active memory context; returned pointers borrow `unique`.
unsafe fn alloc_dict_enc(unique: &[&[u8]], remap: &[u32]) -> *mut SiftDictEnc {
    let n_uniq = unique.len();
    let n_tot = remap.len();
    // SAFETY: allocating `SiftDictEnc` and its pointer/len/remap arrays in active PG context.
    unsafe {
        let enc = host_alloc_bytes(size_of::<SiftDictEnc>(), true).cast::<SiftDictEnc>();
        let p_arr = host_alloc_bytes(n_uniq.max(1) * size_of::<*const c_char>(), false)
            .cast::<*const c_char>();
        let len_arr = host_alloc_bytes(n_uniq.max(1) * size_of::<u32>(), false).cast::<u32>();
        let rc_arr = host_alloc_bytes(n_tot.max(1) * size_of::<u32>(), false).cast::<u32>();
        let p_sl = opt_slice_mut(p_arr, n_uniq);
        let l_sl = opt_slice_mut(len_arr, n_uniq);
        let rc_sl = opt_slice_mut(rc_arr, n_tot);
        for (i, s) in unique.iter().enumerate() {
            p_sl[i] = s.as_ptr().cast::<c_char>();
            l_sl[i] = s.len() as u32;
        }
        rc_sl.copy_from_slice(remap);
        *enc = SiftDictEnc {
            n: n_uniq as u32,
            p: p_arr,
            len: len_arr,
            row_codes: rc_arr,
            nrows: n_tot as c_int,
        };
        enc
    }
}

/// Sorts and deduplicates a `SiftPartDict` into a PG-allocated `SiftDictEnc`
/// (`sift_preagg_sort_dictionary` in `merge.c`).
///
/// # Safety
/// `source`, `out`, `out_ok`, `err` are valid; active PG memory context.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_sort_dictionary(
    source: *const SiftPartDictC,
    max_dict: u32,
    out: *mut *mut SiftDictEnc,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out` and `out_ok` are writable; `source` is valid.
        let (out_slot, ok_p) = unsafe { (&mut *out, &mut *out_ok) };
        *out_slot = core::ptr::null_mut();
        // SAFETY: `source` is valid per caller contract.
        let Some(sr) = (unsafe { source.as_ref() }) else {
            *ok_p = true;
            return Ok(());
        };
        if sr.n == 0 {
            *ok_p = true;
            return Ok(());
        }
        // SAFETY: `sr` holds valid dictionary arrays.
        let entries = unsafe { part_dict_entries(sr) };
        let Some((unique_idx, remap)) = sort_dict_order(&entries, max_dict as usize) else {
            *ok_p = false;
            return Ok(());
        };
        let unique: Vec<&[u8]> = unique_idx.iter().map(|&idx| entries[idx]).collect();
        // SAFETY: active PG memory context; `unique` points into `sr.bytes`.
        *out_slot = unsafe { alloc_dict_enc(&unique, &remap) };
        *ok_p = true;
        Ok(())
    })
}

/// K-way merges `n` sorted `SiftPartDict`s into a PG-allocated `SiftDictEnc`
/// (`sift_preagg_merge_dictionary` in `merge.c`).
///
/// # Safety
/// `sources` covers `n` valid pointers; `out`, `out_ok`, `err` valid; active PG memory context.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_merge_dictionary(
    sources: *const *const SiftPartDictC,
    n: c_int,
    max_dict: u32,
    out: *mut *mut SiftDictEnc,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out`, `out_ok`, and `sources[..n]` are valid per caller contract.
        let (src_ptrs, out_slot, ok_p) = unsafe {
            (
                opt_slice(sources, n.max(0) as usize),
                &mut *out,
                &mut *out_ok,
            )
        };
        *out_slot = core::ptr::null_mut();
        let mut all_entries: Vec<Vec<&[u8]>> = Vec::with_capacity(src_ptrs.len());
        for &sp in src_ptrs {
            // SAFETY: each non-null pointer is a valid `SiftPartDict`.
            if let Some(d) = unsafe { sp.as_ref() } {
                // SAFETY: `d` holds valid dictionary arrays.
                all_entries.push(unsafe { part_dict_entries(d) });
            } else {
                all_entries.push(Vec::new());
            }
        }
        let Some((unique_idx, remap)) = kway_merge_dict_order(&all_entries, max_dict as usize)
        else {
            *ok_p = false;
            return Ok(());
        };
        if unique_idx.is_empty() {
            *ok_p = true;
            return Ok(());
        }
        let unique: Vec<&[u8]> = unique_idx
            .iter()
            .map(|&(p_idx, code)| all_entries[p_idx][code])
            .collect();
        // SAFETY: active PG memory context; `unique` points into `sources[*].bytes`.
        *out_slot = unsafe { alloc_dict_enc(&unique, &remap) };
        *ok_p = true;
        Ok(())
    })
}
