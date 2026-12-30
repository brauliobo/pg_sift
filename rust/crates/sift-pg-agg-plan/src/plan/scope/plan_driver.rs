use crate::guard::{opt_slice, opt_slice_mut};
use crate::plan::abi::scope::{
    CScopeDimJoin, CScopeLookupJoin, CScopePlan, CScopeSpec, CSiftScopeOpsPrefix, CSiftScopeSemi,
    pg_regrow_array,
};
use crate::plan::consts::AGG_REFUSE_SCOPE;
use crate::plan::cte::exports::sift_cte_join_needs_deferred_fence;
use crate::plan::pb::refuse;
use crate::plan::rewrites::partition::{sift_agg_live_leaves, sift_agg_partitioned_rel_ok};
use crate::plan::scope::compile;
use crate::plan::scope::keys_cube::keys::key_count_ok;
use crate::plan::scope::keys_cube::try_list_cube;
use crate::plan::scope::match_driver::{
    sift_agg_scope_matches, sift_agg_scope_pairs_joined, sift_agg_scope_pairs_ok,
};
use crate::plan::scope::multi_driver::{
    sift_agg_scope_try_deferred_lookup, sift_agg_scope_try_dim_compose, sift_agg_scope_try_map_each,
};
use crate::plan::scope::periods::cover::{outer_join, resolve_semi, semi_ok};
use crate::plan::scope::periods::window::expr_grain;
use crate::plan::scope::periods::{try_key_rels, try_periods};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::cat::tail;
use crate::plan::scope::pg::nodes;
use crate::plan::scope::pg_leaf::{
    bms_count, copy_obj, expr_eq, lappend, list_free, list_len, list_nth, pg_alloc_typed, pg_free,
    rel_at, scope_pg_call, u2p,
};
use crate::plan::scope::plan_path::emit::{add_path_parts, candidate_cost};
use crate::plan::scope::plan_path::path::scope_alike;
use crate::plan::scope::plan_path::{
    fact_ok, plan_pairs_groups_ok, plan_refuse_derived, plan_upper_precheck,
};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::handles::SiftScopeOps;
use sift_scope_plan::plan_core::validate_summary_target;
use sift_scope_plan::scope_drivers::{
    ScopeCandidateHost, ScopeCompileMode, ScopePlanHost, drive_compile_relation, drive_upper_paths,
};
pub unsafe fn sift_rs_scope_plan_add_col(
    p: *mut CScopePlan,
    e: *mut sift_abi::PgNode,
    what: c_int,
) {
    unsafe {
        let _: Result<(), sift_host::SiftError> = (|| {
            let Some(plan) = p.as_mut() else {
                return Ok(());
            };
            let len = list_len((plan.scan_tlist) as usize as u64)?;
            for i in 0..len {
                let te = list_nth((plan.scan_tlist) as usize as u64, i)?;
                let te_expr = nodes::target_entry_fields(te)?.0 as usize as *mut sift_abi::PgNode;
                if expr_eq(te_expr, e)? {
                    return Ok(());
                }
            }
            let _ = tail::target_list_add(
                (&raw mut plan.scan_tlist).cast(),
                copy_obj((e) as usize as u64)?,
            )?;
            {
                pg_regrow_array(&mut plan.spec.col, plan.spec.ncols, &mut plan.cap_cols, 16);
                let idx = plan.spec.ncols as usize;
                opt_slice_mut(plan.spec.col, idx + 1)[idx] = what;
            }
            plan.spec.ncols += 1;
            Ok(())
        })();
    }
}
pub unsafe fn sift_rs_scope_plan_order_target_plan(
    p: *mut CScopePlan,
    target_exprs: *const sift_abi::PgList,
) {
    unsafe {
        let _: Result<(), sift_host::SiftError> = (|| {
            let Some(plan) = p.as_mut() else {
                return Ok(());
            };
            let ncols = plan.spec.ncols.max(0) as usize;
            if ncols == 0 {
                return Ok(());
            }
            let nt = list_len((target_exprs.cast_mut()) as usize as u64)?.max(0) as usize;
            let mut tmatches = vec![-1i32; nt];
            for (ti, tm) in tmatches.iter_mut().enumerate() {
                let e = list_nth((target_exprs.cast_mut()) as usize as u64, ti as c_int)? as usize
                    as *mut sift_abi::PgNode;
                for i in 0..ncols {
                    let te = list_nth((plan.scan_tlist) as usize as u64, i as c_int)?;
                    if expr_eq(
                        nodes::target_entry_fields(te)?.0 as usize as *mut sift_abi::PgNode,
                        e,
                    )? {
                        *tm = i as i32;
                        break;
                    }
                }
            }
            let cols_in: Vec<i32> = opt_slice(plan.spec.col, ncols).to_vec();
            let mut perm = vec![0i32; ncols];
            let mut cols_out = vec![0i32; ncols];
            let n = sift_scope_plan::plan_core::order_like_target_perm(
                &tmatches,
                &cols_in,
                &mut perm,
                &mut cols_out,
            );
            let mut sorted = 0u64;
            for (i, &pi) in perm.iter().enumerate().take(n) {
                let te = list_nth((plan.scan_tlist) as usize as u64, pi)?;
                let _ = nodes::set_targetentry_resno(
                    te as usize as *mut sift_abi::PgNode,
                    (i + 1) as u64,
                )?;
                sorted = lappend(sorted, te)?;
            }
            opt_slice_mut(plan.spec.col, n).copy_from_slice(&cols_out[..n]);
            plan.scan_tlist = u2p(sorted);
            Ok(())
        })();
    }
}
pub unsafe fn reset_plan_spec(p: *mut CScopePlan, ord: c_int) {
    unsafe {
        let plan = &mut *p;
        let key_type = plan.spec.key_type;
        let relid = tail::relation_info(plan.irel.cast()).map_or(0, |r| r[0] as u32);
        let summary_oid = if plan.summary.is_null() {
            0
        } else {
            tail::relation_info(plan.summary.cast()).map_or(0, |r| r[0] as u32)
        };
        let mut sp: CScopeSpec = sift_pg_base::zero::FromZeros::new_zeroed();
        sp.relid = relid;
        sp.summary_oid = summary_oid;
        sp.is_table = plan.index.is_null();
        sp.ord = ord;
        sp.key_type = key_type;
        sp.group_dim = -1;
        sp.use_rollup = -1;
        sp.bin_band_meas = -1;
        plan.spec = sp;
        plan.cap_aggs = 0;
        plan.cap_cols = 0;
        plan.cap_groups = 0;
        plan.cap_filters = 0;
        plan.cap_lookup_groups = 0;
        plan.key_expr = ptr::null_mut();
        plan.month_expr = ptr::null_mut();
        plan.dim_group_expr = ptr::null_mut();
        plan.member_cover_expr = ptr::null_mut();
        plan.bin_band_expr = ptr::null_mut();
        plan.period_shift_var = ptr::null();
        plan.member_cover_path = ptr::null_mut();
        plan.pairs_member_att = 0;
        plan.bin_qual_meas = -1;
        plan.bin_qual_mask = 63;
        if plan.ndim_rels > 0 {
            plan.spec.dim_joins = pg_alloc_typed::<CScopeDimJoin>(plan.ndim_rels as usize, true)
                .unwrap_or(ptr::null_mut());
        }
        if plan.nlookup_rels > 0 {
            plan.spec.lookups =
                pg_alloc_typed::<CScopeLookupJoin>(plan.nlookup_rels as usize, true)
                    .unwrap_or(ptr::null_mut());
        }
        plan.dim_null_exprs = ptr::null_mut();
        plan.lookup_null_exprs = ptr::null_mut();
        plan.lo_exprs = ptr::null_mut();
        plan.hi_exprs = ptr::null_mut();
        plan.lo_strats = ptr::null_mut();
        plan.hi_strats = ptr::null_mut();
        plan.dim_set_exprs = ptr::null_mut();
        plan.period_exprs = ptr::null_mut();
        plan.map_out_exprs = ptr::null_mut();
        plan.scan_tlist = ptr::null_mut();
        plan.f8_aggs = ptr::null_mut();
        plan.map_has_cuts = false;
        plan.has_map_distinct_id = false;
        plan.has_map_distinct_ent = false;
        plan.period_shift_neg = false;
        plan.has_distinct_agg = false;
    }
}
fn extract_agg_target_vecs(plan: &CScopePlan) -> (u8, Vec<u32>, Vec<i32>, Vec<i32>) {
    let grain = if plan.spec.by_month {
        expr_grain(plan.month_expr.cast_const().cast()).unwrap_or(0) as u8
    } else {
        0
    };
    let aggs = unsafe { opt_slice(plan.spec.agg, plan.spec.naggs.max(0) as usize) };
    let (mut kinds, mut fclauses, mut attnos) = (
        Vec::with_capacity(aggs.len()),
        Vec::with_capacity(aggs.len()),
        Vec::with_capacity(aggs.len()),
    );
    for a in aggs {
        kinds.push(a.kind);
        fclauses.push(a.fclause);
        attnos.push(a.arg.attno);
    }
    (grain, kinds, fclauses, attnos)
}
pub unsafe fn sift_rs_scope_plan_validate_target_plan(p: *mut CScopePlan) -> bool {
    let mut ok = false;
    let _: Result<(), sift_host::SiftError> = (|| {
        let Some(plan) = (unsafe { p.as_mut() }) else {
            return Ok(());
        };
        let (grain, kinds, fclauses, attnos) = extract_agg_target_vecs(plan);
        if let Some(new_dm) = validate_summary_target(
            plan.spec.grouped_const,
            plan.spec.key_given,
            plan.spec.key_array,
            plan.spec.by_key,
            plan.spec.nkey_rel_groups,
            plan.spec.by_month,
            grain,
            plan.spec.nperiods,
            plan.spec.ndim_joins,
            plan.spec.by_member,
            plan.layout.has_entity_month,
            plan.layout.has_dsets,
            plan.spec.has_dim_usage,
            plan.spec.member_rollup,
            plan.has_distinct_agg,
            plan.spec.map_each,
            plan.spec.nlookups,
            !plan.leaf.is_null(),
            plan.spec.has_member_rel,
            plan.spec.has_cover_probe,
            plan.spec.dim_mask,
            &kinds,
            &fclauses,
            &attnos,
        ) {
            plan.spec.dim_mask = new_dm;
            ok = true;
        }
        Ok(())
    })();
    ok
}
struct DirectCandHost {
    p: *mut CScopePlan,
    rel: *mut sift_abi::PgNode,
    like: *const CScopePlan,
    extra: *mut sift_abi::PgGroupPathExtra,
    out: *mut sift_abi::PgNode,
    base: *mut CScopePlan,
    best: *mut CScopePlan,
    cand: *mut CScopePlan,
    n_idx: c_int,
}
impl DirectCandHost {
    unsafe fn new(
        p: *mut CScopePlan,
        like: *const CScopePlan,
        extra: *mut sift_abi::PgGroupPathExtra,
        out: *mut sift_abi::PgNode,
    ) -> Self {
        let base = pg_alloc_typed::<CScopePlan>(1, false).unwrap_or(ptr::null_mut());
        let best = pg_alloc_typed::<CScopePlan>(1, true).unwrap_or(ptr::null_mut());
        let cand = pg_alloc_typed::<CScopePlan>(1, false).unwrap_or(ptr::null_mut());
        unsafe { sift_pg_base::guard::copy_opt(p, base, 1) };
        let b = unsafe { &mut *base };
        b.summary_index = ptr::null();
        b.index = ptr::null_mut();
        b.leaf_index = ptr::null_mut();
        b.table_opfamily = ptr::null();
        let rel = if b.leaf.is_null() { b.fact } else { b.leaf };
        let n_idx = scope_pg::relation_size(rel.cast())
            .and_then(|r| list_len(r[2]))
            .unwrap_or(0);
        Self {
            p,
            rel: rel.cast(),
            like,
            extra,
            out,
            base,
            best,
            cand,
            n_idx,
        }
    }
}
impl Drop for DirectCandHost {
    fn drop(&mut self) {
        let _ = pg_free(self.base.cast());
        let _ = pg_free(self.best.cast());
        let _ = pg_free(self.cand.cast());
    }
}
impl ScopeCandidateHost for DirectCandHost {
    fn reset_cand_from_base(&mut self) {
        unsafe { sift_pg_base::guard::copy_opt(self.base, self.cand, 1) };
    }
    fn open_cand(&mut self) {
        let _ = crate::plan::pb::scope::scope_open_rs(self.cand.cast());
    }
    fn close_cand(&mut self) {
        let _ = crate::plan::host::scope::summary::scope_close(self.cand.cast());
    }
    fn reset_spec(&mut self, ord: i32) {
        unsafe {
            (*self.cand).nlookup_rels = (*self.base).nlookup_rels;
            (*self.cand).lookup_rels = (*self.base).lookup_rels;
            reset_plan_spec(self.cand, ord);
        }
    }
    fn has_exec(&self) -> bool {
        unsafe {
            let s = (*self.cand).scope.cast::<CSiftScopeOpsPrefix>();
            !s.is_null() && !(*s).exec.is_null()
        }
    }
    fn record_derived_refusal(&mut self) {
        let _ = plan_refuse_derived(self.cand);
    }
    fn save_cand_as_best(&mut self) {
        unsafe { sift_pg_base::guard::copy_opt(self.cand, self.best, 1) };
    }
    fn propagate_cand_why(&mut self) {
        unsafe {
            if !(*self.cand).why.is_null() && (*self.p).why.is_null() {
                (*self.p).why = (*self.cand).why;
            }
        }
    }
    fn commit_best(&mut self) {
        unsafe { sift_pg_base::guard::copy_opt(self.best, self.p, 1) };
    }
    fn n_indexes(&self) -> i32 {
        self.n_idx
    }
    fn cand_scope_count(&self) -> i32 {
        crate::plan::host::scope::summary::scope_count(self.cand.cast()).map_or(0, |r| r as i32)
    }
    fn try_table_usable(&mut self) -> bool {
        crate::plan::pb::scope::scope_table_usable_rs(self.cand.cast()).unwrap_or(false)
    }
    fn try_index_candidate(&mut self, idx: i32) -> bool {
        scope_pg::relation_size(self.rel)
            .and_then(|r| list_nth(r[2], idx))
            .and_then(|ix| {
                Ok(crate::plan::host::scope::summary::scope_candidate(
                    self.cand.cast(),
                    self.rel,
                    ix as usize as *mut sift_abi::PgNode,
                )? != 0)
            })
            .unwrap_or(false)
    }
    fn pairs_groups_ok(&mut self) -> bool {
        plan_pairs_groups_ok(self.cand).unwrap_or(false)
    }
    fn check_alike(&mut self) -> bool {
        self.like.is_null() || scope_alike(self.like, self.cand).unwrap_or(false)
    }
    fn cand_cost(&mut self) -> f64 {
        candidate_cost(self.cand).unwrap_or(f64::MAX)
    }
    fn has_summary(&self) -> bool {
        unsafe { !(*self.cand).summary.is_null() }
    }
    fn has_member_cover_or_rel(&self) -> bool {
        unsafe {
            (*self.cand).spec.has_member_rel
                || (*self.cand).spec.has_cover_probe
                || (*self.cand).pairs_member_att != 0
        }
    }
    fn scope_matches(&mut self, ord: i32) -> bool {
        unsafe { sift_agg_scope_matches(self.cand, ord) }
    }
    fn compile_target_and_semi(&mut self) -> bool {
        (unsafe { compile::compile_target_rs(self.cand, self.extra, self.out) })
            && semi_ok(self.cand).unwrap_or(false)
    }
    fn compile_scan_and_semi(&mut self) -> bool {
        (unsafe { compile::compile_scan_rs(self.cand, self.extra, self.out) })
            && semi_ok(self.cand).unwrap_or(false)
    }
}
unsafe fn compile_relation_direct(
    p: *mut CScopePlan,
    like: *const CScopePlan,
    extra: *mut sift_abi::PgGroupPathExtra,
    out: *mut sift_abi::PgNode,
    mode: ScopeCompileMode,
) -> bool {
    let mut host = unsafe { DirectCandHost::new(p, like, extra, out) };
    drive_compile_relation(&mut host, mode)
}
pub unsafe fn sift_agg_scope_compile_summary_rel(
    p: *mut CScopePlan,
    extra: *mut sift_abi::PgGroupPathExtra,
    out: *mut sift_abi::PgNode,
) -> bool {
    unsafe { compile_relation_direct(p, ptr::null(), extra, out, ScopeCompileMode::Summary) }
}
struct DirectUpperHost {
    scope: *const sift_abi::PgNode,
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    out: *mut sift_abi::PgNode,
    extra: *mut sift_abi::PgGroupPathExtra,
    semi: CSiftScopeSemi,
    plan: *mut CScopePlan,
    why: *const c_char,
}
impl ScopePlanHost for DirectUpperHost {
    fn resolve_semi(&mut self) -> (i32, i32, bool) {
        let _ = resolve_semi(self.scope, self.root, self.input_rel, &mut self.semi);
        let nji = scope_pg::join_summary(self.root.cast()).map_or(0, |r| r[0] as i32);
        let nrels = bms_count((self.semi.rels) as usize as u64).unwrap_or(0);
        (nji, nrels, self.semi.folded != 0)
    }
    fn try_multi_rel_strategies(&mut self) -> bool {
        unsafe {
            let tc = crate::plan::scope::pg_leaf::TryAuxCtx {
                scope: self.scope,
                root: self.root,
                input_rel: self.input_rel,
                out: self.out,
                extra: self.extra,
                semi: &self.semi,
            };
            try_periods(&tc).unwrap_or(false)
                || sift_agg_scope_try_dim_compose(tc.scope, tc.root, tc.input_rel, tc.out, tc.extra)
                || try_key_rels(tc.scope, tc.root, tc.input_rel, tc.out, tc.extra).unwrap_or(false)
                || sift_agg_scope_try_map_each(
                    tc.scope,
                    tc.root,
                    tc.input_rel,
                    tc.out,
                    tc.extra,
                    tc.semi,
                )
                || try_list_cube(&tc).unwrap_or(false)
                || sift_agg_scope_try_deferred_lookup(
                    tc.scope,
                    tc.root,
                    tc.input_rel,
                    tc.out,
                    tc.extra,
                    tc.semi,
                )
        }
    }
    fn refuse_shape(&mut self) {
        if let Ok(w) = crate::plan::pb::scope::scope_shape_why_rs(self.root, self.semi.base)
            && !w.is_null()
        {
            refuse::arm_refused_cstr_rs("scope", AGG_REFUSE_SCOPE, w, true);
        }
    }
    fn upper_rel_pair(&mut self) -> (i32, i32) {
        let a = unsafe {
            sift_pg_base::pg::ast::bms_iter((self.semi.rels as usize as u64) as *const _)
        }
        .next()
        .unwrap_or(-1);
        let b = unsafe {
            sift_pg_base::pg::ast::bms_iter((self.semi.rels as usize as u64) as *const _)
        }
        .nth(1)
        .unwrap_or(-1);
        (a, b)
    }
    fn setup_pair_plan(&mut self, fact_rti: i32, pairs_rti: i32) -> (bool, bool) {
        let p: *mut CScopePlan = if self.plan.is_null() {
            let Ok(fresh) = pg_alloc_typed::<CScopePlan>(1, true) else {
                return (false, false);
            };
            self.plan = fresh;
            fresh
        } else {
            unsafe { *self.plan = sift_pg_base::zero::FromZeros::new_zeroed() };
            self.plan
        };
        let fact = rel_at(self.root.cast(), fact_rti)
            .unwrap_or(ptr::null_mut::<sift_abi::PgNode>().cast());
        let pairs = rel_at(self.root.cast(), pairs_rti)
            .unwrap_or(ptr::null_mut::<sift_abi::PgNode>().cast());
        unsafe {
            let pl = &mut *p;
            pl.scope = self.scope.cast();
            pl.root = self.root;
            pl.fact = fact.cast();
            pl.pairs = pairs.cast();
            pl.outer = outer_join(self.root).unwrap_or(false);
            pl.folded = self.semi.folded;
            pl.folded_member_att = self.semi.folded_att;
        }
        let partitioned =
            !fact.is_null() && unsafe { sift_agg_partitioned_rel_ok(self.root, fact.cast()) };
        let ok = !fact.is_null()
            && !pairs.is_null()
            && (partitioned || fact_ok(self.root, fact.cast()).unwrap_or(false))
            && unsafe { sift_agg_scope_pairs_ok(p) }
            && unsafe { sift_agg_scope_pairs_joined(p) };
        (ok, partitioned)
    }
    fn compile_partitioned(&mut self, mode: ScopeCompileMode) -> bool {
        let leaves =
            unsafe { sift_agg_live_leaves(self.root, (*self.plan).fact.cast_const().cast()) };
        let nleaves = list_len((leaves) as usize as u64).unwrap_or(0);
        let mut parts = 0u64;
        let mut part_ptrs: Vec<*mut CScopePlan> = Vec::with_capacity(nleaves.max(0) as usize);
        let mut first_part: *const CScopePlan = ptr::null();
        let mut ok = true;
        for i in 0..nleaves {
            let Ok(leaf) = list_nth((leaves) as usize as u64, i) else {
                ok = false;
                break;
            };
            let Ok(part) = pg_alloc_typed::<CScopePlan>(1, false) else {
                ok = false;
                break;
            };
            part_ptrs.push(part);
            unsafe {
                sift_pg_base::guard::copy_opt(self.plan, part, 1);
                (*part).leaf = u2p(leaf);
            }
            if !unsafe { compile_relation_direct(part, first_part, self.extra, self.out, mode) }
                || !key_count_ok(part, nleaves).unwrap_or(false)
            {
                ok = false;
                break;
            }
            if first_part.is_null() {
                first_part = part;
            }
            parts = lappend(parts, part as usize as u64).unwrap_or(0);
        }
        let emitted = if ok && parts != 0 {
            let _ = add_path_parts(parts, self.input_rel, self.out, self.extra);
            true
        } else {
            false
        };
        let _ = list_free(parts);
        for part in part_ptrs {
            let _ = pg_free(part.cast());
        }
        emitted
    }
    fn emit_single_path(&mut self) {
        if let Ok(list) = lappend(0, self.plan as usize as u64) {
            let _ = add_path_parts(list, self.input_rel, self.out, self.extra);
            let _ = list_free(list);
        }
    }
    fn take_pair_why(&mut self) -> bool {
        let w = unsafe { (*self.plan).why };
        if !w.is_null() {
            self.why = w;
            true
        } else {
            false
        }
    }
    fn refuse_why(&mut self) {
        if !self.why.is_null() {
            refuse::arm_refused_cstr_rs("scope", AGG_REFUSE_SCOPE, self.why, false);
        }
    }
    fn upper_precheck(&mut self) -> bool {
        plan_upper_precheck(self.root, self.input_rel.cast(), self.out).unwrap_or(false)
            && !unsafe { sift_cte_join_needs_deferred_fence(self.root.cast()) }
    }
    fn compile_single(&mut self, mode: ScopeCompileMode) -> bool {
        unsafe { compile_relation_direct(self.plan, ptr::null(), self.extra, self.out, mode) }
    }
}
impl Drop for DirectUpperHost {
    fn drop(&mut self) {
        if !self.plan.is_null() {
            let _ = pg_free(self.plan.cast());
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_upper_paths(
    scope: *const SiftScopeOps,
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    extra: *mut sift_abi::PgGroupPathExtra,
) {
    let scope: *const sift_abi::PgNode = scope.cast();
    unsafe {
        scope_pg_call((), || {
            let mut host = DirectUpperHost {
                scope,
                root,
                input_rel,
                out: output_rel.cast(),
                extra,
                semi: CSiftScopeSemi {
                    base: ptr::null_mut(),
                    rels: ptr::null_mut(),
                    folded: 0,
                    folded_att: 0,
                },
                plan: ptr::null_mut(),
                why: ptr::null(),
            };
            drive_upper_paths(&mut host);
            Ok(())
        });
    }
}
