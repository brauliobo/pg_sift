use crate::abi::agg::CSiftAggVexpr;
use crate::abi::pg_leaves::{
    c_try, fast_estate, fast_flags, fast_scan, fast_set_state, fast_state, fast_tuple, invariant_check, mcxt_alloc,
    mcxt_alloc_aligned, mcxt_alloc0, mcxt_cur, opaque, u64_p,
};
use crate::abi::pg_sys::{ExecShutdownNode, ExplainPropertyUInteger, bms_add_member};
use crate::abi::spec::{CSiftAggScanStats, CSiftAggSpec};
use crate::abi::state::agg_state_tail;
use crate::abi::vec::CSiftBatchSel;
use crate::abi::win_topn::{CSiftAggScanSrc, CSiftStoreOps};
use crate::gpu::query_api::sift_agg_gpu_agg;
use crate::group::abi::CSiftAggGroup;
use crate::group::summary::sift_agg_group_set_budget;
use crate::host::{
    exec_agg_bind_params, sift_agg_bq_open, sift_agg_explain_index, sift_agg_group_finish, sift_agg_group_free,
    sift_agg_group_next, sift_agg_input_bind, sift_agg_input_init_rel, sift_agg_input_init_table, sift_agg_rel_open,
    sift_agg_scope_route_bind_star, sift_agg_scope_route_clear_star, sift_agg_source_enter, sift_agg_star_close,
    sift_agg_star_one_pass, sift_agg_star_open, sift_agg_star_open_deferred, sift_agg_star_passes,
    sift_agg_star_scan_keys, sift_agg_star_shared, sift_agg_text_chunk, sift_agg_text_close, sift_agg_text_open,
    sift_agg_vexpr_quals, sift_mem_allocset_create,
};
use crate::par::node::{sift_agg_par_node_attached, sift_agg_par_node_set_alone};
use crate::par::node_exec::{
    sift_agg_par_node_initialize, sift_agg_par_node_reinitialize, sift_agg_par_node_shutdown, sift_agg_par_node_worker,
};
use crate::pg::externs::{MemoryContextReset, bms_free};
use crate::scan::exec::{SSO_DONE, SSO_SCAN};
use crate::scan::open::{CSiftAggInCol, sift_rs_open_scan_slot_of};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::ile_keys_src::CSiftAggRelSource;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::win::partsort::{CSiftAggBatch, CSiftAggSource};
use core::cell::Cell;
use core::ffi::{CStr, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr::{self, NonNull};
use sift_abi::{
    HostMemCtx, HostPlannerInfo, HostRel, HostSlot, HostSnap, PgBitmapset, PgCustomScanState, PgExecutorState,
    PgExplainState,
};
use sift_f2_agg::map_preagg::contract_emit::single_key_map_bridge_eligible;
use sift_host::SiftError;
use sift_pg_base::abi::consts::{SIFT_AGG_BQ_RELID, SIFT_AGG_MAX_COLS};
use sift_pg_base::abi::externs::MemoryContextDelete;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::{McxtOps, McxtRef, PgMcxtGuard};
use sift_pg_sys::pg::{RelOptInfo, ScanState, get_atttypetypmodcoll};
unsafe extern "C" {
    fn pull_varattnos(node: *const sift_abi::PgNode, varno: u32, varattnos: *mut *mut c_void);
}
#[cfg(not(feature = "host-pg"))]
#[inline]
unsafe fn sift_pg_map_single_key_bridge_spec(
    _spec: *const CSiftAggSpec,
    _heap: *mut HostRel,
    _index: *mut HostRel,
) -> *const CSiftAggSpec {
    ptr::null()
}
#[cfg(feature = "host-pg")]
use crate::host::sift_pg_map_single_key_bridge_spec;
struct ScanOutput {
    group: *mut CSiftAggGroup,
    stats: *mut CSiftAggScanStats,
    star: *mut u8,
    text: *mut u8,
}
fn run_scan(src: &CSiftAggScanSrc, snap: &HostSnap, skip: &[u64], out: &ScanOutput) {
    let snap_p = ptr::from_ref(snap).cast_mut().cast::<u8>();
    let (skip_p, nskip) = if skip.is_empty() { (ptr::null(), 0) } else { (skip.as_ptr(), skip.len() as c_int) };
    unsafe {
        let chunk: *const u8 =
            if out.text.is_null() { ptr::null() } else { sift_agg_text_chunk as *const () as *const u8 };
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
                snap_p,
                skip_p,
                nskip,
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
                snap_p,
                skip_p,
                nskip,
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
fn css_info(css: PgRef<'_, c_void>) -> [u64; 9] {
    let mut info = [0u64; 9];
    let _ = fast_scan(opaque(css.as_ptr()), opaque(info.as_mut_ptr()));
    info
}
#[inline]
fn slot_desc(slot: PgRef<'_, HostSlot>) -> *mut u8 {
    let mut info = [0u64; 4];
    let _ = fast_tuple(opaque(slot.as_ptr()), opaque(info.as_mut_ptr()));
    u64_p(info[2])
}
/// Owned temporary PostgreSQL memory context for one scan source pass.
pub(crate) struct ScanMcxt(NonNull<HostMemCtx>);
impl ScanMcxt {
    pub(crate) fn create(name: &CStr) -> Result<Self, SiftError> {
        let cx = unsafe { c_try(|| sift_mem_allocset_create(mcxt_cur(), name.as_ptr()))? };
        NonNull::new(cx).map(Self).ok_or_else(|| SiftError::invariant("failed to create scan memory context"))
    }
    pub(crate) fn mcxt(&self) -> McxtRef<'_> {
        unsafe { self.0.as_ref() }
    }
    pub(crate) fn switch(&self) -> PgMcxtGuard {
        unsafe { PgMcxtGuard::switch(self.0.as_ptr()) }
    }
    pub(crate) fn delete(self) -> Result<(), SiftError> {
        unsafe { c_try(|| MemoryContextDelete(self.0.as_ptr())) }
    }
}
/// Validated handle to a live `SiftAggState` custom scan node during execution.
#[derive(Copy, Clone)]
pub(crate) struct AggScanRun<'a>(PgRef<'a, c_void>);
pub(crate) struct RunStateInfo<'a> {
    pub spec: &'a CSiftAggSpec,
    pub has_star: bool,
    pub gcx: McxtRef<'a>,
    pub nsources: c_int,
    pub sources_nonnull: bool,
    pub path_avgs_checked: bool,
    pub path_avgs_unsafe: bool,
}
pub(crate) struct SourceInfo<'a> {
    pub spec: &'a CSiftAggSpec,
    pub cpu_rows: *mut c_void,
    pub ops: &'a CSiftStoreOps,
    pub heap: &'a HostRel,
    pub index: Option<&'a HostRel>,
    pub estate: PgRef<'a, PgExecutorState>,
    pub group: Option<PgRef<'a, c_void>>,
    pub stats: *mut CSiftAggScanStats,
    pub unnest: bool,
    pub zone_is_null: bool,
}
impl<'a> AggScanRun<'a> {
    /// # Safety
    /// `st` must point to a live PostgreSQL `SiftAggState` custom scan state for `'a`.
    pub(crate) unsafe fn new(st: *mut c_void) -> Result<Self, SiftError> {
        unsafe { PgRef::from_raw(st) }.map(Self).ok_or_else(|| SiftError::invariant("missing SiftAggState"))
    }
    pub(crate) fn open_text_search(self) -> Result<*mut c_void, SiftError> {
        unsafe {
            let st = agg_state_tail(self.0.as_ptr());
            if (*st.spec).text_indexoid != 0 {
                let snap = u64_p::<c_void>(css_info(self.0)[6]);
                c_try(|| sift_agg_text_open(st.spec, (*st.sources).heap, snap.cast(), mcxt_cur().cast()))
            } else {
                Ok(ptr::null_mut())
            }
        }
    }
    pub(crate) fn finish_star(self) -> Result<(), SiftError> {
        unsafe {
            let st = agg_state_tail(self.0.as_ptr());
            let star = st.star;
            c_try(|| {
                st.star_passes = sift_agg_star_passes(star);
                st.star_shared = sift_agg_star_shared(star);
                sift_agg_star_close(star);
            })
        }
    }
    pub(crate) fn run_state(self) -> Result<RunStateInfo<'a>, SiftError> {
        unsafe {
            let st = agg_state_tail(self.0.as_ptr());
            let spec = st.spec.as_ref().ok_or_else(|| SiftError::invariant("missing agg spec"))?;
            Ok(RunStateInfo {
                spec,
                has_star: !st.star.is_null(),
                gcx: McxtRef::from_raw(st.gcx),
                nsources: st.nsources,
                sources_nonnull: !st.sources.is_null(),
                path_avgs_checked: st.path_avgs_checked,
                path_avgs_unsafe: st.path_avgs_unsafe,
            })
        }
    }
    pub(crate) fn set_path_avgs_result(self, is_unsafe: bool) {
        unsafe {
            let st = agg_state_tail(self.0.as_ptr());
            st.path_avgs_unsafe = is_unsafe;
            st.path_avgs_checked = true;
        }
    }
    pub(crate) fn source_info(self, idx: c_int) -> Result<SourceInfo<'a>, SiftError> {
        unsafe {
            let st = agg_state_tail(self.0.as_ptr());
            let src = &*st.sources.add(idx as usize);
            let info = css_info(self.0);
            let spec = src.spec.as_ref().ok_or_else(|| SiftError::invariant("missing source spec"))?;
            let ops = src.ops.as_ref().ok_or_else(|| SiftError::invariant("missing store ops"))?;
            let heap = src.heap.as_ref().ok_or_else(|| SiftError::invariant("missing heap rel"))?;
            let estate = PgRef::from_raw(u64_p::<PgExecutorState>(info[2]))
                .ok_or_else(|| SiftError::invariant("missing executor state"))?;
            let group = PgRef::from_raw(st.group.cast());
            Ok(SourceInfo {
                spec,
                cpu_rows: st.gpu.cpu_rows.cast_mut(),
                ops,
                heap,
                index: src.index.as_ref(),
                estate,
                group,
                stats: &raw mut st.stats,
                unnest: !(*st.spec).ext.is_null() && (*(*st.spec).ext).unnest,
                zone_is_null: ops.zone.is_null(),
            })
        }
    }
    pub(crate) fn scan_source(
        self,
        idx: c_int,
        spec: &CSiftAggSpec,
        snap: &HostSnap,
        unnest: bool,
    ) -> Result<(), SiftError> {
        unsafe {
            let st = agg_state_tail(self.0.as_ptr());
            let mut pass = *st.sources.add(idx as usize);
            pass.spec = ptr::from_ref(spec);
            let mut bridged_single_key = false;
            if single_key_map_bridge_eligible(
                unnest,
                spec.derived_preagg,
                !spec.jmembers.is_null(),
                spec.text_indexoid != 0,
                st.gpu.nskip != 0,
                !pass.index.is_null(),
                !(*pass.ops).jsonb.is_null() && (*(*pass.ops).jsonb).unnest_run.is_some(),
                !spec.cpu_rows.is_null(),
            ) {
                let bridged =
                    c_try(|| sift_pg_map_single_key_bridge_spec(pass.spec, pass.heap.cast(), pass.index.cast()))?;
                if !bridged.is_null() {
                    pass.spec = bridged;
                    bridged_single_key = true;
                }
            }
            let use_unnest = unnest || bridged_single_key;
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
                let unnest_run = sift_pg_base::guard::require_cb((*(*pass.ops).jsonb).unnest_run, "unnest_run")?;
                c_try(|| {
                    unnest_run(
                        pass.spec.cast(),
                        st.group.cast(),
                        pass.heap,
                        pass.index,
                        pass.keys,
                        pass.nkeys,
                        ptr::from_ref(snap).cast_mut().cast(),
                        pass.router,
                        (&raw mut st.stats).cast(),
                        st.star.cast(),
                    );
                })?;
            } else {
                let text = self.open_text_search()?;
                let out =
                    ScanOutput { group: st.group, stats: &raw mut st.stats, star: st.star.cast(), text: text.cast() };
                let skip = opt_slice(st.gpu.skip, st.gpu.nskip.max(0) as usize);
                let res = c_try(|| run_scan(&pass, snap, skip, &out));
                if !text.is_null() {
                    let _ = c_try(|| sift_agg_text_close(text));
                }
                res?;
            }
            Ok(())
        }
    }
    pub(crate) fn probe_path_avg_bounded(self, idx: c_int, leaf_ids: &[c_int]) -> Result<bool, SiftError> {
        unsafe {
            let st = agg_state_tail(self.0.as_ptr());
            let src = &*st.sources.add(idx as usize);
            let mut paths = ptr::null_mut();
            for &id in leaf_ids {
                paths = c_try(|| bms_add_member(paths, id))?;
            }
            let f: unsafe extern "C" fn(*mut c_void, bool, *const c_void, f64) -> bool =
                crate::abi::pg_leaves::fn_ptr((*(*src.ops).jsonb).float8_paths_bounded.cast());
            let (rel, is_tbl) = if src.index.is_null() { (src.heap, true) } else { (src.index, false) };
            let res = c_try(|| f(rel.cast(), is_tbl, paths.cast(), f64::from_bits(0x58F0_0000_0000_0000)));
            let _ = c_try(|| bms_free(paths));
            res
        }
    }
    pub(crate) fn probe_path_avg_scan(
        self,
        idx: c_int,
        probe: &CSiftAggSpec,
        snap: &HostSnap,
        nulls: &mut [bool],
        fvals: &mut [f64],
    ) -> Result<(), SiftError> {
        unsafe {
            let st = agg_state_tail(self.0.as_ptr());
            let src = &*st.sources.add(idx as usize);
            let cx = ScanMcxt::create(c"sift avg bounds")?;
            let _old_mcxt = cx.switch();
            let res = (|| -> Result<(), SiftError> {
                let mut stats: CSiftAggScanStats = sift_pg_base::zero::FromZeros::new_zeroed();
                let g = c_try(|| crate::host::sift_agg_group_new(probe, cx.mcxt().as_ptr().cast(), ptr::null_mut()))?;
                let n = nulls.len().min(fvals.len());
                let vals = mcxt_alloc(cx.mcxt().as_ptr().cast(), n * size_of::<u64>())?.cast::<u64>();
                let mut bounded = *src;
                bounded.spec = probe;
                let out = ScanOutput { group: g, stats: &raw mut stats, star: ptr::null_mut(), text: ptr::null_mut() };
                let res_scan = c_try(|| {
                    run_scan(&bounded, snap, &[], &out);
                    sift_agg_group_finish(g);
                });
                if let Err(e) = res_scan {
                    let _ = c_try(|| sift_agg_group_free(g));
                    return Err(e);
                }
                let got = c_try(|| sift_agg_group_next(g, vals.cast(), nulls.as_mut_ptr()))?;
                if !got {
                    let _ = c_try(|| sift_agg_group_free(g));
                    return invariant_check(false, "the average bounds have no row");
                }
                for ((out_f, &is_null), &raw_v) in fvals.iter_mut().zip(nulls.iter()).zip(opt_slice(vals, n)) {
                    *out_f = if is_null { 0.0 } else { f64::from_bits(raw_v) };
                }
                let _ = c_try(|| sift_agg_group_free(g));
                Ok(())
            })();
            drop(_old_mcxt);
            let _ = cx.delete();
            res
        }
    }
    pub(crate) fn open_star_initial(self, snap: &HostSnap, defer: c_int) -> Result<(i64, bool), SiftError> {
        unsafe {
            let st = agg_state_tail(self.0.as_ptr());
            let pass0 = if st.star_preopened {
                st.star_preopened = false;
                SSO_SCAN
            } else if defer >= 0 {
                let nsrc = if !st.sources.is_null() { st.nsources } else { 1 };
                c_try(|| sift_agg_star_open_deferred(st.star, nsrc as u32, defer) as c_int)?
            } else {
                c_try(|| sift_agg_star_open(st.star.cast(), 0, st.nsources as u32))? as c_int
            };
            if pass0 == SSO_SCAN {
                let qcx = u64_p::<c_void>(css_info(self.0)[5]);
                c_try(|| {
                    sift_agg_scope_route_bind_star(
                        st.spec.cast(),
                        st.sources.cast(),
                        st.nsources,
                        st.star,
                        ptr::from_ref(snap).cast_mut(),
                        qcx,
                    );
                })?;
            } else {
                c_try(|| {
                    sift_agg_scope_route_clear_star(st.spec.cast(), st.sources.cast(), st.nsources);
                })?;
            }
            let mp = pass0 != SSO_DONE as c_int && !c_try(|| sift_agg_star_one_pass(st.star.cast()))?;
            st.star_multipass |= mp;
            Ok((i64::from(pass0), mp))
        }
    }
    pub(crate) fn open_star_next(self, pass: u32) -> Result<i64, SiftError> {
        unsafe {
            let st = agg_state_tail(self.0.as_ptr());
            Ok(i64::from(c_try(|| sift_agg_star_open(st.star.cast(), pass, st.nsources as u32))?))
        }
    }
    pub(crate) fn prepare_group(self, spec: &CSiftAggSpec, snap: &HostSnap) -> Result<bool, SiftError> {
        unsafe {
            let st = agg_state_tail(self.0.as_ptr());
            let slot = PgRef::from_raw(u64_p::<HostSlot>(css_info(self.0)[1]))
                .ok_or_else(|| SiftError::invariant("missing scan slot"))?;
            let desc = slot_desc(slot);
            if spec.parts.is_empty() && spec.ext.is_null() && spec.text_indexoid == 0 {
                let (_plan, qual) = crate::host::scan_plan_qual(self.0.as_ptr())?;
                let plan_rows = crate::leaf::rows_th::sift_r3_th_plan_rows(self.0.as_ptr().cast());
                let s0 = &*st.sources;
                st.group = c_try(|| {
                    sift_agg_gpu_agg(
                        spec,
                        s0.heap,
                        s0.index,
                        ptr::from_ref(snap).cast_mut(),
                        plan_rows,
                        !qual.is_null(),
                        st.gcx,
                        desc.cast(),
                        &raw mut st.gpu,
                    )
                })?
                .cast();
            }
            if spec.part_finish {
                st.pcx = c_try(|| sift_mem_allocset_create(st.gcx, c"sift agg partition groups".as_ptr()))?.cast();
            }
            if st.group.is_null() {
                let cx = if spec.part_finish { st.pcx } else { st.gcx };
                st.group = c_try(|| crate::host::sift_agg_group_new(spec, cx, desc.cast()))?;
            }
            c_try(|| sift_agg_group_set_budget(st.group.cast(), st.exec_budget))?;
            Ok(st.gpu.nskip > 0 || !st.gpu.cpu_rows.is_null())
        }
    }
    pub(crate) fn sweep_distinct(self, snap: &HostSnap) -> Result<bool, SiftError> {
        unsafe {
            let st = agg_state_tail(self.0.as_ptr());
            let slot = PgRef::from_raw(u64_p::<HostSlot>(css_info(self.0)[1]))
                .ok_or_else(|| SiftError::invariant("missing scan slot"))?;
            let desc = slot_desc(slot);
            c_try(|| {
                crate::sweep::exec::sift_agg_dist_sweep(
                    &raw mut st.group,
                    st.gcx,
                    &*st.spec,
                    st.sources,
                    st.nsources,
                    ptr::from_ref(snap).cast_mut(),
                    &raw mut st.stats,
                    desc.cast(),
                )
            })
        }
    }
    pub(crate) fn finish_group(self) -> Result<(), SiftError> {
        unsafe { c_try(|| sift_agg_group_finish(agg_state_tail(self.0.as_ptr()).group)) }
    }
    pub(crate) fn advance_partition(self) -> Result<Option<(c_int, &'a HostSnap, PgMcxtGuard)>, SiftError> {
        unsafe {
            let st = agg_state_tail(self.0.as_ptr());
            let next_ok = (*st.spec).part_finish && {
                st.part_at += 1;
                st.part_at < st.nsources
            };
            if !next_ok {
                return Ok(None);
            }
            let info = css_info(self.0);
            let slot =
                PgRef::from_raw(u64_p::<HostSlot>(info[1])).ok_or_else(|| SiftError::invariant("missing scan slot"))?;
            let snap = u64_p::<HostSnap>(info[6]).as_ref().ok_or_else(|| SiftError::invariant("missing snapshot"))?;
            let desc = slot_desc(slot);
            let guard = PgMcxtGuard::switch(st.rcx);
            c_try(|| {
                sift_agg_group_free(st.group);
                MemoryContextReset(st.pcx);
            })?;
            st.group = c_try(|| crate::host::sift_agg_group_new(st.spec, st.pcx, desc.cast()))?;
            c_try(|| sift_agg_group_set_budget(st.group.cast(), st.exec_budget))?;
            Ok(Some((st.part_at, snap, guard)))
        }
    }
    pub(crate) fn enter_sources(self, estate: PgRef<'_, PgExecutorState>) -> Result<(), SiftError> {
        unsafe {
            let st = agg_state_tail(self.0.as_ptr());
            if !st.source_entered {
                st.source_entered = true;
                let mut es_info = [0u64; 2];
                let _ = fast_estate(opaque(estate.as_ptr()), opaque(es_info.as_mut_ptr()));
                let snap = u64_p::<c_void>(es_info[0]);
                for s in opt_slice(st.sources, st.nsources.max(0) as usize) {
                    let (rel, is_tbl) = if !s.index.is_null() { (s.index, false) } else { (s.heap, true) };
                    c_try(|| sift_agg_source_enter(rel.cast(), is_tbl, snap.cast()))?;
                }
            }
            Ok(())
        }
    }
    pub(crate) fn shutdown_run(self) -> Result<(), SiftError> {
        unsafe {
            let st = agg_state_tail(self.0.as_ptr());
            if !st.par.is_null() {
                c_try(|| sift_agg_par_node_shutdown(st.par.cast()))?;
            }
            if !st.pg_fallback.is_null() {
                c_try(|| ExecShutdownNode(st.pg_fallback.cast()))?;
            }
            Ok(())
        }
    }
    pub(crate) fn par_path_avgs_snap(self) -> Option<&'a HostSnap> {
        unsafe {
            let st = agg_state_tail(self.0.as_ptr());
            if st.path_avgs == 0 {
                return None;
            }
            st.path_avgs_checked = false;
            u64_p::<HostSnap>(css_info(self.0)[6]).as_ref()
        }
    }
    pub(crate) fn par_set_alone(self, alone: bool) -> Result<(), SiftError> {
        unsafe { c_try(|| sift_agg_par_node_set_alone(agg_state_tail(self.0.as_ptr()).par.cast(), alone)) }
    }
    pub(crate) fn par_step(
        self,
        kind: u64,
        arg1: Option<PgRef<'_, c_void>>,
        coordinate: Option<PgRef<'_, c_void>>,
    ) -> Result<(), SiftError> {
        let arg1_p = arg1.map_or(ptr::null_mut(), PgRef::as_ptr);
        let coord_p = coordinate.map_or(ptr::null_mut(), PgRef::as_ptr);
        unsafe {
            let st = agg_state_tail(self.0.as_ptr());
            c_try(|| {
                if kind == 1 {
                    sift_agg_par_node_initialize(st.par.cast(), arg1_p.cast(), coord_p.cast());
                } else if kind == 2 {
                    exec_agg_bind_params(self.0.as_ptr());
                    sift_agg_par_node_reinitialize(st.par.cast(), arg1_p.cast(), coord_p.cast());
                } else {
                    exec_agg_bind_params(self.0.as_ptr());
                    sift_agg_par_node_worker(st.par.cast(), coord_p.cast());
                }
                if !st.par.is_null() && sift_agg_par_node_attached(st.par.cast()) {
                    crate::host::sift_agg_fuse_detach(&mut st.arm);
                }
            })
        }
    }
}
pub(crate) fn open_scan_inputs<'a>(
    estate: PgRef<'a, PgExecutorState>,
    heap: &HostRel,
    index: Option<&HostRel>,
) -> Result<&'a mut CSiftAggInput, SiftError> {
    unsafe {
        let inp = mcxt_alloc0(mcxt_cur(), size_of::<CSiftAggInput>())?.cast::<CSiftAggInput>();
        c_try(|| {
            if let Some(idx) = index {
                sift_agg_input_init_rel(inp, ptr::from_ref(idx).cast_mut().cast());
            } else {
                sift_agg_input_init_table(inp, ptr::from_ref(heap).cast_mut().cast());
            }
            sift_agg_input_bind(inp, estate.as_ptr());
        })?;
        Ok(&mut *inp)
    }
}
pub(crate) type ScanVectors = [Cell<CSiftVec>; SIFT_AGG_MAX_COLS];
enum ScanColumns<'a> {
    Open(&'a mut CSiftAggInput, &'a ScanVectors),
    Held(&'a CSiftAggInput, &'a ScanVectors),
}
pub(crate) fn batch_cols_err(oid: u32) -> SiftError {
    SiftError::invariant(format!("the aggregate scan of relation {oid} reads more columns than a batch holds"))
}
unsafe extern "C" fn scan_column(arg: *mut c_void, col: *const CSiftAggInCol) -> *const CSiftVec {
    // SAFETY: batch setup calls synchronously and keeps only the vector addresses.
    let Some(want) = (unsafe { col.as_ref() }) else { return ptr::null() };
    match unsafe { &mut *arg.cast::<ScanColumns<'_>>() } {
        ScanColumns::Open(input, vectors) => {
            let slot = sift_rs_open_scan_slot_of(&mut input.col, &mut input.ncols, want);
            if slot < 0 {
                crate::common::pg_run_void(|| Err(batch_cols_err(input.indexoid)));
                return ptr::null();
            }
            vectors[slot as usize].as_ptr()
        }
        ScanColumns::Held(input, vectors) => input.col[..input.ncols.max(0) as usize]
            .iter()
            .position(|c| c.attno == want.attno)
            .map_or(ptr::null(), |i| vectors[i].as_ptr()),
    }
}
pub(crate) fn open_scan_batch_quals<'a>(
    spec: &CSiftAggSpec,
    inp: &mut CSiftAggInput,
    vectors: &'a ScanVectors,
) -> Result<Option<PgRef<'a, c_void>>, SiftError> {
    unsafe {
        let mut probe = *inp;
        probe.ncols = 0;
        let mut ctx = ScanColumns::Open(inp, vectors);
        let bq = c_try(|| {
            sift_agg_bq_open(
                mcxt_cur(),
                spec.vqual.cast(),
                (&raw const probe).cast(),
                scan_column as *const () as *mut c_void,
                ptr::from_mut(&mut ctx).cast(),
                spec.exec.cast(),
                spec.vqual_ordered,
            )
        })?;
        Ok(PgRef::from_raw(bq.cast()))
    }
}
pub(crate) fn open_scan_source<'a>(
    ops: &CSiftStoreOps,
    estate: PgRef<'a, PgExecutorState>,
    inp: &mut CSiftAggInput,
) -> Result<PgRef<'a, CSiftAggSource>, SiftError> {
    unsafe {
        let open_fn: unsafe extern "C" fn(*mut u8, *mut u8, *const u8, bool) -> *mut u8 =
            crate::abi::pg_leaves::fn_ptr(ops.open.cast());
        let src = c_try(|| open_fn(estate.as_ptr().cast(), ptr::from_mut(inp).cast(), ptr::null(), false))?;
        PgRef::from_raw(src.cast()).ok_or_else(|| SiftError::invariant("open_scan_source returned null"))
    }
}
pub(crate) fn load_scan_vectors(dst: &[Cell<CSiftVec>], columns: &[CSiftVec]) {
    for (i, slot) in dst.iter().enumerate() {
        slot.set(columns[i]);
    }
}
pub(crate) fn alloc_column_sources<'a>(
    root: PgRef<'a, HostPlannerInfo>,
    rel: PgRef<'a, RelOptInfo>,
) -> Result<&'a [CSiftAggRelSource], SiftError> {
    let mut nsrc: c_int = 0;
    let srcs = unsafe {
        c_try(|| crate::host::sift_agg_rel_sources_alloc(root.as_ptr().cast(), rel.as_ptr().cast(), &raw mut nsrc))?
    };
    Ok(unsafe { opt_slice(srcs, nsrc.max(0) as usize) })
}
pub(crate) fn check_column_clauses(
    vexpr_clauses: PgListRef<'_, c_void>,
    relid: u32,
    input: &mut CSiftAggInput,
) -> Result<bool, SiftError> {
    let mut vx = MaybeUninit::<CSiftAggVexpr>::uninit();
    unsafe {
        c_try(|| {
            sift_agg_vexpr_quals(
                mcxt_cur(),
                vexpr_clauses.as_ptr().cast(),
                relid,
                ptr::null_mut(),
                ptr::from_mut(input).cast(),
                vx.as_mut_ptr().cast(),
            )
        })
    }
}
pub(crate) fn column_type(heapoid: u32, att: i16) -> Result<(u32, i32, u32), SiftError> {
    let (mut ty, mut co, mut tm) = (0u32, 0u32, 0i32);
    unsafe {
        c_try(|| {
            get_atttypetypmodcoll(heapoid, att, &raw mut ty, &raw mut tm, &raw mut co);
        })?;
    }
    Ok((ty, tm, co))
}
pub(crate) fn pull_qual_columns(bq_clauses: PgListRef<'_, c_void>) -> Result<*mut PgBitmapset, SiftError> {
    let mut attrs = ptr::null_mut();
    unsafe { c_try(|| pull_varattnos(bq_clauses.as_ptr().cast(), SIFT_AGG_BQ_RELID, &raw mut attrs))? };
    Ok(attrs.cast())
}
pub(crate) fn bind_column_state(node: PgRef<'_, PgCustomScanState>, state: PgRef<'_, c_void>) {
    let _ = fast_set_state(opaque(node.as_ptr()), opaque(state.as_ptr()));
}
pub(crate) fn open_column_run(
    ss: PgRef<'_, ScanState>,
    in_ptr: &mut CSiftAggInput,
    vexpr_ptr: Option<PgRef<'_, c_void>>,
    bq_clauses: PgListRef<'_, c_void>,
    held: &ScanVectors,
    cx: McxtRef<'_>,
) -> Result<(*mut c_void, *mut CSiftBatchSel, *mut c_void), SiftError> {
    unsafe {
        let ss_opaque = PgRef::from_raw(ss.as_ptr().cast::<c_void>()).ok_or_else(|| SiftError::invariant("ss"))?;
        let estate = u64_p::<c_void>(css_info(ss_opaque)[2]);
        let vx_p = vexpr_ptr.map_or(ptr::null_mut(), PgRef::as_ptr);
        let rel = c_try(|| sift_agg_rel_open(estate.cast(), ptr::from_mut(in_ptr).cast(), vx_p.cast(), false))?;
        let (bs, bq) = if !bq_clauses.is_empty() {
            let bs = mcxt_alloc_aligned(cx.as_ptr(), size_of::<CSiftBatchSel>(), 64, true)?;
            let mut ctx = ScanColumns::Held(in_ptr, held);
            let bq = c_try(|| {
                sift_agg_bq_open(
                    cx.as_ptr(),
                    bq_clauses.as_ptr().cast(),
                    ptr::from_ref(in_ptr).cast(),
                    scan_column as *const () as *mut c_void,
                    ptr::from_mut(&mut ctx).cast(),
                    ptr::null(),
                    false,
                )
            })?;
            (bs.cast(), bq.cast())
        } else {
            (ptr::null_mut(), ptr::null_mut())
        };
        Ok((rel.cast(), bs, bq))
    }
}
pub(crate) fn open_scan_filter(bq: PgRef<'_, c_void>, bs: &mut CSiftBatchSel) -> Result<(), SiftError> {
    unsafe { c_try(|| crate::host::sift_agg_bq_filter(bq.as_ptr().cast(), ptr::from_mut(bs).cast())) }
}
pub(crate) unsafe fn column_state<T>(node: PgRef<'_, c_void>) -> *mut T {
    u64_p(fast_state(opaque(node.as_ptr())))
}
pub(crate) fn next_column_batch(src: PgRef<'_, CSiftAggSource>, batch: &mut CSiftAggBatch) -> Result<bool, SiftError> {
    unsafe {
        let src_r = &*src.as_ptr();
        c_try(|| if let Some(f) = src_r.next { f(src.as_ptr().cast(), ptr::from_mut(batch).cast()) } else { false })
    }
}
pub(crate) fn explain_column_scan(
    es: PgRef<'_, PgExplainState>,
    oid: u32,
    show_fetches: bool,
    fetches: u64,
) -> Result<(), SiftError> {
    unsafe {
        c_try(|| sift_agg_explain_index(es.as_ptr(), oid, false))?;
        if (fast_flags(opaque(es.as_ptr())) & 2) != 0 && show_fetches {
            c_try(|| ExplainPropertyUInteger(c"Rows Reread From Heap".as_ptr(), ptr::null(), fetches, es.as_ptr()))?;
        }
        Ok(())
    }
}
pub(crate) fn open_scan_close(src: PgRef<'_, CSiftAggSource>) -> Result<(), SiftError> {
    unsafe {
        let src_r = &*src.as_ptr();
        c_try(|| {
            if let Some(f) = src_r.close {
                f(src.as_ptr().cast());
            }
        })
    }
}
