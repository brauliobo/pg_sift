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
    fn sift_sql_pg_owned(rel: *mut c_void, owned: *mut bool);
    fn sift_sql_pg_groups(root: *mut c_void, groups: *mut *mut c_void, enabled: *mut bool);
    fn sift_sql_pg_bin(
        input: *mut c_void,
        f: *mut c_void,
        kind: *mut i64,
        slot: *mut i64,
        time: *mut u64,
        calendar: *mut u64,
        origin: *mut u64,
        stride_null: *mut bool,
        origin_null: *mut bool,
        detail: *mut *mut c_void,
    );
    fn sift_sql_pg_aggregate(
        agg: *mut c_void,
        input: *mut c_void,
        name: *mut *mut c_void,
        filter: *mut *mut c_void,
        valid: *mut bool,
        star: *mut bool,
        typid: *mut u64,
        count: *mut i64,
        slot: *mut i64,
    );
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
    fn sift_sql_pg_path(
        root: *mut HostPlannerInfo,
        rel: *mut c_void,
        list: *mut c_void,
        startup: f64,
        total: f64,
        groups: f64,
        parallel: bool,
    );
    fn sift_sql_pg_plan(root: *mut HostPlannerInfo, best: *mut c_void, target: *mut c_void, plan: *mut *mut c_void);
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
    fn sift_sql_pg_init(
        stream: *mut c_void,
        emit: *mut c_void,
        next: *mut c_void,
        arg: *mut c_void,
        source: *mut c_void,
        keys: i64,
        values: i64,
        ctx: *mut c_void,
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
    fn sift_sql_pg_average(lo: u64, hi: i64, scale: i64, count: u64, result: *mut u64);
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
    let (mut groups, mut enabled) = (ptr::null_mut(), false);
    unsafe { sift_sql_pg_groups(root.as_ptr().cast(), &mut groups, &mut enabled) };
    Ok((unsafe { PgListRef::from_raw(groups.cast()) }, enabled))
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
            c_try(|| sift_agg_stage_target(root.as_ptr().cast(), stage as u32, out.as_ptr().cast()))?;
        }
        Ok(ok)
    }
}

pub(super) fn stream_relation_sources<'a>(
    root: PlanRoot<'a>,
    rel: PlanRel<'a>,
) -> Result<&'a [CSiftAggRelSource], SiftError> {
    let mut ns: c_int = 0;
    let srcs = unsafe {
        c_try(|| crate::host::sift_agg_rel_sources_alloc(root.as_ptr().cast(), rel.as_ptr().cast(), &raw mut ns))?
    };
    Ok(unsafe { crate::guard::opt_slice(srcs, ns.max(0) as usize) })
}

pub(super) fn stream_relation_owned(rel: PlanRel<'_>) -> Result<bool, SiftError> {
    let mut owned = false;
    unsafe { c_try(|| sift_sql_pg_owned(rel.as_ptr().cast(), &mut owned))? };
    Ok(owned)
}

pub(super) fn stream_bin_fields<'a>(
    in_data: &mut CSiftAggInput,
    expr: PgNodeRef<'a>,
) -> Result<BinFields<'a>, SiftError> {
    let (mut kind, mut slot, mut time, mut cal, mut origin) = (0i64, 0i64, 0u64, 0u64, 0u64);
    let (mut stride_null, mut origin_null, mut detail) = (false, false, ptr::null_mut());
    unsafe {
        c_try(|| {
            sift_sql_pg_bin(
                ptr::from_mut(in_data).cast(),
                expr.as_ptr(),
                &mut kind,
                &mut slot,
                &mut time,
                &mut cal,
                &mut origin,
                &mut stride_null,
                &mut origin_null,
                &mut detail,
            )
        })?;
    }
    Ok(BinFields {
        kind,
        slot: slot as c_int,
        time: time as i64,
        day: (cal >> 32) as i32,
        month: cal as i32,
        origin: origin as i64,
        stride_null,
        origin_null,
        detail: unsafe { PgRef::from_raw(detail) },
    })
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
    let (mut name, mut filter, mut valid, mut star, mut typid, mut count, mut slot) =
        (ptr::null_mut(), ptr::null_mut(), false, false, 0u64, 0i64, 0i64);
    unsafe {
        c_try(|| {
            sift_sql_pg_aggregate(
                agg.as_ptr(),
                ptr::from_mut(in_data).cast(),
                &mut name,
                &mut filter,
                &mut valid,
                &mut star,
                &mut typid,
                &mut count,
                &mut slot,
            )
        })?;
    }
    Ok(AggFields {
        name: (!name.is_null()).then(|| unsafe { CStr::from_ptr(name.cast()) }),
        filter: unsafe { PgRef::from_raw(filter) },
        valid,
        star,
        typid: typid as u32,
        count: count as c_int,
        slot: slot as c_int,
    })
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
    }
    Ok(valid.then(|| unsafe {
        (PgListRef::from_raw(res.cast()), PgListRef::from_raw(clauses.cast()), PgListRef::from_raw(target.cast()))
    }))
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
    unsafe {
        c_try(|| {
            sift_sql_pg_path(
                root.as_ptr(),
                out.as_ptr().cast(),
                priv_list.as_ptr().cast(),
                startup,
                total,
                groups,
                parallel,
            )
        })
    }
}

