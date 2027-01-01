use super::map_cells;
pub use crate::abi::consts::MAX_ALLOC_SIZE;
use crate::c::{sift_host_alloc, sift_host_free, sift_host_realloc};
use core::ffi::c_void;
use core::ptr;
pub use sift_abi::format::SIFT_PAGE_PAYLOAD;
pub use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
pub use sift_f2_scope_store::chunk_planes::ScopePlaneSpan;
use sift_host::SiftError;
pub const SIFT_SCOPE_CHUNK_BYTES: usize = 64 * 1024;
pub use crate::f2::consts::SIFT_L1_REL_OFF;
pub use crate::f2::consts::{
    SEC_SCOPE_DAYBLOCKS, SEC_SCOPE_EXCL, SEC_SCOPE_HDR, SEC_SCOPE_L2_YEAR, SEC_SCOPE_MEMBER_KEYS, SEC_SCOPE_MONTHMAP,
    SIFT_ENT_ROUTE_MAGIC, SIFT_ENT_ROUTE_VER, SIFT_SEC_FOOTER_OFF64, SIFT_SEC_TOPK_BLOCKS, SIFT_SMETA_DICT64,
    SIFT_SMETA_TOPK_WIDE,
};
pub use crate::f2::consts::{SIFT_SCOPE_KEY_BLOCK, SIFT_SCOPE_SECTIONS_CAP};
pub use crate::f2::scope::common::{
    SEC_SCOPE_ENT_ROUTE, SEC_SCOPE_L0_SLICE, SEC_SCOPE_L1, SEC_SCOPE_L2, SEC_SCOPE_TOPK,
};
pub use crate::f2::scope::common::{SIFT_L2_HAS_MONTHMAP, SIFT_L2_HAS_TOPK, SIFT_L2_REL_OFF};
pub use sift_abi::ffi::CRelFileLocator;
pub use sift_f2_scope_store::store_common_abi_types::{
    CScopeEmSpan, CScopeNewPart, CSiftScopeEntityMonthEntry, CSiftScopeMemberKey, CSiftScopePartMapEntry,
    SEC_SCOPE_COW_CHUNK, SEC_SCOPE_COW_EM, SIFT_SCOPE_EXTENT_BIT, SIFT_SCOPE_META_MAGIC,
};
pub use sift_pg_base::backend_cell::PgBackendRaw;
#[inline]
pub(crate) fn status_to_err(st: SiftStatus, eb: &SiftErrBuf) -> Result<(), SiftError> {
    if st == SiftStatus::Ok {
        return Ok(());
    }
    Err(sift_pg_base::guard::err_from_buf(st, eb))
}
#[inline]
pub(crate) fn host_palloc(bytes: usize, zero: bool) -> Result<*mut u8, SiftError> {
    let mut eb = SiftErrBuf::default();
    let ptr =
        unsafe { sift_host_alloc(ptr::null_mut::<HostMemCtx>(), ptr::null_mut(), bytes.max(1), 8, zero, &mut eb) };
    if ptr.is_null() {
        return Err(if eb.status != SiftStatus::Ok as u32 {
            sift_pg_base::guard::err_from_buf(SiftStatus::ErrOom, &eb)
        } else {
            SiftError::oom(format!("out of memory allocating {bytes} bytes"), String::new())
        });
    }
    Ok(ptr)
}
#[inline]
pub unsafe fn host_pfree<T>(p: *mut T) {
    if !p.is_null() {
        unsafe { sift_host_free(p) };
    }
}
pub(crate) unsafe fn host_grow_buf(
    mcxt: &HostMemCtx,
    buf: &mut *mut u8,
    cap: &mut usize,
    need: usize,
) -> Result<(), SiftError> {
    unsafe {
        if need <= *cap {
            return Ok(());
        }
        let bytes = need.max(1);
        let mut eb = SiftErrBuf::default();
        let new_ptr = if (*buf).is_null() {
            sift_host_alloc(mcxt.as_ptr(), ptr::null_mut(), bytes, 8, false, &mut eb)
        } else {
            sift_host_realloc((*buf).cast(), ptr::null_mut(), bytes, &mut eb)
        };
        if new_ptr.is_null() {
            return Err(sift_pg_base::guard::err_from_buf(SiftStatus::ErrOom, &eb));
        }
        *buf = new_ptr.cast::<u8>();
        *cap = need;
        Ok(())
    }
}
pub(crate) fn create_temp_allocset(name: &core::ffi::CStr) -> Result<(*mut HostMemCtx, *mut HostMemCtx), SiftError> {
    let (mut cx, mut out_cx) = (ptr::null_mut(), ptr::null_mut());
    unsafe { map_cells::sift_f2b_hook_allocset_create(name.as_ptr(), &mut cx, &mut out_cx) }?;
    Ok((cx, out_cx))
}
pub use crate::shared::CScopeChunkExtent;
pub use crate::shared::CSiftByteRange;
#[inline]
pub(crate) unsafe fn host_alloc_cur(bytes: usize, zero: bool, err: *mut SiftErrBuf) -> *mut u8 {
    unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), bytes, 0, zero, err) }
}
#[inline]
pub(crate) unsafe fn mcxt_create_child(
    name: &core::ffi::CStr,
    exact: bool,
) -> Result<*mut HostMemCtx, sift_host::SiftError> {
    let parent = super::pg_leaf::sift_host_current_mcxt();
    let mut cx = ptr::null_mut();
    crate::call_host_ptr(|err| unsafe {
        crate::scope::store::pg::sift_pg_mcxt_create(
            sift_pg_base::pg::context(parent),
            name.as_ptr(),
            exact,
            &mut cx,
            err,
        )
    })?;
    Ok(cx)
}
#[inline]
pub(crate) unsafe fn mcxt_create_switch(
    rel: Option<&HostRel>,
    name: &core::ffi::CStr,
    exact: bool,
) -> (*mut c_void, sift_pg_base::pg::PgMcxtGuard) {
    let mut cx = ptr::null_mut();
    let old = unsafe {
        let cur = super::pg_leaf::sift_host_current_mcxt();
        sift_pg_base::pg::frame::pg_rs_call(rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()), |eb| {
            crate::scope::store::pg::sift_pg_mcxt_create(
                sift_pg_base::pg::context(cur),
                name.as_ptr(),
                exact,
                &mut cx,
                eb,
            )
        });
        sift_pg_base::pg::PgMcxtGuard::switch(cx)
    };
    (cx.cast(), old)
}
#[inline]
pub(crate) const fn meas_mask_low_bits(nb: u32) -> crate::scope::store::over::core::CSiftMeasMask {
    let w = if nb >= 128 {
        [u64::MAX, u64::MAX]
    } else if nb >= 64 {
        [u64::MAX, (1u64 << (nb - 64)) - 1]
    } else {
        [(1u64 << nb) - 1, 0]
    };
    crate::scope::store::over::core::CSiftMeasMask { w }
}
#[inline]
pub(crate) unsafe fn host_alloc_in(cx: *mut HostMemCtx, bytes: usize, zero: bool, err: *mut SiftErrBuf) -> *mut u8 {
    unsafe { sift_host_alloc(cx, ptr::null_mut(), bytes, 0, zero, err) }
}
pub(crate) fn union_u16(mut a: &[u16], mut b: &[u16], out: &mut [u16]) -> u32 {
    let mut k = 0usize;
    let push = |out: &mut [u16], k: &mut usize, v: u16| {
        if *k < out.len() && (*k == 0 || out[*k - 1] != v) {
            out[*k] = v;
            *k += 1;
        }
    };
    while let (Some(&av), Some(&bv)) = (a.first(), b.first()) {
        if k >= out.len() {
            break;
        }
        let v = match av.cmp(&bv) {
            core::cmp::Ordering::Less => {
                a = &a[1..];
                av
            }
            core::cmp::Ordering::Greater => {
                b = &b[1..];
                bv
            }
            core::cmp::Ordering::Equal => {
                a = &a[1..];
                b = &b[1..];
                av
            }
        };
        push(out, &mut k, v);
    }
    for &x in a {
        if k >= out.len() {
            break;
        }
        push(out, &mut k, x);
    }
    for &x in b {
        if k >= out.len() {
            break;
        }
        push(out, &mut k, x);
    }
    k as u32
}
pub(crate) unsafe fn horizon_begin_pair(rel: &HostRel, summary: &sift_abi::HostRel) {
    if summary.as_ptr() != rel.as_ptr().cast() {
        unsafe {
            crate::pg_try_fn(rel.as_ptr(), || {
                crate::scope::store::pg::sift_pg_horizon_vac_begin(rel.as_ptr())?;
                let s2 = crate::scope::store::pg::sift_pg_horizon_vac_begin(summary.as_ptr());
                if s2.is_err() {
                    crate::host::sift_horizon_vacuum_read_end(rel.as_ptr());
                    return s2;
                }
                Ok(())
            });
        }
    }
}
#[inline]
pub(crate) unsafe fn free_nonnull_ptrs(ptrs: &[*mut c_void]) {
    for &p in ptrs {
        if !p.is_null() {
            unsafe { sift_host_free(p) };
        }
    }
}
