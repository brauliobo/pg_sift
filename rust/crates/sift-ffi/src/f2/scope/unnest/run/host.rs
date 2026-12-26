//! C-ABI `extern "C"` leaf imports for `r3_f2su_ffi::unnest_*` (thin `host_pg` & non-throwing C leaves).

pub(crate) use crate::f2::scope::leaf::g3_unnest_a::{
    u_pg_alloc, u_pg_bq_filter, u_pg_bq_open, u_pg_clause_bind, u_pg_const_extract,
    u_pg_datum_copy, u_pg_elem_col_vec, u_pg_elem_eval, u_pg_elem_eval_open, u_pg_float_overflow,
    u_pg_globals, u_pg_heap_attno, u_pg_host_leaves, u_pg_list_nth_int, u_pg_map_begin,
    u_pg_map_end, u_pg_mcxt_ctx, u_pg_node_unpack, u_pg_pair_buf_op, u_pg_pdel_lookup,
    u_pg_phase_visit, u_pg_pipe_sink, u_pg_spec_vatt_col, u_pg_star_attach, u_pg_star_scan_keys,
    u_pg_type_meta, u_pg_un_emit_op, u_pg_un_month_col, u_pg_un_pairs_new, u_pg_un_setup,
    u_pg_vet_begin, u_pg_zone_tests,
};
pub(crate) use crate::f2::scope::leaf::g3_unnest_b1::{
    u_pg_doc_payload, u_pg_estate_open, u_pg_free_exec, u_pg_json_arr_len, u_pg_json_exc,
    u_pg_kexpr_open, u_pg_kexpr_var, u_pg_member_meta, u_pg_pgexpr_derive, u_pg_prep_in_estate,
    u_pg_row_tests_eval, u_pg_row_tests_open, u_pg_scope_row_wanted,
};
pub(crate) use crate::f2::scope::leaf::g3_unnest_b2::{
    u_pg_att_map, u_pg_elem_leaf_pred, u_pg_elem_pushes, u_pg_emit_late, u_pg_err_rethrow,
    u_pg_eval_param, u_pg_get_opcode, u_pg_gsink_finish, u_pg_heap_fetch_qual, u_pg_heap_late_keep,
    u_pg_heap_next, u_pg_heap_open, u_pg_heap_val, u_pg_key_value_text, u_pg_op_strategy,
    u_pg_par_plan_scan, u_pg_par_setup, u_pg_pipe_gated, u_pg_recfn_values, u_pg_rel_meta,
    u_pg_row_test_one, u_pg_try_col_read, u_pg_where_array_ops, u_pg_where_estate,
};
pub(crate) use crate::f2::scope::leaf::g3_unnest_two::t_pg_node_pred;
use core::ffi::{c_char, c_int, c_void};

use sift_abi::{HostMemCtx, SiftErrBuf};

use crate::agg_core::exec::CSiftGranuleDict;
use crate::agg1_exec_ffi::group_rec::{CSiftAggAccIn, CSiftAggStrIn};
use crate::f2::scope::unnest::run::abi::{CSiftAggCol, CSiftAggDerive};
use crate::r3_aex_ffi::agg_abi::{
    CSiftAggExt, CSiftAggPipe, CSiftAggPipeGate, CSiftAggSpec, CSiftAggXElem,
};
use crate::r3_aex_ffi::group_abi::CSiftAggGroup;

pub(crate) use crate::f2::agg::map::kmap::sift_agg_pgexpr_item;

pub use crate::f2::agg::leaf::pg_bridge_a::{sift_r3_pg_list_len, sift_r3_pg_list_nth};

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    #[link_name = "sift_f2agg_mcxt_create"]
    fn raw_f2agg_mcxt_create(
        parent: *mut HostMemCtx,
        name: *const c_char,
        err: *mut SiftErrBuf,
    ) -> *mut HostMemCtx;
    #[link_name = "sift_agg_group_fold_rec"]
    fn raw_agg_group_fold_rec(
        g: *mut CSiftAggGroup,
        key: *const i64,
        str_in: *const CSiftAggStrIn,
        nulls: u64,
        acc: *const CSiftAggAccIn,
    );

    // Non-throwing PG/sift C functions (zero ereport/elog/palloc):
    pub fn MemoryContextResetOnly(cx: *mut c_void);
    pub fn sift_agg_vet_end(v: *mut c_void);

    // Guarded leaves in `src/host_pg/f2_agg_pg_unnest.c`:
}
pub use crate::abi::externs::MemoryContextDelete;
pub use crate::pg::externs::{FreeErrorData, MemoryContextReset};

#[inline]
pub unsafe fn sift_agg_gsink_emit(sink: *mut c_void, w: c_int, r: *const c_void) {
    unsafe { crate::r3_aex_ffi::handles::sift_agg_gsink_emit(sink.cast(), w, r) };
}

