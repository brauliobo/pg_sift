//! Thin C-ABI FFI shim for `src/col/flip7_col_fold_hooks.c`, backed by `#![forbid(unsafe_code)]`
//! `sift_col_am::src_fold`.

use core::ffi::{c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_col_am::src_fold::{FoldRaiseKind, SrcFoldState, VEC_WORDS};
use sift_host::SiftError;

use super::host_cb::{PgHost, PgOpCb};
use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftVec};
use crate::ffi_guard;
use crate::guard::opt_slice;

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_srcfold_state_new() -> *mut c_void {
    Box::into_raw(Box::new(SrcFoldState::new())).cast::<c_void>()
}

/// # Safety
/// `ptr` must be null or returned by [`sift_rs_srcfold_state_new`], freed at most once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_srcfold_state_drop(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: `ptr` was allocated via `Box::into_raw` in `sift_rs_srcfold_state_new`.
        let _ = unsafe { Box::from_raw(ptr.cast::<SrcFoldState>()) };
    }
}

/// # Safety
/// `st` must be a valid [`SrcFoldState`] handle; output pointers writable when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_srcfold_add_col(
    st: *mut c_void,
    attno: c_int,
    jmember: c_int,
    cls: c_int,
    takes_nan: bool,
    gate: c_int,
    vatt: c_int,
    jsonb_cast: bool,
    jint: bool,
    vatt_raises: bool,
    reads_vqual: bool,
    next_slot: c_int,
    slot_out: *mut c_int,
    is_new_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid handle.
        let s = unsafe { st.cast::<SrcFoldState>().as_mut() }.ok_or_else(|| {
            SiftError::InvalidParam {
                msg: "null SrcFoldState".into(),
            }
        })?;
        let (slot, is_new) = s.add_or_find_col(
            attno,
            jmember,
            cls,
            takes_nan,
            gate,
            vatt,
            jsonb_cast,
            jint,
            vatt_raises,
            reads_vqual,
            next_slot,
        )?;
        // SAFETY: output pointers are valid stack pointers from C.
        unsafe {
            if let Some(p) = slot_out.as_mut() {
                *p = slot;
            }
            if let Some(p) = is_new_out.as_mut() {
                *p = is_new;
            }
        }
        Ok(())
    })
}

/// # Safety
/// `st` must be a valid [`SrcFoldState`] handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_srcfold_set_flags(
    st: *mut c_void,
    count_only: bool,
    has_bq: bool,
) {
    // SAFETY: caller passes valid handle.
    if let Some(s) = unsafe { st.cast::<SrcFoldState>().as_mut() } {
        s.count_only = count_only;
        s.has_bq = has_bq;
    }
}

/// # Safety
/// `st` must be a valid [`SrcFoldState`] handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_srcfold_any_gated(st: *const c_void) -> bool {
    // SAFETY: caller passes valid handle.
    unsafe { st.cast::<SrcFoldState>().as_ref() }.is_some_and(SrcFoldState::any_gated)
}

/// # Safety
/// `st` must be a valid [`SrcFoldState`] handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_srcfold_reset_seen(st: *mut c_void) {
    // SAFETY: caller passes valid handle.
    if let Some(s) = unsafe { st.cast::<SrcFoldState>().as_mut() } {
        s.reset_seen();
    }
}

/// # Safety
/// `st` must be valid; `stats` and `cur` must point to 10 `u64` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_srcfold_merge_gran(
    st: *mut c_void,
    stats: *mut u64,
    cur: *const u64,
) {
    // SAFETY: caller passes valid `SrcFoldState` handle.
    if let Some(s) = unsafe { st.cast::<SrcFoldState>().as_mut() } {
        // SAFETY: `stats` points to 10 writable `u64`s.
        let st_arr = unsafe { &mut *(stats.cast::<[u64; 10]>()) };
        // SAFETY: `cur` points to 10 readable `u64`s.
        let cur_arr = unsafe { &*(cur.cast::<[u64; 10]>()) };
        s.add_gran_deltas(st_arr, cur_arr);
    }
}

/// # Safety
/// `st` must be valid; out pointers writable when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_srcfold_get_raise(
    st: *const c_void,
    col_out: *mut c_int,
    tag_out: *mut u64,
) -> bool {
    // SAFETY: caller passes valid handle.
    let Some(s) = (unsafe { st.cast::<SrcFoldState>().as_ref() }) else {
        return false;
    };
    // SAFETY: output pointers are valid stack pointers when non-null.
    unsafe {
        if let Some(p) = col_out.as_mut() {
            *p = s.raise_col;
        }
        if let Some(p) = tag_out.as_mut() {
            *p = s.raise_tag;
        }
    }
    s.raising
}

