#![cfg(feature = "host-pg")]
use crate::guard;
use crate::hooks::sift_store_ops_may_own;
use crate::hooks::{sift_agg_spec_ext, sift_scope_journal_managed};
use crate::ile::dim_keys::{sift_agg_dim_keys_filter, sift_agg_dim_keys_plan};
use crate::ile::host_spec::sift_agg_ext_resolve;
use crate::ile::jsonb::sift_agg_fact_numeric_paths;
use crate::ile::lat_plan::sift_agg_lateral_adopt;
use crate::ile::safety_pred;
use crate::ile::util;
use crate::plan::abi::rewrite::{
    AGG_REFUSE_JSON_ORDER, AGG_REFUSE_JSONB, AGG_REFUSE_NONE, CAggPlan, CSiftAggRel,
    REWRITE_TAG_AGGREF as TAG_AGGREF, REWRITE_TAG_CONST as TAG_CONST, REWRITE_TAG_PHV as TAG_PHV,
    REWRITE_TAG_VAR as TAG_VAR, SIFT_AGG_ARM_SINGLE, SIFT_AGG_ARM_TOPN, SIFT_FUSE_PATHS_DONE,
    TAG_GROUPING_FUNC, agg_col_class, agg_refused_at, zero_spec,
};
use crate::plan::bridge::ast_helpers::base_type_oid;
use crate::plan::bridge::pg::{
    expr_kids, lappend_oid, list_copy_head, list_len, list_nth, list_to_vec, palloc, pg_equal,
    run_pg, tag_of,
};
use crate::plan::bridge::rewrite::u2p;
use crate::plan::consts::{
    AGG_REFUSE_KEY, AGG_REFUSE_NO_SOURCE, AGG_REFUSE_OTHER, AGG_REFUSE_WHERE,
};
use crate::plan::cte::cols_api;
use crate::plan::fuse::api::sift_agg_fuse_plan_paths;
use crate::plan::host::client::read;
use crate::plan::host::invoke;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::set;
use crate::plan::host::snapshot;
use crate::plan::pb::exports::{
    sift_agg_arm_used, sift_agg_const_key_groupings, sift_agg_const_keys_as_written,
    sift_agg_const_keys_output,
};
use crate::plan::pb::rules_cte::sift_agg_const_keys_number;
use crate::plan::qual::exports::sift_agg_json_type_clash;
use crate::plan::qual::filter::{compile_quals_impl, index_complete_impl};
use crate::plan::rewrites::path_build::{postgres_join_path_impl, spec_collect_params_impl};
pub use crate::plan::rewrites::plan_compile::*;
pub use crate::plan::rewrites::plan_compile::{
    compile_agg_native_impl, compile_sort_key_impl, plan_rel_impl,
};
pub use crate::plan::rewrites::plan_paths::*;
use crate::plan::s1::exports::{
    sift_vn_rewrite_aggs_opts, sift_vn_rewrite_target_opts, sift_vn_rewrite_tlist_opts,
};
use crate::plan::spill::ht::genkey_supported;
use crate::plan::star::plan::sift_agg_group_key_resno;
use crate::plan::tail::order_paths::free_spec_pub;
use crate::plan::tail::rows_out::{placeholder_key_impl, rows_window_aggs_impl};
use crate::plan::unnest::exists::inits::sift_agg_exists_adopt_inits;
use core::ffi::c_void;
use core::mem;
use core::ptr;
use sift_abi::PgList;
use sift_abi::agg::SAGG_C_DATUM;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggSpec, SIFT_AGG_MAX_KEYS};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_vec::cte_plan::plan::{compile_keys_finish, should_fuse_plan_paths};
fn compile_keys(p: *mut CAggPlan, group_exprs: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    unsafe {
        let ap = &mut *p;
        let parse = nodes::planner(ap.root.cast())[0] as usize as *mut sift_abi::PgNode;
        let q1 = nodes::grouping(parse);
        let sets = q1[1] != 0;
        let glen = list_len(group_exprs);
        ap.spec.key = palloc((glen * 2).max(1) as usize * mem::size_of::<CSiftAggCol>())?.cast();
        ap.key_bit = palloc(glen.max(1) as usize * 4)?.cast();
        for (idx, out_e) in list_to_vec(group_exprs.cast())?.into_iter().enumerate() {
            *ap.key_bit.add(idx) = -1;
            let is_nn_const = tag_of(out_e as usize as *mut sift_abi::PgNode) == TAG_CONST
                && ((nodes::constant(out_e as usize as *mut sift_abi::PgNode)[2] >> 32) & 1) == 0;
            if (is_nn_const && !sets)
                || affine_key(p, out_e)?
                || (!sets
                    && invoke::date_shift_key(
                        p.cast(),
                        out_e as usize as *mut sift_abi::PgNode,
                        group_exprs,
                    )? != 0)
            {
                continue;
            }
            ap.jexpr_order = invoke::int_ptr_int(
                sift_agg_group_key_resno as *mut sift_abi::PgNode,
                ap.root.cast(),
                idx as u64,
            )? as i64 as i32;
            let (ph_ok, e, unm) = placeholder_key_impl(p, out_e as usize as *mut sift_abi::PgNode)?;
            ap.unmatched_null = unm;
            let k_ptr = ap.spec.key.add(ap.spec.nkeys as usize);
            let ok = ph_ok
                && ((tag_of(e) == TAG_CONST && sets)
                    || ((ap.spec.nkeys as usize) < SIFT_AGG_MAX_KEYS
                        && compile_sort_key_impl(p, e, k_ptr)?
                        && (agg_col_class(&*k_ptr) != SAGG_C_DATUM
                            || genkey_supported(base_type_oid((*k_ptr).typid)?)?)));
            ap.unmatched_null = false;
            if !ok {
                return Ok(agg_refused_at(ap, AGG_REFUSE_KEY, e.cast()));
            }
            let bit = if tag_of(e) == TAG_CONST && sets {
                -2
            } else {
                let n = ap.spec.nkeys;
                ap.spec.nkeys += 1;
                n
            };
            *ap.key_bit.add(idx) = bit;
            if bit >= 0 {
                add_scan_var(p, out_e as usize as *mut sift_abi::PgNode)?;
            }
        }
        let nconst = invoke::int_ptr_int(
            sift_agg_const_keys_number as *mut sift_abi::PgNode,
            p.cast(),
            glen as u64,
        )? as i64 as i32;
        let (ok, cg) = compile_keys_finish(
            ap.spec.nkeys,
            nconst,
            q1[0] != 0,
            sets,
            !group_exprs.is_null(),
            SIFT_AGG_MAX_KEYS as i32,
        );
        if !ok {
            return Ok(agg_refused_at(ap, AGG_REFUSE_KEY, ptr::null_mut()));
        }
        ap.spec.constant_groups = cg;
        let nsets_in = list_len(q1[1] as usize as *mut sift_abi::PgNode);
        ap.spec.set_mask = palloc(nsets_in.max(1) as usize * 4)?.cast();
        for set in list_to_vec(q1[1] as usize as *mut PgList)? {
            let mut mask = 0u32;
            for r in list_to_vec(set as usize as *mut PgList)? {
                let k = key_index_of(p, r as u32)?;
                if k < 0 {
                    return Ok(agg_refused_at(ap, AGG_REFUSE_KEY, ptr::null_mut()));
                }
                mask |= 1u32 << k;
            }
            *ap.spec.set_mask.add(ap.spec.nsets as usize) = mask;
            ap.spec.nsets += 1;
        }
        Ok(true)
    }
}
pub fn index_owned_impl(ix: *mut sift_abi::HostIndexOptInfo) -> Result<bool, SiftError> {
    let i0 = nodes::index(ix.cast_const());
    let hyp = ((i0[1] >> 35) & 1) != 0;
    let ix_oid = i0[0] as u32;
    let relam = (i0[0] >> 32) as u32;
    Ok(!hyp
        && sift_store_ops_may_own(relam, false)
        && util::rel_owned_impl(ix_oid, false)?
        && invoke::bool_u32(
            sift_scope_journal_managed as *mut sift_abi::PgNode,
            u64::from(ix_oid),
        )? == 0)
}
pub fn index_usable_impl(ix: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    Ok(safety_pred::index_complete_impl(ix)? && index_owned_impl(ix.cast())?)
}
fn reads_outside_scan_tlist(
    e: *mut sift_abi::PgNode,
    p: *const CAggPlan,
) -> Result<bool, SiftError> {
    if e.is_null() || scan_tlist_has(p, e)? {
        return Ok(false);
    }
    let t = tag_of(e);
    if t == TAG_PHV {
        return reads_outside_scan_tlist(
            nodes::placeholder(e)[0] as usize as *mut sift_abi::PgNode,
            p,
        );
    }
    if t == TAG_VAR || t == TAG_AGGREF || t == TAG_GROUPING_FUNC {
        return Ok(true);
    }
    for k in expr_kids(e, false)? {
        if reads_outside_scan_tlist(k as usize as *mut sift_abi::PgNode, p)? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn outputs_as_written_impl(
    p: *const CAggPlan,
    having: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let ap = unsafe { &*p };
    let target = nodes::relation_target(ap.out.cast())[0] as usize as *mut sift_abi::PgNode;
    let t_exprs = read::target_exprs(target).cast::<c_void>();
    Ok(invoke::bool_ptr(
        sift_agg_const_keys_as_written as *mut sift_abi::PgNode,
        p.cast_mut().cast(),
    )? != 0
        && pg_equal(
            invoke::ptr_ptr_bool(
                sift_vn_rewrite_target_opts as *mut sift_abi::PgNode,
                target,
                u64::from(!ap.no_rewrite),
            )?,
            t_exprs.cast(),
        )?
        && (ap.no_rewrite
            || having.is_null()
            || pg_equal(
                invoke::ptr_ptr_bool(
                    sift_vn_rewrite_aggs_opts as *mut sift_abi::PgNode,
                    having,
                    1,
                )?,
                having,
            )?))
}
pub fn compile_head_impl(
    p: *mut CAggPlan,
    extra: *mut sift_abi::PgNode,
    group_exprs: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    unsafe {
        let ap = &mut *p;
        let parse = nodes::planner(ap.root.cast())[0] as usize as *mut sift_abi::PgNode;
        let tlen = list_len(read::query_target_list(parse).cast());
        let target = nodes::relation_target(ap.out.cast())[0] as usize as *mut sift_abi::PgNode;
        let exprs = invoke::ptr_ptr_bool(
            sift_vn_rewrite_target_opts as *mut sift_abi::PgNode,
            target,
            u64::from(!ap.no_rewrite),
        )?;
        let h_in = if !extra.is_null() {
            nodes::group_having(extra)[0]
        } else {
            ptr::null_mut::<sift_abi::PgNode>().cast()
        };
        let having = invoke::ptr_ptr_bool(
            sift_vn_rewrite_aggs_opts as *mut sift_abi::PgNode,
            h_in,
            u64::from(!ap.no_rewrite),
        )?;
        let ext = invoke::ptr_ptr(sift_agg_spec_ext as *mut sift_abi::PgNode, p.cast())?;
        let jmem = ap.spec.jmembers;
        ap.spec = zero_spec();
        ap.spec.relid = ap.relid;
        ap.spec.is_table = ap.is_table;
        ap.spec.ext = ext.cast();
        ap.spec.jmembers = jmem;
        ap.freg = u2p(invoke::new_registry()?);
        ap.cap_aggs = 0;
        ap.cap_funcs = 0;
        ap.scan_tlist = ptr::null_mut();
        ap.gen_vars = ptr::null_mut();
        ap.text_quals = ptr::null_mut();
        ap.text_queries = ptr::null_mut();
        ap.scan_lookup = ptr::null_mut();
        ap.text = ptr::null_mut();
        ap.why = AGG_REFUSE_NONE;
        ap.why_at = ptr::null_mut();
        ap.jexpr_order = 0;
        ap.jexpr_last_order = 0;
        ap.jexpr_unordered = false;
        ap.cuts = crate::plan::pb::misc_plan::export_slice_cuts(exprs, having)?.cast();
        let mut consts = ptr::null_mut::<sift_abi::PgNode>();
        if !compile_keys(p, group_exprs)?
            || invoke::bool_ptr_ptr(
                sift_agg_const_key_groupings as *mut sift_abi::PgNode,
                p.cast(),
                (&raw mut consts).cast(),
            )? == 0
            || !compile_aggs(p, consts.cast(), 0)?
            || !compile_aggs(p, exprs, tlen + 1)?
            || (!having.is_null() && !compile_aggs(p, having, tlen + 2)?)
        {
            return Ok(agg_refused_at(ap, AGG_REFUSE_OTHER, ptr::null_mut()));
        }
        for e in list_to_vec(exprs.cast())? {
            if reads_outside_scan_tlist(e as usize as *mut sift_abi::PgNode, p)? {
                return Ok(agg_refused_at(ap, AGG_REFUSE_KEY, u2p(e)));
            }
        }
        if !having.is_null() && reads_outside_scan_tlist(having, p)? {
            return Ok(agg_refused_at(ap, AGG_REFUSE_KEY, having.cast()));
        }
        if !ap.spec.ext.is_null() && (*ap.spec.ext).jexpr_row && ap.jexpr_unordered {
            return Ok(agg_refused_at(ap, AGG_REFUSE_KEY, ptr::null_mut()));
        }
        Ok(true)
    }
}
pub fn compile_on_impl(
    p: *mut CAggPlan,
    extra: *mut sift_abi::PgNode,
    group_exprs: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let ap = unsafe { &mut *p };
    ap.why = AGG_REFUSE_NONE;
    ap.why_at = ptr::null_mut();
    let ok = if !index_complete_impl(p)? {
        agg_refused_at(ap, AGG_REFUSE_NO_SOURCE, ptr::null_mut())
    } else if !compile_head_impl(p, extra, group_exprs)? {
        agg_refused_at(ap, AGG_REFUSE_OTHER, ptr::null_mut())
    } else {
        ap.spec.exact_numeric_paths = (invoke::ptr_ptr(
            sift_agg_fact_numeric_paths as *mut sift_abi::PgNode,
            p.cast(),
        )?)
        .cast();
        ap.numeric_fallback = if !ap.spec.exact_numeric_paths.is_null() {
            postgres_join_path_impl(p)?.cast()
        } else {
            ptr::null_mut()
        };
        if ap.numeric_fallback.is_null() {
            ap.spec.exact_numeric_paths = ptr::null_mut();
        }
        if !compile_quals_impl(p)? {
            agg_refused_at(ap, AGG_REFUSE_WHERE, ptr::null_mut())
        } else if invoke::bool_ptr(
            sift_agg_json_type_clash as *mut sift_abi::PgNode,
            (&raw const ap.spec).cast_mut().cast(),
        )? != 0
        {
            agg_refused_at(ap, AGG_REFUSE_JSONB, ptr::null_mut())
        } else if !crate::plan::order::jsonb::json_cast_order_ok_impl(p.cast())? {
            agg_refused_at(ap, AGG_REFUSE_JSON_ORDER, ptr::null_mut())
        } else {
            true
        }
    };
    if !ok {
        cols_api::single_refused_rs(p.cast())?;
    }
    Ok(ok)
}
pub unsafe extern "C" fn sift_rs_pl_rest_ds_has_var(p: *const CAggPlan, e: *const c_void) -> bool {
    unsafe { run_pg(false, || scan_tlist_has(p, e.cast_mut().cast())) }
}
pub unsafe extern "C" fn sift_rs_pl_rest_ds_add_var(p: *mut CAggPlan, e: *mut c_void) {
    unsafe { run_pg((), || add_scan_var(p, e.cast())) };
}
pub unsafe extern "C" fn sift_rs_pl_rest_plan_path(
    root: *mut sift_abi::HostPlannerInfo,
    _rel: *mut c_void,
    best: *mut c_void,
    tlist: *mut PgList,
    _clauses: *mut c_void,
    custom_plans: *mut PgList,
    out_plan: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let (ru, bu) = (root.cast::<c_void>(), best);
            let cs = crate::plan::host::pg::make_or_copy(22, ptr::null_mut())?;
            let b0 = nodes::path(bu.cast());
            let b2 = nodes::path_children(bu.cast());
            let spec_l = list_nth(b2[2] as usize as *mut sift_abi::PgNode, 0)?;
            let spec: *mut CSiftAggSpec =
                crate::ile::host_spec::spec_unpack_impl(spec_l, ptr::null_mut())?.cast();
            let sp = &mut *spec;
            let q_lvl = ((nodes::planner_global(ru.cast())[1] >> 8) & 0xFFFF_FFFF) as i32;
            let arm = if sp.rows {
                SIFT_AGG_ARM_TOPN
            } else {
                SIFT_AGG_ARM_SINGLE
            };
            let _ = invoke::void_int_ptr(
                sift_agg_arm_used as *mut sift_abi::PgNode,
                q_lvl as u64,
                arm.as_ptr().cast_mut().cast(),
            )?;
            let par_aware = ((b0[0] >> 16) & 1) != 0;
            let par_safe = ((b0[0] >> 17) & 1) != 0;
            let mut tl = invoke::ptr_ptr_bool(
                sift_vn_rewrite_tlist_opts as *mut sift_abi::PgNode,
                tlist.cast(),
                u64::from(!par_aware),
            )?;
            if sp.rows {
                tl = rows_window_aggs_impl(tl)?;
            }
            set::scan_flags(cs, b2[3], u64::from(par_safe));
            let mut cexprs = ptr::null_mut::<sift_abi::PgNode>();
            spec_collect_params_impl(spec, &mut *(&raw mut cexprs).cast())?;
            set::scan_exprs(cs, cexprs.cast());
            let mut cpriv = spec_l.cast::<c_void>();
            let p0 = nodes::planner(ru.cast());
            let p4 = nodes::planner_global(ru.cast());
            let parse = p0[0] as usize as *mut sift_abi::PgNode;
            if should_fuse_plan_paths(
                sp.may_raise,
                (sp.fuse_paths_flags & SIFT_FUSE_PATHS_DONE) != 0,
                p0[1] != 0,
                !read::query_set_operations(parse).is_null(),
                !read::query_cte_list(parse).is_null(),
                p4[2] != 0,
            ) {
                let _ = invoke::void_ptr(
                    sift_agg_fuse_plan_paths as *mut sift_abi::PgNode,
                    spec.cast(),
                )?;
                cpriv = crate::ile::host_spec::spec_pack_impl(spec)?.cast();
            }
            if !sp.ext.is_null() {
                let ndims = (*sp.ext).ndims;
                let dims = list_copy_head(b2[0] as usize as *mut sift_abi::PgNode, ndims)?;
                let _ = invoke::void_ptr_ptr(
                    sift_agg_exists_adopt_inits as *mut sift_abi::PgNode,
                    ru.cast(),
                    sp.ext.cast(),
                )?;
                let _ = invoke::void_ptr_ptr(
                    sift_agg_dim_keys_plan as *mut sift_abi::PgNode,
                    ru.cast(),
                    dims,
                )?;
                let _ = invoke::void_ptr_ptr(
                    sift_agg_ext_resolve as *mut sift_abi::PgNode,
                    sp.ext.cast(),
                    custom_plans.cast(),
                )?;
                let _ = invoke::void_ptr_ptr_ptr(
                    sift_agg_lateral_adopt as *mut sift_abi::PgNode,
                    ru.cast(),
                    dims,
                    custom_plans.cast(),
                )?;
                let _ = invoke::void_ptr_u32_ptr_ptr(
                    sift_agg_dim_keys_filter as *mut sift_abi::PgNode,
                    ru.cast(),
                    u64::from(sp.relid),
                    sp.ext.cast(),
                    custom_plans.cast(),
                )?;
                cpriv = crate::ile::host_spec::spec_pack_impl(spec)?.cast();
            }
            let scan_tlist = list_nth(b2[2] as usize as *mut sift_abi::PgNode, 1)?.cast::<c_void>();
            set::scan_output(cs, scan_tlist as usize as u64, (cpriv) as usize as u64);
            let methods = snapshot::plan_methods();
            set::scan_children(
                cs,
                custom_plans.cast(),
                if sp.rows {
                    methods.ordered.cast()
                } else {
                    methods.scan.cast()
                },
            );
            let mut qual = invoke::ptr_ptr_bool(
                sift_vn_rewrite_aggs_opts as *mut sift_abi::PgNode,
                list_nth(b2[2] as usize as *mut sift_abi::PgNode, 2)?.cast(),
                u64::from(!par_aware),
            )?;
            tl = invoke::ptr_ptr_ptr_ptr_ptr(
                sift_agg_const_keys_output as *mut sift_abi::PgNode,
                ru.cast(),
                tl,
                scan_tlist.cast(),
                (&raw mut qual).cast(),
            )?;
            set::plan_output(cs, tl, qual);
            let mut rel_oids = lappend_oid(p4[3], sp.relid)?;
            if sp.text_indexoid != 0 {
                rel_oids = lappend_oid(rel_oids, sp.text_indexoid)?;
            }
            let mut r = sp.route;
            while !r.is_null() {
                let ri = nodes::scope_route(r.cast());
                if ri[2] != 0 {
                    rel_oids = lappend_oid(rel_oids, ri[2] as u32)?;
                }
                r = (ri[0] as usize as *mut sift_abi::PgNode).cast();
            }
            for k in 0..sp.nparts as usize {
                rel_oids = lappend_oid(rel_oids, *sp.part_index.add(k))?;
            }
            set::relation_oids(ru.cast(), rel_oids);
            free_spec_pub(spec)?;
            if !out_plan.is_null() {
                *out_plan = cs.cast();
            }
            Ok(())
        };
        guard::run_ffi(err, _f)
    }
}
pub unsafe extern "C" fn sift_agg_plan_rel(p: *const CAggPlan) -> CSiftAggRel {
    unsafe {
        let z = CSiftAggRel::default();
        run_pg(z, || plan_rel_impl(p))
    }
}
pub unsafe extern "C" fn sift_agg_index_owned(ix: *const c_void) -> bool {
    unsafe { run_pg(false, || index_owned_impl(ix.cast_mut().cast())) }
}
pub unsafe extern "C" fn sift_agg_outputs_as_written(
    p: *const CAggPlan,
    having: *const c_void,
) -> bool {
    unsafe {
        run_pg(false, || {
            outputs_as_written_impl(p, having.cast_mut().cast())
        })
    }
}
pub unsafe extern "C" fn sift_agg_compile_head(
    p: *mut CAggPlan,
    extra: *mut c_void,
    group_exprs: *mut PgList,
) -> bool {
    unsafe {
        run_pg(false, || {
            compile_head_impl(p, extra.cast(), group_exprs.cast())
        })
    }
}
pub unsafe extern "C" fn sift_agg_compile_on(
    p: *mut CAggPlan,
    extra: *mut c_void,
    group_exprs: *mut PgList,
) -> bool {
    unsafe {
        run_pg(false, || {
            compile_on_impl(p, extra.cast(), group_exprs.cast())
        })
    }
}
pub unsafe extern "C" fn sift_agg_add_join_path(
    p: *mut CAggPlan,
    group_exprs: *mut PgList,
    having: *mut c_void,
    child_paths: *mut c_void,
    extra_startup: f64,
    extra_total: f64,
    pg_rows: f64,
) {
    unsafe {
        run_pg((), || {
            add_join_path_impl(
                p,
                group_exprs.cast(),
                having.cast(),
                child_paths.cast(),
                extra_startup,
                extra_total,
                pg_rows,
            )
        });
    }
}
pub unsafe extern "C" fn sift_agg_add_group_path(
    p: *mut CAggPlan,
    output_rel: *mut sift_abi::HostRelOptInfo,
    group_exprs: *mut PgList,
    having: *mut c_void,
) {
    unsafe {
        run_pg((), || {
            add_group_path_impl(p, output_rel.cast(), group_exprs.cast(), having.cast())
        });
    }
}
pub unsafe extern "C" fn sift_agg_group_methods() -> *const c_void {
    snapshot::plan_methods().group
}
pub unsafe extern "C" fn sift_agg_scan_paths(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    extra: *mut c_void,
    group_exprs: *mut PgList,
) {
    unsafe {
        run_pg((), || {
            scan_paths_impl(
                root.cast(),
                input_rel.cast(),
                output_rel.cast(),
                extra.cast(),
                group_exprs.cast(),
            )
        });
    }
}
pub unsafe fn sift_agg_upper_paths(
    root: *mut sift_abi::HostPlannerInfo,
    stage: u32,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    extra: *mut sift_abi::PgNode,
) {
    unsafe {
        run_pg((), || {
            upper_paths_impl(
                root.cast(),
                stage,
                input_rel.cast(),
                output_rel.cast(),
                extra,
            )
        });
    }
}
