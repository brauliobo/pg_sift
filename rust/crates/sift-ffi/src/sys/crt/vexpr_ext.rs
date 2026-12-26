//! Thin C-ABI FFI shim for `src/agg/vexpr/ext_pg.c`, backed by `#![forbid(unsafe_code)]`
//! `sift_col_am::vexpr_ext_ops`.

use core::ffi::{c_int, c_void};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_col_am::vexpr_ext_ops::{fold_ascii_case, has_high_byte};

use crate::agg_core::exec::{CSiftStrView, CSiftVec};
use crate::c_host::sift_host_alloc;
use crate::ffi_guard;
use crate::guard::{host_try, opt_slice, opt_slice_mut};
use crate::r3_apv_ffi::vexpr_ext::{sift_rs_vx_concat_valid, sift_rs_vx_vword};

#[inline]
fn make_strview(bytes: &[u8], ptr: *const u8) -> CSiftStrView {
    let mut prefix = [0u8; 4];
    let mut tail = [0u8; 8];
    let pn = bytes.len().min(4);
    prefix[..pn].copy_from_slice(&bytes[..pn]);
    if bytes.len() <= 12 {
        if bytes.len() > 4 {
            let tn = bytes.len() - 4;
            tail[..tn].copy_from_slice(&bytes[4..4 + tn]);
        }
    } else {
        tail = (ptr as usize as u64).to_ne_bytes();
    }
    CSiftStrView {
        len: bytes.len() as u32,
        prefix,
        u: crate::agg_core::exec::CSiftStrViewTail { tail },
    }
}

#[inline]
unsafe fn strview_bytes(sv: &CSiftStrView) -> &[u8] {
    let len = sv.len as usize;
    if len <= 12 {
        // SAFETY: `prefix` + `u.tail` are contiguous 12 bytes inside `#[repr(C)] CSiftStrView`.
        unsafe { core::slice::from_raw_parts(sv.prefix.as_ptr(), len) }
    } else {
        // SAFETY: `len > 12` stores the external byte pointer in `u.tail`.
        let p = u64::from_ne_bytes(unsafe { sv.u.tail }) as usize as *const u8;
        // SAFETY: caller guarantees external string pointer is valid for `len` bytes.
        unsafe { core::slice::from_raw_parts(p, len) }
    }
}

