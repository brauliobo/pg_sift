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
#[cfg(feature = "testing")]
use crate::pg_args::PgArgs as TestArgs;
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
    #[link_name = "sift_pg_try_call"]
    pub(crate) fn sift_f2s_host_try(
        f: unsafe extern "C" fn(*mut c_void),
        arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2s_phase_visit(id: u32);
}
pub(crate) use crate::host::sift_col_meta_read;
#[inline]
pub(crate) unsafe fn host_try_copy<F: FnOnce()>(err: *mut SiftErrBuf, f: F) -> SiftStatus {
    const { assert!(!core::mem::needs_drop::<F>()) };
    unsafe extern "C" fn tramp<F: FnOnce()>(arg: *mut c_void) {
        let f = unsafe { ptr::read(arg.cast::<F>()) };
        f();
    }
    let f = core::mem::ManuallyDrop::new(f);
    unsafe { sift_f2s_host_try(tramp::<F>, (&raw const f).cast_mut().cast(), err) }
}
#[cfg(feature = "testing")]
pub(crate) use crate::scope::store::pg::test_sql::invoke as pg_t;
#[inline]
pub(crate) fn pg_cur_mcxt() -> *mut HostMemCtx {
    unsafe { sift_pg_base::pg::mcxt::mcxt_current() }
}
#[inline]
pub(crate) unsafe fn pg_close_share(rel: *mut HostRel) {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_table_close(rel.cast(), 1) };
}
#[inline]
pub(crate) unsafe fn pg_alloc_raw<T>(
    n: usize,
    zero: bool,
    err: &mut SiftErrBuf,
) -> Result<*mut T, SiftStatus> {
    let bytes = n.max(1) * core::mem::size_of::<T>();
    let out =
        unsafe { crate::c::sift_host_alloc(ptr::null_mut(), ptr::null_mut(), bytes, 0, zero, err) }
            .cast::<T>();
    if out.is_null() {
        Err(SiftStatus::ErrOom)
    } else {
        Ok(out)
    }
}
#[inline]
pub(crate) unsafe fn pg_alloc_copy<T: Copy>(
    src: &[T],
    err: &mut SiftErrBuf,
) -> Result<*mut T, SiftStatus> {
    unsafe {
        let out = (pg_alloc_raw::<T>(src.len(), false, err))?;
        sift_pg_base::guard::write_slice(out, src.as_ref());
        Ok(out)
    }
}
#[inline]
pub(crate) unsafe fn pg_alloc_pair_copy<A: Copy, B: Copy>(
    a: &[A],
    b: &[B],
    a_out: &mut *mut A,
    b_out: &mut *mut B,
    n_out: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let pa = match unsafe { pg_alloc_copy(a, err) } {
        Ok(p) => p,
        Err(st) => return st,
    };
    let pb = match unsafe { pg_alloc_copy(b, err) } {
        Ok(p) => p,
        Err(st) => {
            unsafe { crate::c::sift_host_free(pa) };
            return st;
        }
    };

    *a_out = pa;
    *b_out = pb;
    *n_out = a.len() as u32;

    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn pg_cd_iter_init(
    it: &mut [u64; 9],
    gm: *const c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            crate::host::sift_col_delta_patches_all(it.as_mut_ptr().cast(), gm.cast());
        })
    }
}
pub(crate) struct PgOpenKeymapRelArgs<'a0> {
    pub(crate) sub: u64,
    pub(crate) heap: *mut HostRel,
    pub(crate) ix: *mut c_void,
    pub(crate) spec: *const c_void,
    pub(crate) second_att: bool,
    pub(crate) write: bool,
    pub(crate) out: *mut *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub(crate) oid_out: *mut u32,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn pg_open_keymap_rel(
    PgOpenKeymapRelArgs {
        sub,
        heap,
        ix,
        spec,
        second_att,
        write,
        out,
        oid_out,
        err,
    }: PgOpenKeymapRelArgs<'_>,
) -> SiftStatus {
    unsafe {
        *out = ptr::null_mut();
        let mut a_i1: i64 = 0;
        let mut a_i2: i64 = 0;
        let mut a_p3 = core::ptr::null_mut();
        let mut a_u1: u64 = 0;
        crate::try_status!(match sub {
            12 => crate::scope::store::pg::storage::sift_f2s_pg_scope_relation(
                heap.cast(),
                ix,
                spec.cast_mut(),
                &raw mut a_i1,
                &raw mut a_i2,
                &raw mut a_p3,
                err,
            ),
            13 => crate::scope::store::pg::storage::sift_f2s_pg_scope_relation_index(
                heap.cast(),
                ix,
                spec.cast_mut(),
                &raw mut a_i1,
                &raw mut a_i2,
                &raw mut a_p3,
                &raw mut a_u1,
                err,
            ),
            _ => unreachable!(),
        });
        let rel = a_p3;
        let att = if second_att { a_i2 } else { a_i1 } as i16;
        let mut st2 = host_try_copy(err, || {
            *out = crate::host::sift_keymap_open(rel, att, write)
        });
        if st2 == SiftStatus::Ok && !oid_out.is_null() {
            let mut ks_u1: u64 = 0;
            st2 = crate::scope::store::pg::storage::sift_f2s_pg_keystore_find(
                i64::from(att),
                rel,
                &raw mut ks_u1,
                err,
            );
            if st2 == SiftStatus::Ok {
                *oid_out = ks_u1 as u32;
            }
        }
        crate::scope::store::pg::phase_stats::sift_pg_w4_table_close_nolock(rel.cast());
        st2
    }
}
#[inline]
pub(crate) unsafe fn pg_copy_val<T>(val: &T, dst: *mut c_void) {
    unsafe {
        ptr::copy_nonoverlapping(
            core::ptr::from_ref(val).cast::<u8>(),
            dst.cast::<u8>(),
            core::mem::size_of::<T>(),
        );
    }
}
#[inline]
pub(crate) unsafe fn pg_copy_slice_out<T: Copy>(
    src: &[T],
    ptr_out: &mut *mut T,
    n_out: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if src.is_empty() {
            return SiftStatus::Ok;
        }
        let out = sift_pg_base::try_status!(value, pg_alloc_copy(src, err));
        *ptr_out = out;
        *n_out = src.len() as u32;
        SiftStatus::Ok
    }
}
#[inline]
pub(crate) unsafe fn pg_mcxt_enter(
    parent: *mut HostMemCtx,
    name: *const core::ffi::c_char,
    err: &mut SiftErrBuf,
) -> Result<(*mut HostMemCtx, *mut HostMemCtx), SiftStatus> {
    let mut scx = ptr::null_mut();
    crate::check_status(unsafe {
        crate::scope::store::pg::phase_stats::sift_pg_mcxt_create(
            parent, name, false, &mut scx, err,
        )
    })?;
    let prev = unsafe { crate::scope::store::pg::phase_stats::sift_pg_mcxt_switch(scx) };
    Ok((scx, prev))
}
