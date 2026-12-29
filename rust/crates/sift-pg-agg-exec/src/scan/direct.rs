use crate::abi::agg::CSiftAggVexpr;
use crate::abi::core_args::SiftCoreBArgs;
use crate::abi::pg_leaves::mcxt_alloc0;
use crate::abi::pg_leaves::opaque;
use crate::abi::pg_leaves::{
    c_try, fast_estate, fast_flags, fast_scan, fast_set_state, fast_state, fast_tuple,
    invariant_check, mcxt_alloc, mcxt_alloc_aligned, mcxt_cur, mcxt_switch, p_u64, u64_p,
};
use crate::abi::pg_sys::{ExecShutdownNode, ExplainPropertyUInteger, bms_add_member};
use crate::abi::spec::{CSiftAggScanStats, CSiftAggSpec};
use crate::abi::state::agg_state_tail;
use crate::abi::win_topn::CSiftAggScanSrc;
use crate::abi::win_topn::CSiftStoreOps;
use crate::gpu::query_api::{SiftAggGpuAggArgs, sift_agg_gpu_agg};
use crate::group::abi::CSiftAggGroup;
use crate::group::summary::sift_agg_group_set_budget;
use crate::host::{
    exec_agg_bind_params, sift_agg_bq_open, sift_agg_explain_index, sift_agg_rel_open,
    sift_agg_source_enter, sift_agg_star_open_deferred,
};
use crate::host::{
    sift_agg_group_finish, sift_agg_group_free, sift_agg_group_next, sift_agg_star_close,
    sift_agg_star_one_pass, sift_agg_star_open, sift_agg_star_scan_keys, sift_mem_allocset_create,
};
use crate::host::{
    sift_agg_input_bind, sift_agg_input_init_rel, sift_agg_input_init_table, sift_agg_vexpr_quals,
};
use crate::host::{sift_agg_scope_route_bind_star, sift_agg_scope_route_clear_star};
use crate::host::{sift_agg_star_passes, sift_agg_star_shared};
use crate::host::{sift_agg_text_chunk, sift_agg_text_close, sift_agg_text_open};
use crate::par::node::{sift_agg_par_node_attached, sift_agg_par_node_set_alone};
use crate::par::node_exec::{
    sift_agg_par_node_initialize, sift_agg_par_node_reinitialize, sift_agg_par_node_shutdown,
    sift_agg_par_node_worker,
};
use crate::pg::externs::{MemoryContextReset, bms_free};
use crate::scan::exec::{SSO_DONE, SSO_SCAN};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::externs::get_atttypetypmodcoll;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::win::partsort::CSiftAggSource;
use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::mem::size_of;
use core::ptr;
use sift_f2_agg::map_preagg::contract_emit::single_key_map_bridge_eligible;
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_AGG_BQ_RELID;
use sift_pg_base::abi::externs::MemoryContextDelete;
unsafe extern "C" {
    fn pull_varattnos(node: *const sift_abi::PgNode, varno: u32, varattnos: *mut *mut c_void);
    #[cfg(feature = "host-pg")]
    fn sift_pg_map_single_key_bridge_spec(
        spec: *const CSiftAggSpec,
        heap: *mut c_void,
        index: *mut c_void,
    ) -> *const CSiftAggSpec;
}
#[cfg(not(feature = "host-pg"))]
#[inline]
unsafe fn sift_pg_map_single_key_bridge_spec(
    _spec: *const CSiftAggSpec,
    _heap: *mut c_void,
    _index: *mut c_void,
) -> *const CSiftAggSpec {
    ptr::null()
}
struct ScanOutput {
    group: *mut CSiftAggGroup,
    stats: *mut CSiftAggScanStats,
    star: *mut u8,
    text: *mut u8,
}
unsafe fn run_scan(
    src: &CSiftAggScanSrc,
    snap: *mut u8,
    skip: (*const u64, c_int),
    out: &ScanOutput,
) {
    unsafe {
        let chunk: *const u8 = if out.text.is_null() {
            ptr::null()
        } else {
            sift_agg_text_chunk as *const () as *const u8
        };
        if src.index.is_null() {
            let f: unsafe extern "C" fn(
                *const CSiftAggSpec,
                *mut CSiftAggGroup,
                *mut u8,
                *mut u8,
                *mut u8,
                *const u64,
                c_int,
                *mut CSiftAggScanStats,
                *mut u8,
                *const u8,
                *mut u8,
            ) = crate::abi::pg_leaves::fn_ptr((*(*src.ops).zone).scan_table.cast());
            f(
                src.spec,
                out.group,
                src.heap.cast(),
                src.quals.cast(),
                snap,
                skip.0,
                skip.1,
                out.stats,
                out.star,
                chunk,
                out.text,
            );
        } else {
            let f: unsafe extern "C" fn(
                *const CSiftAggSpec,
                *mut CSiftAggGroup,
                *mut u8,
                *mut u8,
                *mut u8,
                c_int,
                *mut u8,
                *const u64,
                c_int,
                *const u8,
                *mut CSiftAggScanStats,
                *mut u8,
                *const u8,
                *mut u8,
            ) = crate::abi::pg_leaves::fn_ptr((*(*src.ops).zone).scan_run.cast());
            f(
                src.spec.cast(),
                out.group.cast(),
                src.heap.cast(),
                src.index.cast(),
                src.keys.cast(),
                src.nkeys,
                snap,
                skip.0,
                skip.1,
                src.router.cast(),
                out.stats,
                out.star,
                chunk,
                out.text,
            );
        }
    }
}
#[inline]
fn css_info(css: *mut u8) -> [u64; 9] {
    let mut info = [0u64; 9];
    let _ = fast_scan(opaque(css), opaque(info.as_mut_ptr()));
    info
}
#[inline]
fn slot_desc(slot: *mut sift_abi::HostSlot) -> *mut u8 {
    let mut info = [0u64; 4];
    let _ = fast_tuple(opaque(slot), opaque(info.as_mut_ptr()));
    u64_p(info[2])
}
pub fn open_scan_inputs(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        {
            let inp = mcxt_alloc0(mcxt_cur(), size_of::<CSiftAggInput>())?.cast::<CSiftAggInput>();
            c_try(|| {
                if !a.p2.is_null() {
                    sift_agg_input_init_rel(inp, a.p2.cast());
                } else {
                    sift_agg_input_init_table(inp, a.p1.cast());
                }
                sift_agg_input_bind(inp, a.p0.cast());
            })?;
            a.p0 = inp.cast();
            a.p1 = (*inp).col.as_mut_ptr().cast();
            a.u0 = u64::from((*inp).indexoid);
            a.i0 = i64::from((*inp).ncols);
            Ok(())
        }
    }
}
pub fn open_text_search(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        {
            let st = agg_state_tail(a.p0);
            let sp = &*st.spec;
            if sp.text_indexoid != 0 {
                let info = css_info(a.p0.cast());
                let snap = u64_p::<c_void>(info[6]);
                let heap = (*st.sources).heap;
                a.p1 = c_try(|| sift_agg_text_open(st.spec, heap, snap.cast(), mcxt_cur().cast()))?;
            } else {
                a.p1 = ptr::null_mut();
            }
            Ok(())
        }
    }
}
pub fn finish_star(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        let st = agg_state_tail(a.p0);
        let star = st.star;
        c_try(|| {
            st.star_passes = sift_agg_star_passes(star);
            st.star_shared = sift_agg_star_shared(star);
            sift_agg_star_close(star);
        })
    }
}
pub fn scan_source(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        {
            let st = agg_state_tail(a.p0);
            let mut pass = *st.sources.add(a.i0 as usize);
            pass.spec = a.p1.cast();
            let mut bridged_single_key = false;
            if !pass.spec.is_null()
                && single_key_map_bridge_eligible(
                    a.b0,
                    (*pass.spec).derived_preagg,
                    !(*pass.spec).jmembers.is_null(),
                    (*pass.spec).text_indexoid != 0,
                    st.gpu.nskip != 0,
                    !pass.index.is_null(),
                    !(*pass.ops).jsonb.is_null() && !(*(*pass.ops).jsonb).unnest_run.is_null(),
                    !(*pass.spec).cpu_rows.is_null(),
                )
            {
                let bridged = c_try(|| {
                    sift_pg_map_single_key_bridge_spec(
                        pass.spec,
                        pass.heap.cast(),
                        pass.index.cast(),
                    )
                })?;
                if !bridged.is_null() {
                    pass.spec = bridged;
                    bridged_single_key = true;
                }
            }
            let use_unnest = a.b0 || bridged_single_key;
            if !st.star.is_null() && !pass.index.is_null() {
                let in_max = (*(*pass.ops).zone).in_keys_max;
                let nk_in = if use_unnest { 0 } else { pass.nkeys };
                pass.keys = c_try(|| {
                    sift_agg_star_scan_keys(
                        st.star.cast(),
                        pass.index.cast(),
                        pass.keys,
                        nk_in,
                        in_max,
                        (&raw mut pass.nkeys).cast(),
                    )
                })?;
            } else if use_unnest {
                pass.nkeys = 0;
            }
            if use_unnest {
                let f: unsafe extern "C" fn(
                    *const CSiftAggSpec,
                    *mut CSiftAggGroup,
                    *mut u8,
                    *mut u8,
                    *mut u8,
                    c_int,
                    *mut u8,
                    *const u8,
                    *mut CSiftAggScanStats,
                    *mut u8,
                ) = crate::abi::pg_leaves::fn_ptr((*(*pass.ops).jsonb).unnest_run.cast());
                let snap = a.p2;
                c_try(|| {
                    f(
                        pass.spec.cast(),
                        st.group.cast(),
                        pass.heap.cast(),
                        pass.index.cast(),
                        pass.keys.cast(),
                        pass.nkeys,
                        snap.cast(),
                        pass.router.cast(),
                        &raw mut st.stats,
                        st.star.cast(),
                    );
                })?;
            } else {
                let text = if (*st.spec).text_indexoid != 0 {
                    let snap = u64_p::<c_void>(css_info(a.p0.cast())[6]);
                    c_try(|| {
                        sift_agg_text_open(
                            st.spec,
                            (*st.sources).heap,
                            snap.cast(),
                            mcxt_cur().cast(),
                        )
                    })?
                } else {
                    ptr::null_mut()
                };
                let out = ScanOutput {
                    group: st.group,
                    stats: &raw mut st.stats,
                    star: st.star.cast(),
                    text: text.cast(),
                };
                let res = c_try(|| run_scan(&pass, a.p2.cast(), (st.gpu.skip, st.gpu.nskip), &out));
                if !text.is_null() {
                    let _ = c_try(|| sift_agg_text_close(text));
                }
                res?;
            }
            Ok(())
        }
    }
}
pub fn probe_path_averages(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        {
            let st = agg_state_tail(a.p0);
            let src = &*st.sources.add(a.i0 as usize);
            if !a.b0 {
                let (mut paths, n) = (ptr::null_mut(), a.i1 as usize);
                let ids = a.p1.cast::<c_int>();
                for i in 0..n {
                    paths = c_try(|| bms_add_member(paths, *ids.add(i)))?;
                }
                let f: unsafe extern "C" fn(*mut c_void, bool, *const c_void, f64) -> bool =
                    crate::abi::pg_leaves::fn_ptr((*(*src.ops).jsonb).float8_paths_bounded.cast());
                let rel = if src.index.is_null() {
                    src.heap
                } else {
                    src.index
                };
                let is_tbl = src.index.is_null();
                let res = c_try(|| {
                    f(
                        rel.cast(),
                        is_tbl,
                        paths.cast(),
                        f64::from_bits(0x58F0_0000_0000_0000),
                    )
                });
                let _ = c_try(|| bms_free(paths));
                a.b0 = res?;
            } else {
                let cx =
                    c_try(|| sift_mem_allocset_create(mcxt_cur(), c"sift avg bounds".as_ptr()))?;
                let old = mcxt_switch(cx.cast());
                let res = (|| -> Result<(), SiftError> {
                    let mut stats: CSiftAggScanStats = core::mem::zeroed();
                    let g = c_try(|| {
                        crate::host::sift_agg_group_new(a.p1.cast(), cx.cast(), ptr::null_mut())
                    })?;
                    let n = a.i1 as usize;
                    let vals = mcxt_alloc(cx.cast(), n * size_of::<u64>())?.cast::<u64>();
                    let mut bounded = *src;
                    bounded.spec = a.p1.cast();
                    let out = ScanOutput {
                        group: g,
                        stats: &raw mut stats,
                        star: ptr::null_mut(),
                        text: ptr::null_mut(),
                    };
                    let res_scan = c_try(|| {
                        run_scan(&bounded, a.p2.cast(), (ptr::null(), 0), &out);
                        sift_agg_group_finish(g);
                    });
                    if let Err(e) = res_scan {
                        let _ = c_try(|| sift_agg_group_free(g));
                        return Err(e);
                    }
                    let got = c_try(|| sift_agg_group_next(g, vals.cast(), a.p3.cast()))?;
                    if !got {
                        let _ = c_try(|| sift_agg_group_free(g));
                        return invariant_check(false, "the average bounds have no row");
                    }
                    let nulls = a.p3.cast::<bool>();
                    let outs = a.p4.cast::<f64>();
                    for j in 0..n {
                        *outs.add(j) = if *nulls.add(j) {
                            0.0
                        } else {
                            f64::from_bits(*vals.add(j))
                        };
                    }
                    let _ = c_try(|| sift_agg_group_free(g));
                    Ok(())
                })();
                mcxt_switch(old);
                let _ = c_try(|| MemoryContextDelete(cx.cast()));
                res?;
            }
            Ok(())
        }
    }
}
pub fn run_state(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        let st = agg_state_tail(a.p0);
        if a.b0 {
            st.path_avgs_unsafe = a.b1;
            st.path_avgs_checked = true;
        } else {
            a.p1 = st.star;
            a.p2 = st.gcx.cast();
            a.i0 = i64::from(st.nsources);
            a.i1 = i64::from(st.path_avgs);
            a.u0 = u64::from(!st.sources.is_null());
            a.b0 = st.path_avgs_checked;
            a.b1 = st.path_avgs_unsafe;
            a.p0 = st.spec.cast();
        }
        Ok(())
    }
}
pub fn open_star(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        {
            let st = agg_state_tail(a.p0);
            if a.b0 {
                let res =
                    c_try(|| sift_agg_star_open(st.star.cast(), a.u0 as u32, st.nsources as u32))?;
                a.i0 = i64::from(res);
            } else {
                let pass0 = if st.star_preopened {
                    st.star_preopened = false;
                    SSO_SCAN
                } else if (a.i0 as c_int) >= 0 {
                    let nsrc = if !st.sources.is_null() {
                        st.nsources
                    } else {
                        1
                    };
                    c_try(|| {
                        sift_agg_star_open_deferred(st.star, nsrc as u32, a.i0 as c_int) as c_int
                    })?
                } else {
                    c_try(|| sift_agg_star_open(st.star.cast(), 0, st.nsources as u32))? as c_int
                };
                if pass0 == SSO_SCAN {
                    let qcx = u64_p::<c_void>(css_info(a.p0.cast())[5]);
                    c_try(|| {
                        sift_agg_scope_route_bind_star(
                            st.spec.cast(),
                            st.sources.cast(),
                            st.nsources,
                            st.star,
                            a.p1.cast(),
                            qcx,
                        );
                    })?;
                } else {
                    c_try(|| {
                        sift_agg_scope_route_clear_star(
                            st.spec.cast(),
                            st.sources.cast(),
                            st.nsources,
                        );
                    })?;
                }
                let mp = pass0 != SSO_DONE as c_int
                    && !c_try(|| sift_agg_star_one_pass(st.star.cast()))?;
                a.b0 = mp;
                st.star_multipass |= mp;
                a.i0 = i64::from(pass0);
            }
            Ok(())
        }
    }
}
pub fn open_scan_batch_quals(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        let sp = &*a.p0.cast::<CSiftAggSpec>();
        let mut probe = *a.p1.cast::<CSiftAggInput>();
        probe.ncols = 0;
        a.p0 = c_try(|| {
            crate::host::sift_agg_bq_open(
                mcxt_cur(),
                sp.vqual.cast(),
                (&raw const probe).cast(),
                a.p2.cast(),
                a.p3.cast(),
                sp.exec.cast(),
                sp.vqual_ordered,
            )
        })?
        .cast();
        Ok(())
    }
}
pub fn prepare_group(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        {
            let st = agg_state_tail(a.p0);
            let sp = &*a.p1.cast::<CSiftAggSpec>();
            let info = css_info(a.p0.cast());
            let desc = slot_desc(u64_p(info[1]));
            if sp.nparts == 0 && sp.ext.is_null() && sp.text_indexoid == 0 {
                let (_plan, qual) = crate::host::scan_plan_qual(a.p0)?;
                let has_qual = !qual.is_null();
                let plan_rows = crate::leaf::rows_th::sift_r3_th_plan_rows(a.p0.cast());
                let s0 = &*st.sources;
                st.group = c_try(|| {
                    sift_agg_gpu_agg(SiftAggGpuAggArgs {
                        spec: a.p1.cast(),
                        heap: s0.heap,
                        index: s0.index,
                        snap: a.p2.cast(),
                        est_groups: plan_rows,
                        having: has_qual,
                        gcx: st.gcx,
                        desc: desc.cast(),
                        gpu: &raw mut st.gpu,
                    })
                })?
                .cast();
            }
            if sp.part_finish {
                st.pcx = c_try(|| {
                    sift_mem_allocset_create(st.gcx, c"sift agg partition groups".as_ptr())
                })?
                .cast();
            }
            if st.group.is_null() {
                let cx = if sp.part_finish { st.pcx } else { st.gcx };
                st.group = c_try(|| crate::host::sift_agg_group_new(a.p1.cast(), cx, desc.cast()))?;
            }
            c_try(|| sift_agg_group_set_budget(st.group.cast(), st.exec_budget))?;
            a.b0 = st.gpu.nskip > 0 || !st.gpu.cpu_rows.is_null();
            Ok(())
        }
    }
}
pub fn sweep_distinct(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        let st = agg_state_tail(a.p0);
        let desc = slot_desc(u64_p(css_info(a.p0.cast())[1]));
        a.b0 = c_try(|| {
            crate::sweep::exec::sift_agg_dist_sweep(crate::sweep::exec::SiftAggDistSweepArgs {
                g_io: &raw mut st.group,
                gcx: st.gcx,
                spec: st.spec,
                src: st.sources,
                nsources: st.nsources,
                snap: a.p1.cast(),
                stats: &raw mut st.stats,
                desc: desc.cast(),
            })
        })?;
        Ok(())
    }
}
pub fn finish_group(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        let st = agg_state_tail(a.p0);
        let res = c_try(|| sift_agg_group_finish(st.group));
        if res.is_ok() && a.b0 {
            mcxt_switch(a.p1.cast());
        }
        res
    }
}
pub fn advance_partition(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        {
            let st = agg_state_tail(a.p0);
            let next_ok = (*st.spec).part_finish && {
                st.part_at += 1;
                st.part_at < st.nsources
            };
            a.b0 = next_ok;
            if next_ok {
                let info = css_info(a.p0.cast());
                let desc = slot_desc(u64_p(info[1]));
                a.p2 = mcxt_switch(st.rcx).cast();
                c_try(|| {
                    sift_agg_group_free(st.group);
                    MemoryContextReset(st.pcx);
                })?;
                st.group = c_try(|| crate::host::sift_agg_group_new(st.spec, st.pcx, desc.cast()))?;
                c_try(|| sift_agg_group_set_budget(st.group.cast(), st.exec_budget))?;
                a.i0 = i64::from(st.part_at);
                a.p1 = u64_p(info[6]);
            }
            Ok(())
        }
    }
}
pub fn enter_sources(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        {
            let st = agg_state_tail(a.p0);
            {
                if !st.source_entered {
                    st.source_entered = true;
                    let mut es_info = [0u64; 2];
                    let _ = fast_estate(opaque(a.p1), opaque(es_info.as_mut_ptr()));
                    let snap = u64_p::<c_void>(es_info[0]);
                    for s in sift_pg_base::guard::opt_slice(st.sources, st.nsources as usize) {
                        let (rel, is_tbl) = if !s.index.is_null() {
                            (s.index, false)
                        } else {
                            (s.heap, true)
                        };
                        c_try(|| sift_agg_source_enter(rel.cast(), is_tbl, snap.cast()))?;
                    }
                }
            }
            Ok(())
        }
    }
}
pub fn shutdown_run(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        {
            let st = agg_state_tail(a.p0);
            {
                if !st.par.is_null() {
                    c_try(|| {
                        sift_agg_par_node_shutdown(st.par.cast());
                    })?;
                }
                if !st.pg_fallback.is_null() {
                    c_try(|| ExecShutdownNode(st.pg_fallback.cast()))?;
                }
            }
            Ok(())
        }
    }
}
pub fn parallel_scan_step(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        {
            let st = agg_state_tail(a.p0);
            match a.u0 {
                4 => {
                    a.b0 = st.path_avgs != 0;
                    if a.b0 {
                        st.path_avgs_checked = false;
                        a.p1 = u64_p(css_info(a.p0.cast())[6]);
                    }
                }
                5 => {
                    c_try(|| {
                        sift_agg_par_node_set_alone(st.par.cast(), a.b0);
                    })?;
                }
                u => {
                    c_try(|| {
                        if u == 1 {
                            sift_agg_par_node_initialize(st.par.cast(), a.p1.cast(), a.p2.cast());
                        } else if u == 2 {
                            exec_agg_bind_params(a.p0);
                            sift_agg_par_node_reinitialize(st.par.cast(), a.p1.cast(), a.p2.cast());
                        } else {
                            exec_agg_bind_params(a.p0);
                            sift_agg_par_node_worker(st.par.cast(), a.p2.cast());
                        }
                        if !st.par.is_null() && sift_agg_par_node_attached(st.par.cast()) {
                            crate::host::sift_agg_fuse_detach(&raw mut st.arm);
                        }
                    })?;
                }
            }
            Ok(())
        }
    }
}
pub fn source_info(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        let st = agg_state_tail(a.p0);
        let src = &*st.sources.add(a.i0 as usize);
        let info = css_info(a.p0.cast());
        a.u0 = info[2];
        a.u1 = p_u64(st.group);
        a.u2 = p_u64(&raw mut st.stats);
        a.b0 = !(*st.spec).ext.is_null() && (*(*st.spec).ext).unnest;
        a.b1 = (*src.ops).zone.is_null();
        a.p1 = st.gpu.cpu_rows.cast_mut();
        a.p2 = src.ops.cast_mut().cast();
        a.p3 = src.heap.cast();
        a.p4 = src.index.cast();
        a.p0 = src.spec.cast_mut().cast();
        Ok(())
    }
}
pub fn open_scan_source(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        let inp = &mut *a.p2.cast::<CSiftAggInput>();
        inp.ncols = a.i0 as c_int;
        let ops = &*a.p0.cast::<CSiftStoreOps>();
        let open_fn: unsafe extern "C" fn(*mut u8, *mut u8, *const u8, bool) -> *mut u8 =
            crate::abi::pg_leaves::fn_ptr(ops.open.cast());
        let (p1, p2) = (a.p1, a.p2);
        a.p0 = c_try(|| open_fn(p1.cast(), p2.cast(), ptr::null(), false))?.cast();
        Ok(())
    }
}
pub fn scan_context_step(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        if !a.b0 {
            let cx = c_try(|| sift_mem_allocset_create(mcxt_cur(), a.p0.cast()))?;
            a.p1 = mcxt_switch(cx.cast()).cast();
            a.p0 = cx.cast();
            Ok(())
        } else {
            mcxt_switch(a.p1.cast());
            c_try(|| MemoryContextDelete(a.p0.cast()))
        }
    }
}
pub fn open_scan_next(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        {
            let src = &*a.p0.cast::<CSiftAggSource>();
            let mut b: crate::win::carry::CSiftAggBatch = core::mem::zeroed();
            let got = c_try(|| {
                if let Some(f) = src.next {
                    f(a.p0.cast(), &raw mut b)
                } else {
                    false
                }
            })?;
            a.b0 = got;
            if got {
                let dst = a.p1.cast::<CSiftVec>();
                for i in 0..(a.i0 as usize) {
                    *dst.add(i) = *b.col.add(i);
                }
                a.u0 = u64::from(b.n);
                a.p2 = b.mask.cast_mut().cast();
            }
            Ok(())
        }
    }
}
pub fn alloc_column_sources(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        let mut nsrc: c_int = 0;
        a.p0 = c_try(|| {
            crate::host::sift_agg_rel_sources_alloc(a.p0.cast(), a.p1.cast(), &raw mut nsrc)
        })?
        .cast();
        a.i0 = i64::from(nsrc);
        Ok(())
    }
}
pub fn check_column_clauses(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        let mut vx = MaybeUninit::<CSiftAggVexpr>::uninit();
        a.b0 = c_try(|| {
            sift_agg_vexpr_quals(
                mcxt_cur(),
                a.p0.cast(),
                a.u0 as u32,
                ptr::null_mut(),
                a.p1.cast(),
                vx.as_mut_ptr().cast(),
            )
        })?;
        Ok(())
    }
}
pub fn column_type(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        let (mut ty, mut co, mut tm) = (0u32, 0u32, 0i32);
        c_try(|| {
            get_atttypetypmodcoll(
                a.u0 as u32,
                a.i0 as i16,
                &raw mut ty,
                &raw mut tm,
                &raw mut co,
            );
        })?;
        a.u0 = u64::from(ty);
        a.i0 = i64::from(tm);
        a.u1 = u64::from(co);
        Ok(())
    }
}
pub fn pull_qual_columns(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        let mut attrs = ptr::null_mut();
        c_try(|| pull_varattnos(a.p0.cast(), SIFT_AGG_BQ_RELID, &raw mut attrs))?;
        a.p0 = attrs;
        Ok(())
    }
}
pub fn bind_column_state(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    let _ = fast_set_state(opaque(a.p0), opaque(a.p1));
    Ok(())
}
pub fn open_column_run(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        {
            let cx = u64_p::<sift_abi::HostMemCtx>(a.u1);
            let estate = u64_p::<c_void>(css_info(a.p0.cast())[2]);
            let in_ptr = a.p1;
            let rel =
                c_try(|| sift_agg_rel_open(estate.cast(), in_ptr.cast(), a.p2.cast(), false))?;
            let bs = if !a.p3.is_null() {
                mcxt_alloc_aligned(cx, size_of::<crate::abi::vec::CSiftBatchSel>(), 64, true)?
            } else {
                ptr::null_mut()
            };
            let bq = if !a.p3.is_null() {
                c_try(|| {
                    sift_agg_bq_open(
                        cx,
                        a.p3.cast(),
                        in_ptr.cast(),
                        u64_p(a.u0),
                        a.p4.cast(),
                        ptr::null(),
                        false,
                    )
                })?
            } else {
                ptr::null_mut()
            };
            a.p0 = rel.cast();
            a.p1 = bs.cast();
            a.p2 = bq.cast();
            Ok(())
        }
    }
}
pub fn open_scan_filter(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe { c_try(|| crate::host::sift_agg_bq_filter(a.p0.cast(), a.p1.cast())) }
}
pub fn column_state(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    a.p1 = u64_p(fast_state(opaque(a.p0)));
    Ok(())
}
pub fn next_column_batch(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        {
            let src = &*a.p0.cast::<CSiftAggSource>();
            let (p0, p1) = (a.p0, a.p1);
            a.b0 = c_try(|| {
                if let Some(f) = src.next {
                    f(p0.cast(), p1.cast())
                } else {
                    false
                }
            })?;
            Ok(())
        }
    }
}
pub fn filter_column_batch(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe { c_try(|| crate::host::sift_agg_bq_filter(a.p0.cast(), a.p1.cast())) }
}
pub fn explain_column_scan(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        {
            let es = a.p0;
            c_try(|| sift_agg_explain_index(es.cast(), a.u1 as u32, false))?;
            let flags = fast_flags(opaque(es));
            if (flags & 2) != 0 && a.b0 {
                c_try(|| {
                    ExplainPropertyUInteger(
                        c"Rows Reread From Heap".as_ptr(),
                        ptr::null(),
                        a.u2,
                        es.cast(),
                    );
                })?;
            }
            Ok(())
        }
    }
}
pub fn open_scan_close(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        {
            let src = &*a.p0.cast::<CSiftAggSource>();
            let p0 = a.p0;
            c_try(|| {
                if let Some(f) = src.close {
                    f(p0.cast());
                }
            })
        }
    }
}
