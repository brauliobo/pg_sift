#![cfg(feature = "host-pg")]
use super::path_build::{make_path_impl, postgres_path_for, price_distinct_sorts_impl};
use crate::hooks::{
    sift_agg_forced, sift_agg_gen_fits, sift_agg_join_parallel_safe, sift_agg_open_scan_ok, sift_agg_par_add_path,
    sift_agg_price_preagg, sift_agg_spec_batch_fits, sift_agg_spec_path_avgs, sift_agg_threads_price,
    sift_agg_two_dim_deferred, sift_store_ops_at, sift_store_ops_count,
};
use crate::ile::host_spec;
use crate::ile::periodic_text::sift_agg_search_key_first;
use crate::plan::abi::rewrite::{
    AGG_REFUSE_AGGREGATE, AGG_REFUSE_COST, AGG_REFUSE_FORMAT, CAggPlan, RELOPT_JOINREL, RELOPT_OTHER_MEMBER_REL,
    SIFT_AGG_ARM_SEARCH, SIFT_AGG_ARM_SINGLE, agg_ext_piped,
};
use crate::plan::bridge::pg::{bms_singleton_member, lappend, list_concat_copy, list_make1, list_make3, list_to_vec};
use crate::plan::consts::AGG_REFUSE_NO_SOURCE;
use crate::plan::host::client::{field_pointer, read};
use crate::plan::host::fields::{FD_SIFTSCOPEOPS_TOPK_PATHS, FD_SIFTSCOPEOPS_UPPER_PATHS, FD_SIFTSTOREOPS_SCOPE};
use crate::plan::host::rewrite::{catalog, set};
use crate::plan::host::{invoke, rewrite as nodes, snapshot};
use crate::plan::ir::extract_grain::distinct_paths_impl;
use crate::plan::join::push::join_push_paths_impl;
use crate::plan::join::search::exports::join_rels_have_index;
use crate::plan::node::misc::numeric_paths;
use crate::plan::pb::exports::card::{sift_agg_reported_groups, sift_agg_source_group_path};
use crate::plan::pb::exports::{sift_agg_arm_plan_note, sift_agg_arm_priced_spill, sift_agg_arm_refused_rows};
use crate::plan::pb::refuse;
use crate::plan::rewrites::partition::partition_paths_impl;
use crate::plan::rewrites::plan::outputs_as_written_impl;
use crate::plan::tail::order_paths::order_paths_impl;
use crate::plan::tail::topk_hooks::{limit_of_impl, topk_paths_impl};
use crate::plan::tail::topn_rows::add_rows_paths_impl;
use crate::plan::unnest::exists::plan::unnest_exists_paths_impl;
use crate::plan::unnest::plan_cost::unnest_upper_paths_impl;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::pg_try_call;
use sift_planner::analytical_plan::{single_adjust_dead_dim_cost, single_format_lacks, single_prune_share_ppm};
use sift_vec::cte_plan::plan::{join_path_finalize_costs, join_path_group_counts, scale_preagg_extra_total};
fn refuse_single_rows(why: u32, msg: &[u8], tuples: f64) -> Result<(), SiftError> {
    let _ = unsafe {
        sift_agg_arm_refused_rows(
            PgRef::from_raw((SIFT_AGG_ARM_SINGLE.as_ptr().cast_mut()).cast()),
            (u64::from(why)) as u32,
            PgRef::from_raw((msg.as_ptr().cast_mut()).cast()),
            tuples,
        )
    }?;
    Ok(())
}
fn format_lacks(p: &CAggPlan) -> Option<&'static [u8]> {
    unsafe {
        let store = p.inputs().store;
        let ho = store.is_some();
        let (hz, ho_ord, hj, zbits, obits, jbits, pbits) = if let Some(store) = store {
            let o0 = nodes::store_ops(store.as_ptr().cast());
            let o1 = nodes::features(store.as_ptr().cast());
            (o0[0] != 0, o0[1] != 0, o0[2] != 0, o1[0], o1[1], o1[2], o1[3])
        } else {
            (false, false, false, 0, 0, 0, 0)
        };
        let iu = !p.spec.ext.is_null() && (*p.spec.ext).unnest;
        let open_ok = if ho && !hz { sift_agg_open_scan_ok(&p.spec) } else { true };
        let bcols = (zbits >> 32) as i32;
        let batch_fits = !hz || bcols == 0 || sift_agg_spec_batch_fits(&p.spec, bcols);
        let scan_rows_ok = ho_ord && ((obits >> 8) & 1) != 0;
        let par_ok = ho && if iu { hj && ((jbits >> 4) & 1) != 0 } else { (pbits & 1) != 0 };
        use sift_planner::analytical_plan::FormatLackCode;
        match single_format_lacks(
            ho,
            hz,
            open_ok,
            batch_fits,
            p.is_table,
            p.spec.text_indexoid != 0,
            hz && (zbits & 1) != 0,
            agg_ext_piped(p.spec.ext),
            hz && ((zbits >> 1) & 1) != 0,
            p.spec.rows,
            scan_rows_ok,
            iu,
            hj,
            p.spec.par_strategy != 0,
            par_ok,
        ) {
            FormatLackCode::Ok => None,
            FormatLackCode::NoOps => Some(b"the index holds nothing this library reads\0"),
            FormatLackCode::NoZoneOpenOnly => {
                Some(b"the format reads whole batches: no condition, computed column, FILTER or generic aggregate\0")
            }
            FormatLackCode::BatchTooManyCols => Some(b"more columns than a batch of the format holds\0"),
            FormatLackCode::TableText => Some(b"a text search of a sift_table\0"),
            FormatLackCode::TableStar => Some(b"a dimension joined to a sift_table\0"),
            FormatLackCode::OrderRows => Some(b"the rows of an ORDER BY .. LIMIT\0"),
            FormatLackCode::JsonbUnnest => Some(b"an unnest of a jsonb array\0"),
            FormatLackCode::ParallelScan => Some(b"a parallel scan\0"),
        }
    }
}
pub fn add_join_path_impl(
    ap: &mut CAggPlan,
    group_exprs_r: PgListRef<'_, sift_pg_sys::pg::Node>,
    having_r: Option<PgRef<'_, sift_pg_sys::pg::Node>>,
    child_paths_r: PgListRef<'_, sift_pg_sys::pg::Node>,
    mut extra_startup: f64,
    mut extra_total: f64,
    pg_rows: f64,
) -> Result<(), SiftError> {
    let (p, group_exprs, having, child_paths) = (
        ptr::from_mut(ap),
        group_exprs_r.as_ptr().cast::<PgNode>(),
        having_r.map_or(ptr::null_mut(), |h| h.as_ptr().cast::<PgNode>()),
        child_paths_r.as_ptr().cast::<PgNode>(),
    );
    unsafe {
        let inputs = ap.inputs();
        let (Some(planner), Some(base), Some(output)) = (inputs.planner, inputs.base, inputs.output) else {
            return Ok(());
        };
        let root = planner.as_ptr().cast::<PgNode>();
        let rel = base.as_ptr();
        let out_rel = output.as_ptr();
        let parse = super::node_ptr(planner.parse());
        let tuples = base.tuples();
        let base_rows = base.rows();
        let has_element = inputs.element.is_some();
        let has_text = inputs.has_text;
        let input_rows = if ap.seed().is_some_and(|seed| seed.elem.semi) {
            pg_rows
        } else {
            crate::plan::unnest::plan_cost::unnest_rows_inner(ap, pg_rows)?
        };
        let num_paths =
            numeric_paths(&ap.spec, sift_pg_base::pg::borrow::PgIntList::from_raw(ap.spec.exact_numeric_paths.cast()))?;
        let path_avgs = sift_agg_spec_path_avgs(&ap.spec);
        let postgres = path_avgs > 0 || !num_paths.is_null();
        ap.spec.lock_k = if child_paths.is_null() && ap.spec.ext.is_null() && ap.spec.parts.is_empty() {
            limit_of_impl(PgRef::from_raw(parse))?
        } else {
            0
        };
        if let Some(lack) = format_lacks(ap) {
            refuse_single_rows(AGG_REFUSE_FORMAT, lack, tuples)?;
            return Ok(());
        }
        let floor_g = crate::plan::unnest::plan_cost::unnest_floor_groups_impl(ap, pg_rows)?;
        let exprs = PgListRef::from_raw(group_exprs.cast());
        let sg_est = crate::plan::pb::price::sets_groups_rs(PgRef::from_raw(p.cast()), exprs, input_rows, true)?;
        let sg_raw = crate::plan::pb::price::sets_groups_rs(PgRef::from_raw(p.cast()), exprs, input_rows, false)?;
        let (g_ok, groups, held) = join_path_group_counts(sift_vec::cte_plan::plan::JoinPathGroupCountsArgs {
            nkeys: ap.spec.keys.count(),
            nsets: ap.spec.sets.count(),
            floor_groups: floor_g,
            sets_groups_est: sg_est,
            sets_groups_raw: sg_raw,
            postgres,
            nparts: ap.spec.parts.count(),
            has_text,
        });
        if !g_ok {
            return Ok(());
        }
        if !pg_try_call(|| sift_agg_gen_fits((&raw const ap.spec).cast_mut().cast(), held))? {
            let msg = b"the states of a generic aggregate for the groups pass the hash memory limit\0";
            refuse_single_rows(AGG_REFUSE_AGGREGATE, msg, tuples)?;
            return Ok(());
        }
        if has_text {
            let relid = read::relopt_relid(rel) & 0xFFFF;
            let filters = PgListRef::from_raw(ap.text_filters().as_ptr().cast());
            let tsel = crate::plan::pb::cost_scan::quals_sel_rs(PgRef::from_raw(root.cast()), filters, relid as i32)?;
            if sift_agg_search_key_first(PgRef::from_raw((root).cast()), (rel).cast(), tuples * tsel).map(u64::from)?
                != 0
            {
                let msg = b"a scan of a btree on the other conditions reads fewer rows than the scan walks postings\0";
                crate::plan::pb::refuse::export_agg_refuse(
                    SIFT_AGG_ARM_SEARCH.as_ptr().cast_mut().cast(),
                    msg.as_ptr().cast_mut().cast(),
                    AGG_REFUSE_COST,
                    0.0,
                    -1.0,
                )?;
                return Ok(());
            }
        }
        let inputs = ap.inputs();
        let pg_path = if let Some(path) = inputs.fallback {
            path.as_ptr().cast()
        } else if postgres {
            postgres_path_for(
                inputs.planner,
                inputs.input.or(inputs.base),
                inputs.output,
                inputs.output.and_then(|o| o.reltarget()),
                having_r,
                groups,
                false,
            )?
        } else {
            ptr::null_mut()
        };
        if postgres && pg_path.is_null() {
            return Ok(());
        }
        let rep_g = sift_agg_reported_groups(PgRef::from_raw(p.cast()), PgRef::from_raw((group_exprs).cast()), groups)?;
        let h_sel = if having.is_null() {
            1.0
        } else {
            let (planner_root, clauses) = (PgRef::from_raw(root.cast()), PgListRef::from_raw(having.cast()));
            crate::plan::pb::cost_scan::quals_sel_rs(planner_root, clauses, 0)?
        };
        let cpaths = if !pg_path.is_null() {
            if !child_paths.is_null() {
                list_concat_copy(child_paths, list_make1(pg_path)?)?
            } else {
                list_make1(pg_path)?
            }
        } else {
            child_paths
        };
        let gm = snapshot::plan_methods().group;
        let custom = make_path_impl(
            PgRef::from_raw(out_rel),
            PgRef::from_raw(gm.cast()),
            0.0,
            0.0,
            rep_g * h_sel,
            PgListRef::NIL,
            PgListRef::NIL,
            PgListRef::from_raw(cpaths.cast()),
        )?;
        let cp = custom.as_ptr().cast::<PgNode>();
        crate::plan::scope::route_plan::plan::route_attach_impl(PgRef::from_raw(p.cast()))?;
        let mut agg_rows = input_rows;
        let (cp_st, cp_tot) = crate::plan::ir::emit_cost::plan_scan_cost_impl(ap, groups)?;
        sift_pg_base::pg::planner::set_costs(custom.path(), cp_st, cp_tot);
        let scan = super::node_ptr(ap.inputs().price);
        ap.spec.prune_share_ppm = if !scan.is_null() {
            single_prune_share_ppm(f64::from_bits(nodes::range_prune(PgRef::from_raw(scan))[0]))
        } else {
            0
        };
        let mut preagg_scale = 1.0f64;
        let arms_noted = refuse::arms_noted();
        agg_rows = pg_try_call(|| {
            sift_agg_price_preagg(
                root.cast(),
                rel.cast(),
                ap.relid,
                (&raw mut ap.spec).cast(),
                scan.cast(),
                groups,
                agg_rows,
                cp.cast(),
                (&raw mut preagg_scale).cast(),
            )
        })?;
        extra_total = scale_preagg_extra_total(
            ap.spec.derived_preagg != 0,
            has_element,
            extra_startup,
            extra_total,
            preagg_scale,
        );
        if has_element
            && ap.spec.derived_preagg != 0
            && let Some(route) = ap.spec.route.cast::<crate::plan::scope::route_cache::CSiftAggScopeRoute>().as_ref()
            && route.share > 0.0
        {
            let fanout = crate::plan::unnest::plan_cost::elems_per_row(ap)?;
            if fanout > 0.0 {
                let cells = base_rows * route.share * fanout;
                extra_total +=
                    cells * ap.spec.keys.count().max(1) as f64 * crate::plan::bridge::support::cpu_operator_cost();
            }
        }
        let cp1 = nodes::path_cost(PgRef::from_raw(cp.cast()));
        let force = snapshot::planner_settings().flags & 2 != 0;
        if has_element && !force && crate::plan::unnest::plan_cost::unnest_native_wins_impl(ap, f64::from_bits(cp1[1]))?
        {
            return Ok(());
        }
        if ap.spec.derived_list_uncovered_share < 1.0 && ap.spec.topk == 0 && ap.dead_dim_idx >= 0 {
            let rkind = ((nodes::relation(PgRef::from_raw(rel.cast()))[0] >> 16) & 0xFF) as u32;
            let mode = if ap.is_table || rkind == crate::plan::abi::rewrite::RELOPT_BASEREL { 1 } else { 0 };
            if sift_agg_two_dim_deferred(&ap.spec, mode) == ap.dead_dim_idx {
                let (ns, nt) = single_adjust_dead_dim_cost(
                    ap.spec.derived_list_uncovered_share,
                    ap.dead_dim_startup,
                    ap.dead_dim_total,
                    extra_startup,
                    extra_total,
                );
                extra_startup = ns;
                extra_total = nt;
            }
        }
        let aggs_rc = crate::plan::pb::cost_scan::aggs_row_cost_rs(PgRef::from_raw(root.cast()), &ap.spec)?;
        let (passes, passes_extra) = crate::plan::ir::emit_cost::star_pass_cost_impl(
            ap.spec.ext.as_ref(),
            child_paths_r,
            f64::from_bits(cp1[2]) + aggs_rc * agg_rows,
        )?;
        if passes_extra < 0.0 {
            return Ok(());
        }
        let (spill, need) = crate::plan::pb::cost::group_spill_cost_rs(&ap.spec, held, agg_rows)?;
        let max_par = snapshot::planner_settings().max_workers as i32;
        let (fin_st, fin_tot, groups_est, try_par, par_safe_base) =
            join_path_finalize_costs(sift_vec::cte_plan::plan::JoinPathFinalizeCostsArgs {
                startup_in: f64::from_bits(cp1[1]),
                total_in: f64::from_bits(cp1[2]),
                aggs_row_cost: aggs_rc,
                agg_rows,
                extra_startup,
                extra_total,
                passes_extra,
                spill,
                groups,
                has_num_paths: !num_paths.is_null(),
                has_ext: !ap.spec.ext.is_null(),
                path_avgs,
                postgres,
                max_par_workers: max_par,
                has_parent_root: !read::planner_parent(root).is_null(),
            });
        ap.spec.groups_est = groups_est;
        sift_pg_base::pg::planner::set_costs(custom.path(), fin_st, fin_tot);
        let serial_total = sift_agg_forced(fin_tot);
        let (planner_root, priced) = (PgRef::from_raw(root.cast()), PgRef::from_raw(rel.cast()));
        let open_c = crate::plan::pb::cost_scan::open_cost_rs(planner_root, priced, &ap.spec, ap.relid, ap.is_table)?;
        let _ = invoke::void_ptr_ptr_ptr_ptr_f64_f64_ptr(
            sift_agg_threads_price as *mut PgNode,
            root,
            rel.cast(),
            (&raw const ap.spec) as *mut PgNode,
            scan,
            groups.to_bits(),
            (open_c + extra_startup + passes_extra + spill).to_bits(),
            cp,
        )?;
        ap.spec.serial_because = if try_par {
            let as_w = outputs_as_written_impl(ap, having_r)?;
            invoke::ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr_f64_f64_f64_ptr_f64_bool(
                sift_agg_par_add_path as *mut PgNode,
                root,
                rel.cast(),
                out_rel.cast(),
                (&raw const ap.spec) as *mut PgNode,
                scan,
                gm.cast(),
                ap.scan_targets().as_ptr().cast(),
                having,
                groups.to_bits(),
                serial_total.to_bits(),
                sift_agg_forced(extra_startup).to_bits(),
                child_paths,
                passes.to_bits(),
                u64::from(as_w),
            )?
            .cast()
        } else {
            ptr::null()
        };
        if ap.par_only {
            return Ok(());
        }
        let psafe = par_safe_base
            && !(max_par > 0 && ap.spec.serial_because.is_null())
            && pg_try_call(|| {
                sift_agg_join_parallel_safe(
                    root.cast(),
                    rel.cast(),
                    out_rel.cast(),
                    &ap.spec,
                    having.cast(),
                    child_paths.cast(),
                )
            })?;
        set::parallelism(custom.path(), custom.path().parallel_aware(), psafe, 0);
        ap.spec.date_range_raises = false;
        ap.spec.fuse_paths_flags = 0;
        if let Some(planner) = ap.inputs().planner
            && planner.parent_root().is_none()
            && planner
                .parse()
                .is_some_and(|q| q.set_operations().is_none() && q.cte_list().is_empty() && !q.has_sub_links())
            && planner.glob().is_none_or(|g| g.subplans().is_empty())
            && planner.all_baserels().iter().take(2).count() == 1
        {
            ap.spec.may_raise = false;
        } else {
            let (fuse_ok, dr) = crate::plan::fuse::api::fuse_plan_ok_impl(ap.inputs().planner, &ap.spec)?;
            ap.spec.date_range_raises = dr;
            ap.spec.may_raise = !fuse_ok;
        }
        let pk = host_spec::spec_pack_impl(&raw const ap.spec)?;
        set::custom_private(cp, list_make3(pk, ap.scan_targets().as_ptr().cast(), having)?);
        ap.spec.serial_because = ptr::null();
        ap.spec.lock_k = 0;
        ap.spec.derived_preagg = 0;
        ap.spec.derived_preagg_cube1 = 0;
        ap.spec.derived_list_preagg = 0;
        ap.spec.derived_list_uncovered_share = 0.0;
        ap.spec.derived_list_veto = ptr::null_mut();
        ap.spec.derived_quals_implied = false;
        ap.spec.prune_share_ppm = 0;
        let cp_tot_fin = custom.path().total_cost();
        if arms_noted {
            let norm_c = crate::plan::pb::rules::normal_cost_rs(PgRef::from_raw(out_rel.cast()), -1.0);
            let detail = if spill > 0.0 {
                catalog::hash_limit(held.to_bits(), (need / 1024.0).to_bits())?
            } else {
                ptr::null_mut()
            };
            let _ = sift_agg_arm_priced_spill(
                PgRef::from_raw((SIFT_AGG_ARM_SINGLE.as_ptr().cast_mut()).cast()),
                tuples,
                cp_tot_fin,
                norm_c,
                spill,
                PgRef::from_raw((detail).cast()),
            )?;
            let _ = sift_agg_arm_plan_note(
                PgRef::from_raw((SIFT_AGG_ARM_SINGLE.as_ptr().cast_mut()).cast()),
                PgRef::from_raw(p.cast()),
                cp_tot_fin,
                input_rows,
            )?;
        }
        crate::ile::util::force_price_impl(cp)?;
        let _ = crate::plan::host::pg::add_path(out_rel.cast(), cp)?;
        Ok(())
    }
}
pub fn add_group_path_impl(
    ap: &mut CAggPlan,
    output_rel: PgRef<'_, sift_pg_sys::pg::RelOptInfo>,
    group_exprs: PgListRef<'_, sift_pg_sys::pg::Node>,
    having: Option<PgRef<'_, sift_pg_sys::pg::Node>>,
) -> Result<(), SiftError> {
    ap.set_output(output_rel);
    let rows = ap.inputs().base.map_or(0.0, |r| r.rows());
    add_join_path_impl(ap, group_exprs, having, PgListRef::NIL, 0.0, 0.0, rows)
}
pub fn scan_paths_impl(
    root_r: PgRef<'_, sift_pg_sys::pg::PlannerInfo>,
    input_rel_r: PgRef<'_, sift_pg_sys::pg::RelOptInfo>,
    output_rel_r: PgRef<'_, sift_pg_sys::pg::RelOptInfo>,
    extra_r: Option<PgRef<'_, sift_pg_sys::pg::Node>>,
    group_exprs_r: PgListRef<'_, sift_pg_sys::pg::Node>,
) -> Result<(), SiftError> {
    let (root, input_rel, output_rel) = (
        root_r.as_ptr().cast::<PgNode>(),
        input_rel_r.as_ptr().cast::<PgNode>(),
        output_rel_r.as_ptr().cast::<PgNode>(),
    );
    let extra = extra_r.map_or(ptr::null_mut(), |r| r.as_ptr().cast::<PgNode>());
    let group_exprs = group_exprs_r.as_ptr().cast::<PgNode>();
    let (srcs, nsrc) = crate::ile::keys_src::rel_sources(root.cast(), input_rel.cast())?;
    let srcs = srcs.cast::<PgNode>();
    let nsrc = nsrc as c_int;
    if nsrc == 0 {
        crate::plan::pb::refuse::export_agg_refuse(
            SIFT_AGG_ARM_SINGLE.as_ptr().cast_mut().cast(),
            ptr::null_mut(),
            AGG_REFUSE_NO_SOURCE,
            0.0f64,
            -1.0,
        )?;
    } else if !extra.is_null() && root_r.num_ordered_aggs() > 0 {
        price_distinct_sorts_impl(Some(root_r), Some(output_rel_r))?;
    }
    for i in 0..nsrc {
        let sp = crate::plan::host::inspect::source(srcs, i as i64);
        let _ = unsafe {
            sift_agg_source_group_path(
                PgRef::from_raw((root).cast()),
                PgRef::from_raw((input_rel).cast()),
                PgRef::from_raw((output_rel).cast()),
                PgRef::from_raw((sp).cast()),
                PgRef::from_raw((extra).cast()),
                PgRef::from_raw((group_exprs).cast()),
            )
        }?;
    }
    Ok(())
}
#[derive(Copy, Clone)]
struct RootRelMask {
    epoch: u64,
    root: usize,
    tested: u64,
    has_idx: u64,
}

