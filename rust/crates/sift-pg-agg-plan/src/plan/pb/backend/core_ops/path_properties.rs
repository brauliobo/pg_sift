#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::abi::consts::{PVC_RECURSE_AGGREGATES, PVC_RECURSE_WINDOWFUNCS};
use crate::plan::host::inlines::{copy_string, read_fields};
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;

pub(crate) struct WhyRow {
    pub(crate) store: *mut c_void,
    pub(crate) desc: *mut c_void,
    pub(crate) name: *mut c_void,
    pub(crate) slug: *mut c_void,
    pub(crate) reason: *mut c_void,
    pub(crate) action: *mut c_void,
    pub(crate) candidate: *mut c_void,
    pub(crate) used: u64,
    pub(crate) name_len: u64,
    pub(crate) reason_len: u64,
    pub(crate) cost_col: i64,
    pub(crate) index_col: i64,
    pub(crate) scan: f64,
    pub(crate) normal: f64,
}
impl WhyRow {
    pub(crate) fn execute(self) -> Result<(), SiftError> {
        let ap = SiftApArgs::default()
            .ptrs((
                self.store,
                self.desc,
                self.name,
                self.slug,
                self.reason,
                self.action,
                self.candidate,
            ))
            .with_u(&[0, 0, self.used, self.name_len, self.reason_len])
            .with_i(&[self.cost_col, self.index_col])
            .with_d(&[self.scan, self.normal]);
        op_d(1, 0, ap)?;
        Ok(())
    }
}
pub(crate) struct RefusalNote {
    pub(crate) context: *mut sift_abi::HostMemCtx,
    pub(crate) list: *mut sift_abi::PgList,
    pub(crate) name: *mut c_void,
    pub(crate) slug: *mut c_void,
    pub(crate) reason: *mut c_void,
    pub(crate) candidate: *mut c_void,
    pub(crate) name_len: u64,
    pub(crate) reason_len: u64,
    pub(crate) oid: u64,
    pub(crate) am: u64,
    pub(crate) ordinal: i64,
    pub(crate) scan: f64,
    pub(crate) normal: f64,
    pub(crate) coverage: f64,
    pub(crate) linked_ratio: f64,
}
impl RefusalNote {
    pub(crate) fn execute(self) -> Result<*mut c_void, SiftError> {
        let old = pg_leaf::switch(self.context.cast());
        let nt = pg_leaf::alloc_zero(struct_size(SZ_SIFTREFUSALNOTE))?;
        let arm = invoke::call!(pnstrdup, ptr_ptr_u64, p2u(self.name), self.name_len)?;
        let rsn = invoke::call!(pnstrdup, ptr_ptr_u64, p2u(self.reason), self.reason_len)?;
        let cand = if self.candidate.is_null() {
            0
        } else {
            p2u(copy_string(self.candidate)?)
        };
        let (coid, cam) = (self.oid, self.am);
        let copy_name = |oid, lookup| -> Result<u64, SiftError> {
            if oid == 0 {
                return Ok(0);
            }
            let name = u2p(invoke::ptr_u32(lookup, oid)?);
            if name.is_null() {
                Ok(0)
            } else {
                Ok(p2u(copy_string(name)?))
            }
        };
        let cname = copy_name(coid, get_rel_name as *mut c_void)?;
        let cam_n = copy_name(cam, get_am_name as *mut c_void)?;
        fd_set_batch(
            nt,
            [
                (FD_SIFTREFUSALNOTE_ARM, arm),
                (FD_SIFTREFUSALNOTE_SLUG, p2u(self.slug)),
                (FD_SIFTREFUSALNOTE_REASON, rsn),
                (FD_SIFTREFUSALNOTE_CANDIDATE, cand),
            ],
        );
        fd_set_batch(
            nt,
            [
                (FD_SIFTREFUSALNOTE_CANDIDATE_OID, coid),
                (FD_SIFTREFUSALNOTE_CANDIDATE_NAME, cname),
                (FD_SIFTREFUSALNOTE_CANDIDATE_AM, cam_n),
                (FD_SIFTREFUSALNOTE_CUBE_ORDINAL, self.ordinal as u64),
            ],
        );
        fd_set_batch(
            nt,
            [
                (FD_SIFTREFUSALNOTE_SCAN_COST, self.scan.to_bits()),
                (FD_SIFTREFUSALNOTE_NORMAL_COST, self.normal.to_bits()),
                (FD_SIFTREFUSALNOTE_COVERAGE, self.coverage.to_bits()),
                (FD_SIFTREFUSALNOTE_LINKED_RATIO, self.linked_ratio.to_bits()),
            ],
        );
        let lst = pg_leaf::append(self.list.cast(), nt)?;
        let _ = pg_leaf::switch(old);
        Ok(lst)
    }
}
pub(crate) struct RefusalNotice {
    pub(crate) slug: *mut c_void,
    pub(crate) reason: *mut c_void,
    pub(crate) name: *mut c_void,
    pub(crate) action: *mut c_void,
    pub(crate) reason_len: u64,
    pub(crate) name_len: u64,
}
impl RefusalNotice {
    pub(crate) fn execute(self) -> Result<(), SiftError> {
        let ap = SiftApArgs::default()
            .ptrs((self.slug, self.reason, self.name, self.action))
            .with_u(&[0, 0, self.reason_len, self.name_len]);
        op_d(1, 2, ap)?;
        Ok(())
    }
}
pub(crate) fn record_refusal(why: u32) -> Result<(), SiftError> {
    invoke::call!(sift_stats_refusal, void_u32_int, why as u64, (-1i64) as u64)?;
    Ok(())
}

