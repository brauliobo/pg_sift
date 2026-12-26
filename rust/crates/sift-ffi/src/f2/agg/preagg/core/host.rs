//! Guarded PG host leaf imports and ergonomic Rust helpers for `preagg_core_ffi`.

pub(crate) use crate::f2c_preagg_derived_ffi::pdl_pg::derived_am::sift_derived_part_id;

#[inline]
pub(crate) unsafe fn sift_derived_kind(amoid: u32) -> u32 {
    unsafe { (crate::f2c_preagg_derived_ffi::pdl_pg::derived_bind::sift_derived_kind(amoid)) as _ }
}
pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
    sift_f2e_pg_bms_is_member, sift_f2e_pg_gran_hdr_chunk_no_overflow, sift_pg_pp_call_c,
    sift_pg_pp_collect_query_rels, sift_pg_pp_env, sift_pg_pp_expr_leaf, sift_pg_pp_list_bms,
    sift_pg_pp_mcxt_op, sift_pg_pp_node_view, sift_pg_pp_note_stat, sift_pg_pp_plan_op,
    sift_pg_pp_pred_ctx_op, sift_pg_pp_rel_info, sift_pg_pp_rel_op,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use super::abi::{
    CPgEnvState, CPgNodeView, CPgPlanRelInfo, CPgRelInfo, CSiftDerivedBase, CSiftF2StoreView,
    CSiftPreaggCubeStats, CSiftPreaggPart,
};
use crate::am_table_ffi::col_api::SiftColSchema;
use crate::f2c_preagg_derived_ffi::derived_abi::{
    SiftDerivedLedger, SiftDerivedLinkHeader, SiftDerivedRecord,
};
use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::r3_f2_pc_ffi::pg_rs_call;
use crate::r3_f2as_ffi::err_failed;

pub(crate) const PG_SNAPSHOT_MVCC: u32 = 0;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct CSiftPreaggCdDigest {
    pub delta_cut: u64,
    pub h0: u64,
    pub h1: u64,
}

pub(crate) use crate::f2d_storage_ffi::stor_pg::{sift_derived_proj_orderable, sift_f2_pin_unhold};
pub(crate) use crate::r3_f2as_ffi::pg_bridge_a::sift_r3_pg_count_index_scan;

unsafe extern "C" {
    #[link_name = "sift_f2agg_mcxt_create"]
    fn sift_f2agg_mcxt_create_raw(
        parent: *mut HostMemCtx,
        name: *const c_char,
        err: *mut SiftErrBuf,
    ) -> *mut HostMemCtx;

}
#[allow(unused_imports)]
pub(crate) use crate::c_host::sift_host_check_interrupts;

#[inline]
pub(crate) unsafe fn bms_next_member(a: *const c_void, prevbit: c_int) -> c_int {
    unsafe { crate::pg::externs::bms_next_member(a, prevbit) }
}

#[inline]
pub(crate) unsafe fn bms_free(a: *mut c_void) {
    unsafe { crate::f2::agg::leaf::pg_bridge_a::bms_free(a) };
}

#[allow(non_snake_case)]
#[inline]
pub(crate) unsafe fn MemoryContextGetParent(cx: *mut c_void) -> *mut c_void {
    (unsafe { crate::f2::agg::leaf::pg_bridge_a::MemoryContextGetParent(cx.cast()) }).cast()
}

#[allow(non_snake_case)]
#[inline]
pub(crate) unsafe fn MemoryContextMemAllocated(cx: *mut c_void, recurse: bool) -> usize {
    unsafe { crate::pg::externs::MemoryContextMemAllocated(cx, recurse) }
}

#[inline]
pub(crate) unsafe fn sift_stats_rollup_miss(
    relid: u32,
    slug: *const c_char,
    fixable: bool,
    queries: i64,
    units: i64,
) {
    unsafe {
        crate::agg_core_b_ffi::sql_exec::sift_stats_rollup_miss(
            relid, slug, fixable, queries, units,
        )
    };
}

