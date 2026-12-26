//! Live C-ABI replacement for `src/agg/explain_stats.c` (51 LOC) and parallel stats
//! folding/summary helpers from `src/agg/par/node_pg.c`.

use core::ffi::c_char;

use crate::agg::exec::abi::spec::{
    CSiftAggExplainStats, CSiftAggScanStats, CSiftScanCacheStats, SIFT_CACHE_CLS_COUNT,
    SIFT_VET_NWHY,
};

/// C-ABI mirror of `SiftAggParWorkerStats` (`src/agg/par/par.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggParWorkerStats {
    pub morsels_stolen: u64,
    pub parts_scanned: u64,
    pub grans_scanned: u64,
    pub grans_pruned_zone: u64,
    pub grans_pruned_bloom: u64,
    pub grans_pruned_skip: u64,
    pub grans_pruned_search: u64,
    pub grans_pruned_tid: u64,
    pub grans_pruned_router: u64,
    pub l0_slabs_read: u64,
    pub bytes_compressed: u64,
    pub bytes_decoded: u64,
    pub cache_hits: [u64; SIFT_CACHE_CLS_COUNT],
    pub cache_misses: [u64; SIFT_CACHE_CLS_COUNT],
    pub coverage_direct: u64,
    pub coverage_parts: u64,
    pub coverage_granules: u64,
    pub coverage_residual: u64,
    pub grans_preagg: u64,
    pub grans_preagg_delta: u64,
    pub grans_preagg_super: u64,
    pub grans_preagg_net: u64,
    pub grans_except_read: u64,
    pub point_rows: u64,
    pub grans_pruned_dict: u64,
    pub cfilt_grans_total: u64,
    pub cfilt_grans_hit: u64,
    pub rows_scanned: u64,
    pub heap_reread_rows: u64,
    pub heap_vet_rows: u64,
    pub log_vet_rows: u64,
    pub heap_rows_dead: u64,
    pub heap_vet_blocks: u64,
    pub heap_vet_why: [u64; SIFT_VET_NWHY],
    pub aio_batches: u64,
    pub aio_blocks: u64,
    pub groups_emitted: u64,
    pub radix_parts_claimed: u64,
    pub radix_parts_spilled: u64,
    pub spill_bytes: u64,
    pub peak_mem_bytes: u64,
    pub topk_dropped: u64,
    pub workers: u64,
    pub dirty_rows: u64,
    #[cfg(feature = "testing")]
    pub dict_code_u32_decodes: u64,
    #[cfg(feature = "testing")]
    pub dict_code_i64_temps: u64,
    #[cfg(feature = "testing")]
    pub dict_str_view_allocs: u64,
    #[cfg(feature = "testing")]
    pub dict_group_batches: u64,
    #[cfg(feature = "testing")]
    pub dict_dist_batches: u64,
    #[cfg(feature = "testing")]
    pub dict_shared_batches: u64,
    #[cfg(feature = "testing")]
    pub pad: [u64; 3],
    #[cfg(not(feature = "testing"))]
    pub pad: [u64; 9],
}

/// C-ABI mirror of `SiftAggParSummary` (`src/agg/par/node.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggParSummary {
    pub strategy: *const c_char,
    pub ran: bool,
    pub escalated: bool,
    pub morsels_stolen: u64,
    pub radix_parts: u64,
    pub partial_recs: u64,
    pub partial_bytes: u64,
    pub rows_scanned: u64,
    pub grans_scanned: u64,
    pub grans_pruned_zone: u64,
    pub grans_pruned_bloom: u64,
    pub grans_pruned_skip: u64,
    pub grans_pruned_search: u64,
    pub grans_pruned_dict: u64,
    pub grans_pruned_tid: u64,
    pub grans_pruned_router: u64,
    pub l0_slabs_read: u64,
    pub bytes_compressed: u64,
    pub bytes_decoded: u64,
    pub cache: CSiftScanCacheStats,
    pub coverage_direct: u64,
    pub coverage_parts: u64,
    pub coverage_granules: u64,
    pub coverage_residual: u64,
    pub grans_preagg: u64,
    pub grans_preagg_delta: u64,
    pub grans_preagg_super: u64,
    pub grans_preagg_net: u64,
    pub grans_except_read: u64,
    pub point_rows: u64,
    pub heap_reread_rows: u64,
    pub heap_vet_rows: u64,
    pub log_vet_rows: u64,
    pub heap_rows_dead: u64,
    pub heap_vet_blocks: u64,
    pub heap_vet_why: [u64; SIFT_VET_NWHY],
    pub aio_batches: u64,
    pub aio_blocks: u64,
    pub topk_dropped: u64,
    pub workers: u64,
    pub dirty_rows: u64,
}

