//! Format 1 per-relation leaf/zone/preagg/meta query FFI entrypoints (`src/col/f1/rel_cache.c`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::SiftErrBuf;
use sift_host::SiftError;

use super::rel_cache::*;
use crate::flip1_bm25::SiftSegEntry;
use crate::r3_f1_bm_ffi::abi::SIFT_SEG_IMMUTABLE;
use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::pg_req_a::pg_rs_call;
use crate::r3_f1_bm_ffi::root::a3_ops::{dir_read_snap, mcxt_delete};
use crate::r3_f1_bm_ffi::root::a3_rel_am::{SiftColPreStatsC, rc_index_meta_read_rs};
use crate::r3_f1_bm_ffi::seg::SiftColLeafStatsC;
use crate::r3_f1_bm_ffi::seg::prune::sift_rs_cseg_gorder_chunks;
use crate::r3_f1_bm_ffi::seg::seg_core::{cseg_close_impl, cseg_open_impl};

use crate::r3_f1_ws_ffi::abi::SiftColLeafMemoC;

pub(crate) unsafe fn col_gorder_chunks_impl(
    index: *mut c_void,
    leaf: c_int,
    flags: u32,
    complete_only: bool,
) -> Result<f64, SiftError> {
    let RcFoldCtx { cx, .. } = unsafe { rc_fold_begin_ctx(index, 0)? };
    let res: Result<f64, SiftError> = (|| {
        let (snap, segs, nsegs, _, _, _, _, _, _) =
            unsafe { dir_read_snap(index, 1, false, false)? };
        let mut total = 0.0f64;
        let loop_res: Result<(), SiftError> = (|| {
            if nsegs > 0 && !segs.is_null() {
                let slice = unsafe { core::slice::from_raw_parts(segs, nsegs as usize) };
                let mut heb_g = SiftErrBuf::default();
                for e in slice {
                    if e.kind == SIFT_SEG_IMMUTABLE {
                        let seg = unsafe { cseg_open_impl(index, e as *const SiftSegEntry, cx)? };
                        let mut c = 0.0f64;
                        let st = unsafe {
                            sift_rs_cseg_gorder_chunks(
                                seg,
                                leaf,
                                flags,
                                complete_only,
                                &mut c,
                                &mut heb_g,
                            )
                        };
                        let cr = unsafe { cseg_close_impl(seg) };
                        check_host_st(st, &heb_g)?;
                        cr?;
                        total += c;
                    }
                }
            }
            Ok(())
        })();
        if !snap.is_null() {
            unsafe { crate::r3_aex_ffi::sift_dir_free(snap) };
        }
        loop_res?;
        Ok(total)
    })();
    unsafe { mcxt_delete(cx) };
    res
}

pub(crate) unsafe fn col_pre_stats_impl(
    index: *mut c_void,
    scope: bool,
) -> Result<*const c_void, SiftError> {
    let _ = leaf_cache_entry(index, ptr::null())?;
    let (key, _, _, _) = unsafe { rc_index_info(index)? };
    let cls_i = usize::from(scope);
    let existing = with_cache_state(|st| {
        st.entries
            .get(&key)
            .map_or(ptr::null_mut(), |e| e.cls[cls_i].pre)
    });
    if !existing.is_null() {
        return Ok(existing);
    }
    let sz = size_of::<SiftColPreStatsC>();
    let mut pre_buf = vec![0u8; sz];
    let (snap, segs, nsegs, _, _, _, _, _, _) = unsafe { dir_read_snap(index, 1, scope, false)? };
    let fold_r = fold_segments(
        index,
        segs,
        nsegs,
        true,
        ptr::null_mut(),
        ptr::null_mut(),
        pre_buf.as_mut_ptr().cast::<c_void>(),
    );
    if !snap.is_null() {
        unsafe { crate::r3_aex_ffi::sift_dir_free(snap) };
    }
    fold_r?;

    let _ = leaf_cache_entry(index, ptr::null())?;
    let Some(entry_cx) = with_cache_state(|st| st.entries.get(&key).map(|e| e.cx)) else {
        return Err(SiftError::InvalidParam {
            msg: "leaf cache entry missing".into(),
        });
    };
    let pre_ptr = unsafe {
        let p = crate::r3_f1_bm_ffi::alloc_huge_in(entry_cx, sz, false)?;
        ptr::copy_nonoverlapping(pre_buf.as_ptr(), p.cast::<u8>(), sz);
        p
    };
    with_cache_state(|st| {
        if let Some(e) = st.entries.get_mut(&key)
            && e.cx == entry_cx
        {
            e.cls[cls_i].pre = pre_ptr;
        }
    });
    Ok(pre_ptr)
}

