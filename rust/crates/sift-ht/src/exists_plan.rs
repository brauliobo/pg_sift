//! Safe Rust planning, sub-relation classification, test-dim probe validation,
//! date-range disjointness, and main-dim uniqueness for EXISTS subplans (`src/agg/exists_plan.c`).

/// Constants matching `agg/star/star.h`.
pub(crate) const EX_MAX_DIMS: usize = 16;
pub const EX_J_INNER_EQUI: i32 = 1;
pub const EX_J_LEFT_EQUI: i32 = 2;
pub(crate) const EX_J_SEMI_EQUI: i32 = 3;
pub(crate) const EX_J_ANTI_EQUI: i32 = 4;
pub const EX_J_RANGE_SMALL: i32 = 5;
pub const EX_J_RIGHT_EQUI: i32 = 6;
pub(crate) const EX_J_FULL_EQUI: i32 = 7;
pub(crate) const EX_J_RANGE_SEMI: i32 = 8;
pub(crate) const EX_J_RANGE_ANTI: i32 = 9;
pub(crate) const EX_J_RANGE_RIGHT: i32 = 10;
pub(crate) const EX_J_RIGHT_ANTI: i32 = 11;

/// RelOptInfo RTE kinds for `ex_classify_sub_rels`.
pub(crate) const EX_REL_NONE: u8 = 0;
pub const EX_REL_FUNC: u8 = 1;
pub const EX_REL_LAT_SUBQ: u8 = 2;
pub const EX_REL_PLAIN: u8 = 3;

/// Join-qual routing actions for `ex_route_join_qual`.
pub const EX_JQ_REJECT: u8 = 0;
pub const EX_JQ_SKIP: u8 = 1;
pub const EX_JQ_KEEP: u8 = 2;

/// Compact EquivalenceClass summary for `plain_sub`.
#[derive(Copy, Clone, Debug, Default)]
pub struct ExEcIr {
    pub has_const: bool,
    pub nmembers: i32,
    pub nsources: i32,
    pub all_sources_have_plain: bool,
}

/// Compact base relation summary for `sub_rels`.
#[derive(Copy, Clone, Debug, Default)]
pub struct ExRelIr {
    pub relid: u32,
    pub kind: u8,
}

/// Compact SpecialJoinInfo summary for `left_joins`.
#[derive(Copy, Clone, Debug, Default)]
pub struct ExSjIr {
    pub is_left: bool,
    pub rh_singleton: bool,
    pub commute_empty: bool,
    pub rh_relid: u32,
}

/// Compact variable reference inside a test_dim key probe.
#[derive(Copy, Clone, Debug, Default)]
pub struct ExProbeVarIr {
    pub varno: u32,
    pub varattno: i16,
    pub varlevelsup: u32,
    pub role: i32,
}

/// Compact key probe summary inside a test_dim dimension.
#[derive(Copy, Clone, Debug, Default)]
pub struct ExTestKeyIr {
    pub has_probe: bool,
    pub kexpr_ok: bool,
    pub probe_expr_ok: bool,
    pub var_off: u32,
    pub var_len: u32,
}

/// Compact test_dim dimension summary for `extend_test_dim` post-validation.
#[derive(Copy, Clone, Debug, Default)]
pub struct ExTestDimIr {
    pub dim_idx: i32,
    pub mode: i32,
    pub ranked: bool,
    pub on_ok: bool,
    pub key_off: u32,
    pub key_len: u32,
}

/// Compact `DATERANGE` interval bounds for `disjoint_values_ranges`.
#[derive(Copy, Clone, Debug, Default)]
pub struct ExDateRangeIr {
    pub empty: bool,
    pub lo_inf: bool,
    pub lo_inc: bool,
    pub hi_inf: bool,
    pub hi_inc: bool,
    pub lo: i32,
    pub hi: i32,
}

/// Compact main-dimension summary for `sift_agg_exists_main_unique`.
#[derive(Copy, Clone, Debug, Default)]
pub struct ExMainDimIr {
    pub mode: i32,
    pub nkeys: i32,
    pub lateral: bool,
    pub ranked: bool,
    pub singleton: bool,
    pub range_disjoint: bool,
    pub key_relid_unique: bool,
    pub rel_unique: bool,
}

#[inline]
pub(crate) const fn ex_star_filters(mode: i32) -> bool {
    matches!(
        mode,
        EX_J_SEMI_EQUI | EX_J_ANTI_EQUI | EX_J_RANGE_SEMI | EX_J_RANGE_ANTI
    )
}

