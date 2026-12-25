//! Live C-ABI cutover replacing `src/col/f2/preagg/v2_add.c`, backed by
//! `sift-f2-preagg`.

use crate::f2c_preagg_derived_ffi::inline_compat::pg_memctx_switch as MemoryContextSwitchTo;
use crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_f2c_limit_preagg_off_max;
use crate::f2c_preagg_derived_ffi::preagg_api::stream_img::sift_preagg_v2_cube_granule;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::format::SIFT_PDIM_DICT32;
use sift_abi::format::SIFT_PDIM_IMAGE32;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_preagg::wire::{
    SIFT_PCUBE_ELEMENTS, SIFT_PDIST_INLINE_U32, SIFT_PDIST_OVERFLOW, SIFT_PGRP_DIST_OVERFLOW,
};
use sift_host::SiftError;

use crate::c_host::sift_host_free;
use crate::f2_derived_compact_ffi::preagg_types::{
    SiftPreaggCubeDesc, SiftPreaggDistRef, SiftPreaggGroupHdr,
};
use crate::f2_derived_compact_ffi::{SiftPartBuf, part_buf_append, part_buf_free};
use crate::f2c_preagg_derived_ffi::preagg_distinct::SiftDictEnc;
use crate::f2c_preagg_derived_ffi::preagg_distinct_write::sift_preagg_distinct_remap;
use crate::f2c_preagg_derived_ffi::preagg_plan::SiftColIn;
use crate::f2c_preagg_derived_ffi::preagg_sketch::SiftPreaggSketchRef;
use crate::f2c_preagg_derived_ffi::preagg_soa_pack::SiftPreaggSketchSpec;
use crate::ffi_guard;

use super::preagg_v2_stage::{
    CPreaggBudget, CPreaggBuild, build_cube_bytes, build_granule_cells_impl, build_seal_impl,
    sift_preagg_build_fits, stage_run_impl,
};
use super::preagg_v2_wire::align8;
use super::{pg_alloc_cur, pg_alloc_in};

const SIFT_PAG_BUDGET_PERCENT: u64 = 4;
const SIFT_PAG_EXPLICIT_PCT: u64 = 50;
const SIFT_PAG_EXPLICIT_SLACK: u64 = 16 << 20;
const SIFT_PAG_AGG_CAP: u64 = 64 << 20;
use crate::f2c_preagg_derived_ffi::host_try::host_try_unit;
use crate::f2c_preagg_derived_ffi::preagg_api::engine_v2::sift_preagg_v2_finish_ng;

unsafe extern "C" {

    fn MemoryContextReset(cx: *mut c_void);
}

#[inline]
unsafe fn sift_r3_memctx_switch(cx: *mut c_void) -> *mut c_void {
    // SAFETY: PG MemoryContextSwitchTo.
    unsafe { MemoryContextSwitchTo(cx) }
}

#[inline]
unsafe fn sift_r3_f2pc_memctx_reset(cx: *mut c_void) {
    // SAFETY: PG MemoryContextReset.
    unsafe { MemoryContextReset(cx) }
}

#[allow(clippy::too_many_arguments)]
#[inline]
unsafe fn sift_r3_preagg_v2_cube_granule_try(
    cd: *const SiftPreaggCubeDesc,
    sketches: *const SiftPreaggSketchSpec,
    cols: *const SiftColIn,
    ncols: c_int,
    nrows: c_int,
    dicts: *const *const SiftDictEnc,
    selected: *const bool,
    plan: *const c_void,
    budget: *mut CPreaggBudget,
    cells: *mut SiftPartBuf,
    dist: *mut SiftPartBuf,
    ncells_out: *mut u32,
    cflags_out: *mut u8,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zero-Drop closure inside `SIFT_HOST_TRY`.
    unsafe {
        *ok_out = false;
        host_try_unit(err, || {
            *ok_out = sift_preagg_v2_cube_granule(
                cd,
                sketches,
                cols,
                ncols,
                nrows,
                dicts,
                selected,
                plan.cast(),
                budget,
                cells,
                dist,
                ncells_out,
                cflags_out,
            );
        })
    }
}

