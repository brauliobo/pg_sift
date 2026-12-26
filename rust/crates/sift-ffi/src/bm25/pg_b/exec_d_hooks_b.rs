//! Exported C-ABI hooks and callbacks split from `exec_d_hooks.rs`
//! (maint error handler, verify callbacks, returning/stage/upper-paths hooks).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use crate::abi::consts::{CMD_DELETE, CMD_MERGE, CMD_UPDATE, UPPERREL_GROUP_AGG};
use crate::agg_core::plan::consts::AGG_REFUSE_NO_SOURCE;
use crate::agg_plan_pl_rest_ffi::plan_core::sift_agg_upper_paths;
use crate::bm25::host::r3_host_mcxt_switch;
use crate::bm25::pg_b::Bm25PgCall;
use crate::bm25::pg_b::exec_d_hooks::{c_d, c_list_len, c_list_nth};
use crate::bm25::pg_b::pg_syms::{
    AbortCurrentTransaction, CopyErrorData, FlushErrorState, GetTransactionSnapshot,
    PopActiveSnapshot, PushActiveSnapshot, copyObjectImpl, equal, lappend, makeConst,
    makeTargetEntry, makeVar, palloc, pg_try, sift_agg_adaptive_branch, sift_agg_refuse,
};
use crate::bm25::pg_b::plan_ast::{list_len, list_nth};
use crate::bm25_engine::SiftAnalyzerConfig;
use crate::flip6_planner::pb::refuse::{sift_agg_refuse_enter_level, sift_agg_refuse_leave_level};
use crate::ile_ffi::util::{sift_agg_live_outer_paths, sift_agg_live_upper_paths};
use crate::tbc_rest_ffi::agg_join_ffi::exports::sift_query_touches_sift;
use sift_abi::pg::INT8OID;

const SIFT_ADAPTIVE_SMALL: c_int = 1;
const SIFT_ADAPTIVE_LARGE: c_int = 2;

unsafe extern "C" {
    fn bm25_run_with_agg_force(cb: unsafe extern "C" fn(*mut c_void), ctx: *mut c_void);
}

