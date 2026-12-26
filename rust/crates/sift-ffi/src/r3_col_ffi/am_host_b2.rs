//! Split submodule of `am_host_b`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use super::am_host_b::{CSiftColRel, SIFT_COL_PRESENT_ALL, SIFT_COL_PRESENT_NULLABLE};
use super::am_host_b3::build_rel_with_inner;
use crate::am_table_ffi::col_api::{
    SiftColDef as ApiColDef, SiftColSchema, sift_rs_cschema_create,
};
use crate::am_table_ffi::f1_gorder_meta::sift_cgord_layout_parse;
use crate::am_table_ffi::f1_point::sift_cpoint_syntax;
use crate::am_table_ffi::f1_runs::sift_crun_syntax;
use crate::am_table_ffi::f1_setsum::sift_cset_keys_syntax;
use crate::codec_policy::sift_cc_policy_validate_list;
use crate::f2_derived_compact_ffi::compact_epoch::sift_epoch_parse;
use crate::f2c_preagg_derived_ffi::preagg_decl::{
    SiftPreaggDecl, sift_preagg_buckets_parse, sift_preagg_decl_parse,
};
use crate::flip2_f1::pagg_opt::{sift_cpagg_auto_list, sift_cpagg_leaf_list};
use crate::flip2_f1::pagg_opt_parse::{
    sift_cpagg_calendar_syntax, sift_cpagg_rollup_syntax, sift_cpagg_rows_syntax, sift_cpagg_syntax,
};
use crate::flip3_f2_storage::shred_spec_ffi::sift_rs_shred_spec_parse;
use crate::flip4_table_f2::col_am_opts::{
    CSiftKeyOrderItem, sift_rs_col_paths_strip, sift_rs_col_sketch_validate,
    sift_rs_key_order_parse, sift_skip_index_syntax,
};
use crate::flip7_core_root::col_abi::{SiftColDef, SiftColValue, SiftColWTest};
use crate::flip7_core_root::col_jsonb::{
    sift_col_present_attrs, sift_col_shred_drop_present, sift_col_shred_keeps_image,
    sift_col_shred_leaf, sift_col_shred_nleaves, sift_col_shred_set_base,
    sift_col_shred_strip_image_marks,
};
use crate::flip7_core_root::col_types::{sift_col_att_leaves, sift_col_type_of_oid};
use crate::kll::SiftKllSpecCol as CSiftKllSpecCol;
use crate::kll_wire::sift_kll_spec_parse;
use crate::r3_ajsp_ffi::col_am_orch::{
    sift_rs_col_att_arr_mode, sift_rs_col_bpchar_pad_spaces, sift_rs_col_bpchar_trimmed_len,
    sift_rs_col_eval_att_leaves, sift_rs_col_paths_unresolved, sift_rs_col_rekey_matches_any,
    sift_rs_col_track_ctid,
};
use crate::r3_col_ffi::am_host_a::{
    ACCESS_SHARE_LOCK, cm_col_ops, cm_op, cm_opt_str_raw, cm_pstrdup, cm_q, cm_rel_info,
    sift_col_options, sift_cpg_mcxt_create, sift_cpg_mcxt_current, sift_cpg_mcxt_switch,
    sift_cpg_palloc, sift_cpg_pfree, sift_cpg_rel_close, sift_cpg_rel_oid, sift_r3_raise_err_try,
};
use crate::r3_col_ffi::pg_prim::CpgCall;
use crate::r3_col_ffi::scope_decl::sift_rs_scope_leaves;
use crate::r3_col_ffi::track_swap::sift_rs_col_swap_origin;
use crate::r3_f1_bm_ffi::conn::decl::sift_conn_parse;
use crate::r3_f1_bm_ffi::root::rowkey::sift_col_row_key_on;
use crate::r3_f1_ws_ffi::amscan::amscan_core::sift_col_returns_str;
use crate::r3_tbl2_ffi::col_am_options::{
    CDefPair, sift_rs_col_am_return_walk, sift_rs_col_option_error,
};
use crate::r3_tbl2_ffi::col_am_preds_core::CScanKeyView;
use crate::r3_tbl2_ffi::col_am_relopts::CReloptDesc;
use crate::r3_tbl2_ffi::col_am_router::sift_rs_col_ops_of_major;
use sift_abi::col::SIFT_COLT_OTHER;
use sift_abi::pg::{
    BOOLOID, BPCHAROID, BYTEAOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID,
    JSONBOID, NAMEOID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, UUIDOID, VARCHAROID,
};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

