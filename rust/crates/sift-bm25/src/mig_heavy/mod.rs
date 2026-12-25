//! Stateful BM25 algorithms of the PostgreSQL executor, build and facet paths. Every host effect goes through a
//! trait, so the algorithms run against plain values in tests.

pub mod build_runs;
pub mod facet_rls;
pub mod keyed;
pub mod semi_set;
pub mod unique;