fn append_score_target_entries(
    query: *mut c_void,
    src: *mut c_void,
    mut tl: *mut c_void,
    named: bool,
) -> Result<(), SiftError> {
    let found = pg_try(|| unsafe {
        c_d(25, 25, |x| {
            x.p[0] = src;
            x.i[1] = 3;
        })
        .p[1]
    })?;
    let nf = list_len(found)?;
    let mut tlen = list_len(tl)? as i16;
    for i in 0..nf {
        let e = list_nth(found, i)?;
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
            lappend(tl, makeTargetEntry(copyObjectImpl(e), tlen, ps, true))
        })?;
    }
    if nf > 0 {
        pg_try(|| unsafe {
            let _ = c_d(25, 25, |x| {
                x.p[0] = query;
                x.p[1] = tl;
                x.i[1] = 4;
            });
        })?;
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
        if sift_query_touches_sift(r) {
            let mut c95 = Bm25PgCall::zeroed();
            c95.p[0] = r;
            c95.p[1] = in_rel;
            c95.p[2] = out_rel;
            c95.i[1] = i64::from(st);
            let _ = crate::bm25::pg_b::plan::dispatch_entry(95, &mut c95);
            sift_agg_upper_paths(r, st as u32, in_rel, out_rel, ex);
            sift_agg_live_upper_paths(r, st, in_rel, out_rel, ex);
        }
        if st == UPPERREL_GROUP_AGG {
            sift_agg_live_outer_paths(r, st, in_rel, out_rel, ex);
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
    crate::bm25::pg_a::pg_call(ptr::null_mut(), || {
        let err = pg_try(|| unsafe {
            let _ = r3_host_mcxt_switch(cx);
            let e = CopyErrorData();
            FlushErrorState();
            AbortCurrentTransaction();
            e
        })?;
        let mut c = Bm25PgCall::zeroed();
        c.p[0] = kind.cast_mut().cast();
        c.p[1] = name.cast_mut().cast();
        c.p[2] = err;
        c.u[0] = u64::from(oid);
        crate::bm25::pg_b::maint::dispatch_entry(47, &mut c)
    });
}

/// # Safety
/// Called from C `sift_f1_verify_run` as `step_store` callback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_v_step_store_rs(bv_raw: *mut c_void) {
    crate::bm25::pg_a::pg_call(ptr::null_mut(), || {
        let idx = unsafe { *bv_raw.cast::<*mut c_void>() };
        pg_try(|| unsafe {
            crate::r3_core_ffi::crt::io_meta::sift_store_verify(idx);
            let snap = crate::r3_f1_ct_ffi::core_f1_store_abi::sift_dir_read(idx);
            *bv_raw.cast::<*mut c_void>().add(1) = snap.cast();
            let mut cfg = SiftAnalyzerConfig::zeroed();
            crate::bm25::pg_misc_api::sift_analyzer_config_from_index(idx, &mut cfg);
            let _ = c_d(30, 16, |x| {
                x.p[0] = idx;
                x.p[1] = snap.cast();
                x.p[2] = cfg.tsconfig.as_ptr().cast_mut().cast();
                x.u[0] = u64::from(cfg.hash);
            });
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
    crate::bm25::pg_a::pg_call(ptr::null_mut(), || {
        pg_try(|| unsafe {
            let fields = state.cast::<*mut c_void>();
            let keys = *fields.add(0);
            let rowcx = *fields.add(1);
            let rs_ctx = *fields.add(2);
            crate::bm25::host_ops::r3_host_mcxt_reset(rowcx);
            let t = crate::bm25::pg_a::doc::sift_bm25_keys_doc(keys, values.cast(), isnull, rowcx);
            if !t.is_null() {
                let mut ptr = ptr::null();
                let mut len: c_int = 0;
                crate::bm25::host_ops::r3_pos_text_slice(t, &mut ptr, &mut len);
                let _ = crate::bm25::pg_b::seg_verify::bm25_heap_check_doc_cb(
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
    seen_slot: *mut *mut c_void,
    tlist: *mut c_void,
) -> *mut c_void {
    unsafe {
        let mut seen = *seen_slot;
        let nseen = c_list_len(seen);
        let mut idx: Option<usize> = None;
        for i in 0..nseen {
            if equal(c_list_nth(seen, i), node) {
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
        for i in 0..c_list_len(tlist) {
            let te = c_list_nth(tlist, i);
            let ti = c_d(20, 0, |x| x.p[0] = te);
            if ti.b[0] && !ti.p[2].is_null() {
                let nm = core::ffi::CStr::from_ptr(ti.p[2].cast())
                    .to_str()
                    .unwrap_or("");
                if nm == want {
                    return makeVar(-2, ti.i[2] as i16, 700, -1, 0, 0);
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
    crate::bm25::pg_a::pg_call(ptr::null_mut(), || {
        if kind == 1 {
            if crate::bm25::pg_b::wbuf_stage::staged_any() {
                pg_try(|| unsafe { PushActiveSnapshot(GetTransactionSnapshot()) })?;
                let res = crate::bm25::pg_b::wbuf_stage::flush_all_stages();
                pg_try(|| unsafe { PopActiveSnapshot() })?;
                res?;
            }
        } else if kind == 2 {
            crate::bm25::pg_b::wbuf_stage::free_stages();
            unsafe { *speculating = 0 };
        }
        Ok(())
    });
}

/// # Safety
/// `parse` must be a valid PostgreSQL `Query *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25_score_planner_prep(
    parse: *mut c_void,
    enable_scan: bool,
    has_am: bool,
) {
    if !has_am {
        return;
    }
    crate::bm25::pg_a::pg_call(ptr::null_mut(), || {
        let q = pg_try(|| unsafe { c_d(25, 24, |x| x.p[0] = parse) })?;
        let cmd = q.i[1];
        if enable_scan
            && (cmd == i64::from(CMD_UPDATE)
                || cmd == i64::from(CMD_DELETE)
                || cmd == i64::from(CMD_MERGE)
                || q.b[0])
        {
            let nrte = list_len(q.p[1])?;
            for i in 0..nrte {
                let rte = list_nth(q.p[1], i)?;
                pg_try(|| unsafe {
                    let subq = c_d(25, 25, |x| {
                        x.p[0] = rte;
                        x.i[1] = 0;
                    });
                    if subq.b[0] {
                        let c0 = makeConst(INT8OID, -1, 0, 8, 0, false, true);
                        let _ = c_d(25, 25, |x| {
                            x.p[0] = subq.p[1];
                            x.p[1] = c0;
                            x.i[1] = 1;
                        });
                    }
                })?;
            }
            let ncte = list_len(q.p[2])?;
            for i in 0..ncte {
                let cte = list_nth(q.p[2], i)?;
                pg_try(|| unsafe {
                    let _ = c_d(25, 25, |x| {
                        x.p[0] = cte;
                        x.i[1] = 2;
                    });
                })?;
            }
            if cmd == i64::from(CMD_MERGE) {
                append_score_target_entries(parse, q.p[3], q.p[4], false)?;
            }
        }
        let add_ret = |qp: *mut c_void| -> Result<(), SiftError> {
            let qi = pg_try(|| unsafe { c_d(25, 24, |x| x.p[0] = qp) })?;
            if qi.p[5].is_null()
                || (qi.i[1] != i64::from(CMD_UPDATE) && qi.i[1] != i64::from(CMD_DELETE))
            {
                return Ok(());
            }
            append_score_target_entries(qp, qi.p[5], qi.p[4], true)
        };
        add_ret(parse)?;
        let ncte = list_len(q.p[2])?;
        for i in 0..ncte {
            let cte = list_nth(q.p[2], i)?;
            let cq = pg_try(|| unsafe {
                c_d(25, 25, |x| {
                    x.p[0] = cte;
                    x.i[1] = 5;
                })
                .p[1]
            })?;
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
    crate::bm25::pg_a::pg_call(ptr::null_mut(), || {
        let done = pg_try(|| unsafe {
            let prev_level = sift_agg_refuse_enter_level(qlevel);
            let abranch = sift_agg_adaptive_branch(r);
            if abranch == SIFT_ADAPTIVE_SMALL {
                sift_agg_refuse_leave_level(prev_level);
                return true;
            }
            if abranch == SIFT_ADAPTIVE_LARGE {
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
            if sift_query_touches_sift(r) {
                run_upper_arms_rs(r, st, in_rel, out_rel, ex);
            } else {
                if st == UPPERREL_GROUP_AGG && is_base_rel {
                    sift_agg_refuse(
                        c"single".as_ptr(),
                        AGG_REFUSE_NO_SOURCE as c_int,
                        ptr::null(),
                        0.0,
                        -1.0,
                    );
                }
                if st == UPPERREL_GROUP_AGG {
                    sift_agg_live_outer_paths(r, st, in_rel, out_rel, ex);
                }
            }
            sift_agg_refuse_leave_level(prev_level);
            false
        })?;
        if !done {
            let mut c96 = Bm25PgCall::zeroed();
            c96.p[0] = r;
            c96.p[1] = in_rel;
            c96.p[2] = out_rel;
            c96.i[1] = i64::from(st);
            crate::bm25::pg_b::plan::dispatch_entry(96, &mut c96)?;
        }
        Ok(())
    });
}
