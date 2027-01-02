use crate::guard::{opt_slice, opt_slice_mut, write_error};
use crate::hooks::{sift_col_nan_numeric, sift_col_w128_to_decimal};
use crate::plan::expr::strings::{self, CaseRule};
use crate::plan::expr::vector::{
    sift_rs_vx_before_fail, sift_rs_vx_cmp_str_byte, sift_rs_vx_drop_dead, sift_rs_vx_like_ascii_ic,
    sift_rs_vx_str_substr, sift_rs_vx_vword,
};
use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::ptr::{self, NonNull};
use sift_abi::agg::{SCMP_EQ, SCMP_NE, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_STRVIEW};
use sift_abi::ffi::CSiftI128;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_agg_vexpr::ext::words_for_rows;
use sift_col_am::vexpr_eval::cmp_op_holds;
use sift_pg_agg_abi::core_vexpr::CSiftVecOp;
use sift_pg_agg_abi::core_vexpr_kern::CVexprFail;
use sift_pg_agg_abi::externs::{
    sift_row_arithmetic, sift_row_int4, sift_row_int8, sift_row_json, sift_row_like, sift_row_numeric,
    sift_row_numeric_cmp, sift_row_parse, sift_row_regex, sift_row_string_cmp,
};
use sift_pg_agg_abi::f1_core_wide::SiftW128C;
use sift_pg_agg_abi::f2_agg_source_pred::CSiftLikeNeedle;
use sift_pg_agg_abi::vector::{CSiftStrView, CSiftVec, CSiftVecParts};
use sift_pg_agg_exec::shared::externs::vector as vx;
use sift_pg_base::pg::frame::pg_rs_call as tgv_pg_rs_call;
use sift_pg_base::pg::{
    McxtOps, McxtRef,
    borrow::{PgRef, PgRefOpt as _},
};
use sift_pg_core::shred::{SiftLikeShape, SiftLikeVerdict};
use sift_vec::VEC_WORDS;
const E_HOST: u8 = 10;
use crate::plan::consts::{SIFT_LIKE_OTHER, VEXPR_FLAG_NEGATE};
use sift_pg_agg_exec::vexpr::types::{
    VEXPR_FLAG_STRICT, VEXPR_JSONB_TEXT, VEXPR_STR_CONCAT, VEXPR_STR_MATCH, VEXPR_STR_UNARY,
};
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
    pub pat_text: *mut sift_abi::handles::Varlena,
}
#[inline]
fn record_data_exception(fr: &mut CVexprFail, host_err: PgRef<'_, sift_abi::PgErrorData>) {
    fr.host = host_err.as_ptr();
    fr.row = fr.at;
    fr.kind = E_HOST;
}
pub fn vx_ext_numeric_from_i128(v: CSiftI128, scale: c_int) -> usize {
    unsafe {
        let mut text = [0u8; 64];
        let w = SiftW128C { lo: v.lo, hi: v.hi };
        sift_col_w128_to_decimal(w, scale, text.as_mut_ptr().cast::<c_char>());
        let mut out = 0usize;
        tgv_pg_rs_call(ptr::null_mut(), |eb| sift_row_numeric(text.as_ptr().cast(), &mut out, eb));
        out
    }
}
pub unsafe extern "C" fn sift_agg_numeric_from_i128(v: CSiftI128, scale: c_int) -> usize {
    vx_ext_numeric_from_i128(v, scale)
}
pub extern "C" fn vx_ext_num_arith(
    bcx: Option<PgRef<'_, HostMemCtx>>,
    d: Option<&mut CSiftVec>,
    buf: Option<NonNull<u64>>,
    a: Option<&CSiftVec>,
    b: Option<&CSiftVec>,
    code: u32,
    chk: Option<NonNull<u64>>,
    n: u16,
    f: Option<&mut CVexprFail>,
) {
    let (Some(d), Some(a), Some(f)) = (d, a, f) else { return };
    let (bcx, buf, chk) = (
        bcx.as_ptr(),
        buf.map_or(ptr::null_mut(), NonNull::as_ptr),
        chk.map_or(ptr::null(), |p| p.as_ptr().cast_const()),
    );
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let nw = words_for_rows(n);
            let mut live = [0u64; VEC_WORDS];
            let active = sift_rs_vx_before_fail(&mut live[..nw], opt_slice(chk, nw), f);
            let act_s = active;
            let x = {
                let ptr: *const usize = a.data_mut_ptr().cast();
                opt_slice(ptr, n as usize)
            };
            let y = match b {
                None => &[][..],
                Some(b) => {
                    let ptr: *const usize = b.data_mut_ptr().cast();
                    opt_slice(ptr, n as usize)
                }
            };
            let out = {
                let ptr: *mut usize = d.data_mut_ptr().cast();
                opt_slice_mut(ptr, n as usize)
            };
            let mut host_err: *mut sift_abi::PgErrorData;
            'outer: for (w, &mw) in act_s.iter().enumerate() {
                let mut m = mw;
                while m != 0 {
                    let row = 64 * w + m.trailing_zeros() as usize;
                    m &= m - 1;
                    f.at = row as c_int;
                    let rhs = if row < y.len() { y[row] } else { 0 };
                    host_err = ptr::null_mut();
                    let st = sift_row_arithmetic(bcx.cast(), code, x[row], rhs, &mut out[row], &mut host_err, eb);
                    if st != SiftStatus::Ok {
                        return st;
                    }
                    if let Some(host_err) = PgRef::from_raw(host_err) {
                        record_data_exception(f, host_err);
                        break 'outer;
                    }
                }
            }
            let output = CSiftVecParts { valid: buf, all_valid: false, ..d.parts() };
            crate::guard::result_to_status(eb, sift_rs_vx_drop_dead(d, output, f, n))
        });
    }
}
pub extern "C" fn vx_ext_cast_to_datum(
    bcx: Option<PgRef<'_, HostMemCtx>>,
    d: Option<&mut CSiftVec>,
    a: Option<&CSiftVec>,
    from: u32,
    scale_from: c_int,
    chk: Option<NonNull<u64>>,
    n: u16,
) {
    let (Some(d), Some(a)) = (d, a) else { return };
    let (bcx, chk) = (bcx.as_ptr(), chk.map_or(ptr::null(), |p| p.as_ptr().cast_const()));
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let nw = words_for_rows(n);
            let chk_s = opt_slice(chk, nw);
            let out = {
                let ptr: *mut usize = d.data_mut_ptr().cast();
                opt_slice_mut(ptr, n as usize)
            };
            let nan_ptr = a.nan_ptr();
            let (mut nan_d, mut have_nan) = (0usize, false);
            let mut text = [0u8; 64];
            let mut host_err = ptr::null_mut();
            for (w, &mw) in chk_s.iter().enumerate() {
                let nb = if nan_ptr.is_null() { 0 } else { *nan_ptr.add(w) };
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
                    } else {
                        let st = if from == SVEC_I32 {
                            let v = a.data_mut_ptr().cast::<i32>().add(row).read_unaligned();
                            sift_row_int4(bcx.cast(), v, &mut out[row], &mut host_err, eb)
                        } else if from == SVEC_I64 {
                            let v = a.data_mut_ptr().cast::<i64>().add(row).read_unaligned();
                            sift_row_int8(bcx.cast(), v, &mut out[row], &mut host_err, eb)
                        } else {
                            let w128 = if from == SVEC_NUM64 {
                                let v = a.data_mut_ptr().cast::<i64>().add(row).read_unaligned();
                                SiftW128C { lo: v as u64, hi: if v < 0 { -1 } else { 0 } }
                            } else {
                                let v = a.data_mut_ptr().cast::<CSiftI128>().add(row).read_unaligned();
                                SiftW128C { lo: v.lo, hi: v.hi }
                            };
                            sift_col_w128_to_decimal(w128, scale_from, text.as_mut_ptr().cast());
                            sift_row_parse(bcx.cast(), text.as_ptr().cast(), &mut out[row], &mut host_err, eb)
                        };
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
pub extern "C" fn vx_ext_cmp_numeric(
    a: Option<&CSiftVec>,
    b: Option<&CSiftVec>,
    cmp: u32,
    act: Option<NonNull<u64>>,
    n: u16,
    true_out: Option<NonNull<u64>>,
) {
    let (Some(a), Some(b)) = (a, b) else { return };
    let (act, true_out) =
        (act.map_or(ptr::null(), |p| p.as_ptr().cast_const()), true_out.map_or(ptr::null_mut(), NonNull::as_ptr));
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let nw = words_for_rows(n);
            let data = |v: &CSiftVec| {
                let ptr: *const usize = v.data_mut_ptr().cast();
                opt_slice(ptr, n as usize)
            };
            let (l, r) = (data(a), data(b));
            let act_s = opt_slice(act, nw);
            let out_s = opt_slice_mut(true_out, nw);
            let mut host_err = ptr::null_mut();
            for w in 0..nw {
                out_s[w] = 0;
                let mut rows = act_s[w] & sift_rs_vx_vword(a, w as c_int, n) & sift_rs_vx_vword(b, w as c_int, n);
                while rows != 0 {
                    let bit = rows.trailing_zeros() as usize;
                    rows &= rows - 1;
                    let (row, mut order) = (64 * w + bit, 0);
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
pub extern "C" fn vx_ext_cmp_str(
    a: Option<&CSiftVec>,
    b: Option<&CSiftVec>,
    bc: Option<&CSiftStrView>,
    bk: bool,
    cmp: u32,
    collid: u32,
    act: Option<NonNull<u64>>,
    n: u16,
    true_out: Option<NonNull<u64>>,
) {
    let Some(a) = a else { return };
    let (act, true_out) =
        (act.map_or(ptr::null(), |p| p.as_ptr().cast_const()), true_out.map_or(ptr::null_mut(), NonNull::as_ptr));
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let mut byte_fast = collid == 0;
            if !byte_fast {
                let mut collation_binary: bool = Default::default();
                let mut collation_deterministic: bool = Default::default();
                let mut collation_ctype: bool = Default::default();
                let mut collation_ascii: bool = Default::default();
                let st = vx::sift_vx_collation(
                    u64::from(collid),
                    &raw mut collation_binary,
                    &raw mut collation_deterministic,
                    &raw mut collation_ctype,
                    &raw mut collation_ascii,
                    eb,
                );
                if st != SiftStatus::Ok {
                    return st;
                }
                let is_c = collation_binary;
                let det = collation_deterministic;
                byte_fast = is_c || ((cmp as c_int == SCMP_EQ || cmp as c_int == SCMP_NE) && det);
            }
            if byte_fast {
                use super::vector::StringOperand;
                let rhs = if bk {
                    let Some(bc) = bc else { return SiftStatus::Ok };
                    StringOperand::Constant(bc)
                } else {
                    let Some(b) = b else { return SiftStatus::Ok };
                    StringOperand::Column(b)
                };
                let nw = words_for_rows(n);
                sift_rs_vx_cmp_str_byte(a, rhs, cmp, opt_slice(act, nw), n, opt_slice_mut(true_out, nw));
                return SiftStatus::Ok;
            }
            let nw = words_for_rows(n);
            let av = {
                let ptr: *const CSiftStrView = a.data_mut_ptr().cast();
                opt_slice(ptr, n as usize)
            };
            let bv = if bk {
                &[][..]
            } else {
                let Some(b) = b else { return SiftStatus::Ok };
                let ptr: *const CSiftStrView = b.data_mut_ptr().cast();
                opt_slice(ptr, n as usize)
            };
            let bcb = if bk { bc.map_or(&[][..], |v| v.as_bytes()) } else { &[] };
            let act_s = opt_slice(act, nw);
            let out_s = opt_slice_mut(true_out, nw);
            let mut host_err = ptr::null_mut();
            for w in 0..nw {
                let mut rows = act_s[w]
                    & sift_rs_vx_vword(a, w as c_int, n)
                    & if bk { !0u64 } else { b.map_or(0, |b| sift_rs_vx_vword(b, w as c_int, n)) };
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
                        ab.len() as i32,
                        bb.as_ptr(),
                        bb.len() as i32,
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
fn like_pg_fb_row(
    bcx: McxtRef<'_>,
    pat: &CSiftVexprPat,
    sb: &[u8],
    f: &mut CVexprFail,
    eb: &mut SiftErrBuf,
) -> Result<Option<bool>, SiftStatus> {
    let mut hit = false;
    let mut host_err = ptr::null_mut();
    let st = unsafe {
        sift_row_like(
            bcx.as_ptr().cast(),
            sb.as_ptr(),
            sb.len() as u32,
            pat.pat_text,
            pat.collid,
            pat.icase,
            &mut hit,
            &mut host_err,
            eb,
        )
    };
    st.into_result()?;
    if let Some(host_err) = unsafe { PgRef::from_raw(host_err) } {
        record_data_exception(f, host_err);
        return Ok(None);
    }
    Ok(Some(hit))
}
fn run_str_match(
    bcx: McxtRef<'_>,
    a: &CSiftVec,
    op: &CSiftVecOp,
    act_s: &[u64],
    n: u16,
    mv_s: &mut [u64],
    mk_s: &mut [u64],
    f: &mut CVexprFail,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let nw = words_for_rows(n);
        let pat = &*op.imm.ext.cast::<CSiftVexprPat>();
        let needle = pat.nd.view();
        let neg = (op.flags & VEXPR_FLAG_NEGATE) != 0;
        let av = {
            let ptr: *const CSiftStrView = a.data_mut_ptr().cast();
            opt_slice(ptr, n as usize)
        };
        mv_s.fill(0);
        mk_s.fill(0);
        let mut re = ptr::null_mut();
        let mut host_err: *mut sift_abi::PgErrorData;
        for w in 0..nw {
            let vw = { sift_rs_vx_vword(a, w as c_int, n) };
            mk_s[w] = vw;
            let mut rows = act_s[w] & vw;
            while rows != 0 {
                let bit = rows.trailing_zeros() as usize;
                rows &= rows - 1;
                let row = 64 * w + bit;
                {
                    f.at = row as c_int
                };
                let sb = av[row].as_bytes();
                let sl = sb.len() as u32;
                let hit = if pat.is_regex {
                    let mut hit = false;
                    host_err = ptr::null_mut();
                    let st = {
                        sift_row_regex(
                            bcx.as_ptr().cast(),
                            sb.as_ptr(),
                            sl,
                            pat.pat_text,
                            pat.collid,
                            pat.cflags,
                            &mut re,
                            &mut hit,
                            &mut host_err,
                            eb,
                        )
                    };
                    if st != SiftStatus::Ok {
                        return st;
                    }
                    if let Some(host_err) = PgRef::from_raw(host_err) {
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
                    needle.shape_holds(sh, sb)
                } else if pat.shape == SIFT_LIKE_CONTAINS {
                    let lv = needle.test(sb);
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
                    let rc = sift_rs_vx_like_ascii_ic(pat.shape, pat.c_ctype, pat.nd.has_ik, needle.as_bytes(), sb);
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
pub extern "C" fn vx_ext_op_run(
    bcx: Option<PgRef<'_, HostMemCtx>>,
    regs: Option<NonNull<CSiftVec>>,
    own: Option<NonNull<bool>>,
    valid: Option<NonNull<[u64; VEC_WORDS]>>,
    bufs: Option<NonNull<u8>>,
    scratch: Option<NonNull<u8>>,
    rb: usize,
    op: Option<&CSiftVecOp>,
    act: Option<NonNull<u64>>,
    n: u16,
    m_v: Option<NonNull<u64>>,
    m_k: Option<NonNull<u64>>,
    f: Option<&mut CVexprFail>,
) {
    let (Some(regs), Some(own), Some(valid), Some(bufs), Some(op_r), Some(f)) = (regs, own, valid, bufs, op, f) else {
        return;
    };
    let (bcx, regs, own, valid, bufs, scratch, act, m_v, m_k) = (
        bcx.as_ptr(),
        regs.as_ptr(),
        own.as_ptr(),
        valid.as_ptr(),
        bufs.as_ptr(),
        scratch.map_or(ptr::null_mut(), NonNull::as_ptr),
        act.map_or(ptr::null(), |p| p.as_ptr().cast_const()),
        m_v.map_or(ptr::null_mut(), NonNull::as_ptr),
        m_k.map_or(ptr::null_mut(), NonNull::as_ptr),
    );
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let nw = words_for_rows(n);
            let mut live = [0u64; VEC_WORDS];
            let active = sift_rs_vx_before_fail(&mut live[..nw], opt_slice(act, nw), f);
            let a = *regs.add(op_r.a as usize);
            if op_r.op == VEXPR_STR_MATCH {
                return run_str_match(
                    McxtRef::from_raw(bcx),
                    &a,
                    op_r,
                    active,
                    n,
                    opt_slice_mut(m_v, nw),
                    opt_slice_mut(m_k, nw),
                    f,
                    eb,
                );
            }
            let rhs = (op_r.op == VEXPR_STR_CONCAT).then(|| *regs.add(op_r.b as usize));
            let dst = op_r.dst as usize;
            let d = regs.add(dst);
            let bitmap = (*valid.add(dst)).as_mut_ptr();
            *d = match CSiftVec::from_parts(CSiftVecParts {
                data: bufs.add(dst * rb),
                valid: bitmap,
                len: n,
                dense: true,
                r#type: SVEC_STRVIEW,
                ..CSiftVecParts::default()
            }) {
                Ok(v) => v,
                Err(e) => return write_error(eb, &e),
            };
            *own.add(dst) = true;
            let st = if let Some(b) = rhs {
                let strict = (op_r.flags & VEXPR_FLAG_STRICT) != 0;
                let rows = active;
                match strings::concat(McxtRef::from_raw(bcx), &mut *d, [&a, &b], strict, rows, n, &mut f.at) {
                    Ok(()) => SiftStatus::Ok,
                    Err(e) => write_error(eb, &e),
                }
            } else if op_r.op == VEXPR_JSONB_TEXT {
                let b = *regs.add(op_r.b as usize);
                let docs_ptr =
                    if a.data_mut_ptr() == (*d).data_mut_ptr() && size_of::<CSiftStrView>() > size_of::<usize>() {
                        sift_pg_base::guard::copy_opt(
                            a.data_mut_ptr().cast::<u8>(),
                            scratch,
                            (n as usize) * size_of::<usize>(),
                        );
                        scratch.cast::<usize>().cast_const()
                    } else {
                        a.data_mut_ptr().cast::<usize>().cast_const()
                    };
                let docs = opt_slice(docs_ptr, n as usize);
                let keys = {
                    let ptr: *const CSiftStrView = b.data_mut_ptr().cast();
                    opt_slice(ptr, n as usize)
                };
                let out = {
                    let ptr: *mut CSiftStrView = (*d).data_mut_ptr().cast();
                    opt_slice_mut(ptr, n as usize)
                };
                let act_s = active;
                let dv = opt_slice_mut((*d).valid_mut_ptr(), nw);
                (*d).all_valid = false;
                let mut host_err: *mut sift_abi::PgErrorData;
                let mut ret = SiftStatus::Ok;
                'jloop: for w in 0..nw {
                    let mut rows = act_s[w] & sift_rs_vx_vword(&a, w as c_int, n) & sift_rs_vx_vword(&b, w as c_int, n);
                    dv[w] = 0;
                    while rows != 0 {
                        let bit = rows.trailing_zeros() as usize;
                        rows &= rows - 1;
                        let row = 64 * w + bit;
                        f.at = row as c_int;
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
                        if let Some(host_err) = PgRef::from_raw(host_err) {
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
                if op_r.op == VEXPR_STR_UNARY {
                    let mut cc = op_r.collid == 0;
                    let mut aok = cc;
                    if !cc {
                        let mut collation_binary: bool = Default::default();
                        let mut collation_deterministic: bool = Default::default();
                        let mut collation_ctype: bool = Default::default();
                        let mut collation_ascii: bool = Default::default();
                        let s = vx::sift_vx_collation(
                            u64::from(op_r.collid),
                            &raw mut collation_binary,
                            &raw mut collation_deterministic,
                            &raw mut collation_ctype,
                            &raw mut collation_ascii,
                            eb,
                        );
                        if s != SiftStatus::Ok {
                            return s;
                        }
                        cc = collation_ctype;
                        aok = cc || collation_ascii;
                    }
                    let rule = CaseRule { upper: op_r.aux != 0, collation: op_r.collid, c_ctype: cc, ascii: aok };
                    let rows = active;
                    match strings::fold_case(McxtRef::from_raw(bcx), &mut *d, &a, rule, rows, n, &mut f.at) {
                        Ok(raised) => {
                            if let Some(raised) = raised {
                                record_data_exception(f, raised);
                            }
                            SiftStatus::Ok
                        }
                        Err(e) => write_error(eb, &e),
                    }
                } else {
                    let st_v = *regs.add(op_r.b as usize);
                    let ln_v = if op_r.aux != 0 { *regs.add(op_r.c as usize) } else { st_v };
                    let count = (op_r.aux != 0).then_some(&ln_v);
                    let all = [&a, &st_v, count.unwrap_or(&a)];
                    let mut chk = strings::copy_valid(&mut *d, &all, n);
                    chk.iter_mut().zip(active).for_each(|(c, m)| *c &= m);
                    sift_rs_vx_str_substr(&mut *d, &a, &st_v, &ln_v, op_r.aux != 0, &chk[..nw], n, f);
                    SiftStatus::Ok
                }
            };
            if st != SiftStatus::Ok {
                return st;
            }
            let output = CSiftVecParts { valid: bitmap, all_valid: false, ..(*d).parts() };
            crate::guard::result_to_status(eb, sift_rs_vx_drop_dead(&mut *d, output, f, n))
        });
    }
}
