use crate::f2::storage::abi::base::pg_free;
use crate::f2::storage::abi::structs::{CSiftPart, CSiftPartDesc};
use crate::f2::storage::compact::xform::ops::{
    CSiftCompactLineageView, CSiftLineageLog, CSiftTransformPreaggCorrs,
    SiftRsXformResolvePreaggArgs, sift_f2_pg_xform_visit, sift_rs_xform_has_folded,
    sift_rs_xform_read_preagg_corrs, sift_rs_xform_resolve_preagg, sift_rs_xform_source_gens,
    sift_rs_xform_to_scope_log,
};
use core::ffi::c_void;
use core::ptr;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::pg_result_out;
use sift_pg_base::zero::FromZeros;
pub unsafe fn sift_transform_resolve_preagg(
    base_rel: *mut c_void,
    part: *const CSiftPart,
    previous: *const c_void,
    out: *mut CSiftCompactLineageView,
) -> bool {
    unsafe {
        sift_f2_pg_xform_visit(1);
        let p = &*part;
        pg_result_out(base_rel.cast(), false, |ok| {
            sift_rs_xform_resolve_preagg(SiftRsXformResolvePreaggArgs {
                base_rel,
                part_gen: p.hdr.part_gen,
                header_blk: p.header_blk,
                ngranules: p.hdr.ngranules,
                nrows: p.hdr.nrows,
                part: part.cast(),
                previous,
                out_view: out,
                ok_out: ok,
            })
        })
    }
}
pub unsafe fn sift_transform_resolve_preagg_desc(
    base_rel: *mut c_void,
    desc: *const CSiftPartDesc,
    previous: *const c_void,
    out: *mut CSiftCompactLineageView,
) -> bool {
    unsafe {
        let d = &*desc;
        pg_result_out(base_rel.cast(), false, |ok| {
            sift_rs_xform_resolve_preagg(SiftRsXformResolvePreaggArgs {
                base_rel,
                part_gen: d.part_gen,
                header_blk: d.header_blk,
                ngranules: d.ngranules,
                nrows: d.nrows,
                part: ptr::null(),
                previous,
                out_view: out,
                ok_out: ok,
            })
        })
    }
}
pub unsafe fn sift_transform_source_gens(
    base_rel: *mut c_void,
    part: *const CSiftPart,
    gens: *mut c_void,
) -> bool {
    unsafe {
        sift_f2_pg_xform_visit(2);
        let pgen = (*part).hdr.part_gen;
        pg_result_out(base_rel.cast(), false, |ok| {
            sift_rs_xform_source_gens(base_rel, part, pgen, gens, ok)
        })
    }
}
pub unsafe fn sift_transform_to_scope_log(
    rel: *mut sift_abi::HostRel,
    log: *mut CSiftLineageLog,
) -> bool {
    unsafe {
        sift_f2_pg_xform_visit(3);
        pg_result_out(rel, false, |ok| sift_rs_xform_to_scope_log(rel, log, ok))
    }
}
pub unsafe fn sift_transform_has_folded(
    rel: *mut sift_abi::HostRel,
    retired: *const u64,
    nretired: u32,
    deltas_only: bool,
    rows: *mut u64,
) -> bool {
    unsafe {
        sift_f2_pg_xform_visit(4);
        pg_result_out(rel, false, |folded| {
            sift_rs_xform_has_folded(
                rel,
                opt_slice(retired, nretired as usize),
                deltas_only,
                rows,
                folded,
            )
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
        *c = FromZeros::new_zeroed();
    }
}
pub unsafe fn sift_transform_read_preagg_corrs(
    base_rel: *mut c_void,
    part: *const CSiftPart,
    previous: *const c_void,
    out: *mut CSiftTransformPreaggCorrs,
) -> bool {
    unsafe {
        *out = FromZeros::new_zeroed();
        if base_rel.is_null() || part.is_null() {
            return false;
        }
        let pgen = (*part).hdr.part_gen;
        pg_result_out(base_rel.cast(), false, |ok| {
            sift_rs_xform_read_preagg_corrs(base_rel, pgen, previous, out, ok)
        })
    }
}
