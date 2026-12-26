//! Sift Distinct On CustomExec callbacks (`src/agg/first/node.h`).

use core::ffi::{CStr, c_int, c_void};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_host::SiftError;

use crate::c_host::sift_host_check_interrupts;
use crate::guard::host_try;
use crate::hooks::{sift_agg_first_free, sift_agg_first_stats};
use crate::plan::order::bsort::sift_bsort_end;
use sift_pg_agg_abi::exec_first_exec::CSiftAggFirstStats;
use sift_pg_agg_abi::externs::{sift_cpg_mcxt_switch as sift_r3_mcxt_switch, sift_r3_mcxt_delete};

use super::first_path::{FIRST_STATES, FirstExecState, keys_unpack};
use crate::plan::node::{
    CoreAArgs, ca_op, exec_slot_meta, pg_gucs, pg_lappend, pg_list_nth, pg_mcxt_create,
    pg_mcxt_register, rs_out, rs_void,
};

unsafe extern "C" fn first_qcx_drop_cb(arg: *mut c_void) {
    if let Some(mut st) = FIRST_STATES.with(|m| m.borrow_mut().remove(&(arg as usize))) {
        // `st.cx` is a child of `es_query_cxt` and is already being destroyed by PG; only free Rust/C objects.
        if !st.first.is_null() {
            unsafe { sift_agg_first_free(st.first.cast()) };
            st.first = ptr::null_mut();
        }
        if !st.sorted.is_null() {
            unsafe { sift_bsort_end(st.sorted.cast()) };
            st.sorted = ptr::null_mut();
        }
        st.cx = ptr::null_mut();
    }
}

