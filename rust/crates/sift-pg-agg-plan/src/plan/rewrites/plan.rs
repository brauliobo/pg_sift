//! Rust implementation of core aggregate planning (`plan_core`), replacing
//! `src/host_pg/agg_plan_pl_plan.c`.

#![cfg(feature = "host-pg")]

use crate::plan::host::invoke;
use core::ffi::c_void;
use core::mem::MaybeUninit;
use core::ptr;

use crate::hooks::sift_store_ops_may_own;
use sift_abi::agg::SAGG_C_DATUM;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggSpec, SIFT_AGG_MAX_KEYS};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_vec::cte_plan::plan::compile_keys_finish;
use sift_vec::cte_plan::plan::should_fuse_plan_paths;

use crate::hooks::{sift_agg_spec_ext, sift_scope_journal_managed};
use crate::ile::dim_keys::{sift_agg_dim_keys_filter, sift_agg_dim_keys_plan};
use crate::ile::host_spec::sift_agg_ext_resolve;
use crate::ile::jsonb::sift_agg_fact_numeric_paths;
use crate::ile::lat_plan::sift_agg_lateral_adopt;
use crate::plan::abi::rewrite::{
    AGG_REFUSE_JSON_ORDER, AGG_REFUSE_JSONB, AGG_REFUSE_NONE, CAggPlan, CSiftAggRel,
    REWRITE_TAG_AGGREF as TAG_AGGREF, REWRITE_TAG_CONST as TAG_CONST, REWRITE_TAG_PHV as TAG_PHV,
    REWRITE_TAG_VAR as TAG_VAR, SIFT_AGG_ARM_SINGLE, SIFT_AGG_ARM_TOPN, SIFT_FUSE_PATHS_DONE,
    TAG_GROUPING_FUNC, agg_col_class, agg_refused_at, zero_spec,
};
use crate::plan::bridge::ast_helpers::base_type_oid;
use crate::plan::bridge::pg::expr_kids;
use crate::plan::bridge::pg::lappend_oid;
use crate::plan::bridge::pg::list_copy_head;
use crate::plan::bridge::pg::list_len;
use crate::plan::bridge::pg::list_nth;
use crate::plan::bridge::pg::list_to_vec;
use crate::plan::bridge::pg::palloc;
use crate::plan::bridge::pg::pg_equal;
use crate::plan::bridge::pg::run_pg;
use crate::plan::bridge::pg::tag_of;
use crate::plan::bridge::rewrite::p2u;
use crate::plan::bridge::rewrite::u2p;
use crate::plan::consts::{
    AGG_REFUSE_KEY, AGG_REFUSE_NO_SOURCE, AGG_REFUSE_OTHER, AGG_REFUSE_WHERE,
};
use crate::plan::fuse::api::sift_agg_fuse_plan_paths;
use crate::plan::host::rewrite::node_get;
use crate::plan::host::rewrite::node_set::node_set;
use crate::plan::order::jsonb::sift_agg_json_cast_order_ok;
use crate::plan::pb::exports::{
    sift_agg_arm_used, sift_agg_const_key_groupings, sift_agg_const_keys_as_written,
    sift_agg_const_keys_output, sift_agg_slice_cuts,
};
use crate::plan::pb::rules_cte::sift_agg_const_keys_number;
use crate::plan::qual::exports::sift_agg_json_type_clash;
use crate::plan::qual::filter::{compile_quals_impl, index_complete_impl};
use crate::plan::rewrites::path_build::postgres_join_path_impl;
use crate::plan::rewrites::path_build::spec_collect_params_impl;
pub use crate::plan::rewrites::plan_compile::compile_agg_native_impl;
pub use crate::plan::rewrites::plan_compile::compile_sort_key_impl;
pub use crate::plan::rewrites::plan_compile::plan_rel_impl;
use crate::plan::s1::exports::{
    sift_vn_rewrite_aggs_opts, sift_vn_rewrite_target_opts, sift_vn_rewrite_tlist_opts,
};
use crate::plan::spill::ht::genkey_supported;
use crate::plan::star::plan::sift_agg_group_key_resno;
use crate::plan::tail::order_paths::free_spec_pub;
use crate::plan::tail::rows_out::{placeholder_key_impl, rows_window_aggs_impl};
use crate::plan::unnest::exists::inits::sift_agg_exists_adopt_inits;

pub use crate::plan::rewrites::plan_compile::*;
pub use crate::plan::rewrites::plan_paths::*;