#[inline]
pub(crate) fn budget_add_granule(b: &mut CPreaggBudget, bytes: u64, nrows: u32, ncols: c_int) {
    b.data += bytes.max(u64::from(nrows) * 8);
    b.elem_data += bytes.max(u64::from(nrows) * (ncols.max(1) as u64) * 4);
}

#[inline]
pub(crate) fn budget_fits(b: &CPreaggBudget, elements: bool, bytes: u64) -> bool {
    let data = if elements {
        b.data.max(b.elem_data)
    } else {
        b.data
    };
    b.used[usize::from(elements)] + bytes <= data / 100 * SIFT_PAG_BUDGET_PERCENT + b.slack
        && b.used[0] + b.used[1] + b.used_exempt + bytes <= SIFT_PAG_AGG_CAP
}

#[inline]
pub(crate) fn budget_exempt_fits(b: &CPreaggBudget, add_bytes: u64) -> bool {
    let mut cap = SIFT_PAG_EXPLICIT_SLACK
        .max(b.data / 100 * SIFT_PAG_EXPLICIT_PCT)
        .min(SIFT_PAG_AGG_CAP);
    if b.cap != 0 {
        cap = cap.min(b.cap);
    }
    b.used_exempt + add_bytes <= cap
}

#[inline]
pub(crate) fn budget_use(b: &mut CPreaggBudget, exempt: bool, elements: bool, bytes: u64) {
    if exempt {
        b.used_exempt += bytes;
    } else {
        b.used[usize::from(elements)] += bytes;
    }
}

#[inline]
pub(crate) fn sketch_ref_ptr(
    cd: &SiftPreaggCubeDesc,
    grp: *mut u8,
    j: usize,
) -> *mut SiftPreaggSketchRef {
    let nd = cd.cell_ndist() as usize;
    let sk_off = (cd.cell_size() as usize)
        - (nd + usize::from(cd.nsketches)) * size_of::<SiftPreaggSketchRef>();
    // SAFETY: `sk_off + j * 8` lies within the AoS cell at `grp`.
    unsafe { grp.add(sk_off).cast::<SiftPreaggSketchRef>().add(j) }
}

#[inline]
pub(crate) fn dist_ref_ptr(
    cd: &SiftPreaggCubeDesc,
    grp: *mut u8,
    slot: usize,
) -> *mut SiftPreaggDistRef {
    let nd = cd.cell_ndist() as usize;
    let d_off = (cd.cell_size() as usize) - nd * size_of::<SiftPreaggDistRef>();
    // SAFETY: `d_off + slot * 8` lies within the AoS cell at `grp`.
    unsafe { grp.add(d_off).cast::<SiftPreaggDistRef>().add(slot) }
}

fn grow_impl(b: &mut CPreaggBuild, mut new_ng: u32) -> Result<(), SiftError> {
    if new_ng <= b.ng {
        return Ok(());
    }
    if b.ng <= u32::MAX / 2 {
        new_ng = new_ng.max(b.ng * 2);
    }
    let old_n = (b.ng as usize) + 1;
    let new_n = (new_ng as usize) + 1;
    let nc = b.plan.ncubes.max(0) as usize;
    for k in 0..nc {
        let nf = pg_alloc_in(b.cx, new_n * size_of::<u32>(), false)?.cast::<u32>();
        if !b.first[k].is_null() {
            // SAFETY: `b.first[k]` holds `old_n` entries.
            unsafe {
                ptr::copy_nonoverlapping(b.first[k], nf, old_n);
                sift_host_free(b.first[k].cast());
            }
        }
        for g in old_n..new_n {
            // SAFETY: `g < new_n` within `nf`.
            unsafe { nf.add(g).write(b.ncells[k]) };
        }
        b.first[k] = nf;
        if !b.staged_at[k].is_null() {
            let ns = pg_alloc_in(b.cx, new_n * size_of::<u64>(), true)?.cast::<u64>();
            // SAFETY: `b.staged_at[k]` holds `old_n` entries.
            unsafe {
                ptr::copy_nonoverlapping(b.staged_at[k], ns, old_n);
                sift_host_free(b.staged_at[k].cast());
            }
            b.staged_at[k] = ns;
        }
    }
    b.ng = new_ng;
    Ok(())
}

fn sort_cells_by_key(cells: &mut [u8], n: usize, csize: usize) {
    super::lookup_raw_map::sort_cells_vec(cells, n, csize);
}

