//! BM25 diagnostic read/merge statistics accumulators (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Bm25ReadStats {
    pub dict_probes: u64,
    pub dict_scan_blocks: u64,
    pub dict_fst_queries: u64,
    pub dict_fst_bytes_seen: u64,
    pub cursors: u64,
    pub curbuf_bytes: u64,
    pub blob_hits: u64,
    pub blobs: u64,
    pub blob_bytes: u64,
    pub metadata_bytes: u64,
    pub metadata_groups: u64,
    pub metadata_windows: u64,
    pub resident_groups: u64,
    pub stream_groups: u64,
    pub stream_cursor_bytes: u64,
    pub block_tf: u64,
    pub group_tf: u64,
    pub tf_decoded_postings: u64,
    pub pos_ckpt_bytes: u64,
    pub stream_docs: u64,
    pub rank_streams: u64,
    pub prefix_passes: u64,
    pub prefix_dict_scans: u64,
    pub prefix_windows: u64,
    pub prefix_direct: u64,
    pub prefix_peak: u64,
    pub inverted_segs: u64,
    pub bridge_docmap_skips: u64,
    pub tail_settled: u64,
    pub tail_widened: u64,
    pub tail_direct: u64,
    pub tail_unioned: u64,
    pub tail_trimmed: u64,
    pub zone_drops: u64,
    pub floor_searches: u64,
    pub bmw_window_skips: u64,
    pub bmw_unit_skips: u64,
    pub bmw_kid_skips: u64,
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Bm25MergeWorkStats {
    pub loads: i64,
    pub visits: i64,
    pub orderings: i64,
    pub comparisons: i64,
    pub additions: i64,
    pub removals: i64,
    pub rechecks: i64,
    pub publications: i64,
    pub recycles: i64,
    pub max_inputs: i64,
    pub workspace: i64,
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Bm25StatsStore {
    pub cur: Bm25ReadStats,
    pub saved_post: Bm25ReadStats,
    pub merge: Bm25MergeWorkStats,
}

impl Bm25StatsStore {
    pub fn snapshot_read(&mut self, reset: bool) -> Bm25ReadStats {
        let out = self.cur;
        if reset {
            self.cur = Bm25ReadStats::default();
        }
        out
    }

    pub fn snapshot_merge(&mut self, reset: bool) -> Bm25MergeWorkStats {
        let out = self.merge;
        if reset {
            self.merge = Bm25MergeWorkStats::default();
        }
        out
    }

    pub fn record_dict_stat(&mut self, kind: c_int, val: u64) {
        let st = &mut self.cur;
        match kind {
            0 => st.dict_probes += val,
            1 => st.dict_scan_blocks += val,
            2 => st.dict_fst_bytes_seen = st.dict_fst_bytes_seen.max(val),
            3 => st.dict_fst_queries += val,
            _ => {}
        }
    }

    pub fn record_post_stat(&mut self, kind: c_int, val: u64) {
        let st = &mut self.cur;
        match kind {
            0 => st.cursors += val,
            1 => st.curbuf_bytes += val,
            2 => st.blob_hits += val,
            3 => st.blobs += val,
            4 => st.blob_bytes += val,
            5 => st.metadata_bytes += val,
            6 => {
                st.metadata_groups += val;
                st.metadata_windows += 1;
            }
            7 => st.resident_groups = st.resident_groups.max(val),
            8 => st.stream_groups += val,
            9 => st.stream_cursor_bytes = st.stream_cursor_bytes.max(val),
            10 => st.block_tf += val,
            11 => st.group_tf += val,
            12 => st.tf_decoded_postings += val,
            _ => {}
        }
    }

    pub fn push_post_stats(&mut self) {
        self.saved_post = self.cur;
    }

    pub fn pop_post_stats(&mut self) {
        let sv = self.saved_post;
        self.cur.cursors = sv.cursors;
        self.cur.curbuf_bytes = sv.curbuf_bytes;
        self.cur.blob_hits = sv.blob_hits;
        self.cur.blobs = sv.blobs;
        self.cur.blob_bytes = sv.blob_bytes;
        self.cur.metadata_bytes = sv.metadata_bytes;
        self.cur.metadata_groups = sv.metadata_groups;
        self.cur.metadata_windows = sv.metadata_windows;
        self.cur.resident_groups = sv.resident_groups;
        self.cur.stream_groups = sv.stream_groups;
        self.cur.stream_cursor_bytes = sv.stream_cursor_bytes;
        self.cur.block_tf = sv.block_tf;
        self.cur.group_tf = sv.group_tf;
        self.cur.tf_decoded_postings = sv.tf_decoded_postings;
        self.cur.pos_ckpt_bytes = sv.pos_ckpt_bytes;
        self.cur.stream_docs = sv.stream_docs;
        self.cur.rank_streams = sv.rank_streams;
    }

    pub fn record_prefix_stat(&mut self, kind: c_int, val: u64) {
        let st = &mut self.cur;
        match kind {
            0 => st.prefix_passes += val,
            1 => st.prefix_dict_scans += val,
            2 => st.prefix_windows += val,
            3 => st.prefix_direct += val,
            4 => st.prefix_peak = st.prefix_peak.max(val),
            _ => {}
        }
    }

    pub fn record_tail_stat(&mut self, kind: c_int) {
        let st = &mut self.cur;
        match kind {
            0 => st.tail_direct += 1,
            1 => st.tail_unioned += 1,
            2 => st.tail_trimmed += 1,
            _ => {}
        }
    }

    pub fn record_rank_stat(&mut self, kind: c_int, delta: u64) {
        let st = &mut self.cur;
        let slot: Option<&mut u64> = match kind {
            0 => Some(&mut st.inverted_segs),
            1 => Some(&mut st.bridge_docmap_skips),
            2 => Some(&mut st.tail_settled),
            3 => Some(&mut st.tail_widened),
            7 => Some(&mut st.zone_drops),
            8 => Some(&mut st.floor_searches),
            9 => Some(&mut st.bmw_window_skips),
            10 => Some(&mut st.bmw_unit_skips),
            11 => Some(&mut st.bmw_kid_skips),
            _ => None,
        };
        if let Some(p) = slot {
            *p += delta;
        }
    }
}
