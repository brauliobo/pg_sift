use crate::am::index_options::{SIFT_COL_PRESENT_ALL, SIFT_COL_PRESENT_NULLABLE};
use crate::am::relation_access::{attribute_info, sift_cpg_mcxt_current, sift_cpg_palloc, sift_r3_raise_err_try};
use crate::host::agg::sift_rs_col_bpchar_pad_spaces;
use crate::host::sys::sift_col_present_attrs;
use crate::host::types::CScanKeyView;
use crate::leaves::{access, values};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::{
    BOOLOID, BPCHAROID, BYTEAOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID,
    TIMESTAMPTZOID, UUIDOID, VARCHAROID,
};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
use sift_pg_base::sys::pg::{IndexPath, OpExpr, ScanKeyData};
use sift_pg_core::abi::SiftColDef;
use sift_pg_core::sys::root::col::abi::{SiftColValue, SiftColWTest};
pub unsafe fn sift_r3_pred_key_value_try(
    argtype: u32,
    typmod: i32,
    d: usize,
    out_v: *mut SiftColValue,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *out_v = sift_pg_base::zero::FromZeros::new_zeroed();
            pred_key_value_inner(argtype, typmod, d, &mut *out_v)
        })
    }
}
unsafe fn pred_key_value_inner(argtype: u32, typmod: i32, d: usize, v: &mut SiftColValue) -> Result<(), SiftError> {
    unsafe {
        match argtype {
            INT2OID => v.v.i = d as i16 as i64,
            INT4OID | DATEOID => v.v.i = d as i32 as i64,
            INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => v.v.i = d as i64,
            BOOLOID => v.v.i = ((d & 0xff) != 0) as i64,
            FLOAT4OID => v.v.f = sift_pg_base::pg::float4::wide(f32::from_bits(d as u32)),
            FLOAT8OID => v.v.f = f64::from_bits(d as u64),
            TEXTOID | VARCHAROID | BYTEAOID => {
                let (mut c_i1, mut c_p0) = (0i64, ptr::null_mut());
                host_result!(access::sift_cm_payload(d as u64, &mut c_p0, &mut c_i1))?;
                v.v.s = c_p0.cast();
                v.len = c_i1 as u32;
            }
            BPCHAROID => {
                let (mut c_i1, mut c_p0) = (0i64, ptr::null_mut());
                host_result!(access::sift_cm_payload(d as u64, &mut c_p0, &mut c_i1))?;
                let mut s: *const c_char = c_p0.cast();
                let bytes = sift_pg_base::guard::opt_slice(s.cast::<u8>(), c_i1.max(0) as usize);
                let mut len = sift_col_am::am_orch::bpchar_trimmed_len(bytes) as i32;
                let char_len =
                    host_out(0i64, |o, eb| access::sift_cm_text_length((s as *mut u8).cast(), len as i64, o, eb))?;
                let pad = sift_rs_col_bpchar_pad_spaces(typmod, char_len as i32);
                if pad > 0 {
                    let buf = host_out(ptr::null_mut(), |o, eb| {
                        sift_cpg_palloc(sift_cpg_mcxt_current().cast(), (len + pad) as usize, false, o, eb)
                    })?;
                    sift_pg_base::guard::copy_opt(s.cast::<u8>(), buf.cast::<u8>(), len.max(0) as usize);
                    sift_pg_base::guard::opt_slice_mut(buf.cast::<u8>().add(len as usize), pad.max(0) as usize)
                        .fill(b' ');
                    s = buf.cast();
                    len += pad;
                }
                v.v.s = s;
                v.len = len as u32;
            }
            UUIDOID => {
                v.v.s = d as *const c_char;
                v.len = 16;
            }
            _ => {
                let msg =
                    sift_pg_base::cstr::cstring_lossy(std::format!("sift_col: no scan on a key of type {argtype}"));
                host_result!(sift_r3_raise_err_try(0, msg.as_ptr(), ptr::null(), ptr::null()))?;
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_r3_pred_numeric_fits_try(scale: c_int, val: usize) -> Result<bool, SiftError> {
    host_out(false, |o, eb| unsafe { values::sift_cm_types_numeric_fits(val as u64, i64::from(scale), o, eb) })
}
pub unsafe fn sift_r3_pred_numeric_key_try(scale: c_int, val: usize, round: c_int) -> Result<i64, SiftError> {
    unsafe {
        let exact = (round == 0).then(|| crate::host::sys::sift_col_numeric_key_exact(scale, val)).flatten();
        if let Some(key) = exact {
            return Ok(key);
        }
        host_out(0i64, |o, eb| {
            values::sift_cm_types_numeric_key_slow(val as u64, i64::from(scale), i64::from(round), o, eb)
        })
    }
}
pub unsafe fn sift_r3_pred_shape_test_try(
    def: *const SiftColDef,
    coltype: u32,
    op: c_int,
    arg: usize,
) -> Result<*const c_char, SiftError> {
    unsafe {
        let buf = crate::pg_prim::palloc_cur_res::<SiftColWTest>(1, false)?;
        let nul = false;
        crate::host::f1::sift_rs_colw_test(def, coltype, op, 1, &arg, &nul, sift_cpg_mcxt_current(), buf.cast())?;
        Ok(buf.cast())
    }
}
pub unsafe fn sift_r3_pred_text_datum_bytes_try(d: usize) -> Result<(*const c_char, c_int), SiftError> {
    let (mut c_i1, mut c_p0) = (0i64, ptr::null_mut());
    unsafe { host_result!(access::sift_cm_payload(d as u64, &mut c_p0, &mut c_i1))? };
    Ok((c_p0.cast(), c_i1 as c_int))
}
#[derive(Debug)]
pub(super) struct OrConstants<'a> {
    pub var: &'a sift_pg_base::sys::pg::Var,
    pub opno: u32,
    pub values: Option<sift_pg_base::pg::PgSlice<'a, usize>>,
}

/// The expression and the current allocation context must remain live for the result.
pub(super) unsafe fn or_constants(q: &sift_abi::PgNode) -> Result<Option<OrConstants<'_>>, SiftError> {
    use sift_pg_base::pg::{McxtOps, McxtRef, PgSlice};
    unsafe {
        let (mut is_op, mut var, mut op, mut value) = (false, ptr::null_mut(), 0u64, 0u64);
        host_result!(access::sift_cm_or_constant(q.as_ptr().cast(), &mut var, &mut is_op, &mut op, &mut value))?;
        let Some(var) = var.cast::<sift_pg_base::sys::pg::Var>().as_ref() else { return Ok(None) };
        let values = if is_op {
            Some(McxtRef::from_raw(ptr::null_mut()).copy_slice(&[value as usize])?)
        } else {
            let (mut ty, mut el, mut nl, mut n) = (0, ptr::null_mut(), ptr::null_mut(), 0);
            host_result!(sift_r3_pred_deconstruct_array_try(value as usize, &mut ty, &mut el, &mut nl, &mut n))?;
            let nulls = PgSlice::from_raw(ptr::slice_from_raw_parts_mut(nl, n as usize));
            let elems = sift_pg_base::guard::opt_slice_mut(el.cast::<core::mem::MaybeUninit<usize>>(), n as usize);
            let mut used = 0;
            for (i, &null) in nulls.as_deref().unwrap_or_default().iter().enumerate() {
                if !null {
                    elems[used] = elems[i];
                    used += 1;
                }
            }
            // Only non-null datums are initialized in the compacted prefix.
            PgSlice::from_raw(ptr::slice_from_raw_parts_mut(el, used))
        };
        Ok(Some(OrConstants { var, opno: op as u32, values }))
    }
}
pub unsafe fn sift_r3_pred_key_leaf_try(
    func: unsafe extern "C" fn(*const c_void, c_int, *const c_char, c_int) -> c_int,
    arg: *const c_void,
    attno: c_int,
    key: *const c_char,
    len: c_int,
) -> Result<c_int, SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| func(arg, attno, key, len)) }
}
pub unsafe fn sift_r3_rel_desc_attname(desc: *mut sift_abi::PgTupleDesc, attno: c_int) -> *const c_char {
    let aq = unsafe { attribute_info(desc, attno as i16) };
    aq.name
}
pub fn sift_r3_rel_present_layouts_try(index: &HostRel) -> [u32; 3] {
    unsafe {
        [
            sift_col_present_attrs(index.as_ptr().cast(), SIFT_COL_PRESENT_NULLABLE),
            0,
            sift_col_present_attrs(index.as_ptr().cast(), SIFT_COL_PRESENT_ALL),
        ]
    }
}
sift_pg_base::pg_status! {
    pub fn sift_r3_pred_coll_deterministic_try(collid: u32, out_det: *mut bool);
    pub fn sift_r3_pred_extract_scankey_try(keys: *const ScanKeyData, idx: c_int, idesc: *mut sift_abi::PgTupleDesc, out: *mut CScanKeyView);
}
sift_pg_base::pg_extern! {
    pub fn sift_r3_pred_date_midnight_try(totype: u32, day: i32, out_ts: *mut i64, err: *mut SiftErrBuf) -> SiftStatus;
}
sift_pg_base::pg_extern! {
    pub fn sift_r3_pred_ts_to_tz_try(d: usize, out_tz: *mut i64, out_overflow: *mut c_int, err: *mut SiftErrBuf) -> SiftStatus;
}
unsafe extern "C" {
    pub fn sift_r3_pred_db_encoding_allows_like() -> bool;
    pub fn sift_r3_pred_hash_bytes(data: *const u8, len: c_int) -> u32;
}
sift_pg_base::pg_status! {
    pub fn sift_r3_pred_tz_to_date_try(d: usize, out_day: *mut i32, out_valid_neighbors: *mut bool);
    pub fn sift_r3_pred_deconstruct_array_try(arr_datum: usize, out_elemtype: *mut u32, out_elems: *mut *mut usize, out_nulls: *mut *mut bool, out_n: *mut c_int);
    pub fn sift_r3_pred_handed_sel_try(root: *mut sift_abi::HostPlannerInfo, path: *const IndexPath, infix: bool, out_sel: *mut f64);
    pub fn sift_r3_pred_eq_info_try(eq: *const OpExpr, out_collid: *mut u32, out_basetype: *mut u32, out_typmod: *mut i32, out_val: *mut usize);
}
