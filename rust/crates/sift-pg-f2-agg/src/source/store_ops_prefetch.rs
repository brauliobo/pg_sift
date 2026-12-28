use crate::common::{err_failed, err_status};
use crate::consts::SIFT_PF_WINDOW_GRANULES;
use crate::leaf::pg::{
    SiftF2asPgPrefetchColsArgs, sift_f2as_pg_prefetch_cols, sift_f2as_pg_proj_sort_offered,
    sift_f2as_pg_store_pf_granule_wanted, sift_f2as_pg_store_pf_remote_emit,
    sift_f2as_pg_store_pf_remote_op, sift_f2as_pg_store_pf_sel_info,
    sift_f2as_pg_zone_bind_quals_tramp, sift_f2as_pg_zone_compile_quals_tramp,
};
use crate::scan::unit_zones::sift_agg_scan_zones;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_PART_FLAG_INLINE_STREAM;
use sift_abi::handles::{SiftAggInput, SiftParPlan};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::PrefetchSpans;
pub use sift_pg_agg_exec::shared::f2::prefetch::CSiftGpuOps;
use sift_pg_col::f2::gpu_plan_ops::{
    sift_gpu_f2_covers, sift_gpu_f2_dict, sift_gpu_f2_free, sift_gpu_f2_keys, sift_gpu_f2_locate,
    sift_gpu_f2_part, sift_gpu_f2_tab_key, sift_gpu_f2_unload,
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
    pub compile_quals: unsafe extern "C" fn(
        *mut HostRel,
        *mut c_void,
        *mut c_void,
        *mut HostMemCtx,
    ) -> *mut c_void,
    pub bind_quals: unsafe extern "C" fn(*mut HostRel, *mut c_void, *mut sift_abi::PgExprContext),
    pub quals_keys: unsafe extern "C" fn(
        *const c_void,
        *mut *mut sift_abi::handles::ScanKeyData,
        *mut c_int,
    ) -> bool,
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
        *mut sift_abi::handles::ScanKeyData,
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
    keys: *mut *mut sift_abi::handles::ScanKeyData,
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
use sift_pg_f2_storage::storage::root::scan::par::sift_f2_plan_window;
unsafe extern "C" fn sift_gpu_f2_plan(q: *const c_void, mcxt: *mut HostMemCtx) -> *mut c_void {
    unsafe { sift_pg_col::f2::gpu_plan_ops::sift_gpu_f2_plan(q, mcxt).cast() }
}
unsafe extern "C" fn sift_gpu_f2_load(
    p: *mut c_void,
    g0: u32,
    gmax: u32,
    max_bytes: u64,
    resident: *const u8,
    g1: *mut u32,
    why: *mut *const core::ffi::c_char,
) -> bool {
    unsafe {
        sift_pg_col::f2::gpu_plan_ops::sift_gpu_f2_load(
            p.cast(),
            g0,
            gmax,
            max_bytes,
            resident,
            g1,
            why,
        )
    }
}
use crate::leaf::trampolines::{
    sift_agg_scan_morsel_begin, sift_agg_scan_morsel_set_cdview, sift_agg_scan_morsel_stream,
    sift_agg_scan_plan, sift_agg_scan_plan_stream, sift_agg_scan_run_arms, sift_agg_scan_table,
};
unsafe extern "C" {
    fn sift_agg_scan_begin(
        spec: *const CSiftAggSpec,
        heap: *mut HostRel,
        index: *mut HostRel,
        keys: *mut sift_abi::handles::ScanKeyData,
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
    fn sift_agg_scan_run_ext(spec: *const sift_abi::handles::SiftAggSpec, g: *mut sift_abi::handles::SiftAggGroup, heap: *mut HostRel, index: *mut HostRel, keys: *mut sift_abi::handles::ScanKeyData, nkeys: c_int, snap: *mut sift_abi::HostSnap, skip: *const u64, nskip: c_int, router: *const sift_abi::handles::SiftScopeRouter, stats: *mut sift_abi::handles::SiftAggScanStats, star: *mut sift_abi::handles::SiftAggStarRun, next_chunk: *const c_void, chunk_arg: *mut c_void);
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
    covers: sift_gpu_f2_covers,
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
        let r = r.cast::<CSiftPartRead>();
        let mut cur = (*r).pf_check_cur as usize;
        let n = (*r).pf_nchecked as usize;
        while cur < n && (*r).pf_checked_g[cur] < g {
            cur += 1;
        }
        if cur < n && (*r).pf_checked_g[cur] == g {
            *answered = (*r).pf_checked_ans[cur];
            (*r).pf_check_cur = (cur + 1) as u8;
            return true;
        }
        (*r).pf_check_cur = cur as u8;
        false
    }
}
unsafe fn emit_prefetch_spans(p: *mut c_void, spans: &[[u32; 2]], err: &mut SiftErrBuf) {
    let store_part = p.cast::<CSiftStorePart>();
    unsafe {
        let s = (*store_part).s;
        let o = (*s).o;
        let r = (*store_part).r;
        let pin = (*store_part).pin;
        let (part, dir) = ((*pin).part, (*pin).gdir);
        let flags: u32 = (*part).hdr.flags;
        let has_cands: bool = (*r).has_cands;
        let pinwin = (*o).pinwin;
        if !spans.is_empty()
            && !dir.is_null()
            && pinwin.is_null()
            && (flags & SIFT_PART_FLAG_INLINE_STREAM) == 0
            && !has_cands
        {
            let remote = (*part).remote;
            let grans = (*o).grans;
            if !remote.is_null() {
                let enq =
                    sift_f2as_pg_store_pf_remote_emit(p, spans.as_ptr(), spans.len() as i32, err);
                if !err_failed(err) && enq && !grans.is_null() {
                    (*grans).aio_batches += 1;
                }
            } else {
                let pf_win: u32 = (*r).pf_win;
                let (mut dense, mut selective) = (false, false);
                sift_f2as_pg_store_pf_sel_info(p, &mut dense, &mut selective);
                if pf_win == 0 || dense {
                    let npreds: c_int = (*o).npreds;
                    let sel = npreds > 0 && selective;
                    let want: *const bool = if sel {
                        (*r).phys_pred_want
                    } else if (*r).all_phys_want {
                        ptr::null()
                    } else {
                        (*r).phys_want
                    };
                    let tids_unneeded: bool = (*o).tids_unneeded;
                    let rel: *mut HostRel = (*o).rel;
                    let pf = sift_f2as_pg_prefetch_cols(SiftF2asPgPrefetchColsArgs {
                        rel,
                        part,
                        dir,
                        spans: spans.as_ptr(),
                        ns: spans.len() as i32,
                        want,
                        want_tids: !sel && !tids_unneeded,
                        err,
                    });
                    if !err_failed(err) && pf > 0 && !grans.is_null() {
                        (*grans).aio_batches += 1;
                        (*grans).aio_blocks += pf;
                    }
                }
            }
        }
        (*r).pf_win += 1;
    }
}
pub(crate) unsafe fn sift_r3_rs_store_prefetch_window(
    p: *mut c_void,
    cur_g: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let store_part = p.cast::<CSiftStorePart>();
    (|| unsafe {
        if p.is_null() {
            return;
        }
        let r = (*store_part).r;
        let s = (*store_part).s;
        let pin = (*store_part).pin;
        if r.is_null() || !(*r).order.is_null() || (*s).replaying || pin.is_null() || (*r).has_cands
        {
            return;
        }
        let is_remote = !(*(*pin).part).remote.is_null();
        let span: c_int = (*r).span;
        let nspans: c_int = (*r).nspans;
        let spans_items: *const [u32; 2] = (*r).spans.items;
        let mut pf_span: c_int = (*r).pf_span;
        let mut pf_g: u32 = (*r).pf_g;
        let win = if is_remote {
            SIFT_TIER_PF_WINDOW_GRANULES
        } else {
            SIFT_PF_WINDOW_GRANULES
        };
        if pf_span < span {
            pf_span = span;
            pf_g = cur_g;
        }
        if pf_span >= nspans {
            return;
        }
        (*r).pf_nchecked = 0u8;
        (*r).pf_check_cur = 0u8;
        let mut spans = PrefetchSpans::<SIFT_TIER_PF_WINDOW_GRANULES>::new();
        let mut taken = 0usize;
        while pf_span < nspans && taken < win {
            let sp = *spans_items.add(pf_span as usize);
            let mut lo = if pf_span == span {
                pf_g.max(cur_g)
            } else {
                pf_g
            };
            let hi = sp[1];
            if lo < sp[0] {
                lo = sp[0];
            }
            while lo < hi && taken < win {
                let want = sift_f2as_pg_store_pf_granule_wanted(p, lo, &mut *err);
                return_on_error!(err);
                if want {
                    spans.push(lo);
                }
                lo += 1;
                taken += 1;
            }
            pf_g = lo;
            if pf_g >= hi {
                pf_span += 1;
                pf_g = if pf_span < nspans {
                    (*spans_items.add(pf_span as usize))[0]
                } else {
                    0
                };
            }
        }
        (*r).pf_span = pf_span;
        (*r).pf_g = pf_g;
        emit_prefetch_spans(p, &spans.spans[..spans.len], &mut *err);
    })();
    err_status(err)
}
pub(crate) unsafe fn sift_r3_rs_store_prefetch_morsel(
    p: *mut c_void,
    g_lo: u32,
    g_hi: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let store_part = p.cast::<CSiftStorePart>();
    (|| unsafe {
        if p.is_null() || g_lo >= g_hi {
            return;
        }
        let pin = (*store_part).pin;
        let r = (*store_part).r;
        let s = (*store_part).s;
        if pin.is_null() || r.is_null() || (*s).replaying || (*r).has_cands {
            return;
        }
        let is_remote = !(*(*pin).part).remote.is_null();
        let win = if is_remote {
            SIFT_TIER_PF_WINDOW_GRANULES
        } else {
            SIFT_PF_WINDOW_GRANULES
        };
        (*r).pf_nchecked = 0u8;
        (*r).pf_check_cur = 0u8;
        let mut spans = PrefetchSpans::<SIFT_TIER_PF_WINDOW_GRANULES>::new();
        let mut taken = 0usize;
        let mut g = g_lo;
        while g < g_hi && taken < win {
            let want = sift_f2as_pg_store_pf_granule_wanted(p, g, &mut *err);
            return_on_error!(err);
            if want {
                spans.push(g);
            }
            g += 1;
            taken += 1;
        }
        emit_prefetch_spans(p, &spans.spans[..spans.len], &mut *err);
    })();
    err_status(err)
}
pub(crate) unsafe fn sift_r3_rs_store_prefetch_advance(
    p: *mut c_void,
    cur_g: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let store_part = p.cast::<CSiftStorePart>();
    unsafe {
        if !p.is_null() && !(*store_part).remote_pf.is_null() && !(*store_part).pin.is_null() {
            sift_f2as_pg_store_pf_remote_op(p, cur_g, false, err);
        }
    }
    err_status(err)
}
pub(crate) unsafe fn sift_r3_rs_store_prefetch_close(
    p: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let store_part = p.cast::<CSiftStorePart>();
    unsafe {
        if !p.is_null() && !(*store_part).remote_pf.is_null() {
            sift_f2as_pg_store_pf_remote_op(p, 0, true, err);
        }
    }
    err_status(err)
}
pub unsafe fn sift_agg_proj_sort_offered(rel: *const sift_abi::HostRel) -> bool {
    if rel.is_null() {
        return false;
    }
    unsafe { sift_f2as_pg_proj_sort_offered(rel) }
}
