//! Test-only F2 scope build/refresh telemetry FFI backed by `#![forbid(unsafe_code)]`
//! `sift_f2_scope_store::telemetry` (replaces `src/col/f2/scope/stats_test.c` state/logic).

#![cfg(feature = "testing")]

use core::ffi::{CStr, c_char};
use core::ptr;
use std::cell::RefCell;

use sift_f2_scope_store::telemetry::{BuildStatsSnapshot, RefreshesBase, ScopeTestTelemetry};

thread_local! {
    static TELEMETRY: RefCell<ScopeTestTelemetry> = RefCell::new(ScopeTestTelemetry::default());
}

fn cstr_opt<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        return None;
    }
    // SAFETY: caller passes a valid NUL-terminated C string.
    unsafe { CStr::from_ptr(p) }.to_str().ok()
}

/// Snapshot passed from C `SiftScopeBuildStats` (22 `u64` fields + `internal_rebuild_reason`).
#[repr(C)]
#[derive(Debug)]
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

/// Notes one scope build/refresh step and returns refresh-counter adjustments.
///
/// # Safety
/// `mode` (if non-null), `last`, `d_full`, `d_parts`, and `d_combined` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_telemetry_note(
    mode: *const c_char,
    built: bool,
    last: *const CScopeBuildStatsIn,
    d_full: *mut i32,
    d_parts: *mut i32,
    d_combined: *mut i32,
) {
    let mode_s = cstr_opt(mode).unwrap_or("none");
    // SAFETY: `last` is a valid pointer to `SiftScopeBuildStats`.
    let l = unsafe { &*last };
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
    let ireason = cstr_opt(l.internal_rebuild_reason);
    let (df, dp, dc) = TELEMETRY.with(|t| t.borrow_mut().note(mode_s, built, &snap, ireason));
    // SAFETY: output pointers are writable.
    unsafe {
        *d_full = df;
        *d_parts = dp;
        *d_combined = dc;
    }
}

/// Increments `validated_calls` (`sift_f2_scope_note_validated`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_scope_note_validated() {
    TELEMETRY.with(|t| t.borrow_mut().validated_calls += 1);
}

/// Increments `qual_calls` (`sift_f2_scope_note_qual`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_scope_note_qual() {
    TELEMETRY.with(|t| t.borrow_mut().qual_calls += 1);
}

/// Records fallback reason (`sift_f2_scope_note_fallback_reason`).
///
/// # Safety
/// `reason` may be null or a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_note_fallback_reason(reason: *const c_char) {
    let r = cstr_opt(reason);
    TELEMETRY.with(|t| t.borrow_mut().note_fallback_reason(r));
}

/// Records a full build (`sift_f2_scope_note_full_build`).
///
/// # Safety
/// `reason` may be null or a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_note_full_build(reason: *const c_char) {
    let r = cstr_opt(reason);
    TELEMETRY.with(|t| t.borrow_mut().note_full_build(r));
}

/// Records decoded rows for a partition (`sift_f2_scope_note_decoded`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_scope_note_decoded(part_id: u64, nrows: u64) {
    TELEMETRY.with(|t| t.borrow_mut().note_decoded(part_id, nrows));
}

/// Records a metadata swap (`sift_f2_scope_note_metadata_swap`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_scope_note_metadata_swap() {
    TELEMETRY.with(|t| t.borrow_mut().refresh.metadata_swaps += 1);
}

/// Records folded rows applied (`sift_f2_scope_note_folded_rows`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_scope_note_folded_rows(nrows: u64) {
    TELEMETRY.with(|t| t.borrow_mut().refresh.folded_rows_applied += nrows as i64);
}

/// Records rebuilt partitions (`sift_f2_scope_note_rebuilt_partitions`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_scope_note_rebuilt_partitions(nparts: u64) {
    TELEMETRY.with(|t| t.borrow_mut().refresh.rebuilt_partitions += nparts as i64);
}

/// Returns decoded partition count (`sift_f2_scope_decoded_partition_count`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_scope_decoded_partition_count() -> u64 {
    TELEMETRY.with(|t| t.borrow().refresh.part_decodes.len() as u64)
}