pub use crate::col::shred::host_b::sift_shred_held_int;

#[inline]
pub unsafe fn sift_agg_star_joins_none(star: *const c_void) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::agg_core::plan::star_run_exports::sift_agg_star_joins_none(star.cast()) }
}

#[inline]
pub unsafe fn sift_agg_star_scan_end(star: *mut c_void, pipe: *mut CSiftAggPipe) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::agg_core::plan::star_run_exports::sift_agg_star_scan_end(star.cast(), pipe.cast())
    }
}

#[inline]
pub unsafe fn sift_agg_star_add_key_filters(star: *mut c_void, n: u32) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_ajsp_ffi::s1_star_host::sift_agg_star_add_key_filters(star.cast(), n) }
}

#[inline]
pub unsafe fn sift_agg_elem_eval_cols(eev: *const c_void) -> u64 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::unnest_pg::test_eval::sift_agg_elem_eval_cols(eev) }
}

#[inline]
pub unsafe fn sift_agg_elem_eval_pg(eev: *const c_void) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::unnest_pg::test_eval::sift_agg_elem_eval_pg(eev) }
}

#[inline]
pub unsafe fn sift_f2_agg_dict_resolve_cached(
    cd: *mut *const CSiftGranuleDict,
    cg: *mut u64,
    cc: *mut u32,
    d: *const CSiftGranuleDict,
    gen_id: u64,
    k: *const c_char,
    kl: u32,
) -> u32 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::f2::agg::scan::fill::member::sift_f2_agg_dict_resolve_cached(
            cd, cg, cc, d, gen_id, k, kl,
        )
    }
}

#[inline]
pub unsafe fn sift_agg_vec_of_gen(spec: *const CSiftAggSpec, v: c_int) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::agg_core::exec::s1_gen_exports::sift_agg_vec_of_gen(spec.cast(), v) }
}

#[inline]
pub unsafe fn sift_un_pair_buf_free(hb: *mut c_void) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::unnest_pg::pairs_emit::sift_un_pair_buf_free(hb.cast()) }
}

#[inline]
pub unsafe fn sift_agg_scope_router(spec: *const CSiftAggSpec) -> *const c_void {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::agg_plan_ffi::scope_route_host_rt::sift_agg_scope_router(spec.cast()) }
}

#[inline]
pub unsafe fn sift_agg_unnest_path_bounds(x: *const CSiftAggExt) -> *mut c_void {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::unnest_pg::path_filter::sift_agg_unnest_path_bounds(x) }
}

#[inline]
pub unsafe fn sift_f2_def_top_key(
    d: *const crate::f2::storage::abi::base::CColDef,
    key: *mut *const c_char,
    len: *mut c_int,
) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::storage::root::rel::rel::sift_f2_def_top_key(d.cast(), key, len) }
}

#[inline]
pub unsafe fn sift_text_bytes_equal(collid: u32) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::agg_core_b_ffi::shells::sift_text_bytes_equal(collid)
}

#[inline]
pub unsafe fn sift_agg_key_takes_nan(spec: *const CSiftAggSpec, i: c_int) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::agg_core_b_ffi::pipe_exec::sift_agg_key_takes_nan(spec, i) }
}

#[inline]
pub unsafe fn sift_agg_key_generic(spec: *const CSiftAggSpec, c: *const CSiftAggCol) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_apv_ffi::core_a::datum::sift_agg_key_generic(spec, c) }
}

#[inline]
pub unsafe fn sift_agg_elem_null_cast_raises(e: *const CSiftAggXElem, c: c_int) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::unnest_pg::unnest_a::sift_agg_elem_null_cast_raises(e, c) }
}

#[inline]
pub unsafe fn sift_agg_genkeys_bytes(gk: *const c_void) -> u64 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_apv_ffi::core_a::genkeys::sift_agg_genkeys_bytes(gk.cast()) }
}

#[inline]
pub unsafe fn sift_agg_pgexpr_vec_type(spec: *const CSiftAggSpec, d: *const CSiftAggDerive) -> u32 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_apv_ffi::s1_exports::sift_agg_pgexpr_vec_type(spec.cast(), d.cast()) }
}

#[inline]
pub unsafe fn sift_par_unnest_batch(
    un: *mut c_void,
    worker: c_int,
    sl: *const c_void,
    err: *mut c_void,
    out: *mut c_void,
) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::agg_pwt_ffi::par_pin::sift_par_unnest_batch(
            un.cast(),
            worker,
            sl,
            err.cast(),
            out.cast(),
        )
    }
}

