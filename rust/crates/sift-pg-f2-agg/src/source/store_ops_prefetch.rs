use crate::common::{call_eb, result_to_status};
use crate::consts::SIFT_PF_WINDOW_GRANULES;
use crate::leaf::pg::{
    sift_f2as_pg_prefetch_cols, sift_f2as_pg_store_pf_granule_wanted, sift_f2as_pg_store_pf_remote_emit,
    sift_f2as_pg_store_pf_remote_op, sift_f2as_pg_store_pf_sel_info, sift_f2as_pg_zone_bind_quals_tramp,
    sift_f2as_pg_zone_compile_quals_tramp,
};
use crate::scan::unit_zones::sift_agg_scan_zones;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_PART_FLAG_INLINE_STREAM;
use sift_abi::handles::{SiftAggInput, SiftParPlan};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf};
use sift_f2_agg::scan::PrefetchSpans;
use sift_host::SiftError;
pub use sift_pg_agg_exec::shared::f2::prefetch::CSiftGpuOps;
use sift_pg_base::pg::frame::{global as pg_global, pg_result_out};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_col::f2::gpu_plan::CSiftGpuPlan;
use sift_pg_col::f2::gpu_plan_ops::{
    sift_gpu_f2_dict, sift_gpu_f2_free, sift_gpu_f2_keys, sift_gpu_f2_locate, sift_gpu_f2_part, sift_gpu_f2_tab_key,
    sift_gpu_f2_unload,
};
use sift_pg_f2_scope::shared::CSiftStoreQuals;
use sift_pg_f2_storage::storage::store::types_scan::{CSiftPartRead, CSiftStorePart};
const SIFT_TIER_PF_WINDOW_GRANULES: usize = 32;
use sift_pg_f2_storage::consts::SIFT_POINT_MAX_VALUES;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct F2ZoneOps {
    pub table_text: bool,
    pub table_star: bool,
    pub table_json: bool,
    pub batch_cols: c_int,
    pub in_keys_max: u32,
    pub compile_quals: unsafe extern "C" fn(*mut HostRel, *mut c_void, *mut c_void, *mut HostMemCtx) -> *mut c_void,
    pub bind_quals: unsafe extern "C" fn(*mut HostRel, *mut c_void, *mut sift_abi::PgExprContext),
    pub quals_keys: unsafe extern "C" fn(*const c_void, *mut *mut sift_pg_sys::pg::ScanKeyData, *mut c_int) -> bool,
    pub scan_table: unsafe extern "C" fn(
        *const c_void,
        *mut c_void,
        *mut HostRel,
        *const c_void,
        *mut c_void,
        *const u64,
        c_int,
        *mut c_void,
        *mut c_void,
        *const c_void,
        *mut c_void,
    ),
    pub scan_run: unsafe extern "C" fn(
        *const sift_abi::handles::SiftAggSpec,
        *mut sift_abi::handles::SiftAggGroup,
        *mut HostRel,
        *mut HostRel,
        *mut sift_pg_sys::pg::ScanKeyData,
        c_int,
        *mut sift_abi::HostSnap,
        *const u64,
        c_int,
        *const sift_abi::handles::SiftScopeRouter,
        *mut sift_abi::handles::SiftAggScanStats,
        *mut sift_abi::handles::SiftAggStarRun,
        *const c_void,
        *mut c_void,
    ),
    pub scan_arms: unsafe extern "C" fn(
        *mut c_void,
        *const c_void,
        *mut c_void,
        *mut HostRel,
        *mut c_void,
        c_int,
        *mut sift_abi::HostSnap,
    ),
}
use sift_pg_agg_exec::abi::{
    par::CSiftParPartHdr,
    spec::{CSiftAggScanStats, CSiftAggSpec},
    win_topn::{CSiftStoreParOps, ScanEmit},
};
use sift_pg_agg_exec::group::abi::CSiftAggGroup;
unsafe extern "C" fn zone_quals_keys(
    q: *const c_void,
    keys: *mut *mut sift_pg_sys::pg::ScanKeyData,
    nkeys: *mut c_int,
) -> bool {
    unsafe {
        let q = q.cast::<CSiftStoreQuals>();
        if !(*q).possible {
            return false;
        }
        *keys = (*q).keys;
        *nkeys = (*q).nkeys;
        true
    }
}
use crate::leaf::trampolines::{
    sift_agg_scan_morsel_begin, sift_agg_scan_morsel_set_cdview, sift_agg_scan_morsel_stream, sift_agg_scan_plan,
    sift_agg_scan_plan_stream, sift_agg_scan_run_arms, sift_agg_scan_table,
};
use sift_pg_f2_storage::storage::root::scan::par::sift_f2_plan_window;
unsafe extern "C" {
    fn sift_agg_scan_begin(
        spec: *const CSiftAggSpec,
        heap: *mut HostRel,
        index: *mut HostRel,
        keys: *mut sift_pg_sys::pg::ScanKeyData,
        nkeys: c_int,
        quals: *const sift_abi::handles::SiftStoreQuals,
        snap: *mut sift_abi::HostSnap,
        stats: *mut CSiftAggScanStats,
        star: *mut sift_abi::handles::SiftAggStarRun,
        rows: *mut sift_abi::handles::SiftAggRows,
        emit: Option<ScanEmit>,
        emit_arg: *mut c_void,
    ) -> *mut sift_abi::handles::SiftAggScan;
}
sift_pg_base::pg_extern! {
    fn sift_agg_scan_run_ext(spec: *const sift_abi::handles::SiftAggSpec, g: *mut sift_abi::handles::SiftAggGroup, heap: *mut HostRel, index: *mut HostRel, keys: *mut sift_pg_sys::pg::ScanKeyData, nkeys: c_int, snap: *mut sift_abi::HostSnap, skip: *const u64, nskip: c_int, router: *const sift_abi::handles::SiftScopeRouter, stats: *mut sift_abi::handles::SiftAggScanStats, star: *mut sift_abi::handles::SiftAggStarRun, next_chunk: *const c_void, chunk_arg: *mut c_void);
    fn sift_agg_scan_morsel(s: *mut sift_abi::handles::SiftAggScan, into: *mut CSiftAggGroup, ref_p: *const CSiftParPartHdr, first: u32, n: u32);
    fn sift_agg_scan_unmatched(s: *mut sift_abi::handles::SiftAggScan);
    fn sift_agg_scan_end(s: *mut sift_abi::handles::SiftAggScan);
    fn sift_f2_agg_source_par_plan(estate: *mut sift_abi::PgExecutorState, input: *const SiftAggInput, out: *mut SiftParPlan);
}
#[unsafe(no_mangle)]
pub static sift_f2_gpu_ops: CSiftGpuOps = CSiftGpuOps {
    plan: sift_gpu_f2_plan,
    free: sift_gpu_f2_free,
    load: sift_gpu_f2_load,
    unload: sift_gpu_f2_unload,
    keys: sift_gpu_f2_keys,
    tab_key: sift_gpu_f2_tab_key,
    part: sift_gpu_f2_part,
    dict: sift_gpu_f2_dict,
    locate: sift_gpu_f2_locate,
};
#[unsafe(no_mangle)]
pub static sift_f2_zone_ops: F2ZoneOps = F2ZoneOps {
    table_text: true,
    table_star: true,
    table_json: true,
    batch_cols: 0,
    in_keys_max: SIFT_POINT_MAX_VALUES as u32,
    compile_quals: sift_f2as_pg_zone_compile_quals_tramp,
    bind_quals: sift_f2as_pg_zone_bind_quals_tramp,
    quals_keys: zone_quals_keys,
    scan_table: sift_agg_scan_table,
    scan_run: sift_agg_scan_run_ext,
    scan_arms: sift_agg_scan_run_arms,
};
#[unsafe(no_mangle)]
pub static sift_f2_par_ops: CSiftStoreParOps = CSiftStoreParOps {
    begin: Some(sift_agg_scan_begin),
    plan: Some(sift_agg_scan_plan),
    morsel_begin: Some(sift_agg_scan_morsel_begin),
    morsel: Some(sift_agg_scan_morsel),
    unmatched: Some(sift_agg_scan_unmatched),
    end: Some(sift_agg_scan_end),
    zones: Some(sift_agg_scan_zones),
    source_plan: Some(sift_f2_agg_source_par_plan),
    plan_window: Some(sift_f2_plan_window),
    plan_stream: Some(sift_agg_scan_plan_stream),
    morsel_begin_stream: Some(sift_agg_scan_morsel_stream),
    morsel_set_cdview: Some(sift_agg_scan_morsel_set_cdview),
};
pub unsafe fn sift_store_prefetch_was_offered(r: *mut c_void, g: u32, answered: *mut bool) -> bool {
    if r.is_null() || answered.is_null() {
        return false;
    }
    unsafe {
        let r = &mut *r.cast::<CSiftPartRead>();
        let cur0 = r.pf_check_cur as usize;
        let n = r.pf_nchecked as usize;
        let cur = cur0 + r.pf_checked_g[cur0..n].partition_point(|&x| x < g);
        if cur < n && r.pf_checked_g[cur] == g {
            *answered = r.pf_checked_ans[cur];
            r.pf_check_cur = (cur + 1) as u8;
            return true;
        }
        r.pf_check_cur = cur as u8;
        false
    }
}
unsafe fn emit_prefetch_spans(p: *mut c_void, spans: &[[u32; 2]]) -> Result<(), SiftError> {
    unsafe {
        let sp = &*p.cast::<CSiftStorePart>();
        let o = &*(*sp.s).o;
        let r = &mut *sp.r;
        let pin = &*sp.pin;
        let (part, dir) = (pin.part, pin.gdir);
        let flags: u32 = (*part).hdr().flags;
        if !spans.is_empty()
            && !dir.is_null()
            && o.pinwin.is_null()
            && (flags & SIFT_PART_FLAG_INLINE_STREAM) == 0
            && !r.has_cands
        {
            let remote = (*part).remote;
            let grans = o.grans;
            if !remote.is_null() {
                let enq = call_eb(|eb| sift_f2as_pg_store_pf_remote_emit(p, spans.as_ptr(), spans.len() as i32, eb))?;
                if enq && !grans.is_null() {
                    (*grans).aio_batches += 1;
                }
            } else {
                let (mut dense, mut selective) = (false, false);
                sift_f2as_pg_store_pf_sel_info(p, &mut dense, &mut selective);
                if r.pf_win == 0 || dense {
                    let sel = o.npreds > 0 && selective;
                    let want: *const bool = if sel {
                        r.phys_pred_want
                    } else if r.all_phys_want {
                        ptr::null()
                    } else {
                        r.phys_want
                    };
                    let pf = call_eb(|eb| {
                        sift_f2as_pg_prefetch_cols(
                            o.rel,
                            part,
                            dir,
                            spans.as_ptr(),
                            spans.len() as i32,
                            want,
                            !sel && !o.tids_unneeded,
                            eb,
                        )
                    })?;
                    if pf > 0 && !grans.is_null() {
                        (*grans).aio_batches += 1;
                        (*grans).aio_blocks += pf;
                    }
                }
            }
        }
        r.pf_win += 1;
        Ok(())
    }
}
pub(crate) unsafe fn sift_r3_rs_store_prefetch_window(p: *mut c_void, cur_g: u32, err: *mut SiftErrBuf) {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let Some(sp) = p.cast::<CSiftStorePart>().as_ref() else {
                return Ok(());
            };
            if sp.r.is_null() || sp.pin.is_null() {
                return Ok(());
            }
            let r = &mut *sp.r;
            let s = &*sp.s;
            if !r.order.is_null() || s.replaying || r.has_cands {
                return Ok(());
            }
            let is_remote = !(*(*sp.pin).part).remote.is_null();
            let span = r.span;
            let nspans = r.nspans;
            let spans_items = r.spans.items;
            let mut pf_span = r.pf_span;
            let mut pf_g = r.pf_g;
            let win = if is_remote { SIFT_TIER_PF_WINDOW_GRANULES } else { SIFT_PF_WINDOW_GRANULES };
            if pf_span < span {
                pf_span = span;
                pf_g = cur_g;
            }
            if pf_span >= nspans {
                return Ok(());
            }
            r.pf_nchecked = 0u8;
            r.pf_check_cur = 0u8;
            let mut spans = PrefetchSpans::<SIFT_TIER_PF_WINDOW_GRANULES>::new();
            let mut taken = 0usize;
            for cur_span in pf_span..nspans {
                if taken >= win {
                    break;
                }
                let item = *spans_items.add(cur_span as usize);
                let mut lo = if cur_span == span { pf_g.max(cur_g) } else { pf_g };
                let hi = item[1];
                if lo < item[0] {
                    lo = item[0];
                }
                let take = (hi.saturating_sub(lo) as usize).min(win.saturating_sub(taken)) as u32;
                for g in lo..lo + take {
                    if call_eb(|eb| sift_f2as_pg_store_pf_granule_wanted(p, g, &mut *eb))? {
                        spans.push(g);
                    }
                }
                lo += take;
                taken += take as usize;
                pf_g = lo;
                if pf_g >= hi {
                    pf_span = cur_span + 1;
                    pf_g = if pf_span < nspans { (*spans_items.add(pf_span as usize))[0] } else { 0 };
                }
            }
            r.pf_span = pf_span;
            r.pf_g = pf_g;
            emit_prefetch_spans(p, &spans.spans[..spans.len])
        })();
        let _ = result_to_status(err, res);
    }
}
pub(crate) unsafe fn sift_r3_rs_store_prefetch_morsel(p: *mut c_void, g_lo: u32, g_hi: u32, err: *mut SiftErrBuf) {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let Some(sp) = p.cast::<CSiftStorePart>().as_ref() else {
                return Ok(());
            };
            if g_lo >= g_hi || sp.pin.is_null() || sp.r.is_null() {
                return Ok(());
            }
            let r = &mut *sp.r;
            if (*sp.s).replaying || r.has_cands {
                return Ok(());
            }
            let is_remote = !(*(*sp.pin).part).remote.is_null();
            let win = if is_remote { SIFT_TIER_PF_WINDOW_GRANULES } else { SIFT_PF_WINDOW_GRANULES };
            r.pf_nchecked = 0u8;
            r.pf_check_cur = 0u8;
            let mut spans = PrefetchSpans::<SIFT_TIER_PF_WINDOW_GRANULES>::new();
            for g in g_lo..g_hi.min(g_lo.saturating_add(win as u32)) {
                if call_eb(|eb| sift_f2as_pg_store_pf_granule_wanted(p, g, &mut *eb))? {
                    spans.push(g);
                }
            }
            emit_prefetch_spans(p, &spans.spans[..spans.len])
        })();
        let _ = result_to_status(err, res);
    }
}
pub(crate) unsafe fn sift_r3_rs_store_prefetch_advance(p: *mut c_void, cur_g: u32, err: &mut SiftErrBuf) {
    let store_part = p.cast::<CSiftStorePart>();
    unsafe {
        if !p.is_null() && !(*store_part).remote_pf.is_null() && !(*store_part).pin.is_null() {
            sift_f2as_pg_store_pf_remote_op(p, cur_g, false, err);
        }
    }
}
pub(crate) unsafe fn sift_r3_rs_store_prefetch_close(p: *mut c_void, err: &mut SiftErrBuf) {
    let store_part = p.cast::<CSiftStorePart>();
    unsafe {
        if !p.is_null() && !(*store_part).remote_pf.is_null() {
            sift_f2as_pg_store_pf_remote_op(p, 0, true, err);
        }
    }
}

