use crate::leaf::pg::CF2Batch;
pub use crate::leaf::scan_callbacks::*;
use crate::preagg::core::abi::CSiftAggProjHost;
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use crate::preagg::live_elem::elem_patch_matches_group_rs;
use crate::proj::ctx::sift_r3_pg_proj_plan_rest_rows;
use crate::source::plan_injective::sift_r3_rs_agg_preagg_map_injective;
use crate::source::small::sift_r3_rs_agg_price_preagg;
use crate::source::store_plan::{
    sift_r3_pg_store_bind_quals, sift_r3_pg_store_compile_quals, sift_r3_pg_store_par_stream,
};
use core::ffi::{c_char, c_void};
use sift_abi::HostMemCtx;
use sift_abi::handles::{SiftAggElemEval, SiftAggPipe, SiftAggSpec, SiftCardStatsView, SiftStoreQuals, SiftUnEmit};
use sift_pg_agg_exec::CSiftGranuleDict;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_storage::host::GranuleOffer;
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
    unsafe {
        crate::preagg::core::host::run_pg_res(0.0, || {
            sift_r3_rs_agg_price_preagg(
                &mut *root,
                &mut *rel,
                base,
                &mut *spec,
                scan.as_ref(),
                groups,
                input_rows,
                &mut *path.cast(),
                scale_out.as_mut(),
            )
        })
    }
}
pub extern "C" fn sift_f2_agg_sink(arg: Option<&mut crate::scan::fill::CAggScan<'_>>, b: Option<&CF2Batch>) {
    let (Some(scan), Some(batch)) = (arg, b) else { return };
    unsafe { pg_global::result(|| scan.consume_batch(batch)) };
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
        pg_global::result(|| {
            r = sift_r3_rs_agg_preagg_map_injective(
                &*spec.cast(),
                &mut *em,
                eev.as_mut(),
                &*pipe,
                &*dict,
                pcx.as_ref(),
                sift_pg_base::guard::opt_slice_mut(keep, sift_vec::VEC_WORDS + 1),
            )?;
            Ok(())
        });
    }
    r
}
pub extern "C" fn sift_preagg_elem_patch_matches_group(
    o: &GranuleOffer<'_>,
    cd: Option<&CSiftPreaggCubeDesc>,
    p: Option<&sift_pg_base::abi::CSiftColDeltaPatch>,
) -> bool {
    let mut r = false;
    unsafe {
        pg_global::result(|| {
            r = elem_patch_matches_group_rs(
                o,
                cd,
                p.map(|p| &*core::ptr::from_ref(p).cast::<sift_pg_base::abi::sift_types::CSiftColDeltaPatch>()),
            )?;
            Ok(())
        });
    }
    r
}
/* ---- proj_host_store / proj_ctx_key / proj_sort_ios / proj_sort_exec ---- */
pub unsafe fn sift_f2_store_par_stream(s: *mut c_void, bytes: usize, emit: *const c_void, arg: *mut c_void) -> usize {
    let mut r = 0usize;
    unsafe {
        pg_global::result(|| {
            r = sift_r3_pg_store_par_stream(&mut *s.cast(), bytes, emit, arg)?;
            Ok(())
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
        pg_global::result(|| sift_r3_pg_store_compile_quals(r, st, q.cast(), jq.cast(), cx, out.cast()));
    }
}
pub(crate) fn sift_f2_store_bind_quals(
    r: &sift_abi::HostRel,
    st: Option<&sift_pg_table::types::CSiftF2Store>,
    q: &mut sift_pg_f2_scope::shared::CSiftStoreQuals,
    ec: Option<&mut sift_abi::PgExprContext>,
) {
    unsafe {
        pg_global::result(|| {
            sift_r3_pg_store_bind_quals(
                r.as_ptr().cast(),
                st.map_or(core::ptr::null(), core::ptr::from_ref),
                core::ptr::from_mut(q).cast(),
                ec.map_or(core::ptr::null_mut(), core::ptr::from_mut).cast(),
            )
        });
    }
}
pub(crate) unsafe fn sift_agg_proj_plan_rest_rows(h: CSiftAggProjHost, name: *const c_char, all: f64) -> f64 {
    let mut r = 0.0f64;
    unsafe {
        pg_global::result(|| {
            r = sift_r3_pg_proj_plan_rest_rows(&h, name, all)?;
            Ok(())
        });
    }
    r
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_r3_rs_f2_card_view(relid: u32, is_table: bool) -> *const SiftCardStatsView {
    let mut ctx = [0u64; 32];
    unsafe {
        (crate::host().sift_errctx_push)(ctx.as_mut_ptr().cast(), relid);
        let r = crate::stats::card_mstats::card::sift_f2_agg_card_view(relid, is_table);
        (crate::host().sift_errctx_pop)(ctx.as_mut_ptr().cast());
        r.cast()
    }
}
