use super::first_path::{FIRST_STATES, FirstExecState, keys_unpack};
use crate::hooks::{sift_agg_first_free, sift_agg_first_stats};
use crate::plan::host::client::slot_has_row;
use crate::plan::node::ca::{self, Request};
use crate::plan::node::{
    exec_slot_meta, pg_gucs, pg_lappend, pg_list_nth, pg_mcxt_create, pg_mcxt_register, rs_out,
    rs_void,
};
use crate::plan::order::bsort::sift_bsort_end;
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, PgList};
use sift_host::SiftError;
use sift_pg_agg_abi::exec_first_exec::CSiftAggFirstStats;
use sift_pg_agg_abi::externs::{sift_cpg_mcxt_switch as sift_r3_mcxt_switch, sift_r3_mcxt_delete};
unsafe extern "C" fn first_qcx_drop_cb(arg: *mut c_void) {
    FIRST_STATES.with(|m| m.borrow_mut().remove(&(arg as usize)));
}
/* ---- CustomPath / CustomExec callbacks invoked from agg_exec_pg_core_a.c ---- */
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_first_plan_path(
    _root: *mut c_void,
    _rel: *mut c_void,
    best: *mut c_void,
    tlist: *mut PgList,
    _clauses: *mut c_void,
    custom_plans: *mut PgList,
) -> *mut c_void {
    rs_out(|| {
        let mut a = ca::FirstPlan::default();
        a.arg0 = best;
        a.arg1 = tlist.cast();
        a.arg2 = custom_plans.cast();
        a.execute()?;
        Ok(a.arg3)
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_first_begin(
    node: *mut c_void,
    estate: *mut sift_abi::PgExecutorState,
    eflags: c_int,
) {
    rs_void(|| {
        let n0 = crate::plan::node::snapshot::scan_node(node)?;
        let plan = n0.plan;
        let p1 = crate::plan::node::snapshot::plan_details(plan)?;
        let (priv_list, cplans) = (p1.secondary, p1.chain_or_operators);
        let keys = keys_unpack(pg_list_nth(priv_list.cast(), 0)?)?;
        let mut iv = ca::Sortref::default();
        iv.oid0 = 3;
        iv.arg2 = pg_list_nth(priv_list.cast(), 1)?;
        iv.execute()?;
        let bound = iv.index1;
        let mut ini = ca::Child::default();
        ini.arg1 = estate.cast();
        ini.arg2 = pg_list_nth(cplans.cast(), 0)?;
        ini.index0 = eflags;
        ini.execute()?;
        let child = ini.arg3;
        let mut sa = ca::Custom::default();
        sa.state = node;
        sa.rewritten = pg_lappend(ptr::null_mut(), child)?;
        sa.flag4 = true;
        sa.execute()?;
        let (qcx, _, _) = exec_slot_meta(node, estate, n0.slot.cast(), n0.context)?;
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
            pg_mcxt_register(qcx.cast(), first_qcx_drop_cb, node)?;
        }
        Ok(())
    });
}
fn first_release(st: &mut FirstExecState) {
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
fn first_run(node: *mut c_void, st: &mut FirstExecState) -> Result<(), SiftError> {
    unsafe {
        let n0 = crate::plan::node::snapshot::scan_node(node)?;
        let (estate, scan_slot, ec) = (n0.estate, n0.slot, n0.context);
        let (qcx, desc, ptm) = exec_slot_meta(node, estate.cast(), scan_slot.cast(), ec)?;
        let gucs = pg_gucs()?;
        let half_hash = gucs.value0 / 2;
        let half_kb = (gucs.index0 / 2).max(0) as u64;
        let old = sift_r3_mcxt_switch(qcx.cast::<HostMemCtx>());
        let setup_res: Result<(), SiftError> = (|| {
            st.cx = pg_mcxt_create(0, qcx.cast(), c"sift agg first")?;
            sift_r3_mcxt_switch(st.cx);
            let mut fa = ca::PathRuntime::default();
            fa.oid0 = 10;
            fa.index0 = 0;
            fa.arg0 = st.cx.cast();
            fa.arg1 = desc;
            fa.arg2 = (&raw const st.keys).cast_mut().cast();
            fa.value0 = half_hash;
            fa.execute()?;
            st.first = fa.arg3;
            Ok(())
        })();
        sift_r3_mcxt_switch(old);
        setup_res?;
        loop {
            let row = ca::RescanNode {
                arg0: node,
                arg1: st.child,
                flag2: true,
                ..Default::default()
            }
            .run()?
            .arg2;
            if !slot_has_row(row.cast()) {
                break;
            }
            sift_pg_base::pg::check_interrupts()?;
            let old2 = sift_r3_mcxt_switch(ptm.cast::<HostMemCtx>());
            let mut oa = ca::PathRuntime::default();
            oa.oid0 = 10;
            oa.index0 = 1;
            oa.arg0 = st.first;
            oa.arg1 = row;
            let ores = oa.execute();
            sift_r3_mcxt_switch(old2);
            ores?;
            crate::plan::node::reset_expr(ec)?;
        }
        if st.keys.nsort > 0 {
            let old3 = sift_r3_mcxt_switch(st.cx);
            let sres: Result<(), SiftError> = (|| {
                let gs = ca::Scan {
                    arg0: desc,
                    ..Default::default()
                }
                .run()?;
                let group = gs.arg1;
                let mut ba = ca::Rescan::default();
                ba.index0 = 7;
                ba.arg0 = st.cx.cast();
                ba.arg1 = desc;
                ba.arg2 = (&raw const st.keys).cast_mut().cast();
                ba.value0 = half_kb * 1024;
                ba.number0 = if st.bound > 0 {
                    i64::from(st.bound)
                } else {
                    -1
                };
                ba.execute()?;
                st.sorted = ba.arg3;
                loop {
                    let na = ca::PathRuntime {
                        oid0: 10,
                        index0: 2,
                        arg0: st.first,
                        arg1: group,
                        ..Default::default()
                    }
                    .run()?;
                    if !na.flag0 {
                        break;
                    }
                    ca::PathRuntime {
                        oid0: 9,
                        index0: 3,
                        arg0: st.sorted,
                        arg1: group,
                        ..Default::default()
                    }
                    .execute()?;
                }
                crate::plan::dim::keyed::drop_slot(group.cast())?;
                st.done = *sift_agg_first_stats(st.first);
                sift_agg_first_free(st.first);
                st.first = ptr::null_mut();
                let mut fa = ca::PathRuntime::default();
                fa.oid0 = 9;
                fa.index0 = 5;
                fa.arg0 = st.sorted;
                fa.execute()
            })();
            sift_r3_mcxt_switch(old3);
            sres?;
        }
        st.ran = true;
        Ok(())
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_first_next(ss: *mut c_void) -> *mut c_void {
    unsafe {
        rs_out(|| {
            let n0 = crate::plan::node::snapshot::scan_node(ss)?;
            let slot = n0.slot;
            let mut st_opt = FIRST_STATES.with(|m| m.borrow_mut().remove(&(ss as usize)));
            let Some(mut st) = st_opt.take() else {
                return Ok(ptr::null_mut());
            };
            let res = (|| {
                if !st.ran {
                    first_run(ss, &mut st)?;
                }
                crate::plan::node::clear_slot(slot.cast())?;
                if st.sorted.is_null() {
                    let old = sift_r3_mcxt_switch(st.cx);
                    let mut na = ca::PathRuntime::default();
                    na.oid0 = 10;
                    na.index0 = 2;
                    na.arg0 = st.first;
                    na.arg1 = slot;
                    let nres = na.execute();
                    sift_r3_mcxt_switch(old);
                    nres?;
                    return Ok(if na.flag0 { slot } else { ptr::null_mut() });
                }
                if st.bound > 0 && st.emitted == st.bound {
                    return Ok(ptr::null_mut());
                }
                let ga = ca::PathRuntime {
                    oid0: 9,
                    index0: 1,
                    arg0: st.sorted,
                    arg1: slot,
                    ..Default::default()
                }
                .run()?;
                if !ga.flag0 {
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
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_first_exec(node: *mut c_void) -> *mut c_void {
    rs_out(|| {
        let a = ca::Scan {
            index0: 1,
            arg0: node,
            flag0: true,
            ..Default::default()
        }
        .run()?;
        Ok(a.arg1)
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_first_end(node: *mut c_void) {
    rs_void(|| {
        let Some(mut st) = FIRST_STATES.with(|m| m.borrow_mut().remove(&(node as usize))) else {
            return Ok(());
        };
        first_release(&mut st);
        let mut ea = ca::RescanNode::default();
        ea.flag1 = true;
        ea.arg0 = node;
        ea.arg1 = st.child;
        ea.execute()
    });
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_first_rescan(node: *mut c_void) {
    rs_void(|| {
        FIRST_STATES.with(|m| {
            if let Some(st) = m.borrow_mut().get_mut(&(node as usize)) {
                first_release(st);
                st.done = CSiftAggFirstStats::default();
            }
        });
        let mut ra = ca::Rescan::default();
        ra.index0 = 0;
        ra.arg0 = node;
        ra.execute()
    });
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_first_explain(
    node: *mut c_void,
    _ancestors: *mut c_void,
    es: *mut sift_abi::PgExplainState,
) {
    rs_void(|| {
        let snap = FIRST_STATES.with(|m| {
            m.borrow().get(&(node as usize)).map(|st| {
                let s = if !st.first.is_null() {
                    unsafe { *sift_agg_first_stats(st.first) }
                } else {
                    st.done
                };
                (st.keys.nkey, st.keys.nord, st.bound, s)
            })
        });
        let Some((nkey, nord, bound, s)) = snap else {
            return Ok(());
        };
        let ma = ca::Explain {
            arg0: es.cast(),
            ..Default::default()
        }
        .run()?;
        let analyze = ma.flag2;
        let emit_i = |prop: &'static CStr, v: i64| -> Result<(), SiftError> {
            let mut a = ca::ExplainProperty::default();
            a.oid0 = 2;
            a.arg0 = es.cast();
            a.arg1 = prop.as_ptr().cast_mut().cast();
            a.number0 = v;
            a.execute()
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
