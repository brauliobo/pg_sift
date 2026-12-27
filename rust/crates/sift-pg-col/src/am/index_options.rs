//! Host bridge for col AM options, predicates, and relation schema building.

use crate::am::relation_access::attribute_info;
use crate::leaves::access;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use crate::am::relation_access::{
    sift_cpg_mcxt_current, sift_cpg_palloc, sift_cpg_pfree, sift_r3_raise_err_try,
};
use crate::host::f1::{
    sift_col_returns_str, sift_conn_parse, sift_cpagg_auto_list, sift_cpagg_calendar_syntax,
    sift_cpagg_leaf_list, sift_cpagg_rollup_syntax, sift_cpagg_rows_syntax, sift_cpagg_syntax,
};
use crate::host::f2::{sift_preagg_buckets_parse, sift_preagg_decl_parse};
use crate::host::f2_store::{sift_epoch_parse, sift_rs_shred_spec_parse};
use crate::host::sys::{sift_col_shred_strip_image_marks, sift_col_type_of_oid};
use crate::host::table::{
    sift_cgord_layout_parse, sift_cpoint_syntax, sift_crun_syntax, sift_cset_keys_syntax,
    sift_rs_col_sketch_validate, sift_rs_key_order_parse, sift_skip_index_syntax,
};
use crate::host::types::{CDefPair, CReloptDesc, CSiftKeyOrderItem, SiftColSchema, SiftPreaggDecl};

use crate::track::swap::sift_rs_col_swap_origin;
use sift_abi::col::SIFT_COLT_OTHER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_core::abi::SiftColDef;
use sift_pg_core::codec_policy::sift_cc_policy_validate_list;
use sift_pg_core::kll::SiftKllSpecCol as CSiftKllSpecCol;
use sift_pg_core::kll_wire::sift_kll_spec_parse;

pub use crate::am::predicate_values::{
    sift_r3_pred_coll_deterministic_try, sift_r3_pred_date_midnight_try,
    sift_r3_pred_db_encoding_allows_like, sift_r3_pred_deconstruct_array_try,
    sift_r3_pred_eq_info_try, sift_r3_pred_extract_scankey_try, sift_r3_pred_handed_sel_try,
    sift_r3_pred_hash_bytes, sift_r3_pred_key_leaf_try, sift_r3_pred_key_value_try,
    sift_r3_pred_numeric_fits_try, sift_r3_pred_numeric_key_try, sift_r3_pred_or_consts_try,
    sift_r3_pred_shape_test_try, sift_r3_pred_text_datum_bytes_try, sift_r3_pred_ts_to_tz_try,
    sift_r3_pred_tz_to_date_try, sift_r3_rel_desc_attname, sift_r3_rel_present_layouts_try,
};
pub use crate::am::relation_schema::{
    sift_r3_rel_build_with_try, sift_r3_rel_cache_snap_state, sift_r3_rel_create_cache_memo_try,
    sift_r3_rel_create_plan_memo_try, sift_r3_rel_oid_format_try, sift_r3_rel_private_try,
    sift_r3_rel_rekey_run_try, sift_r3_rel_set_status_flags, sift_r3_rel_stored_layout_try,
};

pub(super) use crate::abi::consts::{SIFT_COL_MAX_LANES, SIFT_SCOPE_MAX};
pub(super) use crate::scope::decl::SIFT_COL_MAX_COLS;

pub(super) const SIFT_KLL_COLUMNS_PER_PART: usize = 256;
pub const SIFT_COL_PRESENT_NULLABLE: c_int = 0;
pub(super) const SIFT_COL_PRESENT_ALL: c_int = 2;

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CSiftColIndexStats {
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
#[derive(Copy, Clone, Debug)]
pub struct CSiftColIndexMeta {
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
#[derive(Debug)]
pub struct CSiftColRel {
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

pub unsafe fn sift_r3_opt_register_one_try(
    kind: u32,
    desc: *const CReloptDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let d = unsafe { &*desc };
    unsafe {
        access::sift_cm_register_option(
            d.lockmode == 1,
            kind as u64,
            d.kind as i64,
            d.name as *mut c_void,
            d.desc as *mut c_void,
            if d.kind == 3 {
                d.validator_id as i64
            } else {
                d.default_int as i64
            },
            d.min_int as i64,
            d.max_int as i64,
            d.default_real,
            d.min_real,
            d.max_real,
            d.default_bool,
            d.default_str as *mut c_void,
            err,
        )
    }
}

pub unsafe fn sift_r3_opt_check_syntax_try(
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
            crate::try_status!(unsafe {
                sift_rs_col_sketch_validate(n, flags.as_ptr(), ks.as_ptr(), err)
            });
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
                unsafe { crate::host::f1::sift_conn_specs_free(sp) };
            }
        }
        23 => {
            let mut sp = ptr::null_mut();
            let mut seb = SiftErrBuf::default();
            if unsafe { crate::host::agg::sift_rs_scope_parse(v, &mut sp, &mut seb) }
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
                unsafe { crate::host::agg::sift_rs_scope_parsed_drop(sp.cast()) };
            }
        }
        _ => {}
    }
    unsafe { *out_err = e };
    SiftStatus::Ok
}

