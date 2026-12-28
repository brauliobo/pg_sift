//! Pure-Rust (`Copy`-only stack state) orchestration drivers for `plan.c`,
//! `plan_ext.c`, `match.c`, `dim_compose.c`, `map_each.c`, `lookup.c`, and
//! `union_semi_probe.c`.
//!
//! All driver functions hold ONLY `Copy` scalars on the stack across host calls
//! so PostgreSQL `siglongjmp` (`ereport(ERROR)`) can never cross a Rust `Drop` frame.

use crate::match_core::{
    CheckScopeMatchesShapeArgs, check_scope_matches_shape, classify_refuse_form,
};
use crate::plan_core::topk_refusal_why;

/// Compilation mode matching `ScopeMode` in `src/agg/scope/plan.c`.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
#[repr(u8)]
pub enum ScopeCompileMode {
    Summary = 0,
    Scan = 1,
    Either = 2,
}

/// Host abstraction for top-level scope summary/scan/partition/Top-N planning (`plan.c`).
pub trait ScopePlanHost {
    fn upper_precheck(&mut self) -> bool;
    fn resolve_semi(
        &mut self,
    ) -> (
        i32,  /* njoin_info */
        i32,  /* nrels */
        bool, /* has_folded */
    );
    fn try_multi_rel_strategies(&mut self) -> bool;
    fn refuse_shape(&mut self);
    fn upper_rel_pair(&mut self) -> (i32, i32);
    fn setup_pair_plan(
        &mut self,
        fact_rti: i32,
        pairs_rti: i32,
    ) -> (bool /* ok */, bool /* partitioned */);
    fn compile_partitioned(&mut self, mode: ScopeCompileMode) -> bool;
    fn compile_single(&mut self, mode: ScopeCompileMode) -> bool;
    fn emit_single_path(&mut self);
    fn take_pair_why(&mut self) -> bool;
    fn refuse_why(&mut self);
}

/// Top-level `sift_agg_scope_upper_paths` state machine (`plan.c`).
pub fn drive_upper_paths<H: ScopePlanHost>(host: &mut H) {
    if !host.upper_precheck() {
        return;
    }
    let (njoin_info, nrels, has_folded) = host.resolve_semi();
    if njoin_info > 1 + i32::from(has_folded) || nrels != 2 {
        if !host.try_multi_rel_strategies() {
            host.refuse_shape();
        }
        return;
    }
    let (a, b) = host.upper_rel_pair();
    let mut has_why = false;
    for swap in 0..2 {
        let (f_rti, p_rti) = if swap == 0 { (a, b) } else { (b, a) };
        let (ok, partitioned) = host.setup_pair_plan(f_rti, p_rti);
        if !ok {
            continue;
        }
        if partitioned {
            if host.compile_partitioned(ScopeCompileMode::Summary)
                || host.compile_partitioned(ScopeCompileMode::Scan)
            {
                return;
            }
            continue;
        }
        if host.compile_single(ScopeCompileMode::Either) {
            host.emit_single_path();
            return;
        }
        if !has_why {
            has_why = host.take_pair_why();
        }
    }
    if has_why {
        host.refuse_why();
    }
}

/// Host abstraction for candidate compilation (`compile_on`, `compile_relation_mode`, `compile_relation`).
pub trait ScopeCandidateHost {
    fn n_indexes(&self) -> i32;
    fn reset_cand_from_base(&mut self);
    fn try_table_usable(&mut self) -> bool;
    fn try_index_candidate(&mut self, idx: i32) -> bool;
    fn open_cand(&mut self);
    fn cand_scope_count(&self) -> i32;
    fn close_cand(&mut self);
    fn reset_spec(&mut self, ord: i32);
    fn scope_matches(&mut self, ord: i32) -> bool;
    fn pairs_groups_ok(&mut self) -> bool;
    fn has_exec(&self) -> bool;
    fn has_summary(&self) -> bool;
    fn has_member_cover_or_rel(&self) -> bool;
    fn compile_target_and_semi(&mut self) -> bool;
    fn compile_scan_and_semi(&mut self) -> bool;
    fn check_alike(&mut self) -> bool;
    fn record_derived_refusal(&mut self);
    fn cand_cost(&mut self) -> f64;
    fn save_cand_as_best(&mut self);
    fn propagate_cand_why(&mut self);
    fn commit_best(&mut self);
}

