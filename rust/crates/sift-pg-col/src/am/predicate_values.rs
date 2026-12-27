use crate::am::relation_access::attribute_info;
use crate::leaves::access;
use crate::leaves::values;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use crate::am::index_options::{CSiftColRel, SIFT_COL_PRESENT_ALL, SIFT_COL_PRESENT_NULLABLE};
use crate::am::relation_access::{
    sift_cpg_mcxt_current, sift_cpg_mcxt_switch, sift_cpg_palloc, sift_r3_raise_err_try,
};
use crate::am::relation_schema::build_rel_with_inner;
use crate::host::agg::{sift_rs_col_bpchar_pad_spaces, sift_rs_col_bpchar_trimmed_len};
use crate::host::sys::sift_col_present_attrs;
use crate::host::types::CScanKeyView;

use sift_abi::pg::{
    BOOLOID, BPCHAROID, BYTEAOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID,
    TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, UUIDOID, VARCHAROID,
};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_core::abi::SiftColDef;
use sift_pg_core::sys::root::col::abi::{SiftColValue, SiftColWTest};

// ---- col_am_preds.rs + col_am_preds_core.rs host helpers ----

pub unsafe fn sift_r3_pred_key_value_try(
    argtype: u32,
    typmod: i32,
    d: usize,
    out_v: *mut SiftColValue,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        ptr::write_bytes(out_v, 0, 1);
        let v = &mut *out_v;
        match argtype {
            INT2OID => v.v.i = d as i16 as i64,
            INT4OID | DATEOID => v.v.i = d as i32 as i64,
            INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => v.v.i = d as i64,
            BOOLOID => v.v.i = ((d & 0xff) != 0) as i64,
            FLOAT4OID => v.v.f = sift_pg_base::pg::float4::wide(f32::from_bits(d as u32)),
            FLOAT8OID => v.v.f = f64::from_bits(d as u64),
            TEXTOID | VARCHAROID | BYTEAOID => {
                let mut c_i1: i64 = 0;
                let mut c_p0 = ptr::null_mut();
                crate::try_status!(access::sift_cm_payload(d as u64, &mut c_p0, &mut c_i1, err));
                v.v.s = c_p0.cast();
                v.len = c_i1 as u32;
            }
            BPCHAROID => {
                let mut c_i1: i64 = 0;
                let mut c_p0 = ptr::null_mut();
                crate::try_status!(access::sift_cm_payload(d as u64, &mut c_p0, &mut c_i1, err));
                let mut s: *const c_char = c_p0.cast();
                let mut len = sift_rs_col_bpchar_trimmed_len(s, c_i1 as c_int);
                let mut mc_res: i64 = 0;
                crate::try_status!(access::sift_cm_text_length(
                    s as *mut c_void,
                    len as i64,
                    &mut mc_res,
                    err
                ));
                let pad = sift_rs_col_bpchar_pad_spaces(typmod, mc_res as c_int);
                if pad > 0 {
                    let mut buf = ptr::null_mut();
                    crate::try_status!(sift_cpg_palloc(
                        sift_cpg_mcxt_current().cast(),
                        (len + pad) as usize,
                        false,
                        &mut buf,
                        err,
                    ));

                    ptr::copy_nonoverlapping(s.cast::<u8>(), buf.cast::<u8>(), len as usize);
                    ptr::write_bytes(buf.cast::<u8>().add(len as usize), b' ', pad as usize);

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
                let msg = std::ffi::CString::new(std::format!(
                    "sift_col: no scan on a key of type {argtype}"
                ))
                .unwrap();
                return sift_r3_raise_err_try(0, msg.as_ptr(), ptr::null(), ptr::null(), err);
            }
        }
        SiftStatus::Ok
    }
}

pub unsafe fn sift_r3_pred_numeric_fits_try(
    scale: c_int,
    val: usize,
    out_fits: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c_res: bool = false;
    let st =
        unsafe { values::sift_cm_types_numeric_fits(val as u64, scale as i64, &mut c_res, err) };
    if st == SiftStatus::Ok {
        *out_fits = c_res;
    }
    st
}

pub unsafe fn sift_r3_pred_numeric_key_try(
    scale: c_int,
    val: usize,
    round: c_int,
    out_key: &mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut key = 0i64;
    if round == 0 && unsafe { crate::host::sys::sift_col_numeric_key_exact(scale, val, &mut key) } {
        *out_key = key;
        return SiftStatus::Ok;
    }
    let mut c_res: i64 = 0;
    let st = unsafe {
        values::sift_cm_types_numeric_key_slow(
            val as u64,
            scale as i64,
            round as i64,
            &mut c_res,
            err,
        )
    };
    if st == SiftStatus::Ok {
        *out_key = c_res;
    }
    st
}

pub unsafe fn sift_r3_pred_shape_test_try(
    def: *const SiftColDef,
    coltype: u32,
    op: c_int,
    arg: usize,
    out_test: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut buf = ptr::null_mut();
        crate::try_status!(sift_cpg_palloc(
            sift_cpg_mcxt_current().cast(),
            core::mem::size_of::<SiftColWTest>(),
            false,
            &mut buf,
            err,
        ));
        let nul = false;
        let st = crate::guard::run_ffi(err, || {
            crate::host::f1::sift_rs_colw_test(
                def,
                coltype,
                op,
                1,
                &arg,
                &nul,
                sift_cpg_mcxt_current(),
                buf.cast(),
            )
        });
        if st == SiftStatus::Ok {
            *out_test = buf.cast();
        }
        st
    }
}