pub(super) fn stream_plan_path<'a>(
    root: PlanRoot<'a>,
    best: PgNodeRef<'a>,
    target: PgRawList<'a>,
) -> Result<Option<PgRef<'a, sift_pg_sys::pg::Plan>>, SiftError> {
    let mut plan = ptr::null_mut();
    unsafe {
        c_try(|| sift_sql_pg_plan(root.as_ptr(), best.as_ptr(), target.as_ptr().cast(), &mut plan))?;
        Ok(PgRef::from_raw(plan.cast()))
    }
}

pub(super) unsafe fn stream_state(node: StreamNode<'_>) -> Option<PgRef<'_, StreamStateRs>> {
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
    }
    Ok(unsafe {
        (PgRef::from_raw(source.cast()), crate::guard::opt_slice(filters.cast(), sp.nfilters.max(0) as usize))
    })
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
    ctx: McxtRef<'_>,
) -> Result<(), SiftError> {
    unsafe {
        c_try(|| {
            sift_sql_pg_init(
                ptr::from_mut(stream).cast(),
                sift_stream_emit_rs as *const () as *mut c_void,
                sift_stream_feed_next_rs as *const () as *mut c_void,
                ptr::from_mut(arg).cast(),
                ptr::from_mut(source).cast(),
                i64::from(keys),
                i64::from(values),
                ctx.as_ptr().cast(),
            )
        })
    }
}

pub(super) fn stream_fifo_next<'a>(
    cs: StreamNode<'a>,
    fifo: &mut CSiftAggFifo,
) -> Result<Option<PgRef<'a, sift_abi::HostSlot>>, SiftError> {
    let mut slot = ptr::null_mut();
    unsafe { c_try(|| sift_sql_pg_get(cs.as_ptr().cast(), ptr::from_mut(fifo).cast(), &mut slot))? };
    Ok(unsafe { PgRef::from_raw(slot.cast()) })
}

pub(super) fn stream_advance(se: &mut CSiftStreamExec) -> Result<bool, SiftError> {
    unsafe { c_try(|| crate::abi::entry::sift_stream_step(se)) }
}

pub(super) fn stream_end_fifo(fifo: &mut CSiftAggFifo) -> Result<(), SiftError> {
    unsafe { c_try(|| crate::host::sift_agg_fifo_close(ptr::from_mut(fifo).cast())) }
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
    unsafe { c_try(|| sift_datebin_raise(st)) }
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
    unsafe { c_try(|| crate::host::sift_numavg_datum(ptr::from_ref(avg).cast_mut().cast())) }
}

pub(super) fn stream_average_datum(lo: u64, hi: i64, scale: i32, count: u64) -> Result<u64, SiftError> {
    let mut res = 0u64;
    unsafe { c_try(|| sift_sql_pg_average(lo, hi, i64::from(scale), count, &mut res))? };
    Ok(res)
}

pub(super) fn stream_scaled_sum_datum(v: i64, scale: i32) -> Result<u64, SiftError> {
    let wide = sift_abi::ffi::CSiftI128 { lo: v as u64, hi: if v < 0 { -1 } else { 0 } };
    unsafe { Ok(c_try(|| crate::host::sift_agg_numeric_from_i128(wide, scale))? as u64) }
}

pub(super) fn stream_key_datum(typid: u32, v: i64) -> Result<u64, SiftError> {
    unsafe { c_try(|| crate::leaf::direct::sift_leaf_int_key(typid, v)) }
}
