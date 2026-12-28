use crate::leaf::pg::CF2Batch;
pub use crate::leaf::scan_callbacks::*;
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
    SiftR3RsAggPreaggMapInjectiveArgs, sift_r3_rs_agg_preagg_map_injective,
    sift_r3_rs_agg_scan_morsel_begin, sift_r3_rs_agg_scan_morsel_set_cdview,
    sift_r3_rs_agg_scan_morsel_stream, sift_r3_rs_agg_scan_plan, sift_r3_rs_agg_scan_plan_stream,
};
use crate::source::small::{
    SiftR3RsAggPricePreaggArgs, sift_r3_rs_agg_price_preagg,
    sift_r3_rs_derived_list_close_mvcc_cache, sift_r3_rs_derived_list_mvcc_cached,
};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::handles::{
    SiftAggElemEval, SiftAggPipe, SiftAggSpec, SiftCardStatsView, SiftStoreQuals, SiftUnEmit,
};
use sift_pg_agg_exec::CSiftGranuleDict;
use sift_pg_agg_exec::abi::par::CSiftParPlan;
use sift_pg_agg_exec::f2_proj::CSiftCell;
use sift_pg_f2_storage::storage::common::pg_rs_call;
/* ---- agg_small / agg_datum_sink / agg_plan_injective / preagg_live_elem ---- */
pub unsafe extern "C" fn sift_agg_price_preagg(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    base: u32,
    spec: *mut sift_abi::handles::SiftAggSpec,
    scan: *const sift_abi::handles::SiftAggScan,
    groups: f64,
    input_rows: f64,
    path: *mut c_void,
    scale_out: *mut f64,
) -> f64 {
    let mut r = 0.0f64;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_price_preagg(SiftR3RsAggPricePreaggArgs {
                root,
                rel,
                base,
                spec,
                scan,
                groups,
                input_rows,
                path: path.cast(),
                scale_out,
                out: &mut r,
                err: eb,
            })
        });
    }
    r
}
pub unsafe fn sift_derived_list_mvcc_cached(
    cache: *mut *mut sift_abi::PgList,
    cache_cx: *mut HostMemCtx,
    dlp: *mut c_void,
    snap: *mut sift_abi::HostSnap,
) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_derived_list_mvcc_cached(&mut *cache.cast(), cache_cx, dlp, snap, &mut r, eb)
        });
    }
    r
}
pub(crate) unsafe fn sift_derived_list_close_mvcc_cache(mvcc_cache: *mut sift_abi::PgList) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_derived_list_close_mvcc_cache(mvcc_cache.cast(), eb)
        });
    }
}
pub unsafe extern "C" fn sift_f2_agg_sink(arg: *mut c_void, b: *const CF2Batch) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_r3_rs_f2_agg_sink(arg, b, eb)) };
}
pub unsafe extern "C" fn sift_agg_scan_plan_stream(
    s: *mut sift_abi::handles::SiftAggScan,
    r: *const sift_abi::handles::SiftScopeRouter,
    b: usize,
    e: Option<unsafe extern "C" fn(*mut c_void, *const CSiftParPlan)>,
    a: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_scan_plan_stream(
                s.cast(),
                r.cast(),
                b,
                e.map_or(ptr::null(), |emit| (emit as *const u8).cast()),
                a,
                eb,
            )
        });
    }
}
pub unsafe extern "C" fn sift_agg_scan_morsel_stream(
    s: *mut sift_abi::handles::SiftAggScan,
    l: Option<unsafe extern "C" fn(*mut c_void, u64) -> bool>,
    a: *mut c_void,
) {
    let cb = l.map_or(ptr::null(), |lookup| (lookup as *const u8).cast());
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_scan_morsel_stream(s.cast(), cb, a, eb)
        })
    };
}
pub unsafe extern "C" fn sift_agg_scan_morsel_set_cdview(
    s: *mut sift_abi::handles::SiftAggScan,
    rf: Option<unsafe extern "C" fn(*mut c_void, u32, *mut HostMemCtx) -> *mut c_void>,
    a: *mut c_void,
) {
    let cb = rf.map_or(ptr::null(), |read| (read as *const u8).cast());
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_scan_morsel_set_cdview(s.cast(), cb, a, eb)
        })
    };
}
pub unsafe extern "C" fn sift_agg_scan_plan(
    s: *mut sift_abi::handles::SiftAggScan,
    r: *const sift_abi::handles::SiftScopeRouter,
    o: *mut CSiftParPlan,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_scan_plan(s.cast(), r.cast(), o.cast(), eb)
        });
    }
}
pub unsafe extern "C" fn sift_agg_scan_morsel_begin(
    s: *mut sift_abi::handles::SiftAggScan,
    d: *const u64,
    n: u32,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_scan_morsel_begin(s.cast(), d, n, eb)
        });
    }
}
pub unsafe extern "C" fn sift_agg_preagg_map_injective(
    spec: *const SiftAggSpec,
    em: *mut SiftUnEmit,
    eev: *mut SiftAggElemEval,
    pipe: *const SiftAggPipe,
    dict: *const CSiftGranuleDict,
    pcx: *mut HostMemCtx,
    keep: *mut u64,
) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_agg_preagg_map_injective(SiftR3RsAggPreaggMapInjectiveArgs {
                spec: spec.cast(),
                em: em.cast(),
                eev: eev.cast(),
                pipe: pipe.cast(),
                dict_ptr: dict,
                pcx,
                keep,
                out: &mut r,
                err: eb,
            })
        });
    }
    r
}
pub unsafe extern "C" fn sift_preagg_elem_patch_matches_group(
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    p: *const sift_pg_base::abi::CSiftColDeltaPatch,
) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_preagg_elem_patch_matches_group(o, cd, p.cast(), &mut r, eb)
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
pub unsafe fn sift_f2_store_par_stream(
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
pub unsafe extern "C" fn sift_f2_store_compile_quals(
    r: *mut sift_abi::HostRel,
    st: *const sift_pg_table::types::CSiftF2Store,
    q: *const sift_abi::PgList,
    jq: *mut sift_abi::PgList,
    cx: *mut HostMemCtx,
    out: *mut SiftStoreQuals,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_f2_store_compile_quals(r, st, q.cast(), jq.cast(), cx, out.cast(), eb)
        });
    }
}
pub(crate) unsafe fn sift_f2_store_bind_quals(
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
pub unsafe extern "C" fn sift_r3_rs_f2_card_view(
    relid: u32,
    is_table: bool,
) -> *const SiftCardStatsView {
    let mut ctx = [0u64; 32];
    unsafe {
        (crate::host().sift_errctx_push)(ctx.as_mut_ptr().cast(), relid);
        let r = crate::stats::card_mstats::card::sift_f2_agg_card_view(relid, is_table);
        (crate::host().sift_errctx_pop)(ctx.as_mut_ptr().cast());
        r.cast()
    }
}