unsafe extern "C" fn sift_gpu_f2_plan(q: *const c_void, mcxt: *mut HostMemCtx) -> *mut c_void {
    unsafe {
        let query = &*q.cast::<sift_pg_col::f2::gpu_plan::CSiftGpuQueryFull>();
        pg_result_out(query.rel, ptr::null_mut(), |out| {
            let plan = sift_pg_col::f2::gpu_plan::sift_rs_gpu_f2_plan(query, McxtRef::from_raw(mcxt))?;
            *out = ptr::from_mut(plan).cast();
            Ok(())
        })
    }
}
unsafe extern "C" fn sift_gpu_f2_load(
    p: *mut c_void,
    g0: u32,
    gmax: u32,
    max_bytes: u64,
    resident: *const u8,
    g1: *mut u32,
    why: *mut *const c_char,
) -> bool {
    unsafe {
        pg_global::result_out(false, |ok_out| {
            let plan = &mut *p.cast::<CSiftGpuPlan>();
            let count = plan.ngran as usize * plan.ncols as usize;
            let resident = sift_pg_base::guard::opt_slice(resident, count);
            let (end_g, reason) = sift_pg_col::f2::gpu_plan_ops::load_granules(plan, g0..gmax, max_bytes, resident)?;
            *g1 = end_g;
            *ok_out = reason.is_none();
            if let Some(reason) = reason {
                sift_pg_base::guard::write_opt(why, reason.as_ptr());
            }
            Ok(())
        })
    }
}
