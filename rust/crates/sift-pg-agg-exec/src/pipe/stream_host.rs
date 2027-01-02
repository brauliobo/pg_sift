use crate::abi::agg::CSiftAggVexpr;
use crate::abi::pg_leaves::{c_try, fast_scan, list_iter_ptr, list_nth_ptr, node_fields, node_tag, u64_p};
use crate::host::{sift_datebin_raise, sift_mem_allocset_create};
pub(super) use crate::scan::direct::{next_column_batch as stream_next_batch, open_scan_close as stream_close_source};
use crate::shared::f1_abi_src::SiftAggInputC;
use crate::shared::ile_keys_src::CSiftAggRelSource;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::vexpr::eval::CSiftVexprCtx;
use crate::win::datebin::CSiftNumAvg;
use crate::win::partsort::{CSiftAggBatch, CSiftAggSource};
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use sift_abi::{
    HostMemCtx, HostPlannerInfo, HostRelOptInfo, PgCustomScanState, PgExecutorState, PgExplainState, PgList,
};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::planner::live;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_sys::pg;
use sift_vec::VEC_WORDS;

use super::stream_exec::{
    CSiftAggFifo, CSiftAggStreamSpec, FeedRs, StreamStateRs, sift_stream_emit_rs, sift_stream_feed_next_rs,
};
use super::stream_step::CSiftStreamExec;

pub(super) type PlanRoot<'a> = PgRef<'a, HostPlannerInfo>;
pub(super) type PlanRel<'a> = PgRef<'a, HostRelOptInfo>;
pub(super) type PgNodeRef<'a> = PgRef<'a, c_void>;
pub(super) type PgRawList<'a> = PgListRef<'a, c_void>;
pub(super) type StreamNode<'a> = PgRef<'a, PgCustomScanState>;
pub(super) type ExecStateRef<'a> = PgRef<'a, PgExecutorState>;
pub(super) type ExplainStateRef<'a> = PgRef<'a, PgExplainState>;

unsafe extern "C" {
    static sift_agg_stream_path_methods: c_void;
    static sift_agg_stream_plan_methods: c_void;
    fn sift_sql_pg_targets(
        rel: *mut c_void,
        out: *mut c_void,
        ex: *mut c_void,
        keys: *mut PgList,
        oid: u64,
        is_tbl: bool,
        valid: *mut bool,
        result: *mut *mut c_void,
        clauses: *mut *mut c_void,
        target: *mut *mut c_void,
    );
    fn sift_sql_pg_cost(
        r: *mut c_void,
        rel: *mut c_void,
        src: *mut c_void,
        sp: *mut c_void,
        input: *mut c_void,
        ql: *mut c_void,
        tl: *mut c_void,
        c: *mut f64,
        view: *mut c_void,
        ex: *mut c_void,
        keys: *mut c_void,
        valid: *mut bool,
        parallel: *mut bool,
        exact: *mut f64,
    );
    fn sift_sql_pg_fifo(cs: *mut c_void, rs: *mut c_void, fifo: *mut c_void, ctx: *mut c_void);
    fn sift_sql_pg_open(
        cx: *mut c_void,
        estate: *mut PgExecutorState,
        sp: *mut c_void,
        input: *mut c_void,
        quals: *mut PgList,
        old: *mut c_void,
        source: *mut *mut c_void,
        filters: *mut *mut c_void,
    );
    fn sift_sql_pg_get(cs: *mut c_void, fifo: *mut c_void, slot: *mut *mut c_void);
    fn sift_sql_pg_rescan(cs: *mut c_void, fifo: *mut c_void);
    fn sift_sql_pg_explain(list: *mut c_void, es: *mut PgExplainState, analyze: bool, groups: u64);
    fn sift_sql_pg_put(
        cs: *mut c_void,
        ctx: *mut c_void,
        fifo: *mut c_void,
        values: *mut PgList,
        nulls: *mut c_void,
        emit: bool,
    );
}

pub(super) struct BinFields<'a> {
    pub kind: i64,
    pub slot: c_int,
    pub time: i64,
    pub day: i32,
    pub month: i32,
    pub origin: i64,
    pub stride_null: bool,
    pub origin_null: bool,
    pub detail: Option<PgNodeRef<'a>>,
}

