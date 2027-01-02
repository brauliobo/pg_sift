use core::ffi::{c_char, c_int};
use core::mem::MaybeUninit;
use core::ptr;
#[cfg(feature = "testing")]
use std::sync::OnceLock;

use sift_abi::agg::{
    SAGG_AVG, SAGG_AVG_DISTINCT, SAGG_BOOL_AND, SAGG_C_F64, SAGG_COUNT_ROWS, SAGG_STDDEV_POP, SAGG_SUM,
    SAGG_SUM_DISTINCT, SAGG_VAR_SAMP,
};
use sift_abi::handles::*;
use sift_abi::pg::{INT2OID, INT4OID, INT8OID, INVALID_OID};
use sift_abi::{HostIndexScan, HostMemCtx, HostMemTracker, HostRel, HostSlot, HostSnap, PgErrorData, PgList, PgNode};
use sift_pg_agg_exec::abi::agg::CSiftAggRecFn;
use sift_pg_agg_exec::abi::spec::{CSiftAggCall, CSiftAggPipe, CSiftAggSpec};
use sift_pg_agg_exec::shared::plan::consts::SIFT_AGG_PGX_RELID;
use sift_pg_agg_plan::plan::abi::scope::{CSiftScopeLeg, CSiftScopeUnionProbe};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::sys::pg::*;
use sift_pg_f2_scope::scope::unnest::run::abi::CUnRun;
use sift_pg_f2_storage::host::derived_exec::DerivedExecHost;
use sift_pg_f2_storage::host::{CColSchema, CDerivedListCache, CListLookupSource};
use sift_pg_f2_storage::storage::lookup::route::CDerivedListBuildView;
use sift_pg_table::types::CSiftPendDelIndex;

const SIFT_SCOPE_SPECS_MAX: usize = 16;
const T_APPEND_STATE: NodeTag = NodeTag(NodeTag::T_ScanState.0 - 5);
const T_MERGE_APPEND_STATE: NodeTag = NodeTag(NodeTag::T_ScanState.0 - 4);
const T_CTE_SCAN_STATE: NodeTag = NodeTag(NodeTag::T_SubqueryScanState.0 + 4);

#[repr(C)]
struct ScopeSpecsView {
    n: c_int,
    s: [*mut SiftScopeSpec; SIFT_SCOPE_SPECS_MAX],
}

#[repr(C)]
struct PreaggIdxOptsHead {
    _common: [u8; 32],
    measures: c_int,
    sketches: c_int,
    unnest: c_int,
}

#[repr(C)]
struct AppendStatePrefix {
    ps: PlanState,
    appendplans: *mut *mut PlanState,
    as_nplans: c_int,
}

#[repr(C)]
struct MergeAppendStatePrefix {
    ps: PlanState,
    mergeplans: *mut *mut PlanState,
    ms_nplans: c_int,
}

#[repr(C)]
struct CteScanStatePrefix {
    ss: ScanState,
    eflags: c_int,
    readptr: c_int,
    cteplanstate: *mut PlanState,
}

#[inline]
fn set_covers_i64(set: &[i64], lo: i64, hi: i64) -> bool {
    let span = (hi as u64).wrapping_sub(lo as u64);
    let a = set.partition_point(|&x| x < lo);
    span < (set.len() - a) as u64 && set[a] == lo && set[a + span as usize] == hi
}

