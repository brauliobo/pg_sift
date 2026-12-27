use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_pg_agg_abi::host_rt::VexprHostOp;

use sift_abi::agg::{SCMP_EQ, SCMP_NE, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_STRVIEW};
use sift_abi::ffi::CSiftI128;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_agg_vexpr::ext::words_for_rows;
use sift_col_am::vexpr_eval::cmp_op_holds;
use sift_vec::VEC_WORDS;

use crate::guard::{opt_slice, opt_slice_mut};
use crate::hooks::sift_col_nan_numeric;
use crate::hooks::sift_col_w128_to_decimal;
use crate::hooks::{sift_like_shape_holds, sift_like_test};
use crate::hooks::{
    sift_rs_vx_ext_str_concat, sift_rs_vx_ext_str_unary, sift_rs_vx_ext_substr_masks,
};
use crate::plan::expr::vector::sift_rs_vx_before_fail;
use crate::plan::expr::vector::sift_rs_vx_cmp_str_byte;
use crate::plan::expr::vector::sift_rs_vx_drop_dead;
use crate::plan::expr::vector::sift_rs_vx_like_ascii_ic;
use crate::plan::expr::vector::sift_rs_vx_str_substr;
use crate::plan::expr::vector::sift_rs_vx_vword;
use sift_pg_agg_abi::core_vexpr::CSiftVecOp;
use sift_pg_agg_abi::core_vexpr_kern::CVexprFail;
use sift_pg_agg_abi::externs::{
    sift_row_arithmetic, sift_row_case, sift_row_int4, sift_row_int8, sift_row_json, sift_row_like,
    sift_row_numeric, sift_row_numeric_cmp, sift_row_parse, sift_row_regex, sift_row_string_cmp,
    vector_leaf,
};
use sift_pg_agg_abi::f1_core_wide::SiftW128C;
use sift_pg_agg_abi::f2_agg_source_pred::CSiftLikeNeedle;
use sift_pg_agg_abi::host_rt::CTgvIo;

use sift_pg_agg_abi::vector::{CSiftStrView, CSiftVec};
use sift_pg_base::pg::frame::pg_rs_call as tgv_pg_rs_call;
use sift_pg_core::shred::{SiftLikeNeedle, SiftLikeShape, SiftLikeVerdict};

const E_HOST: u8 = 10;

use sift_pg_agg_exec::vexpr::types::VEXPR_JSONB_TEXT;
use sift_pg_agg_exec::vexpr::types::VEXPR_STR_CONCAT;
use sift_pg_agg_exec::vexpr::types::VEXPR_STR_MATCH;
use sift_pg_agg_exec::vexpr::types::VEXPR_STR_UNARY;

use crate::plan::consts::VEXPR_FLAG_NEGATE;
use sift_pg_agg_exec::vexpr::types::VEXPR_FLAG_STRICT;

use crate::plan::consts::SIFT_LIKE_OTHER;
use sift_pg_table::col_am::preds_core::SIFT_LIKE_CONTAINS;

/// C-ABI mirror of `SiftVexprPat` (`src/agg/vexpr/ext.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVexprPat {
    pub collid: u32,
    pub cflags: c_int,
    pub is_regex: bool,
    pub icase: bool,
    pub ascii_fast: bool,
    pub c_ctype: bool,
    pub shape: u32,
    pub nd: CSiftLikeNeedle,
    pub lit: *mut u8,
    pub litlen: u32,
    pub pat_text: *mut c_void,
}

#[inline]
unsafe fn record_data_exception(f: *mut CVexprFail, host_err: *mut c_void) {
    // SAFETY: `f` is valid and `f.at < f.row` on a data exception in an active row.
    let fr = unsafe { &mut *f };
    fr.host = host_err;
    fr.row = fr.at;
    fr.kind = E_HOST;
}

/// Converts a 128-bit scaled integer to a PG `NUMERIC` `Datum` (`vx_ext_numeric_from_i128`).
pub unsafe fn vx_ext_numeric_from_i128(v: CSiftI128, scale: c_int) -> usize {
    let mut text = [0u8; 64];
    let w = SiftW128C { lo: v.lo, hi: v.hi };
    // SAFETY: `text` has capacity 64 >= `SIFT_COL_W128_TEXT`.
    unsafe { sift_col_w128_to_decimal(w, scale, text.as_mut_ptr().cast::<c_char>()) };
    let mut out = 0usize;
    // SAFETY: invokes `numeric_in` inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            sift_row_numeric(text.as_ptr().cast(), &mut out, eb)
        });
    }
    out
}

