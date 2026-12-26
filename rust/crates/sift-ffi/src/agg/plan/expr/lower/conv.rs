//! Recursive PostgreSQL `Expr` -> `SiftVexprNode` lowering engine (`sift_rs_vexpr_compile` / `sift_rs_vexpr_quals`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::HostMemCtx;
use sift_agg_vexpr::agg_root::agg_vec_type_decode;
use sift_agg_vexpr::vexpr_plan::{
    SAGG_C_BOOL, SAGG_C_DATUM, SAGG_C_NONE, SAGG_C_TEXT, SIFT_AGG_SCALE_DATUM, SVEC_BOOL,
    SVEC_DATUM, SVEC_I64, SVEC_STRVIEW, agg_class_of, decode_const_datum, domain_of, input_col,
    plan_value_vec, pow10_for_scale,
};
use sift_host::SiftError;

use crate::c_host::sift_host_limit_get;
use crate::flip5_agg_exec::vexpr_types::{CSiftVexprNode, SIFT_VEXPR_MAX_ARGS};
use crate::guard::host_try;
use crate::r3_aex_ffi::sift_r3_mcxt_delete;
use crate::tgv_host::sift_host_pg_mcxt_create_small;

use super::conv_ext::{CSiftAggVexprFull, finish_vexpr_out, host_alloc_in, str_const_datum};
use super::{
    CSiftAggInCol, CSiftAggInMask, CSiftAggInput, CVxArgs, PG_BOOLOID, PG_JSONBOID, PG_NUMERICOID,
    PG_TEXTOID, PG_VARCHAROID, SIFT_AGG_MAX_MASKS, VXO_CASE_WHEN_NTH, VXO_INPUT_HOLDS, VXO_INSPECT,
    VXO_LIST_NTH, VXO_NUMERIC_CONST, VXO_NUMERIC_DATUM, VXO_PARAM_EVAL, VXO_QUAL_PREPASS,
    VXO_TEXT_CONST, cstr_opt, input_add_inner, vx_op,
};

const SVX_COL: u32 = 0;
use crate::agg::plan::consts::SVX_CONST;
use crate::agg::plan::consts::SVX_NULL;
const SVX_AND: u32 = 13;
const SVX_OR: u32 = 14;
const SVX_NOT: u32 = 15;
const SVX_IS_NULL: u32 = 16;
const SVX_IS_NOT_NULL: u32 = 17;
const SVX_MASK_IN: u32 = 18;
const SVX_BOOL_CONST: u32 = 19;
const SVX_COALESCE: u32 = 20;
const SVX_CASE: u32 = 21;

const VX_TAG_RESTRICTINFO: c_int = 1;
const VX_TAG_VAR: c_int = 2;
const VX_TAG_CONST: c_int = 3;
const VX_TAG_PARAM: c_int = 4;
const VX_TAG_RELABEL: c_int = 5;
const VX_TAG_CASETEST: c_int = 6;
const VX_TAG_OP: c_int = 7;
const VX_TAG_DISTINCT: c_int = 8;
const VX_TAG_ANY: c_int = 9;
const VX_TAG_FUNC: c_int = 10;
const VX_TAG_BOOL: c_int = 11;
const VX_TAG_NULLTEST: c_int = 12;
const VX_TAG_CASE: c_int = 13;
const VX_TAG_COALESCE: c_int = 14;

pub(crate) struct ConvCtx {
    pub(crate) cxt: *mut HostMemCtx,
    pub(crate) keep: *mut HostMemCtx,
    pub(crate) relid: u32,
    pub(crate) params: *mut c_void,
    pub(crate) input: *mut CSiftAggInput,
    pub(crate) case_arg: *mut CSiftVexprNode,
    pub(crate) zone: *mut c_void,
    pub(crate) out: *mut c_void,
    pub(crate) has_insets: bool,
}

