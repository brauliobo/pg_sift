use sift_pg_base::pg::ast::list_iter_ptr;
use sift_pg_base::pg::pg_try_call;
#[cfg(feature = "host-pg")]
pub mod index_paths;
#[cfg(feature = "host-pg")]
pub mod range;
use super::{bridge, op_d, p2u, u2p};
use crate::hooks::{
    sift_agg_col_scan_rel_paths, sift_agg_ext_kind, sift_agg_par_participants,
    sift_agg_path_avg_needs_check, sift_agg_preagg_granule_cells, sift_agg_unforced,
    sift_argext_aggref_dir, sift_dkey_datum_type, sift_mstats_hash_bytes, sift_store_ops_for_oid,
    sift_store_ops_may_own, sift_tbl_is_f1_oid, sift_text_bytes_equal,
};
use crate::ile::host_spec;
use crate::ile::keys_src::sift_agg_table_lead;
use crate::ile::safety::agg_rte_has_rls;
use crate::ile::safety_pred;
use crate::ile::unique_key::sift_agg_rel_unique_in_bound;
use crate::ile::util::{sift_agg_index_addr_frac, sift_agg_rel_card_view};
use crate::plan::bridge::pt;
use crate::plan::cost::model::sift_card_mean;
use crate::plan::host::client::{
    arr_rw, fd_addr, fd_get, fd_set, list_length, list_ptr, node_tags, read,
};
use crate::plan::host::client::{fd_ptr, fd_set_ptr, field_pointer, list_node};
use crate::plan::host::fields::*;
use crate::plan::host::inlines::pack;
use crate::plan::host::{inspect, operations, pg};
use crate::plan::ir::emit_cost::sift_agg_plan_read_share;
use crate::plan::pb::exports::card::{
    sift_agg_card_leaf, sift_agg_cte_root, sift_agg_lead_heap_att, sift_agg_reads_other_score,
};
use crate::plan::pb::exports::join::{sift_agg_range_join_list_vals, sift_agg_scope_spec_unpack};
use crate::plan::pb::exports::sift_agg_const_array_len;
use crate::plan::qual::exports::{sift_agg_bq_pg_clauses, sift_agg_json_member};
use crate::plan::tail::rows_out::sift_agg_nulled_placeholder;
use core::ffi::c_void;
use core::ptr;
use sift_cost::plan_tail::shared_reduce;
use sift_host::SiftError;
use sift_pg_agg_abi::externs::sift_vis_nblocks;
unsafe extern "C" {
    pub fn pull_paramids(expr: *mut c_void) -> *mut c_void;
    pub fn sift_agg_proj_sort_derived_oid(cs: *const c_void) -> u32;
}
pub fn card_col_stats(
    vw: *mut sift_abi::PgNode,
    col: u64,
) -> Result<Option<(u64, u64, u64, i64, i64, f64, f64)>, SiftError> {
    let cs = crate::plan::host::inlines::sift_card_col(vw, col)?;
    if cs.is_null() {
        return Ok(None);
    }
    let fl = fd_get(cs, FD_SIFTCOLCARDSTATS_FLAGS);
    let tot = fd_get(cs, FD_SIFTCOLCARDSTATS_TOTAL_ROWS);
    let nl = fd_get(cs, FD_SIFTCOLCARDSTATS_NULL_ROWS);
    let mn = fd_get(cs, FD_SIFTCOLCARDSTATS_MIN_I64);
    let mx = fd_get(cs, FD_SIFTCOLCARDSTATS_MAX_I64);
    let ov = fd_get(cs, FD_SIFTCOLCARDSTATS_ZONE_OVERLAP_RATIO);
    let mean = if tot > 0 {
        f64::from_bits(crate::plan::host::invoke::f64_ptr(
            sift_card_mean as *mut sift_abi::PgNode,
            cs.cast_mut(),
        )?)
    } else {
        0.0
    };
    Ok(Some((
        fl,
        tot,
        nl,
        mn as i64,
        mx as i64,
        mean,
        f64::from_bits(ov),
    )))
}
pub fn elem_op(ty: u32, strat: i64) -> Result<u64, SiftError> {
    let tc = pg::type_cache(u64::from(ty), 0x200)?;
    if tc.btree_family == 0 {
        return Ok(0);
    }
    pg::family_member(tc.btree_family, tc.input_type, tc.input_type, strat)
}
pub fn unsafe_relation(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    relid: u64,
) -> Result<u64, SiftError> {
    let hit = crate::ile::safety::query_has_rls_root_impl(root)?
        || !crate::ile::safety::rel_security_ok_impl(root, rel)?
        || unsafe { sift_agg_reads_other_score(root.cast(), (relid) as u32) }.map(u64::from)? != 0;
    Ok(u64::from(hit))
}
#[derive(Debug, Default)]
pub struct TextOperatorResult {
    pub name: *mut sift_abi::PgNode,
    pub bytes_equal: u64,
}
pub fn text_operator(
    operator: u64,
    function: u64,
    collation: u64,
) -> Result<TextOperatorResult, SiftError> {
    let name = crate::plan::host::inlines::sift_pg_catalog_opname(operator, function)?;
    let bytes_equal =
        unsafe { pg_try_call(|| u64::from(sift_text_bytes_equal((collation) as u32))) }?;
    Ok(TextOperatorResult { name, bytes_equal })
}
#[derive(Debug, Default)]
pub struct StripOperandsResult {
    pub left: *mut sift_abi::PgNode,
    pub right: *mut sift_abi::PgNode,
}
pub fn strip_operands(
    left: *mut sift_abi::PgNode,
    right: *mut sift_abi::PgNode,
) -> Result<StripOperandsResult, SiftError> {
    let p0 = pg::ast_strip_relabel(left);
    let p1 = if !right.is_null() {
        pg::ast_strip_relabel(right)
    } else {
        ptr::null_mut()
    };
    let left = p0;
    let right = p1;
    Ok(StripOperandsResult { left, right })
}
pub use crate::plan::host::inlines::sift_base_type as base_type;
#[derive(Debug, Default)]
pub struct DerivedSourcesResult {
    pub summaries: *mut sift_abi::PgNode,
    pub projection: u64,
    pub preagg: u64,
    pub list_preagg: u64,
    pub summary: u64,
}
pub fn derived_sources(scan: *mut sift_abi::PgNode) -> Result<DerivedSourcesResult, SiftError> {
    let cs = scan;
    let po = unsafe { pg_try_call(|| u64::from(sift_agg_proj_sort_derived_oid(cs.cast()))) }?;
    let (mut dp, mut dl, mut ss) = (0u64, 0u64, 0u64);
    let mut so = ptr::null_mut();
    let flags = inspect::scan_flags(cs);
    let cp = field_pointer(cs, FD_CUSTOMSCAN_CUSTOM_PRIVATE);
    if (flags & 8) != 0 && !cp.is_null() {
        let scopes = list_node(cp.cast(), 0);
        for i_item in unsafe { list_iter_ptr::<sift_abi::PgNode>(scopes.cast()) } {
            let sc = unsafe {
                pg_try_call(|| {
                    (sift_agg_scope_spec_unpack(i_item.cast())).cast::<sift_abi::PgNode>()
                })
            }?;
            if !sc.is_null() {
                let soid = fd_get(sc, FD_SCOPESPEC_SUMMARY_OID);
                if soid != 0 {
                    so = pg::append_oid(so, soid)?;
                }
            }
        }
    }
    if (flags & 4) != 0 && !cp.is_null() {
        let sp = host_spec::spec_unpack_impl(cp.cast(), ptr::null_mut())?.cast::<c_void>();
        if !sp.is_null() {
            let p_ = fd_get(sp.cast_const().cast(), FD_SIFTAGGSPEC_DERIVED_PREAGG);
            let l_ = fd_get(sp.cast_const().cast(), FD_SIFTAGGSPEC_DERIVED_LIST_PREAGG);
            let rt = fd_ptr(sp.cast_const().cast(), FD_SIFTAGGSPEC_ROUTE);
            dp = p_;
            dl = l_;
            ss = fd_get(rt, FD_SIFTAGGSCOPEROUTE_SUMMARY_OID);
            crate::plan::host::inlines::sift_agg_spec_free(sp.cast())?;
        }
    }
    Ok(DerivedSourcesResult {
        summaries: so,
        projection: po,
        preagg: dp,
        list_preagg: dl,
        summary: ss,
    })
}
pub fn format_one_index(index_id: u64) -> Result<u64, SiftError> {
    let ap = pg::index_relation(index_id, 0)?;
    unsafe { pg_try_call(|| u64::from(sift_tbl_is_f1_oid((ap) as u32))) }
}
pub fn scan_fraction(scan: *mut sift_abi::PgNode) -> Result<f64, SiftError> {
    let cp = fd_ptr(scan, FD_CUSTOMSCAN_CUSTOM_PRIVATE).cast::<sift_abi::PgList>();
    let sp = if !cp.is_null() {
        host_spec::spec_unpack_impl(cp, ptr::null_mut())?.cast::<c_void>()
    } else {
        ptr::null_mut()
    };
    let mut f = -1.0f64;
    if !sp.is_null() {
        let rid = fd_get(sp.cast_const().cast(), FD_SIFTAGGSPEC_RELID);
        let it = fd_get(sp.cast_const().cast(), FD_SIFTAGGSPEC_IS_TABLE);
        let ext = fd_ptr(sp.cast_const().cast(), FD_SIFTAGGSPEC_EXT);
        if !ext.is_null() {
            let un = fd_get(ext, FD_SIFTAGGEXT_UNNEST);
            let gl = fd_get(ext, FD_SIFTAGGEXT_ELEM_GROUP_LEAF);
            let img = fd_get(ext, FD_SIFTAGGEXT_ELEM_IMAGE);
            if un != 0 && (gl as i64) >= 0 && img == 0 {
                let vw = unsafe {
                    pg_try_call(|| {
                        sift_agg_rel_card_view(rid as u32, it != 0)
                            .cast_mut()
                            .cast::<sift_abi::PgNode>()
                    })
                }?;
                if !vw.is_null() {
                    if let Some((_, tot, nl, _, _, mean, _)) = card_col_stats(vw, gl as u32 as u64)?
                    {
                        if tot > 0 {
                            f = mean * (1.0 - (nl as f64) / (tot as f64));
                        }
                    }
                }
            }
        }
        crate::plan::host::inlines::sift_agg_spec_free(sp.cast())?;
    }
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
    left: *mut sift_abi::PgNode,
    right: *mut sift_abi::PgNode,
) -> Result<ComparePathsResult, SiftError> {
    let (_ca, _cb) = (0.0f64, 0.0f64);
    let (da, ca) = crate::plan::host::inlines::sift_plan_disabled(left);
    let (db, cb) = crate::plan::host::inlines::sift_plan_disabled(right);
    Ok(ComparePathsResult {
        left_disabled: da,
        right_disabled: db,
        left_cost: ca,
        right_cost: cb,
    })
}
#[derive(Debug, Default)]
pub struct ReadEstimateResult {
    pub reason: *mut sift_abi::PgNode,
    pub has_scan: u64,
    pub oid: u64,
    pub key_runs: i64,
    pub read_share: f64,
    pub input_rows: f64,
    pub granules: f64,
    pub key_share: f64,
}
pub fn read_estimate(
    plan: *mut sift_abi::PgNode,
    rows: f64,
) -> Result<ReadEstimateResult, SiftError> {
    let p = plan;
    let rt = fd_ptr(p, FD_AGGPLAN_SPEC_ROUTE);
    let rw = fd_ptr(p, FD_AGGPLAN_ROUTE_WHY);
    let sc = fd_ptr(p, FD_AGGPLAN_SCAN);
    let ix = fd_ptr(p, FD_AGGPLAN_INDEX);
    let rid = fd_get(p, FD_AGGPLAN_RELID);
    let kr = fd_get(p, FD_AGGPLAN_SPEC_KEY_RUNS);
    let ks = fd_get(p, FD_AGGPLAN_SPEC_KEY_SHARE);
    let sv = if !rt.is_null() {
        fd_get(rt, FD_SIFTAGGSCOPEROUTE_SHARE)
    } else {
        (-1.0f64).to_bits()
    };
    let kp = f64::from_bits(unsafe {
        pg_try_call(|| (sift_agg_plan_read_share(p.cast(), rows)).to_bits())
    }?);
    if !rt.is_null() {
        fd_set(rt, FD_SIFTAGGSCOPEROUTE_SHARE, sv);
    }
    let why = if !rt.is_null() {
        fd_ptr(rt, FD_SIFTAGGSCOPEROUTE_WHY)
    } else {
        rw
    };
    let oid = if !ix.is_null() {
        fd_get(ix, FD_INDEXOPTINFO_INDEXOID)
    } else {
        rid
    };
    let (riu, gr) = if !sc.is_null() {
        let r_ = fd_get(sc, FD_SIFTAGGAGGPRICE_ROWS_IN_UNITS);
        let g_ = fd_get(sc, FD_SIFTAGGAGGPRICE_GRANULE_ROWS);
        (f64::from_bits(r_), f64::from_bits(g_))
    } else {
        (0.0, 1.0)
    };
    Ok(ReadEstimateResult {
        reason: why,
        has_scan: u64::from(!sc.is_null()),
        oid,
        key_runs: f64::from_bits(kr) as i64,
        read_share: kp,
        input_rows: riu,
        granules: gr,
        key_share: f64::from_bits(ks),
    })
}
#[derive(Debug, Default)]
pub struct AggregateKindResult {
    pub matched: u64,
    pub kind: u64,
}
pub fn aggregate_kind(
    name: *mut sift_abi::PgNode,
    type_id: u64,
) -> Result<AggregateKindResult, SiftError> {
    let mut k = 0u32;
    let matched = crate::plan::host::invoke::bool_ptr_u32_ptr(
        sift_agg_ext_kind as *mut sift_abi::PgNode,
        name,
        type_id,
        (&raw mut k).cast(),
    )?;
    let kind = u64::from(k);
    Ok(AggregateKindResult { matched, kind })
}
pub fn set_call_kind(
    call: *mut sift_abi::PgNode,
    separator: *mut sift_abi::PgNode,
    kind: u64,
) -> Result<(), SiftError> {
    fd_set(call, FD_SIFTAGGCALL_KIND, kind);
    let sep = if fd_get(separator, FD_CONST_CONSTISNULL) != 0 {
        ptr::null_mut::<sift_abi::PgNode>()
    } else {
        let ap = pg::packed_bytes(fd_get(separator, FD_CONST_CONSTVALUE))?;
        ap.packed.cast()
    };
    fd_set_ptr(call, FD_SIFTAGGCALL_SEP, sep);
    Ok(())
}
#[derive(Debug, Default)]
pub struct TypeFeaturesResult {
    pub class: u64,
    pub flags: u64,
}
pub fn type_features(
    expr: Option<*mut sift_abi::PgNode>,
    type_id: u64,
) -> Result<TypeFeaturesResult, SiftError> {
    let ty = type_id;
    let cls = crate::plan::host::inlines::sift_agg_class(ty);
    let dk = u64::from(sift_dkey_datum_type(ty as u32));
    let av = u64::from(crate::plan::host::inlines::sift_agg_arg_val_type(ty));
    let pa = if let Some(expr) = expr {
        crate::plan::host::invoke::bool_ptr(
            sift_agg_path_avg_needs_check as *mut sift_abi::PgNode,
            expr,
        )?
    } else {
        0
    };
    Ok(TypeFeaturesResult {
        class: cls,
        flags: dk | (av << 1) | (pa << 2),
    })
}
pub fn flatten_join_vars(
    node: *mut sift_abi::PgNode,
    relations: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let host = pt::PtRestHost::new(&|_, _, _, _, _, _, _| Ok([0; 4]));
    Ok(u2p(shared_reduce::flatten_join_vars(
        &host,
        (node) as usize as u64,
        (relations) as usize as u64,
    )?))
}
#[derive(Debug, Default)]
pub struct IndexColumnResult {
    pub class: u64,
    pub column: i64,
}
pub fn index_column(
    index: *mut sift_abi::HostIndexOptInfo,
    attno: i64,
    type_id: u64,
) -> Result<IndexColumnResult, SiftError> {
    let class = if type_id != 0 {
        crate::plan::host::inlines::sift_agg_class(type_id)
    } else {
        0
    };
    let column = i64::from(safety_pred::index_col_impl(index.cast(), attno as i16));
    Ok(IndexColumnResult { class, column })
}
#[derive(Debug, Default)]
pub struct HashedColumnResult {
    pub matched: u64,
    pub hash: u64,
    pub leaf: i64,
}
pub fn hashed_column(
    index: *mut sift_abi::HostIndexOptInfo,
    expr: *mut sift_abi::PgNode,
    attno: i64,
) -> Result<HashedColumnResult, SiftError> {
    let ix = index;
    let ic = i64::from(safety_pred::index_col_impl(ix.cast(), attno as i16));
    let lf = if ic >= 0 {
        unsafe {
            pg_try_call(|| (sift_agg_card_leaf(ix.cast(), (ic as u64) as i32)) as i64 as u64)
        }? as i64
    } else {
        -1
    };
    let hyp = fd_get(ix.cast(), FD_INDEXOPTINFO_HYPOTHETICAL);
    let ioid = fd_get(ix.cast(), FD_INDEXOPTINFO_INDEXOID);
    let vw = if hyp == 0 && lf >= 0 {
        unsafe {
            pg_try_call(|| {
                sift_agg_rel_card_view(ioid as u32, false)
                    .cast_mut()
                    .cast::<sift_abi::PgNode>()
            })
        }?
    } else {
        ptr::null_mut()
    };
    if !vw.is_null() {
        if let Some((fl, _, _, _, _, _, _)) = card_col_stats(vw, lf as u32 as u64)? {
            let cnl = fd_get(expr, FD_CONST_CONSTISNULL);
            let cty = fd_get(expr, FD_CONST_CONSTTYPE);
            let cv = fd_get(expr, FD_CONST_CONSTVALUE);
            if (fl & 512) != 0 && cnl == 0 && (cty == 25 || cty == 1043) {
                let dt = pg::packed_bytes(cv)?;
                let h = crate::plan::host::invoke::u64_ptr_u32(
                    sift_mstats_hash_bytes as *mut sift_abi::PgNode,
                    dt.data,
                    dt.len,
                )?;
                return Ok(HashedColumnResult {
                    matched: 1,
                    hash: h,
                    leaf: lf,
                });
            }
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
pub fn json_column(
    expr: *mut sift_abi::PgNode,
    index: *mut sift_abi::HostIndexOptInfo,
    relid: u64,
) -> Result<JsonColumnResult, SiftError> {
    let e = expr;
    let ix = index;
    let is_not = pg::ast_is_not(e) != 0;
    let not_arg = if is_not {
        pg::ast_not_arg(e)
    } else {
        ptr::null_mut()
    };
    let ab = is_not && node_tags(not_arg, false).1 == 9;
    let inn = if ab { not_arg } else { e };
    let itag = node_tags(inn, false).1;
    let (mut dc, mut ky) = (ptr::null_mut(), ptr::null_mut());
    if itag == 9 {
        let args = fd_ptr(inn, FD_OPEXPR_ARGS);
        let opno = fd_get(inn, FD_OPEXPR_OPNO);
        if list_length(args.cast()) == 2 {
            let oa = pg::operator_info(opno)?;
            let a2 = list_node(args.cast(), 1).cast();
            if oa.function == 4047 && node_tags(a2, false).1 == 7 && read::const_isnull(a2) == 0 {
                dc = pg::ast_strip_relabel(list_node(args.cast(), 0).cast());
                let ta = pg::text_cstring(read::const_value(a2))?;
                ky = ta;
            }
        }
    } else if itag == 11 {
        let air = fd_get(inn, FD_NULLTEST_ARGISROW);
        let ntt = fd_get(inn, FD_NULLTEST_NULLTESTTYPE);
        let arg = fd_ptr(inn, FD_NULLTEST_ARG);
        if air == 0 && ntt == 1 {
            let (mut v, mut k) = (
                ptr::null::<sift_abi::PgNode>(),
                ptr::null::<core::ffi::c_char>(),
            );
            if unsafe {
                pg_try_call(|| {
                    u64::from(sift_agg_json_member(
                        arg.cast(),
                        true,
                        (&raw mut v).cast(),
                        (&raw mut k).cast(),
                    ))
                })
            }? != 0
            {
                dc = pg::ast_strip_relabel(v.cast_mut().cast());
                ky = k.cast_mut().cast();
            }
        }
    }
    let mut lf = -1i64;
    if !ky.is_null() && !ix.is_null() && !dc.is_null() && node_tags(dc, false).1 == 6 {
        let vn = fd_get(dc, FD_VAR_VARNO);
        let vl = fd_get(dc, FD_VAR_VARLEVELSUP);
        let vt = fd_get(dc, FD_VAR_VARTYPE);
        let va = fd_get(dc, FD_VAR_VARATTNO);
        if vn == relid && vl == 0 && vt == 3802 {
            let cl = i64::from(safety_pred::index_col_impl(ix.cast(), va as i16));
            if cl >= 0 {
                let ioid = fd_get(ix.cast(), FD_INDEXOPTINFO_INDEXOID);
                let ops = unsafe {
                    pg_try_call(|| {
                        (sift_store_ops_for_oid((ioid) as u32, false))
                            .cast_mut()
                            .cast::<sift_abi::PgNode>()
                    })
                }?;
                let features = inspect::features(ops);
                if (features.json & (1 << 14)) != 0 {
                    let ks = pg::make_string(ky, 1)?;
                    let kl = pg::list1(ks)?;
                    let ins = [ioid, 0, (cl + 1) as u64, (kl) as usize as u64];
                    let mut ka = crate::plan::host::operations::ApScopeExec {
                        action: 7,
                        mode: 13,
                        scope: ops.cast(),
                        context: ins.as_ptr().cast_mut().cast(),
                        ..Default::default()
                    };
                    operations::scope_exec(&mut ka)?;
                    lf = ka.action as i64;
                }
            }
        }
    }
    Ok(JsonColumnResult {
        matched: u64::from(lf >= 0),
        absent: u64::from(ab),
        leaf: lf,
    })
}
pub fn write_card_query(
    output: *mut sift_abi::PgNode,
    preds: *mut sift_abi::PgNode,
    values: *mut sift_abi::PgNode,
    rest: *mut sift_abi::PgNode,
    equalities: *mut sift_abi::PgNode,
    offsets: *mut sift_abi::PgNode,
    count: u64,
    length: u64,
) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApPlanHooks::default();
    pack!(ap, p = [output, preds, values, rest, equalities, offsets]);
    pack!(ap, u[2] = [count, length]);
    let _ = op_d(4, 2, ap)?;
    Ok(())
}
#[derive(Debug, Default)]
pub struct UniqueRowsResult {
    pub bounded: u64,
    pub rows: u64,
}
pub fn unique_rows(rel: *mut sift_abi::HostRelOptInfo) -> Result<UniqueRowsResult, SiftError> {
    let mut mr = 0u32;
    let bounded = unique_bound(rel, &mut mr)?;
    let rows = u64::from(mr);
    Ok(UniqueRowsResult { bounded, rows })
}
pub fn unique_relation(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    rows: f64,
) -> Result<u64, SiftError> {
    let mut mr = 0u32;
    Ok(u64::from(
        crate::plan::host::inlines::sift_rel_unique_bound(root, rel)?
            || (rows > 0.0 && unique_bound(rel, &mut mr)? != 0),
    ))
}
pub fn c_collation(collation: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::host::inlines::sift_collate_is_c(
        collation,
    )?))
}
pub fn scannable(relid: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::keys_src::rel_scannable_impl(
        relid as u32,
    )?))
}
pub fn unforced_cost(cost: f64) -> Result<f64, SiftError> {
    Ok(f64::from_bits(crate::plan::host::invoke::f64_f64(
        sift_agg_unforced as *mut sift_abi::PgNode,
        cost.to_bits(),
    )?))
}
pub fn participants(workers: i64) -> Result<f64, SiftError> {
    Ok(f64::from_bits(unsafe {
        pg_try_call(|| (sift_agg_par_participants((workers as u64) as i32)).to_bits())
    }?))
}
pub fn inheritors(relid: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::inheritors(
        relid,
        i64::from(sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw()),
    )
}
pub fn relation_cardinality(relid: u64, is_table: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe {
        pg_try_call(|| {
            sift_agg_rel_card_view(relid as u32, is_table != 0)
                .cast_mut()
                .cast::<sift_abi::PgNode>()
        })
    }
}
pub fn nulled_placeholder(
    placeholder: *mut sift_abi::PgNode,
    root: *mut sift_abi::HostPlannerInfo,
) -> Result<u64, SiftError> {
    crate::plan::host::invoke::bool_ptr_ptr(
        sift_agg_nulled_placeholder as *mut sift_abi::PgNode,
        placeholder,
        root.cast(),
    )
}
pub fn stored_source(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    rte: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::plan::host::inlines::sift_agg_rte_stored(rte)
            && crate::ile::keys_src::rel_has_source_impl(root, rel)?,
    ))
}
pub fn relation_flags(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    rte: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(
        u64::from(crate::ile::safety::rel_security_ok_impl(root, rel)?)
            | (u64::from(crate::plan::host::inlines::sift_agg_rte_stored(rte)) << 1),
    )
}
pub fn const_array_len(expr: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    unsafe { pg_try_call(|| u64::from(sift_agg_const_array_len(expr.cast()))) }
}
pub fn index_owned(index: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::rewrites::plan::index_owned_impl(
        index.cast(),
    )?))
}
pub fn aggregate_direction(aggref: *mut sift_abi::PgNode) -> Result<i64, SiftError> {
    Ok(
        crate::plan::host::invoke::int_ptr(sift_argext_aggref_dir as *mut sift_abi::PgNode, aggref)?
            as i64,
    )
}
pub fn refused_at(
    plan: *mut sift_abi::PgNode,
    expr: *mut sift_abi::PgNode,
    reason: u64,
) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::host::inlines::agg_refused_at(
        plan, reason, expr,
    )))
}
pub fn external_param(node: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(safety_pred::node_has_extern_param_impl(node)?))
}
pub fn rte_has_rls(
    root: *mut sift_abi::HostPlannerInfo,
    rte: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    unsafe { pg_try_call(|| u64::from(agg_rte_has_rls(root.cast(), rte.cast()))) }
}
fn unique_bound(rel: *mut sift_abi::HostRelOptInfo, rows: &mut u32) -> Result<u64, SiftError> {
    unsafe { sift_agg_rel_unique_in_bound((rel).cast_const().cast(), (ptr::from_mut(rows)).cast()) }
        .map(u64::from)
}