impl RootRelMask {
    const fn zero() -> Self {
        Self { epoch: 0, root: 0, tested: 0, has_idx: 0 }
    }
}

fn relids_have_index_fast(
    root_r: PgRef<'_, sift_pg_sys::pg::PlannerInfo>,
    relids_r: sift_pg_base::pg::borrow::PgSet<'_>,
) -> Result<bool, SiftError> {
    let relids = relids_r.as_ptr().cast::<PgNode>();
    if relids.is_null() {
        return Ok(false);
    }
    let root = root_r.as_ptr().cast::<PgNode>();
    let mut words = relids_r.words();
    let epoch = snapshot::ast_memo_gen();
    if epoch != 0
        && let Some(mask) = words.next()
        && words.next().is_none()
    {
        if mask == 0 {
            return Ok(false);
        }
        let root_key = root as usize;
        let slot = ((root_key >> 6) ^ (root_key >> 13)) & 15;
        sift_pg_base::pg_backend_local! {
            static MASK_CACHE: core::cell::RefCell<[RootRelMask; 16]> =
                const { core::cell::RefCell::new([RootRelMask::zero(); 16]) };
        }
        let cached = MASK_CACHE.with(|c| {
            let e = c.borrow()[slot];
            if e.epoch == epoch && e.root == root_key {
                if (e.has_idx & mask) != 0 {
                    Some(true)
                } else if (e.tested & mask) == mask {
                    Some(false)
                } else {
                    None
                }
            } else {
                None
            }
        });
        if let Some(hit) = cached {
            return Ok(hit);
        }
        let res = join_rels_have_index(root, relids)?;
        MASK_CACHE.with(|c| {
            let mut arr = c.borrow_mut();
            let e = &mut arr[slot];
            if e.epoch != epoch || e.root != root_key {
                *e = RootRelMask { epoch, root: root_key, tested: 0, has_idx: 0 };
            }
            if !res {
                e.tested |= mask;
            } else if mask.is_power_of_two() {
                e.tested |= mask;
                e.has_idx |= mask;
            }
        });
        return Ok(res);
    }
    join_rels_have_index(root, relids)
}

