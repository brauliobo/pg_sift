use crate::am::index_options::{CSiftColRel, SIFT_COL_PRESENT_ALL, SIFT_COL_PRESENT_NULLABLE};
use crate::am::relation_access::{
    attribute_info, sift_cpg_mcxt_current, sift_cpg_palloc, sift_r3_raise_err_try,
};
use crate::am::relation_schema::build_rel_with_inner;
use crate::host::agg::{sift_rs_col_bpchar_pad_spaces, sift_rs_col_bpchar_trimmed_len};
use crate::host::sys::sift_col_present_attrs;
use crate::host::types::CScanKeyView;
use crate::leaves::{access, values};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::{IndexPath, OpExpr, ScanKeyData};
use sift_abi::pg::{
    BOOLOID, BPCHAROID, BYTEAOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID,
    TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, UUIDOID, VARCHAROID,
};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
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
unsafe fn pred_key_value_inner(
    argtype: u32,
    typmod: i32,
    d: usize,
    v: &mut SiftColValue,
) -> Result<(), SiftError> {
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
                let mut len = sift_rs_col_bpchar_trimmed_len(s, c_i1 as i32);
                let char_len = host_out(0i64, |o, eb| {
                    access::sift_cm_text_length((s as *mut u8).cast(), len as i64, o, eb)
                })?;
                let pad = sift_rs_col_bpchar_pad_spaces(typmod, char_len as i32);
                if pad > 0 {
                    let buf = host_out(ptr::null_mut(), |o, eb| {
                        sift_cpg_palloc(
                            sift_cpg_mcxt_current().cast(),
                            (len + pad) as usize,
                            false,
                            o,
                            eb,
                        )
                    })?;
                    sift_pg_base::guard::copy_opt(
                        s.cast::<u8>(),
                        buf.cast::<u8>(),
                        len.max(0) as usize,
                    );
                    sift_pg_base::guard::opt_slice_mut(
                        buf.cast::<u8>().add(len as usize),
                        pad.max(0) as usize,
                    )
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
                let msg = sift_pg_base::cstr::cstring_lossy(std::format!(
                    "sift_col: no scan on a key of type {argtype}"
                ));
                host_result!(sift_r3_raise_err_try(
                    0,
                    msg.as_ptr(),
                    ptr::null(),
                    ptr::null()
                ))?;
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_r3_pred_numeric_fits_try(scale: c_int, val: usize) -> Result<bool, SiftError> {
    host_out(false, |o, eb| unsafe {
        values::sift_cm_types_numeric_fits(val as u64, i64::from(scale), o, eb)
    })
}
pub unsafe fn sift_r3_pred_numeric_key_try(
    scale: c_int,
    val: usize,
    round: c_int,
) -> Result<i64, SiftError> {
    unsafe {
        let mut key = 0i64;
        if round == 0 && crate::host::sys::sift_col_numeric_key_exact(scale, val, &mut key) {
            return Ok(key);
        }
        host_out(0i64, |o, eb| {
            values::sift_cm_types_numeric_key_slow(
                val as u64,
                i64::from(scale),
                i64::from(round),
                o,
                eb,
            )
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
        crate::host::f1::sift_rs_colw_test(
            def,
            coltype,
            op,
            1,
            &arg,
            &nul,
            sift_cpg_mcxt_current(),
            buf.cast(),
        )?;
        Ok(buf.cast())
    }
}
pub unsafe fn sift_r3_pred_text_datum_bytes_try(
    d: usize,
) -> Result<(*const c_char, c_int), SiftError> {
    let (mut c_i1, mut c_p0) = (0i64, ptr::null_mut());
    unsafe { host_result!(access::sift_cm_payload(d as u64, &mut c_p0, &mut c_i1))? };
    Ok((c_p0.cast(), c_i1 as c_int))
}
pub unsafe fn sift_r3_pred_or_consts_try(
    q: *const sift_abi::PgNode,
    opno: *mut u32,
    vals: *mut *mut usize,
    nvals: *mut c_int,
) -> Result<*const sift_abi::handles::Var, SiftError> {
    unsafe {
        let (mut is_op, mut var_p, mut op_u, mut val_u) = (false, ptr::null_mut(), 0u64, 0u64);
        host_result!(access::sift_cm_or_constant(
            q as *mut _,
            &mut var_p,
            &mut is_op,
            &mut op_u,
            &mut val_u,
        ))?;
        if var_p.is_null() {
            return Ok(ptr::null());
        }
        *opno = op_u as u32;
        if is_op {
            let p = crate::pg_prim::palloc_cur_res::<usize>(1, false)?;
            *p = val_u as usize;
            *vals = p;
            *nvals = 1;
            return Ok(var_p.cast());
        }
        let (mut elemtype, mut el, mut nl, mut n) = (0u32, ptr::null_mut(), ptr::null_mut(), 0);
        host_result!(sift_r3_pred_deconstruct_array_try(
            val_u as usize,
            &mut elemtype,
            &mut el,
            &mut nl,
            &mut n,
        ))?;
        let mut out_n = 0usize;
        for i in 0..n as usize {
            if !*nl.add(i) {
                el.add(out_n).write(*el.add(i));
                out_n += 1;
            }
        }
        *vals = el;
        *nvals = out_n as c_int;
        Ok(var_p.cast())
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
pub unsafe fn sift_r3_rel_desc_attname(
    desc: *mut sift_abi::PgTupleDesc,
    attno: c_int,
) -> *const c_char {
    let aq = unsafe { attribute_info(desc, attno as i16) };
    aq.name
}
pub unsafe fn sift_r3_rel_present_layouts_try(index: *mut HostRel, layouts_out: *mut u32) {
    unsafe {
        *layouts_out = sift_col_present_attrs(index.cast(), SIFT_COL_PRESENT_NULLABLE);
        layouts_out.add(1).write(0);
        layouts_out
            .add(2)
            .write(sift_col_present_attrs(index.cast(), SIFT_COL_PRESENT_ALL));
    }
}
pub(super) unsafe fn alloc_arr<T>(
    cx: *mut sift_abi::HostMemCtx,
    count: usize,
    zero: bool,
) -> Result<*mut T, SiftError> {
    let bytes = count
        .checked_mul(core::mem::size_of::<T>())
        .ok_or_else(|| SiftError::oom("allocation size overflow", ""))?;
    let p = host_out(ptr::null_mut(), |o, eb| unsafe {
        sift_cpg_palloc(cx, bytes, zero, o, eb)
    })?;
    Ok(p.cast())
}
pub unsafe fn build_rel_with_rs(
    index: *mut HostRel,
    mcxt: *mut sift_abi::HostMemCtx,
    present: u32,
) -> Result<*mut CSiftColRel, SiftError> {
    unsafe {
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcxt);
        build_rel_with_inner(index, mcxt, present)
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
