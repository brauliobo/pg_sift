//! Rust-backed SQL test harnesses for `sift._test_vexpr*` (`#[cfg(feature = "testing")]`).

use core::ffi::c_void;
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::SiftErrBuf;
use sift_abi::agg::{
    SCMP_EQ, SCMP_GE, SCMP_GT, SCMP_LE, SCMP_LT, SCMP_NE, SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_BOOL,
    SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_NUM128,
};
use sift_abi::pg::{DATEOID, INT4OID, INT8OID, TIMESTAMPOID};

use crate::abi::vec::CSiftI128;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::vexpr::compile::sift_vexpr_compile;
use crate::vexpr::eval::{CSiftVexprIn, CSiftVexprMaskIn, CSiftVexprOut};
use crate::vexpr::types::{CSiftVexprNode, CSiftVexprProg, SIFT_VEXPR_MAX_ARGS};

use crate::test::pg::SiftTestPgArgs;
use crate::test::pg::TestResult;
use crate::test::pg::fc_arg;
use crate::test::pg::fc_string;
use crate::test::pg::init_srf;
use crate::test::pg::pg_datum_fmt;
use crate::test::pg::pg_jsonb_exists;
use crate::test::pg::pg_numeric_is_nan;
use crate::test::pg::pg_op;
use crate::test::pg::pg_palloc_aligned;
use crate::test::pg::pg_raise;
use crate::test::pg::pg_read_jsonb_arr;
use crate::test::pg::pg_read_numeric_arr;
use crate::test::pg::read_bool_arr;
use crate::test::pg::read_f64_arr;
use crate::test::pg::read_i32_arr;
use crate::test::pg::read_i64_arr;
use crate::test::pg::read_raw_arr;
use crate::test::pg::srf_put;
use crate::test::pg::str_to_text_datum;
use crate::test::win::fmt_scaled_i128;

const ERRCODE_SYNTAX_ERROR: i32 = 0x0100_0212;
use crate::consts::{
    SVX_ABS, SVX_ADD, SVX_AND, SVX_BOOL_CONST, SVX_CASE, SVX_CAST, SVX_CMP, SVX_COALESCE, SVX_COL,
    SVX_CONST, SVX_DATE_TRUNC, SVX_DIV, SVX_EXTRACT, SVX_IS_NOT_NULL, SVX_IS_NULL, SVX_MASK_IN,
    SVX_MOD, SVX_MUL, SVX_NEG, SVX_NOT, SVX_NULL, SVX_OR, SVX_SUB,
};
use sift_pg_base::abi::consts::ERRCODE_FEATURE_NOT_SUPPORTED;
use sift_pg_base::abi::consts::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};

// ---- 2. Vexpr prefix-expression parser & runner ----

struct VxParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    pool: Vec<Box<CSiftVexprNode>>,
    zone: *mut c_void,
}

