//! Two-level preagg folding, parallel granule batching & worker reduction (`two_preagg.c`, `two_preagg_par.c`).

pub(crate) mod par;
pub(crate) mod par_batch;
pub(crate) mod try_gran;
pub(crate) mod try_gran_exec;
