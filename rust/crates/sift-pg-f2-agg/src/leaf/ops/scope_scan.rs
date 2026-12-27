use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_pg_f2_storage::storage::leaf;

use crate::common::{sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset};
use sift_pg_agg_plan::plan::scope::plan_path::CSiftScopeInputLayout;
use sift_pg_f2_scope::scope::common::Datum;
use sift_pg_f2_scope::scope::exec::run::abi::{CScopeStateTail, SCOPE_COL_KEY, SCOPE_COL_MONTH};
use sift_pg_f2_storage::storage::leaf::A_REL_OPEN_CLOSE;
use sift_pg_f2_storage::storage::leaf::F2AggLeafArgs;
use sift_pg_f2_storage::storage::leaf::call_a;
use sift_pg_f2_storage::storage::leaf::call_c;
use sift_pg_f2_storage::storage::leaf::pg_bms_is_member;
use sift_pg_f2_storage::storage::leaf::pg_list_len;
use sift_pg_f2_storage::storage::leaf::pg_list_nth;
use sift_pg_f2_storage::storage::leaf::pg_mcxt_alloc;
use sift_pg_f2_storage::storage::leaf::pg_mcxt_current;
use sift_pg_f2_storage::storage::leaf::pg_mcxt_switch;

use crate::consts::SIFT_SERVE_DELTA_CUBE;

#[repr(C)]
struct CScopeShow {
    rel: *mut sift_abi::HostRel,
    spec: *const c_void,
    key: *const c_void,
    nkeys: i64,
    fallback: *const c_char,
}

// ---- Migrated CustomScanMethods for `Sift Scope Summary` (`f2_agg_pg_scope.c`) ----

