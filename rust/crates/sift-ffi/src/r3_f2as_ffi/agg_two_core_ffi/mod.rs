//! Two-level preagg core runtime: ABI mirrors, PG leaf imports, companion/lookup/gran-set
//! execution (`comp`), and spine/jexpr/key emission (`spine`).

pub(crate) mod abi;
pub(crate) mod abi_ops;
pub(crate) mod comp;
pub(crate) mod comp_exec;
pub(crate) mod pg;
pub(crate) mod spine;
pub(crate) mod spine_emit;

pub use comp::{sift_two_payload_equal, two_preagg_gran_set_new, two_preagg_lookup_distinct_ok};
pub use spine::{
    sift_rs_two_preagg_alloc_key_vec, sift_rs_two_preagg_spine_close,
    sift_rs_two_preagg_spine_init, two_preagg_find_month_leaf, two_preagg_joins_ok,
};
pub use spine_emit::{sift_rs_two_preagg_const_keys, sift_two_put_int, sift_two_put_payload};
