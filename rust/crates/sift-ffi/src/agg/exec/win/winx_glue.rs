//! Extended window glue (`SiftAggWinx` spec, filters, datum conversion, and runner)
//! (replaces Part 2 of `src/host_pg/agg_exec_win_par.c`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_vec::VEC_WORDS;

use crate::agg::exec::abi::vec::{SVEC_F64, SVEC_NUM64, SVEC_NUM128};
use crate::agg::exec::unnest::leaf::CSiftAggWinx;
use crate::agg::exec::win::datebin::{CSiftWinxFunc, CSiftWinxStats, CSiftWinxVal};
use crate::agg::exec::win::partsort::{CSiftAggBatch, CSiftAggSource};
use crate::agg::exec::win::plan_exports::{
    sift_rs_winx_arg_oid_ok, sift_rs_winx_kind_by_name, sift_rs_winx_pow10,
    sift_rs_winx_result_oid, sift_rs_winx_value_oid_ok,
};
use crate::agg::exec::win::stream_abi::{CSiftWinStats, CWinI128};
use crate::agg::exec::win::winx::{sift_winx_lead_fits, sift_winx_max_pending};
use crate::agg_plan_ffi::shape_refuse::sift_shape_winx;
use crate::c_host::sift_host_limit_get;
use sift_abi::pg::{
    DATEOID, FLOAT8OID, INT4OID, INT8OID, NUMERICOID, TIMESTAMPOID, TIMESTAMPTZOID,
};

use crate::agg::exec::abi::{
    par::{PWT_TAG_CONST, PWT_TAG_VAR},
    win_topn::{CSiftAggInput, CSiftWinShape, CSiftWinShapeFunc},
};
use crate::agg::exec::win::func::win_pg_catalog_name;
use crate::{
    agg::{
        exec::{
            abi::{
                handles::{sift_winx_create, sift_winx_free, sift_winx_stats, sift_winx_step},
                host_shims::sift_agg_scaled_numeric,
                pg_leaves::{
                    DirectFunctionCall1Coll, DirectFunctionCall2Coll, c_try, ereport_err, exprType,
                    int8_numeric, int64_to_numeric, lappend, list_len, list_nth_ptr, mcxt_alloc,
                    mcxt_alloc_zeroed, node_fields, node_tag, numeric_abs, numeric_div,
                    numeric_int8, numeric_is_inf, numeric_is_nan, numeric_lt, numeric_mul,
                    numeric_round, numeric_scale, numeric_sqrt, palloc, palloc0, pwt_pg_entry,
                    u64_p,
                },
            },
            vexpr::dkey::{sift_vexpr_ctx_free, sift_vexpr_ctx_new},
        },
        plan::pb::exports::part3::sift_numavg_datum,
    },
    pg::externs::{pfree, work_mem},
    r3_apv_ffi::{
        core_a::datum::{sift_agg_numeric_from_words, sift_agg_numeric_nan},
        vexpr_plan_ffi::{sift_agg_input_add_var, sift_agg_vexpr_filter, sift_agg_vexpr_quals},
    },
};

const SIFT_WINX_MAX_OFFSET: i64 = 4096;
const SSV_OK: u32 = 0;

use crate::agg::exec::consts::SWX_AVG;
use crate::agg::exec::consts::SWX_COUNT;
use crate::agg::exec::consts::SWX_COUNT_STAR;
use crate::agg::exec::consts::SWX_MIN;
use crate::agg::exec::consts::SWX_SUM;
const SWX_MAX: u32 = 8;
use crate::agg::exec::consts::SWX_FIRST_VALUE;
use crate::agg::exec::consts::SWX_LAG;
use crate::agg::exec::consts::SWX_LEAD;
use crate::agg::exec::consts::SWX_VAR_POP;
const SWX_VAR_SAMP: u32 = 13;
const SWX_STDDEV_POP: u32 = 14;
const SWX_STDDEV_SAMP: u32 = 15;

#[inline]
fn winx_is_var(kind: u32) -> bool {
    matches!(
        kind,
        SWX_VAR_POP | SWX_VAR_SAMP | SWX_STDDEV_POP | SWX_STDDEV_SAMP
    )
}

#[inline]
fn winx_is_stddev(kind: u32) -> bool {
    matches!(kind, SWX_STDDEV_POP | SWX_STDDEV_SAMP)
}

