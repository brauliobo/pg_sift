use crate::f2::storage::abi::structs::CSiftPartDesc;
use crate::f2::storage::compact::xform::ops::{
    CSiftCompactLineageView, CSiftLineageLog, sift_f2_pg_xform_visit, sift_rs_xform_has_folded,
    sift_rs_xform_resolve_preagg, sift_rs_xform_to_scope_log,
};
use crate::host::SiftDerivedLedger;
use crate::storage::abi::PartViewRef;
use sift_pg_base::pg::frame::pg_result_out;
pub unsafe fn sift_transform_resolve_preagg(
    base_rel: &sift_abi::HostRel,
    p: PartViewRef<'_>,
    previous: Option<&SiftDerivedLedger>,
    out: &mut CSiftCompactLineageView,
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
                previous,
                out,
                ok,
            )
        })
    }
}
pub unsafe fn sift_transform_resolve_preagg_desc(
    base_rel: &sift_abi::HostRel,
    desc: &CSiftPartDesc,
    previous: Option<&SiftDerivedLedger>,
    out: &mut CSiftCompactLineageView,
) -> bool {
    unsafe {
        let d = desc;
        pg_result_out(base_rel.as_ptr().cast(), false, |ok| {
            sift_rs_xform_resolve_preagg(
                base_rel,
                d.part_gen,
                d.header_blk,
                d.ngranules,
                d.nrows,
                None,
                previous,
                out,
                ok,
            )
        })
    }
}
pub unsafe fn sift_transform_to_scope_log(rel: &sift_abi::HostRel, log: &mut CSiftLineageLog<'_>) -> bool {
    unsafe {
        sift_f2_pg_xform_visit(3);
        pg_result_out(rel.as_ptr(), false, |ok| sift_rs_xform_to_scope_log(rel, log, ok))
    }
}
pub unsafe fn sift_transform_has_folded(
    rel: &sift_abi::HostRel,
    retired: &[u64],
    deltas_only: bool,
    rows: Option<&mut u64>,
) -> bool {
    unsafe {
        sift_f2_pg_xform_visit(4);
        pg_result_out(rel.as_ptr(), false, |folded| sift_rs_xform_has_folded(rel, retired, deltas_only, rows, folded))
    }
}
