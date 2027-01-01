//! `EXPLAIN` output for the Top-N scan node.

use crate::abi::pg_leaves::{fast_phase, pwt_pg_entry};
use crate::abi::win_topn::CSiftAggTopNSpec;
use crate::gpu::query_api::sift_agg_gpu_explain;
use crate::host::{
    sift_agg_explain_count, sift_agg_explain_index, sift_explain_begin, sift_explain_end, sift_explain_int,
    sift_explain_resource, sift_progress_explain,
};
use crate::topn::node::TopNRun;
use crate::topn::plan::{topn_bound, topn_explain};
use crate::topn::won::WonRows;
use core::ffi::CStr;
use core::ptr;
use sift_abi::PgExplainState;
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_XI_KEEP;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::executor::Explain;
use sift_pg_base::pg::{PgError, guard};

pub(super) fn explain_node(
    spec: &CSiftAggTopNSpec,
    run: Option<&TopNRun>,
    out: &PgExplainState,
) -> Result<(), PgError> {
    let (es, analyze, verbose) = (out.as_ptr(), out.analyze(), out.verbose());
    // SAFETY: `es` is live and `spec` is owned by the node.
    guard(|| unsafe { sift_agg_explain_index(es, spec.indexoid, spec.is_table) })?;
    // SAFETY: the plan keeps `limit` and `offset`.
    let bound = unsafe { topn_bound(PgRef::from_raw(spec.limit.cast()), PgRef::from_raw(spec.offset.cast())) };
    // SAFETY: `es` is live and `spec.desc` came from `topn_desc`.
    unsafe { topn_explain(es, spec.desc, bound, false, spec.with_ties)? };
    if verbose && !spec.serial_because.is_null() {
        // SAFETY: `serial_because` is a static C string or allocated in the plan's memory.
        out.text(c"Parallel Restriction", unsafe { CStr::from_ptr(spec.serial_because) })?;
    }
    if let Some(run) = run {
        // SAFETY: `run.gpu` and `es` are live.
        guard(|| unsafe { sift_agg_gpu_explain(&raw const run.gpu, es) })?;
    }
    let resources = run.map_or(ptr::null(), |run| run.resources.cast_const());
    if !resources.is_null() || (!analyze && !spec.is_table) {
        // SAFETY: `es` is live and `resources` is null or belongs to the run.
        guard(|| unsafe { sift_progress_explain(es, fast_phase(18) as i32, resources.cast()) })?;
    }
    if let Some(won) = run.and_then(TopNRun::won) {
        if won.source().global_order() {
            out.text(c"Read Order", c"Global index order")?;
        }
        if analyze && let Some(fetches) = won.source().fetches()? {
            // SAFETY: `es` is live.
            unsafe { explain_fetches(es, fetches)? };
        }
        explain_tournament(out, spec.rows, won, verbose)?;
    }
    Ok(())
}

fn explain_tournament(out: &PgExplainState, rows: u64, won: &WonRows, verbose: bool) -> Result<(), SiftError> {
    let es = out.as_ptr();
    let stats = won.stats()?;
    let skips = won.source().skip_stats();
    let count = |label: &CStr, value: u64| -> Result<(), SiftError> {
        // SAFETY: `es` is live and `label` is a static C string.
        Ok(guard(|| unsafe { sift_agg_explain_count(es, label.as_ptr(), value as i64) })?)
    };
    if verbose && stats.frontier_capacity != 0 {
        if stats.unsorted_granules != 0 {
            // SAFETY: `es` is live.
            guard(|| unsafe { sift_explain_resource(es, fast_phase(17) as i32) })?;
        }
        count(c"Frontier Tokens", u64::from(stats.frontier_tokens))?;
        count(c"Frontier Capacity", u64::from(stats.frontier_capacity))?;
        count(c"Frontier Pushes", stats.frontier_pushes)?;
        count(c"Frontier Pops", stats.frontier_pops)?;
        count(c"Frontier Comparisons", stats.frontier_comparisons)?;
        count(c"Frontier Bytes", stats.frontier_bytes as u64)?;
        count(c"Source Metadata Bytes", stats.source_bytes as u64)?;
        count(c"Source Live Bytes", stats.source_live as u64)?;
        count(c"Tie Buffer Bytes", stats.tie_bytes as u64)?;
        count(c"Unsorted Granules", stats.unsorted_granules)?;
        count(c"Key Rows", stats.key_rows)?;
        if stats.simd_pruned_rows > 0 {
            count(c"Top-N SIMD Pruned Rows", stats.simd_pruned_rows)?;
        }
        if stats.secondary_rows_decoded > 0 {
            count(c"Secondary Key Rows Decoded", stats.secondary_rows_decoded)?;
        }
    }
    count(c"Top-N Candidate Rows", rows)?;
    count(c"Partitions Skipped", stats.partitions_pruned + skips.partitions)?;
    count(c"Storage Parts Skipped", stats.parts_pruned + skips.parts)?;
    count(c"Granules Scanned", stats.granules_scanned)?;
    count(c"Granules Pruned", stats.granules_pruned + skips.granules)
}

unsafe fn explain_fetches(es: *mut PgExplainState, n: u64) -> Result<(), SiftError> {
    // SAFETY: `es` is live for the duration of EXPLAIN.
    Ok(guard(|| unsafe {
        let mut ln = [0u64; 16];
        sift_explain_begin(ln.as_mut_ptr().cast(), es, c"Ordered Read".as_ptr());
        sift_explain_int(
            ln.as_mut_ptr().cast(),
            c"Heap Fetches".as_ptr(),
            ptr::null(),
            c"heap fetches".as_ptr(),
            n as i64,
            SIFT_XI_KEEP,
        );
        sift_explain_end(ln.as_mut_ptr().cast());
    })?)
}

pub unsafe fn sift_agg_topn_explain_fetches(es: *mut PgExplainState, n: u64) {
    unsafe {
        pwt_pg_entry(|| explain_fetches(es, n));
    }
}
