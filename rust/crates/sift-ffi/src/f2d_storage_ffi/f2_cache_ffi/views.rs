//! Plan-snapshot card, scope-map, and preagg view accessors
//! (replaces `src/host_pg/f2_cache_pg_views.c`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::err_from_buf;
use crate::f2d_storage_ffi::f2_tail_ffi::prims::sift_f2s3_tail_mcxt_alloc_in_try;
use crate::f2e_f2agg_ffi::f2_root_ffi::sift_f2rs_scope_ord_position;
use crate::guard::run_ffi;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::{
    CPlanCardPart, CSiftPlanSnapshot, sift_f2s3_cache_preagg_get, sift_f2s3_cache_preagg_put_try,
    sift_f2s3_cache_preagg_set_cov, sift_f2s3_cache_scope_map_read,
    sift_f2s3_cache_scope_map_sizeof, sift_f2s3_cache_scope_map_write, sift_f2s3_cache_step_visit,
    sift_plan_card_replace, sift_plan_snapshot_account,
};

unsafe fn scope_position(s: &CSiftPlanSnapshot, ord: c_int) -> c_int {
    let mut steps = 0u64;
    // SAFETY: `s.scopes` holds `s.nscopes` sorted scope refs.
    let pos = unsafe { sift_f2rs_scope_ord_position(s.scopes.cast(), s.nscopes, ord, &mut steps) };
    // SAFETY: records testing step counter.
    unsafe { sift_f2s3_cache_step_visit(7, steps) };
    pos
}

/// # Safety
/// `snap` must be a valid `SiftPlanSnapshot`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_card_built(
    snap: *const CSiftPlanSnapshot,
    schema_hash: u32,
) -> bool {
    // SAFETY: `snap` is valid.
    let s = unsafe { &*snap };
    s.card_built && s.card_schema_hash == schema_hash
}

/// # Safety
/// `snap` must be a valid `SiftPlanSnapshot`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_card_get(snap: *const CSiftPlanSnapshot) -> *const c_void {
    // SAFETY: `snap` is valid.
    unsafe { (*snap).card_view }
}