unsafe fn scope_init_bounds(
    ps: *mut c_void,
    exprs: *const c_void,
    n: c_int,
    at: &mut c_int,
    out: *mut *mut *mut c_void,
    types: *mut *mut u32,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if n <= 0 {
            return;
        }
        let o_arr = pg_mcxt_alloc(
            ptr::null_mut(),
            (n as usize) * size_of::<*mut c_void>(),
            0,
            false,
            ptr::null_mut(),
        )
        .cast::<*mut c_void>();
        let t_arr = pg_mcxt_alloc(
            ptr::null_mut(),
            (n as usize) * size_of::<u32>(),
            0,
            false,
            ptr::null_mut(),
        )
        .cast::<u32>();

        *out = o_arr;
        *types = t_arr;

        for i in 0..n as usize {
            let e = pg_list_nth(exprs.cast(), *at);
            *at += 1;
            let ie = leaf::custom_scan::ExecInitExpr::new(e, ps).query();
            let et = leaf::primitives::ExprType::new(3, e).query();

            *o_arr.add(i) = ie.arg0;
            *t_arr.add(i) = et.oid0;
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_begin(
    node: *mut c_void,
    estate: *mut sift_abi::PgExecutorState,
    eflags: c_int,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let m = leaf::custom_scan::Spec::new(node).query();
        let st = &mut *m.arg0.cast::<CScopeStateTail>();
        let (exprs, tlist, ps, cpriv) = (m.arg2, m.arg3, m.arg6, m.arg7);
        let cplans = m.value1 as usize as *mut c_void;
        // `cs = ps->plan` -> pass `node` or get `cs`: `sift_agg_scope_parts_kept` takes CustomScan*.
        // `PlanState.plan` is at offset 8 (NodeTag:4, pad:4, plan:8).
        let cs = *ps.cast::<*mut c_void>().add(1);
        let kp = leaf::custom_scan::AggScopePartsKept::new(eflags, cs, ps).query();
        let kept = kp.arg0;
        let packed_list = pg_list_nth(cpriv.cast(), 0);
        let np = pg_list_len(packed_list.cast());
        for idx in 0..np {
            if pg_bms_is_member(idx, kept.cast()) {
                let up = leaf::custom_scan::AggScopeSpecUnpack::new(pg_list_nth(
                    packed_list.cast(),
                    idx,
                ))
                .query();
                let ap = leaf::primitives::Lappend::new(st.scopes, up.arg0).query();
                st.scopes = ap.arg0;
            }
        }
        st.spec = if !st.scopes.is_null() {
            pg_list_nth(st.scopes.cast(), 0).cast()
        } else {
            let up = leaf::custom_scan::AggScopeSpecUnpack::new(pg_list_nth(packed_list.cast(), 0))
                .query();
            up.arg0.cast()
        };
        let sp = &*st.spec;
        let tl_len = pg_list_len(tlist.cast());
        for i in 0..sp.ncols as usize {
            if *sp.col.add(i) == SCOPE_COL_KEY {
                st.emit_key = true;
            }
            if *sp.col.add(i) == SCOPE_COL_MONTH && (i as c_int) < tl_len {
                let te = pg_list_nth(tlist.cast(), i as c_int);
                // `TargetEntry.expr` is at offset 8 (Expr/NodeTag:4, pad:4, expr:8).
                let expr = *te.cast::<*mut c_void>().add(1);
                let gr = leaf::custom_scan::AggScopeExprGrain::new(3, expr).query();
                st.time_grain = gr.oid0;
            }
        }
        if !st.scopes.is_null() {
            let mut ro =
                F2AggLeafArgs::default().ws_arr([if sp.is_table { 0 } else { 1 }, sp.relid]);
            ro.s[0] = 1; // AccessShareLock
            call_a(A_REL_OPEN_CLOSE, &mut ro, ptr::null_mut());
            st.rel = ro.p[0].cast();
        }
        // `estate->es_query_cxt` via op 108 w=2 s=22
        let mut ei = leaf::preaggregate::EsQueryCxt::new(estate.cast());
        ei.call(ptr::null_mut());
        let mc = leaf::primitives::MemAllocsetCreate::new(
            ei.arg0,
            (c"sift agg scope rows".as_ptr().cast_mut()).cast(),
        )
        .query();
        st.query_cx = ei.arg0;
        st.rcx = mc.arg0.cast();
        st.nkeys = -1;
        st.dset1_meas = -1;
        if !st.rel.is_null() {
            let kt = leaf::custom_scan::KeymapType::new(sp.key_type).query();
            if kt.flag0 {
                let km = leaf::custom_scan::F2ScopePlanKeymap::new(
                    sp.summary_oid,
                    sp.ord,
                    st.rel.cast(),
                )
                .query();
                st.km = km.arg0;
            }
        }
        let mut cps: *mut c_void = ptr::null_mut();
        let ncp = pg_list_len(cplans.cast());
        for idx in 0..ncp {
            let ci = leaf::custom_scan::PgTry::new(
                eflags,
                idx == 0 && sp.fallback_final,
                pg_list_nth(cplans.cast(), idx),
                estate.cast(),
            )
            .query();
            let ap = leaf::primitives::Lappend::new(cps, ci.arg0).query();
            cps = ap.arg0;
        }
        let _scps = leaf::custom_scan::CustomPs::new(node, cps).query();

        let mut layout = CSiftScopeInputLayout::default();
        let _ly = leaf::custom_scan::AggScopeInputLayout::new(
            ncp,
            pg_list_len(exprs.cast()),
            st.spec.cast(),
            (&raw mut layout).cast(),
        )
        .query();

        if layout.expr_key >= 0 {
            let ke = pg_list_nth(exprs.cast(), layout.expr_key);
            let ie = leaf::custom_scan::ExecInitExpr::new(ke, ps).query();
            st.key = ie.arg0;
            let et = leaf::primitives::ExprType::new(3, ke).query();
            st.key_type = if sp.key_array {
                let el = leaf::primitives::GetElementType::new(1, et.oid0).query();
                el.oid0
            } else {
                et.oid0
            };
        }
        let mut ea = layout.expr_lo[0];

        scope_init_bounds(
            ps,
            exprs,
            layout.expr_lo[1],
            &mut ea,
            &raw mut st.lo,
            &raw mut st.lo_type,
        );
        scope_init_bounds(
            ps,
            exprs,
            layout.expr_hi[1],
            &mut ea,
            &raw mut st.hi,
            &raw mut st.hi_type,
        );

        if layout.expr_limit >= 0 {
            st.limit = sift_pg_f2_storage::storage::leaf::pg_init_expr_at(
                exprs.cast(),
                layout.expr_limit,
                ps,
            );
        }
        if layout.expr_offset >= 0 {
            st.offset = sift_pg_f2_storage::storage::leaf::pg_init_expr_at(
                exprs.cast(),
                layout.expr_offset,
                ps,
            );
        }
        if layout.expr_member_cover >= 0 {
            let e = pg_list_nth(exprs.cast(), layout.expr_member_cover);
            st.member_cover = sift_pg_f2_storage::storage::leaf::qc(201, 2, 4, &[e, ps]).p[0];
            let et = leaf::primitives::ExprType::new(3, e).query();
            st.member_cover_type = et.oid0;
        }
        if sp.topk {
            let su =
                leaf::custom_scan::AggSpecUnpack::new(pg_list_nth(cpriv.cast(), 1), estate.cast())
                    .query();
            st.scan_spec = su.arg0.cast();
        }
    }
}

unsafe extern "C" fn scope_next_cb(ss: *mut c_void) -> *mut c_void {
    let m = unsafe { leaf::custom_scan::Spec::new(ss).query() };
    let st = unsafe { &mut *m.arg0.cast::<CScopeStateTail>() };
    let slot = m.arg8;
    let _cl = unsafe { leaf::custom_scan::ExecClearTuple::new(slot).query() };
    if !st.ts.is_null() {
        let gt =
            unsafe { leaf::custom_scan::TuplestoreGettupleslot::new(st.ts, st.ts_slot).query() };
        if !gt.flag0 {
            return ptr::null_mut();
        }
        let cp = unsafe { leaf::custom_scan::ExecCopySlot::new(slot, st.ts_slot).query() };
        return cp.arg0;
    }
    if st.at >= st.nrows {
        return ptr::null_mut();
    }
    let sl = unsafe { leaf::custom_scan::TtsValues::new(21, slot).query() };
    let ncols = unsafe { (*st.spec).ncols } as usize;
    unsafe {
        ptr::copy_nonoverlapping(*st.vals.add(st.at as usize), sl.arg0.cast::<Datum>(), ncols);
        ptr::copy_nonoverlapping(*st.nulls.add(st.at as usize), sl.arg1.cast::<bool>(), ncols);
    }
    st.at += 1;
    let sv = unsafe { leaf::custom_scan::ExecStoreVirtualTuple::new(slot).query() };
    sv.arg0
}

unsafe fn join_next(plans: *mut c_void, slot: *mut c_void) -> *mut c_void {
    unsafe {
        sift_pg_base::pg::frame::pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, err| {
            let mut next = leaf::custom_scan::ExecProcNode::new(pg_list_nth(plans.cast(), 0));
            let status = next.call(err);
            if status != sift_abi::SiftStatus::Ok || next.flag0 {
                return status;
            }
            let mut copy = leaf::custom_scan::ExecCopySlot::new(slot, next.arg0);
            *out = slot;
            copy.call(err)
        })
    }
}

