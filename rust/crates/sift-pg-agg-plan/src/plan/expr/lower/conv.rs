use super::string_lowering::{CSiftAggVexprFull, finish_vexpr_out, host_alloc_in, str_const_datum};
use super::{
    CSiftAggInCol, CSiftAggInMask, CSiftAggInput, PG_BOOLOID, PG_JSONBOID, PG_NUMERICOID, PG_TEXTOID, PG_VARCHAROID,
    SIFT_AGG_MAX_MASKS, VxInspect, cstr_opt, input_add_inner, vx_case_when_nth, vx_input_holds, vx_inspect,
    vx_numeric_copy, vx_numeric_scale, vx_param_eval, vx_qual_prepass, vx_text_const,
};
use crate::c::sift_host_limit_get;
use crate::plan::consts::{SVX_CONST, SVX_NULL};
use core::ffi::{CStr, c_char, c_int};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_agg_vexpr::agg_root::agg_vec_type_decode;
use sift_agg_vexpr::vexpr_plan::{
    SAGG_C_BOOL, SAGG_C_DATUM, SAGG_C_NONE, SAGG_C_TEXT, SIFT_AGG_SCALE_DATUM, SVEC_BOOL, SVEC_DATUM, SVEC_I64,
    SVEC_STRVIEW, agg_class_of, decode_const_datum, domain_of, input_col, plan_value_vec, pow10_for_scale,
};
use sift_host::SiftError;
use sift_pg_agg_abi::core_vexpr::{CSiftVexprNode, SIFT_VEXPR_MAX_ARGS};
use sift_pg_agg_abi::externs::sift_r3_mcxt_delete;
use sift_pg_agg_exec::consts::{
    SVX_AND, SVX_BOOL_CONST, SVX_CASE, SVX_COALESCE, SVX_COL, SVX_IS_NOT_NULL, SVX_IS_NULL, SVX_MASK_IN, SVX_NOT,
    SVX_OR,
};
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_sys::pg::Node;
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
#[derive(Debug)]
pub struct ConvCtx<'a> {
    pub cxt: PgRef<'a, HostMemCtx>,
    pub keep: PgRef<'a, HostMemCtx>,
    pub relid: u32,
    pub params: Option<PgRef<'a, sift_abi::PgNode>>,
    pub input: &'a mut CSiftAggInput,
    pub case_arg: *mut CSiftVexprNode,
    pub zone: *mut sift_abi::PgNode,
    pub out: &'a mut CSiftAggVexprFull,
    pub has_insets: bool,
}
impl<'a> ConvCtx<'a> {
    pub fn alloc_node(&mut self, kind: u32, vtype: u32) -> Result<*mut CSiftVexprNode, SiftError> {
        let n = host_alloc_in(self.cxt, size_of::<CSiftVexprNode>(), 0, true)?.cast::<CSiftVexprNode>();
        // SAFETY: `n` was freshly allocated in `self.cxt`.
        let nr = unsafe { &mut *n };
        nr.kind = kind;
        nr.r#type = vtype;
        Ok(n)
    }
    fn limit_args(&mut self) -> Result<usize, SiftError> {
        // SAFETY: reads a host integer limit.
        let lim = unsafe { sift_host_limit_get(c"vexpr_args".as_ptr(), SIFT_VEXPR_MAX_ARGS as i64) };
        Ok((lim.max(0) as usize).min(SIFT_VEXPR_MAX_ARGS))
    }
    pub fn node_args(
        &mut self,
        kind: u32,
        vtype: u32,
        args: &[*mut CSiftVexprNode],
    ) -> Result<*mut CSiftVexprNode, SiftError> {
        if args.len() > self.limit_args()? || args.iter().any(|p| p.is_null()) {
            return Ok(ptr::null_mut());
        }
        let n = self.alloc_node(kind, vtype)?;
        // SAFETY: `n` was freshly allocated by `alloc_node`.
        let nr = unsafe { &mut *n };
        for (i, &arg) in args.iter().enumerate() {
            nr.args[i] = arg.cast_const();
        }
        nr.nargs = args.len() as u16;
        Ok(n)
    }
    pub fn node_args2(
        &mut self,
        kind: u32,
        vtype: u32,
        a: *mut CSiftVexprNode,
        b: *mut CSiftVexprNode,
    ) -> Result<*mut CSiftVexprNode, SiftError> {
        self.node_args(kind, vtype, &[a, b])
    }
    #[inline]
    pub fn is_bool(n: Option<&CSiftVexprNode>) -> bool {
        n.is_some_and(|node| node.r#type == SVEC_BOOL)
    }
    fn mask_node(&mut self, attno: i16, key: Option<&CStr>) -> Result<*mut CSiftVexprNode, SiftError> {
        let i = input_col(self.input.is_table, self.input.nkeys, &self.input.keys, attno);
        if i < 0 {
            return Ok(ptr::null_mut());
        }
        let cls = if key.is_none() { SAGG_C_BOOL } else { SAGG_C_NONE };
        if !vx_input_holds(self.input, i + 1, cls)? {
            return Ok(ptr::null_mut());
        }
        // SAFETY: mask keys and allocated nodes live in `self.keep`/`self.cxt`.
        unsafe {
            let key_s = key.and_then(|s| s.to_str().ok());
            let nmasks = (self.input.nmasks.max(0) as usize).min(SIFT_AGG_MAX_MASKS);
            let mut m = nmasks;
            for (idx, entry) in self.input.mask.iter().enumerate().take(nmasks) {
                if entry.attno == (i + 1) as i16 && cstr_opt(entry.key) == key_s {
                    m = idx;
                    break;
                }
            }
            if m == nmasks {
                if m == SIFT_AGG_MAX_MASKS {
                    return Ok(ptr::null_mut());
                }
                let dup = match key {
                    None => ptr::null_mut(),
                    Some(cs) => {
                        let bytes = cs.to_bytes_with_nul();
                        let dst = host_alloc_in(self.keep, bytes.len(), 0, false)?;
                        sift_pg_base::guard::copy_opt(bytes.as_ptr(), dst, bytes.len());
                        dst.cast::<c_char>()
                    }
                };
                self.input.mask[m] = CSiftAggInMask { attno: (i + 1) as i16, key: dup };
                self.input.nmasks += 1;
            }
            let n = self.alloc_node(SVX_MASK_IN, SVEC_BOOL)?;
            (*n).aux = m as i32;
            Ok(n)
        }
    }
    pub fn numeric_datum(&mut self, value: u64, isnull: bool) -> Result<*mut CSiftVexprNode, SiftError> {
        let n = self.alloc_node(if isnull { SVX_NULL } else { SVX_CONST }, SVEC_DATUM)?;
        if !isnull {
            let copied = vx_numeric_copy(self.keep, value)?;
            // SAFETY: `n` was freshly allocated by `alloc_node`.
            unsafe { (*n).value = copied as usize };
        }
        Ok(n)
    }
    fn numeric_const(&mut self, value: u64, isnull: bool, typmod: i32) -> Result<*mut CSiftVexprNode, SiftError> {
        if isnull {
            let Some((vtype, _, scale)) = agg_vec_type_decode(PG_NUMERICOID, typmod) else {
                return self.numeric_datum(value, true);
            };
            let n = self.alloc_node(SVX_NULL, vtype)?;
            // SAFETY: `n` was freshly allocated by `alloc_node`.
            unsafe { (*n).scale = scale };
            return Ok(n);
        }
        let (special, _, scale, _) = vx_numeric_scale(value, false, 0)?;
        if special {
            return self.numeric_datum(value, false);
        }
        let Some(pow10) = pow10_for_scale(scale) else {
            return self.numeric_datum(value, false);
        };
        let (_, failed, _, scaled) = vx_numeric_scale(value, true, pow10)?;
        if failed {
            return self.numeric_datum(value, false);
        }
        let n = self.alloc_node(SVX_CONST, sift_agg_vexpr::vexpr_plan::SVEC_NUM64)?;
        // SAFETY: `n` was freshly allocated by `alloc_node`.
        let nr = unsafe { &mut *n };
        nr.i64_val = scaled;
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
        // SAFETY: nodes allocated via `self.alloc_node` are live in `self.cxt`.
        unsafe {
            if typid == PG_BOOLOID {
                let n = self.alloc_node(SVX_BOOL_CONST, SVEC_BOOL)?;
                let nr = &mut *n;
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
                (*n).ext = sv.cast();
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
            let nr = &mut *n;
            if is_f64 {
                nr.f64_val = fv;
            } else {
                nr.i64_val = iv;
            }
            Ok(n)
        }
    }
    fn param_node(
        &mut self,
        p: PgRef<'_, sift_abi::PgNode>,
        info: &VxInspect,
    ) -> Result<*mut CSiftVexprNode, SiftError> {
        // SAFETY: `self.input.estate` is null or a live `EState`.
        let estate = unsafe { PgRef::from_raw(self.input.estate.cast()) };
        let (found, isnull, val) = vx_param_eval(p, self.params, estate)?;
        if !found {
            return Ok(ptr::null_mut());
        }
        if info.base == PG_NUMERICOID {
            self.numeric_datum(val, isnull)
        } else {
            self.const_node(info.typid, info.detail, val, isnull)
        }
    }
    fn var_node(&mut self, info: &VxInspect) -> Result<*mut CSiftVexprNode, SiftError> {
        let varno = info.result;
        let varlevelsup = info.coll;
        let varattno = info.att as i16;
        if varno != self.relid || varlevelsup != 0 || varattno <= 0 {
            return Ok(ptr::null_mut());
        }
        if info.typid == PG_BOOLOID {
            return self.mask_node(varattno, None);
        }
        let base_oid = info.base;
        let typmod = info.detail;
        let mut slot = if let Some((vtype, prec, scale)) = agg_vec_type_decode(base_oid, typmod) {
            input_add_inner(
                self.input,
                varattno,
                CSiftAggInCol { typid: base_oid, r#type: vtype, prec: prec as u8, scale, ..CSiftAggInCol::default() },
                agg_class_of(base_oid),
            )?
        } else {
            -1
        };
        if slot < 0 && (base_oid == PG_TEXTOID || base_oid == PG_VARCHAROID) {
            slot = input_add_inner(
                self.input,
                varattno,
                CSiftAggInCol { typid: base_oid, r#type: SVEC_STRVIEW, ..CSiftAggInCol::default() },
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
        let col = self.input.col[slot as usize];
        let n = self.alloc_node(SVX_COL, col.r#type)?;
        // SAFETY: `n` was freshly allocated by `alloc_node`.
        let nr = unsafe { &mut *n };
        nr.aux = slot;
        nr.scale = col.scale;
        nr.prec = col.prec;
        Ok(n)
    }
    pub fn jsonb_exists_node(
        &mut self,
        args: PgListRef<'_, sift_abi::PgNode>,
        nargs: c_int,
    ) -> Result<*mut CSiftVexprNode, SiftError> {
        if nargs != 2 {
            return Ok(ptr::null_mut());
        }
        let (Some(doc), Some(key_node)) = (args.get(0), args.get(1)) else {
            return Ok(ptr::null_mut());
        };
        let dinfo = vx_inspect(doc)?;
        if dinfo.kind != VX_TAG_VAR
            || dinfo.typid != PG_JSONBOID
            || dinfo.result != self.relid
            || dinfo.coll != 0
            || dinfo.att <= 0
        {
            return Ok(ptr::null_mut());
        }
        let Some(tk) = vx_text_const(key_node)? else {
            return Ok(ptr::null_mut());
        };
        self.mask_node(dinfo.att as i16, Some(tk))
    }
    pub fn conv(&mut self, e: Option<PgRef<'_, sift_abi::PgNode>>) -> Result<*mut CSiftVexprNode, SiftError> {
        let Some(e_ref) = e else {
            return Ok(ptr::null_mut());
        };
        let info = vx_inspect(e_ref)?;
        // SAFETY: child AST pointers come from live `e_ref` and newly allocated nodes live in `self.cxt`.
        unsafe {
            match info.kind {
                VX_TAG_RESTRICTINFO => self.conv(PgRef::from_raw(info.args)),
                VX_TAG_VAR => self.var_node(&info),
                VX_TAG_CONST => self.const_node(info.typid, info.detail, info.value, info.flag),
                VX_TAG_PARAM => self.param_node(e_ref, &info),
                VX_TAG_RELABEL => {
                    if domain_of(info.typid) == domain_of(info.base) {
                        self.conv(PgRef::from_raw(info.args))
                    } else {
                        Ok(ptr::null_mut())
                    }
                }
                VX_TAG_CASETEST => Ok(self.case_arg),
                VX_TAG_OP => self.op_node(e_ref, &info, false),
                VX_TAG_DISTINCT => self.op_node(e_ref, &info, true),
                VX_TAG_ANY => self.any_node(e_ref, &info),
                VX_TAG_FUNC => self.func_node(e_ref, &info),
                VX_TAG_BOOL => {
                    let args_l = PgListRef::<sift_abi::PgNode>::from_raw(info.args.cast());
                    let mut acc: *mut CSiftVexprNode = ptr::null_mut();
                    for i in 0..info.detail.max(0) {
                        let x = self.conv(args_l.get(i as usize))?;
                        if !Self::is_bool(x.as_ref()) {
                            return Ok(ptr::null_mut());
                        }
                        if info.typid == 2 {
                            return self.node_args(SVX_NOT, SVEC_BOOL, &[x]);
                        }
                        acc = if acc.is_null() {
                            x
                        } else {
                            self.node_args2(if info.typid == 0 { SVX_AND } else { SVX_OR }, SVEC_BOOL, acc, x)?
                        };
                        if acc.is_null() {
                            return Ok(ptr::null_mut());
                        }
                    }
                    Ok(acc)
                }
                VX_TAG_NULLTEST => {
                    if info.flag {
                        return Ok(ptr::null_mut());
                    }
                    let a = self.conv(PgRef::from_raw(info.args))?;
                    if a.is_null() {
                        return Ok(ptr::null_mut());
                    }
                    self.node_args(if info.catalog { SVX_IS_NULL } else { SVX_IS_NOT_NULL }, SVEC_BOOL, &[a])
                }
                VX_TAG_CASE => {
                    let nwhens = info.detail;
                    let max_args = self.limit_args()?;
                    let arg = if info.arg.is_null() { ptr::null_mut() } else { self.conv(PgRef::from_raw(info.arg))? };
                    if (!info.arg.is_null() && arg.is_null()) || (2 * nwhens + 1) as usize > max_args {
                        return Ok(ptr::null_mut());
                    }
                    let Some(when_list) = PgRef::from_raw(info.args) else {
                        return Ok(ptr::null_mut());
                    };
                    let outer = self.case_arg;
                    let mut args = Vec::with_capacity((2 * nwhens + 1) as usize);
                    for i in 0..nwhens {
                        let (wcond, wres) = vx_case_when_nth(when_list, i)?;
                        self.case_arg = arg;
                        let cond = self.conv(wcond)?;
                        self.case_arg = outer;
                        let res = self.conv(wres)?;
                        if !Self::is_bool(cond.as_ref()) {
                            return Ok(ptr::null_mut());
                        }
                        args.push(cond);
                        args.push(res);
                    }
                    if !info.fallback.is_null() {
                        args.push(self.conv(PgRef::from_raw(info.fallback))?);
                    }
                    let rty = if args.len() > 1 && !args[1].is_null() { (*args[1]).r#type } else { SVEC_I64 };
                    let r = self.node_args(SVX_CASE, rty, &args)?;
                    if let Some(rr) = r.as_mut() {
                        rr.aux = nwhens;
                        rr.flag = !info.fallback.is_null();
                    }
                    Ok(r)
                }
                VX_TAG_COALESCE => {
                    let n = info.detail;
                    if n < 2 || (n as usize) > self.limit_args()? {
                        return Ok(ptr::null_mut());
                    }
                    let args_l = PgListRef::<sift_abi::PgNode>::from_raw(info.args.cast());
                    let mut args = Vec::with_capacity(n as usize);
                    for i in 0..n {
                        args.push(self.conv(args_l.get(i as usize))?);
                    }
                    let rty = if !args[0].is_null() { (*args[0]).r#type } else { SVEC_I64 };
                    self.node_args(SVX_COALESCE, rty, &args)
                }
                _ => Ok(ptr::null_mut()),
            }
        }
    }
    fn finish(self, root: Option<&CSiftVexprNode>, require_bool: bool) -> Result<bool, SiftError> {
        let ok = finish_vexpr_out(self.out, root, self.zone, self.has_insets, require_bool);
        // SAFETY: `self.cxt` was created in `start_ctx` and is no longer referenced after `finish_vexpr_out`.
        unsafe { sift_r3_mcxt_delete(self.cxt.as_ptr()) };
        Ok(ok)
    }
}
fn start_ctx<'a>(
    keep: PgRef<'a, HostMemCtx>,
    relid: u32,
    params: Option<PgRef<'a, sift_abi::PgNode>>,
    input: &'a mut CSiftAggInput,
    out: &'a mut CSiftAggVexprFull,
) -> Result<ConvCtx<'a>, SiftError> {
    // SAFETY: `out` is valid for zeroing and `mcxt_create_small` returns a new PG memory context.
    let cxt = unsafe {
        sift_pg_base::guard::opt_slice_mut(
            (out as *mut CSiftAggVexprFull).cast::<u8>(),
            size_of::<CSiftAggVexprFull>(),
        )
        .fill(0);
        let cxt_p = sift_pg_base::pg::mcxt::mcxt_create_small(ptr::null_mut(), c"sift agg vexpr nodes")?;
        PgRef::from_raw(cxt_p).ok_or_else(|| SiftError::invariant("null vexpr temp context"))?
    };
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
pub fn compile_single(
    keep: PgRef<'_, HostMemCtx>,
    expr: Option<PgRef<'_, sift_abi::PgNode>>,
    relid: u32,
    params: Option<PgRef<'_, sift_abi::PgNode>>,
    input: &mut CSiftAggInput,
    out: &mut CSiftAggVexprFull,
) -> Result<bool, SiftError> {
    let mut ctx = start_ctx(keep, relid, params, input, out)?;
    // SAFETY: `root` lives in `ctx.cxt` until `finish` or `sift_r3_mcxt_delete` frees `ctx.cxt`.
    unsafe {
        match ctx.conv(expr) {
            Ok(root) => ctx.finish(root.as_ref(), false),
            Err(e) => {
                sift_r3_mcxt_delete(ctx.cxt.as_ptr());
                Err(e)
            }
        }
    }
}
pub fn compile_quals(
    keep: PgRef<'_, HostMemCtx>,
    clauses: PgListRef<'_, Node>,
    nclauses: c_int,
    relid: u32,
    params: Option<PgRef<'_, sift_abi::PgNode>>,
    input: &mut CSiftAggInput,
    out: &mut CSiftAggVexprFull,
) -> Result<bool, SiftError> {
    // SAFETY: `clauses` holds live PG nodes and `ctx.cxt` is owned until deleted below.
    unsafe {
        let mut ctx = start_ctx(keep, relid, params, input, out)?;
        let mut root: *mut CSiftVexprNode = ptr::null_mut();
        let loop_res = (|| -> Result<Option<bool>, SiftError> {
            for clause in clauses.iter().take(nclauses.max(0) as usize).flatten() {
                let Some(cl_ref) = PgRef::from_raw(clause.as_ptr().cast()) else {
                    continue;
                };
                if vx_qual_prepass(keep, cl_ref, params, ctx.out, relid, ctx.input)? {
                    ctx.has_insets = true;
                    continue;
                }
                let x = ctx.conv(Some(cl_ref))?;
                if !ConvCtx::is_bool(x.as_ref()) {
                    ctx.has_insets = false;
                    return Ok(Some(false));
                }
                if root.is_null() {
                    root = x;
                } else {
                    root = ctx.node_args2(SVX_AND, SVEC_BOOL, root, x)?;
                    if let Some(rr) = root.as_mut() {
                        rr.flag = true;
                    }
                }
            }
            Ok(None)
        })();
        match loop_res {
            Err(e) => {
                sift_r3_mcxt_delete(ctx.cxt.as_ptr());
                Err(e)
            }
            Ok(Some(false)) => ctx.finish(None, true),
            Ok(_) => {
                if root.is_null() && nclauses == 0 {
                    sift_r3_mcxt_delete(ctx.cxt.as_ptr());
                    return Ok(true);
                }
                ctx.finish(root.as_ref(), true)
            }
        }
    }
}