pub(super) struct AggFields<'a> {
    pub name: Option<&'a CStr>,
    pub filter: Option<PgNodeRef<'a>>,
    pub valid: bool,
    pub star: bool,
    pub typid: u32,
    pub count: c_int,
    pub slot: c_int,
}

pub(super) fn stream_sort_expression<'a>(
    root: PlanRoot<'a>,
    sgc: PgNodeRef<'a>,
) -> Result<(Option<PgNodeRef<'a>>, u32, bool, bool), SiftError> {
    unsafe {
        let parse = sift_pg_base::sys::pg_planner_parse(root.as_ptr().cast());
        let tlist = sift_pg_base::sys::pg_query_target_list(parse);
        let sortop = sift_pg_base::sys::pg_sgc_sortop(sgc.as_ptr().cast());
        let nulls = sift_pg_base::sys::pg_sgc_nulls_first(sgc.as_ptr().cast());
        let mut desc = false;
        let (expr, eq) = c_try(|| {
            let e = sift_pg_base::pg::server::get_sortgroupclause_expr(sgc.as_ptr().cast(), tlist.cast());
            let eq_op = crate::abi::pg_sys::get_equality_op_for_ordering_op(sortop, &raw mut desc);
            (e, eq_op)
        })?;
        Ok((PgRef::from_raw(expr.cast()), eq, desc, nulls))
    }
}

pub(super) fn stream_group_clauses<'a>(root: PlanRoot<'a>) -> Result<(PgRawList<'a>, bool), SiftError> {
    // SAFETY: `root` is a live `PlannerInfo` with valid `parse`.
    unsafe {
        let r = &*root.as_ptr().cast::<pg::PlannerInfo>();
        let groups = r.processed_groupClause;
        let parse = &*r.parse;
        let enabled = crate::abi::inline::agg_enabled()
            && !parse.hasTargetSRFs
            && parse.groupingSets.is_null()
            && !groups.is_null()
            && parse.hasAggs;
        Ok((PgListRef::from_raw(groups.cast()), enabled))
    }
}

pub(super) fn stream_paths_stageable(root: PlanRoot<'_>, stage: c_int, out: PlanRel<'_>) -> Result<bool, SiftError> {
    use crate::host::{sift_agg_group_methods, sift_agg_spec_unpack, sift_agg_stage_target};
    unsafe {
        let pl = u64_p::<c_void>(node_fields::rel_target(live(out.as_ptr().cast_const())?)[2]);
        let mut ok = true;
        for path in list_iter_ptr::<u8>(pl.cast()) {
            if node_tag(PgRef::from_raw(path.cast())) == 15 {
                let pf = node_fields::path_data(live(path)?);
                if u64_p::<c_void>(pf[3]).cast_const() == sift_agg_group_methods() && pf[5] != 0 {
                    let cpriv = u64_p::<c_void>(pf[5]);
                    let sp = c_try(|| {
                        sift_agg_spec_unpack(
                            list_nth_ptr(cpriv.cast::<sift_abi::PgList>().as_ref(), 0).cast(),
                            ptr::null_mut(),
                        )
                    })?;
                    ok &= (*sp).derived_preagg == 0;
                    c_try(|| {
                        if !(*sp).ext.is_null() {
                            crate::pg::externs::pfree((*sp).ext.cast());
                        }
                        if !(*sp).route.is_null() {
                            crate::host::sift_agg_scope_route_free((*sp).route.cast());
                        }
                        crate::pg::externs::pfree(sp.cast());
                    })?;
                }
            }
        }
        if ok {
            if let (Some(r), Some(o)) = (PgRef::from_raw(root.as_ptr().cast()), PgRef::from_raw(out.as_ptr().cast())) {
                c_try(|| sift_agg_stage_target(r, stage as u32, o))?;
            }
        }
        Ok(ok)
    }
}

pub(super) fn stream_relation_sources<'a>(
    root: PlanRoot<'a>,
    rel: PlanRel<'a>,
) -> Result<&'a [CSiftAggRelSource], SiftError> {
    unsafe {
        crate::host::sift_agg_rel_sources_alloc((
            sift_pg_base::pg::planner::live(root.as_ptr())?,
            sift_pg_base::pg::planner::live(rel.as_ptr())?,
        ))
    }
}

