use crate::guard::{opt_slice, opt_slice_mut, write_error};
use crate::hooks::{sift_col_nan_numeric, sift_col_w128_to_decimal};
use crate::plan::expr::strings::{self, CaseRule};
use crate::plan::expr::vector::{
    sift_rs_vx_before_fail, sift_rs_vx_cmp_str_byte, sift_rs_vx_drop_dead, sift_rs_vx_like_ascii_ic,
    sift_rs_vx_str_substr, sift_rs_vx_vword,
};
use crate::plan::pb::gsets::F_NUMERIC_SUB;
use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SCMP_EQ, SCMP_NE, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_STRVIEW};
use sift_abi::ffi::CSiftI128;
use sift_abi::{HostMemCtx, PgErrorData, SiftErrBuf, SiftStatus};
use sift_agg_vexpr::ext::words_for_rows;
use sift_col_am::vexpr_eval::cmp_op_holds;
use sift_pg_agg_abi::core_vexpr::CSiftVecOp;
use sift_pg_agg_abi::core_vexpr_kern::CVexprFail;
use sift_pg_agg_abi::f1_core_wide::SiftW128C;
use sift_pg_agg_abi::f2_agg_source_pred::CSiftLikeNeedle;
use sift_pg_agg_abi::vector::{CSiftStrView, CSiftVec, CSiftVecParts};
use sift_pg_agg_exec::shared::externs::vector as vx;
use sift_pg_base::cstr::cstr_bytes;
use sift_pg_base::pg::frame::pg_rs_call as tgv_pg_rs_call;
use sift_pg_base::pg::{
    McxtOps, McxtRef,
    borrow::{PgRef, PgRefOpt as _},
    externs, mcxt, pg_try_eb, server,
};
use sift_pg_core::shred::{SiftLikeShape, SiftLikeVerdict};
use sift_pg_sys::pg;
use sift_vec::VEC_WORDS;
const E_HOST: u8 = 10;
const ERRCODE_DATA_EXCEPTION_CAT: u32 = 130;
const ERRCODE_INVALID_REGEX: u32 = 0x201_0082;
#[repr(C)]
struct Fc2 {
    base: pg::FunctionCallInfoBaseData,
    args: [pg::NullableDatum; 2],
}
#[inline]
pub(super) fn row_try<F: FnOnce()>(
    ctx: Option<McxtRef<'_>>,
    failure: &mut *mut PgErrorData,
    err: &mut SiftErrBuf,
    f: F,
) -> SiftStatus {
    *failure = ptr::null_mut();
    unsafe {
        let st = pg_try_eb(err, || {
            let _guard = ctx.map(|c| mcxt::PgMcxtGuard::switch(c.as_ptr().cast()));
            f();
        });
        if st != SiftStatus::Ok && (err.arg0 & 0xFFF) == ERRCODE_DATA_EXCEPTION_CAT {
            if let Some(report) = err.take_report() {
                *failure = report.as_ptr();
                err.clear_header();
                return SiftStatus::Ok;
            }
        }
        st
    }
}
macro_rules! vslice {
    ($v:expr, $t:ty, $n:expr) => {{
        let p: *const $t = ($v).data_mut_ptr().cast();
        opt_slice(p, $n as usize)
    }};
    (mut $v:expr, $t:ty, $n:expr) => {{
        let p: *mut $t = ($v).data_mut_ptr().cast();
        opt_slice_mut(p, $n as usize)
    }};
}
macro_rules! with_text_datum {
    ($bytes:expr, |$d:ident| $body:expr) => {{
        let (b, mut buf) = ($bytes, [0u8; 128]);
        let ptr = if b.len() <= 126 {
            buf[0] = ((b.len() + 1) << 1 | 1) as u8;
            if !b.is_empty() {
                sift_pg_base::guard::copy_opt(b.as_ptr(), buf.as_mut_ptr().add(1), b.len());
            }
            buf.as_mut_ptr()
        } else {
            server::cstring_to_text_with_len(b.as_ptr().cast(), b.len() as c_int).cast()
        };
        let $d = ptr as usize;
        let out = $body;
        if ptr != buf.as_mut_ptr() {
            externs::pfree(ptr);
        }
        out
    }};
}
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
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            pg_try_eb(eb, || {
                out = pg::DirectFunctionCall3Coll(
                    Some(pg::numeric_in),
                    0,
                    text.as_ptr() as usize,
                    0,
                    (-1i32) as i64 as usize,
                );
            })
        });
        out
    }
}
pub extern "C" fn sift_agg_numeric_from_i128(v: CSiftI128, scale: c_int) -> usize {
    vx_ext_numeric_from_i128(v, scale)
}
pub extern "C" fn vx_ext_num_arith(
    bcx: Option<PgRef<'_, HostMemCtx>>,
    d: Option<&mut CSiftVec>,
    buf: Option<&mut [u64; VEC_WORDS]>,
    a: Option<&CSiftVec>,
    b: Option<&CSiftVec>,
    code: u32,
    chk: Option<&[u64; VEC_WORDS]>,
    n: u16,
    f: Option<&mut CVexprFail>,
) {
    let (Some(d), Some(a), Some(f)) = (d, a, f) else { return };
    let (bcx, buf) = (bcx.as_ptr(), buf.map_or(ptr::null_mut(), |b| b.as_mut_ptr()));
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let nw = words_for_rows(n);
            let mut live = [0u64; VEC_WORDS];
            let active = sift_rs_vx_before_fail(&mut live[..nw], chk.map_or(&[][..], |c| &c[..nw]), f);
            let act_s = active;
            let x = vslice!(a, usize, n);
            let y = match b {
                None => &[][..],
                Some(b) => vslice!(b, usize, n),
            };
            let out = vslice!(mut d, usize, n);
            let mut host_err: *mut sift_abi::PgErrorData;
            'outer: for (w, &mw) in act_s.iter().enumerate() {
                let mut m = mw;
                while m != 0 {
                    let row = 64 * w + m.trailing_zeros() as usize;
                    m &= m - 1;
                    f.at = row as c_int;
                    let rhs = if row < y.len() { y[row] } else { 0 };
                    host_err = ptr::null_mut();
                    let st = row_try((!bcx.is_null()).then(|| McxtRef::from_raw(bcx)), &mut host_err, eb, || {
                        out[row] = match code {
                            4 => pg::DirectFunctionCall2Coll(Some(pg::numeric_add), 0, x[row], rhs),
                            5 => pg::OidFunctionCall2Coll(F_NUMERIC_SUB as u32, 0, x[row], rhs),
                            6 => pg::DirectFunctionCall2Coll(Some(pg::numeric_mul), 0, x[row], rhs),
                            8 => pg::DirectFunctionCall1Coll(Some(pg::numeric_uminus), 0, x[row]),
                            _ => pg::DirectFunctionCall1Coll(Some(pg::numeric_abs), 0, x[row]),
                        };
                    });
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
    chk: Option<&[u64; VEC_WORDS]>,
    n: u16,
) {
    let (Some(d), Some(a)) = (d, a) else { return };
    let bcx = bcx.as_ptr();
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let nw = words_for_rows(n);
            let chk_s = chk.map_or(&[][..], |c| &c[..nw]);
            let out = vslice!(mut d, usize, n);
            let nan_s = opt_slice(a.nan_ptr(), nw);
            let (mut nan_d, mut have_nan) = (0usize, false);
            let mut text = [0u8; 64];
            let mut host_err = ptr::null_mut();
            let nu = n as usize;
            for (w, &mw) in chk_s.iter().enumerate() {
                let nb = nan_s.get(w).copied().unwrap_or(0);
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
                            let v = opt_slice(a.data_mut_ptr().cast::<i32>(), nu)[row];
                            row_try((!bcx.is_null()).then(|| McxtRef::from_raw(bcx)), &mut host_err, eb, || {
                                out[row] = pg::DirectFunctionCall1Coll(Some(pg::int4_numeric), 0, v as i64 as usize);
                            })
                        } else if from == SVEC_I64 {
                            let v = opt_slice(a.data_mut_ptr().cast::<i64>(), nu)[row];
                            row_try((!bcx.is_null()).then(|| McxtRef::from_raw(bcx)), &mut host_err, eb, || {
                                out[row] = pg::DirectFunctionCall1Coll(Some(pg::int8_numeric), 0, v as usize);
                            })
                        } else {
                            let w128 = if from == SVEC_NUM64 {
                                let v = opt_slice(a.data_mut_ptr().cast::<i64>(), nu)[row];
                                SiftW128C { lo: v as u64, hi: if v < 0 { -1 } else { 0 } }
                            } else {
                                let v = opt_slice(a.data_mut_ptr().cast::<CSiftI128>(), nu)[row];
                                SiftW128C { lo: v.lo, hi: v.hi }
                            };
                            sift_col_w128_to_decimal(w128, scale_from, text.as_mut_ptr().cast());
                            row_try((!bcx.is_null()).then(|| McxtRef::from_raw(bcx)), &mut host_err, eb, || {
                                out[row] = pg::DirectFunctionCall3Coll(
                                    Some(pg::numeric_in),
                                    0,
                                    text.as_ptr() as usize,
                                    0,
                                    (-1i32) as i64 as usize,
                                );
                            })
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
    act: Option<&[u64; VEC_WORDS]>,
    n: u16,
    true_out: Option<&mut [u64; VEC_WORDS]>,
) {
    let (Some(a), Some(b), Some(true_out)) = (a, b, true_out) else { return };
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let nw = words_for_rows(n);
            let data = |v: &CSiftVec| {
                let ptr: *const usize = v.data_mut_ptr().cast();
                opt_slice(ptr, n as usize)
            };
            let (l, r) = (data(a), data(b));
            let act_s = act.map_or(&[][..], |a| &a[..nw]);
            let out_s = &mut true_out[..nw];
            let mut host_err = ptr::null_mut();
            for w in 0..nw {
                out_s[w] = 0;
                let mut rows = act_s[w] & sift_rs_vx_vword(a, w as c_int, n) & sift_rs_vx_vword(b, w as c_int, n);
                while rows != 0 {
                    let bit = rows.trailing_zeros() as usize;
                    rows &= rows - 1;
                    let (row, mut order) = (64 * w + bit, 0);
                    let st = row_try(None, &mut host_err, eb, || {
                        order = pg::DirectFunctionCall2Coll(Some(pg::numeric_cmp), 0, l[row], r[row]) as c_int;
                    });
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
    act: Option<&[u64; VEC_WORDS]>,
    n: u16,
    true_out: Option<&mut [u64; VEC_WORDS]>,
) {
    let (Some(a), Some(true_out)) = (a, true_out) else { return };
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
            let nw = words_for_rows(n);
            let act_s = act.map_or(&[][..], |a| &a[..nw]);
            let out_s = &mut true_out[..nw];
            if byte_fast {
                use super::vector::StringOperand;
                let rhs = if bk {
                    let Some(bc) = bc else { return SiftStatus::Ok };
                    StringOperand::Constant(bc)
                } else {
                    let Some(b) = b else { return SiftStatus::Ok };
                    StringOperand::Column(b)
                };
                sift_rs_vx_cmp_str_byte(a, rhs, cmp, act_s, n, out_s);
                return SiftStatus::Ok;
            }
            let av = vslice!(a, CSiftStrView, n);
            let bv = if bk {
                &[][..]
            } else {
                let Some(b) = b else { return SiftStatus::Ok };
                vslice!(b, CSiftStrView, n)
            };
            let bcb = if bk { bc.map_or(&[][..], |v| v.as_bytes()) } else { &[] };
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
                    let st = row_try(None, &mut host_err, eb, || {
                        order = pg::varstr_cmp(
                            ab.as_ptr().cast(),
                            ab.len() as i32,
                            bb.as_ptr().cast(),
                            bb.len() as i32,
                            collid,
                        );
                    });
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
    let (mut hit, mut host_err) = (false, ptr::null_mut());
    unsafe {
        let st = row_try(Some(bcx), &mut host_err, eb, || {
            let func: pg::PGFunction = if pat.icase { Some(pg::texticlike) } else { Some(pg::textlike) };
            hit =
                with_text_datum!(sb, |t| pg::DirectFunctionCall2Coll(func, pat.collid, t, pat.pat_text as usize) != 0);
        });
        st.into_result()?;
        if let Some(host_err) = PgRef::from_raw(host_err) {
            record_data_exception(f, host_err);
            return Ok(None);
        }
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
        let av = vslice!(a, CSiftStrView, n);
        mv_s.fill(0);
        mk_s.fill(0);
        let mut re: *mut pg::pg_regex_t = ptr::null_mut();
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
                    let st = row_try(Some(bcx), &mut host_err, eb, || {
                        let (mut ws, nbytes) = ([0u32; 512], sl as usize);
                        let wb = if nbytes < 512 {
                            ws.as_mut_ptr()
                        } else {
                            server::MemoryContextAlloc(mcxt::mcxt_current(), (nbytes + 1) * size_of::<pg::pg_wchar>())
                                .cast()
                        };
                        let wl = pg::pg_mb2wchar_with_len(sb.as_ptr().cast(), wb, sl as c_int);
                        if re.is_null() {
                            re = pg::RE_compile_and_cache(pat.pat_text.cast(), pat.cflags, pat.collid);
                        }
                        let rc = pg::pg_regexec(re, wb, wl as usize, 0, ptr::null_mut(), 0, ptr::null_mut(), 0);
                        if wb != ws.as_mut_ptr() {
                            externs::pfree(wb.cast());
                        }
                        if rc != pg::REG_OKAY && rc != pg::REG_NOMATCH {
                            let (st, raise_eb) = {
                                let mut eb_msg = [0 as c_char; 100];
                                pg::pg_regerror(rc, re, eb_msg.as_mut_ptr(), eb_msg.len());
                                let msg = format!(
                                    "regular expression failed: {}",
                                    String::from_utf8_lossy(cstr_bytes(eb_msg.as_ptr()))
                                );
                                let mut raise_eb = SiftErrBuf::zero();
                                let se = sift_host::SiftError::host_sqlstate(ERRCODE_INVALID_REGEX, msg);
                                se.write_text_to_buf(&mut raise_eb);
                                (se.status(), raise_eb)
                            };
                            externs::sift_pg_raise_status(ptr::null_mut(), st, &raise_eb);
                        }
                        hit = rc == pg::REG_OKAY;
                    });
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
    regs: Option<PgRef<'_, CSiftVec>>,
    own: Option<PgRef<'_, bool>>,
    valid: Option<PgRef<'_, [u64; VEC_WORDS]>>,
    bufs: Option<PgRef<'_, u8>>,
    scratch: Option<PgRef<'_, u8>>,
    rb: usize,
    op: Option<&CSiftVecOp>,
    act: Option<&[u64; VEC_WORDS]>,
    n: u16,
    m_v: Option<&mut [u64; VEC_WORDS]>,
    m_k: Option<&mut [u64; VEC_WORDS]>,
    f: Option<&mut CVexprFail>,
) {
    let (Some(regs), Some(own), Some(valid), Some(bufs), Some(op_r), Some(f)) = (regs, own, valid, bufs, op, f) else {
        return;
    };
    let (bcx, regs, own, valid, bufs, scratch) =
        (bcx.as_ptr(), regs.as_ptr(), own.as_ptr(), valid.as_ptr(), bufs.as_ptr(), scratch.as_ptr());
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let nw = words_for_rows(n);
            let mut live = [0u64; VEC_WORDS];
            let active = sift_rs_vx_before_fail(&mut live[..nw], act.map_or(&[][..], |a| &a[..nw]), f);
            let a = *regs.add(op_r.a as usize);
            if op_r.op == VEXPR_STR_MATCH {
                return run_str_match(
                    McxtRef::from_raw(bcx),
                    &a,
                    op_r,
                    active,
                    n,
                    m_v.map_or(&mut [][..], |m| &mut m[..nw]),
                    m_k.map_or(&mut [][..], |m| &mut m[..nw]),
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
                let keys = vslice!(b, CSiftStrView, n);
                let out = vslice!(mut *d, CSiftStrView, n);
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
                        let s = row_try((!bcx.is_null()).then(|| McxtRef::from_raw(bcx)), &mut host_err, eb, || {
                            with_text_datum!(kb, |kd| {
                                let mut fl = core::mem::MaybeUninit::<pg::FmgrInfo>::zeroed();
                                server::fmgr_info(pg::F_JSONB_OBJECT_FIELD_TEXT, fl.as_mut_ptr());
                                let mut fc = Fc2 {
                                    base: pg::FunctionCallInfoBaseData {
                                        flinfo: fl.as_mut_ptr(),
                                        context: ptr::null_mut(),
                                        resultinfo: ptr::null_mut(),
                                        fncollation: 0,
                                        isnull: false,
                                        nargs: 2,
                                        args: pg::__IncompleteArrayField::new(),
                                    },
                                    args: [
                                        pg::NullableDatum { value: docs[row], isnull: false },
                                        pg::NullableDatum { value: kd, isnull: false },
                                    ],
                                };
                                let res = pg::jsonb_object_field_text((&raw mut fc).cast());
                                isnull = fc.base.isnull;
                                if !fc.base.isnull {
                                    let t = pg::pg_detoast_datum_packed(res as *mut _);
                                    res_ptr = pg::VARDATA_ANY(t.cast()).cast();
                                    res_len = pg::VARSIZE_ANY_EXHDR(t.cast()) as u32;
                                }
                            });
                        });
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