/// Direct C-ABI export of `sift_agg_numeric_from_i128` (`src/agg/vexpr.h`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_numeric_from_i128(v: CSiftI128, scale: c_int) -> usize {
    // SAFETY: delegates to `vx_ext_numeric_from_i128`.
    unsafe { vx_ext_numeric_from_i128(v, scale) }
}

/// Vectorized PG `NUMERIC` arithmetic (`vx_ext_num_arith`).
///
/// # Safety
/// All vector, bitmap, and `Fail` pointers must be valid for `n` rows.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn vx_ext_num_arith(
    bcx: *mut HostMemCtx,
    d: *mut CSiftVec,
    buf: *mut u64,
    a: *const CSiftVec,
    b: *const CSiftVec,
    code: u32,
    chk: *const u64,
    n: u16,
    f: *mut CVexprFail,
) {
    // SAFETY: executes inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let nw = words_for_rows(n);
            let mut live = [0u64; VEC_WORDS];
            let active = sift_rs_vx_before_fail(live.as_mut_ptr(), chk, f, nw as c_int);
            let act_s = opt_slice(active, nw);
            let x = opt_slice((*a).data.cast::<usize>(), n as usize);
            let y = if b.is_null() {
                &[][..]
            } else {
                opt_slice((*b).data.cast::<usize>(), n as usize)
            };
            let out = opt_slice_mut((*d).data.cast::<usize>(), n as usize);

            let mut host_err: *mut c_void;
            'outer: for (w, &mw) in act_s.iter().enumerate() {
                let mut m = mw;
                while m != 0 {
                    let row = 64 * w + m.trailing_zeros() as usize;
                    m &= m - 1;
                    (*f).at = row as c_int;
                    let rhs = if row < y.len() { y[row] } else { 0 };
                    host_err = ptr::null_mut();
                    let st = sift_row_arithmetic(
                        bcx.cast(),
                        code,
                        x[row],
                        rhs,
                        &mut out[row],
                        &mut host_err,
                        eb,
                    );

                    if st != SiftStatus::Ok {
                        return st;
                    }
                    if !host_err.is_null() {
                        record_data_exception(f, host_err);
                        break 'outer;
                    }
                }
            }
            sift_rs_vx_drop_dead(d, buf, f, n);
            SiftStatus::Ok
        });
    }
}

/// Vectorized cast to PG `NUMERIC` datum (`vx_ext_cast_to_datum`).
///
/// # Safety
/// All vector and bitmap pointers must be valid for `n` rows.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vx_ext_cast_to_datum(
    bcx: *mut HostMemCtx,
    d: *mut CSiftVec,
    a: *const CSiftVec,
    from: u32,
    scale_from: c_int,
    chk: *const u64,
    n: u16,
) {
    // SAFETY: executes inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let nw = words_for_rows(n);
            let chk_s = opt_slice(chk, nw);
            let out = opt_slice_mut((*d).data.cast::<usize>(), n as usize);
            let nan_ptr = (*a).nan;
            let mut nan_d = 0usize;
            let mut have_nan = false;
            let mut text = [0u8; 64];

            let mut host_err = ptr::null_mut();
            for (w, &mw) in chk_s.iter().enumerate() {
                let nb = if nan_ptr.is_null() {
                    0
                } else {
                    *nan_ptr.add(w)
                };
                let mut m = mw;
                while m != 0 {
                    let bit = m.trailing_zeros() as usize;
                    m &= m - 1;
                    let row = 64 * w + bit;
                    if ((nb >> bit) & 1) != 0 {
                        if !have_nan {
                            nan_d = sift_col_nan_numeric();
                            have_nan = true;
                        }
                        out[row] = nan_d;
                    } else if from == SVEC_I32 {
                        let v = *(*a).data.cast::<i32>().add(row);
                        let st = sift_row_int4(bcx.cast(), v, &mut out[row], &mut host_err, eb);

                        if st != SiftStatus::Ok {
                            return st;
                        }
                    } else if from == SVEC_I64 {
                        let v = *(*a).data.cast::<i64>().add(row);
                        let st = sift_row_int8(bcx.cast(), v, &mut out[row], &mut host_err, eb);

                        if st != SiftStatus::Ok {
                            return st;
                        }
                    } else {
                        let w128 = if from == SVEC_NUM64 {
                            let v = *(*a).data.cast::<i64>().add(row);
                            SiftW128C {
                                lo: v as u64,
                                hi: if v < 0 { -1 } else { 0 },
                            }
                        } else {
                            let v = *(*a).data.cast::<CSiftI128>().add(row);
                            SiftW128C { lo: v.lo, hi: v.hi }
                        };
                        sift_col_w128_to_decimal(w128, scale_from, text.as_mut_ptr().cast());
                        let st = sift_row_parse(
                            bcx.cast(),
                            text.as_ptr().cast(),
                            &mut out[row],
                            &mut host_err,
                            eb,
                        );

                        if st != SiftStatus::Ok {
                            return st;
                        }
                    }
                }
            }
            SiftStatus::Ok
        });
    }
}