pub(super) fn stream_relation_owned(rel: PlanRel<'_>) -> Result<bool, SiftError> {
    // SAFETY: `rel` is a live `RelOptInfo`; its `indexlist` contains `IndexOptInfo` pointers.
    unsafe {
        let mut owned = false;
        let list = (*rel.as_ptr().cast::<pg::RelOptInfo>()).indexlist;
        for ix in list_iter_ptr::<pg::IndexOptInfo>(list.cast()) {
            owned |= c_try(|| crate::host::sift_agg_rel_owned((*ix).indexoid, false))?;
        }
        Ok(owned)
    }
}

pub(super) fn stream_bin_fields<'a>(
    in_data: &mut CSiftAggInput,
    expr: PgNodeRef<'a>,
) -> Result<BinFields<'a>, SiftError> {
    let mut out = BinFields {
        kind: 0,
        slot: -1,
        time: 0,
        day: 0,
        month: 0,
        origin: 0,
        stride_null: false,
        origin_null: false,
        detail: None,
    };
    // SAFETY: `expr` is a live PG `Node` for `'a`.
    unsafe {
        let l = sift_pg_base::sys::pg_layout();
        if sift_pg_base::sys::pg_node_tag(expr.as_ptr().cast()) != l.t_funcexpr {
            return Ok(out);
        }
        let f = &*expr.as_ptr().cast::<pg::FuncExpr>();
        let (ns, nm) = c_try(|| (pg::get_func_namespace(f.funcid), pg::get_func_name(f.funcid)))?;
        if ns != pg::PG_CATALOG_NAMESPACE as pg::Oid || nm.is_null() {
            return Ok(out);
        }
        let name = CStr::from_ptr(nm).to_bytes();
        let nargs = if f.args.is_null() { 0 } else { sift_pg_base::sys::pg_list_length(f.args.cast()) };
        if name == b"date_bin" && nargs == 3 {
            let a0 = list_nth_ptr(f.args.cast::<PgList>().as_ref(), 0);
            let a1 = list_nth_ptr(f.args.cast::<PgList>().as_ref(), 1);
            let a2 = list_nth_ptr(f.args.cast::<PgList>().as_ref(), 2);
            if sift_pg_base::sys::pg_node_tag(a1.cast()) == l.t_var
                && sift_pg_base::sys::pg_node_tag(a0.cast()) == l.t_const
                && sift_pg_base::sys::pg_node_tag(a2.cast()) == l.t_const
            {
                let sl = c_try(|| crate::host::sift_agg_input_add_var(ptr::from_mut(in_data).cast(), a1.cast()))?;
                if sl >= 0 {
                    let sd = &*a0.cast::<pg::Const>();
                    let og = &*a2.cast::<pg::Const>();
                    let v = &*a1.cast::<pg::Var>();
                    out.kind = 1;
                    out.slot = sl;
                    out.stride_null = sd.constisnull;
                    out.origin_null = og.constisnull;
                    if !sd.constisnull {
                        let iv = &*pg::DatumGetPointer::<pg::Interval>(sd.constvalue);
                        out.time = iv.time;
                        out.day = iv.day;
                        out.month = iv.month;
                    }
                    out.origin = if og.constisnull { 0 } else { og.constvalue as i64 };
                    let match_ty =
                        (v.vartype == pg::TIMESTAMPOID || v.vartype == pg::TIMESTAMPTZOID) && og.consttype == v.vartype;
                    out.detail = if match_ty { PgRef::from_raw(core::ptr::without_provenance_mut(1)) } else { None };
                }
            }
        } else if name == b"date_trunc" && nargs == 2 {
            let a0 = list_nth_ptr(f.args.cast::<PgList>().as_ref(), 0);
            let a1 = list_nth_ptr(f.args.cast::<PgList>().as_ref(), 1);
            if sift_pg_base::sys::pg_node_tag(a0.cast()) == l.t_const
                && sift_pg_base::sys::pg_node_tag(a1.cast()) == l.t_var
                && !(*a0.cast::<pg::Const>()).constisnull
                && (*a1.cast::<pg::Var>()).vartype == pg::TIMESTAMPOID
            {
                let sl = c_try(|| crate::host::sift_agg_input_add_var(ptr::from_mut(in_data).cast(), a1.cast()))?;
                if sl >= 0 {
                    let raw = pg::DatumGetPointer((*a0.cast::<pg::Const>()).constvalue);
                    let cs = c_try(|| pg::text_to_cstring(pg::pg_detoast_datum_packed(raw).cast()))?;
                    out.kind = 2;
                    out.slot = sl;
                    out.detail = PgRef::from_raw(cs.cast());
                }
            }
        }
        Ok(out)
    }
}

