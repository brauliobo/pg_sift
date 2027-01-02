use super::host;
use super::run_step::StepError;
use crate::bm25::{
    sift_agg_live_paths, sift_agg_refuse_enter_level, sift_agg_refuse_leave_level, sift_agg_upper_paths,
    sift_query_touches_sift,
};
use crate::index_access::with_current;
use crate::planner_maintenance::pg_syms::{
    CopyErrorData, GetTransactionSnapshot, PushActiveSnapshot, copyObjectImpl, equal, lappend, make_const,
    makeTargetEntry, makeVar, pg_try, sift_agg_adaptive_branch, sift_agg_refuse,
};
use sift_pg_base::pg::borrow::PgRefOpt;

use crate::planner_maintenance::plan::ast::{PlanList, PlanNode, PlanQuery, PlanRel, PlanRoot, plan_live};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr::{self, NonNull};
use sift_abi::pg::INT8OID;
use sift_host::SiftError;
use sift_pg_base::abi::engine::plan::AGG_REFUSE_NO_SOURCE;
use sift_pg_base::guard::opt_cstr_bytes;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::sys::pg_layout;
use sift_pg_sys::pg::{AbortCurrentTransaction, FlushErrorState, PopActiveSnapshot};
const SIFT_ADAPTIVE_SMALL: c_int = 1;
const SIFT_ADAPTIVE_LARGE: c_int = 2;
unsafe extern "C" {
    fn bm25_run_with_agg_force(cb: unsafe extern "C" fn(*mut c_void), ctx: *mut c_void);
}
fn append_score_target_entries(
    query: PlanQuery<'_>,
    src: Option<PlanNode<'_>>,
    tl: PlanList<'_>,
    named: bool,
) -> Result<(), SiftError> {
    let found = host::find_scores(src.map_or(ptr::null_mut(), |n| n.as_ptr().cast()))?;
    let mut tlen = tl.len() as i16;
    let mut tl = tl.as_ptr().cast();
    let mut added = false;
    for (i, e) in unsafe { PlanList::from_raw(found.cast()) }
        .iter()
        .map(|node| node.as_ptr().cast::<sift_abi::PgNode>())
        .enumerate()
    {
        added = true;
        tlen += 1;
        let ps = if named {
            let s = std::ffi::CString::new(format!("sift_returning_score_{i}")).unwrap_or_default();
            with_current(|cx| Ok::<_, SiftError>(cx.alloc_slice(s.as_bytes_with_nul())?.as_mut_ptr().cast::<c_char>()))?
        } else {
            ptr::null_mut()
        };
        // SAFETY: `tl` and `e` are live planner nodes; `ps` is null or palloc'd in the current context.
        tl = crate::bm25_try! { lappend(tl, makeTargetEntry(copyObjectImpl(e).cast(), tlen, ps, true).cast()) }?;
    }
    if added {
        host::set_targets(query.as_ptr().cast(), tl);
    }
    Ok(())
}
const UPPERREL_ORDERED_STAGE: c_int = 6;