impl ConvCtx {
    pub(crate) fn alloc_node(
        &mut self,
        kind: u32,
        vtype: u32,
    ) -> Result<*mut CSiftVexprNode, SiftError> {
        let n =
            host_alloc_in(self.cxt, size_of::<CSiftVexprNode>(), 0, true)?.cast::<CSiftVexprNode>();
        // SAFETY: `n` was freshly zero-allocated in `self.cxt`.
        let nr = unsafe { &mut *n };
        nr.kind = kind;
        nr.r#type = vtype;
        Ok(n)
    }

    fn limit_args(&mut self) -> Result<usize, SiftError> {
        // SAFETY: reads `vexpr_args` limit from host.
        let lim =
            unsafe { sift_host_limit_get(c"vexpr_args".as_ptr(), SIFT_VEXPR_MAX_ARGS as i64) };
        Ok((lim.max(0) as usize).min(SIFT_VEXPR_MAX_ARGS))
    }

    pub(crate) fn node_args(
        &mut self,
        kind: u32,
        vtype: u32,
        args: &[*mut CSiftVexprNode],
    ) -> Result<*mut CSiftVexprNode, SiftError> {
        if args.len() > self.limit_args()? || args.iter().any(|p| p.is_null()) {
            return Ok(ptr::null_mut());
        }
        let n = self.alloc_node(kind, vtype)?;
        // SAFETY: `n` is freshly allocated and `args.len() <= SIFT_VEXPR_MAX_ARGS`.
        let nr = unsafe { &mut *n };
        for (i, &arg) in args.iter().enumerate() {
            nr.args[i] = arg.cast_const();
        }
        nr.nargs = args.len() as u16;
        Ok(n)
    }

    pub(crate) fn node_args2(
        &mut self,
        kind: u32,
        vtype: u32,
        a: *mut CSiftVexprNode,
        b: *mut CSiftVexprNode,
    ) -> Result<*mut CSiftVexprNode, SiftError> {
        self.node_args(kind, vtype, &[a, b])
    }

