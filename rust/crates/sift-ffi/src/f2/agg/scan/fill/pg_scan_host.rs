//! Shared `extern "C"` declarations for irreducible PG C-API leaf primitives in
//! `src/host_pg/f2_agg_pg_scan.c`, `f2_agg_pg_prim.c`, and `primitives.c`.

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
    sift_pg_card_op, sift_pg_mem_fetch_jsonb, sift_pg_mem_init_info, sift_pg_mem_jb_op,
    sift_pg_scan_exec_op, sift_pg_scan_mcxt_op, sift_pg_scan_preagg_par_open,
    sift_pg_scan_prefetch_open, sift_pg_scan_rel_meta, sift_pg_scan_setup_op, sift_pg_sf_batch_op,
    sift_pg_sf_bind_gates, sift_pg_sf_json_op, sift_pg_sf_quals_read, sift_pg_sf_stat_op,
    sift_pg_sflt_pipe_op, sift_pg_src_store_op, sift_pg_topn_op, sift_pg_topn_phase_and_cap,
    sift_pg_zones_eval_op, sift_pg_zones_or_and_ranges, sift_pg_zones_unpack_clause,
};
use core::ffi::{c_char, c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::f2e_f2agg_ffi::colstat::CRelFileLocator;

/// C-ABI mirror of `F2ScanRelMeta` (`src/host_pg/f2_agg_pg_scan.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CF2ScanRelMeta {
    pub schema: *const SiftColSchema,
    pub first: *const c_int,
    pub store: *mut c_void,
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

impl Default for CF2ScanRelMeta {
    fn default() -> Self {
        Self {
            schema: core::ptr::null(),
            first: core::ptr::null(),
            store: core::ptr::null_mut(),
            f2rel: core::ptr::null(),
            desc: core::ptr::null_mut(),
            relid: 0,
            indrelid: 0,
            locator: CRelFileLocator {
                spc_oid: 0,
                db_oid: 0,
                rel_number: 0,
            },
            schema_hash: 0,
            ncols: 0,
            is_table: false,
            timed: false,
            headerless: false,
        }
    }
}

/// C-ABI mirror of `F2ZoneClauseInfo` (`src/host_pg/f2_agg_pg_scan.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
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

impl Default for CF2ZoneClauseInfo {
    fn default() -> Self {
        Self {
            kind: 0,
            opno: 0,
            collid: 0,
            comm_opno: 0,
            use_or: false,
            is_not_null: false,
            lhs: core::ptr::null(),
            rhs: core::ptr::null(),
            lhs_type: 0,
            rhs_type: 0,
            rhs_elem_type: 0,
            lower_collid: 0,
            lower_side: 0,
            v_is: [false; 2],
            v_no: [0; 2],
            v_att: [0; 2],
            v_sup: [0; 2],
            v_ty: [0; 2],
        }
    }
}

mod raw_mcxt {
    use core::ffi::c_char;
    use sift_abi::{HostMemCtx, SiftErrBuf};

    #[inline]
    pub(super) unsafe fn sift_f2agg_mcxt_create(
        parent: *mut HostMemCtx,
        name: *const c_char,
        err: *mut SiftErrBuf,
    ) -> *mut HostMemCtx {
        unsafe { crate::f2::agg::common::sift_f2agg_mcxt_create(parent, name, err) }
    }
}

pub(crate) use crate::r3_col_ffi::am_host_b::sift_r3_pred_key_value_try;

unsafe extern "C" {
    // Already in `host_pg/f2_agg_pg_prim.c`, `host_pg/primitives.c`, `host_pg/core_runtime.c`, `col/am/meta_pg_ext.c`
    pub(crate) fn sift_f2e_pg_varlena_bytes(p: *const c_char, len_out: *mut u32) -> *const c_char;

    pub(crate) fn sift_f2e_pg_collation_ascii_lower(collid: u32, err: *mut SiftErrBuf) -> bool;

    // Irreducible PG primitives in `src/host_pg/f2_agg_pg_scan.c`
}

#[inline]
pub(crate) unsafe fn sift_f2e_pg_collation_deterministic(
    collid: u32,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe { crate::f2::agg::proj::ctx_key::sift_f2e_pg_collation_deterministic(collid, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2e_pg_collate_is_c(collid: u32) -> bool {
    unsafe { crate::f2::agg::proj::ctx_key::sift_f2e_pg_collate_is_c(collid) }
}

#[inline]
pub(crate) unsafe fn sift_f2e_pg_part_read_sec(
    rel: *mut c_void,
    part: *const c_void,
    zs: *const c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        crate::f2::agg::abi_readers::sift_f2e_pg_part_read_sec(rel, part, zs, off, len, dst, err)
    }
}

#[inline]
pub(crate) unsafe fn sift_host_pg_mcxt_create_small(
    parent: *mut c_void,
    name: *const c_char,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::pg::externs::sift_host_pg_mcxt_create_small(parent.cast(), name, out.cast(), err)
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_check_interrupts(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::pg::externs::sift_r3_host_check_interrupts(err) }
}

#[inline]
pub(crate) unsafe fn sift_f2_key_leaf(
    f: *const c_void,
    attno: c_int,
    key: *const c_char,
    len: c_int,
) -> c_int {
    // SAFETY: forwards directly to `f2_root_rel_ffi::rel::sift_f2_key_leaf`.
    unsafe {
        crate::f2d_storage_ffi::f2_root_rel_ffi::rel::sift_f2_key_leaf(f.cast(), attno, key, len)
    }
}

#[inline]
pub(crate) unsafe fn sift_f2agg_mcxt_create(
    parent: *mut c_void,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    // SAFETY: forwards to `raw_mcxt::sift_f2agg_mcxt_create` with matching `HostMemCtx*` ABI.
    unsafe { raw_mcxt::sift_f2agg_mcxt_create(parent.cast(), name, err).cast() }
}

#[inline]
pub(crate) unsafe fn sift_host_pg_mcxt_reset(cx: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: forwards to canonical `r3_f2as_ffi::sift_host_pg_mcxt_reset`.
    unsafe { crate::r3_f2as_ffi::sift_host_pg_mcxt_reset(cx.cast(), err) }
}

#[inline]
pub(crate) unsafe fn sift_host_pg_mcxt_delete(cx: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: forwards to canonical `r3_f2as_ffi::sift_host_pg_mcxt_delete`.
    unsafe { crate::r3_f2as_ffi::sift_host_pg_mcxt_delete(cx.cast(), err) }
}

#[inline]
pub(crate) fn set_inv_err(err: *mut SiftErrBuf, msg: &str) {
    crate::agg1_exec_ffi::set_err(err, SiftStatus::ErrInvariant, msg);
}

#[inline]
pub(crate) unsafe fn mcxt_cur(err: *mut SiftErrBuf) -> *mut c_void {
    // SAFETY: op 1 with null returns `CurrentMemoryContext` without switching.
    unsafe {
        sift_pg_scan_mcxt_op(
            1,
            core::ptr::null_mut(),
            core::ptr::null(),
            core::ptr::null_mut(),
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn mcxt_switch(cx: *mut c_void, err: *mut SiftErrBuf) -> *mut c_void {
    // SAFETY: op 1 switches `CurrentMemoryContext`.
    unsafe { sift_pg_scan_mcxt_op(1, cx, core::ptr::null(), core::ptr::null_mut(), err) }
}

#[inline]
pub(crate) unsafe fn mcxt_allocated(cx: *mut c_void, err: *mut SiftErrBuf) -> usize {
    let mut sz = 0usize;
    // SAFETY: op 2 reads `MemoryContextMemAllocated(cx, true)`.
    unsafe {
        let _ = sift_pg_scan_mcxt_op(
            2,
            cx,
            core::ptr::null(),
            core::ptr::addr_of_mut!(sz).cast(),
            err,
        );
    }
    sz
}

#[inline]
pub(crate) unsafe fn get_typlenbyval_pg(
    typid: u32,
    typlen: *mut i16,
    typbyval: *mut bool,
    err: *mut SiftErrBuf,
) {
    // SAFETY: op 3 calls `get_typlenbyval` under `SIFT_HOST_TRY`.
    unsafe {
        let _ = sift_pg_scan_mcxt_op(
            3,
            (typid as usize) as *mut c_void,
            typlen.cast(),
            typbyval.cast(),
            err,
        );
    }
}

#[inline]
pub(crate) unsafe fn pg_list_len(l: *mut c_void, err: *mut SiftErrBuf) -> usize {
    // SAFETY: op 4 calls `list_length`.
    unsafe { sift_pg_scan_mcxt_op(4, l, core::ptr::null(), core::ptr::null_mut(), err) as usize }
}

#[inline]
pub(crate) unsafe fn pg_list_nth(l: *mut c_void, idx: usize, err: *mut SiftErrBuf) -> *mut c_void {
    // SAFETY: op 5 calls `list_nth`.
    unsafe { sift_pg_scan_mcxt_op(5, l, idx as *const c_void, core::ptr::null_mut(), err) }
}

#[inline]
pub(crate) unsafe fn pg_rel_open(op: c_int, relid: u32, err: *mut SiftErrBuf) -> *mut c_void {
    // SAFETY: op 6=relation_open, 7=table_open, 8=index_open.
    unsafe {
        sift_pg_scan_mcxt_op(
            op,
            (relid as usize) as *mut c_void,
            core::ptr::null(),
            core::ptr::null_mut(),
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn pg_rel_close(op: c_int, rel: *mut c_void, err: *mut SiftErrBuf) {
    // SAFETY: op 9=relation_close(AccessShare), 10=table_close(NoLock), 11=index_close(NoLock), 12=relation_close(NoLock).
    unsafe {
        let _ = sift_pg_scan_mcxt_op(op, rel, core::ptr::null(), core::ptr::null_mut(), err);
    }
}

#[inline]
pub(crate) unsafe fn pg_estate_info(
    estate: *mut c_void,
    err: *mut SiftErrBuf,
) -> (*mut c_void, *mut c_void) {
    let mut qcx: *mut c_void = core::ptr::null_mut();
    let mut snap: *mut c_void = core::ptr::null_mut();
    // SAFETY: op 11 reads `estate->es_query_cxt` and `estate->es_snapshot`.
    unsafe {
        let _ = sift_pg_src_store_op(
            11,
            estate,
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