/// Copies scan counters from `SiftAggScanStats` into `SiftAggExplainStats`.
///
/// # Safety
/// `s` must point to a valid `SiftAggScanStats` and `ex` to a writable `SiftAggExplainStats`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_explain_scan_stats(
    s: *const CSiftAggScanStats,
    ex: *mut CSiftAggExplainStats,
) {
    if s.is_null() || ex.is_null() {
        return;
    }
    // SAFETY: `s` and `ex` are valid pointers to `SiftAggScanStats` and `SiftAggExplainStats`.
    let (s, ex) = unsafe { (&*s, &mut *ex) };
    ex.heap_vet_rows = s.heap_vet_rows;
    ex.heap_vet_blocks = s.heap_vet_blocks;
    ex.heap_rows_dead = s.heap_rows_dead;
    ex.log_vet_rows = s.log_vet_rows;
    ex.aio_batches = s.aio_batches;
    ex.aio_blocks = s.aio_blocks;
    ex.grans_scanned = s.grans;
    ex.grans_threaded = s.grans_threaded;
    ex.grans_replayed = s.grans_replayed;
    ex.grans_pruned_zone = s.grans_pruned_zone;
    ex.grans_pruned_bloom = s.grans_pruned_bloom;
    ex.src_filters = s.src_filters;
    ex.point_rows = s.point_rows;
    ex.grans_pruned_skip = s.grans_pruned_skip;
    ex.grans_pruned_dict = s.grans_pruned_dict;
    ex.grans_pruned_search = s.grans_pruned_search;
    ex.grans_pruned_tid = s.grans_pruned_tid;
    ex.grans_pruned_router = s.grans_pruned_router;
    ex.l0_slabs_read = s.l0_slabs_read;
    ex.bytes_compressed = s.bytes_compressed;
    ex.bytes_decoded = s.bytes_decoded;
    ex.window_granules = s.window_granules;
    ex.window_parts = s.window_parts;
    ex.window_batches = s.window_batches;
    ex.global_rollups_used = s.global_rollups_used;
    ex.unmerged_delta_parts = s.unmerged_delta_parts;
    ex.grans_preagg = s.grans_preagg;
    ex.grans_preagg_delta = s.grans_preagg_delta;
    ex.grans_preagg_super = s.grans_preagg_super;
    ex.grans_preagg_net = s.grans_preagg_net;
    ex.grans_except_read = s.grans_except_read;
    ex.grans_reread = s.grans_reread;
    ex.dict_mat_elems = s.dict_mat_elems;
    ex.xtest_elems_tested = s.xtest_elems_tested;
    ex.dim_probes = s.dim_probes;
    ex.sparse_decodes = s.sparse_decodes;
    ex.heap_vet_why = s.heap_vet_why;
    ex.cache = s.cache;
    ex.coverage = s.coverage;
    ex.derived_preagg_used = s.derived_preagg_used;
    ex.actual_preagg_oid = s.derived_preagg_oid;
    ex.actual_preagg_cube = s.derived_preagg_cube;
    ex.actual_preagg_cube_set = s.derived_preagg_cube_set;
}

