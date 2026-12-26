//! Host bridge (part B) for col AM options, predicates, and relation schema building.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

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

pub(crate) use super::am_host_b2::{
    build_rel_with_rs, sift_r3_pred_coll_deterministic_try, sift_r3_pred_date_midnight_try,
    sift_r3_pred_db_encoding_allows_like, sift_r3_pred_deconstruct_array_try,
    sift_r3_pred_eq_info_try, sift_r3_pred_extract_scankey_try, sift_r3_pred_handed_sel_try,
    sift_r3_pred_hash_bytes, sift_r3_pred_key_leaf_try, sift_r3_pred_key_value_try,
    sift_r3_pred_numeric_fits_try, sift_r3_pred_numeric_key_try, sift_r3_pred_or_consts_try,
    sift_r3_pred_shape_test_try, sift_r3_pred_text_datum_bytes_try, sift_r3_pred_ts_to_tz_try,
    sift_r3_pred_tz_to_date_try, sift_r3_rel_desc_attname, sift_r3_rel_present_layouts_try,
};
pub(crate) use super::am_host_b3::{
    sift_r3_rel_build_with_try, sift_r3_rel_cache_snap_state, sift_r3_rel_create_cache_memo_try,
    sift_r3_rel_create_plan_memo_try, sift_r3_rel_oid_format_try, sift_r3_rel_private_try,
    sift_r3_rel_rekey_run_try, sift_r3_rel_set_status_flags, sift_r3_rel_stored_layout_try,
};

pub(super) use super::scope_decl::SIFT_COL_MAX_COLS;
pub(super) use crate::flip7_core_root::col_abi::SIFT_COL_MAX_LANES;
pub(super) use crate::r3_f1_bm_ffi::abi::SIFT_SCOPE_MAX;