impl<'a> VxParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b' ' | b'\n' | b'\t') {
            self.pos += 1;
        }
    }

    fn alloc(
        &mut self,
        kind: u32,
        ty: u32,
        err: *mut SiftErrBuf,
    ) -> TestResult<*mut CSiftVexprNode> {
        if self.pool.len() >= 160 {
            return Err(pg_raise(
                ERRCODE_SYNTAX_ERROR,
                "the program is too long",
                err,
            ));
        }
        // SAFETY: zeroed `CSiftVexprNode` is valid.
        let mut node: Box<CSiftVexprNode> =
            Box::new(unsafe { MaybeUninit::zeroed().assume_init() });
        node.kind = kind;
        node.r#type = ty;
        let ptr: *mut CSiftVexprNode = &mut *node;
        self.pool.push(node);
        Ok(ptr)
    }

    fn read_word(&mut self) -> String {
        self.skip_ws();
        let start = self.pos;
        while self.pos < self.bytes.len()
            && self.bytes[self.pos] != b' '
            && self.bytes[self.pos] != b')'
        {
            self.pos += 1;
        }
        String::from_utf8_lossy(&self.bytes[start..self.pos]).into_owned()
    }

    fn parse_expr(&mut self, err: *mut SiftErrBuf) -> TestResult<*mut CSiftVexprNode> {
        self.skip_ws();
        if self.pos < self.bytes.len() && self.bytes[self.pos] == b'(' {
            self.pos += 1;
            self.parse_list(err)
        } else {
            let atom = self.read_word();
            self.parse_atom(&atom, err)
        }
    }

    fn alloc_col(
        &mut self,
        ty: u32,
        aux: i32,
        scale: i16,
        prec: u8,
        err: *mut SiftErrBuf,
    ) -> TestResult<*mut CSiftVexprNode> {
        let n = self.alloc(SVX_COL, ty, err)?;
        // SAFETY: `n` was just allocated.
        unsafe {
            (*n).aux = aux;
            (*n).scale = scale;
            (*n).prec = prec;
        }
        Ok(n)
    }

    fn parse_atom(&mut self, a: &str, err: *mut SiftErrBuf) -> TestResult<*mut CSiftVexprNode> {
        match a {
            "i" => self.alloc_col(SVEC_I64, 0, 0, 0, err),
            "j" => self.alloc_col(SVEC_I64, 1, 0, 0, err),
            "k" => self.alloc_col(SVEC_I32, 2, 0, 0, err),
            "x" => self.alloc_col(SVEC_F64, 3, 0, 0, err),
            "y" => self.alloc_col(SVEC_F64, 4, 0, 0, err),
            "n" => self.alloc_col(SVEC_NUM64, 5, 2, 15, err),
            "w" => self.alloc_col(SVEC_NUM128, 6, 3, 30, err),
            "t" => self.alloc_col(SVEC_I64, 7, 0, 0, err),
            "dt" => self.alloc_col(SVEC_I32, 8, 0, 0, err),
            "m" => self.alloc(SVX_MASK_IN, SVEC_BOOL, err),
            "true" | "false" => {
                let n = self.alloc(SVX_BOOL_CONST, SVEC_BOOL, err)?;
                unsafe { (*n).flag = a == "true" };
                Ok(n)
            }
            _ if a.starts_with("null") => {
                let ty = match &a[4..] {
                    "i8" => SVEC_I64,
                    "i4" => SVEC_I32,
                    _ => SVEC_F64,
                };
                self.alloc(SVX_NULL, ty, err)
            }
            _ if a.len() > 2
                && matches!(a.as_bytes()[a.len() - 2], b'n' | b'N')
                && a.as_bytes()[a.len() - 1].is_ascii_digit() =>
            {
                let ty = if a.as_bytes()[a.len() - 2] == b'n' {
                    SVEC_NUM64
                } else {
                    SVEC_NUM128
                };
                let n = self.alloc(SVX_CONST, ty, err)?;
                let num = a[..a.len() - 2].parse::<i64>().unwrap_or(0);
                let scale = i16::from(a.as_bytes()[a.len() - 1] - b'0');
                unsafe {
                    (*n).i64_val = num;
                    (*n).scale = scale;
                }
                Ok(n)
            }
            _ if a.len() > 2 && (a.ends_with("i8") || a.ends_with("i4") || a.ends_with("f8")) => {
                let ty = if a.ends_with("i8") {
                    SVEC_I64
                } else if a.ends_with("i4") {
                    SVEC_I32
                } else {
                    SVEC_F64
                };
                let n = self.alloc(SVX_CONST, ty, err)?;
                let body = &a[..a.len() - 2];
                unsafe {
                    if ty == SVEC_F64 {
                        (*n).f64_val = body.parse::<f64>().unwrap_or(0.0);
                    } else {
                        (*n).i64_val = body.parse::<i64>().unwrap_or(0);
                    }
                }
                Ok(n)
            }
            _ => Err(pg_raise(
                ERRCODE_SYNTAX_ERROR,
                &format!("unknown atom \"{a}\""),
                err,
            )),
        }
    }

    fn expect_close(&mut self, msg: &str, err: *mut SiftErrBuf) -> TestResult<()> {
        self.skip_ws();
        if self.pos < self.bytes.len() && self.bytes[self.pos] == b')' {
            self.pos += 1;
            Ok(())
        } else {
            Err(pg_raise(ERRCODE_SYNTAX_ERROR, msg, err))
        }
    }

    fn parse_list(&mut self, err: *mut SiftErrBuf) -> TestResult<*mut CSiftVexprNode> {
        let op = self.read_word();
        if op == "when" || op == "else" {
            return Err(pg_raise(
                ERRCODE_SYNTAX_ERROR,
                &format!("\"{op}\" outside a case"),
                err,
            ));
        }
        if op.len() >= 7 && op.starts_with("cast_n") && op.as_bytes()[6].is_ascii_digit() {
            let n = self.alloc(SVX_CAST, SVEC_NUM128, err)?;
            let arg0 = self.parse_expr(err)?;
            self.expect_close("a list is not closed", err)?;
            unsafe {
                (*n).scale = i16::from(op.as_bytes()[6] - b'0');
                (*n).args[0] = arg0;
                (*n).nargs = 1;
                (*n).r#type = if (*arg0).r#type == SVEC_I32 || (*arg0).r#type == SVEC_NUM64 {
                    SVEC_NUM64
                } else {
                    SVEC_NUM128
                };
            }
            return Ok(n);
        }
        let (kind, aux) = match op.as_str() {
            "add" => (SVX_ADD, 0),
            "sub" => (SVX_SUB, 0),
            "mul" => (SVX_MUL, 0),
            "div" => (SVX_DIV, 0),
            "mod" => (SVX_MOD, 0),
            "neg" => (SVX_NEG, 0),
            "abs" => (SVX_ABS, 0),
            "eq" => (SVX_CMP, SCMP_EQ),
            "ne" => (SVX_CMP, SCMP_NE),
            "lt" => (SVX_CMP, SCMP_LT),
            "le" => (SVX_CMP, SCMP_LE),
            "gt" => (SVX_CMP, SCMP_GT),
            "ge" => (SVX_CMP, SCMP_GE),
            "and" => (SVX_AND, 0),
            "or" => (SVX_OR, 0),
            "not" => (SVX_NOT, 0),
            "isnull" => (SVX_IS_NULL, 0),
            "isnotnull" => (SVX_IS_NOT_NULL, 0),
            "coalesce" => (SVX_COALESCE, 0),
            "case" => (SVX_CASE, 0),
            "cast_i8" => (SVX_CAST, 0),
            "cast_f8" => (SVX_CAST, 1),
            "has" => (SVX_MASK_IN, 0),
            "trunc" => (SVX_DATE_TRUNC, 0),
            "trunctz" => (SVX_DATE_TRUNC, 1),
            "extract" => (SVX_EXTRACT, 0),
            "extracttz" => (SVX_EXTRACT, 1),
            _ => {
                return Err(pg_raise(
                    ERRCODE_SYNTAX_ERROR,
                    &format!("unknown operator \"{op}\""),
                    err,
                ));
            }
        };
        let n = self.alloc(kind, SVEC_I64, err)?;
        unsafe { (*n).aux = aux };
        if kind == SVX_DATE_TRUNC || kind == SVX_EXTRACT {
            const UNITS: &[&str] = &[
                "second", "minute", "hour", "day", "week", "month", "quarter", "year",
            ];
            const FIELDS: &[&str] = &[
                "year", "quarter", "month", "day", "dow", "isodow", "doy", "hour", "minute",
                "epoch",
            ];
            let word = self.read_word();
            let list = if kind == SVX_DATE_TRUNC {
                UNITS
            } else {
                FIELDS
            };
            let Some(found) = list.iter().position(|&w| w == word) else {
                return Err(pg_raise(
                    ERRCODE_SYNTAX_ERROR,
                    &format!("unknown calendar name \"{word}\""),
                    err,
                ));
            };
            let arg0 = self.parse_expr(err)?;
            self.expect_close("a list is not closed", err)?;
            unsafe {
                (*n).aux = found as i32;
                (*n).zone = if aux != 0 { self.zone } else { ptr::null_mut() };
                (*n).args[0] = arg0;
                (*n).nargs = 1;
                (*n).r#type = if kind == SVX_DATE_TRUNC {
                    SVEC_I64
                } else {
                    SVEC_NUM64
                };
            }
            return Ok(n);
        }
        if kind == SVX_CASE {
            loop {
                self.skip_ws();
                if self.pos >= self.bytes.len() || self.bytes[self.pos] != b'(' {
                    break;
                }
                let is_else = self.bytes[self.pos..].starts_with(b"(else");
                self.pos += 5;
                if is_else {
                    let e = self.parse_expr(err)?;
                    unsafe {
                        let na = (*n).nargs as usize;
                        (*n).args[na] = e;
                        (*n).nargs += 1;
                        (*n).flag = true;
                    }
                } else {
                    let c = self.parse_expr(err)?;
                    let t = self.parse_expr(err)?;
                    unsafe {
                        let na = (*n).nargs as usize;
                        (*n).args[na] = c;
                        (*n).args[na + 1] = t;
                        (*n).nargs += 2;
                        (*n).aux += 1;
                    }
                }
                self.expect_close("a case branch is not closed", err)?;
            }
        } else if kind == SVX_MASK_IN {
            self.skip_ws();
            let ch = self.bytes.get(self.pos).copied().unwrap_or(0);
            if self.pos < self.bytes.len() {
                self.pos += 1;
            }
            unsafe { (*n).aux = if ch == b'a' { 1 } else { 2 } };
        } else {
            loop {
                self.skip_ws();
                if self.pos >= self.bytes.len() || self.bytes[self.pos] == b')' {
                    break;
                }
                if unsafe { (*n).nargs as usize } >= SIFT_VEXPR_MAX_ARGS {
                    return Err(pg_raise(0, "too many arguments", err));
                }
                let arg = self.parse_expr(err)?;
                unsafe {
                    let na = (*n).nargs as usize;
                    (*n).args[na] = arg;
                    (*n).nargs += 1;
                }
            }
        }
        self.expect_close("a list is not closed", err)?;
        unsafe {
            if kind == SVX_CAST {
                (*n).r#type = if aux != 0 { SVEC_F64 } else { SVEC_I64 };
            } else if kind == SVX_CASE {
                (*n).r#type = (*(*n).args[1]).r#type;
            } else if matches!(
                kind,
                SVX_CMP | SVX_AND | SVX_OR | SVX_NOT | SVX_IS_NULL | SVX_IS_NOT_NULL | SVX_MASK_IN
            ) {
                (*n).r#type = SVEC_BOOL;
            } else if (*n).nargs > 0 {
                (*n).r#type = (*(*n).args[0]).r#type;
            }
        }
        Ok(n)
    }
}