pub(crate) fn scope_context(previous: *mut c_void) -> Result<*mut c_void, SiftError> {
    invoke::call!(sift_xact_touch, void)?;
    let g0 = crate::plan::host::snapshot::planner_settings();
    let cur = g0.current_context;
    if cur != previous {
        let _ = pg_leaf::on_reset(cur, pb_cb(0), cur)?;
    }

    Ok(cur)
}
pub(crate) fn touch_transaction() -> Result<(), SiftError> {
    invoke::call!(sift_xact_touch, void)?;
    Ok(())
}
pub(crate) fn extra_children(plan: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(u2p(invoke::call!(
        sift_plan_extra_children,
        ptr_ptr,
        p2u(plan)
    )?))
}
pub(crate) fn scope_placed(plan: *mut c_void) -> Result<*mut c_void, SiftError> {
    let [rt, pi] = fd_batch(plan, [FD_PLANNEDSTMT_RTABLE, FD_PLANNEDSTMT_PERMINFOS]);
    invoke::call!(ExecCheckPermissions, bool_ptr_ptr_bool, rt, pi, 1)?;
    Ok(u2p(invoke::call!(
        sift_agg_scope_placed,
        ptr_ptr,
        p2u(plan)
    )?))
}
pub(crate) fn tuple_count(store: *mut c_void) -> Result<u64, SiftError> {
    Ok(invoke::call!(tuplestore_tuple_count, u64_ptr, p2u(store))?)
}
pub(crate) fn scope_unread(plan: *mut c_void) -> Result<(*mut c_void, bool), SiftError> {
    let p = plan;
    let planned = invoke::call!(sift_agg_scope_planned, bool_ptr, p2u(p))?;
    let unread = u2p(invoke::call!(sift_agg_scope_unread, ptr_ptr, p2u(p))?);
    Ok((unread, planned != 0))
}
pub(crate) fn begin_explain(
    fcinfo: *mut sift_abi::HostCallInfo,
) -> Result<(*mut c_void, *mut c_void), SiftError> {
    let ap = SiftApArgs::default().ptrs((fcinfo,));
    let r = op_d(1, 3, ap)?;
    Ok((r.p[0], r.p[1]))
}
pub(crate) fn note_candidate(note: *mut c_void) -> Result<(*mut c_void, u32), SiftError> {
    let [sl, co] = fd_batch(
        note,
        [FD_SIFTREFUSALNOTE_SLUG, FD_SIFTREFUSALNOTE_CANDIDATE_OID],
    );

    Ok((u2p(sl), co as u32))
}
pub(crate) fn scope_planned(plan: *mut c_void, whole: bool) -> Result<bool, SiftError> {
    let planned = if whole {
        invoke::call!(sift_agg_scope_planned, bool_ptr, p2u(plan))?
    } else {
        invoke::call!(sift_agg_scope_scan_planned, bool_ptr, p2u(plan))?
    };
    Ok(planned != 0)
}
pub(crate) fn explain_row(
    store: *mut c_void,
    desc: *mut c_void,
    slug: *mut c_void,
    text: *mut c_void,
    action: *mut c_void,
    limit: bool,
) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default().ptrs((store, desc, slug, text, action));
    ap.u[2] = u64::from(limit);
    op_d(1, 4, ap)?;
    Ok(())
}

