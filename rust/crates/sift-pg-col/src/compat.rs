//! Transitional module aliases preserving legacy `crate::r3_col_ffi::*` paths.

#![allow(unused_imports)]

pub use crate::compress;
pub use crate::{
    shred::abi as shred_abi, shred::core as shred_core, shred::exports as shred_exports,
};

#[cfg(feature = "host-pg")]
pub use crate::{
    admin as col_admin, am::host_a as am_host_a, am::host_a2 as am_host_a2,
    am::host_a3 as am_host_a3, am::host_b as am_host_b, am::host_b2 as am_host_b2,
    am::host_b3 as am_host_b3, am::sql as am_sql, am::tramps as am_tramps,
    am::tramps_b as am_tramps_b, am::tramps_c as am_tramps_c, f2::gpu_chunk, f2::gpu_plan,
    f2::gpu_plan_ops, f2::kll as kll_f2, f2::kll_sql, f2::prefetch as prefetch_pg,
    fold_driver as col_fold_driver, gran::host as gran_host, gran::host_ops as gran_host_ops,
    gran::host_ops_b as gran_host_ops_b, gran::tramps as gran_tramps,
    gran::tramps_b as gran_tramps_b, ks_host, ks_host_b, names_driver as col_names_driver,
    names_host, pg_prim, scope::decl as scope_decl, scope::host_a as scope_host_a,
    scope::host_a2 as scope_host_a2, scope::host_a3 as scope_host_a3,
    scope::host_b as scope_host_b, scope::host_b2 as scope_host_b2,
    scope::journal as scope_journal, scope::make as scope_make, scope::stale as scope_stale,
    scope::tramps as scope_tramps, shred::host as shred_host, shred::host_b as shred_host_b,
    shred::pg as shred_pg, shred::recheck as shred_recheck, suggest_walk,
    track::hear as track_hear, track::host as track_host, track::swap as track_swap, types_host,
    types_host_b,
};

#[cfg(all(feature = "host-pg", feature = "testing"))]
pub use crate::{
    test::f1_sql_a as test_f1_sql_a, test::f1_sql_b as test_f1_sql_b,
    test::f1_sql_b_exec as test_f1_sql_b_exec, test::granule as test_granule,
    test::gucs as test_gucs, test::misc_pg as test_misc_pg, test::misc_pg_b as test_misc_pg_b,
    test::misc_pg_c as test_misc_pg_c, test::shred as test_shred,
};
