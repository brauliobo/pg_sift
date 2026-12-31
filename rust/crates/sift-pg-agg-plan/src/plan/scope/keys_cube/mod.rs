#[cfg(feature = "host-pg")]
pub mod counts;
#[cfg(feature = "host-pg")]
pub mod dim_expr;
#[cfg(feature = "host-pg")]
pub mod given_keys;
#[cfg(feature = "host-pg")]
pub mod keys;
#[cfg(feature = "host-pg")]
pub mod list_cube;
#[cfg(feature = "host-pg")]
mod two_level;
#[cfg(feature = "host-pg")]
mod two_level_ad;
#[cfg(feature = "host-pg")]
mod two_level_arm;
#[cfg(feature = "host-pg")]
mod two_level_dim;
#[cfg(feature = "host-pg")]
mod two_level_lookup;
#[cfg(feature = "host-pg")]
mod two_level_mat_cte;
#[cfg(feature = "host-pg")]
mod two_level_mat_cte_arm;
#[cfg(feature = "host-pg")]
mod two_level_outer;
#[cfg(feature = "host-pg")]
mod two_level_union;
#[cfg(feature = "host-pg")]
pub(super) use two_level::{KIND_PERIOD, QUERY_HAS_SET_RETURNING, ST_SETOP, query_plain_select_shape, selects_only};
#[inline]
pub fn mm_test(w: &[u64; 2], bit: u32) -> bool {
    let idx = (bit >> 6) as usize;
    idx < 2 && ((w[idx] >> (bit & 63)) & 1) != 0
}
