//! Safe Rust telemetry state and JSON formatting for scope build/refresh test
//! counters (replaces the C state and logic of `src/col/f2/scope/stats_test.c`).

use std::fmt::Write as _;

pub const SCOPE_PART_DECODE_CAP: usize = 256;

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopePartDecode {
    pub part_id: u64,
    pub rows: i64,
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct BuildStatsSnapshot {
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
    pub exact_posting_hit_granules: u64,
    pub granules_after_part_expand: u64,
    pub granules_after_key_expand: u64,
    pub em_repair_rows: u64,
    pub internal_full_rebuilds: u64,
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RefreshesBase {
    pub full: i32,
    pub parts: i32,
    pub dirty: i32,
    pub combined: i32,
}

#[derive(Clone, Debug)]
pub struct ScopeRefreshTelemetry {
    pub full_builds: i64,
    pub rebuild_reason: String,
    pub pending_reason: Option<String>,
    pub part_decodes: Vec<ScopePartDecode>,
    pub part_decodes_overflow: i64,
    pub metadata_swaps: i64,
    pub folded_rows_applied: i64,
    pub rebuilt_partitions: i64,
    pub dirty_keys: i64,
    pub dirty_members: i64,
    pub lineage_events_replayed: i64,
    pub parallel_workers_launched: i64,
    pub exact_posting_hit_granules: i64,
    pub granules_after_part_expand: i64,
    pub granules_after_key_expand: i64,
    pub em_repair_rows: i64,
}

impl Default for ScopeRefreshTelemetry {
    fn default() -> Self {
        Self {
            full_builds: 0,
            rebuild_reason: "none".to_owned(),
            pending_reason: None,
            part_decodes: Vec::new(),
            part_decodes_overflow: 0,
            metadata_swaps: 0,
            folded_rows_applied: 0,
            rebuilt_partitions: 0,
            dirty_keys: 0,
            dirty_members: 0,
            lineage_events_replayed: 0,
            parallel_workers_launched: 0,
            exact_posting_hit_granules: 0,
            granules_after_part_expand: 0,
            granules_after_key_expand: 0,
            em_repair_rows: 0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ScopeTestTelemetry {
    pub build: BuildStatsSnapshot,
    pub base: RefreshesBase,
    pub overlay_skipped: i64,
    pub validated_calls: i64,
    pub qual_calls: i64,
    pub map_sort_puts: i64,
    pub physical_granule_visits: i64,
    pub last_mode: String,
    pub refresh: ScopeRefreshTelemetry,
}

impl Default for ScopeTestTelemetry {
    fn default() -> Self {
        Self {
            build: BuildStatsSnapshot::default(),
            base: RefreshesBase::default(),
            overlay_skipped: 0,
            validated_calls: 0,
            qual_calls: 0,
            map_sort_puts: 0,
            physical_granule_visits: 0,
            last_mode: "none".to_owned(),
            refresh: ScopeRefreshTelemetry::default(),
        }
    }
}

impl ScopeTestTelemetry {
    pub(crate) fn add_build(&mut self, s: &BuildStatsSnapshot) {
        self.build.granules += s.granules;
        self.build.skipped += s.skipped;
        self.build.pure += s.pure;
        self.build.impure += s.impure;
        self.build.cube_reads += s.cube_reads;
        self.build.tail_reads += s.tail_reads;
        self.build.route_granules += s.route_granules;
        self.build.row_decodes += s.row_decodes;
        self.build.l1_flushes += s.l1_flushes;
        self.build.evictions += s.evictions;
        self.build.l2_spills += s.l2_spills;
        self.build.l2_spill_bytes += s.l2_spill_bytes;
        self.build.runs += s.runs;
        if s.peak_live > self.build.peak_live {
            self.build.peak_live = s.peak_live;
        }
    }

    /// Notes a build or refresh event; returns `(delta_full, delta_parts, delta_combined)`
    /// adjustments to apply to `sift_f2_scope_refreshes`.
    pub fn note(
        &mut self,
        mode: &str,
        built: bool,
        last: &BuildStatsSnapshot,
        internal_reason: Option<&str>,
    ) -> (i32, i32, i32) {
        let mut adj = (0i32, 0i32, 0i32);
        let mut final_mode = mode;
        if built {
            if last.internal_full_rebuilds > 0 {
                self.refresh.full_builds += last.internal_full_rebuilds as i64;
                if let Some(reason) = internal_reason {
                    self.refresh.rebuild_reason.clear();
                    self.refresh.rebuild_reason.push_str(reason);
                }
                adj.0 = 1;
                if mode == "parts" {
                    adj.1 = -1;
                } else if mode == "combined" {
                    adj.2 = -1;
                }
                final_mode = "full";
            }
            self.add_build(last);
            self.refresh.exact_posting_hit_granules += last.exact_posting_hit_granules as i64;
            self.refresh.granules_after_part_expand += last.granules_after_part_expand as i64;
            self.refresh.granules_after_key_expand += last.granules_after_key_expand as i64;
            self.refresh.em_repair_rows += last.em_repair_rows as i64;
        }
        if final_mode == "overlay_skipped" {
            self.overlay_skipped += 1;
        }
        self.last_mode.clear();
        self.last_mode.push_str(final_mode);
        adj
    }

    pub fn note_fallback_reason(&mut self, reason: Option<&str>) {
        if reason == Some("write_fallback") && self.refresh.pending_reason.is_some() {
            return;
        }
        self.refresh.pending_reason = reason.map(str::to_owned);
    }

    pub fn note_full_build(&mut self, reason: Option<&str>) {
        self.refresh.full_builds += 1;
        if let Some(pending) = self.refresh.pending_reason.take() {
            self.refresh.rebuild_reason = pending;
        } else if let Some(r) = reason {
            self.refresh.rebuild_reason.clear();
            self.refresh.rebuild_reason.push_str(r);
        } else {
            self.refresh.rebuild_reason.clear();
            self.refresh.rebuild_reason.push_str("full");
        }
    }

    pub fn note_decoded(&mut self, part_id: u64, nrows: u64) {
        if nrows == 0 {
            return;
        }
        if let Some(entry) = self
            .refresh
            .part_decodes
            .iter_mut()
            .find(|e| e.part_id == part_id)
        {
            entry.rows += nrows as i64;
            return;
        }
        if self.refresh.part_decodes.len() < SCOPE_PART_DECODE_CAP {
            self.refresh.part_decodes.push(ScopePartDecode {
                part_id,
                rows: nrows as i64,
            });
        } else {
            self.refresh.part_decodes_overflow += nrows as i64;
        }
    }

    pub fn format_decoded_by_partition(&self) -> String {
        let mut sorted = self.refresh.part_decodes.clone();
        sift_host::sort::sort_by_key(&mut sorted[..], |e| e.part_id);
        let mut out = String::from("{");
        let mut first = true;
        for e in &sorted {
            if !first {
                out.push(',');
            }
            first = false;
            let _ = write!(out, "\"{}\":{}", e.part_id, e.rows);
        }
        if self.refresh.part_decodes_overflow > 0 {
            if !first {
                out.push(',');
            }
            let _ = write!(out, "\"overflow\":{}", self.refresh.part_decodes_overflow);
        }
        out.push('}');
        out
    }

    pub fn reset_build(&mut self, base: RefreshesBase) {
        self.build = BuildStatsSnapshot::default();
        self.base = base;
        self.overlay_skipped = 0;
        self.validated_calls = 0;
        self.qual_calls = 0;
        self.map_sort_puts = 0;
        self.physical_granule_visits = 0;
        self.last_mode.clear();
        self.last_mode.push_str("none");
    }

    pub fn reset_refresh(&mut self) {
        self.refresh = ScopeRefreshTelemetry::default();
    }
}