pub fn upper_paths_impl(
    root_r: PgRef<'_, sift_pg_sys::pg::PlannerInfo>,
    stage: u32,
    input_rel_r: PgRef<'_, sift_pg_sys::pg::RelOptInfo>,
    output_rel_r: PgRef<'_, sift_pg_sys::pg::RelOptInfo>,
    extra_r: Option<PgRef<'_, sift_pg_sys::pg::Node>>,
) -> Result<(), SiftError> {
    let (root, input_rel, output_rel) = (
        root_r.as_ptr().cast::<PgNode>(),
        input_rel_r.as_ptr().cast::<PgNode>(),
        output_rel_r.as_ptr().cast::<PgNode>(),
    );
    let extra = extra_r.map_or(ptr::null_mut(), |e| e.as_ptr().cast::<PgNode>());
    let ur = snapshot::planner_constants();
    if stage == ur.distinct as u32 {
        distinct_paths_impl(root_r, input_rel_r, output_rel_r)?;
        return Ok(());
    }
    let scope_callbacks = |field| {
        (0..sift_store_ops_count())
            .map(move |i| {
                let scope = field_pointer(sift_store_ops_at(i), FD_SIFTSTOREOPS_SCOPE);
                field_pointer(scope, field)
            })
            .filter(|callback| !callback.is_null())
    };
    if stage == ur.ordered as u32 {
        if snapshot::planner_settings().flags & 1 != 0 {
            topk_paths_impl(root_r, input_rel_r, output_rel_r)?;
            add_rows_paths_impl(root_r, input_rel_r, output_rel_r)?;
        }
        for callback in scope_callbacks(FD_SIFTSCOPEOPS_TOPK_PATHS) {
            invoke::void_ptr_ptr_ptr(callback.cast(), root, input_rel, output_rel)?;
        }
        return Ok(());
    }
    if stage != ur.group_agg as u32 {
        return Ok(());
    }
    crate::plan::pb::rules::note_normal_rs(unsafe { PgRef::from_raw(output_rel.cast()) })?;
    let ir0 = nodes::relation(Some(input_rel_r));
    let is_dummy = ((ir0[0] >> 48) & 1) != 0;
    let kind = ((ir0[0] >> 16) & 0xFF) as u32;
    if is_dummy {
        let msg = b"PostgreSQL proved the input holds no row\0";
        let tups = nodes::relation_cost(Some(input_rel_r))[1];
        refuse_single_rows(AGG_REFUSE_COST, msg, f64::from_bits(tups))?;
    } else if kind == RELOPT_JOINREL {
        if relids_have_index_fast(root_r, unsafe {
            sift_pg_base::pg::borrow::PgSet::from_raw(crate::pg::node_ptr(ir0[1]).cast())
        })? {
            let group_exprs = crate::plan::pb::core::group_exprs_of_rs(root.cast())?;
            for callback in scope_callbacks(FD_SIFTSCOPEOPS_UPPER_PATHS) {
                invoke::void_ptr_ptr_ptr_ptr(callback.cast(), root, input_rel, output_rel, extra)?;
            }
            crate::plan::scope::plan_path::emit::with_summary_paths_detached(root_r, output_rel_r, || {
                crate::plan::join::plan::lookup::lookup_paths_impl(
                    root_r,
                    input_rel_r,
                    output_rel_r,
                    extra_r,
                    unsafe { PgListRef::from_raw(group_exprs.cast()) },
                )?;
                // SAFETY: caller provides live PG planner handles for `root`, `input_rel`, `output_rel`, and `extra`.
                unsafe {
                    unnest_upper_paths_impl(
                        PgRef::from_raw(root.cast()),
                        input_rel_r,
                        output_rel_r,
                        PgRef::from_raw(extra),
                    )?
                };
                join_push_paths_impl(root_r, input_rel_r, output_rel_r, extra_r)
            })?;
        }
    } else if crate::plan::pb::core::plan_shape_rs(root.cast(), input_rel.cast(), output_rel.cast())? {
        let mut group_exprs = ptr::null_mut::<c_void>();
        let raw_ge = crate::plan::pb::core::group_exprs_of_rs(root.cast())?;
        for e in list_to_vec(raw_ge.cast())? {
            let adj = if kind != RELOPT_OTHER_MEMBER_REL {
                e
            } else {
                let top_id = bms_singleton_member(unsafe {
                    sift_pg_base::pg::borrow::PgSet::from_raw(
                        nodes::lateral_relations(PgRef::from_raw(input_rel))[1].cast(),
                    )
                })?;
                let top_rel = crate::plan::host::pg::base_rel(root, top_id as i64)?;
                (crate::plan::host::pg::ast_adjust_appendrel(crate::pg::node_ptr(e), root, input_rel, top_rel)?)
                    as usize as u64
            };
            group_exprs = lappend(group_exprs.cast(), adj)?.cast();
        }
        let ps = read::relopt_scheme(input_rel);
        let inh = !ps.is_null()
            && ((nodes::rte(unsafe {
                PgRef::from_raw(crate::plan::host::pg::planner_rte(root.cast(), ir0[0] & 0xFFFF)?.cast())
            })[0]
                >> 16)
                & 1)
                != 0;
        let ge_list = unsafe { PgListRef::from_raw(group_exprs.cast()) };
        if inh {
            partition_paths_impl(
                Some(root_r),
                Some(input_rel_r),
                Some(output_rel_r),
                unsafe { PgRef::from_raw(extra.cast()) },
                ge_list,
            )?;
        } else {
            // SAFETY: caller provides live PG planner handles.
            unsafe {
                unnest_exists_paths_impl(
                    PgRef::from_raw(root.cast()),
                    input_rel.cast(),
                    PgRef::from_raw(output_rel.cast()),
                    PgRef::from_raw(extra.cast()),
                    group_exprs.cast(),
                )?;
            }

            crate::plan::join::plan::lookup::lookup_paths_impl(root_r, input_rel_r, output_rel_r, extra_r, ge_list)?;
            scan_paths_impl(root_r, input_rel_r, output_rel_r, extra_r, ge_list)?;
        }
    }
    order_paths_impl(root_r, output_rel_r)
}

