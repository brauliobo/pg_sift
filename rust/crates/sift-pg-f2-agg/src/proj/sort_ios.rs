use crate::common::{err_failed, err_status, finish_out, host_alloc_in, host_free_ptr};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_f2_agg::proj::{SIFT_PROJ_VET_CACHE_SZ, limit_rows, sort_ios_type_ok, vet_cache_idx};
use sift_pg_agg_exec::f2_proj::CSiftCell;
pub const SORT_IOS_MAX: usize = 8;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSortIosCols {
    pub n: c_int,
    pub att: [i16; SORT_IOS_MAX],
    pub leaf: [i16; SORT_IOS_MAX],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftProjVetEnt {
    pub tid: u64,
    pub tup: *mut sift_abi::handles::MinimalTupleData,
    pub valid: bool,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftProjVetCache {
    pub ents: *mut CSiftProjVetEnt,
    pub slot: *mut sift_abi::HostSlot,
}
const _: () = {
    assert!(size_of::<CSortIosCols>() == 36);
    assert!(size_of::<CSiftProjVetEnt>() == 24);
    assert!(size_of::<CSiftProjVetCache>() == 16);
};
use crate::proj::sort::{
    sift_r3_pg_drop_slot, sift_r3_pg_sort_bound_fixed, sift_r3_pg_sort_exec_limit_vals,
    sift_r3_pg_sort_ios_answers, sift_r3_pg_sort_ios_fill_slot, sift_r3_pg_sort_plan_limit_vals,
    sift_r3_pg_vet_cache_copy_minimal, sift_r3_pg_vet_cache_copy_out,
    sift_r3_pg_vet_cache_make_slot,
};
#[allow(dead_code)]
pub(crate) fn sift_agg_sort_ios_type(typid: u32) -> bool {
    sort_ios_type_ok(typid)
}
pub(crate) unsafe fn sift_r3_rs_sort_ios_fill(
    slot: *mut sift_abi::HostSlot,
    cols: *const CSortIosCols,
    store: *const sift_pg_table::types::CSiftF2Store,
    row: *const CSiftCell,
    cx: *mut HostMemCtx,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _res: bool = (|| -> bool {
            if slot.is_null() || cols.is_null() || row.is_null() {
                return false;
            }
            let c = &*cols;
            for i in 0..c.n.max(0) as usize {
                let leaf = c.leaf[i] as usize;
                let cell = &*row.add(leaf);
                if cell.tag != 0 {
                    return false;
                }
            }
            sift_r3_pg_sort_ios_fill_slot(slot.cast(), cols, store, row, cx, &mut *err)
        })();
        finish_out(out, err, _res)
    }
}
pub(crate) unsafe fn sift_r3_rs_sort_ios_answers(
    guard: *mut c_void,
    snap: *mut sift_abi::HostSnap,
    rel: *mut HostRel,
    addr: u64,
    vmbuf: *mut c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _res: bool = (|| -> bool {
            if guard.is_null() || snap.is_null() || rel.is_null() || vmbuf.is_null() {
                return false;
            }
            sift_r3_pg_sort_ios_answers(guard, snap, rel, addr, vmbuf, &mut *err)
        })();
        finish_out(out, err, _res)
    }
}
pub(crate) unsafe fn sift_r3_rs_vet_cache_put(
    c: *mut CSiftProjVetCache,
    cx: *mut HostMemCtx,
    tid: u64,
    src: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        (|| {
            if c.is_null() || src.is_null() {
                return;
            }
            let cache = &mut *c;
            if cache.ents.is_null() {
                let bytes = SIFT_PROJ_VET_CACHE_SZ * size_of::<CSiftProjVetEnt>();
                cache.ents = host_alloc_in(cx, bytes, 8, true).cast::<CSiftProjVetEnt>();
                if cache.ents.is_null() {
                    return;
                }
            }
            if cache.slot.is_null() {
                cache.slot = sift_r3_pg_vet_cache_make_slot(cx, src, &mut *err).cast();
                if err_failed(err) || cache.slot.is_null() {
                    return;
                }
            }
            let idx = vet_cache_idx(tid);
            let ent = &mut *cache.ents.add(idx);
            if !ent.tup.is_null() {
                host_free_ptr(ent.tup);
                ent.tup = ptr::null_mut();
                ent.valid = false;
            }
            let tup = sift_r3_pg_vet_cache_copy_minimal(cx, src, &mut *err);
            return_on_error!(err);
            ent.tid = tid;
            ent.tup = tup.cast();
            ent.valid = true;
        })();
        err_status(err)
    }
}
pub(crate) unsafe fn sift_r3_rs_vet_cache_take(
    c: *mut CSiftProjVetCache,
    tid: u64,
    dst: *mut u8,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _res: bool = (|| -> bool {
            if c.is_null() || dst.is_null() {
                return false;
            }
            let cache = &mut *c;
            if cache.ents.is_null() {
                return false;
            }
            let idx = vet_cache_idx(tid);
            let ent = &mut *cache.ents.add(idx);
            if !ent.valid || ent.tid != tid {
                return false;
            }
            let tup = ent.tup;
            ent.tup = ptr::null_mut();
            ent.valid = false;
            sift_r3_pg_vet_cache_copy_out(cache.slot, tup.cast(), dst, &mut *err);
            host_free_ptr(tup);
            !err_failed(err)
        })();
        finish_out(out, err, _res)
    }
}
pub(crate) unsafe fn sift_r3_rs_vet_cache_end(
    c: *mut CSiftProjVetCache,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        (|| {
            if c.is_null() {
                return;
            }
            let cache = &mut *c;
            if !cache.slot.is_null() {
                sift_r3_pg_drop_slot(cache.slot.cast(), &mut *err);
            }
            cache.slot = ptr::null_mut();
            cache.ents = ptr::null_mut();
        })();
        err_status(err)
    }
}
pub(crate) unsafe fn sift_r3_rs_sort_bound_fixed(
    e: *const c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _res: bool = (|| -> bool {
            if e.is_null() {
                return true;
            }
            sift_r3_pg_sort_bound_fixed(e, &mut *err)
        })();
        finish_out(out, err, _res)
    }
}
pub(crate) unsafe fn sift_r3_rs_sort_plan_limit(
    root: *mut sift_abi::HostPlannerInfo,
    q: *const c_void,
    guess: i64,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _res: c_int = (|| -> c_int {
            let (mut n, mut off) = (guess, 0i64);
            sift_r3_pg_sort_plan_limit_vals(root, q, guess, &mut n, &mut off, &mut *err);
            return_on_error!(err, -1);
            limit_rows(n, off)
        })();
        finish_out(out, err, _res)
    }
}
pub(crate) unsafe fn sift_r3_rs_sort_exec_limit(
    limit_expr: *mut c_void,
    offset_expr: *mut c_void,
    econtext: *mut sift_abi::PgExprContext,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _res: c_int = (|| -> c_int {
            if limit_expr.is_null() {
                return -1;
            }
            let (mut has_limit, mut n, mut off) = (false, 0i64, 0i64);
            sift_r3_pg_sort_exec_limit_vals(
                limit_expr,
                offset_expr,
                econtext,
                &mut has_limit,
                &mut n,
                &mut off,
                &mut *err,
            );
            if err_failed(err) || !has_limit {
                return -1;
            }
            limit_rows(n, off)
        })();
        finish_out(out, err, _res)
    }
}
