use crate::common::{host_alloc_in, host_free_ptr};
use crate::proj::sort::{
    sift_r3_pg_drop_slot, sift_r3_pg_sort_bound_fixed, sift_r3_pg_sort_exec_limit_vals,
    sift_r3_pg_sort_ios_answers, sift_r3_pg_sort_ios_fill_slot, sift_r3_pg_sort_plan_limit_vals,
    sift_r3_pg_vet_cache_copy_minimal, sift_r3_pg_vet_cache_copy_out,
    sift_r3_pg_vet_cache_make_slot,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
use sift_f2_agg::proj::{SIFT_PROJ_VET_CACHE_SZ, limit_rows, sort_ios_type_ok, vet_cache_idx};
use sift_host::SiftError;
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

#[allow(dead_code)]
pub(crate) fn sift_agg_sort_ios_type(typid: u32) -> bool {
    sort_ios_type_ok(typid)
}

pub(crate) unsafe fn sift_r3_rs_sort_ios_fill(
    slot: *mut sift_abi::HostSlot,
    cols: &CSortIosCols,
    store: *const sift_pg_table::types::CSiftF2Store,
    row: *const CSiftCell,
    cx: *mut HostMemCtx,
) -> Result<bool, SiftError> {
    unsafe {
        if slot.is_null()
            || row.is_null()
            || !(0..cols.n.max(0) as usize).all(|i| (*row.add(cols.leaf[i] as usize)).tag == 0)
        {
            return Ok(false);
        }
        sift_r3_pg_sort_ios_fill_slot(slot.cast(), cols, store, row, cx)
    }
}

pub(crate) unsafe fn sift_r3_rs_sort_ios_answers(
    guard: *mut c_void,
    snap: *mut sift_abi::HostSnap,
    rel: *mut HostRel,
    addr: u64,
    vmbuf: *mut c_int,
) -> Result<bool, SiftError> {
    if guard.is_null() || snap.is_null() || rel.is_null() || vmbuf.is_null() {
        return Ok(false);
    }
    unsafe { sift_r3_pg_sort_ios_answers(guard, snap, rel, addr, vmbuf) }
}

pub(crate) unsafe fn sift_r3_rs_vet_cache_put(
    cache: &mut CSiftProjVetCache,
    cx: *mut HostMemCtx,
    tid: u64,
    src: *mut u8,
) -> Result<(), SiftError> {
    if src.is_null() {
        return Ok(());
    }
    unsafe {
        if cache.ents.is_null() {
            let bytes = SIFT_PROJ_VET_CACHE_SZ * size_of::<CSiftProjVetEnt>();
            cache.ents = host_alloc_in(cx, bytes, 8, true).cast::<CSiftProjVetEnt>();
            if cache.ents.is_null() {
                return Ok(());
            }
        }
        if cache.slot.is_null() {
            cache.slot = sift_r3_pg_vet_cache_make_slot(cx, src)?.cast();
            if cache.slot.is_null() {
                return Ok(());
            }
        }
        let ent = &mut *cache.ents.add(vet_cache_idx(tid));
        if !ent.tup.is_null() {
            host_free_ptr(ent.tup);
            ent.tup = ptr::null_mut();
            ent.valid = false;
        }
        let tup = sift_r3_pg_vet_cache_copy_minimal(cx, src)?;
        ent.tid = tid;
        ent.tup = tup.cast();
        ent.valid = true;
        Ok(())
    }
}

pub(crate) unsafe fn sift_r3_rs_vet_cache_take(
    cache: &mut CSiftProjVetCache,
    tid: u64,
    dst: *mut u8,
) -> Result<bool, SiftError> {
    unsafe {
        if dst.is_null() || cache.ents.is_null() {
            return Ok(false);
        }
        let ent = &mut *cache.ents.add(vet_cache_idx(tid));
        if !ent.valid || ent.tid != tid {
            return Ok(false);
        }
        let tup = ent.tup;
        ent.tup = ptr::null_mut();
        ent.valid = false;
        let res = sift_r3_pg_vet_cache_copy_out(cache.slot, tup.cast(), dst);
        host_free_ptr(tup);
        res?;
        Ok(true)
    }
}

pub(crate) unsafe fn sift_r3_rs_vet_cache_end(
    cache: &mut CSiftProjVetCache,
) -> Result<(), SiftError> {
    unsafe {
        let res = if !cache.slot.is_null() {
            sift_r3_pg_drop_slot(cache.slot.cast())
        } else {
            Ok(())
        };
        cache.slot = ptr::null_mut();
        cache.ents = ptr::null_mut();
        res
    }
}

pub(crate) unsafe fn sift_r3_rs_sort_bound_fixed(e: *const c_void) -> Result<bool, SiftError> {
    if e.is_null() {
        return Ok(true);
    }
    unsafe { sift_r3_pg_sort_bound_fixed(e) }
}

pub(crate) unsafe fn sift_r3_rs_sort_plan_limit(
    root: *mut sift_abi::HostPlannerInfo,
    q: *const c_void,
    guess: i64,
) -> Result<c_int, SiftError> {
    let (n, off) = unsafe { sift_r3_pg_sort_plan_limit_vals(root, q, guess)? };
    Ok(limit_rows(n, off))
}

pub(crate) unsafe fn sift_r3_rs_sort_exec_limit(
    limit_expr: *mut c_void,
    offset_expr: *mut c_void,
    econtext: *mut sift_abi::PgExprContext,
) -> Result<c_int, SiftError> {
    if limit_expr.is_null() {
        return Ok(-1);
    }
    Ok(
        match unsafe { sift_r3_pg_sort_exec_limit_vals(limit_expr, offset_expr, econtext)? } {
            Some((n, off)) => limit_rows(n, off),
            None => -1,
        },
    )
}