pub(super) const SIFT_KLL_COLUMNS_PER_PART: usize = 256;
pub(super) const SIFT_COL_PRESENT_NULLABLE: c_int = 0;
pub(super) const SIFT_COL_PRESENT_ALL: c_int = 2;

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(crate) struct CSiftColIndexStats {
    pub nrows: u64,
    pub nsegments: u32,
    pub nwbuf: u32,
    pub wbuf_ovf: u32,
    pub wbuf_jnull: u32,
    pub wbuf_ovf_rows: u64,
    pub bytes: u64,
    pub nunits: u32,
    pub keyed_frac: f64,
    pub allvisible_frac: f64,
    pub clean_frac: f64,
    pub heap_pages: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftColIndexMeta {
    pub indexoid: u32,
    pub heapoid: u32,
    pub valid: bool,
    pub partial: bool,
    pub natts: c_int,
    pub ncols: c_int,
    pub cols: *mut SiftColDef,
    pub stats: CSiftColIndexStats,
}

#[repr(C)]
pub(crate) struct CSiftColRel {
    pub hdr_ops: *const c_void,
    pub schema: *mut SiftColSchema,
    pub meta: CSiftColIndexMeta,
    pub out: bool,
    pub natts: c_int,
    pub nkeyatts: c_int,
    pub attlen: *mut i16,
    pub attbyval: *mut bool,
    pub derived_first: c_int,
    pub scope_first: c_int,
    pub nscope: c_int,
    pub scope_leaf: [c_int; SIFT_SCOPE_MAX],
    pub scope_cols: [[bool; SIFT_COL_MAX_COLS]; SIFT_SCOPE_MAX],
    pub first: *mut c_int,
    pub nleaves: *mut c_int,
    pub json: *mut bool,
    pub name: *mut bool,
    pub ret: *mut bool,
    pub shred: *mut c_void,
    pub paths_pending: bool,
    pub stale: bool,
    pub rowkey: bool,
    pub track: bool,
    pub rowkey_attno: c_int,
    pub journal_known: bool,
    pub journal_lineage: u64,
    pub journal_key_att: i16,
    pub journal_hint_lineage: u64,
    pub journal_full_mask: u16,
    pub f1: *mut c_void,
    pub f2: *mut c_void,
    pub rowcxt: *mut c_void,
}

unsafe extern "C" {
    pub(super) static sift_col_building: u32;
}

// ---- col_am_options.rs host helpers ----

pub(crate) unsafe fn sift_r3_opt_register_one_try(
    kind: u32,
    desc: *const CReloptDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let d = unsafe { &*desc };
    let mut c = CpgCall::default()
        .i(0, 0)
        .u(0, kind as u64)
        .i(1, d.kind as i64)
        .p(0, d.name as *mut c_void)
        .p(1, d.desc as *mut c_void)
        .b(1, d.lockmode == 1);
    match d.kind {
        0 => {
            c.i[2] = d.default_int as i64;
            c.i[3] = d.min_int as i64;
            c.i[4] = d.max_int as i64;
        }
        1 => {
            c.d[0] = d.default_real;
            c.d[1] = d.min_real;
            c.u[1] = d.max_real.to_bits();
        }
        2 => {
            c.b[0] = d.default_bool;
        }
        3 => {
            c.p[2] = d.default_str as *mut c_void;
            c.i[2] = d.validator_id as i64;
        }
        _ => {}
    }
    unsafe { cm_op(15, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_opt_check_syntax_try(
    validator_id: c_int,
    v: *const c_char,
    out_err: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut e: *const c_char = ptr::null();
    match validator_id {
        1 => e = unsafe { sift_cc_policy_validate_list(v) },
        2 => e = unsafe { sift_cset_keys_syntax(v) },
        3 => {
            let mut decl =
                unsafe { core::mem::MaybeUninit::<SiftPreaggDecl>::zeroed().assume_init() };
            let mut off = false;
            if !unsafe { sift_preagg_decl_parse(v, ptr::null(), false, &mut decl, &mut off) }
                .is_null()
            {
                e = unsafe { sift_cpagg_syntax(v) };
            }
        }
        4 | 6 => e = unsafe { sift_cpagg_rollup_syntax(v) },
        5 | 7 => e = unsafe { sift_cpagg_rows_syntax(v) },
        8 => e = unsafe { sift_cpagg_calendar_syntax(v) },
        10 | 12 => {
            let mut al = false;
            let stripped = unsafe { sift_cpagg_auto_list(v, &mut al) };
            e = unsafe { sift_crun_syntax(stripped) };
        }
        11 => {
            e = unsafe {
                sift_cgord_layout_parse(v, ptr::null_mut(), ptr::null_mut(), ptr::null_mut())
            }
        }
        13 => {
            e = unsafe {
                sift_cpagg_leaf_list(
                    v,
                    ptr::null(),
                    ptr::null(),
                    ptr::null_mut(),
                    None,
                    ptr::null(),
                )
            }
        }
        14 => {
            let mut cols =
                [unsafe { core::mem::MaybeUninit::<CSiftKllSpecCol>::zeroed().assume_init() };
                    2 * SIFT_KLL_COLUMNS_PER_PART];
            let mut n = 0u32;
            let pe = unsafe {
                sift_kll_spec_parse(
                    v,
                    cols.as_mut_ptr(),
                    (2 * SIFT_KLL_COLUMNS_PER_PART) as u32,
                    &mut n,
                )
            };
            if !pe.is_null() {
                let s = unsafe { core::ffi::CStr::from_ptr(v) }.to_string_lossy();
                let em = unsafe { core::ffi::CStr::from_ptr(pe) }.to_string_lossy();
                let msg =
                    std::ffi::CString::new(std::format!("invalid sketches option \"{s}\": {em}"))
                        .unwrap();
                return unsafe {
                    sift_r3_raise_err_try(1, msg.as_ptr(), ptr::null(), ptr::null(), err)
                };
            }
            let mut flags = [false; 2 * SIFT_KLL_COLUMNS_PER_PART];
            let mut ks = [0u16; 2 * SIFT_KLL_COLUMNS_PER_PART];
            for i in 0..n as usize {
                flags[i] = cols[i].kll;
                ks[i] = cols[i].k;
            }
            let st = unsafe { sift_rs_col_sketch_validate(n, flags.as_ptr(), ks.as_ptr(), err) };
            if st != SiftStatus::Ok {
                return st;
            }
        }
        15 => {
            let vb = unsafe { core::ffi::CStr::from_ptr(v) }.to_bytes();
            let sp = if vb.starts_with(b"auto:") {
                let mut off = 5;
                while off < vb.len() && vb[off] == b' ' {
                    off += 1;
                }
                unsafe { v.add(off) }
            } else {
                v
            };
            let cleaned = unsafe { sift_col_shred_strip_image_marks(sp) };
            let mut spec = ptr::null_mut();
            let st = unsafe { sift_rs_shred_spec_parse(cleaned, true, &mut spec, err) };
            unsafe { sift_cpg_pfree(cleaned.cast()) };
            if st != SiftStatus::Ok {
                return st;
            }
        }
        16 => e = unsafe { sift_epoch_parse(v, ptr::null_mut(), ptr::null_mut()) },
        17 => {
            let mut decl =
                unsafe { core::mem::MaybeUninit::<SiftPreaggDecl>::zeroed().assume_init() };
            e = unsafe { sift_preagg_buckets_parse(v, ptr::null(), false, &mut decl) };
        }
        18 | 19 => e = unsafe { sift_cpoint_syntax(v) },
        21 => e = unsafe { sift_skip_index_syntax(v) },
        22 => {
            let mut ce: *const c_char = ptr::null();
            let sp = unsafe { sift_conn_parse(v, &mut ce) };
            if sp.is_null() {
                e = ce;
            } else {
                unsafe { crate::r3_f1_bm_ffi::conn::decl::sift_conn_specs_free(sp) };
            }
        }
        23 => {
            let mut sp = ptr::null_mut();
            let mut seb = SiftErrBuf::default();
            if unsafe { crate::agg_plan_ffi::scope::sift_rs_scope_parse(v, &mut sp, &mut seb) }
                != SiftStatus::Ok
            {
                let msg = unsafe { core::ffi::CStr::from_ptr(seb.msg.as_ptr().cast()) }.to_bytes();
                let mut p = ptr::null_mut();
                if unsafe {
                    sift_cpg_palloc(sift_cpg_mcxt_current(), msg.len() + 1, false, &mut p, err)
                } == SiftStatus::Ok
                {
                    unsafe {
                        ptr::copy_nonoverlapping(msg.as_ptr(), p.cast::<u8>(), msg.len());
                        *p.cast::<u8>().add(msg.len()) = 0;
                    }
                    e = p.cast();
                } else {
                    e = c"invalid scope option".as_ptr();
                }
            } else {
                unsafe { crate::agg_plan_ffi::scope::sift_rs_scope_parsed_drop(sp.cast()) };
            }
        }
        _ => {}
    }
    unsafe { *out_err = e };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_opt_return_col_check_try(
    r: *mut c_void,
    desc: *mut c_void,
    name: *const c_char,
    out_status: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rel = unsafe { &mut *(r.cast::<CSiftColRel>()) };
    let mut a = 0i32;
    for i in 1..=rel.natts {
        let mut aq = CpgCall::default().p(0, desc).i(0, i as i64);
        unsafe { cm_q(20, &mut aq) };
        if unsafe {
            core::ffi::CStr::from_ptr(aq.p[2].cast()).to_bytes()
                == core::ffi::CStr::from_ptr(name).to_bytes()
        } {
            a = i;
            break;
        }
    }
    if a == 0 {
        unsafe { *out_status = 1 };
        return SiftStatus::Ok;
    }
    let nleaves = unsafe { *rel.nleaves.add(a as usize) };
    let is_json = unsafe { *rel.json.add(a as usize) };
    if unsafe { sift_col_returns_str(desc, a, nleaves, is_json) } {
        unsafe {
            *rel.ret.add(a as usize) = true;
            *out_status = 0;
        }
        return SiftStatus::Ok;
    }
    if nleaves == 1 && !is_json {
        let mut aq = CpgCall::default().p(0, desc).i(0, a as i64);
        unsafe { cm_q(20, &mut aq) };
        let mut bc = CpgCall::default().i(0, 11).u(0, aq.u[0]);
        let st = unsafe { cm_op(14, &mut bc, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        if sift_col_type_of_oid(bc.u[1] as u32) == SIFT_COLT_OTHER {
            unsafe {
                *rel.ret.add(a as usize) = true;
                *out_status = 0;
            }
            return SiftStatus::Ok;
        }
    }
    unsafe { *out_status = 2 };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_opt_key_order_parse_try(
    text: *const c_char,
    items: *mut CSiftKeyOrderItem,
    n_out: *mut c_int,
    out_err: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_key_order_parse(text, items, n_out, false, out_err, err) }
}

pub(crate) unsafe fn sift_r3_opt_super_fan_max() -> i64 {
    let mut c = CpgCall::default();
    unsafe { cm_q(2, &mut c) };
    c.i[0]
}

pub(crate) unsafe fn sift_r3_opt_check_alter_gate_try(
    validate: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 1).b(0, validate);
    unsafe { cm_op(15, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_opt_build_reloptions_try(
    reloptions: usize,
    validate: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 2)
        .u(0, reloptions as u64)
        .b(0, validate);
    let st = unsafe { cm_op(15, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[0] };
    }
    st
}

pub(crate) unsafe fn sift_r3_opt_read_fields(
    o: *mut c_void,
    compact_l0: *mut c_int,
    dead_sf: *mut f64,
    superunit: *mut c_int,
    key_order_str: *mut *const c_char,
    track_str: *mut *mut c_char,
) {
    let mut c = CpgCall::default().i(0, 1).p(0, o);
    unsafe { cm_q(14, &mut c) };
    unsafe {
        *compact_l0 = c.i[1] as c_int;
        *dead_sf = c.d[0];
        *superunit = c.i[2] as c_int;
        *key_order_str = c.p[1].cast();
        *track_str = c.p[2].cast();
    }
}

pub(crate) unsafe fn sift_r3_opt_apply_aliases(o: *mut c_void) {
    let mut c = CpgCall::default().i(0, 2).p(0, o);
    unsafe { cm_q(14, &mut c) };
}

pub(crate) unsafe fn sift_r3_opt_expand_key_order_try(
    op: *mut *mut c_void,
    items: *const CSiftKeyOrderItem,
    n: c_int,
    autochosen: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 3)
        .p(0, unsafe { *op })
        .p(1, items as *mut c_void)
        .i(1, n as i64)
        .b(0, autochosen);
    let st = unsafe { cm_op(15, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *op = c.p[0] };
    }
    st
}

pub(crate) unsafe fn sift_r3_opt_untransform_try(
    datum: usize,
    out_pairs: *mut *mut CDefPair,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 4).u(0, datum as u64);
    let st = unsafe { cm_op(15, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *out_pairs = c.p[0].cast();
            *out_n = c.i[1] as c_int;
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_opt_rel_stored_relopts_try(
    index: *mut c_void,
    out_datum: *mut usize,
    out_isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 5).p(0, index);
    let st = unsafe { cm_op(15, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *out_isnull = c.b[0];
            *out_datum = c.u[0] as usize;
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_opt_is_build_fresh_try(
    heap: *mut c_void,
    index: *mut c_void,
    out_fresh: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 6).p(0, index);
    let st = unsafe { cm_op(15, &mut c, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    if c.b[0] {
        unsafe { *out_fresh = false };
        return SiftStatus::Ok;
    }
    let mut orig = 0u32;
    let st = unsafe { sift_rs_col_swap_origin(heap, index, false, &mut orig, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_fresh = orig == 0 };
    }
    st
}

pub(crate) unsafe fn sift_r3_opt_alias_notice_try(
    old_name: *const c_char,
    new_name: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 7)
        .p(0, old_name as *mut c_void)
        .p(1, new_name as *mut c_void);
    unsafe { cm_op(15, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_opt_removed_notice_try(
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 7).p(0, name as *mut c_void);
    unsafe { cm_op(15, &mut c, err) }
}