/// Direct C-ABI implementation of `sift_agg_par_fold_stats` (`src/agg/par/node_pg.c`).
///
/// # Safety
/// `st`, `c`, and `s` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_fold_stats(
    st: *mut CSiftAggParWorkerStats,
    c: *const CSiftAggScanStats,
    s: *const CSiftAggScanStats,
) {
    if st.is_null() || c.is_null() || s.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid struct pointers.
    let (st, c, s) = unsafe { (&mut *st, &*c, &*s) };
    st.rows_scanned = st.rows_scanned.wrapping_add(c.rows.wrapping_sub(s.rows));
    st.grans_scanned = st.grans_scanned.wrapping_add(c.grans.wrapping_sub(s.grans));
    st.grans_pruned_zone = st
        .grans_pruned_zone
        .wrapping_add(c.grans_pruned_zone.wrapping_sub(s.grans_pruned_zone));
    st.grans_pruned_bloom = st
        .grans_pruned_bloom
        .wrapping_add(c.grans_pruned_bloom.wrapping_sub(s.grans_pruned_bloom));
    st.grans_pruned_skip = st
        .grans_pruned_skip
        .wrapping_add(c.grans_pruned_skip.wrapping_sub(s.grans_pruned_skip));
    st.grans_pruned_search = st
        .grans_pruned_search
        .wrapping_add(c.grans_pruned_search.wrapping_sub(s.grans_pruned_search));
    st.grans_pruned_dict = st
        .grans_pruned_dict
        .wrapping_add(c.grans_pruned_dict.wrapping_sub(s.grans_pruned_dict));
    st.grans_pruned_tid = st
        .grans_pruned_tid
        .wrapping_add(c.grans_pruned_tid.wrapping_sub(s.grans_pruned_tid));
    st.grans_pruned_router = st
        .grans_pruned_router
        .wrapping_add(c.grans_pruned_router.wrapping_sub(s.grans_pruned_router));
    st.l0_slabs_read = st
        .l0_slabs_read
        .wrapping_add(c.l0_slabs_read.wrapping_sub(s.l0_slabs_read));
    st.bytes_compressed = st
        .bytes_compressed
        .wrapping_add(c.bytes_compressed.wrapping_sub(s.bytes_compressed));
    st.bytes_decoded = st
        .bytes_decoded
        .wrapping_add(c.bytes_decoded.wrapping_sub(s.bytes_decoded));
    for i in 0..SIFT_CACHE_CLS_COUNT {
        st.cache_hits[i] =
            st.cache_hits[i].wrapping_add(c.cache.hits[i].wrapping_sub(s.cache.hits[i]));
        st.cache_misses[i] =
            st.cache_misses[i].wrapping_add(c.cache.misses[i].wrapping_sub(s.cache.misses[i]));
    }
    st.coverage_direct = st
        .coverage_direct
        .wrapping_add(c.coverage.direct.wrapping_sub(s.coverage.direct));
    st.coverage_parts = st
        .coverage_parts
        .wrapping_add(c.coverage.parts.wrapping_sub(s.coverage.parts));
    st.coverage_granules = st
        .coverage_granules
        .wrapping_add(c.coverage.granules.wrapping_sub(s.coverage.granules));
    st.coverage_residual = st
        .coverage_residual
        .wrapping_add(c.coverage.residual.wrapping_sub(s.coverage.residual));
    st.grans_preagg = st
        .grans_preagg
        .wrapping_add(c.grans_preagg.wrapping_sub(s.grans_preagg));
    st.grans_preagg_delta = st
        .grans_preagg_delta
        .wrapping_add(c.grans_preagg_delta.wrapping_sub(s.grans_preagg_delta));
    st.grans_preagg_super = st
        .grans_preagg_super
        .wrapping_add(c.grans_preagg_super.wrapping_sub(s.grans_preagg_super));
    st.grans_preagg_net = st
        .grans_preagg_net
        .wrapping_add(c.grans_preagg_net.wrapping_sub(s.grans_preagg_net));
    st.grans_except_read = st
        .grans_except_read
        .wrapping_add(c.grans_except_read.wrapping_sub(s.grans_except_read));
    st.point_rows = st
        .point_rows
        .wrapping_add(c.point_rows.wrapping_sub(s.point_rows));
    st.heap_reread_rows = st
        .heap_reread_rows
        .wrapping_add(c.heap_reread_rows.wrapping_sub(s.heap_reread_rows));
    st.heap_vet_rows = st
        .heap_vet_rows
        .wrapping_add(c.heap_vet_rows.wrapping_sub(s.heap_vet_rows));
    st.log_vet_rows = st
        .log_vet_rows
        .wrapping_add(c.log_vet_rows.wrapping_sub(s.log_vet_rows));
    st.heap_rows_dead = st
        .heap_rows_dead
        .wrapping_add(c.heap_rows_dead.wrapping_sub(s.heap_rows_dead));
    st.heap_vet_blocks = st
        .heap_vet_blocks
        .wrapping_add(c.heap_vet_blocks.wrapping_sub(s.heap_vet_blocks));
    for w in 0..SIFT_VET_NWHY {
        st.heap_vet_why[w] =
            st.heap_vet_why[w].wrapping_add(c.heap_vet_why[w].wrapping_sub(s.heap_vet_why[w]));
    }
    st.aio_batches = st
        .aio_batches
        .wrapping_add(c.aio_batches.wrapping_sub(s.aio_batches));
    st.aio_blocks = st
        .aio_blocks
        .wrapping_add(c.aio_blocks.wrapping_sub(s.aio_blocks));
    st.dirty_rows = st
        .dirty_rows
        .wrapping_add(c.dirty_rows.wrapping_sub(s.dirty_rows));
}

