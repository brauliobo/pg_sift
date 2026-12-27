//! Direct C-ABI `#[unsafe(no_mangle)]` entrypoints backed by `pg_rs_call`,
//! replacing the `SIFT_RS_CALL` trampolines previously in `src/host_pg/f2_agg_pg_f2as*.c`.

use core::ffi::{c_char, c_void};
use core::ptr;

pub use crate::leaf::scan_callbacks::*;

use sift_abi::HostMemCtx;
use sift_pg_agg_exec::abi::par::CSiftParPlan;

use crate::leaf::pg_leaf::CF2Batch;
use crate::preagg::core::abi::CSiftAggProjHost;
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::preagg::live_elem::sift_r3_rs_preagg_elem_patch_matches_group;
use crate::proj::ctx_key::sift_r3_rs_proj_plan_rest_rows;
use crate::proj::host_store::{
    sift_r3_rs_f2_store_bind_quals, sift_r3_rs_f2_store_compile_quals,
    sift_r3_rs_f2_store_par_plan, sift_r3_rs_f2_store_par_stream,
};
use crate::proj::sort_exec::sift_r3_rs_sort_part_next;
use crate::source::datum_sink::sift_r3_rs_f2_agg_sink;
use crate::source::plan_injective::{
    sift_r3_rs_agg_preagg_map_injective, sift_r3_rs_agg_scan_morsel_begin,
    sift_r3_rs_agg_scan_morsel_set_cdview, sift_r3_rs_agg_scan_morsel_stream,
    sift_r3_rs_agg_scan_plan, sift_r3_rs_agg_scan_plan_stream,
};
use crate::source::small::{
    sift_r3_rs_agg_price_preagg, sift_r3_rs_derived_list_close_mvcc_cache,
    sift_r3_rs_derived_list_mvcc_cached,
};
use sift_pg_agg_exec::CSiftGranuleDict;
use sift_pg_agg_exec::f2_proj::CSiftCell;
use sift_pg_f2_storage::storage::common::pg_rs_call;

/* ---- agg_small / agg_datum_sink / agg_plan_injective / preagg_live_elem ---- */

pub unsafe extern "C" fn sift_agg_price_preagg(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    base: u32,
    spec: *mut c_void,
    scan: *const c_void,
    groups: f64,
    input_rows: f64,
    path: *mut c_void,
    scale_out: *mut f64,
) -> f64 {
    let mut r = 0.0f64;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_price_preagg(
                root, rel, base, spec, scan, groups, input_rows, path, scale_out, &mut r, eb,
            )
        });
    }
    r
}

pub unsafe fn sift_derived_list_mvcc_cached(
    cache: *mut *mut c_void,
    cache_cx: *mut HostMemCtx,
    dlp: *mut c_void,
    snap: *mut sift_abi::HostSnap,
) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_derived_list_mvcc_cached(cache, cache_cx, dlp, snap, &mut r, eb)
        });
    }
    r
}

pub(crate) unsafe fn sift_derived_list_close_mvcc_cache(mvcc_cache: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_derived_list_close_mvcc_cache(mvcc_cache, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_agg_sink(arg: *mut c_void, b: *const CF2Batch) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_r3_rs_f2_agg_sink(arg, b, eb));
    }
}

pub unsafe extern "C" fn sift_agg_scan_plan_stream(
    s: *mut c_void,
    r: *const c_void,
    b: usize,
    e: Option<unsafe extern "C" fn(*mut c_void, *const CSiftParPlan)>,
    a: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_scan_plan_stream(
                s,
                r,
                b,
                e.map_or(ptr::null(), |emit| emit as *const c_void),
                a,
                eb,
            )
        });
    }
}

pub unsafe extern "C" fn sift_agg_scan_morsel_stream(
    s: *mut c_void,
    l: Option<unsafe extern "C" fn(*mut c_void, u64) -> bool>,
    a: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_scan_morsel_stream(
                s,
                l.map_or(ptr::null(), |lookup| lookup as *const c_void),
                a,
                eb,
            )
        });
    }
}

pub unsafe extern "C" fn sift_agg_scan_morsel_set_cdview(
    s: *mut c_void,
    rf: Option<unsafe extern "C" fn(*mut c_void, u32, *mut HostMemCtx) -> *mut c_void>,
    a: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_scan_morsel_set_cdview(
                s,
                rf.map_or(ptr::null(), |read| read as *const c_void),
                a,
                eb,
            )
        });
    }
}

pub unsafe extern "C" fn sift_agg_scan_plan(
    s: *mut c_void,
    r: *const c_void,
    o: *mut CSiftParPlan,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_scan_plan(s, r, o.cast(), eb)
        });
    }
}

pub unsafe extern "C" fn sift_agg_scan_morsel_begin(s: *mut c_void, d: *const u64, n: u32) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_scan_morsel_begin(s, d, n, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_map_injective(
    spec: *const c_void,
    em: *mut c_void,
    eev: *mut c_void,
    pipe: *const c_void,
    dict: *const CSiftGranuleDict,
    pcx: *mut HostMemCtx,
    keep: *mut u64,
) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_preagg_map_injective(spec, em, eev, pipe, dict, pcx, keep, &mut r, eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_elem_patch_matches_group(
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    p: *const c_void,
) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_preagg_elem_patch_matches_group(o, cd, p, &mut r, eb)
        });
    }
    r
}

/* ---- proj_host_store / proj_ctx_key / proj_sort_ios / proj_sort_exec ---- */

pub unsafe fn sift_f2_store_par_plan(s: *mut c_void, out: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2_store_par_plan(s, out, eb)
        });
    }
}

pub unsafe extern "C" fn sift_f2_store_par_stream(
    s: *mut c_void,
    bytes: usize,
    emit: *const c_void,
    arg: *mut c_void,
) -> usize {
    let mut r = 0usize;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2_store_par_stream(s, bytes, emit, arg, &mut r, eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_store_compile_quals(
    r: *mut c_void,
    st: *const sift_pg_table::types::CSiftF2Store,
    q: *const c_void,
    jq: *mut c_void,
    cx: *mut HostMemCtx,
    out: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2_store_compile_quals(r.cast(), st, q, jq, cx, out.cast(), eb)
        });
    }
}

pub(crate) unsafe extern "C" fn sift_f2_store_bind_quals(
    r: *mut c_void,
    st: *const sift_pg_table::types::CSiftF2Store,
    q: *mut c_void,
    ec: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2_store_bind_quals(r.cast(), st, q.cast(), ec.cast(), eb)
        });
    }
}

pub(crate) unsafe fn sift_agg_proj_plan_rest_rows(
    h: CSiftAggProjHost,
    name: *const c_char,
    all: f64,
) -> f64 {
    let mut r = 0.0f64;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_proj_plan_rest_rows((&raw const h).cast(), name, all, &mut r, eb)
        });
    }
    r
}

pub(crate) unsafe extern "C" fn sift_r3_pg_sort_part_next_cb(
    arg: *mut c_void,
    tid: *mut u64,
    row: *mut *const CSiftCell,
) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_sort_part_next(arg, tid, row, &mut r, eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2_card_view(relid: u32, is_table: bool) -> *const c_void {
    let mut ctx = [0u64; 32];
    unsafe {
        (crate::host().sift_errctx_push)(ctx.as_mut_ptr().cast(), relid);
        let r = crate::stats::card_mstats::card::sift_f2_agg_card_view(relid, is_table);
        (crate::host().sift_errctx_pop)(ctx.as_mut_ptr().cast());
        r.cast()
    }
}