pub(super) fn stream_variable(in_data: &mut CSiftAggInput, expr: PgNodeRef<'_>) -> Result<(bool, c_int), SiftError> {
    unsafe {
        let is_var = node_tag(PgRef::from_raw(expr.as_ptr().cast())) == 1;
        let slot = if is_var {
            c_try(|| crate::host::sift_agg_input_add_var(ptr::from_mut(in_data).cast(), expr.as_ptr().cast()))?
        } else {
            -1
        };
        Ok((is_var, slot))
    }
}

pub(super) fn stream_aggregate_fields<'a>(
    agg: PgNodeRef<'a>,
    in_data: &mut CSiftAggInput,
) -> Result<AggFields<'a>, SiftError> {
    // SAFETY: `agg` is a live PG `Aggref` for `'a`.
    unsafe {
        let a = &*agg.as_ptr().cast::<pg::Aggref>();
        let (name_p, ns) = c_try(|| (pg::get_func_name(a.aggfnoid), pg::get_func_namespace(a.aggfnoid)))?;
        let valid = !name_p.is_null()
            && ns == pg::PG_CATALOG_NAMESPACE as pg::Oid
            && a.aggorder.is_null()
            && a.aggdistinct.is_null()
            && a.aggkind == pg::AGGKIND_NORMAL
            && !a.aggvariadic
            && a.agglevelsup == 0;
        let count = if a.args.is_null() { 0 } else { sift_pg_base::sys::pg_list_length(a.args.cast()) };
        let mut slot = -1;
        if valid && !a.aggstar && count == 1 {
            let te = list_nth_ptr(a.args.cast::<PgList>().as_ref(), 0).cast::<pg::TargetEntry>();
            let e = (*te).expr;
            if !e.is_null() && sift_pg_base::sys::pg_node_tag(e.cast()) == sift_pg_base::sys::pg_layout().t_var {
                slot = c_try(|| crate::host::sift_agg_input_add_var(ptr::from_mut(in_data).cast(), e.cast()))?;
            }
        }
        Ok(AggFields {
            name: (!name_p.is_null()).then(|| CStr::from_ptr(name_p)),
            filter: PgRef::from_raw(a.aggfilter.cast()),
            valid,
            star: a.aggstar,
            typid: a.aggtype,
            count,
            slot,
        })
    }
}