/// Fills `SiftAggParSummary` from `SiftAggParWorkerStats` + node metadata (`sift_agg_par_node_summary`).
///
/// # Safety
/// `t` and `o` must be valid pointers.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_par_worker_to_summary(
    strategy: *const c_char,
    ran: bool,
    escalated: bool,
    radix_parts: u64,
    ring_recs: u64,
    ring_bytes: u64,
    t: *const CSiftAggParWorkerStats,
    o: *mut CSiftAggParSummary,
) {
    if t.is_null() || o.is_null() {
        return;
    }
    // SAFETY: `t` and `o` are valid.
    let (t, o) = unsafe { (&*t, &mut *o) };
    *o = CSiftAggParSummary {
        strategy,
        ran,
        escalated,
        morsels_stolen: t.morsels_stolen,
        radix_parts,
        partial_recs: ring_recs,
        partial_bytes: ring_bytes,
        rows_scanned: t.rows_scanned,
        grans_scanned: t.grans_scanned,
        grans_pruned_zone: t.grans_pruned_zone,
        grans_pruned_bloom: t.grans_pruned_bloom,
        grans_pruned_skip: t.grans_pruned_skip,
        grans_pruned_search: t.grans_pruned_search,
        grans_pruned_dict: t.grans_pruned_dict,
        grans_pruned_tid: t.grans_pruned_tid,
        grans_pruned_router: t.grans_pruned_router,
        l0_slabs_read: t.l0_slabs_read,
        bytes_compressed: t.bytes_compressed,
        bytes_decoded: t.bytes_decoded,
        cache: CSiftScanCacheStats {
            hits: t.cache_hits,
            misses: t.cache_misses,
        },
        coverage_direct: t.coverage_direct,
        coverage_parts: t.coverage_parts,
        coverage_granules: t.coverage_granules,
        coverage_residual: t.coverage_residual,
        grans_preagg: t.grans_preagg,
        grans_preagg_delta: t.grans_preagg_delta,
        grans_preagg_super: t.grans_preagg_super,
        grans_preagg_net: t.grans_preagg_net,
        grans_except_read: t.grans_except_read,
        point_rows: t.point_rows,
        heap_reread_rows: t.heap_reread_rows,
        heap_vet_rows: t.heap_vet_rows,
        log_vet_rows: t.log_vet_rows,
        heap_rows_dead: t.heap_rows_dead,
        heap_vet_blocks: t.heap_vet_blocks,
        heap_vet_why: t.heap_vet_why,
        aio_batches: t.aio_batches,
        aio_blocks: t.aio_blocks,
        topk_dropped: t.topk_dropped,
        workers: t.workers,
        dirty_rows: t.dirty_rows,
    };
}