sift_pg_base::pg_try_status_fns! {
    sift_pg_f2exec_scope_legs(p_1: *mut HostRel, p_2: *mut RawVoid, p_3: *mut RawVoid, i_0: i64, b_0: *mut bool) => {
        let legs = p_3.cast::<MaybeUninit<[CSiftScopeLeg; 2]>>();
        let probe = &*p_2.cast::<CSiftScopeUnionProbe>();
        let n = crate::agg::plan::pb::exports::sift_scope_legs(&*p_1, i_0 as i32, &mut *legs);
        let l0 = &*p_3.cast::<CSiftScopeLeg>();
        let l1 = &probe.legs[1];
        *b_0 = n == 1
            && l0.rel == l1.via_rel
            && l0.member == l1.via_member
            && l0.key == l1.via_join
            && (l1.via_pred.is_null() || equal(l1.via_pred.cast(), l0.pred.cast()));
    };
    sift_pg_f2exec_agg_route_keys(p_1: *mut i64, p_2: *mut RawVoid, p_3: *mut *mut i64, i_0: i64, w_0: *mut u32, w_1: u32) => {
        *w_0 = crate::agg::plan::scope::route_plan::sift_agg_route_keys(w_1, i_0 as u64, p_1, p_2 as isize as i32, p_3) as u32;
    };
    sift_pg_f2exec_agg_vec_put_datum(p_0: *mut ExprContext, p_1: *mut HostSlot, p_2: *mut ExprState, p_3: *mut SiftVec, u_0: *mut u64, w_1: u32, s_1: i32, b_0: *mut bool) => {
        let mut nl = false;
        (*p_0).ecxt_outertuple = p_1.cast();
        let v = ExecEvalExpr(p_2, p_0, &raw mut nl);
        if !nl && !p_3.is_null() {
            crate::agg::plan::node::datum::sift_agg_vec_put_datum(p_3.cast(), w_1, s_1 as u32, v);
        }
        *u_0 = v as u64;
        *b_0 = nl;
    };
    sift_pg_f2exec_make_attrmap(p_0: *mut *mut HostRel, p_1: *mut HostRel, p_2: *mut PgNode) => {
        let mp = make_attrmap((*RelationGetDescr(p_1.cast())).natts);
        let rel: Relation = (*p_0).cast();
        let mut wr = false;
        let idx = &*(*rel).rd_index;
        let attnums = (*mp.cast::<AttrMapRaw>()).attnums;
        for i in 0..(idx.indnatts.max(0) as usize) {
            let k = *idx.indkey.values.as_ptr().add(i);
            if k > 0 && *attnums.add((k - 1) as usize) == 0 {
                *attnums.add((k - 1) as usize) = (i + 1) as AttrNumber;
            }
        }
        let mapped = map_variable_attnos(p_2.cast(), 1, 0, mp, INVALID_OID, &raw mut wr);
        ChangeVarNodes(mapped, 1, INDEX_VAR, 0);
        free_attrmap(mp);
        *p_0 = mapped.cast();
    };
    sift_pg_f2exec_scope_specs(p_0: *mut *mut HostRel, s_1: i32) => {
        let sp = crate::agg::plan::pb::exports::sift_scope_specs(&*(*p_0)).cast::<ScopeSpecsView>();
        *p_0 = if !sp.is_null() && s_1 >= 0 && s_1 < (*sp).n { (*sp).s[s_1 as usize].cast() } else { ptr::null_mut() };
    };
    sift_pg_f2exec_scan_key_init(p_0: *mut HostIndexScan, p_1: *mut HostSlot, u_0: u64, w_1: u32, b_0: *mut bool) => {
        let mut key = MaybeUninit::<ScanKeyData>::zeroed();
        ScanKeyInit(key.as_mut_ptr(), 1, BTEqualStrategyNumber as u16, w_1, u_0 as Datum);
        index_rescan(p_0.cast(), key.as_mut_ptr(), 1, ptr::null_mut(), 0);
        *b_0 = index_getnext_slot(p_0.cast(), ScanDirection::ForwardScanDirection, p_1.cast());
    };
    sift_pg_f2exec_index_beginscan(p_0: *mut *mut HostRel, p_1: *mut HostRel, p_2: *mut HostSnap, s_1: i32) => {
        *p_0 = index_beginscan_compat((*p_0).cast(), p_1.cast(), p_2.cast(), s_1).cast();
    };
    sift_pg_f2exec_agg_input_init_rel(p_0: *mut SiftAggInput, p_1: *mut HostRel, b_0: bool) => {
        if b_0 {
            crate::agg::plan::expr::lower::sift_agg_input_init_rel(p_0.cast(), p_1);
        } else {
            crate::agg::plan::expr::lower::sift_agg_input_init_table(p_0.cast(), p_1);
        }
    };
    sift_pg_f2exec_agg_bounds_of(p_0: *mut PgNode, p_1: *mut SiftAggInput, p_2: *mut SiftAggBound, w_1: u32, s_1: *mut i32) => {
        crate::agg::plan::qual::granule_bounds::sift_agg_bounds_of(
            PgRef::from_raw(p_0.cast()),
            w_1,
            None,
            p_1.as_ref(),
            s_1.as_mut(),
            p_2.cast(),
        );
    };
    sift_pg_f2exec_agg_or_ranges_of(p_0: *mut PgNode, p_1: *mut SiftAggInput, p_2: *mut SiftAggRangeSet, w_1: u32, b_0: *mut bool) => {
        *b_0 = crate::agg::plan::qual::granule_bounds::sift_agg_or_ranges_of(
            &*CurrentMemoryContext.cast::<HostMemCtx>(),
            PgRef::from_raw(p_0.cast()),
            w_1,
            None,
            p_1.as_ref(),
            (!p_2.is_null()).then(|| &mut *p_2.cast()),
        );
    };
    sift_pg_f2exec_agg_input_attno(p_0: *mut SiftAggInput, s_1: *mut i32) => {
        *s_1 = crate::agg::plan::expr::lower::sift_agg_input_attno(p_0.cast(), *s_1);
    };
    sift_pg_f2exec_preagg_cost_synopsis_read_meta(p_0: *mut HostRel, p_1: *mut *mut SiftColMetaPageData, p_2: *mut SiftPreaggCostSynopsis, b_0: *mut bool) => {
        if !p_2.is_null() {
            *(*p_1).cast() = crate::f2::preagg::api::synopsis_kll::sift_preagg_cost_synopsis_read_meta(
                &*p_0,
                (!p_2.is_null()).then(|| &mut *p_2.cast()),
                b_0.as_mut(),
            );
        } else {
            *(*p_1).cast() = sift_pg_f2_storage::storage::root::rel::meta_ops::sift_col_meta_read(p_0);
        }
    };
    sift_pg_f2exec_list_lookup_predicate(p_0: *mut HostRel, p_1: *mut HostRel, p_2: *mut c_char, p_3: *mut *mut PgList, b_0: *mut bool) => {
        *b_0 = crate::f2::preagg::pdl::lookup_ddl::sift_list_lookup_predicate(p_0.as_ref(), &*p_1, PgRef::from_raw(p_2), &mut *p_3);
    };
    sift_pg_f2exec_list_lookup_simplify_notnull_coalesce(p_0: *mut *mut HostRel, p_1: *mut PgNode) => {
        *p_0 = crate::f2::preagg::pdl::lookup_ddl::sift_list_lookup_simplify_notnull_coalesce(&*(*p_0), p_1.as_ref()).cast();
    };
    sift_pg_f2exec_list_lookup_notnull_tautology(p_0: *mut HostRel, p_1: *mut PgNode, b_0: *mut bool) => {
        *b_0 = crate::f2::preagg::pdl::lookup_ddl::sift_list_lookup_notnull_tautology(&*p_0, PgRef::from_raw(p_1));
    };
    sift_pg_f2exec_list_lookup_option(p_0: *mut *mut HostRel) => {
        *p_0 = crate::f2::preagg::pdl::lookup_ddl::sift_list_lookup_option(&*(*p_0)).cast_mut().cast();
    };
    sift_pg_f2exec_derived_cache_open(p_0: *mut *mut HostRel, p_1: *mut HostRel, p_2: *mut SiftColSchema, p_3: *mut c_char, p_4: *mut HostSnap, p_5: *mut HostMemCtx, p_6: *mut HostMemTracker) => {
        let idx: Relation = (*p_0).cast();
        let opts = (*idx).rd_options.cast::<PreaggIdxOptsHead>();
        let unnest = if !opts.is_null() && (*opts).unnest != 0 {
            opts.cast::<c_char>().add((*opts).unnest as usize)
        } else { ptr::null_mut() };
        let decl = crate::f2::preagg::pdl::lookup_ddl::sift_list_lookup_parse(PgRef::from_raw(p_3), PgRef::from_raw(unnest));
        let src = CListLookupSource { index: *p_0, base: p_1.cast(), schema: p_2.cast(), decl: decl.cast() };
        let ncols = (*p_2.cast::<CColSchema>()).ncols;
        *p_0 = crate::f2::preagg::pdl::lookup::sift_derived_cache_open(
            (&raw const src).cast(),
            ncols,
            ptr::null(),
            p_4,
            p_5,
            p_6.cast(),
        ).cast();
    };
    sift_pg_f2exec_derived_cache_close(p_0: *mut SiftDerivedListCache) => {
        crate::f2::preagg::lookup::cache::sift_derived_cache_close(p_0.cast(), AccessShareLock as c_int);
    };
    sift_pg_f2exec_derived_list_matches_view(p_0: *mut SiftDerivedListPart, p_1: *mut SiftDerivedListCache, w_1: u32, b_0: *mut bool) => {
        let cache = &*p_1.cast::<CDerivedListCache>();
        let mut view = MaybeUninit::<CDerivedListBuildView>::zeroed();
        let vp = view.as_mut_ptr();
        (*vp).snapshot = cache.snap;
        (*vp).header = cache.h;
        (*vp).where_str = cache.r.where_str.cast_mut();
        if crate::f2::preagg::lookup::read_api::sift_derived_list_matches_view(&*p_0.cast(), &*view.as_ptr()) {
            *b_0 = crate::f2::preagg::lookup::rdep::sift_lookup_granule_current_rdep(&*p_0.cast(), w_1, &*p_1.cast());
            MemoryContextReset(cache.scratch_cx.cast());
        } else {
            *b_0 = false;
        }
    };
    sift_pg_f2exec_par_pool_wait() => { sift_pg_runtime::crt::host::par::sift_par_pool_wait(); };
    sift_pg_f2exec_preagg_stored_open_shared(p_0: *mut *mut HostRel, p_1: *mut HostRel, p_2: *mut PgList, p_3: *mut *const PgList, s_1: i32, s_2: i32) => {
        *p_0 = crate::f2::agg::preagg::core::source::sift_preagg_stored_open_shared(&*(*p_0), &*p_1, p_2.as_ref(), s_1, p_3.cast(), s_2).cast();
    };
    sift_pg_f2exec_preagg_stored_can_open(p_0: *mut HostRel, p_1: *mut HostRel, p_2: *mut HostRel, p_3: *mut PgList, s_1: i32, b_0: *mut bool) => {
        *b_0 = crate::f2::agg::preagg::core::source::sift_preagg_stored_can_open(&*p_0, &*p_1, &*p_2, p_3.as_ref(), s_1, ptr::null_mut(), ptr::null_mut());
    };
    sift_pg_open_derived_list(p_0: *mut *mut HostRel, p_1: *mut SiftPart) => {
        *p_0 = crate::f2::preagg::lookup::read_api::sift_derived_list_open_query(&*(*p_0), &*p_1.cast()).cast();
    };
    sift_pg_f2exec_preagg_stored_close(p_0: *mut RawVoid) => { crate::f2::agg::preagg::core::source_ledger::sift_preagg_stored_close(p_0.cast()); };
    sift_pg_f2exec_preagg_stored_close_list(p_0: *mut PgList) => { crate::f2::agg::preagg::core::source_ledger::sift_preagg_stored_close_list(p_0.as_ref()); };
    sift_pg_f2exec_derived_list_close(p_0: *mut RawVoid) => { crate::f2::preagg::lookup::read_api::sift_derived_list_close(&mut *p_0.cast()); };
    sift_pg_f2exec_derived_list_unlock(p_0: *mut RawVoid) => {
        crate::f2::preagg::lookup::orch::sift_derived_list_unlock(&*p_0.cast());
        crate::f2::preagg::lookup::read_api::sift_derived_list_close(&mut *p_0.cast());
    };
    sift_pg_f2exec_derived_list_release(p_0: *mut *mut SiftDerivedListPart) => {
        let slot = *p_0;
        if !slot.is_null() {
            crate::f2::preagg::lookup::orch::sift_derived_list_unlock(&*slot.cast());
            crate::f2::preagg::lookup::read_api::sift_derived_list_close(&mut *slot.cast());
            *p_0 = ptr::null_mut();
        }
    };
    sift_pg_f2exec_derived_list_load_deps(p_0: *mut RawVoid) => {
        crate::f2::preagg::lookup::read_api::sift_derived_list_load_deps((!p_0.is_null()).then(|| &*p_0.cast()));
    };
    sift_pg_f2exec_derived_list_mvcc_bypass(p_0: *mut RawVoid, p_1: *mut HostSnap, b_0: *mut bool) => {
        *b_0 = crate::f2::preagg::lookup::orch::sift_derived_list_mvcc_bypass(&*p_0.cast(), &*p_1);
    };
    sift_pg_f2exec_agg_star_open_raw(p_0: *mut RawVoid, p_1: *mut RawVoid) => {
        crate::agg::plan::star::run_exports::sift_agg_star_open_raw((!p_0.is_null()).then(|| &mut *p_0.cast()));
        crate::agg::plan::star::run_exports::sift_agg_star_attach(p_0.cast(), p_1);
    };
    sift_pg_f2exec_agg_star_next_raw(p_0: *mut RawVoid, b_0: *mut bool) => {
        *b_0 = crate::agg::plan::star::run_exports::sift_agg_star_next_raw((!p_0.is_null()).then(|| &mut *p_0.cast()));
    };
    sift_pg_f2exec_agg_star_attach(p_0: *mut RawVoid, p_1: *mut RawVoid) => {
        crate::agg::plan::star::run_exports::sift_agg_star_attach(p_0.cast(), p_1);
    };
    sift_pg_f2exec_outer_plan_state(
        p_0: *mut *mut RawVoid, p_1: *mut *mut PgList, p_2: *mut *mut PlanState, p_3: *mut *mut PlanState,
        p_4: *mut *mut PlanState, p_5: *mut *mut PlanState, p_6: *mut *mut PgList, p_7: *mut *mut PgList,
        p_8: *mut *mut PgList, p_9: *mut *mut ParamListInfoData, w_0: *mut u32, w_1: *mut u32, w_2: *mut u32,
        w_3: *mut u32, s_0: *mut i32, s_1: *mut i32,
    ) => {
        let state = (*p_0).cast::<PlanState>();
        let plan = (*state).plan;
        *p_0 = (*plan).targetlist.cast();
        *p_1 = (*plan).qual.cast();
        *p_2 = (*state).lefttree;
        *p_3 = (*state).righttree;
        (*p_4, *p_5, *p_6, *p_7, *p_8) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        *p_9 = (*(*state).state).es_param_list_info;
        (*w_0, *w_1, *w_2, *w_3, *s_0) = (0, 0, 0, 0, 0);
        let stag = (*state).type_;
        if stag == T_APPEND_STATE {
            let a = state.cast::<AppendStatePrefix>();
            (*p_4, *s_0, *w_0) = ((*a).appendplans.cast(), (*a).as_nplans, 1);
        } else if stag == T_MERGE_APPEND_STATE {
            let m = state.cast::<MergeAppendStatePrefix>();
            (*p_4, *s_0, *w_0) = ((*m).mergeplans.cast(), (*m).ms_nplans, 1);
        } else if stag == NodeTag::T_SubqueryScanState {
            (*p_5, *w_0, *w_3) = ((*state.cast::<SubqueryScanState>()).subplan, 2, (*plan.cast::<Scan>()).scanrelid);
        } else if stag == T_CTE_SCAN_STATE {
            (*p_5, *w_0, *w_3) = ((*state.cast::<CteScanStatePrefix>()).cteplanstate, 2, (*plan.cast::<Scan>()).scanrelid);
        } else if stag == NodeTag::T_CustomScanState {
            let cps = (*state.cast::<CustomScanState>()).custom_ps;
            *p_5 = if !cps.is_null() && (*cps).length == 1 { (*(*cps).elements).ptr_value.cast() } else { ptr::null_mut() };
            let cp = plan.cast::<CustomScan>();
            (*p_6, *p_8, *w_0) = ((*cp).custom_scan_tlist.cast(), (*cp).custom_plans.cast(), 3);
        } else if stag == NodeTag::T_IndexOnlyScanState {
            (*p_6, *w_0, *w_3) = ((*plan.cast::<IndexOnlyScan>()).indextlist.cast(), 4, (*plan.cast::<Scan>()).scanrelid);
        }
        let ptag = (*plan).type_;
        if ptag == NodeTag::T_NestLoop {
            let nl = plan.cast::<NestLoop>();
            (*p_6, *w_1, *w_2) = ((*nl).nestParams.cast(), 1, (*nl).join.jointype.0);
        } else if ptag == NodeTag::T_HashJoin {
            (*p_6, *w_1) = ((*plan.cast::<HashJoin>()).hashclauses.cast(), 2);
        } else if ptag == NodeTag::T_MergeJoin {
            (*p_6, *w_1) = ((*plan.cast::<MergeJoin>()).mergeclauses.cast(), 2);
        } else if ptag == NodeTag::T_IndexScan {
            (*p_7, *w_1) = ((*plan.cast::<IndexScan>()).indexqualorig.cast(), 3);
        } else if ptag == NodeTag::T_BitmapHeapScan {
            (*p_7, *w_1) = ((*plan.cast::<BitmapHeapScan>()).bitmapqualorig.cast(), 5);
        } else if ptag == NodeTag::T_IndexOnlyScan {
            let s = plan.cast::<IndexOnlyScan>();
            (*p_7, *p_8, *w_1) = ((*s).indexqual.cast(), (*s).recheckqual.cast(), 4);
        }
        let rt = (*(*state).state).es_range_table;
        *s_1 = if rt.is_null() { 0 } else { (*rt).length };
    };
    sift_pg_f2exec_exec_rt_fetch(p_0: *mut *mut PlanState, w_0: *mut u32, w_1: *mut u32, b_0: *mut bool) => {
        let es = (*(*p_0)).state;
        let rte = (*(*(*es).es_range_table).elements.add((*w_1 - 1) as usize)).ptr_value.cast::<RangeTblEntry>();
        (*w_0, *w_1, *b_0, *p_0) = ((*rte).relid, (*rte).rtekind.0, (*rte).inh, ptr::null_mut());
    };
    sift_pg_f2exec_paramno(p_0: *mut *mut NestLoopParam, s_0: *mut i32, s_1: *mut i32, s_2: *mut i32, b_0: *mut bool) => {
        let nlp = &*(*p_0);
        *s_0 = nlp.paramno;
        *s_1 = if !nlp.paramval.is_null() { (*nlp.paramval).varno as i32 } else { 0 };
        *s_2 = if !nlp.paramval.is_null() { i32::from((*nlp.paramval).varattno) } else { 0 };
        *b_0 = !nlp.paramval.is_null();
        *p_0 = ptr::null_mut();
    };
    sift_pg_f2exec_int_key(p_0: *mut *mut ParamListInfoData, i_0: *mut i64, u_0: *mut u64, w_0: *mut u32, s_1: *mut i32, b_0: *mut bool) => {
        let pli = *p_0;
        let mut pd = MaybeUninit::<ParamExternData>::zeroed();
        let prm = if !pli.is_null() && *s_1 > 0 && *s_1 <= (*pli).numParams {
            if let Some(fetch) = (*pli).paramFetch { fetch(pli, *s_1, true, pd.as_mut_ptr()) }
            else { (*pli).params.as_ptr().add((*s_1 - 1) as usize) }
        } else { ptr::null() };
        *b_0 = !prm.is_null() && !(*prm).isnull && (*prm).ptype != INVALID_OID;
        *w_0 = if *b_0 { (*prm).ptype } else { INVALID_OID };
        *u_0 = if *b_0 { (*prm).value as u64 } else { 0 };
        *i_0 = if matches!(*w_0, INT2OID | INT4OID | INT8OID) { crate::agg::plan::host::inlines::sift_int_key(u64::from(*w_0), *u_0) } else { 0 };
        (*p_0, *s_1) = (ptr::null_mut(), 0);
    };
    sift_pg_f2exec_int_key_202_1(i_0: *mut i64, u_0: u64, w_1: u32) => {
        *i_0 = crate::agg::plan::host::inlines::sift_int_key(u64::from(w_1), u_0);
    };
    sift_pg_f2exec_agg_pgexpr_exec(p_0: *mut PgNode, b_0: *mut bool) => {
        *b_0 = crate::agg::plan::s1::exports::sift_agg_pgexpr_exec(p_0.cast());
    };
    sift_pg_f2exec_agg_pgexpr_reset_cache(p_0: *mut SiftAggPgExpr) => {
        crate::agg::plan::s1::exports::sift_agg_pgexpr_reset_cache(p_0.cast());
    };
    sift_pg_f2exec_agg_pgexpr_open(p_0: *mut *mut HostMemCtx, p_1: *mut PlanState, p_2: *mut Expr, p_3: *mut PgList, p_4: *mut SiftAggPgIn, s_1: i32) => {
        let ren = crate::agg::plan::s1::exports::sift_agg_pgexpr_renumber(p_2.cast(), SIFT_AGG_PGX_RELID, 0, p_3.cast());
        *p_0 = crate::agg::plan::s1::exports::sift_agg_pgexpr_open((*p_0).cast(), p_1.cast(), ren.cast(), s_1, p_4.cast()).cast();
    };
    sift_pg_f2exec_agg_pgexpr_eval_one(p_0: *mut SiftAggPgExpr, p_1: *mut *const SiftVec) => {
        crate::agg::plan::s1::exports::sift_agg_pgexpr_eval_one((!p_0.is_null()).then(|| &mut *p_0.cast()), p_1.cast(), 0);
    };
    sift_pg_f2exec_agg_folds_overflow(p_0: *mut *mut SiftAggCall, w_0: *mut u32, w_1: *mut u32, b_0: *mut bool, b_1: *mut bool, b_2: *mut bool) => {
        let call = &*(*p_0).cast::<CSiftAggCall>();
        *b_0 = sift_pg_agg_exec::par::fold::group_is_gen(call);
        *b_1 = (call.kind >= SAGG_STDDEV_POP && call.kind <= SAGG_BOOL_AND)
            || call.kind == SAGG_COUNT_ROWS
            || sift_pg_agg_exec::par::fold::group_is_text_slot(call);
        let base = match call.kind { SAGG_SUM_DISTINCT => SAGG_SUM, SAGG_AVG_DISTINCT => SAGG_AVG, k => k };
        *b_2 = (base == SAGG_SUM || base == SAGG_AVG || (call.kind >= SAGG_STDDEV_POP && call.kind <= SAGG_VAR_SAMP))
            && crate::agg::plan::bridge::support::sift_agg_class(call.arg.typid) as u32 == SAGG_C_F64;
        *w_0 = sift_pg_agg_exec::abi::inline::group_acc_op(call);
        *w_1 = sift_pg_agg_exec::abi::inline::sift_agg_nan_op(call);
        *p_0 = ptr::null_mut();
    };
    sift_pg_f2exec_set_covers_i64(p_0: *mut i64, i_0: i64, i_1: i64, w_1: u32, b_0: *mut bool) => {
        let slice = if p_0.is_null() || w_1 == 0 { &[][..] } else { core::slice::from_raw_parts(p_0, w_1 as usize) };
        *b_0 = set_covers_i64(slice, i_0, i_1);
    };
    sift_pg_f2exec_agg_star_scan_keys(p_0: *mut *mut RawVoid, p_1: *mut HostRel, p_2: *mut ScanKeyData, s_1: i32, s_2: i32, s_3: *mut i32) => {
        *p_0 = crate::agg::plan::pb::exports::card::sift_agg_star_scan_keys((*p_0).cast(), p_1, p_2.cast(), s_1, s_2 as u32, s_3).cast();
    };
    sift_pg_f2exec_sink(p_0: *mut SiftAggPipe, p_1: *mut SiftBatchSel) => {
        let pipe = &*p_0.cast::<CSiftAggPipe>();
        if !pipe.sink.is_null() {
            let f: extern "C-unwind" fn(*mut RawVoid, *const RawVoid, *mut RawVoid, *mut RawVoid) = fn_from_ptr(pipe.sink.cast_mut().cast());
            f(pipe.sink_arg, p_1.cast(), pipe.keyvec.cast(), pipe.argvec.cast());
        }
    };
    sift_pg_f2exec_agg_bq_open(p_0: *mut *mut RawVoid, p_1: *mut SiftAggInput, p_2: *mut RawVoid, p_3: *mut RawVoid) => {
        let spec = &*(*(*p_0).cast::<CUnRun>()).spec;
        *p_0 = crate::agg::plan::qual::exports::sift_agg_bq_open(
            CurrentMemoryContext.cast(),
            spec.vqual.cast(),
            p_1.cast(),
            fn_from_ptr(p_2.cast()),
            p_3,
            spec.exec.cast(),
            spec.vqual_ordered,
        ).cast();
    };
    sift_pg_f2exec_agg_bq_filter(p_0: *mut SiftAggBq, p_1: *mut SiftBatchSel) => {
        crate::agg::plan::qual::exports::sift_agg_bq_filter(p_0.cast(), p_1.cast());
    };
    sift_pg_f2exec_agg_elem_eval(p_0: *mut SiftAggElemEval, p_1: *mut SiftVec, p_2: *mut SiftUnnestIn, p_3: *mut u64, w_1: u32, w_2: u32) => {
        crate::agg::plan::unnest::test_eval::sift_agg_elem_eval(
            PgRef::from_raw(p_0.cast()),
            PgRef::from_raw(p_1.cast()),
            w_1,
            w_2,
            (!p_2.is_null()).then(|| &*p_2.cast()),
            PgRef::from_raw(p_3),
        );
    };
    sift_pg_f2exec_agg_elem_col_vec(p_0: *mut SiftAggXElem, p_1: *mut RawVoid, p_2: *mut u64, p_3: *mut HostMemCtx, p_4: *mut *mut SiftVec, w_1: u32, w_2: u32, s_1: i32) => {
        *(*p_4).cast() = crate::agg::plan::unnest::elements::sift_agg_elem_col_vec(
            (!p_0.is_null()).then(|| &*p_0.cast()),
            s_1,
            w_1,
            PgRef::from_raw(p_1.cast()),
            PgRef::from_raw(p_2),
            w_2,
            PgRef::from_raw(p_3),
        );
    };
    sift_pg_f2exec_f2_agg_zone_tests(p_0: *mut *mut RawVoid, p_1: *mut HostRel, p_2: *mut SiftAggStarRun, p_3: *mut SiftAggScanStats, s_1: *mut i32) => {
        *p_0 = crate::f2::agg::scan::zones::sift_f2_agg_zone_tests(
            (!(*p_0).is_null()).then(|| &*(*p_0).cast()),
            p_1.as_mut(),
            p_2.as_ref(),
            s_1.as_mut(),
            (!p_3.is_null()).then(|| &mut *p_3.cast()),
        ).cast_mut().cast();
    };
    sift_pg_f2exec_un_setup(p_0: *mut SiftUnEmit, p_1: *mut SiftUnLayout, p_2: *mut SiftAggGroup, p_3: *mut SiftAggStarRun) => {
        crate::agg::plan::unnest::pairs::sift_un_setup(
            (!p_0.is_null()).then(|| &mut *p_0.cast()),
            (!p_1.is_null()).then(|| &*p_1.cast()),
            PgRef::from_raw(p_2),
            PgRef::from_raw(p_3),
        );
    };
    sift_pg_f2exec_un_emit_pairs(p_0: *mut SiftUnEmit, p_1: *mut SiftVec, p_2: *mut SiftVec, w_1: u32) => {
        crate::agg::plan::unnest::pairs_emit::sift_un_emit_pairs(
            (!p_0.is_null()).then(|| &*p_0.cast()),
            PgRef::from_raw(p_1.cast()),
            PgRef::from_raw(p_2.cast()),
            w_1,
        );
    };
    sift_pg_f2exec_un_pair_buf_flush(p_0: *mut SiftUnPairBuf, p_1: *mut SiftUnEmit, p_2: *mut SiftVec) => {
        crate::agg::plan::unnest::pairs_emit::sift_un_pair_buf_flush(
            (!p_0.is_null()).then(|| &mut *p_0.cast()),
            (!p_1.is_null()).then(|| &*p_1.cast()),
            PgRef::from_raw(p_2.cast()),
        );
    };
    sift_pg_f2exec_un_pair_buf_push(p_0: *mut SiftUnPairBuf, p_1: *mut SiftUnEmit, p_2: *mut SiftVec, p_3: *mut SiftVec, w_1: u32, w_2: u32) => {
        crate::agg::plan::unnest::pairs_emit::sift_un_pair_buf_push(
            (!p_0.is_null()).then(|| &mut *p_0.cast()),
            (!p_1.is_null()).then(|| &*p_1.cast()),
            PgRef::from_raw(p_2.cast()),
            PgRef::from_raw(p_3.cast()),
            w_1,
            w_2,
        );
    };
    sift_pg_f2exec_un_emit_chunk_batched(p_0: *mut SiftUnPairBuf, p_1: *mut SiftUnEmit, p_2: *mut SiftVec, p_3: *mut SiftVec, p_4: *mut u64, p_5: *mut *mut PgErrorData, w_0: *mut u32, w_1: u32, w_2: u32) => {
        *w_0 = crate::agg::plan::unnest::pairs_emit::sift_un_emit_chunk_batched(
            (!p_0.is_null()).then(|| &mut *p_0.cast()),
            (!p_1.is_null()).then(|| &*p_1.cast()),
            PgRef::from_raw(p_2.cast()),
            PgRef::from_raw(p_3.cast()),
            PgRef::from_raw(p_4),
            w_1,
            w_2,
            PgRef::from_raw(p_5),
        );
    };
    sift_pg_f2exec_un_month_column(p_0: *mut SiftUnEmit, p_1: *mut SiftVec, p_2: *mut u64, p_3: *mut HostMemCtx, p_4: *mut *mut SiftVec, w_1: u32, s_1: i32) => {
        *(*p_4).cast() = crate::agg::plan::unnest::pairs::sift_un_month_column(
            (!p_0.is_null()).then(|| &mut *p_0.cast()),
            s_1,
            (!p_1.is_null()).then(|| &*p_1.cast()),
            w_1 as i32,
            PgRef::from_raw(p_2),
            PgRef::from_raw(p_3),
        );
    };
    sift_pg_f2exec_un_pairs_new(p_0: *mut *mut RawVoid, w_1: u32, s_1: i32, s_2: i32) => {
        *p_0 = crate::agg::plan::unnest::pairs::sift_un_pairs_new(CurrentMemoryContext.cast(), (*p_0).cast(), s_1, s_2, w_1).cast();
    };
    sift_pg_f2exec_agg_exec_context(p_0: *mut *mut RawVoid) => {
        *p_0 = crate::agg::plan::node::misc::sift_agg_exec_context(PgRef::from_raw((*p_0).cast())).map_or(ptr::null_mut(), |p| p.as_ptr());
    };
    sift_pg_f2exec_agg_recfn_new(p_0: *mut *mut RawVoid, p_1: *mut PgList) => {
        *p_0 = crate::agg::plan::unnest::recordset::sift_agg_recfn_new(
            PgRef::from_raw(CurrentMemoryContext.cast()),
            (!(*p_0).is_null()).then(|| &*(*p_0).cast()),
            PgRef::from_raw(p_1),
        ).map_or(ptr::null_mut(), |p| p.as_ptr().cast());
    };
    sift_pg_f2exec_exec_prepare_expr(p_0: *mut *mut Expr, p_1: *mut EState) => {
        *p_0 = ExecPrepareExpr(*p_0, p_1).cast();
    };
    sift_pg_f2exec_agg_late_probe_open(p_0: *mut *mut PgList, p_1: *mut PgList, p_2: *mut EState, p_3: *mut SiftAggRecFn) => {
        if !p_3.is_null() { (*p_3.cast::<CSiftAggRecFn>()).need_val = !p_1.is_null(); }
        *p_0 = crate::agg::plan::unnest::late::sift_agg_late_probe_open(
            PgRef::from_raw((*p_0).cast()),
            PgRef::from_raw(p_1.cast()),
            PgRef::from_raw(p_2.cast()),
            PgRef::from_raw(p_3.cast()),
        ).map_or(ptr::null_mut(), |p| p.as_ptr().cast());
    };
    sift_pg_f2exec_agg_recfn_free(p_0: *mut SiftAggRecFn) => {
        crate::agg::plan::unnest::recordset::sift_agg_recfn_free(PgRef::from_raw(p_0.cast()));
    };
    sift_pg_f2exec_agg_row_tests_open_exec(p_0: *mut UnRun, p_1: *mut RawVoid, p_2: *mut RawVoid) => {
        let u = &mut *p_0.cast::<CUnRun>();
        u.tests = crate::agg::plan::unnest::test_eval::sift_agg_row_tests_open_exec(
            PgRef::from_raw(CurrentMemoryContext.cast()),
            (!u.spec.is_null()).then(|| &*u.spec.cast()),
        ).map_or(ptr::null_mut(), |p| p.as_ptr().cast());
        crate::agg::plan::unnest::test_eval::sift_agg_row_tests_bind_dims(
            PgRef::from_raw(u.tests.cast()),
            PgRef::from_raw(u.star.cast()),
            fn_from_ptr(p_1.cast()),
            PgRef::from_raw(p_2.cast()),
        );
    };
    sift_pg_f2exec_agg_row_tests_eval_mask(p_0: *mut UnRun, p_1: *mut SiftAggStreamIn, w_1: u32) => {
        let u = &mut *p_0.cast::<CUnRun>();
        crate::agg::plan::unnest::test_eval::sift_agg_row_tests_eval_mask(
            PgRef::from_raw(u.tests.cast()),
            PgRef::from_raw(p_1.cast()),
            PgRef::from_raw(u.fv.cast()),
            PgRef::from_raw(u.outer_slot.as_ptr().cast_mut()),
            PgRef::from_raw(u.held.as_ptr().cast_mut()),
            w_1,
            PgRef::from_raw(u.yes.as_mut_ptr()),
            PgRef::from_raw(u.known.as_mut_ptr()),
        );
    };
    sift_pg_f2exec_vx_out_init(p_0: *mut SiftVxOut, p_1: *mut HostMemCtx) => {
        sift_pg_agg_exec::vexpr::expr_str::sift_vx_out_init(p_0.cast(), p_1);
    };
    sift_pg_f2exec_pdel_lookup(p_0: *mut *mut SiftPendDelIndex, p_1: *mut RawVoid) => {
        #[cfg(feature = "testing")]
        {
            static RID: OnceLock<Option<usize>> = OnceLock::new();
            if let Some(id) = *RID.get_or_init(|| sift_pg_runtime::crt::host::cache_prog::resolve_resource_id(b"col.stage.delete", b"pdel_lookup.visits")) {
                sift_pg_runtime::crt::host::cache_prog::inc_resource_visit(id);
            }
        }
        let lookup = *p_0;
        *p_0 = if lookup.is_null() {
            ptr::null_mut()
        } else {
            let px = palloc0(size_of::<CSiftPendDelIndex>()).cast::<CSiftPendDelIndex>();
            (*px).lookup = Some(fn_from_ptr(lookup.cast()));
            (*px).arg = p_1;
            (*px).tid_max = u64::MAX;
            (*px).blk_bloom = u64::MAX;
            px.cast()
        };
    };
    sift_pg_f2exec_agg_spec_vatt_col(p_0: *mut SiftAggSpec, p_1: *mut *mut SiftAggCol, w_1: u32, s_1: i32, s_2: i32) => {
        use sift_pg_base::abi::agg_types::CSiftAggCol;
        const JVIRT: i32 = 3 << 13;
        const JSPAN: i32 = 1024;
        const JPRES: i32 = JVIRT + 4 * JSPAN;
        const JINT: i32 = JVIRT + 6 * JSPAN;
        const JMEM: i32 = JVIRT + 7 * JSPAN;
        let col = if s_1 >= JMEM {
            let at = (s_1 - JMEM) / 2;
            let jm = (*p_0.cast::<CSiftAggSpec>()).jmembers.cast::<List>();
            let m = (*(*jm).elements.add(at as usize)).ptr_value.cast::<List>();
            let e = (*m).elements;
            let iv = |idx: usize| (*(*e.add(idx)).ptr_value.cast::<Integer>()).ival;
            CSiftAggCol {
                attno: iv(0),
                typid: iv(2) as u32,
                jleaf: iv(1) + 1,
                jmember: at + 1,
                jsonb_cast: (s_1 - JMEM) % 2 == 1,
                ..Default::default()
            }
        } else {
            CSiftAggCol {
                attno: s_1,
                typid: w_1,
                scale: s_2,
                jleaf: (s_1 - JVIRT) % JSPAN + 1,
                jtype: (JVIRT..(JVIRT + JSPAN)).contains(&s_1) || (JPRES..(JPRES + JSPAN)).contains(&s_1),
                jint: (JINT..(JINT + JSPAN)).contains(&s_1),
                ..Default::default()
            }
        };
        *(*p_1).cast::<CSiftAggCol>() = col;
    };
    sift_pg_f2exec_f2_agg_doc_cache_get(p_0: *mut *mut RawVoid, p_1: *mut HostMemCtx, u_0: u64, s_1: i32) => {
        let u = &mut *(*p_0).cast::<CUnRun>();
        *p_0 = crate::f2::agg::scan::fill::member::sift_f2_agg_doc_cache_get(
            (&raw mut u.vet).cast(),
            u.stats.cast(),
            p_1,
            (&raw mut u.doc_cache).cast(),
            &raw mut u.doc_cache_n,
            &raw mut u.doc_cache_cap,
            &raw mut u.doc_cache_has_tid,
            &raw mut u.doc_cache_last_tid,
            s_1 as AttrNumber,
            u_0,
        ).cast();
    };
    sift_pg_f2exec_agg_json_payload_member(p_0: *mut c_char, p_1: *mut PgList, p_2: *mut HostMemCtx, p_3: *mut *mut c_char, w_1: u32, w_2: *mut u32, b_0: *mut bool) => {
        *b_0 = crate::agg::plan::qual::exports::sift_agg_json_payload_member(p_0, w_1, p_1.cast(), p_2.cast(), p_3.cast(), w_2);
    };
    sift_pg_f2exec_agg_json_array_length(p_0: *mut c_char, p_1: *mut HostMemCtx, i_0: *mut i64, w_1: u32, b_0: *mut bool) => {
        *b_0 = crate::agg::plan::fuse::show::sift_agg_json_array_length(p_0, w_1, p_1, i_0);
    };
}

