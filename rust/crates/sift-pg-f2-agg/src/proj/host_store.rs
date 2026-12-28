use crate::common::{err_failed, err_status, finish_out};
/// C-ABI mirror of `SiftStoreQuals` (`src/col/f2/scan/int.h`, 56 bytes).
pub use crate::preagg::core::abi::CSiftStoreQuals;
use crate::proj::host::{
    SiftR3PgHostScanRestColArgs, SiftR3PgHostScanRestTableArgs,
    sift_r3_pg_host_assert_plan_hydrated, sift_r3_pg_host_base_build,
    sift_r3_pg_host_scan_rest_col, sift_r3_pg_host_scan_rest_table, sift_r3_pg_store_bind_quals,
    sift_r3_pg_store_compile_quals, sift_r3_pg_store_par_plan, sift_r3_pg_store_par_stream,
};
use crate::source::pred::CColView;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::f2_proj::{CSiftCell, SIFT_CELL_F8, SIFT_CELL_INT};
pub(crate) unsafe fn sift_r3_rs_cell_of_view(v: &CColView, r: c_int) -> CSiftCell {
    unsafe {
        let (view, idx) = (v, r as usize);
        let isnull = *view.isnull.add(idx);
        let tag = if view.tag.is_null() {
            0
        } else {
            *view.tag.add(idx)
        };
        let (xp, xplen) = if view.xpay.is_null() {
            (ptr::null(), 0)
        } else {
            (*view.xpay.add(idx), *view.xplen.add(idx))
        };
        let mut c = CSiftCell {
            isnull,
            tag,
            i: 0,
            f: 0.0,
            s: ptr::null(),
            slen: 0,
            xp,
            xplen,
        };
        if isnull {
            return c;
        }
        if view.kind == SIFT_CELL_INT {
            c.i = *view.i.add(idx);
        } else if view.kind == SIFT_CELL_F8 {
            c.f = *view.f.add(idx);
        } else {
            c.s = *view.s.add(idx);
            c.slen = *view.slen.add(idx);
        }
        c
    }
}
pub(crate) unsafe fn sift_r3_rs_agg_host_base(
    h: *const c_void,
    plan_p: *mut *const c_void,
    sort_kind: bool,
    out: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    {
        unsafe { sift_r3_pg_host_base_build(h.cast(), plan_p, sort_kind, out, err) };
    };
    err_status(err)
}
pub(crate) struct SiftR3RsAggHostScanRestArgs<'a0> {
    pub(crate) h: *const c_void,
    pub(crate) plan: *const sift_abi::handles::Plan,
    pub(crate) skip: *const u64,
    pub(crate) nskip: c_int,
    pub(crate) leaves: *const c_int,
    pub(crate) nleaves: c_int,
    pub(crate) fn_cb: *const c_void,
    pub(crate) arg: *mut c_void,
    pub(crate) out: &'a0 mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_r3_rs_agg_host_scan_rest(
    SiftR3RsAggHostScanRestArgs {
        h,
        plan,
        skip,
        nskip,
        leaves,
        nleaves,
        fn_cb,
        arg,
        out,
        err,
    }: SiftR3RsAggHostScanRestArgs<'_>,
) -> SiftStatus {
    unsafe {
        sift_r3_pg_host_assert_plan_hydrated(plan, &mut *err);
        if err_failed(err) {
            return finish_out(out, err, false);
        }
        let heap: *mut HostRel = (*h.cast::<crate::preagg::core::abi::CSiftAggProjHost>()).heap;
        finish_out(
            out,
            err,
            if !heap.is_null() {
                sift_r3_pg_host_scan_rest_col(SiftR3PgHostScanRestColArgs {
                    h,
                    plan,
                    skip,
                    nskip,
                    leaves,
                    nleaves,
                    fn_cb,
                    arg,
                    err: &mut *err,
                })
            } else {
                sift_r3_pg_host_scan_rest_table(SiftR3PgHostScanRestTableArgs {
                    h,
                    plan,
                    skip,
                    nskip,
                    leaves,
                    nleaves,
                    fn_cb,
                    arg,
                    err: &mut *err,
                })
            },
        )
    }
}
pub(crate) unsafe fn sift_r3_rs_f2_store_par_plan(
    s: *mut c_void,
    out: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    {
        unsafe { sift_r3_pg_store_par_plan(s, out, err) };
    };
    err_status(err)
}
pub(crate) unsafe fn sift_r3_rs_f2_store_par_stream(
    s: *mut c_void,
    bytes: usize,
    emit: *const c_void,
    arg: *mut c_void,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let possible: bool =
            (*s.cast::<sift_pg_f2_storage::storage::store::types_scan::CSiftStoreScan>()).possible;
        if !possible {
            return finish_out(out, err, 0);
        }
        finish_out(
            out,
            err,
            sift_r3_pg_store_par_stream(s, bytes, emit, arg, &mut *err),
        )
    }
}
pub unsafe fn sift_r3_rs_f2_store_compile_quals(
    rel: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    quals: *const sift_abi::PgList,
    jsonqual: *mut c_void,
    cx: *mut sift_abi::HostMemCtx,
    out: *mut CSiftStoreQuals,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        unsafe { sift_r3_pg_store_compile_quals(rel, store, quals.cast(), jsonqual, cx, out, err) };
    };
    err_status(err)
}
pub unsafe fn sift_r3_rs_f2_store_bind_quals(
    rel: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    q: *mut CSiftStoreQuals,
    econtext: *mut sift_abi::PgExprContext,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if (*q).nrt == 0 {
            return err_status(err);
        }
        sift_r3_pg_store_bind_quals(rel, store, q, econtext, err);
        err_status(err)
    }
}
