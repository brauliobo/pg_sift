//! Format 1 per-relation leaf/zone/preagg/meta query FFI entrypoints (`src/col/f1/rel_cache.c`).

use super::rel_cache::*;
use crate::flip1_bm25::SiftSegEntry;
use crate::r3_f1_bm_ffi::abi::SIFT_SEG_IMMUTABLE;
use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::seg::SiftColLeafStatsC;
use crate::r3_f1_bm_ffi::seg::prune::sift_rs_cseg_gorder_chunks;
use crate::r3_f1_bm_ffi::seg::seg_core::{cseg_close_impl, cseg_open_impl};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

/// # Safety
/// `index`, `out_n`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_gorder_chunks(
    index: *mut c_void,
    leaf: c_int,
    flags: u32,
    complete_only: bool,
    out_n: *mut f64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: creates temporary context and private rel.
        let super::rel_cache::RcFoldCtx { cx, .. } =
            unsafe { super::rel_cache::rc_fold_begin_ctx(index, 0)? };
        let res: Result<f64, SiftError> = (|| {
            let mut snap: *mut c_void = ptr::null_mut();
            let mut segs: *const SiftSegEntry = ptr::null();
            let mut nsegs: c_int = 0;
            crate::guard::host_try(|heb_d| {
                // SAFETY: reads directory.
                unsafe {
                    sift_r3_rc_dir_read_one(index, false, &mut snap, &mut segs, &mut nsegs, heb_d)
                }
            })?;
            let mut total = 0.0f64;
            let loop_res: Result<(), SiftError> = (|| {
                if nsegs > 0 && !segs.is_null() {
                    // SAFETY: `segs` has `nsegs` valid items.
                    let slice = unsafe { core::slice::from_raw_parts(segs, nsegs as usize) };
                    let mut heb_g = SiftErrBuf::default();
                    for e in slice {
                        if e.kind == SIFT_SEG_IMMUTABLE {
                            // SAFETY: opens immutable segment.
                            let seg =
                                unsafe { cseg_open_impl(index, e as *const SiftSegEntry, cx)? };
                            let mut c = 0.0f64;
                            // SAFETY: computes gorder chunk count.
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
                            // SAFETY: closes opened segment.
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
                // SAFETY: frees directory snapshot.
                unsafe { crate::r3_aex_ffi::sift_dir_free(snap) };
            }
            loop_res?;
            Ok(total)
        })();
        if !cx.is_null() {
            // SAFETY: deletes temporary context.
            unsafe { crate::r3_aex_ffi::sift_r3_mcxt_delete(cx) };
        }
        let val = res?;
        // SAFETY: `out_n` is non-null.
        unsafe { *out_n = val };
        Ok(())
    })
}

/// # Safety
/// `index`, `out_pre`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_pre_stats(
    index: *mut c_void,
    scope: bool,
    out_pre: *mut *const c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let _ = leaf_cache_entry(index, ptr::null())?;
        let mut key = 0u32;
        let mut rn = 0u32;
        let mut nc = 0;
        let mut ph = 0u32;
        crate::guard::host_try(|heb| {
            // SAFETY: reads relation OID.
            unsafe { sift_r3_rc_index_info(index, &mut key, &mut rn, &mut nc, &mut ph, heb) }
        })?;
        let cls_i = usize::from(scope);
        let existing = with_cache_state(|st| {
            st.entries
                .get(&key)
                .map_or(ptr::null_mut(), |e| e.cls[cls_i].pre)
        });
        if !existing.is_null() {
            // SAFETY: `out_pre` is non-null.
            unsafe { *out_pre = existing };
            return Ok(());
        }
        // SAFETY: reads `sizeof(SiftColPreStats)`.
        let sz = unsafe { sift_r3_rc_pre_size() };
        let mut pre_buf = vec![0u8; sz];
        let mut snap: *mut c_void = ptr::null_mut();
        let mut segs: *const SiftSegEntry = ptr::null();
        let mut nsegs: c_int = 0;
        crate::guard::host_try(|heb_d| {
            // SAFETY: reads directory for `scope`.
            unsafe {
                sift_r3_rc_dir_read_one(index, scope, &mut snap, &mut segs, &mut nsegs, heb_d)
            }
        })?;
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
            // SAFETY: frees directory snapshot.
            unsafe { crate::r3_aex_ffi::sift_dir_free(snap) };
        }
        fold_r?;

        // Entry may have been evicted during fold; re-fetch before storing `pre`.
        let _ = leaf_cache_entry(index, ptr::null())?;
        let Some(entry_cx) = with_cache_state(|st| st.entries.get(&key).map(|e| e.cx)) else {
            return Err(SiftError::InvalidParam {
                msg: "leaf cache entry missing".into(),
            });
        };
        // SAFETY: allocates and copies `pre_buf` into `entry_cx` outside RefCell borrow.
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
        // SAFETY: `out_pre` is non-null.
        unsafe { *out_pre = pre_ptr };
        Ok(())
    })
}

