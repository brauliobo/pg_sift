use super::string_lowering::{CSiftAggVexprFull, finish_vexpr_out, str_const_datum};
use super::{
    CSiftAggInCol, CSiftAggInMask, CSiftAggInput, PG_BOOLOID, PG_JSONBOID, PG_NUMERICOID, PG_TEXTOID, PG_VARCHAROID,
    SIFT_AGG_MAX_MASKS, VxInspect, input_add_inner, vx_case_when_nth, vx_input_holds, vx_inspect, vx_numeric_copy,
    vx_numeric_scale, vx_param_eval, vx_qual_prepass, vx_text_const,
};
use crate::c::limit_of;
use crate::plan::consts::{SVX_CONST, SVX_NULL};
use core::ffi::{CStr, c_char, c_int};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, PgNode};
use sift_agg_vexpr::agg_root::agg_vec_type_decode;
use sift_agg_vexpr::vexpr_plan::{
    SAGG_C_BOOL, SAGG_C_DATUM, SAGG_C_NONE, SAGG_C_TEXT, SIFT_AGG_SCALE_DATUM, SVEC_BOOL, SVEC_DATUM, SVEC_I64,
    SVEC_STRVIEW, agg_class_of, decode_const_datum, domain_of, input_col, plan_value_vec, pow10_for_scale,
};
use sift_host::SiftError;
use sift_pg_agg_abi::core_vexpr::{CSiftVexprNode, SIFT_VEXPR_MAX_ARGS};
use sift_pg_agg_exec::consts::{
    SVX_AND, SVX_BOOL_CONST, SVX_CASE, SVX_COALESCE, SVX_COL, SVX_IS_NOT_NULL, SVX_IS_NULL, SVX_MASK_IN, SVX_NOT,
    SVX_OR,
};
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::{McxtOps, McxtRef, PgMemCtx};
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
    cxt: McxtRef<'a>,
    pub keep: PgRef<'a, HostMemCtx>,
    pub relid: u32,
    pub params: Option<PgRef<'a, PgNode>>,
    pub input: &'a mut CSiftAggInput,
    case_arg: Option<&'a CSiftVexprNode>,
    pub zone: crate::pg::NodeOpt<'a>,
    pub out: &'a mut CSiftAggVexprFull,
    pub has_insets: bool,
}
impl<'a> ConvCtx<'a> {
    pub fn alloc_node(&mut self, kind: u32, vtype: u32) -> Result<&'a mut CSiftVexprNode, SiftError> {
        let n = self.cxt.zeroed::<CSiftVexprNode>()?.leak();
        n.kind = kind;
        n.r#type = vtype;
        Ok(n)
    }
    fn limit_args(&mut self) -> Result<usize, SiftError> {
        // SAFETY: reads a host integer limit.
        let lim = limit_of(c"vexpr_args", SIFT_VEXPR_MAX_ARGS as i64);
        Ok((lim.max(0) as usize).min(SIFT_VEXPR_MAX_ARGS))
    }
    pub fn node_args(
        &mut self,
        kind: u32,
        vtype: u32,
        args: &[Option<&'a CSiftVexprNode>],
    ) -> Result<Option<&'a mut CSiftVexprNode>, SiftError> {
        if args.len() > self.limit_args()? || args.iter().any(Option::is_none) {
            return Ok(None);
        }
        let n = self.alloc_node(kind, vtype)?;

        for (i, &arg) in args.iter().enumerate() {
            n.args[i] = arg.map_or(ptr::null(), ptr::from_ref);
        }
        n.nargs = args.len() as u16;
        Ok(Some(n))
    }
    pub fn node_args2(
        &mut self,
        kind: u32,
        vtype: u32,
        a: Option<&'a CSiftVexprNode>,
        b: Option<&'a CSiftVexprNode>,
    ) -> Result<Option<&'a mut CSiftVexprNode>, SiftError> {
        self.node_args(kind, vtype, &[a, b])
    }
    #[inline]
    pub fn is_bool(n: Option<&CSiftVexprNode>) -> bool {
        n.is_some_and(|node| node.r#type == SVEC_BOOL)
    }
    fn mask_node(&mut self, attno: i16, key: Option<&CStr>) -> Result<Option<&'a CSiftVexprNode>, SiftError> {
        let i = input_col(self.input.is_table, self.input.nkeys, &self.input.keys, attno);
        if i < 0 {
            return Ok(None);
        }
        let cls = if key.is_none() { SAGG_C_BOOL } else { SAGG_C_NONE };
        if !vx_input_holds(self.input, i + 1, cls)? {
            return Ok(None);
        }
        // SAFETY: mask keys and allocated nodes live in `self.keep`/`self.cxt`.
        unsafe {
            let key_s = key.and_then(|s| s.to_str().ok());
            let nmasks = (self.input.nmasks.max(0) as usize).min(SIFT_AGG_MAX_MASKS);
            let mut m = nmasks;
            for (idx, entry) in self.input.mask.iter().enumerate().take(nmasks) {
                if entry.attno == (i + 1) as i16 && sift_pg_base::guard::opt_cstr(entry.key) == key_s {
                    m = idx;
                    break;
                }
            }
            if m == nmasks {
                if m == SIFT_AGG_MAX_MASKS {
                    return Ok(None);
                }
                let dup = match key {
                    None => ptr::null_mut(),
                    Some(cs) => {
                        let bytes = cs.to_bytes_with_nul();
                        McxtRef::from_raw(self.keep.as_ptr()).alloc_slice(bytes)?.as_mut_ptr().cast::<c_char>()
                    }
                };
                self.input.mask[m] = CSiftAggInMask { attno: (i + 1) as i16, key: dup };
                self.input.nmasks += 1;
            }
            let n = self.alloc_node(SVX_MASK_IN, SVEC_BOOL)?;
            n.aux = m as i32;
            Ok(Some(n))
        }
    }
    pub fn numeric_datum(&mut self, value: u64, isnull: bool) -> Result<Option<&'a CSiftVexprNode>, SiftError> {
        let n = self.alloc_node(if isnull { SVX_NULL } else { SVX_CONST }, SVEC_DATUM)?;
        if !isnull {
            let copied = vx_numeric_copy(self.keep, value)?;
            n.value = copied as usize;
        }
        Ok(Some(n))
    }
    fn numeric_const(
        &mut self,
        value: u64,
        isnull: bool,
        typmod: i32,
    ) -> Result<Option<&'a CSiftVexprNode>, SiftError> {
        if isnull {
            let Some((vtype, _, scale)) = agg_vec_type_decode(PG_NUMERICOID, typmod) else {
                return self.numeric_datum(value, true);
            };
            let n = self.alloc_node(SVX_NULL, vtype)?;
            n.scale = scale;
            return Ok(Some(n));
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

        n.i64_val = scaled;
        n.scale = scale as i16;
        Ok(Some(n))
    }
    fn const_node(
        &mut self,
        typid: u32,
        typmod: i32,
        value: u64,
        isnull: bool,
    ) -> Result<Option<&'a CSiftVexprNode>, SiftError> {
        {
            if typid == PG_BOOLOID {
                let n = self.alloc_node(SVX_BOOL_CONST, SVEC_BOOL)?;

                n.aux = i32::from(isnull);
                n.flag = !isnull && value != 0;
                return Ok(Some(n));
            }
            if typid == PG_NUMERICOID {
                return self.numeric_const(value, isnull, typmod);
            }
            if typid == PG_TEXTOID || typid == PG_VARCHAROID {
                if isnull {
                    return Ok(Some(self.alloc_node(SVX_NULL, SVEC_STRVIEW)?));
                }
                let n = self.alloc_node(SVX_CONST, SVEC_STRVIEW)?;
                let sv = str_const_datum(self.keep, value)?;
                n.ext = ptr::from_ref(sv).cast();
                return Ok(Some(n));
            }
            let Some((vtype, _, _)) = agg_vec_type_decode(typid, -1) else {
                return Ok(None);
            };
            if isnull {
                return Ok(Some(self.alloc_node(SVX_NULL, vtype)?));
            }
            let n = self.alloc_node(SVX_CONST, vtype)?;
            let (is_f64, iv, fv) = decode_const_datum(typid, value);

            if is_f64 {
                n.f64_val = fv;
            } else {
                n.i64_val = iv;
            }
            Ok(Some(n))
        }
    }
    fn param_node(&mut self, p: PgRef<'_, PgNode>, info: &VxInspect) -> Result<Option<&'a CSiftVexprNode>, SiftError> {
        // SAFETY: `self.input.estate` is null or a live `EState`.
        let estate = unsafe { PgRef::from_raw(self.input.estate.cast()) };
        let (found, isnull, val) = vx_param_eval(p, self.params, estate)?;
        if !found {
            return Ok(None);
        }
        if info.base == PG_NUMERICOID {
            self.numeric_datum(val, isnull)
        } else {
            self.const_node(info.typid, info.detail, val, isnull)
        }
    }
    fn var_node(&mut self, info: &VxInspect) -> Result<Option<&'a CSiftVexprNode>, SiftError> {
        let varno = info.result;
        let varlevelsup = info.coll;
        let varattno = info.att as i16;
        if varno != self.relid || varlevelsup != 0 || varattno <= 0 {
            return Ok(None);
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
            return Ok(None);
        }
        let col = self.input.col[slot as usize];
        let n = self.alloc_node(SVX_COL, col.r#type)?;

        n.aux = slot;
        n.scale = col.scale;
        n.prec = col.prec;
        Ok(Some(n))
    }
    pub fn jsonb_exists_node(
        &mut self,
        args: PgListRef<'_, PgNode>,
        nargs: c_int,
    ) -> Result<Option<&'a CSiftVexprNode>, SiftError> {
        if nargs != 2 {
            return Ok(None);
        }
        let (Some(doc), Some(key_node)) = (args.get(0), args.get(1)) else {
            return Ok(None);
        };
        let dinfo = vx_inspect(doc)?;
        if dinfo.kind != VX_TAG_VAR
            || dinfo.typid != PG_JSONBOID
            || dinfo.result != self.relid
            || dinfo.coll != 0
            || dinfo.att <= 0
        {
            return Ok(None);
        }
        let Some(tk) = vx_text_const(key_node)? else {
            return Ok(None);
        };
        self.mask_node(dinfo.att as i16, Some(tk))
    }
    pub fn conv(&mut self, e: Option<PgRef<'_, PgNode>>) -> Result<Option<&'a CSiftVexprNode>, SiftError> {
        let Some(e_ref) = e else {
            return Ok(None);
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
                        Ok(None)
                    }
                }
                VX_TAG_CASETEST => Ok(self.case_arg),
                VX_TAG_OP => self.op_node(e_ref, &info, false),
                VX_TAG_DISTINCT => self.op_node(e_ref, &info, true),
                VX_TAG_ANY => self.any_node(e_ref, &info),
                VX_TAG_FUNC => self.func_node(e_ref, &info),
                VX_TAG_BOOL => {
                    let args_l = PgListRef::<PgNode>::from_raw(info.args.cast());
                    let mut acc: Option<&CSiftVexprNode> = None;
                    for i in 0..info.detail.max(0) {
                        let x = self.conv(args_l.get(i as usize))?;
                        if !Self::is_bool(x) {
                            return Ok(None);
                        }
                        if info.typid == 2 {
                            return Ok(self.node_args(SVX_NOT, SVEC_BOOL, &[x])?.map(|v| &*v));
                        }
                        acc = if acc.is_none() {
                            x
                        } else {
                            self.node_args2(if info.typid == 0 { SVX_AND } else { SVX_OR }, SVEC_BOOL, acc, x)?
                                .map(|v| &*v)
                        };
                        if acc.is_none() {
                            return Ok(None);
                        }
                    }
                    Ok(acc)
                }
                VX_TAG_NULLTEST => {
                    if info.flag {
                        return Ok(None);
                    }
                    let a = self.conv(PgRef::from_raw(info.args))?;
                    if a.is_none() {
                        return Ok(None);
                    }
                    Ok(self
                        .node_args(if info.catalog { SVX_IS_NULL } else { SVX_IS_NOT_NULL }, SVEC_BOOL, &[a])?
                        .map(|v| &*v))
                }
                VX_TAG_CASE => {
                    let nwhens = info.detail;
                    let max_args = self.limit_args()?;
                    let arg = if info.arg.is_null() { None } else { self.conv(PgRef::from_raw(info.arg))? };
                    if (!info.arg.is_null() && arg.is_none()) || (2 * nwhens + 1) as usize > max_args {
                        return Ok(None);
                    }
                    let Some(when_list) = PgRef::from_raw(info.args) else {
                        return Ok(None);
                    };
                    let outer = self.case_arg;
                    let mut args = Vec::with_capacity((2 * nwhens + 1) as usize);
                    for i in 0..nwhens {
                        let (wcond, wres) = vx_case_when_nth(when_list, i)?;
                        self.case_arg = arg;
                        let cond = self.conv(wcond)?;
                        self.case_arg = outer;
                        let res = self.conv(wres)?;
                        if !Self::is_bool(cond) {
                            return Ok(None);
                        }
                        args.push(cond);
                        args.push(res);
                    }
                    if !info.fallback.is_null() {
                        args.push(self.conv(PgRef::from_raw(info.fallback))?);
                    }
                    let rty = args.get(1).copied().flatten().map_or(SVEC_I64, |v| v.r#type);
                    let mut r = self.node_args(SVX_CASE, rty, &args)?;
                    if let Some(rr) = r.as_mut() {
                        rr.aux = nwhens;
                        rr.flag = !info.fallback.is_null();
                    }
                    Ok(r.map(|v| &*v))
                }
                VX_TAG_COALESCE => {
                    let n = info.detail;
                    if n < 2 || (n as usize) > self.limit_args()? {
                        return Ok(None);
                    }
                    let args_l = PgListRef::<PgNode>::from_raw(info.args.cast());
                    let mut args = Vec::with_capacity(n as usize);
                    for i in 0..n {
                        args.push(self.conv(args_l.get(i as usize))?);
                    }
                    let rty = args[0].map_or(SVEC_I64, |v| v.r#type);
                    Ok(self.node_args(SVX_COALESCE, rty, &args)?.map(|v| &*v))
                }
                _ => Ok(None),
            }
        }
    }
    fn finish(self, root: Option<&CSiftVexprNode>, require_bool: bool) -> Result<bool, SiftError> {
        Ok(finish_vexpr_out(self.out, root, self.zone, self.has_insets, require_bool))
    }
}
fn start_ctx<'a>(
    cxt: McxtRef<'a>,
    keep: PgRef<'a, HostMemCtx>,
    relid: u32,
    params: Option<PgRef<'a, PgNode>>,
    input: &'a mut CSiftAggInput,
    out: &'a mut CSiftAggVexprFull,
) -> Result<ConvCtx<'a>, SiftError> {
    // SAFETY: `out` is valid for zeroing and `mcxt_create_small` returns a new PG memory context.
    unsafe {
        sift_pg_base::guard::opt_slice_mut(
            (out as *mut CSiftAggVexprFull).cast::<u8>(),
            size_of::<CSiftAggVexprFull>(),
        )
        .fill(0);
    }
    Ok(ConvCtx { cxt, keep, relid, params, input, case_arg: None, zone: None, out, has_insets: false })
}
pub fn compile_single(
    keep: PgRef<'_, HostMemCtx>,
    expr: Option<PgRef<'_, PgNode>>,
    relid: u32,
    params: Option<PgRef<'_, PgNode>>,
    input: &mut CSiftAggInput,
    out: &mut CSiftAggVexprFull,
) -> Result<bool, SiftError> {
    let scratch = PgMemCtx::small(unsafe { McxtRef::from_raw(ptr::null_mut()) }, c"sift agg vexpr nodes")?;
    let mut ctx = start_ctx(scratch.mcxt(), keep, relid, params, input, out)?;
    let root = ctx.conv(expr)?;
    ctx.finish(root, false)
}
pub fn compile_quals(
    keep: PgRef<'_, HostMemCtx>,
    clauses: PgListRef<'_, Node>,

    relid: u32,
    params: Option<PgRef<'_, PgNode>>,
    input: &mut CSiftAggInput,
    out: &mut CSiftAggVexprFull,
) -> Result<bool, SiftError> {
    // SAFETY: `clauses` holds live PG nodes and `ctx.cxt` is owned until deleted below.
    unsafe {
        let scratch = PgMemCtx::small(McxtRef::from_raw(ptr::null_mut()), c"sift agg vexpr nodes")?;
        let mut ctx = start_ctx(scratch.mcxt(), keep, relid, params, input, out)?;
        let mut root: Option<&CSiftVexprNode> = None;
        let loop_res = (|| -> Result<Option<bool>, SiftError> {
            for clause in clauses.iter().flatten() {
                let Some(cl_ref) = PgRef::from_raw(clause.as_ptr().cast()) else {
                    continue;
                };
                if vx_qual_prepass(keep, cl_ref, params, ctx.out, relid, ctx.input)? {
                    ctx.has_insets = true;
                    continue;
                }
                let x = ctx.conv(Some(cl_ref))?;
                if !ConvCtx::is_bool(x) {
                    ctx.has_insets = false;
                    return Ok(Some(false));
                }
                if root.is_none() {
                    root = x;
                } else {
                    root = ctx.node_args2(SVX_AND, SVEC_BOOL, root, x)?.map(|rr| {
                        rr.flag = true;
                        &*rr
                    });
                }
            }
            Ok(None)
        })();
        match loop_res {
            Err(e) => Err(e),
            Ok(Some(false)) => ctx.finish(None, true),
            Ok(_) => {
                if root.is_none() && clauses.is_empty() {
                    return Ok(true);
                }
                ctx.finish(root, true)
            }
        }
    }
}