pub(crate) fn clear_memo(
    context: *mut c_void,
    slot: *mut c_void,
    stride: usize,
) -> Result<(), SiftError> {
    invoke::call!(sift_cache_delete_context, void_ptr, p2u(context))?;
    unsafe { ptr::write_bytes(slot.cast::<u8>(), 0, stride) };
    Ok(())
}
pub(crate) fn new_specs() -> Result<*mut c_void, SiftError> {
    pg_leaf::alloc_zero(struct_size(SZ_SIFTSCOPESPECS))
}
pub(crate) fn cached_specs(rel: u32, text: *mut c_void) -> Result<*mut c_void, SiftError> {
    let ap = SiftApArgs::default()
        .ptrs((text,))
        .with_u(&[0, 0, u64::from(rel)]);
    let result = op_d(2, 2, ap)?;
    Ok(result.p[0])
}
pub(crate) fn specs_context() -> Result<*mut c_void, SiftError> {
    let ap = SiftApArgs::default();
    let result = op_d(2, 3, ap)?;
    Ok(result.p[0])
}
pub(crate) fn publish_specs(
    rel: u32,
    context: *mut sift_abi::HostMemCtx,
    text: *mut c_void,
    specs: *mut c_void,
) -> Result<(), SiftError> {
    let ap = SiftApArgs::default()
        .ptrs((context, text, specs))
        .with_u(&[0, 0, u64::from(rel)]);
    op_d(2, 4, ap)?;
    Ok(())
}
pub(crate) fn cached_legs(
    rel: u32,
    scope: i32,
    legs: *mut c_void,
) -> Result<(Option<i32>, u64), SiftError> {
    let ap = SiftApArgs::default()
        .ptrs((legs,))
        .with_i(&[scope as i64])
        .with_u(&[0, 0, u64::from(rel)]);
    let result = op_d(2, 5, ap)?;
    Ok((
        (result.u[0] != 0).then_some(result.i[0] as i32),
        result.u[1],
    ))
}
pub(crate) fn find_legs(
    index: *mut c_void,
    scope: i32,
    generation: u64,
    legs: *mut c_void,
) -> Result<(i32, bool), SiftError> {
    let ap = SiftApArgs::default()
        .ptrs((index, legs))
        .with_i(&[scope as i64])
        .with_u(&[0, 0, generation]);
    let result = op_d(2, 6, ap)?;
    Ok((result.i[0] as i32, result.u[0] != 0))
}
pub(crate) fn publish_legs(
    rel: u32,
    generation: u64,
    scope: i32,
    count: i32,
    legs: *mut c_void,
) -> Result<(), SiftError> {
    let ap = SiftApArgs::default()
        .ptrs((legs,))
        .with_i(&[scope as i64, count as i64])
        .with_u(&[0, 0, u64::from(rel), generation]);
    op_d(2, 7, ap)?;
    Ok(())
}