unsafe extern "C" fn join_next_cb(ss: *mut c_void) -> *mut c_void {
    let m = unsafe { leaf::custom_scan::Spec::new(ss).query() };
    unsafe { join_next(m.arg1, m.arg8) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_exec(node: *mut c_void) -> *mut c_void {
    let m = unsafe { leaf::custom_scan::Spec::new(node).query() };
    let st = unsafe { &mut *m.arg0.cast::<CScopeStateTail>() };
    let old = unsafe { pg_mcxt_current() };
    if !st.started {
        let estate = if m.flag0 {
            m.value0 as usize as *mut c_void
        } else {
            ptr::null_mut()
        };
        let mut start = leaf::custom_scan::ScopeXsCount::new(node, estate);
        unsafe { sift_pg_base::pg::frame::pg_rs_call(st.rel, |err| start.call(err)) };
    }
    let slot = if !st.from_summary && unsafe { (*st.spec).fallback_final } {
        unsafe { join_next(m.arg1, m.arg9) }
    } else {
        let mut es = leaf::custom_scan::ExecScan::new(node);
        es.arg1 = if st.from_summary {
            scope_next_cb as *const () as usize as *mut c_void
        } else {
            join_next_cb as *const () as usize as *mut c_void
        };
        unsafe { sift_pg_base::pg::frame::pg_rs_call(ptr::null_mut(), |err| es.call(err)) };
        es.arg0
    };
    unsafe { pg_mcxt_switch(old) };
    slot
}

fn scope_reset(st: &mut CScopeStateTail) {
    if !st.ts_slot.is_null() {
        let _a =
            unsafe { leaf::custom_scan::ExecDropSingleTupleTableSlot::new(st.ts_slot).query() };
    }
    if !st.ts.is_null() {
        let _a = unsafe { leaf::custom_scan::TuplestoreEnd::new(st.ts).query() };
    }
    if st.mt_init {
        let _a = unsafe { leaf::primitives::MemEnd::new((&raw mut st.mt).cast()).query() };
    }
    unsafe { sift_host_pg_mcxt_reset(st.rcx, ptr::null_mut()) };
    if !st.km.is_null() {
        let _a = unsafe { leaf::custom_scan::KeymapForget::new(st.km).query() };
    }
    st.ts = ptr::null_mut();
    st.ts_slot = ptr::null_mut();
    st.row_cx = ptr::null_mut();
    st.vals = ptr::null_mut();
    st.kr_vals = ptr::null_mut();
    st.nulls = ptr::null_mut();
    st.kr_nulls = ptr::null_mut();
    st.cur_kr_vals = ptr::null_mut();
    st.cur_kr_nulls = ptr::null_mut();
    st.kr_mt = ptr::null_mut();
    st.pcubes = ptr::null_mut();
    st.pkey = ptr::null_mut();
    st.pmonth = ptr::null_mut();
    st.w_cur = ptr::null();
    st.fallback = ptr::null();
    st.member_key_datum = 0;
    st.mt_init = false;
    st.buf_cubes = false;
    st.started = false;
    st.from_summary = false;
    st.inexact = false;
    st.npending = 0;
    st.cap_pending = 0;
    st.nrows = 0;
    st.cap_rows = 0;
    st.at = 0;
    st.mode = 0;
    st.keys_read = 0;
    st.merged_keys = 0;
    st.heap_fetches = 0;
    st.nkeys = -1;
    st.dset1_meas = -1;
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_end(node: *mut c_void) {
    let m = unsafe { leaf::custom_scan::Spec::new(node).query() };
    let st = unsafe { &mut *m.arg0.cast::<CScopeStateTail>() };
    scope_reset(st);
    let nch = unsafe { pg_list_len(m.arg1.cast()) };
    for i in 0..nch {
        let _e =
            unsafe { leaf::custom_scan::ExecEndNode::new(pg_list_nth(m.arg1.cast(), i)).query() };
    }
    unsafe { sift_host_pg_mcxt_delete(st.rcx, ptr::null_mut()) };
    if !st.rel.is_null() {
        let _cl = unsafe { leaf::primitives::RelationClose::new(st.rel.cast()).query() };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_rescan(node: *mut c_void) {
    let m = unsafe { leaf::custom_scan::Spec::new(node).query() };
    let st = unsafe { &mut *m.arg0.cast::<CScopeStateTail>() };
    scope_reset(st);
    let _rs = unsafe { leaf::custom_scan::CscanRescan::new(node).query() };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_explain(
    node: *mut c_void,
    ancestors: *mut c_void,
    es: *mut sift_abi::PgExplainState,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let m = leaf::custom_scan::Spec::new(node).query();
        let st = &*m.arg0.cast::<CScopeStateTail>();
        let sp = &*st.spec;
        let mut layout = CSiftScopeInputLayout::default();
        let _ly = leaf::custom_scan::AggScopeInputLayout::new(
            -1,
            m.index1,
            st.spec.cast(),
            (&raw mut layout).cast(),
        )
        .query();
        let show = CScopeShow {
            rel: st.rel,
            spec: st.spec.cast(),
            key: if layout.expr_key >= 0 {
                pg_list_nth(m.arg2.cast(), layout.expr_key)
            } else {
                ptr::null()
            },
            nkeys: if st.started { st.nkeys } else { -1 },
            fallback: st.fallback,
        };
        let mut rn = leaf::primitives::GetRelName::default();
        rn.oid1 = if sp.summary_oid != 0 {
            sp.summary_oid
        } else {
            sp.relid
        };
        rn.call(ptr::null_mut());
        let mut et = F2AggLeafArgs::ws(10, 0).ptrs((es,));
        et.p[1] = if sp.is_table && sp.summary_oid == 0 {
            c"Table".as_ptr().cast_mut().cast()
        } else {
            c"Index".as_ptr().cast_mut().cast()
        };
        et.p[2] = rn.arg0;
        call_c(200, &mut et, ptr::null_mut());
        let nsc = pg_list_len(st.scopes.cast());
        if nsc != 1 {
            let _ei = leaf::custom_scan::ExplainPropertyInteger::new(
                i64::from(nsc),
                es.cast(),
                (c"Partitions Considered".as_ptr().cast_mut()).cast(),
            )
            .query();
        }
        if !st.rel.is_null() {
            let _sh = leaf::custom_scan::AggScopeShow::new(
                ((&raw const show).cast_mut()).cast(),
                m.arg6,
                ancestors,
                es.cast(),
            )
            .query();
        }
        let src_s = if !st.started {
            c"Summary or join"
        } else if st.from_summary {
            if sp.topk {
                c"Stored Top-N"
            } else {
                c"Stored summary"
            }
        } else {
            c"Join"
        };
        et.p[1] = c"Scope Source".as_ptr().cast_mut().cast();
        et.p[2] = src_s.as_ptr().cast_mut().cast();
        call_c(200, &mut et, ptr::null_mut());
        if st.started && st.from_summary && !sp.topk {
            et.p[1] = c"Summary Coverage".as_ptr().cast_mut().cast();
            et.p[2] = if st.mode == SIFT_SERVE_DELTA_CUBE {
                c"Corrected with changes".as_ptr().cast_mut().cast()
            } else {
                c"Current".as_ptr().cast_mut().cast()
            };
            call_c(200, &mut et, ptr::null_mut());
            let _eu = leaf::custom_scan::ExplainPropertyUinteger::new(
                st.keys_read,
                es.cast(),
                (c"Stored Summaries Read".as_ptr().cast_mut()).cast(),
            )
            .query();
        }
        if st.started && st.from_summary && sp.fetch_index != 0 {
            let _eu = leaf::custom_scan::ExplainPropertyUinteger::new(
                st.heap_fetches,
                es.cast(),
                (c"Heap Fetches".as_ptr().cast_mut()).cast(),
            )
            .query();
        }
        let an = leaf::custom_scan::Analyze::new(es.cast()).query();
        if an.flag0 && st.started {
            let _xe =
                leaf::custom_scan::ScopeXsExplain::new(m.value0 as usize as *mut c_void, es.cast())
                    .query();
        }
    }
}