pub(crate) fn subquery_scope_upper_paths(
    root_r: PgRef<'_, sift_pg_sys::pg::PlannerInfo>,
    input_rel_r: PgRef<'_, sift_pg_sys::pg::RelOptInfo>,
    output_rel_r: PgRef<'_, sift_pg_sys::pg::RelOptInfo>,
    extra_r: Option<PgRef<'_, sift_pg_sys::pg::Node>>,
) -> Result<(), SiftError> {
    let root = root_r.as_ptr().cast::<PgNode>();
    let input_rel = input_rel_r.as_ptr().cast::<PgNode>();
    let output_rel = output_rel_r.as_ptr().cast::<PgNode>();
    let extra = extra_r.map_or(ptr::null_mut(), |e| e.as_ptr().cast::<PgNode>());
    let mut ok = !read::relopt_subroot(input_rel).is_null();
    if !ok {
        let ir0 = nodes::relation(Some(input_rel_r));
        let kind = ((ir0[0] >> 16) & 0xFF) as u32;
        if kind == RELOPT_JOINREL {
            let relids = unsafe { sift_pg_base::pg::borrow::PgSet::from_raw(read::relopt_relids(input_rel).cast()) };
            if !relids_have_index_fast(root_r, relids)? {
                for member in relids {
                    let rti = u64::from(member);
                    let Ok(brel) = crate::plan::host::pg::base_rel(root, rti as i64) else { continue };
                    if !brel.is_null()
                        && (!read::relopt_subroot(brel).is_null()
                            || (nodes::rte(unsafe {
                                PgRef::from_raw(crate::plan::host::pg::planner_rte(root.cast(), rti)?.cast())
                            })[0]
                                & 0xF)
                                == 2)
                    {
                        ok = true;
                        break;
                    }
                }
            }
        }
    }
    if !ok {
        return Ok(());
    }
    for i in 0..sift_store_ops_count() {
        let scope = field_pointer(sift_store_ops_at(i), FD_SIFTSTOREOPS_SCOPE);
        let cb = field_pointer(scope, FD_SIFTSCOPEOPS_UPPER_PATHS);
        if !cb.is_null() {
            invoke::void_ptr_ptr_ptr_ptr(cb.cast(), root, input_rel, output_rel, extra)?;
        }
    }
    Ok(())
}