/* ---- CustomPath / CustomExec callbacks invoked from agg_exec_pg_core_a.c ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_first_plan_path(
    _root: *mut c_void,
    _rel: *mut c_void,
    best: *mut c_void,
    tlist: *mut c_void,
    _clauses: *mut c_void,
    custom_plans: *mut c_void,
) -> *mut c_void {
    rs_out(|| {
        let mut a = CoreAArgs::default();
        a.w[0] = 7;
        a.p[0] = best;
        a.p[1] = tlist;
        a.p[2] = custom_plans;
        ca_op(32, &mut a)?;
        Ok(a.p[3])
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_first_begin(
    node: *mut c_void,
    estate: *mut c_void,
    eflags: c_int,
) {
    rs_void(|| {
        let n0 = crate::plan::node::ca_call(35, 0, 0, node, ptr::null_mut())?;
        let plan = n0.p[1];
        let p1 = crate::plan::node::ca_call(24, 1, 0, plan, ptr::null_mut())?;
        let priv_list = p1.p[3];
        let cplans = p1.p[6];
        let keys = keys_unpack(pg_list_nth(priv_list, 0)?)?;
        let mut iv = CoreAArgs::default();
        iv.w[0] = 3;
        iv.p[2] = pg_list_nth(priv_list, 1)?;
        ca_op(32, &mut iv)?;
        let bound = iv.s[1];
        let mut ini = CoreAArgs::default();
        ini.w[0] = 3;
        ini.p[0] = node;
        ini.p[1] = estate;
        ini.p[2] = pg_list_nth(cplans, 0)?;
        ini.s[0] = eflags;
        ca_op(35, &mut ini)?;
        let child = ini.p[3];
        // Attach child to `node->custom_ps` so EXPLAIN walks it (via op 35? Let's set `custom_ps`!).
        let mut sa = CoreAArgs::default();
        sa.w[0] = 4;
        sa.p[0] = node;
        sa.p[1] = pg_lappend(ptr::null_mut(), child)?;
        sa.b[4] = true;
        ca_op(25, &mut sa)?;
        let (qcx, _, _) = exec_slot_meta(node, estate, n0.p[3], n0.p[4])?;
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
            pg_mcxt_register(qcx, first_qcx_drop_cb, node)?;
        }
        Ok(())
    });
}

fn first_release(st: &mut FirstExecState) {
    if !st.first.is_null() {
        unsafe { sift_agg_first_free(st.first.cast()) };
    }
    if !st.sorted.is_null() {
        unsafe { sift_bsort_end(st.sorted.cast()) };
    }
    if !st.cx.is_null() {
        unsafe { sift_r3_mcxt_delete(st.cx.cast::<HostMemCtx>()) };
    }
    st.first = ptr::null_mut();
    st.sorted = ptr::null_mut();
    st.cx = ptr::null_mut();
    st.ran = false;
    st.emitted = 0;
}

fn first_run(node: *mut c_void, st: &mut FirstExecState) -> Result<(), SiftError> {
    let n0 = crate::plan::node::ca_call(35, 0, 0, node, ptr::null_mut())?;
    let estate = n0.p[2];
    let scan_slot = n0.p[3];
    let ec = n0.p[4];
    let (qcx, desc, ptm) = exec_slot_meta(node, estate, scan_slot, ec)?;

    let gucs = pg_gucs()?;
    let half_hash = gucs.u[0] / 2;
    let half_kb = (gucs.s[0] / 2).max(0) as u64;

    let old = unsafe { sift_r3_mcxt_switch(qcx.cast::<HostMemCtx>()) };
    let setup_res: Result<(), SiftError> = (|| {
        st.cx = pg_mcxt_create(0, qcx, c"sift agg first")?;
        unsafe { sift_r3_mcxt_switch(st.cx.cast::<HostMemCtx>()) };
        let mut fa = CoreAArgs::default();
        fa.w[0] = 10;
        fa.s[0] = 0;
        fa.p[0] = st.cx;
        fa.p[1] = desc;
        fa.p[2] = (&raw const st.keys).cast_mut().cast();
        fa.u[0] = half_hash;
        ca_op(32, &mut fa)?;
        st.first = fa.p[3];
        Ok(())
    })();
    unsafe { sift_r3_mcxt_switch(old) };
    setup_res?;

    loop {
        let mut pa = CoreAArgs::default();
        crate::plan::host::inlines::pack!(
            pa,
            w = [7],
            s = [8],
            b[2] = [true],
            p = [node, st.child]
        );
        ca_op(35, &mut pa)?;
        let row = pa.p[2];
        let mut chk = CoreAArgs::default();
        chk.w[0] = 5;
        chk.s[0] = 3;
        chk.p[0] = st.child;
        chk.p[3] = row;
        ca_op(30, &mut chk)?;
        if !chk.b[0] {
            break;
        }
        host_try(|eb| unsafe { sift_host_check_interrupts(eb) })?;
        let old2 = unsafe { sift_r3_mcxt_switch(ptm.cast::<HostMemCtx>()) };
        let mut oa = CoreAArgs::default();
        oa.w[0] = 10;
        oa.s[0] = 1;
        oa.p[0] = st.first;
        oa.p[1] = row;
        let ores = ca_op(32, &mut oa);
        unsafe { sift_r3_mcxt_switch(old2) };
        ores?;
        let _ = crate::plan::node::ca_call(30, 6, 2, ec, ptr::null_mut())?;
    }

    if st.keys.nsort > 0 {
        let old3 = unsafe { sift_r3_mcxt_switch(st.cx.cast::<HostMemCtx>()) };
        let sres: Result<(), SiftError> = (|| {
            let gs = crate::plan::node::ca_call(32, 8, 0, desc, ptr::null_mut())?;
            let group = gs.p[1];
            let mut ba = CoreAArgs::default();
            ba.w[0] = 9;
            ba.s[0] = 7;
            ba.p[0] = st.cx;
            ba.p[1] = desc;
            ba.p[2] = (&raw const st.keys).cast_mut().cast();
            ba.u[0] = half_kb * 1024;
            ba.i[0] = if st.bound > 0 {
                i64::from(st.bound)
            } else {
                -1
            };
            ca_op(32, &mut ba)?;
            st.sorted = ba.p[3];
            loop {
                let na = crate::plan::node::ca_call(32, 10, 2, st.first, group)?;
                if !na.b[0] {
                    break;
                }
                let _ = crate::plan::node::ca_call(32, 9, 3, st.sorted, group)?;
            }
            let _ = crate::plan::node::ca_call(30, 6, 5, group, ptr::null_mut())?;
            // SAFETY: `st.first` is live.
            st.done = unsafe { *sift_agg_first_stats(st.first.cast()) };
            unsafe { sift_agg_first_free(st.first.cast()) };
            st.first = ptr::null_mut();
            let mut fa = CoreAArgs::default();
            fa.w[0] = 9;
            fa.s[0] = 5;
            fa.p[0] = st.sorted;
            ca_op(32, &mut fa)
        })();
        unsafe { sift_r3_mcxt_switch(old3) };
        sres?;
    }
    st.ran = true;
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_first_next(ss: *mut c_void) -> *mut c_void {
    rs_out(|| {
        let n0 = crate::plan::node::ca_call(35, 0, 0, ss, ptr::null_mut())?;
        let slot = n0.p[3];
        let mut st_opt = FIRST_STATES.with(|m| m.borrow_mut().remove(&(ss as usize)));
        let Some(mut st) = st_opt.take() else {
            return Ok(ptr::null_mut());
        };
        let res = (|| {
            if !st.ran {
                first_run(ss, &mut st)?;
            }
            let _ = crate::plan::node::ca_call(30, 6, 0, slot, ptr::null_mut())?;
            if st.sorted.is_null() {
                let old = unsafe { sift_r3_mcxt_switch(st.cx.cast::<HostMemCtx>()) };
                let mut na = CoreAArgs::default();
                na.w[0] = 10;
                na.s[0] = 2;
                na.p[0] = st.first;
                na.p[1] = slot;
                let nres = ca_op(32, &mut na);
                unsafe { sift_r3_mcxt_switch(old) };
                nres?;
                return Ok(if na.b[0] { slot } else { ptr::null_mut() });
            }
            if st.bound > 0 && st.emitted == st.bound {
                return Ok(ptr::null_mut());
            }
            let ga = crate::plan::node::ca_call(32, 9, 1, st.sorted, slot)?;
            if !ga.b[0] {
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_first_exec(node: *mut c_void) -> *mut c_void {
    rs_out(|| {
        let a = crate::plan::node::ca_call_b(32, 8, 1, node, ptr::null_mut(), true, false)?;
        Ok(a.p[1])
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_first_end(node: *mut c_void) {
    rs_void(|| {
        let Some(mut st) = FIRST_STATES.with(|m| m.borrow_mut().remove(&(node as usize))) else {
            return Ok(());
        };
        first_release(&mut st);
        let mut ea = CoreAArgs::default();
        ea.w[0] = 7;
        ea.s[0] = 8;
        ea.b[1] = true;
        ea.p[0] = node;
        ea.p[1] = st.child;
        ca_op(35, &mut ea)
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
        let mut ra = CoreAArgs::default();
        ra.w[0] = 9;
        ra.s[0] = 0;
        ra.p[0] = node;
        ca_op(32, &mut ra)
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_first_explain(
    node: *mut c_void,
    _ancestors: *mut c_void,
    es: *mut c_void,
) {
    rs_void(|| {
        let snap = FIRST_STATES.with(|m| {
            m.borrow().get(&(node as usize)).map(|st| {
                let s = if !st.first.is_null() {
                    unsafe { *sift_agg_first_stats(st.first.cast()) }
                } else {
                    st.done
                };
                (st.keys.nkey, st.keys.nord, st.bound, s)
            })
        });
        let Some((nkey, nord, bound, s)) = snap else {
            return Ok(());
        };
        let ma = crate::plan::node::ca_call(20, 5, 0, es, ptr::null_mut())?;
        let analyze = ma.b[2];
        let emit_i = |prop: &'static CStr, v: i64| -> Result<(), SiftError> {
            let mut a = CoreAArgs::default();
            a.w[0] = 2;
            a.p[0] = es;
            a.p[1] = prop.as_ptr().cast_mut().cast();
            a.i[0] = v;
            ca_op(20, &mut a)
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
