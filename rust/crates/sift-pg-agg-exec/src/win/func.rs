//! Window function spec compiler (`sift_agg_win_order_free`, `sift_agg_win_func_spec`)
//! (replaces Part 2 of `src/host_pg/agg_exec_topn_plan.c`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use crate::abi::bridges::{
    sift_rs_win_func_arg_type_ok, sift_rs_win_func_kind_by_name, sift_rs_win_func_result_oid,
    sift_rs_win_order_free,
};
use crate::abi::vec::{SVEC_DATUM, SVEC_I32, SVEC_NUM64, SVEC_NUM128, SVEC_STRVIEW};
use crate::c_host::sift_host_limit_get;
use crate::consts::{BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID};
use crate::unnest::leaf::CSiftAggWindowSpec;
use crate::win::plan_exports::{sift_rs_win_arg_vec_ok, sift_rs_win_is_value_kind};
use crate::win::stream_abi::{
    CSiftWinFuncSpec, CSiftWinVal, CSiftWindowSpec, SIFT_WIN_MAX_OFFSET, SWIN_COUNT,
    SWIN_COUNT_STAR, SWIN_CUME_DIST, SWIN_DENSE_RANK, SWIN_FIRST_VALUE, SWIN_LAG, SWIN_LAST_VALUE,
    SWIN_LEAD, SWIN_NTH_VALUE, SWIN_NTILE, SWIN_PERCENT_RANK, SWIN_RANK, SWIN_ROW_NUMBER,
};

use crate::abi::par::{PWT_TAG_CONST, PWT_TAG_VAR};
use crate::abi::pg_leaves::{
    c_try, datumCopy, get_func_namespace, list_len, list_nth_ptr, node_fields, node_tag,
    pg_type_len_byval, pwt_pg_entry, u64_p,
};
use crate::abi::win_topn::CSiftWinFrameSpec;
use crate::host::{sift_agg_input_add_text, sift_agg_input_add_value, sift_agg_input_add_var};
use crate::pg::externs::get_func_name;
use crate::shared::plan_expr_lower::CSiftAggInput;

use crate::consts::PG_CATALOG_NAMESPACE;

#[inline]
fn f4_datum_wide(d: u64) -> f64 {
    f64::from(f32::from_bits(d as u32))
}

unsafe fn add_arg_col(
    inp: *mut CSiftAggInput,
    v: *const c_void,
    kind: u32,
) -> Result<i32, SiftError> {
    // SAFETY: delegates to `sift_agg_input_add_*` under `c_try`.
    unsafe {
        if sift_rs_win_is_value_kind(kind) {
            let slot = c_try(|| sift_agg_input_add_text(inp, v))?;
            if slot >= 0 {
                return Ok(slot);
            }
            c_try(|| sift_agg_input_add_value(inp, v))
        } else {
            c_try(|| sift_agg_input_add_var(inp, v))
        }
    }
}

unsafe fn lag_value(
    n: *const c_void,
    typid: u32,
    arg_type: u32,
    fs: &mut CSiftWinFuncSpec,
) -> Result<bool, SiftError> {
    if node_tag(n.cast()) != PWT_TAG_CONST {
        return Ok(false);
    }
    let cf = node_fields(1, n)?;
    if (cf[0] as u32) != typid {
        return Ok(false);
    }
    if cf[1] != 0 {
        return Ok(true);
    }
    if arg_type == SVEC_NUM64 || arg_type == SVEC_NUM128 {
        return Ok(false);
    }
    // SAFETY: `fs` is valid.
    unsafe {
        fs.has_default = true;
        if typid == FLOAT8OID {
            fs.default_val = CSiftWinVal::from_f64(f64::from_bits(cf[2]));
        } else if typid == FLOAT4OID {
            fs.default_val = CSiftWinVal::from_f64(f4_datum_wide(cf[2]));
        } else if typid == BOOLOID {
            fs.default_val = CSiftWinVal::from_i64(i64::from((cf[2] & 0xff) != 0));
        } else if arg_type == SVEC_STRVIEW || arg_type == SVEC_DATUM {
            let (len, byval) = pg_type_len_byval(typid)?;
            let cp = c_try(|| datumCopy(cf[2], byval, i32::from(len)))?;
            fs.default_val = CSiftWinVal::from_i64(cp as i64);
        } else if typid == INT2OID {
            fs.default_val = CSiftWinVal::from_i64(i64::from(cf[2] as i16));
        } else if typid == INT4OID || typid == DATEOID {
            fs.default_val = CSiftWinVal::from_i64(i64::from(cf[2] as i32));
        } else {
            fs.default_val = CSiftWinVal::from_i64(cf[2] as i64);
        }
    }
    Ok(true)
}

