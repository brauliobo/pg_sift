pub(crate) use sift_pg_f2_scope::preagg::pdl::derived_am::sift_derived_part_id;
#[inline]
pub(crate) fn sift_derived_kind(amoid: u32) -> u32 {
    unsafe { (sift_pg_f2_scope::preagg::pdl::derived_bind::sift_derived_kind(amoid)) as _ }
}
use super::abi::{CPgEnvState, CPgNodeView, CPgPlanRelInfo, CPgRelInfo, CSiftDerivedBase, CSiftPreaggPart};
use crate::common::call_eb;
pub(crate) use crate::leaf::ops::{
    GranuleHeader, copy_predicate, copy_relname, pp_agg_correction_view, pp_agg_key_bin, pp_agg_note_preagg_used,
    pp_agg_pgexpr_vars, pp_agg_qual_plan_optional, pp_agg_qual_scankeys, pp_delta_changes, pp_delta_close,
    pp_delta_open, pp_derived_base_close, pp_derived_base_of, pp_derived_bind, pp_derived_bound,
    pp_derived_cursor_open, pp_derived_identity, pp_derived_ledger_read, pp_derived_meta_has_dir,
    pp_derived_note_unusable, pp_derived_plan_base_oid, pp_dvd_horizon_open, pp_expr_array_values,
    pp_expr_btree_strategy, pp_expr_commutator, pp_expr_element_type, pp_expr_pred_key_value,
    pp_expr_predicate_implied_by, pp_expr_replace_rhs_placeholder, pp_expr_vqual_absent_leaf, pp_expr_vqual_dict_pred,
    pp_f2_deletes_heard, pp_f2_pin_dv_granule, pp_f2_pin_hold, pp_f2_store_open, pp_f2_store_open_owner,
    pp_get_rel_name, pp_index_advice, pp_index_close, pp_index_open, pp_lookup_relid, pp_plan_cache_get,
    pp_preagg_cd_prior_granule, pp_preagg_cd_read, pp_preagg_cond_open, pp_preagg_cost_synopsis_read_meta,
    pp_preagg_cost_synopsis_read_meta_2, pp_preagg_family_meta_read, pp_preagg_index_granularity,
    pp_preagg_index_prepare, pp_preagg_packed_dv, pp_preagg_rows_known, pp_preagg_v2_subtract, pp_pred_ctx_begin,
    pp_pred_ctx_eval, pp_rel_attno, pp_rel_index_list, pp_rel_unique_bound, pp_relation_get_descr, pp_relid_relam,
    pp_serializable_conflict_out_needed, pp_stage_flush, pp_stat_add, pp_table_close, pp_table_open,
    pp_try_index_open_nowait, sift_f2e_pg_bms_is_member, sift_pg_pp_collect_query_rels, sift_pg_pp_env,
    sift_pg_pp_node_view, sift_pg_pp_note_stat, sift_pg_pp_rel_info, sift_preagg_stored_oid_allowed, veto_append,
};
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, PgList, SiftErrBuf};
use sift_host::SiftError;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_storage::storage::common::pg_rs_call;
use sift_pg_f2_storage::storage::leaf;
pub(crate) use sift_pg_f2_storage::storage::leaf::{pg_list_free, pg_list_len, pg_list_nth};
use sift_pg_table::col::api::SiftColSchema;
pub(crate) const PG_SNAPSHOT_MVCC: u32 = 0;
pub(crate) use crate::leaf::pg_context::bms_free as pg_bms_free;
pub(crate) use crate::leaf::pg_context::sift_r3_pg_count_index_scan;
pub(crate) use crate::leaf::scan_setup::sift_agg_preagg_star_ok;
pub(crate) use crate::map::cohort_kmap::sift_preagg_plan_is_month_only;
pub(crate) use sift_pg_agg_exec::compat::agg_core_b_ffi::sql_exec::sift_stats_rollup_miss;
pub(crate) use sift_pg_agg_plan::plan::node::misc::{sift_agg_agg_linear, sift_agg_spec_cubeable};
pub(crate) use sift_pg_agg_plan::plan::star::run_exports::sift_agg_star_dim_try;
pub(crate) use sift_pg_agg_plan::plan::unnest::cells::two_dead::sift_agg_two_filter_dims_ok;
pub(crate) use sift_pg_agg_plan_cold::plan::maint::entry::sift_index_quarantined;
pub(crate) use sift_pg_base::c::sift_host_check_interrupts;
pub(crate) use sift_pg_base::pg::externs::MemoryContextMemAllocated;
pub(crate) use sift_pg_base::pg::externs::sift_f2agg_mcxt_create;

