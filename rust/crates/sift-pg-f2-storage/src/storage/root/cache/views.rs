use super::{
    CPlanCardPart, CSiftPlanSnapshot, sift_f2s3_cache_preagg_get, sift_f2s3_cache_preagg_put_try,
    sift_f2s3_cache_preagg_set_cov, sift_f2s3_cache_scope_map_read,
    sift_f2s3_cache_scope_map_sizeof, sift_f2s3_cache_scope_map_write, sift_plan_card_replace,
    sift_plan_snapshot_account,
};
use crate::f2::storage::common::pg_rs_call;
use crate::f2::storage::root::leaf;
use crate::f2::storage::root::tail::prims::sift_f2s3_tail_mcxt_alloc_in_try;
use crate::f2::storage::source_root::sift_f2rs_scope_ord_position;
use crate::guard::run_ffi;
use core::ffi::{c_int, c_void};
use core::ptr;
fn scope_position(s: &CSiftPlanSnapshot, ord: c_int) -> c_int {
    unsafe {
        let mut steps = 0u64;
        let pos = sift_f2rs_scope_ord_position(s.scopes.cast(), s.nscopes, ord, &mut steps);
        leaf::f2r_count_scope_map_compare(steps);
        pos
    }
}
pub unsafe extern "C" fn sift_plan_card_built(
    snap: *const CSiftPlanSnapshot,
    schema_hash: u32,
) -> bool {
    let s = unsafe { &*snap };
    s.card_built && s.card_schema_hash == schema_hash
}
pub unsafe extern "C" fn sift_plan_card_get(snap: *const CSiftPlanSnapshot) -> *const c_void {
    unsafe { (*snap).card_view }
}
pub unsafe extern "C" fn sift_plan_card_put(
    snap: *const CSiftPlanSnapshot,
    view: *mut c_void,
    card_cx: *mut sift_abi::HostMemCtx,
    schema_hash: u32,
    sampled: *const CPlanCardPart,
    nsampled: c_int,
) {
    let s = snap.cast_mut();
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
    unsafe {
        leaf::f2r_visit_plan_scope_map_get();
        let s = &*snap;
        if s.scope_maps.is_null() {
            return false;
        }
        let i = scope_position(s, ord);
        if i < 0 {
            return false;
        }
        let elem_sz = sift_f2s3_cache_scope_map_sizeof();
        let m = s.scope_maps.byte_add((i as usize) * elem_sz);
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
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_plan_scope_map_put(
    snap: *const CSiftPlanSnapshot,
    ord: c_int,
    meta_gen: u64,
    schema_hash: u32,
    maps: *const c_void,
    dims: *const c_void,
    has_base_bins: bool,
    base_bins: *const c_void,
) {
    unsafe {
        leaf::f2r_visit_plan_scope_map_put();
        let s = snap.cast_mut();
        let sr = &mut *s;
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
        let elem_sz = sift_f2s3_cache_scope_map_sizeof();
        if sr.scope_maps.is_null() {
            pg_rs_call(ptr::null_mut(), |eb| {
                run_ffi(eb, || {
                    let mut p = ptr::null_mut();
                    sift_f2s3_tail_mcxt_alloc_in_try(
                        sr.cx.cast(),
                        (n as usize) * elem_sz,
                        true,
                        &mut p,
                    )?;
                    sr.scope_maps = p;
                    sr.nscope_maps = n;
                    Ok(())
                })
            });
            sift_plan_snapshot_account(s);
        }
        let i = scope_position(sr, ord);
        if i >= 0 {
            let dst = sr.scope_maps.byte_add((i as usize) * elem_sz);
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
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_plan_preagg_get(
    snap: *const CSiftPlanSnapshot,
    part_gen: u64,
    header_blk: u32,
    schema_hash: u32,
    nphys: c_int,
    ncubes: &mut c_int,
    cubes: &mut *const c_void,
    phys: &mut *const i16,
    cov_loaded: &mut u64,
    cov: &mut *const f64,
) -> bool {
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
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_plan_preagg_put(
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
pub unsafe fn sift_plan_preagg_set_cov(
    snap: *const CSiftPlanSnapshot,
    part_gen: u64,
    header_blk: u32,
    schema_hash: u32,
    cube: c_int,
    cov: f64,
) {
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
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_storage_storage_root_cache_views: sift_pg_base::FnTable<3> =
    sift_pg_base::FnTable([
        sift_plan_card_built as *const ::core::ffi::c_void,
        sift_plan_card_get as *const ::core::ffi::c_void,
        sift_plan_card_put as *const ::core::ffi::c_void,
    ]);
