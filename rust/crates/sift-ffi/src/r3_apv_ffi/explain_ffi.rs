//! Direct `sift_agg_explain_parallel_strategy` C-ABI export and internal
//! `build_explain_ops_from_c` helper for `core_a::explain_stats`.

use core::ffi::{CStr, c_char, c_int};

use sift_agg_vexpr::explain::{
    ExplainFlags, ExplainOp, ExplainStats, build_explain_ops, explain_parallel_strategy,
};

use crate::r3_aex_ffi::agg_abi::CSiftAggExplainStats;

#[inline]
unsafe fn cstr_opt<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        return None;
    }
    // SAFETY: caller guarantees `p` is a valid NUL-terminated C string.
    unsafe { CStr::from_ptr(p) }.to_str().ok()
}

fn cbuf_to_string(buf: &[c_char]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let bytes: Vec<u8> = buf[..len].iter().map(|&c| c as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Direct C-ABI export for `sift_agg_explain_parallel_strategy`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_explain_parallel_strategy(strategy: c_int) -> *const c_char {
    match explain_parallel_strategy(strategy) {
        Some("Serial execution") => c"Serial execution".as_ptr(),
        Some("Partial aggregation and merge") => c"Partial aggregation and merge".as_ptr(),
        Some("Repartition groups by hash") => c"Repartition groups by hash".as_ptr(),
        Some("Repartition distinct values by hash") => {
            c"Repartition distinct values by hash".as_ptr()
        }
        Some("Local Top-N and merge") => c"Local Top-N and merge".as_ptr(),
        _ => core::ptr::null(),
    }
}

/// Builds `ExplainOp` sequence directly from `CSiftAggExplainStats` for `core_a::explain_stats`.
///
/// # Safety
/// `st` must be valid; `simd` must be null or a valid C string.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn build_explain_ops_from_c(
    s: &CSiftAggExplainStats,
    simd: *const c_char,
    planned_name: Option<&str>,
    actual_name: Option<&str>,
    workers_launched: c_int,
    workers_planned: c_int,
    flags: ExplainFlags,
) -> Vec<ExplainOp> {
    let cov_reason = cbuf_to_string(&s.coverage.reason);
    // SAFETY: string pointers are null-checked inside `cstr_opt`.
    let (simd_s, gmode, pstrat, freason) = unsafe {
        (
            cstr_opt(simd).unwrap_or(""),
            cstr_opt(s.group_mode),
            cstr_opt(s.par_strategy),
            cstr_opt(s.fallback_reason),
        )
    };
    let stats = ExplainStats {
        parts_scanned: s.parts_scanned,
        parts_pruned_key: s.parts_pruned_key,
        parts_pruned_time: s.parts_pruned_time,
        l0_slabs_read: s.l0_slabs_read,
        cov_direct: s.coverage.direct,
        cov_parts: s.coverage.parts,
        cov_granules: s.coverage.granules,
        cov_residual: s.coverage.residual,
        cov_updates: s.coverage.updates,
        cov_ignored: s.coverage.ignored,
        cov_deletes: s.coverage.deletes,
        cov_inserts: s.coverage.inserts,
        cov_peak: s.coverage.peak,
        cov_reason: &cov_reason,
        global_rollups_used: s.global_rollups_used,
        unmerged_delta_parts: s.unmerged_delta_parts,
        grans_scanned: s.grans_scanned,
        grans_pruned_zone: s.grans_pruned_zone,
        grans_pruned_bloom: s.grans_pruned_bloom,
        grans_pruned_skip: s.grans_pruned_skip,
        grans_pruned_search: s.grans_pruned_search,
        grans_pruned_dict: s.grans_pruned_dict,
        grans_pruned_tid: s.grans_pruned_tid,
        grans_pruned_router: s.grans_pruned_router,
        grans_preagg: s.grans_preagg,
        grans_preagg_delta: s.grans_preagg_delta,
        grans_preagg_super: s.grans_preagg_super,
        grans_preagg_net: s.grans_preagg_net,
        grans_except_read: s.grans_except_read,
        grans_reread: s.grans_reread,
        src_filters: s.src_filters,
        point_rows: s.point_rows,
        bytes_compressed: s.bytes_compressed,
        bytes_decoded: s.bytes_decoded,
        cache_hits: s.cache.hits,
        cache_misses: s.cache.misses,
        has_planned_preagg: s.planned_preagg_oid != 0,
        has_actual_preagg: s.actual_preagg_oid != 0,
        planned_preagg_name: planned_name,
        actual_preagg_name: actual_name,
        actual_preagg_cube: s.actual_preagg_cube,
        actual_preagg_cube_set: s.actual_preagg_cube_set,
        cfilt_grans_total: s.cfilt_grans_total,
        cfilt_grans_hit: s.cfilt_grans_hit,
        cfilt_dict: s.cfilt_dict,
        cfilt_rle: s.cfilt_rle,
        cfilt_forbit: s.cfilt_forbit,
        cfilt_delta: s.cfilt_delta,
        cfilt_fsst: s.cfilt_fsst,
        cfilt_alp: s.cfilt_alp,
        late_mat_early_exits: s.late_mat_early_exits,
        late_mat_saved_bytes: s.late_mat_saved_bytes,
        sparse_decodes: s.sparse_decodes,
        adapt_reorders: s.adapt_reorders,
        window_granules: s.window_granules,
        window_parts: s.window_parts,
        window_batches: s.window_batches,
        grans_threaded: s.grans_threaded,
        grans_replayed: s.grans_replayed,
        aio_batches: s.aio_batches,
        aio_blocks: s.aio_blocks,
        sip_probes: s.sip_probes,
        sip_passed: s.sip_passed,
        sip_grans_pruned: s.sip_grans_pruned,
        sip_bytes: s.sip_bytes,
        bm25_hits: s.bm25_hits,
        hybrid_col_grans: s.hybrid_col_grans,
        peak_mem_bytes: s.peak_mem_bytes,
        budget_mem_bytes: s.budget_mem_bytes,
        spill_count: s.spill_count,
        spill_bytes: s.spill_bytes,
        spill_partitions: s.spill_partitions,
        mem_comp_peak: s.mem_comp_peak,
        scope_l2_hits: s.scope_l2_hits,
        scope_topk_ring_rows: s.scope_topk_ring_rows,
        scope_topk_spill_rows: s.scope_topk_spill_rows,
        heap_vet_rows: s.heap_vet_rows,
        log_vet_rows: s.log_vet_rows,
        heap_vet_blocks: s.heap_vet_blocks,
        heap_rows_dead: s.heap_rows_dead,
        heap_vet_why: s.heap_vet_why,
        group_mode: gmode,
        par_strategy: pstrat,
        par_morsels_stolen: s.par_morsels_stolen,
        par_radix_parts: s.par_radix_parts,
        par_partial_recs: s.par_partial_recs,
        par_partial_bytes: s.par_partial_bytes,
        par_ran: s.par_ran,
        par_escalated: s.par_escalated,
        fallback_reason: freason,
        dict_shared_hits: s.dict_shared_hits,
        dict_shared_misses: s.dict_shared_misses,
        dict_mat_elems: s.dict_mat_elems,
        xtest_elems_tested: s.xtest_elems_tested,
        dim_probes: s.dim_probes,
    };
    build_explain_ops(flags, &stats, simd_s, workers_launched, workers_planned)
}
