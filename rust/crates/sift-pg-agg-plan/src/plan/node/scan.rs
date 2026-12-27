//! Live C-ABI cutover for Sift Aggregate CustomScan node (`src/host_pg/agg_exec_node.c`).

use core::ffi::{CStr, c_char, c_void};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_agg_vexpr::exec_ops::effective_group_topk;
use sift_host::SiftError;

use crate::c_host::{sift_host_hash_bytes_ext, sift_host_limit_get};
use crate::hooks::sift_agg_spec_path_avgs;
use crate::hooks::sift_agg_topk_run_end;
use crate::hooks::sift_cache_cx_bytes;
use crate::hooks::sift_mem_release_os;
use crate::hooks::{sift_agg_rows_end, sift_agg_rows_source};
use crate::plan::join::batch_pipe::sift_batch_unregister;
use crate::plan::node::driver::{CExecArgs, exec_fusable_spec};
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::externs::{
    sift_cpg_mcxt_current as sift_r3_mcxt_current, sift_cpg_mcxt_switch as sift_r3_mcxt_switch,
    sift_r3_mcxt_delete, sift_r3_mcxt_reset,
};
use sift_pg_agg_abi::group::CSiftAggGroup;

use super::misc::{exec_begin_res, exec_rebind_vqual_res, exec_reset_res};
use super::{
    CoreAArgs, SIFT_STAR_MAX_DIMS, SSO_SCAN, ca_call, ca_call_b, ca_op, pg_alloc_cx, pg_free,
    pg_gucs, pg_lappend, pg_list_free, pg_list_len, pg_list_make2, pg_list_nth, pg_mcxt_create,
};
use crate::plan::group::node::{sift_agg_group_finish, sift_agg_group_free, sift_agg_group_next};

use crate::abi::consts::EXEC_FLAG_EXPLAIN_ONLY;
use crate::plan::consts::SAGG_EMPTY_FIRST;
use crate::plan::consts::SSO_DONE_INT as SSO_DONE;

pub fn agg_parallel(st: *mut c_void, par: *mut c_void) -> Result<bool, SiftError> {
    if par.is_null() {
        return Ok(false);
    }
    let a = crate::plan::node::snapshot::parallel_attached(st)?;
    Ok(a.attached)
}

fn agg_run_end(st: *mut c_void) -> Result<usize, SiftError> {
    let a = crate::plan::node::snapshot::run_state(st)?;
    if !a.parallel.is_null() {
        let _ = ca_call_b(35, 7, 9, st, ptr::null_mut(), true, false)?;
    }
    if !a.topk.is_null() {
        unsafe { sift_agg_topk_run_end(a.topk.cast()) };
    }
    if !a.rows.is_null() {
        unsafe { sift_agg_rows_end(a.rows.cast()) };
    }
    if !a.order.is_null() {
        let _ = ca_call_b(35, 7, 9, st, ptr::null_mut(), false, true)?;
    }
    if !a.batch.is_null() {
        crate::plan::node::snapshot::end_batch(st)?;
    }
    for k in 0..(a.sources.max(0)) {
        let mut f = CoreAArgs::default();
        f.w[0] = 5;
        f.s[0] = k;
        f.s[1] = 1;
        f.b[0] = true;
        f.p[0] = st;
        ca_op(35, &mut f)?;
    }
    crate::plan::node::snapshot::end_gpu(st)?;
    if !a.group.is_null() {
        unsafe { sift_agg_group_free(a.group.cast::<CSiftAggGroup>()) };
    }
    let m = crate::plan::node::snapshot::take_contexts(st)?;
    let gcx = m.group;
    let rcx = m.run;
    let mut peak = 0usize;
    if !gcx.is_null() {
        peak += unsafe { sift_cache_cx_bytes(gcx.cast::<HostMemCtx>()) };
        unsafe { sift_r3_mcxt_delete(gcx.cast::<HostMemCtx>()) };
    }
    if !rcx.is_null() {
        peak += unsafe { sift_cache_cx_bytes(rcx.cast::<HostMemCtx>()) };
        unsafe { sift_r3_mcxt_delete(rcx.cast::<HostMemCtx>()) };
    }
    Ok(peak)
}