pub(crate) fn materialize_scope(
    all: *mut c_void,
    view: *mut c_void,
    columns: *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: `view` is a valid `*const SiftRsScopeSpecView`.
    let vw = unsafe { &*view.cast::<SiftRsScopeSpecView>() };
    let sp = pg_leaf::alloc_zero(struct_size(SZ_SIFTSCOPESPEC))?;
    let kn = p2u(copy_string(vw.key_name.cast_mut().cast())?);
    let fk = p2u(copy_string(vw.fk.cast_mut().cast())?);
    let txt = p2u(copy_string(vw.raw_text.cast_mut().cast())?);
    fill_scope_rel(fd_addr(sp, FD_SIFTSCOPESPEC_REL), &vw.rel)?;
    let jn = if vw.has_joined {
        let r = pg_leaf::alloc_zero(struct_size(SZ_SIFTSCOPEREL))?;
        fill_scope_rel(r, &vw.joined)?;
        p2u(r)
    } else {
        0
    };
    let via = if vw.has_via {
        let r = pg_leaf::alloc_zero(struct_size(SZ_SIFTSCOPEREL))?;
        fill_scope_rel(r, &vw.via)?;
        p2u(r)
    } else {
        0
    };
    fd_set_batch(
        sp,
        [
            (FD_SIFTSCOPESPEC_KEY_NAME, kn),
            (FD_SIFTSCOPESPEC_FK, fk),
            (FD_SIFTSCOPESPEC_JOINED, jn),
            (FD_SIFTSCOPESPEC_VIA, via),
        ],
    );
    fd_set_batch(
        sp,
        [
            (FD_SIFTSCOPESPEC_COLS, p2u(columns)),
            (
                FD_SIFTSCOPESPEC_MAX_MULTIPLICITY,
                vw.max_multiplicity.to_bits(),
            ),
            (FD_SIFTSCOPESPEC_TEXT, txt),
        ],
    );
    let n = fd_get(all, FD_SIFTSCOPESPECS_N);
    arr_rw(fd_addr(all, FD_SIFTSCOPESPECS_S), 8, n, true, p2u(sp));
    fd_set(all, FD_SIFTSCOPESPECS_N, n + 1);
    Ok(())
}
pub(crate) fn scope_pairs(index: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(u2p(invoke::call!(
        sift_scope_am_pairs,
        ptr_ptr,
        p2u(index)
    )?))
}
pub(crate) fn scope_message(
    query: *mut c_void,
    pairs: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let s0 = unsafe { core::ffi::CStr::from_ptr(query.cast()) }
        .to_str()
        .unwrap_or("");
    let s1 = unsafe { core::ffi::CStr::from_ptr(pairs.cast()) }
        .to_str()
        .unwrap_or("");
    let msg = format!("_scope: {s0} -> {s1}\0");
    Ok(copy_string(msg.as_ptr().cast_mut().cast())?)
}
pub(crate) fn column_scope(index: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(u2p(invoke::call!(
        sift_col_options_scope,
        ptr_ptr,
        p2u(index)
    )?))
}
pub(crate) fn table_scope(index: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(u2p(invoke::call!(
        sift_table_scope_option,
        ptr_ptr,
        p2u(index)
    )?))
}
pub(crate) fn register_cache(kind: *mut c_void) -> Result<(), SiftError> {
    invoke::call!(sift_cache_register, void_ptr, p2u(kind))?;
    Ok(())
}
pub(crate) fn memo_matches(slot: *mut c_void, context: *mut c_void) -> Result<bool, SiftError> {
    let ap = SiftApArgs::default().ptrs((slot, context));
    Ok(op_d(2, 8, ap)?.u[0] != 0)
}

pub(crate) fn parallel_workers(
    rel: *mut sift_abi::HostRelOptInfo,
    index: *mut c_void,
    limit: i32,
) -> Result<i32, SiftError> {
    let p0 = fd_get(rel.cast(), FD_RELOPTINFO_PAGES) as u32 as f64;
    let p1 = fd_get(index, FD_INDEXOPTINFO_PAGES) as u32 as f64;
    Ok(invoke::call!(
        compute_parallel_worker,
        int_ptr_f64_f64_int,
        p2u(rel.cast()),
        (-1.0f64).to_bits(),
        p1.max(p0).to_bits(),
        limit as u64
    )? as i32)
}
pub(crate) fn partial_path(
    rel: *mut sift_abi::HostRelOptInfo,
    serial: *mut c_void,
    workers: i32,
    rows: f64,
    startup: f64,
    total: f64,
) -> Result<(), SiftError> {
    let par = pg_leaf::make_or_copy(21, serial)?;
    crate::plan::host::client::fd_set_batch(
        par,
        [
            (FD_PATH_PARALLEL_AWARE, 1),
            (FD_PATH_PARALLEL_SAFE, 1),
            (FD_PATH_PARALLEL_WORKERS, workers as u64),
            (FD_PATH_ROWS, rows.to_bits()),
        ],
    );
    crate::plan::host::client::fd_set_batch(
        par,
        [
            (FD_PATH_STARTUP_COST, startup.to_bits()),
            (FD_PATH_TOTAL_COST, total.to_bits()),
        ],
    );
    pg_leaf::add_partial_path(rel.cast(), par)?;
    Ok(())
}

pub(crate) fn secured(
    root: *mut c_void,
    rel: *mut sift_abi::HostRelOptInfo,
) -> Result<bool, SiftError> {
    Ok(invoke::call!(rel_secured, bool_ptr_ptr, p2u(root), p2u(rel.cast()))? != 0)
}
pub(crate) fn has_score(
    root: *mut c_void,
    rel: *mut sift_abi::HostRelOptInfo,
) -> Result<bool, SiftError> {
    Ok(invoke::call!(score_exprs, ptr_ptr_ptr, p2u(root), p2u(rel.cast()))? != 0)
}

