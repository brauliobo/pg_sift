use super::first_path::{FIRST_STATES, FirstExecState, keys_unpack};
use crate::pg::NodeOpt;
use crate::plan::host::client::slot_has_row;
use crate::plan::node::ca::{self, CustomOp, NodeOp, RescanOp, ScanSlotOp};
use crate::plan::node::{pg_gucs, pg_list_nth, rs_out, rs_void, slot_descriptor};
use crate::plan::order::bsort::sift_bsort_end;
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_host::SiftError;
use sift_pg_agg_abi::exec_first_exec::{CSiftAggFirstStats, First};
use sift_pg_agg_abi::externs::sift_r3_mcxt_delete;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::{McxtOps, McxtRef, pg_try_call};
use sift_pg_base::pg::{build::PgListBuf, context};
use sift_pg_sys::pg::{Plan, ScanState};
unsafe extern "C" fn first_qcx_drop_cb(arg: *mut c_void) {
    FIRST_STATES.with(|m| m.borrow_mut().remove(&(arg as usize)));
}
/* ---- CustomPath / CustomExec callbacks invoked from agg_exec_pg_core_a.c ---- */
#[unsafe(no_mangle)]
pub extern "C" fn sift_ca_first_plan_path(
    root: Option<PgRef<'_, sift_pg_sys::pg::PlannerInfo>>,
    _rel: Option<PgRef<'_, sift_pg_sys::pg::RelOptInfo>>,
    best: Option<PgRef<'_, sift_pg_sys::pg::CustomPath>>,
    tlist: PgListRef<'_, sift_pg_sys::Node>,
    _clauses: PgListRef<'_, sift_pg_sys::Node>,
    custom_plans: PgListRef<'_, sift_pg_sys::Node>,
) -> *mut Plan {
    rs_out(|| unsafe {
        let Some(root) = root else { return Ok(ptr::null_mut()) };
        sift_pg_base::pg::planning::planning(root.as_ptr(), |plan| {
            let best = plan.required(best.as_ptr())?;
            Ok(ca::first_plan(plan, best, tlist, custom_plans)?.as_ptr())
        })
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
        let keys = keys_unpack(sift_pg_base::pg::borrow::PgIntList::from_raw(
            pg_list_nth(crate::pg::planner_list(&priv_list.cast()), 0)?.as_ptr().cast(),
        ))?;
        let bound = PgRef::<sift_pg_sys::pg::Integer>::from_raw(
            pg_list_nth(crate::pg::planner_list(&priv_list.cast()), 1)?.as_ptr().cast(),
        )
        .map_or(0, |i| i.ival());
        let plan_r = PgRef::from_raw(pg_list_nth(crate::pg::planner_list(&cplans.cast()), 0)?.as_ptr().cast())
            .ok_or_else(|| SiftError::invariant("missing child plan"))?;
        let child = ca::init_child(false, &*estate, plan_r, eflags)?;
        let cps = PgListBuf::list_in(context(ptr::null_mut()), &[Some(child)])?;
        ca::custom_op(CustomOp::SetCustomPs(&*node, cps))?;
        let qcx = sift_pg_base::pg::executor::Executor::memory(&*estate);
        let st = Box::new(FirstExecState {
            child: child.as_ptr().cast(),
            keys,
            cx: ptr::null_mut(),
            first: None,
            sorted: ptr::null_mut(),
            done: CSiftAggFirstStats::default(),
            bound,
            emitted: 0,
            ran: false,
        });
        FIRST_STATES.with(|m| m.borrow_mut().insert(node as usize, st));
        qcx.on_reset(first_qcx_drop_cb, node.cast())?;
        Ok(())
    });
}
fn first_release(st: &mut FirstExecState) {
    // SAFETY: `st` holds handles allocated in `first_run` that are released once here.
    unsafe {
        if let Some(first) = st.first.take() {
            first.finish();
        }
        if !st.sorted.is_null() {
            sift_bsort_end(st.sorted.cast());
        }
        if !st.cx.is_null() {
            sift_r3_mcxt_delete(st.cx);
        }
        st.sorted = ptr::null_mut();
        st.cx = ptr::null_mut();
        st.ran = false;
        st.emitted = 0;
    }
}
fn first_run(node: NodeOpt<'_>, st: &mut FirstExecState) -> Result<(), SiftError> {
    unsafe {
        let n0 = crate::plan::node::snapshot::scan_node(node.as_ptr().cast())?;
        let desc = slot_descriptor(&*n0.slot.cast())?;
        let qcx_ref = sift_pg_base::pg::executor::Executor::memory(&*n0.estate.cast::<sift_abi::PgExecutorState>());
        let ptm_ref = sift_pg_base::pg::executor::ExprScope::row_memory(&*n0.context.cast::<sift_abi::PgExprContext>());
        let child = PgRef::from_raw(st.child.cast()).ok_or_else(|| SiftError::invariant("missing child plan"))?;
        let gucs = pg_gucs()?;
        let (half_hash, half_kb) = (gucs.value0 / 2, (gucs.index0 / 2).max(0) as u64);
        let st_cx = qcx_ref.switch(|| -> Result<McxtRef<'_>, SiftError> {
            let cx = qcx_ref.child(c"sift agg first")?;
            st.cx = cx.as_ptr();
            cx.switch(|| -> Result<(), SiftError> {
                st.first = Some(First::new(&*st.cx, &*desc.as_ptr().cast(), &st.keys, half_hash)?);
                Ok(())
            })?;
            Ok(cx)
        })?;
        let first = st.first.as_mut().ok_or_else(|| SiftError::invariant("missing first-row state"))?;
        loop {
            let row = ca::node_op(NodeOp::Next(child))?;
            if !slot_has_row(row.as_ptr().cast()) {
                break;
            }
            sift_pg_base::pg::check_interrupts()?;
            ptm_ref.switch(|| pg_try_call(|| first.offer(&*row.as_ptr().cast())))??;
            crate::plan::node::reset_expr(PgRef::from_raw(n0.context))?;
        }
        if st.keys.nsort > 0 {
            st_cx.switch(|| -> Result<(), SiftError> {
                let desc_ref = &*desc.as_ptr();
                let group = ca::scan_slot(ScanSlotOp::MakeMinimal(desc_ref))?;
                let bound = if st.bound > 0 { i64::from(st.bound) } else { -1 };
                st.sorted = ca::rescan_op(RescanOp::BlockSort(st_cx, desc_ref, &st.keys, half_kb * 1024, bound))?
                    .as_ptr()
                    .cast();
                if let Some(first) = st.first.as_mut() {
                    while pg_try_call(|| first.next(&*group.as_ptr().cast()))?? {
                        crate::plan::node::direct::bsort_put_slot(
                            PgRef::from_raw(st.sorted),
                            PgRef::from_raw(group.as_ptr().cast()),
                        )?;
                    }
                }
                crate::plan::host::pg::drop_slot(group.as_ptr().cast())?;
                if let Some(first) = st.first.take() {
                    st.done = first.finish();
                }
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
                sift_pg_base::pg::executor::Slot::clear(&*slot.cast::<sift_abi::HostSlot>())?;
                if let Some(first) = st.first.as_mut() {
                    let has_next = McxtRef::from_raw(st.cx).switch(|| pg_try_call(|| first.next(&*slot.cast())))??;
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
    rs_out(|| ca::scan_slot(ScanSlotOp::ExecFirst(unsafe { &*node }))).as_ptr()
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
        // Releasing a spilled sort can run the query context callback, which takes the map.
        if let Some(mut st) = FIRST_STATES.with(|m| m.borrow_mut().remove(&(node as usize))) {
            // SAFETY: `st` holds live PG resources from `first_run`.
            first_release(&mut st);
            st.done = CSiftAggFirstStats::default();
            FIRST_STATES.with(|m| m.borrow_mut().insert(node as usize, st));
        }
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
                let s = st.first.as_ref().map_or(st.done, First::stats);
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
