//! PostgreSQL callbacks for planning, transaction staging and verification.

use super::host;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::sys::pg_layout;

use sift_host::SiftError;

use crate::SiftAnalyzerConfig;
use crate::bm25::sift_agg_live_outer_paths;
use crate::bm25::sift_agg_live_upper_paths;
use crate::bm25::sift_agg_refuse_enter_level;
use crate::bm25::sift_agg_refuse_leave_level;
use crate::bm25::sift_agg_upper_paths;
use crate::bm25::sift_query_touches_sift;
use crate::host::pg_mcxt_switch;

use crate::planner_maintenance::pg_syms::{
    AbortCurrentTransaction, CopyErrorData, FlushErrorState, GetTransactionSnapshot,
    PopActiveSnapshot, PushActiveSnapshot, copyObjectImpl, equal, lappend, makeConst,
    makeTargetEntry, makeVar, palloc, pg_try, sift_agg_adaptive_branch, sift_agg_refuse,
};
use crate::planner_maintenance::plan::ast::list_len;
use crate::planner_maintenance::plan::ast::list_nth;
use sift_abi::pg::INT8OID;
use sift_pg_base::abi::engine::plan::AGG_REFUSE_NO_SOURCE;

const SIFT_ADAPTIVE_SMALL: c_int = 1;
const SIFT_ADAPTIVE_LARGE: c_int = 2;

unsafe extern "C" {
    fn bm25_run_with_agg_force(cb: unsafe extern "C" fn(*mut c_void), ctx: *mut c_void);
}

fn append_score_target_entries(
    query: *mut c_void,
    src: *mut c_void,
    mut tl: *mut sift_abi::PgList,
    named: bool,
) -> Result<(), SiftError> {
    let found = host::find_scores(src)?;
    let nf = list_len(found);
    let mut tlen = list_len(tl) as i16;
    for i in 0..nf {
        let e = list_nth(found, i);
        tlen += 1;
        let nm = if named {
            Some(std::ffi::CString::new(format!("sift_returning_score_{i}")).unwrap_or_default())
        } else {
            None
        };
        tl = pg_try(|| unsafe {
            let ps = match nm.as_ref() {
                Some(s) => {
                    let b = s.as_bytes_with_nul();
                    let p = palloc(b.len()).cast::<c_char>();
                    ptr::copy_nonoverlapping(s.as_ptr(), p, b.len());
                    p
                }
                None => ptr::null_mut(),
            };
            lappend(
                tl,
                makeTargetEntry(copyObjectImpl(e), tlen, ps, true).cast(),
            )
        })?;
    }
    if nf > 0 {
        host::set_targets(query, tl);
    }
    Ok(())
}

unsafe fn run_upper_arms_rs(
    r: *mut c_void,
    st: c_int,
    in_rel: *mut c_void,
    out_rel: *mut c_void,
    ex: *mut c_void,
) {
    unsafe {
        if sift_query_touches_sift(r.cast()) {
            let _ = super::plan::count_upper_paths(
                r.cast(),
                i64::from(st),
                in_rel.cast(),
                out_rel.cast(),
            );
            sift_agg_upper_paths(r.cast(), st as u32, in_rel.cast(), out_rel.cast(), ex);
            sift_agg_live_upper_paths(r.cast(), st, in_rel.cast(), out_rel.cast(), ex);
        }
        if st == pg_layout().upperrel_group_agg {
            sift_agg_live_outer_paths(r.cast(), st, in_rel.cast(), out_rel.cast(), ex);
        }
    }
}

/// # Safety
/// Called from PG maintenance worker error handler with a valid `MemoryContext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_worker_failed(
    kind: *const c_char,
    oid: u32,
    name: *const c_char,
    cx: *mut c_void,
) {
    crate::index_access::pg_call(ptr::null_mut(), || {
        let err = pg_try(|| unsafe {
            let _ = pg_mcxt_switch(cx.cast());
            let e = CopyErrorData();
            FlushErrorState();
            AbortCurrentTransaction();
            e
        })?;
        super::maint::maint_worker_failed_after_abort(kind.cast(), oid, name.cast_mut().cast(), err)
    });
}