/// Vectorized PG `NUMERIC` comparison (`vx_ext_cmp_numeric`).
///
/// # Safety
/// All vector and bitmap pointers must be valid for `n` rows.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vx_ext_cmp_numeric(
    a: *const CSiftVec,
    b: *const CSiftVec,
    cmp: u32,
    act: *const u64,
    n: u16,
    true_out: *mut u64,
) {
    // SAFETY: executes inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let nw = words_for_rows(n);
            let l = opt_slice((*a).data.cast::<usize>(), n as usize);
            let r = opt_slice((*b).data.cast::<usize>(), n as usize);
            let act_s = opt_slice(act, nw);
            let out_s = opt_slice_mut(true_out, nw);

            let mut host_err = ptr::null_mut();
            for w in 0..nw {
                out_s[w] = 0;
                let mut rows = act_s[w]
                    & sift_rs_vx_vword(a, w as c_int, n)
                    & sift_rs_vx_vword(b, w as c_int, n);
                while rows != 0 {
                    let bit = rows.trailing_zeros() as usize;
                    rows &= rows - 1;
                    let row = 64 * w + bit;
                    let mut order = 0;
                    let st = sift_row_numeric_cmp(l[row], r[row], &mut order, &mut host_err, eb);

                    if st != SiftStatus::Ok {
                        return st;
                    }
                    out_s[w] |= u64::from(cmp_op_holds(cmp, order)) << bit;
                }
            }
            SiftStatus::Ok
        });
    }
}

/// Vectorized string comparison with collation dispatch (`vx_ext_cmp_str`).
///
/// # Safety
/// All vector, string view, and bitmap pointers must be valid for `n` rows.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn vx_ext_cmp_str(
    a: *const CSiftVec,
    b: *const CSiftVec,
    bc: *const CSiftStrView,
    bk: bool,
    cmp: u32,
    collid: u32,
    act: *const u64,
    n: u16,
    true_out: *mut u64,
) {
    // SAFETY: executes inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let mut byte_fast = collid == 0;
            if !byte_fast {
                let mut ci = CTgvIo::default();
                ci.u[0] = u64::from(collid);
                let st = vector_leaf(VexprHostOp::CollInfo as u32, &mut ci, eb);
                if st != SiftStatus::Ok {
                    return st;
                }
                let is_c = ci.b[0];
                let det = ci.b[1];
                byte_fast = is_c || ((cmp as c_int == SCMP_EQ || cmp as c_int == SCMP_NE) && det);
            }
            if byte_fast {
                sift_rs_vx_cmp_str_byte(a, b, bc, bk, cmp, act, n, true_out);
                return SiftStatus::Ok;
            }
            let nw = words_for_rows(n);
            let av = opt_slice((*a).data.cast::<CSiftStrView>(), n as usize);
            let bv = if bk {
                &[][..]
            } else {
                opt_slice((*b).data.cast::<CSiftStrView>(), n as usize)
            };
            let bcb = if bk { (*bc).as_bytes() } else { &[] };
            let act_s = opt_slice(act, nw);
            let out_s = opt_slice_mut(true_out, nw);

            let mut host_err = ptr::null_mut();
            for w in 0..nw {
                let mut rows = act_s[w]
                    & sift_rs_vx_vword(a, w as c_int, n)
                    & if bk {
                        !0u64
                    } else {
                        sift_rs_vx_vword(b, w as c_int, n)
                    };
                let mut res = 0u64;
                while rows != 0 {
                    let bit = rows.trailing_zeros() as usize;
                    rows &= rows - 1;
                    let row = 64 * w + bit;
                    let ab = av[row].as_bytes();
                    let bb = if bk { bcb } else { bv[row].as_bytes() };
                    let mut order = 0;
                    let st = sift_row_string_cmp(
                        ab.as_ptr(),
                        ab.len() as c_int,
                        bb.as_ptr(),
                        bb.len() as c_int,
                        collid,
                        &mut order,
                        &mut host_err,
                        eb,
                    );

                    if st != SiftStatus::Ok {
                        return st;
                    }
                    res |= u64::from(cmp_op_holds(cmp, order)) << bit;
                }
                out_s[w] = res;
            }
            SiftStatus::Ok
        });
    }
}