pub fn rewrite_pass(pass: u64, query: *mut c_void) -> Result<bool, SiftError> {
    use crate::plan::{bridge::pt_bridge::PtRestHost, pb::rules_cte};
    use sift_cost::plan_tail::{all_rewrite, shared_reduce};
    let q = p2u(query);
    let changed = match pass {
        0 => u64::from(all_rewrite::run_all_sublink_rewrite(
            &PtRestHost::new(rules_cte::all_rewrite_ext),
            q,
        )?),
        1 => u64::from(all_rewrite::run_having_to_where(
            &PtRestHost::new(|_, _, _, _, _, _, _| Ok([0; 4])),
            q,
        )?),
        2 => invoke::call!(sift_agg_having_filter_push, bool_ptr, q)?,
        3 => invoke::call!(sift_agg_distinct_key_presence, bool_ptr, q)?,
        4 => invoke::call!(sift_agg_cte_lineage_rewrite, bool_ptr, q)?,
        5 => invoke::call!(sift_agg_inline_laterals, bool_ptr, q)?,
        6 => invoke::call!(sift_agg_inline_mappings, bool_ptr, q)?,
        7 => invoke::call!(sift_agg_place_dimension_unnests, bool_ptr, q)?,
        8 => invoke::call!(sift_agg_flat_decorrelate, bool_ptr, q)?,
        9 => invoke::call!(sift_agg_mark_join_unnest, bool_ptr_bool, q, 1)?,
        10 => invoke::call!(sift_agg_exists_lookup_rewrite, bool_ptr, q)?,
        11 => invoke::call!(sift_agg_invert_parents, bool_ptr, q)?,
        12 => invoke::call!(sift_agg_left_join_partials, bool_ptr, q)?,
        14 => invoke::call!(sift_agg_lateral_union, bool_ptr, q)?,
        15 => u64::from(shared_reduce::run_shared_fact_reduce(
            &PtRestHost::new(rules_cte::shared_reduce_ext),
            q,
        )?),
        16 => invoke::call!(sift_agg_union_partials, bool_ptr, q)?,
        17 => invoke::call!(sift_agg_window_cut, bool_ptr, q)?,
        18 => invoke::call!(sift_agg_first_value_distinct, bool_ptr, q)?,
        19 => invoke::call!(sift_agg_key_push, bool_ptr, q)?,
        20 => invoke::call!(sift_agg_pk_strip, bool_ptr, q)?,
        22 => invoke::call!(sift_agg_distinct_semi_scope, bool_ptr, q)?,
        99 => invoke::call!(sift_cte_prune_materialized_outputs, bool_ptr, q)?,
        _ => 0,
    };
    Ok(changed != 0)
}
pub(crate) fn outer_ref(node: *mut c_void) -> Result<bool, SiftError> {
    Ok(invoke::call!(agg_node_has_outer_ref, bool_ptr_u32, p2u(node), 0)? != 0)
}
pub(crate) fn planner_replaces(node: *mut c_void) -> Result<bool, SiftError> {
    Ok(invoke::call!(sift_cte_planner_replaces, bool_ptr_ptr, p2u(node), 0)? != 0)
}
pub(crate) fn sort_expression(
    clause: *mut c_void,
    list: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    Ok(pg_leaf::sort_expression(clause, list)?)
}
pub(crate) fn window_vars(node: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(pull_vars(
        node,
        PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS,
    )?)
}
pub(crate) fn safe_quals(quals: *mut c_void, flags: u8) -> Result<bool, SiftError> {
    Ok(invoke::call!(
        sift_cte_quals_ec_safe,
        bool_ptr_u8,
        p2u(quals),
        u64::from(flags)
    )? != 0)
}
pub(crate) fn and_clauses(quals: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(pg_leaf::ast_ands_implicit(quals)?)
}
pub(crate) fn contains_window(node: *mut c_void) -> Result<bool, SiftError> {
    Ok(pg_leaf::ast_window(node)? != 0)
}
pub(crate) fn inlined(cte: *mut c_void) -> Result<bool, SiftError> {
    Ok(invoke::call!(sift_cte_inlined, bool_ptr, p2u(cte))? != 0)
}
pub(crate) fn folded_query(
    cache: *mut c_void,
    query: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    Ok(u2p(invoke::call!(
        sift_cte_folded_query_cached,
        ptr_ptr_ptr,
        p2u(cache),
        p2u(query)
    )?))
}
pub(crate) fn window_target(
    list: *mut c_void,
    resno: i16,
) -> sift_plan_ir::cte_window_driver::WinTleInfo {
    use sift_plan_ir::cte_window_driver::WinTleInfo;
    let te = pg_leaf::ast_tle_by_resno(list, i64::from(resno));
    if te.is_null() {
        return WinTleInfo::default();
    }
    read_fields!(
        te,
        ex = FD_TARGETENTRY_EXPR,
        rj = FD_TARGETENTRY_RESJUNK,
        sgr = FD_TARGETENTRY_RESSORTGROUPREF
    );
    WinTleInfo {
        found: true,
        resjunk: rj != 0,
        ressortgroupref: sgr as u32,
        expr: crate::plan::bridge::pg_ast_host::from_ptr(u2p(ex)),
    }
}
pub(crate) fn shift_plan(context: *mut c_void) -> Result<[u64; 4], SiftError> {
    let ap = SiftApArgs::default().ptrs((context,)).with_u(&[0, 0, 3]);
    let p = op_d(4, 0, ap)?.p[0];
    read_fields!(
        p,
        rt = FD_AGGPLAN_ROOT,
        rl = FD_AGGPLAN_REL,
        out = FD_AGGPLAN_OUT
    );
    let [parse, pr] = fd_batch(u2p(rt), [FD_PLANNERINFO_PARSE, FD_PLANNERINFO_PARENT_ROOT]);
    let bri = fd_get(u2p(rl), FD_RELOPTINFO_BASERESTRICTINFO);
    let oex = if out != 0 {
        let rtg = fd_get(u2p(out), FD_RELOPTINFO_RELTARGET);
        fd_get(u2p(rtg), FD_PATHTARGET_EXPRS)
    } else {
        0
    };
    Ok([parse, bri, oex, u64::from(pr != 0)])
}
pub(crate) fn in_date_range(
    value: u64,
    bounds: &[i32],
    low: u64,
    high: u64,
) -> Result<u64, SiftError> {
    Ok(invoke::call!(
        agg_date_in_range,
        bool_ptr_i32_i32_bool_ptr_ptr,
        value,
        bounds[0] as u64,
        bounds[1] as u64,
        0,
        low,
        high
    )?)
}
pub(crate) fn append_quals(left: u64, right: u64) -> Result<u64, SiftError> {
    Ok(invoke::call!(
        agg_append_and_quals,
        ptr_ptr_ptr,
        left,
        right
    )?)
}
pub(crate) fn place_keys(
    context: *mut c_void,
    base: *mut c_void,
    shift: *mut c_void,
) -> Result<bool, SiftError> {
    let args = || SiftApArgs::default().ptrs((context, base, shift));
    let r = op_d(4, 0, args())?;
    if r.u[0] == 0 {
        return Ok(false);
    }
    let mut add_base = false;
    let mut add_shift = false;
    let ok = unsafe {
        crate::plan::tail::plan_ops::sift_rs_pt_date_shift_place_keys(
            r.p[0].cast(),
            r.p[1].cast(),
            r.u[1] & 1 != 0,
            r.p[2].cast(),
            r.u[1] & 2 != 0,
            &raw mut add_base,
            &raw mut add_shift,
        )
    };
    if ok {
        let mask = u64::from(add_base) | (u64::from(add_shift) << 1);
        op_d(4, 0, args().with_u(&[0, 0, 1, mask]))?;
    }
    Ok(ok)
}

