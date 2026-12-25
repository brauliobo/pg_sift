//! C-ABI FFI cutover for:
//! - `src/col/f2/store/prefetch.c` (`col/f2/store/scan_int.h`)
//! - `src/col/f2/store/ops_proj.c` (`core/store/ops.h`)
//! - `src/col/f2/store/ops_gpu.c` (`core/store/ops.h`)
//! - `src/col/f2/store/ops_zone.c` (`core/store/ops.h`)

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::format::SIFT_PART_FLAG_INLINE_STREAM;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::PrefetchSpans;
use sift_gpu::{SiftVkKey, SiftVkTabKey};

use crate::f2d_storage_ffi::abi_structs::{CSiftF2PartPin, CSiftPartDesc};
use crate::f2e_f2agg_ffi::unit_zones::{CSiftUnitZone, sift_agg_scan_zones};
use crate::r3_col_ffi::gpu_plan::{CSiftGpuDictView, CSiftGpuPlan};
use crate::r3_col_ffi::gpu_plan_ops::{
    sift_gpu_f2_covers, sift_gpu_f2_dict, sift_gpu_f2_free, sift_gpu_f2_keys, sift_gpu_f2_locate,
    sift_gpu_f2_part, sift_gpu_f2_tab_key, sift_gpu_f2_unload,
};
use crate::r3_f2as_ffi::pg_leaf::{
    rd_off, sift_f2as_pg_prefetch_cols, sift_f2as_pg_proj_sort_offered,
    sift_f2as_pg_store_pf_granule_wanted, sift_f2as_pg_store_pf_remote_emit,
    sift_f2as_pg_store_pf_remote_op, sift_f2as_pg_store_pf_sel_info,
    sift_f2as_pg_zone_bind_quals_tramp, sift_f2as_pg_zone_compile_quals_tramp, wr_off,
};
use crate::r3_f2as_ffi::{err_failed, err_status};

const SIFT_PF_WINDOW_GRANULES: usize = 8;
const SIFT_TIER_PF_WINDOW_GRANULES: usize = 32;
const SIFT_POINT_MAX_VALUES: u32 = 4096;

// Verified byte offsets in `SiftStorePart`, `SiftPartRead`, `SiftStoreScan`, `SiftStoreScanOpts`, `SiftPart`, `SiftStoreQuals`.
const OFF_SP_S: usize = 0;
const OFF_SP_PIN: usize = 48;
const OFF_SP_REMOTE_PF: usize = 88;
const OFF_SP_R: usize = 104;

const OFF_PR_ORDER: usize = 3616;
const OFF_PR_HAS_CANDS: usize = 472;
const OFF_PR_SPANS_ITEMS: usize = 16; // SiftF2Spans.items at offset 0 of spans (offset 16 of SiftPartRead)
const OFF_PR_NSPANS: usize = 152;
const OFF_PR_SPAN: usize = 156;
const OFF_PR_PF_SPAN: usize = 164;
const OFF_PR_PF_G: usize = 168;
const OFF_PR_PF_WIN: usize = 172;
const OFF_PR_PF_CHECKED_G: usize = 176;
const OFF_PR_PF_CHECKED_ANS: usize = 304;
const OFF_PR_PF_NCHECKED: usize = 336;
const OFF_PR_PF_CHECK_CUR: usize = 337;
const OFF_PR_PHYS_WANT: usize = 352;
const OFF_PR_PHYS_PRED_WANT: usize = 360;
const OFF_PR_ALL_PHYS_WANT: usize = 368;

const OFF_SS_O: usize = 0;
const OFF_SS_REPLAYING: usize = 4464;

const OFF_SO_REL: usize = 0;
const OFF_SO_NPREDS: usize = 40;
const OFF_SO_TIDS_UNNEEDED: usize = 160;
const OFF_SO_PINWIN: usize = 168;
const OFF_SO_GRANS: usize = 240;

const OFF_PART_HDR_FLAGS: usize = 12;
const OFF_PART_REMOTE: usize = 176;
const OFF_GRANS_AIO_BATCHES: usize = 168;
const OFF_GRANS_AIO_BLOCKS: usize = 176;

const OFF_SQ_KEYS: usize = 0;
const OFF_SQ_NKEYS: usize = 8;
const OFF_SQ_POSSIBLE: usize = 28;

