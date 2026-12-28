use super::misc::{exec_begin_res, exec_rebind_vqual_res, exec_reset_res};
use super::{
    SIFT_STAR_MAX_DIMS, SSO_SCAN, pg_alloc_cx, pg_free, pg_gucs, pg_lappend, pg_list_free,
    pg_list_len, pg_list_make2, pg_list_nth, pg_mcxt_create,
};
use crate::abi::consts::EXEC_FLAG_EXPLAIN_ONLY;
use crate::c::{sift_host_hash_bytes_ext, sift_host_limit_get};
use crate::hooks::{sift_agg_rows_end, sift_agg_rows_source};
use crate::hooks::{
    sift_agg_spec_path_avgs, sift_agg_topk_run_end, sift_cache_cx_bytes, sift_mem_release_os,
};
use crate::plan::consts::{SAGG_EMPTY_FIRST, SSO_DONE_INT as SSO_DONE};
use crate::plan::group::node::{sift_agg_group_finish, sift_agg_group_free, sift_agg_group_next};
use crate::plan::join::batch_pipe::sift_batch_unregister;
use crate::plan::node::ca::{self, Request};
use crate::plan::node::driver::{CExecArgs, exec_fusable_spec};
use core::ffi::{CStr, c_char};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_agg_vexpr::exec::effective_group_topk;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::externs::{
    sift_cpg_mcxt_current as sift_r3_mcxt_current, sift_cpg_mcxt_switch as sift_r3_mcxt_switch,
    sift_r3_mcxt_delete, sift_r3_mcxt_reset,
};
use sift_pg_agg_abi::group::CSiftAggGroup;
pub fn agg_parallel(
    st: *mut sift_abi::PgNode,
    par: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    if par.is_null() {
        return Ok(false);
    }
    let a = crate::plan::node::snapshot::parallel_attached(st)?;
    Ok(a.attached)
}
fn agg_run_end(st: *mut sift_abi::PgNode) -> Result<usize, SiftError> {
    unsafe {
        let a = crate::plan::node::snapshot::run_state(st)?;
        if !a.parallel.is_null() {
            ca::End {
                arg0: st,
                flag0: true,
                ..Default::default()
            }
            .execute()?;
        }
        if !a.topk.is_null() {
            sift_agg_topk_run_end(a.topk);
        }
        if !a.rows.is_null() {
            sift_agg_rows_end(a.rows);
        }
        if !a.order.is_null() {
            ca::End {
                arg0: st,
                flag1: true,
                ..Default::default()
            }
            .execute()?;
        }
        if !a.batch.is_null() {
            crate::plan::node::snapshot::end_batch(st)?;
        }
        for k in 0..(a.sources.max(0)) {
            let mut f = ca::Fetch::default();
            f.index0 = k;
            f.flag0 = true;
            f.arg0 = st;
            f.execute()?;
        }
        crate::plan::node::snapshot::end_gpu(st)?;
        if !a.group.is_null() {
            sift_agg_group_free(a.group.cast::<CSiftAggGroup>());
        }
        let m = crate::plan::node::snapshot::take_contexts(st)?;
        let (gcx, rcx, mut peak) = (m.group, m.run, 0usize);
        if !gcx.is_null() {
            peak += sift_cache_cx_bytes(gcx.cast::<HostMemCtx>());
            sift_r3_mcxt_delete(gcx.cast::<HostMemCtx>());
        }
        if !rcx.is_null() {
            peak += sift_cache_cx_bytes(rcx.cast::<HostMemCtx>());
            sift_r3_mcxt_delete(rcx.cast::<HostMemCtx>());
        }
        Ok(peak)
    }
}
fn bind_params_local(st: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    unsafe {
        let m = crate::plan::node::snapshot::runtime_keys(st)?;
        if !m.context.is_null() {
            sift_r3_mcxt_reset(m.context.cast::<HostMemCtx>());
        }
        let spec = &mut *m.spec.cast::<CSiftAggSpec>();
        if !spec.rows && !spec.topk_count.is_null() {
            let ka = crate::plan::node::snapshot::row_limits(st)?;
            let max_k = sift_host_limit_get(c"agg_topk_k".as_ptr(), 1024) as u32;
            spec.topk = effective_group_topk(spec.par_strategy, ka.count, max_k);
        }
        let mut rtkeys_cx = m.context;
        for k in 0..(m.sources.max(0)) {
            let ra = crate::plan::node::snapshot::source_keys(st, k)?;
            if ra.count > 0 {
                if rtkeys_cx.is_null() {
                    rtkeys_cx =
                        pg_mcxt_create(0, m.query_context.cast(), c"sift agg rtkeys")?.cast();
                    crate::plan::node::snapshot::set_keys_context(st, rtkeys_cx)?;
                }
                let old = sift_r3_mcxt_switch(rtkeys_cx.cast::<HostMemCtx>());
                let mut ev = ca::Runtime::default();
                ev.flag1 = true;
                ev.arg0 = st;
                ev.index0 = k;
                let eres = ev.execute();
                sift_r3_mcxt_switch(old);
                eres?;
            }
            ca::Runtime {
                index0: k,
                arg0: st,
                ..Default::default()
            }
            .execute()?;
        }
        Ok(())
    }
}
pub fn exec_begin_init(a: &mut CExecArgs) -> Result<(), SiftError> {
    let st = a.st;
    let gucs = pg_gucs()?;
    let mut b = ca::Init::default();
    b.arg0 = st.cast();
    b.arg1 = a.ptr_a.cast();
    b.index0 = a.i32_a;
    b.value0 = gucs.value0;
    b.value1 = gucs.value3;
    b.value2 = gucs.value4;
    b.execute()?;
    let spec = b.arg2.cast::<CSiftAggSpec>();
    exec_begin_res(spec, st.cast())?;
    a.ptr_b = spec.cast();
    Ok(())
}
pub fn exec_run_prep(a: &mut CExecArgs) -> Result<(), SiftError> {
    unsafe {
        let st = a.st;
        let info = crate::plan::node::snapshot::runtime_keys(st.cast())?;
        let old = sift_r3_mcxt_switch(info.query_context.cast::<HostMemCtx>());
        a.ptr_b = old.cast();
        bind_params_local(st.cast())?;
        crate::plan::node::snapshot::enter_sources(st.cast(), a.ptr_a.cast())?;
        let snap = crate::plan::node::snapshot::aggregate(st.cast())?;
        if snap.path_avgs != 0 {
            let ok = crate::plan::node::snapshot::path_avgs(st.cast(), a.ptr_a.cast())?;
            if !ok.valid {
                ca::Parallel {
                    oid0: 8,
                    index0: 5,
                    arg0: st.cast(),
                    flag0: true,
                    ..Default::default()
                }
                .execute()?;
                ca::Enter {
                    arg0: st.cast(),
                    flag0: true,
                    ..Default::default()
                }
                .execute()?;
                a.flag_a = true;
                return Ok(());
            }
        }
        let rcx = pg_mcxt_create(0, info.query_context.cast(), c"sift agg run")?;
        let gcx = pg_mcxt_create(0, rcx, c"sift agg groups")?;
        let mut sr = ca::Ran::default();
        sr.arg0 = st.cast();
        sr.arg1 = rcx.cast();
        sr.arg2 = gcx.cast();
        sr.execute()?;
        sift_r3_mcxt_switch(rcx);
        let spec = &*snap.spec.cast::<CSiftAggSpec>();
        a.flag_b = spec.rows;
        if !spec.rows && snap.owned {
            let la = crate::plan::node::snapshot::fuse_lead(st.cast(), a.ptr_a.cast())?;
            a.ptr_c = la.lead.cast();
        }
        Ok(())
    }
}
pub fn exec_run_rows_init(a: &mut CExecArgs) -> Result<(), SiftError> {
    unsafe {
        let st = a.st;
        let snap = crate::plan::node::snapshot::aggregate(st.cast())?;
        let spec = &mut *snap.spec.cast::<CSiftAggSpec>();
        if !a.flag_a {
            let oa = crate::plan::node::snapshot::row_limits(st.cast())?;
            a.i64_a = oa.offset;
            a.i32_a = spec.nparts;
            a.i32_b = snap.sources;
            if !spec.topk_count.is_null() {
                spec.topk = oa.count;
            }
        } else {
            spec.skip_rows = a.u64_a;
            crate::plan::node::snapshot::new_rows(st.cast())?;
            initialize_rows(st.cast(), spec.naggs > 0, snap.parallel)?;
        }
        Ok(())
    }
}
pub fn exec_run_rows_source(a: &mut CExecArgs) -> Result<(), SiftError> {
    unsafe {
        let st = a.st;
        let snap = crate::plan::node::snapshot::aggregate(st.cast())?;
        let rm = crate::plan::node::snapshot::run_state(st.cast())?;
        sift_agg_rows_source(rm.rows, a.i32_a as u32);
        let mut kc = ca::KeepCtx::default();
        kc.arg0 = st.cast();
        kc.arg1 = a.ptr_a.cast();
        kc.index1 = a.i32_a;
        kc.execute()?;
        if !agg_parallel(st.cast(), snap.parallel)? {
            let star = snap.star;
            if star.is_null() {
                let mut sc = ca::ScanRows::default();
                sc.index0 = a.i32_a;
                sc.arg0 = st.cast();
                sc.arg1 = a.ptr_a.cast();
                sc.execute()?;
            } else {
                let mut pass = 0u32;
                loop {
                    let mut so = ca::StarOpen::default();
                    so.oid1 = pass;
                    so.arg0 = st.cast();
                    so.execute()?;
                    pass += 1;
                    if so.index1 == SSO_DONE {
                        break;
                    }
                    let cur = sift_r3_mcxt_current();
                    let pass_cx = pg_mcxt_create(0, cur, c"sift agg star pass")?;
                    let old = sift_r3_mcxt_switch(pass_cx);
                    let pres: Result<(), SiftError> = (|| {
                        if so.index1 == SSO_SCAN {
                            let op =
                                crate::plan::node::snapshot::star_budget(st.cast(), snap.budget)?;
                            ca::BindStar {
                                arg0: st.cast(),
                                arg1: a.ptr_a.cast(),
                                flag0: pass == 1 && op.one_pass,
                                ..Default::default()
                            }
                            .execute()?;
                            let mut sc = ca::ScanRows::default();
                            sc.index0 = a.i32_a;
                            sc.arg0 = st.cast();
                            sc.arg1 = a.ptr_a.cast();
                            sc.arg2 = star;
                            sc.execute()?;
                        }
                        Ok(())
                    })();
                    sift_r3_mcxt_switch(old);
                    sift_r3_mcxt_delete(pass_cx);
                    pres?;
                }
                ca::Finish {
                    arg0: st.cast(),
                    flag0: true,
                    ..Default::default()
                }
                .execute()?;
            }
        }
        if kc.flag0 {
            let mut fb = ca::Fetch::default();
            fb.index0 = a.i32_a;
            fb.arg0 = st.cast();
            fb.execute()?;
        }
        Ok(())
    }
}
pub fn exec_run_rows_finish(a: &mut CExecArgs) -> Result<(), SiftError> {
    unsafe {
        let st = a.st;
        let rf = crate::plan::node::snapshot::fetch_state(st.cast())?;
        let mut rs = ca::Parallel::default();
        rs.oid0 = 8;
        rs.index0 = 8;
        rs.arg0 = st.cast();
        rs.number0 = a.i64_a - (rf.skipped as i64);
        rs.execute()?;
        if !rf.group.is_null() {
            let spec = &*rf.spec.cast::<CSiftAggSpec>();
            let gcx = rf.context;
            let naggs = spec.naggs.max(0) as usize;
            let totals = pg_alloc_cx(gcx.cast(), naggs * size_of::<usize>(), 8, false)?;
            let tnull = pg_alloc_cx(gcx.cast(), naggs * size_of::<bool>(), 1, false)?;
            sift_agg_group_finish(rf.group.cast());
            if !sift_agg_group_next(rf.group.cast(), totals.cast(), tnull.cast()) {
                return Err(SiftError::invariant(
                    "the aggregates of the whole set of a row Top-N have no row",
                ));
            }
            let mut stt = ca::Totals::default();
            stt.arg0 = st.cast();
            stt.arg1 = totals.cast();
            stt.arg2 = tnull.cast();
            stt.execute()?;
        }
        if rf.fetch {
            crate::plan::node::snapshot::new_batch(st.cast(), a.ptr_a.cast())?;
        }
        Ok(())
    }
}
pub fn exec_fused_info(a: &mut CExecArgs) -> Result<(), SiftError> {
    crate::plan::fuse::cohort::fused_info(a)
}
pub fn exec_fused_try_arm(a: &mut CExecArgs) -> Result<(), SiftError> {
    crate::plan::fuse::cohort::fused_try_arm(a)
}
pub fn exec_fused_apply_keep(a: &mut CExecArgs) -> Result<(), SiftError> {
    crate::plan::fuse::cohort::fused_apply_keep(a)
}
pub fn exec_fused_run_alone(a: &mut CExecArgs) -> Result<(), SiftError> {
    crate::plan::fuse::cohort::fused_run_alone(a)
}
pub fn exec_fused_unnest(a: &mut CExecArgs) -> Result<(), SiftError> {
    crate::plan::fuse::cohort::fused_unnest(a)
}
pub fn exec_fused_scan_passes(a: &mut CExecArgs) -> Result<(), SiftError> {
    crate::plan::fuse::cohort::fused_scan_passes(a)
}
pub fn exec_begin_sources(a: &mut CExecArgs) -> Result<(), SiftError> {
    unsafe {
        let st = a.st;
        let nsources = a.i32_b;
        let mut sa = ca::Sources::default();
        sa.arg0 = st.cast();
        sa.index1 = nsources;
        sa.execute()?;
        let spec = &*sa.arg1.cast::<CSiftAggSpec>();
        for k in 0..(nsources.max(0) as usize) {
            let oid = if spec.nparts > 0 {
                *spec.part_index.add(k)
            } else {
                spec.relid
            };
            let is_tbl = if spec.nparts > 0 {
                *spec.part_is_table.add(k)
            } else {
                spec.is_table
            };
            let mut oa = ca::Source::default();
            oa.arg0 = st.cast();
            oa.index0 = k as i32;
            oa.oid1 = oid;
            oa.flag0 = is_tbl;
            oa.execute()?;
        }
        let n0 = crate::plan::node::snapshot::scan_node(st.cast())?;
        if (a.i32_a & EXEC_FLAG_EXPLAIN_ONLY) == 0 {
            if n0.outside_probe || spec.par_strategy != 0 {
                crate::plan::node::snapshot::enter_sources(st.cast(), a.ptr_a.cast())?;
            }
        } else {
            crate::plan::node::snapshot::mark_entered(st.cast())?;
        }
        Ok(())
    }
}
pub fn exec_run_single_and_topk(a: &mut CExecArgs) -> Result<(), SiftError> {
    unsafe {
        let st = a.st;
        if !a.flag_a {
            crate::plan::node::snapshot::order_sweep(st.cast(), a.ptr_a.cast())?;
            let snap = crate::plan::node::snapshot::aggregate(st.cast())?;
            if snap.sweep.is_null() {
                crate::plan::node::snapshot::scan(st.cast(), a.ptr_a.cast())?;
            }
        } else {
            let snap = crate::plan::node::snapshot::aggregate(st.cast())?;
            let spec = &*snap.spec.cast::<CSiftAggSpec>();
            if spec.topk > 0 {
                ca::Topk {
                    arg0: st.cast(),
                    flag0: true,
                    ..Default::default()
                }
                .execute()?;
            }
        }
        Ok(())
    }
}
pub fn exec_end_stats_and_teardown(a: &mut CExecArgs) -> Result<(), SiftError> {
    unsafe {
        let st = a.st;
        let n0 = crate::plan::node::snapshot::scan_node(st.cast())?;
        let snap = crate::plan::node::snapshot::aggregate(st.cast())?;
        if !a.flag_a {
            sift_batch_unregister(n0.estate.cast(), st.cast());
            if !snap.parallel.is_null() {
                crate::plan::node::snapshot::parallel_summary(st.cast(), a.ptr_a.cast())?;
            }
            let rm = crate::plan::node::snapshot::run_state(st.cast())?;
            if !rm.group.is_null() {
                let mut sb = 0u64;
                crate::hooks::sift_agg_group_spill_stats(
                    rm.group.cast_const().cast(),
                    &mut a.u64_a,
                    &mut sb,
                );
            }
            if !snap.star.is_null() {
                let sc = crate::plan::node::snapshot::star_counts(st.cast())?;
                a.u32_a = sc.passes;
                a.u32_b = sc.shared;
            }
        } else {
            let peak = agg_run_end(st.cast())?;
            sift_mem_release_os(peak);
            let m = crate::plan::node::snapshot::runtime_keys(st.cast())?;
            if !m.context.is_null() {
                sift_r3_mcxt_delete(m.context.cast::<HostMemCtx>());
                crate::plan::node::snapshot::set_keys_context(st.cast(), ptr::null_mut())?;
            }
            ca::Parallel {
                oid0: 8,
                index0: 5,
                arg0: st.cast(),
                flag0: true,
                ..Default::default()
            }
            .execute()?;
            if !snap.pg_fallback.is_null() {
                ca::RescanNode {
                    arg0: st.cast(),
                    arg1: snap.pg_fallback,
                    flag1: true,
                    ..Default::default()
                }
                .execute()?;
            }
            for i in 0..pg_list_len(n0.children.cast())? {
                ca::RescanNode {
                    arg0: st.cast(),
                    arg1: pg_list_nth(n0.children.cast(), i)?,
                    flag1: true,
                    ..Default::default()
                }
                .execute()?;
            }
            for k in 0..snap.sources {
                let mut cl = ca::Close::default();
                cl.index0 = k;
                cl.arg0 = st.cast();
                cl.execute()?;
            }
        }
        Ok(())
    }
}
pub fn exec_end_apply_stats(a: &mut CExecArgs) -> Result<(), SiftError> {
    let mut sa = ca::Stats::default();
    sa.arg0 = a.ptr_a.cast();
    sa.execute()
}
pub fn exec_rescan(a: &mut CExecArgs) -> Result<(), SiftError> {
    let st = a.st;
    let _ = agg_run_end(st.cast())?;
    let snap = crate::plan::node::snapshot::aggregate(st.cast())?;
    if !snap.star.is_null() {
        ca::Parallel {
            oid0: 8,
            index0: 4,
            arg0: st.cast(),
            flag0: true,
            ..Default::default()
        }
        .execute()?;
    }
    if !snap.pg_fallback.is_null() {
        ca::RescanNode {
            arg0: st.cast(),
            flag0: true,
            ..Default::default()
        }
        .execute()?;
    }
    exec_reset_res(snap.spec.cast::<CSiftAggSpec>())?;
    crate::plan::node::snapshot::reset_run(st.cast())?;
    let mut cr = ca::Rescan::default();
    cr.index0 = 0;
    cr.arg0 = st.cast();
    cr.execute()
}
pub fn exec_par_estimate(a: &mut CExecArgs) -> Result<(), SiftError> {
    let st = a.st;
    bind_params_local(st.cast())?;
    let snap = crate::plan::node::snapshot::aggregate(st.cast())?;
    if snap.path_avgs != 0 {
        let n0 = crate::plan::node::snapshot::scan_node(st.cast())?;
        let ok = crate::plan::node::snapshot::path_avgs(st.cast(), n0.estate)?;
        ca::Parallel {
            oid0: 8,
            index0: 2,
            arg0: st.cast(),
            flag0: !ok.valid,
            ..Default::default()
        }
        .execute()?;
    }
    let es = crate::plan::node::snapshot::parallel_estimate(st.cast(), a.ptr_a.cast())?;
    a.u64_a = es.bytes;
    Ok(())
}
pub fn exec_begin_after_formats(a: &mut CExecArgs) -> Result<(), SiftError> {
    unsafe {
        let st = a.st;
        let info = crate::plan::node::snapshot::runtime_keys(st.cast())?;
        let spec_ptr = info.spec.cast::<CSiftAggSpec>();
        let spec = &*spec_ptr;
        let (nsources, query_cxt) = (info.sources, info.query_context);
        let n0 = crate::plan::node::snapshot::scan_node(st.cast())?;
        let p1 = crate::plan::node::snapshot::plan_details(n0.plan)?;
        let ndims = if spec.ext.is_null() {
            0
        } else {
            (*spec.ext).ndims
        };
        let paths = if nsources > 0 && (pg_list_len(p1.chain_or_operators.cast())? as i32) > ndims {
            super::misc::sift_agg_numeric_paths(spec_ptr)
        } else {
            ptr::null_mut()
        };
        a.flag_b = !paths.is_null();
        if !paths.is_null() && (a.i32_a & EXEC_FLAG_EXPLAIN_ONLY) == 0 {
            let mut pa = ca::Exact::default();
            pa.index0 = 0;
            pa.arg0 = st.cast();
            pa.arg1 = paths.cast();
            pa.execute()?;
            if !pa.flag0 {
                ca::Enter {
                    arg0: st.cast(),
                    flag0: true,
                    ..Default::default()
                }
                .execute()?;
                a.flag_a = true;
                return Ok(());
            }
        }
        let mut ma = ca::Route::default();
        ma.arg0 = st.cast();
        ma.arg1 = a.ptr_a.cast();
        ma.index1 = a.i32_a;
        ma.execute()?;
        let gucs = pg_gucs()?;
        let rchk = ca::ScanRoute {
            arg0: st.cast(),
            flag0: gucs.flag4,
            ..Default::default()
        }
        .run()?;
        if !rchk.flag1 {
            let mut ra = ca::Route::default();
            ra.flag0 = true;
            ra.arg0 = st.cast();
            ra.index1 = a.i32_a;
            ra.execute()?;
        }
        for k in 0..nsources {
            let sa = ca::Runtime {
                index0: k,
                arg0: st.cast(),
                arg1: a.ptr_a.cast(),
                flag0: true,
                ..Default::default()
            }
            .run()?;
            if sa.flag2 {
                let sspec = crate::plan::node::snapshot::source_keys(st.cast(), k)?;
                exec_rebind_vqual_res(sspec.spec.cast::<CSiftAggSpec>(), query_cxt.cast())?;
            }
        }
        if !paths.is_null() && (a.i32_a & EXEC_FLAG_EXPLAIN_ONLY) != 0 && spec.ext.is_null() {
            ca::Enter {
                arg0: st.cast(),
                flag0: true,
                ..Default::default()
            }
            .execute()?;
        }
        Ok(())
    }
}
pub fn exec_begin_star_and_tail(a: &mut CExecArgs) -> Result<(), SiftError> {
    unsafe {
        let st = a.st;
        let snap = crate::plan::node::snapshot::aggregate(st.cast())?;
        let spec = &*snap.spec.cast::<CSiftAggSpec>();
        if a.flag_b {
            let mut ba = ca::Batch::default();
            ba.flag0 = spec.par_strategy != 0;
            ba.arg0 = st.cast();
            ba.arg1 = a.ptr_a.cast();
            return ba.execute();
        }
        if let Some(ext) = spec.ext.as_ref()
            && (ext.ndims > 0 || ext.unnest || ext.series.step != 0)
        {
            let gucs = pg_gucs()?;
            let n0 = crate::plan::node::snapshot::scan_node(st.cast())?;
            let p1 = crate::plan::node::snapshot::plan_details(n0.plan)?;
            let leader_reads = !(gucs.flag3 && snap.parallel_aware && spec.par_strategy != 0);
            let mut children = [ptr::null_mut::<sift_abi::PgNode>(); SIFT_STAR_MAX_DIMS];
            let mut cps = n0.children;
            for d in 0..(ext.ndims.max(0) as usize) {
                if d >= SIFT_STAR_MAX_DIMS {
                    return Err(SiftError::invariant(
                        "a star join has more dimensions than the planner allows",
                    ));
                }
                if leader_reads {
                    let pl = pg_list_nth(p1.chain_or_operators.cast(), d)?;
                    let mut ia = ca::Child::default();
                    ia.arg1 = a.ptr_a.cast();
                    ia.arg2 = pl;
                    ia.index0 = a.i32_a;
                    ia.flag0 = (a.i32_a & EXEC_FLAG_EXPLAIN_ONLY) == 0 && ext.dim[d].probed;
                    ia.execute()?;
                    children[d] = ia.arg3.cast();
                    cps = pg_lappend(cps.cast(), children[d].cast())?;
                }
            }
            if leader_reads {
                let mut sc = ca::Custom::default();
                sc.flag4 = true;
                sc.state = st.cast();
                sc.rewritten = cps;
                sc.execute()?;
            }
            let empty_first = leader_reads && ext.empty_reads == SAGG_EMPTY_FIRST;
            ca::Star {
                flag0: empty_first,
                arg0: st.cast(),
                arg1: a.ptr_a.cast(),
                arg2: children.as_mut_ptr().cast(),
                ..Default::default()
            }
            .execute()?;
            crate::plan::node::snapshot::star_budget(st.cast(), snap.budget)?;
        }
        let path_avgs = if snap.fallback.is_null() && snap.sources > 0 {
            sift_agg_spec_path_avgs(snap.spec.cast())
        } else {
            0
        };
        let mut sp = ca::Avgs::default();
        sp.arg0 = st.cast();
        sp.index1 = path_avgs;
        sp.execute()?;
        let n0 = crate::plan::node::snapshot::scan_node(st.cast())?;
        a.flag_a = !a.flag_a && (n0.outside_probe || spec.par_strategy != 0);
        Ok(())
    }
}
pub fn exec_check_fusable(a: &mut CExecArgs) -> Result<(), SiftError> {
    unsafe {
        let st = a.st;
        let fa = ca::ExplainInfo {
            index0: 10,
            arg0: st.cast(),
            ..Default::default()
        }
        .run()?;
        if fa.flag0 {
            a.flag_a = false;
            a.u32_a = 0;
            return Ok(());
        }
        let nsources = fa.index1;
        let (mut arm_ok, mut raise_mask) = (false, 0u32);
        if nsources > 0 {
            let ao = crate::plan::node::snapshot::fuse_check(st.cast())?;
            arm_ok = ao.valid;
            raise_mask = ao.mask;
        }
        let gucs = pg_gucs()?;
        let mut ok = exec_fusable_spec(
            fa.arg1.cast(),
            gucs.flag3,
            nsources,
            arm_ok,
            fa.flag1,
            fa.flag2,
        );
        if ok && !fa.flag3 {
            ok = false;
        }
        a.flag_a = ok;
        a.u32_a = raise_mask;
        Ok(())
    }
}
pub fn exec_register_arm(a: &mut CExecArgs) -> Result<(), SiftError> {
    unsafe {
        let st = a.st;
        let snap = crate::plan::node::snapshot::aggregate(st.cast())?;
        let spec = &*snap.spec.cast::<CSiftAggSpec>();
        let quals = pg_list_make2(spec.indexqual.cast(), spec.jsonqual.cast())?;
        let mut nt = ca::Rewrite::default();
        nt.flag3 = true;
        nt.arg0 = quals.cast();
        nt.execute()?;
        let text_ptr = nt.arg3.cast::<c_char>();
        let text_len = CStr::from_ptr(text_ptr).to_bytes().len();
        let sig = sift_host_hash_bytes_ext(text_ptr.cast::<u8>(), text_len, 0);
        pg_list_free(quals)?;
        pg_free(text_ptr.cast());
        let ps = crate::plan::node::snapshot::parts_signature(st.cast())?;
        let parts_sig = if spec.nparts > 0 { ps.signature } else { 0 };
        let cp = ca::FuseParams {
            arg0: st.cast(),
            arg1: a.ptr_a.cast(),
            ..Default::default()
        }
        .run()?;
        let mut ra = ca::ExplainOnly::default();
        ra.arg0 = st.cast();
        ra.arg1 = a.ptr_a.cast();
        ra.value0 = parts_sig;
        ra.value1 = sig;
        ra.oid1 = a.u32_a;
        ra.index1 = a.i32_a;
        ra.flag0 = !cp.flag0;
        ra.execute()?;
        let mut ad = ca::Describe::default();
        ad.arg0 = st.cast();
        ad.arg1 = a.ptr_a.cast();
        ad.execute()
    }
}
pub fn exec_bind_params(a: &mut CExecArgs) -> Result<(), SiftError> {
    let st = a.st;
    bind_params_local(st.cast())
}
pub fn exec_pacer_begin(a: &mut CExecArgs) -> Result<(), SiftError> {
    let pa = ca::Pacer::default().run()?;
    a.flag_a = pa.flag0;
    a.i64_a = pa.number0;
    Ok(())
}
pub fn exec_pacer_end(a: &mut CExecArgs) -> Result<(), SiftError> {
    let mut pa = ca::Pacer::default();
    pa.flag1 = true;
    pa.number0 = a.i64_a;
    pa.execute()
}

fn initialize_rows(
    st: *mut sift_abi::PgNode,
    has_aggs: bool,
    parallel: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    if has_aggs {
        ca::Rows {
            arg0: st,
            flag0: true,
            ..Default::default()
        }
        .execute()?;
    }
    if agg_parallel(st, parallel)? {
        ca::Rows {
            arg0: st,
            flag1: true,
            ..Default::default()
        }
        .execute()?;
    }
    Ok(())
}
