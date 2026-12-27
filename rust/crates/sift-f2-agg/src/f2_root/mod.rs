//! Safe Rust stateful engines and algorithms for `src/col/f2/*.c` root files:
//! - [`cache_plan`]: plan snapshot partition-ID table, list reuse, card-view staleness,
//!   fingerprinting, directory admission, scope-map merge/bisect, and part-count aggregation
//!   (`cache.c`, `cache_views.c`)
//! - [`pack_plan`]: tiny-part packing survey filter, source-page counting, lock-ordered
//!   partition grouping, batching, and swap-descriptor matching (`pack.c`)
//! - [`order_choices`]: `key_order = 'auto'` sampling/scoring and `index_choices` tallying
//!   (`order.c`, `choices.c`)
//! - [`par_pin_state`]: parallel scan span coalescing, window budgeting, and `SiftPinWin`
//!   zone/refusal/slab state machine (`par.c`, `pin_win.c`).

pub mod cache_plan;
pub mod check_aux_preagg;
pub mod check_chunks;
pub mod check_sections;
pub mod order_choices;
pub mod pack_plan;
pub mod par_pin_state;
