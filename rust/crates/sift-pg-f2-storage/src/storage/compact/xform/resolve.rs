use crate::f2::storage::abi::structs::CSiftPartDesc;
use crate::f2::storage::compact::xform::ops::{
    CSiftCompactLineageView, CSiftLineageLog, sift_f2_pg_xform_visit, sift_rs_xform_has_folded,
    sift_rs_xform_resolve_preagg, sift_rs_xform_to_scope_log,
};
use crate::host::SiftDerivedLedger;
use crate::storage::abi::PartViewRef;
use crate::storage::compact::runner::pg_try::run_pg_call_out;
pub fn sift_transform_resolve_preagg(
    base_rel: &sift_abi::HostRel,
    p: PartViewRef<'_>,
    previous: Option<&SiftDerivedLedger>,
    out: &mut CSiftCompactLineageView,
) -> bool {
    sift_f2_pg_xform_visit(1);
    run_pg_call_out(base_rel, false, || {
        let mut ok = false;
        sift_rs_xform_resolve_preagg(
            base_rel,
            p.part_gen(),
            p.header_blk(),
            p.ngranules(),
            p.nrows(),
            Some(p),
            previous,
            out,
            &mut ok,
        )?;
        Ok(ok)
    })
}
pub fn sift_transform_resolve_preagg_desc(
    base_rel: &sift_abi::HostRel,
    desc: &CSiftPartDesc,
    previous: Option<&SiftDerivedLedger>,
    out: &mut CSiftCompactLineageView,
) -> bool {
    let d = desc;
    run_pg_call_out(base_rel, false, || {
        let mut ok = false;
        sift_rs_xform_resolve_preagg(
            base_rel,
            d.part_gen,
            d.header_blk,
            d.ngranules,
            d.nrows,
            None,
            previous,
            out,
            &mut ok,
        )?;
        Ok(ok)
    })
}
pub fn sift_transform_to_scope_log(rel: &sift_abi::HostRel, log: &mut CSiftLineageLog<'_>) -> bool {
    sift_f2_pg_xform_visit(3);
    run_pg_call_out(rel, false, || {
        let mut ok = false;
        sift_rs_xform_to_scope_log(rel, log, &mut ok)?;
        Ok(ok)
    })
}
pub fn sift_transform_has_folded(
    rel: &sift_abi::HostRel,
    retired: &[u64],
    deltas_only: bool,
    rows: Option<&mut u64>,
) -> bool {
    sift_f2_pg_xform_visit(4);
    run_pg_call_out(rel, false, || {
        let mut folded = false;
        sift_rs_xform_has_folded(rel, retired, deltas_only, rows, &mut folded)?;
        Ok(folded)
    })
}