/// Runs `take_raises` for one `FoldRaiseKind` across `ncols` columns.
///
/// # Safety
/// `st`, `bs`, `raises` (`ncols` pointers), `tags` (`n_raw` entries), `gated_scratch` (`VEC_WORDS`)
/// must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_srcfold_take_raises(
    st: *mut c_void,
    bs: *mut CSiftBatchSel,
    raises: *const *const u64,
    ncols: c_int,
    kind: c_int,
    rows: *const u64,
    tags: *const u64,
    gated_scratch: *mut u64,
    ctx: *mut c_void,
    cb: PgOpCb,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid pointers.
        let (s, b) = unsafe { (st.cast::<SrcFoldState>().as_mut(), bs.as_mut()) };
        let (Some(s), Some(b)) = (s, b) else {
            return Ok(());
        };
        let want = match kind {
            0 => FoldRaiseKind::Where,
            1 => FoldRaiseKind::Read,
            _ => FoldRaiseKind::Gated,
        };
        let words = usize::from(b.n_raw).div_ceil(64).min(VEC_WORDS);
        let nc = ncols.max(0) as usize;
        // SAFETY: `raises` holds `nc` pointers; `tags` holds `n_raw` elements.
        let r_ptrs = unsafe { opt_slice(raises, nc) };
        // SAFETY: `tags` holds `n_raw` elements when non-null.
        let tag_sl = unsafe { opt_slice(tags, usize::from(b.n_raw)) };
        let host = PgHost::new(ctx, cb);
        let mut hit = [0u64; VEC_WORDS];
        for (i, &rp) in r_ptrs.iter().enumerate() {
            if rp.is_null() || s.raise_kind(i as i32) != want {
                continue;
            }
            let cast_ptr = if want == FoldRaiseKind::Gated {
                let gates = s.col_by_slot(i as i32).map_or(0, |c| c.gates);
                let _ = host.call(1, gates, 0, 0)?;
                gated_scratch.cast_const()
            } else {
                rows
            };
            // SAFETY: `cast_ptr` and `rp` cover `words` `u64` words.
            let cast_sl = unsafe { opt_slice(cast_ptr, words) };
            // SAFETY: `rp` covers `words` `u64` words.
            let col_r = unsafe { opt_slice(rp, words) };
            s.scan_raises_col(
                cast_sl,
                col_r,
                &mut hit,
                tag_sl,
                words,
                i as i32,
                want == FoldRaiseKind::Where,
            );
        }
        let left = SrcFoldState::clear_hits(&mut b.mask, &hit, words);
        b.all_active &= left == b.n_active;
        b.n_active = left;
        Ok(())
    })
}

/// Copies decoded column vectors into `dst_vecs` and invokes `refuse_nan` callback for `!nan_ok` slots.
///
/// # Safety
/// `st`, `dst_vecs`, and `src_vecs` must be valid for all slots in `st`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_srcfold_load_vecs(
    st: *const c_void,
    dst_vecs: *mut CSiftVec,
    src_vecs: *const CSiftVec,
    ctx: *mut c_void,
    cb: PgOpCb,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid handle.
        let s = unsafe { st.cast::<SrcFoldState>().as_ref() }.ok_or_else(|| {
            SiftError::InvalidParam {
                msg: "null SrcFoldState".into(),
            }
        })?;
        let host = PgHost::new(ctx, cb);
        for c in &s.cols {
            let slot = c.slot as usize;
            // SAFETY: `slot < ncols` in both `dst_vecs` and `src_vecs`.
            unsafe {
                let dst = dst_vecs.add(slot);
                *dst = *src_vecs.add(slot);
                (*dst).sel = core::ptr::null_mut();
            }
            if !c.nan_ok {
                let _ = host.call(2, slot as u64, 0, 0)?;
            }
        }
        Ok(())
    })
}

/// Runs `init_batch_mask` directly on `CSiftBatchSel`.
///
/// # Safety
/// `bs` must be valid; `src_mask` null or valid for `ceil(n_raw/64)` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_srcfold_begin_batch(
    bs: *mut CSiftBatchSel,
    src_mask: *const u64,
    n_raw: u16,
) -> u16 {
    // SAFETY: caller passes valid `bs`.
    let b = unsafe { &mut *bs };
    let words = usize::from(n_raw).div_ceil(64).min(VEC_WORDS);
    let sm = if src_mask.is_null() {
        None
    } else {
        // SAFETY: non-null `src_mask` covers `words` words.
        Some(unsafe { opt_slice(src_mask, words) })
    };
    b.n_raw = n_raw;
    let active = SrcFoldState::init_batch_mask(&mut b.mask, sm, n_raw);
    b.n_active = active;
    b.all_active = active == n_raw;
    b.has_sel = false;
    active
}
