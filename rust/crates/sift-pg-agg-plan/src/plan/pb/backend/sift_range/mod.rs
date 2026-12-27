//! `PBO_SIFT_PLAN_CALL` (1012) and `PBO_RANGE_PG` (1025) over `ap_host`.

#[cfg(feature = "host-pg")]
pub mod index_paths;
#[cfg(feature = "host-pg")]
pub mod range;

use crate::plan::host::inlines::{pack, read_fields};
use crate::plan::host::inspect;
use crate::plan::host::invoke;
use crate::plan::host::operations;
use crate::plan::host::pg_leaf;
use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;

use super::{bridge, op_d, p2u, u2p};
use crate::plan::host::client::{
    SiftApArgs, arr_rw, fd_addr, fd_batch, fd_get, fd_set, list_length, list_ptr, node_tags, read,
};
use crate::plan::host::fields::*;

use crate::hooks::sift_agg_col_scan_rel_paths;
use crate::hooks::sift_agg_ext_kind;
use crate::hooks::sift_agg_par_participants;
use crate::hooks::sift_agg_path_avg_needs_check;
use crate::hooks::sift_agg_preagg_granule_cells;
use crate::hooks::sift_agg_unforced;
use crate::hooks::sift_argext_aggref_dir;
use crate::hooks::sift_dkey_datum_type;
use crate::hooks::sift_mstats_hash_bytes;
use crate::hooks::sift_store_ops_for_oid;
use crate::hooks::sift_store_ops_may_own;
use crate::hooks::sift_tbl_is_f1_oid;
use crate::hooks::sift_text_bytes_equal;
use crate::ile::keys_src::sift_agg_table_lead;
use crate::ile::safety::agg_rte_has_rls;
use crate::ile::safety_pred::agg_index_col;
use crate::ile::sip_plan::sift_agg_sip_rel_paths;
use crate::ile::unique_key::sift_agg_rel_unique_in_bound;
use crate::ile::util::sift_agg_index_addr_frac;
use crate::ile::util::sift_agg_rel_card_leaf;
use crate::ile::util::sift_agg_rel_card_view;
use crate::plan::cost::model::sift_card_mean;
use crate::plan::ir::emit_cost::sift_agg_plan_read_share;
use crate::plan::pb::exports::part2::sift_agg_card_leaf;
use crate::plan::pb::exports::part2::sift_agg_cte_root;
use crate::plan::pb::exports::part2::sift_agg_lead_heap_att;
use crate::plan::pb::exports::part2::sift_agg_reads_other_score;
use crate::plan::pb::exports::part3::sift_agg_range_join_list_vals;
use crate::plan::pb::exports::part3::sift_agg_scope_spec_unpack;
use crate::plan::pb::exports::sift_agg_const_array_len;
use crate::plan::qual::exports::sift_agg_bq_pg_clauses;
use crate::plan::qual::exports::sift_agg_json_member;
use crate::plan::rewrites::plan_core::sift_agg_index_owned;
use crate::plan::tail::rows_out::sift_agg_nulled_placeholder;

use sift_pg_agg_abi::externs::sift_vis_nblocks;

unsafe extern "C" {
    pub fn pull_paramids(expr: *mut c_void) -> *mut c_void;
    pub fn sift_agg_proj_sort_derived_oid(cs: *const c_void) -> u32;
}

