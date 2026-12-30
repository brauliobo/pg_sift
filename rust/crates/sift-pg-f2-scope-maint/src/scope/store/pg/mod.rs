pub mod abs;
mod access;
pub mod bridge;
pub mod lin;
pub mod pred;
pub mod probe;
mod reads;
mod storage;
pub use sift_pg_agg_abi::externs::sift_scope_am_pairs;
pub mod delta_keys;
pub mod derived_relations;
pub mod granule_reads;
pub mod memory_context;
pub mod page_patch;
pub mod part_manifest;
pub mod phase_stats;
pub mod reference_header;
pub mod store_metadata;
#[cfg(feature = "testing")]
pub mod test_sql;
pub(crate) use crate::scope::store::pg::abs::*;
pub(crate) use crate::scope::store::pg::bridge::*;
pub(crate) use crate::scope::store::pg::lin::*;
pub(crate) use crate::scope::store::pg::page_patch::*;
pub(crate) use crate::scope::store::pg::part_manifest::*;
pub(crate) use crate::scope::store::pg::phase_stats::*;
pub(crate) use crate::scope::store::pg::pred::*;
pub(crate) use crate::scope::store::pg::probe::*;
#[cfg(feature = "testing")]
pub(crate) use crate::scope::store::pg::test_sql::sift_pg_w6a_md5_hex;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
unsafe extern "C" {
    pub(crate) fn sift_f2s_phase_visit(id: u32);
}
pub(crate) use crate::host::sift_col_meta_read;
#[inline]
pub(crate) unsafe fn host_try_copy<F: FnOnce()>(err: *mut SiftErrBuf, f: F) -> SiftStatus {
    const { assert!(!core::mem::needs_drop::<F>()) };
    unsafe { sift_pg_base::pg::pg_try_eb(err, f) }
}
#[inline]
pub(crate) unsafe fn pg_try_copy<F: FnOnce()>(f: F) -> Result<(), sift_host::SiftError> {
    const { assert!(!core::mem::needs_drop::<F>()) };
    unsafe { sift_pg_base::pg::pg_try_call(f) }
}
#[inline]
pub(crate) fn pg_cur_mcxt() -> *mut HostMemCtx {
    unsafe { sift_pg_base::pg::mcxt::mcxt_current() }
}
#[inline]
pub(crate) fn pg_catalog_ams() -> Result<(u32, u32), sift_host::SiftError> {
    let (mut u1, mut u2, mut u3, mut u4) = (0u64, 0u64, 0u64, 0u64);
    sift_pg_base::guard::call_host(|err| unsafe {
        storage::sift_f2s_pg_catalog_ams(&raw mut u1, &raw mut u2, &raw mut u3, &raw mut u4, err)
    })?;
    Ok((u1 as u32, u2 as u32))
}
#[inline]
pub(crate) fn call_host_out<T>(
    mut val: T,
    f: impl FnOnce(&mut T, *mut SiftErrBuf) -> SiftStatus,
) -> Result<T, sift_host::SiftError> {
    crate::call_host_ptr(|err| f(&mut val, err))?;
    Ok(val)
}
#[inline]
pub(crate) unsafe fn pg_alloc_rs<T>(n: usize, zero: bool) -> Result<*mut T, sift_host::SiftError> {
    let bytes = n.max(1) * core::mem::size_of::<T>();
    let mut out = ptr::null_mut();
    crate::call_host_ptr(|err| {
        out = unsafe {
            crate::c::sift_host_alloc(ptr::null_mut(), ptr::null_mut(), bytes, 0, zero, err)
        }
        .cast::<T>();
        if out.is_null() {
            SiftStatus::ErrOom
        } else {
            SiftStatus::Ok
        }
    })?;
    Ok(out)
}
#[inline]
pub(crate) unsafe fn pg_alloc_raw<T>(n: usize, zero: bool) -> Result<*mut T, sift_host::SiftError> {
    let bytes = n.max(1) * core::mem::size_of::<T>();
    let mut out = ptr::null_mut();
    sift_pg_base::guard::call_host(|err| unsafe {
        out = crate::c::sift_host_alloc(ptr::null_mut(), ptr::null_mut(), bytes, 0, zero, err)
            .cast::<T>();
        if out.is_null() {
            SiftStatus::ErrOom
        } else {
            SiftStatus::Ok
        }
    })?;
    Ok(out)
}
#[inline]
pub(crate) unsafe fn pg_alloc_copy<T: Copy>(src: &[T]) -> Result<*mut T, sift_host::SiftError> {
    unsafe {
        let out = pg_alloc_raw::<T>(src.len(), false)?;
        sift_pg_base::guard::write_slice(out, src.as_ref());
        Ok(out)
    }
}
#[inline]
pub(crate) unsafe fn pg_alloc_pair_copy<A: Copy, B: Copy>(
    a: &[A],
    b: &[B],
    a_out: *mut *mut A,
    b_out: *mut *mut B,
    n_out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    let pa = unsafe { pg_alloc_copy(a)? };
    let pb = match unsafe { pg_alloc_copy(b) } {
        Ok(p) => p,
        Err(e) => {
            unsafe { crate::c::sift_host_free(pa) };
            return Err(e);
        }
    };
    unsafe {
        *a_out = pa;
        *b_out = pb;
        *n_out = a.len() as u32;
    }
    Ok(())
}
#[inline]
pub(crate) unsafe fn pg_cd_iter_init(
    it: &mut [u64; 9],
    gm: *const c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            crate::host::sift_col_delta_patches_all(it.as_mut_ptr().cast(), gm.cast());
        })
    }
}
pub(crate) unsafe fn pg_open_keymap_rel(
    sub: u64,
    heap: *mut HostRel,
    ix: *mut sift_abi::HostRel,
    spec: *const sift_abi::handles::SiftAggSpec,
    second_att: bool,
    write: bool,
    out: *mut *mut sift_pg_base::abi::engine::CSiftKeyMap,
    oid_out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = ptr::null_mut();
        let mut a_i1: i64 = 0;
        let mut a_i2: i64 = 0;
        let mut a_p3 = core::ptr::null_mut();
        let mut a_u1: u64 = 0;
        sift_pg_base::guard::call_host(|err| match sub {
            12 => crate::scope::store::pg::storage::sift_f2s_pg_scope_relation(
                heap,
                ix,
                spec.cast_mut().cast(),
                &raw mut a_i1,
                &raw mut a_i2,
                &raw mut a_p3,
                err,
            ),
            13 => crate::scope::store::pg::storage::sift_f2s_pg_scope_relation_index(
                heap,
                ix,
                spec.cast_mut().cast(),
                &raw mut a_i1,
                &raw mut a_i2,
                &raw mut a_p3,
                &raw mut a_u1,
                err,
            ),
            _ => SiftStatus::ErrInvalidParam,
        })?;
        let rel = a_p3;
        let att = if second_att { a_i2 } else { a_i1 } as i16;
        let res: Result<(), sift_host::SiftError> = (|| {
            crate::scope::store::pg::pg_try_copy(|| {
                *out = crate::host::sift_keymap_open(rel.cast(), att, write)
            })?;
            if !oid_out.is_null() {
                let mut ks_u1: u64 = 0;
                sift_pg_base::guard::call_host(|err| {
                    crate::scope::store::pg::storage::sift_f2s_pg_keystore_find(
                        i64::from(att),
                        rel,
                        &raw mut ks_u1,
                        err,
                    )
                })?;
                *oid_out = ks_u1 as u32;
            }
            Ok(())
        })();
        crate::scope::store::pg::phase_stats::sift_pg_w4_table_close_nolock(rel.cast());
        res
    }
}
#[inline]
pub(crate) unsafe fn pg_copy_val<T>(val: &T, dst: *mut u8) {
    unsafe {
        sift_pg_base::guard::copy_opt(
            core::ptr::from_ref(val).cast::<u8>(),
            dst.cast::<u8>(),
            core::mem::size_of::<T>(),
        );
    }
}
#[inline]
pub(crate) unsafe fn pg_copy_slice_out<T: Copy>(
    src: &[T],
    ptr_out: *mut *mut T,
    n_out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if src.is_empty() {
            return Ok(());
        }
        let out = pg_alloc_copy(src)?;
        *ptr_out = out;
        *n_out = src.len() as u32;
        Ok(())
    }
}
#[inline]
pub(crate) unsafe fn pg_mcxt_enter(
    parent: *mut HostMemCtx,
    name: *const core::ffi::c_char,
) -> Result<(*mut HostMemCtx, sift_pg_base::pg::PgMcxtGuard), sift_host::SiftError> {
    let mut scx = ptr::null_mut();
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::phase_stats::sift_pg_mcxt_create(
            parent, name, false, &mut scx, err,
        )
    })?;
    let prev = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(scx) };
    Ok((scx, prev))
}
