//! Thin C-ABI FFI shims for dead-LEFT dims, recordset layout/tie-break, test-dim key validation,
//! and plain-relation EXISTS dimension planning
//! (`src/agg/unnest/{cells_two_dead,recordset,test_dim}.c`, `src/agg/exists_rel.c`).

use sift_agg_exec::unnest_dead::{
    compute_recfn_layout, numeric_f8_needs_tiebreak, numeric_f8_tiebreak,
    test_dim_direct_key_status, test_dim_outer_header_ok, test_dim_outer_key_ok,
};

use crate::agg::exec::two::plan_exports::opt_slice;

// ---- src/agg/unnest/{recordset,test_dim}.c ----

/// # Safety
/// `col_types` and `col_kinds` must cover `ncols`; out pointers must be valid and writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_un_recfn_layout(
    fn_kind: u32,
    ncols: i32,
    ord_slot: i32,
    col_types: *const u32,
    col_kinds: *const bool,
    kind_slot_out: *mut i32,
    desc_natts_out: *mut i32,
    has_late_out: *mut bool,
) {
    // SAFETY: caller upholds pointer contracts.
    let lay = compute_recfn_layout(
        fn_kind,
        ncols,
        ord_slot,
        unsafe { opt_slice(col_types, ncols) },
        unsafe { opt_slice(col_kinds, ncols) },
    );
    if !kind_slot_out.is_null() {
        // SAFETY: caller guarantees writable pointer.
        unsafe { *kind_slot_out = lay.kind_slot };
    }
    if !desc_natts_out.is_null() {
        // SAFETY: caller guarantees writable pointer.
        unsafe { *desc_natts_out = lay.desc_natts };
    }
    if !has_late_out.is_null() {
        // SAFETY: caller guarantees writable pointer.
        unsafe { *has_late_out = lay.has_late };
    }
}

pub(crate) fn sift_rs_un_numeric_f8_needs_tiebreak(fv: f64) -> bool {
    numeric_f8_needs_tiebreak(fv)
}

pub(crate) fn sift_rs_un_numeric_f8_tiebreak(fv: f64, cmp: i32) -> f64 {
    numeric_f8_tiebreak(fv, cmp)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn sift_rs_un_test_dim_outer_hdr_ok(
    md: i32,
    nmain: i32,
    dim_rels_len: i32,
    mode: u32,
    first_row: bool,
    probed: bool,
    has_on: bool,
    nkeys: i32,
) -> bool {
    test_dim_outer_header_ok(
        md,
        nmain,
        dim_rels_len,
        mode,
        first_row,
        probed,
        has_on,
        nkeys,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn sift_rs_un_test_dim_outer_key_ok(
    kx: i32,
    kres: i32,
    fsrc: u32,
    fatt: i32,
    fatt_is_json: bool,
    ftype: u32,
    has_relid: bool,
    kvarno: u32,
    kvarno_in_drel: bool,
) -> bool {
    test_dim_outer_key_ok(
        kx,
        kres,
        fsrc,
        fatt,
        fatt_is_json,
        ftype,
        has_relid,
        kvarno,
        kvarno_in_drel,
    )
}

pub(crate) fn sift_rs_un_test_dim_direct_key_status(
    fsrc: u32,
    fatt: i32,
    fatt_is_json: bool,
    ftype: u32,
    fdim: i32,
    td_dim: i32,
    cur_dim: i32,
) -> u8 {
    test_dim_direct_key_status(fsrc, fatt, fatt_is_json, ftype, fdim, td_dim, cur_dim)
}

// ---- src/agg/exists_rel.c ----