/// Folds `SiftAggParSummary` into `SiftAggExplainStats` (`sift_agg_par_node_explain`).
///
/// # Safety
/// `ps` and `ex` must be valid pointers.
pub(crate) unsafe fn sift_rs_par_summary_to_explain(
    ps: *const CSiftAggParSummary,
    ex: *mut CSiftAggExplainStats,
) {
    if ps.is_null() || ex.is_null() {
        return;
    }
    // SAFETY: `ps` and `ex` are valid.
    let (ps, ex) = unsafe { (&*ps, &mut *ex) };
    ex.par_strategy = ps.strategy;
    ex.par_ran = ps.ran;
    ex.par_escalated = ps.escalated;
    ex.grans_scanned += ps.grans_scanned;
    ex.grans_pruned_zone += ps.grans_pruned_zone;
    ex.grans_pruned_bloom += ps.grans_pruned_bloom;
    ex.grans_pruned_skip += ps.grans_pruned_skip;
    ex.grans_pruned_search += ps.grans_pruned_search;
    ex.grans_pruned_dict += ps.grans_pruned_dict;
    ex.grans_pruned_tid += ps.grans_pruned_tid;
    ex.grans_pruned_router += ps.grans_pruned_router;
    ex.l0_slabs_read += ps.l0_slabs_read;
    ex.bytes_compressed += ps.bytes_compressed;
    ex.bytes_decoded += ps.bytes_decoded;
    for i in 0..SIFT_CACHE_CLS_COUNT {
        ex.cache.hits[i] += ps.cache.hits[i];
        ex.cache.misses[i] += ps.cache.misses[i];
    }
    ex.coverage.direct += ps.coverage_direct;
    ex.coverage.parts += ps.coverage_parts;
    ex.coverage.granules += ps.coverage_granules;
    ex.coverage.residual += ps.coverage_residual;
    ex.grans_preagg += ps.grans_preagg;
    ex.grans_preagg_delta += ps.grans_preagg_delta;
    ex.grans_preagg_super += ps.grans_preagg_super;
    ex.grans_preagg_net += ps.grans_preagg_net;
    ex.grans_except_read += ps.grans_except_read;
    ex.point_rows += ps.point_rows;
    ex.heap_vet_rows += ps.heap_vet_rows;
    ex.log_vet_rows += ps.log_vet_rows;
    ex.heap_rows_dead += ps.heap_rows_dead;
    ex.heap_vet_blocks += ps.heap_vet_blocks;
    for w in 0..SIFT_VET_NWHY {
        ex.heap_vet_why[w] += ps.heap_vet_why[w];
    }
    ex.aio_batches += ps.aio_batches;
    ex.aio_blocks += ps.aio_blocks;
    ex.par_morsels_stolen = ps.morsels_stolen;
    ex.par_radix_parts = ps.radix_parts;
    ex.par_partial_recs = ps.partial_recs;
    ex.par_partial_bytes = ps.partial_bytes;
}

/// Finalizes execution budget peaks, planned preagg OID, and shared dictionary
/// counters on `SiftAggExplainStats` for `exec_agg_explain`.
///
/// # Safety
/// `ex` must be valid; `comp_peak` must cover `SIFT_AMEM_COUNT` elements when `budget_peak > 0`.
pub unsafe extern "C" fn sift_rs_explain_merge_budget(
    ex: *mut CSiftAggExplainStats,
    budget_total: u64,
    budget_peak: u64,
    comp_peak: *const u64,
    planned_preagg_oid: u32,
) {
    if ex.is_null() {
        return;
    }
    // SAFETY: `ex` is valid.
    let ex = unsafe { &mut *ex };
    if budget_peak > 0 {
        if budget_peak > ex.peak_mem_bytes {
            ex.peak_mem_bytes = budget_peak;
        }
        if budget_total > 0 && budget_total != u64::MAX {
            ex.budget_mem_bytes = budget_total;
        }
        if !comp_peak.is_null() {
            // SAFETY: caller provides `SIFT_AMEM_COUNT` readable `u64` elements.
            let src = unsafe { core::slice::from_raw_parts(comp_peak, ex.mem_comp_peak.len()) };
            ex.mem_comp_peak.copy_from_slice(src);
        }
    }
    ex.planned_preagg_oid = planned_preagg_oid;
    ex.dict_shared_hits = ex.cache.hits[3] as i64;
    ex.dict_shared_misses = ex.cache.misses[3] as i64;
}
