use crate::abi::vec::CSiftI128;
use crate::consts::{
    SVX_ABS, SVX_ADD, SVX_AND, SVX_BOOL_CONST, SVX_CASE, SVX_CAST, SVX_CMP, SVX_COALESCE, SVX_COL, SVX_CONST,
    SVX_DATE_TRUNC, SVX_DIV, SVX_EXTRACT, SVX_IS_NOT_NULL, SVX_IS_NULL, SVX_MASK_IN, SVX_MOD, SVX_MUL, SVX_NEG,
    SVX_NOT, SVX_NULL, SVX_OR, SVX_SUB,
};
use crate::gpu::emit::emit;
use crate::gpu::query::{DeviceCall, Output};
use crate::shared::exec_abi_vec::{CSiftVec, CSiftVecParts};
use crate::test::leaves::{check_eval, check_free, check_zone};
use crate::test::pg::{
    TestResult, fc_arg, fc_string, init_srf, pg_datum_fmt, pg_jsonb_exists, pg_numeric_is_nan, pg_palloc_aligned,
    pg_raise, pg_read_jsonb_arr, pg_read_numeric_arr, read_bool_arr, read_f64_arr, read_i32_arr, read_i64_arr,
    read_raw_arr, srf_put, str_to_text_datum,
};
use crate::test::win::fmt_scaled_i128;
use crate::vexpr::compile::sift_vexpr_compile;
use crate::vexpr::eval::{CSiftVexprIn, CSiftVexprMaskIn, CSiftVexprOut};
use crate::vexpr::types::{CSiftVexprNode, CSiftVexprProg, SIFT_VEXPR_MAX_ARGS};
use core::ffi::c_void;
use core::ptr;
use sift_abi::agg::{
    SAGG_COUNT_STAR, SCMP_EQ, SCMP_GE, SCMP_GT, SCMP_LE, SCMP_LT, SCMP_NE, SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_BOOL,
    SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_NUM128,
};
use sift_abi::pg::{DATEOID, INT4OID, INT8OID, TIMESTAMPOID};
use sift_gpu::job::JobSpec;
use sift_gpu::vk_consts::SiftVkTopk;
use sift_pg_base::abi::consts::{ERRCODE_FEATURE_NOT_SUPPORTED, SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use sift_pg_base::sys::pg::ERRCODE_SYNTAX_ERROR;
use sift_pg_base::zero::FromZeros;
use sift_pg_col::f2::gpu_chunk::{SIFT_CELL_F8, SIFT_CELL_INT};
use sift_pg_col::f2::gpu_plan::GpuColumn;
use sift_vulkan::is_fast;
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
    fn alloc(&mut self, kind: u32, ty: u32) -> TestResult<*mut CSiftVexprNode> {
        if self.pool.len() >= 160 {
            return Err(pg_raise(ERRCODE_SYNTAX_ERROR, "the program is too long"));
        }
        let mut node: Box<CSiftVexprNode> = Box::new(FromZeros::new_zeroed());
        node.kind = kind;
        node.r#type = ty;
        let ptr: *mut CSiftVexprNode = &mut *node;
        self.pool.push(node);
        Ok(ptr)
    }
    fn read_word(&mut self) -> String {
        self.skip_ws();
        let start = self.pos;
        while self.pos < self.bytes.len() && self.bytes[self.pos] != b' ' && self.bytes[self.pos] != b')' {
            self.pos += 1;
        }
        String::from_utf8_lossy(&self.bytes[start..self.pos]).into_owned()
    }
    fn parse_expr(&mut self) -> TestResult<*mut CSiftVexprNode> {
        self.skip_ws();
        if self.pos < self.bytes.len() && self.bytes[self.pos] == b'(' {
            self.pos += 1;
            self.parse_list()
        } else {
            let atom = self.read_word();
            self.parse_atom(&atom)
        }
    }
    fn alloc_col(&mut self, ty: u32, aux: i32, scale: i16, prec: u8) -> TestResult<*mut CSiftVexprNode> {
        let n = self.alloc(SVX_COL, ty)?;
        unsafe {
            let n = &mut *n;
            n.aux = aux;
            n.scale = scale;
            n.prec = prec;
        }
        Ok(n)
    }
    fn parse_atom(&mut self, a: &str) -> TestResult<*mut CSiftVexprNode> {
        unsafe {
            match a {
                "i" => self.alloc_col(SVEC_I64, 0, 0, 0),
                "j" => self.alloc_col(SVEC_I64, 1, 0, 0),
                "k" => self.alloc_col(SVEC_I32, 2, 0, 0),
                "x" => self.alloc_col(SVEC_F64, 3, 0, 0),
                "y" => self.alloc_col(SVEC_F64, 4, 0, 0),
                "n" => self.alloc_col(SVEC_NUM64, 5, 2, 15),
                "w" => self.alloc_col(SVEC_NUM128, 6, 3, 30),
                "t" => self.alloc_col(SVEC_I64, 7, 0, 0),
                "dt" => self.alloc_col(SVEC_I32, 8, 0, 0),
                "m" => self.alloc(SVX_MASK_IN, SVEC_BOOL),
                "true" | "false" => {
                    let n = self.alloc(SVX_BOOL_CONST, SVEC_BOOL)?;
                    {
                        (*n).flag = a == "true"
                    };
                    Ok(n)
                }
                _ if a.starts_with("null") => {
                    let ty = match &a[4..] {
                        "i8" => SVEC_I64,
                        "i4" => SVEC_I32,
                        _ => SVEC_F64,
                    };
                    self.alloc(SVX_NULL, ty)
                }
                _ if a.len() > 2
                    && matches!(a.as_bytes()[a.len() - 2], b'n' | b'N')
                    && a.as_bytes()[a.len() - 1].is_ascii_digit() =>
                {
                    let ty = if a.as_bytes()[a.len() - 2] == b'n' { SVEC_NUM64 } else { SVEC_NUM128 };
                    let n = self.alloc(SVX_CONST, ty)?;
                    let num = a[..a.len() - 2].parse::<i64>().unwrap_or(0);
                    let scale = i16::from(a.as_bytes()[a.len() - 1] - b'0');
                    (*n).i64_val = num;
                    (*n).scale = scale;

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
                    let n = self.alloc(SVX_CONST, ty)?;
                    let body = &a[..a.len() - 2];
                    if ty == SVEC_F64 {
                        (*n).f64_val = body.parse::<f64>().unwrap_or(0.0);
                    } else {
                        (*n).i64_val = body.parse::<i64>().unwrap_or(0);
                    }

                    Ok(n)
                }
                _ => Err(pg_raise(ERRCODE_SYNTAX_ERROR, &format!("unknown atom \"{a}\""))),
            }
        }
    }
    fn expect_close(&mut self, msg: &str) -> TestResult<()> {
        self.skip_ws();
        if self.pos < self.bytes.len() && self.bytes[self.pos] == b')' {
            self.pos += 1;
            Ok(())
        } else {
            Err(pg_raise(ERRCODE_SYNTAX_ERROR, msg))
        }
    }
    fn parse_list(&mut self) -> TestResult<*mut CSiftVexprNode> {
        unsafe {
            let op = self.read_word();
            if op == "when" || op == "else" {
                return Err(pg_raise(ERRCODE_SYNTAX_ERROR, &format!("\"{op}\" outside a case")));
            }
            if op.len() >= 7 && op.starts_with("cast_n") && op.as_bytes()[6].is_ascii_digit() {
                let n = self.alloc(SVX_CAST, SVEC_NUM128)?;
                let arg0 = self.parse_expr()?;
                self.expect_close("a list is not closed")?;
                (*n).scale = i16::from(op.as_bytes()[6] - b'0');
                (*n).args[0] = arg0;
                (*n).nargs = 1;
                let arg0 = &*arg0;
                (*n).r#type =
                    if arg0.r#type == SVEC_I32 || arg0.r#type == SVEC_NUM64 { SVEC_NUM64 } else { SVEC_NUM128 };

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
                    return Err(pg_raise(ERRCODE_SYNTAX_ERROR, &format!("unknown operator \"{op}\"")));
                }
            };
            let n = self.alloc(kind, SVEC_I64)?;
            {
                (*n).aux = aux
            };
            if kind == SVX_DATE_TRUNC || kind == SVX_EXTRACT {
                const UNITS: &[&str] = &["second", "minute", "hour", "day", "week", "month", "quarter", "year"];
                const FIELDS: &[&str] =
                    &["year", "quarter", "month", "day", "dow", "isodow", "doy", "hour", "minute", "epoch"];
                let word = self.read_word();
                let list = if kind == SVX_DATE_TRUNC { UNITS } else { FIELDS };
                let Some(found) = list.iter().position(|&w| w == word) else {
                    return Err(pg_raise(ERRCODE_SYNTAX_ERROR, &format!("unknown calendar name \"{word}\"")));
                };
                let arg0 = self.parse_expr()?;
                self.expect_close("a list is not closed")?;
                (*n).aux = found as i32;
                (*n).zone = if aux != 0 { self.zone } else { ptr::null_mut() };
                (*n).args[0] = arg0;
                (*n).nargs = 1;
                (*n).r#type = if kind == SVX_DATE_TRUNC { SVEC_I64 } else { SVEC_NUM64 };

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
                        let e = self.parse_expr()?;
                        let na = (*n).nargs as usize;
                        (*n).args[na] = e;
                        (*n).nargs += 1;
                        (*n).flag = true;
                    } else {
                        let c = self.parse_expr()?;
                        let t = self.parse_expr()?;
                        let na = (*n).nargs as usize;
                        (*n).args[na] = c;
                        (*n).args[na + 1] = t;
                        (*n).nargs += 2;
                        (*n).aux += 1;
                    }
                    self.expect_close("a case branch is not closed")?;
                }
            } else if kind == SVX_MASK_IN {
                self.skip_ws();
                let ch = self.bytes.get(self.pos).copied().unwrap_or(0);
                if self.pos < self.bytes.len() {
                    self.pos += 1;
                }
                {
                    (*n).aux = if ch == b'a' { 1 } else { 2 }
                };
            } else {
                loop {
                    self.skip_ws();
                    if self.pos >= self.bytes.len() || self.bytes[self.pos] == b')' {
                        break;
                    }
                    if { (*n).nargs as usize } >= SIFT_VEXPR_MAX_ARGS {
                        return Err(pg_raise(0, "too many arguments"));
                    }
                    let arg = self.parse_expr()?;
                    let na = (*n).nargs as usize;
                    (*n).args[na] = arg;
                    (*n).nargs += 1;
                }
            }
            self.expect_close("a list is not closed")?;
            if kind == SVX_CAST {
                (*n).r#type = if aux != 0 { SVEC_F64 } else { SVEC_I64 };
            } else if kind == SVX_CASE {
                (*n).r#type = (*(*n).args[1]).r#type;
            } else if matches!(kind, SVX_CMP | SVX_AND | SVX_OR | SVX_NOT | SVX_IS_NULL | SVX_IS_NOT_NULL | SVX_MASK_IN)
            {
                (*n).r#type = SVEC_BOOL;
            } else if (*n).nargs > 0 {
                (*n).r#type = (*(*n).args[0]).r#type;
            }

            Ok(n)
        }
    }
}
fn compile_vx_text(text: &str, prog: &mut CSiftVexprProg) -> TestResult<(bool, i32)> {
    unsafe {
        let mut parser = VxParser { bytes: text.as_bytes(), pos: 0, pool: Vec::new(), zone: check_zone()?.cast() };
        let root = parser.parse_expr()?;
        let root = &*root;
        let ts_kind = if root.kind == SVX_DATE_TRUNC { if root.zone.is_null() { 1 } else { 2 } } else { 0 };
        let ok = sift_vexpr_compile(root, prog);
        Ok((ok, ts_kind))
    }
}
pub fn run_vexpr_compiles(fcinfo: &sift_abi::HostCallInfo) -> TestResult<(u64, bool)> {
    let text = fc_string(fcinfo, 0)?;
    let mut prog: CSiftVexprProg = FromZeros::new_zeroed();
    let (ok, _) = compile_vx_text(&text, &mut prog)?;
    Ok((u64::from(ok), false))
}
/// The kernel of the device that counts the rows of a program of the columns of `parse_atom`.
pub fn run_gpu_kernel(fcinfo: &sift_abi::HostCallInfo) -> TestResult<(u64, bool)> {
    const SHARED_BYTES: u32 = 32768;
    let text = fc_string(fcinfo, 0)?;
    let mut prog: CSiftVexprProg = FromZeros::new_zeroed();
    let (compiled, _) = compile_vx_text(&text, &mut prog)?;
    let kind = |slot| if matches!(slot, 3 | 4) { SIFT_CELL_F8 } else { SIFT_CELL_INT };
    let columns: Vec<_> = (0..9).map(|slot| GpuColumn { leaf: slot, kind: kind(slot), hint: 0 }).collect();
    let calls = vec![DeviceCall { kind: SAGG_COUNT_STAR, slot: None, filter: None }];
    let output = Output::Groups {
        keys: vec![],
        calls,
        has_sets: false,
        topk: SiftVkTopk::default(),
        buckets: vec![],
        affine: None,
    };
    let kernel = match emit(&columns, &[], Some(&prog), &output) {
        _ if !compiled => "not compiled",
        Err(why) => why,
        Ok(program) => {
            let mut spec = JobSpec { naggs: 1, ncols: 9, where_slot: program.where_slot, ..JobSpec::default() };
            spec.agg[0] = program.aggs[0];
            if is_fast(&spec, &program.ops, SHARED_BYTES) { "fast" } else { "general" }
        }
    };
    Ok((str_to_text_datum(kernel)?, false))
}
fn fmt_vx_i128(lo: u64, hi: i64, scale: i16) -> String {
    let raw = ((hi as i128) << 64) | (lo as u128 as i128);
    fmt_scaled_i128(raw, scale.max(0) as usize)
}
fn parse_vx_i128(s: &str) -> (u64, i64) {
    let neg = s.starts_with('-');
    let mut acc = 0i128;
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
pub fn run_vexpr(fcinfo: &sift_abi::HostCallInfo) -> TestResult<(u64, bool)> {
    unsafe {
        let rsi = init_srf(fcinfo)?;
        let text = fc_string(fcinfo, 0)?;
        let mut prog: CSiftVexprProg = FromZeros::new_zeroed();
        let (ok, ts_kind) = compile_vx_text(&text, &mut prog)?;
        if !ok {
            return Err(pg_raise(ERRCODE_FEATURE_NOT_SUPPORTED as i32, "the program is not one the machine runs"));
        }
        let (c0, n0) = read_i64_arr(fcinfo, 1)?;
        let n = c0.len();
        if n > SIFT_VEC_LEN {
            return Err(pg_raise(0, "at most 2048 rows"));
        }
        let (c1, n1) = read_i64_arr(fcinfo, 2)?;
        let (c2, n2) = read_i32_arr(fcinfo, 3)?;
        let (c3, n3) = read_f64_arr(fcinfo, 4)?;
        let (c4, n4) = read_f64_arr(fcinfo, 5)?;
        let (md, mn) = read_bool_arr(fcinfo, 6)?;
        let (dd, dn) = pg_read_jsonb_arr(fcinfo, 7)?;
        let opt_read = |idx: i32,
                        f: fn(&sift_abi::HostCallInfo, i32) -> TestResult<(Vec<u64>, Vec<bool>)>|
         -> TestResult<Option<(Vec<u64>, Vec<bool>)>> {
            let (_, isnull, _) = fc_arg(fcinfo, idx)?;
            if isnull { Ok(None) } else { Ok(Some(f(fcinfo, idx)?)) }
        };
        let (_, act_null, _) = fc_arg(fcinfo, 8)?;
        let act_arr = if act_null { None } else { Some(read_bool_arr(fcinfo, 8)?) };
        let (_, c5_null, _) = fc_arg(fcinfo, 9)?;
        let c5 = if c5_null { None } else { Some(read_i64_arr(fcinfo, 9)?) };
        let c6 = opt_read(10, pg_read_numeric_arr)?;
        let c7 = opt_read(11, |fc, i| read_raw_arr(fc, i, TIMESTAMPOID))?;
        let c8 = opt_read(12, |fc, i| read_raw_arr(fc, i, DATEOID))?;
        let mut valid = [[0u64; SIFT_VEC_WORDS]; 9];
        let mut nan = [[0u64; SIFT_VEC_WORDS]; 9];
        let mut vecs: [CSiftVec; 9] = FromZeros::new_zeroed();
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
            let data = pg_palloc_aligned(SIFT_VEC_LEN * 16 + SIFT_VEC_PAD, SIFT_VEC_ALIGN, true)?;
            vecs[idx] = CSiftVec::from_parts(CSiftVecParts {
                data: data.cast(),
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
            })?;
            let bytes = crate::guard::opt_slice_mut(data.cast::<u8>(), SIFT_VEC_LEN * 16);
            let put_i64 = |b: &mut [u8], v: &[i64], nl: &[bool], i: usize| -> bool {
                if !nl[i] {
                    b[i * 8..i * 8 + 8].copy_from_slice(&v[i].to_ne_bytes());
                }
                nl[i]
            };
            let put_f64 = |b: &mut [u8], v: &[f64], nl: &[bool], i: usize| -> bool {
                if !nl[i] {
                    b[i * 8..i * 8 + 8].copy_from_slice(&v[i].to_ne_bytes());
                }
                nl[i]
            };
            for i in 0..n {
                let mut is_nan = false;
                let is_null = match idx {
                    0 => put_i64(bytes, &c0, &n0, i),
                    1 => put_i64(bytes, &c1, &n1, i),
                    2 => {
                        if !n2[i] {
                            bytes[i * 4..i * 4 + 4].copy_from_slice(&c2[i].to_ne_bytes());
                        }
                        n2[i]
                    }
                    3 => put_f64(bytes, &c3, &n3, i),
                    4 => put_f64(bytes, &c4, &n4, i),
                    5 => c5.as_ref().map_or(true, |(v, nl)| put_i64(bytes, v, nl, i)),
                    6 => match &c6 {
                        Some((v, nl)) => {
                            if !nl[i] && pg_numeric_is_nan(v[i])? {
                                is_nan = true;
                                true
                            } else if !nl[i] {
                                let s = pg_datum_fmt(0, v[i], 0.0, 0)?;
                                let (lo, hi) = parse_vx_i128(&s);
                                bytes[i * 16..i * 16 + 8].copy_from_slice(&lo.to_ne_bytes());
                                bytes[i * 16 + 8..i * 16 + 16].copy_from_slice(&hi.to_ne_bytes());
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
                                bytes[i * 8..i * 8 + 8].copy_from_slice(&(v[i] as i64).to_ne_bytes());
                            }
                            nl[i]
                        }
                        None => true,
                    },
                    _ => match &c8 {
                        Some((v, nl)) => {
                            if !nl[i] {
                                bytes[i * 4..i * 4 + 4].copy_from_slice(&(v[i] as i32).to_ne_bytes());
                            }
                            nl[i]
                        }
                        None => true,
                    },
                };
                if is_nan {
                    nan[idx][i >> 6] |= 1u64 << (i & 63);
                    vecs[idx] = CSiftVec::from_parts(CSiftVecParts { nan: nan[idx].as_ptr(), ..vecs[idx].parts() })?;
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
                    if pg_jsonb_exists(dd[i], name)? {
                        bits[k][i >> 6] |= 1u64 << (i & 63);
                    }
                }
            }
        }
        let masks = [
            CSiftVexprMaskIn { bits: bits[0].as_ptr(), valid: mvalid[0].as_ptr() },
            CSiftVexprMaskIn { bits: bits[1].as_ptr(), valid: mvalid[1].as_ptr() },
            CSiftVexprMaskIn { bits: bits[2].as_ptr(), valid: mvalid[2].as_ptr() },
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
        let vin = CSiftVexprIn { cols: vecs.as_ptr(), masks: masks.as_ptr() };
        let mut vout =
            CSiftVexprOut { is_bool: false, vec: ptr::null(), true_bits: ptr::null(), known_bits: ptr::null() };
        let vctx = check_eval(
            &mut *(&raw mut prog).cast(),
            &*(&raw const vin).cast(),
            &mut active,
            n as i32,
            &mut *(&raw mut vout).cast(),
        )?;
        let res: TestResult<()> = (|| {
            let words = n.div_ceil(64);
            for i in 0..n {
                if ((active[i >> 6] >> (i & 63)) & 1) == 0 {
                    continue;
                }
                let mut row = [(i + 1) as u64, 0u64];
                let mut rnulls = [false, false];
                if vout.is_bool {
                    let known = (crate::guard::opt_slice(vout.known_bits, words)[i >> 6] >> (i & 63)) & 1 != 0;
                    rnulls[1] = !known;
                    if known {
                        let tv = (crate::guard::opt_slice(vout.true_bits, words)[i >> 6] >> (i & 63)) & 1 != 0;
                        row[1] = str_to_text_datum(if tv { "true" } else { "false" })?;
                    }
                } else {
                    let ov = &*vout.vec;
                    let ok_v = ov.all_valid
                        || (crate::guard::opt_slice(ov.valid_mut_ptr(), words)[i >> 6] >> (i & 63)) & 1 != 0;
                    rnulls[1] = !ok_v;
                    if ok_v {
                        let ob = crate::guard::opt_slice(ov.data_mut_ptr(), n * 16);
                        let txt = match ov.ty() {
                            SVEC_I32 => i32::from_ne_bytes(ob[i * 4..i * 4 + 4].try_into().unwrap()).to_string(),
                            SVEC_I64 if ts_kind != 0 => {
                                let ts = i64::from_ne_bytes(ob[i * 8..i * 8 + 8].try_into().unwrap()) as u64;
                                pg_datum_fmt(ts_kind, ts, 0.0, 0)?
                            }
                            SVEC_I64 => i64::from_ne_bytes(ob[i * 8..i * 8 + 8].try_into().unwrap()).to_string(),
                            SVEC_NUM64 => {
                                let v = i64::from_ne_bytes(ob[i * 8..i * 8 + 8].try_into().unwrap());
                                fmt_vx_i128(v as u64, if v < 0 { -1 } else { 0 }, ov.scale)
                            }
                            SVEC_NUM128 => {
                                let v = crate::guard::opt_slice(ov.data_mut_ptr().cast::<CSiftI128>(), n)[i];
                                fmt_vx_i128(v.lo, v.hi, ov.scale)
                            }
                            _ => {
                                let fv = f64::from_ne_bytes(ob[i * 8..i * 8 + 8].try_into().unwrap());
                                pg_datum_fmt(3, 0, fv, 0)?
                            }
                        };
                        row[1] = str_to_text_datum(&txt)?;
                    }
                }
                srf_put(rsi, &row, &rnulls)?;
            }
            Ok(())
        })();
        let _ = check_free(&mut *vctx);
        res?;
        Ok((0, false))
    }
}
