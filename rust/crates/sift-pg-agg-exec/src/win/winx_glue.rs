use crate::abi::agg::CSiftAggVexpr;
use crate::abi::host_shims::sift_agg_scaled_numeric;
use crate::abi::par::{PWT_TAG_CONST, PWT_TAG_VAR};
use crate::abi::pg_leaves::{
    DirectFunctionCall1Coll, DirectFunctionCall2Coll, c_try, check_interrupts, ereport_err, exprType, int8_numeric,
    int64_to_numeric, lappend, list_len, list_nth_ptr, node_fields, node_tag, numeric_abs, numeric_div, numeric_int8,
    numeric_is_inf, numeric_is_nan, numeric_lt, numeric_mul, numeric_round, numeric_scale, numeric_sqrt, palloc,
    pwt_pg_entry, u64_p,
};
use crate::abi::vec::{SVEC_F64, SVEC_NUM64, SVEC_NUM128};
use crate::abi::win_topn::{CSiftWinShape, CSiftWinShapeFunc};
use crate::c::sift_host_limit_get;
use crate::host::{
    sift_agg_input_add_var, sift_agg_numeric_from_words, sift_agg_numeric_nan, sift_agg_vexpr_filter,
    sift_agg_vexpr_quals, sift_numavg_datum, sift_shape_winx,
};
use crate::pg::externs::work_mem;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::unnest::leaf::CSiftAggWindowSpec;
use crate::unnest::leaf::CSiftAggWinx;
use crate::vexpr::dkey::sift_vexpr_ctx_free;
use crate::vexpr::eval::{CSiftVexprCtx, new_context};
use crate::win::datebin::{CSiftWinxFunc, CSiftWinxVal};
use crate::win::func::kind_of;
use crate::win::partsort::{CSiftAggBatch, CSiftAggSource};
use crate::win::plan_exports::{sift_rs_winx_arg_oid_ok, sift_rs_winx_value_oid_ok};
use crate::win::stream_abi::{CSiftWinStats, CWinI128};
use crate::win::winx::RsWinx;
use crate::win::winx::{sift_winx_lead_fits, sift_winx_max_pending};
use crate::win::winx_exports::{Step, create, step};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::PgList;
use sift_abi::pg::{DATEOID, FLOAT8OID, INT4OID, INT8OID, NUMERICOID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_host::SiftError;
use sift_pg_base::abi::counted::CountedArray;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::planner::live;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::sys::pg::ParamListInfoData;
use sift_pg_base::zero::FromZeros;

const SIFT_WINX_MAX_OFFSET: i64 = 4096;
const SSV_OK: u32 = 0;
use crate::consts::{SWX_AVG, SWX_COUNT, SWX_COUNT_STAR, SWX_MIN, SWX_SUM};
const SWX_MAX: u32 = 8;
use crate::consts::{SWX_FIRST_VALUE, SWX_LAG, SWX_LEAD, SWX_VAR_POP};
const SWX_VAR_SAMP: u32 = 13;
const SWX_STDDEV_POP: u32 = 14;
const SWX_STDDEV_SAMP: u32 = 15;
#[inline]
fn winx_is_var(kind: u32) -> bool {
    matches!(kind, SWX_VAR_POP | SWX_VAR_SAMP | SWX_STDDEV_POP | SWX_STDDEV_SAMP)
}
#[inline]
fn winx_is_stddev(kind: u32) -> bool {
    matches!(kind, SWX_STDDEV_POP | SWX_STDDEV_SAMP)
}
pub fn sift_agg_winx_wanted(funcs: PgListRef<'_, c_void>, custom_frame: bool) -> bool {
    if custom_frame {
        return false;
    }
    unsafe {
        pwt_pg_entry(|| {
            let mut want = false;
            for wf in funcs.iter().flatten() {
                let Some(kind) = kind_of(wf, |name| sift_agg_exec::win::plan::winx_kind_by_name(name.to_bytes()))?
                else {
                    return Ok(false);
                };
                let wff = node_fields::window(live(wf.as_ptr())?);
                let args: *mut sift_abi::PgList = u64_p(wff[4]);
                let a = if !args.is_null() { list_nth_ptr(args.as_ref(), 0) } else { ptr::null_mut() };
                let has_num = !a.is_null() && c_try(|| exprType(a.cast()))? == NUMERICOID;
                if wff[5] != 0 || has_num || winx_is_var(kind) {
                    want = true;
                }
            }
            Ok(want)
        })
    }
}
fn const_int4(n: PgRef<'_, c_void>) -> Result<Option<i32>, SiftError> {
    unsafe {
        if node_tag(PgRef::from_raw(n.as_ptr().cast())) != PWT_TAG_CONST {
            return Ok(None);
        }
        let cf = node_fields::constant(live(n.as_ptr())?);
        if cf[1] != 0 || (cf[0] as u32) != INT4OID {
            return Ok(None);
        }
        Ok(Some(cf[2] as i32))
    }
}
pub(crate) fn numeric_scaled(d: u64, scale: i32) -> Result<Option<i64>, SiftError> {
    unsafe {
        let p10 = sift_agg_exec::win::plan::winx_pow10(scale);
        c_try(|| {
            let num = core::ptr::with_exposed_provenance_mut(d as usize);
            if numeric_is_nan(num)
                || numeric_is_inf(num)
                || (DirectFunctionCall1Coll(numeric_scale, 0, d) as i32) != scale
            {
                return None;
            }
            let bound = DirectFunctionCall1Coll(int8_numeric, 0, 1_000_000_000_000_000_000i64 as u64);
            let p10_num = DirectFunctionCall1Coll(int8_numeric, 0, p10 as u64);
            let scaled = DirectFunctionCall2Coll(numeric_mul, 0, d, p10_num);
            let abs_s = DirectFunctionCall1Coll(numeric_abs, 0, scaled);
            if (DirectFunctionCall2Coll(numeric_lt, 0, abs_s, bound) & 0xff) == 0 {
                return None;
            }
            Some(DirectFunctionCall1Coll(numeric_int8, 0, scaled) as i64)
        })
    }
}
fn default_of(n: PgRef<'_, c_void>, typid: u32, scale: i32, fs: &mut CSiftWinxFunc) -> Result<bool, SiftError> {
    let Some(cf) = super::func::default_constant(n, typid)? else { return Ok(false) };
    if cf[1] != 0 {
        return Ok(true);
    }
    let value = cf[2];
    fs.has_default = true;
    match typid {
        INT4OID | DATEOID => {
            fs.def_i = i64::from(value as i32);
            Ok(true)
        }
        INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => {
            fs.def_i = value as i64;
            Ok(true)
        }
        FLOAT8OID => {
            fs.def_f = f64::from_bits(value);
            Ok(true)
        }
        _ => {
            if fs.arg_type != SVEC_NUM64 {
                return Ok(false);
            }
            if let Some(v) = numeric_scaled(value, scale)? {
                fs.def_i = v;
                Ok(true)
            } else {
                Ok(false)
            }
        }
    }
}
fn winx_bind_var_arg(
    inp: &mut CSiftAggInput,
    a: PgRef<'_, c_void>,
    oid_ok: fn(u32) -> bool,
    w: &mut CSiftAggWinx,
    f: usize,
    fs: &mut CSiftWinxFunc,
) -> Result<Option<u32>, SiftError> {
    unsafe {
        if node_tag(PgRef::from_raw(a.as_ptr().cast())) != PWT_TAG_VAR {
            return Ok(None);
        }
        let atype = c_try(|| exprType(a.as_ptr().cast()))?;
        if !oid_ok(atype) {
            return Ok(None);
        }
        let slot = c_try(|| sift_agg_input_add_var(ptr::from_mut(inp), a.as_ptr().cast()))?;
        if slot < 0 {
            return Ok(None);
        }
        let col = &inp.col[slot as usize];
        sift_pg_base::guard::opt_slice_mut(w.arg_slot, f + 1)[f] = slot;
        sift_pg_base::guard::opt_slice_mut(w.arg_typid, f + 1)[f] = atype;
        fs.arg_type = col.r#type;
        fs.scale = i32::from(col.scale);
        Ok(Some(atype))
    }
}
fn cell_func_of(
    inp: &mut CSiftAggInput,
    wf: PgRef<'_, c_void>,
    w: &mut CSiftAggWinx,
    f: usize,
    fs: &mut CSiftWinxFunc,
) -> Result<bool, SiftError> {
    unsafe {
        let wff = node_fields::window(live(wf.as_ptr())?);
        let args: *mut sift_abi::PgList = u64_p(wff[4]);
        let nargs = list_len(args.as_ref());
        let max_args = if fs.kind == SWX_FIRST_VALUE { 1 } else { 3 };
        if nargs < 1 || nargs > max_args {
            return Ok(false);
        }
        let Some(a0) = PgRef::from_raw(list_nth_ptr(args.as_ref(), 0).cast()) else { return Ok(false) };
        let Some(atype) = winx_bind_var_arg(inp, a0, sift_rs_winx_value_oid_ok, w, f, fs)? else {
            return Ok(false);
        };
        if fs.kind == SWX_FIRST_VALUE {
            return Ok(true);
        }
        let mut offset = 1i32;
        if nargs >= 2 {
            let max_off = sift_host_limit_get(c"winx_offset".as_ptr(), SIFT_WINX_MAX_OFFSET) as i32;
            let Some(a1) = PgRef::from_raw(list_nth_ptr(args.as_ref(), 1).cast()) else { return Ok(false) };
            match const_int4(a1)? {
                Some(o) if o >= 0 && o <= max_off => offset = o,
                _ => return Ok(false),
            }
        }
        fs.offset = offset as u32;
        if nargs < 3 {
            Ok(true)
        } else {
            let Some(a2) = PgRef::from_raw(list_nth_ptr(args.as_ref(), 2).cast()) else { return Ok(false) };
            default_of(a2, atype, fs.scale, fs)
        }
    }
}
fn func_of(
    inp: &mut CSiftAggInput,
    wf: PgRef<'_, c_void>,
    w: &mut CSiftAggWinx,
    f: usize,
    fs: &mut CSiftWinxFunc,
    shape: &mut CSiftWinShapeFunc,
) -> Result<bool, SiftError> {
    unsafe {
        fs.filter = -1;
        sift_pg_base::guard::opt_slice_mut(w.arg_slot, f + 1)[f] = -1;
        sift_pg_base::guard::opt_slice_mut(w.arg_typid, f + 1)[f] = 0;
        *shape = CSiftWinShapeFunc::default();
        let Some(mut kind) = kind_of(wf, |name| sift_agg_exec::win::plan::winx_kind_by_name(name.to_bytes()))? else {
            return Ok(false);
        };
        let wff = node_fields::window(live(wf.as_ptr())?);
        let wintype = wff[1] as u32;
        let winstar = wff[3] != 0;
        let args: *mut sift_abi::PgList = u64_p(wff[4]);
        let has_filter = wff[5] != 0;
        if kind == SWX_COUNT && winstar {
            kind = SWX_COUNT_STAR;
        }
        fs.kind = kind;
        shape.kind = kind;
        shape.known = true;
        shape.has_filter = has_filter;
        if matches!(kind, SWX_LAG | SWX_LEAD | SWX_FIRST_VALUE) {
            if has_filter || !cell_func_of(inp, wf, w, f, fs)? {
                return Ok(false);
            }
            shape.arg_type = fs.arg_type;
        } else if kind >= SWX_COUNT {
            if list_len(args.cast::<PgList>().as_ref()) != 1 {
                return Ok(false);
            }
            let Some(a0) = PgRef::from_raw(list_nth_ptr(args.as_ref(), 0).cast()) else { return Ok(false) };
            if winx_bind_var_arg(inp, a0, sift_rs_winx_arg_oid_ok, w, f, fs)?.is_none() {
                return Ok(false);
            }
            if fs.arg_type == SVEC_NUM128 && (winx_is_var(kind) || kind == SWX_SUM || kind == SWX_AVG) {
                return Ok(false);
            }
            shape.arg_type = fs.arg_type;
        } else if !args.is_null() {
            return Ok(false);
        }
        if has_filter {
            fs.filter = w.spec.nfilters;
            w.spec.nfilters += 1;
        }
        let res_oid =
            sift_agg_exec::win::plan::winx_result_oid(kind, sift_pg_base::guard::opt_slice(w.arg_typid, f + 1)[f]);
        sift_pg_base::guard::opt_slice_mut(w.res_typid, f + 1)[f] = res_oid;
        Ok(wintype == res_oid)
    }
}
pub fn sift_agg_winx_spec(
    funcs: PgListRef<'_, c_void>,
    range: bool,
    inp: &mut CSiftAggInput,
    out: &mut CSiftAggWinx,
) -> bool {
    unsafe {
        pwt_pg_entry(|| {
            let nf = funcs.len();
            let mut shape_vec = vec![CSiftWinShapeFunc::default(); nf];
            let mut wfuncs = vec![CSiftWinxFunc::new_zeroed(); nf];
            let mut s = CSiftWinShape {
                nfuncs: nf as i32,
                _pad0: 0,
                func: shape_vec.as_ptr(),
                frame_from_start: true,
                window_mode: true,
                topk: false,
                _pad1: [0; 5],
            };
            *out = FromZeros::new_zeroed();
            out.arg_slot = palloc(nf.max(1) * size_of::<c_int>())?.cast();
            out.arg_typid = palloc(nf.max(1) * size_of::<u32>())?.cast();
            out.res_typid = palloc(nf.max(1) * size_of::<u32>())?.cast();
            out.spec.range_frame = range;
            for (f, wf) in funcs.iter().take(nf).enumerate() {
                let Some(wf) = wf else { return Ok(false) };
                if node_fields::window(live(wf.as_ptr())?)[6] != 0 {
                    s.topk = true;
                }
                if !func_of(inp, wf, out, f, &mut wfuncs[f], &mut shape_vec[f])? {
                    return Ok(false);
                }
            }
            s.func = shape_vec.as_ptr();
            out.spec.funcs = CountedArray::copy_in(McxtRef::from_raw(ptr::null_mut()), &wfuncs)?;
            out.spec.max_pending = sift_winx_max_pending(&out.spec, (work_mem as u64) * 1024 / 4);
            Ok(sift_shape_winx(&*(&raw const s).cast()) == (SSV_OK as i32) && sift_winx_lead_fits(&out.spec))
        })
    }
}
pub(super) fn sift_agg_winx_filters(
    cx: McxtRef<'_>,
    funcs: PgListRef<'_, c_void>,
    rti: u32,
    params: Option<PgRef<'_, ParamListInfoData>>,
    inp: &mut CSiftAggInput,
    out: &mut [CSiftAggVexpr],
) -> Result<bool, SiftError> {
    let params_p = params.map_or(ptr::null_mut(), PgRef::as_ptr);
    let inp_p = ptr::from_mut(inp);
    unsafe {
        let mut k = 0usize;
        for wf in funcs.iter().flatten() {
            let filt: *mut u8 = u64_p(node_fields::window(live(wf.as_ptr())?)[5]);
            if !filt.is_null() {
                let flist = c_try(|| lappend(ptr::null_mut(), filt.cast()))?;
                let dst = ptr::from_mut(&mut out[k]);
                k += 1;
                if !c_try(|| sift_agg_vexpr_quals(cx.as_ptr(), flist, rti, params_p.cast(), inp_p, dst.cast()))? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}
fn var_numeric(fs: &CSiftWinxFunc, v: &CSiftWinxVal) -> Result<u64, SiftError> {
    unsafe {
        if v.var.num.w == [0; 4] {
            return c_try(|| int64_to_numeric(0) as usize as u64);
        }
        let num_d = c_try(|| sift_agg_numeric_from_words(&v.var.num.w, false, 2 * fs.scale))? as u64;
        let den_d = c_try(|| sift_agg_numeric_from_words(&[v.var.den.lo, v.var.den.hi], false, 0))? as u64;
        let quotient = c_try(|| DirectFunctionCall2Coll(numeric_div, 0, num_d, den_d))?;
        if !winx_is_stddev(fs.kind) {
            return Ok(quotient);
        }
        c_try(|| {
            let sq = DirectFunctionCall1Coll(numeric_sqrt, 0, quotient);
            let sc = DirectFunctionCall1Coll(numeric_scale, 0, quotient);
            DirectFunctionCall2Coll(numeric_round, 0, sq, sc)
        })
    }
}
pub(super) fn sift_agg_winx_datum(w: &CSiftAggWinx, fu: usize, val: &CSiftWinxVal) -> Result<u64, SiftError> {
    unsafe {
        let fs = &w.spec.funcs[fu];
        let numeric_arg = fs.arg_type == SVEC_NUM64 || fs.arg_type == SVEC_NUM128;
        if val.nan {
            return c_try(|| sift_agg_numeric_nan()).map(|d| d as u64);
        }
        match fs.kind {
            SWX_COUNT_STAR | SWX_COUNT => Ok(val.n),
            SWX_SUM => {
                if fs.arg_type == SVEC_F64 {
                    return Ok(val.f.to_bits());
                }
                let w128 = CWinI128 { lo: val.w.lo, hi: val.w.hi };
                if sift_pg_base::guard::opt_slice(w.res_typid, fu + 1)[fu] == NUMERICOID {
                    return c_try(|| sift_agg_scaled_numeric(w128, fs.scale));
                }
                let expect_hi = if (val.w.lo as i64) < 0 { -1 } else { 0 };
                if val.w.hi != expect_hi {
                    return Err(ereport_err(3, "bigint out of range", None, None));
                }
                Ok(val.w.lo)
            }
            SWX_AVG => {
                if fs.arg_type == SVEC_F64 {
                    return Ok(val.f.to_bits());
                }
                if val.avg.ok {
                    let mut avg = val.avg;
                    return c_try(|| sift_numavg_datum(PgRef::from_raw((&raw mut avg).cast())));
                }
                let w128 = CWinI128 { lo: val.w.lo, hi: val.w.hi };
                let sn = c_try(|| sift_agg_scaled_numeric(w128, fs.scale))?;
                let dn = c_try(|| int64_to_numeric(val.n as i64) as usize as u64)?;
                c_try(|| DirectFunctionCall2Coll(numeric_div, 0, sn, dn))
            }
            SWX_VAR_POP | SWX_VAR_SAMP | SWX_STDDEV_POP | SWX_STDDEV_SAMP => {
                if fs.arg_type == SVEC_F64 {
                    Ok(val.f.to_bits())
                } else {
                    var_numeric(fs, val)
                }
            }
            SWX_MIN | SWX_MAX | SWX_LAG | SWX_LEAD | SWX_FIRST_VALUE => {
                if fs.arg_type == SVEC_F64 {
                    return Ok(val.f.to_bits());
                }
                if fs.arg_type == SVEC_NUM128 {
                    let w128 = CWinI128 { lo: val.w.lo, hi: val.w.hi };
                    return c_try(|| sift_agg_scaled_numeric(w128, fs.scale));
                }
                if numeric_arg {
                    let w128 = CWinI128 { lo: val.i as u64, hi: if val.i < 0 { -1 } else { 0 } };
                    return c_try(|| sift_agg_scaled_numeric(w128, fs.scale));
                }
                Ok(sift_abi::datum::from_int(sift_pg_base::guard::opt_slice(w.arg_typid, fu + 1)[fu], val.i) as u64)
            }
            _ => Ok(val.i as u64),
        }
    }
}

pub(super) struct WinxRun {
    engine: RsWinx,
    batch: CSiftAggBatch,
    ncols: usize,
    filters: *const CSiftAggVexpr,
    vctx: *mut CSiftVexprCtx,
}
impl WinxRun {
    pub(super) fn open(
        cx: McxtRef<'_>,
        w: &CSiftAggWinx,
        ncols: usize,
        filters: &[CSiftAggVexpr],
    ) -> Result<Self, SiftError> {
        Ok(Self {
            engine: create(&w.spec)?,
            batch: FromZeros::new_zeroed(),
            ncols,
            filters: filters.as_ptr(),
            vctx: new_context(cx)?,
        })
    }
    pub(super) fn close(self) -> Result<(), SiftError> {
        drop(self.engine);
        unsafe { c_try(|| sift_vexpr_ctx_free(self.vctx)) }
    }
    pub(super) fn advance(
        &mut self,
        src: PgRef<'_, CSiftAggSource>,
        spec: &CSiftAggWindowSpec,
        stats: &mut CSiftWinStats,
    ) -> Result<Option<(u64, &[CSiftWinxVal])>, SiftError> {
        unsafe {
            let engine = &mut self.engine;
            let w = &*spec.winx;
            let part = opt_slice(spec.part_slot, w.spec.n_part as usize);
            let ord = opt_slice(spec.ord_slot, w.spec.n_ord as usize);
            let args = opt_slice(w.arg_slot, engine.funcs.len());
            let filters = opt_slice(self.filters, engine.batch_filter.len());
            let ncols = part
                .iter()
                .chain(ord)
                .chain(args)
                .filter(|&&slot| slot >= 0)
                .map(|&slot| (slot as usize) + 1)
                .max()
                .unwrap_or(0)
                .max(self.ncols);
            let output = loop {
                let cols = if engine.eof || engine.pos == u32::from(self.batch.n) {
                    &[]
                } else {
                    opt_slice(self.batch.col, ncols)
                };
                match step(engine, &self.batch, cols, part, ord, args)? {
                    Step::Done => break None,
                    Step::Emit => break Some((engine.emit_tag, engine.emit_buf.as_slice())),
                    Step::CheckInterrupts => check_interrupts()?,
                    Step::NeedBatch => {
                        engine.pos = 0;
                        check_interrupts()?;
                        let next = sift_pg_base::guard::require_cb((*src.as_ptr()).next, "next")?;
                        engine.eof = !c_try(|| next(src.as_ptr(), &mut self.batch))?;
                        if !engine.eof {
                            for (filter, bits) in filters.iter().zip(&mut engine.batch_filter) {
                                c_try(|| {
                                    sift_agg_vexpr_filter(
                                        self.vctx.cast(),
                                        filter,
                                        ptr::from_ref(&self.batch).cast(),
                                        bits.as_mut_ptr(),
                                    )
                                })?;
                            }
                        }
                    }
                }
            };
            let s = &engine.st;
            *stats = CSiftWinStats {
                rows_in: s.rows_in,
                rows_out: s.rows,
                max_pending: s.max_pending,
                ..CSiftWinStats::default()
            };
            Ok(output)
        }
    }
}