#[inline]
pub const fn ex_star_preserves_dim(mode: i32) -> bool {
    matches!(
        mode,
        EX_J_RIGHT_EQUI | EX_J_FULL_EQUI | EX_J_RANGE_RIGHT | EX_J_RIGHT_ANTI
    )
}

/// Validates `sift_agg_exists_join_clause`.
#[inline]
pub const fn ex_join_clause_ok(
    has_sp: bool,
    pushed_down: bool,
    is_clone: bool,
    outer_empty: bool,
    closing_right_match: bool,
) -> bool {
    has_sp && pushed_down && !is_clone && (outer_empty || closing_right_match)
}

/// Validates `plain_sub` query flags and EquivalenceClasses.
pub fn ex_plain_sub_ok(query_ok: bool, volatile: bool, ecs: &[ExEcIr]) -> bool {
    if !query_ok || volatile {
        return false;
    }
    for ec in ecs {
        if ec.has_const || ec.nmembers <= 1 {
            continue;
        }
        if ec.nsources == 0 || !ec.all_sources_have_plain {
            return false;
        }
    }
    true
}

/// Classifies sub-select relations and validates left-join descriptors (`sub_rels` + `left_joins`).
/// Returns `Some((elem_relid, lateral_relids, left_flags))` on success.
pub fn ex_classify_sub_rels(
    rels: &[ExRelIr],
    sjs: &[ExSjIr],
    max_relid: usize,
) -> Option<(u32, Vec<u32>, Vec<bool>)> {
    let mut elem: Option<u32> = None;
    let mut lateral = Vec::new();
    for r in rels {
        match r.kind {
            EX_REL_NONE => {}
            EX_REL_FUNC if elem.is_none() => elem = Some(r.relid),
            EX_REL_LAT_SUBQ | EX_REL_PLAIN => lateral.push(r.relid),
            _ => return None,
        }
    }
    let elem_id = elem?;
    let mut left = vec![false; max_relid];
    for sj in sjs {
        if !sj.is_left || !sj.rh_singleton || !sj.commute_empty {
            return None;
        }
        let idx = sj.rh_relid as usize;
        if idx >= left.len() {
            return None;
        }
        left[idx] = true;
    }
    if (elem_id as usize) >= left.len() || left[elem_id as usize] {
        return None;
    }
    Some((elem_id, lateral, left))
}

#[derive(Debug)]
pub struct ExExtendPrecheckArgs {
    pub is_test_dim: bool,
    pub has_sp: bool,
    pub sh_semi: bool,
    pub sh_has_elem: bool,
    pub sp_use_ht: bool,
    pub sp_has_testexpr: bool,
    pub args_match: bool,
    pub plan_id: i32,
    pub has_ri: bool,
    pub ri_pushed: bool,
    pub ri_clone: bool,
    pub ri_outer_empty: bool,
    pub closing_match: bool,
    pub any_other_preserves: bool,
}
/// Checks `extend_shape` / `extend_test_dim` preconditions.
/// Returns `(ok, budget_refusal)`.
pub const fn ex_extend_precheck(
    ExExtendPrecheckArgs {
        is_test_dim,
        has_sp,
        sh_semi,
        sh_has_elem,
        sp_use_ht,
        sp_has_testexpr,
        args_match,
        plan_id,
        has_ri,
        ri_pushed,
        ri_clone,
        ri_outer_empty,
        closing_match,
        any_other_preserves,
    }: ExExtendPrecheckArgs,
) -> bool {
    if !has_sp || sp_use_ht || sp_has_testexpr || !args_match || plan_id < 1 {
        return false;
    }
    if !is_test_dim {
        return !sh_has_elem && ri_pushed && !ri_clone && (ri_outer_empty || closing_match);
    }
    if sh_semi || any_other_preserves {
        return false;
    }
    !(has_ri && (!ri_pushed || ri_clone || !sh_has_elem || (!ri_outer_empty && !closing_match)))
}

/// Checks post-`sub_rels` count requirements for `extend_shape` / `extend_test_dim`.
/// Returns `0 = reject`, `1 = ok`, `2 = refuse_budget`.
#[inline]
pub const fn ex_sub_counts_check(is_test_dim: bool, sh_nd: i32, nlat: usize) -> u8 {
    if !is_test_dim {
        if sh_nd == 0 && nlat == 0 {
            return 0;
        }
        return 1;
    }
    if nlat < 1 {
        return 0;
    }
    let nd = if sh_nd > 0 { sh_nd as usize } else { 0 };
    if nd + nlat > EX_MAX_DIMS {
        return 2;
    }
    1
}