fn compile_keys(p: *mut CAggPlan, group_exprs: u64) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let ap = &mut *p;
        let parse = node_get(47, p2u(ap.root), 0)[0];
        let q1 = node_get(1, parse, 1);
        let sets = q1[1] != 0;
        let glen = list_len(group_exprs);
        ap.spec.key = u2p(palloc(
            (glen * 2).max(1) as usize * core::mem::size_of::<CSiftAggCol>(),
        )?);
        ap.key_bit = u2p(palloc(glen.max(1) as usize * 4)?);
        for (idx, out_e) in list_to_vec(group_exprs)?.into_iter().enumerate() {
            *ap.key_bit.add(idx) = -1;
            let is_nn_const =
                tag_of(out_e) == TAG_CONST && ((node_get(13, out_e, 0)[2] >> 32) & 1) == 0;
            if (is_nn_const && !sets)
                || affine_key(p, out_e)?
                || (!sets && invoke::date_shift_key(p2u(p), out_e, group_exprs)? != 0)
            {
                continue;
            }
            ap.jexpr_order = invoke::call!(
                sift_agg_group_key_resno,
                int_ptr_int,
                p2u(ap.root),
                idx as u64
            )? as i64 as i32;
            let (ph_ok, e, unm) = placeholder_key_impl(p, out_e)?;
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
                return Ok(agg_refused_at(ap, AGG_REFUSE_KEY, u2p(e)));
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
                add_scan_var(p, out_e)?;
            }
        }
        let nconst = invoke::call!(sift_agg_const_keys_number, int_ptr_int, p2u(p), glen as u64)?
            as i64 as i32;
        let (ok, cg) = compile_keys_finish(
            ap.spec.nkeys,
            nconst,
            q1[0] != 0,
            sets,
            group_exprs != 0,
            SIFT_AGG_MAX_KEYS as i32,
        );
        if !ok {
            return Ok(agg_refused_at(ap, AGG_REFUSE_KEY, ptr::null_mut()));
        }
        ap.spec.constant_groups = cg;
        let nsets_in = list_len(q1[1]);
        ap.spec.set_mask = u2p(palloc(nsets_in.max(1) as usize * 4)?);
        for set in list_to_vec(q1[1])? {
            let mut mask = 0u32;
            for r in list_to_vec(set)? {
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

pub fn index_owned_impl(ix: u64) -> Result<bool, SiftError> {
    let i0 = node_get(50, ix, 0);
    let hyp = ((i0[1] >> 35) & 1) != 0;
    let ix_oid = i0[0] as u32;
    let relam = (i0[0] >> 32) as u32;
    Ok(!hyp
        && sift_store_ops_may_own(relam, false)
        && crate::ile::util::rel_owned_impl(ix_oid, false)?
        && invoke::call!(sift_scope_journal_managed, bool_u32, u64::from(ix_oid))? == 0)
}

pub fn index_usable_impl(ix: u64) -> Result<bool, SiftError> {
    Ok(crate::ile::safety_pred::index_complete_impl(ix as *mut _)? && index_owned_impl(ix)?)
}

fn reads_outside_scan_tlist(e: u64, p: *const CAggPlan) -> Result<bool, SiftError> {
    if e == 0 || scan_tlist_has(p, e)? {
        return Ok(false);
    }
    let t = tag_of(e);
    if t == TAG_PHV {
        return reads_outside_scan_tlist(node_get(38, e, 0)[0], p);
    }
    if t == TAG_VAR || t == TAG_AGGREF || t == TAG_GROUPING_FUNC {
        return Ok(true);
    }
    for k in expr_kids(e, false)? {
        if reads_outside_scan_tlist(k, p)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn outputs_as_written_impl(p: *const CAggPlan, having: u64) -> Result<bool, SiftError> {
    // SAFETY: `p` is valid.
    let ap = unsafe { &*p };
    let target = node_get(48, p2u(ap.out), 2)[0];
    let t_exprs = node_get(51, target, 3)[0];
    Ok(
        invoke::call!(sift_agg_const_keys_as_written, bool_ptr, p2u(p))? != 0
            && pg_equal(
                invoke::call!(
                    sift_vn_rewrite_target_opts,
                    ptr_ptr_bool,
                    target,
                    u64::from(!ap.no_rewrite)
                )?,
                t_exprs,
            )?
            && (ap.no_rewrite
                || having == 0
                || pg_equal(
                    invoke::call!(sift_vn_rewrite_aggs_opts, ptr_ptr_bool, having, 1)?,
                    having,
                )?),
    )
}

pub fn compile_head_impl(
    p: *mut CAggPlan,
    extra: u64,
    group_exprs: u64,
) -> Result<bool, SiftError> {
    // SAFETY: `p` is valid.
    let ap = unsafe { &mut *p };
    let parse = node_get(47, p2u(ap.root), 0)[0];
    let tlen = list_len(node_get(1, parse, 0)[3]);
    let target = node_get(48, p2u(ap.out), 2)[0];
    let exprs = invoke::call!(
        sift_vn_rewrite_target_opts,
        ptr_ptr_bool,
        target,
        u64::from(!ap.no_rewrite)
    )?;
    let h_in = if extra != 0 {
        node_get(45, extra, 7)[0]
    } else {
        0
    };
    let having = invoke::call!(
        sift_vn_rewrite_aggs_opts,
        ptr_ptr_bool,
        h_in,
        u64::from(!ap.no_rewrite)
    )?;
    let ext = invoke::call!(sift_agg_spec_ext, ptr_ptr, p2u(p))?;
    let jmem = ap.spec.jmembers;
    ap.spec = zero_spec();
    ap.spec.relid = ap.relid;
    ap.spec.is_table = ap.is_table;
    ap.spec.ext = u2p(ext);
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
    ap.cuts = u2p(invoke::call!(
        sift_agg_slice_cuts,
        ptr_ptr_ptr,
        exprs,
        having
    )?);
    let mut consts = 0u64;
    if !compile_keys(p, group_exprs)?
        || invoke::call!(
            sift_agg_const_key_groupings,
            bool_ptr_ptr,
            p2u(p),
            p2u(&raw mut consts)
        )? == 0
        || !compile_aggs(p, consts, 0)?
        || !compile_aggs(p, exprs, tlen + 1)?
        || (having != 0 && !compile_aggs(p, having, tlen + 2)?)
    {
        return Ok(agg_refused_at(ap, AGG_REFUSE_OTHER, ptr::null_mut()));
    }
    for e in list_to_vec(exprs)? {
        if reads_outside_scan_tlist(e, p)? {
            return Ok(agg_refused_at(ap, AGG_REFUSE_KEY, u2p(e)));
        }
    }
    if having != 0 && reads_outside_scan_tlist(having, p)? {
        return Ok(agg_refused_at(ap, AGG_REFUSE_KEY, u2p(having)));
    }
    if !ap.spec.ext.is_null() && unsafe { (*ap.spec.ext).jexpr_row } && ap.jexpr_unordered {
        return Ok(agg_refused_at(ap, AGG_REFUSE_KEY, ptr::null_mut()));
    }
    Ok(true)
}

pub fn compile_on_impl(p: *mut CAggPlan, extra: u64, group_exprs: u64) -> Result<bool, SiftError> {
    // SAFETY: `p` is valid.
    let ap = unsafe { &mut *p };
    ap.why = AGG_REFUSE_NONE;
    ap.why_at = ptr::null_mut();
    let ok = if !index_complete_impl(p)? {
        agg_refused_at(ap, AGG_REFUSE_NO_SOURCE, ptr::null_mut())
    } else if !compile_head_impl(p, extra, group_exprs)? {
        agg_refused_at(ap, AGG_REFUSE_OTHER, ptr::null_mut())
    } else {
        ap.spec.exact_numeric_paths =
            u2p(invoke::call!(sift_agg_fact_numeric_paths, ptr_ptr, p2u(p))?);
        ap.numeric_fallback = if !ap.spec.exact_numeric_paths.is_null() {
            u2p(postgres_join_path_impl(p)?)
        } else {
            ptr::null_mut()
        };
        if ap.numeric_fallback.is_null() {
            ap.spec.exact_numeric_paths = ptr::null_mut();
        }
        if !compile_quals_impl(p)? {
            agg_refused_at(ap, AGG_REFUSE_WHERE, ptr::null_mut())
        } else if invoke::call!(sift_agg_json_type_clash, bool_ptr, p2u(&raw const ap.spec))? != 0 {
            agg_refused_at(ap, AGG_REFUSE_JSONB, ptr::null_mut())
        } else if invoke::call!(sift_agg_json_cast_order_ok, bool_ptr, p2u(p))? == 0 {
            agg_refused_at(ap, AGG_REFUSE_JSON_ORDER, ptr::null_mut())
        } else {
            true
        }
    };
    if !ok {
        crate::plan::cte::cols_api::single_refused_rs(p2u(p))?;
    }
    Ok(ok)
}

// ---- Exported C-ABI entrypoints ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pl_rest_ds_has_var(p: *const CAggPlan, e: *const c_void) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(false, || scan_tlist_has(p, p2u(e))) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pl_rest_ds_add_var(p: *mut CAggPlan, e: *mut c_void) {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg((), || add_scan_var(p, p2u(e))) };
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_pl_rest_plan_path(
    root: *mut sift_abi::HostPlannerInfo,
    _rel: *mut c_void,
    best: *mut c_void,
    tlist: *mut sift_abi::PgList,
    _clauses: *mut c_void,
    custom_plans: *mut sift_abi::PgList,
    out_plan: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            let (ru, bu) = (p2u(root), p2u(best));
            let cs = crate::plan::host::pg::make_or_copy(22, core::ptr::null_mut())? as u64;
            let b0 = node_get(51, bu, 0);
            let b2 = node_get(51, bu, 2);
            let spec_l = list_nth(b2[2], 0)?;
            let spec: *mut CSiftAggSpec =
                crate::ile::host_spec::spec_unpack_impl(spec_l as *mut _, core::ptr::null_mut())?
                    .cast();
            let sp = &mut *spec;
            let q_lvl = ((node_get(47, ru, 4)[1] >> 8) & 0xFFFF_FFFF) as i32;
            let arm = if sp.rows {
                SIFT_AGG_ARM_TOPN
            } else {
                SIFT_AGG_ARM_SINGLE
            };
            let _ = invoke::call!(
                sift_agg_arm_used,
                void_int_ptr,
                q_lvl as u64,
                p2u(arm.as_ptr())
            )?;
            let par_aware = ((b0[0] >> 16) & 1) != 0;
            let par_safe = ((b0[0] >> 17) & 1) != 0;
            let mut tl = invoke::call!(
                sift_vn_rewrite_tlist_opts,
                ptr_ptr_bool,
                p2u(tlist),
                u64::from(!par_aware)
            )?;
            if sp.rows {
                tl = rows_window_aggs_impl(tl)?;
            }
            node_set(23, cs, 15, b2[3], u64::from(par_safe));
            let mut cexprs = 0u64;
            spec_collect_params_impl(spec, &mut cexprs)?;
            node_set(23, cs, 16, cexprs, 0);
            let mut cpriv = spec_l;
            let p0 = node_get(47, ru, 0);
            let p4 = node_get(47, ru, 4);
            let parse = p0[0];
            if should_fuse_plan_paths(
                sp.may_raise,
                (sp.fuse_paths_flags & SIFT_FUSE_PATHS_DONE) != 0,
                p0[1] != 0,
                node_get(1, parse, 1)[3] != 0,
                node_get(1, parse, 3)[0] != 0,
                p4[2] != 0,
            ) {
                let _ = invoke::call!(sift_agg_fuse_plan_paths, void_ptr, p2u(spec))?;
                cpriv = crate::ile::host_spec::spec_pack_impl(spec)? as u64;
            }
            if !sp.ext.is_null() {
                let ndims = (*sp.ext).ndims;
                let dims = list_copy_head(b2[0], ndims)?;
                let _ = invoke::call!(sift_agg_exists_adopt_inits, void_ptr_ptr, ru, p2u(sp.ext))?;
                let _ = invoke::call!(sift_agg_dim_keys_plan, void_ptr_ptr, ru, dims)?;
                let _ = invoke::call!(
                    sift_agg_ext_resolve,
                    void_ptr_ptr,
                    p2u(sp.ext),
                    p2u(custom_plans)
                )?;
                let _ = invoke::call!(
                    sift_agg_lateral_adopt,
                    void_ptr_ptr_ptr,
                    ru,
                    dims,
                    p2u(custom_plans)
                )?;
                let _ = invoke::call!(
                    sift_agg_dim_keys_filter,
                    void_ptr_u32_ptr_ptr,
                    ru,
                    u64::from(sp.relid),
                    p2u(sp.ext),
                    p2u(custom_plans)
                )?;
                cpriv = crate::ile::host_spec::spec_pack_impl(spec)? as u64;
            }
            let scan_tlist = list_nth(b2[2], 1)?;
            node_set(23, cs, 13, scan_tlist, cpriv);
            let methods = node_get(55, 0, 4);
            node_set(
                23,
                cs,
                14,
                p2u(custom_plans),
                if sp.rows { methods[2] } else { methods[1] },
            );
            let mut qual = invoke::call!(
                sift_vn_rewrite_aggs_opts,
                ptr_ptr_bool,
                list_nth(b2[2], 2)?,
                u64::from(!par_aware)
            )?;
            tl = invoke::call!(
                sift_agg_const_keys_output,
                ptr_ptr_ptr_ptr_ptr,
                ru,
                tl,
                scan_tlist,
                p2u(&raw mut qual)
            )?;
            node_set(23, cs, 12, tl, qual);
            let mut rel_oids = lappend_oid(p4[3], sp.relid)?;
            if sp.text_indexoid != 0 {
                rel_oids = lappend_oid(rel_oids, sp.text_indexoid)?;
            }
            let mut r = p2u(sp.route);
            while r != 0 {
                let ri = node_get(54, r, 5);
                if ri[2] != 0 {
                    rel_oids = lappend_oid(rel_oids, ri[2] as u32)?;
                }
                r = ri[0];
            }
            for k in 0..sp.nparts as usize {
                rel_oids = lappend_oid(rel_oids, *sp.part_index.add(k))?;
            }
            node_set(23, ru, 10, rel_oids, 0);
            free_spec_pub(spec)?;
            if !out_plan.is_null() {
                *out_plan = u2p(cs);
            }
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_rel(p: *const CAggPlan) -> CSiftAggRel {
    let z: CSiftAggRel = unsafe { MaybeUninit::zeroed().assume_init() };
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(z, || plan_rel_impl(p)) }
}

pub unsafe fn sift_agg_compile_agg_native(p: *mut CAggPlan, agg: *mut c_void) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(false, || compile_agg_native_impl(p, p2u(agg))) }
}

pub unsafe fn sift_agg_compile_sort_key(
    p: *mut CAggPlan,
    e: *mut c_void,
    k: *mut CSiftAggCol,
) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(false, || compile_sort_key_impl(p, p2u(e), k)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_index_owned(ix: *const c_void) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(false, || index_owned_impl(p2u(ix))) }
}

pub unsafe fn sift_agg_index_usable(ix: *const c_void) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(false, || index_usable_impl(p2u(ix))) }
}