pub(crate) use sift_pg_f2_scope::preagg::derived_ledger_api::dir::sift_derived_cursor_find;
pub(crate) use sift_pg_f2_scope::preagg::derived_ledger_api::{sift_derived_granule_record, sift_derived_record};
pub(crate) use sift_pg_f2_storage::storage::root::stor::{sift_derived_proj_orderable, sift_f2_pin_unhold};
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
    let empty_pen = if inp.cube_bytes <= 0.0 && inp.est_cells <= 0.0 { 1e12 } else { 0.0 };
    empty_pen + base_work + io_work + inp.est_cells + tie
}
pub use sift_pg_f2_scope::preagg::common::sift_derived_classify_leaf;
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
        if cd.dim_kind[d] == sift_abi::format::SIFT_PDIM_DICT32 || cd.dim_kind[d] == sift_abi::format::SIFT_PDIM_IMAGE32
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
    if nrows == 0 {
        return n == 0;
    }
    let pct = nrows * 15 / 100;
    let pct = if pct == 0 { 1 } else { pct };
    let cap = 1228u32;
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
pub(crate) use sift_pg_agg_exec::sift_host_current_mcxt;
#[inline]
pub(crate) unsafe fn run_pg_res<T>(default: T, f: impl FnOnce() -> Result<T, SiftError>) -> T {
    unsafe {
        sift_pg_base::pg::frame::global::result_out(default, |out| {
            *out = f()?;
            Ok(())
        })
    }
}
#[inline]
pub(crate) fn rel_info(rel: Option<&HostRel>, read_nblocks: bool) -> Result<CPgRelInfo, SiftError> {
    let mut info = CPgRelInfo::default();
    if let Some(rel) = rel {
        unsafe { sift_pg_pp_rel_info(rel.as_ptr(), read_nblocks, &mut info) }?;
    }
    Ok(info)
}
#[inline]
pub(crate) unsafe fn plan_rel_info(
    root: &sift_abi::HostPlannerInfo,
    rel: Option<&sift_abi::HostRelOptInfo>,
) -> Result<CPgPlanRelInfo, SiftError> {
    let mut a = sift_pg_f2_storage::storage::leaf::preaggregate::AggLimitOf::new(
        1,
        root.as_ptr().cast(),
        rel.map_or(ptr::null_mut(), sift_abi::HostRelOptInfo::as_ptr).cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(CPgPlanRelInfo {
        glob: a.arg0.cast(),
        glob_cx: a.arg1.cast(),
        parent_root: a.arg2.cast(),
        parse: a.arg3.cast(),
        rtable_len: a.index0,
        heap_oid: a.oid0,
        rows: a.cost0,
        tuples: a.cost1,
        all_baserels_eq: a.flag0,
        has_pseudoconst_quals: a.flag1,
        limit_of: a.oid1,
        indexlist: a.arg4.cast(),
    })
}
#[derive(Default)]
pub(super) struct RelSchema<'a> {
    pub schema: Option<&'a SiftColSchema>,
    pub first: Option<ptr::NonNull<c_int>>,
    pub keys: &'a [u16],
    stale: bool,
}
pub(super) unsafe fn rel_schema<'a>(heap: Option<&HostRel>, base: &'a HostRel) -> Result<RelSchema<'a>, SiftError> {
    unsafe {
        if heap.is_some_and(|h| ptr::eq(h, base)) {
            let Some(p) = store_open(base)? else { return Ok(RelSchema::default()) };
            let st = p.as_ref();
            Ok(RelSchema {
                schema: st.schema.cast::<SiftColSchema>().as_ref(),
                first: ptr::NonNull::new(st.att_first),
                keys: &st.key_cols[..st.nkey as usize],
                stale: false,
            })
        } else {
            let (ptrs, ints) = pp_f2_store_open(base.as_ptr().cast())?;
            Ok(RelSchema {
                schema: ptrs[0].cast::<SiftColSchema>().as_ref(),
                first: ptr::NonNull::new(ptrs[1].cast_mut().cast()),
                keys: sift_pg_base::guard::opt_slice(ptrs[2].cast(), ints[0].max(0) as usize),
                stale: ints[1] != 0,
            })
        }
    }
}
#[inline]
pub(crate) unsafe fn store_open(
    rel: &HostRel,
) -> Result<Option<ptr::NonNull<sift_pg_table::types::CSiftF2Store>>, SiftError> {
    Ok(ptr::NonNull::new(unsafe { pp_f2_store_open_owner(rel.as_ptr().cast()) }?.cast()))
}
#[inline]
pub(crate) unsafe fn plan_cache_get(
    rel: &HostRel,
    snap: Option<ptr::NonNull<sift_pg_table::types::CSiftF2Store>>,
    plan_only: bool,
    slab_view: bool,
) -> Result<Option<ptr::NonNull<super::abi::CSiftPlanSnapshot>>, SiftError> {
    let snap = snap.map_or(ptr::null_mut(), ptr::NonNull::as_ptr);
    Ok(ptr::NonNull::new(
        unsafe { pp_plan_cache_get(rel.as_ptr().cast(), snap.cast(), plan_only, slab_view) }?.cast_mut().cast(),
    ))
}
#[inline]
pub(crate) unsafe fn pred_implied(pred: Option<&PgList>, clauses: Option<&PgList>) -> Result<bool, SiftError> {
    unsafe {
        pp_expr_predicate_implied_by(
            false,
            pred.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut().cast()),
            clauses.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut()),
        )
    }
}
#[inline]
pub(crate) unsafe fn rel_base_ok_rs(heap: &HostRel, base: &HostRel) -> Result<bool, SiftError> {
    if base.as_ptr() == heap.as_ptr() {
        return Ok(true);
    }
    let bi = rel_info(Some(base), false)?;
    let stale = unsafe { rel_schema(Some(heap), base)?.stale };
    Ok(bi.indisvalid && bi.indisready && !stale)
}
#[inline]
pub(crate) unsafe fn mcxt_create_exact_rs(
    parent: Option<&HostMemCtx>,
    name: &'static core::ffi::CStr,
) -> Result<ptr::NonNull<HostMemCtx>, SiftError> {
    let mut context = parent.map_or(ptr::null_mut(), HostMemCtx::as_ptr);
    pg_try(|eb| unsafe {
        leaf::primitives::mem_allocset_exact_create((&raw mut context).cast(), name.as_ptr().cast_mut(), eb)
    })?;
    ptr::NonNull::new(context).ok_or_else(|| SiftError::invariant("missing preaggregate memory context"))
}
#[inline]
pub(crate) unsafe fn alloc_aligned_rs(sz: usize, align: usize) -> Result<ptr::NonNull<c_void>, SiftError> {
    let p = call_eb(|eb| unsafe { leaf::pg_mcxt_alloc(None, sz, align, false, Some(eb)) })?;
    ptr::NonNull::new(p).ok_or_else(|| SiftError::invariant("missing aligned aggregate buffer"))
}
#[inline]
pub(crate) unsafe fn refuse_preagg_cand_rs(
    cand: &super::abi::CSiftRefusalCandidate,
    why: u32,
    relname: Option<ptr::NonNull<c_char>>,
    is_shape: bool,
) -> Result<(), SiftError> {
    pg_try(|eb| unsafe {
        sift_pg_f2_storage::storage::leaf::preaggregate::agg_arm_candidate_refused(
            ptr::null_mut(),
            crate::common::host_arg(ptr::from_ref(cand)),
            core::ptr::with_exposed_provenance_mut(why as usize),
            relname.map_or(ptr::null_mut(), ptr::NonNull::as_ptr),
            if is_shape { 1.0 } else { 0.0 },
            eb,
        )
    })
}
#[inline]
pub(crate) unsafe fn spec_range_days_rs(
    root: &sift_abi::HostPlannerInfo,
    rel: &sift_abi::HostRelOptInfo,
    heap: &HostRel,
    base: Option<&HostRel>,
    spec: &sift_pg_agg_exec::abi::spec::CSiftAggSpec,
) -> Result<(bool, [f64; 3]), SiftError> {
    let mut a = sift_pg_f2_storage::storage::leaf::preaggregate::AggSpecRangeDays {
        arg0: root.as_ptr().cast(),
        arg1: rel.as_ptr().cast(),
        arg2: heap.as_ptr().cast(),
        arg3: base.map_or(ptr::null_mut(), HostRel::as_ptr).cast(),
        arg4: crate::common::host_arg(spec),
        ..Default::default()
    };
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok((a.flag0, [a.cost0, a.cost1, a.cost2]))
}
#[inline]
pub(crate) unsafe fn derived_base_of_store(
    heap: &HostRel,
    index: &HostRel,
    base: &HostRel,
    store: Option<ptr::NonNull<sift_pg_table::types::CSiftF2Store>>,
) -> Result<CSiftDerivedBase, SiftError> {
    let mut b = CSiftDerivedBase::default();
    unsafe {
        pp_derived_base_of(
            heap.as_ptr().cast(),
            index.as_ptr().cast(),
            base.as_ptr().cast(),
            (&raw mut b).cast(),
            store.map_or(0, |s| s.as_ptr() as usize as u64),
        )
    }?;
    Ok(b)
}
#[inline]
pub(crate) unsafe fn run_pg_ret<T, F: FnOnce(&mut SiftErrBuf) -> T>(default: T, f: F) -> T {
    let mut out = default;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            out = f(eb);
            sift_abi::SiftStatus::from_u32(eb.status)
        });
    }
    out
}
#[inline]
pub(crate) fn pg_env() -> CPgEnvState {
    let mut st = CPgEnvState::default();
    sift_pg_pp_env(&mut st);
    st
}

