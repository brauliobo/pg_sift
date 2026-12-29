use crate::abi::consts::{PVC_RECURSE_AGGREGATES, PVC_RECURSE_WINDOWFUNCS};
use crate::plan::host::client::{fd_get, fd_ptr, fd_set, fd_set_ptr};
use crate::plan::host::inlines::copy_string;
use crate::plan::host::{invoke, pg};
use crate::plan::pb::backend::run::*;
pub(crate) struct WhyRow {
    pub(crate) store: *mut sift_abi::PgNode,
    pub(crate) desc: *mut sift_abi::PgNode,
    pub(crate) name: *mut sift_abi::PgNode,
    pub(crate) slug: *mut sift_abi::PgNode,
    pub(crate) reason: *mut sift_abi::PgNode,
    pub(crate) action: *mut sift_abi::PgNode,
    pub(crate) candidate: *mut sift_abi::PgNode,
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
        let ap = crate::plan::host::operations::ApPlanHooks::default()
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
    pub(crate) name: *mut sift_abi::PgNode,
    pub(crate) slug: *mut sift_abi::PgNode,
    pub(crate) reason: *mut sift_abi::PgNode,
    pub(crate) candidate: *mut sift_abi::PgNode,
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
    pub(crate) fn execute(self) -> Result<*mut sift_abi::PgNode, SiftError> {
        let old = pg::switch(self.context.cast());
        let nt = pg::alloc_zero(struct_size(SZ_SIFTREFUSALNOTE))?;
        let arm = invoke::ptr_ptr_u64(pnstrdup as *mut sift_abi::PgNode, self.name, self.name_len)?;
        let rsn = invoke::ptr_ptr_u64(
            pnstrdup as *mut sift_abi::PgNode,
            self.reason,
            self.reason_len,
        )?;
        let cand = if self.candidate.is_null() {
            core::ptr::null_mut::<sift_abi::PgNode>()
        } else {
            copy_string(self.candidate)?.cast()
        };
        let (coid, cam) = (self.oid, self.am);
        let copy_name = |oid, lookup| -> Result<*mut sift_abi::PgNode, SiftError> {
            if oid == 0 {
                return Ok(core::ptr::null_mut());
            }
            let name = invoke::ptr_u32(lookup, oid)?;
            if name.is_null() {
                Ok(core::ptr::null_mut())
            } else {
                Ok(copy_string(name)?)
            }
        };
        let cname = copy_name(coid, get_rel_name as *mut sift_abi::PgNode)?;
        let cam_n = copy_name(cam, get_am_name as *mut sift_abi::PgNode)?;
        fd_set_ptr(nt, FD_SIFTREFUSALNOTE_ARM, arm);
        fd_set_ptr(nt, FD_SIFTREFUSALNOTE_SLUG, self.slug);
        fd_set_ptr(nt, FD_SIFTREFUSALNOTE_REASON, rsn);
        fd_set_ptr(nt, FD_SIFTREFUSALNOTE_CANDIDATE, cand);
        fd_set(nt, FD_SIFTREFUSALNOTE_CANDIDATE_OID, coid);
        fd_set_ptr(nt, FD_SIFTREFUSALNOTE_CANDIDATE_NAME, cname);
        fd_set_ptr(nt, FD_SIFTREFUSALNOTE_CANDIDATE_AM, cam_n);
        fd_set(nt, FD_SIFTREFUSALNOTE_CUBE_ORDINAL, self.ordinal as u64);
        fd_set(nt, FD_SIFTREFUSALNOTE_SCAN_COST, self.scan.to_bits());
        fd_set(nt, FD_SIFTREFUSALNOTE_NORMAL_COST, self.normal.to_bits());
        fd_set(nt, FD_SIFTREFUSALNOTE_COVERAGE, self.coverage.to_bits());
        fd_set(
            nt,
            FD_SIFTREFUSALNOTE_LINKED_RATIO,
            self.linked_ratio.to_bits(),
        );
        let lst = pg::append(self.list.cast(), nt)?;
        let _ = pg::switch(old);
        Ok(lst)
    }
}
pub(crate) struct RefusalNotice {
    pub(crate) slug: *mut sift_abi::PgNode,
    pub(crate) reason: *mut sift_abi::PgNode,
    pub(crate) name: *mut sift_abi::PgNode,
    pub(crate) action: *mut sift_abi::PgNode,
    pub(crate) reason_len: u64,
    pub(crate) name_len: u64,
}
impl RefusalNotice {
    pub(crate) fn execute(self) -> Result<(), SiftError> {
        let ap = crate::plan::host::operations::ApPlanHooks::default()
            .ptrs((self.slug, self.reason, self.name, self.action))
            .with_u(&[0, 0, self.reason_len, self.name_len]);
        op_d(1, 2, ap)?;
        Ok(())
    }
}
pub(crate) fn scope_context(
    previous: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    invoke::void(sift_xact_touch as *mut sift_abi::PgNode)?;
    let g0 = crate::plan::host::snapshot::planner_settings();
    let cur = g0.current_context;
    if cur != previous.cast() {
        let _ = pg::on_reset(cur.cast(), pb_cb(0), cur.cast())?;
    }
    Ok(cur.cast())
}
pub(crate) fn scope_placed(
    plan: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let rt = fd_ptr(plan, FD_PLANNEDSTMT_RTABLE);
    let pi = fd_ptr(plan, FD_PLANNEDSTMT_PERMINFOS);
    invoke::bool_ptr_ptr_bool(ExecCheckPermissions as *mut sift_abi::PgNode, rt, pi, 1)?;
    Ok(invoke::ptr_ptr(
        sift_agg_scope_placed as *mut sift_abi::PgNode,
        plan,
    )?)
}
pub(crate) fn scope_unread(
    plan: *mut sift_abi::PgNode,
) -> Result<(*mut sift_abi::PgNode, bool), SiftError> {
    let p = plan;
    let planned = invoke::bool_ptr(sift_agg_scope_planned as *mut sift_abi::PgNode, p)?;
    let unread = invoke::ptr_ptr(sift_agg_scope_unread as *mut sift_abi::PgNode, p)?;
    Ok((unread, planned != 0))
}
pub(crate) fn begin_explain(
    fcinfo: *mut sift_abi::HostCallInfo,
) -> Result<(*mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    let ap = crate::plan::host::operations::ApPlanHooks::default().ptrs((fcinfo,));
    let r = op_d(1, 3, ap)?;
    Ok((r.query.cast(), r.sql.cast()))
}
pub(crate) fn note_candidate(
    note: *mut sift_abi::PgNode,
) -> Result<(*mut sift_abi::PgNode, u32), SiftError> {
    let sl = fd_ptr(note, FD_SIFTREFUSALNOTE_SLUG);
    let co = fd_get(note, FD_SIFTREFUSALNOTE_CANDIDATE_OID);
    Ok((sl, co as u32))
}
pub(crate) fn scope_planned(plan: *mut sift_abi::PgNode, whole: bool) -> Result<bool, SiftError> {
    let planned = if whole {
        invoke::bool_ptr(sift_agg_scope_planned as *mut sift_abi::PgNode, plan)?
    } else {
        invoke::bool_ptr(sift_agg_scope_scan_planned as *mut sift_abi::PgNode, plan)?
    };
    Ok(planned != 0)
}
pub(crate) fn explain_row(
    store: *mut sift_abi::PgNode,
    desc: *mut sift_abi::PgNode,
    slug: *mut sift_abi::PgNode,
    text: *mut sift_abi::PgNode,
    action: *mut sift_abi::PgNode,
    limit: bool,
) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApPlanHooks::default()
        .ptrs((store, desc, slug, text, action));
    ap.flags = u64::from(limit);
    op_d(1, 4, ap)?;
    Ok(())
}
pub(crate) fn clear_memo(
    context: *mut sift_abi::PgNode,
    slot: *mut sift_abi::PgNode,
    stride: usize,
) -> Result<(), SiftError> {
    invoke::void_ptr(sift_cache_delete_context as *mut sift_abi::PgNode, context)?;
    unsafe { ptr::write_bytes(slot.cast::<u8>(), 0, stride) };
    Ok(())
}
pub(crate) fn cached_specs(
    rel: u32,
    text: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let ap = crate::plan::host::operations::ApPlanHooks::default()
        .ptrs((text,))
        .with_u(&[0, 0, u64::from(rel)]);
    let result = op_d(2, 2, ap)?;
    Ok(result.query.cast())
}
pub(crate) fn specs_context() -> Result<*mut sift_abi::PgNode, SiftError> {
    let ap = crate::plan::host::operations::ApPlanHooks::default();
    let result = op_d(2, 3, ap)?;
    Ok(result.query.cast())
}
pub(crate) fn publish_specs(
    rel: u32,
    context: *mut sift_abi::HostMemCtx,
    text: *mut sift_abi::PgNode,
    specs: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let ap = crate::plan::host::operations::ApPlanHooks::default()
        .ptrs((context, text, specs))
        .with_u(&[0, 0, u64::from(rel)]);
    op_d(2, 4, ap)?;
    Ok(())
}
pub(crate) fn cached_legs(
    rel: u32,
    scope: i32,
    legs: *mut sift_abi::PgNode,
) -> Result<(Option<i32>, u64), SiftError> {
    let ap = crate::plan::host::operations::ApPlanHooks::default()
        .ptrs((legs,))
        .with_i(&[scope as i64])
        .with_u(&[0, 0, u64::from(rel)]);
    let result = op_d(2, 5, ap)?;
    Ok((
        (result.action != 0).then_some(result.kind as i32),
        result.hook,
    ))
}
pub(crate) fn find_legs(
    index: *mut sift_abi::PgNode,
    scope: i32,
    generation: u64,
    legs: *mut sift_abi::PgNode,
) -> Result<(i32, bool), SiftError> {
    let ap = crate::plan::host::operations::ApPlanHooks::default()
        .ptrs((index, legs))
        .with_i(&[scope as i64])
        .with_u(&[0, 0, generation]);
    let result = op_d(2, 6, ap)?;
    Ok((result.kind as i32, result.action != 0))
}
pub(crate) fn publish_legs(
    rel: u32,
    generation: u64,
    scope: i32,
    count: i32,
    legs: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let ap = crate::plan::host::operations::ApPlanHooks::default()
        .ptrs((legs,))
        .with_i(&[scope as i64, count as i64])
        .with_u(&[0, 0, u64::from(rel), generation]);
    op_d(2, 7, ap)?;
    Ok(())
}
pub(crate) fn materialize_scope(
    all: *mut sift_abi::PgNode,
    view: *mut sift_abi::PgNode,
    columns: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let vw = unsafe { &*view.cast::<SiftRsScopeSpecView>() };
    let sp = pg::alloc_zero(struct_size(SZ_SIFTSCOPESPEC))?;
    let kn = copy_string(vw.key_name.cast_mut().cast())?;
    let fk = copy_string(vw.fk.cast_mut().cast())?;
    let txt = copy_string(vw.raw_text.cast_mut().cast())?;
    fill_scope_rel(fd_addr(sp, FD_SIFTSCOPESPEC_REL), &vw.rel)?;
    let jn = if vw.has_joined {
        let r = pg::alloc_zero(struct_size(SZ_SIFTSCOPEREL))?;
        fill_scope_rel(r, &vw.joined)?;
        r
    } else {
        core::ptr::null_mut::<sift_abi::PgNode>().cast()
    };
    let via = if vw.has_via {
        let r = pg::alloc_zero(struct_size(SZ_SIFTSCOPEREL))?;
        fill_scope_rel(r, &vw.via)?;
        r
    } else {
        core::ptr::null_mut::<sift_abi::PgNode>().cast()
    };
    fd_set_ptr(sp, FD_SIFTSCOPESPEC_KEY_NAME, kn);
    fd_set_ptr(sp, FD_SIFTSCOPESPEC_FK, fk);
    fd_set_ptr(sp, FD_SIFTSCOPESPEC_JOINED, jn);
    fd_set_ptr(sp, FD_SIFTSCOPESPEC_VIA, via);
    fd_set_ptr(sp, FD_SIFTSCOPESPEC_COLS, columns);
    fd_set(
        sp,
        FD_SIFTSCOPESPEC_MAX_MULTIPLICITY,
        vw.max_multiplicity.to_bits(),
    );
    fd_set_ptr(sp, FD_SIFTSCOPESPEC_TEXT, txt);
    let n = fd_get(all, FD_SIFTSCOPESPECS_N);
    arr_rw(
        fd_addr(all, FD_SIFTSCOPESPECS_S),
        8,
        n,
        true,
        (sp) as usize as u64,
    );
    fd_set(all, FD_SIFTSCOPESPECS_N, n + 1);
    Ok(())
}
pub(crate) fn scope_message(
    query: *mut sift_abi::PgNode,
    pairs: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe {
        let s0 = core::ffi::CStr::from_ptr(query.cast())
            .to_str()
            .unwrap_or("");
        let s1 = core::ffi::CStr::from_ptr(pairs.cast())
            .to_str()
            .unwrap_or("");
        let msg = format!("_scope: {s0} -> {s1}\0");
        Ok(copy_string(msg.as_ptr().cast_mut().cast())?)
    }
}
pub(crate) fn memo_matches(
    slot: *mut sift_abi::PgNode,
    context: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let ap = crate::plan::host::operations::ApPlanHooks::default().ptrs((slot, context));
    Ok(op_d(2, 8, ap)?.action != 0)
}
pub(crate) fn parallel_workers(
    rel: *mut sift_abi::HostRelOptInfo,
    index: *mut sift_abi::PgNode,
    limit: i32,
) -> Result<i32, SiftError> {
    let p0 = fd_get(rel.cast(), FD_RELOPTINFO_PAGES) as u32 as f64;
    let p1 = fd_get(index, FD_INDEXOPTINFO_PAGES) as u32 as f64;
    Ok(invoke::int_ptr_f64_f64_int(
        compute_parallel_worker as *mut sift_abi::PgNode,
        rel.cast(),
        (-1.0f64).to_bits(),
        p1.max(p0).to_bits(),
        limit as u64,
    )? as i32)
}
pub(crate) fn partial_path(
    rel: *mut sift_abi::HostRelOptInfo,
    serial: *mut sift_abi::PgNode,
    workers: i32,
    rows: f64,
    startup: f64,
    total: f64,
) -> Result<(), SiftError> {
    let par = pg::make_or_copy(21, serial)?;
    crate::plan::host::client::fd_set(par, FD_PATH_PARALLEL_AWARE, 1);
    crate::plan::host::client::fd_set(par, FD_PATH_PARALLEL_SAFE, 1);
    crate::plan::host::client::fd_set(par, FD_PATH_PARALLEL_WORKERS, workers as u64);
    crate::plan::host::client::fd_set(par, FD_PATH_ROWS, rows.to_bits());
    crate::plan::host::client::fd_set(par, FD_PATH_STARTUP_COST, startup.to_bits());
    crate::plan::host::client::fd_set(par, FD_PATH_TOTAL_COST, total.to_bits());
    pg::add_partial_path(rel.cast(), par)?;
    Ok(())
}
pub fn rewrite_pass(pass: u64, query: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    use crate::plan::bridge::pt::PtRestHost;
    use crate::plan::pb::rules_cte;
    use sift_cost::plan_tail::{all_rewrite, shared_reduce};
    let q = query;
    let changed = match pass {
        0 => u64::from(all_rewrite::run_all_sublink_rewrite(
            &PtRestHost::new(&rules_cte::all_rewrite_ext),
            q as usize as u64,
        )?),
        1 => u64::from(all_rewrite::run_having_to_where(
            &PtRestHost::new(&|_, _, _, _, _, _, _| Ok([0; 4])),
            q as usize as u64,
        )?),
        2 => invoke::bool_ptr(sift_agg_having_filter_push as *mut sift_abi::PgNode, q)?,
        3 => invoke::bool_ptr(sift_agg_distinct_key_presence as *mut sift_abi::PgNode, q)?,
        4 => invoke::bool_ptr(sift_agg_cte_lineage_rewrite as *mut sift_abi::PgNode, q)?,
        5 => invoke::bool_ptr(sift_agg_inline_laterals as *mut sift_abi::PgNode, q)?,
        6 => invoke::bool_ptr(sift_agg_inline_mappings as *mut sift_abi::PgNode, q)?,
        7 => invoke::bool_ptr(sift_agg_place_dimension_unnests as *mut sift_abi::PgNode, q)?,
        8 => invoke::bool_ptr(sift_agg_flat_decorrelate as *mut sift_abi::PgNode, q)?,
        9 => invoke::bool_ptr_bool(sift_agg_mark_join_unnest as *mut sift_abi::PgNode, q, 1)?,
        10 => invoke::bool_ptr(sift_agg_exists_lookup_rewrite as *mut sift_abi::PgNode, q)?,
        11 => invoke::bool_ptr(sift_agg_invert_parents as *mut sift_abi::PgNode, q)?,
        12 => invoke::bool_ptr(sift_agg_left_join_partials as *mut sift_abi::PgNode, q)?,
        14 => invoke::bool_ptr(sift_agg_lateral_union as *mut sift_abi::PgNode, q)?,
        15 => u64::from(shared_reduce::run_shared_fact_reduce(
            &PtRestHost::new(&rules_cte::shared_reduce_ext),
            q as usize as u64,
        )?),
        16 => invoke::bool_ptr(sift_agg_union_partials as *mut sift_abi::PgNode, q)?,
        17 => invoke::bool_ptr(sift_agg_window_cut as *mut sift_abi::PgNode, q)?,
        18 => invoke::bool_ptr(sift_agg_first_value_distinct as *mut sift_abi::PgNode, q)?,
        19 => invoke::bool_ptr(sift_agg_key_push as *mut sift_abi::PgNode, q)?,
        20 => u64::from(crate::plan::rewrites::pk_strip::pk_strip_impl(q)?),
        22 => invoke::bool_ptr(sift_agg_distinct_semi_scope as *mut sift_abi::PgNode, q)?,
        99 => invoke::bool_ptr(
            sift_cte_prune_materialized_outputs as *mut sift_abi::PgNode,
            q,
        )?,
        _ => 0,
    };
    Ok(changed != 0)
}
pub(crate) fn outer_ref(node: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    crate::ile::safety_pred::outer_refs_node_impl(node, 0)
}
pub(crate) fn planner_replaces(node: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    Ok(
        unsafe { sift_cte_planner_replaces((node).cast(), core::ptr::null_mut()) }
            .map(u64::from)?
            != 0,
    )
}
pub(crate) fn sort_expression(
    clause: *mut sift_abi::PgNode,
    list: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::sort_expression(clause, list)?)
}
pub(crate) fn window_vars(node: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pull_vars(
        node,
        PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS,
    )?)
}
pub(crate) fn safe_quals(quals: *mut sift_abi::PgNode, flags: u8) -> Result<bool, SiftError> {
    Ok(unsafe { sift_cte_quals_ec_safe((quals).cast(), flags) }.map(u64::from)? != 0)
}
pub(crate) fn and_clauses(
    quals: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::ast_ands_implicit(quals)?)
}
pub(crate) fn contains_window(node: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    Ok(pg::ast_window(node)? != 0)
}
pub(crate) fn inlined(cte: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    sift_plan_ir::cte::read_eval_driver::run_cte_inlined(
        &mut crate::plan::bridge::pg_ast::PgCteHost,
        crate::plan::bridge::pg_ast::from_ptr(cte),
    )
}
pub(crate) fn folded_query(
    cache: *mut sift_abi::PgNode,
    query: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(invoke::ptr_ptr_ptr(
        sift_cte_folded_query_cached as *mut sift_abi::PgNode,
        cache,
        query,
    )?)
}
pub(crate) fn window_target(
    list: *mut sift_abi::PgNode,
    resno: i16,
) -> sift_plan_ir::cte::window_driver::WinTleInfo {
    use sift_plan_ir::cte::window_driver::WinTleInfo;
    let te = pg::ast_tle_by_resno(list, i64::from(resno));
    if te.is_null() {
        return WinTleInfo::default();
    }
    let ex = fd_ptr(te, FD_TARGETENTRY_EXPR);
    let rj = fd_get(te, FD_TARGETENTRY_RESJUNK);
    let sgr = fd_get(te, FD_TARGETENTRY_RESSORTGROUPREF);
    WinTleInfo {
        found: true,
        resjunk: rj != 0,
        ressortgroupref: sgr as u32,
        expr: crate::plan::bridge::pg_ast::from_ptr(ex),
    }
}
pub(crate) fn shift_plan(context: *mut sift_abi::PgNode) -> Result<[u64; 4], SiftError> {
    let ap = crate::plan::host::operations::ApPlanHooks::default()
        .ptrs((context,))
        .with_u(&[0, 0, 3]);
    let p = op_d(4, 0, ap)?.query;
    let rt = fd_ptr(p.cast_const().cast(), FD_AGGPLAN_ROOT);
    let rl = fd_ptr(p.cast_const().cast(), FD_AGGPLAN_REL);
    let out = fd_ptr(p.cast_const().cast(), FD_AGGPLAN_OUT);
    let parse = fd_get(rt, FD_PLANNERINFO_PARSE);
    let pr = fd_ptr(rt, FD_PLANNERINFO_PARENT_ROOT);
    let bri = fd_get(rl, FD_RELOPTINFO_BASERESTRICTINFO);
    let oex = if !out.is_null() {
        let rtg = fd_ptr(out, FD_RELOPTINFO_RELTARGET);
        fd_get(rtg, FD_PATHTARGET_EXPRS)
    } else {
        0
    };
    Ok([parse, bri, oex, u64::from(!pr.is_null())])
}
pub(crate) fn place_keys(
    context: *mut sift_abi::PgNode,
    base: *mut sift_abi::PgNode,
    shift: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let args =
        || crate::plan::host::operations::ApPlanHooks::default().ptrs((context, base, shift));
    let r = op_d(4, 0, args())?;
    if r.action == 0 {
        return Ok(false);
    }
    let mut add_base = false;
    let mut add_shift = false;
    let ok = unsafe {
        crate::plan::tail::plan::sift_rs_pt_date_shift_place_keys(
            r.query.cast(),
            r.sql.cast(),
            r.hook & 1 != 0,
            r.statement.cast(),
            r.hook & 2 != 0,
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
pub(crate) fn shift_date(
    base: *mut sift_abi::PgNode,
    shift: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let op = pg::lookup_operator(1082, 23, 0, c"+".as_ptr().cast_mut().cast())?;
    pg::make_op(op, 1082, 0, base, shift, 0, 0, 1)
}
pub(crate) fn freg_own(
    context: *mut sift_abi::PgNode,
    registry: *mut sift_abi::PgNode,
    drop_fn: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let ap =
        crate::plan::host::operations::ApPlanHooks::default().ptrs((context, registry, drop_fn));
    Ok(op_d(1, 8, ap)?.query.cast())
}
pub(crate) fn card_ensure_col(stats: *mut sift_abi::PgNode, col: u64) -> Result<(), SiftError> {
    let ap = crate::plan::host::operations::ApPlanHooks::default()
        .ptrs((stats,))
        .with_u(&[0, 0, col]);
    op_d(4, 6, ap)?;
    Ok(())
}
pub(crate) fn plan_qual_sel(
    stmt: *mut sift_abi::PgNode,
    qual: *mut sift_abi::PgNode,
    scan: u64,
    rel: u64,
) -> Result<(f64, f64), SiftError> {
    let ap = crate::plan::host::operations::ApPlanHooks::default()
        .ptrs((stmt, qual))
        .with_u(&[0, 0, scan, rel]);
    let r = op_d(4, 1, ap)?;
    Ok((r.cost, r.rows))
}
pub(crate) fn record_refusal(why: u32) -> Result<(), SiftError> {
    invoke::void_u32_int(
        sift_stats_refusal as *mut sift_abi::PgNode,
        why as u64,
        (-1i64) as u64,
    )?;
    Ok(())
}
pub(crate) fn touch_transaction() -> Result<(), SiftError> {
    invoke::void(sift_xact_touch as *mut sift_abi::PgNode)?;
    Ok(())
}
pub(crate) fn extra_children(
    plan: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(invoke::ptr_ptr(
        sift_plan_extra_children as *mut sift_abi::PgNode,
        plan,
    )?)
}
pub(crate) fn tuple_count(store: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(invoke::u64_ptr(
        tuplestore_tuple_count as *mut sift_abi::PgNode,
        store,
    )?)
}
pub(crate) fn new_specs() -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::alloc_zero(struct_size(SZ_SIFTSCOPESPECS))
}
pub(crate) fn scope_pairs(
    index: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(invoke::ptr_ptr(
        sift_scope_am_pairs as *mut sift_abi::PgNode,
        index,
    )?)
}
pub(crate) fn column_scope(
    index: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(invoke::ptr_ptr(
        sift_col_options_scope as *mut sift_abi::PgNode,
        index,
    )?)
}
pub(crate) fn table_scope(
    index: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(invoke::ptr_ptr(
        sift_table_scope_option as *mut sift_abi::PgNode,
        index,
    )?)
}
pub(crate) fn register_cache(kind: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    invoke::void_ptr(sift_cache_register as *mut sift_abi::PgNode, kind)?;
    Ok(())
}
pub(crate) fn secured(
    root: *mut sift_abi::PgNode,
    rel: *mut sift_abi::HostRelOptInfo,
) -> Result<bool, SiftError> {
    Ok(invoke::bool_ptr_ptr(rel_secured as *mut sift_abi::PgNode, root, rel.cast())? != 0)
}
pub(crate) fn has_score(
    root: *mut sift_abi::PgNode,
    rel: *mut sift_abi::HostRelOptInfo,
) -> Result<bool, SiftError> {
    Ok(!invoke::ptr_ptr_ptr(score_exprs as *mut sift_abi::PgNode, root, rel.cast())?.is_null())
}
pub(crate) fn outer_ref(node: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    crate::ile::safety_pred::outer_refs_node_impl(node, 0)
}
pub(crate) fn planner_replaces(node: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    Ok(
        unsafe { sift_cte_planner_replaces((node).cast(), core::ptr::null_mut()) }
            .map(u64::from)?
            != 0,
    )
}
pub(crate) use pg::sort_expression;
pub(crate) fn window_vars(node: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pull_vars(
        node,
        PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS,
    )?)
}
pub(crate) fn safe_quals(quals: *mut sift_abi::PgNode, flags: u8) -> Result<bool, SiftError> {
    Ok(unsafe { sift_cte_quals_ec_safe((quals).cast(), flags) }.map(u64::from)? != 0)
}
pub(crate) use pg::ast_ands_implicit as and_clauses;
pub(crate) fn contains_window(node: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    Ok(pg::ast_window(node)? != 0)
}
pub(crate) fn inlined(cte: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    Ok(invoke::bool_ptr(sift_cte_inlined as *mut sift_abi::PgNode, cte)? != 0)
}
pub(crate) fn folded_query(
    cache: *mut sift_abi::PgNode,
    query: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(invoke::ptr_ptr_ptr(
        sift_cte_folded_query_cached as *mut sift_abi::PgNode,
        cache,
        query,
    )?)
}
pub(crate) fn in_date_range(
    value: *mut sift_abi::PgNode,
    bounds: &[i32],
    low: *mut sift_abi::PgNode,
    high: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_i32_i32_bool_ptr_ptr(
        agg_date_in_range as *mut sift_abi::PgNode,
        value,
        bounds[0] as u64,
        bounds[1] as u64,
        0,
        low,
        high,
    )?)
}
pub(crate) fn append_quals(
    left: *mut sift_abi::PgNode,
    right: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(
        unsafe { agg_append_and_quals((left).cast(), (right).cast()) }
            .map(|p| p.cast::<sift_abi::PgNode>())?,
    )
}
pub(crate) fn refuse_init_pg() -> Result<(), SiftError> {
    op_d(1, 5, crate::plan::host::operations::ApPlanHooks::default())?;
    Ok(())
}