/* ---- Direct Non-Throwing Exports ---- */

/// Returns `b->cube_elems` pointer or null.
///
/// # Safety
/// `b` may be null or a valid `CPreaggBuild`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_v2_cube_elems(b: *const CPreaggBuild) -> *const u64 {
    // SAFETY: `b` is null or valid.
    unsafe { b.as_ref() }.map_or(ptr::null(), |bld| bld.cube_elems.as_ptr())
}

/// Returns `b->member_rows` or 0.
///
/// # Safety
/// `b` may be null or a valid `CPreaggBuild`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_v2_member_rows(b: *const CPreaggBuild) -> u64 {
    // SAFETY: `b` is null or valid.
    unsafe { b.as_ref() }.map_or(0, |bld| bld.member_rows)
}

/// Finalizes all `b->ng` granules of a build.
///
/// # Safety
/// `b` and `len` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_v2_finish(b: *mut CPreaggBuild, len: *mut u64) -> *mut c_void {
    // SAFETY: delegates to `sift_preagg_v2_finish_ng` (C trampoline).
    unsafe { sift_preagg_v2_finish_ng(b, (*b).ng, len) }
}

/* ---- SIFT_RS_CALL Entrypoints ---- */

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_preagg_v2_grow`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_v2_grow(
    b: *mut CPreaggBuild,
    new_ng: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `b` is valid.
        grow_impl(unsafe { &mut *b }, new_ng)
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_preagg_v2_skip_granule`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_v2_skip_granule(
    b: *mut CPreaggBuild,
    g: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `b` is valid.
        let bld = unsafe { &mut *b };
        grow_impl(bld, g + 1)?;
        let nc = bld.plan.ncubes.max(0) as usize;
        for k in 0..nc {
            // SAFETY: `g + 1 <= bld.ng`.
            unsafe { bld.first[k].add((g + 1) as usize).write(bld.ncells[k]) };
        }
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_preagg_v2_add_selected`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_v2_add_selected(
    b: *mut CPreaggBuild,
    g: u32,
    cols: *const SiftColIn,
    nrows: c_int,
    dicts: *const *const SiftDictEnc,
    selected: *const bool,
    granule_bytes: u64,
    out_all: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `b` is valid.
        let bld = unsafe { &mut *b };
        // SAFETY: non-throwing GUC limit getter.
        let off_max = unsafe { sift_f2c_limit_preagg_off_max() };
        let dir_bytes = align8((u64::from(bld.ng) + 1) * 4);
        let nc = bld.plan.ncubes.max(0) as usize;
        let mut used_all = 32u64 + (nc as u64) * (152 + dir_bytes) + bld.dist.len;
        let mut all = true;
        build_seal_impl(bld, g)?;
        // SAFETY: switches to `bld.gcx`.
        let old = unsafe { sift_r3_memctx_switch(bld.gcx) };
        let res = (|| -> Result<(), SiftError> {
            // SAFETY: `bld.budget` is valid.
            budget_add_granule(
                unsafe { &mut *bld.budget },
                granule_bytes,
                nrows.max(0) as u32,
                bld.plan.ncols,
            );
            if selected.is_null() {
                bld.member_rows += nrows.max(0) as u64;
            } else {
                // SAFETY: `selected` holds `nrows` entries.
                let sel = unsafe { slice::from_raw_parts(selected, nrows.max(0) as usize) };
                bld.member_rows += sel.iter().filter(|&&v| v).count() as u64;
            }
            for k in 0..nc {
                used_all += build_cube_bytes(bld, k) + u64::from(bld.plan.cube[k].nsketches) * 8;
            }
            for k in 0..nc {
                let mut cells = SiftPartBuf {
                    data: ptr::null_mut(),
                    len: 0,
                    cap: 0,
                };
                let mut dist = SiftPartBuf {
                    data: ptr::null_mut(),
                    len: 0,
                    cap: 0,
                };
                let mut ncells = 0u32;
                let mut cflags = 0u8;
                let elements = (bld.plan.cube[k].flags & SIFT_PCUBE_ELEMENTS) != 0;
                let exempt = ((bld.plan.exempt >> k) & 1) != 0;
                let min_bytes = if nrows > 0 {
                    u64::from(bld.plan.cube[k].cell_size())
                } else {
                    0
                };
                // SAFETY: `bld.budget` is valid.
                let b_ref = unsafe { &*bld.budget };
                let mut ok = if exempt {
                    budget_exempt_fits(b_ref, min_bytes)
                } else {
                    budget_fits(b_ref, elements, min_bytes)
                };
                if ok {
                    let mut gran_ok = false;
                    crate::guard::host_try(|eb| {
                        // SAFETY: wraps `sift_preagg_v2_cube_granule` in `SIFT_HOST_TRY`.
                        unsafe {
                            sift_r3_preagg_v2_cube_granule_try(
                                &bld.plan.cube[k],
                                bld.plan.sketches[k].as_ptr(),
                                cols,
                                bld.plan.ncols,
                                nrows,
                                dicts,
                                selected,
                                (&raw const bld.plan).cast(),
                                bld.budget,
                                &mut cells,
                                &mut dist,
                                &mut ncells,
                                &mut cflags,
                                &mut gran_ok,
                                eb,
                            )
                        }
                    })?;
                    // SAFETY: `bld.budget` is valid.
                    let b_ref2 = unsafe { &*bld.budget };
                    ok = gran_ok
                        && u64::from(bld.ncells[k]) + u64::from(ncells) <= u64::from(u32::MAX)
                        && bld.dist.len + dist.len <= off_max
                        && used_all + cells.len + dist.len <= SIFT_PAG_AGG_CAP
                        && if exempt {
                            budget_exempt_fits(b_ref2, cells.len + dist.len)
                        } else {
                            budget_fits(b_ref2, elements, cells.len + dist.len)
                        };
                }
                if ok {
                    let mut dir_off = 32u64 + (nc as u64) * 152;
                    for j in 0..(nc.saturating_sub(1)) {
                        dir_off += dir_bytes
                            + u64::from(bld.plan.cube[j].nsketches) * 8
                            + if j == k {
                                cells.len
                            } else {
                                build_cube_bytes(bld, j)
                            };
                    }
                    if k + 1 < nc {
                        dir_off += build_cube_bytes(bld, k);
                    }
                    ok = dir_off <= off_max
                        && used_all + cells.len + dist.len <= u64::from(u32::MAX);
                }
                // SAFETY: `g <= bld.ng` within `bld.first[k]`.
                unsafe { bld.first[k].add(g as usize).write(bld.ncells[k]) };
                if ok {
                    let cd = &bld.plan.cube[k];
                    let csize = cd.cell_size() as usize;
                    let nd = cd.cell_ndist() as usize;
                    for i in 0..(ncells as usize) {
                        // SAFETY: `i * csize` inside `cells.data`.
                        let grp_ptr = unsafe { cells.data.add(i * csize) };
                        // SAFETY: aligned cell header.
                        let grp = unsafe { &*grp_ptr.cast::<SiftPreaggGroupHdr>() };
                        let skip_elem = (cd.flags & SIFT_PCUBE_ELEMENTS) != 0
                            && cd.ndims > 1
                            && (grp.dim_null_mask & (1u16 << (cd.ndims - 1))) != 0;
                        if !skip_elem {
                            bld.cube_elems[k] += grp.row_count;
                        }
                        for j in 0..usize::from(cd.nsketches) {
                            // SAFETY: `j < cd.nsketches`.
                            let r = unsafe { &mut *sketch_ref_ptr(cd, grp_ptr, j) };
                            if r.len != 0 {
                                r.off += bld.dist.len as u32;
                            }
                        }
                        for slot in 0..nd {
                            // SAFETY: `slot < nd`.
                            let r = unsafe { &mut *dist_ref_ptr(cd, grp_ptr, slot) };
                            if r.len != 0 {
                                r.off += bld.dist.len as u32;
                            }
                        }
                    }
                    // SAFETY: switches to `bld.cx` for persistent append, then back to `bld.gcx`.
                    unsafe {
                        let _ = sift_r3_memctx_switch(bld.cx);
                        if cells.len > 0 {
                            let _ = part_buf_append(
                                &mut bld.cells[k],
                                slice::from_raw_parts(cells.data, cells.len as usize),
                            );
                        }
                        if dist.len > 0 {
                            let _ = part_buf_append(
                                &mut bld.dist,
                                slice::from_raw_parts(dist.data, dist.len as usize),
                            );
                        }
                        let _ = sift_r3_memctx_switch(bld.gcx);
                    }
                    bld.ncells[k] += ncells;
                    // SAFETY: `bld.budget` is valid.
                    budget_use(
                        unsafe { &mut *bld.budget },
                        exempt,
                        elements,
                        cells.len + dist.len,
                    );
                    used_all += cells.len + dist.len;
                    bld.cube_flags[k] |= cflags;
                }
                all &= ok;
                // SAFETY: resets granule scratch context.
                unsafe { sift_r3_f2pc_memctx_reset(bld.gcx) };
            }
            Ok(())
        })();
        // SAFETY: restores caller MemoryContext.
        unsafe {
            let _ = sift_r3_memctx_switch(old);
        }
        res?;
        for k in 0..nc {
            // SAFETY: `g + 1 <= bld.ng`.
            unsafe { bld.first[k].add((g + 1) as usize).write(bld.ncells[k]) };
        }
        // SAFETY: `out_all` is writable.
        unsafe { out_all.write(all) };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_preagg_v2_remap_images`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_v2_remap_images(
    b: *mut CPreaggBuild,
    ng: u32,
    dicts: *const *const SiftDictEnc,
    ndicts: c_int,
    out_fits: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `b` is valid.
        let bld = unsafe { &mut *b };
        let nc = bld.plan.ncubes.max(0) as usize;
        let mut dist = SiftPartBuf {
            data: ptr::null_mut(),
            len: 0,
            cap: 0,
        };
        // SAFETY: `bld.budget` is valid.
        let mut budget = unsafe { *bld.budget };
        let mut cells_bytes = 0u64;
        for k in 0..nc {
            cells_bytes += build_cube_bytes(bld, k);
        }
        let dist_cap = SIFT_PAG_AGG_CAP.saturating_sub(cells_bytes);
        let mut fits = true;
        let nd_u = ndicts.max(0) as usize;
        for k in 0..nc {
            if !fits {
                break;
            }
            let cd = bld.plan.cube[k];
            let csize = cd.cell_size() as usize;
            let nd_slots = cd.cell_ndist() as usize;
            let mut staged = SiftPartBuf {
                data: ptr::null_mut(),
                len: 0,
                cap: 0,
            };
            let mut scratch = SiftPartBuf {
                data: ptr::null_mut(),
                len: 0,
                cap: 0,
            };
            let at = if bld.sealed > 0 {
                pg_alloc_cur(((bld.ng as usize) + 1) * size_of::<u64>(), true)?.cast::<u64>()
            } else {
                ptr::null_mut()
            };
            for g in 0..ng {
                // SAFETY: `g + 1 <= ng` within `bld.first[k]`.
                let n =
                    unsafe { *bld.first[k].add((g + 1) as usize) - *bld.first[k].add(g as usize) };
                if n > 0 {
                    let cells_ptr = build_granule_cells_impl(bld, k, g, &mut scratch)?;
                    for i in 0..(n as usize) {
                        // SAFETY: `i * csize` inside `cells_ptr`.
                        let grp_ptr = unsafe { cells_ptr.add(i * csize) };
                        // SAFETY: aligned cell header.
                        let grp = unsafe { &mut *grp_ptr.cast::<SiftPreaggGroupHdr>() };
                        if grp.row_count != 0 {
                            for d in 0..usize::from(cd.ndims) {
                                let leaf = usize::from(cd.dim_leaf[d]);
                                let is_dict = cd.dim_kind[d] == SIFT_PDIM_DICT32
                                    || cd.dim_kind[d] == SIFT_PDIM_IMAGE32;
                                if is_dict && leaf < nd_u && (grp.dim_null_mask & (1u16 << d)) == 0
                                {
                                    // SAFETY: `leaf < ndicts` and `dp` is null or valid.
                                    let dict_opt = unsafe { (*dicts.add(leaf)).as_ref() };
                                    if let Some(dict) = dict_opt
                                        && !dict.row_codes.is_null()
                                    {
                                        // SAFETY: `grp.keys[d]` is a valid code in `dict.row_codes`.
                                        grp.keys[d] = i64::from(unsafe {
                                            *dict.row_codes.add(grp.keys[d] as usize)
                                        });
                                    }
                                }
                            }
                        }
                        for s in 0..usize::from(cd.nsketches) {
                            // SAFETY: `s < cd.nsketches`.
                            let r = unsafe { &mut *sketch_ref_ptr(&cd, grp_ptr, s) };
                            if r.len > 0 {
                                // SAFETY: `r.off + r.len <= bld.dist.len`.
                                let slice_b = unsafe {
                                    slice::from_raw_parts(
                                        bld.dist.data.add(r.off as usize),
                                        r.len as usize,
                                    )
                                };
                                // SAFETY: `dist` is valid.
                                let _ = unsafe { part_buf_append(&mut dist, slice_b) };
                                r.off = (dist.len - u64::from(r.len)) as u32;
                            }
                        }
                        for slot in 0..nd_slots {
                            let d_idx = if cd.bin_meas != 0 { slot / 6 } else { slot };
                            let leaf = usize::from(cd.dist_leaf[d_idx]);
                            let dp = if leaf < nd_u {
                                // SAFETY: `leaf < ndicts`.
                                unsafe { *dicts.add(leaf) }
                            } else {
                                ptr::null()
                            };
                            // SAFETY: `slot < nd_slots`.
                            let r = unsafe { &mut *dist_ref_ptr(&cd, grp_ptr, slot) };
                            let bytes_ptr = if bld.dist.data.is_null() {
                                ptr::null()
                            } else {
                                // SAFETY: `bld.dist.data` valid when non-null.
                                unsafe { bld.dist.data.add(r.off as usize).cast_const() }
                            };
                            // SAFETY: `dp` is null or valid.
                            let dict_opt = unsafe { dp.as_ref() };
                            if (r.mode == SIFT_PDIST_INLINE_U32 || r.len != 0)
                                && let Some(dict) = dict_opt
                                && !dict.row_codes.is_null()
                            {
                                // SAFETY: pure Rust helper.
                                *r = unsafe {
                                    sift_preagg_distinct_remap(&mut dist, r, bytes_ptr, dp)
                                };
                                if r.mode == SIFT_PDIST_OVERFLOW {
                                    grp.flags |= SIFT_PGRP_DIST_OVERFLOW;
                                }
                            } else if r.len != 0 {
                                r.off = dist.len as u32;
                                // SAFETY: `bytes_ptr` holds `r.len` readable bytes.
                                let _ = unsafe {
                                    part_buf_append(
                                        &mut dist,
                                        slice::from_raw_parts(bytes_ptr, usize::from(r.len)),
                                    )
                                };
                            }
                        }
                        if dist.len > dist_cap {
                            fits = false;
                            break;
                        }
                    }
                    if !fits {
                        break;
                    }
                    // SAFETY: `cells_ptr` holds `n * csize` bytes.
                    let cs = unsafe { slice::from_raw_parts_mut(cells_ptr, (n as usize) * csize) };
                    sort_cells_by_key(cs, n as usize, csize);
                    if g < bld.sealed {
                        stage_run_impl(bld.stage_alg, &mut staged, cs)?;
                    }
                }
                if g < bld.sealed && !at.is_null() {
                    // SAFETY: `g + 1 <= bld.ng`.
                    unsafe { at.add((g + 1) as usize).write(staged.len) };
                }
            }
            if fits && !at.is_null() {
                // SAFETY: replaces staged buffers.
                unsafe {
                    part_buf_free(&mut bld.staged[k]);
                    sift_host_free(bld.staged_at[k].cast());
                }
                bld.staged[k] = staged;
                bld.staged_at[k] = at;
            }
            // SAFETY: frees `scratch`.
            unsafe { part_buf_free(&mut scratch) };
        }
        budget.used_exempt = 0;
        fits = fits
            // SAFETY: pure Rust helper.
            && unsafe { sift_preagg_build_fits(bld, ng, &dist, -1, 0, 0) }
            && budget_exempt_fits(&budget, cells_bytes + dist.len);
        // SAFETY: frees old `bld.dist`.
        unsafe { part_buf_free(&mut bld.dist) };
        bld.dist = dist;
        // SAFETY: `out_fits` is writable.
        unsafe { out_fits.write(fits) };
        Ok(())
    })
}
