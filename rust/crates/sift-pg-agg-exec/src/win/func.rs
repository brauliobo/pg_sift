use crate::abi::bridges::{sift_rs_win_func_kind_by_name, sift_rs_win_func_result_oid};
use crate::abi::par::{PWT_TAG_CONST, PWT_TAG_VAR};
use crate::abi::pg_leaves::{
    c_try, datum_copy_try, get_func_namespace, list_len, list_nth_ptr, node_fields, node_tag, pg_type_len_byval,
    pwt_pg_entry, u64_p,
};
use crate::abi::vec::{SVEC_DATUM, SVEC_I32, SVEC_NUM64, SVEC_NUM128, SVEC_STRVIEW};
use crate::abi::win_topn::CSiftWinFrameSpec;
use crate::c::sift_host_limit_get;
use crate::consts::{BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, PG_CATALOG_NAMESPACE};
use crate::host::{sift_agg_input_add_text, sift_agg_input_add_value, sift_agg_input_add_var};
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::unnest::leaf::CSiftAggWindowSpec;
use crate::win::stream_abi::{
    CSiftWinFuncSpec, CSiftWinVal, SIFT_WIN_MAX_OFFSET, SWIN_COUNT, SWIN_COUNT_STAR, SWIN_CUME_DIST, SWIN_DENSE_RANK,
    SWIN_FIRST_VALUE, SWIN_LAG, SWIN_LAST_VALUE, SWIN_LEAD, SWIN_NTH_VALUE, SWIN_NTILE, SWIN_PERCENT_RANK, SWIN_RANK,
    SWIN_ROW_NUMBER,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::planner::live;
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::get_func_name;
#[inline]
fn f4_datum_wide(d: u64) -> f64 {
    f64::from(f32::from_bits(d as u32))
}
fn add_arg_col(inp: &mut CSiftAggInput, v: PgRef<'_, c_void>, kind: u32) -> Result<i32, SiftError> {
    let inp_p = ptr::from_mut(inp);
    unsafe {
        if sift_agg_exec::win::plan::win_func_is_value_kind(kind) {
            let slot = c_try(|| sift_agg_input_add_text(inp_p, v.as_ptr().cast()))?;
            if slot >= 0 {
                return Ok(slot);
            }
            c_try(|| sift_agg_input_add_value(inp_p, v.as_ptr().cast()))
        } else {
            c_try(|| sift_agg_input_add_var(inp_p, v.as_ptr().cast()))
        }
    }
}
pub(super) fn default_constant(n: PgRef<'_, c_void>, typid: u32) -> Result<Option<[u64; 8]>, SiftError> {
    if node_tag(unsafe { PgRef::from_raw(n.as_ptr().cast()) }) != PWT_TAG_CONST {
        return Ok(None);
    }
    let cf = node_fields::constant(unsafe { live(n.as_ptr())? });
    if (cf[0] as u32) != typid {
        return Ok(None);
    }
    Ok(Some(cf))
}
fn lag_value(n: PgRef<'_, c_void>, typid: u32, arg_type: u32, fs: &mut CSiftWinFuncSpec) -> Result<bool, SiftError> {
    let Some(cf) = default_constant(n, typid)? else { return Ok(false) };
    if cf[1] != 0 {
        return Ok(true);
    }
    if arg_type == SVEC_NUM64 || arg_type == SVEC_NUM128 {
        return Ok(false);
    }
    unsafe {
        let value = cf[2];
        fs.has_default = true;
        if typid == FLOAT8OID {
            fs.default_val = CSiftWinVal::from_f64(f64::from_bits(value));
        } else if typid == FLOAT4OID {
            fs.default_val = CSiftWinVal::from_f64(f4_datum_wide(value));
        } else if typid == BOOLOID {
            fs.default_val = CSiftWinVal::from_i64(i64::from((value & 0xff) != 0));
        } else if arg_type == SVEC_STRVIEW || arg_type == SVEC_DATUM {
            let (len, byval) = pg_type_len_byval(typid)?;
            let cp = datum_copy_try(value, byval, i32::from(len))?;
            fs.default_val = CSiftWinVal::from_i64(cp as i64);
        } else if typid == INT2OID {
            fs.default_val = CSiftWinVal::from_i64(i64::from(value as i16));
        } else if typid == INT4OID || typid == DATEOID {
            fs.default_val = CSiftWinVal::from_i64(i64::from(value as i32));
        } else {
            fs.default_val = CSiftWinVal::from_i64(value as i64);
        }
    }
    Ok(true)
}
pub fn win_pg_catalog_name(wf: PgRef<'_, c_void>) -> Result<*mut core::ffi::c_char, SiftError> {
    let fnoid = node_fields::window(unsafe { live(wf.as_ptr())? })[0] as u32;
    unsafe {
        if c_try(|| get_func_namespace(fnoid))? != PG_CATALOG_NAMESPACE {
            return Ok(ptr::null_mut());
        }
        c_try(|| get_func_name(fnoid))
    }
}
fn kind_of(wf: PgRef<'_, c_void>) -> Result<Option<u32>, SiftError> {
    unsafe {
        let name = win_pg_catalog_name(wf)?;
        if name.is_null() {
            return Ok(None);
        }
        Ok(sift_rs_win_func_kind_by_name(core::ffi::CStr::from_ptr(name)))
    }
}
fn int4_arg(
    inp: &mut CSiftAggInput,
    n: PgRef<'_, c_void>,
    fs: &mut CSiftWinFuncSpec,
    slot_out: &mut c_int,
) -> Result<bool, SiftError> {
    let tag = node_tag(unsafe { PgRef::from_raw(n.as_ptr().cast()) });
    unsafe {
        if tag == PWT_TAG_CONST {
            let cf = node_fields::constant(live(n.as_ptr())?);
            if (cf[0] as u32) != INT4OID {
                return Ok(false);
            }
            fs.nth_const = true;
            fs.nth_null = cf[1] != 0;
            fs.nth_val = if cf[1] != 0 { 0 } else { i64::from(cf[2] as i32) };
            return Ok(true);
        }
        if tag == PWT_TAG_VAR {
            let slot = c_try(|| sift_agg_input_add_var(ptr::from_mut(inp), n.as_ptr().cast()))?;
            if slot < 0 || inp.col[slot as usize].typid != INT4OID {
                return Ok(false);
            }
            *slot_out = slot;
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn sift_agg_win_func_spec(
    inp: &mut CSiftAggInput,
    wf: PgRef<'_, c_void>,
    fr: &CSiftWinFrameSpec,
    s: &mut CSiftAggWindowSpec,
    f: c_int,
) -> bool {
    unsafe {
        pwt_pg_entry(|| {
            let fu = f as usize;
            let fs = &mut *s.win.funcs.add(fu);
            *fs = FromZeros::new_zeroed();
            *s.arg_slot.add(fu) = -1;
            *s.arg2_slot.add(fu) = -1;
            let wff = node_fields::window(live(wf.as_ptr())?);
            let wintype = wff[1] as u32;
            let winstar = wff[3] != 0;
            let args: *const PgList = u64_p(wff[4]);
            let nargs = list_len(args.cast::<PgList>().as_ref());
            if wff[5] != 0 {
                return Ok(false);
            }
            let Some(mut kind) = kind_of(wf)? else {
                return Ok(false);
            };
            if kind == SWIN_COUNT && winstar {
                kind = SWIN_COUNT_STAR;
            }
            fs.kind = kind;
            if kind >= SWIN_COUNT_STAR || matches!(kind, SWIN_FIRST_VALUE | SWIN_LAST_VALUE | SWIN_NTH_VALUE) {
                fs.range_frame = fr.range;
                fs.rows_frame = fr.rows_frame;
                fs.frame_start = fr.frame_start;
                fs.frame_end = fr.frame_end;
            }
            if kind == SWIN_NTILE {
                let Some(a0) = PgRef::from_raw(list_nth_ptr(args.as_ref(), 0).cast()) else { return Ok(false) };
                if nargs != 1 || !int4_arg(inp, a0, fs, &mut *s.arg_slot.add(fu))? {
                    return Ok(false);
                }
                if !fs.nth_const {
                    *s.arg_typid.add(fu) = INT4OID;
                    fs.arg_type = SVEC_I32;
                    fs.arg_typid = INT4OID;
                }
                *s.res_typid.add(fu) = INT4OID;
                return Ok(wintype == INT4OID);
            }
            let no_arg_kind = nargs == 0 || winstar;
            if matches!(
                kind,
                SWIN_ROW_NUMBER | SWIN_RANK | SWIN_DENSE_RANK | SWIN_PERCENT_RANK | SWIN_CUME_DIST | SWIN_COUNT_STAR
            ) {
                if !no_arg_kind || nargs > 0 {
                    return Ok(false);
                }
                let rt = sift_rs_win_func_result_oid(kind, 0);
                *s.res_typid.add(fu) = rt;
                return Ok(wintype == rt);
            }
            let expected_bad =
                if kind == SWIN_NTH_VALUE { nargs != 2 } else { kind != SWIN_LAG && kind != SWIN_LEAD && nargs != 1 };
            if no_arg_kind || expected_bad || nargs > 3 {
                return Ok(false);
            }
            let Some(a_ref) = PgRef::from_raw(list_nth_ptr(args.as_ref(), 0).cast::<c_void>()) else {
                return Ok(false);
            };
            if node_tag(PgRef::from_raw(a_ref.as_ptr().cast())) != PWT_TAG_VAR {
                return Ok(false);
            }
            let slot = add_arg_col(inp, a_ref, kind)?;
            if slot < 0 || !sift_agg_exec::win::plan::win_func_arg_vec_ok(kind, inp.col[slot as usize].r#type) {
                return Ok(false);
            }
            let col = &inp.col[slot as usize];
            *s.arg_slot.add(fu) = slot;
            *s.arg_typid.add(fu) = col.typid;
            *s.arg_scale.add(fu) = col.scale;
            fs.arg_type = col.r#type;
            fs.arg_typid = col.typid;
            fs.arg_scale = col.scale;
            if !sift_agg_exec::win::frame_math::win_func_arg_type_ok(kind, col.typid) {
                return Ok(false);
            }
            if kind == SWIN_NTH_VALUE {
                let Some(a1) = PgRef::from_raw(list_nth_ptr(args.as_ref(), 1).cast()) else { return Ok(false) };
                if !int4_arg(inp, a1, fs, &mut *s.arg2_slot.add(fu))? {
                    return Ok(false);
                }
            }
            if kind == SWIN_LAG || kind == SWIN_LEAD {
                fs.offset = 1;
                if nargs > 1 {
                    let off = list_nth_ptr(args.cast::<PgList>().as_ref(), 1);
                    if node_tag(PgRef::from_raw(off.cast())) != PWT_TAG_CONST {
                        return Ok(false);
                    }
                    let cf = node_fields::constant(live(off)?);
                    let max_off = sift_host_limit_get(c"win_offset".as_ptr(), SIFT_WIN_MAX_OFFSET) as i32;
                    let ov = cf[2] as i32;
                    if cf[1] != 0 || (cf[0] as u32) != INT4OID || ov < 0 || ov > max_off {
                        return Ok(false);
                    }
                    fs.offset = ov as u32;
                }
                if nargs > 2 {
                    let Some(a2) = PgRef::from_raw(list_nth_ptr(args.as_ref(), 2).cast()) else { return Ok(false) };
                    if !lag_value(a2, *s.arg_typid.add(fu), fs.arg_type, fs)? {
                        return Ok(false);
                    }
                }
            }
            let rt = sift_rs_win_func_result_oid(kind, *s.arg_typid.add(fu));
            *s.res_typid.add(fu) = rt;
            Ok(wintype == rt)
        })
    }
}