/// # Safety
/// `snap` is valid; `sampled` holds `nsampled` entries when `nsampled > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_card_put(
    snap: *const CSiftPlanSnapshot,
    view: *mut c_void,
    card_cx: *mut c_void,
    schema_hash: u32,
    sampled: *const CPlanCardPart,
    nsampled: c_int,
) {
    let s = snap.cast_mut();
    // SAFETY: mutates snapshot's cached card view.
    unsafe {
        sift_plan_card_replace(s, card_cx);
        let sr = &mut *s;
        sr.card_view = view;
        sr.card_built = true;
        sr.card_schema_hash = schema_hash;
        sr.card_version = sr.manifest_version;
        sr.card_live_rows = sr.total_rows.saturating_sub(sr.total_dead);
        let mut nparts = 0u32;
        for i in 0..usize::try_from(sr.npartitions).unwrap_or(0) {
            nparts += (*sr.partlists.add(i)).nparts.max(0) as u32;
        }
        sr.card_nparts = nparts;
        let ns = nsampled.clamp(0, sr.card_sampled.len() as c_int) as usize;
        sr.card_nsampled = ns as c_int;
        if ns > 0 && !sampled.is_null() {
            ptr::copy_nonoverlapping(sampled, sr.card_sampled.as_mut_ptr(), ns);
        }
        sift_plan_snapshot_account(s);
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_plan_scope_map_get`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_scope_map_get(
    snap: *const CSiftPlanSnapshot,
    ord: c_int,
    meta_gen: u64,
    schema_hash: *mut u32,
    out: *mut c_void,
    dims_out: *mut c_void,
    has_base_bins_out: *mut bool,
    base_bins_out: *mut c_void,
) -> bool {
    // SAFETY: testing phase counter (`plan_scope_map_get_visits`).
    unsafe { sift_f2s3_cache_step_visit(4, 1) };
    // SAFETY: `snap` is valid.
    let s = unsafe { &*snap };
    if s.scope_maps.is_null() {
        return false;
    }
    let i = unsafe { scope_position(s, ord) };
    if i < 0 {
        return false;
    }
    // SAFETY: `i < s.nscope_maps`.
    let elem_sz = unsafe { sift_f2s3_cache_scope_map_sizeof() };
    let m = unsafe { s.scope_maps.cast::<u8>().add((i as usize) * elem_sz).cast() };
    // SAFETY: reads `SiftPlanScopeMap` fields via thin C leaf.
    unsafe {
        sift_f2s3_cache_scope_map_read(
            m,
            ord,
            meta_gen,
            schema_hash,
            out,
            dims_out,
            has_base_bins_out,
            base_bins_out,
        )
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_plan_scope_map_put`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_scope_map_put(
    snap: *const CSiftPlanSnapshot,
    ord: c_int,
    meta_gen: u64,
    schema_hash: u32,
    maps: *const c_void,
    dims: *const c_void,
    has_base_bins: bool,
    base_bins: *const c_void,
) {
    // SAFETY: testing phase counter (`plan_scope_map_put_visits`).
    unsafe { sift_f2s3_cache_step_visit(5, 1) };
    let s = snap.cast_mut();
    // SAFETY: `s` is valid.
    let sr = unsafe { &mut *s };
    let n = if sr.nscopes > 0 {
        sr.nscopes
    } else if ord == 0 {
        1
    } else {
        0
    };
    if n <= 0 {
        return;
    }
    let elem_sz = unsafe { sift_f2s3_cache_scope_map_sizeof() };
    if sr.scope_maps.is_null() {
        // SAFETY: allocates in `sr.cx` under `pg_rs_call`.
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                run_ffi(eb, || {
                    let mut p = ptr::null_mut();
                    let mut ceb = SiftErrBuf::zeroed();
                    let st = sift_f2s3_tail_mcxt_alloc_in_try(
                        sr.cx,
                        (n as usize) * elem_sz,
                        true,
                        &mut p,
                        &mut ceb,
                    );
                    if st != SiftStatus::Ok {
                        return Err(err_from_buf(st, &ceb));
                    }
                    sr.scope_maps = p;
                    sr.nscope_maps = n;
                    Ok(())
                })
            });
            sift_plan_snapshot_account(s);
        }
    }
    let i = unsafe { scope_position(sr, ord) };
    if i >= 0 {
        // SAFETY: `i < nscope_maps`.
        let dst = unsafe {
            sr.scope_maps
                .cast::<u8>()
                .add((i as usize) * elem_sz)
                .cast()
        };
        unsafe {
            sift_f2s3_cache_scope_map_write(
                dst,
                ord,
                meta_gen,
                schema_hash,
                maps,
                dims,
                has_base_bins,
                base_bins,
            );
        }
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_plan_preagg_get`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_preagg_get(
    snap: *const CSiftPlanSnapshot,
    part_gen: u64,
    header_blk: u32,
    schema_hash: u32,
    nphys: c_int,
    ncubes: *mut c_int,
    cubes: *mut *const c_void,
    phys: *mut *const i16,
    cov_loaded: *mut u64,
    cov: *mut *const f64,
) -> bool {
    // SAFETY: `snap` is valid; delegates to thin C struct accessor.
    unsafe {
        sift_f2s3_cache_preagg_get(
            (*snap).preagg,
            part_gen,
            header_blk,
            schema_hash,
            nphys,
            ncubes,
            cubes,
            phys,
            cov_loaded,
            cov,
        )
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_plan_preagg_put`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_preagg_put(
    snap: *const CSiftPlanSnapshot,
    part_gen: u64,
    header_blk: u32,
    schema_hash: u32,
    ncubes: c_int,
    cubes: *const c_void,
    phys: *const i16,
    nphys: c_int,
    cov_loaded: u64,
    cov: *const f64,
) {
    let s = snap.cast_mut();
    // SAFETY: `pg_rs_call` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_f2s3_cache_preagg_put_try(
                s,
                part_gen,
                header_blk,
                schema_hash,
                ncubes,
                cubes,
                phys,
                nphys,
                cov_loaded,
                cov,
                eb,
            )
        });
        sift_plan_snapshot_account(s);
    }
}

/// # Safety
/// `snap` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_preagg_set_cov(
    snap: *const CSiftPlanSnapshot,
    part_gen: u64,
    header_blk: u32,
    schema_hash: u32,
    cube: c_int,
    cov: f64,
) {
    // SAFETY: `snap` is valid; delegates to thin C struct mutator.
    unsafe {
        sift_f2s3_cache_preagg_set_cov(
            (*snap).preagg,
            part_gen,
            header_blk,
            schema_hash,
            cube,
            cov,
        );
    }
}