pub(super) fn stream_source_targets<'a>(
    rel: PlanRel<'a>,
    out: PlanRel<'a>,
    extra: Option<PgNodeRef<'a>>,
    keys: PgRawList<'a>,
    oid: u32,
    is_tbl: bool,
) -> Result<Option<(PgRawList<'a>, PgRawList<'a>, PgRawList<'a>)>, SiftError> {
    let (mut valid, mut res, mut clauses, mut target) = (false, ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    unsafe {
        c_try(|| {
            sift_sql_pg_targets(
                rel.as_ptr().cast(),
                out.as_ptr().cast(),
                extra.map_or(ptr::null_mut(), PgRef::as_ptr),
                keys.as_ptr().cast(),
                u64::from(oid),
                is_tbl,
                &mut valid,
                &mut res,
                &mut clauses,
                &mut target,
            )
        })?;
        Ok(valid.then(|| {
            (PgListRef::from_raw(res.cast()), PgListRef::from_raw(clauses.cast()), PgListRef::from_raw(target.cast()))
        }))
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn stream_source_cost(
    root: PlanRoot<'_>,
    rel: PlanRel<'_>,
    src: &CSiftAggRelSource,
    spec: &mut CSiftAggStreamSpec,
    in_data: &mut SiftAggInputC,
    quals: PgRawList<'_>,
    tlist: PgRawList<'_>,
    costs: &mut [f64; 8],
    view: Option<PgNodeRef<'_>>,
    extra: Option<PgNodeRef<'_>>,
    keys: PgRawList<'_>,
) -> Result<Option<(bool, bool)>, SiftError> {
    let (mut valid, mut parallel, mut exact) = (false, false, 0.0f64);
    unsafe {
        c_try(|| {
            sift_sql_pg_cost(
                root.as_ptr().cast(),
                rel.as_ptr().cast(),
                ptr::from_ref(src).cast_mut().cast(),
                ptr::from_mut(spec).cast(),
                ptr::from_mut(in_data).cast(),
                quals.as_ptr().cast(),
                tlist.as_ptr().cast(),
                costs.as_mut_ptr(),
                view.map_or(ptr::null_mut(), PgRef::as_ptr),
                extra.map_or(ptr::null_mut(), PgRef::as_ptr),
                keys.as_ptr().cast(),
                &mut valid,
                &mut parallel,
                &mut exact,
            )
        })?;
    }
    Ok(valid.then_some((parallel, exact != 0.0)))
}

pub(super) fn stream_add_path(
    root: PlanRoot<'_>,
    out: PlanRel<'_>,
    priv_list: PgRawList<'_>,
    startup: f64,
    total: f64,
    groups: f64,
    parallel: bool,
) -> Result<(), SiftError> {
    // SAFETY: `root` and `out` are live planner nodes; `sift_agg_make_path` returns a `Path`.
    unsafe {
        c_try(|| {
            let group_pathkeys = (*root.as_ptr().cast::<pg::PlannerInfo>()).group_pathkeys;
            let path = crate::host::sift_agg_make_path(
                out.as_ptr(),
                &raw const sift_agg_stream_path_methods,
                startup,
                total,
                groups,
                group_pathkeys.cast(),
                priv_list.as_ptr().cast(),
                ptr::null_mut(),
            );
            (*path.cast::<pg::Path>()).parallel_safe = parallel;
            crate::two::ops::sift_add_path(out.as_ptr().cast(), path.cast());
        })
    }
}

pub(super) fn stream_plan_path<'a>(
    root: PlanRoot<'a>,
    best: PgNodeRef<'a>,
    target: PgRawList<'a>,
) -> Result<Option<PgRef<'a, sift_pg_sys::pg::Plan>>, SiftError> {
    // SAFETY: `root`, `best`, and `target` are live planner nodes; `list` has 6 elements.
    unsafe {
        let plan = c_try(|| {
            let list = (*best.as_ptr().cast::<pg::CustomPath>()).custom_private.cast::<PgList>();
            let l0 = list_nth_ptr(list.as_ref(), 0).cast::<PgList>();
            let oid = crate::abi::pg_leaves::list_nth_i32(l0.as_ref(), 0) as u32;
            let mut exprs = pg::lappend(ptr::null_mut(), list_nth_ptr(list.as_ref(), 2).cast());
            exprs = pg::lappend(exprs, list_nth_ptr(list.as_ref(), 3).cast());
            exprs = pg::lappend(exprs, list_nth_ptr(list.as_ref(), 5).cast());
            let plan = crate::host::sift_agg_plan_scan(
                root.as_ptr(),
                best.as_ptr(),
                target.as_ptr().cast(),
                &raw const sift_agg_stream_plan_methods,
                oid,
                exprs.cast(),
            )
            .cast::<pg::Plan>();
            let qlevel = (*root.as_ptr().cast::<pg::PlannerInfo>()).query_level;
            crate::host::sift_agg_arm_used(qlevel as c_int, c"single".as_ptr().cast_mut());
            (*plan).qual = list_nth_ptr(list.as_ref(), 4).cast();
            plan
        })?;
        Ok(PgRef::from_raw(plan))
    }
}

pub(super) fn stream_state(node: StreamNode<'_>) -> Option<PgRef<'_, StreamStateRs>> {
    unsafe { PgRef::from_raw(u64_p(crate::abi::pg_leaves::fast_state(&*node.as_ptr().cast()))) }
}

pub(super) fn stream_private_list<'a>(
    node: StreamNode<'a>,
    estate: ExecStateRef<'a>,
) -> Result<(McxtRef<'a>, PgRawList<'a>), SiftError> {
    unsafe {
        let plan = sift_pg_base::sys::pg_planstate_plan(node.as_ptr().cast());
        let ctx = sift_pg_base::sys::pg_estate_query_cxt(estate.as_ptr().cast());
        let list = sift_pg_base::sys::pg_cscan_custom_private(plan.cast());
        Ok((McxtRef::from_raw(ctx.cast()), PgListRef::from_raw(list.cast())))
    }
}

pub(super) fn stream_begin_fifo(cs: StreamNode<'_>, rs: &mut StreamStateRs, ctx: McxtRef<'_>) -> Result<(), SiftError> {
    let rs_ptr = ptr::from_mut(rs).cast::<c_void>();
    let fifo_ptr = (&raw mut rs.fifo).cast::<c_void>();
    unsafe { c_try(|| sift_sql_pg_fifo(cs.as_ptr().cast(), rs_ptr, fifo_ptr, ctx.as_ptr().cast())) }
}

pub(super) fn stream_open_context<'a>(
    node: StreamNode<'a>,
    in_data: &mut CSiftAggInput,
    oid: u32,
    is_tbl: bool,
) -> Result<(McxtRef<'a>, ExecStateRef<'a>), SiftError> {
    unsafe {
        let css_i = fast_scan(&*node.as_ptr().cast());
        let es = PgRef::from_raw(u64_p::<PgExecutorState>(css_i[2]))
            .ok_or_else(|| SiftError::invariant("missing stream executor state"))?;
        let qcx = u64_p::<HostMemCtx>(css_i[5]);
        let snap = u64_p::<c_void>(css_i[6]);
        let sr = c_try(|| crate::host::sift_agg_source_open(oid, is_tbl, 1, ptr::from_mut(in_data).cast()))?;
        let cx = c_try(|| sift_mem_allocset_create(qcx, c"sift agg run".as_ptr()))?;
        c_try(|| {
            crate::host::sift_agg_source_enter(sr, is_tbl, snap.cast());
            crate::host::sift_agg_source_close(sr, is_tbl, 0);
        })?;
        Ok((McxtRef::from_raw(cx), es))
    }
}

