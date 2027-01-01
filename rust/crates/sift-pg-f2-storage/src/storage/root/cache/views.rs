use super::{
    CPlanCardPart, CSiftPlanSnapshot, PlanPreaggView, f2r_scope_map_size, sift_f2s3_cache_preagg_get,
    sift_f2s3_cache_preagg_put_try, sift_f2s3_cache_preagg_set_cov, sift_f2s3_cache_scope_map_read,
    sift_f2s3_cache_scope_map_write, sift_plan_card_replace, sift_plan_snapshot_account,
};
use crate::f2::storage::abi::consts::SIFT_PREAGG_MAX_CUBES;
use crate::f2::storage::common::pg_rs_call;
use crate::f2::storage::root::leaf;
use crate::f2::storage::root::tail::prims::sift_f2s3_tail_mcxt_alloc_in_try;
use crate::f2::storage::source_root::sift_f2rs_scope_ord_position;
use crate::guard::run_ffi;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::{SiftCardStatsView, SiftF2ScopeLayout, SiftScopeBaseBins, SiftScopeMapMeasures};
use sift_pg_base::pg::McxtRef;
fn scope_position(s: &CSiftPlanSnapshot, ord: c_int) -> c_int {
    unsafe {
        let mut steps = 0u64;
        let pos = sift_f2rs_scope_ord_position(s.scopes.cast(), s.nscopes, ord, &mut steps);
        leaf::f2r_count_scope_map_compare(steps);
        pos
    }
}
pub fn sift_plan_card_built(s: &CSiftPlanSnapshot, schema_hash: u32) -> bool {
    s.card_built && s.card_schema_hash == schema_hash
}
pub fn sift_plan_card_get(s: &CSiftPlanSnapshot) -> Option<&SiftCardStatsView> {
    // SAFETY: `card_view` is null or the view that `sift_plan_card_put` stored with the snapshot.
    unsafe { s.card_view.cast::<SiftCardStatsView>().as_ref() }
}
pub unsafe fn sift_plan_card_put(
    sr: &mut CSiftPlanSnapshot,
    view: Option<&SiftCardStatsView>,
    card_cx: Option<McxtRef<'_>>,
    schema_hash: u32,
    sampled: &[CPlanCardPart],
) {
    unsafe {
        sift_plan_card_replace(sr, card_cx);
        sr.card_view = view.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut().cast());
        sr.card_built = true;
        sr.card_schema_hash = schema_hash;
        sr.card_version = sr.manifest_version;
        sr.card_live_rows = sr.total_rows.saturating_sub(sr.total_dead);
        sr.card_nparts = sr.total_nparts() as u32;
        let ns = sampled.len().min(sr.card_sampled.len());
        sr.card_nsampled = ns as c_int;
        sr.card_sampled[..ns].copy_from_slice(&sampled[..ns]);
        sift_plan_snapshot_account(sr);
    }
}
pub unsafe extern "C" fn sift_plan_scope_map_get(
    snap: *const CSiftPlanSnapshot,
    ord: c_int,
    meta_gen: u64,
    schema_hash: *mut u32,
    out: *mut SiftScopeMapMeasures,
    dims_out: *mut SiftF2ScopeLayout,
    has_base_bins_out: *mut bool,
    base_bins_out: *mut SiftScopeBaseBins,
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
        let elem_sz = f2r_scope_map_size();
        let m = crate::guard::opt_slice(s.scope_maps.cast::<u8>().add((i as usize) * elem_sz), elem_sz);
        sift_f2s3_cache_scope_map_read(
            m,
            ord,
            meta_gen,
            &mut *schema_hash,
            &mut *out,
            &mut *dims_out,
            has_base_bins_out.as_mut(),
            base_bins_out.as_mut(),
        )
    }
}
#[derive(Debug)]
pub struct SiftPlanScopeMapPutArgs {
    pub snap: *const CSiftPlanSnapshot,
    pub ord: c_int,
    pub meta_gen: u64,
    pub schema_hash: u32,
    pub maps: *const c_void,
    pub dims: *const c_void,
    pub has_base_bins: bool,
    pub base_bins: *const c_void,
}
pub unsafe fn sift_plan_scope_map_put(
    SiftPlanScopeMapPutArgs {
        snap,
        ord,
        meta_gen,
        schema_hash,
        maps,
        dims,
        has_base_bins,
        base_bins,
    }: SiftPlanScopeMapPutArgs,
) {
    unsafe {
        leaf::f2r_visit_plan_scope_map_put();
        let sr = &mut *snap.cast_mut();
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
        let elem_sz = f2r_scope_map_size();
        if sr.scope_maps.is_null() {
            pg_rs_call(ptr::null_mut(), |eb| {
                run_ffi(eb, || {
                    let p = sift_f2s3_tail_mcxt_alloc_in_try(
                        sr.cx.cast::<sift_abi::HostMemCtx>().as_ref(),
                        (n as usize) * elem_sz,
                        true,
                    )?;
                    sr.scope_maps = p;
                    sr.nscope_maps = n;
                    Ok(())
                })
            });
            sift_plan_snapshot_account(sr);
        }
        let i = scope_position(sr, ord);
        if i >= 0 {
            let dst = crate::guard::opt_slice_mut(sr.scope_maps.cast::<u8>().add((i as usize) * elem_sz), elem_sz);
            sift_f2s3_cache_scope_map_write(
                dst,
                ord,
                meta_gen,
                schema_hash,
                maps.cast::<SiftScopeMapMeasures>().as_ref(),
                dims.cast::<SiftF2ScopeLayout>().as_ref(),
                has_base_bins,
                base_bins.cast::<SiftScopeBaseBins>().as_ref(),
            );
        }
    }
}

pub unsafe fn sift_plan_preagg_get<'a>(
    snap: &'a CSiftPlanSnapshot,
    part_gen: u64,
    header_blk: u32,
    schema_hash: u32,
    nphys: c_int,
) -> Option<PlanPreaggView<'a>> {
    unsafe {
        sift_f2s3_cache_preagg_get(
            snap.preagg.cast::<super::prims::PlanPreaggHdr>().as_ref(),
            part_gen,
            header_blk,
            schema_hash,
            nphys,
        )
    }
}

pub unsafe fn sift_plan_preagg_put(
    sr: &mut CSiftPlanSnapshot,
    part_gen: u64,
    header_blk: u32,
    schema_hash: u32,
    ncubes: c_int,
    cubes: &[u8],
    phys: &[i16],
    cov_loaded: u64,
    cov: Option<&[f64; SIFT_PREAGG_MAX_CUBES]>,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            sift_f2s3_cache_preagg_put_try(sr, part_gen, header_blk, schema_hash, ncubes, cubes, phys, cov_loaded, cov)
        });
        sift_plan_snapshot_account(sr);
    }
}
pub unsafe fn sift_plan_preagg_set_cov(
    sr: &mut CSiftPlanSnapshot,
    part_gen: u64,
    header_blk: u32,
    schema_hash: u32,
    cube: c_int,
    cov: f64,
) {
    unsafe {
        sift_f2s3_cache_preagg_set_cov(
            sr.preagg.cast::<super::prims::PlanPreaggHdr>().as_mut(),
            part_gen,
            header_blk,
            schema_hash,
            cube,
            cov,
        );
    }
}
