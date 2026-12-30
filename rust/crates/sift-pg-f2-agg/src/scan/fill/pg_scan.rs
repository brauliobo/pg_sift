pub(crate) use crate::leaf::ops::{
    mem_jb_array_layout_from_lengths, mem_jb_make_array_length_expr, mem_jb_not_array_payload,
    mem_jb_numeric_int, mem_jb_numeric_match_val, mem_jb_payload_member, mem_jb_test_key,
    scan_open_bq, scan_tid_mask, sf_json_array_length, sf_json_array_length_raise,
    sf_json_exception_raise, sf_json_exception_read, sf_json_float_int, sf_json_float_int_raise,
    sf_json_held_int, sflt_late_jexpr_raise, sflt_pull_var_attnos, sift_pg_mem_fetch_jsonb,
    sift_pg_mem_init_info, sift_pg_scan_prefetch_open, sift_pg_scan_rel_meta,
    sift_pg_sf_bind_gates, sift_pg_sf_quals_read, sift_pg_sf_stat_op, sift_pg_topn_phase_and_cap,
    sift_pg_zones_or_and_ranges, sift_pg_zones_unpack_clause, src_fetch_tid_attrs,
    src_index_par_plan, zones_init_input,
};
use crate::stats::colstat::CRelFileLocator;
use core::ffi::{c_char, c_int, c_void};
use sift_abi::handles::SiftF2Rel;
use sift_abi::{HostMemCtx, HostRel, HostSnap, PgList, SiftErrBuf, SiftStatus};
use sift_pg_table::col::api::SiftColSchema;
/// C-ABI mirror of `F2ScanRelMeta` (`src/host_pg/f2_agg_pg_scan.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct CF2ScanRelMeta {
    pub schema: *const SiftColSchema,
    pub first: *const c_int,
    pub store: *mut sift_pg_table::types::CSiftF2Store,
    pub f2rel: *const c_void,
    pub desc: *mut sift_abi::PgTupleDesc,
    pub relid: u32,
    pub indrelid: u32,
    pub locator: CRelFileLocator,
    pub schema_hash: u32,
    pub ncols: c_int,
    pub is_table: bool,
    pub timed: bool,
    pub headerless: bool,
}
/// C-ABI mirror of `F2ZoneClauseInfo` (`src/host_pg/f2_agg_pg_scan.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct CF2ZoneClauseInfo {
    pub kind: c_int,
    pub opno: u32,
    pub collid: u32,
    pub comm_opno: u32,
    pub use_or: bool,
    pub is_not_null: bool,
    pub lhs: *const c_void,
    pub rhs: *const c_void,
    pub lhs_type: u32,
    pub rhs_type: u32,
    pub rhs_elem_type: u32,
    pub lower_collid: u32,
    pub lower_side: c_int,
    pub v_is: [bool; 2],
    pub v_no: [u32; 2],
    pub v_att: [i16; 2],
    pub v_sup: [u32; 2],
    pub v_ty: [u32; 2],
}
pub(crate) use crate::leaf::scan_api::sift_f2e_pg_part_read_sec;
pub(crate) use crate::proj::ctx_key::{
    sift_f2e_pg_collate_is_c, sift_f2e_pg_collation_deterministic,
};
pub(crate) use sift_pg_base::pg::externs::{
    sift_f2e_pg_collation_ascii_lower, sift_f2e_pg_varlena_bytes, sift_r3_host_check_interrupts,
};
pub(crate) use sift_pg_col::am::host_b::sift_r3_pred_key_value_try;
#[inline]
pub(crate) unsafe fn sift_f2_key_leaf(
    f: *const SiftF2Rel,
    attno: c_int,
    key: *const c_char,
    len: c_int,
) -> c_int {
    unsafe {
        sift_pg_f2_storage::storage::root::rel::rel::sift_f2_key_leaf(f.cast(), attno, key, len)
    }
}
#[inline]
pub(crate) fn set_inv_err(err: *mut SiftErrBuf, msg: &str) {
    sift_pg_agg_exec::compat::agg1_exec_ffi::set_err(err, SiftStatus::ErrInvariant, msg);
}
pub(crate) use crate::preagg::core::host::pg_mcxt_create_exact;
use core::ptr;
pub(crate) use leaf::pg_mcxt_current as mcxt_cur;
pub(crate) use leaf::pg_mcxt_mem_allocated as mcxt_allocated;
pub(crate) use sift_pg_base::pg::externs::{
    sift_f2agg_mcxt_create, sift_host_pg_mcxt_create_small, sift_host_pg_mcxt_delete,
    sift_host_pg_mcxt_reset,
};
use sift_pg_f2_storage::storage::leaf;
pub(crate) unsafe fn get_typlenbyval_pg(
    typid: u32,
    typlen: *mut i16,
    typbyval: *mut bool,
    err: *mut SiftErrBuf,
) {
    let mut length = 0;
    let mut by_value = false;
    if unsafe {
        leaf::primitives::get_typlenbyval(&mut { typid }, &mut length, &mut 0, &mut by_value, err)
    }
    .is_ok()
    {
        unsafe {
            *typlen = length as i16;
            *typbyval = by_value;
        }
    }
}
pub(crate) unsafe fn pg_list_len(list: *const PgList) -> usize {
    unsafe { leaf::pg_list_len(list) as usize }
}
pub(crate) unsafe fn pg_list_nth(list: *const PgList, idx: usize) -> *mut c_void {
    unsafe { leaf::pg_list_nth(list, idx as i32) }
}
#[derive(Clone, Copy)]
pub(crate) enum ScanRelation {
    Table = 0,
    Index = 1,
    Relation = 2,
}
impl ScanRelation {
    pub(crate) unsafe fn open(self, relid: u32, err: *mut SiftErrBuf) -> *mut c_void {
        let mut result = ptr::null_mut();
        let lock = sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw();
        let status = unsafe {
            match self {
                Self::Table => leaf::primitives::table_open(&mut result, relid, lock, err),
                Self::Index => leaf::primitives::index_open(&mut result, relid, lock, err),
                Self::Relation => leaf::primitives::relation_open(&mut result, relid, lock, err),
            }
        };
        if status.is_ok() {
            result
        } else {
            ptr::null_mut()
        }
    }
    pub(crate) unsafe fn close(self, rel: *mut HostRel, release_lock: bool, err: *mut SiftErrBuf) {
        unsafe {
            match self {
                Self::Table => {
                    leaf::primitives::table_close(rel.cast(), i32::from(release_lock), err)
                }
                Self::Index => {
                    leaf::primitives::index_close(rel.cast(), i32::from(release_lock), err)
                }
                Self::Relation => {
                    leaf::primitives::relation_close(rel.cast(), i32::from(release_lock), err)
                }
            }
        };
    }
}
#[inline]
pub(crate) unsafe fn pg_estate_info(
    estate: *mut sift_abi::PgExecutorState,
    err: &mut SiftErrBuf,
) -> (*mut HostMemCtx, *mut HostSnap) {
    let mut a = sift_pg_f2_storage::storage::leaf::preaggregate::EsQueryCxt::new(estate.cast());
    if unsafe { a.call(err) } == SiftStatus::Ok {
        (a.arg0.cast(), a.arg1.cast())
    } else {
        (core::ptr::null_mut(), core::ptr::null_mut())
    }
}