unsafe fn kind_of(wf: *const c_void) -> Result<Option<u32>, SiftError> {
    // SAFETY: queries `pg_proc` namespace & name via shared `win_pg_catalog_name`.
    unsafe {
        let name = win_pg_catalog_name(wf)?;
        let mut k = 0u32;
        if name.is_null() || !sift_rs_winx_kind_by_name(name, &raw mut k) {
            return Ok(None);
        }
        Ok(Some(k))
    }
}

pub(crate) unsafe fn sift_agg_winx_wanted(funcs: *const c_void, custom_frame: bool) -> bool {
    if custom_frame {
        return false;
    }
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let mut want = false;
            let n = list_len(funcs);
            for i in 0..n {
                let wf = list_nth_ptr(funcs, i);
                let Some(kind) = kind_of(wf)? else {
                    return Ok(false);
                };
                let wff = node_fields(9, wf)?;
                let args: *mut c_void = u64_p(wff[4]);
                let a = if !args.is_null() {
                    list_nth_ptr(args, 0)
                } else {
                    ptr::null_mut()
                };
                let has_num = !a.is_null() && c_try(|| exprType(a))? == NUMERICOID;
                if wff[5] != 0 || has_num || winx_is_var(kind) {
                    want = true;
                }
            }
            Ok(want)
        })
    }
}

unsafe fn const_int4(n: *const c_void) -> Result<Option<i32>, SiftError> {
    if node_tag(n) != PWT_TAG_CONST {
        return Ok(None);
    }
    let cf = node_fields(1, n)?;
    if cf[1] != 0 || (cf[0] as u32) != INT4OID {
        return Ok(None);
    }
    Ok(Some(cf[2] as i32))
}