pub unsafe extern "C" fn sift_agg_outputs_as_written(
    p: *const CAggPlan,
    having: *const c_void,
) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(false, || outputs_as_written_impl(p, p2u(having))) }
}

pub unsafe extern "C" fn sift_agg_compile_head(
    p: *mut CAggPlan,
    extra: *mut c_void,
    group_exprs: *mut sift_abi::PgList,
) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(false, || compile_head_impl(p, p2u(extra), p2u(group_exprs))) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_compile_on(
    p: *mut CAggPlan,
    extra: *mut c_void,
    group_exprs: *mut sift_abi::PgList,
) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(false, || compile_on_impl(p, p2u(extra), p2u(group_exprs))) }
}

pub unsafe extern "C" fn sift_agg_add_join_path(
    p: *mut CAggPlan,
    group_exprs: *mut sift_abi::PgList,
    having: *mut c_void,
    child_paths: *mut c_void,
    extra_startup: f64,
    extra_total: f64,
    pg_rows: f64,
) {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg((), || {
            add_join_path_impl(
                p,
                p2u(group_exprs),
                p2u(having),
                p2u(child_paths),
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
    group_exprs: *mut sift_abi::PgList,
    having: *mut c_void,
) {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg((), || {
            add_group_path_impl(p, p2u(output_rel), p2u(group_exprs), p2u(having))
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_methods() -> *const c_void {
    u2p(node_get(55, 0, 4)[0])
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scan_paths(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    extra: *mut c_void,
    group_exprs: *mut sift_abi::PgList,
) {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg((), || {
            scan_paths_impl(
                p2u(root),
                p2u(input_rel),
                p2u(output_rel),
                p2u(extra),
                p2u(group_exprs),
            )
        });
    }
}

pub unsafe extern "C" fn sift_agg_upper_paths(
    root: *mut sift_abi::HostPlannerInfo,
    stage: u32,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    extra: *mut c_void,
) {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg((), || {
            upper_paths_impl(
                p2u(root),
                stage,
                p2u(input_rel),
                p2u(output_rel),
                p2u(extra),
            )
        });
    }
}