pub use crate::leaf::pg_context::sift_r3_pg_mcxt_parent as pg_mcxt_parent;
pub(crate) use sift_pg_agg_plan::plan::host::client::list_replace;
pub(crate) unsafe fn pg_lappend(list: *mut PgList, value: *mut c_void) -> Result<*mut PgList, SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::server::lappend(list, value)) }
}
pub(crate) use sift_pg_agg_plan::plan::unnest::host::list_member;
pub(crate) use sift_pg_base::pg::ast::bms_iter;
pub(crate) use sift_pg_base::pg::mcxt::pg_alloc_cur;
#[inline]
pub(crate) unsafe fn pg_mcxt_mem(cx: &HostMemCtx) -> usize {
    unsafe { MemoryContextMemAllocated(cx.as_ptr(), true) }
}
#[inline]
pub(crate) unsafe fn pg_ix_info(ix: &sift_abi::HostIndexOptInfo) -> Result<(u32, u32, bool, bool, bool), SiftError> {
    let (mut keys, mut index) = (ptr::null_mut(), ptr::from_ref(ix).cast_mut().cast());
    let (mut oid, mut am, mut flags, mut count) = (1u32, 0u32, 0u32, 1i32);
    pg_try(|eb| unsafe {
        sift_pg_f2_storage::storage::leaf::preaggregate::indexkeys(
            &mut keys, &mut index, &mut oid, &mut am, &mut flags, &mut count, eb,
        )
    })?;
    Ok((oid, am, flags & 1 != 0, flags & 2 != 0, flags & 4 != 0))
}
#[inline]
pub(crate) unsafe fn pg_snapshot_is_mvcc(snap: Option<&sift_abi::HostSnap>) -> bool {
    snap.is_some_and(|snap| unsafe { core::ptr::read_unaligned(snap.as_ptr().cast::<u32>()) == PG_SNAPSHOT_MVCC })
}
#[inline]
pub(crate) fn pg_node_view(n: Option<&sift_abi::PgNode>, strip: bool) -> CPgNodeView {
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
    // SAFETY: `n` is either None (null) or a valid PostgreSQL `Node`.
    unsafe { sift_pg_pp_node_view(n.map_or(ptr::null(), ptr::from_ref).cast(), strip, &mut v) };
    v
}