pub(crate) fn shift_date(base: *mut c_void, shift: *mut c_void) -> Result<*mut c_void, SiftError> {
    let op = pg_leaf::lookup_operator(1082, 23, 0, c"+".as_ptr().cast_mut().cast())?;
    pg_leaf::make_op(op, 1082, 0, base, shift, 0, 0, 1)
}

pub(crate) fn freg_own(
    context: *mut c_void,
    registry: *mut c_void,
    drop_fn: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let ap = SiftApArgs::default().ptrs((context, registry, drop_fn));
    Ok(op_d(1, 8, ap)?.p[0])
}

pub(crate) fn card_ensure_col(stats: *mut c_void, col: u64) -> Result<(), SiftError> {
    let ap = SiftApArgs::default().ptrs((stats,)).with_u(&[0, 0, col]);
    op_d(4, 6, ap)?;
    Ok(())
}

pub(crate) fn refuse_init_pg() -> Result<(), SiftError> {
    op_d(1, 5, SiftApArgs::default())?;
    Ok(())
}

pub(crate) fn plan_qual_sel(
    stmt: *mut c_void,
    qual: *mut c_void,
    scan: u64,
    rel: u64,
) -> Result<(f64, f64), SiftError> {
    let ap = SiftApArgs::default()
        .ptrs((stmt, qual))
        .with_u(&[0, 0, scan, rel]);
    let r = op_d(4, 1, ap)?;
    Ok((r.d[0], r.d[1]))
}