#[inline]
pub(crate) unsafe fn sift_agg_agg_linear(
    spec: *const c_void,
    agg: *const c_void,
    out: *mut c_void,
) -> bool {
    unsafe {
        crate::r3_apv_ffi::core_a::misc::sift_agg_agg_linear(spec.cast(), agg.cast(), out.cast())
    }
}

#[inline]
pub(crate) unsafe fn sift_agg_star_dim_try(spec: *const c_void, dim: c_int) -> *const c_void {
    (unsafe { crate::agg_core::plan::star_run_exports::sift_agg_star_dim_try(spec.cast(), dim) })
        .cast()
}

#[inline]
pub(crate) unsafe fn sift_derived_cursor_find(
    cur: *mut c_void,
    ledger: *const SiftDerivedLedger,
    r#gen: u64,
    g: u32,
    gran_only: bool,
) -> *const SiftDerivedRecord {
    unsafe {
        crate::f2::preagg::derived_ledger_api::dir::sift_derived_cursor_find(
            cur.cast(),
            ledger,
            r#gen,
            g,
            gran_only,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_derived_granule_record(
    ledger: *const SiftDerivedLedger,
    r#gen: u64,
    g: u32,
) -> *const SiftDerivedRecord {
    unsafe { crate::f2::preagg::derived_ledger_api::sift_derived_granule_record(ledger, r#gen, g) }
}

#[inline]
pub(crate) unsafe fn sift_derived_record(
    ledger: *const SiftDerivedLedger,
    r#gen: u64,
) -> *const SiftDerivedRecord {
    unsafe { crate::f2::preagg::derived_ledger_api::sift_derived_record(ledger, r#gen) }
}

#[inline]
pub(crate) unsafe fn sift_derived_get(
    ledger: *const SiftDerivedLedger,
    idx: c_int,
    out: *mut SiftDerivedRecord,
) -> *const SiftDerivedRecord {
    (unsafe { crate::f2::preagg::derived_ledger_api::sift_derived_get(ledger, idx, out) })
        .cast_const()
        .cast()
}

#[inline]
pub(crate) unsafe fn sift_agg_spec_cubeable(
    spec: *const c_void,
    sketches: bool,
    paths: bool,
    sets: bool,
) -> bool {
    unsafe {
        crate::r3_apv_ffi::core_a::misc::sift_agg_spec_cubeable(spec.cast(), sketches, paths, sets)
    }
}

#[inline]
pub(crate) unsafe fn sift_agg_preagg_star_ok(spec: *const c_void) -> bool {
    unsafe { crate::r3_apv_ffi::core_a::misc::sift_agg_preagg_star_ok(spec.cast()) }
}

#[inline]
pub(crate) unsafe fn sift_preagg_cd_slot(cd: *const c_void, g: u32) -> CSiftPreaggCdDigest {
    {
        let _r = unsafe { crate::f2::preagg::api::cd_stamp::sift_preagg_cd_slot(cd, g) };
        unsafe { core::ptr::read((&raw const _r).cast()) }
    }
}

#[inline]
pub(crate) unsafe fn sift_agg_two_filter_dims_ok(
    spec: *const c_void,
    slot: c_int,
    ext: *mut c_void,
    ld: *mut u32,
    m_out: *mut c_int,
    mr_out: *mut c_int,
) -> bool {
    unsafe {
        crate::unnest_pg::cells_two_dead::sift_agg_two_filter_dims_ok(
            spec.cast(),
            slot,
            ext.cast(),
            ld,
            m_out,
            mr_out,
        )
    }
}

pub(crate) use crate::r3_ajsp_ffi::maint_quar_entry_ffi::sift_index_quarantined;

#[inline]
pub(crate) unsafe fn sift_preagg_plan_is_month_only(def: *const c_void) -> bool {
    // SAFETY: forwards to `agg_cohort_kmap_ffi::sift_preagg_plan_is_month_only`.
    unsafe { crate::r3_f2as_ffi::agg_cohort_kmap_ffi::sift_preagg_plan_is_month_only(def.cast()) }
}

#[inline]
pub(crate) unsafe fn sift_pg_pp_rel_schema(
    heap: *mut c_void,
    base: *mut c_void,
    sc_out: *mut *const SiftColSchema,
    first_out: *mut *const c_int,
    nkey_out: *mut c_int,
    key_cols_out: *mut *const u16,
    stale_out: *mut bool,
    err: *mut SiftErrBuf,
) {
    // SAFETY: delegates to guarded C leaves (`op=15` for table store, `rel_op(10)` for col index).
    unsafe {
        if heap == base {
            let mut st: *mut CSiftF2StoreView = ptr::null_mut();
            sift_pg_pp_call_c(
                15,
                base,
                ptr::addr_of_mut!(st).cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                0,
                err,
            );
            if has_err(err) || st.is_null() {
                return;
            }
            *sc_out = (*st).schema;
            if !first_out.is_null() {
                *first_out = (*st).att_first;
            }
            if !nkey_out.is_null() {
                *nkey_out = (*st).nkey;
            }
            if !key_cols_out.is_null() {
                *key_cols_out = (*st).key_cols.as_ptr();
            }
            if !stale_out.is_null() {
                *stale_out = false;
            }
        } else {
            let mut ptrs = [ptr::null::<c_void>(); 3];
            let mut ints = [0i32; 2];
            sift_pg_pp_rel_op(
                11,
                0,
                base,
                0,
                ptrs.as_mut_ptr().cast(),
                ints.as_mut_ptr().cast(),
                err,
            );
            if has_err(err) {
                return;
            }
            *sc_out = ptrs[0].cast();
            if !first_out.is_null() {
                *first_out = ptrs[1].cast();
            }
            if !nkey_out.is_null() {
                *nkey_out = ints[0];
            }
            if !key_cols_out.is_null() {
                *key_cols_out = ptrs[2].cast();
            }
            if !stale_out.is_null() {
                *stale_out = ints[1] != 0;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) unsafe fn sift_pg_pp_derived_op(
    op: c_int,
    heap: *mut c_void,
    index: *mut c_void,
    base: *mut c_void,
    store: *mut c_void,
    b_io: *mut CSiftDerivedBase,
    spec_out: *mut *const c_void,
    hdr_out: *mut SiftDerivedLinkHeader,
    oid_out: *mut u32,
    gran_out: *mut u32,
    err: *mut SiftErrBuf,
) {
    // SAFETY: dispatches to guarded `sift_pg_pp_call_c` ops 45..=51.
    unsafe {
        match op {
            0 => {
                sift_pg_pp_call_c(
                    45,
                    heap,
                    index,
                    base,
                    b_io.cast(),
                    store as usize as u64,
                    0,
                    err,
                );
            }
            1 => {
                sift_pg_pp_call_c(46, heap, index, base, b_io.cast(), 0, 0, err);
            }
            2 => {
                sift_pg_pp_call_c(47, heap, index, b_io.cast(), spec_out.cast(), 0, 0, err);
            }
            3 => {
                sift_pg_pp_call_c(
                    48,
                    b_io.cast(),
                    index,
                    ptr::null_mut(),
                    hdr_out.cast(),
                    0,
                    0,
                    err,
                );
            }
            4 => {
                sift_pg_pp_call_c(
                    49,
                    heap,
                    oid_out.cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    err,
                );
            }
            5 => {
                sift_pg_pp_call_c(
                    50,
                    index,
                    gran_out.cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    err,
                );
            }
            _ => {
                sift_pg_pp_call_c(
                    51,
                    index,
                    b_io.cast(),
                    hdr_out.cast(),
                    ptr::null_mut(),
                    0,
                    0,
                    err,
                );
            }
        }
    }
}

#[inline]
pub(crate) fn part_cube_bytes(pp: &CSiftPreaggPart, k: usize) -> u64 {
    let start = pp.cube[k].cells_off;
    let end = if k + 1 < pp.ncubes as usize {
        u64::from(pp.cube[k + 1].gran_dir_off)
    } else if pp.dist_off > 0 {
        pp.dist_off
    } else {
        pp.sec_len
    };
    end.saturating_sub(start)
}

#[inline]
pub(crate) fn sift_preagg_physical_cost(inp: &super::abi::CSiftPreaggCostInput) -> f64 {
    let io_work = inp.cube_bytes / 144.0;
    let base_work = inp.uncovered_rows + inp.boundary_rows + inp.fallback_work;
    let tie = f64::from(inp.ndims) * 0.01 + f64::from(inp.cell_size) * 0.0001;
    let empty_pen = if inp.cube_bytes <= 0.0 && inp.est_cells <= 0.0 {
        1e12
    } else {
        0.0
    };
    empty_pen + base_work + io_work + inp.est_cells + tie
}

#[inline]
pub(crate) const fn sift_derived_classify_leaf(inp: &super::abi::CSiftDerivedLeafInput) -> u32 {
    if inp.pruned {
        return 4;
    }
    if !inp.has_derived {
        return 3;
    }
    if !inp.has_col_delta
        && !inp.has_dv_delta
        && !inp.has_rel_edit
        && (!inp.has_prior_cd || inp.cd_matches)
    {
        return super::abi::SIFT_COV_DIRECT;
    }
    if !inp.live_enabled || !inp.baseline_valid || !inp.delta_bounded {
        return super::abi::SIFT_COV_REFOLD;
    }
    if inp.has_prior_cd && (!inp.cd_matches || inp.has_dv_delta) && !inp.prior_cd_ready {
        return super::abi::SIFT_COV_REFOLD;
    }
    super::abi::SIFT_COV_CORRECT
}

#[inline]
pub(crate) fn sift_preagg_elem_raw_budget(rows: u64, match_frac: f64, row_elems: f64) -> f64 {
    let r = rows as f64;
    let frac = match_frac.clamp(0.01, 1.0);
    r * (1.0 - frac) * 2.45 + r * frac * row_elems * 1.6
}

#[inline]
pub(crate) fn sift_preagg_elem_cube_per_cell(cd: &CSiftPreaggCubeDesc, has_dist: bool) -> f64 {
    let mut pc = 0.75 + 0.10 * f64::from(cd.ndims).max(1.0);
    if has_dist {
        pc += 0.10;
    }
    for d in 0..usize::from(cd.ndims) {
        if cd.dim_kind[d] == sift_abi::format::SIFT_PDIM_DICT32
            || cd.dim_kind[d] == sift_abi::format::SIFT_PDIM_IMAGE32
        {
            pc += 0.05;
        }
    }
    pc * 3.75
}

#[inline]
pub(crate) fn sift_preagg_stored_read_work(summary_pages: f64, cell_work: f64) -> f64 {
    summary_pages * 750.0 + cell_work
}

#[inline]
pub(crate) const fn sift_preagg_delta_ok(nrows: u32, n: u16) -> bool {
    let cap = 1228u32;
    let pct = nrows * 15 / 100;
    let lim = if cap < pct { cap } else { pct };
    (n as u32) <= lim
}

#[inline]
pub(crate) const fn sift_pag_month_first_day(month_id: i32) -> i32 {
    let mid = month_id as i64;
    let fm = mid.div_euclid(12);
    let m = (mid - fm * 12) + 1;
    let mut y = 2000 + fm;
    if m <= 2 {
        y -= 1;
    }
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    (era * 146_097 + doe - 719_468 - 10_957) as i32
}

#[inline]
pub(crate) unsafe fn sift_host_current_mcxt() -> *mut c_void {
    // SAFETY: calls canonical `sift_host_current_mcxt`.
    unsafe { crate::flip5_agg_exec::sift_host_current_mcxt().cast() }
}

#[inline]
pub(crate) unsafe fn sift_f2agg_mcxt_create(
    parent: *mut c_void,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    // SAFETY: calls guarded `sift_f2agg_mcxt_create`.
    unsafe { sift_f2agg_mcxt_create_raw(parent.cast(), name, err).cast() }
}

/// Runs `f` inside a PG FFI frame and raises any captured PG error after Rust drops finish.
#[inline]
pub(crate) unsafe fn run_pg_ret<T, F: FnOnce(*mut SiftErrBuf) -> T>(
    rel: *mut c_void,
    default: T,
    f: F,
) -> T {
    let mut out = default;
    // SAFETY: `pg_rs_call` drops `f`'s locals before calling `sift_pg_raise_status`.
    unsafe {
        pg_rs_call(rel, |eb| {
            out = f(eb);
            crate::r3_f2as_ffi::err_status(eb)
        });
    }
    out
}

#[inline]
pub(crate) fn pg_env() -> CPgEnvState {
    let mut st = CPgEnvState::default();
    // SAFETY: writes to stack struct.
    unsafe { sift_pg_pp_env(&mut st) };
    st
}

#[inline]
pub(crate) unsafe fn pg_rel_info(
    rel: *mut c_void,
    read_nblocks: bool,
    err: *mut SiftErrBuf,
) -> CPgRelInfo {
    let mut info = CPgRelInfo {
        oid: 0,
        am: 0,
        indrelid: 0,
        relkind: 0,
        is_index: false,
        indisvalid: false,
        indisready: false,
        has_pred: false,
        has_list_lookup: false,
        has_unnest: false,
        natts: 0,
        nblocks: 0,
        relname: ptr::null(),
        unnest_opt: ptr::null(),
        indpred: ptr::null_mut(),
    };
    // SAFETY: guarded C leaf.
    unsafe { sift_pg_pp_rel_info(rel, read_nblocks, &mut info, err) };
    info
}

#[inline]
pub(crate) unsafe fn pg_rel_oid(rel: *const c_void) -> u32 {
    if rel.is_null() {
        return 0;
    }
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: reads `RelationGetRelid`.
    unsafe { pg_rel_info(rel.cast_mut(), false, &mut eb).oid }
}

#[inline]
fn pt_list_op(a: u64, b: u64, c: u64, d: c_int) -> u64 {
    let mut o = 0u64;
    let _ = crate::flip6_planner::pb::rules_cte::pt_list_dispatch_rs(a, b, c, d, &mut o);
    o
}

#[inline]
pub(crate) unsafe fn pg_list_len(l: *const c_void) -> c_int {
    pt_list_op(l as usize as u64, 0, 0, 0) as c_int
}

#[inline]
pub(crate) unsafe fn pg_list_nth(l: *const c_void, i: c_int) -> *mut c_void {
    pt_list_op(l as usize as u64, i as u64, 0, 1) as usize as *mut c_void
}

#[inline]
pub(crate) unsafe fn pg_list_nth_oid(l: *const c_void, i: c_int) -> u32 {
    pt_list_op(l as usize as u64, i as u64, 0, 3) as u32
}

#[inline]
pub(crate) unsafe fn pg_list_set_ptr(l: *mut c_void, i: c_int, p: *mut c_void) {
    let _ = pt_list_op(l as usize as u64, i as u64, p as usize as u64, 18);
}

#[inline]
pub(crate) unsafe fn pg_list_member_ptr(l: *const c_void, p: *const c_void) -> bool {
    pt_list_op(l as usize as u64, p as usize as u64, 0, 6) != 0
}

#[inline]
pub(crate) unsafe fn pg_list_free(l: *mut c_void) {
    if !l.is_null() {
        let _ = pt_list_op(l as usize as u64, 0, 0, 17);
    }
}

#[inline]
pub(crate) unsafe fn pg_list_nth_int(l: *const c_void, i: c_int) -> c_int {
    pt_list_op(l as usize as u64, i as u64, 0, 2) as i64 as c_int
}

#[inline]
pub(crate) unsafe fn pg_bms_next(bms: *const c_void, prev: c_int) -> c_int {
    // SAFETY: non-throwing bitmapset step.
    unsafe { bms_next_member(bms, prev) }
}

#[inline]
pub(crate) unsafe fn pg_bms_free(bms: *mut c_void) {
    if !bms.is_null() {
        // SAFETY: frees bitmapset.
        unsafe { bms_free(bms) };
    }
}

#[inline]
pub(crate) unsafe fn pg_list_append_ptr(
    l: *mut c_void,
    p: *mut c_void,
    _err: *mut SiftErrBuf,
) -> *mut c_void {
    pt_list_op(l as usize as u64, p as usize as u64, 0, 7) as usize as *mut c_void
}

#[inline]
pub(crate) unsafe fn pg_list_append_oid(
    l: *mut c_void,
    oid: u32,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    // SAFETY: guarded lappend_oid.
    unsafe { sift_pg_pp_list_bms(9, l, 0, u64::from(oid), err) as usize as *mut c_void }
}

#[inline]
pub(crate) unsafe fn pg_alloc_cur(bytes: usize, zero: bool) -> *mut u8 {
    // SAFETY: allocates in current PG MemoryContext.
    unsafe { host_alloc_in(ptr::null_mut::<HostMemCtx>(), bytes.max(1), 8, zero).cast::<u8>() }
}

#[inline]
pub(crate) unsafe fn pg_mcxt_switch(cx: *mut c_void) -> *mut c_void {
    // SAFETY: MemoryContextSwitchTo is non-throwing.
    unsafe { sift_pg_pp_mcxt_op(0, cx, ptr::null(), 0, 0, ptr::null_mut()) }
}

#[inline]
pub(crate) unsafe fn pg_mcxt_parent(cx: *mut c_void) -> *mut c_void {
    // SAFETY: MemoryContextGetParent is non-throwing.
    unsafe { MemoryContextGetParent(cx) }
}

#[inline]
pub(crate) unsafe fn pg_mcxt_mem(cx: *mut c_void) -> usize {
    // SAFETY: MemoryContextMemAllocated is non-throwing.
    unsafe { MemoryContextMemAllocated(cx, true) }
}

#[inline]
pub(crate) unsafe fn pg_mcxt_create_exact(
    parent: *mut c_void,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    // SAFETY: guarded exact AllocSet creation.
    unsafe { sift_pg_pp_mcxt_op(3, parent, name, 0, 0, err) }
}

#[inline]
pub(crate) unsafe fn pg_alloc_aligned(
    sz: usize,
    align: usize,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    // SAFETY: guarded aligned alloc.
    unsafe { sift_pg_pp_mcxt_op(4, ptr::null_mut(), ptr::null(), sz, align, err) }
}

#[inline]
pub(crate) unsafe fn pg_pred_implied(
    pred: *mut c_void,
    clauses: *mut c_void,
    single_clause: bool,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: guarded predicate_implied_by.
    unsafe {
        sift_pg_pp_expr_leaf(
            9,
            0,
            0,
            0,
            u32::from(single_clause),
            pred,
            clauses.cast(),
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn pg_plan_rel_info(
    root: *mut c_void,
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> CPgPlanRelInfo {
    let mut o = CPgPlanRelInfo {
        glob: ptr::null(),
        glob_cx: ptr::null_mut(),
        parent_root: ptr::null(),
        parse: ptr::null(),
        rtable_len: 0,
        heap_oid: 0,
        rows: 0.0,
        tuples: 0.0,
        all_baserels_eq: false,
        has_pseudoconst_quals: false,
        limit_of: 0,
        indexlist: ptr::null_mut(),
    };
    // SAFETY: guarded PG PlannerInfo/RelOptInfo reader.
    unsafe {
        sift_pg_pp_plan_op(
            0,
            root,
            rel,
            ptr::addr_of_mut!(o).cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            0.0,
            0.0,
            err,
        );
    }
    o
}

#[inline]
pub(crate) unsafe fn pg_ix_info(ix: *const c_void) -> (u32, u32, bool, bool, bool) {
    let mut u = [0u32; 3];
    // SAFETY: non-throwing IndexOptInfo read.
    unsafe {
        sift_pg_pp_plan_op(
            1,
            ptr::null_mut(),
            ptr::null_mut(),
            ix.cast_mut(),
            u.as_mut_ptr().cast(),
            ptr::null_mut(),
            0.0,
            0.0,
            ptr::null_mut(),
        );
    }
    (
        u[0],
        u[1],
        (u[2] & 1) != 0,
        (u[2] & 2) != 0,
        (u[2] & 4) != 0,
    )
}

#[inline]
pub(crate) unsafe fn pg_snapshot_is_mvcc(snap: *const c_void) -> bool {
    if snap.is_null() {
        return false;
    }
    // SAFETY: `SnapshotData.snapshot_type` is the first u32 field of PG `SnapshotData`.
    unsafe { *snap.cast::<u32>() == PG_SNAPSHOT_MVCC }
}

/// Checks `err_failed(err)` convenience re-export.
#[inline]
pub(crate) fn has_err(err: *const SiftErrBuf) -> bool {
    err_failed(err)
}

/// Direct `sift_pag_cell_size` computation in Rust.
#[inline]
pub(crate) const fn pag_cell_size(cd: &CSiftPreaggCubeDesc) -> u32 {
    let bins = if cd.bin_meas != 0 { 24 } else { 0 };
    let enum_sz = (if (cd.flags & (1 << 4)) != 0 { 48 } else { 0 })
        + (if (cd.flags & (1 << 5)) != 0 { 16 } else { 0 });
    let fact = if (cd.flags & (1 << 3)) != 0 {
        8 + (cd.nmeasures as usize) * 48 + bins + enum_sz
    } else {
        0
    };
    let ndist = (cd.ndistinct as usize) * if cd.bin_meas != 0 { 6 } else { 1 };
    (144 + (cd.nmeasures as usize) * 48 + bins + fact + ndist * 8 + (cd.nsketches as usize) * 8)
        as u32
}

/// Helper to read `SiftPreaggCubeStats` slice if non-null.
#[inline]
pub(crate) unsafe fn cube_stat_at(
    stats: *const CSiftPreaggCubeStats,
    k: usize,
) -> Option<CSiftPreaggCubeStats> {
    if stats.is_null() {
        None
    } else {
        // SAFETY: caller guarantees `k` is in bounds when `stats` is non-null.
        Some(unsafe { *stats.add(k) })
    }
}

/// Checks whether a `SiftPreaggGranOffer` leaf maps through `phys`.
#[inline]
pub(crate) unsafe fn offer_leaf_of(o: &CSiftF2GranOffer, leaf: c_int) -> c_int {
    // SAFETY: delegates to `CSiftF2GranOffer::offer_leaf`.
    unsafe { o.offer_leaf(leaf) }
}

/// Shared non-throwing PG Node inspector.
#[inline]
pub(crate) fn pg_node_view(n: *const c_void, strip: bool) -> CPgNodeView {
    let mut v = CPgNodeView {
        kind: 0,
        flag: false,
        subkind: 0,
        varno: 0,
        varlevelsup: 0,
        opno: 0,
        collid: 0,
        typid: 0,
        args: ptr::null(),
        inner: ptr::null(),
        constval: 0,
    };
    // SAFETY: non-throwing PG NodeTag inspector.
    unsafe { sift_pg_pp_node_view(n, strip, &mut v) };
    v
}

/// Shared guarded `sift_agg_arm_candidate_refused("sift_preagg", ...)` call.
#[inline]
pub(crate) unsafe fn refuse_preagg_cand(
    cand: &super::abi::CSiftRefusalCandidate,
    why: u32,
    relname: *const c_char,
    is_shape: bool,
    err: *mut SiftErrBuf,
) {
    // SAFETY: guarded PG refusal recorder.
    unsafe {
        sift_pg_pp_plan_op(
            4,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::from_ref(cand).cast_mut().cast(),
            why as usize as *mut c_void,
            relname.cast_mut().cast(),
            if is_shape { 1.0 } else { 0.0 },
            0.0,
            err,
        );
    }
}

/// Shared guarded `sift_agg_spec_range_days` call.
#[inline]
pub(crate) unsafe fn spec_range_days_inner(
    root: *mut c_void,
    rel: *mut c_void,
    heap: *mut c_void,
    base: *mut c_void,
    spec: *const c_void,
    err: *mut SiftErrBuf,
) -> (bool, [f64; 3]) {
    let args = [heap, base, spec.cast_mut()];
    let mut ok = false;
    let mut days = [0.0f64; 3];
    // SAFETY: guarded `sift_agg_spec_range_days`.
    unsafe {
        sift_pg_pp_plan_op(
            6,
            root,
            rel,
            args.as_ptr().cast_mut().cast(),
            ptr::addr_of_mut!(ok).cast(),
            days.as_mut_ptr().cast(),
            0.0,
            0.0,
            err,
        );
    }
    (ok, days)
}

/// Shared guarded `sift_f2_store_open` call.
#[inline]
pub(crate) unsafe fn store_open_inner(rel: *mut c_void, err: *mut SiftErrBuf) -> *mut c_void {
    let mut st: *mut c_void = ptr::null_mut();
    // SAFETY: guarded `sift_f2_store_open`.
    unsafe {
        sift_pg_pp_call_c(
            15,
            rel,
            ptr::addr_of_mut!(st).cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            0,
            err,
        );
    }
    st
}

/// Shared check that `base` is either `heap` or a valid, ready, non-stale column index.
#[inline]
pub(crate) unsafe fn rel_base_ok(
    heap: *mut c_void,
    base: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    if base == heap {
        return true;
    }
    // SAFETY: guarded `pg_rel_info` and `sift_pg_pp_rel_schema`.
    unsafe {
        let bi = pg_rel_info(base, false, err);
        if has_err(err) {
            return false;
        }
        let mut sc: *const SiftColSchema = ptr::null();
        let mut stale = false;
        sift_pg_pp_rel_schema(
            heap,
            base,
            &mut sc,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut stale,
            err,
        );
        !has_err(err) && bi.indisvalid && bi.indisready && !stale
    }
}

/// Non-throwing wrapper around `sift_preagg_stored_oid_allowed` (`preagg_source.h`).
#[inline]
pub(crate) unsafe fn sift_preagg_stored_oid_allowed(oid: u32, veto: *const c_void) -> bool {
    // SAFETY: `op = 13` reads `veto` list without allocating or throwing.
    unsafe { sift_pg_pp_list_bms(13, veto.cast_mut(), oid as c_int, 0, ptr::null_mut()) != 0 }
}

/// Shared guarded `sift_plan_cache_get*` / `sift_f2_slab_view` call.
#[inline]
pub(crate) unsafe fn pg_plan_cache_get(
    rel: *mut c_void,
    snap: *mut c_void,
    plan_only: bool,
    slab_view: bool,
    err: *mut SiftErrBuf,
) -> *const super::abi::CSiftPlanSnapshot {
    let mut bp: *const super::abi::CSiftPlanSnapshot = ptr::null();
    // SAFETY: guarded plan cache call.
    unsafe {
        sift_pg_pp_call_c(
            23,
            rel,
            snap,
            ptr::addr_of_mut!(bp).cast(),
            ptr::null_mut(),
            u64::from(plan_only),
            u64::from(slab_view),
            err,
        );
    }
    bp
}