pub fn card_col_stats(
    vw: *mut c_void,
    col: u64,
) -> Result<Option<(u64, u64, u64, i64, i64, f64, f64)>, SiftError> {
    let cs = crate::plan::host::inlines::sift_card_col(vw, col)?;
    if cs.is_null() {
        return Ok(None);
    }
    read_fields!(
        cs,
        fl = FD_SIFTCOLCARDSTATS_FLAGS,
        tot = FD_SIFTCOLCARDSTATS_TOTAL_ROWS,
        nl = FD_SIFTCOLCARDSTATS_NULL_ROWS,
        mn = FD_SIFTCOLCARDSTATS_MIN_I64,
        mx = FD_SIFTCOLCARDSTATS_MAX_I64,
        ov = FD_SIFTCOLCARDSTATS_ZONE_OVERLAP_RATIO
    );
    let mean = if tot > 0 {
        f64::from_bits(invoke::call!(sift_card_mean, f64_ptr, p2u(cs))?)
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
    let tc = pg_leaf::type_cache(u64::from(ty), 0x200)?;
    if tc.btree_family == 0 {
        return Ok(0);
    }
    let om = pg_leaf::family_member(tc.btree_family, tc.input_type, tc.input_type, strat)?;
    Ok(om)
}

pub fn nulled_placeholder(
    placeholder: *mut c_void,
    root: *mut sift_abi::HostPlannerInfo,
) -> Result<u64, SiftError> {
    invoke::call!(
        sift_agg_nulled_placeholder,
        bool_ptr_ptr,
        p2u(placeholder),
        p2u(root.cast())
    )
}

pub fn unsafe_relation(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    relid: u64,
) -> Result<u64, SiftError> {
    let hit = crate::ile::safety::query_has_rls_root_impl(root)?
        || !crate::ile::safety::rel_security_ok_impl(root, rel)?
        || invoke::call!(
            sift_agg_reads_other_score,
            bool_ptr_u32,
            p2u(root.cast()),
            relid
        )? != 0;
    Ok(u64::from(hit))
}

pub fn stored_source(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    rte: *mut c_void,
) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::plan::host::inlines::sift_agg_rte_stored(rte)
            && crate::ile::keys_src::rel_has_source_impl(root, rel)?,
    ))
}

pub fn relation_flags(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    rte: *mut c_void,
) -> Result<u64, SiftError> {
    Ok(
        u64::from(crate::ile::safety::rel_security_ok_impl(root, rel)?)
            | (u64::from(crate::plan::host::inlines::sift_agg_rte_stored(rte)) << 1),
    )
}

#[derive(Debug, Default)]
pub struct TextOperatorResult {
    pub name: *mut c_void,
    pub bytes_equal: u64,
}

pub fn text_operator(
    operator: u64,
    function: u64,
    collation: u64,
) -> Result<TextOperatorResult, SiftError> {
    let name = crate::plan::host::inlines::sift_pg_catalog_opname(operator, function)?;
    let bytes_equal = invoke::call!(sift_text_bytes_equal, bool_u32, collation)?;
    Ok(TextOperatorResult { name, bytes_equal })
}

#[derive(Debug, Default)]
pub struct StripOperandsResult {
    pub left: *mut c_void,
    pub right: *mut c_void,
}

pub fn strip_operands(
    left: *mut c_void,
    right: *mut c_void,
) -> Result<StripOperandsResult, SiftError> {
    let p0 = pg_leaf::ast_strip_relabel(left);
    let p1 = if !right.is_null() {
        pg_leaf::ast_strip_relabel(right)
    } else {
        ptr::null_mut()
    };
    let left = p0;
    let right = p1;
    Ok(StripOperandsResult { left, right })
}

pub fn base_type(type_id: u64) -> Result<u64, SiftError> {
    crate::plan::host::inlines::sift_base_type(type_id)
}

#[derive(Debug, Default)]
pub struct DerivedSourcesResult {
    pub summaries: *mut c_void,
    pub projection: u64,
    pub preagg: u64,
    pub list_preagg: u64,
    pub summary: u64,
}