unsafe fn numeric_scaled(d: u64, scale: i32) -> Result<Option<i64>, SiftError> {
    // SAFETY: invokes PostgreSQL numeric builtin functions via `DirectFunctionCall*Coll` under `c_try`.
    unsafe {
        let p10 = sift_rs_winx_pow10(scale);
        c_try(|| {
            let num = d as usize as *mut c_void;
            if numeric_is_nan(num)
                || numeric_is_inf(num)
                || (DirectFunctionCall1Coll(numeric_scale, 0, d) as i32) != scale
            {
                return None;
            }
            let bound =
                DirectFunctionCall1Coll(int8_numeric, 0, 1_000_000_000_000_000_000i64 as u64);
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

unsafe fn default_of(
    n: *const c_void,
    typid: u32,
    scale: i32,
    fs: *mut CSiftWinxFunc,
) -> Result<bool, SiftError> {
    if node_tag(n) != PWT_TAG_CONST {
        return Ok(false);
    }
    let cf = node_fields(1, n)?;
    if (cf[0] as u32) != typid {
        return Ok(false);
    }
    if cf[1] != 0 {
        return Ok(true);
    }
    // SAFETY: `fs` is valid.
    unsafe {
        (*fs).has_default = true;
        match typid {
            INT4OID | DATEOID => {
                (*fs).def_i = i64::from(cf[2] as i32);
                Ok(true)
            }
            INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => {
                (*fs).def_i = cf[2] as i64;
                Ok(true)
            }
            FLOAT8OID => {
                (*fs).def_f = f64::from_bits(cf[2]);
                Ok(true)
            }
            _ => {
                if (*fs).arg_type != SVEC_NUM64 {
                    return Ok(false);
                }
                if let Some(v) = numeric_scaled(cf[2], scale)? {
                    (*fs).def_i = v;
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
        }
    }
}

unsafe fn winx_bind_var_arg(
    inp: *mut CSiftAggInput,
    a: *const c_void,
    oid_ok: fn(u32) -> bool,
    w: *mut CSiftAggWinx,
    f: usize,
    fs: *mut CSiftWinxFunc,
) -> Result<Option<u32>, SiftError> {
    if node_tag(a) != PWT_TAG_VAR {
        return Ok(None);
    }
    // SAFETY: validates `a`'s OID and binds its input column slot into `w`/`fs`.
    unsafe {
        let atype = c_try(|| exprType(a))?;
        if !oid_ok(atype) {
            return Ok(None);
        }
        let slot = c_try(|| sift_agg_input_add_var(inp, a))?;
        if slot < 0 {
            return Ok(None);
        }
        let col = &(*inp).col[slot as usize];
        *(*w).arg_slot.add(f) = slot;
        *(*w).arg_typid.add(f) = atype;
        (*fs).arg_type = col.r#type;
        (*fs).scale = i32::from(col.scale);
        Ok(Some(atype))
    }
}

unsafe fn cell_func_of(
    inp: *mut CSiftAggInput,
    wf: *const c_void,
    w: *mut CSiftAggWinx,
    f: usize,
    fs: *mut CSiftWinxFunc,
) -> Result<bool, SiftError> {
    let wff = node_fields(9, wf)?;
    let args: *mut c_void = u64_p(wff[4]);
    let nargs = list_len(args);
    // SAFETY: validates LAG/LEAD/FIRST_VALUE arguments and populates `fs`.
    unsafe {
        let max_args = if (*fs).kind == SWX_FIRST_VALUE { 1 } else { 3 };
        if nargs < 1 || nargs > max_args {
            return Ok(false);
        }
        let Some(atype) = winx_bind_var_arg(
            inp,
            list_nth_ptr(args, 0),
            sift_rs_winx_value_oid_ok,
            w,
            f,
            fs,
        )?
        else {
            return Ok(false);
        };
        if (*fs).kind == SWX_FIRST_VALUE {
            return Ok(true);
        }
        let mut offset = 1i32;
        if nargs >= 2 {
            let max_off = sift_host_limit_get(c"winx_offset".as_ptr(), SIFT_WINX_MAX_OFFSET) as i32;
            match const_int4(list_nth_ptr(args, 1))? {
                Some(o) if o >= 0 && o <= max_off => offset = o,
                _ => return Ok(false),
            }
        }
        (*fs).offset = offset as u32;
        if nargs < 3 {
            Ok(true)
        } else {
            default_of(list_nth_ptr(args, 2), atype, (*fs).scale, fs)
        }
    }
}

unsafe fn func_of(
    inp: *mut CSiftAggInput,
    wf: *const c_void,
    w: *mut CSiftAggWinx,
    f: usize,
    shape: *mut CSiftWinShapeFunc,
) -> Result<bool, SiftError> {
    // SAFETY: compiles one `WindowFunc` into `w->spec.func[f]` and `shape`.
    unsafe {
        let fs = (*w).spec.func.add(f) as *mut CSiftWinxFunc;
        *fs = core::mem::zeroed();
        (*fs).filter = -1;
        *(*w).arg_slot.add(f) = -1;
        *(*w).arg_typid.add(f) = 0;
        *shape = CSiftWinShapeFunc::default();
        let Some(mut kind) = kind_of(wf)? else {
            return Ok(false);
        };
        let wff = node_fields(9, wf)?;
        let wintype = wff[1] as u32;
        let winstar = wff[3] != 0;
        let args: *mut c_void = u64_p(wff[4]);
        let has_filter = wff[5] != 0;
        if kind == SWX_COUNT && winstar {
            kind = SWX_COUNT_STAR;
        }
        (*fs).kind = kind;
        (*shape).kind = kind;
        (*shape).known = true;
        (*shape).has_filter = has_filter;
        if matches!(kind, SWX_LAG | SWX_LEAD | SWX_FIRST_VALUE) {
            if has_filter || !cell_func_of(inp, wf, w, f, fs)? {
                return Ok(false);
            }
            (*shape).arg_type = (*fs).arg_type;
        } else if kind >= SWX_COUNT {
            if list_len(args) != 1 {
                return Ok(false);
            }
            if winx_bind_var_arg(
                inp,
                list_nth_ptr(args, 0),
                sift_rs_winx_arg_oid_ok,
                w,
                f,
                fs,
            )?
            .is_none()
            {
                return Ok(false);
            }
            if (*fs).arg_type == SVEC_NUM128
                && (winx_is_var(kind) || kind == SWX_SUM || kind == SWX_AVG)
            {
                return Ok(false);
            }
            (*shape).arg_type = (*fs).arg_type;
        } else if !args.is_null() {
            return Ok(false);
        }
        if has_filter {
            (*fs).filter = (*w).spec.nfilters;
            (*w).spec.nfilters += 1;
        }
        let res_oid = sift_rs_winx_result_oid(kind, *(*w).arg_typid.add(f));
        *(*w).res_typid.add(f) = res_oid;
        Ok(wintype == res_oid)
    }
}

pub(crate) unsafe fn sift_agg_winx_spec(
    funcs: *const c_void,
    range: bool,
    inp: *mut CSiftAggInput,
    out: *mut CSiftAggWinx,
) -> bool {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let nf = list_len(funcs) as usize;
            let mut shape_vec = vec![CSiftWinShapeFunc::default(); nf];
            let mut s = CSiftWinShape {
                nfuncs: nf as i32,
                _pad0: 0,
                func: shape_vec.as_ptr(),
                frame_from_start: true,
                window_mode: true,
                topk: false,
                _pad1: [0; 5],
            };
            *out = core::mem::zeroed();
            (*out).spec.func = palloc0(nf.max(1) * size_of::<CSiftWinxFunc>())?.cast();
            (*out).arg_slot = palloc(nf.max(1) * size_of::<c_int>())?.cast();
            (*out).arg_typid = palloc(nf.max(1) * size_of::<u32>())?.cast();
            (*out).res_typid = palloc(nf.max(1) * size_of::<u32>())?.cast();
            (*out).spec.nfuncs = nf as i32;
            (*out).spec.range_frame = range;
            for f in 0..nf {
                let wf = list_nth_ptr(funcs, f as i32);
                if node_fields(9, wf)?[6] != 0 {
                    s.topk = true;
                }
                if !func_of(inp, wf, out, f, &raw mut shape_vec[f])? {
                    return Ok(false);
                }
            }
            s.func = shape_vec.as_ptr();
            (*out).spec.max_pending =
                sift_winx_max_pending(&raw const (*out).spec, (work_mem as u64) * 1024 / 4);
            Ok(sift_shape_winx((&raw const s).cast()) == (SSV_OK as i32)
                && sift_winx_lead_fits(&raw const (*out).spec))
        })
    }
}

pub(crate) unsafe fn sift_agg_winx_filters(
    cx: *mut HostMemCtx,
    funcs: *const c_void,
    rti: u32,
    params: *mut c_void,
    inp: *mut CSiftAggInput,
    out: *mut c_void,
) -> bool {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let n = list_len(funcs);
            let mut k = 0usize;
            for i in 0..n {
                let wf = list_nth_ptr(funcs, i);
                let filt: *mut c_void = u64_p(node_fields(9, wf)?[5]);
                if !filt.is_null() {
                    let flist = c_try(|| lappend(ptr::null_mut(), filt))?;
                    let dst = out.cast::<u8>().add(k * 41616).cast::<c_void>();
                    k += 1;
                    if !c_try(|| sift_agg_vexpr_quals(cx, flist, rti, params, inp, dst))? {
                        return Ok(false);
                    }
                }
            }
            Ok(true)
        })
    }
}

