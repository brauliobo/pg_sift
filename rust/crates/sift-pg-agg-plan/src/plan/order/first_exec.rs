use super::first_path::{FIRST_STATES, FirstExecState, keys_unpack};
use crate::hooks::{sift_agg_first_free, sift_agg_first_stats};
use crate::pg::NodeOpt;
use crate::plan::host::client::slot_has_row;
use crate::plan::node::ca::{self, CustomOp, NodeOp, RescanOp, ScanSlotOp};
use crate::plan::node::{exec_slot_meta, pg_gucs, pg_lappend, pg_list_nth, pg_mcxt_register, rs_out, rs_void};
use crate::plan::order::bsort::sift_bsort_end;
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_host::SiftError;
use sift_pg_agg_abi::exec_first_exec::CSiftAggFirstStats;
use sift_pg_agg_abi::externs::sift_r3_mcxt_delete;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_sys::pg::{Plan, ScanState};
unsafe extern "C" fn first_qcx_drop_cb(arg: *mut c_void) {
    FIRST_STATES.with(|m| m.borrow_mut().remove(&(arg as usize)));
}
/* ---- CustomPath / CustomExec callbacks invoked from agg_exec_pg_core_a.c ---- */
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_first_plan_path(
    _root: *mut sift_abi::HostPlannerInfo,
    _rel: *mut sift_abi::HostRelOptInfo,
    best: *mut sift_pg_sys::pg::CustomPath,
    tlist: *mut PgList,
    _clauses: *mut PgList,
    custom_plans: *mut PgList,
) -> *mut Plan {
    rs_out(|| unsafe {
        let best = PgRef::from_raw(best).ok_or_else(|| SiftError::invariant("missing custom path"))?;
        ca::first_plan(best, PgListRef::from_raw(tlist.cast()), PgListRef::from_raw(custom_plans.cast()))
    })
}
pub unsafe extern "C" fn sift_ca_first_begin(
    node: *mut sift_abi::PgCustomScanState,
    estate: *mut sift_abi::PgExecutorState,
    eflags: c_int,
) {
    rs_void(|| unsafe {
        let n0 = crate::plan::node::snapshot::scan_node(node.cast())?;
        let plan = n0.plan;
        let p1 = crate::plan::node::snapshot::plan_details(plan)?;
        let priv_list = p1.secondary;
        let cplans = p1.chain_or_operators;
        let keys = keys_unpack(pg_list_nth(priv_list.cast(), 0)?)?;
        let bound = PgRef::<sift_pg_sys::pg::Integer>::from_raw(pg_list_nth(priv_list.cast(), 1)?.cast())
            .map_or(0, |i| i.ival());
        let plan_r = PgRef::from_raw(pg_list_nth(cplans.cast(), 0)?.cast())
            .ok_or_else(|| SiftError::invariant("missing child plan"))?;
        let child = ca::init_child(false, &*estate, plan_r, eflags)?.cast();
        let cps = pg_lappend(ptr::null_mut(), child)?;
        ca::custom_op(CustomOp::SetCustomPs(&*node, PgListRef::from_raw(cps.cast())))?;
        let (qcx, _, _) = exec_slot_meta(&*estate, &*n0.slot.cast(), &*n0.context.cast())?;
        let st = Box::new(FirstExecState {
            child,
            keys,
            cx: ptr::null_mut(),
            first: ptr::null_mut(),
            sorted: ptr::null_mut(),
            done: CSiftAggFirstStats::default(),
            bound,
            emitted: 0,
            ran: false,
        });
        FIRST_STATES.with(|m| m.borrow_mut().insert(node as usize, st));
        if !qcx.is_null() {
            pg_mcxt_register(qcx.cast(), first_qcx_drop_cb, PgRef::from_raw(node.cast()))?;
        }
        Ok(())
    });
}
unsafe fn first_release(st: &mut FirstExecState) {
    // SAFETY: `st` holds handles allocated in `first_run` that are released once here.
    unsafe {
        if !st.first.is_null() {
            sift_agg_first_free(st.first);
        }
        if !st.sorted.is_null() {
            sift_bsort_end(st.sorted.cast());
        }
        if !st.cx.is_null() {
            sift_r3_mcxt_delete(st.cx);
        }
        st.first = ptr::null_mut();
        st.sorted = ptr::null_mut();
        st.cx = ptr::null_mut();
        st.ran = false;
        st.emitted = 0;
    }
}
unsafe fn first_run(node: NodeOpt<'_>, st: &mut FirstExecState) -> Result<(), SiftError> {
    unsafe {
        let n0 = crate::plan::node::snapshot::scan_node(node.as_ptr().cast())?;
        let (qcx, desc, ptm) = exec_slot_meta(&*n0.estate.cast(), &*n0.slot.cast(), &*n0.context.cast())?;
        let (qcx_ref, ptm_ref) = (McxtRef::from_raw(qcx), McxtRef::from_raw(ptm));
        let child = PgRef::from_raw(st.child.cast()).ok_or_else(|| SiftError::invariant("missing child plan"))?;
        let gucs = pg_gucs()?;
        let (half_hash, half_kb) = (gucs.value0 / 2, (gucs.index0 / 2).max(0) as u64);
        let st_cx = qcx_ref.switch(|| -> Result<McxtRef<'_>, SiftError> {
            let cx = qcx_ref.child(c"sift agg first")?;
            st.cx = cx.as_ptr();
            cx.switch(|| -> Result<(), SiftError> {
                st.first = crate::plan::node::direct::first_new(
                    PgRef::from_raw(st.cx.cast()),
                    PgRef::from_raw(desc.cast()),
                    PgRef::from_raw((&raw const st.keys) as *mut sift_abi::PgNode),
                    half_hash,
                )?;
                Ok(())
            })?;
            Ok(cx)
        })?;
        loop {
            let row = ca::node_op(NodeOp::Next(child))?;
            if !slot_has_row(row.cast()) {
                break;
            }
            sift_pg_base::pg::check_interrupts()?;
            ptm_ref.switch(|| {
                crate::plan::node::direct::first_offer(PgRef::from_raw(st.first), PgRef::from_raw(row.cast()))
            })?;
            crate::plan::node::reset_expr(PgRef::from_raw(n0.context))?;
        }
        if st.keys.nsort > 0 {
            st_cx.switch(|| -> Result<(), SiftError> {
                let desc_ref = desc.as_ref().ok_or_else(|| SiftError::invariant("missing tuple desc"))?;
                let group = ca::scan_slot(ScanSlotOp::MakeMinimal(desc_ref))?;
                let bound = if st.bound > 0 { i64::from(st.bound) } else { -1 };
                st.sorted =
                    ca::rescan_op(RescanOp::BlockSort(st_cx, desc_ref, &st.keys, half_kb * 1024, bound))?.cast();
                while crate::plan::node::direct::first_next(PgRef::from_raw(st.first), PgRef::from_raw(group.cast()))? {
                    crate::plan::node::direct::bsort_put_slot(
                        PgRef::from_raw(st.sorted),
                        PgRef::from_raw(group.cast()),
                    )?;
                }
                crate::plan::dim::keyed::drop_slot(group.cast())?;
                st.done = *sift_agg_first_stats(PgRef::from_raw(st.first));
                sift_agg_first_free(st.first);
                st.first = ptr::null_mut();
                crate::plan::node::direct::bsort_finish(st.sorted)
            })?;
        }
        st.ran = true;
        Ok(())
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_first_next(ss: *mut ScanState) -> *mut sift_abi::HostSlot {
    unsafe {
        rs_out(|| {
            let n0 = crate::plan::node::snapshot::scan_node(ss.cast())?;
            let slot = n0.slot;
            let mut st_opt = FIRST_STATES.with(|m| m.borrow_mut().remove(&(ss as usize)));
            let Some(mut st) = st_opt.take() else {
                return Ok(ptr::null_mut());
            };
            let res = (|| {
                if !st.ran {
                    first_run(PgRef::from_raw(ss.cast()), &mut st)?;
                }
                crate::plan::node::clear_slot(slot.cast())?;
                if st.sorted.is_null() {
                    let has_next = McxtRef::from_raw(st.cx).switch(|| {
                        crate::plan::node::direct::first_next(PgRef::from_raw(st.first), PgRef::from_raw(slot))
                    })?;
                    return Ok(if has_next { slot } else { ptr::null_mut() });
                }
                if st.bound > 0 && st.emitted == st.bound {
                    return Ok(ptr::null_mut());
                }
                if !crate::plan::node::direct::bsort_get_slot(PgRef::from_raw(st.sorted), PgRef::from_raw(slot))? {
                    return Ok(ptr::null_mut());
                }
                if st.bound > 0 {
                    st.emitted += 1;
                }
                Ok(slot)
            })();
            FIRST_STATES.with(|m| m.borrow_mut().insert(ss as usize, st));
            res
        })
        .cast()
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_first_exec(node: *mut sift_abi::PgCustomScanState) -> *mut sift_abi::HostSlot {
    rs_out(|| ca::scan_slot(ScanSlotOp::ExecFirst(unsafe { &*node })))
}
pub unsafe extern "C" fn sift_ca_first_end(node: *mut sift_abi::PgCustomScanState) {
    rs_void(|| {
        let Some(mut st) = FIRST_STATES.with(|m| m.borrow_mut().remove(&(node as usize))) else {
            return Ok(());
        };
        // SAFETY: `st` was removed from `FIRST_STATES` and owns its live PG resources.
        unsafe {
            first_release(&mut st);
            if let Some(child) = PgRef::from_raw(st.child.cast()) {
                ca::node_op(NodeOp::End(child))?;
            }
        }
        Ok(())
    });
}
pub unsafe extern "C" fn sift_ca_first_rescan(node: *mut sift_abi::PgCustomScanState) {
    rs_void(|| {
        FIRST_STATES.with(|m| {
            if let Some(st) = m.borrow_mut().get_mut(&(node as usize)) {
                // SAFETY: `st` holds live PG resources from `first_run`.
                unsafe { first_release(st) };
                st.done = CSiftAggFirstStats::default();
            }
        });
        ca::rescan_op(RescanOp::CustomScan(unsafe { &*node }))?;
        Ok(())
    });
}
pub unsafe extern "C" fn sift_ca_first_explain(
    node: *mut sift_abi::PgCustomScanState,
    _ancestors: *mut PgList,
    es: *mut sift_abi::PgExplainState,
) {
    rs_void(|| unsafe {
        let snap = FIRST_STATES.with(|m| {
            m.borrow().get(&(node as usize)).map(|st| {
                let s = if !st.first.is_null() { *sift_agg_first_stats(PgRef::from_raw(st.first)) } else { st.done };
                (st.keys.nkey, st.keys.nord, st.bound, s)
            })
        });
        let Some((nkey, nord, bound, s)) = snap else {
            return Ok(());
        };
        let (_, _, analyze, _) = ca::explain_flags(&*es)?;
        let emit_i = |prop: &'static CStr, v: i64| crate::plan::node::explain::Explain(&*es).int(prop, None, v);
        emit_i(c"Distinct On Key Count", i64::from(nkey))?;
        emit_i(c"Order Key Count", i64::from(nord))?;
        if bound > 0 {
            emit_i(c"Worker Row Bound", i64::from(bound))?;
        }
        if analyze {
            emit_i(c"Rows Read", s.rows as i64)?;
            emit_i(c"Groups", s.groups as i64)?;
            emit_i(c"Rows Spilled", s.spilled_rows as i64)?;
            emit_i(c"Spill Passes", i64::from(s.passes))?;
        }
        Ok(())
    });
}