pub fn derived_sources(scan: *mut c_void) -> Result<DerivedSourcesResult, SiftError> {
    let cs = scan;
    let po = invoke::call!(sift_agg_proj_sort_derived_oid, u32_ptr, p2u(cs))?;
    let (mut dp, mut dl, mut ss) = (0u64, 0u64, 0u64);
    let mut so = ptr::null_mut();
    let flags = inspect::scan_flags(cs);
    let cp = u2p(fd_get(cs, FD_CUSTOMSCAN_CUSTOM_PRIVATE));
    if (flags & 8) != 0 && !cp.is_null() {
        let scopes = u2p(list_ptr(cp.cast(), 0));
        for i in 0..list_length(scopes.cast()) as i64 {
            let sc = u2p(invoke::call!(
                sift_agg_scope_spec_unpack,
                ptr_ptr,
                list_ptr(scopes.cast(), i)
            )?);
            if !sc.is_null() {
                let soid = fd_get(sc, FD_SCOPESPEC_SUMMARY_OID);
                if soid != 0 {
                    so = pg_leaf::append_oid(so, soid)?;
                }
            }
        }
    }
    if (flags & 4) != 0 && !cp.is_null() {
        let sp = crate::ile::host_spec::spec_unpack_impl(cp.cast(), core::ptr::null_mut())?
            .cast::<c_void>();
        if !sp.is_null() {
            read_fields!(
                sp,
                p_ = FD_SIFTAGGSPEC_DERIVED_PREAGG,
                l_ = FD_SIFTAGGSPEC_DERIVED_LIST_PREAGG,
                rt = FD_SIFTAGGSPEC_ROUTE
            );
            dp = p_;
            dl = l_;
            ss = fd_get(u2p(rt), FD_SIFTAGGSCOPEROUTE_SUMMARY_OID);
            crate::plan::host::inlines::sift_agg_spec_free(sp)?;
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

pub fn c_collation(collation: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::host::inlines::sift_collate_is_c(
        collation,
    )?))
}

pub fn format_one_index(index_id: u64) -> Result<u64, SiftError> {
    let ap = pg_leaf::index_relation(index_id, 0)?;
    invoke::call!(sift_tbl_is_f1_oid, bool_u32, ap)
}

pub fn const_array_len(expr: *mut c_void) -> Result<u64, SiftError> {
    invoke::call!(sift_agg_const_array_len, u32_ptr, p2u(expr))
}

pub fn scannable(relid: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::keys_src::rel_scannable_impl(
        relid as u32,
    )?))
}

pub fn index_owned(index: *mut c_void) -> Result<u64, SiftError> {
    invoke::call!(sift_agg_index_owned, bool_ptr, p2u(index))
}

pub fn unforced_cost(cost: f64) -> Result<f64, SiftError> {
    Ok(f64::from_bits(invoke::call!(
        sift_agg_unforced,
        f64_f64,
        cost.to_bits()
    )?))
}

pub fn participants(workers: i64) -> Result<f64, SiftError> {
    Ok(f64::from_bits(invoke::call!(
        sift_agg_par_participants,
        f64_int,
        workers as u64
    )?))
}

