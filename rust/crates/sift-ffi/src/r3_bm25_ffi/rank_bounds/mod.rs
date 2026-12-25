//! Portable Rust replacement for `src/bm25/bounds.c` (deleted).
//!
//! Opens a `Ranker`, builds per-segment cursors and bound tables, selects the
//! walk mode (`BATCH_BMW`, `MAXSCORE_SB`, `CONJUNCTIVE`), materializes/sorts
//! `Unit`s when needed, and attaches parallel search state.

mod open;
pub(crate) mod units;

pub(crate) use open::rank_widen_rs;
pub use open::{sift_rs_r3_rank_begin, sift_rs_r3_rank_parallel};
pub(crate) use units::{
    cand_iter_init_rs, cand_iter_next_rs, cand_sb_count_rs, leaf_bound_at_rs, rank_sort_units_rs,
    term_bound_find_rs, unit_cmp_rs, unit_make_rs,
};
