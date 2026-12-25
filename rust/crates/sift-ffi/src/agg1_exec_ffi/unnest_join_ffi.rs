//! Thin C-ABI FFI shims for dead-LEFT dims, recordset layout/tie-break, test-dim key validation,
//! and plain-relation EXISTS dimension planning
//! (`src/agg/unnest/{cells_two_dead,recordset,test_dim}.c`, `src/agg/exists_rel.c`).

use sift_agg_exec::unnest_dead::{
    compute_recfn_layout, numeric_f8_needs_tiebreak, numeric_f8_tiebreak,
    test_dim_direct_key_status, test_dim_outer_header_ok, test_dim_outer_key_ok,
};
use sift_planner::exists_rel_plan::{
    classify_exists_rel_clause, exists_rel_has_later_dim, exists_rel_match_or_resid,
    exists_rel_probe_ok, exists_rel_subquery_cost,
};

use super::two_plan_ffi::{opt_slice, opt_slice_mut};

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

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn sift_rs_exists_rel_classify_clause(
    is_singleton_rel: bool,
    may_raise: bool,
    is_volatile: bool,
    is_op_expr: bool,
    nargs: i32,
    opno: u32,
    opretset: bool,
    coll_det: bool,
    hashjoinable: bool,
    a_key_ok: bool,
    b_key_ok: bool,
    is_left: bool,
    has_later_dim: bool,
) -> u8 {
    classify_exists_rel_clause(
        is_singleton_rel,
        may_raise,
        is_volatile,
        is_op_expr,
        nargs,
        opno,
        opretset,
        coll_det,
        hashjoinable,
        a_key_ok,
        b_key_ok,
        is_left,
        has_later_dim,
    )
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_exists_rel_match_or_resid(
    may_raise: bool,
    is_volatile: bool,
    is_left: bool,
    has_later_dim: bool,
) -> u8 {
    exists_rel_match_or_resid(may_raise, is_volatile, is_left, has_later_dim)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_exists_rel_probe_ok(
    opno: u32,
    role: i32,
    at: i32,
    probe_is_var: bool,
    probe_plan_ok: bool,
) -> bool {
    exists_rel_probe_ok(opno, role, at, probe_is_var, probe_plan_ok)
}

/// # Safety
/// `roles` must cover `nroles` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_exists_rel_has_later_dim(
    roles: *const i32,
    nroles: i32,
    at: i32,
) -> bool {
    // SAFETY: caller upholds pointer contract.
    exists_rel_has_later_dim(unsafe { opt_slice(roles, nroles) }, at)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_exists_rel_subquery_cost(
    subpath_total_cost: f64,
    subpath_rows: f64,
    cpu_tuple_cost: f64,
) -> f64 {
    exists_rel_subquery_cost(subpath_total_cost, subpath_rows, cpu_tuple_cost)
}