/// C-ABI mirror of `SiftGpuOps` (`src/core/store/ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGpuOps {
    pub plan: unsafe extern "C" fn(*const c_void, *mut HostMemCtx) -> *mut c_void,
    pub free: unsafe extern "C" fn(*mut CSiftGpuPlan),
    pub load: unsafe extern "C" fn(
        *mut c_void,
        u32,
        u32,
        u64,
        *const u8,
        *mut u32,
        *mut *const i8,
    ) -> bool,
    pub unload: unsafe extern "C" fn(*mut CSiftGpuPlan),
    pub keys: unsafe extern "C" fn(*const CSiftGpuPlan, *mut SiftVkKey),
    pub tab_key: unsafe extern "C" fn(*const CSiftGpuPlan, u32, u32, *mut SiftVkTabKey),
    pub part: unsafe extern "C" fn(*const CSiftGpuPlan, u32, *mut u32, *mut u32),
    pub dict: unsafe extern "C" fn(*const CSiftGpuPlan, u32, c_int) -> CSiftGpuDictView,
    pub locate: unsafe extern "C" fn(*const CSiftGpuPlan, u32, *mut u32, *mut u64, *mut u32),
    pub covers: unsafe extern "C" fn(*const CSiftGpuPlan, u64) -> bool,
}

/// C-ABI mirror of `SiftZoneOps` (`src/core/store/ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftZoneOps {
    pub table_text: bool,
    pub table_star: bool,
    pub table_json: bool,
    pub batch_cols: c_int,
    pub in_keys_max: u32,
    pub compile_quals:
        unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut HostMemCtx) -> *mut c_void,
    pub bind_quals: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void),
    pub quals_keys: unsafe extern "C" fn(*const c_void, *mut *mut c_void, *mut c_int) -> bool,
    pub scan_table: unsafe extern "C" fn(
        *const c_void,
        *mut c_void,
        *mut c_void,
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
        *const c_void,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        c_int,
        *mut c_void,
        *const u64,
        c_int,
        *const c_void,
        *mut c_void,
        *mut c_void,
        *const c_void,
        *mut c_void,
    ),
    pub scan_arms: unsafe extern "C" fn(
        *mut c_void,
        *const c_void,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        c_int,
        *mut c_void,
    ),
}

/// C-ABI mirror of `SiftStoreParOps` (`src/core/store/ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStoreParOps {
    pub begin: unsafe extern "C" fn(
        *const c_void,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        c_int,
        *const c_void,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *const c_void,
        *mut c_void,
    ) -> *mut c_void,
    pub plan: unsafe extern "C" fn(*mut c_void, *const c_void, *mut c_void),
    pub morsel_begin: unsafe extern "C" fn(*mut c_void, *const u64, u32),
    pub morsel: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void, u32, u32),
    pub unmatched: unsafe extern "C" fn(*mut c_void),
    pub end: unsafe extern "C" fn(*mut c_void),
    pub zones: unsafe extern "C" fn(*mut c_void, *const c_void, i16, *mut CSiftUnitZone) -> bool,
    pub source_plan: unsafe extern "C" fn(*mut c_void, *const c_void, *mut c_void),
    pub plan_window: unsafe extern "C" fn() -> usize,
    pub plan_stream:
        unsafe extern "C" fn(*mut c_void, *const c_void, usize, *const c_void, *mut c_void),
    pub morsel_begin_stream: unsafe extern "C" fn(*mut c_void, *const c_void, *mut c_void),
    pub morsel_set_cdview: unsafe extern "C" fn(*mut c_void, *const c_void, *mut c_void),
}

unsafe extern "C" fn zone_quals_keys(
    q: *const c_void,
    keys: *mut *mut c_void,
    nkeys: *mut c_int,
) -> bool {
    unsafe {
        if !rd_off::<bool>(q, OFF_SQ_POSSIBLE) {
            return false;
        }
        *keys = rd_off(q, OFF_SQ_KEYS);
        *nkeys = rd_off(q, OFF_SQ_NKEYS);
        true
    }
}

use crate::f2d_storage_ffi::f2_root_scan_ffi::par::sift_f2_plan_window;

