//! Shared `extern "C"` declarations for irreducible PG C-API leaf primitives in
//! `src/host_pg/f2_agg_pg_scan.c`, `f2_agg_pg_prim.c`, and `primitives.c`.

pub(crate) use crate::leaf::ops::{
    sift_pg_card_op, sift_pg_mem_fetch_jsonb, sift_pg_mem_init_info, sift_pg_mem_jb_op,
    sift_pg_scan_exec_op, sift_pg_scan_preagg_par_open, sift_pg_scan_prefetch_open,
    sift_pg_scan_rel_meta, sift_pg_scan_setup_op, sift_pg_sf_batch_op, sift_pg_sf_bind_gates,
    sift_pg_sf_json_op, sift_pg_sf_quals_read, sift_pg_sf_stat_op, sift_pg_sflt_pipe_op,
    sift_pg_src_store_op, sift_pg_topn_op, sift_pg_topn_phase_and_cap, sift_pg_zones_eval_op,
    sift_pg_zones_or_and_ranges, sift_pg_zones_unpack_clause,
};
use core::ffi::{c_char, c_int, c_void};

use sift_abi::{HostMemCtx, HostRel, HostSnap, PgList, SiftErrBuf, SiftStatus};

use crate::stats::colstat::CRelFileLocator;
use sift_pg_table::col::api::SiftColSchema;

/// C-ABI mirror of `F2ScanRelMeta` (`src/host_pg/f2_agg_pg_scan.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct CF2ScanRelMeta {
    pub schema: *const SiftColSchema,
    pub first: *const c_int,
    pub store: *mut sift_pg_table::types::CSiftF2Store,
    pub f2rel: *const c_void,
    pub desc: *mut c_void,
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

pub(crate) use sift_pg_col::am::host_b::sift_r3_pred_key_value_try;

pub(crate) use sift_pg_base::pg::externs::{
    sift_f2e_pg_collation_ascii_lower, sift_f2e_pg_varlena_bytes,
};

pub(crate) use crate::proj::ctx_key::sift_f2e_pg_collation_deterministic;

pub(crate) use crate::proj::ctx_key::sift_f2e_pg_collate_is_c;

pub(crate) use crate::leaf::scan_api::sift_f2e_pg_part_read_sec;

pub(crate) use sift_pg_base::pg::externs::sift_r3_host_check_interrupts;

#[inline]
pub(crate) unsafe fn sift_f2_key_leaf(
    f: *const c_void,
    attno: c_int,
    key: *const c_char,
    len: c_int,
) -> c_int {
    // SAFETY: forwards directly to `f2_root_rel_ffi::rel::sift_f2_key_leaf`.
    unsafe {
        sift_pg_f2_storage::storage::root::rel::rel::sift_f2_key_leaf(f.cast(), attno, key, len)
    }
}

#[inline]
pub(crate) fn set_inv_err(err: *mut SiftErrBuf, msg: &str) {
    sift_pg_agg_exec::compat::agg1_exec_ffi::set_err(err, SiftStatus::ErrInvariant, msg);
}

use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::A_REL_OPEN_CLOSE;
use sift_pg_f2_storage::storage::leaf::A_TYPE_OP;
use sift_pg_f2_storage::storage::leaf::F2AggLeafArgs;

pub(crate) use crate::preagg::core::host::pg_mcxt_create_exact;

pub(crate) use leaf::{
    pg_mcxt_current as mcxt_cur, pg_mcxt_mem_allocated as mcxt_allocated,
    pg_mcxt_switch as mcxt_switch,
};
pub(crate) use sift_pg_base::pg::externs::{
    sift_f2agg_mcxt_create, sift_host_pg_mcxt_create_small, sift_host_pg_mcxt_delete,
    sift_host_pg_mcxt_reset,
};

pub(crate) unsafe fn get_typlenbyval_pg(
    typid: u32,
    typlen: *mut i16,
    typbyval: *mut bool,
    err: *mut SiftErrBuf,
) {
    let args = F2AggLeafArgs::default().ws_arr([3, typid]);
    let (status, result) = unsafe { args.run_a(A_TYPE_OP, err) };
    if status.is_ok() {
        unsafe {
            *typlen = result.s[0] as i16;
            *typbyval = result.b[0];
        }
    }
}

pub(crate) unsafe fn pg_list_len(list: *const PgList) -> usize {
    unsafe { leaf::pg_list_len(list) as usize }
}

pub(crate) unsafe fn pg_list_nth(list: *const PgList, idx: usize) -> *mut c_void {
    unsafe { leaf::pg_list_nth(list, idx as c_int) }
}

#[derive(Clone, Copy)]
pub(crate) enum ScanRelation {
    Table = 0,
    Index = 1,
    Relation = 2,
}

impl ScanRelation {
    pub(crate) unsafe fn open(self, relid: u32, err: *mut SiftErrBuf) -> *mut c_void {
        let args = F2AggLeafArgs::default()
            .ws_arr([self as u32, relid])
            .ss_arr([1]);
        unsafe { args.ptr_a(A_REL_OPEN_CLOSE, err) }
    }

    pub(crate) unsafe fn close(self, rel: *mut HostRel, release_lock: bool, err: *mut SiftErrBuf) {
        let args = F2AggLeafArgs::ws(6 + self as u32, i32::from(release_lock)).ptrs((rel,));
        unsafe { args.run_a(A_REL_OPEN_CLOSE, err) };
    }
}

#[inline]
pub(crate) unsafe fn pg_estate_info(
    estate: *mut sift_abi::PgExecutorState,
    err: *mut SiftErrBuf,
) -> (*mut HostMemCtx, *mut HostSnap) {
    let mut qcx: *mut HostMemCtx = core::ptr::null_mut();
    let mut snap: *mut HostSnap = core::ptr::null_mut();
    // SAFETY: op 11 reads `estate->es_query_cxt` and `estate->es_snapshot`.
    unsafe {
        let _ = sift_pg_src_store_op(
            11,
            estate.cast(),
            false,
            core::ptr::addr_of_mut!(qcx).cast(),
            0,
            0,
            core::ptr::null(),
            core::ptr::addr_of_mut!(snap).cast(),
            err,
        );
    }
    (qcx, snap)
}

#[inline]
pub(crate) unsafe fn pg_exec_simple(op: c_int, a: *mut c_void, err: *mut SiftErrBuf) {
    // SAFETY: single-arg `sift_pg_scan_exec_op`.
    unsafe {
        sift_pg_scan_exec_op(
            op,
            a,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            0,
            err,
        );
    }
}