/// # Safety
/// `index`, `out_ls`, `out_z`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_leaf_stats_zones(
    index: *mut c_void,
    scope: bool,
    out_ls: *mut *const SiftColLeafStatsC,
    out_z: *mut *const c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let (ls0, z0, ls1, z1) = leaf_cache_entry(index, ptr::null())?;
        let (ls, z) = if scope { (ls1, z1) } else { (ls0, z0) };
        // SAFETY: `out_ls` and `out_z` may be null independently.
        unsafe {
            if !out_ls.is_null() {
                *out_ls = ls;
            }
            if !out_z.is_null() {
                *out_z = z;
            }
        }
        Ok(())
    })
}

/// # Safety
/// `index`, `out_meta`, `out_leaves`, `out_scope_leaves`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_index_meta(
    index: *mut c_void,
    out_meta: *mut *mut c_void,
    out_leaves: *mut *const SiftColLeafStatsC,
    out_scope_leaves: *mut *const SiftColLeafStatsC,
    has_memo: bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut plan = 0u64;
        // SAFETY: checks planning memo context.
        let cx = unsafe { sift_col_plan_memo(&mut plan) };
        let mut key = 0u32;
        let mut rn = 0u32;
        let mut nc = 0;
        let mut ph = 0u32;
        crate::guard::host_try(|heb| {
            // SAFETY: reads index OID.
            unsafe { sift_r3_rc_index_info(index, &mut key, &mut rn, &mut nc, &mut ph, heb) }
        })?;

        if cx.is_null() {
            let mut meta: *mut c_void = ptr::null_mut();
            let mut snap: *mut c_void = ptr::null_mut();
            crate::guard::host_try(|heb_m| {
                // SAFETY: reads index meta and returns snapshot.
                unsafe { sift_r3_rc_index_meta_read(index, &mut meta, &mut snap, heb_m) }
            })?;
            let lres = if has_memo {
                leaf_cache_entry(index, snap).map(|(l0, _, l1, _)| (l0, l1))
            } else {
                Ok((ptr::null(), ptr::null()))
            };
            if !snap.is_null() {
                // SAFETY: frees directory snapshot.
                unsafe { crate::r3_aex_ffi::sift_dir_free(snap) };
            }
            let (l0, l1) = lres?;
            // SAFETY: `out_meta` is valid.
            unsafe {
                *out_meta = meta;
                if has_memo {
                    *out_leaves = l0;
                    *out_scope_leaves = l1;
                }
            }
            return Ok(());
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
            // SAFETY: `out_meta`, `out_leaves`, `out_scope_leaves` are valid.
            unsafe {
                *out_meta = meta;
                if has_memo {
                    *out_leaves = leaves;
                    *out_scope_leaves = scope_leaves;
                }
            }
            return Ok(());
        }

        // SAFETY: switches into planning memo context for `index_meta_read`.
        let old = unsafe { crate::r3_aex_ffi::sift_r3_mcxt_switch(cx) };
        let mut meta: *mut c_void = ptr::null_mut();
        let mut snap: *mut c_void = ptr::null_mut();
        let mut heb_m = SiftErrBuf::default();
        // SAFETY: reads index meta.
        let r_st = unsafe { sift_r3_rc_index_meta_read(index, &mut meta, &mut snap, &mut heb_m) };
        let lres = if r_st == SiftStatus::Ok {
            leaf_cache_entry(index, snap).map(|(l0, _, l1, _)| (l0, l1))
        } else {
            Err(crate::r3_f1_bm_ffi::err_from_buf(r_st, &heb_m))
        };
        if !snap.is_null() {
            // SAFETY: frees snapshot.
            unsafe { crate::r3_aex_ffi::sift_dir_free(snap) };
        }
        // SAFETY: restores caller memory context.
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
        // SAFETY: `out_meta` etc. are valid.
        unsafe {
            *out_meta = meta;
            if has_memo {
                *out_leaves = l0;
                *out_scope_leaves = l1;
            }
        }
        Ok(())
    })
}

/// # Safety
/// `index`, `inc_out`, `full_out`, `same_out`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_leaf_fold_check(
    index: *mut c_void,
    inc_out: *mut c_int,
    full_out: *mut c_int,
    same_out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: `index` and out pointers are valid.
        crate::guard::host_try(|heb| unsafe {
            sift_r3_rc_leaf_fold_check(index, inc_out, full_out, same_out, heb)
        })
    })
}