pub(super) fn stream_open_source<'a>(
    cx: McxtRef<'a>,
    estate: ExecStateRef<'a>,
    sp: &mut CSiftAggStreamSpec,
    input: &mut CSiftAggInput,
    quals: PgRawList<'a>,
    old: McxtRef<'a>,
) -> Result<(Option<PgRef<'a, CSiftAggSource>>, &'a [CSiftAggVexpr]), SiftError> {
    let (mut source, mut filters) = (ptr::null_mut(), ptr::null_mut());
    unsafe {
        c_try(|| {
            sift_sql_pg_open(
                cx.as_ptr().cast(),
                estate.as_ptr(),
                ptr::from_mut(sp).cast(),
                ptr::from_mut(input).cast(),
                quals.as_ptr().cast(),
                old.as_ptr().cast(),
                &mut source,
                &mut filters,
            )
        })?;
        Ok((PgRef::from_raw(source.cast()), crate::guard::opt_slice(filters.cast(), sp.nfilters.max(0) as usize)))
    }
}

pub(super) fn stream_target_entry<'a>(te: PgNodeRef<'a>) -> (Option<PgNodeRef<'a>>, bool) {
    unsafe {
        let expr = sift_pg_base::sys::pg_tle_expr(te.as_ptr().cast());
        let is_agg =
            !expr.is_null() && sift_pg_base::sys::pg_node_tag(expr.cast()) == sift_pg_base::sys::pg_layout().t_aggref;
        (PgRef::from_raw(expr.cast()), is_agg)
    }
}

pub(super) fn stream_begin_run(
    stream: &mut CSiftStreamExec,
    arg: &mut StreamStateRs,
    source: &mut FeedRs,
    keys: c_int,
    values: c_int,
) -> Result<(), SiftError> {
    // SAFETY: `stream`, `arg`, and `source` are live for the duration of the stream.
    unsafe {
        c_try(|| {
            crate::abi::entry::sift_stream_init(
                Some(stream),
                keys,
                values,
                false,
                false,
                0,
                u64::MAX,
                Some(sift_stream_emit_rs),
                None,
                ptr::from_mut(arg).cast::<c_void>().as_mut(),
            );
            crate::abi::entry::sift_stream_add_source(
                Some(stream),
                Some(sift_stream_feed_next_rs),
                ptr::from_mut(source).cast::<c_void>().as_mut(),
            );
        })
    }
}

pub(super) fn stream_fifo_next<'a>(
    cs: StreamNode<'a>,
    fifo: &mut CSiftAggFifo,
) -> Result<Option<PgRef<'a, sift_abi::HostSlot>>, SiftError> {
    let mut slot = ptr::null_mut();
    unsafe {
        c_try(|| sift_sql_pg_get(cs.as_ptr().cast(), ptr::from_mut(fifo).cast(), &mut slot))?;
        Ok(PgRef::from_raw(slot.cast()))
    }
}