/// # Safety
/// Called from C `sift_f1_verify_run` as `step_store` callback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_v_step_store_rs(bv_raw: *mut c_void) {
    crate::index_access::pg_call(ptr::null_mut(), || {
        let idx = unsafe { *bv_raw.cast::<*mut sift_abi::HostRel>() };
        pg_try(|| unsafe {
            crate::bm25::sift_store_verify(idx);
            let snap = crate::bm25::sift_dir_read(idx);
            *bv_raw.cast::<*mut c_void>().add(1) = snap.cast();
            let mut cfg = SiftAnalyzerConfig::zeroed();
            crate::entry::misc_api::sift_analyzer_config_from_index(idx, &mut cfg);
            host::check_options(
                idx,
                snap.cast(),
                cfg.tsconfig.as_ptr().cast_mut().cast(),
                u64::from(cfg.hash),
            );
        })
    });
}

/// # Safety
/// Called from C `table_index_build_scan` during `sift_verify(..., heap => true)`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_heap_check_tramp_rs(
    _index: *mut c_void,
    tid: *mut c_void,
    values: *mut usize,
    isnull: *mut bool,
    alive: bool,
    state: *mut c_void,
) {
    if !alive {
        return;
    }
    crate::index_access::pg_call(ptr::null_mut(), || {
        pg_try(|| unsafe {
            let fields = state.cast::<*mut c_void>();
            let keys = *fields.add(0);
            let rowcx = *fields.add(1);
            let rs_ctx = *fields.add(2);
            crate::dispatch::pg_mcxt_reset(rowcx.cast());
            let t = crate::index_access::doc::sift_bm25_keys_doc(
                keys,
                values.cast(),
                isnull,
                rowcx.cast(),
            );
            if !t.is_null() {
                let mut ptr = ptr::null();
                let mut len: c_int = 0;
                crate::dispatch::pos_text_slice(t, &mut ptr, &mut len);
                let _ = crate::planner_maintenance::seg_verify::bm25_heap_check_doc_cb(
                    rs_ctx,
                    tid.cast(),
                    ptr,
                    len,
                );
            }
        })
    });
}

/// # Safety
/// Called from C `returning_mut_cb` on a matching `FuncExpr`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_returning_lookup_rs(
    node: *mut c_void,
    seen_slot: *mut *mut sift_abi::PgList,
    tlist: *mut sift_abi::PgList,
) -> *mut c_void {
    unsafe {
        let mut seen = *seen_slot;
        let nseen = list_len(seen);
        let mut idx: Option<usize> = None;
        for i in 0..nseen {
            if equal(list_nth(seen, i), node.cast()) {
                idx = Some(i);
                break;
            }
        }
        let idx = match idx {
            Some(i) => i,
            None => {
                seen = lappend(seen, node);
                *seen_slot = seen;
                nseen
            }
        };
        let want = format!("sift_returning_score_{idx}");
        for i in 0..list_len(tlist) {
            let te = list_nth(tlist, i);
            let ti = host::node_info(te);
            if ti.junk && !ti.detail.is_null() {
                let nm = core::ffi::CStr::from_ptr(ti.detail.cast())
                    .to_str()
                    .unwrap_or("");
                if nm == want {
                    return makeVar(-2, ti.kind as i16, 700, -1, 0, 0).cast();
                }
            }
        }
        ptr::null_mut()
    }
}

/// # Safety
/// Called from C `stage_xact` callback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25_stage_xact(kind: c_int, speculating: *mut c_int) {
    crate::index_access::pg_call(ptr::null_mut(), || {
        if kind == 1 {
            if crate::planner_maintenance::wbuf_stage::staged_any() {
                pg_try(|| unsafe { PushActiveSnapshot(GetTransactionSnapshot()) })?;
                let res = crate::planner_maintenance::wbuf_stage::flush_all_stages();
                pg_try(|| unsafe { PopActiveSnapshot() })?;
                res?;
            }
        } else if kind == 2 {
            crate::planner_maintenance::wbuf_stage::free_stages();
            unsafe { *speculating = 0 };
        }
        Ok(())
    });
}

