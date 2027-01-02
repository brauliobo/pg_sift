//! Rust port of CTE, adaptive-plan, explain, refusal, and qual-selectivity leaves from `postgres/plan/path/hybrid.c`.

use crate::plan::abi::rewrite::{CAggPlan, ResolveColumn};
use crate::plan::host::operations::requests::ApCtePredicate;
use crate::plan::host::pg::{ApCteRead, RelationStatsHook, try_pg};
use crate::plan::ir::emit::CScanMemo;
use crate::plan::pb::exports::card::cte_runs_agg_scan;
use crate::plan::pb::exports::{sift_agg_arms_restore, sift_agg_arms_save};
use crate::plan::unnest::jsonb_seed::sift_agg_unnest_column;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{PgNode, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::agg_types::CSiftAggCol;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::mcxt_switch;
use sift_pg_sys::pg::{self as sys, NodeTag};

const SAGG_SRC_ELEM: u32 = 3;
const SIFT_AGG_ELEM_VATT: i16 = 25_000;
const NAMEDATALEN: usize = 64;

#[repr(C)]
struct ApAdaptiveCx18 {
    query_string: *const c_char,
    cursor_options: c_int,
    bound_params: sys::ParamListInfo,
    cx: sys::MemoryContext,
    caller: sys::MemoryContext,
    runs_agg: unsafe extern "C-unwind" fn(*const sys::PlannedStmt) -> bool,
}

#[repr(C)]
struct ApAdaptiveCx19 {
    query_string: *const c_char,
    cursor_options: c_int,
    bound_params: sys::ParamListInfo,
    es: *mut c_void,
    cx: sys::MemoryContext,
    caller: sys::MemoryContext,
    runs_agg: unsafe extern "C-unwind" fn(*const sys::PlannedStmt) -> bool,
}

impl ApAdaptiveCx18 {
    #[allow(clippy::type_complexity)]
    unsafe fn fields(
        ac: *const c_void,
    ) -> (
        *const c_char,
        c_int,
        sys::ParamListInfo,
        *mut c_void,
        sys::MemoryContext,
        sys::MemoryContext,
        unsafe extern "C-unwind" fn(*const sys::PlannedStmt) -> bool,
    ) {
        unsafe {
            if sift_pg_sys::version::IS_PG19 {
                let a = &*ac.cast::<ApAdaptiveCx19>();
                (a.query_string, a.cursor_options, a.bound_params, a.es, a.cx, a.caller, a.runs_agg)
            } else {
                let a = &*ac.cast::<ApAdaptiveCx18>();
                (a.query_string, a.cursor_options, a.bound_params, ptr::null_mut(), a.cx, a.caller, a.runs_agg)
            }
        }
    }
}

#[repr(C)]
struct ApUnnestMutCx {
    p: *mut CAggPlan,
    in_short: c_int,
}

#[repr(C)]
struct CteName {
    owner: *const sys::Query,
    name: [c_char; NAMEDATALEN],
}

#[repr(C)]
struct ApNamedCte {
    key: CteName,
    cte: *const sys::CommonTableExpr,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct CteKey {
    owner: *const sys::Query,
    cte: *const sys::CommonTableExpr,
}

#[repr(C)]
struct ScanWalk {
    memo: *mut CScanMemo,
    rewrite: *mut c_void,
    mark_cte: unsafe extern "C-unwind" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void),
    outer: *mut sys::List,
    scannable: bool,
    mat_agg_producer: bool,
    copies: c_int,
    body: *mut c_void,
    raises: bool,
    deps: *mut sys::List,
    hoist_quals: *const sys::List,
}

#[repr(C)]
struct CteWalkHead {
    top: *mut sys::Query,
    memo: *mut CScanMemo,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct SiftStoreAtt {
    attno: i16,
    typid: u32,
    typmod: i32,
    vec_type: u32,
    scale: i16,
    prec: u8,
    is_jsonb: bool,
}

type PlanHook18 =
    unsafe extern "C-unwind" fn(*mut sys::Query, *const c_char, c_int, sys::ParamListInfo) -> *mut sys::PlannedStmt;
type PlanHook19 = unsafe extern "C-unwind" fn(
    *mut sys::Query,
    *const c_char,
    c_int,
    sys::ParamListInfo,
    *mut c_void,
) -> *mut sys::PlannedStmt;

unsafe extern "C-unwind" {
    static mut sift_agg_force: bool;
    static mut sift_explain_refusals: bool;
    static mut sift_refuse_notice: bool;
    static mut sift_refuse_count: bool;
    static mut get_relation_stats_hook: Option<RelationStatsHook>;
    static cte_prev_planner_hook: *const c_void;
    #[cfg(feature = "testing")]
    static sift_test_col_rel_inval: bool;
    #[cfg(feature = "testing")]
    fn sift_col_test_inval(index: sys::Relation);
    fn sift_xact_callback(func: unsafe extern "C-unwind" fn(c_int, *mut c_void), arg: *mut c_void) -> c_int;
    fn sift_subxact_callback(func: unsafe extern "C-unwind" fn(c_int, u32, u32, *mut c_void), arg: *mut c_void);
    fn ap_pb_forget_arms_xact(ev: c_int, arg: *mut c_void);
    fn ap_pb_forget_arms_subxact(ev: c_int, s: u32, p: u32, arg: *mut c_void);
    fn ap_pb_assign_notice(v: bool, extra: *mut c_void);
    fn ap_pb_assign_count(v: bool, extra: *mut c_void);
    fn ap_pb_mark_cte_cb(q: *mut c_void, c: *mut c_void, r: *mut c_void, w: *mut c_void);
    fn sift_cte_reads_scannable_walker(n: *mut sys::Node, w: *mut ScanWalk) -> bool;
    fn sift_rs_cte_resolve_datum(
        cx: *mut c_void,
        expr: *const c_void,
        numeric: bool,
        column: *mut c_void,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

unsafe extern "C" fn ap_unnest_elem_mut(n: *mut PgNode, ctx: *mut PgNode) -> *mut PgNode {
    if n.is_null() {
        return ptr::null_mut();
    }
    unsafe {
        let n = n.cast::<sys::Node>();
        let c = &mut *ctx.cast::<ApUnnestMutCx>();
        let mut col: CSiftAggCol = core::mem::zeroed();
        let may_raise =
            c.in_short > 0 && crate::ile::safety::node_may_raise_impl(PgRef::from_raw(n.cast())).unwrap_or(true);
        let tag = (*n).type_;
        if !may_raise
            && matches!(tag, NodeTag::T_FuncExpr | NodeTag::T_CoerceViaIO | NodeTag::T_CaseExpr)
            && sift_agg_unnest_column(c.p.as_mut(), PgRef::from_raw(n.cast()), Some(&mut col))
            && col.src == SAGG_SRC_ELEM
        {
            let relid = (*(*c.p).elem_rel.cast::<sys::RelOptInfo>()).relid;
            return sys::makeVar(
                relid as c_int,
                SIFT_AGG_ELEM_VATT + col.slot as i16,
                col.typid,
                -1,
                sys::exprCollation(n),
                0,
            )
            .cast();
        }
        crate::plan::tail::lateral_arms::sift_agg_short_mutator(
            n.cast(),
            ap_unnest_elem_mut,
            ctx.cast(),
            (*c.p).root.cast(),
            &mut c.in_short,
        )
        .cast()
    }
}

unsafe extern "C" fn ap_resolve_datum_col_c(c: *mut c_void, e: *const sys::Expr, n: bool, o: *mut CSiftAggCol) -> bool {
    let mut resolved = false;
    let mut eb = SiftErrBuf::uninit_header();
    let st = unsafe { sift_rs_cte_resolve_datum(c, e.cast(), n, o.cast(), &mut resolved, eb.as_mut_ptr()) };
    if st != SiftStatus::Ok {
        let err = sift_pg_base::pg::error::err_from_buf(st, &eb);
        return sift_pg_base::pg::error::callback_result(Err(err));
    }
    resolved
}

pub(crate) fn cte_index_relation(a: &mut ApCtePredicate) -> Result<(), SiftError> {
    try_pg(|| unsafe {
        let rel = a.node.cast::<sys::RelationData>();
        a.predicate = if sift_pg_col::am::index_api::sift_col_is_index(rel.cast()) {
            sift_pg_col::am::index_api::sift_col_plan_rel(rel.cast()) as usize as u64
        } else {
            0
        };
    })
}

pub(crate) fn cte_runs_agg(a: &mut ApCtePredicate) -> Result<(), SiftError> {
    try_pg(|| unsafe {
        let (_, _, _, _, _, _, runs_agg) = ApAdaptiveCx18::fields(a.node.cast());
        a.predicate = u64::from(runs_agg(a.context.cast()));
    })
}

pub(crate) fn cte_column_scale(a: &mut ApCtePredicate) -> Result<(), SiftError> {
    try_pg(|| unsafe {
        let plan = &*a.node.cast::<CAggPlan>();
        let att = a.attribute as usize;
        let scale = if !plan.sch.leaves.is_null() {
            let leaves = &*plan
                .sch
                .leaves
                .cast::<sift_pg_base::abi::shared_types::CSiftColSchema<sift_pg_core::sys::root::col::abi::SiftColDef>>(
                );
            let first = *plan.sch.att_first.add(att) as usize;
            i16::from(leaves.cols()[first].scale)
        } else {
            (*plan.sch.atts.cast::<SiftStoreAtt>().add(att - 1)).scale
        };
        a.predicate = scale as u32 as u64;
    })
}

pub(crate) fn cte_plan(ac: *mut c_void, query: *mut c_void, plain: *mut c_void) -> Result<*mut PgNode, SiftError> {
    unsafe {
        let (query_string, cursor_options, bound_params, es, cx, caller, _) = ApAdaptiveCx18::fields(ac);
        let force = sift_agg_force;
        let saved = if !plain.is_null() { sift_agg_arms_save() } else { ptr::null_mut() };
        mcxt_switch(cx.cast());
        if !plain.is_null() {
            sift_agg_force = true;
        }
        let res = try_pg(|| {
            sift_pg_sys::version::hybrid_plan_base_call(query.cast(), query_string, cursor_options, bound_params, es)
        });
        if !plain.is_null() {
            sift_agg_force = force;
        }
        mcxt_switch(caller.cast());
        let stmt = res?;
        if !plain.is_null() {
            let res_cost = (*(*stmt).planTree).total_cost;
            let plain_cost = (*(*plain.cast::<sys::PlannedStmt>()).planTree).total_cost;
            try_pg(|| sift_agg_arms_restore(saved, None, 0, res_cost, plain_cost))?;
        }
        Ok(stmt.cast())
    }
}

pub(crate) fn cte_plan_context(ac: *mut c_void) -> Result<*mut PgNode, SiftError> {
    let (_, _, _, _, cx, _, _) = unsafe { ApAdaptiveCx18::fields(ac) };
    Ok(cx.cast())
}

pub(crate) fn cte_memo_tables(memo: *mut c_void) -> Result<(), SiftError> {
    try_pg(|| unsafe {
        let m = &mut *memo.cast::<CScanMemo>();
        m.ctes = crate::plan::host::scope::run::sift_cte_scan_memo_table(
            c"sift CTE dependencies".as_ptr(),
            size_of::<CteKey>(),
            size_of::<crate::plan::cte::fields::CteRead>(),
        )
        .cast();
        m.names = crate::plan::host::scope::run::sift_cte_scan_memo_table(
            c"sift CTE names".as_ptr(),
            size_of::<CteName>(),
            size_of::<ApNamedCte>(),
        )
        .cast();
    })
}

pub(crate) fn cte_read_enter(memo: *mut c_void, owner: *mut c_void, cte: *mut c_void) -> Result<ApCteRead, SiftError> {
    try_pg(|| unsafe {
        let m = &*memo.cast::<CScanMemo>();
        let k = CteKey { owner: owner.cast(), cte: cte.cast() };
        let mut found = false;
        let read = sys::hash_search(m.ctes.cast(), ptr::from_ref(&k).cast(), sys::HASHACTION::HASH_ENTER, &mut found)
            .cast::<crate::plan::cte::fields::CteRead>();
        if !found {
            ptr::write_bytes(read, 0, 1);
            *read.cast::<CteKey>() = k;
            (*read).copies = 1;
        }
        ApCteRead { read: read.cast(), found }
    })
}

pub(crate) fn cte_mark(
    walk: *mut c_void,
    owner: *mut c_void,
    cte: *mut c_void,
    read: *mut c_void,
) -> Result<(), SiftError> {
    try_pg(|| unsafe {
        let w = &*walk.cast::<ScanWalk>();
        (w.mark_cte)(owner, cte, read, w.rewrite);
    })
}

pub(crate) fn swap_relation_stats_hook(
    hook: Option<RelationStatsHook>,
) -> Result<Option<RelationStatsHook>, SiftError> {
    unsafe {
        let prev = get_relation_stats_hook;
        get_relation_stats_hook = hook;
        Ok(prev)
    }
}

pub(crate) fn cte_member_col(plan: *mut c_void, attno: i32, column: *mut PgNode) -> Result<(), SiftError> {
    try_pg(|| unsafe {
        *column.cast::<CSiftAggCol>() = super::spec_member_col(&(*plan.cast::<CAggPlan>()).spec, attno);
    })
}

pub(crate) fn cte_datum_resolver() -> Result<Option<ResolveColumn>, SiftError> {
    Ok(Some(ap_resolve_datum_col_c))
}

pub(crate) fn cte_unnest_elems(plan: *mut c_void, node: *mut c_void) -> Result<*mut PgNode, SiftError> {
    try_pg(|| unsafe {
        let mut cx = ApUnnestMutCx { p: plan.cast(), in_short: 0 };
        ap_unnest_elem_mut(node.cast(), ptr::from_mut(&mut cx).cast())
    })
}

pub(crate) fn cte_copy_att(dst: *mut PgNode, index: i64, src: *mut PgNode, attribute: i64) -> Result<(), SiftError> {
    unsafe {
        let d = dst.cast::<SiftStoreAtt>().add(index as usize);
        *d = *src.cast::<SiftStoreAtt>().add(attribute as usize);
        (*d).attno = (index + 1) as i16;
    }
    Ok(())
}

pub(crate) fn cte_test_inval(relid: u32, index: *mut PgNode) -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    {
        try_pg(|| unsafe {
            if !index.is_null() {
                sift_col_test_inval(index.cast());
            } else if sift_test_col_rel_inval {
                sys::RelationCacheInvalidateEntry(relid);
            }
        })
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = (relid, index);
        Ok(())
    }
}

pub(crate) fn replan(
    raw: *mut PgNode,
    sql: *const c_char,
    types: *const u32,
    ntypes: c_int,
    params: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    unsafe {
        let layout = sift_pg_sys::pg_layout();
        let nest = sys::NewGUCNestLevel();
        let res = try_pg(|| {
            let _ = sys::set_config_option(
                c"enable_seqscan".as_ptr(),
                c"off".as_ptr(),
                sys::GucContext(layout.pgc_userset as u32),
                sys::GucSource(layout.pgc_s_session as u32),
                sys::GucAction(layout.guc_action_save as u32),
                true,
                0,
                false,
            );
            let copied = sys::copyObjectImpl(raw.cast());
            let rewritten = sys::pg_analyze_and_rewrite_fixedparams(copied.cast(), sql, types, ntypes, ptr::null_mut());
            let plans = sys::pg_plan_queries(rewritten, sql, layout.cursor_opt_parallel_ok, params.cast());
            let mut ag: *mut sys::PlannedStmt = ptr::null_mut();
            if !plans.is_null() {
                for i in 0..(*plans).length {
                    let p2 = (*(*plans).elements.add(i as usize)).ptr_value.cast::<sys::PlannedStmt>();
                    if (*p2).commandType == sys::CmdType::CMD_SELECT {
                        ag = p2;
                    }
                }
            }
            ag.cast()
        });
        let _ = try_pg(|| sys::AtEOXact_GUC(false, nest));
        res
    }
}

pub(crate) fn explain_parse(fcinfo: *mut c_void) -> Result<(*mut PgNode, *const c_char), SiftError> {
    try_pg(|| unsafe {
        let fc = fcinfo.cast::<sys::FunctionCallInfoBaseData>();
        let arg0 = (*(*fc).args.as_ptr()).value;
        let sql = sys::text_to_cstring(sys::pg_detoast_datum_packed(arg0 as *mut sys::varlena));
        let ts = sys::pg_parse_query(sql);
        let layout = sift_pg_sys::pg_layout();
        let raw = if !ts.is_null() && (*ts).length == 1 {
            (*(*ts).elements.add(0)).ptr_value.cast::<sys::RawStmt>()
        } else {
            ptr::null_mut()
        };
        let ok = !raw.is_null() && !(*raw).stmt.is_null() && {
            let t = (*(*raw).stmt).type_.0 as i32;
            t == layout.t_selectstmt || t == layout.t_executestmt
        };
        if !ok {
            super::pg_ereport_err(
                sys::ERRCODE_FEATURE_NOT_SUPPORTED as c_int,
                c"sift.explain_why takes one SELECT statement or the EXECUTE of a prepared one",
                None,
                Some(c"Pass the text of a single SELECT, without a second statement; the SELECT of an INSERT, CREATE TABLE AS or a DELETE is explained by itself."),
            );
        }
        (raw.cast(), sql as *const c_char)
    })
}

pub(crate) fn explain_prepared(
    execute: *const PgNode,
    sql: *const c_char,
    out: &mut [*mut PgNode; 7],
) -> Result<i64, SiftError> {
    unsafe {
        let layout = sift_pg_sys::pg_layout();
        let es = execute.cast::<sift_pg_sys::ExecuteStmt>();
        let es_name = sift_pg_sys::pg_execute_stmt_name(es);
        let es_params = sift_pg_sys::pg_execute_stmt_params(es);
        let (en, ps, pst, est, pm, nparams) = try_pg(|| {
            let en = sys::FetchPreparedStatement(es_name, true);
            let ps = sift_pg_sys::pg_prep_stmt_plansource(en);
            let pst = sys::make_parsestate(ptr::null_mut());
            let est = sys::CreateExecutorState();
            let nparams = sift_pg_sys::pg_cps_num_params(ps);
            let pm = sys::makeParamList(nparams);
            if sift_pg_sys::pg_cps_command_tag(ps) != layout.cmdtag_select {
                let name_s = CStr::from_ptr(es_name).to_string_lossy();
                let hint = std::ffi::CString::new(format!("The prepared statement \"{name_s}\" is not a SELECT."))
                    .unwrap_or_default();
                super::pg_ereport_err(
                    sys::ERRCODE_FEATURE_NOT_SUPPORTED as c_int,
                    c"sift.explain_why takes the EXECUTE of a prepared SELECT",
                    None,
                    Some(&hint),
                );
            }
            sift_pg_sys::pg_set_parse_state_sourcetext(pst.cast(), sql);
            if nparams > 0 || !es_params.is_null() {
                let ex = sys::copyObjectImpl(es_params.cast()).cast::<sys::List>();
                let ex_len = if ex.is_null() { 0 } else { (*ex).length };
                if ex_len != nparams {
                    let sname = CStr::from_ptr(en.cast::<c_char>().add(layout.prep_stmt_name)).to_string_lossy();
                    let msg = std::ffi::CString::new(format!(
                        "wrong number of parameters for prepared statement \"{sname}\""
                    ))
                    .unwrap_or_default();
                    let det = std::ffi::CString::new(format!("Expected {nparams} parameters but got {ex_len}."))
                        .unwrap_or_default();
                    super::pg_ereport_err(sys::ERRCODE_SYNTAX_ERROR as c_int, &msg, Some(&det), None);
                }
                let ptypes = sift_pg_sys::pg_cps_param_types(ps);
                for i in 0..ex_len {
                    let nd = (*(*ex).elements.add(i as usize)).ptr_value.cast::<sys::Node>();
                    let mut e = sys::transformExpr(pst, nd, layout.expr_kind_execute_parameter);
                    let gt = sys::exprType(e);
                    let target_ty = *ptypes.add(i as usize);
                    e = sys::coerce_to_target_type(
                        pst,
                        e,
                        gt,
                        target_ty,
                        -1,
                        layout.coercion_assignment,
                        layout.coerce_implicit_cast,
                        -1,
                    );
                    if e.is_null() {
                        let gts = CStr::from_ptr(sys::format_type_be(gt)).to_string_lossy();
                        let tts = CStr::from_ptr(sys::format_type_be(target_ty)).to_string_lossy();
                        let msg = std::ffi::CString::new(format!(
                            "parameter ${} of type {gts} cannot be coerced to the expected type {tts}",
                            i + 1
                        ))
                        .unwrap_or_default();
                        if sys::errstart_cold(sys::ERROR as c_int, ptr::null()) {
                            sys::errcode(sys::ERRCODE_DATATYPE_MISMATCH as c_int);
                            sys::errmsg(c"%s".as_ptr(), msg.as_ptr());
                            sys::parser_errposition(pst, sys::exprLocation(nd));
                            sys::errfinish(c"cte_explain.rs".as_ptr(), 1, c"explain_prepared".as_ptr());
                        }
                    }
                    sys::assign_expr_collations(pst, e);
                    let state = sys::ExecPrepareExpr(e.cast(), est);
                    let ecxt = if (*est).es_per_tuple_exprcontext.is_null() {
                        sys::CreateExprContext(est)
                    } else {
                        (*est).es_per_tuple_exprcontext
                    };
                    let mut nl = false;
                    let old_cx = mcxt_switch((*ecxt).ecxt_per_tuple_memory.cast());
                    let val = (*state).evalfunc.unwrap_unchecked()(state, ecxt, &mut nl);
                    mcxt_switch(old_cx);
                    *(*pm).params.as_mut_ptr().add(i as usize) = sys::ParamExternData {
                        value: val,
                        isnull: nl,
                        pflags: layout.param_flag_const as u16,
                        ptype: target_ty,
                    };
                }
            }
            (en, ps, pst, est, pm, nparams)
        })?;
        let _ = (en, pst);
        let nest = sys::NewGUCNestLevel();
        let cp_res = try_pg(|| {
            let _ = sys::set_config_option(
                c"plan_cache_mode".as_ptr(),
                c"force_custom_plan".as_ptr(),
                sys::GucContext(layout.pgc_userset as u32),
                sys::GucSource(layout.pgc_s_session as u32),
                sys::GucAction(layout.guc_action_save as u32),
                true,
                0,
                false,
            );
            sift_explain_refusals = true;
            sys::GetCachedPlan(ps, pm, sys::CurrentResourceOwner, ptr::null_mut())
        });
        let _ = try_pg(|| sys::AtEOXact_GUC(false, nest));
        let cp = cp_res?;
        out[0] = sift_pg_sys::pg_cps_raw_parse_tree(ps).cast();
        out[1] = sift_pg_sys::pg_cps_query_string(ps).cast_mut().cast();
        out[2] = sift_pg_sys::pg_cp_stmt_list(cp).cast();
        out[3] = sift_pg_sys::pg_cps_param_types(ps).cast();
        out[4] = pm.cast();
        out[5] = cp.cast();
        out[6] = est.cast();
        Ok(i64::from(nparams))
    }
}

pub(crate) fn release_plan(cached: *mut PgNode, estate: *mut PgNode) -> Result<(), SiftError> {
    try_pg(|| unsafe {
        sys::ReleaseCachedPlan(cached.cast(), sys::CurrentResourceOwner);
        sys::FreeExecutorState(estate.cast());
    })
}

fn pg_notice(msg: &str, detail: Option<&str>, hint: Option<&str>) -> Result<(), SiftError> {
    let msg = std::ffi::CString::new(msg).unwrap_or_default();
    let detail = detail.map(|s| std::ffi::CString::new(s).unwrap_or_default());
    let hint = hint.map(|s| std::ffi::CString::new(s).unwrap_or_default());
    try_pg(|| unsafe {
        if sys::errstart(sys::NOTICE as c_int, ptr::null()) {
            sys::errmsg(c"%s".as_ptr(), msg.as_ptr());
            if let Some(ref d) = detail {
                sys::errdetail(c"%s".as_ptr(), d.as_ptr());
            }
            if let Some(ref h) = hint {
                sys::errhint(c"%s".as_ptr(), h.as_ptr());
            }
            sys::errfinish(c"cte_explain.rs".as_ptr(), 1, c"pg_notice".as_ptr());
        }
    })
}

pub(crate) fn refusal_notice(
    slug: *const c_char,
    reason: *const c_char,
    reason_len: c_int,
    arm: *const c_char,
    arm_len: c_int,
    action: *const c_char,
) -> Result<(), SiftError> {
    unsafe {
        let slug = CStr::from_ptr(slug).to_string_lossy();
        let reason = String::from_utf8_lossy(sift_pg_base::guard::opt_slice(reason.cast(), reason_len.max(0) as usize));
        let arm = String::from_utf8_lossy(sift_pg_base::guard::opt_slice(arm.cast(), arm_len.max(0) as usize));
        let action = CStr::from_ptr(action).to_string_lossy();
        pg_notice(
            &format!("Sift aggregate candidate declined [{slug}] — {reason}"),
            Some(&format!("arm: {arm}")),
            Some(&action),
        )
    }
}

pub(crate) fn define_refusal_gucs() -> Result<(), SiftError> {
    try_pg(|| unsafe {
        let layout = sift_pg_sys::pg_layout();
        let _ = sift_xact_callback(ap_pb_forget_arms_xact, ptr::null_mut());
        sift_subxact_callback(ap_pb_forget_arms_subxact, ptr::null_mut());
        sys::DefineCustomBoolVariable(
            c"sift.explain_refusals".as_ptr(),
            c"Reports as a notice why a query kept the normal plan instead of Custom Scan (SiftAgg): the first reason each candidate path gave up for.".as_ptr(),
            ptr::null(),
            ptr::addr_of_mut!(sift_refuse_notice),
            false,
            sys::GucContext(layout.pgc_userset as u32),
            0,
            None,
            Some(ap_pb_assign_notice),
            None,
        );
        sys::DefineCustomBoolVariable(
            c"sift.count_refusals".as_ptr(),
            c"Counts in sift.stats() why queries kept the normal plan (refused.<slug>, limit.<id>), without the notice of sift.explain_refusals.".as_ptr(),
            ptr::null(),
            ptr::addr_of_mut!(sift_refuse_count),
            false,
            sys::GucContext(layout.pgc_suset as u32),
            0,
            None,
            Some(ap_pb_assign_count),
            None,
        );
    })
}

pub(crate) fn scope_option_error(option: *const c_char, problem: *const c_char) -> Result<(), SiftError> {
    try_pg(|| unsafe {
        let opt_s = CStr::from_ptr(option).to_string_lossy();
        let prob_s = CStr::from_ptr(problem).to_string_lossy();
        let msg = std::ffi::CString::new(format!("invalid scope option \"{opt_s}\": {prob_s}")).unwrap_or_default();
        super::pg_ereport_err(sys::ERRCODE_INVALID_PARAMETER_VALUE as c_int, &msg, None, None);
    })
}

pub(crate) fn planner_hook(
    parse: *mut PgNode,
    sql: *const c_char,
    cursor_options: c_int,
    params: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    try_pg(|| unsafe {
        if !cte_prev_planner_hook.is_null() {
            if sift_pg_sys::version::IS_PG19 {
                let prev: PlanHook19 = core::mem::transmute(cte_prev_planner_hook);
                prev(parse.cast(), sql, cursor_options, params.cast(), ptr::null_mut()).cast()
            } else {
                let prev: PlanHook18 = core::mem::transmute(cte_prev_planner_hook);
                prev(parse.cast(), sql, cursor_options, params.cast()).cast()
            }
        } else {
            sift_pg_sys::version::standard_planner_call(parse.cast(), sql, cursor_options, params.cast()).cast()
        }
    })
}

pub(crate) fn cte_mark_scannable(query: *mut PgNode, walk: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    try_pg(|| unsafe {
        let w = &*walk.cast::<CteWalkHead>();
        let mut sc = ScanWalk {
            memo: w.memo,
            rewrite: walk.cast(),
            mark_cte: ap_pb_mark_cte_cb,
            outer: ptr::null_mut(),
            scannable: false,
            mat_agg_producer: false,
            copies: 0,
            body: ptr::null_mut(),
            raises: false,
            deps: ptr::null_mut(),
            hoist_quals: ptr::null(),
        };
        sift_cte_reads_scannable_walker(query.cast(), &mut sc);
        (*w.memo).with_queries.cast()
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn adaptive_plan(
    parse: *mut PgNode,
    sql: *const c_char,
    cursor_options: c_int,
    params: *mut PgNode,
    store: *mut PgNode,
    descriptor: *mut PgNode,
    context: *mut PgNode,
    parameters: *mut PgNode,
    environment: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    try_pg(|| unsafe {
        sift_pg_sys::version::adaptive_key_plan_call(
            parse.cast(),
            sql,
            cursor_options,
            params.cast(),
            store.cast(),
            descriptor.cast(),
            context.cast(),
            parameters.cast(),
            environment.cast(),
            cte_runs_agg_scan as *const c_void,
        )
        .cast()
    })
}

pub(crate) fn qual_sel(stmt: *const PgNode, qual: *mut PgNode, rid: u32, sri: u32) -> Result<(f64, f64), SiftError> {
    try_pg(|| unsafe {
        let ps = &*stmt.cast::<sys::PlannedStmt>();
        let mut glob: sys::PlannerGlobal = core::mem::zeroed();
        glob.type_ = NodeTag::T_PlannerGlobal;
        let mut parse: sys::Query = core::mem::zeroed();
        parse.type_ = NodeTag::T_Query;
        parse.rtable = ps.rtable;
        let mut pr: sys::PlannerInfo = core::mem::zeroed();
        pr.type_ = NodeTag::T_PlannerInfo;
        pr.glob = &mut glob;
        pr.parse = &mut parse;
        pr.simple_rel_array_size = (sri as c_int) + 1;
        let tp = sys::SearchSysCache1(sys::SysCacheIdentifier::RELOID, sys::ObjectIdGetDatum(rid));
        let (has_rd, rt, pages) = if !tp.is_null() {
            let rd = &*sys::GETSTRUCT::<sys::FormData_pg_class>(tp);
            let out = (true, f64::from(rd.reltuples).max(0.0), rd.relpages.max(1) as u32);
            sys::ReleaseSysCache(tp);
            out
        } else {
            (false, 0.0, 1u32)
        };
        let mut ro: sys::RelOptInfo = core::mem::zeroed();
        ro.type_ = NodeTag::T_RelOptInfo;
        ro.reloptkind = sys::RelOptKind::RELOPT_BASEREL;
        ro.relid = sri as sys::Index;
        ro.relids = sys::bms_make_singleton(sri as c_int);
        ro.rtekind = sys::RTEKind::RTE_RELATION;
        ro.tuples = rt;
        ro.rows = rt;
        ro.pages = pages;
        let arr_sz = pr.simple_rel_array_size as usize;
        let rtes = sys::palloc0(arr_sz * size_of::<*mut sys::RangeTblEntry>()).cast::<*mut sys::RangeTblEntry>();
        let rels = sys::palloc0(arr_sz * size_of::<*mut sys::RelOptInfo>()).cast::<*mut sys::RelOptInfo>();
        let rte = (*(*ps.rtable).elements.add((sri - 1) as usize)).ptr_value.cast::<sys::RangeTblEntry>();
        *rtes.add(sri as usize) = rte;
        *rels.add(sri as usize) = &mut ro;
        pr.simple_rte_array = rtes;
        pr.simple_rel_array = rels;
        let sel = if has_rd {
            sys::clauselist_selectivity(&mut pr, qual.cast(), sri as c_int, sys::JoinType::JOIN_INNER, ptr::null_mut())
        } else {
            1.0
        };
        sys::bms_free(ro.relids);
        sys::pfree(rels.cast());
        sys::pfree(rtes.cast());
        (sel, rt)
    })
}