unsafe fn var_numeric(fs: &CSiftWinxFunc, v: &CSiftWinxVal) -> Result<u64, SiftError> {
    // SAFETY: computes exact PostgreSQL numeric variance / stddev.
    unsafe {
        if (v.var.num[0] | v.var.num[1] | v.var.num[2] | v.var.num[3]) == 0 {
            return c_try(|| int64_to_numeric(0) as usize as u64);
        }
        let num_d =
            c_try(|| sift_agg_numeric_from_words(v.var.num.as_ptr(), 4, false, 2 * fs.scale))?
                as u64;
        let den_d = c_try(|| sift_agg_numeric_from_words(v.var.den.as_ptr(), 2, false, 0))? as u64;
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

pub(crate) unsafe fn sift_agg_winx_datum(
    w: *const CSiftAggWinx,
    f: c_int,
    v: *const CSiftWinxVal,
) -> u64 {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let fu = f as usize;
            let fs = &*(*w).spec.func.add(fu);
            let val = &*v;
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
                    let w128 = CWinI128 {
                        lo: val.w.lo,
                        hi: val.w.hi,
                    };
                    if *(*w).res_typid.add(fu) == NUMERICOID {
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
                        return c_try(|| sift_numavg_datum((&raw const val.avg).cast_mut().cast()))
                            .map(|d| d as u64);
                    }
                    let w128 = CWinI128 {
                        lo: val.w.lo,
                        hi: val.w.hi,
                    };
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
                        let w128 = CWinI128 {
                            lo: val.w.lo,
                            hi: val.w.hi,
                        };
                        return c_try(|| sift_agg_scaled_numeric(w128, fs.scale));
                    }
                    if numeric_arg {
                        let w128 = CWinI128 {
                            lo: val.i as u64,
                            hi: if val.i < 0 { -1 } else { 0 },
                        };
                        return c_try(|| sift_agg_scaled_numeric(w128, fs.scale));
                    }
                    let at = *(*w).arg_typid.add(fu);
                    Ok(if at == INT4OID || at == DATEOID {
                        (val.i as i32 as u32) as u64
                    } else {
                        val.i as u64
                    })
                }
                _ => Ok(val.i as u64),
            }
        })
    }
}

/* ---- SiftAggWinxRun ---- */

use crate::agg::exec::win::datebin::CSiftWinxBatch;