pub unsafe fn win_pg_catalog_name(wf: *const c_void) -> Result<*mut core::ffi::c_char, SiftError> {
    let fnoid = node_fields(9, wf)?[0] as u32;
    // SAFETY: checks `pg_catalog` namespace and looks up function name.
    unsafe {
        if c_try(|| get_func_namespace(fnoid))? != PG_CATALOG_NAMESPACE {
            return Ok(ptr::null_mut());
        }
        c_try(|| get_func_name(fnoid))
    }
}

unsafe fn kind_of(wf: *const c_void) -> Result<Option<u32>, SiftError> {
    // SAFETY: looks up `pg_catalog` function name and maps to `SiftWinFuncKind`.
    unsafe {
        let name = win_pg_catalog_name(wf)?;
        let mut k = 0u32;
        if name.is_null() || !sift_rs_win_func_kind_by_name(name, &raw mut k) {
            return Ok(None);
        }
        Ok(Some(k))
    }
}

unsafe fn int4_arg(
    inp: *mut CSiftAggInput,
    n: *const c_void,
    fs: &mut CSiftWinFuncSpec,
    slot_out: &mut c_int,
) -> Result<bool, SiftError> {
    let tag = node_tag(n.cast());
    // SAFETY: populates constant or Var int4 argument in `fs`.
    unsafe {
        if tag == PWT_TAG_CONST {
            let cf = node_fields(1, n)?;
            if (cf[0] as u32) != INT4OID {
                return Ok(false);
            }
            fs.nth_const = true;
            fs.nth_null = cf[1] != 0;
            fs.nth_val = if cf[1] != 0 {
                0
            } else {
                i64::from(cf[2] as i32)
            };
            return Ok(true);
        }
        if tag == PWT_TAG_VAR {
            let slot = c_try(|| sift_agg_input_add_var(inp, n))?;
            if slot < 0 || (*inp).col[slot as usize].typid != INT4OID {
                return Ok(false);
            }
            *slot_out = slot;
            return Ok(true);
        }
    }
    Ok(false)
}

pub unsafe fn sift_agg_win_order_free(w: *const CSiftWindowSpec) -> bool {
    // SAFETY: delegates to pure Rust `sift_rs_win_order_free`.
    unsafe { sift_rs_win_order_free(w) }
}