// ---- col_am_preds.rs + col_am_preds_core.rs host helpers ----

pub(crate) unsafe fn sift_r3_pred_key_value_try(
    argtype: u32,
    typmod: i32,
    d: usize,
    out_v: *mut SiftColValue,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { ptr::write_bytes(out_v, 0, 1) };
    let v = unsafe { &mut *out_v };
    match argtype {
        INT2OID => v.v.i = d as i16 as i64,
        INT4OID | DATEOID => v.v.i = d as i32 as i64,
        INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => v.v.i = d as i64,
        BOOLOID => v.v.i = ((d & 0xff) != 0) as i64,
        FLOAT4OID => v.v.f = f32::from_bits(d as u32) as f64,
        FLOAT8OID => v.v.f = f64::from_bits(d as u64),
        TEXTOID | VARCHAROID | BYTEAOID => {
            let mut c = CpgCall::default().i(0, 0).u(0, d as u64);
            let st = unsafe { cm_op(14, &mut c, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            v.v.s = c.p[0].cast();
            v.len = c.i[1] as u32;
        }
        BPCHAROID => {
            let mut c = CpgCall::default().i(0, 0).u(0, d as u64);
            let st = unsafe { cm_op(14, &mut c, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            let mut s: *const c_char = c.p[0].cast();
            let mut len = unsafe { sift_rs_col_bpchar_trimmed_len(s, c.i[1] as c_int) };
            let mut mc = CpgCall::default()
                .i(0, 1)
                .p(0, s as *mut c_void)
                .i(1, len as i64);
            let st = unsafe { cm_op(14, &mut mc, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            let pad = sift_rs_col_bpchar_pad_spaces(typmod, mc.i[2] as c_int);
            if pad > 0 {
                let mut buf = ptr::null_mut();
                let st = unsafe {
                    sift_cpg_palloc(
                        sift_cpg_mcxt_current(),
                        (len + pad) as usize,
                        false,
                        &mut buf,
                        err,
                    )
                };
                if st != SiftStatus::Ok {
                    return st;
                }
                unsafe {
                    ptr::copy_nonoverlapping(s.cast::<u8>(), buf.cast::<u8>(), len as usize);
                    ptr::write_bytes(buf.cast::<u8>().add(len as usize), b' ', pad as usize);
                }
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
            return unsafe {
                sift_r3_raise_err_try(0, msg.as_ptr(), ptr::null(), ptr::null(), err)
            };
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_pred_date_midnight_try(
    totype: u32,
    day: i32,
    out_ts: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 12)
        .i(1, if totype == TIMESTAMPOID { 0 } else { 1 })
        .i(2, day as i64);
    let st = unsafe { cm_op(14, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_ts = c.i[3] };
    }
    st
}

pub(crate) unsafe fn sift_r3_pred_tz_to_date_try(
    d: usize,
    out_day: *mut i32,
    out_valid_neighbors: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 2).u(0, d as u64);
    let st = unsafe { cm_op(14, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *out_day = c.i[1] as i32;
            *out_valid_neighbors = c.b[0];
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_pred_ts_to_tz_try(
    d: usize,
    out_tz: *mut i64,
    out_overflow: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 12).i(1, 2).i(2, d as i64);
    let st = unsafe { cm_op(14, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *out_tz = c.i[3];
            *out_overflow = c.i[4] as c_int;
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_pred_db_encoding_allows_like() -> bool {
    let mut c = CpgCall::default();
    unsafe { cm_q(2, &mut c) };
    c.b[1]
}

pub(crate) unsafe fn sift_r3_pred_hash_bytes(data: *const u8, len: c_int) -> u32 {
    let mut c = CpgCall::default()
        .p(2, data as *mut c_void)
        .i(2, len as i64);
    unsafe { cm_q(2, &mut c) };
    c.u[1] as u32
}

pub(crate) unsafe fn sift_r3_pred_coll_deterministic_try(
    collid: u32,
    out_det: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 3).u(0, collid as u64);
    let st = unsafe { cm_op(14, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_det = c.b[0] };
    }
    st
}

pub(crate) unsafe fn sift_r3_pred_deconstruct_array_try(
    arr_datum: usize,
    out_elemtype: *mut u32,
    out_elems: *mut *mut usize,
    out_nulls: *mut *mut bool,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 4).u(0, arr_datum as u64);
    let st = unsafe { cm_op(14, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *out_elemtype = c.u[1] as u32;
            *out_elems = c.p[0].cast();
            *out_nulls = c.p[1].cast();
            *out_n = c.i[1] as c_int;
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_pred_numeric_fits_try(
    scale: c_int,
    val: usize,
    out_fits: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 0)
        .i(1, scale as i64)
        .u(0, val as u64);
    let st = unsafe { crate::r3_col_ffi::types_host::sift_cm_types_op_pub(2, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_fits = c.b[0] };
    }
    st
}

pub(crate) unsafe fn sift_r3_pred_numeric_key_try(
    scale: c_int,
    val: usize,
    round: c_int,
    out_key: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut key = 0i64;
    if round == 0
        && unsafe {
            crate::flip7_core_root::col_types::sift_col_numeric_key_exact(scale, val, &mut key)
        }
    {
        unsafe { *out_key = key };
        return SiftStatus::Ok;
    }
    let mut c = CpgCall::default()
        .i(0, 3)
        .i(1, scale as i64)
        .i(2, round as i64)
        .u(0, val as u64);
    let st = unsafe { crate::r3_col_ffi::types_host::sift_cm_types_op_pub(2, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_key = c.i[3] };
    }
    st
}

pub(crate) unsafe fn sift_r3_pred_shape_test_try(
    def: *const SiftColDef,
    coltype: u32,
    op: c_int,
    arg: usize,
    out_test: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut buf = ptr::null_mut();
    let st = unsafe {
        sift_cpg_palloc(
            sift_cpg_mcxt_current().cast(),
            core::mem::size_of::<SiftColWTest>(),
            false,
            &mut buf,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let nul = false;
    let st = unsafe {
        crate::r3_f1_ws_ffi::widescan::sift_rs_colw_test(
            def.cast(),
            coltype,
            op,
            1,
            &arg,
            &nul,
            sift_cpg_mcxt_current().cast(),
            buf.cast(),
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe { *out_test = buf.cast() };
    }
    st
}

pub(crate) unsafe fn sift_r3_pred_text_datum_bytes_try(
    d: usize,
    out_ptr: *mut *const c_char,
    out_len: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 0).u(0, d as u64);
    let st = unsafe { cm_op(14, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *out_ptr = c.p[0].cast();
            *out_len = c.i[1] as c_int;
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_pred_extract_scankey_try(
    keys: *const c_void,
    idx: c_int,
    idesc: *mut c_void,
    out: *mut CScanKeyView,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 7)
        .p(0, keys as *mut c_void)
        .i(1, idx as i64)
        .p(1, idesc)
        .p(2, out.cast());
    unsafe { cm_op(14, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_pred_handed_sel_try(
    root: *mut c_void,
    path: *const c_void,
    infix: bool,
    out_sel: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 9)
        .p(0, root)
        .p(1, path as *mut c_void)
        .b(0, infix);
    let st = unsafe { cm_op(14, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_sel = c.d[0] };
    }
    st
}

pub(crate) unsafe fn sift_r3_pred_or_consts_try(
    q: *const c_void,
    opno: *mut u32,
    vals: *mut *mut usize,
    nvals: *mut c_int,
    out_var: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 8).p(0, q as *mut c_void);
    let st = unsafe { cm_op(14, &mut c, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    if c.p[2].is_null() {
        unsafe { *out_var = ptr::null() };
        return SiftStatus::Ok;
    }
    unsafe {
        *opno = c.u[0] as u32;
        *out_var = c.p[2];
    }
    if c.b[0] {
        let mut p = ptr::null_mut();
        let st = unsafe {
            sift_cpg_palloc(
                sift_cpg_mcxt_current(),
                core::mem::size_of::<usize>(),
                false,
                &mut p,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
        unsafe {
            *p.cast::<usize>() = c.u[1] as usize;
            *vals = p.cast();
            *nvals = 1;
        }
        return SiftStatus::Ok;
    }
    let mut elemtype = 0u32;
    let mut el = ptr::null_mut();
    let mut nl = ptr::null_mut();
    let mut n = 0;
    let st = unsafe {
        sift_r3_pred_deconstruct_array_try(
            c.u[1] as usize,
            &mut elemtype,
            &mut el,
            &mut nl,
            &mut n,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut out_n = 0usize;
    for i in 0..n as usize {
        if !unsafe { *nl.add(i) } {
            unsafe { *el.add(out_n) = *el.add(i) };
            out_n += 1;
        }
    }
    unsafe {
        *vals = el;
        *nvals = out_n as c_int;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_pred_eq_info_try(
    eq: *const c_void,
    out_collid: *mut u32,
    out_basetype: *mut u32,
    out_typmod: *mut i32,
    out_val: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 10).p(0, eq as *mut c_void);
    let st = unsafe { cm_op(14, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *out_collid = c.u[0] as u32;
            *out_basetype = c.u[1] as u32;
            *out_typmod = c.i[1] as i32;
            *out_val = c.u[2] as usize;
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_pred_key_leaf_try(
    func: unsafe extern "C" fn(*const c_void, c_int, *const c_char, c_int) -> c_int,
    arg: *const c_void,
    attno: c_int,
    key: *const c_char,
    len: c_int,
    out_leaf: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 6)
        .p(0, func as *mut c_void)
        .p(1, arg as *mut c_void)
        .i(1, attno as i64)
        .p(2, key as *mut c_void)
        .i(2, len as i64);
    let st = unsafe { cm_op(14, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_leaf = c.i[3] as c_int };
    }
    st
}

// ---- col_am_rel.rs host helpers (including build_rel_with_rs) ----

pub(crate) unsafe fn sift_r3_rel_desc_attname(desc: *mut c_void, attno: c_int) -> *const c_char {
    let mut aq = CpgCall::default().p(0, desc).i(0, attno as i64);
    unsafe { cm_q(20, &mut aq) };
    aq.p[2].cast()
}

pub(crate) unsafe fn sift_r3_rel_present_layouts_try(
    index: *mut c_void,
    layouts_out: *mut u32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *layouts_out = sift_col_present_attrs(index, SIFT_COL_PRESENT_NULLABLE);
        *layouts_out.add(1) = 0;
        *layouts_out.add(2) = sift_col_present_attrs(index, SIFT_COL_PRESENT_ALL);
    }
    SiftStatus::Ok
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

pub(crate) unsafe fn build_rel_with_rs(
    index: *mut c_void,
    mcxt: *mut c_void,
    present: u32,
    err: *mut SiftErrBuf,
) -> Result<*mut CSiftColRel, SiftStatus> {
    let old = unsafe { sift_cpg_mcxt_switch(mcxt) };
    let res = unsafe { build_rel_with_inner(index, mcxt, present, err) };
    unsafe { sift_cpg_mcxt_switch(old) };
    res
}
