//! Safe Rust EXISTS subplan planning driver (`src/agg/exists_plan.c`):
//! orchestrates `extend_shape`, `extend_test_dim`, `quals_of`, `collect_rel_on_clauses`,
//! `add_dims`, `main_unique`, `split`, and `collect_filter_dims`.

use std::collections::BTreeSet;

use sift_host::SiftError;

use crate::exists_plan::{
    EX_J_INNER_EQUI, EX_J_LEFT_EQUI, EX_J_RANGE_SMALL, EX_JQ_KEEP, EX_JQ_REJECT, EX_REL_PLAIN,
    ExDateRangeIr, ExEcIr, ExExtendPrecheckArgs, ExMainDimIr, ExProbeVarIr, ExRelIr, ExSjIr,
    ExTestDimIr, ExTestKeyIr, ExValidateTestDimsArgs, ex_classify_sub_rels,
    ex_disjoint_date_ranges, ex_extend_precheck, ex_main_unique, ex_plain_sub_ok,
    ex_route_join_qual, ex_star_preserves_dim, ex_sub_counts_check, ex_validate_test_dims,
};

/// Opaque PG pointer handle (`0` = null).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct ExPtr(pub u64);

/// Refusal codes emitted by `add_dims` / `extend_shape` / `extend_test_dim`.
pub const EX_REFUSE_MAX_DIMS: u8 = 1;
pub const EX_REFUSE_FILTER_RAISE: u8 = 2;
pub const EX_REFUSE_SUBQUERY_RAISE: u8 = 3;
pub const EX_REFUSE_CHILD_UNAVAIL: u8 = 4;
pub const EX_REFUSE_DIM_RAISE: u8 = 5;
pub const EX_REFUSE_DIM_BUDGET: u8 = 6;
pub const EX_REFUSE_WHERE_SHAPE: u8 = 7;

/// Pre-check metadata for `extend_shape` / `extend_test_dim`.
#[derive(Copy, Clone, Debug, Default)]
pub struct ExExtendMeta {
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
    pub sh_nd: i32,
}

/// Extracted sub-select query metadata.
#[derive(Clone, Debug, Default)]
pub struct ExSubMeta {
    pub query_ok: bool,
    pub volatile: bool,
    pub max_relid: usize,
    pub ecs: Vec<ExEcIr>,
    pub rels: Vec<ExRelIr>,
    pub sjs: Vec<ExSjIr>,
}

/// Summary of one `RestrictInfo` in `quals_of` / `collect_rel_on_clauses`.
#[derive(Copy, Clone, Debug, Default)]
pub struct ExClauseMeta {
    pub ri: ExPtr,
    pub pushed_down: bool,
    pub overlaps_plain: bool,
    pub any_inner_plain: bool,
    pub has_subplan_param: bool,
    pub in_rel_clause_relids: bool,
}

/// Grouped clause lists returned by `rel_on_and_base_clauses`.
pub type ExRelClauses = (Vec<ExClauseMeta>, Vec<ExClauseMeta>, Vec<ExClauseMeta>);

/// Aggregated post-validation payload returned by `test_dim_post_data`.
#[derive(Clone, Debug, Default)]
pub struct ExTestDimPost {
    pub fact_id: u32,
    pub elem_relid: u32,
    pub nmain: i32,
    pub td_dim: i32,
    pub has_resid: bool,
    pub dims: Vec<ExTestDimIr>,
    pub keys: Vec<ExTestKeyIr>,
    pub vars: Vec<ExProbeVarIr>,
}

/// Main-dim uniqueness payload returned by `main_dims_meta`.
pub type ExMainDimsMeta = (bool, Vec<(ExMainDimIr, Vec<ExDateRangeIr>)>);

/// Safe host trait bridging PG subplan/join primitives to `sift-ht::exists_driver`.
pub trait ExistsPlanHost {
    fn extend_meta(&mut self, is_td: bool) -> Result<ExExtendMeta, SiftError>;
    fn sub_meta(&mut self, plan_id: i32) -> Result<ExSubMeta, SiftError>;
    fn init_elem_and_map(
        &mut self,
        is_td: bool,
        elem_id: u32,
        lat_ids: &[u32],
    ) -> Result<bool, SiftError>;
    fn elem_base_quals(&mut self, is_td: bool, elem_id: u32) -> Result<bool, SiftError>;
    fn rel_join_quals(
        &mut self,
        rel_id: u32,
        plain_ids: &[u32],
        left_flags: &[bool],
    ) -> Result<Vec<ExClauseMeta>, SiftError>;
    fn push_root_resid(&mut self, is_td: bool, ri: ExPtr) -> Result<bool, SiftError>;
    fn rel_on_and_base_clauses(
        &mut self,
        rel_id: u32,
        is_left: bool,
    ) -> Result<ExRelClauses, SiftError>;
    fn add_one_dim(
        &mut self,
        is_td: bool,
        rel_id: u32,
        is_left: bool,
        is_plain: bool,
        ndims: i32,
        on_ris: &[ExPtr],
        base_ris: &[ExPtr],
    ) -> Result<u8, SiftError>;
    fn test_dim_post_data(&mut self) -> Result<ExTestDimPost, SiftError>;
    fn refuse(&mut self, code: u8) -> Result<(), SiftError>;
    fn main_dims_meta(&mut self) -> Result<ExMainDimsMeta, SiftError>;
    fn split_precheck_and_run(&mut self) -> Result<bool, SiftError>;
}

