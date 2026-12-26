//! Live C-ABI cutover for root `src/col/*.c`, `src/col/shred/**`,
//! And `src/col/f2/{gpu,kll,prefetch}/**`.
//!
//! Portable modules (`compress`, `shred_abi`, `shred_core`, `shred_exports`)
//! Are compiled under both `host-pg` and `host-embed`; PostgreSQL-specific
//! Modules are gated by `#[cfg(feature = "host-pg")]`.

pub mod compress;
pub mod shred_abi;
pub mod shred_core;
pub mod shred_exports;

#[cfg(feature = "host-pg")]
pub mod am_host_a;
#[cfg(feature = "host-pg")]
pub mod am_host_a2;
#[cfg(feature = "host-pg")]
pub mod am_host_a3;
#[cfg(feature = "host-pg")]
pub mod am_host_b;
#[cfg(feature = "host-pg")]
pub mod am_host_b2;
#[cfg(feature = "host-pg")]
pub mod am_host_b3;
#[cfg(feature = "host-pg")]
pub mod am_sql;
#[cfg(feature = "host-pg")]
pub mod am_tramps;
#[cfg(feature = "host-pg")]
pub mod am_tramps_b;
#[cfg(feature = "host-pg")]
pub mod am_tramps_c;
#[cfg(feature = "host-pg")]
pub mod col_admin;
#[cfg(feature = "host-pg")]
pub mod col_fold_driver;
#[cfg(feature = "host-pg")]
pub mod col_names_driver;
#[cfg(feature = "host-pg")]
pub mod gpu_chunk;
#[cfg(feature = "host-pg")]
pub mod gpu_plan;
#[cfg(feature = "host-pg")]
pub mod gpu_plan_ops;
#[cfg(feature = "host-pg")]
pub mod gran_host;
#[cfg(feature = "host-pg")]
pub mod gran_host_ops;
#[cfg(feature = "host-pg")]
pub mod gran_host_ops_b;
#[cfg(feature = "host-pg")]
pub mod gran_tramps;
#[cfg(feature = "host-pg")]
pub mod gran_tramps_b;
#[cfg(feature = "host-pg")]
pub mod kll_f2;
#[cfg(feature = "host-pg")]
pub mod kll_sql;
#[cfg(feature = "host-pg")]
pub mod ks_host;
#[cfg(feature = "host-pg")]
pub mod ks_host_b;
#[cfg(feature = "host-pg")]
pub mod names_host;
#[cfg(feature = "host-pg")]
pub mod pg_prim;
#[cfg(feature = "host-pg")]
pub mod prefetch_pg;
#[cfg(feature = "host-pg")]
pub mod scope_decl;
#[cfg(feature = "host-pg")]
pub mod scope_host_a;
#[cfg(feature = "host-pg")]
pub mod scope_host_a2;
#[cfg(feature = "host-pg")]
pub mod scope_host_a3;
#[cfg(feature = "host-pg")]
pub mod scope_host_b;
#[cfg(feature = "host-pg")]
pub mod scope_host_b2;
#[cfg(feature = "host-pg")]
pub mod scope_journal;
#[cfg(feature = "host-pg")]
pub mod scope_make;
#[cfg(feature = "host-pg")]
pub mod scope_stale;
#[cfg(feature = "host-pg")]
pub mod scope_tramps;
#[cfg(feature = "host-pg")]
pub mod shred_host;
#[cfg(feature = "host-pg")]
pub mod shred_host_b;
#[cfg(feature = "host-pg")]
pub mod shred_pg;
#[cfg(feature = "host-pg")]
pub mod shred_recheck;
#[cfg(feature = "host-pg")]
pub mod suggest_walk;
#[cfg(all(feature = "host-pg", feature = "testing"))]
pub mod test_f1_sql_a;
#[cfg(all(feature = "host-pg", feature = "testing"))]
pub mod test_f1_sql_b;
#[cfg(all(feature = "host-pg", feature = "testing"))]
pub mod test_f1_sql_b_exec;
#[cfg(all(feature = "host-pg", feature = "testing"))]
pub mod test_granule;
#[cfg(all(feature = "host-pg", feature = "testing"))]
pub mod test_gucs;
#[cfg(all(feature = "host-pg", feature = "testing"))]
pub mod test_misc_pg;
#[cfg(all(feature = "host-pg", feature = "testing"))]
pub mod test_misc_pg_b;
#[cfg(all(feature = "host-pg", feature = "testing"))]
pub mod test_misc_pg_c;
#[cfg(all(feature = "host-pg", feature = "testing"))]
pub mod test_shred;
#[cfg(feature = "host-pg")]
pub mod track_hear;
#[cfg(feature = "host-pg")]
pub mod track_host;
#[cfg(feature = "host-pg")]
pub mod track_swap;
#[cfg(feature = "host-pg")]
pub mod types_host;
#[cfg(feature = "host-pg")]
pub mod types_host_b;