unsafe extern "C" fn sift_gpu_f2_plan(q: *const c_void, mcxt: *mut HostMemCtx) -> *mut c_void {
    // SAFETY: direct Rust call to `r3_col_ffi::gpu_plan_ops::sift_gpu_f2_plan`.
    unsafe { crate::r3_col_ffi::gpu_plan_ops::sift_gpu_f2_plan(q, mcxt).cast() }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn sift_gpu_f2_load(
    p: *mut c_void,
    g0: u32,
    gmax: u32,
    max_bytes: u64,
    resident: *const u8,
    g1: *mut u32,
    why: *mut *const i8,
) -> bool {
    // SAFETY: direct Rust call to `r3_col_ffi::gpu_plan_ops::sift_gpu_f2_load`.
    unsafe {
        crate::r3_col_ffi::gpu_plan_ops::sift_gpu_f2_load(
            p.cast(),
            g0,
            gmax,
            max_bytes,
            resident,
            g1,
            why.cast(),
        )
    }
}

use super::trampolines::{
    sift_agg_scan_morsel_begin, sift_agg_scan_morsel_set_cdview, sift_agg_scan_morsel_stream,
    sift_agg_scan_plan, sift_agg_scan_plan_stream, sift_agg_scan_run_arms, sift_agg_scan_table,
};

unsafe extern "C" {
    fn sift_agg_scan_run_ext(
        spec: *const c_void,
        g: *mut c_void,
        heap: *mut c_void,
        index: *mut c_void,
        keys: *mut c_void,
        nkeys: c_int,
        snap: *mut c_void,
        skip: *const u64,
        nskip: c_int,
        router: *const c_void,
        stats: *mut c_void,
        star: *mut c_void,
        next_chunk: *const c_void,
        chunk_arg: *mut c_void,
    );
    fn sift_agg_scan_begin(
        spec: *const c_void,
        heap: *mut c_void,
        index: *mut c_void,
        keys: *mut c_void,
        nkeys: c_int,
        quals: *const c_void,
        snap: *mut c_void,
        stats: *mut c_void,
        star: *mut c_void,
        rows: *mut c_void,
        emit: *const c_void,
        emit_arg: *mut c_void,
    ) -> *mut c_void;
    fn sift_agg_scan_morsel(
        s: *mut c_void,
        into: *mut c_void,
        ref_p: *const c_void,
        first: u32,
        n: u32,
    );
    fn sift_agg_scan_unmatched(s: *mut c_void);
    fn sift_agg_scan_end(s: *mut c_void);
    fn sift_f2_agg_source_par_plan(estate: *mut c_void, input: *const c_void, out: *mut c_void);
}

/// Exported `SiftGpuOps` vtable (`ops_gpu.c`).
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

/// Exported `SiftZoneOps` vtable (`ops_zone.c`).
#[unsafe(no_mangle)]
pub static sift_f2_zone_ops: CSiftZoneOps = CSiftZoneOps {
    table_text: true,
    table_star: true,
    table_json: true,
    batch_cols: 0,
    in_keys_max: SIFT_POINT_MAX_VALUES,
    compile_quals: sift_f2as_pg_zone_compile_quals_tramp,
    bind_quals: sift_f2as_pg_zone_bind_quals_tramp,
    quals_keys: zone_quals_keys,
    scan_table: sift_agg_scan_table,
    scan_run: sift_agg_scan_run_ext,
    scan_arms: sift_agg_scan_run_arms,
};

/// Exported `SiftStoreParOps` vtable (`ops_zone.c`).
#[unsafe(no_mangle)]
pub static sift_f2_par_ops: CSiftStoreParOps = CSiftStoreParOps {
    begin: sift_agg_scan_begin,
    plan: sift_agg_scan_plan,
    morsel_begin: sift_agg_scan_morsel_begin,
    morsel: sift_agg_scan_morsel,
    unmatched: sift_agg_scan_unmatched,
    end: sift_agg_scan_end,
    zones: sift_agg_scan_zones,
    source_plan: sift_f2_agg_source_par_plan,
    plan_window: sift_f2_plan_window,
    plan_stream: sift_agg_scan_plan_stream,
    morsel_begin_stream: sift_agg_scan_morsel_stream,
    morsel_set_cdview: sift_agg_scan_morsel_set_cdview,
};

/// Pure-Rust check if granule `g` was already offered during prefetch (`sift_store_prefetch_was_offered`).
///
/// # Safety
/// `r` and `answered` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_prefetch_was_offered(
    r: *mut c_void,
    g: u32,
    answered: *mut bool,
) -> bool {
    if r.is_null() || answered.is_null() {
        return false;
    }
    unsafe {
        let mut cur = rd_off::<u8>(r, OFF_PR_PF_CHECK_CUR) as usize;
        let n = rd_off::<u8>(r, OFF_PR_PF_NCHECKED) as usize;
        let cg = r.cast::<u8>().add(OFF_PR_PF_CHECKED_G).cast::<u32>();
        let ca = r.cast::<u8>().add(OFF_PR_PF_CHECKED_ANS).cast::<bool>();
        while cur < n && *cg.add(cur) < g {
            cur += 1;
        }
        if cur < n && *cg.add(cur) == g {
            *answered = *ca.add(cur);
            wr_off(r, OFF_PR_PF_CHECK_CUR, (cur + 1) as u8);
            return true;
        }
        wr_off(r, OFF_PR_PF_CHECK_CUR, cur as u8);
        false
    }
}