#[repr(C)]
struct UnarySlowCtx {
    bcx: *mut HostMemCtx,
    collid: u32,
    host_err: *mut c_void,
}

unsafe extern "C" fn unary_slow_cb(
    arg: *mut c_void,
    s: *const u8,
    len: u32,
    upper: bool,
    out_ptr: *mut *const u8,
    out_len: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `arg` points to stack-live `UnarySlowCtx`.
    let u = unsafe { &mut *arg.cast::<UnarySlowCtx>() };
    unsafe {
        sift_row_case(
            u.bcx.cast(),
            s,
            len,
            u.collid,
            upper,
            out_ptr,
            out_len,
            &mut u.host_err,
            err,
        )
    }
}

#[inline]
unsafe fn ext_own_reg(
    regs: *mut CSiftVec,
    own: *mut bool,
    valid: *mut [u64; VEC_WORDS],
    bufs: *mut u8,
    rb: usize,
    reg: usize,
    n: u16,
) -> *mut CSiftVec {
    // SAFETY: `reg` is within register table bounds guaranteed by compiler.
    unsafe {
        let d = regs.add(reg);
        *d = CSiftVec {
            data: bufs.add(reg * rb).cast(),
            valid: (*valid.add(reg)).as_mut_ptr(),
            sel: ptr::null_mut(),
            len: n,
            all_valid: false,
            dense: true,
            r#type: SVEC_STRVIEW,
            scale: 0,
            dict: ptr::null(),
            nan: ptr::null(),
            typid: 0,
            typlen: 0,
            typbyval: false,
        };
        *own.add(reg) = true;
        d
    }
}

