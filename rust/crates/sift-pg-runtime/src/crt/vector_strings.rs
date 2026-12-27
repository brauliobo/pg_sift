//! Thin C-ABI FFI shim for `src/agg/vexpr/ext_pg.c`, backed by `#![forbid(unsafe_code)]`
//! `sift_col_am::vexpr_ext_ops`.

use core::ffi::{c_int, c_void};
use sift_pg_base::host_result;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_col_am::vexpr_eval::fold_ascii_case;
use sift_col_am::vexpr_eval::has_high_byte;

use crate::c::sift_host_alloc;
use crate::guard::{opt_slice, opt_slice_mut};
use sift_pg_agg_exec::{CSiftStrView, CSiftVec};
use sift_pg_agg_plan::plan::expr::vector::sift_rs_vx_concat_valid;
use sift_pg_agg_plan::plan::expr::vector::sift_rs_vx_vword;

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
        u: sift_pg_agg_exec::CSiftStrViewTail { tail },
    }
}

#[inline]
fn strview_bytes(sv: &CSiftStrView) -> &[u8] {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let len = sv.len as usize;
        if len <= 12 {
            core::slice::from_raw_parts(sv.prefix.as_ptr(), len)
        } else {
            let p = u64::from_ne_bytes(sv.u.tail) as usize as *const u8;
            core::slice::from_raw_parts(p, len)
        }
    }
}

/// Executes `VEXPR_STR_CONCAT` over `a`, `b` into `d` (allocating >12-byte results in `bcx`).
///
/// # Safety
/// All vector and bitmap pointers must be valid for `n` rows; `bcx` valid for `sift_host_alloc`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_vx_ext_str_concat(
    bcx: *mut HostMemCtx,
    d: *mut CSiftVec,
    a: *const CSiftVec,
    b: *const CSiftVec,
    strict: bool,
    act: *const u64,
    n: u16,
    fail_at: *mut c_int,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        sift_rs_vx_concat_valid(d, a, b, strict, n);
        let nw = usize::from(n).div_ceil(64);
        let (act_sl, av, bv, out) = (
            opt_slice(act, nw),
            opt_slice((*a).data.cast::<CSiftStrView>(), usize::from(n)),
            opt_slice((*b).data.cast::<CSiftStrView>(), usize::from(n)),
            opt_slice_mut((*d).data.cast::<CSiftStrView>(), usize::from(n)),
        );
        for (w, &aw) in act_sl.iter().enumerate() {
            let va = sift_rs_vx_vword(a, w as c_int, n);
            let vb = sift_rs_vx_vword(b, w as c_int, n);
            let mut rows = if strict { aw & va & vb } else { aw };
            while rows != 0 {
                let bit = rows.trailing_zeros();
                rows &= rows - 1;
                let row = (w * 64) + bit as usize;
                if let Some(fp) = fail_at.as_mut() {
                    *fp = row as c_int;
                }
                let ha = strict || ((va >> bit) & 1) != 0;
                let hb = strict || ((vb >> bit) & 1) != 0;
                let as_sl = if ha { strview_bytes(&av[row]) } else { &[] };
                let bs_sl = if hb { strview_bytes(&bv[row]) } else { &[] };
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
                    let dst = sift_host_alloc(bcx, core::ptr::null_mut(), tot, 1, false, &mut eb)
                        .cast::<u8>();
                    if !dst.is_null() {
                        let dsl = core::slice::from_raw_parts_mut(dst, tot);
                        dsl[..as_sl.len()].copy_from_slice(as_sl);
                        dsl[as_sl.len()..tot].copy_from_slice(bs_sl);
                        out[row] = make_strview(dsl, dst);
                    }
                }
            }
        }
    }
}

/// Executes `VEXPR_STR_UNARY` (`lower`/`upper`) ASCII fast path in Rust, delegating non-ASCII rows
/// to a `SIFT_HOST_TRY`-guarded callback `slow_cb`.
///
/// # Safety
/// All vector and bitmap pointers must be valid for `n` rows; `slow_cb` must not unwind via `siglongjmp`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_vx_ext_str_unary(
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            let nw = usize::from(n).div_ceil(64);
            let (a_ref, d_ref) = (&*a, &mut *d);
            d_ref.all_valid = a_ref.all_valid;
            if a_ref.all_valid {
                d_ref.valid = core::ptr::null_mut();
            }
            let (act_sl, av, out) = (
                opt_slice(act, nw),
                opt_slice(a_ref.data.cast::<CSiftStrView>(), usize::from(n)),
                opt_slice_mut(d_ref.data.cast::<CSiftStrView>(), usize::from(n)),
            );
            let mut chk = [0u64; 32];
            for w in 0..nw {
                let vw = sift_rs_vx_vword(a, w as c_int, n);
                if !a_ref.all_valid && !d_ref.valid.is_null() {
                    *d_ref.valid.add(w) = vw;
                }
                chk[w] = act_sl[w] & vw;
            }
            for (w, &cw) in chk.iter().enumerate().take(nw) {
                let mut m = cw;
                while m != 0 {
                    let bit = m.trailing_zeros();
                    m &= m - 1;
                    let row = (w * 64) + bit as usize;
                    if let Some(fp) = fail_at.as_mut() {
                        *fp = row as c_int;
                    }
                    let s = strview_bytes(&av[row]);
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
                            let dst =
                                sift_host_alloc(bcx, core::ptr::null_mut(), len, 1, false, &mut eb)
                                    .cast::<u8>();
                            if !dst.is_null() {
                                let dsl = core::slice::from_raw_parts_mut(dst, len);
                                fold_ascii_case(s, dsl, upper);
                                out[row] = make_strview(dsl, dst);
                            }
                        }
                    } else {
                        let mut ptr = core::ptr::null();
                        let mut out_len = 0u32;

                        host_result!(slow_cb(
                            slow_ctx,
                            s.as_ptr(),
                            len as u32,
                            upper,
                            &mut ptr,
                            &mut out_len
                        ))?;
                        if ptr.is_null() {
                            return Ok(());
                        }
                        let res = opt_slice(ptr, out_len as usize);
                        out[row] = make_strview(res, ptr);
                    }
                }
            }
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}

/// Computes `d->valid` and `chk` mask for `VEXPR_STR_SUBSTR`.
///
/// # Safety
/// All vector and bitmap pointers must cover `n` rows.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_vx_ext_substr_masks(
    d: *mut CSiftVec,
    a: *const CSiftVec,
    st: *const CSiftVec,
    ln: *const CSiftVec,
    has_cnt: bool,
    act: *const u64,
    n: u16,
    chk_out: *mut u64,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let nw = usize::from(n).div_ceil(64);
        let (a_ref, st_ref, ln_ref, d_ref) = (&*a, &*st, &*ln, &mut *d);
        d_ref.all_valid = a_ref.all_valid && st_ref.all_valid && (!has_cnt || ln_ref.all_valid);
        if d_ref.all_valid {
            d_ref.valid = core::ptr::null_mut();
        }
        let (act_sl, chk_sl) = (opt_slice(act, nw), opt_slice_mut(chk_out, nw));
        for w in 0..nw {
            let mut vw = sift_rs_vx_vword(a, w as c_int, n) & sift_rs_vx_vword(st, w as c_int, n);
            if has_cnt {
                vw &= sift_rs_vx_vword(ln, w as c_int, n);
            }
            if !d_ref.all_valid && !d_ref.valid.is_null() {
                *d_ref.valid.add(w) = vw;
            }
            chk_sl[w] = act_sl[w] & vw;
        }
    }
}
