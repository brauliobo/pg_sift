use super::impact_members::{
    CScopeMemberArrays, CSiftScopeImpactPlan, sift_rs_f2b_am_plan_impact, sift_rs_f2b_key_members,
};
use super::plan_synopsis::{
    CScopePlanSynopsis, sift_rs_f2b_plan_synopsis_apply, sift_rs_f2b_plan_synopsis_build,
    sift_rs_f2b_plan_synopsis_fill_layout, sift_rs_f2b_plan_synopsis_read_meta,
};
use crate::f2::preagg::derived::abi::SiftDerivedLedger;
use crate::scope::store::cfg::structs::CF2Store;
use crate::scope::store::open::StoredLayout;
use crate::scope::store::unnamed::{CSiftScopeExecStats, sift_rs_f2b_unnamed_written, sift_rs_f2b_xs_explain};
use sift_abi::HostRel;
use sift_f2_manifest::wire::SiftColMetaPageData;

use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
/* ---- chunk_planes_io / plan_synopsis ---- */
pub(crate) fn sift_scope_plan_synopsis_build(
    index: Option<&HostRel>,
    ledger: Option<&SiftDerivedLedger>,
    out: &mut CScopePlanSynopsis,
) -> bool {
    unsafe { crate::pg_result_val(index, || sift_rs_f2b_plan_synopsis_build(index, ledger, out)) }
}
pub(crate) unsafe fn sift_scope_plan_synopsis_apply(
    page: &mut [u8; sift_f2_wire::page::BLCKSZ],
    syn: &CScopePlanSynopsis,
    has_syn: bool,
) {
    unsafe {
        pg_global::result(|| sift_rs_f2b_plan_synopsis_apply(page, syn, has_syn));
    }
}
pub(crate) fn sift_scope_plan_synopsis_read_meta_rs(
    index: &HostRel,
    syn_out: Option<&mut CScopePlanSynopsis>,
) -> (SiftColMetaPageData, bool) {
    let mut meta: SiftColMetaPageData = FromZeros::new_zeroed();
    let has_syn =
        unsafe { crate::pg_result_val(Some(index), || sift_rs_f2b_plan_synopsis_read_meta(index, syn_out, &mut meta)) };
    (meta, has_syn)
}
pub unsafe fn sift_scope_plan_synopsis_read_meta(
    index: *mut HostRel,
    syn_out: *mut CScopePlanSynopsis,
    has_syn_out: *mut bool,
) -> SiftColMetaPageData {
    let (meta, has_syn) =
        unsafe { sift_scope_plan_synopsis_read_meta_rs(sift_pg_base::pg::held(index), syn_out.as_mut()) };
    unsafe { sift_pg_base::guard::write_opt(has_syn_out, has_syn) };
    meta
}
pub(crate) fn sift_scope_plan_synopsis_fill_layout(
    rel: &HostRel,
    owner: &HostRel,
    store: &CF2Store,
    time_leaf: i32,
    out: &mut StoredLayout,
) -> bool {
    unsafe {
        crate::pg_result_val(Some(owner), || sift_rs_f2b_plan_synopsis_fill_layout(rel, owner, store, time_leaf, out))
    }
}
/* ---- delta_journal / misc_utils / route_members / impact_members ---- */
pub(crate) unsafe fn sift_f2s_unnamed_written(rel: &sift_abi::HostRel) {
    unsafe { crate::pg_result(rel.as_ptr(), || sift_rs_f2b_unnamed_written(rel)) };
}
pub unsafe extern "C" fn sift_scope_xs_explain(x: *const CSiftScopeExecStats, es: *mut sift_abi::PgExplainState) {
    unsafe { pg_global::result(|| sift_rs_f2b_xs_explain(&*x, &*es)) };
}
pub(crate) unsafe fn sift_scope_am_plan_impact(
    heap: &sift_abi::HostRel,
    base: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    ledger: *const crate::f2::preagg::derived::abi::SiftDerivedLedger,
    plan: *const sift_pg_sys::pg::Plan,
    out: *mut CSiftScopeImpactPlan,
) -> bool {
    let mut ok = false;
    unsafe {
        crate::pg_result(index.as_ptr(), || {
            sift_rs_f2b_am_plan_impact(heap, base, index, ledger, plan, &mut *out, &mut ok)
        });
    }
    ok
}
pub unsafe extern "C" fn sift_f2s_key_members(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    summary: *mut sift_abi::HostRel,
    ord: i32,
    snap: *mut sift_abi::HostSnap,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    keys: *const i64,
    nkeys: u32,
    member_type: u32,
    by_key: bool,
    out: *mut CScopeMemberArrays,
) {
    unsafe {
        crate::pg_result(index, || {
            sift_rs_f2b_key_members(
                &*heap,
                &*index,
                summary.cast(),
                ord,
                &*snap,
                km,
                keys,
                nkeys,
                member_type,
                by_key,
                out,
            )
        });
    }
}