pub(super) fn stream_advance(se: &mut CSiftStreamExec) -> Result<bool, SiftError> {
    Ok(sift_pg_base::pg::guard(|| crate::abi::entry::sift_stream_step(se))?)
}

pub(super) fn stream_end_fifo(fifo: &mut CSiftAggFifo) -> Result<(), SiftError> {
    crate::host::sift_agg_fifo_close(fifo)
}

pub(super) fn stream_rescan_fifo(cs: StreamNode<'_>, fifo: &mut CSiftAggFifo) -> Result<(), SiftError> {
    unsafe { c_try(|| sift_sql_pg_rescan(cs.as_ptr().cast(), ptr::from_mut(fifo).cast())) }
}

pub(super) fn stream_explain(
    list: PgRawList<'_>,
    es: ExplainStateRef<'_>,
    analyze: bool,
    groups: u64,
) -> Result<(), SiftError> {
    unsafe { c_try(|| sift_sql_pg_explain(list.as_ptr().cast(), es.as_ptr(), analyze, groups)) }
}

pub(super) fn stream_raise_date_bin(st: u32) -> Result<(), SiftError> {
    Ok(sift_pg_base::pg::guard(|| sift_datebin_raise(st))?)
}

pub(super) fn stream_filter_batch(
    vctx: &mut CSiftVexprCtx,
    filter: &CSiftAggVexpr,
    batch: &CSiftAggBatch,
    out_bits: &mut [u64; VEC_WORDS],
) -> Result<(), SiftError> {
    unsafe {
        c_try(|| {
            crate::host::sift_agg_vexpr_filter(
                ptr::from_mut(vctx).cast(),
                ptr::from_ref(filter).cast_mut(),
                ptr::from_ref(batch).cast(),
                out_bits.as_mut_ptr(),
            );
        })
    }
}

pub(super) fn stream_put_row(
    cs: StreamNode<'_>,
    ctx: McxtRef<'_>,
    fifo: &mut CSiftAggFifo,
    values: &[u64],
    nulls: &[bool],
    emit: bool,
) -> Result<(), SiftError> {
    unsafe {
        c_try(|| {
            sift_sql_pg_put(
                cs.as_ptr().cast(),
                ctx.as_ptr().cast(),
                ptr::from_mut(fifo).cast(),
                values.as_ptr().cast_mut().cast(),
                nulls.as_ptr().cast_mut().cast(),
                emit,
            )
        })
    }
}

pub(super) fn stream_wide_sum_datum(lo: u64, hi: i64, scale: i32) -> Result<u64, SiftError> {
    let v = sift_abi::ffi::CSiftI128 { lo, hi };
    unsafe { Ok(c_try(|| crate::host::sift_agg_numeric_from_i128(v, scale))? as u64) }
}

pub(super) fn stream_numeric_average_datum(avg: &CSiftNumAvg) -> Result<u64, SiftError> {
    unsafe { c_try(|| crate::host::sift_numavg_datum(PgRef::from_raw(ptr::from_ref(avg).cast_mut().cast()))) }
}

pub(super) fn stream_average_datum(lo: u64, hi: i64, scale: i32, count: u64) -> Result<u64, SiftError> {
    let v = sift_abi::ffi::CSiftI128 { lo, hi };
    // SAFETY: `sift_agg_numeric_from_i128`, `int8_numeric`, and `numeric_div` run under `c_try`.
    unsafe {
        c_try(|| {
            let num = crate::host::sift_agg_numeric_from_i128(v, scale) as pg::Datum;
            let den = pg::DirectFunctionCall1Coll(Some(pg::int8_numeric), pg::InvalidOid, count as pg::Datum);
            pg::DirectFunctionCall2Coll(Some(pg::numeric_div), pg::InvalidOid, num, den) as u64
        })
    }
}

pub(super) fn stream_scaled_sum_datum(v: i64, scale: i32) -> Result<u64, SiftError> {
    let wide = sift_abi::ffi::CSiftI128 { lo: v as u64, hi: if v < 0 { -1 } else { 0 } };
    unsafe { Ok(c_try(|| crate::host::sift_agg_numeric_from_i128(wide, scale))? as u64) }
}

pub(super) fn stream_key_datum(typid: u32, v: i64) -> Result<u64, SiftError> {
    unsafe { c_try(|| crate::leaf::direct::sift_leaf_int_key(typid, v)) }
}
