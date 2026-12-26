pub(crate) mod plan {
    pub(crate) use sift_pg_agg_plan::plan::{
        scope::{col_keys as col_scope_keys, keymap as agg2_scope_keymap},
        unnest::cursor as unnest_core,
    };
}
