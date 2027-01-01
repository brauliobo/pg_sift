use crate::f2::storage::abi::base::pg_free;
use crate::f2::storage::abi::structs::{CSiftPart, CSiftPartDesc};
use crate::f2::storage::compact::xform::ops::{
    CSiftCompactLineageView, CSiftLineageLog, CSiftTransformPreaggCorrs, sift_f2_pg_xform_visit,
    sift_rs_xform_has_folded, sift_rs_xform_read_preagg_corrs, sift_rs_xform_resolve_preagg, sift_rs_xform_source_gens,
    sift_rs_xform_to_scope_log,
};
use crate::host::SiftDerivedLedger;
use crate::storage::abi::PartViewRef;
use core::ffi::c_void;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::pg_result_out;
pub unsafe fn sift_transform_resolve_preagg(
    base_rel: &sift_abi::HostRel,
    p: PartViewRef<'_>,
    previous: *const c_void,
    out: *mut CSiftCompactLineageView,
) -> bool {
    unsafe {
        sift_f2_pg_xform_visit(1);
        pg_result_out(base_rel.as_ptr().cast(), false, |ok| {
            sift_rs_xform_resolve_preagg(
                base_rel,
                p.part_gen(),
                p.header_blk(),
                p.ngranules(),
                p.nrows(),
                Some(p),
                previous.cast::<SiftDerivedLedger>().as_ref(),
                out,
                ok,
            )
        })
    }
}
pub unsafe fn sift_transform_resolve_preagg_desc(
    base_rel: &sift_abi::HostRel,
    desc: *const CSiftPartDesc,
    previous: *const c_void,
    out: *mut CSiftCompactLineageView,
) -> bool {
    unsafe {
        let d = &*desc;
        pg_result_out(base_rel.as_ptr().cast(), false, |ok| {
            sift_rs_xform_resolve_preagg(
                base_rel,
                d.part_gen,
                d.header_blk,
                d.ngranules,
                d.nrows,
                None,
                previous.cast::<SiftDerivedLedger>().as_ref(),
                out,
                ok,
            )
        })
    }
}
pub unsafe fn sift_transform_source_gens(
    base_rel: &sift_abi::HostRel,
    part: *const CSiftPart,
    gens: *mut c_void,
) -> bool {
    unsafe {
        sift_f2_pg_xform_visit(2);
        pg_result_out(base_rel.as_ptr(), false, |ok| {
            sift_rs_xform_source_gens(base_rel, crate::storage::part::base::api::open_part(part)?, gens, ok)
        })
    }
}
pub unsafe fn sift_transform_to_scope_log(rel: &sift_abi::HostRel, log: *mut CSiftLineageLog) -> bool {
    unsafe {
        sift_f2_pg_xform_visit(3);
        pg_result_out(rel.as_ptr(), false, |ok| sift_rs_xform_to_scope_log(rel, log, ok))
    }
}
pub unsafe fn sift_transform_has_folded(
    rel: &sift_abi::HostRel,
    retired: *const u64,
    nretired: u32,
    deltas_only: bool,
    rows: *mut u64,
) -> bool {
    unsafe {
        sift_f2_pg_xform_visit(4);
        pg_result_out(rel.as_ptr(), false, |folded| {
            sift_rs_xform_has_folded(rel, opt_slice(retired, nretired as usize), deltas_only, rows, folded)
        })
    }
}
pub unsafe fn sift_transform_preagg_corrs_free(c: *mut CSiftTransformPreaggCorrs) {
    if c.is_null() {
        return;
    }
    unsafe {
        pg_free((*c).corrs);
        pg_free((*c).payload);
        *c = sift_pg_base::zero::FromZeros::new_zeroed();
    }
}
pub unsafe fn sift_transform_read_preagg_corrs(
    base_rel: *mut sift_abi::HostRel,
    part: *const CSiftPart,
    previous: *const c_void,
    out: *mut CSiftTransformPreaggCorrs,
) -> bool {
    unsafe {
        *out = sift_pg_base::zero::FromZeros::new_zeroed();
        if base_rel.is_null() || part.is_null() {
            return false;
        }
        let pgen = (*part).hdr().part_gen;
        pg_result_out(base_rel.cast(), false, |ok| {
            sift_rs_xform_read_preagg_corrs(&*base_rel, pgen, previous.cast::<SiftDerivedLedger>().as_ref(), out, ok)
        })
    }
}