fn bind_params_local(st: *mut c_void) -> Result<(), SiftError> {
    let m = crate::plan::node::snapshot::runtime_keys(st)?;
    if !m.context.is_null() {
        unsafe { sift_r3_mcxt_reset(m.context.cast::<HostMemCtx>()) };
    }
    let spec = unsafe { &mut *m.spec.cast::<CSiftAggSpec>() };
    if !spec.rows && !spec.topk_count.is_null() {
        let ka = crate::plan::node::snapshot::row_limits(st)?;
        let max_k = unsafe { sift_host_limit_get(c"agg_topk_k".as_ptr(), 1024) } as u32;
        spec.topk = effective_group_topk(spec.par_strategy, ka.count, max_k);
    }
    let mut rtkeys_cx = m.context;
    for k in 0..(m.sources.max(0)) {
        let ra = crate::plan::node::snapshot::source_keys(st, k)?;
        if ra.count > 0 {
            if rtkeys_cx.is_null() {
                rtkeys_cx = pg_mcxt_create(0, m.query_context, c"sift agg rtkeys")?;
                crate::plan::node::snapshot::set_keys_context(st, rtkeys_cx)?;
            }
            let old = unsafe { sift_r3_mcxt_switch(rtkeys_cx.cast::<HostMemCtx>()) };
            let mut ev = CoreAArgs::default();
            ev.w[0] = 4;
            ev.b[1] = true;
            ev.p[0] = st;
            ev.s[0] = k;
            let eres = ca_op(35, &mut ev);
            unsafe { sift_r3_mcxt_switch(old) };
            eres?;
        }
        let _ = ca_call(35, 4, k, st, ptr::null_mut())?;
    }
    Ok(())
}

