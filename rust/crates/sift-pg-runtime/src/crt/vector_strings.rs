use crate::c::sift_host_alloc;
use crate::guard::{opt_slice, opt_slice_mut};
use core::ffi::{c_int, c_void};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_col_am::vexpr_eval::{fold_ascii_case, has_high_byte};
use sift_pg_agg_exec::common::make_strview;
use sift_pg_agg_exec::{CSiftStrView, CSiftVec};
use sift_pg_agg_plan::plan::expr::vector::{sift_rs_vx_concat_valid, sift_rs_vx_vword};
use sift_pg_base::host_result;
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
    unsafe {
        let (a, b, d) = (&*a, &*b, &mut *d);
        sift_rs_vx_concat_valid(d, a, b, strict, n);
        let nw = usize::from(n).div_ceil(64);
        let (act_sl, av, bv, out) = (
            opt_slice(act, nw),
            opt_slice(a.data.cast::<CSiftStrView>(), usize::from(n)),
            opt_slice(b.data.cast::<CSiftStrView>(), usize::from(n)),
            opt_slice_mut(d.data.cast::<CSiftStrView>(), usize::from(n)),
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
                let as_sl = if ha { av[row].as_bytes() } else { &[] };
                let bs_sl = if hb { bv[row].as_bytes() } else { &[] };
                let tot = as_sl.len() + bs_sl.len();
                if tot == 0 {
                    out[row] = CSiftStrView::empty();
                } else if bs_sl.is_empty() {
                    out[row] = av[row];
                } else if as_sl.is_empty() {
                    out[row] = bv[row];
                } else if tot <= 12 {
                    let mut ib = [0u8; 12];
                    ib[..as_sl.len()].copy_from_slice(as_sl);
                    ib[as_sl.len()..tot].copy_from_slice(bs_sl);
                    out[row] = make_strview(&ib[..tot]);
                } else {
                    let mut eb = SiftErrBuf::default();
                    let dst = sift_host_alloc(bcx, core::ptr::null_mut(), tot, 1, false, &mut eb)
                        .cast::<u8>();
                    if !dst.is_null() {
                        let dsl = core::slice::from_raw_parts_mut(dst, tot);
                        dsl[..as_sl.len()].copy_from_slice(as_sl);
                        dsl[as_sl.len()..tot].copy_from_slice(bs_sl);
                        out[row] = make_strview(dsl);
                    }
                }
            }
        }
    }
}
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
                let vw = sift_rs_vx_vword(a_ref, w as c_int, n);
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
                    let s = av[row].as_bytes();
                    let len = s.len();
                    if len == 0 {
                        out[row] = CSiftStrView::empty();
                    } else if ascii_ok && (c_ctype || !has_high_byte(s)) {
                        if len <= 12 {
                            let mut ib = [0u8; 12];
                            fold_ascii_case(s, &mut ib[..len], upper);
                            out[row] = make_strview(&ib[..len]);
                        } else {
                            let mut eb = SiftErrBuf::default();
                            let dst =
                                sift_host_alloc(bcx, core::ptr::null_mut(), len, 1, false, &mut eb)
                                    .cast::<u8>();
                            if !dst.is_null() {
                                let dsl = core::slice::from_raw_parts_mut(dst, len);
                                fold_ascii_case(s, dsl, upper);
                                out[row] = make_strview(dsl);
                            }
                        }
                    } else {
                        let (mut ptr, mut out_len) = (core::ptr::null(), 0u32);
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
                        out[row] = make_strview(res);
                    }
                }
            }
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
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
    unsafe {
        let nw = usize::from(n).div_ceil(64);
        let (a_ref, st_ref, d_ref) = (&*a, &*st, &mut *d);
        let count = has_cnt.then(|| &*ln);
        d_ref.all_valid = a_ref.all_valid && st_ref.all_valid && count.is_none_or(|v| v.all_valid);
        if d_ref.all_valid {
            d_ref.valid = core::ptr::null_mut();
        }
        let (act_sl, chk_sl) = (opt_slice(act, nw), opt_slice_mut(chk_out, nw));
        for w in 0..nw {
            let mut vw =
                sift_rs_vx_vword(a_ref, w as c_int, n) & sift_rs_vx_vword(st_ref, w as c_int, n);
            if let Some(ln) = count {
                vw &= sift_rs_vx_vword(ln, w as c_int, n);
            }
            if !d_ref.all_valid && !d_ref.valid.is_null() {
                *d_ref.valid.add(w) = vw;
            }
            chk_sl[w] = act_sl[w] & vw;
        }
    }
}