/// Records dirty keys/members (`sift_f2_scope_note_dirty`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_scope_note_dirty(nkeys: u64, nmembers: u64) {
    TELEMETRY.with(|t| {
        let mut g = t.borrow_mut();
        g.refresh.dirty_keys += nkeys as i64;
        g.refresh.dirty_members += nmembers as i64;
    });
}

/// Records lineage events replayed (`sift_f2_scope_note_lineage_replay`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_scope_note_lineage_replay(nevents: u64) {
    TELEMETRY.with(|t| t.borrow_mut().refresh.lineage_events_replayed += nevents as i64);
}

/// Records parallel workers launched (`sift_f2_scope_note_par_workers`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_scope_note_par_workers(nworkers: i32) {
    if nworkers > 0 {
        TELEMETRY.with(|t| t.borrow_mut().refresh.parallel_workers_launched += i64::from(nworkers));
    }
}

/// Records map-sort put (`sift_f2_scope_note_map_sort_put`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_scope_note_map_sort_put() {
    TELEMETRY.with(|t| t.borrow_mut().map_sort_puts += 1);
}

/// Records physical granule visits (`sift_f2_scope_note_granule_visits`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_scope_note_granule_visits(n: u64) {
    TELEMETRY.with(|t| t.borrow_mut().physical_granule_visits += n as i64);
}

/// Reads and optionally resets `map_sort_puts`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2b_telemetry_map_puts(reset: bool) -> i64 {
    TELEMETRY.with(|t| {
        let mut g = t.borrow_mut();
        let v = g.map_sort_puts;
        if reset {
            g.map_sort_puts = 0;
        }
        v
    })
}

fn write_cstr_buf(s: &str, dst: *mut c_char, cap: usize) {
    if dst.is_null() || cap == 0 {
        return;
    }
    let bytes = s.as_bytes();
    let n = bytes.len().min(cap - 1);
    // SAFETY: `dst` has capacity `cap >= n + 1`.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), dst.cast::<u8>(), n);
        *dst.add(n) = 0;
    }
}

/// Reads build telemetry values (18 i64 counters + 4 base refresh counts + last_mode).
///
/// # Safety
/// `out_i64` (18 elements), `base_out` (4 elements), `mode_buf` (`mode_cap` bytes), and `cur_base` (4 elements) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_telemetry_build_read(
    reset: bool,
    cur_base: *const i32,
    out_i64: *mut i64,
    base_out: *mut i32,
    mode_buf: *mut c_char,
    mode_cap: usize,
) {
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
        // SAFETY: `out_i64` has 18 slots and `base_out` has 4 slots.
        unsafe {
            ptr::copy_nonoverlapping(vals.as_ptr(), out_i64, vals.len());
            ptr::copy_nonoverlapping(base_vals.as_ptr(), base_out, base_vals.len());
        }
        write_cstr_buf(&g.last_mode, mode_buf, mode_cap);
        if reset {
            // SAFETY: `cur_base` has 4 elements.
            let cb = unsafe { core::slice::from_raw_parts(cur_base, 4) };
            g.reset_build(RefreshesBase {
                full: cb[0],
                parts: cb[1],
                dirty: cb[2],
                combined: cb[3],
            });
        }
    });
}

/// Reads refresh telemetry values (12 i64 counters + rebuild_reason + JSON decoded_by_partition).
///
/// # Safety
/// `out_i64` (12 elements), `reason_buf` (`reason_cap`), and `json_buf` (`json_cap`) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_telemetry_refresh_read(
    reset: bool,
    out_i64: *mut i64,
    reason_buf: *mut c_char,
    reason_cap: usize,
    json_buf: *mut c_char,
    json_cap: usize,
) {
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
        // SAFETY: `out_i64` has 12 slots.
        unsafe { ptr::copy_nonoverlapping(vals.as_ptr(), out_i64, vals.len()) };
        write_cstr_buf(&g.refresh.rebuild_reason, reason_buf, reason_cap);
        write_cstr_buf(&json, json_buf, json_cap);
        if reset {
            g.reset_refresh();
        }
    });
}