/// Runs `compile_on` across all scope ordinals of one candidate source (`plan.c::compile_on`).
pub(crate) fn drive_compile_on<H: ScopeCandidateHost>(
    host: &mut H,
    mode: ScopeCompileMode,
) -> bool {
    let mut ok = false;
    host.open_cand();
    let count = host.cand_scope_count();
    for ord in 0..count {
        if ok {
            break;
        }
        host.reset_spec(ord);
        if !host.scope_matches(ord) || !host.pairs_groups_ok() {
            continue;
        }
        if mode != ScopeCompileMode::Scan
            && host.has_exec()
            && host.compile_target_and_semi()
            && host.check_alike()
        {
            ok = true;
        } else if mode != ScopeCompileMode::Summary
            && !host.has_summary()
            && !host.has_member_cover_or_rel()
        {
            host.reset_spec(ord);
            ok = host.compile_scan_and_semi() && host.check_alike();
        }
    }
    if !ok && host.has_summary() && mode != ScopeCompileMode::Scan {
        host.record_derived_refusal();
    }
    host.close_cand();
    ok
}

/// Runs `compile_relation_mode` over table + all indexes, keeping lowest candidate cost (`plan.c`).
pub(crate) fn drive_compile_relation_mode<H: ScopeCandidateHost>(
    host: &mut H,
    mode: ScopeCompileMode,
) -> bool {
    let mut best_cost = f64::MAX;
    let mut found = false;

    host.reset_cand_from_base();
    if host.try_table_usable() && drive_compile_on(host, mode) {
        best_cost = host.cand_cost();
        host.save_cand_as_best();
        found = true;
    } else {
        host.propagate_cand_why();
    }
    let n_idx = host.n_indexes();
    for i in 0..n_idx {
        host.reset_cand_from_base();
        if host.try_index_candidate(i) && drive_compile_on(host, mode) {
            let c = host.cand_cost();
            if !found || c < best_cost {
                best_cost = c;
                host.save_cand_as_best();
                found = true;
            }
        } else {
            host.propagate_cand_why();
        }
    }
    if found {
        host.commit_best();
    }
    found
}

/// Runs `compile_relation` (`SUMMARY` then `SCAN` when `Either`) (`plan.c::compile_relation`).
pub fn drive_compile_relation<H: ScopeCandidateHost>(host: &mut H, mode: ScopeCompileMode) -> bool {
    match mode {
        ScopeCompileMode::Either => {
            drive_compile_relation_mode(host, ScopeCompileMode::Summary)
                || drive_compile_relation_mode(host, ScopeCompileMode::Scan)
        }
        other => drive_compile_relation_mode(host, other),
    }
}

