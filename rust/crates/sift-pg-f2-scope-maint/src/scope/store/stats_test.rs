#![cfg(feature = "testing")]
use core::ffi::c_char;
use sift_f2_scope_store::telemetry::{BuildStatsSnapshot, RefreshesBase, ScopeTestTelemetry};
use std::cell::RefCell;
sift_pg_base::pg_backend_local! {
    static TELEMETRY: RefCell<ScopeTestTelemetry> = RefCell::new(ScopeTestTelemetry::default());
}
use sift_pg_base::guard::opt_cstr;
#[derive(Debug)]
#[repr(C)]
pub struct CScopeBuildStatsIn {
    pub granules: u64,
    pub skipped: u64,
    pub pure: u64,
    pub impure: u64,
    pub cube_reads: u64,
    pub tail_reads: u64,
    pub route_granules: u64,
    pub row_decodes: u64,
    pub l1_flushes: u64,
    pub evictions: u64,
    pub l2_spills: u64,
    pub l2_spill_bytes: u64,
    pub peak_live: u64,
    pub runs: u64,
    pub between_granules: u64,
    pub split_granules: u64,
    pub before_evict: u64,
    pub exact_posting_hit_granules: u64,
    pub granules_after_part_expand: u64,
    pub granules_after_key_expand: u64,
    pub em_repair_rows: u64,
    pub internal_full_rebuilds: u64,
    pub internal_rebuild_reason: *const c_char,
}
sift_pg_base::from_zeros!(CScopeBuildStatsIn);
pub(crate) unsafe fn sift_rs_f2b_telemetry_note(
    mode: Option<&str>,
    built: bool,
    l: &CScopeBuildStatsIn,
) -> (i32, i32, i32) {
    let mode_s = mode.unwrap_or("none");
    let snap = BuildStatsSnapshot {
        granules: l.granules,
        skipped: l.skipped,
        pure: l.pure,
        impure: l.impure,
        cube_reads: l.cube_reads,
        tail_reads: l.tail_reads,
        route_granules: l.route_granules,
        row_decodes: l.row_decodes,
        l1_flushes: l.l1_flushes,
        evictions: l.evictions,
        l2_spills: l.l2_spills,
        l2_spill_bytes: l.l2_spill_bytes,
        peak_live: l.peak_live,
        runs: l.runs,
        exact_posting_hit_granules: l.exact_posting_hit_granules,
        granules_after_part_expand: l.granules_after_part_expand,
        granules_after_key_expand: l.granules_after_key_expand,
        em_repair_rows: l.em_repair_rows,
        internal_full_rebuilds: l.internal_full_rebuilds,
    };
    let ireason = unsafe { opt_cstr(l.internal_rebuild_reason) };
    TELEMETRY.with(|t| t.borrow_mut().note(mode_s, built, &snap, ireason))
}
pub extern "C" fn sift_f2_scope_note_validated() {
    TELEMETRY.with(|t| t.borrow_mut().validated_calls += 1);
}
pub extern "C" fn sift_f2_scope_note_qual() {
    TELEMETRY.with(|t| t.borrow_mut().qual_calls += 1);
}
pub fn sift_f2_scope_note_fallback_reason(r: Option<&str>) {
    TELEMETRY.with(|t| t.borrow_mut().note_fallback_reason(r));
}
pub fn sift_f2_scope_note_full_build(r: Option<&str>) {
    TELEMETRY.with(|t| t.borrow_mut().note_full_build(r));
}
pub fn sift_f2_scope_note_decoded(part_id: u64, nrows: u64) {
    TELEMETRY.with(|t| t.borrow_mut().note_decoded(part_id, nrows));
}
pub fn sift_f2_scope_note_metadata_swap() {
    TELEMETRY.with(|t| t.borrow_mut().refresh.metadata_swaps += 1);
}
pub fn sift_f2_scope_note_folded_rows(nrows: u64) {
    TELEMETRY.with(|t| t.borrow_mut().refresh.folded_rows_applied += nrows as i64);
}
pub fn sift_f2_scope_note_rebuilt_partitions(nparts: u64) {
    TELEMETRY.with(|t| t.borrow_mut().refresh.rebuilt_partitions += nparts as i64);
}
pub(crate) fn sift_f2_scope_decoded_partition_count() -> u64 {
    TELEMETRY.with(|t| t.borrow().refresh.part_decodes.len() as u64)
}
pub fn sift_f2_scope_note_dirty(nkeys: u64, nmembers: u64) {
    TELEMETRY.with(|t| {
        let mut g = t.borrow_mut();
        g.refresh.dirty_keys += nkeys as i64;
        g.refresh.dirty_members += nmembers as i64;
    });
}
pub fn sift_f2_scope_note_lineage_replay(nevents: u64) {
    TELEMETRY.with(|t| t.borrow_mut().refresh.lineage_events_replayed += nevents as i64);
}
pub fn sift_f2_scope_note_par_workers(nworkers: i32) {
    if nworkers > 0 {
        TELEMETRY.with(|t| t.borrow_mut().refresh.parallel_workers_launched += i64::from(nworkers));
    }
}
pub extern "C" fn sift_f2_scope_note_map_sort_put() {
    TELEMETRY.with(|t| t.borrow_mut().map_sort_puts += 1);
}
pub fn sift_f2_scope_note_granule_visits(n: u64) {
    TELEMETRY.with(|t| t.borrow_mut().physical_granule_visits += n as i64);
}
pub(crate) fn sift_rs_f2b_telemetry_map_puts(reset: bool) -> i64 {
    TELEMETRY.with(|t| {
        let mut g = t.borrow_mut();
        let v = g.map_sort_puts;
        if reset {
            g.map_sort_puts = 0;
        }
        v
    })
}
fn write_cstr_buf(s: &str, dst: &mut [u8]) {
    if let Some((_, prefix)) = dst.split_last_mut() {
        let n = s.len().min(prefix.len());
        dst[..n].copy_from_slice(&s.as_bytes()[..n]);
        dst[n] = 0;
    }
}
pub(crate) fn sift_rs_f2b_telemetry_build_read(
    reset: bool,
    cb: [i32; 4],
    mode_buf: &mut [u8],
) -> ([i64; 18], [i32; 4]) {
    TELEMETRY.with(|t| {
        let mut g = t.borrow_mut();
        let b = g.build;
        let vals: [i64; 18] = [
            b.granules as i64,
            b.skipped as i64,
            b.pure as i64,
            b.impure as i64,
            b.cube_reads as i64,
            b.tail_reads as i64,
            b.route_granules as i64,
            b.row_decodes as i64,
            b.l1_flushes as i64,
            b.evictions as i64,
            b.l2_spills as i64,
            b.l2_spill_bytes as i64,
            b.peak_live as i64,
            g.overlay_skipped,
            g.validated_calls,
            b.runs as i64,
            g.qual_calls,
            g.physical_granule_visits,
        ];
        let base_vals = [g.base.full, g.base.parts, g.base.dirty, g.base.combined];
        write_cstr_buf(&g.last_mode, mode_buf);
        if reset {
            g.reset_build(RefreshesBase { full: cb[0], parts: cb[1], dirty: cb[2], combined: cb[3] });
        }
        (vals, base_vals)
    })
}
pub(crate) fn sift_rs_f2b_telemetry_refresh_read(reset: bool, reason_buf: &mut [u8], json_buf: &mut [u8]) -> [i64; 12] {
    TELEMETRY.with(|t| {
        let mut g = t.borrow_mut();
        let r = &g.refresh;
        let vals: [i64; 12] = [
            r.full_builds,
            r.metadata_swaps,
            r.folded_rows_applied,
            r.rebuilt_partitions,
            r.dirty_keys,
            r.dirty_members,
            r.lineage_events_replayed,
            r.parallel_workers_launched,
            r.exact_posting_hit_granules,
            r.granules_after_part_expand,
            r.granules_after_key_expand,
            r.em_repair_rows,
        ];
        let json = g.format_decoded_by_partition();
        write_cstr_buf(&g.refresh.rebuild_reason, reason_buf);
        write_cstr_buf(&json, json_buf);
        if reset {
            g.reset_refresh();
        }
        vals
    })
}