unsafe fn emit_prefetch_spans(
    p: *mut c_void,
    spans: *const [u32; 2],
    nspans: c_int,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let s: *const c_void = rd_off(p, OFF_SP_S);
        let o: *const c_void = rd_off(s, OFF_SS_O);
        let r: *mut c_void = rd_off(p, OFF_SP_R);
        let pin: *const CSiftF2PartPin = rd_off(p, OFF_SP_PIN);
        let part = (*pin).part;
        let dir = (*pin).gdir;
        let flags: u32 = rd_off(part.cast(), OFF_PART_HDR_FLAGS);
        let has_cands: bool = rd_off(r, OFF_PR_HAS_CANDS);
        let pinwin: *const c_void = rd_off(o, OFF_SO_PINWIN);
        if nspans > 0
            && !dir.is_null()
            && pinwin.is_null()
            && (flags & SIFT_PART_FLAG_INLINE_STREAM) == 0
            && !has_cands
        {
            let remote: *const c_void = rd_off(part.cast(), OFF_PART_REMOTE);
            let grans: *mut c_void = rd_off(o, OFF_SO_GRANS);
            if !remote.is_null() {
                let enq = sift_f2as_pg_store_pf_remote_emit(p, spans, nspans, err);
                if !err_failed(err) && enq && !grans.is_null() {
                    let cur: u64 = rd_off(grans, OFF_GRANS_AIO_BATCHES);
                    wr_off(grans, OFF_GRANS_AIO_BATCHES, cur + 1);
                }
            } else {
                let pf_win: u32 = rd_off(r, OFF_PR_PF_WIN);
                let mut dense = false;
                let mut selective = false;
                sift_f2as_pg_store_pf_sel_info(p, &mut dense, &mut selective);
                if pf_win == 0 || dense {
                    let npreds: c_int = rd_off(o, OFF_SO_NPREDS);
                    let sel = npreds > 0 && selective;
                    let want: *const bool = if sel {
                        rd_off(r, OFF_PR_PHYS_PRED_WANT)
                    } else if rd_off::<bool>(r, OFF_PR_ALL_PHYS_WANT) {
                        ptr::null()
                    } else {
                        rd_off(r, OFF_PR_PHYS_WANT)
                    };
                    let tids_unneeded: bool = rd_off(o, OFF_SO_TIDS_UNNEEDED);
                    let rel: *mut c_void = rd_off(o, OFF_SO_REL);
                    let pf = sift_f2as_pg_prefetch_cols(
                        rel,
                        part,
                        dir.cast(),
                        spans,
                        nspans,
                        want,
                        !sel && !tids_unneeded,
                        err,
                    );
                    if !err_failed(err) && pf > 0 && !grans.is_null() {
                        let cb: u64 = rd_off(grans, OFF_GRANS_AIO_BATCHES);
                        let ck: u64 = rd_off(grans, OFF_GRANS_AIO_BLOCKS);
                        wr_off(grans, OFF_GRANS_AIO_BATCHES, cb + 1);
                        wr_off(grans, OFF_GRANS_AIO_BLOCKS, ck + pf);
                    }
                }
            }
        }
        let pf_win: u32 = rd_off(r, OFF_PR_PF_WIN);
        wr_off(r, OFF_PR_PF_WIN, pf_win + 1);
        let _ = core::mem::size_of::<CSiftPartDesc>();
    }
}

