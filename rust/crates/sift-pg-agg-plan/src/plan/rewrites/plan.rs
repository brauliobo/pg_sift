#![cfg(feature = "host-pg")]
use crate::guard;
use crate::hooks::sift_scope_journal_managed;
use crate::hooks::sift_store_ops_may_own;
use crate::ile::dim_keys::{dim_keys_filter_impl, sift_agg_dim_keys_plan};
use crate::ile::host_spec::sift_agg_ext_resolve;
use crate::ile::jsonb::sift_agg_fact_numeric_paths;
use crate::ile::lat_plan::sift_agg_lateral_adopt;
use crate::ile::{safety, util};
use crate::plan::abi::rewrite::{
    AGG_REFUSE_JSON_ORDER, AGG_REFUSE_JSONB, AGG_REFUSE_NONE, CAggPlan, CSiftAggRel, REWRITE_TAG_AGGREF as TAG_AGGREF,
    REWRITE_TAG_CONST as TAG_CONST, REWRITE_TAG_PHV as TAG_PHV, REWRITE_TAG_VAR as TAG_VAR, SIFT_AGG_ARM_SINGLE,
    SIFT_AGG_ARM_TOPN, SIFT_FUSE_PATHS_DONE, TAG_GROUPING_FUNC, agg_col_class, agg_refused_at, zero_spec,
};
use crate::plan::bridge::ast_helpers::base_type_oid;
use crate::plan::bridge::pg::{
    expr_kids, lappend_oid, list_copy_head, list_first, list_len, list_nth, palloc, pg_equal, run_pg, tag_of,
};
use crate::plan::bridge::rewrite::u2p;
use crate::plan::consts::{AGG_REFUSE_KEY, AGG_REFUSE_NO_SOURCE, AGG_REFUSE_OTHER, AGG_REFUSE_WHERE};
use crate::plan::cte::cols_api;
use crate::plan::fuse::api::fuse_plan_paths;
use crate::plan::host::client::read;
use crate::plan::host::rewrite::set;
use crate::plan::host::snapshot;
use crate::plan::host::{invoke, rewrite as nodes};
use crate::plan::join::search::exports::agg_spec_ext;
use crate::plan::pb::exports::{
    sift_agg_const_key_groupings, sift_agg_const_keys_as_written, sift_agg_const_keys_output,
};
use crate::plan::pb::rules_cte::const_keys_number;
use crate::plan::qual::filter::{compile_quals_impl, index_complete_impl};
use crate::plan::rewrites::path_build::{postgres_join_path_impl, spec_collect_params_impl};
pub use crate::plan::rewrites::plan_compile::*;
pub use crate::plan::rewrites::plan_compile::{compile_agg_native_impl, compile_sort_key_impl, plan_rel_impl};
pub use crate::plan::rewrites::plan_paths::*;
use crate::plan::s1::exports::sift_vn_rewrite_target_opts;
use crate::plan::spill::ht::genkey_supported;
use crate::plan::star::payload::group_key_resno;
use crate::plan::tail::order_paths::OwnedAggSpec;
use crate::plan::tail::rows_out::{placeholder_key_impl, rows_window_aggs_impl};
use crate::plan::unnest::exists::inits::exists_adopt_inits_impl;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgList;
use sift_abi::agg::SAGG_C_DATUM;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::SIFT_AGG_MAX_KEYS;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::{McxtOps, pg_try_call};
use sift_pg_sys::pg as sys;
use sift_vec::cte_plan::plan::{compile_keys_finish, should_fuse_plan_paths};
fn compile_keys(ap: &mut CAggPlan, group_exprs: PgListRef<'_, sys::Node>) -> Result<bool, SiftError> {
    unsafe {
        let ge_raw = group_exprs.as_ptr().cast::<sift_abi::PgNode>();
        let parse = crate::pg::node_ptr(nodes::planner(ap.root.cast())[0]);
        let q1 = nodes::grouping(parse);
        let sets = q1[1] != 0;
        let glen = group_exprs.len() as i32;
        let planner = sift_pg_base::pg::McxtRef::from_raw(ptr::null_mut());
        ap.key_bit = palloc(glen.max(1) as usize * 4)?.cast();
        for (idx, out_r) in group_exprs.iter().flatten().enumerate() {
            let out_e = out_r.as_ptr().cast::<sift_abi::PgNode>();
            *ap.key_bit.add(idx) = -1;
            let is_nn_const = tag_of(out_e) == TAG_CONST && ((nodes::constant(out_e)[2] >> 32) & 1) == 0;
            if (is_nn_const && !sets)
                || affine_key(ap, out_e as usize as u64)?
                || (!sets && invoke::date_shift_key(ptr::from_mut(ap).cast(), out_e, ge_raw)? != 0)
            {
                continue;
            }
            ap.jexpr_order = group_key_resno(ap.root.cast(), idx)?;
            let (ph_ok, e, unm) = placeholder_key_impl(Some(ap), out_e)?;
            ap.unmatched_null = unm;
            let mut key = CSiftAggCol::default();
            let ok = ph_ok
                && ((tag_of(e) == TAG_CONST && sets)
                    || (ap.spec.keys.len() < SIFT_AGG_MAX_KEYS
                        && PgRef::from_raw(e.cast())
                            .is_some_and(|er| compile_sort_key_impl(ap, er, &mut key).unwrap_or(false))
                        && (agg_col_class(&key) != SAGG_C_DATUM || genkey_supported(base_type_oid(key.typid)?)?)));
            ap.unmatched_null = false;
            if !ok {
                return Ok(agg_refused_at(ap, AGG_REFUSE_KEY, e.cast()));
            }
            let bit = if tag_of(e) == TAG_CONST && sets {
                -2
            } else {
                let n = ap.spec.keys.count();
                ap.spec.keys.push(planner, key)?;
                n
            };
            *ap.key_bit.add(idx) = bit;
            if bit >= 0 {
                if let Some(or) = PgRef::from_raw(out_e.cast()) {
                    add_scan_var(ap, or)?;
                }
            }
        }
        let nconst = const_keys_number(ptr::from_mut(ap).cast(), glen);
        let (ok, cg) = compile_keys_finish(
            ap.spec.keys.count(),
            nconst,
            q1[0] != 0,
            sets,
            !group_exprs.is_empty(),
            SIFT_AGG_MAX_KEYS as i32,
        );
        if !ok {
            return Ok(agg_refused_at(ap, AGG_REFUSE_KEY, ptr::null_mut()));
        }
        ap.spec.constant_groups = cg;
        let gsets_iter = sift_pg_base::pg::ast::list_iter_ptr::<PgList>(crate::pg::u64_const::<PgList>(q1[1]).cast());
        let mut masks = Vec::with_capacity(gsets_iter.len());
        for set in gsets_iter {
            let mut mask = 0u32;
            for r in sift_pg_base::pg::ast::list_iter_int(set.cast()) {
                let k = key_index_of(ap, r as u32)?;
                if k < 0 {
                    return Ok(agg_refused_at(ap, AGG_REFUSE_KEY, ptr::null_mut()));
                }
                mask |= 1u32 << k;
            }
            masks.push(mask);
        }
        ap.spec.sets = sift_pg_base::abi::counted::CountedArray::from_slice(
            sift_pg_base::pg::McxtRef::from_raw(ptr::null_mut()).alloc_slice(&masks)?,
        )?;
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
        && !unsafe { pg_try_call(|| sift_scope_journal_managed(ix_oid)) }?)
}
pub fn index_usable_impl(ix: PgRef<'_, sys::Node>) -> Result<bool, SiftError> {
    Ok(safety::index_complete_impl(ix.as_ptr().cast())? && index_owned_impl(ix.as_ptr().cast())?)
}
fn reads_outside_scan_tlist(e_r: Option<PgRef<'_, sys::Node>>, ap: &CAggPlan) -> Result<bool, SiftError> {
    let Some(e_r) = e_r else {
        return Ok(false);
    };
    if scan_tlist_has(ap, e_r)? {
        return Ok(false);
    }
    let e: *mut sift_abi::PgNode = e_r.as_ptr().cast();
    let t = tag_of(e);
    unsafe {
        if t == TAG_PHV {
            let ph = crate::pg::node_ptr(nodes::placeholder(e)[0]);
            return reads_outside_scan_tlist(PgRef::from_raw(ph.cast()), ap);
        }
        if t == TAG_VAR || t == TAG_AGGREF || t == TAG_GROUPING_FUNC {
            return Ok(true);
        }
        for k in expr_kids(e, false)? {
            if reads_outside_scan_tlist(PgRef::from_raw(k.cast()), ap)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
pub fn outputs_as_written_impl(ap: &CAggPlan, having: Option<PgRef<'_, sys::Node>>) -> Result<bool, SiftError> {
    let target = crate::pg::node_ptr(nodes::relation_target(ap.out.cast())[0]);
    let t_exprs = read::target_exprs(target).cast::<c_void>();
    let having_ok = match having {
        None => true,
        Some(h) if !ap.no_rewrite => {
            let hp: *mut sift_abi::PgNode = h.as_ptr().cast();
            pg_equal(crate::plan::expr::compile::vn_rewrite_aggs_opts_impl(hp, true)?, hp)?
        }
        Some(_) => true,
    };
    Ok(unsafe { sift_agg_const_keys_as_written(ptr::from_ref(ap).cast_mut().cast()) }.map(u64::from)? != 0
        && pg_equal(sift_vn_rewrite_target_opts(target.cast(), !ap.no_rewrite)?, t_exprs.cast())?
        && having_ok)
}
pub fn compile_head_impl(
    ap: &mut CAggPlan,
    extra: Option<PgRef<'_, sys::Node>>,
    group_exprs: PgListRef<'_, sys::Node>,
) -> Result<bool, SiftError> {
    unsafe {
        let parse = crate::pg::node_ptr(nodes::planner(ap.root.cast())[0]);
        let tlen = list_len(read::query_target_list(parse).cast());
        let target = crate::pg::node_ptr(nodes::relation_target(ap.out.cast())[0]);
        let exprs = crate::plan::expr::compile::vn_rewrite_target_opts_impl(target, !ap.no_rewrite)?;
        let h_in = extra.map_or(ptr::null_mut(), |ex| nodes::group_having(ex.as_ptr().cast())[0]);
        let having = if h_in.is_null() {
            ptr::null_mut()
        } else {
            crate::plan::expr::compile::vn_rewrite_aggs_opts_impl(h_in, !ap.no_rewrite)?
        };
        let ext = agg_spec_ext(ap)?;
        let jmem = ap.spec.jmembers;
        ap.spec = zero_spec();
        ap.spec.relid = ap.relid;
        ap.spec.is_table = ap.is_table;
        ap.spec.ext = ext.cast();
        ap.spec.jmembers = jmem;
        ap.freg = u2p(invoke::new_registry()?);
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
        let ok_aggs = compile_keys(ap, group_exprs)?
            && sift_agg_const_key_groupings(ptr::from_mut(ap).cast(), (&raw mut consts).cast()).map(u64::from)? != 0
            && PgRef::from_raw(consts.cast()).map_or(Ok(true), |cr| compile_aggs(ap, cr, 0))?
            && PgRef::from_raw(exprs.cast()).map_or(Ok(true), |er| compile_aggs(ap, er, tlen + 1))?
            && PgRef::from_raw(having.cast()).map_or(Ok(true), |hr| compile_aggs(ap, hr, tlen + 2))?;
        if !ok_aggs {
            return Ok(agg_refused_at(ap, AGG_REFUSE_OTHER, ptr::null_mut()));
        }
        for e in PgListRef::<sys::Node>::from_raw(exprs.cast()).iter().flatten() {
            if reads_outside_scan_tlist(Some(e), ap)? {
                return Ok(agg_refused_at(ap, AGG_REFUSE_KEY, e.as_ptr().cast()));
            }
        }
        if !having.is_null() && reads_outside_scan_tlist(PgRef::from_raw(having.cast()), ap)? {
            return Ok(agg_refused_at(ap, AGG_REFUSE_KEY, having.cast()));
        }
        if !ap.spec.ext.is_null() && (*ap.spec.ext).jexpr_row && ap.jexpr_unordered {
            return Ok(agg_refused_at(ap, AGG_REFUSE_KEY, ptr::null_mut()));
        }
        Ok(true)
    }
}
pub fn compile_on_impl(
    ap: &mut CAggPlan,
    extra: Option<PgRef<'_, sys::Node>>,
    group_exprs: PgListRef<'_, sys::Node>,
) -> Result<bool, SiftError> {
    ap.why = AGG_REFUSE_NONE;
    ap.why_at = ptr::null_mut();
    let ok = if !index_complete_impl(ap)? {
        agg_refused_at(ap, AGG_REFUSE_NO_SOURCE, ptr::null_mut())
    } else if !compile_head_impl(ap, extra, group_exprs)? {
        agg_refused_at(ap, AGG_REFUSE_OTHER, ptr::null_mut())
    } else {
        ap.spec.exact_numeric_paths = (unsafe { sift_agg_fact_numeric_paths(ptr::from_mut(ap).cast()) }
            .map(|p| p.cast::<sift_abi::PgNode>())?)
        .cast();
        ap.numeric_fallback =
            if !ap.spec.exact_numeric_paths.is_null() { postgres_join_path_impl(ap)?.cast() } else { ptr::null_mut() };
        if ap.numeric_fallback.is_null() {
            ap.spec.exact_numeric_paths = ptr::null_mut();
        }
        if !compile_quals_impl(ap)? {
            agg_refused_at(ap, AGG_REFUSE_WHERE, ptr::null_mut())
        } else if crate::plan::qual::jsonb::eval::json_type_clash(&ap.spec)? {
            agg_refused_at(ap, AGG_REFUSE_JSONB, ptr::null_mut())
        } else if !unsafe { crate::plan::order::jsonb::json_cast_order_ok_impl(ap) }? {
            agg_refused_at(ap, AGG_REFUSE_JSON_ORDER, ptr::null_mut())
        } else {
            true
        }
    };
    if !ok {
        cols_api::single_refused_rs(ptr::from_mut(ap).cast())?;
    }
    Ok(ok)
}
pub unsafe extern "C" fn sift_rs_pl_rest_ds_has_var(p: *const CAggPlan, e: *const c_void) -> bool {
    unsafe {
        match (p.as_ref(), PgRef::from_raw(e.cast())) {
            (Some(ap), Some(er)) => run_pg(false, || scan_tlist_has(ap, er)),
            _ => false,
        }
    }
}
pub unsafe extern "C" fn sift_rs_pl_rest_ds_add_var(p: *mut CAggPlan, e: *mut c_void) {
    unsafe {
        if let (Some(ap), Some(er)) = (p.as_mut(), PgRef::from_raw(e.cast())) {
            run_pg((), || add_scan_var(ap, er));
        }
    }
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
            let spec_l = list_first(crate::pg::node_ptr(b2[2]))?;
            let Some(mut sp) = OwnedAggSpec::unpack(spec_l)? else {
                return Err(SiftError::invariant("null unpacked agg spec"));
            };
            let spec = sp.as_mut_ptr();
            let q_lvl = ((nodes::planner_global(ru.cast())[1] >> 8) & 0xFFFF_FFFF) as i32;
            let arm = if sp.rows { SIFT_AGG_ARM_TOPN } else { SIFT_AGG_ARM_SINGLE };
            crate::plan::pb::refuse::export_arm_used(arm.as_ptr().cast_mut().cast(), q_lvl as i32)?;
            let par_aware = ((b0[0] >> 16) & 1) != 0;
            let par_safe = ((b0[0] >> 17) & 1) != 0;
            let mut tl = crate::plan::expr::compile::vn_rewrite_tlist_opts_impl(tlist, !par_aware)?;
            if sp.rows {
                tl = rows_window_aggs_impl(tl)?;
            }
            set::scan_flags(cs, b2[3], u64::from(par_safe));
            let mut cexprs = ptr::null_mut::<sift_abi::PgNode>();
            spec_collect_params_impl(&*spec, &mut |v| {
                cexprs = crate::plan::bridge::pg::lappend(cexprs.cast(), v.as_ptr() as u64)?.cast();
                Ok(())
            })?;
            set::scan_exprs(cs, cexprs.cast());
            let mut cpriv = spec_l.cast::<c_void>();
            let p0 = nodes::planner(ru.cast());
            let p4 = nodes::planner_global(ru.cast());
            let parse = crate::pg::node_ptr(p0[0]);
            if should_fuse_plan_paths(
                sp.may_raise,
                (sp.fuse_paths_flags & SIFT_FUSE_PATHS_DONE) != 0,
                p0[1] != 0,
                !read::query_set_operations(parse).is_null(),
                !read::query_cte_list(parse).is_null(),
                p4[2] != 0,
            ) {
                fuse_plan_paths(&mut sp)?;
                cpriv = crate::ile::host_spec::spec_pack_impl(spec)?.cast();
            }
            if !sp.ext.is_null() {
                let ndims = (*sp.ext).ndims;
                let dims = list_copy_head(crate::pg::node_ptr(b2[0]), ndims)?;
                exists_adopt_inits_impl(ru.cast(), sp.ext.cast())?;
                let _ = sift_agg_dim_keys_plan((ru).cast(), (dims).cast_const().cast())?;
                let _ = sift_agg_ext_resolve((sp.ext).cast(), (custom_plans).cast_const().cast())?;
                let _ = sift_agg_lateral_adopt(
                    (ru).cast(),
                    (dims).cast_const().cast(),
                    (custom_plans).cast_const().cast(),
                )?;
                dim_keys_filter_impl(ru.cast(), sp.relid, sp.ext.cast(), custom_plans.cast())?;
                cpriv = crate::ile::host_spec::spec_pack_impl(spec)?.cast();
            }
            let scan_tlist = list_nth(crate::pg::node_ptr(b2[2]), 1)?.cast::<c_void>();
            set::scan_output(cs, scan_tlist as usize as u64, (cpriv) as usize as u64);
            let methods = snapshot::plan_methods();
            set::scan_children(
                cs,
                custom_plans.cast(),
                if sp.rows { methods.ordered.cast() } else { methods.scan.cast() },
            );
            let mut qual = crate::plan::expr::compile::vn_rewrite_aggs_opts_impl(
                list_nth(crate::pg::node_ptr(b2[2]), 2)?.cast(),
                !par_aware,
            )?;
            tl = sift_agg_const_keys_output(ru.cast(), (tl).cast(), scan_tlist.cast(), (&raw mut qual).cast())
                .map(|p| p.cast::<sift_abi::PgNode>())?;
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
                r = crate::pg::node_ptr(ri[0]).cast();
            }
            for part in sp.parts.iter() {
                rel_oids = lappend_oid(rel_oids, part.relid)?;
            }
            set::relation_oids(ru.cast(), rel_oids);
            sp.free()?;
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
        p.as_ref().map_or(z, |ap| run_pg(z, || plan_rel_impl(ap)))
    }
}
pub unsafe extern "C" fn sift_agg_index_owned(ix: *const c_void) -> bool {
    unsafe { run_pg(false, || index_owned_impl(ix as *mut _)) }
}
pub unsafe fn sift_agg_compile_on(p: *mut CAggPlan, extra: *mut c_void, group_exprs: *mut PgList) -> bool {
    unsafe {
        p.as_mut().is_some_and(|ap| {
            run_pg(false, || {
                compile_on_impl(ap, PgRef::from_raw(extra.cast()), PgListRef::from_raw(group_exprs.cast()))
            })
        })
    }
}
pub unsafe extern "C" fn sift_agg_group_methods() -> *const c_void {
    snapshot::plan_methods().group
}
pub unsafe fn sift_agg_scan_paths(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    extra: *mut c_void,
    group_exprs: *mut PgList,
) {
    unsafe {
        if let (Some(r), Some(i), Some(o)) =
            (PgRef::from_raw(root.cast()), PgRef::from_raw(input_rel.cast()), PgRef::from_raw(output_rel.cast()))
        {
            run_pg((), || {
                scan_paths_impl(r, i, o, PgRef::from_raw(extra.cast()), PgListRef::from_raw(group_exprs.cast()))
            });
        }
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
        if let (Some(r), Some(i), Some(o)) =
            (PgRef::from_raw(root.cast()), PgRef::from_raw(input_rel.cast()), PgRef::from_raw(output_rel.cast()))
        {
            run_pg((), || upper_paths_impl(r, stage, i, o, PgRef::from_raw(extra.cast())));
        }
    }
}
