use crate::abi::spec::{
    CSiftAggExplainStats, CSiftAggScanStats, CSiftScanCacheStats, SIFT_CACHE_CLS_COUNT, SIFT_VET_NWHY,
};
use core::ffi::c_char;
/// C-ABI mirror of `SiftAggParWorkerStats` (`src/agg/gen/gen.h`).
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
sift_pg_base::from_zeros!(CSiftAggParWorkerStats);
/// C-ABI mirror of `SiftAggParSummary` (`src/agg/par/ffi.h`).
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
sift_pg_base::from_zeros!(CSiftAggParSummary);
pub fn sift_agg_explain_scan_stats(s: &CSiftAggScanStats, ex: &mut CSiftAggExplainStats) {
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
macro_rules! fold_scan_stat_fields {
    ($dst:expr, $src:expr, $add:expr, [$($field:ident),* $(,)?]) => {
        $( $add(&mut $dst.$field, $src.$field); )*
    };
}

pub fn sift_agg_par_fold_stats(st: &mut CSiftAggParWorkerStats, c: &CSiftAggScanStats, s: &CSiftAggScanStats) {
    let add_delta = |dst: &mut u64, cur: u64, start: u64| *dst = dst.wrapping_add(cur.wrapping_sub(start));
    add_delta(&mut st.rows_scanned, c.rows, s.rows);
    add_delta(&mut st.grans_scanned, c.grans, s.grans);
    macro_rules! fold_delta {
        ($($field:ident),* $(,)?) => {
            $( add_delta(&mut st.$field, c.$field, s.$field); )*
        };
    }
    fold_delta!(
        grans_pruned_zone,
        grans_pruned_bloom,
        grans_pruned_skip,
        grans_pruned_search,
        grans_pruned_dict,
        grans_pruned_tid,
        grans_pruned_router,
        l0_slabs_read,
        bytes_compressed,
        bytes_decoded,
        grans_preagg,
        grans_preagg_delta,
        grans_preagg_super,
        grans_preagg_net,
        grans_except_read,
        point_rows,
        heap_reread_rows,
        heap_vet_rows,
        log_vet_rows,
        heap_rows_dead,
        heap_vet_blocks,
        aio_batches,
        aio_blocks,
        dirty_rows,
    );
    for i in 0..SIFT_CACHE_CLS_COUNT {
        add_delta(&mut st.cache_hits[i], c.cache.hits[i], s.cache.hits[i]);
        add_delta(&mut st.cache_misses[i], c.cache.misses[i], s.cache.misses[i]);
    }
    add_delta(&mut st.coverage_direct, c.coverage.direct, s.coverage.direct);
    add_delta(&mut st.coverage_parts, c.coverage.parts, s.coverage.parts);
    add_delta(&mut st.coverage_granules, c.coverage.granules, s.coverage.granules);
    add_delta(&mut st.coverage_residual, c.coverage.residual, s.coverage.residual);
    for w in 0..SIFT_VET_NWHY {
        add_delta(&mut st.heap_vet_why[w], c.heap_vet_why[w], s.heap_vet_why[w]);
    }
}
pub fn sift_rs_par_worker_to_summary(
    strategy: &'static core::ffi::CStr,
    ran: bool,
    escalated: bool,
    radix_parts: u64,
    ring_recs: u64,
    ring_bytes: u64,
    t: &CSiftAggParWorkerStats,
) -> CSiftAggParSummary {
    CSiftAggParSummary {
        strategy: strategy.as_ptr(),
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
        cache: CSiftScanCacheStats { hits: t.cache_hits, misses: t.cache_misses },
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
    }
}
pub fn sift_rs_par_summary_to_explain(ps: &CSiftAggParSummary, ex: &mut CSiftAggExplainStats) {
    ex.par_strategy = ps.strategy;
    ex.par_ran = ps.ran;
    ex.par_escalated = ps.escalated;
    fold_scan_stat_fields!(
        ex,
        ps,
        |d: &mut u64, v: u64| *d += v,
        [
            grans_scanned,
            grans_pruned_zone,
            grans_pruned_bloom,
            grans_pruned_skip,
            grans_pruned_search,
            grans_pruned_dict,
            grans_pruned_tid,
            grans_pruned_router,
            l0_slabs_read,
            bytes_compressed,
            bytes_decoded,
            grans_preagg,
            grans_preagg_delta,
            grans_preagg_super,
            grans_preagg_net,
            grans_except_read,
            point_rows,
            heap_vet_rows,
            log_vet_rows,
            heap_rows_dead,
            heap_vet_blocks,
            aio_batches,
            aio_blocks,
        ]
    );
    for i in 0..SIFT_CACHE_CLS_COUNT {
        ex.cache.hits[i] += ps.cache.hits[i];
        ex.cache.misses[i] += ps.cache.misses[i];
    }
    ex.coverage.direct += ps.coverage_direct;
    ex.coverage.parts += ps.coverage_parts;
    ex.coverage.granules += ps.coverage_granules;
    ex.coverage.residual += ps.coverage_residual;
    for w in 0..SIFT_VET_NWHY {
        ex.heap_vet_why[w] += ps.heap_vet_why[w];
    }
    ex.par_morsels_stolen = ps.morsels_stolen;
    ex.par_radix_parts = ps.radix_parts;
    ex.par_partial_recs = ps.partial_recs;
    ex.par_partial_bytes = ps.partial_bytes;
}
pub fn sift_rs_explain_merge_budget(
    ex: &mut CSiftAggExplainStats,
    budget_total: u64,
    budget_peak: u64,
    comp_peak: Option<&[u64]>,
    planned_preagg_oid: u32,
) {
    if budget_peak > 0 {
        if budget_peak > ex.peak_mem_bytes {
            ex.peak_mem_bytes = budget_peak;
        }
        if budget_total > 0 && budget_total != u64::MAX {
            ex.budget_mem_bytes = budget_total;
        }
        if let Some(src) = comp_peak {
            let n = ex.mem_comp_peak.len();
            ex.mem_comp_peak.copy_from_slice(&src[..n]);
        }
    }
    ex.planned_preagg_oid = planned_preagg_oid;
    ex.dict_shared_hits = ex.cache.hits[3] as i64;
    ex.dict_shared_misses = ex.cache.misses[3] as i64;
}
