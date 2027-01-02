use crate::common::host_arg;
use crate::consts::SIFT_SERVE_DELTA_CUBE;
use core::ffi::{c_char, c_int, c_void};
use sift_abi::PgList;
use sift_pg_base::guard::copy_opt;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_pg_base::pg::borrow::PgRefOpt as _;

use core::ptr;
use sift_pg_agg_plan::plan::scope::plan_path::CSiftScopeInputLayout;
use sift_pg_base::pg::mcxt::{pg_mcxt_delete, pg_mcxt_reset};
use sift_pg_f2_scope::scope::common::Datum;
use sift_pg_f2_scope::scope::exec::run::abi::{CScopeStateTail, SCOPE_COL_KEY};
use sift_pg_f2_storage::storage::leaf::{custom_scan, preaggregate, primitives};
use sift_pg_f2_storage::storage::leaf::{pg_bms_is_member, pg_list_len, pg_list_nth};
#[repr(C)]
struct CScopeShow {
    rel: *mut sift_abi::HostRel,
    spec: *const c_void,
    key: *const u8,
    nkeys: i64,
    fallback: *const c_char,
}
fn scope_init_bounds(
    ps: &mut sift_pg_sys::pg::PlanState,
    exprs: Option<&PgList>,
    n: c_int,
    at: &mut c_int,
    out: &mut *mut *mut c_void,
    types: &mut *mut u32,
) {
    if n <= 0 {
        return;
    }
    let ps = ptr::from_mut(ps);
    let exprs = exprs.map_or(ptr::null(), ptr::from_ref);
    unsafe {
        let (o_arr, t_arr) = sift_pg_base::pg::entry::run(ptr::null_mut(), || {
            use sift_pg_base::pg::McxtOps;
            let cx = &*sift_pg_base::pg::mcxt_current();
            let o = cx.alloc_zeroed_slice::<*mut c_void>(n as usize)?;
            let t = cx.alloc_zeroed_slice::<u32>(n as usize)?;
            Ok((o.as_mut_ptr(), t.as_mut_ptr()))
        });
        *out = o_arr;
        *types = t_arr;

        let mut expr_iter = list_iter_ptr::<c_void>(exprs.cast()).skip((*at).max(0) as usize);
        for i in 0..n as usize {
            let e = expr_iter.next().unwrap_or(ptr::null_mut());
            *at += 1;
            let ie = custom_scan::ExecInitExpr::new(e.cast(), ps.cast()).query();
            let et = primitives::ExprType::new(3, e.cast()).query();

            sift_pg_base::guard::opt_slice_mut(o_arr, i + 1)[i] = ie.arg0.cast();
            sift_pg_base::guard::opt_slice_mut(t_arr, i + 1)[i] = et.oid0;
        }
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_scope_begin(
    node: Option<&mut sift_abi::PgCustomScanState>,
    estate: Option<&mut sift_abi::PgExecutorState>,
    eflags: c_int,
) {
    let (Some(node), Some(estate)) = (node.map(ptr::from_mut), estate.map(ptr::from_mut)) else { return };
    unsafe {
        let m = custom_scan::Spec::new(node.cast()).query();
        let st = &mut *m.arg0.cast::<CScopeStateTail>();
        let (exprs, ps, cpriv) = (m.arg2, m.arg6, m.arg7);
        let cplans: *const PgList = core::ptr::with_exposed_provenance(m.value1 as usize);
        let cs = sift_pg_base::guard::opt_slice(ps.cast::<*mut c_void>(), 2)[1];
        let kp = custom_scan::AggScopePartsKept::new(eflags, cs, ps.cast()).query();
        let kept = kp.arg0;
        let packed_list = pg_list_nth(cpriv.cast::<PgList>().as_ref(), 0).as_ptr();
        for (idx, packed) in list_iter_ptr::<c_void>(packed_list.cast()).enumerate() {
            if pg_bms_is_member(idx as c_int, kept.cast()) {
                let up = custom_scan::AggScopeSpecUnpack::new(packed.cast()).query();
                let ap = primitives::Lappend::new(st.scopes.cast(), up.arg0.cast()).query();
                st.scopes = ap.arg0.cast();
            }
        }
        st.spec = if !st.scopes.is_null() {
            pg_list_nth(st.scopes.cast::<PgList>().as_ref(), 0).as_ptr().cast()
        } else {
            let up = custom_scan::AggScopeSpecUnpack::new(
                pg_list_nth(packed_list.cast::<PgList>().as_ref(), 0).as_ptr().cast(),
            )
            .query();
            up.arg0.cast()
        };
        let sp = &*st.spec;
        for i in 0..sp.ncols as usize {
            if sift_pg_base::guard::opt_slice(sp.col, i + 1)[i] == SCOPE_COL_KEY {
                st.emit_key = true;
            }
        }
        if sp.by_month {
            st.time_grain = u32::from(sp.month_grain);
        }
        if !st.scopes.is_null() {
            let lock = sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw();
            st.rel = if sp.is_table {
                primitives::TableOpen::new(sp.relid, lock).query().arg0.cast()
            } else {
                primitives::IndexOpen::new(sp.relid, lock).query().arg0.cast()
            };
        }
        let mut ei = preaggregate::EsQueryCxt::new(estate.cast());

        ei.invoke(None);
        let mc = primitives::MemAllocsetCreate::new(ei.arg0.cast(), host_arg(c"sift agg scope rows".as_ptr())).query();
        st.query_cx = ei.arg0.cast();
        st.rcx = mc.arg0.cast();
        st.nkeys = -1;
        st.dset1_meas = -1;
        if !st.rel.is_null() {
            let kt = custom_scan::KeymapType::new(sp.key_type).query();
            if kt.flag0 {
                let km = custom_scan::F2ScopePlanKeymap::new(sp.summary_oid, sp.ord, st.rel.cast()).query();
                st.km = km.arg0.cast();
            }
        }
        let mut cps: *mut c_void = ptr::null_mut();
        let cplan_iter = list_iter_ptr::<c_void>(cplans.cast());
        let ncp = cplan_iter.len() as c_int;
        for (idx, cplan) in cplan_iter.enumerate() {
            let ci = custom_scan::PgTry::new(eflags, idx == 0 && sp.fallback_final, cplan, estate.cast()).query();
            let ap = primitives::Lappend::new(cps.cast(), ci.arg0).query();
            cps = ap.arg0.cast();
        }
        let _scps = custom_scan::CustomPs::new(node.cast(), cps.cast()).query();
        let mut layout = CSiftScopeInputLayout::default();
        let _ly = custom_scan::AggScopeInputLayout::new(
            ncp,
            pg_list_len(exprs.cast::<PgList>().as_ref()),
            st.spec.cast(),
            (&raw mut layout).cast(),
        )
        .query();
        if layout.expr_key >= 0 {
            let ke = pg_list_nth(exprs.cast::<PgList>().as_ref(), layout.expr_key).as_ptr();
            let ie = custom_scan::ExecInitExpr::new(ke.cast(), ps.cast()).query();
            st.key = ie.arg0.cast();
            let et = primitives::ExprType::new(3, ke.cast()).query();
            st.key_type = if sp.key_array {
                let el = primitives::GetElementType::new(1, et.oid0).query();
                el.oid0
            } else {
                et.oid0
            };
        }
        let [mut ea, lo_cnt] = layout.expr_lo;
        let [_, hi_cnt] = layout.expr_hi;

        scope_init_bounds(
            &mut *ps.cast(),
            exprs.cast::<PgList>().as_ref(),
            lo_cnt,
            &mut ea,
            &mut st.lo,
            &mut st.lo_type,
        );
        scope_init_bounds(
            &mut *ps.cast(),
            exprs.cast::<PgList>().as_ref(),
            hi_cnt,
            &mut ea,
            &mut st.hi,
            &mut st.hi_type,
        );

        let expressions = exprs.cast::<PgList>().as_ref();
        let init = |idx| {
            let expr = pg_list_nth(expressions, idx).as_ptr();
            custom_scan::ExecInitExpr::new(expr.cast(), ps.cast()).query().arg0.cast()
        };
        if layout.expr_limit >= 0 {
            st.limit = init(layout.expr_limit);
        }
        if layout.expr_offset >= 0 {
            st.offset = init(layout.expr_offset);
        }
        if layout.expr_member_cover >= 0 {
            let e = pg_list_nth(expressions, layout.expr_member_cover).as_ptr();
            st.member_cover = custom_scan::ExecInitExpr::new(e.cast(), ps.cast()).query().arg0.cast();
            let et = primitives::ExprType::new(3, e.cast()).query();
            st.member_cover_type = et.oid0;
        }
        if sp.topk {
            let su = custom_scan::AggSpecUnpack::new(
                pg_list_nth(cpriv.cast::<PgList>().as_ref(), 1).as_ptr().cast(),
                estate.cast(),
            )
            .query();
            st.scan_spec = su.arg0.cast();
        }
    }
}
unsafe extern "C" fn scope_next_cb(ss: *mut c_void) -> *mut c_void {
    unsafe {
        let m = custom_scan::Spec::new(ss).query();
        let st = &mut *m.arg0.cast::<CScopeStateTail>();
        let slot = m.arg8;
        let _cl = custom_scan::ExecClearTuple::new(slot).query();
        if !st.ts.is_null() {
            let gt = custom_scan::TuplestoreGettupleslot::new(st.ts.cast(), st.ts_slot.cast()).query();
            if !gt.flag0 {
                return ptr::null_mut();
            }
            let cp = custom_scan::ExecCopySlot::new(slot.cast(), st.ts_slot.cast()).query();
            return cp.arg0.cast();
        }
        if st.at >= st.nrows {
            return ptr::null_mut();
        }
        let sl = custom_scan::TtsValues::new(21, slot.cast()).query();
        let ncols = (*st.spec).ncols as usize;

        let at = st.at as usize;
        copy_opt(sift_pg_base::guard::opt_slice(st.vals, at + 1)[at], sl.arg0.cast::<Datum>(), ncols);
        copy_opt(sift_pg_base::guard::opt_slice(st.nulls, at + 1)[at], sl.arg1.cast::<bool>(), ncols);

        st.at += 1;
        let sv = custom_scan::ExecStoreVirtualTuple::new(slot).query();
        sv.arg0.cast()
    }
}
fn join_next(plans: Option<&PgList>, slot: &sift_abi::HostSlot) -> *mut c_void {
    unsafe {
        sift_pg_base::pg::frame::global::call_out(ptr::null_mut(), |out, err| {
            let mut next = custom_scan::ExecProcNode::new(pg_list_nth(plans, 0).as_ptr().cast());
            let status = next.call(err);
            if status != sift_abi::SiftStatus::Ok || next.flag0 {
                return status;
            }
            let mut copy = custom_scan::ExecCopySlot::new(slot.as_ptr().cast(), next.arg0.cast());
            *out = slot.as_ptr().cast();
            copy.call(err)
        })
    }
}
unsafe extern "C" fn join_next_cb(ss: *mut c_void) -> *mut c_void {
    unsafe {
        let m = custom_scan::Spec::new(ss).query();
        join_next(m.arg1.cast::<PgList>().as_ref(), &*m.arg8.cast())
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_scope_exec(node: Option<&mut sift_abi::PgCustomScanState>) -> *mut sift_abi::HostSlot {
    let Some(node) = node.map(ptr::from_mut) else { return ptr::null_mut() };
    unsafe {
        let m = custom_scan::Spec::new(node.cast()).query();
        let st = &mut *m.arg0.cast::<CScopeStateTail>();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ptr::null_mut());
        if !st.started {
            let estate =
                if m.flag0 { core::ptr::with_exposed_provenance_mut(m.value0 as usize) } else { ptr::null_mut() };
            let mut start = custom_scan::ScopeXsCount::new(node.cast(), estate);

            sift_pg_base::pg::frame::pg_rs_call(st.rel, |err| start.call(err));
        }
        let slot = if !st.from_summary && (*st.spec).fallback_final {
            join_next(m.arg1.cast::<PgList>().as_ref(), &*m.arg9.cast())
        } else {
            let mut es = custom_scan::ExecScan::new(node.cast());
            es.arg1 = if st.from_summary {
                host_arg(scope_next_cb as *const ())
            } else {
                host_arg(join_next_cb as *const ())
            };

            sift_pg_base::pg::frame::global::call(|err| es.call(err));
            es.arg0
        };

        drop(_mcxt);
        slot.cast()
    }
}
fn scope_reset(st: &mut CScopeStateTail) {
    unsafe {
        if !st.ts_slot.is_null() {
            let _a = custom_scan::ExecDropSingleTupleTableSlot::new(st.ts_slot.cast()).query();
        }
        if !st.ts.is_null() {
            let _a = custom_scan::TuplestoreEnd::new(st.ts.cast()).query();
        }
        if st.mt_init {
            let _a = primitives::MemEnd::new((&raw mut st.mt).cast()).query();
        }

        pg_mcxt_reset(st.rcx);
        if !st.km.is_null() {
            let _a = custom_scan::KeymapForget::new(st.km.cast()).query();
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
pub extern "C" fn sift_rs_scope_end(node: Option<&mut sift_abi::PgCustomScanState>) {
    let Some(node) = node.map(ptr::from_mut) else { return };
    unsafe {
        let m = custom_scan::Spec::new(node.cast()).query();
        let st = &mut *m.arg0.cast::<CScopeStateTail>();

        scope_reset(st);
        for child in list_iter_ptr::<c_void>(m.arg1.cast()) {
            let _e = custom_scan::ExecEndNode::new(child.cast()).query();
        }

        pg_mcxt_delete(st.rcx);
        if !st.rel.is_null() {
            let _cl = primitives::RelationClose::new(st.rel.cast()).query();
        }
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_scope_rescan(node: Option<&mut sift_abi::PgCustomScanState>) {
    let Some(node) = node.map(ptr::from_mut) else { return };
    unsafe {
        let m = custom_scan::Spec::new(node.cast()).query();
        let st = &mut *m.arg0.cast::<CScopeStateTail>();

        scope_reset(st);
        let _rs = custom_scan::CscanRescan::new(node.cast()).query();
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_scope_explain(
    node: Option<&mut sift_abi::PgCustomScanState>,
    ancestors: Option<&mut PgList>,
    es: Option<&mut sift_abi::PgExplainState>,
) {
    let (Some(node), Some(es)) = (node.map(ptr::from_mut), es.map(ptr::from_mut)) else { return };
    let ancestors = ancestors.map_or(ptr::null_mut(), ptr::from_mut);
    unsafe {
        let m = custom_scan::Spec::new(node.cast()).query();
        let st = &*m.arg0.cast::<CScopeStateTail>();
        let sp = &*st.spec;
        let mut layout = CSiftScopeInputLayout::default();
        let _ly = custom_scan::AggScopeInputLayout::new(-1, m.index1, st.spec.cast(), (&raw mut layout).cast()).query();
        let show = CScopeShow {
            rel: st.rel,
            spec: st.spec.cast(),
            key: if layout.expr_key >= 0 {
                pg_list_nth(m.arg2.cast::<PgList>().as_ref(), layout.expr_key).as_ptr().cast()
            } else {
                ptr::null()
            },
            nkeys: if st.started { st.nkeys } else { -1 },
            fallback: st.fallback,
        };
        let mut rn = primitives::GetRelName::default();
        rn.oid1 = if sp.summary_oid != 0 { sp.summary_oid } else { sp.relid };

        rn.invoke(None);
        let label = if sp.is_table && sp.summary_oid == 0 {
            c"Table".as_ptr().cast_mut()
        } else {
            c"Index".as_ptr().cast_mut()
        };
        let value = rn.arg0;

        custom_scan::ExplainPropertyText::new(es.cast(), label, value.cast()).query();
        let nsc = pg_list_len(st.scopes.cast::<PgList>().as_ref());
        if nsc != 1 {
            let _ei = custom_scan::ExplainPropertyInteger::new(
                i64::from(nsc),
                es.cast(),
                host_arg(c"Partitions Considered".as_ptr()),
            )
            .query();
        }
        if !st.rel.is_null() {
            let _sh =
                custom_scan::AggScopeShow::new(host_arg(&raw const show), m.arg6.cast(), ancestors.cast(), es.cast())
                    .query();
        }
        let src_s = if !st.started {
            c"Summary or join"
        } else if st.from_summary {
            if sp.topk { c"Stored Top-N" } else { c"Stored summary" }
        } else {
            c"Join"
        };
        let label = c"Scope Source".as_ptr().cast_mut();
        let value = src_s.as_ptr().cast_mut();

        custom_scan::ExplainPropertyText::new(es.cast(), label, value).query();
        if st.started && st.from_summary && !sp.topk {
            let label = c"Summary Coverage".as_ptr().cast_mut();
            let value = if st.mode == SIFT_SERVE_DELTA_CUBE {
                c"Corrected with changes".as_ptr().cast_mut()
            } else {
                c"Current".as_ptr().cast_mut()
            };

            custom_scan::ExplainPropertyText::new(es.cast(), label, value).query();
            let _eu = custom_scan::ExplainPropertyUinteger::new(
                st.keys_read,
                es.cast(),
                host_arg(c"Stored Summaries Read".as_ptr()),
            )
            .query();
        }
        if st.started && st.from_summary && sp.fetch_index != 0 {
            let _eu = custom_scan::ExplainPropertyUinteger::new(
                st.heap_fetches,
                es.cast(),
                host_arg(c"Heap Fetches".as_ptr()),
            )
            .query();
        }
        let an = custom_scan::Analyze::new(es.cast()).query();
        if an.flag0 && st.started {
            let _xe =
                custom_scan::ScopeXsExplain::new(core::ptr::with_exposed_provenance_mut(m.value0 as usize), es.cast())
                    .query();
        }
    }
}