#[inline]
pub unsafe fn sift_agg_pin_fold_words(
    g: *mut c_void,
    spec: *const CSiftAggSpec,
    sh: *const c_void,
    row: *const c_void,
) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::agg_pwt_ffi::par_pin_run::sift_agg_pin_fold_words(
            g.cast(),
            spec,
            sh.cast(),
            row.cast(),
        )
    }
}

#[inline]
pub unsafe fn sift_un_late_row_gate(
    pipe: *mut CSiftAggPipe,
    di: *const crate::r3_aex_ffi::unnest_plan_ffi::CSiftUnDeriveIns,
    read: *const *mut c_void,
    lazy: *const bool,
    gon: *mut bool,
    lje: *mut bool,
) -> CSiftAggPipeGate {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::unnest_pg::pairs::sift_un_late_row_gate(
            pipe.cast_const().cast(),
            di.cast(),
            read,
            lazy,
            gon,
            lje,
        )
    }
}

/// # Safety
/// Caller must pass valid PG memory context and NUL-terminated name.
#[inline]
pub unsafe fn sift_f2agg_mcxt_create(
    parent: *mut c_void,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    // SAFETY: forwards to C `sift_f2agg_mcxt_create` with exact `HostMemCtx` ABI.
    unsafe { raw_f2agg_mcxt_create(parent.cast(), name, err) }.cast()
}

/// # Safety
/// Caller must pass valid PG memory context and `List` pointers.
#[inline]
pub unsafe fn sift_r3_pg_list_append_in(
    cx: *mut c_void,
    list: *mut c_void,
    elem: *mut c_void,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        crate::f2::agg::leaf::pg_bridge_a::sift_r3_pg_list_append_in(cx.cast(), list, elem, err)
    }
}

/// # Safety
/// Caller must pass valid `SiftAggGroup`, key, string, and accumulator pointers.
#[inline]
pub unsafe fn sift_agg_group_fold_rec(
    g: *mut c_void,
    key: *const i64,
    str_in: *const CSiftAggStrIn,
    nulls: u64,
    acc: *const CSiftAggAccIn,
) {
    // SAFETY: forwards to C `sift_agg_group_fold_rec` with exact `CSiftAggGroup` ABI.
    unsafe { raw_agg_group_fold_rec(g.cast(), key, str_in, nulls, acc) };
}

#[inline]
unsafe fn budget_apply(b: *mut c_void, comp: c_int, bytes: u64, check_cap: bool) -> bool {
    if b.is_null() || bytes == 0 {
        return true;
    }
    let br = unsafe { &mut *b.cast::<crate::agg1_exec_ffi::CSiftAggBudget>() };
    if check_cap && br.total != u64::MAX && (bytes > br.total || br.reserved > br.total - bytes) {
        return false;
    }
    let idx = comp as usize;
    br.comp_cur[idx] += bytes;
    br.reserved += bytes;
    br.comp_peak[idx] = br.comp_peak[idx].max(br.comp_cur[idx]);
    br.peak_total = br.peak_total.max(br.reserved);
    true
}

/// # Safety
/// `b` must be null or point to a valid `SiftAggBudget`.
#[inline]
pub unsafe fn sift_agg_budget_try_reserve(b: *mut c_void, kind: c_int, bytes: u64) -> bool {
    unsafe { budget_apply(b, kind, bytes, true) }
}

/// # Safety
/// `b` must be null or point to a valid `SiftAggBudget`.
#[inline]
pub unsafe fn sift_agg_budget_reserve_force(b: *mut c_void, kind: c_int, bytes: u64) {
    let _ = unsafe { budget_apply(b, kind, bytes, false) };
}

/// # Safety
/// `b` must be null or point to a valid `SiftAggBudget`.
#[inline]
pub unsafe fn sift_agg_budget_release(b: *mut c_void, kind: c_int, bytes: u64) {
    if !b.is_null() && bytes > 0 {
        let br = unsafe { &mut *b.cast::<crate::agg1_exec_ffi::CSiftAggBudget>() };
        let idx = kind as usize;
        let dec = bytes.min(br.comp_cur[idx]);
        br.comp_cur[idx] -= dec;
        br.reserved = br.reserved.saturating_sub(dec);
    }
}

/// # Safety
/// `spec` must be valid.
#[inline]
pub unsafe fn sift_agg_member_col(spec: *const CSiftAggSpec, attno: c_int) -> CSiftAggCol {
    unsafe { u_pg_spec_vatt_col(spec, attno, 0, 0) }
}

/// # Safety
/// `spec` must be valid.
#[inline]
pub unsafe fn sift_agg_spec_vatt_col(
    spec: *const CSiftAggSpec,
    attno: c_int,
    typid: u32,
    scale: c_int,
) -> CSiftAggCol {
    unsafe { u_pg_spec_vatt_col(spec, attno, typid, scale) }
}
