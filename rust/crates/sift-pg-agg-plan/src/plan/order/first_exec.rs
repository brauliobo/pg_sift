use super::first_path::{FIRST_STATES, FirstExecState, keys_unpack};
use crate::hooks::{sift_agg_first_free, sift_agg_first_stats};
use crate::plan::host::client::slot_has_row;
use crate::plan::node::ca;
use crate::plan::node::{
    exec_slot_meta, pg_gucs, pg_lappend, pg_list_nth, pg_mcxt_create, pg_mcxt_register, rs_out, rs_void,
};
use crate::plan::order::bsort::sift_bsort_end;
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, PgList};
use sift_host::SiftError;
use sift_pg_agg_abi::exec_first_exec::CSiftAggFirstStats;
use sift_pg_agg_abi::externs::sift_r3_mcxt_delete;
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
    _clauses: *mut sift_abi::PgList,
    custom_plans: *mut PgList,
) -> *mut Plan {
    rs_out(|| ca::first_plan(best.cast(), tlist.cast(), custom_plans.cast())).cast()
}
pub unsafe extern "C" fn sift_ca_first_begin(
    node: *mut sift_abi::PgCustomScanState,
    estate: *mut sift_abi::PgExecutorState,
    eflags: c_int,
) {
    rs_void(|| {
        let n0 = crate::plan::node::snapshot::scan_node(node.cast())?;
        let plan = n0.plan;
        let p1 = crate::plan::node::snapshot::plan_details(plan)?;
        let priv_list = p1.secondary;
        let cplans = p1.chain_or_operators;
        let keys = keys_unpack(pg_list_nth(priv_list.cast(), 0)?)?;
        let bound = ca::sortref(0, ptr::null_mut(), ptr::null_mut(), pg_list_nth(priv_list.cast(), 1)?)?.index1;
        let child = ca::init_child(false, estate.cast(), pg_list_nth(cplans.cast(), 0)?, eflags)?;
        ca::custom_op(false, false, false, true, node.cast(), pg_lappend(ptr::null_mut(), child)?)?;
        let (qcx, _, _) = exec_slot_meta(node.cast(), estate, n0.slot.cast(), n0.context)?;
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
            pg_mcxt_register(qcx.cast(), first_qcx_drop_cb, node.cast())?;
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
unsafe fn first_run(node: *mut sift_abi::PgNode, st: &mut FirstExecState) -> Result<(), SiftError> {
    let n0 = crate::plan::node::snapshot::scan_node(node.cast())?;
    let estate = n0.estate;
    let scan_slot = n0.slot;
    let ec = n0.context;
    let (qcx, desc, ptm) = exec_slot_meta(node.cast(), estate.cast(), scan_slot.cast(), ec)?;
    let gucs = pg_gucs()?;
    let half_hash = gucs.value0 / 2;
    let half_kb = (gucs.index0 / 2).max(0) as u64;
    // SAFETY: `qcx` is the live query memory context from `exec_slot_meta`.
    unsafe { McxtRef::from_raw(qcx.cast::<HostMemCtx>()) }.switch(|| -> Result<(), SiftError> {
        st.cx = pg_mcxt_create(0, qcx.cast(), c"sift agg first")?;
        // SAFETY: `st.cx` was just created as a live child of `qcx`.
        unsafe { McxtRef::from_raw(st.cx) }.switch(|| {
            st.first = crate::plan::node::direct::first_new(
                st.cx.cast(),
                desc,
                (&raw const st.keys) as *mut sift_abi::PgNode,
                half_hash,
            )?;
            Ok(())
        })
    })?;
    loop {
        let row = ca::rescan_node(false, false, true, node.cast(), st.child, ptr::null_mut())?;
        if !slot_has_row(row.cast()) {
            break;
        }
        sift_pg_base::pg::check_interrupts()?;
        // SAFETY: `ptm` is the live per-tuple memory context from `exec_slot_meta`.
        unsafe { McxtRef::from_raw(ptm.cast::<HostMemCtx>()) }
            .switch(|| crate::plan::node::direct::first_offer(st.first, row))?;
        crate::plan::node::reset_expr(ec)?;
    }
    if st.keys.nsort > 0 {
        // SAFETY: `st.cx` is the live first-state memory context created above.
        unsafe { McxtRef::from_raw(st.cx) }.switch(|| -> Result<(), SiftError> {
            let group = ca::scan_slot(false, desc, 0)?;
            st.sorted = ca::rescan_op(
                if st.bound > 0 { i64::from(st.bound) } else { -1 },
                st.cx.cast(),
                desc,
                (&raw const st.keys) as *mut sift_abi::PgNode,
                7,
                half_kb * 1024,
            )?;
            while crate::plan::node::direct::first_next(st.first, group)? {
                crate::plan::node::direct::bsort_put_slot(st.sorted, group)?;
            }
            crate::plan::dim::keyed::drop_slot(group.cast())?;
            // SAFETY: `st.first` is live until freed on the next line.
            st.done = unsafe { *sift_agg_first_stats(st.first) };
            // SAFETY: `st.first` was allocated by `first_new` and is cleared right after.
            unsafe { sift_agg_first_free(st.first) };
            st.first = ptr::null_mut();
            crate::plan::node::direct::bsort_finish(st.sorted)
        })?;
    }
    st.ran = true;
    Ok(())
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
                    first_run(ss.cast(), &mut st)?;
                }
                crate::plan::node::clear_slot(slot.cast())?;
                if st.sorted.is_null() {
                    let has_next =
                        McxtRef::from_raw(st.cx).switch(|| crate::plan::node::direct::first_next(st.first, slot))?;
                    return Ok(if has_next { slot } else { ptr::null_mut() });
                }
                if st.bound > 0 && st.emitted == st.bound {
                    return Ok(ptr::null_mut());
                }
                if !crate::plan::node::direct::bsort_get_slot(st.sorted, slot)? {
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
    rs_out(|| ca::scan_slot(true, node.cast(), 1)).cast()
}
pub unsafe extern "C" fn sift_ca_first_end(node: *mut sift_abi::PgCustomScanState) {
    rs_void(|| {
        let Some(mut st) = FIRST_STATES.with(|m| m.borrow_mut().remove(&(node as usize))) else {
            return Ok(());
        };
        // SAFETY: `st` was removed from `FIRST_STATES` and owns its live PG resources.
        unsafe { first_release(&mut st) };
        ca::rescan_node(false, true, false, node.cast(), st.child, ptr::null_mut())?;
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
        ca::rescan_op(0, node.cast(), ptr::null_mut(), ptr::null_mut(), 0, 0)?;
        Ok(())
    });
}
pub unsafe extern "C" fn sift_ca_first_explain(
    node: *mut sift_abi::PgCustomScanState,
    _ancestors: *mut sift_abi::PgList,
    es: *mut sift_abi::PgExplainState,
) {
    rs_void(|| {
        let snap = FIRST_STATES.with(|m| {
            m.borrow().get(&(node as usize)).map(|st| {
                let s = if !st.first.is_null() { unsafe { *sift_agg_first_stats(st.first) } } else { st.done };
                (st.keys.nkey, st.keys.nord, st.bound, s)
            })
        });
        let Some((nkey, nord, bound, s)) = snap else {
            return Ok(());
        };
        let (_, _, analyze, _) = ca::explain_flags(es.cast())?;
        let emit_i = |prop: &'static CStr, v: i64| -> Result<(), SiftError> {
            crate::plan::node::direct::explain_int(
                es.cast(),
                prop.as_ptr() as *mut sift_abi::PgNode,
                ptr::null_mut(),
                v,
            )
        };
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
