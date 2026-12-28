use crate::common::{sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset};
use crate::consts::SIFT_SERVE_DELTA_CUBE;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_pg_agg_plan::plan::scope::plan_path::CSiftScopeInputLayout;
use sift_pg_f2_scope::scope::common::Datum;
use sift_pg_f2_scope::scope::exec::run::abi::{CScopeStateTail, SCOPE_COL_KEY, SCOPE_COL_MONTH};
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::{
    pg_bms_is_member, pg_list_len, pg_list_nth, pg_mcxt_alloc, pg_mcxt_current, pg_mcxt_switch,
};
#[repr(C)]
struct CScopeShow {
    rel: *mut sift_abi::HostRel,
    spec: *const c_void,
    key: *const u8,
    nkeys: i64,
    fallback: *const c_char,
}
unsafe fn scope_init_bounds(
    ps: *mut sift_abi::handles::PlanState,
    exprs: *const c_void,
    n: c_int,
    at: &mut c_int,
    out: *mut *mut *mut c_void,
    types: *mut *mut u32,
) {
    unsafe {
        if n <= 0 {
            return;
        }
        let o_arr = {
            pg_mcxt_alloc(
                ptr::null_mut(),
                (n as usize) * size_of::<*mut c_void>(),
                0,
                false,
                ptr::null_mut(),
            )
        }
        .cast::<*mut c_void>();
        let t_arr = {
            pg_mcxt_alloc(
                ptr::null_mut(),
                (n as usize) * size_of::<u32>(),
                0,
                false,
                ptr::null_mut(),
            )
        }
        .cast::<u32>();
        {
            *out = o_arr;
            *types = t_arr;
        }
        for i in 0..n as usize {
            let e = { pg_list_nth(exprs.cast(), *at) };
            *at += 1;
            let ie = { leaf::custom_scan::ExecInitExpr::new(e.cast(), ps.cast()).query() };
            let et = { leaf::primitives::ExprType::new(3, e.cast()).query() };
            {
                *o_arr.add(i) = ie.arg0.cast();
                *t_arr.add(i) = et.oid0;
            }
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_begin(
    node: *mut sift_abi::PgCustomScanState,
    estate: *mut sift_abi::PgExecutorState,
    eflags: c_int,
) {
    unsafe {
        let m = { leaf::custom_scan::Spec::new(node.cast()).query() };
        let st = { &mut *m.arg0.cast::<CScopeStateTail>() };
        let (exprs, tlist, ps, cpriv) = (m.arg2, m.arg3, m.arg6, m.arg7);
        let cplans = core::ptr::with_exposed_provenance_mut(m.value1 as usize);
        let cs = { *ps.cast::<*mut c_void>().add(1) };
        let kp = { leaf::custom_scan::AggScopePartsKept::new(eflags, cs, ps.cast()).query() };
        let kept = kp.arg0;
        let packed_list = { pg_list_nth(cpriv.cast(), 0) };
        let np = { pg_list_len(packed_list.cast()) };
        for idx in 0..np {
            if pg_bms_is_member(idx, kept.cast()) {
                let up = {
                    leaf::custom_scan::AggScopeSpecUnpack::new(
                        pg_list_nth(packed_list.cast(), idx).cast(),
                    )
                    .query()
                };
                let ap =
                    { leaf::primitives::Lappend::new(st.scopes.cast(), up.arg0.cast()).query() };
                st.scopes = ap.arg0.cast();
            }
        }
        st.spec = if !st.scopes.is_null() {
            { pg_list_nth(st.scopes.cast(), 0) }.cast()
        } else {
            let up = {
                leaf::custom_scan::AggScopeSpecUnpack::new(
                    pg_list_nth(packed_list.cast(), 0).cast(),
                )
                .query()
            };
            up.arg0.cast()
        };
        let sp = { &*st.spec };
        let tl_len = { pg_list_len(tlist.cast()) };
        for i in 0..sp.ncols as usize {
            if { *sp.col.add(i) } == SCOPE_COL_KEY {
                st.emit_key = true;
            }
            if { *sp.col.add(i) } == SCOPE_COL_MONTH && (i as c_int) < tl_len {
                let te = { pg_list_nth(tlist.cast(), i as c_int) };
                let expr = { *te.cast::<*mut c_void>().add(1) };
                let gr = { leaf::custom_scan::AggScopeExprGrain::new(3, expr.cast()).query() };
                st.time_grain = gr.oid0;
            }
        }
        if !st.scopes.is_null() {
            let mut relation = ptr::null_mut();
            {
                if sp.is_table {
                    leaf::primitives::table_open(&mut relation, sp.relid, 1, ptr::null_mut())
                } else {
                    leaf::primitives::index_open(&mut relation, sp.relid, 1, ptr::null_mut())
                }
            };
            st.rel = relation.cast();
        }
        let mut ei = leaf::preaggregate::EsQueryCxt::new(estate.cast());
        {
            ei.call(ptr::null_mut())
        };
        let mc = {
            leaf::primitives::MemAllocsetCreate::new(
                ei.arg0.cast(),
                (c"sift agg scope rows".as_ptr().cast_mut()).cast(),
            )
            .query()
        };
        st.query_cx = ei.arg0.cast();
        st.rcx = mc.arg0.cast();
        st.nkeys = -1;
        st.dset1_meas = -1;
        if !st.rel.is_null() {
            let kt = { leaf::custom_scan::KeymapType::new(sp.key_type).query() };
            if kt.flag0 {
                let km = {
                    leaf::custom_scan::F2ScopePlanKeymap::new(sp.summary_oid, sp.ord, st.rel.cast())
                        .query()
                };
                st.km = km.arg0.cast();
            }
        }
        let mut cps: *mut c_void = ptr::null_mut();
        let ncp = { pg_list_len(cplans) };
        for idx in 0..ncp {
            let ci = {
                leaf::custom_scan::PgTry::new(
                    eflags,
                    idx == 0 && sp.fallback_final,
                    pg_list_nth(cplans, idx),
                    estate.cast(),
                )
                .query()
            };
            let ap = { leaf::primitives::Lappend::new(cps.cast(), ci.arg0).query() };
            cps = ap.arg0.cast();
        }
        let _scps = { leaf::custom_scan::CustomPs::new(node.cast(), cps.cast()).query() };
        let mut layout = CSiftScopeInputLayout::default();
        let _ly = {
            leaf::custom_scan::AggScopeInputLayout::new(
                ncp,
                pg_list_len(exprs.cast()),
                st.spec.cast(),
                (&raw mut layout).cast(),
            )
            .query()
        };
        if layout.expr_key >= 0 {
            let ke = { pg_list_nth(exprs.cast(), layout.expr_key) };
            let ie = { leaf::custom_scan::ExecInitExpr::new(ke.cast(), ps.cast()).query() };
            st.key = ie.arg0.cast();
            let et = { leaf::primitives::ExprType::new(3, ke.cast()).query() };
            st.key_type = if sp.key_array {
                let el = { leaf::primitives::GetElementType::new(1, et.oid0).query() };
                el.oid0
            } else {
                et.oid0
            };
        }
        let mut ea = layout.expr_lo[0];
        {
            scope_init_bounds(
                ps.cast(),
                exprs.cast(),
                layout.expr_lo[1],
                &mut ea,
                &raw mut st.lo,
                &raw mut st.lo_type,
            );
            scope_init_bounds(
                ps.cast(),
                exprs.cast(),
                layout.expr_hi[1],
                &mut ea,
                &raw mut st.hi,
                &raw mut st.hi_type,
            );
        }
        if layout.expr_limit >= 0 {
            st.limit = {
                sift_pg_f2_storage::storage::leaf::pg_init_expr_at(
                    exprs.cast(),
                    layout.expr_limit,
                    ps.cast(),
                )
            };
        }
        if layout.expr_offset >= 0 {
            st.offset = {
                sift_pg_f2_storage::storage::leaf::pg_init_expr_at(
                    exprs.cast(),
                    layout.expr_offset,
                    ps.cast(),
                )
            };
        }
        if layout.expr_member_cover >= 0 {
            let e = { pg_list_nth(exprs.cast(), layout.expr_member_cover) };
            st.member_cover = {
                leaf::custom_scan::ExecInitExpr::new(e.cast(), ps.cast())
                    .query()
                    .arg0
                    .cast()
            };
            let et = { leaf::primitives::ExprType::new(3, e.cast()).query() };
            st.member_cover_type = et.oid0;
        }
        if sp.topk {
            let su = {
                leaf::custom_scan::AggSpecUnpack::new(
                    pg_list_nth(cpriv.cast(), 1).cast(),
                    estate.cast(),
                )
                .query()
            };
            st.scan_spec = su.arg0.cast();
        }
    }
}
unsafe extern "C" fn scope_next_cb(ss: *mut c_void) -> *mut c_void {
    unsafe {
        let m = { leaf::custom_scan::Spec::new(ss).query() };
        let st = { &mut *m.arg0.cast::<CScopeStateTail>() };
        let slot = m.arg8;
        let _cl = { leaf::custom_scan::ExecClearTuple::new(slot).query() };
        if !st.ts.is_null() {
            let gt = {
                leaf::custom_scan::TuplestoreGettupleslot::new(st.ts.cast(), st.ts_slot.cast())
                    .query()
            };
            if !gt.flag0 {
                return ptr::null_mut();
            }
            let cp =
                { leaf::custom_scan::ExecCopySlot::new(slot.cast(), st.ts_slot.cast()).query() };
            return cp.arg0.cast();
        }
        if st.at >= st.nrows {
            return ptr::null_mut();
        }
        let sl = { leaf::custom_scan::TtsValues::new(21, slot.cast()).query() };
        let ncols = { (*st.spec).ncols } as usize;
        {
            ptr::copy_nonoverlapping(*st.vals.add(st.at as usize), sl.arg0.cast::<Datum>(), ncols);
            ptr::copy_nonoverlapping(*st.nulls.add(st.at as usize), sl.arg1.cast::<bool>(), ncols);
        }
        st.at += 1;
        let sv = { leaf::custom_scan::ExecStoreVirtualTuple::new(slot).query() };
        sv.arg0.cast()
    }
}
unsafe fn join_next(plans: *mut c_void, slot: *mut sift_abi::HostSlot) -> *mut c_void {
    unsafe {
        sift_pg_base::pg::frame::pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, err| {
            let mut next =
                leaf::custom_scan::ExecProcNode::new(pg_list_nth(plans.cast(), 0).cast());
            let status = next.call(err);
            if status != sift_abi::SiftStatus::Ok || next.flag0 {
                return status;
            }
            let mut copy = leaf::custom_scan::ExecCopySlot::new(slot.cast(), next.arg0.cast());
            *out = slot.cast();
            copy.call(err)
        })
    }
}
unsafe extern "C" fn join_next_cb(ss: *mut c_void) -> *mut c_void {
    let m = unsafe { leaf::custom_scan::Spec::new(ss).query() };
    unsafe { join_next(m.arg1.cast(), m.arg8.cast()) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_exec(
    node: *mut sift_abi::PgCustomScanState,
) -> *mut sift_abi::HostSlot {
    unsafe {
        let m = { leaf::custom_scan::Spec::new(node.cast()).query() };
        let st = { &mut *m.arg0.cast::<CScopeStateTail>() };
        let old = { pg_mcxt_current() };
        if !st.started {
            let estate = if m.flag0 {
                core::ptr::with_exposed_provenance_mut(m.value0 as usize)
            } else {
                ptr::null_mut()
            };
            let mut start = leaf::custom_scan::ScopeXsCount::new(node.cast(), estate);
            {
                sift_pg_base::pg::frame::pg_rs_call(st.rel, |err| start.call(err))
            };
        }
        let slot = if !st.from_summary && { (*st.spec).fallback_final } {
            join_next(m.arg1.cast(), m.arg9.cast())
        } else {
            let mut es = leaf::custom_scan::ExecScan::new(node.cast());
            es.arg1 = if st.from_summary {
                (scope_next_cb as *const () as usize as *mut u8).cast()
            } else {
                (join_next_cb as *const () as usize as *mut u8).cast()
            };
            {
                sift_pg_base::pg::frame::pg_rs_call(ptr::null_mut(), |err| es.call(err))
            };
            es.arg0
        };
        {
            pg_mcxt_switch(old)
        };
        slot.cast()
    }
}
fn scope_reset(st: &mut CScopeStateTail) {
    unsafe {
        if !st.ts_slot.is_null() {
            let _a =
                { leaf::custom_scan::ExecDropSingleTupleTableSlot::new(st.ts_slot.cast()).query() };
        }
        if !st.ts.is_null() {
            let _a = { leaf::custom_scan::TuplestoreEnd::new(st.ts.cast()).query() };
        }
        if st.mt_init {
            let _a = { leaf::primitives::MemEnd::new((&raw mut st.mt).cast()).query() };
        }
        {
            sift_host_pg_mcxt_reset(st.rcx, ptr::null_mut())
        };
        if !st.km.is_null() {
            let _a = { leaf::custom_scan::KeymapForget::new(st.km.cast()).query() };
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
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_end(node: *mut sift_abi::PgCustomScanState) {
    unsafe {
        let m = { leaf::custom_scan::Spec::new(node.cast()).query() };
        let st = { &mut *m.arg0.cast::<CScopeStateTail>() };
        {
            scope_reset(st)
        };
        let nch = { pg_list_len(m.arg1.cast()) };
        for i in 0..nch {
            let _e = {
                leaf::custom_scan::ExecEndNode::new(pg_list_nth(m.arg1.cast(), i).cast()).query()
            };
        }
        {
            sift_host_pg_mcxt_delete(st.rcx, ptr::null_mut())
        };
        if !st.rel.is_null() {
            let _cl = { leaf::primitives::RelationClose::new(st.rel.cast()).query() };
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_rescan(node: *mut sift_abi::PgCustomScanState) {
    unsafe {
        let m = { leaf::custom_scan::Spec::new(node.cast()).query() };
        let st = { &mut *m.arg0.cast::<CScopeStateTail>() };
        {
            scope_reset(st)
        };
        let _rs = { leaf::custom_scan::CscanRescan::new(node.cast()).query() };
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_explain(
    node: *mut sift_abi::PgCustomScanState,
    ancestors: *mut sift_abi::PgList,
    es: *mut sift_abi::PgExplainState,
) {
    unsafe {
        let m = { leaf::custom_scan::Spec::new(node.cast()).query() };
        let st = { &*m.arg0.cast::<CScopeStateTail>() };
        let sp = { &*st.spec };
        let mut layout = CSiftScopeInputLayout::default();
        let _ly = {
            leaf::custom_scan::AggScopeInputLayout::new(
                -1,
                m.index1,
                st.spec.cast(),
                (&raw mut layout).cast(),
            )
            .query()
        };
        let show = CScopeShow {
            rel: st.rel,
            spec: st.spec.cast(),
            key: if layout.expr_key >= 0 {
                pg_list_nth(m.arg2.cast(), layout.expr_key).cast()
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
        {
            rn.call(ptr::null_mut())
        };
        let label = if sp.is_table && sp.summary_oid == 0 {
            c"Table".as_ptr().cast_mut().cast()
        } else {
            c"Index".as_ptr().cast_mut().cast()
        };
        let value = rn.arg0;
        {
            leaf::custom_scan::explain_property_text(
                es.cast(),
                label,
                value.cast(),
                ptr::null_mut(),
            )
        };
        let nsc = { pg_list_len(st.scopes.cast()) };
        if nsc != 1 {
            let _ei = {
                leaf::custom_scan::ExplainPropertyInteger::new(
                    i64::from(nsc),
                    es.cast(),
                    (c"Partitions Considered".as_ptr().cast_mut()).cast(),
                )
                .query()
            };
        }
        if !st.rel.is_null() {
            let _sh = {
                leaf::custom_scan::AggScopeShow::new(
                    ((&raw const show).cast_mut()).cast(),
                    m.arg6.cast(),
                    ancestors.cast(),
                    es.cast(),
                )
                .query()
            };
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
        let label = c"Scope Source".as_ptr().cast_mut().cast();
        let value = src_s.as_ptr().cast_mut().cast();
        {
            leaf::custom_scan::explain_property_text(es.cast(), label, value, ptr::null_mut())
        };
        if st.started && st.from_summary && !sp.topk {
            let label = c"Summary Coverage".as_ptr().cast_mut().cast();
            let value = if st.mode == SIFT_SERVE_DELTA_CUBE {
                c"Corrected with changes".as_ptr().cast_mut().cast()
            } else {
                c"Current".as_ptr().cast_mut().cast()
            };
            {
                leaf::custom_scan::explain_property_text(es.cast(), label, value, ptr::null_mut())
            };
            let _eu = {
                leaf::custom_scan::ExplainPropertyUinteger::new(
                    st.keys_read,
                    es.cast(),
                    (c"Stored Summaries Read".as_ptr().cast_mut()).cast(),
                )
                .query()
            };
        }
        if st.started && st.from_summary && sp.fetch_index != 0 {
            let _eu = {
                leaf::custom_scan::ExplainPropertyUinteger::new(
                    st.heap_fetches,
                    es.cast(),
                    (c"Heap Fetches".as_ptr().cast_mut()).cast(),
                )
                .query()
            };
        }
        let an = { leaf::custom_scan::Analyze::new(es.cast()).query() };
        if an.flag0 && st.started {
            let _xe = {
                leaf::custom_scan::ScopeXsExplain::new(
                    core::ptr::with_exposed_provenance_mut(m.value0 as usize),
                    es.cast(),
                )
                .query()
            };
        }
    }
}