fn run_upper_arms_rs(
    r: PlanRoot<'_>,
    st: c_int,
    in_rel: PlanRel<'_>,
    out_rel: PlanRel<'_>,
    ex: Option<PlanNode<'_>>,
    touches: bool,
) {
    let group_agg = pg_layout().upperrel_group_agg;
    unsafe {
        if touches {
            if st == group_agg {
                crate::index_access::pg_call(None, || {
                    super::plan::count_upper_paths(r, i64::from(st), in_rel, out_rel)
                });
            }
            sift_agg_upper_paths(r, st as u32, in_rel, out_rel, ex.as_ptr().cast());
            sift_agg_live_paths(r, st, in_rel, out_rel, ex, false);
        }
        if st == group_agg {
            sift_agg_live_paths(r, st, in_rel, out_rel, ex, true);
        }
    }
}
pub unsafe extern "C" fn sift_maint_worker_failed(
    kind: *const c_char,
    oid: u32,
    name: *const c_char,
    cx: *mut sift_abi::HostMemCtx,
) {
    // SAFETY: `kind` and `name` are live NUL-terminated C strings.
    let (k, n) = unsafe {
        (sift_pg_base::cstr::opt_c_str(kind).unwrap_or(c""), sift_pg_base::cstr::opt_c_str(name).unwrap_or(c""))
    };
    report_worker_with_error(k, oid, n, cx, || unsafe {
        let e = CopyErrorData();
        FlushErrorState();
        e.cast()
    });
}
fn report_worker_with_error(
    kind: &CStr,
    oid: u32,
    name: &CStr,
    cx: *mut sift_abi::HostMemCtx,
    make_err: impl FnOnce() -> *mut sift_pg_sys::pg::ErrorData,
) {
    crate::index_access::pg_call(None, || {
        let err = crate::bm25_try! {
            let e = McxtRef::from_raw(cx).switch(make_err);
            AbortCurrentTransaction();
            e
        }?;
        let error = NonNull::new(err).ok_or_else(|| SiftError::invariant("a worker failed without an error"))?;
        // SAFETY: the copy lives in the context of the worker, and the names as long as the call.
        unsafe { StepError::from_raw(error.cast()).report_worker(kind, name, oid) }
    });
}
pub fn report_worker_sift_error(kind: &CStr, oid: u32, name: &CStr, cx: *mut sift_abi::HostMemCtx, err: &SiftError) {
    report_worker_with_error(kind, oid, name, cx, || unsafe {
        let p = sift_pg_sys::pg::palloc0(size_of::<sift_pg_sys::pg::ErrorData>()).cast::<sift_pg_sys::pg::ErrorData>();
        (*p).elevel = sift_pg_sys::pg::ERROR;
        (*p).sqlerrcode = err.sqlstate().0;
        let msg = sift_pg_base::cstr::cstring_lossy(err.to_string());
        (*p).message = sift_pg_sys::pg::pstrdup(msg.as_ptr());
        if !err.detail().is_empty() {
            let cs = sift_pg_base::cstr::cstring_lossy(err.detail());
            (*p).detail = sift_pg_sys::pg::pstrdup(cs.as_ptr());
        }
        if !err.hint().is_empty() {
            let cs = sift_pg_base::cstr::cstring_lossy(err.hint());
            (*p).hint = sift_pg_sys::pg::pstrdup(cs.as_ptr());
        }
        p
    });
}
pub(crate) fn bm25_returning_lookup_rs<'a>(
    node: sift_pg_base::pg::borrow::PgRef<'a, sift_abi::PgNode>,
    seen_slot: &mut Option<sift_pg_base::pg::borrow::PgRef<'a, sift_abi::PgList>>,
    tlist: Option<sift_pg_base::pg::borrow::PgRef<'a, sift_abi::PgList>>,
) -> Option<sift_pg_base::pg::borrow::PgRef<'a, sift_abi::PgNode>> {
    use sift_pg_base::pg::borrow::{PgRef, PgRefOpt as _};
    unsafe {
        let mut seen = seen_slot.as_ptr();
        let idx = match PlanList::from_raw(seen.cast())
            .iter()
            .map(|n| n.as_ptr().cast::<sift_abi::PgNode>())
            .position(|s| equal(s, node.as_ptr().cast()))
        {
            Some(i) => i,
            None => {
                let nseen = PlanList::from_raw(seen.cast()).len();
                seen = lappend(seen, node.as_ptr().cast());
                *seen_slot = PgRef::from_raw(seen);
                nseen
            }
        };
        let want = format!("sift_returning_score_{idx}");
        for te in PlanList::from_raw(tlist.as_ptr().cast()).iter().map(|n| n.as_ptr().cast::<sift_abi::PgNode>()) {
            let ti = host::node_info(te);
            if ti.junk && opt_cstr_bytes(ti.detail.cast()) == want.as_bytes() {
                return PgRef::from_raw(makeVar(-2, ti.kind as i16, 700, -1, 0, 0).cast());
            }
        }
        None
    }
}
/// `kind`: 1 before a commit, 2 at the end of a transaction, 3 around a statement. The guard is entered to flush staged rows or to raise an
/// error that a callback without a guard kept.
pub extern "C" fn sift_rs_bm25_stage_event(kind: c_int, speculating: Option<&mut c_int>) {
    use crate::planner_maintenance::wbuf_stage::{flush_all_stages, free_stages, staged_any};
    unsafe {
        if kind == 2 {
            free_stages();
            if let Some(s) = speculating {
                *s = 0;
            }
        } else if kind != 0 && (staged_any() || sift_pg_base::kept::any()) {
            crate::index_access::pg_call(None, || {
                if kind == 3 {
                    return flush_all_stages();
                }
                pg_try(|| PushActiveSnapshot(GetTransactionSnapshot()))?;
                let res = flush_all_stages();
                pg_try(|| PopActiveSnapshot())?;
                res
            });
        }
    }
}
pub extern "C" fn sift_rs_bm25_score_planner_prep(
    parse: &mut sift_pg_base::sys::pg::Query,
    enable_scan: bool,
    has_am: bool,
) {
    if !has_am {
        return;
    }
    let parse = ptr::from_mut(parse);
    crate::index_access::pg_call(None, || unsafe {
        let q = host::query_info(parse.cast());
        let cmd = q.command;
        if enable_scan
            && (cmd == i64::from(pg_layout().cmd_update)
                || cmd == i64::from(pg_layout().cmd_delete)
                || cmd == i64::from(pg_layout().cmd_merge)
                || q.rowmarks)
        {
            for rte in q.rtable_list().iter().map(|node| node.as_ptr().cast::<sift_abi::PgNode>()) {
                pg_try(|| {
                    let subq = host::score_subquery(rte);
                    if subq.found {
                        let c0 = make_const(INT8OID, -1, 0, 8, 0, false, true).as_ptr();
                        host::set_offset(subq.query, c0);
                    }
                })?;
            }
            for cte in q.ctes_list().iter().map(|node| node.as_ptr().cast::<sift_abi::PgNode>()) {
                host::materialize_score(cte)?;
            }
            if cmd == i64::from(pg_layout().cmd_merge) {
                append_score_target_entries(
                    plan_live(parse)?,
                    PlanNode::from_raw(q.actions.cast()),
                    PlanList::from_raw(q.targets.cast()),
                    false,
                )?;
            }
        }
        let add_ret = |qp: PlanQuery<'_>| -> Result<(), SiftError> {
            let qi = host::query_info(qp.as_ptr().cast());
            if qi.returning.is_null()
                || (qi.command != i64::from(pg_layout().cmd_update) && qi.command != i64::from(pg_layout().cmd_delete))
            {
                return Ok(());
            }
            append_score_target_entries(
                qp,
                PlanNode::from_raw(qi.returning.cast()),
                PlanList::from_raw(qi.targets.cast()),
                true,
            )
        };
        add_ret(plan_live(parse)?)?;
        for cte in q.ctes_list().iter().map(|node| node.as_ptr().cast::<sift_abi::PgNode>()) {
            let cq = host::cte_query(cte);
            if let Some(cq) = PlanQuery::from_raw(cq.cast()) {
                add_ret(cq)?;
            }
        }
        Ok(())
    });
}
pub extern "C" fn sift_rs_bm25_upper_paths(
    r: Option<&sift_abi::HostPlannerInfo>,
    st: c_int,
    in_rel: Option<&sift_abi::HostRelOptInfo>,
    out_rel: Option<&sift_abi::HostRelOptInfo>,
    ex: Option<&sift_abi::PgNode>,
    qlevel: c_int,
    is_base_rel: bool,
) {
    let (r, in_rel, out_rel, ex) = (
        r.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut()),
        in_rel.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut()),
        out_rel.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut()),
        ex.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut()),
    );
    struct UpperCtx<'p> {
        root: PlanRoot<'p>,
        stage: c_int,
        input: PlanRel<'p>,
        output: PlanRel<'p>,
        extra: Option<PlanNode<'p>>,
    }
    unsafe extern "C" fn arms_cb(p: *mut c_void) {
        // SAFETY: bm25_run_with_agg_force calls synchronously with the context below.
        unsafe {
            let ctx = &*p.cast::<UpperCtx<'_>>();
            let touches = sift_query_touches_sift(ctx.root);
            run_upper_arms_rs(ctx.root, ctx.stage, ctx.input, ctx.output, ctx.extra, touches);
        }
    }
    let group_agg = pg_layout().upperrel_group_agg;
    crate::index_access::pg_call(None, || {
        // SAFETY: PostgreSQL passes live planner objects for the duration of the hook.
        unsafe {
            sift_pg_base::pg::planning::planning(r.cast(), |query| {
                let Some(in_ref) = query.given(in_rel.cast()) else {
                    return Ok(());
                };
                let r_ref = query.root();
                let touches = sift_query_touches_sift(r_ref);
                if !touches && st != group_agg && st != UPPERREL_ORDERED_STAGE {
                    return Ok(());
                }
                let out_ref = query.required(out_rel.cast())?;
                let ex = PlanNode::from_raw(ex.cast());
                let done = pg_try(|| {
                    let prev_level = sift_agg_refuse_enter_level(qlevel);
                    let abranch = sift_agg_adaptive_branch(r.cast());
                    if abranch == SIFT_ADAPTIVE_SMALL as u32 {
                        sift_agg_refuse_leave_level(prev_level);
                        return true;
                    }
                    if abranch == SIFT_ADAPTIVE_LARGE as u32 {
                        let mut ctx = UpperCtx { root: r_ref, stage: st, input: in_ref, output: out_ref, extra: ex };
                        bm25_run_with_agg_force(arms_cb, (&raw mut ctx).cast());
                        sift_agg_refuse_leave_level(prev_level);
                        return true;
                    }
                    if touches {
                        run_upper_arms_rs(r_ref, st, in_ref, out_ref, ex, true);
                    } else if st == group_agg {
                        if is_base_rel {
                            sift_agg_refuse("single", AGG_REFUSE_NO_SOURCE, None, 0.0, -1.0);
                        }
                        sift_agg_live_paths(r_ref, st, in_ref, out_ref, ex, true);
                    }
                    sift_agg_refuse_leave_level(prev_level);
                    false
                })?;
                if !done && (st == group_agg || st == UPPERREL_ORDERED_STAGE) {
                    super::plan::upper_paths_post(r_ref, i64::from(st), in_ref, out_ref)?;
                }
                Ok(())
            })
        }
    });
}