pub unsafe fn sift_r3_opt_return_col_check_try(
    r: *mut c_void,
    desc: *mut c_void,
    name: *const c_char,
    out_status: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rel = unsafe { &mut *(r.cast::<CSiftColRel>()) };
    let mut a = 0i32;
    for i in 1..=rel.natts {
        let aq = unsafe { attribute_info(desc, i as i16) };
        if unsafe {
            core::ffi::CStr::from_ptr(aq.name).to_bytes()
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
        let aq = unsafe { attribute_info(desc, a as i16) };
        let mut bc_res: u64 = 0;
        crate::try_status!(unsafe {
            access::sift_cm_base_type(u64::from(aq.type_oid), &mut bc_res, err)
        });
        if sift_col_type_of_oid(bc_res as u32) == SIFT_COLT_OTHER {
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

pub unsafe fn sift_r3_opt_key_order_parse_try(
    text: *const c_char,
    items: *mut CSiftKeyOrderItem,
    n_out: *mut c_int,
    out_err: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_key_order_parse(text, items, n_out, false, out_err, err) }
}

pub unsafe fn sift_r3_opt_read_fields(
    o: *mut c_void,
    compact_l0: *mut c_int,
    dead_sf: *mut f64,
    superunit: *mut c_int,
    key_order_str: *mut *const c_char,
    track_str: *mut *mut c_char,
) {
    let option_fields = unsafe { access::sift_cm_option_fields(o) };
    unsafe {
        *compact_l0 = option_fields.threshold as c_int;
        *dead_sf = option_fields.scale;
        *superunit = option_fields.superunit as c_int;
        *key_order_str = option_fields.order.cast();
        *track_str = option_fields.changes.cast();
    }
}

pub unsafe fn sift_r3_opt_untransform_try(
    datum: usize,
    out_pairs: *mut *mut CDefPair,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c_i1: i64 = 0;
    let mut c_p0: *mut c_void = ptr::null_mut();
    let st = unsafe { access::sift_cm_option_pairs(datum as u64, &mut c_p0, &mut c_i1, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *out_pairs = c_p0.cast();
            *out_n = c_i1 as c_int;
        }
    }
    st
}

pub unsafe fn sift_r3_opt_rel_stored_relopts_try(
    index: *mut c_void,
    out_datum: *mut usize,
    out_isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c_b0: bool = false;
    let mut c_u0: u64 = 0;
    let st = unsafe { access::sift_cm_relation_options(index, &mut c_b0, &mut c_u0, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *out_isnull = c_b0;
            *out_datum = c_u0 as usize;
        }
    }
    st
}

pub unsafe fn sift_r3_opt_is_build_fresh_try(
    heap: *mut c_void,
    index: *mut c_void,
    out_fresh: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if unsafe { access::sift_cm_reindexing(index) } {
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

pub unsafe fn sift_r3_opt_alias_notice_try(
    old_name: *const c_char,
    new_name: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { access::sift_cm_option_notice(new_name as *mut c_void, old_name as *mut c_void, err) }
}

pub unsafe fn sift_r3_opt_removed_notice_try(
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let c_new_name: *mut c_void = ptr::null_mut();
    unsafe { access::sift_cm_option_notice(c_new_name, name as *mut c_void, err) }
}

unsafe extern "C" {
    pub fn sift_r3_opt_check_alter_gate_try(validate: bool, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_r3_opt_build_reloptions_try(
        reloptions: usize,
        validate: bool,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

unsafe extern "C" {
    pub fn sift_r3_opt_super_fan_max() -> i64;
    pub fn sift_r3_opt_apply_aliases(o: *mut c_void);
    pub fn sift_r3_opt_expand_key_order_try(
        op: *mut *mut c_void,
        items: *const CSiftKeyOrderItem,
        n: c_int,
        autochosen: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