    #[inline]
    pub(crate) fn is_bool(n: *const CSiftVexprNode) -> bool {
        if n.is_null() {
            return false;
        }
        // SAFETY: `n` is a valid non-null `CSiftVexprNode`.
        unsafe { (*n).r#type == SVEC_BOOL }
    }

    pub(crate) fn list_nth(
        &mut self,
        list: *const c_void,
        idx: c_int,
    ) -> Result<*const c_void, SiftError> {
        let mut a = CVxArgs {
            ptr_a: list.cast_mut(),
            i32_a: idx,
            ..CVxArgs::default()
        };
        vx_op(VXO_LIST_NTH, &mut a)?;
        Ok(a.ptr_b.cast_const())
    }

    fn mask_node(
        &mut self,
        attno: i16,
        key: *const c_char,
    ) -> Result<*mut CSiftVexprNode, SiftError> {
        // SAFETY: `self.input` is a valid `CSiftAggInput`.
        let inp = unsafe { &mut *self.input };
        let i = input_col(inp.is_table, inp.nkeys, &inp.keys, attno);
        if i < 0 {
            return Ok(ptr::null_mut());
        }
        let mut ha = CVxArgs {
            ptr_a: self.input.cast(),
            i32_a: i + 1,
            u32_a: if key.is_null() {
                SAGG_C_BOOL
            } else {
                SAGG_C_NONE
            },
            ..CVxArgs::default()
        };
        vx_op(VXO_INPUT_HOLDS, &mut ha)?;
        if !ha.flag_a {
            return Ok(ptr::null_mut());
        }
        // SAFETY: `key` is null-checked inside `cstr_opt`.
        let key_s = unsafe { cstr_opt(key) };
        let nmasks = (inp.nmasks.max(0) as usize).min(SIFT_AGG_MAX_MASKS);
        let mut m = nmasks;
        for (idx, entry) in inp.mask.iter().enumerate().take(nmasks) {
            // SAFETY: `entry.key` is null or a valid C string in PG memory.
            if entry.attno == (i + 1) as i16 && unsafe { cstr_opt(entry.key) } == key_s {
                m = idx;
                break;
            }
        }
        if m == nmasks {
            if m == SIFT_AGG_MAX_MASKS {
                return Ok(ptr::null_mut());
            }
            let dup = if key.is_null() {
                ptr::null_mut()
            } else {
                // SAFETY: `key` is a valid NUL-terminated C string.
                let klen = unsafe { CStr::from_ptr(key) }.to_bytes_with_nul().len();
                let dst = host_alloc_in(self.keep, klen, 0, false)?.cast::<c_char>();
                // SAFETY: `key` covers `klen` bytes and `dst` has `klen` writable bytes.
                unsafe { ptr::copy_nonoverlapping(key, dst, klen) };
                dst
            };
            inp.mask[m] = CSiftAggInMask {
                attno: (i + 1) as i16,
                key: dup,
            };
            inp.nmasks += 1;
        }
        let n = self.alloc_node(SVX_MASK_IN, SVEC_BOOL)?;
        // SAFETY: `n` is freshly allocated.
        unsafe { (*n).aux = m as i32 };
        Ok(n)
    }

    pub(crate) fn numeric_datum(
        &mut self,
        value: u64,
        isnull: bool,
    ) -> Result<*mut CSiftVexprNode, SiftError> {
        let n = self.alloc_node(if isnull { SVX_NULL } else { SVX_CONST }, SVEC_DATUM)?;
        if !isnull {
            let mut a = CVxArgs {
                ptr_a: self.keep.cast(),
                u64_a: value,
                ..CVxArgs::default()
            };
            vx_op(VXO_NUMERIC_DATUM, &mut a)?;
            // SAFETY: `n` is freshly allocated.
            unsafe { (*n).value = a.u64_b as usize };
        }
        Ok(n)
    }

    fn numeric_const(
        &mut self,
        value: u64,
        isnull: bool,
        typmod: i32,
    ) -> Result<*mut CSiftVexprNode, SiftError> {
        if isnull {
            let Some((vtype, _, scale)) = agg_vec_type_decode(PG_NUMERICOID, typmod) else {
                return self.numeric_datum(value, true);
            };
            let n = self.alloc_node(SVX_NULL, vtype)?;
            // SAFETY: `n` is freshly allocated.
            unsafe { (*n).scale = scale };
            return Ok(n);
        }
        let mut a = CVxArgs {
            u64_a: value,
            ..CVxArgs::default()
        };
        vx_op(VXO_NUMERIC_CONST, &mut a)?;
        if a.flag_a {
            return self.numeric_datum(value, false);
        }
        let scale = a.i32_a;
        let Some(pow10) = pow10_for_scale(scale) else {
            return self.numeric_datum(value, false);
        };
        let mut mul = CVxArgs {
            u64_a: value,
            i64_a: pow10,
            flag_a: true,
            ..CVxArgs::default()
        };
        vx_op(VXO_NUMERIC_CONST, &mut mul)?;
        if mul.flag_b {
            return self.numeric_datum(value, false);
        }
        let n = self.alloc_node(SVX_CONST, sift_agg_vexpr::vexpr_plan::SVEC_NUM64)?;
        // SAFETY: `n` is freshly allocated.
        let nr = unsafe { &mut *n };
        nr.i64_val = mul.i64_a;
        nr.scale = scale as i16;
        Ok(n)
    }

    fn const_node(
        &mut self,
        typid: u32,
        typmod: i32,
        value: u64,
        isnull: bool,
    ) -> Result<*mut CSiftVexprNode, SiftError> {
        if typid == PG_BOOLOID {
            let n = self.alloc_node(SVX_BOOL_CONST, SVEC_BOOL)?;
            // SAFETY: `n` is freshly allocated.
            let nr = unsafe { &mut *n };
            nr.aux = i32::from(isnull);
            nr.flag = !isnull && value != 0;
            return Ok(n);
        }
        if typid == PG_NUMERICOID {
            return self.numeric_const(value, isnull, typmod);
        }
        if typid == PG_TEXTOID || typid == PG_VARCHAROID {
            if isnull {
                return self.alloc_node(SVX_NULL, SVEC_STRVIEW);
            }
            let n = self.alloc_node(SVX_CONST, SVEC_STRVIEW)?;
            let sv = str_const_datum(self.keep, value)?;
            // SAFETY: `n` is freshly allocated.
            unsafe { (*n).ext = sv.cast() };
            return Ok(n);
        }
        let Some((vtype, _, _)) = agg_vec_type_decode(typid, -1) else {
            return Ok(ptr::null_mut());
        };
        if isnull {
            return self.alloc_node(SVX_NULL, vtype);
        }
        let n = self.alloc_node(SVX_CONST, vtype)?;
        let (is_f64, iv, fv) = decode_const_datum(typid, value);
        // SAFETY: `n` is freshly allocated.
        let nr = unsafe { &mut *n };
        if is_f64 {
            nr.f64_val = fv;
        } else {
            nr.i64_val = iv;
        }
        Ok(n)
    }

    fn param_node(
        &mut self,
        p: *const c_void,
        info: &CVxArgs,
    ) -> Result<*mut CSiftVexprNode, SiftError> {
        let mut a = CVxArgs {
            ptr_a: p.cast_mut(),
            ptr_b: self.params,
            // SAFETY: `self.input` is valid.
            ptr_c: unsafe { (*self.input).estate },
            ..CVxArgs::default()
        };
        vx_op(VXO_PARAM_EVAL, &mut a)?;
        if !a.flag_a {
            return Ok(ptr::null_mut());
        }
        if info.u32_b == PG_NUMERICOID {
            self.numeric_datum(a.u64_a, a.flag_b)
        } else {
            self.const_node(info.u32_a, info.i32_b, a.u64_a, a.flag_b)
        }
    }

    fn var_node(&mut self, info: &CVxArgs) -> Result<*mut CSiftVexprNode, SiftError> {
        let varno = info.u32_c;
        let varlevelsup = info.u32_d;
        let varattno = info.i32_c as i16;
        if varno != self.relid || varlevelsup != 0 || varattno <= 0 {
            return Ok(ptr::null_mut());
        }
        if info.u32_a == PG_BOOLOID {
            return self.mask_node(varattno, ptr::null());
        }
        let base_oid = info.u32_b;
        let typmod = info.i32_b;
        let mut slot = if let Some((vtype, prec, scale)) = agg_vec_type_decode(base_oid, typmod) {
            input_add_inner(
                self.input,
                varattno,
                CSiftAggInCol {
                    typid: base_oid,
                    r#type: vtype,
                    prec: prec as u8,
                    scale,
                    ..CSiftAggInCol::default()
                },
                agg_class_of(base_oid),
            )?
        } else {
            -1
        };
        if slot < 0 && (base_oid == PG_TEXTOID || base_oid == PG_VARCHAROID) {
            slot = input_add_inner(
                self.input,
                varattno,
                CSiftAggInCol {
                    typid: base_oid,
                    r#type: SVEC_STRVIEW,
                    ..CSiftAggInCol::default()
                },
                SAGG_C_TEXT,
            )?;
        }
        if slot < 0 && (base_oid == PG_NUMERICOID || base_oid == PG_JSONBOID) {
            if let Some((vtype, prec, scale, cls)) = plan_value_vec(base_oid, typmod) {
                slot = input_add_inner(
                    self.input,
                    varattno,
                    CSiftAggInCol {
                        typid: base_oid,
                        r#type: vtype,
                        prec: prec as u8,
                        scale,
                        ..CSiftAggInCol::default()
                    },
                    cls,
                )?;
            }
            if slot < 0 {
                slot = input_add_inner(
                    self.input,
                    varattno,
                    CSiftAggInCol {
                        typid: base_oid,
                        r#type: SVEC_DATUM,
                        scale: SIFT_AGG_SCALE_DATUM,
                        ..CSiftAggInCol::default()
                    },
                    SAGG_C_DATUM,
                )?;
            }
        }
        if slot < 0 {
            return Ok(ptr::null_mut());
        }
        // SAFETY: `slot` is a valid index in `self.input.col`.
        let col = unsafe { (*self.input).col[slot as usize] };
        let n = self.alloc_node(SVX_COL, col.r#type)?;
        // SAFETY: `n` is freshly allocated.
        let nr = unsafe { &mut *n };
        nr.aux = slot;
        nr.scale = col.scale;
        nr.prec = col.prec;
        Ok(n)
    }

    pub(crate) fn jsonb_exists_node(
        &mut self,
        args: *const c_void,
        nargs: c_int,
    ) -> Result<*mut CSiftVexprNode, SiftError> {
        if nargs != 2 {
            return Ok(ptr::null_mut());
        }
        let doc = self.list_nth(args, 0)?;
        let key_node = self.list_nth(args, 1)?;
        let mut dinfo = CVxArgs {
            ptr_a: doc.cast_mut(),
            ..CVxArgs::default()
        };
        vx_op(VXO_INSPECT, &mut dinfo)?;
        if dinfo.i32_a != VX_TAG_VAR
            || dinfo.u32_a != PG_JSONBOID
            || dinfo.u32_c != self.relid
            || dinfo.u32_d != 0
            || dinfo.i32_c <= 0
        {
            return Ok(ptr::null_mut());
        }
        let mut tk = CVxArgs {
            ptr_a: key_node.cast_mut(),
            ..CVxArgs::default()
        };
        vx_op(VXO_TEXT_CONST, &mut tk)?;
        if !tk.flag_a {
            return Ok(ptr::null_mut());
        }
        self.mask_node(dinfo.i32_c as i16, tk.str_a)
    }

    pub(crate) fn conv(&mut self, e: *const c_void) -> Result<*mut CSiftVexprNode, SiftError> {
        if e.is_null() {
            return Ok(ptr::null_mut());
        }
        let mut info = CVxArgs {
            ptr_a: e.cast_mut(),
            ..CVxArgs::default()
        };
        vx_op(VXO_INSPECT, &mut info)?;
        match info.i32_a {
            VX_TAG_RESTRICTINFO => self.conv(info.ptr_b),
            VX_TAG_VAR => self.var_node(&info),
            VX_TAG_CONST => self.const_node(info.u32_a, info.i32_b, info.u64_a, info.flag_a),
            VX_TAG_PARAM => self.param_node(e, &info),
            VX_TAG_RELABEL => {
                if domain_of(info.u32_a) == domain_of(info.u32_b) {
                    self.conv(info.ptr_b)
                } else {
                    Ok(ptr::null_mut())
                }
            }
            VX_TAG_CASETEST => Ok(self.case_arg),
            VX_TAG_OP => self.op_node(e, &info, false),
            VX_TAG_DISTINCT => self.op_node(e, &info, true),
            VX_TAG_ANY => self.any_node(e, &info),
            VX_TAG_FUNC => self.func_node(e, &info),
            VX_TAG_BOOL => {
                let mut acc: *mut CSiftVexprNode = ptr::null_mut();
                for i in 0..info.i32_b {
                    let arg = self.list_nth(info.ptr_b, i)?;
                    let x = self.conv(arg)?;
                    if !Self::is_bool(x) {
                        return Ok(ptr::null_mut());
                    }
                    if info.u32_a == 2 {
                        return self.node_args(SVX_NOT, SVEC_BOOL, &[x]);
                    }
                    acc = if acc.is_null() {
                        x
                    } else {
                        self.node_args2(
                            if info.u32_a == 0 { SVX_AND } else { SVX_OR },
                            SVEC_BOOL,
                            acc,
                            x,
                        )?
                    };
                    if acc.is_null() {
                        return Ok(ptr::null_mut());
                    }
                }
                Ok(acc)
            }
            VX_TAG_NULLTEST => {
                if info.flag_a {
                    return Ok(ptr::null_mut());
                }
                let a = self.conv(info.ptr_b)?;
                if a.is_null() {
                    return Ok(ptr::null_mut());
                }
                self.node_args(
                    if info.flag_b {
                        SVX_IS_NULL
                    } else {
                        SVX_IS_NOT_NULL
                    },
                    SVEC_BOOL,
                    &[a],
                )
            }
            VX_TAG_CASE => {
                let nwhens = info.i32_b;
                let max_args = self.limit_args()?;
                let arg = if info.ptr_c.is_null() {
                    ptr::null_mut()
                } else {
                    self.conv(info.ptr_c)?
                };
                if (!info.ptr_c.is_null() && arg.is_null()) || (2 * nwhens + 1) as usize > max_args
                {
                    return Ok(ptr::null_mut());
                }
                let outer = self.case_arg;
                let mut args = Vec::with_capacity((2 * nwhens + 1) as usize);
                for i in 0..nwhens {
                    let mut cw = CVxArgs {
                        ptr_a: info.ptr_b,
                        i32_a: i,
                        ..CVxArgs::default()
                    };
                    vx_op(VXO_CASE_WHEN_NTH, &mut cw)?;
                    self.case_arg = arg;
                    let cond = self.conv(cw.ptr_b)?;
                    self.case_arg = outer;
                    let res = self.conv(cw.ptr_c)?;
                    if !Self::is_bool(cond) {
                        return Ok(ptr::null_mut());
                    }
                    args.push(cond);
                    args.push(res);
                }
                if !info.ptr_d.is_null() {
                    args.push(self.conv(info.ptr_d)?);
                }
                let rty = if args.len() > 1 && !args[1].is_null() {
                    // SAFETY: `args[1]` is non-null.
                    unsafe { (*args[1]).r#type }
                } else {
                    SVEC_I64
                };
                let r = self.node_args(SVX_CASE, rty, &args)?;
                if !r.is_null() {
                    // SAFETY: `r` is freshly allocated.
                    let rr = unsafe { &mut *r };
                    rr.aux = nwhens;
                    rr.flag = !info.ptr_d.is_null();
                }
                Ok(r)
            }
            VX_TAG_COALESCE => {
                let n = info.i32_b;
                if n < 2 || (n as usize) > self.limit_args()? {
                    return Ok(ptr::null_mut());
                }
                let mut args = Vec::with_capacity(n as usize);
                for i in 0..n {
                    let a = self.list_nth(info.ptr_b, i)?;
                    args.push(self.conv(a)?);
                }
                let rty = if !args[0].is_null() {
                    // SAFETY: `args[0]` is non-null.
                    unsafe { (*args[0]).r#type }
                } else {
                    SVEC_I64
                };
                self.node_args(SVX_COALESCE, rty, &args)
            }
            _ => Ok(ptr::null_mut()),
        }
    }

    fn finish(self, root: *mut CSiftVexprNode, require_bool: bool) -> Result<bool, SiftError> {
        let ok = finish_vexpr_out(
            self.out,
            root.cast_const(),
            self.zone,
            self.has_insets,
            require_bool,
        );
        // SAFETY: `self.cxt` is a live scratch PG MemoryContext owned by `self`.
        unsafe { sift_r3_mcxt_delete(self.cxt) };
        Ok(ok)
    }
}

fn start_ctx(
    keep: *mut HostMemCtx,
    relid: u32,
    params: *mut c_void,
    input: *mut CSiftAggInput,
    out: *mut c_void,
) -> Result<ConvCtx, SiftError> {
    // SAFETY: zero-initializes `SiftAggVexpr` output buffer.
    unsafe { ptr::write_bytes(out.cast::<CSiftAggVexprFull>(), 0, 1) };
    let mut cxt: *mut HostMemCtx = ptr::null_mut();
    host_try(|eb| {
        // SAFETY: creates small AllocSet child of `CurrentMemoryContext` under `SIFT_HOST_TRY`.
        unsafe {
            sift_host_pg_mcxt_create_small(
                ptr::null_mut(),
                c"sift agg vexpr nodes".as_ptr(),
                &mut cxt,
                eb,
            )
        }
    })?;
    Ok(ConvCtx {
        cxt,
        keep,
        relid,
        params,
        input,
        case_arg: ptr::null_mut(),
        zone: ptr::null_mut(),
        out,
        has_insets: false,
    })
}

pub(crate) fn compile_single(
    keep: *mut HostMemCtx,
    expr: *const c_void,
    relid: u32,
    params: *mut c_void,
    input: *mut CSiftAggInput,
    out: *mut c_void,
) -> Result<bool, SiftError> {
    let mut ctx = start_ctx(keep, relid, params, input, out)?;
    let root = match ctx.conv(expr) {
        Ok(r) => r,
        Err(e) => {
            // SAFETY: `ctx.cxt` is a live scratch PG MemoryContext owned by `ctx`.
            unsafe { sift_r3_mcxt_delete(ctx.cxt) };
            return Err(e);
        }
    };
    ctx.finish(root, false)
}

pub(crate) fn compile_quals(
    keep: *mut HostMemCtx,
    clauses: *const c_void,
    nclauses: c_int,
    relid: u32,
    params: *mut c_void,
    input: *mut CSiftAggInput,
    out: *mut c_void,
) -> Result<bool, SiftError> {
    let mut ctx = start_ctx(keep, relid, params, input, out)?;
    let mut root: *mut CSiftVexprNode = ptr::null_mut();
    let loop_res = (|| -> Result<Option<bool>, SiftError> {
        for i in 0..nclauses {
            let clause = ctx.list_nth(clauses, i)?;
            let mut qp = CVxArgs {
                ptr_a: keep.cast(),
                ptr_b: clause.cast_mut(),
                ptr_c: params,
                ptr_d: out,
                u32_a: relid,
                u64_a: input as usize as u64,
                ..CVxArgs::default()
            };
            vx_op(VXO_QUAL_PREPASS, &mut qp)?;
            if qp.flag_a {
                ctx.has_insets = true;
                continue;
            }
            let x = ctx.conv(clause)?;
            if !ConvCtx::is_bool(x) {
                ctx.has_insets = false;
                return Ok(Some(false));
            }
            if root.is_null() {
                root = x;
            } else {
                root = ctx.node_args2(SVX_AND, SVEC_BOOL, root, x)?;
                if !root.is_null() {
                    // SAFETY: `root` is freshly allocated.
                    unsafe { (*root).flag = true };
                }
            }
        }
        Ok(None)
    })();
    match loop_res {
        Err(e) => {
            // SAFETY: `ctx.cxt` is a live scratch PG MemoryContext owned by `ctx`.
            unsafe { sift_r3_mcxt_delete(ctx.cxt) };
            Err(e)
        }
        Ok(Some(false)) => ctx.finish(ptr::null_mut(), true),
        Ok(_) => {
            if root.is_null() && nclauses == 0 {
                // SAFETY: `ctx.cxt` is a live scratch PG MemoryContext owned by `ctx`.
                unsafe { sift_r3_mcxt_delete(ctx.cxt) };
                return Ok(true);
            }
            ctx.finish(root, true)
        }
    }
}
