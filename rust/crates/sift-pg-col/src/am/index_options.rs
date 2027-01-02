pub(super) use crate::abi::consts::{SIFT_COL_MAX_LANES, SIFT_SCOPE_MAX};
pub use crate::am::predicate_values::{
    sift_r3_pred_coll_deterministic_try, sift_r3_pred_date_midnight_try, sift_r3_pred_db_encoding_allows_like,
    sift_r3_pred_deconstruct_array_try, sift_r3_pred_eq_info_try, sift_r3_pred_extract_scankey_try,
    sift_r3_pred_handed_sel_try, sift_r3_pred_hash_bytes, sift_r3_pred_key_value_try, sift_r3_pred_numeric_fits_try,
    sift_r3_pred_numeric_key_try, sift_r3_pred_shape_test_try, sift_r3_pred_text_datum_bytes_try,
    sift_r3_pred_ts_to_tz_try, sift_r3_pred_tz_to_date_try, sift_r3_rel_desc_attname, sift_r3_rel_present_layouts_try,
};
use crate::am::relation_access::{attribute_info, sift_r3_raise_err_try};
pub use crate::am::relation_schema::{
    sift_r3_rel_build_with_try, sift_r3_rel_cache_snap_state, sift_r3_rel_create_cache_memo_try,
    sift_r3_rel_create_plan_memo_try, sift_r3_rel_oid_format_try, sift_r3_rel_private_try, sift_r3_rel_rekey_run_try,
    sift_r3_rel_set_status_flags, sift_r3_rel_stored_layout_try,
};
use crate::host::f1::{
    sift_col_returns_str, sift_conn_parse, sift_cpagg_auto_list, sift_cpagg_calendar_syntax, sift_cpagg_rollup_syntax,
    sift_cpagg_rows_syntax, sift_cpagg_syntax,
};
use crate::host::f2::{sift_preagg_buckets_parse, sift_preagg_decl_parse};
use crate::host::f2_store::{sift_epoch_parse, sift_rs_shred_spec_parse};
use crate::host::sys::{sift_col_shred_strip_image_marks, sift_col_type_of_oid};
use crate::host::table::{
    sift_cgord_layout_parse, sift_cpoint_syntax, sift_crun_syntax, sift_cset_keys_syntax, sift_rs_col_sketch_validate,
    sift_rs_key_order_parse, sift_skip_index_syntax,
};
use crate::host::types::{CDefPair, CReloptDesc, CSiftKeyOrderItem, SiftColSchema, SiftPreaggDecl};
use crate::leaves::access;
use crate::pg_prim::sift_cpg_palloc;
pub(super) use crate::scope::decl::SIFT_COL_MAX_COLS;
use crate::track::swap::sift_rs_col_swap_origin;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::col::SIFT_COLT_OTHER;
use sift_abi::handles::SiftColOptions;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::abi::SiftColDef;
use sift_pg_core::codec_policy::sift_cc_policy_validate_list;
use sift_pg_core::kll::SiftKllSpecCol as CSiftKllSpecCol;
use sift_pg_core::kll_wire::sift_kll_spec_parse;
use sift_pg_sys::pg::pfree;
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
    pub rowcxt: *mut sift_abi::HostMemCtx,
}
unsafe extern "C" {
    pub(super) static sift_col_building: u32;
}
pub fn sift_r3_opt_register_one_try(kind: u32, d: &CReloptDesc) -> Result<(), SiftError> {
    unsafe {
        host_result!(access::sift_cm_register_option(
            d.lockmode == 1,
            u64::from(kind),
            i64::from(d.kind),
            d.name as *mut _,
            d.desc as *mut _,
            if d.kind == 3 { i64::from(d.validator_id) } else { i64::from(d.default_int) },
            i64::from(d.min_int),
            i64::from(d.max_int),
            d.default_real,
            d.min_real,
            d.max_real,
            d.default_bool,
            d.default_str as *mut _,
        ))
    }
}
pub fn sift_r3_opt_check_syntax_try(validator_id: c_int, text: Option<&CStr>) -> Result<*const c_char, SiftError> {
    unsafe {
        let v = text.map_or(ptr::null(), CStr::as_ptr);
        let mut e: *const c_char = ptr::null();
        let syntax = |result: Result<(), String>| -> Result<*const c_char, SiftError> {
            match result {
                Ok(()) => Ok(ptr::null()),
                Err(msg) => Ok(sift_pg_base::pg::gateway::pstrdup_checked(&msg)?),
            }
        };
        match validator_id {
            1 => e = sift_cc_policy_validate_list(v),
            2 => e = sift_cset_keys_syntax((!v.is_null()).then(|| CStr::from_ptr(v))),
            3 => {
                let mut decl = <SiftPreaggDecl as FromZeros>::new_zeroed();
                let mut off = false;
                if !sift_preagg_decl_parse(
                    sift_pg_base::pg::borrow::PgRef::from_raw(v.cast_mut()),
                    None,
                    false,
                    &mut decl,
                    &mut off,
                )
                .is_null()
                {
                    e = syntax(sift_cpagg_syntax(sift_pg_base::guard::opt_cstr(v)))?;
                }
            }
            4 | 6 => e = syntax(sift_cpagg_rollup_syntax(sift_pg_base::guard::opt_cstr(v)))?,
            5 | 7 => e = syntax(sift_cpagg_rows_syntax(sift_pg_base::guard::opt_cstr(v)))?,
            8 => e = syntax(sift_cpagg_calendar_syntax(sift_pg_base::guard::opt_cstr(v)))?,
            10 | 12 => {
                e = sift_crun_syntax(Some(sift_cpagg_auto_list(text).0));
            }
            11 => e = sift_cgord_layout_parse((!v.is_null()).then(|| CStr::from_ptr(v)), None, None, None),
            13 => e = sift_crun_syntax((!v.is_null()).then(|| CStr::from_ptr(v))),
            14 => {
                let mut cols = [<CSiftKllSpecCol as FromZeros>::new_zeroed(); 2 * SIFT_KLL_COLUMNS_PER_PART];
                let mut n = 0u32;
                let pe = sift_kll_spec_parse(v, cols.as_mut_ptr(), (2 * SIFT_KLL_COLUMNS_PER_PART) as u32, &mut n);
                if !pe.is_null() {
                    let s = sift_pg_base::cstr::cstr_lossy(v);
                    let em = CStr::from_ptr(pe).to_string_lossy();
                    let msg = sift_pg_base::cstr::cstring_lossy(format!("invalid sketches option \"{s}\": {em}"));
                    host_result!(sift_r3_raise_err_try(1, msg.as_ptr(), ptr::null(), ptr::null()))?;
                }
                let mut flags = [false; 2 * SIFT_KLL_COLUMNS_PER_PART];
                let mut ks = [0u16; 2 * SIFT_KLL_COLUMNS_PER_PART];
                for i in 0..n as usize {
                    flags[i] = cols[i].kll;
                    ks[i] = cols[i].k;
                }
                sift_rs_col_sketch_validate(&flags[..n as usize], &ks[..n as usize])?;
            }
            15 => {
                let vb = sift_pg_base::cstr::cstr_bytes(v);
                let sp = if let Some(rest) = vb.strip_prefix(b"auto:") {
                    let off = rest.iter().take_while(|&&b| b == b' ').count();
                    &rest[off..]
                } else {
                    vb
                };
                let cleaned = sift_col_shred_strip_image_marks(sp);
                let mut spec = ptr::null_mut();
                let res = host_result!(sift_rs_shred_spec_parse(cleaned, true, &mut spec));
                pfree(cleaned.cast());
                res?;
            }
            16 => e = sift_epoch_parse(v, ptr::null_mut(), ptr::null_mut()),
            17 => {
                let mut decl = <SiftPreaggDecl as FromZeros>::new_zeroed();
                e = sift_preagg_buckets_parse(
                    sift_pg_base::pg::borrow::PgRef::from_raw(v.cast_mut()),
                    None,
                    false,
                    &mut decl,
                );
            }
            18 | 19 => e = sift_cpoint_syntax((!v.is_null()).then(|| CStr::from_ptr(v))),
            21 => {
                e = sift_skip_index_syntax(if v.is_null() { c"" } else { core::ffi::CStr::from_ptr(v) })
                    .map_or(ptr::null(), core::ffi::CStr::as_ptr)
            }
            22 if !v.is_null() => match sift_conn_parse(core::ffi::CStr::from_ptr(v)) {
                Ok(sp) => crate::host::f1::sift_conn_specs_free(sp),
                Err(why) => e = why.as_ptr(),
            },
            23 => {
                let mut seb = SiftErrBuf::default();
                if crate::scope_options::checked_scope(text, &mut seb).is_none() {
                    let msg = sift_pg_base::guard::ErrorText::text_bytes(&seb)[0];
                    e = match sift_cpg_palloc(None, msg.len() + 1, false) {
                        Ok(p) => {
                            sift_pg_base::guard::write_cstr(p.cast::<u8>(), msg);
                            p.cast()
                        }
                        Err(_) => c"invalid scope option".as_ptr(),
                    };
                }
            }
            _ => {}
        }
        Ok(e)
    }
}
pub fn sift_r3_opt_return_col_check_try(
    rel: &mut CSiftColRel,
    desc: &sift_abi::PgTupleDesc,
    name: &CStr,
) -> Result<c_int, SiftError> {
    unsafe {
        let desc = ptr::from_ref(desc).cast_mut();
        let name_b = name.to_bytes();
        let a = (1..=rel.natts)
            .find(|&i| sift_pg_base::cstr::cstr_bytes(attribute_info(desc, i as i16).name) == name_b)
            .unwrap_or(0);
        if a == 0 {
            return Ok(1);
        }
        let slots = rel.natts + 1;
        let (nleaves, is_json) = (
            sift_pg_base::view::slice_i32(rel.nleaves, slots)[a as usize],
            sift_pg_base::view::slice_i32(rel.json, slots)[a as usize],
        );
        let ret = sift_pg_base::view::counted_mut(rel.ret, slots);
        if sift_col_returns_str(&*desc.cast(), a, nleaves, is_json) {
            ret[a as usize] = true;
            return Ok(0);
        }
        if nleaves == 1 && !is_json {
            let aq = attribute_info(desc, a as i16);
            let bc = host_out(0u64, |o, eb| access::sift_cm_base_type(u64::from(aq.type_oid), o, eb))?;
            if sift_col_type_of_oid(bc as u32) == SIFT_COLT_OTHER {
                ret[a as usize] = true;
                return Ok(0);
            }
        }
        Ok(2)
    }
}
pub fn sift_r3_opt_key_order_parse_try(
    text: &CStr,
    items: &mut [CSiftKeyOrderItem; sift_abi::format::SIFT_KEY_ORDER_MAX],
) -> Result<(c_int, *const c_char), SiftError> {
    Ok(match sift_rs_key_order_parse(text, items, false)? {
        Ok(n) => (n as c_int, ptr::null()),
        Err(why) => (0, why.as_ptr()),
    })
}
pub fn sift_r3_opt_read_fields(o: &mut SiftColOptions) -> (c_int, f64, c_int, *const c_char, *mut c_char) {
    let fields = crate::leaves::safe::option_fields(o);
    (fields.threshold as i32, fields.scale, fields.superunit as i32, fields.order.cast(), fields.changes.cast())
}
pub fn sift_r3_opt_untransform_try(datum: usize) -> Result<(*mut CDefPair, c_int), SiftError> {
    let (mut c_i1, mut c_p0) = (0i64, ptr::null_mut());
    unsafe {
        host_result!(access::sift_cm_option_pairs(datum as u64, &mut c_p0, &mut c_i1))?;
    }
    Ok((c_p0.cast(), c_i1 as c_int))
}
pub fn sift_r3_opt_rel_stored_relopts_try(index: &HostRel) -> Result<(usize, bool), SiftError> {
    let (isnull, datum) = crate::leaves::safe::relation_options(index)?;
    Ok((datum as usize, isnull))
}
pub fn sift_r3_opt_is_build_fresh_try(heap: &HostRel, index: &HostRel) -> Result<bool, SiftError> {
    if crate::leaves::safe::reindexing(index) {
        return Ok(false);
    }
    Ok(sift_rs_col_swap_origin(heap, index, false)? == 0)
}
pub fn sift_r3_opt_alias_notice_try(old_name: &CStr, new_name: &CStr) -> Result<(), SiftError> {
    crate::leaves::safe::option_notice(Some(new_name), old_name)
}
pub fn sift_r3_opt_removed_notice_try(name: &CStr) -> Result<(), SiftError> {
    crate::leaves::safe::option_notice(None, name)
}
sift_pg_base::pg_try_status_fns! {
    pub sift_r3_opt_check_alter_gate_try(validate: bool) => {
        #[cfg(feature = "testing")]
        { unsafe extern "C" { static sift_test_alter_gate: bool; fn sift_test_wait(key: c_int); } if validate && sift_test_alter_gate { sift_test_wait(14); } }
        #[cfg(not(feature = "testing"))]
        let _ = validate;
    };
}
pub use crate::am::pg_port::{sift_r3_opt_apply_aliases, sift_r3_opt_build_reloptions_try, sift_r3_opt_super_fan_max};
sift_pg_base::pg_extern! {
    pub fn sift_r3_opt_expand_key_order_try(op: *mut *mut SiftColOptions, items: *const CSiftKeyOrderItem, n: c_int, autochosen: bool, err: *mut SiftErrBuf) -> SiftStatus;
}
