//! Format 1 segment dictionary FFI entrypoints (`src/col/f1/seg/dict.c` part 1 FFI).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::am_table_ffi::col_api::SIFT_COLS_STR;
use crate::am_table_ffi::f1_dict::{SiftCDictC, SiftColDictC, sift_cdict_view};
use crate::am_table_ffi::f1_dict_order::sift_cdict_str;
use crate::flip7_core_root::col_dictcache_api::sift_cseg_dict_peek;
use crate::r3_f1_bm_ffi::abi::sift_r3_mcxt_create;
#[cfg(feature = "testing")]
use crate::r3_f1_bm_ffi::seg::dict::sift_stream_dict_count;
use crate::r3_f1_bm_ffi::seg::dict::{
    DICT_LAZY_RATIO, DICT_STREAM_PARSE_MAX, cseg_dict_impl, cseg_dict_release_impl, dict_load_impl,
    look_code_str_impl, look_lazy_left, seg_dict_look_impl, seg_dict_region, sift_r3_set_lazy_view,
};
use crate::r3_f1_bm_ffi::seg::{DictLookC, SiftColSegmentC};

/* ---------- FFI entrypoints ---------- */

/// FFI entrypoint for `sift_cseg_dict_stored`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid.
pub unsafe fn sift_rs_cseg_dict_stored(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid and non-null per caller contract.
        if unsafe { (*(*(*seg).schema).cols.add(col as usize)).store } != SIFT_COLS_STR {
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = 0 };
            return Ok(());
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_dict_region`.
        let (_, len) = unsafe { seg_dict_region(seg, col)? };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = len };
        Ok(())
    })
}

/// FFI entrypoint for `dict_load` (used by `sift_cseg_dict_cached` trampoline).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dict_load(
    seg: *mut SiftColSegmentC,
    col: c_int,
    mcxt: *mut HostMemCtx,
    out: *mut *mut SiftCDictC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `dict_load_impl`.
        let d = unsafe { dict_load_impl(seg, col, mcxt)? };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = d };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_dict`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_dict(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut *mut SiftCDictC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_dict_impl`.
        let d = unsafe { cseg_dict_impl(seg, col)? };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = d };
        Ok(())
    })
}

pub(super) enum DictPeekResult {
    NotStr,
    Cached(*mut SiftCDictC),
    Look(*mut DictLookC),
}

pub(super) unsafe fn dict_peek_or_look(
    seg: *mut SiftColSegmentC,
    col: c_int,
) -> Result<DictPeekResult, sift_host::SiftError> {
    // SAFETY: `seg`, `seg.schema`, and `seg.priv_ptr` are valid.
    unsafe {
        let s = &*seg;
        if (*(*s.schema).cols.add(col as usize)).store != SIFT_COLS_STR {
            return Ok(DictPeekResult::NotStr);
        }
        let pv = &mut *s.priv_ptr;
        let c = col as usize;
        if (*pv.dict.add(c)).is_null() {
            *pv.dict.add(c) = sift_cseg_dict_peek(seg.cast(), col).cast();
        }
        let cached = *pv.dict.add(c);
        if !cached.is_null() {
            return Ok(DictPeekResult::Cached(cached));
        }
        Ok(DictPeekResult::Look(seg_dict_look_impl(seg, col)?))
    }
}

/// FFI entrypoint for `sift_cseg_dict_stream`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_cseg_dict_stream(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut *mut SiftCDictC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` and `seg.priv_ptr` are valid.
        let s = unsafe { &*seg };
        // SAFETY: `s.priv_ptr` is valid.
        let pv = unsafe { &mut *s.priv_ptr };
        let c = col as usize;
        // SAFETY: peeks cached dict or opens lazy dict lookup.
        match unsafe { dict_peek_or_look(seg, col)? } {
            DictPeekResult::NotStr => {
                // SAFETY: `out` is valid.
                unsafe { *out = ptr::null_mut() };
                return Ok(());
            }
            DictPeekResult::Cached(_) => {}
            DictPeekResult::Look(l) => {
                if !l.is_null() {
                    // SAFETY: `l` is valid.
                    let lr = unsafe { &mut *l };
                    let est = (lr.nbytes as usize) + ((lr.n as usize) + 1) * 4;
                    if est > DICT_STREAM_PARSE_MAX {
                        // SAFETY: `out` is valid and within bounds per caller contract.
                        unsafe { *out = &mut lr.stub };
                        return Ok(());
                    }
                }
                let mut cx: *mut HostMemCtx = ptr::null_mut();
                crate::guard::host_try(|eb| {
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_create`.
                    unsafe {
                        sift_r3_mcxt_create(
                            s.mcxt,
                            c"sift_col stream dictionary".as_ptr(),
                            false,
                            &mut cx,
                            eb,
                        )
                    }
                })?;
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `dict_load_impl`.
                unsafe {
                    *pv.stream_cx.add(c) = cx;
                    *pv.dict.add(c) = dict_load_impl(seg, col, cx)?;
                }
                #[cfg(feature = "testing")]
                sift_stream_dict_count(1);
            }
        }
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = *pv.dict.add(c) };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_dict_release`.
///
/// # Safety
/// `seg` and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_dict_release(
    seg: *mut SiftColSegmentC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_dict_release_impl`.
    crate::ffi_guard!(err, { unsafe { cseg_dict_release_impl(seg) } })
}

/// FFI entrypoint for `seg_dict_look`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_seg_dict_look(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut *mut DictLookC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_dict_look_impl`.
        let l = unsafe { seg_dict_look_impl(seg, col)? };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = l };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_dict_counted`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_cseg_dict_counted(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid and non-null per caller contract.
        let ok = if unsafe { (*(*(*seg).schema).cols.add(col as usize)).store } != SIFT_COLS_STR {
            false
        } else {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_dict_look_impl`.
            let l = unsafe { seg_dict_look_impl(seg, col)? };
            // SAFETY: `l` is valid and non-null per caller contract.
            !l.is_null() && unsafe { (*l).cum_at } != 0
        };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = ok };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_dict_hashed`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_cseg_dict_hashed(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid and non-null per caller contract.
        let ok = if unsafe { (*(*(*seg).schema).cols.add(col as usize)).store } != SIFT_COLS_STR {
            false
        } else {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_dict_look_impl`.
            let l = unsafe { seg_dict_look_impl(seg, col)? };
            // SAFETY: `l` is valid and non-null per caller contract.
            !l.is_null() && unsafe { (*l).hash_at } != 0
        };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = ok };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_dict_lazy`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_dict_lazy(
    seg: *mut SiftColSegmentC,
    col: c_int,
    want: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: checks whether uncached lazy dict lookup can satisfy `want` reads.
        let l = match unsafe { dict_peek_or_look(seg, col)? } {
            DictPeekResult::Look(l) if !l.is_null() => l,
            _ => {
                // SAFETY: `out` is valid.
                unsafe { *out = false };
                return Ok(());
            }
        };
        // SAFETY: `l` is valid and properly aligned per caller contract.
        let lr = unsafe { &mut *l };
        if (u64::from(lr.reads) + u64::from(want)) * DICT_LAZY_RATIO >= u64::from(lr.n) {
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = false };
            return Ok(());
        }
        lr.reads += want;
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = true };
        Ok(())
    })
}

/// FFI entrypoint for `lazy_get`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_lazy_get(
    gctx: *const c_void,
    code: u32,
    len: *mut u32,
    buf: *mut c_char,
    out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let l = gctx as *mut DictLookC;
        // SAFETY: `l` is valid and properly aligned per caller contract.
        let p = if !look_lazy_left(unsafe { &*l }) {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_dict_impl`.
            let d = unsafe { cseg_dict_impl((*l).seg, (*l).col)? };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cdict_str`.
            unsafe { sift_cdict_str(d, code, len) }
        } else {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `look_code_str_impl`.
            unsafe { look_code_str_impl(l, code, len, buf)? }
        };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = p };
        Ok(())
    })
}

/// FFI entrypoint for `sift_col_dict_full`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_dict_full(
    gctx: *const c_void,
    self_view: *mut SiftColDictC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `gctx.cast` is valid and properly aligned per caller contract.
        let l = unsafe { &*gctx.cast::<DictLookC>() };
        // SAFETY: `self_view` is valid and non-null per caller contract.
        let id = unsafe { (*self_view).id };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_dict_impl`.
        let d = unsafe { cseg_dict_impl(l.seg, l.col)? };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cdict_view`.
        unsafe { sift_cdict_view(d, id, self_view) };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_dict_view_lazy`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_dict_view_lazy(
    seg: *mut SiftColSegmentC,
    col: c_int,
    view: *mut SiftColDictC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: checks whether uncached lazy dict lookup has lazy reads left.
        let l = match unsafe { dict_peek_or_look(seg, col)? } {
            // SAFETY: `l` is non-null and valid.
            DictPeekResult::Look(l) if !l.is_null() && look_lazy_left(unsafe { &*l }) => l,
            _ => {
                // SAFETY: `out` is valid.
                unsafe { *out = false };
                return Ok(());
            }
        };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_set_lazy_view`.
        unsafe {
            sift_r3_set_lazy_view(l, view);
            *out = true;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_dict_get`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_cseg_dict_get(
    seg: *mut SiftColSegmentC,
    col: c_int,
    code: u32,
    len: *mut u32,
    buf: *mut c_char,
    out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_dict_look_impl`.
        let l = unsafe { seg_dict_look_impl(seg, col)? };
        // SAFETY: `seg` is valid and non-null per caller contract.
        let p = if l.is_null() || !unsafe { (*(*(*seg).priv_ptr).dict.add(col as usize)).is_null() }
        {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_dict_impl`.
            let d = unsafe { cseg_dict_impl(seg, col)? };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cdict_str`.
            unsafe { sift_cdict_str(d, code, len) }
        } else {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `look_code_str_impl`.
            unsafe { look_code_str_impl(l, code, len, buf)? }
        };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = p };
        Ok(())
    })
}