/// Direct Rust host dispatcher for `node::driver` (replaces the C host switch).
pub fn exec_host(op: u32, a: &mut CExecArgs) -> Result<(), SiftError> {
    let st = a.st;
    match op {
        1 => {
            let gucs = pg_gucs()?;
            let mut b = CoreAArgs::default();
            b.w[0] = 1;
            b.p[0] = st;
            b.p[1] = a.ptr_a;
            b.s[0] = a.i32_a;
            b.u[0] = gucs.u[0];
            b.u[1] = gucs.u[3];
            b.u[2] = gucs.u[4];
            ca_op(35, &mut b)?;
            let spec = b.p[2].cast::<CSiftAggSpec>();
            exec_begin_res(spec, st)?;
            a.ptr_b = spec.cast();
            Ok(())
        }
        2 => {
            let nsources = a.i32_b;
            let mut sa = CoreAArgs::default();
            sa.w[0] = 9;
            sa.s[0] = 6;
            sa.p[0] = st;
            sa.s[1] = nsources;
            ca_op(35, &mut sa)?;
            let spec = unsafe { &*sa.p[1].cast::<CSiftAggSpec>() };
            for k in 0..(nsources.max(0) as usize) {
                let oid = if spec.nparts > 0 {
                    unsafe { *spec.part_index.add(k) }
                } else {
                    spec.relid
                };
                let is_tbl = if spec.nparts > 0 {
                    unsafe { *spec.part_is_table.add(k) }
                } else {
                    spec.is_table
                };
                let mut oa = CoreAArgs::default();
                oa.w[0] = 2;
                oa.p[0] = st;
                oa.s[0] = k as i32;
                oa.w[1] = oid;
                oa.b[0] = is_tbl;
                ca_op(35, &mut oa)?;
            }
            let n0 = crate::plan::node::snapshot::scan_node(st)?;
            if (a.i32_a & EXEC_FLAG_EXPLAIN_ONLY) == 0 {
                if n0.outside_probe || spec.par_strategy != 0 {
                    crate::plan::node::snapshot::enter_sources(st, a.ptr_a)?;
                }
            } else {
                crate::plan::node::snapshot::mark_entered(st)?;
            }
            Ok(())
        }
        3 => {
            let info = crate::plan::node::snapshot::runtime_keys(st)?;
            let spec_ptr = info.spec.cast::<CSiftAggSpec>();
            let spec = unsafe { &*spec_ptr };
            let nsources = info.sources;
            let query_cxt = info.query_context;
            let n0 = crate::plan::node::snapshot::scan_node(st)?;
            let p1 = crate::plan::node::snapshot::plan_details(n0.plan)?;
            let ndims = if spec.ext.is_null() {
                0
            } else {
                unsafe { (*spec.ext).ndims }
            };
            let paths = if nsources > 0 && (pg_list_len(p1.chain_or_operators)? as i32) > ndims {
                unsafe { super::misc::sift_agg_numeric_paths(spec_ptr) }
            } else {
                ptr::null_mut()
            };
            a.flag_b = !paths.is_null();
            if !paths.is_null() && (a.i32_a & EXEC_FLAG_EXPLAIN_ONLY) == 0 {
                let mut pa = CoreAArgs::default();
                pa.w[0] = 5;
                pa.s[0] = 0;
                pa.s[1] = 5;
                pa.p[0] = st;
                pa.p[1] = paths;
                ca_op(35, &mut pa)?;
                if !pa.b[0] {
                    let _ = ca_call_b(35, 6, 0, st, ptr::null_mut(), true, false)?;
                    a.flag_a = true;
                    return Ok(());
                }
            }
            let mut ma = CoreAArgs::default();
            ma.w[0] = 6;
            ma.s[0] = 1;
            ma.p[0] = st;
            ma.p[1] = a.ptr_a;
            ma.s[1] = a.i32_a;
            ca_op(35, &mut ma)?;
            let gucs = pg_gucs()?;
            let rchk = super::ca_call_b(35, 9, 8, st, ptr::null_mut(), gucs.b[4], false)?;
            if !rchk.b[1] {
                let mut ra = CoreAArgs::default();
                ra.w[0] = 6;
                ra.s[0] = 1;
                ra.b[0] = true;
                ra.p[0] = st;
                ra.s[1] = a.i32_a;
                ca_op(35, &mut ra)?;
            }
            for k in 0..nsources {
                let sa = super::ca_call_b(35, 4, k, st, a.ptr_a, true, false)?;
                if sa.b[2] {
                    let sspec = crate::plan::node::snapshot::source_keys(st, k)?;
                    exec_rebind_vqual_res(sspec.spec.cast::<CSiftAggSpec>(), query_cxt)?;
                }
            }
            if !paths.is_null() && (a.i32_a & EXEC_FLAG_EXPLAIN_ONLY) != 0 && spec.ext.is_null() {
                let _ = ca_call_b(35, 6, 0, st, ptr::null_mut(), true, false)?;
            }
            Ok(())
        }
        4 => {
            let snap = crate::plan::node::snapshot::aggregate(st)?;
            let spec = unsafe { &*snap.spec.cast::<CSiftAggSpec>() };
            if a.flag_b {
                let mut ba = CoreAArgs::default();
                ba.w[0] = 6;
                ba.s[0] = 3;
                ba.b[0] = spec.par_strategy != 0;
                ba.p[0] = st;
                ba.p[1] = a.ptr_a;
                return ca_op(35, &mut ba);
            }
            let piped = !spec.ext.is_null()
                && unsafe {
                    (*spec.ext).ndims > 0 || (*spec.ext).unnest || (*spec.ext).series.step != 0
                };
            if piped {
                let ext = unsafe { &*spec.ext };
                let gucs = pg_gucs()?;
                let n0 = crate::plan::node::snapshot::scan_node(st)?;
                let p1 = crate::plan::node::snapshot::plan_details(n0.plan)?;
                let leader_reads = !(gucs.b[3] && snap.parallel_aware && spec.par_strategy != 0);
                let mut children = [ptr::null_mut::<c_void>(); SIFT_STAR_MAX_DIMS];
                let mut cps = n0.children;
                for d in 0..(ext.ndims.max(0) as usize) {
                    if d >= SIFT_STAR_MAX_DIMS {
                        return Err(SiftError::invariant(
                            "a star join has more dimensions than the planner allows",
                        ));
                    }
                    if leader_reads {
                        let pl = pg_list_nth(p1.chain_or_operators, d)?;
                        let mut ia = CoreAArgs::default();
                        ia.w[0] = 3;
                        ia.p[0] = st;
                        ia.p[1] = a.ptr_a;
                        ia.p[2] = pl;
                        ia.s[0] = a.i32_a;
                        ia.b[0] = (a.i32_a & EXEC_FLAG_EXPLAIN_ONLY) == 0 && ext.dim[d].probed;
                        ca_op(35, &mut ia)?;
                        children[d] = ia.p[3];
                        cps = pg_lappend(cps, children[d])?;
                    }
                }
                if leader_reads {
                    let mut sc = CoreAArgs::default();
                    sc.w[0] = 4;
                    sc.b[4] = true;
                    sc.p[0] = st;
                    sc.p[1] = cps;
                    ca_op(25, &mut sc)?;
                }
                let empty_first = leader_reads && ext.empty_reads == SAGG_EMPTY_FIRST;
                let _ = super::ca_call3_b(
                    35,
                    6,
                    2,
                    0,
                    empty_first,
                    st,
                    a.ptr_a,
                    children.as_mut_ptr().cast(),
                )?;
                crate::plan::node::snapshot::star_budget(st, snap.budget)?;
            }
            let path_avgs = if snap.fallback.is_null() && snap.sources > 0 {
                unsafe { sift_agg_spec_path_avgs(snap.spec.cast()) }
            } else {
                0
            };
            let mut sp = CoreAArgs::default();
            sp.w[0] = 9;
            sp.s[0] = 9;
            sp.p[0] = st;
            sp.s[1] = path_avgs;
            ca_op(35, &mut sp)?;
            let n0 = crate::plan::node::snapshot::scan_node(st)?;
            a.flag_a = !a.flag_a && (n0.outside_probe || spec.par_strategy != 0);
            Ok(())
        }
        5 => {
            let fa = super::ca_call(35, 9, 10, st, ptr::null_mut())?;
            if fa.b[0] {
                a.flag_a = false;
                a.u32_a = 0;
                return Ok(());
            }
            let _spec = unsafe { &*fa.p[1].cast::<CSiftAggSpec>() };
            let nsources = fa.s[1];
            let mut arm_ok = false;
            let mut raise_mask = 0u32;
            if nsources > 0 {
                let ao = crate::plan::node::snapshot::fuse_check(st)?;
                arm_ok = ao.valid;
                raise_mask = ao.mask;
            }
            let gucs = pg_gucs()?;
            let mut ok = unsafe {
                exec_fusable_spec(
                    fa.p[1].cast(),
                    gucs.b[3],
                    nsources,
                    arm_ok,
                    fa.b[1],
                    fa.b[2],
                )
            };
            if ok && !fa.b[3] {
                ok = false;
            }
            a.flag_a = ok;
            a.u32_a = raise_mask;
            Ok(())
        }
        6 => {
            let snap = crate::plan::node::snapshot::aggregate(st)?;
            let spec = unsafe { &*snap.spec.cast::<CSiftAggSpec>() };
            let quals = pg_list_make2(spec.indexqual, spec.jsonqual)?;
            let mut nt = CoreAArgs::default();
            nt.w[0] = 2;
            nt.b[3] = true;
            nt.p[0] = quals;
            ca_op(21, &mut nt)?;
            let text_ptr = nt.p[3].cast::<c_char>();
            let text_len = unsafe { CStr::from_ptr(text_ptr) }.to_bytes().len();
            let sig = unsafe { sift_host_hash_bytes_ext(text_ptr.cast::<u8>(), text_len, 0) };
            pg_list_free(quals)?;
            pg_free(text_ptr.cast());
            let ps = crate::plan::node::snapshot::parts_signature(st)?;
            let parts_sig = if spec.nparts > 0 { ps.signature } else { 0 };
            let cp = super::ca_call_b(35, 8, 6, st, a.ptr_a, false, true)?;
            let mut ra = CoreAArgs::default();
            ra.w[0] = 9;
            ra.s[0] = 11;
            ra.p[0] = st;
            ra.p[1] = a.ptr_a;
            ra.u[0] = parts_sig;
            ra.u[1] = sig;
            ra.w[1] = a.u32_a;
            ra.s[1] = a.i32_a;
            ra.b[0] = !cp.b[0];
            ca_op(35, &mut ra)?;
            let mut ad = CoreAArgs::default();
            ad.w[0] = 6;
            ad.s[0] = 5;
            ad.p[0] = st;
            ad.p[1] = a.ptr_a;
            ca_op(35, &mut ad)
        }
        7 => bind_params_local(st),
        8 => {
            let pa = super::ca_call(18, 1, 0, ptr::null_mut(), ptr::null_mut())?;
            a.flag_a = pa.b[0];
            a.i64_a = pa.i[0];
            Ok(())
        }
        9 => {
            let mut pa = CoreAArgs::default();
            pa.w[0] = 1;
            pa.b[1] = true;
            pa.i[0] = a.i64_a;
            ca_op(18, &mut pa)
        }
        10 => {
            let info = crate::plan::node::snapshot::runtime_keys(st)?;
            let old = unsafe { sift_r3_mcxt_switch(info.query_context.cast::<HostMemCtx>()) };
            a.ptr_b = old.cast();
            bind_params_local(st)?;
            crate::plan::node::snapshot::enter_sources(st, a.ptr_a)?;
            let snap = crate::plan::node::snapshot::aggregate(st)?;
            if snap.path_avgs != 0 {
                let ok = crate::plan::node::snapshot::path_avgs(st, a.ptr_a)?;
                if !ok.valid {
                    let _ = ca_call_b(35, 8, 5, st, ptr::null_mut(), true, false)?;
                    let _ = ca_call_b(35, 6, 0, st, ptr::null_mut(), true, false)?;
                    a.flag_a = true;
                    return Ok(());
                }
            }
            let rcx = pg_mcxt_create(0, info.query_context, c"sift agg run")?;
            let gcx = pg_mcxt_create(0, rcx, c"sift agg groups")?;
            let mut sr = CoreAArgs::default();
            sr.w[0] = 9;
            sr.s[0] = 12;
            sr.p[0] = st;
            sr.p[1] = rcx;
            sr.p[2] = gcx;
            ca_op(35, &mut sr)?;
            unsafe { sift_r3_mcxt_switch(rcx.cast::<HostMemCtx>()) };
            let spec = unsafe { &*snap.spec.cast::<CSiftAggSpec>() };
            a.flag_b = spec.rows;
            if !spec.rows && snap.owned {
                let la = crate::plan::node::snapshot::fuse_lead(st, a.ptr_a)?;
                a.ptr_c = la.lead;
            }
            Ok(())
        }
        11 => {
            let snap = crate::plan::node::snapshot::aggregate(st)?;
            let spec = unsafe { &mut *snap.spec.cast::<CSiftAggSpec>() };
            if !a.flag_a {
                let oa = crate::plan::node::snapshot::row_limits(st)?;
                a.i64_a = oa.offset;
                a.i32_a = spec.nparts;
                a.i32_b = snap.sources;
                if !spec.topk_count.is_null() {
                    spec.topk = oa.count;
                }
            } else {
                spec.skip_rows = a.u64_a;
                crate::plan::node::snapshot::new_rows(st)?;
                if spec.naggs > 0 {
                    let _ = ca_call_b(35, 6, 9, st, ptr::null_mut(), true, false)?;
                }
                if agg_parallel(st, snap.parallel)? {
                    let _ = ca_call_b(35, 6, 9, st, ptr::null_mut(), false, true)?;
                }
            }
            Ok(())
        }
        12 => {
            let snap = crate::plan::node::snapshot::aggregate(st)?;
            let rm = crate::plan::node::snapshot::run_state(st)?;
            unsafe { sift_agg_rows_source(rm.rows.cast(), a.i32_a as u32) };
            let mut kc = CoreAArgs::default();
            kc.w[0] = 9;
            kc.s[0] = 13;
            kc.p[0] = st;
            kc.p[1] = a.ptr_a;
            kc.s[1] = a.i32_a;
            ca_op(35, &mut kc)?;
            if !agg_parallel(st, snap.parallel)? {
                let star = snap.star;
                if star.is_null() {
                    let mut sc = CoreAArgs::default();
                    sc.w[0] = 5;
                    sc.s[0] = a.i32_a;
                    sc.s[1] = 0;
                    sc.p[0] = st;
                    sc.p[1] = a.ptr_a;
                    ca_op(35, &mut sc)?;
                } else {
                    let mut pass = 0u32;
                    loop {
                        let mut so = CoreAArgs::default();
                        so.w[0] = 7;
                        so.s[0] = 0;
                        so.w[1] = pass;
                        so.p[0] = st;
                        ca_op(35, &mut so)?;
                        pass += 1;
                        if so.s[1] == SSO_DONE {
                            break;
                        }
                        let cur = unsafe { sift_r3_mcxt_current() };
                        let pass_cx = pg_mcxt_create(0, cur.cast(), c"sift agg star pass")?;
                        let old = unsafe { sift_r3_mcxt_switch(pass_cx.cast::<HostMemCtx>()) };
                        let pres: Result<(), SiftError> = (|| {
                            if so.s[1] == SSO_SCAN {
                                let op = crate::plan::node::snapshot::star_budget(st, snap.budget)?;
                                let _ = ca_call_b(
                                    35,
                                    7,
                                    1,
                                    st,
                                    a.ptr_a,
                                    pass == 1 && op.one_pass,
                                    false,
                                )?;
                                let mut sc = CoreAArgs::default();
                                sc.w[0] = 5;
                                sc.s[0] = a.i32_a;
                                sc.s[1] = 0;
                                sc.p[0] = st;
                                sc.p[1] = a.ptr_a;
                                sc.p[2] = star;
                                ca_op(35, &mut sc)?;
                            }
                            Ok(())
                        })();
                        unsafe {
                            sift_r3_mcxt_switch(old);
                            sift_r3_mcxt_delete(pass_cx.cast::<HostMemCtx>());
                        }
                        pres?;
                    }
                    let _ = ca_call_b(35, 7, 2, st, ptr::null_mut(), true, false)?;
                }
            }
            if kc.b[0] {
                let mut fb = CoreAArgs::default();
                fb.w[0] = 5;
                fb.s[0] = a.i32_a;
                fb.s[1] = 1;
                fb.p[0] = st;
                ca_op(35, &mut fb)?;
            }
            Ok(())
        }
        13 => {
            let rf = crate::plan::node::snapshot::fetch_state(st)?;
            let mut rs = CoreAArgs::default();
            rs.w[0] = 8;
            rs.s[0] = 8;
            rs.p[0] = st;
            rs.i[0] = a.i64_a - (rf.skipped as i64);
            ca_op(35, &mut rs)?;
            if !rf.group.is_null() {
                let spec = unsafe { &*rf.spec.cast::<CSiftAggSpec>() };
                let gcx = rf.context;
                let naggs = spec.naggs.max(0) as usize;
                let totals = pg_alloc_cx(gcx, naggs * size_of::<usize>(), 8, false)?;
                let tnull = pg_alloc_cx(gcx, naggs * size_of::<bool>(), 1, false)?;
                unsafe { sift_agg_group_finish(rf.group.cast()) };
                if !unsafe { sift_agg_group_next(rf.group.cast(), totals.cast(), tnull.cast()) } {
                    return Err(SiftError::invariant(
                        "the aggregates of the whole set of a row Top-N have no row",
                    ));
                }
                let mut stt = CoreAArgs::default();
                stt.w[0] = 9;
                stt.s[0] = 15;
                stt.p[0] = st;
                stt.p[1] = totals;
                stt.p[2] = tnull;
                ca_op(35, &mut stt)?;
            }
            if rf.fetch {
                crate::plan::node::snapshot::new_batch(st, a.ptr_a)?;
            }
            Ok(())
        }
        14..=19 => crate::plan::fuse::cohort::exec_host_fuse(op, a),
        20 => {
            if !a.flag_a {
                crate::plan::node::snapshot::order_sweep(st, a.ptr_a)?;
                let snap = crate::plan::node::snapshot::aggregate(st)?;
                if snap.sweep.is_null() {
                    crate::plan::node::snapshot::scan(st, a.ptr_a)?;
                }
            } else {
                let snap = crate::plan::node::snapshot::aggregate(st)?;
                let spec = unsafe { &*snap.spec.cast::<CSiftAggSpec>() };
                if spec.topk > 0 {
                    let _ = ca_call_b(35, 7, 3, st, ptr::null_mut(), true, false)?;
                }
            }
            Ok(())
        }
        22 => {
            let n0 = crate::plan::node::snapshot::scan_node(st)?;
            let snap = crate::plan::node::snapshot::aggregate(st)?;
            if !a.flag_a {
                sift_batch_unregister(n0.estate, st);
                if !snap.parallel.is_null() {
                    crate::plan::node::snapshot::parallel_summary(st, a.ptr_a)?;
                }
                let rm = crate::plan::node::snapshot::run_state(st)?;
                if !rm.group.is_null() {
                    let mut sb = 0u64;
                    unsafe {
                        crate::hooks::sift_agg_group_spill_stats(
                            rm.group.cast(),
                            &mut a.u64_a,
                            &mut sb,
                        );
                    }
                }
                if !snap.star.is_null() {
                    let sc = crate::plan::node::snapshot::star_counts(st)?;
                    a.u32_a = sc.passes;
                    a.u32_b = sc.shared;
                }
            } else {
                let peak = agg_run_end(st)?;
                sift_mem_release_os(peak);
                let m = crate::plan::node::snapshot::runtime_keys(st)?;
                if !m.context.is_null() {
                    unsafe { sift_r3_mcxt_delete(m.context.cast::<HostMemCtx>()) };
                    crate::plan::node::snapshot::set_keys_context(st, ptr::null_mut())?;
                }
                let _ = ca_call_b(35, 8, 5, st, ptr::null_mut(), true, false)?;
                if !snap.pg_fallback.is_null() {
                    let _ = ca_call_b(35, 7, 8, st, snap.pg_fallback, false, true)?;
                }
                for i in 0..pg_list_len(n0.children)? {
                    let _ = ca_call_b(35, 7, 8, st, pg_list_nth(n0.children, i)?, false, true)?;
                }
                for k in 0..snap.sources {
                    let mut cl = CoreAArgs::default();
                    cl.w[0] = 5;
                    cl.s[0] = k;
                    cl.s[1] = 2;
                    cl.p[0] = st;
                    ca_op(35, &mut cl)?;
                }
            }
            Ok(())
        }
        23 => {
            let mut sa = CoreAArgs::default();
            sa.w[0] = 2;
            sa.p[0] = a.ptr_a;
            ca_op(18, &mut sa)
        }
        24 => {
            let _ = agg_run_end(st)?;
            let snap = crate::plan::node::snapshot::aggregate(st)?;
            if !snap.star.is_null() {
                let _ = ca_call_b(35, 8, 4, st, ptr::null_mut(), true, false)?;
            }
            if !snap.pg_fallback.is_null() {
                let _ = ca_call_b(35, 7, 8, st, ptr::null_mut(), true, false)?;
            }
            exec_reset_res(snap.spec.cast::<CSiftAggSpec>())?;
            crate::plan::node::snapshot::reset_run(st)?;
            let mut cr = CoreAArgs::default();
            cr.w[0] = 9;
            cr.s[0] = 0;
            cr.p[0] = st;
            ca_op(32, &mut cr)
        }
        25 => {
            bind_params_local(st)?;
            let snap = crate::plan::node::snapshot::aggregate(st)?;
            if snap.path_avgs != 0 {
                let n0 = crate::plan::node::snapshot::scan_node(st)?;
                let ok = crate::plan::node::snapshot::path_avgs(st, n0.estate)?;
                let _ = ca_call_b(35, 8, 2, st, ptr::null_mut(), !ok.valid, false)?;
            }
            let es = crate::plan::node::snapshot::parallel_estimate(st, a.ptr_a)?;
            a.u64_a = es.bytes;
            Ok(())
        }
        _ => Ok(()),
    }
}
