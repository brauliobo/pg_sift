use crate::pg::planner_node;
use crate::pg::{NodeOpt, PlanIndexOpt, PlanRelOpt, PlanRootOpt};
use crate::pg::{planner_list, required_node};
use crate::plan::abi::rewrite::CAggPlan;
use sift_abi::PgNode;
use sift_pg_agg_exec::abi::win_topn::CSiftStoreOps;
use sift_pg_agg_exec::shared::plan::scope_route_cache::CSiftAggScopeRoute;
use sift_pg_base::pg::borrow::PgListRef;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg as sys;
#[cfg(feature = "host-pg")]
pub mod index_paths;
#[cfg(feature = "host-pg")]
pub mod range;
use super::{bridge, u2p};
use crate::hooks::{
    sift_agg_ext_kind, sift_agg_par_participants, sift_agg_path_avg_needs_check, sift_agg_unforced,
    sift_dkey_datum_type, sift_mstats_hash_bytes, sift_store_ops_may_own, sift_tbl_is_f1_oid, sift_text_bytes_equal,
    store_ops_for_oid,
};
use crate::ile::keys_src::sift_agg_table_lead;
use crate::ile::unique_key::unique_row_bound;
use crate::ile::util::{sift_agg_index_addr_frac, with_card_view};
use crate::ile::{host_spec, safety};
use crate::plan::bridge::pt;
use crate::plan::host::client::{arr_rw, list_length, list_node, node_tags, read};
use crate::plan::host::{inspect, pg};
use crate::plan::ir::emit_cost::sift_agg_plan_read_share;
use crate::plan::pb::core::CardStatsExt;
use crate::plan::pb::exports::card::sift_agg_lead_heap_att;
use crate::plan::qual::exports::sift_agg_json_member;
use crate::plan::scope::pg::store;
use crate::plan::tail::rows_out::sift_agg_nulled_placeholder;
use core::ffi::c_void;
use core::ptr;
use sift_cost::plan_tail::shared_reduce;
use sift_host::SiftError;
use sift_pg_agg_abi::externs::sift_vis_nblocks;
unsafe extern "C" {
    pub fn pull_paramids(expr: *mut c_void) -> *mut c_void;
}
pub fn elem_op(ty: u32, strat: i64) -> Result<u64, SiftError> {
    let tc = pg::type_cache(u64::from(ty), 0x200)?;
    if tc.btree_family == 0 {
        return Ok(0);
    }
    pg::family_member(tc.btree_family, tc.input_type, tc.input_type, strat)
}
#[derive(Debug, Default)]
pub struct TextOperatorResult {
    pub name: *mut PgNode,
    pub bytes_equal: u64,
}
pub fn text_operator(operator: u64, function: u64, collation: u64) -> Result<TextOperatorResult, SiftError> {
    let name = crate::plan::host::inlines::sift_pg_catalog_opname(operator, function)?;
    let bytes_equal = pg_try_call(|| u64::from(sift_text_bytes_equal((collation) as u32)))?;
    Ok(TextOperatorResult { name: name.as_ptr().cast(), bytes_equal })
}
pub use crate::plan::host::inlines::sift_base_type as base_type;
#[derive(Debug, Default)]
pub struct DerivedSourcesResult {
    pub summaries: *mut PgNode,
    pub projection: u64,
    pub preagg: u64,
    pub list_preagg: u64,
    pub summary: u64,
}
pub fn derived_sources(scan: NodeOpt<'_>) -> Result<DerivedSourcesResult, SiftError> {
    unsafe {
        let cs = scan.as_ptr();
        let po = u64::from(crate::hooks::projection_of_scan(&*cs.cast())?);
        let (mut dp, mut dl, mut ss) = (0u64, 0u64, 0u64);
        let mut so = ptr::null_mut();
        let flags = inspect::scan_flags(required_node(&cs.cast())?);
        let cp = child!(&cs, CustomScan, custom_private).as_ptr();
        if (flags & 8) != 0 && !cp.is_null() {
            let scopes = list_node(cp.cast(), 0);
            for i_item in crate::plan::host::client::list_ptrs((scopes).cast()) {
                let packed = PgListRef::from_raw(i_item.cast());
                let soid = crate::plan::pb::range_win::scope_spec_unpack_rs(packed)?.summary_oid;
                if soid != 0 {
                    so = pg::append_oid(so, soid.into())?;
                }
            }
        }
        if (flags & 4) != 0 && !cp.is_null() {
            let sp = host_spec::unpack_spec(crate::pg::planner_list(&cp), None)?;
            let spec = &*sp.as_ptr();
            dp = u64::from(spec.derived_preagg);
            dl = u64::from(spec.derived_list_preagg);
            ss = spec.route.cast::<CSiftAggScopeRoute>().as_ref().map_or(0, |r| u64::from(r.summary_oid));
            crate::plan::host::inlines::sift_agg_spec_free(PgRef::from_raw(sp.as_ptr().cast()))?;
        }
        Ok(DerivedSourcesResult { summaries: so, projection: po, preagg: dp, list_preagg: dl, summary: ss })
    }
}
pub fn format_one_index(index_id: u64) -> Result<u64, SiftError> {
    let ap = pg::index_relation(index_id, 0)?;
    pg_try_call(|| u64::from(sift_tbl_is_f1_oid((ap) as u32)))
}
pub fn scan_fraction(scan: PgRef<'_, sys::Plan>) -> Result<f64, SiftError> {
    let Some(scan) = scan.node().cast::<sys::CustomScan>() else { return Ok(-1.0) };
    let cp = scan.custom_private().and_then(PgRef::list).unwrap_or_default();
    if cp.is_empty() {
        return Ok(-1.0);
    }
    let sp = host_spec::unpack_spec(cp, None)?;
    let (spec, ext) = unsafe {
        let spec = &*sp.as_ptr();
        (spec, spec.ext.as_ref())
    };
    let mut f = -1.0;
    if let Some(ext) = ext
        && ext.unnest
        && ext.elem.group_leaf >= 0
        && ext.elem.image == 0
    {
        let gl = ext.elem.group_leaf;
        f = with_card_view(spec.relid, spec.is_table, |view| {
            if let Some(v) = view
                && let Some(c) = v.leaf_stats(gl as i32)?
                && c.total_rows > 0
            {
                return Ok(sift_cost::card_stats::card_mean(c).unwrap_or(-1.0)
                    * (1.0 - c.null_rows as f64 / c.total_rows as f64));
            }
            Ok(-1.0)
        })?;
    }
    crate::plan::host::inlines::sift_agg_spec_free(Some(sp))?;
    Ok(f)
}
#[derive(Debug, Default)]
pub struct ComparePathsResult {
    pub left_disabled: i64,
    pub right_disabled: i64,
    pub left_cost: f64,
    pub right_cost: f64,
}
pub fn compare_paths(
    left: crate::plan::pb::PlanOpt<'_>,
    right: crate::plan::pb::PlanOpt<'_>,
) -> Result<ComparePathsResult, SiftError> {
    let (da, ca) = crate::plan::host::inlines::sift_plan_disabled(planner_node(&left.as_ptr().cast()));
    let (db, cb) = crate::plan::host::inlines::sift_plan_disabled(planner_node(&right.as_ptr().cast()));
    Ok(ComparePathsResult { left_disabled: da, right_disabled: db, left_cost: ca, right_cost: cb })
}
#[derive(Debug, Default)]
pub struct ReadEstimateResult {
    pub reason: *mut PgNode,
    pub has_scan: u64,
    pub oid: u64,
    pub key_runs: i64,
    pub read_share: f64,
    pub input_rows: f64,
    pub granules: f64,
    pub key_share: f64,
}
pub fn read_estimate(plan: NodeOpt<'_>, rows: f64) -> Result<ReadEstimateResult, SiftError> {
    let p = plan.as_ptr().cast::<CAggPlan>();
    unsafe {
        let route = (*p).spec.route.cast::<CSiftAggScopeRoute>();
        let share = route.as_ref().map(|r| r.share);
        let read_share = pg_try_call(|| sift_agg_plan_read_share(p.cast(), rows))?;
        let plan = &*p;
        let reason = if let Some(share) = share {
            let route = &mut *route;
            route.share = share;
            route.why
        } else {
            plan.route_why
        };
        let inputs = plan.inputs();
        let oid = inputs.source_index.map_or(plan.relid, |i| i.indexoid());
        let (input_rows, granules) = inputs.price.map_or((0.0, 1.0), |price| {
            let scan = &*price.as_ptr();
            (scan.rows_in_units, scan.granule_rows)
        });
        Ok(ReadEstimateResult {
            reason: reason.cast_mut().cast(),
            has_scan: u64::from(inputs.price.is_some()),
            oid: u64::from(oid),
            key_runs: plan.spec.key_runs as i64,
            read_share,
            input_rows,
            granules,
            key_share: plan.spec.key_share,
        })
    }
}
#[derive(Debug, Default)]
pub struct AggregateKindResult {
    pub matched: u64,
    pub kind: u64,
}
pub fn aggregate_kind(name: NodeOpt<'_>, type_id: u64) -> Result<AggregateKindResult, SiftError> {
    let mut k = 0u32;
    let matched = u64::from(unsafe { sift_agg_ext_kind(name.as_ptr().cast(), type_id as u32, (&raw mut k).cast()) });
    let kind = u64::from(k);
    Ok(AggregateKindResult { matched, kind })
}
#[derive(Debug, Default)]
pub struct TypeFeaturesResult {
    pub class: u64,
    pub flags: u64,
}
pub fn type_features(expr: NodeOpt<'_>, type_id: u64) -> Result<TypeFeaturesResult, SiftError> {
    let ty = type_id;
    let cls = crate::plan::host::inlines::sift_agg_class(ty);
    let dk = u64::from(sift_dkey_datum_type(ty as u32));
    let av = u64::from(crate::plan::host::inlines::sift_agg_arg_val_type(ty));
    let pa = match expr {
        Some(expr) => u64::from(sift_agg_path_avg_needs_check(Some(unsafe { &*expr.as_ptr().cast() }))),
        None => 0,
    };
    Ok(TypeFeaturesResult { class: cls, flags: dk | (av << 1) | (pa << 2) })
}
pub fn flatten_join_vars<'a>(node: NodeOpt<'a>, relations: NodeOpt<'a>) -> Result<NodeOpt<'a>, SiftError> {
    let host = pt::PtRestHost::new(&|_, _, _, _, _, _, _| Ok([0; 4]));
    let out = u2p(shared_reduce::flatten_join_vars(
        &host,
        (node.as_ptr()) as usize as u64,
        (relations.as_ptr()) as usize as u64,
    )?);
    Ok(unsafe { PgRef::from_raw(out) })
}
#[derive(Debug, Default)]
pub struct IndexColumnResult {
    pub class: u64,
    pub column: i64,
}
pub fn index_column(index: PlanIndexOpt<'_>, attno: i64, type_id: u64) -> Result<IndexColumnResult, SiftError> {
    let class = if type_id != 0 { crate::plan::host::inlines::sift_agg_class(type_id) } else { 0 };
    let column = i64::from(safety::index_col_impl(planner_node(&index.as_ptr().cast()), attno as i16));
    Ok(IndexColumnResult { class, column })
}
#[derive(Debug, Default)]
pub struct HashedColumnResult {
    pub matched: u64,
    pub hash: u64,
    pub leaf: i64,
}
pub fn hashed_column(
    index: PlanIndexOpt<'_>,
    expr: PgRef<'_, sys::Node>,
    attno: i64,
) -> Result<HashedColumnResult, SiftError> {
    let expr: *mut PgNode = expr.as_ptr().cast();
    let ix = index.as_ptr();
    let ic = i64::from(safety::index_col_impl(planner_node(&ix.cast()), attno as i16));
    let lf = if ic >= 0 { i64::from(crate::plan::pb::cost::card_leaf_rs(index, ic as i32)?) } else { -1 };
    if lf >= 0
        && crate::plan::pb::price::with_index_view(index, |view| {
            Ok(match view {
                Some(v) => v.leaf_stats(lf as i32)?.is_some_and(|c| c.flags & 512 != 0),
                None => false,
            })
        })?
    {
        let expr_const = crate::pg::planner_node::<pg_type::Const>(&expr);
        let cnl = u64::from(expr_const.map(|v| v.constisnull()).unwrap_or_default());
        let cty = expr_const.map(|v| v.consttype()).unwrap_or_default() as u64;
        let cv = expr_const.map(|v| v.constvalue()).unwrap_or_default() as u64;
        if cnl == 0 && (cty == 25 || cty == 1043) {
            let dt = pg::packed_bytes(cv)?;
            let h = unsafe { sift_mstats_hash_bytes(dt.data.cast(), dt.len as u32) };
            return Ok(HashedColumnResult { matched: 1, hash: h, leaf: lf });
        }
    }
    Ok(HashedColumnResult::default())
}
#[derive(Debug, Default)]
pub struct JsonColumnResult {
    pub matched: u64,
    pub absent: u64,
    pub leaf: i64,
}
pub fn json_column(expr: NodeOpt<'_>, index: PlanIndexOpt<'_>, relid: u64) -> Result<JsonColumnResult, SiftError> {
    unsafe {
        let e = expr.as_ptr();
        let ix = index.as_ptr();
        let is_not = pg::ast_is_not(e) != 0;
        let not_arg = if is_not { pg::ast_not_arg(e) } else { ptr::null_mut() };
        let ab = is_not && node_tags(not_arg, false).1 == 9;
        let inn = if ab { not_arg } else { e };
        let itag = node_tags(inn, false).1;
        let (mut dc, mut ky) = (ptr::null_mut(), ptr::null_mut());
        if itag == 9 {
            let args =
                planner_operator(&inn).map_or(core::ptr::null_mut(), |v| v.args().as_ptr().cast::<sift_abi::PgNode>());
            let opno = planner_operator(&inn).map_or(0, |v| v.opno() as u64);
            if list_length(args.cast()) == 2 {
                let oa = pg::operator_info(opno)?;
                let a2 = list_node(args.cast(), 1).cast();
                if oa.function == 4047 && node_tags(a2, false).1 == 7 && read::const_isnull(planner_node(&a2)) == 0 {
                    dc = pg::ast_strip_relabel(list_node(args.cast(), 0).cast());
                    ky = pg::text_to_cstring(read::const_value(planner_node(&a2)))?.cast();
                }
            }
        } else if itag == 11 {
            let inn_null_test = crate::pg::planner_node::<pg_type::NullTest>(&inn);
            let air = u64::from(inn_null_test.map(|v| v.argisrow()).unwrap_or_default());
            let ntt = inn_null_test.map(|v| v.nulltesttype().0).unwrap_or_default() as u64;
            let arg = inn_null_test.and_then(|v| Child::node_opt(v.arg())).as_ptr();
            if air == 0 && ntt == 1 {
                let (mut v, mut k) = (ptr::null::<PgNode>(), ptr::null::<core::ffi::c_char>());
                if pg_try_call(|| {
                    u64::from(sift_agg_json_member(arg.cast(), true, (&raw mut v).cast(), (&raw mut k).cast()))
                })? != 0
                {
                    dc = pg::ast_strip_relabel(v.cast_mut());
                    ky = k as *mut PgNode;
                }
            }
        }
        let mut lf = -1i64;
        if !ky.is_null() && !ix.is_null() && !dc.is_null() && node_tags(dc, false).1 == 6 {
            let dc_var = crate::pg::planner_node::<pg_type::Var>(&dc);
            let vn = dc_var.map(|v| v.varno()).unwrap_or_default() as u64;
            let vl = dc_var.map(|v| v.varlevelsup()).unwrap_or_default() as u64;
            let vt = dc_var.map(|v| v.vartype()).unwrap_or_default() as u64;
            let va = dc_var.map(|v| v.varattno()).unwrap_or_default() as u64;
            if vn == relid && vl == 0 && vt == 3802 {
                let cl = i64::from(safety::index_col_impl(planner_node(&ix.cast()), va as i16));
                if cl >= 0 {
                    let ioid = field!(&ix.cast(), IndexOptInfo, indexoid) as u64;
                    let ops = store_ops_for_oid(ioid as u32, false)?.cast_mut().cast::<PgNode>();
                    let features = inspect::features(crate::plan::host::invoke::live!(ops.cast::<CSiftStoreOps>()));
                    if (features.json & (1 << 14)) != 0 {
                        let ks = pg::make_string(ky, 1)?;
                        let kl = pg::list1(ks)?;
                        lf = store::key_leaf(
                            { ops.cast::<CSiftStoreOps>().as_ref() },
                            ioid as u32,
                            false,
                            (cl + 1) as i32,
                            planner_list(&kl.cast()),
                        )? as i64;
                    }
                }
            }
        }
        Ok(JsonColumnResult { matched: u64::from(lf >= 0), absent: u64::from(ab), leaf: lf })
    }
}
#[derive(Debug, Default)]
pub struct UniqueRowsResult {
    pub bounded: u64,
    pub rows: u64,
}
pub fn unique_rows(rel: PlanRelOpt<'_>) -> Result<UniqueRowsResult, SiftError> {
    let rel = crate::plan::pb::sys_ref(rel).ok_or_else(|| SiftError::invariant("missing relation"))?;
    let bound = unique_row_bound(rel)?;
    let bounded = u64::from(bound.is_some());
    let rows = u64::from(bound.unwrap_or(0));
    Ok(UniqueRowsResult { bounded, rows })
}
pub fn unique_relation(root: PlanRootOpt<'_>, rel: PlanRelOpt<'_>, rows: f64) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::plan::host::inlines::sift_rel_unique_bound(root, rel)?
            || (rows > 0.0
                && unique_row_bound(
                    crate::plan::pb::sys_ref(rel).ok_or_else(|| SiftError::invariant("missing relation"))?,
                )?
                .is_some()),
    ))
}
pub fn c_collation(collation: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::host::inlines::sift_collate_is_c(collation)?))
}
pub fn scannable(relid: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::keys_src::rel_scannable_impl(relid as u32)?))
}
pub fn unforced_cost(cost: f64) -> Result<f64, SiftError> {
    Ok(sift_agg_unforced(cost))
}
pub fn participants(workers: i64) -> Result<f64, SiftError> {
    Ok(sift_agg_par_participants(workers as i32))
}
pub fn nulled_placeholder(placeholder: NodeOpt<'_>, root: PlanRootOpt<'_>) -> Result<u64, SiftError> {
    sift_agg_nulled_placeholder(placeholder, root).map(u64::from)
}
pub fn refused_at(plan: NodeOpt<'_>, expr: NodeOpt<'_>, reason: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::host::inlines::agg_refused_at(plan, reason, expr)))
}
use crate::pg::planner_operator;
use crate::plan::fields::Child;
use crate::plan::fields::child;
use crate::plan::fields::field;

use sift_pg_sys::pg as pg_type;