unsafe fn like_pg_fb_row(
    bcx: *mut HostMemCtx,
    pat: &CSiftVexprPat,
    sb: &[u8],
    f: *mut CVexprFail,
    eb: *mut SiftErrBuf,
) -> Result<Option<bool>, SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut hit = false;

        let mut host_err = ptr::null_mut();
        let st = sift_row_like(
            bcx.cast(),
            sb.as_ptr(),
            sb.len() as u32,
            pat.pat_text,
            pat.collid,
            pat.icase,
            &mut hit,
            &mut host_err,
            eb,
        );
        if st != SiftStatus::Ok {
            return Err(st);
        }
        if !host_err.is_null() {
            record_data_exception(f, host_err);
            return Ok(None);
        }
        Ok(Some(hit))
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn run_str_match(
    bcx: *mut HostMemCtx,
    a: &CSiftVec,
    op: &CSiftVecOp,
    act: *const u64,
    n: u16,
    m_v: *mut u64,
    m_k: *mut u64,
    f: *mut CVexprFail,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let nw = words_for_rows(n);
        let pat = &*op.imm.ext.cast::<CSiftVexprPat>();
        let neg = (op.flags & VEXPR_FLAG_NEGATE) != 0;
        let (av, act_s, mv_s, mk_s) = (
            opt_slice(a.data.cast::<CSiftStrView>(), n as usize),
            opt_slice(act, nw),
            opt_slice_mut(m_v, nw),
            opt_slice_mut(m_k, nw),
        );
        mv_s.fill(0);
        mk_s.fill(0);
        let mut re = ptr::null_mut();
        let mut host_err: *mut c_void;
        for w in 0..nw {
            let vw = sift_rs_vx_vword(a, w as c_int, n);
            mk_s[w] = vw;
            let mut rows = act_s[w] & vw;
            while rows != 0 {
                let bit = rows.trailing_zeros() as usize;
                rows &= rows - 1;
                let row = 64 * w + bit;
                (*f).at = row as c_int;
                let sb = av[row].as_bytes();
                let sl = sb.len() as u32;
                let hit = if pat.is_regex {
                    let mut hit = false;
                    host_err = ptr::null_mut();
                    let st = sift_row_regex(
                        bcx.cast(),
                        sb.as_ptr(),
                        sl,
                        pat.pat_text,
                        pat.collid,
                        pat.cflags,
                        &mut re,
                        &mut hit,
                        &mut host_err,
                        eb,
                    );

                    sift_pg_base::try_status!(st);
                    if !host_err.is_null() {
                        record_data_exception(f, host_err);
                        return SiftStatus::Ok;
                    }
                    hit
                } else if !pat.ascii_fast || pat.shape == SIFT_LIKE_OTHER {
                    match like_pg_fb_row(bcx, pat, sb, f, eb) {
                        Ok(Some(v)) => v,
                        Ok(None) => return SiftStatus::Ok,
                        Err(st) => return st,
                    }
                } else if !pat.icase {
                    let sh = match pat.shape {
                        1 => SiftLikeShape::Contains,
                        2 => SiftLikeShape::Prefix,
                        3 => SiftLikeShape::Suffix,
                        4 => SiftLikeShape::Equal,
                        _ => SiftLikeShape::Other,
                    };

                    sift_like_shape_holds(
                        sh,
                        (&raw const pat.nd).cast::<SiftLikeNeedle>(),
                        sb.as_ptr(),
                        sl,
                    )
                } else if pat.shape == SIFT_LIKE_CONTAINS {
                    let lv = sift_like_test(
                        (&raw const pat.nd).cast::<SiftLikeNeedle>(),
                        sb.as_ptr(),
                        sl,
                    );
                    if lv != SiftLikeVerdict::Maybe {
                        lv == SiftLikeVerdict::Yes
                    } else if pat.c_ctype {
                        false
                    } else {
                        match like_pg_fb_row(bcx, pat, sb, f, eb) {
                            Ok(Some(v)) => v,
                            Ok(None) => return SiftStatus::Ok,
                            Err(st) => return st,
                        }
                    }
                } else {
                    let rc = sift_rs_vx_like_ascii_ic(
                        pat.shape,
                        pat.c_ctype,
                        pat.nd.has_ik,
                        pat.nd.bytes.cast_const(),
                        pat.nd.len,
                        sb.as_ptr(),
                        sl,
                    );
                    if rc < 0 {
                        match like_pg_fb_row(bcx, pat, sb, f, eb) {
                            Ok(Some(v)) => v,
                            Ok(None) => return SiftStatus::Ok,
                            Err(st) => return st,
                        }
                    } else {
                        rc != 0
                    }
                };
                mv_s[w] |= u64::from(hit != neg) << bit;
            }
        }
        SiftStatus::Ok
    }
}