/// Host abstraction for Top-N scope planning (`plan.c::sift_agg_scope_topk_paths`, `compile_topk`, `try_topk_path`).
pub trait ScopeTopkHost {
    fn topk_precheck(
        &mut self,
    ) -> (
        bool, /* ok */
        i32,  /* nr */
        i32,  /* limit */
        i32,  /* offset */
    );
    fn setup_pair(&mut self, fi: i32, pi: i32, nr: i32) -> bool;
    fn n_fact_indexes(&self) -> i32;
    fn try_table_usable(&mut self) -> bool;
    fn clear_table_opfamily(&mut self);
    fn try_fact_index_cand(&mut self, idx: i32) -> bool;
    fn open_scope(&mut self);
    fn scope_count(&self) -> i32;
    fn close_scope(&mut self);
    fn reset_topk_spec(&mut self, ord: i32);
    fn match_and_key_bound(&mut self, ord: i32) -> bool;
    fn check_step(&mut self, step: u8) -> bool;
    fn semi_ok(&mut self) -> bool;
    fn set_why_if_unset(&mut self, why: &'static str);
    fn finish_compile_topk(&mut self, ok: bool, limit: i32, offset: i32);
    fn emit_topk_path(&mut self) -> bool;
    fn capture_why(&mut self);
    fn refuse_why(&mut self);
}

fn drive_compile_topk<H: ScopeTopkHost>(host: &mut H, limit: i32, offset: i32) -> bool {
    let mut ok = false;
    host.open_scope();
    let count = host.scope_count();
    for ord in 0..count {
        if ok {
            break;
        }
        host.reset_topk_spec(ord);
        if !host.match_and_key_bound(ord) {
            continue;
        }
        let mut step_ok = true;
        for step in 0..6u8 {
            if !host.check_step(step) {
                host.set_why_if_unset(topk_refusal_why(step));
                step_ok = false;
                break;
            }
        }
        if step_ok && host.semi_ok() {
            ok = true;
        }
    }
    host.close_scope();
    host.finish_compile_topk(ok, limit, offset);
    ok
}

/// Top-level `sift_agg_scope_topk_paths` state machine (`plan.c`).
pub fn drive_topk_paths<H: ScopeTopkHost>(host: &mut H) {
    let (ok, nr, limit, offset) = host.topk_precheck();
    if !ok {
        return;
    }
    for fi in 0..nr {
        for pi in 0..nr {
            if fi == pi || !host.setup_pair(fi, pi, nr) {
                continue;
            }
            if host.try_table_usable()
                && drive_compile_topk(host, limit, offset)
                && host.emit_topk_path()
            {
                return;
            }
            host.clear_table_opfamily();
            let nix = host.n_fact_indexes();
            for idx in 0..nix {
                if host.try_fact_index_cand(idx)
                    && drive_compile_topk(host, limit, offset)
                    && host.emit_topk_path()
                {
                    return;
                }
            }
            host.capture_why();
        }
    }
    host.refuse_why();
}

/// Host abstraction for `match.c::sift_agg_scope_matches`.
pub trait ScopeMatchHost {
    fn load_legs_and_reset(
        &mut self,
        ord: i32,
    ) -> (
        i32,  /* nlegs */
        bool, /* has_raw */
        bool, /* written_once */
    );
    fn try_match_raw(&mut self, nlegs: i32);
    fn shape_inputs(
        &self,
    ) -> (
        bool, /* has_query */
        bool, /* has_member_rel */
        bool, /* leg0_eq_pairs */
        bool, /* outer */
        i32,  /* raw_tlist_len */
    );
    fn set_once(&mut self, once: bool);
    fn set_outer_refusal(&mut self);
    fn refuse_form_inputs(
        &self,
    ) -> (
        bool, /* pairs_rel_eq_leg0 */
        bool, /* only_inh_or_sample */
        bool, /* raw_reads_rel */
    );
    fn set_refuse_form(&mut self, code: u8);
    fn check_layout_and_key_codes(&mut self, ord: i32) -> bool;
    fn check_joined_and_cover(&mut self) -> bool;
    fn set_join_mismatch_why(&mut self);
}

/// Runs `sift_agg_scope_matches` state machine (`match.c`).
pub fn drive_scope_matches<H: ScopeMatchHost>(host: &mut H, ord: i32) -> bool {
    let (nlegs, has_raw, written_once) = host.load_legs_and_reset(ord);
    if has_raw {
        host.try_match_raw(nlegs);
    }
    let (has_query, has_member_rel, leg0_eq_pairs, outer, raw_tlist_len) = host.shape_inputs();
    let (shape_ok, once, outer_refusal) = check_scope_matches_shape(CheckScopeMatchesShapeArgs {
        nlegs,
        has_raw,
        has_query,
        has_member_rel,
        leg0_eq_pairs,
        outer,
        raw_tlist_len,
        written_once,
    });
    host.set_once(once);
    if !shape_ok {
        if outer_refusal {
            host.set_outer_refusal();
        } else {
            let (rel_eq, only_bad, reads_rel) = host.refuse_form_inputs();
            let code = classify_refuse_form(has_raw, nlegs, rel_eq, only_bad, reads_rel);
            host.set_refuse_form(code);
        }
        return false;
    }
    if !host.check_layout_and_key_codes(ord) {
        return false;
    }
    if host.check_joined_and_cover() {
        return true;
    }
    host.set_join_mismatch_why();
    false
}

/// Host abstraction for `dim_compose.c::sift_agg_scope_try_dim_compose`,
/// `map_each.c::sift_agg_scope_try_map_each`, and `lookup.c::sift_agg_scope_try_deferred_lookup`.
pub trait MultiRelTryHost {
    fn rel_count(&self) -> i32;
    fn fact_ok(&mut self, fi: i32) -> bool;
    fn try_pair(&mut self, fi: i32, pi: i32) -> bool;
}

/// Shared `(fact, pairs)` search loop for multi-rel scope strategies (`dim_compose`, `map_each`, `lookup`).
pub fn drive_multi_rel_pair_search<H: MultiRelTryHost>(host: &mut H) -> bool {
    let nr = host.rel_count();
    for fi in 0..nr {
        if !host.fact_ok(fi) {
            continue;
        }
        for pi in 0..nr {
            if pi != fi && host.try_pair(fi, pi) {
                return true;
            }
        }
    }
    false
}
