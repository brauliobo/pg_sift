#![cfg(feature = "host-pg")]
pub mod cells;
pub mod cursor;
pub mod elements;
pub mod elements_quals;
pub mod exists;
pub mod host;
pub mod host_plan;
pub mod jsonb;
pub mod jsonb_seed;
pub mod late;
pub mod month_shift;
pub mod pairs;
pub mod pairs_api;
pub mod pairs_emit;
pub mod path;
pub mod path_filter;
pub mod plan;
pub mod plan_cost;
pub mod recordset;
pub mod rules;
pub mod test_dim_exec;
pub mod test_dim_plan;
pub mod test_eval;

#[inline]
pub(super) fn elem_is_late(el: &sift_pg_agg_abi::agg::CSiftAggXElem, slot: core::ffi::c_int) -> bool {
    use crate::plan::abi::unnest::{SAGG_E_MEMBERS, SAGG_V_RAW, SIFT_AGG_ORD_LEAF};
    use crate::plan::consts::SAGG_E_EACH;
    use sift_abi::pg::TEXTOID;
    let Ok(su) = usize::try_from(slot) else {
        return false;
    };
    su < el.col_leaf.len()
        && el.col_leaf[su] != SIFT_AGG_ORD_LEAF
        && if el.r#fn >= SAGG_E_EACH {
            slot == 1 && el.vread != SAGG_V_RAW
        } else {
            el.r#fn == SAGG_E_MEMBERS && el.col_type[su] != TEXTOID
        }
}

#[inline]
pub(super) fn late_elem_mask(el: &sift_pg_agg_abi::agg::CSiftAggXElem) -> u64 {
    let nc = el.ncols.clamp(0, 64);
    (0..nc).fold(0u64, |m, i| if elem_is_late(el, i) { m | (1u64 << (i as u32)) } else { m })
}

pub type NodeList<'pg> = sift_pg_base::pg::borrow::PgListRef<'pg, sift_abi::PgNode>;

pub type PlanResult<T> = Result<T, sift_host::SiftError>;