#[repr(C)]
pub struct CSiftAggWinxRun {
    engine: *mut c_void,
    src: *mut CSiftAggSource,
    w: *const CSiftAggWinx,
    part_slot: *const c_int,
    ord_slot: *const c_int,
    filters: *const c_void,
    vctx: *mut c_void,
    b: CSiftAggBatch,
    bits: *mut [u64; VEC_WORDS],
}

unsafe extern "C" fn winx_feed_next_cb(p: *mut c_void, out_b: *mut CSiftWinxBatch) -> bool {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let fd = p.cast::<CSiftAggWinxRun>();
            let s = &(*(*fd).w).spec;
            let src = (*fd).src;
            let next_fn = (*src).next.unwrap_or_else(|| unreachable!());
            if !c_try(|| next_fn(src, &raw mut (*fd).b))? {
                return Ok(false);
            }
            (*out_b).n = u32::from((*fd).b.n);
            (*out_b).tag = (*fd).b.tag;
            (*out_b).mask = (*fd).b.mask;
            for i in 0..(s.n_part as usize) {
                let sl = *(*fd).part_slot.add(i) as usize;
                *(*out_b).part.add(i) = (*fd).b.col.add(sl);
            }
            for i in 0..(s.n_ord as usize) {
                let sl = *(*fd).ord_slot.add(i) as usize;
                *(*out_b).ord.add(i) = (*fd).b.col.add(sl);
            }
            for f in 0..(s.nfuncs as usize) {
                let aslot = *(*(*fd).w).arg_slot.add(f);
                *(*out_b).arg.add(f) = if aslot >= 0 {
                    (*fd).b.col.add(aslot as usize)
                } else {
                    ptr::null()
                };
                let fi = (*s.func.add(f)).filter;
                if fi >= 0 {
                    let fiu = fi as usize;
                    let ve = (*fd).filters.cast::<u8>().add(fiu * 41616).cast::<c_void>();
                    let dst = (*(*fd).bits.add(fiu)).as_mut_ptr();
                    let vctx = (*fd).vctx;
                    let bp = (&raw const (*fd).b).cast::<c_void>();
                    c_try(|| sift_agg_vexpr_filter(vctx, ve, bp.cast(), dst))?;
                    *(*out_b).filter.add(fiu) = dst;
                }
            }
            Ok(true)
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_agg_winx_open(
    cx: *mut HostMemCtx,
    w: *const CSiftAggWinx,
    part_slot: *const c_int,
    ord_slot: *const c_int,
    src: *mut CSiftAggSource,
    filters: *const c_void,
    emit: unsafe extern "C" fn(*mut c_void, u64, *const CSiftWinxVal),
    emit_arg: *mut c_void,
) -> *mut CSiftAggWinxRun {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let fd = mcxt_alloc_zeroed::<CSiftAggWinxRun>(cx)?;
            (*fd).src = src;
            (*fd).w = w;
            (*fd).part_slot = part_slot;
            (*fd).ord_slot = ord_slot;
            (*fd).filters = filters;
            let nf = (*w).spec.nfilters.max(1) as usize;
            (*fd).bits = mcxt_alloc(cx, nf * size_of::<[u64; VEC_WORDS]>())?.cast();
            (*fd).vctx = c_try(|| sift_vexpr_ctx_new(cx))?.cast();
            (*fd).engine = c_try(|| {
                sift_winx_create(
                    cx,
                    &raw const (*w).spec,
                    Some(winx_feed_next_cb),
                    fd.cast(),
                    Some(emit),
                    emit_arg,
                )
            })?
            .cast();
            Ok(fd)
        })
    }
}

pub(crate) unsafe fn sift_agg_winx_step(
    fd: *mut CSiftAggWinxRun,
    stats: *mut CSiftWinStats,
) -> bool {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let eng = (*fd).engine;
            let more = c_try(|| sift_winx_step(eng.cast()))?;
            let s = &*sift_winx_stats(eng.cast()).cast::<CSiftWinxStats>();
            *stats = CSiftWinStats {
                rows_in: s.rows_in,
                rows_looked: 0,
                rows_out: s.rows,
                skips: 0,
                max_pending: s.max_pending,
                dict_hits: 0,
                dict_entries: 0,
            };
            Ok(more)
        })
    }
}

pub(crate) unsafe extern "C" fn sift_agg_winx_close(fd: *mut CSiftAggWinxRun) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            c_try(|| {
                sift_winx_free(((*fd).engine).cast());
                sift_vexpr_ctx_free(((*fd).vctx).cast());
                pfree((*fd).bits.cast());
                pfree(fd.cast());
            })
        });
    }
}