/// Rust worker behind `sift_store_prefetch_window`.
///
/// # Safety
/// `p` must be null or a valid `SiftStorePart`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_store_prefetch_window(
    p: *mut c_void,
    cur_g: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    (|| unsafe {
        if p.is_null() {
            return;
        }
        let r: *mut c_void = rd_off(p, OFF_SP_R);
        let s: *const c_void = rd_off(p, OFF_SP_S);
        let pin: *const CSiftF2PartPin = rd_off(p, OFF_SP_PIN);
        if r.is_null()
            || !rd_off::<*const c_void>(r, OFF_PR_ORDER).is_null()
            || rd_off::<bool>(s, OFF_SS_REPLAYING)
            || pin.is_null()
            || rd_off::<bool>(r, OFF_PR_HAS_CANDS)
        {
            return;
        }
        let is_remote = !rd_off::<*const c_void>((*pin).part.cast(), OFF_PART_REMOTE).is_null();
        let span: c_int = rd_off(r, OFF_PR_SPAN);
        let nspans: c_int = rd_off(r, OFF_PR_NSPANS);
        let spans_items: *const [u32; 2] = rd_off(r, OFF_PR_SPANS_ITEMS);
        let mut pf_span: c_int = rd_off(r, OFF_PR_PF_SPAN);
        let mut pf_g: u32 = rd_off(r, OFF_PR_PF_G);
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
        wr_off(r, OFF_PR_PF_NCHECKED, 0u8);
        wr_off(r, OFF_PR_PF_CHECK_CUR, 0u8);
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
                let want = sift_f2as_pg_store_pf_granule_wanted(p, lo, err);
                if err_failed(err) {
                    return;
                }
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
        wr_off(r, OFF_PR_PF_SPAN, pf_span);
        wr_off(r, OFF_PR_PF_G, pf_g);
        emit_prefetch_spans(p, spans.spans.as_ptr(), spans.len as c_int, err);
    })();
    err_status(err)
}

/// Rust worker behind `sift_store_prefetch_morsel`.
///
/// # Safety
/// `p` must be null or a valid `SiftStorePart`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_store_prefetch_morsel(
    p: *mut c_void,
    g_lo: u32,
    g_hi: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    (|| unsafe {
        if p.is_null() || g_lo >= g_hi {
            return;
        }
        let pin: *const CSiftF2PartPin = rd_off(p, OFF_SP_PIN);
        let r: *mut c_void = rd_off(p, OFF_SP_R);
        let s: *const c_void = rd_off(p, OFF_SP_S);
        if pin.is_null()
            || r.is_null()
            || rd_off::<bool>(s, OFF_SS_REPLAYING)
            || rd_off::<bool>(r, OFF_PR_HAS_CANDS)
        {
            return;
        }
        let is_remote = !rd_off::<*const c_void>((*pin).part.cast(), OFF_PART_REMOTE).is_null();
        let win = if is_remote {
            SIFT_TIER_PF_WINDOW_GRANULES
        } else {
            SIFT_PF_WINDOW_GRANULES
        };
        wr_off(r, OFF_PR_PF_NCHECKED, 0u8);
        wr_off(r, OFF_PR_PF_CHECK_CUR, 0u8);
        let mut spans = PrefetchSpans::<SIFT_TIER_PF_WINDOW_GRANULES>::new();
        let mut taken = 0usize;
        let mut g = g_lo;
        while g < g_hi && taken < win {
            let want = sift_f2as_pg_store_pf_granule_wanted(p, g, err);
            if err_failed(err) {
                return;
            }
            if want {
                spans.push(g);
            }
            g += 1;
            taken += 1;
        }
        emit_prefetch_spans(p, spans.spans.as_ptr(), spans.len as c_int, err);
    })();
    err_status(err)
}

/// Rust worker behind `sift_store_prefetch_advance`.
///
/// # Safety
/// `p` must be null or a valid `SiftStorePart`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_store_prefetch_advance(
    p: *mut c_void,
    cur_g: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if !p.is_null()
            && !rd_off::<*const c_void>(p, OFF_SP_REMOTE_PF).is_null()
            && !rd_off::<*const c_void>(p, OFF_SP_PIN).is_null()
        {
            sift_f2as_pg_store_pf_remote_op(p, cur_g, false, err);
        }
    }
    err_status(err)
}

/// Rust worker behind `sift_store_prefetch_close`.
///
/// # Safety
/// `p` must be null or a valid `SiftStorePart`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_store_prefetch_close(
    p: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if !p.is_null() && !rd_off::<*const c_void>(p, OFF_SP_REMOTE_PF).is_null() {
            sift_f2as_pg_store_pf_remote_op(p, 0, true, err);
        }
    }
    err_status(err)
}

/// Direct export of `sift_agg_proj_sort_offered` (`src/col/f2/store/ops_proj.c`).
///
/// # Safety
/// `rel` must be a valid `RelOptInfo *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_proj_sort_offered(rel: *const c_void) -> bool {
    if rel.is_null() {
        return false;
    }
    unsafe { sift_f2as_pg_proj_sort_offered(rel) }
}