pub unsafe fn sift_agg_win_func_spec(
    inp: *mut CSiftAggInput,
    wf: *const c_void,
    fr: *const CSiftWinFrameSpec,
    s: *mut CSiftAggWindowSpec,
    f: c_int,
) -> bool {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let fu = f as usize;
            let fs = (*s).win.funcs.add(fu);
            *fs = core::mem::zeroed();
            *(*s).arg_slot.add(fu) = -1;
            *(*s).arg2_slot.add(fu) = -1;
            let wff = node_fields(9, wf)?;
            let wintype = wff[1] as u32;
            let winstar = wff[3] != 0;
            let args: *const sift_abi::PgList = u64_p(wff[4]);
            let nargs = list_len(args);
            if wff[5] != 0 {
                return Ok(false);
            }
            let Some(mut kind) = kind_of(wf)? else {
                return Ok(false);
            };
            if kind == SWIN_COUNT && winstar {
                kind = SWIN_COUNT_STAR;
            }
            (*fs).kind = kind;
            if kind >= SWIN_COUNT_STAR
                || matches!(kind, SWIN_FIRST_VALUE | SWIN_LAST_VALUE | SWIN_NTH_VALUE)
            {
                (*fs).range_frame = (*fr).range;
                (*fs).rows_frame = (*fr).rows_frame;
                (*fs).frame_start = (*fr).frame_start;
                (*fs).frame_end = (*fr).frame_end;
            }
            if kind == SWIN_NTILE {
                if nargs != 1
                    || !int4_arg(
                        inp,
                        list_nth_ptr(args, 0),
                        &mut *(fs),
                        &mut *((*s).arg_slot.add(fu)),
                    )?
                {
                    return Ok(false);
                }
                if !(*fs).nth_const {
                    *(*s).arg_typid.add(fu) = INT4OID;
                    (*fs).arg_type = SVEC_I32;
                    (*fs).arg_typid = INT4OID;
                }
                *(*s).res_typid.add(fu) = INT4OID;
                return Ok(wintype == INT4OID);
            }
            let no_arg_kind = nargs == 0 || winstar;
            if matches!(
                kind,
                SWIN_ROW_NUMBER
                    | SWIN_RANK
                    | SWIN_DENSE_RANK
                    | SWIN_PERCENT_RANK
                    | SWIN_CUME_DIST
                    | SWIN_COUNT_STAR
            ) {
                if !no_arg_kind || nargs > 0 {
                    return Ok(false);
                }
                let rt = sift_rs_win_func_result_oid(kind, 0);
                *(*s).res_typid.add(fu) = rt;
                return Ok(wintype == rt);
            }
            let expected_bad = if kind == SWIN_NTH_VALUE {
                nargs != 2
            } else {
                kind != SWIN_LAG && kind != SWIN_LEAD && nargs != 1
            };
            if no_arg_kind || expected_bad || nargs > 3 {
                return Ok(false);
            }
            let a = list_nth_ptr(args, 0);
            if node_tag(a.cast()) != PWT_TAG_VAR {
                return Ok(false);
            }
            let slot = add_arg_col(inp, a, kind)?;
            if slot < 0 || !sift_rs_win_arg_vec_ok(kind, (*inp).col[slot as usize].r#type) {
                return Ok(false);
            }
            let col = &(*inp).col[slot as usize];
            *(*s).arg_slot.add(fu) = slot;
            *(*s).arg_typid.add(fu) = col.typid;
            *(*s).arg_scale.add(fu) = col.scale;
            (*fs).arg_type = col.r#type;
            (*fs).arg_typid = col.typid;
            (*fs).arg_scale = col.scale;
            if !sift_rs_win_func_arg_type_ok(kind, col.typid) {
                return Ok(false);
            }
            if kind == SWIN_NTH_VALUE
                && !int4_arg(
                    inp,
                    list_nth_ptr(args, 1),
                    &mut *(fs),
                    &mut *((*s).arg2_slot.add(fu)),
                )?
            {
                return Ok(false);
            }
            if kind == SWIN_LAG || kind == SWIN_LEAD {
                (*fs).offset = 1;
                if nargs > 1 {
                    let off = list_nth_ptr(args, 1);
                    if node_tag(off.cast()) != PWT_TAG_CONST {
                        return Ok(false);
                    }
                    let cf = node_fields(1, off)?;
                    let max_off =
                        sift_host_limit_get(c"win_offset".as_ptr(), SIFT_WIN_MAX_OFFSET) as i32;
                    let ov = cf[2] as i32;
                    if cf[1] != 0 || (cf[0] as u32) != INT4OID || ov < 0 || ov > max_off {
                        return Ok(false);
                    }
                    (*fs).offset = ov as u32;
                }
                if nargs > 2
                    && !lag_value(
                        list_nth_ptr(args, 2),
                        *(*s).arg_typid.add(fu),
                        (*fs).arg_type,
                        &mut *(fs),
                    )?
                {
                    return Ok(false);
                }
            }
            let rt = sift_rs_win_func_result_oid(kind, *(*s).arg_typid.add(fu));
            *(*s).res_typid.add(fu) = rt;
            Ok(wintype == rt)
        })
    }
}
