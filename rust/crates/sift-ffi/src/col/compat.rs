//! Transitional module aliases preserving legacy `crate::r3_col_ffi::*` paths.

#![allow(unused_imports)]

pub use crate::col::compress;
pub use crate::col::shred::{abi as shred_abi, core as shred_core, exports as shred_exports};

#[cfg(feature = "host-pg")]
pub use crate::col::{
    admin as col_admin,
    am::{
        host_a as am_host_a, host_a2 as am_host_a2, host_a3 as am_host_a3, host_b as am_host_b,
        host_b2 as am_host_b2, host_b3 as am_host_b3, sql as am_sql, tramps as am_tramps,
        tramps_b as am_tramps_b, tramps_c as am_tramps_c,
    },
    f2::{gpu_chunk, gpu_plan, gpu_plan_ops, kll as kll_f2, kll_sql, prefetch as prefetch_pg},
    fold_driver as col_fold_driver,
    gran::{
        host as gran_host, host_ops as gran_host_ops, host_ops_b as gran_host_ops_b,
        tramps as gran_tramps, tramps_b as gran_tramps_b,
    },
    ks_host, ks_host_b, names_driver as col_names_driver, names_host, pg_prim,
    scope::{
        decl as scope_decl, host_a as scope_host_a, host_a2 as scope_host_a2,
        host_a3 as scope_host_a3, host_b as scope_host_b, host_b2 as scope_host_b2,
        journal as scope_journal, make as scope_make, stale as scope_stale, tramps as scope_tramps,
    },
    shred::{host as shred_host, host_b as shred_host_b, pg as shred_pg, recheck as shred_recheck},
    suggest_walk,
    track::{hear as track_hear, host as track_host, swap as track_swap},
    types_host, types_host_b,
};

#[cfg(all(feature = "host-pg", feature = "testing"))]
pub use crate::col::test::{
    f1_sql_a as test_f1_sql_a, f1_sql_b as test_f1_sql_b, f1_sql_b_exec as test_f1_sql_b_exec,
    granule as test_granule, gucs as test_gucs, misc_pg as test_misc_pg,
    misc_pg_b as test_misc_pg_b, misc_pg_c as test_misc_pg_c, shred as test_shred,
};