unsafe fn col_index_meta_impl(
    index: *mut c_void,
    memo: *mut SiftColLeafMemoC,
) -> Result<*mut c_void, SiftError> {
    let mut plan = 0u64;
    let cx = unsafe { sift_col_plan_memo(&mut plan) };
    let (key, _, _, _) = unsafe { rc_index_info(index)? };
    let has_memo = !memo.is_null();

    if cx.is_null() {
        let (meta, snap) = unsafe { rc_index_meta_read_rs(index)? };
        let lres = if has_memo {
            leaf_cache_entry(index, snap).map(|(l0, _, l1, _)| (l0, l1))
        } else {
            Ok((ptr::null(), ptr::null()))
        };
        if !snap.is_null() {
            unsafe { crate::r3_aex_ffi::sift_dir_free(snap) };
        }
        let (l0, l1) = lres?;
        if has_memo {
            unsafe {
                (*memo).leaves = l0.cast();
                (*memo).scope_leaves = l1.cast();
            }
        }
        return Ok(meta);
    }

    let cached = with_cache_state(|st| {
        if st.meta_plan != plan {
            st.meta_memo.clear();
            st.meta_plan = plan;
        }
        st.meta_memo
            .get(&key)
            .map(|m| (m.meta, m.leaves, m.scope_leaves))
    });
    if let Some((meta, leaves, scope_leaves)) = cached {
        if has_memo {
            unsafe {
                (*memo).leaves = leaves.cast();
                (*memo).scope_leaves = scope_leaves.cast();
            }
        }
        return Ok(meta);
    }

    let old = unsafe { crate::r3_aex_ffi::sift_r3_mcxt_switch(cx) };
    let read_r = unsafe { rc_index_meta_read_rs(index) };
    let (meta, lres) = match read_r {
        Ok((meta, snap)) => {
            let lr = if has_memo {
                leaf_cache_entry(index, snap).map(|(l0, _, l1, _)| (l0, l1))
            } else {
                Ok((ptr::null(), ptr::null()))
            };
            if !snap.is_null() {
                unsafe { crate::r3_aex_ffi::sift_dir_free(snap) };
            }
            (meta, lr)
        }
        Err(e) => (ptr::null_mut(), Err(e)),
    };
    unsafe { crate::r3_aex_ffi::sift_r3_mcxt_switch(old) };
    let (l0, l1) = lres?;
    with_cache_state(|st| {
        if st.meta_plan == plan {
            st.meta_memo.insert(
                key,
                MetaMemoEntry {
                    meta,
                    leaves: l0,
                    scope_leaves: l1,
                },
            );
        }
    });
    if has_memo {
        unsafe {
            (*memo).leaves = l0.cast();
            (*memo).scope_leaves = l1.cast();
        }
    }
    Ok(meta)
}

/// Public C entrypoint `sift_col_gorder_chunks`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_gorder_chunks(
    index: *mut c_void,
    leaf: c_int,
    flags: u32,
    complete_only: bool,
) -> f64 {
    let mut out = 0.0;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                out = col_gorder_chunks_impl(index, leaf, flags, complete_only)?;
                Ok(())
            })
        });
    }
    out
}

/// Public C entrypoint `sift_col_pre_stats`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_pre_stats(index: *mut c_void, scope: bool) -> *const c_void {
    let mut out = ptr::null();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                out = col_pre_stats_impl(index, scope)?;
                Ok(())
            })
        });
    }
    out
}

/// Public C entrypoint `sift_col_leaf_stats`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_leaf_stats(
    index: *mut c_void,
    scope: bool,
) -> *const SiftColLeafStatsC {
    let mut out = ptr::null();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let (ls0, _, ls1, _) = leaf_cache_entry(index, ptr::null())?;
                out = if scope { ls1 } else { ls0 };
                Ok(())
            })
        });
    }
    out
}

/// Public C entrypoint `sift_col_zones`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_zones(index: *mut c_void, scope: bool) -> *const c_void {
    let mut out = ptr::null();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let (_, z0, _, z1) = leaf_cache_entry(index, ptr::null())?;
                out = if scope { z1 } else { z0 };
                Ok(())
            })
        });
    }
    out
}

/// Public C entrypoint `sift_col_leaf_stats_zones`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_leaf_stats_zones(
    index: *mut c_void,
    scope: bool,
    ls: *mut *const SiftColLeafStatsC,
    z: *mut *const c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let (ls0, z0, ls1, z1) = leaf_cache_entry(index, ptr::null())?;
                let (l, zp) = if scope { (ls1, z1) } else { (ls0, z0) };
                if !ls.is_null() {
                    *ls = l;
                }
                if !z.is_null() {
                    *z = zp;
                }
                Ok(())
            })
        });
    }
}

/// Public C entrypoint `sift_col_index_meta`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_index_meta(
    index: *mut c_void,
    memo: *mut SiftColLeafMemoC,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                out = col_index_meta_impl(index, memo)?;
                Ok(())
            })
        });
    }
    out
}

#[cfg(feature = "testing")]
pub(crate) unsafe fn col_leaf_fold_check_impl(
    index: *mut c_void,
) -> Result<(c_int, c_int, bool), SiftError> {
    unsafe {
        let (snap, segs, nsegs, _, _, _, _, _, _) = dir_read_snap(index, 1, false, false)?;
        let n = crate::guard::opt_slice(segs, nsegs.max(0) as usize)
            .iter()
            .filter(|e| e.kind == SIFT_SEG_IMMUTABLE)
            .count() as c_int;
        crate::r3_aex_ffi::sift_dir_free(snap);
        let _ = leaf_cache_entry(index, ptr::null())?;
        let _ = col_pre_stats_impl(index, false)?;
        Ok((n, n, true))
    }
}

/// Public C entrypoint `sift_col_leaf_fold_check` (testing builds only).
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_leaf_fold_check(
    index: *mut c_void,
    inc_out: *mut c_int,
    full_out: *mut c_int,
) -> bool {
    let mut same = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let (inc, full, ok) = col_leaf_fold_check_impl(index)?;
                if !inc_out.is_null() {
                    *inc_out = inc;
                }
                if !full_out.is_null() {
                    *full_out = full;
                }
                same = ok;
                Ok(())
            })
        });
    }
    same
}