/// Executes `VOP_STR_CONCAT` over `a`, `b` into `d` (allocating >12-byte results in `bcx`).
///
/// # Safety
/// All vector and bitmap pointers must be valid for `n` rows; `bcx` valid for `sift_host_alloc`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_vx_ext_str_concat(
    bcx: *mut HostMemCtx,
    d: *mut CSiftVec,
    a: *const CSiftVec,
    b: *const CSiftVec,
    strict: bool,
    act: *const u64,
    n: u16,
    fail_at: *mut c_int,
) {
    // SAFETY: caller provides valid vector pointers.
    unsafe { sift_rs_vx_concat_valid(d, a, b, strict, n) };
    let nw = usize::from(n).div_ceil(64);
    // SAFETY: `act` covers `nw` words; vector data buffers cover `n` `CSiftStrView`s.
    let (act_sl, av, bv, out) = unsafe {
        (
            opt_slice(act, nw),
            opt_slice((*a).data.cast::<CSiftStrView>(), usize::from(n)),
            opt_slice((*b).data.cast::<CSiftStrView>(), usize::from(n)),
            opt_slice_mut((*d).data.cast::<CSiftStrView>(), usize::from(n)),
        )
    };
    for (w, &aw) in act_sl.iter().enumerate() {
        // SAFETY: `a` and `b` are valid.
        let va = unsafe { sift_rs_vx_vword(a, w as c_int, n) };
        // SAFETY: `b` is valid.
        let vb = unsafe { sift_rs_vx_vword(b, w as c_int, n) };
        let mut rows = if strict { aw & va & vb } else { aw };
        while rows != 0 {
            let bit = rows.trailing_zeros();
            rows &= rows - 1;
            let row = (w * 64) + bit as usize;
            // SAFETY: `fail_at` is a valid pointer when non-null.
            if let Some(fp) = unsafe { fail_at.as_mut() } {
                *fp = row as c_int;
            }
            let ha = strict || ((va >> bit) & 1) != 0;
            let hb = strict || ((vb >> bit) & 1) != 0;
            let as_sl = if ha {
                // SAFETY: string views are valid for active rows.
                unsafe { strview_bytes(&av[row]) }
            } else {
                &[]
            };
            let bs_sl = if hb {
                // SAFETY: string views are valid for active rows.
                unsafe { strview_bytes(&bv[row]) }
            } else {
                &[]
            };
            let tot = as_sl.len() + bs_sl.len();
            if tot == 0 {
                out[row] = make_strview(&[], core::ptr::null());
            } else if bs_sl.is_empty() {
                out[row] = av[row];
            } else if as_sl.is_empty() {
                out[row] = bv[row];
            } else if tot <= 12 {
                let mut ib = [0u8; 12];
                ib[..as_sl.len()].copy_from_slice(as_sl);
                ib[as_sl.len()..tot].copy_from_slice(bs_sl);
                out[row] = make_strview(&ib[..tot], core::ptr::null());
            } else {
                let mut eb = SiftErrBuf::zeroed();
                // SAFETY: `bcx` is a valid `HostMemCtx`.
                let dst =
                    unsafe { sift_host_alloc(bcx, core::ptr::null_mut(), tot, 1, false, &mut eb) }
                        .cast::<u8>();
                if !dst.is_null() {
                    // SAFETY: `dst` has `tot` writable bytes.
                    let dsl = unsafe { core::slice::from_raw_parts_mut(dst, tot) };
                    dsl[..as_sl.len()].copy_from_slice(as_sl);
                    dsl[as_sl.len()..tot].copy_from_slice(bs_sl);
                    out[row] = make_strview(dsl, dst);
                }
            }
        }
    }
}