/// Decides routing for a joininfo clause in `quals_of`.
#[inline]
pub const fn ex_route_join_qual(
    pushed_down: bool,
    overlaps_plain: bool,
    any_inner_plain: bool,
) -> u8 {
    if !pushed_down {
        return if overlaps_plain {
            EX_JQ_SKIP
        } else {
            EX_JQ_REJECT
        };
    }
    if overlaps_plain && any_inner_plain {
        return EX_JQ_SKIP;
    }
    EX_JQ_KEEP
}

#[derive(Debug)]
pub struct ExValidateTestDimsArgs<'a0, 'a1, 'a2> {
    pub fact_relid: u32,
    pub elem_relid: u32,
    pub nmain: i32,
    pub td_dim: i32,
    pub has_resid: bool,
    pub dims: &'a0 [ExTestDimIr],
    pub keys: &'a1 [ExTestKeyIr],
    pub vars: &'a2 [ExProbeVarIr],
}
/// Validates all dimensions, ON clauses, keys, and probe variables of a test_dim
/// (`extend_test_dim` post-validation loop).
pub fn ex_validate_test_dims(
    ExValidateTestDimsArgs {
        fact_relid,
        elem_relid,
        nmain,
        td_dim,
        has_resid,
        dims,
        keys,
        vars,
    }: ExValidateTestDimsArgs<'_, '_, '_>,
) -> bool {
    let mut has_inner = false;
    for d in dims {
        if d.ranked || !d.on_ok {
            return false;
        }
        has_inner |= d.mode == EX_J_INNER_EQUI;
        let ks = d.key_off as usize;
        let ke = ks.saturating_add(d.key_len as usize);
        let Some(kslice) = keys.get(ks..ke) else {
            return false;
        };
        for k in kslice {
            if !k.has_probe || !k.kexpr_ok || !k.probe_expr_ok {
                return false;
            }
            let vs = k.var_off as usize;
            let ve = vs.saturating_add(k.var_len as usize);
            let Some(vslice) = vars.get(vs..ve) else {
                return false;
            };
            for v in vslice {
                let role_ok =
                    (v.role >= 0 && v.role < nmain) || (v.role >= td_dim && v.role < d.dim_idx);
                if v.varlevelsup != 0
                    || v.varattno <= 0
                    || (v.varno != fact_relid && v.varno != elem_relid && !role_ok)
                {
                    return false;
                }
            }
        }
    }
    has_resid || has_inner
}

#[inline]
fn range_before(a: &ExDateRangeIr, b: &ExDateRangeIr) -> bool {
    if a.hi_inf || b.lo_inf {
        return false;
    }
    a.hi < b.lo || (a.hi == b.lo && !(a.hi_inc && b.lo_inc))
}

#[inline]
fn ranges_overlap(a: &ExDateRangeIr, b: &ExDateRangeIr) -> bool {
    if a.empty || b.empty {
        return false;
    }
    !range_before(a, b) && !range_before(b, a)
}

/// Checks whether a list of constant `DATERANGE`s is pairwise disjoint (`disjoint_values_ranges`).
pub fn ex_disjoint_date_ranges(ranges: &[ExDateRangeIr]) -> bool {
    if ranges.is_empty() || ranges.len() > 64 {
        return false;
    }
    for i in 0..ranges.len() {
        for j in 0..i {
            if ranges_overlap(&ranges[j], &ranges[i]) {
                return false;
            }
        }
    }
    true
}

/// Checks whether all main dimensions before an EXISTS semi-join keep unique rows per fact row
/// (`sift_agg_exists_main_unique`).
pub fn ex_main_unique(semi: bool, dims: &[ExMainDimIr]) -> bool {
    if !semi {
        return true;
    }
    for d in dims {
        if (d.lateral && !d.ranked) || ex_star_filters(d.mode) || ex_star_preserves_dim(d.mode) {
            continue;
        }
        if d.mode == EX_J_RANGE_SMALL && d.singleton && d.nkeys == 1 && d.range_disjoint {
            continue;
        }
        if d.mode != EX_J_INNER_EQUI && d.mode != EX_J_LEFT_EQUI {
            return false;
        }
        if d.key_relid_unique {
            continue;
        }
        if !d.singleton || !d.rel_unique {
            return false;
        }
    }
    true
}