pub(super) const DERIVED_EXEC_HOST: DerivedExecHost = DerivedExecHost {
    sift_pg_f2exec_scope_legs,
    sift_pg_f2exec_agg_route_keys,
    sift_pg_f2exec_agg_vec_put_datum,
    sift_pg_f2exec_make_attrmap,
    sift_pg_f2exec_scope_specs,
    sift_pg_f2exec_scan_key_init,
    sift_pg_f2exec_index_beginscan,
    sift_pg_f2exec_agg_input_init_rel,
    sift_pg_f2exec_agg_bounds_of,
    sift_pg_f2exec_agg_or_ranges_of,
    sift_pg_f2exec_agg_input_attno,
    sift_pg_f2exec_preagg_cost_synopsis_read_meta,
    sift_pg_f2exec_list_lookup_predicate,
    sift_pg_f2exec_list_lookup_simplify_notnull_coalesce,
    sift_pg_f2exec_list_lookup_notnull_tautology,
    sift_pg_f2exec_list_lookup_option,
    sift_pg_f2exec_derived_cache_open,
    sift_pg_f2exec_derived_cache_close,
    sift_pg_f2exec_derived_list_matches_view,
    sift_pg_f2exec_par_pool_wait,
    sift_pg_f2exec_preagg_stored_open_shared,
    sift_pg_f2exec_preagg_stored_can_open,
    sift_pg_open_derived_list,
    sift_pg_f2exec_preagg_stored_close,
    sift_pg_f2exec_preagg_stored_close_list,
    sift_pg_f2exec_derived_list_close,
    sift_pg_f2exec_derived_list_unlock,
    sift_pg_f2exec_derived_list_release,
    sift_pg_f2exec_derived_list_load_deps,
    sift_pg_f2exec_derived_list_mvcc_bypass,
    sift_pg_f2exec_agg_star_open_raw,
    sift_pg_f2exec_agg_star_next_raw,
    sift_pg_f2exec_agg_star_attach,
    sift_pg_f2exec_outer_plan_state,
    sift_pg_f2exec_exec_rt_fetch,
    sift_pg_f2exec_paramno,
    sift_pg_f2exec_int_key,
    sift_pg_f2exec_int_key_202_1,
    sift_pg_f2exec_agg_pgexpr_exec,
    sift_pg_f2exec_agg_pgexpr_reset_cache,
    sift_pg_f2exec_agg_pgexpr_open,
    sift_pg_f2exec_agg_pgexpr_eval_one,
    sift_pg_f2exec_agg_folds_overflow,
    sift_pg_f2exec_set_covers_i64,
    sift_pg_f2exec_agg_star_scan_keys,
    sift_pg_f2exec_sink,
    sift_pg_f2exec_agg_bq_open,
    sift_pg_f2exec_agg_bq_filter,
    sift_pg_f2exec_agg_elem_eval,
    sift_pg_f2exec_agg_elem_col_vec,
    sift_pg_f2exec_f2_agg_zone_tests,
    sift_pg_f2exec_un_setup,
    sift_pg_f2exec_un_emit_pairs,
    sift_pg_f2exec_un_pair_buf_flush,
    sift_pg_f2exec_un_pair_buf_push,
    sift_pg_f2exec_un_emit_chunk_batched,
    sift_pg_f2exec_un_month_column,
    sift_pg_f2exec_un_pairs_new,
    sift_pg_f2exec_agg_exec_context,
    sift_pg_f2exec_agg_recfn_new,
    sift_pg_f2exec_exec_prepare_expr,
    sift_pg_f2exec_agg_late_probe_open,
    sift_pg_f2exec_agg_recfn_free,
    sift_pg_f2exec_agg_row_tests_open_exec,
    sift_pg_f2exec_agg_row_tests_eval_mask,
    sift_pg_f2exec_vx_out_init,
    sift_pg_f2exec_pdel_lookup,
    sift_pg_f2exec_agg_spec_vatt_col,
    sift_pg_f2exec_f2_agg_doc_cache_get,
    sift_pg_f2exec_agg_json_payload_member,
    sift_pg_f2exec_agg_json_array_length,
};