/// Vectorized extended string/JSONB/regex operation dispatcher (`vx_ext_op_run`).
///
/// # Safety
/// All register, validity, scratch, op, and `Fail` pointers must be valid for `n` rows.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn vx_ext_op_run(
    bcx: *mut HostMemCtx,
    regs: *mut CSiftVec,
    own: *mut bool,
    valid: *mut [u64; VEC_WORDS],
    bufs: *mut u8,
    scratch: *mut u8,
    rb: usize,
    op: *const CSiftVecOp,
    act: *const u64,
    n: u16,
    m_v: *mut u64,
    m_k: *mut u64,
    f: *mut CVexprFail,
) {
    // SAFETY: executes inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let nw = words_for_rows(n);
            let mut live = [0u64; VEC_WORDS];
            let active = sift_rs_vx_before_fail(live.as_mut_ptr(), act, f, nw as c_int);
            let op_r = &*op;
            let a = *regs.add(op_r.a as usize);
            let st = if op_r.op == VEXPR_STR_MATCH {
                run_str_match(bcx, &a, op_r, active, n, m_v, m_k, f, eb)
            } else if op_r.op == VEXPR_STR_CONCAT {
                let b = *regs.add(op_r.b as usize);
                let d = ext_own_reg(regs, own, valid, bufs, rb, op_r.dst as usize, n);
                sift_rs_vx_ext_str_concat(
                    bcx,
                    d,
                    &a,
                    &b,
                    (op_r.flags & VEXPR_FLAG_STRICT) != 0,
                    active,
                    n,
                    &mut (*f).at,
                );
                SiftStatus::Ok
            } else if op_r.op == VEXPR_JSONB_TEXT {
                let d = ext_own_reg(regs, own, valid, bufs, rb, op_r.dst as usize, n);
                let b = *regs.add(op_r.b as usize);
                let docs_ptr =
                    if a.data == (*d).data && size_of::<CSiftStrView>() > size_of::<usize>() {
                        ptr::copy_nonoverlapping(
                            a.data.cast::<u8>(),
                            scratch,
                            (n as usize) * size_of::<usize>(),
                        );
                        scratch.cast::<usize>().cast_const()
                    } else {
                        a.data.cast::<usize>().cast_const()
                    };
                let docs = opt_slice(docs_ptr, n as usize);
                let keys = opt_slice(b.data.cast::<CSiftStrView>(), n as usize);
                let out = opt_slice_mut((*d).data.cast::<CSiftStrView>(), n as usize);
                let act_s = opt_slice(active, nw);
                let dv = opt_slice_mut((*d).valid, nw);
                (*d).all_valid = false;
                let mut host_err: *mut c_void;
                let mut ret = SiftStatus::Ok;
                'jloop: for w in 0..nw {
                    let mut rows = act_s[w]
                        & sift_rs_vx_vword(&a, w as c_int, n)
                        & sift_rs_vx_vword(&b, w as c_int, n);
                    dv[w] = 0;
                    while rows != 0 {
                        let bit = rows.trailing_zeros() as usize;
                        rows &= rows - 1;
                        let row = 64 * w + bit;
                        (*f).at = row as c_int;
                        let kb = keys[row].as_bytes();
                        let mut res_ptr = ptr::null();
                        let mut res_len = 0;
                        let mut isnull = false;
                        host_err = ptr::null_mut();
                        let s = sift_row_json(
                            bcx.cast(),
                            docs[row],
                            kb.as_ptr(),
                            kb.len() as u32,
                            &mut res_ptr,
                            &mut res_len,
                            &mut isnull,
                            &mut host_err,
                            eb,
                        );

                        if s != SiftStatus::Ok {
                            ret = s;
                            break 'jloop;
                        }
                        if !host_err.is_null() {
                            record_data_exception(f, host_err);
                            break 'jloop;
                        }
                        if !isnull {
                            out[row] = crate::hooks::sift_vx_strview(res_ptr, res_len);
                            dv[w] |= 1u64 << bit;
                        }
                    }
                }
                ret
            } else {
                let d = ext_own_reg(regs, own, valid, bufs, rb, op_r.dst as usize, n);
                if op_r.op == VEXPR_STR_UNARY {
                    let mut cc = op_r.collid == 0;
                    let mut aok = cc;
                    if !cc {
                        let mut ci = CTgvIo::default();
                        ci.u[0] = u64::from(op_r.collid);
                        let s = vector_leaf(VexprHostOp::CollInfo as u32, &mut ci, eb);
                        if s != SiftStatus::Ok {
                            return s;
                        }
                        cc = ci.b[2];
                        aok = cc || ci.b[3];
                    }
                    let mut uctx = UnarySlowCtx {
                        bcx,
                        collid: op_r.collid,
                        host_err: ptr::null_mut(),
                    };
                    let s = sift_rs_vx_ext_str_unary(
                        bcx,
                        d,
                        &a,
                        op_r.aux != 0,
                        cc,
                        aok,
                        active,
                        n,
                        &mut (*f).at,
                        (&raw mut uctx).cast(),
                        unary_slow_cb,
                        eb,
                    );
                    if s == SiftStatus::Ok && !uctx.host_err.is_null() {
                        record_data_exception(f, uctx.host_err);
                    }
                    s
                } else {
                    let st_v = *regs.add(op_r.b as usize);
                    let ln_v = if op_r.aux != 0 {
                        *regs.add(op_r.c as usize)
                    } else {
                        st_v
                    };
                    let mut chk = [0u64; VEC_WORDS];
                    sift_rs_vx_ext_substr_masks(
                        d,
                        &a,
                        &st_v,
                        &ln_v,
                        op_r.aux != 0,
                        active,
                        n,
                        chk.as_mut_ptr(),
                    );
                    sift_rs_vx_str_substr(d, &a, &st_v, &ln_v, op_r.aux != 0, chk.as_ptr(), n, f);
                    SiftStatus::Ok
                }
            };
            if st != SiftStatus::Ok {
                return st;
            }
            if op_r.op != VEXPR_STR_MATCH {
                sift_rs_vx_drop_dead(
                    regs.add(op_r.dst as usize),
                    (*valid.add(op_r.dst as usize)).as_mut_ptr(),
                    f,
                    n,
                );
            }
            SiftStatus::Ok
        });
    }
}