/// Executes `VOP_STR_UNARY` (`lower`/`upper`) ASCII fast path in Rust, delegating non-ASCII rows
/// to a `SIFT_HOST_TRY`-guarded callback `slow_cb`.
///
/// # Safety
/// All vector and bitmap pointers must be valid for `n` rows; `slow_cb` must not unwind via `siglongjmp`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_vx_ext_str_unary(
    bcx: *mut HostMemCtx,
    d: *mut CSiftVec,
    a: *const CSiftVec,
    upper: bool,
    c_ctype: bool,
    ascii_ok: bool,
    act: *const u64,
    n: u16,
    fail_at: *mut c_int,
    slow_ctx: *mut c_void,
    slow_cb: unsafe extern "C" fn(
        *mut c_void,
        *const u8,
        u32,
        bool,
        *mut *const u8,
        *mut u32,
        *mut SiftErrBuf,
    ) -> SiftStatus,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nw = usize::from(n).div_ceil(64);
        // SAFETY: caller provides valid vector pointers.
        let (a_ref, d_ref) = unsafe { (&*a, &mut *d) };
        d_ref.all_valid = a_ref.all_valid;
        if a_ref.all_valid {
            d_ref.valid = core::ptr::null_mut();
        }
        // SAFETY: slices cover `nw` words / `n` elements.
        let (act_sl, av, out) = unsafe {
            (
                opt_slice(act, nw),
                opt_slice(a_ref.data.cast::<CSiftStrView>(), usize::from(n)),
                opt_slice_mut(d_ref.data.cast::<CSiftStrView>(), usize::from(n)),
            )
        };
        let mut chk = [0u64; 32];
        for w in 0..nw {
            // SAFETY: `a` is valid.
            let vw = unsafe { sift_rs_vx_vword(a, w as c_int, n) };
            if !a_ref.all_valid && !d_ref.valid.is_null() {
                // SAFETY: `d_ref.valid` covers `nw` words.
                unsafe { *d_ref.valid.add(w) = vw };
            }
            chk[w] = act_sl[w] & vw;
        }
        for (w, &cw) in chk.iter().enumerate().take(nw) {
            let mut m = cw;
            while m != 0 {
                let bit = m.trailing_zeros();
                m &= m - 1;
                let row = (w * 64) + bit as usize;
                // SAFETY: `fail_at` is writable when non-null.
                if let Some(fp) = unsafe { fail_at.as_mut() } {
                    *fp = row as c_int;
                }
                // SAFETY: string view is valid for active row.
                let s = unsafe { strview_bytes(&av[row]) };
                let len = s.len();
                if len == 0 {
                    out[row] = make_strview(&[], core::ptr::null());
                } else if ascii_ok && (c_ctype || !has_high_byte(s)) {
                    if len <= 12 {
                        let mut ib = [0u8; 12];
                        fold_ascii_case(s, &mut ib[..len], upper);
                        out[row] = make_strview(&ib[..len], core::ptr::null());
                    } else {
                        let mut eb = SiftErrBuf::zeroed();
                        // SAFETY: `bcx` is a valid `HostMemCtx`.
                        let dst = unsafe {
                            sift_host_alloc(bcx, core::ptr::null_mut(), len, 1, false, &mut eb)
                        }
                        .cast::<u8>();
                        if !dst.is_null() {
                            // SAFETY: `dst` holds `len` writable bytes.
                            let dsl = unsafe { core::slice::from_raw_parts_mut(dst, len) };
                            fold_ascii_case(s, dsl, upper);
                            out[row] = make_strview(dsl, dst);
                        }
                    }
                } else {
                    let mut ptr: *const u8 = core::ptr::null();
                    let mut out_len = 0u32;
                    host_try(|eb| {
                        // SAFETY: `slow_cb` is `SIFT_HOST_TRY`-guarded and populates `(ptr, out_len)`.
                        unsafe {
                            slow_cb(
                                slow_ctx,
                                s.as_ptr(),
                                len as u32,
                                upper,
                                &mut ptr,
                                &mut out_len,
                                eb,
                            )
                        }
                    })?;
                    // SAFETY: `ptr` is valid for `out_len` bytes in `bcx`; null signals captured PG data exception.
                    if ptr.is_null() {
                        return Ok(());
                    }
                    let res = unsafe { opt_slice(ptr, out_len as usize) };
                    out[row] = make_strview(res, ptr);
                }
            }
        }
        Ok(())
    })
}

/// Computes `d->valid` and `chk` mask for `VOP_STR_SUBSTR`.
///
/// # Safety
/// All vector and bitmap pointers must cover `n` rows.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_vx_ext_substr_masks(
    d: *mut CSiftVec,
    a: *const CSiftVec,
    st: *const CSiftVec,
    ln: *const CSiftVec,
    has_cnt: bool,
    act: *const u64,
    n: u16,
    chk_out: *mut u64,
) {
    let nw = usize::from(n).div_ceil(64);
    // SAFETY: caller provides valid vector pointers.
    let (a_ref, st_ref, ln_ref, d_ref) = unsafe { (&*a, &*st, &*ln, &mut *d) };
    d_ref.all_valid = a_ref.all_valid && st_ref.all_valid && (!has_cnt || ln_ref.all_valid);
    if d_ref.all_valid {
        d_ref.valid = core::ptr::null_mut();
    }
    // SAFETY: `act` and `chk_out` cover `nw` words.
    let (act_sl, chk_sl) = unsafe { (opt_slice(act, nw), opt_slice_mut(chk_out, nw)) };
    for w in 0..nw {
        // SAFETY: vectors are valid.
        let mut vw =
            unsafe { sift_rs_vx_vword(a, w as c_int, n) & sift_rs_vx_vword(st, w as c_int, n) };
        if has_cnt {
            // SAFETY: `ln` is valid when `has_cnt`.
            vw &= unsafe { sift_rs_vx_vword(ln, w as c_int, n) };
        }
        if !d_ref.all_valid && !d_ref.valid.is_null() {
            // SAFETY: `d_ref.valid` covers `nw` words.
            unsafe { *d_ref.valid.add(w) = vw };
        }
        chk_sl[w] = act_sl[w] & vw;
    }
}