pub fn scan_fraction(scan: *mut c_void) -> Result<f64, SiftError> {
    let cp = fd_get(scan, FD_CUSTOMSCAN_CUSTOM_PRIVATE);
    let sp = if cp != 0 {
        crate::ile::host_spec::spec_unpack_impl(cp as *mut _, core::ptr::null_mut())?
            .cast::<c_void>()
    } else {
        ptr::null_mut()
    };
    let mut f = -1.0f64;
    if !sp.is_null() {
        read_fields!(
            sp,
            rid = FD_SIFTAGGSPEC_RELID,
            it = FD_SIFTAGGSPEC_IS_TABLE,
            ext = FD_SIFTAGGSPEC_EXT
        );
        if ext != 0 {
            read_fields!(
                u2p(ext),
                un = FD_SIFTAGGEXT_UNNEST,
                gl = FD_SIFTAGGEXT_ELEM_GROUP_LEAF,
                img = FD_SIFTAGGEXT_ELEM_IMAGE
            );
            if un != 0 && (gl as i64) >= 0 && img == 0 {
                let vw = u2p(invoke::call!(
                    sift_agg_rel_card_view,
                    ptr_u32_bool,
                    rid,
                    u64::from(it != 0)
                )?);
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
        crate::plan::host::inlines::sift_agg_spec_free(sp)?;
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
    left: *mut c_void,
    right: *mut c_void,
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
    pub reason: *mut c_void,
    pub has_scan: u64,
    pub oid: u64,
    pub key_runs: i64,
    pub read_share: f64,
    pub input_rows: f64,
    pub granules: f64,
    pub key_share: f64,
}

pub fn read_estimate(plan: *mut c_void, rows: f64) -> Result<ReadEstimateResult, SiftError> {
    let p = plan;
    read_fields!(
        p,
        rt = FD_AGGPLAN_SPEC_ROUTE,
        rw = FD_AGGPLAN_ROUTE_WHY,
        sc = FD_AGGPLAN_SCAN,
        ix = FD_AGGPLAN_INDEX,
        rid = FD_AGGPLAN_RELID,
        kr = FD_AGGPLAN_SPEC_KEY_RUNS,
        ks = FD_AGGPLAN_SPEC_KEY_SHARE
    );
    let sv = if rt != 0 {
        fd_get(u2p(rt), FD_SIFTAGGSCOPEROUTE_SHARE)
    } else {
        (-1.0f64).to_bits()
    };
    let kp = f64::from_bits(invoke::call!(
        sift_agg_plan_read_share,
        f64_ptr_f64,
        p2u(p),
        rows.to_bits()
    )?);
    if rt != 0 {
        fd_set(u2p(rt), FD_SIFTAGGSCOPEROUTE_SHARE, sv);
    }
    let why = if rt != 0 {
        fd_get(u2p(rt), FD_SIFTAGGSCOPEROUTE_WHY)
    } else {
        rw
    };
    let oid = if ix != 0 {
        fd_get(u2p(ix), FD_INDEXOPTINFO_INDEXOID)
    } else {
        rid
    };
    let (riu, gr) = if sc != 0 {
        let [r_, g_] = fd_batch(
            u2p(sc),
            [
                FD_SIFTAGGAGGPRICE_ROWS_IN_UNITS,
                FD_SIFTAGGAGGPRICE_GRANULE_ROWS,
            ],
        );
        (f64::from_bits(r_), f64::from_bits(g_))
    } else {
        (0.0, 1.0)
    };
    Ok(ReadEstimateResult {
        reason: u2p(why),
        has_scan: u64::from(sc != 0),
        oid,
        key_runs: f64::from_bits(kr) as i64,
        read_share: kp,
        input_rows: riu,
        granules: gr,
        key_share: f64::from_bits(ks),
    })
}

pub fn aggregate_direction(aggref: *mut c_void) -> Result<i64, SiftError> {
    Ok(invoke::call!(sift_argext_aggref_dir, int_ptr, p2u(aggref))? as i64)
}

#[derive(Debug, Default)]
pub struct AggregateKindResult {
    pub matched: u64,
    pub kind: u64,
}

pub fn aggregate_kind(name: *mut c_void, type_id: u64) -> Result<AggregateKindResult, SiftError> {
    let mut k = 0u32;
    let matched = invoke::call!(
        sift_agg_ext_kind,
        bool_ptr_u32_ptr,
        p2u(name),
        type_id,
        p2u((&raw mut k).cast())
    )?;
    let kind = u64::from(k);
    Ok(AggregateKindResult { matched, kind })
}

pub fn set_call_kind(
    call: *mut c_void,
    separator: *mut c_void,
    kind: u64,
) -> Result<(), SiftError> {
    fd_set(call, FD_SIFTAGGCALL_KIND, kind);
    let sep = if fd_get(separator, FD_CONST_CONSTISNULL) != 0 {
        0
    } else {
        let ap = pg_leaf::packed_bytes(fd_get(separator, FD_CONST_CONSTVALUE))?;
        p2u(ap.packed)
    };
    fd_set(call, FD_SIFTAGGCALL_SEP, sep);
    Ok(())
}

#[derive(Debug, Default)]
pub struct TypeFeaturesResult {
    pub class: u64,
    pub flags: u64,
}

pub fn type_features(
    expr: Option<*mut c_void>,
    type_id: u64,
) -> Result<TypeFeaturesResult, SiftError> {
    let ty = type_id;
    let cls = crate::plan::host::inlines::sift_agg_class(ty);
    let dk = u64::from(sift_dkey_datum_type(ty as u32));
    let av = u64::from(crate::plan::host::inlines::sift_agg_arg_val_type(ty));
    let pa = if let Some(expr) = expr {
        invoke::call!(sift_agg_path_avg_needs_check, bool_ptr, p2u(expr))?
    } else {
        0
    };
    Ok(TypeFeaturesResult {
        class: cls,
        flags: dk | (av << 1) | (pa << 2),
    })
}

pub fn refused_at(plan: *mut c_void, expr: *mut c_void, reason: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::host::inlines::agg_refused_at(
        plan, reason, expr,
    )))
}

pub fn inheritors(relid: u64) -> Result<*mut c_void, SiftError> {
    let ap = pg_leaf::inheritors(relid, 1)?;
    Ok(ap)
}

pub fn flatten_join_vars(
    node: *mut c_void,
    relations: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let host = crate::plan::bridge::pt_bridge::PtRestHost::new(|_, _, _, _, _, _, _| Ok([0; 4]));
    Ok(u2p(sift_cost::plan_tail::shared_reduce::flatten_join_vars(
        &host,
        p2u(node),
        p2u(relations),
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
    let column = invoke::call!(agg_index_col, int_ptr_i16, p2u(index.cast()), attno as u64)? as i64;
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
    expr: *mut c_void,
    attno: i64,
) -> Result<HashedColumnResult, SiftError> {
    let ix = index;
    let ic = invoke::call!(agg_index_col, int_ptr_i16, p2u(ix.cast()), attno as u64)? as i64;
    let lf = if ic >= 0 {
        invoke::call!(sift_agg_card_leaf, int_ptr_int, p2u(ix.cast()), ic as u64)? as i64
    } else {
        -1
    };
    let [hyp, ioid] = fd_batch(
        ix.cast(),
        [FD_INDEXOPTINFO_HYPOTHETICAL, FD_INDEXOPTINFO_INDEXOID],
    );
    let vw = if hyp == 0 && lf >= 0 {
        u2p(invoke::call!(
            sift_agg_rel_card_view,
            ptr_u32_bool,
            ioid,
            0
        )?)
    } else {
        ptr::null_mut()
    };

    if !vw.is_null() {
        if let Some((fl, _, _, _, _, _, _)) = card_col_stats(vw, lf as u32 as u64)? {
            read_fields!(
                expr,
                cnl = FD_CONST_CONSTISNULL,
                cty = FD_CONST_CONSTTYPE,
                cv = FD_CONST_CONSTVALUE
            );
            if (fl & 512) != 0 && cnl == 0 && (cty == 25 || cty == 1043) {
                let dt = pg_leaf::packed_bytes(cv)?;
                let h = invoke::call!(sift_mstats_hash_bytes, u64_ptr_u32, p2u(dt.data), dt.len)?;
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

pub fn external_param(node: *mut c_void) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::ile::safety_pred::node_has_extern_param_impl(node)?,
    ))
}

#[derive(Debug, Default)]
pub struct JsonColumnResult {
    pub matched: u64,
    pub absent: u64,
    pub leaf: i64,
}

pub fn json_column(
    expr: *mut c_void,
    index: *mut sift_abi::HostIndexOptInfo,
    relid: u64,
) -> Result<JsonColumnResult, SiftError> {
    let e = expr;
    let ix = index;
    let is_not = pg_leaf::ast_is_not(e) != 0;
    let not_arg = if is_not {
        pg_leaf::ast_not_arg(e)
    } else {
        ptr::null_mut()
    };
    let ab = is_not && node_tags(not_arg, false).1 == 9;
    let inn = if ab { not_arg } else { e };
    let itag = node_tags(inn, false).1;
    let (mut dc, mut ky) = (ptr::null_mut(), ptr::null_mut());
    if itag == 9 {
        let [args, opno] = fd_batch(inn, [FD_OPEXPR_ARGS, FD_OPEXPR_OPNO]);
        if list_length(u2p(args).cast()) == 2 {
            let oa = pg_leaf::operator_info(opno)?;
            let a2 = u2p(list_ptr(u2p(args).cast(), 1));
            // F_JSONB_EXISTS == 4047
            if oa.function == 4047
                && node_tags(a2, false).1 == 7
                && read::const_isnull(a2 as u64) == 0
            {
                dc = pg_leaf::ast_strip_relabel(u2p(list_ptr(u2p(args).cast(), 0)));
                let ta = pg_leaf::text_cstring(read::const_value(a2 as u64))?;
                ky = ta;
            }
        }
    } else if itag == 11 {
        read_fields!(
            inn,
            air = FD_NULLTEST_ARGISROW,
            ntt = FD_NULLTEST_NULLTESTTYPE,
            arg = FD_NULLTEST_ARG
        );
        if air == 0 && ntt == 1 {
            let (mut v, mut k) = (ptr::null::<c_void>(), ptr::null::<core::ffi::c_char>());
            if invoke::call!(
                sift_agg_json_member,
                bool_ptr_bool_ptr_ptr,
                arg,
                1,
                p2u((&mut v as *mut *const c_void).cast()),
                p2u((&mut k as *mut *const core::ffi::c_char).cast())
            )? != 0
            {
                dc = pg_leaf::ast_strip_relabel(v.cast_mut());
                ky = k.cast_mut().cast();
            }
        }
    }
    let mut lf = -1i64;
    if !ky.is_null() && !ix.is_null() && !dc.is_null() && node_tags(dc, false).1 == 6 {
        read_fields!(
            dc,
            vn = FD_VAR_VARNO,
            vl = FD_VAR_VARLEVELSUP,
            vt = FD_VAR_VARTYPE,
            va = FD_VAR_VARATTNO
        );
        if vn == relid && vl == 0 && vt == 3802 {
            let cl = invoke::call!(agg_index_col, int_ptr_i16, p2u(ix.cast()), va)? as i64;
            if cl >= 0 {
                let ioid = fd_get(ix.cast(), FD_INDEXOPTINFO_INDEXOID);
                let ops = u2p(invoke::call!(
                    sift_store_ops_for_oid,
                    ptr_u32_bool,
                    ioid,
                    0
                )?);
                let features = inspect::features(ops);
                if (features.json & (1 << 14)) != 0 {
                    let ks = pg_leaf::make_string(ky, 1)?;
                    let kl = pg_leaf::list1(ks)?;
                    let ins = [ioid, 0, (cl + 1) as u64, p2u(kl)];
                    let mut ka = SiftApArgs::default();
                    ka.u[0] = 7;
                    ka.u[1] = 13;
                    ka.p[0] = ops;
                    ka.p[2] = ins.as_ptr().cast_mut().cast();
                    operations::scope_exec(&mut ka)?;
                    lf = ka.u[0] as i64;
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
    output: *mut c_void,
    preds: *mut c_void,
    values: *mut c_void,
    rest: *mut c_void,
    equalities: *mut c_void,
    offsets: *mut c_void,
    count: u64,
    length: u64,
) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    pack!(ap, p = [output, preds, values, rest, equalities, offsets]);
    pack!(ap, u[2] = [count, length]);
    let _ = op_d(4, 2, ap)?;
    Ok(())
}

pub fn rte_has_rls(
    root: *mut sift_abi::HostPlannerInfo,
    rte: *mut c_void,
) -> Result<u64, SiftError> {
    invoke::call!(agg_rte_has_rls, bool_ptr_ptr, p2u(root.cast()), p2u(rte))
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

pub fn relation_cardinality(relid: u64, is_table: u64) -> Result<*mut c_void, SiftError> {
    Ok(u2p(invoke::call!(
        sift_agg_rel_card_view,
        ptr_u32_bool,
        relid,
        u64::from(is_table != 0)
    )?))
}

fn unique_bound(rel: *mut sift_abi::HostRelOptInfo, rows: &mut u32) -> Result<u64, SiftError> {
    invoke::call!(
        sift_agg_rel_unique_in_bound,
        bool_ptr_ptr,
        p2u(rel.cast()),
        p2u(core::ptr::from_mut(rows).cast())
    )
}