/// # Safety
/// `parse` must be a valid PostgreSQL `Query *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25_score_planner_prep(
    parse: *mut sift_abi::PgNode,
    enable_scan: bool,
    has_am: bool,
) {
    if !has_am {
        return;
    }
    crate::index_access::pg_call(ptr::null_mut(), || {
        let q = host::query_info(parse.cast());
        let cmd = q.command;
        if enable_scan
            && (cmd == i64::from(pg_layout().cmd_update)
                || cmd == i64::from(pg_layout().cmd_delete)
                || cmd == i64::from(pg_layout().cmd_merge)
                || q.rowmarks)
        {
            let nrte = list_len(q.rtable);
            for i in 0..nrte {
                let rte = list_nth(q.rtable, i);
                pg_try(|| {
                    let subq = host::score_subquery(rte);
                    if subq.found {
                        let c0 = makeConst(INT8OID, -1, 0, 8, 0, false, true);
                        host::set_offset(subq.query, c0);
                    }
                })?;
            }
            let ncte = list_len(q.ctes);
            for i in 0..ncte {
                let cte = list_nth(q.ctes, i);
                host::materialize_score(cte)?;
            }
            if cmd == i64::from(pg_layout().cmd_merge) {
                append_score_target_entries(parse.cast(), q.actions, q.targets, false)?;
            }
        }
        let add_ret = |qp: *mut c_void| -> Result<(), SiftError> {
            let qi = host::query_info(qp);
            if qi.returning.is_null()
                || (qi.command != i64::from(pg_layout().cmd_update)
                    && qi.command != i64::from(pg_layout().cmd_delete))
            {
                return Ok(());
            }
            append_score_target_entries(qp, qi.returning, qi.targets, true)
        };
        add_ret(parse.cast())?;
        let ncte = list_len(q.ctes);
        for i in 0..ncte {
            let cte = list_nth(q.ctes, i);
            let cq = host::cte_query(cte);
            if !cq.is_null() {
                add_ret(cq)?;
            }
        }
        Ok(())
    });
}

/// # Safety
/// Arguments must be valid PostgreSQL `create_upper_paths_hook` pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25_upper_paths(
    r: *mut c_void,
    st: c_int,
    in_rel: *mut c_void,
    out_rel: *mut c_void,
    ex: *mut c_void,
    qlevel: c_int,
    is_base_rel: bool,
) {
    #[repr(C)]
    struct UpperCtx {
        r: *mut c_void,
        st: c_int,
        in_rel: *mut c_void,
        out_rel: *mut c_void,
        ex: *mut c_void,
    }
    unsafe extern "C" fn arms_cb(p: *mut c_void) {
        let ctx = unsafe { &*p.cast::<UpperCtx>() };
        unsafe { run_upper_arms_rs(ctx.r, ctx.st, ctx.in_rel, ctx.out_rel, ctx.ex) };
    }
    crate::index_access::pg_call(ptr::null_mut(), || {
        let done = pg_try(|| unsafe {
            let prev_level = sift_agg_refuse_enter_level(qlevel);
            let abranch = sift_agg_adaptive_branch(r);
            if abranch == SIFT_ADAPTIVE_SMALL as u32 {
                sift_agg_refuse_leave_level(prev_level);
                return true;
            }
            if abranch == SIFT_ADAPTIVE_LARGE as u32 {
                let mut ctx = UpperCtx {
                    r,
                    st,
                    in_rel,
                    out_rel,
                    ex,
                };
                bm25_run_with_agg_force(arms_cb, (&raw mut ctx).cast());
                sift_agg_refuse_leave_level(prev_level);
                return true;
            }
            if sift_query_touches_sift(r.cast()) {
                run_upper_arms_rs(r, st, in_rel, out_rel, ex);
            } else {
                if st == pg_layout().upperrel_group_agg && is_base_rel {
                    sift_agg_refuse(
                        c"single".as_ptr().cast_mut().cast(),
                        AGG_REFUSE_NO_SOURCE,
                        ptr::null_mut(),
                        0.0,
                        -1.0,
                    );
                }
                if st == pg_layout().upperrel_group_agg {
                    sift_agg_live_outer_paths(r.cast(), st, in_rel.cast(), out_rel.cast(), ex);
                }
            }
            sift_agg_refuse_leave_level(prev_level);
            false
        })?;
        if !done {
            super::plan::upper_paths_post(r.cast(), i64::from(st), in_rel.cast(), out_rel.cast())?;
        }
        Ok(())
    });
}