pub unsafe fn sift_r3_pred_text_datum_bytes_try(
    d: usize,
    out_ptr: *mut *const c_char,
    out_len: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c_i1: i64 = 0;
    let mut c_p0 = ptr::null_mut();
    let st = unsafe { access::sift_cm_payload(d as u64, &mut c_p0, &mut c_i1, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *out_ptr = c_p0.cast();
            *out_len = c_i1 as c_int;
        }
    }
    st
}

pub unsafe fn sift_r3_pred_or_consts_try(
    q: *const c_void,
    opno: *mut u32,
    vals: *mut *mut usize,
    nvals: *mut c_int,
    out_var: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut c_b0: bool = false;
        let mut c_p2 = ptr::null_mut();
        let mut c_u0: u64 = 0;
        let mut c_u1: u64 = 0;
        crate::try_status!(access::sift_cm_or_constant(
            q as *mut c_void,
            &mut c_p2,
            &mut c_b0,
            &mut c_u0,
            &mut c_u1,
            err,
        ));
        if c_p2.is_null() {
            *out_var = ptr::null();
            return SiftStatus::Ok;
        }

        *opno = c_u0 as u32;
        *out_var = c_p2;

        if c_b0 {
            let mut p = ptr::null_mut();
            crate::try_status!(sift_cpg_palloc(
                sift_cpg_mcxt_current().cast(),
                core::mem::size_of::<usize>(),
                false,
                &mut p,
                err,
            ));

            *p.cast::<usize>() = c_u1 as usize;
            *vals = p.cast();
            *nvals = 1;

            return SiftStatus::Ok;
        }
        let mut elemtype = 0u32;
        let mut el = ptr::null_mut();
        let mut nl = ptr::null_mut();
        let mut n = 0;
        crate::try_status!(sift_r3_pred_deconstruct_array_try(
            c_u1 as usize,
            &mut elemtype,
            &mut el,
            &mut nl,
            &mut n,
            err,
        ));
        let mut out_n = 0usize;
        for i in 0..n as usize {
            if !*nl.add(i) {
                *el.add(out_n) = *el.add(i);
                out_n += 1;
            }
        }

        *vals = el;
        *nvals = out_n as c_int;

        SiftStatus::Ok
    }
}

pub unsafe fn sift_r3_pred_key_leaf_try(
    func: unsafe extern "C" fn(*const c_void, c_int, *const c_char, c_int) -> c_int,
    arg: *const c_void,
    attno: c_int,
    key: *const c_char,
    len: c_int,
    out_leaf: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c_res: i64 = 0;
    let st = unsafe {
        access::sift_cm_compare_key(
            func as *mut c_void,
            arg as *mut c_void,
            attno as i64,
            key as *mut c_void,
            len as i64,
            &mut c_res,
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe { *out_leaf = c_res as c_int };
    }
    st
}

// ---- col_am_rel.rs host helpers (including build_rel_with_rs) ----

pub unsafe fn sift_r3_rel_desc_attname(desc: *mut c_void, attno: c_int) -> *const c_char {
    let aq = unsafe { attribute_info(desc, attno as i16) };
    aq.name
}

pub unsafe fn sift_r3_rel_present_layouts_try(index: *mut HostRel, layouts_out: *mut u32) {
    unsafe {
        *layouts_out = sift_col_present_attrs(index.cast(), SIFT_COL_PRESENT_NULLABLE);
        *layouts_out.add(1) = 0;
        *layouts_out.add(2) = sift_col_present_attrs(index.cast(), SIFT_COL_PRESENT_ALL);
    }
}

pub(super) unsafe fn alloc_arr<T>(
    cx: *mut c_void,
    count: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut T, SiftStatus> {
    let mut p = ptr::null_mut();
    let st = unsafe { sift_cpg_palloc(cx, count * core::mem::size_of::<T>(), zero, &mut p, err) };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(p.cast())
    }
}

pub unsafe fn build_rel_with_rs(
    index: *mut HostRel,
    mcxt: *mut sift_abi::HostMemCtx,
    present: u32,
    err: *mut SiftErrBuf,
) -> Result<*mut CSiftColRel, SiftStatus> {
    let old = unsafe { sift_cpg_mcxt_switch(mcxt) };
    let res = unsafe { build_rel_with_inner(index, mcxt, present, err) };
    unsafe { sift_cpg_mcxt_switch(old) };
    res
}

unsafe extern "C" {
    pub fn sift_r3_pred_coll_deterministic_try(
        collid: u32,
        out_det: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_pred_extract_scankey_try(
        keys: *const c_void,
        idx: c_int,
        idesc: *mut c_void,
        out: *mut CScanKeyView,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

unsafe extern "C" {
    pub fn sift_r3_pred_date_midnight_try(
        totype: u32,
        day: i32,
        out_ts: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

unsafe extern "C" {
    pub fn sift_r3_pred_ts_to_tz_try(
        d: usize,
        out_tz: *mut i64,
        out_overflow: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

unsafe extern "C" {
    pub fn sift_r3_pred_tz_to_date_try(
        d: usize,
        out_day: *mut i32,
        out_valid_neighbors: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_pred_db_encoding_allows_like() -> bool;
    pub fn sift_r3_pred_hash_bytes(data: *const u8, len: c_int) -> u32;
    pub fn sift_r3_pred_deconstruct_array_try(
        arr_datum: usize,
        out_elemtype: *mut u32,
        out_elems: *mut *mut usize,
        out_nulls: *mut *mut bool,
        out_n: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_pred_handed_sel_try(
        root: *mut c_void,
        path: *const c_void,
        infix: bool,
        out_sel: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_pred_eq_info_try(
        eq: *const c_void,
        out_collid: *mut u32,
        out_basetype: *mut u32,
        out_typmod: *mut i32,
        out_val: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
