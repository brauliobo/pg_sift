#[cfg(feature = "host-pg")]
pub mod cells;
#[cfg(feature = "host-pg")]
pub mod cursor;
#[cfg(feature = "host-pg")]
pub mod elements;
#[cfg(feature = "host-pg")]
pub mod elements_quals;
#[cfg(feature = "host-pg")]
pub mod exists;
#[cfg(feature = "host-pg")]
pub mod host;
#[cfg(feature = "host-pg")]
pub mod host_plan;
#[cfg(feature = "host-pg")]
pub mod jsonb;
#[cfg(feature = "host-pg")]
pub mod jsonb_seed;
#[cfg(feature = "host-pg")]
pub mod late;
#[cfg(feature = "host-pg")]
pub mod month_shift;
#[cfg(feature = "host-pg")]
pub mod pairs;
#[cfg(feature = "host-pg")]
pub mod pairs_api;
#[cfg(feature = "host-pg")]
pub mod pairs_emit;
#[cfg(feature = "host-pg")]
pub mod path;
#[cfg(feature = "host-pg")]
pub mod path_filter;
#[cfg(feature = "host-pg")]
pub mod plan;
#[cfg(feature = "host-pg")]
pub mod plan_cost;
#[cfg(feature = "host-pg")]
pub mod recordset;
#[cfg(feature = "host-pg")]
pub mod rules;
#[cfg(feature = "host-pg")]
pub mod test_dim_exec;
#[cfg(feature = "host-pg")]
pub mod test_dim_plan;
#[cfg(feature = "host-pg")]
pub mod test_eval;

#[cfg(feature = "host-pg")]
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

#[cfg(feature = "host-pg")]
#[inline]
pub(super) fn late_elem_mask(el: &sift_pg_agg_abi::agg::CSiftAggXElem) -> u64 {
    let nc = el.ncols.clamp(0, 64);
    (0..nc).fold(0u64, |m, i| if elem_is_late(el, i) { m | (1u64 << (i as u32)) } else { m })
}