/// Runs `extend_shape` (`is_td=false`) or `extend_test_dim` (`is_td=true`) in safe Rust.
pub fn ex_run_extend<H: ExistsPlanHost>(h: &mut H, is_td: bool) -> Result<bool, SiftError> {
    let m = h.extend_meta(is_td)?;
    if !ex_extend_precheck(ExExtendPrecheckArgs {
        is_test_dim: is_td,
        has_sp: m.has_sp,
        sh_semi: m.sh_semi,
        sh_has_elem: m.sh_has_elem,
        sp_use_ht: m.sp_use_ht,
        sp_has_testexpr: m.sp_has_testexpr,
        args_match: m.args_match,
        plan_id: m.plan_id,
        has_ri: m.has_ri,
        ri_pushed: m.ri_pushed,
        ri_clone: m.ri_clone,
        ri_outer_empty: m.ri_outer_empty,
        closing_match: m.closing_match,
        any_other_preserves: m.any_other_preserves,
    }) {
        return Ok(false);
    }
    let sm = h.sub_meta(m.plan_id)?;
    if !ex_plain_sub_ok(sm.query_ok, sm.volatile, &sm.ecs) {
        return Ok(false);
    }
    let Some((elem_id, lat_ids, left_flags)) =
        ex_classify_sub_rels(&sm.rels, &sm.sjs, sm.max_relid)
    else {
        return Ok(false);
    };
    match ex_sub_counts_check(is_td, m.sh_nd, lat_ids.len()) {
        0 => return Ok(false),
        2 => {
            h.refuse(EX_REFUSE_MAX_DIMS)?;
            return Ok(false);
        }
        _ => {}
    }
    if !h.init_elem_and_map(is_td, elem_id, &lat_ids)? {
        return Ok(false);
    }
    let plain_ids: Vec<u32> = sm
        .rels
        .iter()
        .filter(|r| r.kind == EX_REL_PLAIN && lat_ids.contains(&r.relid))
        .map(|r| r.relid)
        .collect();
    let mut ok = h.elem_base_quals(is_td, elem_id)?;
    if ok {
        let mut seen = BTreeSet::new();
        let mut all_rels = Vec::with_capacity(1 + lat_ids.len());
        all_rels.push(elem_id);
        all_rels.extend_from_slice(&lat_ids);
        'outer: for rid in all_rels {
            for cl in h.rel_join_quals(rid, &plain_ids, &left_flags)? {
                if !seen.insert(cl.ri) {
                    continue;
                }
                match ex_route_join_qual(cl.pushed_down, cl.overlaps_plain, cl.any_inner_plain) {
                    EX_JQ_REJECT => {
                        ok = false;
                        break 'outer;
                    }
                    EX_JQ_KEEP if !h.push_root_resid(is_td, cl.ri)? => {
                        ok = false;
                        break 'outer;
                    }
                    _ => {}
                }
            }
        }
    }
    if ok {
        let ndims = m.sh_nd + lat_ids.len() as i32;
        for &rid in &lat_ids {
            let is_left = left_flags.get(rid as usize).copied().unwrap_or(false);
            let is_plain = plain_ids.contains(&rid);
            let (mut on_ris, mut base_ris) = (Vec::new(), Vec::new());
            if is_plain {
                let (jinfo, ecs, bases) = h.rel_on_and_base_clauses(rid, is_left)?;
                let mut seen = BTreeSet::new();
                for cl in jinfo {
                    if (is_left && cl.pushed_down) || !seen.insert(cl.ri) {
                        continue;
                    }
                    on_ris.push(cl.ri);
                }
                if !is_left {
                    for cl in ecs {
                        if !cl.in_rel_clause_relids || !seen.insert(cl.ri) {
                            continue;
                        }
                        on_ris.push(cl.ri);
                    }
                }
                for cl in bases {
                    if cl.has_subplan_param {
                        on_ris.push(cl.ri);
                    } else {
                        base_ris.push(cl.ri);
                    }
                }
            }
            let rc = h.add_one_dim(is_td, rid, is_left, is_plain, ndims, &on_ris, &base_ris)?;
            if rc != 0 {
                if rc != 255 {
                    h.refuse(rc)?;
                }
                ok = false;
                break;
            }
        }
    }
    if !ok {
        if !is_td {
            h.refuse(EX_REFUSE_WHERE_SHAPE)?;
        }
        return Ok(false);
    }
    if is_td {
        let post = h.test_dim_post_data()?;
        return Ok(ex_validate_test_dims(ExValidateTestDimsArgs {
            fact_relid: post.fact_id,
            elem_relid: post.elem_relid,
            nmain: post.nmain,
            td_dim: post.td_dim,
            has_resid: post.has_resid,
            dims: &post.dims,
            keys: &post.keys,
            vars: &post.vars,
        }));
    }
    let _ = (
        EX_J_INNER_EQUI,
        EX_J_LEFT_EQUI,
        EX_J_RANGE_SMALL,
        ex_star_preserves_dim(0),
    );
    Ok(true)
}

/// Runs `sift_agg_exists_main_unique` including `disjoint_values_ranges` in safe Rust.
pub fn ex_run_main_unique<H: ExistsPlanHost>(h: &mut H) -> Result<bool, SiftError> {
    let (semi, raw_dims) = h.main_dims_meta()?;
    let dims: Vec<ExMainDimIr> = raw_dims
        .into_iter()
        .map(|(mut d, ranges)| {
            if !ranges.is_empty() {
                d.range_disjoint = ex_disjoint_date_ranges(&ranges);
            }
            d
        })
        .collect();
    Ok(ex_main_unique(semi, &dims))
}