fn compile_vx_text(
    text: &str,
    prog: &mut CSiftVexprProg,
    err: *mut SiftErrBuf,
) -> TestResult<(bool, i32)> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut za = SiftTestPgArgs {
            n0: 7,
            ..Default::default()
        };
        pg_op(9, &mut za, err)?;
        let mut parser = VxParser {
            bytes: text.as_bytes(),
            pos: 0,
            pool: Vec::new(),
            zone: za.p0,
        };
        let root = parser.parse_expr(err)?;
        let ts_kind = if (*root).kind == SVX_DATE_TRUNC {
            if (*root).zone.is_null() { 1 } else { 2 }
        } else {
            0
        };
        let ok = sift_vexpr_compile(root, prog);
        Ok((ok, ts_kind))
    }
}

pub fn run_vexpr_compiles(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> TestResult<(u64, bool)> {
    let text = fc_string(fcinfo, 0, err)?;
    // SAFETY: zero-initialized `CSiftVexprProg` is valid.
    let mut prog: CSiftVexprProg = unsafe { MaybeUninit::zeroed().assume_init() };
    let (ok, _) = compile_vx_text(&text, &mut prog, err)?;
    Ok((u64::from(ok), false))
}

fn fmt_vx_i128(lo: u64, hi: i64, scale: i16) -> String {
    let raw = ((hi as i128) << 64) | (lo as u128 as i128);
    fmt_scaled_i128(raw, scale.max(0) as usize)
}

fn parse_vx_i128(s: &str) -> (u64, i64) {
    let neg = s.starts_with('-');
    let mut acc: i128 = 0;
    for b in s.bytes() {
        if b.is_ascii_digit() {
            acc = acc * 10 + i128::from(b - b'0');
        }
    }
    if neg {
        acc = -acc;
    }
    (acc as u64, (acc >> 64) as i64)
}

pub fn run_vexpr(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> TestResult<(u64, bool)> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let rsi = init_srf(fcinfo, err)?;
        let text = fc_string(fcinfo, 0, err)?;
        let mut prog: CSiftVexprProg = MaybeUninit::zeroed().assume_init();
        let (ok, ts_kind) = compile_vx_text(&text, &mut prog, err)?;
        if !ok {
            return Err(pg_raise(
                ERRCODE_FEATURE_NOT_SUPPORTED as i32,
                "the program is not one the machine runs",
                err,
            ));
        }
        let (c0, n0) = read_i64_arr(fcinfo, 1, err)?;
        let n = c0.len();
        if n > SIFT_VEC_LEN {
            return Err(pg_raise(0, "at most 2048 rows", err));
        }
        let (c1, n1) = read_i64_arr(fcinfo, 2, err)?;
        let (c2, n2) = read_i32_arr(fcinfo, 3, err)?;
        let (c3, n3) = read_f64_arr(fcinfo, 4, err)?;
        let (c4, n4) = read_f64_arr(fcinfo, 5, err)?;
        let (md, mn) = read_bool_arr(fcinfo, 6, err)?;
        let (dd, dn) = pg_read_jsonb_arr(fcinfo, 7, err)?;
        let opt_read = |idx: i32,
                        f: fn(
            *mut sift_abi::HostCallInfo,
            i32,
            *mut SiftErrBuf,
        ) -> TestResult<(Vec<u64>, Vec<bool>)>|
         -> TestResult<Option<(Vec<u64>, Vec<bool>)>> {
            let (_, isnull, _) = fc_arg(fcinfo, idx, err)?;
            if isnull {
                Ok(None)
            } else {
                Ok(Some(f(fcinfo, idx, err)?))
            }
        };
        let (_, act_null, _) = fc_arg(fcinfo, 8, err)?;
        let act_arr = if act_null {
            None
        } else {
            Some(read_bool_arr(fcinfo, 8, err)?)
        };
        let (_, c5_null, _) = fc_arg(fcinfo, 9, err)?;
        let c5 = if c5_null {
            None
        } else {
            Some(read_i64_arr(fcinfo, 9, err)?)
        };
        let c6 = opt_read(10, pg_read_numeric_arr)?;
        let c7 = opt_read(11, |fc, i, e| read_raw_arr(fc, i, TIMESTAMPOID, e))?;
        let c8 = opt_read(12, |fc, i, e| read_raw_arr(fc, i, DATEOID, e))?;

        let mut valid = [[0u64; SIFT_VEC_WORDS]; 9];
        let mut nan = [[0u64; SIFT_VEC_WORDS]; 9];
        let mut vecs: [CSiftVec; 9] = MaybeUninit::zeroed().assume_init();
        let types = [
            (SVEC_I64, 0i16),
            (SVEC_I64, 0),
            (SVEC_I32, 0),
            (SVEC_F64, 0),
            (SVEC_F64, 0),
            (SVEC_NUM64, 2),
            (SVEC_NUM128, 3),
            (SVEC_I64, 0),
            (SVEC_I32, 0),
        ];
        for idx in 0..9 {
            let data =
                pg_palloc_aligned(SIFT_VEC_LEN * 16 + SIFT_VEC_PAD, SIFT_VEC_ALIGN, true, err)?;
            vecs[idx] = CSiftVec {
                data,
                valid: valid[idx].as_mut_ptr(),
                sel: ptr::null_mut(),
                len: n as u16,
                all_valid: false,
                dense: true,
                r#type: types[idx].0,
                scale: types[idx].1,
                dict: ptr::null(),
                nan: ptr::null(),
                typid: match idx {
                    2 => INT4OID,
                    7 => TIMESTAMPOID,
                    8 => DATEOID,
                    _ => INT8OID,
                },
                typlen: 8,
                typbyval: true,
            };
            let put_i64 = |v: &[i64], nl: &[bool], i: usize| -> bool {
                if !nl[i] {
                    *data.cast::<i64>().add(i) = v[i];
                }
                nl[i]
            };
            let put_f64 = |v: &[f64], nl: &[bool], i: usize| -> bool {
                if !nl[i] {
                    *data.cast::<f64>().add(i) = v[i];
                }
                nl[i]
            };
            for i in 0..n {
                let mut is_nan = false;
                let is_null = match idx {
                    0 => put_i64(&c0, &n0, i),
                    1 => put_i64(&c1, &n1, i),
                    2 => {
                        if !n2[i] {
                            *data.cast::<i32>().add(i) = c2[i];
                        }
                        n2[i]
                    }
                    3 => put_f64(&c3, &n3, i),
                    4 => put_f64(&c4, &n4, i),
                    5 => c5.as_ref().map_or(true, |(v, nl)| put_i64(v, nl, i)),
                    6 => match &c6 {
                        Some((v, nl)) => {
                            if !nl[i] && pg_numeric_is_nan(v[i], err)? {
                                is_nan = true;
                                true
                            } else if !nl[i] {
                                let s = pg_datum_fmt(0, v[i], 0.0, 0, err)?;
                                let (lo, hi) = parse_vx_i128(&s);
                                *data.cast::<CSiftI128>().add(i) = CSiftI128 { lo, hi };
                                false
                            } else {
                                true
                            }
                        }
                        None => true,
                    },
                    7 => match &c7 {
                        Some((v, nl)) => {
                            if !nl[i] {
                                *data.cast::<i64>().add(i) = v[i] as i64;
                            }
                            nl[i]
                        }
                        None => true,
                    },
                    _ => match &c8 {
                        Some((v, nl)) => {
                            if !nl[i] {
                                *data.cast::<i32>().add(i) = v[i] as i32;
                            }
                            nl[i]
                        }
                        None => true,
                    },
                };
                if is_nan {
                    nan[idx][i >> 6] |= 1u64 << (i & 63);
                    vecs[idx].nan = nan[idx].as_ptr();
                }
                if !is_null {
                    valid[idx][i >> 6] |= 1u64 << (i & 63);
                }
            }
        }
        let mut bits = [[0u64; SIFT_VEC_WORDS]; 3];
        let mut mvalid = [[0u64; SIFT_VEC_WORDS]; 3];
        for i in 0..n {
            if !mn[i] {
                mvalid[0][i >> 6] |= 1u64 << (i & 63);
                if md[i] {
                    bits[0][i >> 6] |= 1u64 << (i & 63);
                }
            }
            if !dn[i] {
                for (k, name) in [(1usize, "a"), (2usize, "b")] {
                    mvalid[k][i >> 6] |= 1u64 << (i & 63);
                    if pg_jsonb_exists(dd[i], name, err)? {
                        bits[k][i >> 6] |= 1u64 << (i & 63);
                    }
                }
            }
        }
        let masks = [
            CSiftVexprMaskIn {
                bits: bits[0].as_ptr(),
                valid: mvalid[0].as_ptr(),
            },
            CSiftVexprMaskIn {
                bits: bits[1].as_ptr(),
                valid: mvalid[1].as_ptr(),
            },
            CSiftVexprMaskIn {
                bits: bits[2].as_ptr(),
                valid: mvalid[2].as_ptr(),
            },
        ];
        let mut active = [0u64; SIFT_VEC_WORDS];
        match &act_arr {
            None => {
                for i in 0..n {
                    active[i >> 6] |= 1u64 << (i & 63);
                }
            }
            Some((ad, an)) => {
                for i in 0..n {
                    if !an[i] && ad[i] {
                        active[i >> 6] |= 1u64 << (i & 63);
                    }
                }
            }
        }
        let vin = CSiftVexprIn {
            cols: vecs.as_ptr(),
            masks: masks.as_ptr(),
        };
        let mut vout = CSiftVexprOut {
            is_bool: false,
            vec: ptr::null(),
            true_bits: ptr::null(),
            known_bits: ptr::null(),
        };
        let mut ea = SiftTestPgArgs {
            p0: (&raw const prog).cast_mut().cast(),
            p1: (&raw const vin).cast_mut().cast(),
            p2: active.as_mut_ptr().cast(),
            p3: (&raw mut vout).cast(),
            n0: 2,
            n1: n as i32,
            ..Default::default()
        };
        pg_op(11, &mut ea, err)?;
        let vctx = ea.p0;
        let res: TestResult<()> = (|| {
            for i in 0..n {
                if ((active[i >> 6] >> (i & 63)) & 1) == 0 {
                    continue;
                }
                let mut row = [(i + 1) as u64, 0u64];
                let mut rnulls = [false, false];
                if vout.is_bool {
                    let known = ((*vout.known_bits.add(i >> 6)) >> (i & 63)) & 1 != 0;
                    rnulls[1] = !known;
                    if known {
                        let tv = ((*vout.true_bits.add(i >> 6)) >> (i & 63)) & 1 != 0;
                        row[1] = str_to_text_datum(if tv { "true" } else { "false" }, err)?;
                    }
                } else {
                    let ov = &*vout.vec;
                    let ok_v = ov.all_valid || ((*ov.valid.add(i >> 6)) >> (i & 63)) & 1 != 0;
                    rnulls[1] = !ok_v;
                    if ok_v {
                        let txt = match ov.r#type {
                            SVEC_I32 => (*ov.data.cast::<i32>().add(i)).to_string(),
                            SVEC_I64 if ts_kind != 0 => {
                                let ts = (*ov.data.cast::<i64>().add(i)) as u64;
                                pg_datum_fmt(ts_kind, ts, 0.0, 0, err)?
                            }
                            SVEC_I64 => (*ov.data.cast::<i64>().add(i)).to_string(),
                            SVEC_NUM64 => {
                                let v = *ov.data.cast::<i64>().add(i);
                                fmt_vx_i128(v as u64, if v < 0 { -1 } else { 0 }, ov.scale)
                            }
                            SVEC_NUM128 => {
                                let v = *ov.data.cast::<CSiftI128>().add(i);
                                fmt_vx_i128(v.lo, v.hi, ov.scale)
                            }
                            _ => {
                                let fv = *ov.data.cast::<f64>().add(i);
                                pg_datum_fmt(3, 0, fv, 0, err)?
                            }
                        };
                        row[1] = str_to_text_datum(&txt, err)?;
                    }
                }
                srf_put(rsi, &row, &rnulls, err)?;
            }
            Ok(())
        })();
        let mut fa = SiftTestPgArgs {
            p0: vctx,
            n0: 3,
            ..Default::default()
        };
        let _ = pg_op(11, &mut fa, err);
        res?;
        Ok((0, false))
    }
}
